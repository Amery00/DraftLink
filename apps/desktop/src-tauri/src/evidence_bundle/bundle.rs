//! 取证包的**目录树与 zip 组装**（规范 `docs/process/evidence-pack.md` §2.2 / §3 / §4）。
//!
//! 本模块是**纯函数**：给一份 [`BundleInput`]，产出 zip 字节 + 文件名 + manifest。
//! 不碰文件系统、不读时钟（除非调用方把"现在几点"传进来）—— 于是"包的内容对不对"
//! 可以在测试里穷举，而不用真的导一个包出来看。
//!
//! # 交付物清单（规范 §2.2 逐条对应）
//!
//! | 路径 | 内容 | 缺失时的后果 |
//! |---|---|---|
//! | `manifest.json` | 四版本号 + 环境 + 文件清单 + 哈希 | 包不可用 |
//! | `SHA256SUMS` | 每个文件的 sha256（coreutils 格式） | 无法校验 |
//! | `versions/versions.json` | 四版本号 + OS + 工具链 | 无法对齐构建 |
//! | `events/ops.ndjson` | 一行一条 op，按确定性顺序 | **回放唯一依据**，缺 = 作废 |
//! | `events/clock.json` | 逻辑时钟快照 | 无法判断全序基线 |
//! | `events/replay.md` | 起始状态/命令/期望/实际 | 支持人员不知怎么复现 |
//! | `project/project.snapshot.json` | 涉事工程快照 | 回放起点缺失 |
//! | `convergence/convergence-report.json` | 涉及协同时必需 | 否则写 `not_applicable` |
//! | `projection/projection-record.json` | 涉及投影时必需 | 否则写 `not_applicable` |
//! | `logs/README.txt` | 日志目录（本阶段无可采集日志） | 目录空但存在 |
//! | `media/assets.sha256` | 素材哈希清单（内容寻址） | 无法按哈希重取素材 |

use draftlink_model::{Op, OpId};

use crate::evidence_bundle::provenance::ProvenanceLog;
use crate::evidence_bundle::zip::{sha256sums_text, write_zip, ZipEntry};
use crate::json::Json;

/// 构建取证包所需的**全部输入**。
///
/// 刻意做成显式结构而不是"传一个 `&ShellState`"：这样
/// "取证包里到底放了什么"在一处就能看全（规范是安全相关的输出，
/// 隐式读取状态会让"有没有泄露素材路径"变成需要通读代码才能回答的问题）。
#[derive(Clone, Debug)]
pub struct BundleInput {
    /// 产品版本。
    pub product_version: String,
    /// 协议版本。
    pub protocol_version: String,
    /// 模型版本。
    pub model_version: String,
    /// 投影版本。
    pub projection_version: String,
    /// 剪映版本（`None` = 未探测到，写 `null` 而**不是**编一个值）。
    pub jianying_version: Option<String>,
    /// 房间 id。
    pub room_id: String,
    /// 报告人（本端 actor）。
    pub reporter: String,
    /// 参与本现场的 actor（升序、去重）。
    pub actors: Vec<String>,
    /// 事后判定的严重级别估计（`D0`..`D3`）。分级依据见 `docs/process/triage.md`。
    pub severity_guess: String,
    /// 事故单号（未开单写 `None`）。
    pub incident_id: Option<String>,
    /// 一句话现象描述。
    pub summary: String,
    /// 是否**静默**发生（用户无法察觉 = D0 分级的关键字段）。
    pub silent: bool,
    /// 回放期望（"应复现什么"）。
    pub replay_expectation: String,
    /// 导出时刻（Unix 毫秒）。由调用方传入 ⇒ 本模块保持纯函数。
    pub created_at_unix_ms: u64,
    /// 已确认 op 流（按 `(lamport, actor, seq)` 排序）。
    pub confirmed_ops: Vec<Op>,
    /// 未确认意图。
    pub pending_ops: Vec<Op>,
    /// 被拒绝的意图（与原因）。
    pub rejected: Vec<(Op, String, String)>,
    /// 历史修复项摘要（规则名 + 说明）。
    pub repairs: Vec<(String, String)>,
    /// 已确认状态指纹。
    pub state_fingerprint: String,
    /// 合成视图指纹。
    pub composed_fingerprint: String,
    /// 工程快照（`project.snapshot.json` 的原始文本；`None` = 尚未关联工程）。
    pub project_snapshot: Option<String>,
    /// op 到达溯源。
    pub provenance: ProvenanceLog,
    /// 本端逻辑时钟快照 `(lamport, actor, seq)`。
    pub clock_baseline: (u64, String, u64),
}

/// 打包结果。
#[derive(Clone, Debug)]
pub struct BuiltBundle {
    /// 规范 §2.1 的命名：`evidence-<级别>-<产品版本>-<YYYYMMDD-HHMM>-<报告人>`。
    ///
    /// **不带扩展名**：文件名由调用方决定加不加 `.zip`（这样落盘与上传可以用不同的名字）。
    pub package_id: String,
    /// zip 字节。
    pub bytes: Vec<u8>,
    /// 包内文件清单（相对路径，目录序）。
    pub files: Vec<String>,
    /// `manifest.json` 文本（同时也在 zip 里；单独返回便于调用方先看一眼）。
    pub manifest_text: String,
    /// 因溯源淘汰而无法确定来源的 op 数（> 0 时必须在 manifest 里可见）。
    pub provenance_unknown: usize,
}

/// 把 `(lamport, actor, seq)` 渲染成**可排序**的键（零填充），用于确定性排序。
fn op_sort_key(op: &Op) -> (u64, String, u64) {
    (
        op.id.clock.lamport,
        op.id.clock.actor.clone(),
        op.id.clock.seq,
    )
}

/// `events/ops.ndjson`：一行一条 op，**含溯源字段**（规范 §4）。
///
/// 排序用 `(lamport, actor, seq)` —— 与内核的决胜全序**同一个**顺序。
/// 用到达顺序会让"回放"依赖本端的网络情况，那正是回放不可复现的根源。
#[must_use]
pub fn ops_ndjson(input: &BundleInput) -> (String, usize) {
    let mut ops: Vec<&Op> = input.confirmed_ops.iter().collect();
    ops.sort_by_key(|op| op_sort_key(op));

    let mut unknown = 0usize;
    let mut out = String::new();
    for (index, op) in ops.iter().enumerate() {
        let provenance = input.provenance.get(&op.id);
        // `Unknown` 必须被计数并在 manifest 里显式暴露 —— 「静默丢失」是 P0 违纪。
        if provenance.source == crate::evidence_bundle::Source::Unknown {
            unknown += 1;
        }
        let value = Json::object(vec![
            // 规范 §4 的 `seq`：包内**行号**（从 1 开始），便于人眼引用"第 3 条"。
            (
                "seq",
                Json::Int(i64::try_from(index + 1).unwrap_or(i64::MAX)),
            ),
            ("actor", Json::str(op.id.clock.actor.clone())),
            (
                "lamport",
                Json::Int(i64::try_from(op.id.clock.lamport).unwrap_or(i64::MAX)),
            ),
            (
                "op_id",
                Json::object(vec![(
                    "clock",
                    Json::object(vec![
                        (
                            "lamport",
                            Json::Int(i64::try_from(op.id.clock.lamport).unwrap_or(i64::MAX)),
                        ),
                        ("actor", Json::str(op.id.clock.actor.clone())),
                        (
                            "seq",
                            Json::Int(i64::try_from(op.id.clock.seq).unwrap_or(i64::MAX)),
                        ),
                    ]),
                )]),
            ),
            ("kind", Json::str(op.kind_name().to_string())),
            ("payload", crate::project_file::op_to_json(op)),
            (
                "received_at_unix_ms",
                Json::Int(i64::try_from(provenance.received_at_unix_ms).unwrap_or(i64::MAX)),
            ),
            ("source", Json::str(provenance.source.as_str().to_string())),
        ]);
        // NDJSON：**紧凑**单行 + 换行。用 pretty 会把一条 op 摊成几十行，
        // 产出的就不是 NDJSON（按行读的工具会立刻错位），而人眼看不出来。
        out.push_str(&crate::json::to_string_compact(&value));
        out.push('\n');
    }
    (out, unknown)
}

/// `events/clock.json`：逻辑时钟快照。
#[must_use]
pub fn clock_json(input: &BundleInput) -> String {
    let max_lamport = input
        .confirmed_ops
        .iter()
        .map(|op| op.id.clock.lamport)
        .max()
        .unwrap_or(0);
    let value = Json::object(vec![
        (
            "baseline",
            Json::object(vec![
                (
                    "lamport",
                    Json::Int(i64::try_from(input.clock_baseline.0).unwrap_or(i64::MAX)),
                ),
                ("actor", Json::str(input.clock_baseline.1.clone())),
                (
                    "seq",
                    Json::Int(i64::try_from(input.clock_baseline.2).unwrap_or(i64::MAX)),
                ),
            ]),
        ),
        (
            "max_lamport_in_ops",
            Json::Int(i64::try_from(max_lamport).unwrap_or(i64::MAX)),
        ),
        (
            "total_order",
            Json::str("(lamport, actor, seq) 升序；lamport → actor → seq 逐级决胜"),
        ),
        (
            "wall_clock_note",
            Json::str(
                "received_at_unix_ms 只用于判断乱序到达，**不参与**顺序判定（ADR：顺序不靠墙钟）",
            ),
        ),
    ]);
    crate::json::to_string_pretty(&value)
}

/// `versions/versions.json`：四版本号 + OS + 工具链。
#[must_use]
pub fn versions_json(input: &BundleInput) -> String {
    let jianying = match &input.jianying_version {
        Some(v) => Json::str(v.clone()),
        // 未探测到就写 `null`：编一个版本号会让"版本矩阵归因"变成假信息。
        None => Json::Null,
    };
    let value = Json::object(vec![
        ("product_version", Json::str(input.product_version.clone())),
        (
            "protocol_version",
            Json::str(input.protocol_version.clone()),
        ),
        ("model_version", Json::str(input.model_version.clone())),
        (
            "projection_version",
            Json::str(input.projection_version.clone()),
        ),
        ("jianying_version", jianying),
        (
            "os",
            Json::str(format!(
                "{} {}",
                std::env::consts::OS,
                std::env::consts::ARCH
            )),
        ),
        // 工具链版本：**不在运行时探测**（那会让同一份代码在不同机器上产出不同包）。
        // 真值在 `versions.lock.toml`；这里只记录"包是在这个 rustc 上构建的"。
        (
            "toolchain",
            Json::object(vec![("rust", Json::str(env!("CARGO_PKG_RUST_VERSION")))]),
        ),
        (
            "source_of_truth",
            Json::str("versions.lock.toml（包内记的是事发当时的值，与当前 lock 不一致是正常的）"),
        ),
    ]);
    crate::json::to_string_pretty(&value)
}

/// `events/replay.md`：起始状态 + 回放命令 + 期望结果 + **实际观察到的结果**（规范 §4）。
#[must_use]
pub fn replay_markdown(input: &BundleInput) -> String {
    let has_snapshot = input.project_snapshot.is_some();
    format!(
        "# 回放说明（{package}）\n\
         \n\
         ## 1. 起始状态\n\
         \n\
         - 起始快照：`project/project.snapshot.json`{snapshot_note}\n\
         - 已确认 op 数：{confirmed}\n\
         - 未确认意图数：{pending}\n\
         - 已确认状态指纹：`{state_fp}`\n\
         - 合成视图指纹：`{composed_fp}`\n\
         \n\
         ## 2. 回放命令\n\
         \n\
         ```text\n\
         # 1) 校验完整性（系统自带工具即可，格式为 coreutils 的 sha256sum）\n\
         sha256sum -c SHA256SUMS\n\
         \n\
         # 2) 从快照起，按 ops.ndjson 逐行应用\n\
         #    快照是起点，**不能从空工程开始**（规范 §4 回放纪律）\n\
         #    每行形如：{{...\"kind\":\"MoveClipOp\",\"payload\":{{...}},...}}\n\
         ```\n\
         \n\
         ## 3. 期望结果\n\
         \n\
         {expectation}\n\
         \n\
         ## 4. 实际观察到的结果\n\
         \n\
         <!-- 支持人员回放后在此填写。三种结论：100% 复现 / 部分复现 / 未复现。\n\
         \x20    未复现 → 必须开 VS-06 缺陷单（规范 §5 第 2 步）。 -->\n\
         \n\
         **（待填）**\n\
         \n\
         ## 5. 两种到达顺序\n\
         \n\
         回放必须**同时**给出原序与一组变异序：收敛性缺陷往往只在某个顺序出现\n\
         （对应 L2 属性测试与 L3 时序回放）。变异序建议：把 op 流按 `(lamport, actor)` 分组后\n\
         轮转（round-robin）交织，这是最容易触发「同 lamport 不同 actor」决胜问题的顺序。\n\
         \n\
         ## 6. 逻辑时钟基线\n\
         \n\
         见 `events/clock.json`。顺序判定只看 `(lamport, actor, seq)`，\n\
         `received_at_unix_ms` 只用于判断乱序到达。\n",
        package = input.reporter,
        snapshot_note = if has_snapshot {
            ""
        } else {
            "（**本包未附快照**：导出时会话尚未关联工程文件 —— 回放起点缺失，需向报告人补要）"
        },
        confirmed = input.confirmed_ops.len(),
        pending = input.pending_ops.len(),
        state_fp = input.state_fingerprint,
        composed_fp = input.composed_fingerprint,
        expectation = input.replay_expectation,
    )
}

/// `convergence/convergence-report.json`。
///
/// 单机场景写 `"not_applicable"`（规范 §2.2 明确允许），而不是省略文件 ——
/// **省略无法与"忘了写"区分**，而 `not_applicable` 是一个明确的断言。
#[must_use]
pub fn convergence_report(input: &BundleInput) -> String {
    if input.actors.len() <= 1 {
        return "\"not_applicable\"\n".to_string();
    }
    let value = Json::object(vec![
        ("applicable", Json::Bool(true)),
        (
            "actors",
            Json::Array(input.actors.iter().cloned().map(Json::Str).collect()),
        ),
        (
            "state_fingerprint",
            Json::str(input.state_fingerprint.clone()),
        ),
        (
            "composed_fingerprint",
            Json::str(input.composed_fingerprint.clone()),
        ),
        (
            "repairs",
            Json::Array(
                input
                    .repairs
                    .iter()
                    .map(|(rule, message)| {
                        Json::object(vec![
                            ("rule", Json::str(rule.clone())),
                            ("message", Json::str(message.clone())),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "rejected",
            Json::Array(
                input
                    .rejected
                    .iter()
                    .map(|(op, rule, message)| {
                        Json::object(vec![
                            ("op_id", op_id_json(&op.id)),
                            ("kind", Json::str(op.kind_name().to_string())),
                            ("rule", Json::str(rule.clone())),
                            ("message", Json::str(message.clone())),
                        ])
                    })
                    .collect(),
            ),
        ),
    ]);
    crate::json::to_string_pretty(&value)
}

fn op_id_json(id: &OpId) -> Json {
    Json::object(vec![(
        "clock",
        Json::object(vec![
            (
                "lamport",
                Json::Int(i64::try_from(id.clock.lamport).unwrap_or(i64::MAX)),
            ),
            ("actor", Json::str(id.clock.actor.clone())),
            (
                "seq",
                Json::Int(i64::try_from(id.clock.seq).unwrap_or(i64::MAX)),
            ),
        ]),
    )])
}

/// `projection/projection-record.json`。本阶段未接投影导出 ⇒ `not_applicable`。
///
/// **刻意写死而不是留空**：阶段 0 的真相就是"还没实现投影导出"，
/// 把它写成 `not_applicable` 是一句**能验证的真话**；留空则无法与"忘了写"区分。
#[must_use]
pub fn projection_record() -> String {
    "\"not_applicable\"\n".to_string()
}

/// `media/assets.sha256`：素材哈希清单（内容寻址）。
///
/// 规范 §2.3：素材**本体**可裁，哈希**不可**裁（可按哈希重取）。
/// 本阶段模型里没有素材哈希字段（素材还没进模型），因此这里是**空清单 + 说明**，
/// 而不是编造哈希。这一点登记在 `known-gaps.md`（G-44 残留）。
#[must_use]
pub fn assets_sha256() -> String {
    "# 素材哈希清单（内容寻址）：<sha256>  <相对路径>\n\
     #\n\
     # 本包阶段（B0）尚未实现素材入库，模型里没有 asset 内容哈希，\n\
     # 因此这里是**空清单**。空清单是诚实的：编造哈希会让\"按哈希重取\"变成假承诺。\n\
     # 见 docs/process/known-gaps.md 的 G-44 残留项。\n"
        .to_string()
}

/// `logs/README.txt`：为什么日志目录是空的。
#[must_use]
pub fn logs_readme() -> String {
    "本阶段（B0）客户端与服务端都还没有落结构化日志文件，\n\
     因此 logs/ 里没有可采集的日志。\n\
     \n\
     这不是裁剪的结果（规范 §2.3 的裁剪顺序里日志排在最后），\n\
     而是\"还没有\"。相关缺口登记在 docs/process/known-gaps.md（G-39 / G-44）。\n"
        .to_string()
}

/// 按规范 §2.1 生成包名。
///
/// 时间格式 `YYYYMMDD-HHMM`（UTC）：**不用本地时区** —— 跨时区协作时
/// "20260115-1430" 到底是谁的 14:30 会变成一个反复出现的困惑。
#[must_use]
pub fn package_id(severity: &str, product_version: &str, unix_ms: u64, reporter: &str) -> String {
    let (y, mo, d, h, mi) = civil_from_unix_ms(unix_ms);
    format!("evidence-{severity}-{product_version}-{y:04}{mo:02}{d:02}-{h:02}{mi:02}-{reporter}")
}

/// Unix 毫秒 → `(年, 月, 日, 时, 分)`（UTC）。
///
/// 自己算是为了**不引入 chrono**（依赖树越短越可复现），
/// 而这段换算的正确性用**已知时刻**钉住（见测试）：闰年、月末、世纪闰年都覆盖。
#[must_use]
pub fn civil_from_unix_ms(unix_ms: u64) -> (i64, u32, u32, u32, u32) {
    let secs = (unix_ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    (
        y,
        m,
        d,
        (secs_of_day / 3600) as u32,
        ((secs_of_day % 3600) / 60) as u32,
    )
}

/// Howard Hinnant 的 `civil_from_days`（与 `<chrono>` 的算法同源，公开且经过验证）。
///
/// 输入是"距 1970-01-01 的天数"，输出公历年月日。以 3 月为年起点，
/// 使闰日落在年末，从而省掉所有月份长度判断。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 组装完整取证包。
///
/// # 顺序为什么重要
///
/// 文件按**固定目录序**写入 zip，于是同一现场导两次得到**逐字节相同**的包。
/// 这不是为了好看：跨人传递取证包时，"你发我的这份和我手里的是不是同一个"
/// 是判断"问题有没有复现"的前提（规范 §2.1 的完整性纪律）。
///
/// # 完整性
///
/// `SHA256SUMS` **覆盖除它自己之外的所有文件**（它无法覆盖自己）。
/// `manifest.json` 里的 `files` 列出全部路径（含 `SHA256SUMS`）。
#[must_use]
pub fn build_bundle(input: &BundleInput) -> BuiltBundle {
    let (ops_text, provenance_unknown) = ops_ndjson(input);
    let clock_text = clock_json(input);
    let versions_text = versions_json(input);
    let replay_text = replay_markdown(input);
    let convergence_text = convergence_report(input);
    let projection_text = projection_record();
    let assets_text = assets_sha256();
    let logs_text = logs_readme();
    let snapshot_text = input
        .project_snapshot
        .clone()
        // 没有快照时写一个**显式空对象 + 说明**，而不是空文件：
        // 空文件在解压后与"写失败"无法区分。
        .unwrap_or_else(|| {
            "{\n  \"_note\": \"导出时会话尚未关联工程文件，无快照可附；回放起点缺失。\"\n}\n"
                .to_string()
        });

    // --- 先组装"除 manifest/SHA256SUMS 之外"的文件（固定目录序）----------
    let mut payload: Vec<(String, Vec<u8>)> = vec![
        (
            "versions/versions.json".to_string(),
            versions_text.clone().into_bytes(),
        ),
        (
            "events/ops.ndjson".to_string(),
            ops_text.clone().into_bytes(),
        ),
        ("events/clock.json".to_string(), clock_text.into_bytes()),
        ("events/replay.md".to_string(), replay_text.into_bytes()),
        (
            "project/project.snapshot.json".to_string(),
            snapshot_text.into_bytes(),
        ),
        (
            "convergence/convergence-report.json".to_string(),
            convergence_text.into_bytes(),
        ),
        (
            "projection/projection-record.json".to_string(),
            projection_text.into_bytes(),
        ),
        ("logs/README.txt".to_string(), logs_text.into_bytes()),
        ("media/assets.sha256".to_string(), assets_text.into_bytes()),
    ];

    // 先给 payload 里的每个文件算哈希（manifest 的 `file_hashes` 要用它们）。
    let file_hashes: Vec<Json> = payload
        .iter()
        .map(|(name, data)| {
            Json::object(vec![
                ("path", Json::str(name.clone())),
                (
                    "sha256",
                    Json::str(crate::sha256::hex_digest(data).unwrap_or_else(|_| "-".to_string())),
                ),
                (
                    "bytes",
                    Json::Int(i64::try_from(data.len()).unwrap_or(i64::MAX)),
                ),
            ])
        })
        .collect();

    let id = package_id(
        &input.severity_guess,
        &input.product_version,
        input.created_at_unix_ms,
        &input.reporter,
    );

    let mut files: Vec<String> = vec!["manifest.json".to_string(), "SHA256SUMS".to_string()];
    files.extend(payload.iter().map(|(name, _)| name.clone()));

    let incident = match &input.incident_id {
        Some(v) => Json::str(v.clone()),
        // 规范 §3.2：未开单先填 null，并在 30 分钟内补齐。
        None => Json::Null,
    };
    let manifest = Json::object(vec![
        ("package_id", Json::str(id.clone())),
        ("bundle_schema_version", Json::Int(1)),
        (
            "created_at_unix_ms",
            Json::Int(i64::try_from(input.created_at_unix_ms).unwrap_or(i64::MAX)),
        ),
        ("reporter", Json::str(input.reporter.clone())),
        ("severity_guess", Json::str(input.severity_guess.clone())),
        ("incident_id", incident),
        ("room_id", Json::str(input.room_id.clone())),
        (
            "actors",
            Json::Array(input.actors.iter().cloned().map(Json::Str).collect()),
        ),
        (
            "client_count",
            Json::Int(i64::try_from(input.actors.len()).unwrap_or(i64::MAX)),
        ),
        ("summary", Json::str(input.summary.clone())),
        // D0 分级的关键字段：静默 = 用户无法察觉 = 更严重。
        ("silent", Json::Bool(input.silent)),
        ("versions_file", Json::str("versions/versions.json")),
        ("ops_file", Json::str("events/ops.ndjson")),
        (
            "files",
            Json::Array(files.iter().cloned().map(Json::Str).collect()),
        ),
        ("file_hashes", Json::Array(file_hashes)),
        (
            "replay_expectation",
            Json::str(input.replay_expectation.clone()),
        ),
        (
            "counts",
            Json::object(vec![
                (
                    "confirmed_ops",
                    Json::Int(i64::try_from(input.confirmed_ops.len()).unwrap_or(i64::MAX)),
                ),
                (
                    "pending_ops",
                    Json::Int(i64::try_from(input.pending_ops.len()).unwrap_or(i64::MAX)),
                ),
                (
                    "rejected_ops",
                    Json::Int(i64::try_from(input.rejected.len()).unwrap_or(i64::MAX)),
                ),
                (
                    "repairs",
                    Json::Int(i64::try_from(input.repairs.len()).unwrap_or(i64::MAX)),
                ),
                // > 0 表示溯源被淘汰过 —— **必须可见**（静默丢失是 P0 违纪）。
                (
                    "provenance_unknown",
                    Json::Int(i64::try_from(provenance_unknown).unwrap_or(i64::MAX)),
                ),
                (
                    "provenance_dropped",
                    Json::Int(i64::try_from(input.provenance.dropped()).unwrap_or(i64::MAX)),
                ),
            ]),
        ),
        (
            "state_fingerprint",
            Json::str(input.state_fingerprint.clone()),
        ),
        (
            "composed_fingerprint",
            Json::str(input.composed_fingerprint.clone()),
        ),
        (
            "critique",
            Json::str(
                "素材本体按规范 §2.3 裁剪，只保留 media/assets.sha256 哈希清单；\
                 本阶段模型无素材哈希，故清单为空（见 known-gaps G-44）",
            ),
        ),
    ]);
    let manifest_text = crate::json::to_string_pretty(&manifest);

    // --- SHA256SUMS：manifest -> payload 的顺序，**覆盖除自己以外的每一个文件** ---
    //
    // ⚠️ 这里踩过一个坑：早先只把 payload 传给 `sha256sums_text`，于是
    // `manifest.json` **不在清单里** —— 而它恰恰是接收方第一个要看的文件。
    // 更糟的是这个缺陷在测试里也差点被"顺着实现写期望值"掩盖过去
    // （用 `entries.len() - 1` 当期望，等于用解析结果自证）。
    // 现在的顺序是：先算 payload 哈希 → 造 manifest → 清单里 manifest 在前。
    //
    // `SHA256SUMS` 无法覆盖自己（要算自己的哈希得先有自己）—— 这是 zip/校验和
    // 这类格式的固有限制，规范 §2.2 也只要求"包内每个文件"，接收方对此是知情的。
    let mut all_files: Vec<(String, Vec<u8>)> = vec![(
        "manifest.json".to_string(),
        manifest_text.clone().into_bytes(),
    )];
    all_files.extend(payload.iter().cloned());
    let sums_text = sha256sums_text(&all_files);

    // --- 写 zip（固定目录序，manifest 在前）-----------------------------
    let mut entries: Vec<ZipEntry> = vec![
        ZipEntry::new("manifest.json", manifest_text.clone().into_bytes()),
        ZipEntry::new("SHA256SUMS", sums_text.into_bytes()),
    ];
    entries.extend(
        payload
            .drain(..)
            .map(|(name, data)| ZipEntry::new(name, data)),
    );

    BuiltBundle {
        package_id: id,
        bytes: write_zip(&entries),
        files,
        manifest_text,
        provenance_unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 已知时刻的 UTC 换算（含闰年 2/29、月末、世纪闰年 2000）。
    #[test]
    fn civil_time_from_unix_ms_is_correct() {
        // 1970-01-01 00:00
        assert_eq!(civil_from_unix_ms(0), (1970, 1, 1, 0, 0));
        // 2026-01-15 14:30 UTC —— 规范 §2.1 的例子
        assert_eq!(civil_from_unix_ms(1_768_487_400_000), (2026, 1, 15, 14, 30));
        // 2000-02-29（世纪闰年：能被 400 整除）
        assert_eq!(civil_from_unix_ms(951_782_400_000), (2000, 2, 29, 0, 0));
        // 2024-02-29（普通闰年）
        assert_eq!(civil_from_unix_ms(1_709_164_800_000), (2024, 2, 29, 0, 0));
        // 2023-02-28（非闰年同一天）
        assert_eq!(civil_from_unix_ms(1_677_542_400_000), (2023, 2, 28, 0, 0));
        // 年末最后一分钟
        assert_eq!(
            civil_from_unix_ms(1_735_689_599_000),
            (2024, 12, 31, 23, 59)
        );
    }

    #[test]
    fn package_id_matches_the_spec_example() {
        // 规范 §2.1 例子：evidence-D0-0.1.0-20260115-1430-zhang
        assert_eq!(
            package_id("D0", "0.1.0", 1_768_487_400_000, "zhang"),
            "evidence-D0-0.1.0-20260115-1430-zhang"
        );
    }
}
