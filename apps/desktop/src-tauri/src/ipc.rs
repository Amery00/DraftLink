//! **IPC 命令面**（Tauri 接线，G-41）。
//!
//! # 这一层只做三件事
//!
//! 1. **反序列化**入参（`String` → 内核类型）；
//! 2. **转发**给 [`ShellState`]；
//! 3. **序列化**出参（内核类型 → 裸 JSON 文本）。
//!
//! 它**不实现任何语义**。这不是风格要求：外壳里多一行判断，就多一个"模型之外
//! 的真相源"（手册 §1.1），而那种缺陷的症状是"前端显示的和内核实际做的不一致"——
//! 属于最难查的一类。`apps/desktop/README.md` 的分工表把这条写成了纪律。
//!
//! # 两条接口约定（由"输出侧没有原生 serde"这个事实逼出来）
//!
//! 本项目的裸 JSON 类型 [`draftlink_sync::json::Json`] 是**手写的**（它只需要
//! `Serialize`/`Deserialize` 中的读一半：用于 op 与工程文件的落盘格式），
//! 因此它**不能**直接作为 Tauri 命令的返回值（那要求 `Serialize`）。于是：
//!
//! - **入参走 serde**：`Json` 实现了 `Deserialize`，所以 `apply_op(op: Json)` 可以直接用；
//! - **出参走文本**：命令返回 `String`（JSON 文本），前端 `JSON.parse` 一次即可。
//!
//! 为什么不给 `Json` 补一个 `Serialize`：那会让"落盘格式的写入路径"出现第二个实现
//! （现有的 `to_string_pretty` 是**确定性**的，是工程文件与取证包逐字节可复现的基础）。
//! 为了少一次 `JSON.parse` 而引入一个会漂移的第二实现，不划算。
//!
//! # 并发模型
//!
//! 所有命令都经 `State<Mutex<ShellState>>`。用 `Mutex` 而不是 `RwLock`：
//! 编辑命令本来就是**写**，而读命令（派生快照）拿到的是**克隆**后的一致视图，
//! 用 `RwLock` 只会让"读的时候写被挡"这件事变得难以推理，收益为零。

use std::sync::Mutex;

use draftlink_model::Operation;
use draftlink_sync::json::{self, Json};
use tauri::State;

use crate::jianying_bridge::{self, ProjectionRequest};
use crate::journal::ProjectJournal;
use crate::{AutoSaveDecision, AutoSavePolicy, BundleDescription, ShellError, ShellState};

/// IPC 层错误（**全部是文本**，因为它的消费方是 JavaScript）。
pub type IpcResult<T> = Result<T, String>;

/// 共享状态。
///
/// 别名一处，避免每个命令各写一遍长泛型导致签名字形不一致。
///
/// ⚠️ **生命周期必须是 `'_`，不能写 `'static`**：`tauri::generate_handler!` 生成的
/// 包装函数要求 `State` 的生命周期由调用方决定（它借用 `AppHandle`）。
/// 写成 `State<'static, _>` 会得到一串 `temporary value dropped while borrowed` /
/// `argument requires that borrow lasts for 'static` —— 报错指向 `invoke_handler!`
/// 那一行，看不出是参数类型的问题（实测踩过）。
pub type SharedShell<'a> = State<'a, Mutex<ShellState>>;

fn lock<'a>(state: &'a SharedShell<'_>) -> IpcResult<std::sync::MutexGuard<'a, ShellState>> {
    state
        .inner()
        .lock()
        .map_err(|_| "外壳状态已被污染（上一个持有者 panic 了）；请重启应用".to_string())
}

/// 把 op 的 JSON 文本解析成内核 op。
fn parse_op(text: &str) -> IpcResult<draftlink_model::Op> {
    draftlink_sync::op_json::op_from_text(text).map_err(|e| format!("op 不合法：{e}"))
}

/// 把内核 JSON 渲染成文本（**确定性**：同一状态两次得到相同字节）。
fn render(value: &Json) -> String {
    json::to_string_pretty(value)
}

// ---------------------------------------------------------------------------
// 编辑
// ---------------------------------------------------------------------------

/// `apply_op`：前端的所有编辑都走它。
///
/// 入参是 op 的 JSON 文本（见模块注释的接口约定）。返回 `ApplyOutcome` 文本。
#[tauri::command]
pub fn apply_op(state: SharedShell<'_>, op: String) -> IpcResult<String> {
    let op = parse_op(&op)?;
    let mut shell = lock(&state)?;
    let outcome = shell.apply_op(&op).map_err(|e| e.to_string())?;
    Ok(render(&Json::object(vec![
        ("status", Json::str(format!("{:?}", outcome.status))),
        (
            "repairs",
            Json::Array(
                outcome
                    .repairs
                    .iter()
                    .map(|notice| {
                        Json::object(vec![
                            ("rule", Json::str(notice.rule.clone())),
                            ("message", Json::str(notice.message.clone())),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])))
}

/// `apply_remote`：服务端回声 / 补发到达时调用（驱动意图从未确认转为已确认）。
#[tauri::command]
pub fn apply_remote(state: SharedShell<'_>, op: String) -> IpcResult<String> {
    let op = parse_op(&op)?;
    let mut shell = lock(&state)?;
    let outcome = shell.apply_remote(&op);
    Ok(render(&Json::object(vec![
        ("status", Json::str(format!("{:?}", outcome.status))),
        ("confirmed", Json::Bool(outcome.confirmed)),
    ])))
}

/// `derive_snapshot`：前端渲染的唯一位置来源（ADR-0003）。
///
/// # 出参的键名是 **snake_case**（第 89 轮补全）
///
/// 这一层刻意不做 `rename_all`：前端解析器读的就是内核侧的字段名（`track_id` /
/// `owner_hint` / `frame_rate`…），两端**共用一套词**才不会出现"这里叫 a、那里叫 b"。
/// 这与入参的 camelCase 规则并不矛盾 —— 入参归 Tauri 的 `#[tauri::command]` 管，
/// 出参是我们自己 `render` 的 JSON 文本。
#[tauri::command]
pub fn derive_snapshot(state: SharedShell<'_>) -> IpcResult<String> {
    let shell = lock(&state)?;
    let snapshot = shell.derive_snapshot();
    let tracks: Vec<Json> = snapshot
        .tracks
        .iter()
        .map(|track| {
            Json::object(vec![
                ("track_id", Json::str(track.track_id.clone())),
                ("kind", Json::str(format!("{:?}", track.kind))),
                ("index", Json::Int(i64::from(track.index))),
                ("locked", Json::Bool(track.locked)),
                // 空串 = 没有归属（与 proto3 的 string 无 presence 同一条约定；
                // 前端把它读成 `undefined`，于是"没有归属"不会被画成一个空徽章）。
                (
                    "owner_hint",
                    Json::str(track.owner_hint.clone().unwrap_or_default()),
                ),
                (
                    "spans",
                    Json::Array(
                        track
                            .spans
                            .iter()
                            .map(|(clip_id, span)| {
                                Json::object(vec![
                                    ("clip_id", Json::str(clip_id.clone())),
                                    ("start", draftlink_sync::op_json::rational_json(span.start)),
                                    (
                                        "duration",
                                        draftlink_sync::op_json::rational_json(span.duration),
                                    ),
                                    (
                                        "revision",
                                        Json::Int(i64::try_from(span.revision).unwrap_or(i64::MAX)),
                                    ),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ])
        })
        .collect();
    Ok(render(&Json::object(vec![
        ("project_id", Json::str(snapshot.project_id)),
        ("project_name", Json::str(snapshot.project_name)),
        ("model_version", Json::str(snapshot.model_version)),
        (
            "resolution_width",
            Json::Int(i64::from(snapshot.resolution_width)),
        ),
        (
            "resolution_height",
            Json::Int(i64::from(snapshot.resolution_height)),
        ),
        ("color_space", Json::str(snapshot.color_space)),
        (
            "frame_rate",
            draftlink_sync::op_json::rational_json(snapshot.frame_rate),
        ),
        (
            "pending_intent_count",
            Json::Int(i64::try_from(snapshot.pending_intent_count).unwrap_or(i64::MAX)),
        ),
        ("tracks", Json::Array(tracks)),
    ])))
}

/// `state_fingerprint`：已确认状态指纹（"两端是否一致"的判据）。
#[tauri::command]
pub fn state_fingerprint(state: SharedShell<'_>) -> IpcResult<String> {
    let shell = lock(&state)?;
    Ok(shell.state_fingerprint())
}

/// `sync_status`：`sync_status_changed` 事件的数据源。
#[tauri::command]
pub fn sync_status(state: SharedShell<'_>) -> IpcResult<String> {
    let shell = lock(&state)?;
    let status = shell.sync_status();
    Ok(render(&Json::object(vec![
        ("connected", Json::Bool(status.connected)),
        (
            "pending",
            Json::Int(i64::try_from(status.pending).unwrap_or(i64::MAX)),
        ),
        (
            "acked",
            Json::Int(i64::try_from(status.acked).unwrap_or(i64::MAX)),
        ),
        (
            "rejected",
            Json::Int(i64::try_from(status.rejected).unwrap_or(i64::MAX)),
        ),
        (
            "offline_ops_created",
            Json::Int(i64::try_from(status.offline_ops_created).unwrap_or(i64::MAX)),
        ),
        (
            "offline_ops_merged",
            Json::Int(i64::try_from(status.offline_ops_merged).unwrap_or(i64::MAX)),
        ),
    ])))
}

/// `repairs`：修复可见化（§1.2）—— 前端提示条的数据来源，**绝不静默**。
#[tauri::command]
pub fn repairs(state: SharedShell<'_>) -> IpcResult<String> {
    let shell = lock(&state)?;
    let items: Vec<Json> = shell
        .repairs()
        .iter()
        .map(|notice| {
            Json::object(vec![
                ("rule", Json::str(notice.rule.clone())),
                ("message", Json::str(notice.message.clone())),
                ("before", Json::str(notice.before.clone())),
                ("after", Json::str(notice.after.clone())),
            ])
        })
        .collect();
    Ok(render(&Json::Array(items)))
}

/// `rejected_intents`：被拒绝的意图与原因（"我改了没反应"的答案）。
#[tauri::command]
pub fn rejected_intents(state: SharedShell<'_>) -> IpcResult<String> {
    let shell = lock(&state)?;
    let items: Vec<Json> = shell
        .rejected()
        .iter()
        .map(|(op, notice)| {
            Json::object(vec![
                ("op_kind", Json::str(op.kind_name().to_string())),
                ("rule", Json::str(notice.rule.clone())),
                ("message", Json::str(notice.message.clone())),
            ])
        })
        .collect();
    Ok(render(&Json::Array(items)))
}

// ---------------------------------------------------------------------------
// 工程文件与崩溃恢复
// ---------------------------------------------------------------------------

/// `save_project`：原子写工程文件，并截断恢复日志。
///
/// **两个动作绑在一个命令里**是刻意的：`save_project` 与 `mark_saved` 必须成对，
/// 而"漏掉后者"的后果是每次启动都误报"有可恢复的改动"。把成对约束交给前端去记，
/// 迟早会漏；交给一个命令，就不会。
#[tauri::command]
pub fn save_project(state: SharedShell<'_>, path: String) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    let target = crate::project_path(&path);
    let written = shell.save_project(&target).map_err(|e| e.to_string())?;
    let truncated = shell.mark_saved().map_err(|e| e.to_string())?;
    Ok(render(&Json::object(vec![
        ("path", Json::str(target.display().to_string())),
        (
            "bytes",
            Json::Int(i64::try_from(written).unwrap_or(i64::MAX)),
        ),
        (
            "journal_truncated",
            Json::Int(i64::try_from(truncated).unwrap_or(i64::MAX)),
        ),
    ])))
}

/// `open_project`：打开工程（重放 op 流 + 自检），并报告被丢弃的未确认意图数。
#[tauri::command]
pub fn open_project(state: SharedShell<'_>, path: String) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    let target = crate::project_path(&path);
    let (discarded, applied, repairs) = shell.open_project(&target).map_err(|e| e.to_string())?;
    // 打开之后关联恢复日志：此后所有已确认 op 都会增量落盘。
    shell.attach_project(&target).map_err(|e| e.to_string())?;
    Ok(render(&Json::object(vec![
        (
            "discarded_intents",
            Json::Int(i64::try_from(discarded).unwrap_or(i64::MAX)),
        ),
        (
            "applied_ops",
            Json::Int(i64::try_from(applied).unwrap_or(i64::MAX)),
        ),
        (
            "repairs",
            Json::Int(i64::try_from(repairs).unwrap_or(i64::MAX)),
        ),
    ])))
}

/// `attach_project`：关联工程文件并开始记录恢复日志。
#[tauri::command]
pub fn attach_project(state: SharedShell<'_>, path: String) -> IpcResult<()> {
    let mut shell = lock(&state)?;
    shell
        .attach_project(&crate::project_path(&path))
        .map_err(|e| e.to_string())
}

/// `detect_recovery`：上次是否非正常退出、有多少改动可恢复。
#[tauri::command]
pub fn detect_recovery(state: SharedShell<'_>) -> IpcResult<Option<usize>> {
    let shell = lock(&state)?;
    Ok(shell.detect_recovery())
}

/// `recover_from_journal`：把恢复日志里的 op 补进已确认状态。
#[tauri::command]
pub fn recover_from_journal(state: SharedShell<'_>) -> IpcResult<usize> {
    let mut shell = lock(&state)?;
    shell.recover_from_journal().map_err(|e| e.to_string())
}

/// `discard_journal`：丢弃恢复日志（用户明确不要那些改动）。
#[tauri::command]
pub fn discard_journal(state: SharedShell<'_>) -> IpcResult<()> {
    let mut shell = lock(&state)?;
    shell.discard_journal().map_err(|e| e.to_string())
}

/// `auto_save_now`：执行一次自动保存。
///
/// # 为什么判定与执行分成两个命令
///
/// 判定（[`crate::auto_save::decide`]）是**纯函数**，可以脱离窗口与文件系统穷举测试；
/// 执行要写盘。分成两个命令，让"什么时候会触发自动保存"这件事有一个可测的答案，
/// 而不是只能盯着定时器看。
///
/// 前端拿到的 `decision` 是**带理由**的（`skip:*`），因为定时器是"平时不触发"的机制，
/// 出问题时唯一能回答"为什么没自动保存"的就是这个理由。
#[tauri::command]
pub fn auto_save_now(state: SharedShell<'_>) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    let (written, truncated) = shell.auto_save_now().map_err(|e| e.to_string())?;
    Ok(render(&Json::object(vec![
        (
            "bytes",
            Json::Int(i64::try_from(written).unwrap_or(i64::MAX)),
        ),
        (
            "journal_truncated",
            Json::Int(i64::try_from(truncated).unwrap_or(i64::MAX)),
        ),
    ])))
}

/// `should_auto_save`：按策略判定（**不写盘**），返回 `save` 或 `skip:<理由>`。
#[tauri::command]
pub fn should_auto_save(
    state: SharedShell<'_>,
    since_last_edit_ms: u64,
    since_last_save_ms: Option<u64>,
    dirty: bool,
) -> IpcResult<String> {
    let shell = lock(&state)?;
    let decision = shell.should_auto_save(
        AutoSavePolicy::default(),
        std::time::Duration::from_millis(since_last_edit_ms),
        since_last_save_ms.map(std::time::Duration::from_millis),
        dirty,
    );
    Ok(match decision {
        AutoSaveDecision::Save => "save".to_string(),
        AutoSaveDecision::Skip(reason) => format!("skip:{}", reason.as_str()),
    })
}

// ---------------------------------------------------------------------------
// 导出与取证
// ---------------------------------------------------------------------------

/// `export_draft`：投影出口（写剪映草稿）。
///
/// 入参 `request` 是 JSON 文本（含草稿名、剪映版本、**素材路径映射**、是否强制）。
#[tauri::command]
pub fn export_draft(
    state: SharedShell<'_>,
    draft_dir: String,
    request: String,
) -> IpcResult<String> {
    let value = json::parse(&request).map_err(|e| format!("request 不合法：{e}"))?;
    let get =
        |key: &str| -> Option<String> { value.get(key).and_then(Json::as_str).map(str::to_string) };
    let mut projection =
        ProjectionRequest::new(get("draft_name").unwrap_or_else(|| "DraftLink 导出".to_string()));
    projection.jianying_version = get("jianying_version");
    projection.force_unsupported_version = value
        .get("force_unsupported_version")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    if let Some(assets) = value.get("asset_paths").and_then(Json::as_object) {
        for (asset_id, path) in assets {
            if let Some(path) = path.as_str() {
                projection
                    .asset_paths
                    .insert(asset_id.clone(), path.to_string());
            }
        }
    }

    let shell = lock(&state)?;
    // 投影的是**合成视图**（用户看到的那条片子），不是已确认状态 ——
    // 用后者会让刚做的编辑凭空消失在成片里。
    let store = shell.store();
    // **环境探测的两个用处**（WS4-07 / G-47）：
    // ① 调用方没给草稿版本时，用本机探测到的版本去判"支不支持"——
    //    否则会退化成"版本未知"，用户看不出到底卡在哪；
    // ② 调用方没给草稿目录时，用探测到的草稿根（不猜路径：探不到就还是报错）。
    let env = jianying_bridge::probe_env();
    if projection.jianying_version.is_none() {
        if let Some(env) = &env {
            projection.jianying_version = env.app_version.clone();
        }
    }
    let draft_dir = if draft_dir.trim().is_empty() {
        match env
            .as_ref()
            .and_then(|env| env.drafts_root.as_ref())
            .map(|root| root.path.clone())
        {
            Some(path) => path,
            None => {
                return Err("没有给草稿目录，而本机也探测不到剪映的草稿目录".to_string());
            }
        }
    } else {
        std::path::PathBuf::from(&draft_dir)
    };
    // 冻结点（WS4-01）：**只有工程已落盘时才有地方记**（日志跟工程文件走）。
    // 切点与时钟都从内核侧只读取得 —— 外壳不自己拼时钟（手册 §3 的纪律）。
    let freeze = jianying_bridge::freeze_request_for(
        shell.project_file(),
        shell.session().composed_op_count(),
        shell.session().clock(),
    );
    let outcome = jianying_bridge::export_draft_and_freeze(
        &store.timeline,
        &draft_dir,
        &projection,
        freeze.as_ref(),
        // **权限来自会话身份**（WS2-05 的「冻结/投影」一列：只有主持人能做）。
        // 为什么不从 JSON 入参读角色：那等于让前端自称身份 —— 权限判断的依据
        // 必须是服务端/会话的事实，不是调用方的一句话。
        shell.session().access(),
    )
    .map_err(|e| e.to_string())?;
    Ok(render(&jianying_bridge::outcome_to_json(&outcome)))
}

// ---------------------------------------------------------------------------
// 外部锚的交付（G-79 的外壳入口）
// ---------------------------------------------------------------------------

/// 交付结果 → 前端 JSON（字段名与 `packages/ui/src/shell/anchorDelivery.ts` 逐字对应）。
fn anchor_delivery_to_json(delivery: &jianying_bridge::AnchorDelivery) -> Json {
    let delivered = &delivery.delivered;
    Json::object(vec![
        ("path", Json::str(delivered.path.display().to_string())),
        (
            "file_name",
            Json::str(
                delivered
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default(),
            ),
        ),
        (
            "bytes",
            Json::Int(i64::try_from(delivered.bytes).unwrap_or(i64::MAX)),
        ),
        ("sha256", Json::str(delivered.sha256.clone())),
        (
            "anchor_count",
            Json::Int(i64::try_from(delivered.anchor_count).unwrap_or(i64::MAX)),
        ),
        (
            "anchored_record_id",
            Json::Int(i64::try_from(delivered.anchored_record_id).unwrap_or(i64::MAX)),
        ),
        (
            "latest_anchor_hash",
            Json::str(delivered.latest_anchor_hash.clone()),
        ),
        (
            "placement",
            Json::str(delivered.placement.key().to_string()),
        ),
        (
            "protection",
            Json::str(delivered.placement.protection().to_string()),
        ),
        (
            "local_anchor_path",
            Json::str(delivery.local_anchor_path.display().to_string()),
        ),
        ("note", Json::str(delivery.note.clone())),
    ])
}

/// `deliver_anchor_copy`：把本机的外部锚**另存一份到别处**（G-79 的外壳入口）。
///
/// # 入参为什么只有"目标目录"，而且没有默认值
///
/// 这是用户点一下就能做的动作，而它唯一会做错的地方就是"存到了哪儿"：
/// 默认成工程旁边正好是**零保护**的那个位置（改写者能把它和原件一起改掉），
/// 而用户会以为"点过了 = 送出去了"。因此这里**不猜** —— 目标由用户给，
/// 落在锚日志旁边会被 [`jianying_bridge::deliver_anchor_copy`] 直接拒绝。
///
/// 返回 JSON 文本：`{path, file_name, bytes, sha256, anchor_count, anchored_record_id,
/// latest_anchor_hash, placement, protection, local_anchor_path, note}`。
///
/// `protection` 是**外壳说的那句话**（"这份副本防得住谁、防不住谁"）：界面必须原样显示它，
/// 不许自己再组织一句 —— 那句话在 `delivery` 模块里只有一处（`Placement::protection`），
/// 两份措辞漂移的表现会是"文档说防不住、界面说已保护"。
#[tauri::command]
pub fn deliver_anchor_copy(state: SharedShell<'_>, dest_dir: String) -> IpcResult<String> {
    let shell = lock(&state)?;
    // 目标目录**原样**交给桥：空串 / 全是空格该不该算"没给"，是桥那条规则的判断，
    // 不在这一层做第二遍（IPC 这一层只反序列化与转发，见本文件头）。
    let delivery = jianying_bridge::deliver_anchor_copy(
        shell.project_file(),
        std::path::Path::new(&dest_dir),
        shell.session().access(),
    )?;
    Ok(render(&anchor_delivery_to_json(&delivery)))
}

/// `probe_jianying_env`：探测本机剪映环境（WS4-07 / G-47）。
/// 返回 JSON 文本：`{user_data, app_version, drafts_root{path,source,configured_missing},
/// draft_count, drafts[], notes[], summary}`；探测不到时返回 `{"found": false}` ——
/// **不返回一个空壳**，前端据此提示"没有检测到剪映"。
#[tauri::command]
pub fn probe_jianying_env() -> IpcResult<String> {
    match jianying_bridge::probe_env() {
        Some(env) => Ok(render(&jianying_bridge::env_to_json(&env))),
        None => Ok(render(&crate::json::Json::object(vec![(
            "found",
            crate::json::Json::Bool(false),
        )]))),
    }
}

/// `plan_migration`：**从某个冻结点派生到当前结构**的人工迁移清单（WS4-05）。
///
/// 这是"二次结构改动"那条提示的后端：前端拿到清单之后要**明确告诉用户**
/// "已应用于剪映的效果不会自动迁移"，并把受影响的片段与交付摆出来。
/// **本命令不改任何东西**（没有自动迁移这条路，见 `jianying_bridge` 的迁移文档）。
#[tauri::command]
pub fn plan_migration(state: State<'_, SharedShell>, freeze_id: u64) -> IpcResult<String> {
    let shell = lock(&state)?;
    let Some(project_path) = shell.project_file() else {
        return Err("工程还没有保存过：不知道把它派生到了哪里，也读不到旧结构".to_string());
    };
    // 比较的是**当前画面**（合成视图）：用户看到的形状才是"要迁移到的那一份"。
    let current = shell.store().timeline.clone();
    match jianying_bridge::plan_migration_from_freeze(project_path, freeze_id, &current) {
        Ok(list) => Ok(render(&jianying_bridge::migration_to_json(&list))),
        Err(message) => Err(message),
    }
}

/// `build_set_effect_intent_op`：构造一条"标一条效果意图"的 op（WS4-03 / G-84）。
///
/// # 为什么必须走外壳来构造（而不是前端自己拼 JSON）
///
/// 两个理由，都是既有的纪律：
/// ① **opId 由持有逻辑时钟的那一端分配**（前端不该自己拼 `id`，否则撞键会被幂等层
///    静默丢弃 —— 用户看到的是"我标了没反应"）；
/// ② **它必须经过唯一的入队漏斗**（`ClientSession::queue`）：效果意图是一种 op，
///    因此它受权限矩阵管辖 —— **效果师、剪辑师、主持人能标注**（G-89 单列的那一列），
///    **观众不能**（意图会被投影进交付物）；这条命令会**明明白白地拒绝**他，而不是悄悄写进本地状态。
///
/// `duration_us = 0` 表示"时刻型"意图（如"这里来一个转场"）；投影侧会把它补到 1 帧并
/// **可见地**记录这件事（零长度片段在剪映里看不见）。
#[tauri::command]
pub fn build_set_effect_intent_op(
    state: SharedShell<'_>,
    intent_id: String,
    kind: String,
    label: String,
    at_us: i64,
    duration_us: i64,
    track_id: Option<String>,
) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    // 逻辑全部在 `ShellState::build_effect_intent_op` 里（时钟分配 + 权限漏斗）：
    // 这一层只做"参数 → 调用 → JSON"，不重复它的任何一行（重复就是第二份真相）。
    let op = shell
        .build_effect_intent_op(intent_id, kind, label, at_us, duration_us, track_id)
        .map_err(|e| e.to_string())?;
    Ok(draftlink_sync::op_json::op_to_text(&op))
}

/// `build_remove_effect_intent_op`：构造一条"删掉某条效果意图"的 op（G-84）。
///
/// 与 `build_set_effect_intent_op` 同一条路（外壳分配 opId + 经过权限漏斗）。
/// **没有回收区**（意图是标注、不是素材，见 `RemoveEffectIntentOp` 的文档）。
#[tauri::command]
pub fn build_remove_effect_intent_op(
    state: SharedShell<'_>,
    intent_id: String,
) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    let op = shell
        .build_remove_effect_intent_op(intent_id)
        .map_err(|e| e.to_string())?;
    Ok(draftlink_sync::op_json::op_to_text(&op))
}

/// `effect_intents`：**当前图上的效果意图清单**（G-84 的"看得见"那一半）。
///
/// # 它为什么必须带上"投影出来是什么样"
///
/// 意图只在剪映里以**占位片段**的形式出现，而效果师看到的是**片段名**。
/// 因此清单里每条都带 `draft_segment_name` —— 那个字符串由
/// [`draftlink_jianying::placeholder_name`]**唯一**算出来（与投影器同一个函数）。
/// 前端自己拼一遍就是第二份真相，而漂移的表现是"界面上写的和剪映里看到的不一样"。
///
/// 另外两列是"看不见的后果"，同样必须可见：
/// - `moment_extended`：`duration = 0` 的时刻型意图会被投影器**补到 1 帧**
///   （零长度片段在剪映里看不见），因此"你会看到一小段"这件事得先说；
/// - `track_hint`：意图希望落在哪条轨（`null` = 由效果师定）。
///
/// 排序与投影器一致（先按位置、再按 id）：两处顺序不同会让"第几条"对不上。
/// **本命令不改任何东西**（只读；读的是合成视图 —— 刚标完就能看到）。
#[tauri::command]
pub fn effect_intents(state: SharedShell<'_>) -> IpcResult<String> {
    let shell = lock(&state)?;
    let items: Vec<crate::json::Json> = shell
        .effect_intents()
        .iter()
        .map(|view| {
            crate::json::Json::object(vec![
                (
                    "intent_id",
                    crate::json::Json::str(view.intent.intent_id.clone()),
                ),
                ("kind", crate::json::Json::str(view.intent.kind.clone())),
                ("label", crate::json::Json::str(view.intent.label.clone())),
                (
                    "at_us",
                    crate::json::Json::Int(view.intent.at.to_micros_floor()),
                ),
                (
                    "duration_us",
                    crate::json::Json::Int(view.intent.duration.to_micros_floor()),
                ),
                (
                    "track_hint",
                    match &view.intent.track_id {
                        Some(track) => crate::json::Json::str(track.clone()),
                        None => crate::json::Json::Null,
                    },
                ),
                (
                    "draft_segment_name",
                    crate::json::Json::str(view.draft_segment_name.clone()),
                ),
                (
                    "moment_extended",
                    crate::json::Json::Bool(view.moment_extended),
                ),
            ])
        })
        .collect();
    Ok(render(&crate::json::Json::object(vec![
        (
            "count",
            crate::json::Json::Int(i64::try_from(items.len()).unwrap_or(i64::MAX)),
        ),
        ("intents", crate::json::Json::Array(items)),
    ])))
}

/// `build_set_comment_op`：构造一条"写一条批注"的 op（G-86 的 ③ / WS5-04）。
///
/// 与 `build_set_effect_intent_op` 同一条纪律（opId 与 LWW 时钟由外壳分配、走唯一入队漏斗
/// ⇒ 权限矩阵照常管得住）。区别只有一条：**批注不进交付物** —— 投影器不读 `comments`，
/// 所以它不会变成剪映草稿里的任何片段；矩阵里"批注"那一列也正因此对**五角色全开（含观众）**。
///
/// 空正文不在这里拦：由内核修复器**终局拒绝**（可见理由），界面与别的端走同一条校验。
#[tauri::command]
pub fn build_set_comment_op(
    state: SharedShell<'_>,
    comment_id: String,
    text: String,
    at_us: i64,
    duration_us: i64,
    clip_id: Option<String>,
    resolved: bool,
) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    let op = shell
        .build_comment_op(comment_id, text, at_us, duration_us, clip_id, resolved)
        .map_err(|e| e.to_string())?;
    Ok(draftlink_sync::op_json::op_to_text(&op))
}

/// `build_remove_comment_op`：构造一条"删掉某条批注"的 op（G-86 的 ③）。
///
/// 与写入同一条路（外壳分配 opId + 权限漏斗）；**没有回收区**（批注不是素材）。
#[tauri::command]
pub fn build_remove_comment_op(state: SharedShell<'_>, comment_id: String) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    let op = shell
        .build_remove_comment_op(comment_id)
        .map_err(|e| e.to_string())?;
    Ok(draftlink_sync::op_json::op_to_text(&op))
}

/// `comments`：**当前图上的批注清单**（G-86 的 ③ 的"看得见"那一半）。
///
/// 只读（读的是合成视图 ⇒ 刚写完就能看到）。每条带 `author`（= 最后一次写入的 actor，
/// 作者只由 LWW 时钟表达 —— 模型里没有第二个 `author` 字段），
/// 以及 `resolved`（待办态）。排序按 (位置, id)，由外壳**唯一**决定。
#[tauri::command]
pub fn comments(state: SharedShell<'_>) -> IpcResult<String> {
    let shell = lock(&state)?;
    let items: Vec<crate::json::Json> = shell
        .comments()
        .into_iter()
        .map(|comment| {
            crate::json::Json::object(vec![
                (
                    "comment_id",
                    crate::json::Json::str(comment.comment_id.clone()),
                ),
                ("text", crate::json::Json::str(comment.text.clone())),
                (
                    "at_us",
                    crate::json::Json::Int(comment.at.to_micros_floor()),
                ),
                (
                    "duration_us",
                    crate::json::Json::Int(comment.duration.to_micros_floor()),
                ),
                (
                    "clip_id",
                    match &comment.clip_id {
                        Some(clip) => crate::json::Json::str(clip.clone()),
                        None => crate::json::Json::Null,
                    },
                ),
                ("resolved", crate::json::Json::Bool(comment.resolved)),
                (
                    "author",
                    match comment.author() {
                        Some(actor) => crate::json::Json::str(actor.to_string()),
                        None => crate::json::Json::Null,
                    },
                ),
            ])
        })
        .collect();
    Ok(render(&crate::json::Json::object(vec![
        (
            "count",
            crate::json::Json::Int(i64::try_from(items.len()).unwrap_or(i64::MAX)),
        ),
        ("comments", crate::json::Json::Array(items)),
    ])))
}

/// 治理状态的 JSON 形态（`governance_state` / `open_presentation` / `close_presentation`
/// 三条命令**共用同一份渲染** —— 形状只有一处，前端解析器也只需要认一个形状）。
fn governance_state_json(shell: &ShellState) -> Json {
    let view = shell.governance_state();
    let capabilities = Json::object(
        view.capabilities
            .iter()
            .map(|(key, allowed)| (*key, Json::Bool(*allowed)))
            .collect(),
    );
    Json::object(vec![
        ("role", Json::str(view.role.as_str())),
        ("role_label", Json::str(view.role_label)),
        ("capabilities", capabilities),
        (
            "presentation",
            Json::object(vec![
                ("active", Json::Bool(view.presentation_active)),
                ("banner", Json::str(view.presentation_banner)),
                (
                    "opened_by",
                    match view.presentation_opened_by {
                        Some(actor) => Json::str(actor),
                        None => Json::Null,
                    },
                ),
            ]),
        ),
        ("read_only", Json::Bool(view.read_only)),
        (
            "scope",
            Json::object(vec![
                (
                    "tracks",
                    Json::Array(
                        view.scope_tracks
                            .iter()
                            .map(|track| Json::str(track.clone()))
                            .collect(),
                    ),
                ),
                (
                    "properties",
                    Json::Array(
                        view.scope_properties
                            .iter()
                            .map(|key| Json::str(key.clone()))
                            .collect(),
                    ),
                ),
            ]),
        ),
    ])
}

/// `governance_state`：**界面要知道的治理事实**（G-86 的 ③ 剩余：横幅 / 只读态的数据源）。
///
/// 只读。一次给全："我是谁（角色）、能做什么（六列能力）、演示模式开没开（含横幅与出口）、
/// 是不是只读、助理的范围是什么"。界面的横幅、禁用态、只读标记都从这里来。
///
/// **没有"设置角色"的命令**：角色是启动配置的事实（`DRAFTLINK_GOVERNANCE_ROLE`），
/// 运行期改授权是治理模块明令禁止的 fail-open 形态（见 `governance_access_from_env`）。
#[tauri::command]
pub fn governance_state(state: SharedShell<'_>) -> IpcResult<String> {
    let shell = lock(&state)?;
    Ok(render(&governance_state_json(&shell)))
}

/// `open_presentation`：开启演示模式（**只有主持人**；开完全员只读）。
///
/// 被拒时把 `Presentation::open` 给的理由**原样**返回（外壳不写第二份话术）。
/// 成功后直接返回**最新的治理状态** —— 前端拿到就能重画横幅，不需要再猜何时刷新。
#[tauri::command]
pub fn open_presentation(state: SharedShell<'_>) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    shell.open_presentation()?;
    Ok(render(&governance_state_json(&shell)))
}

/// `close_presentation`：**一键盘退出**演示模式（任何角色都能退 —— 出口不绑在"谁开的"上）。
///
/// 返回最新的治理状态（`presentation.active` 会变回 false）。重复退出不报错（幂等）。
#[tauri::command]
pub fn close_presentation(state: SharedShell<'_>) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    let _was_active = shell.close_presentation();
    Ok(render(&governance_state_json(&shell)))
}

/// 协作者栏的 JSON 形态（G-86 的 ③：协作者栏数据通路，第 95 轮）。
///
/// 形状只有一处：前端解析器只需要认这一个形状。
/// 两块数据分开给（`presence` 在线 / `authors` 历史）—— 合成一个成员列表会让
/// 「他改过东西」看起来像「他在线」，那是这一栏最容易说的假话。
fn collaborators_json(shell: &ShellState) -> Json {
    let view = shell.collaborators();
    let cursors: Vec<Json> = view
        .presence
        .cursors
        .iter()
        .map(|cursor| {
            Json::object(vec![
                ("actor", Json::str(cursor.actor.clone())),
                ("playhead_us", Json::Int(cursor.playhead_micros)),
                (
                    "focus_track_kind",
                    match cursor.focus_track_kind {
                        Some(kind) => Json::str(kind),
                        None => Json::Null,
                    },
                ),
                (
                    "focus_track_id",
                    match &cursor.focus_track_id {
                        Some(track) => Json::str(track.clone()),
                        None => Json::Null,
                    },
                ),
                (
                    "sent_at_unix_ms",
                    Json::Int(i64::try_from(cursor.sent_at_unix_ms).unwrap_or(i64::MAX)),
                ),
                (
                    "lamport",
                    match cursor.lamport {
                        Some(lamport) => Json::Int(i64::try_from(lamport).unwrap_or(i64::MAX)),
                        None => Json::Null,
                    },
                ),
            ])
        })
        .collect();
    let authors: Vec<Json> = view
        .authors
        .iter()
        .map(|author| {
            Json::object(vec![
                ("actor", Json::str(author.actor.clone())),
                (
                    "op_count",
                    Json::Int(i64::try_from(author.op_count).unwrap_or(i64::MAX)),
                ),
                (
                    "last_lamport",
                    Json::Int(i64::try_from(author.last_lamport).unwrap_or(i64::MAX)),
                ),
                (
                    "last_seq",
                    Json::Int(i64::try_from(author.last_seq).unwrap_or(i64::MAX)),
                ),
                ("is_me", Json::Bool(author.is_me)),
            ])
        })
        .collect();
    Json::object(vec![
        (
            "me",
            Json::object(vec![
                ("actor", Json::str(view.me_actor.clone())),
                ("role", Json::str(view.me_role)),
                ("role_label", Json::str(view.me_role_label)),
            ]),
        ),
        ("room_id", Json::str(view.room_id.clone())),
        ("connected", Json::Bool(view.connected)),
        (
            "presence",
            Json::object(vec![
                ("channel", Json::str(view.presence.channel.as_str())),
                ("supported", Json::Bool(view.presence.supported)),
                (
                    "published",
                    Json::Int(i64::try_from(view.presence.published).unwrap_or(i64::MAX)),
                ),
                (
                    "dropped",
                    Json::Int(i64::try_from(view.presence.dropped).unwrap_or(i64::MAX)),
                ),
                ("cursors", Json::Array(cursors)),
            ]),
        ),
        ("authors", Json::Array(authors)),
    ])
}

/// `collaborators`：**协作者栏的数据源**（G-86 的 ③ 的协作者栏那一路；第 95 轮）。
///
/// 只读。两块数据分开给：
/// - `presence`：在线（别人的光标 / 我方的发布计数 / 通路状态）。**今天生产环境里
///   通常是 `channel = "not_joined"`** —— 界面还没有"连接房间"的入口，这一栏必须
///   如实说出来，而不是显示一个空列表假装"没有协作者"。
/// - `authors`：从**已确认 op** 推导的参与者（谁改过、改了多少、最后一次的逻辑时钟）。
///   单机形态下也一直是真的 —— 它就是这份工程的历史。
#[tauri::command]
pub fn collaborators(state: SharedShell<'_>) -> IpcResult<String> {
    let shell = lock(&state)?;
    Ok(render(&collaborators_json(&shell)))
}

/// `export_evidence_pack_text`：取证包 JSON 文本（§5.3）。
///
/// ⚠️ 这是**会话视图**（单文件 JSON），不是规范交付物。
/// 要交给支持人员的包请用 `export_evidence_bundle`。
#[tauri::command]
pub fn export_evidence_pack_text(state: SharedShell<'_>) -> IpcResult<String> {
    let shell = lock(&state)?;
    shell.export_evidence_pack_text().map_err(|e| e.to_string())
}

/// `export_evidence_bundle`：产出**符合规范 §2.2 的取证包**并落盘（§5.3 / G-44）。
///
/// # 入参为什么要带"人对现象的判断"
///
/// `silent` / `severity_guess` / `summary` / `replay_expectation` **不能由客户端猜**：
/// `silent` 与 `severity_guess` 是 D0 分级的关键输入（规范 §3.2），
/// 猜错的后果是一个 D0 **静默数据事故**被自动降级成 D3 体验问题。
/// `replay_expectation` 更不能猜 —— 自动生成的期望会让回放"永远符合期望"。
///
/// 入参 `request` 是 JSON 文本：`{severity_guess?, incident_id?, summary?, silent?, replay_expectation?}`。
/// 全部可省；省掉时用最保守的值，并把"这是默认值"记进 manifest 的 `critique`。
///
/// 返回 JSON 文本：`{package_id, path, bytes, files, provenance_unknown}`。
#[tauri::command]
pub fn export_evidence_bundle(
    state: SharedShell<'_>,
    out_dir: String,
    request: String,
) -> IpcResult<String> {
    let value = json::parse(&request).map_err(|e| format!("request 不合法：{e}"))?;
    let get =
        |key: &str| -> Option<String> { value.get(key).and_then(Json::as_str).map(str::to_string) };

    let mut description = BundleDescription::minimal(get("summary").unwrap_or_default());
    if let Some(severity) = get("severity_guess") {
        description.severity_guess = severity;
    }
    if let Some(incident) = get("incident_id") {
        // 空串视为"未开单"（前端清空输入框时会传空串，那不是单号）。
        description.incident_id = if incident.trim().is_empty() {
            None
        } else {
            Some(incident)
        };
    }
    if let Some(expectation) = get("replay_expectation") {
        description.replay_expectation = expectation;
    }
    if let Some(silent) = value.get("silent").and_then(Json::as_bool) {
        description.silent = silent;
    }

    let shell = lock(&state)?;
    // 一次构建、一次落盘（`export_bundle_to` 内部已做自校验）。
    let outcome = shell
        .export_bundle_to(std::path::Path::new(&out_dir), &description)
        .map_err(|e| e.to_string())?;

    Ok(render(&Json::object(vec![
        ("package_id", Json::str(outcome.package_id.clone())),
        ("path", Json::str(outcome.path.display().to_string())),
        (
            "bytes",
            Json::Int(i64::try_from(outcome.bytes).unwrap_or(i64::MAX)),
        ),
        (
            "files",
            Json::Array(outcome.files.iter().cloned().map(Json::Str).collect()),
        ),
        (
            "provenance_unknown",
            Json::Int(i64::try_from(outcome.provenance_unknown).unwrap_or(i64::MAX)),
        ),
    ])))
}

/// `journal_len`：待恢复的已确认 op 数（`detect_recovery` 的轻量形式）。
#[tauri::command]
pub fn journal_len(state: SharedShell<'_>) -> IpcResult<usize> {
    let shell = lock(&state)?;
    Ok(shell.journal_len())
}

/// `journal_path`：恢复日志路径（前端提示"有可恢复的改动"时要显示它）。
#[tauri::command]
pub fn journal_path(state: SharedShell<'_>) -> IpcResult<Option<String>> {
    let shell = lock(&state)?;
    Ok(shell.journal_path().map(|p| p.display().to_string()))
}

/// `open_journal`：打开（或创建）指定工程对应的恢复日志。
///
/// 单独暴露是因为"宿主启动时该用哪个工程文件"是**部署/配置**问题，
/// 而不是 IPC 语义问题 —— 测试与非 Tauri 场景下调用方自己决定。
#[tauri::command]
pub fn open_journal(path: String) -> IpcResult<usize> {
    let journal = ProjectJournal::open(&crate::project_path(&path)).map_err(|e| e.to_string())?;
    Ok(journal.len())
}

/// `shell_error_kind`：把一个 [`ShellError`] 归类成前端可分支的字符串。
///
/// 存在的意义：前端需要区分"未实现（可以不管）"与"被拒绝（必须提示用户）"，
/// 而把 `Display` 文本传给前端再让它做字符串匹配是脆的。
#[must_use]
pub fn classify_shell_error(error: &ShellError) -> &'static str {
    match error {
        ShellError::NotImplemented { .. } => "not_implemented",
        ShellError::Rejected { .. } => "rejected",
        ShellError::Sync { .. } => "sync",
    }
}

/// **生成的命令处理器**（供 `tauri::Builder` 使用）。
///
/// 把它做成宏而不是让 `main.rs` 手写 `generate_handler![...]`：命令清单只出现一处，
/// 于是"实现一条命令"与"让它可被前端调用"是同一个动作的一部分。
///
/// ⚠️ **但它不是编译期保证**（这一句由 **B-75** 纠正）：`#[tauri::command]` 加在
/// **未注册**的函数上照样编译通过、照样过 clippy —— 下面这份清单是**手写**的第二份。
/// 一次独立审计当场量出过它的代价：声明 **25** 条、注册 **23** 条，差集恰好是
/// `build_insert_op` / `build_move_op` ⇒ 前端调用只会得到 "command not found"，
/// 而那读起来像前端写错了。**因此这份对应关系由判据守**：本文件测试模块里的
/// `every_tauri_command_is_registered_in_the_handler` 直接读本文件源码、比对两份清单。
#[macro_export]
macro_rules! draftlink_ipc_handler {
    () => {
        tauri::generate_handler![
            $crate::ipc::apply_op,
            $crate::ipc::apply_remote,
            $crate::ipc::derive_snapshot,
            $crate::ipc::state_fingerprint,
            $crate::ipc::sync_status,
            $crate::ipc::repairs,
            $crate::ipc::rejected_intents,
            $crate::ipc::save_project,
            $crate::ipc::open_project,
            $crate::ipc::attach_project,
            $crate::ipc::detect_recovery,
            $crate::ipc::recover_from_journal,
            $crate::ipc::discard_journal,
            $crate::ipc::auto_save_now,
            $crate::ipc::should_auto_save,
            $crate::ipc::export_draft,
            $crate::ipc::probe_jianying_env,
            $crate::ipc::plan_migration,
            $crate::ipc::export_evidence_pack_text,
            $crate::ipc::export_evidence_bundle,
            $crate::ipc::journal_len,
            $crate::ipc::journal_path,
            $crate::ipc::open_journal,
            // B-75：这两条曾**漏注册**（声明了却没进这份清单）⇒ 前端拿到
            // "command not found"。补在这里，并让判据守住这份对应关系。
            $crate::ipc::build_insert_op,
            $crate::ipc::build_move_op,
            // G-84：效果意图的标注入口与"看得见"清单（WS4-03 的最后一跳）。
            $crate::ipc::build_set_effect_intent_op,
            $crate::ipc::build_remove_effect_intent_op,
            $crate::ipc::effect_intents,
            // G-86 的 ③ 第一块（第 87 轮）：批注的入口与"看得见"清单（CHG-2026-008 的消费者）。
            $crate::ipc::build_set_comment_op,
            $crate::ipc::build_remove_comment_op,
            $crate::ipc::comments,
            // G-86 的 ③ 剩余（第 88 轮）：治理状态通路 + 演示模式（横幅 / 只读态的数据源）。
            $crate::ipc::governance_state,
            $crate::ipc::open_presentation,
            $crate::ipc::close_presentation,
            // G-86 的 ③（第 95 轮）：协作者栏数据通路 ——
            // 在此之前界面上的"协作者"全是写死的演示数据，外壳里的真数据没人读出来。
            $crate::ipc::collaborators,
            // G-79（第 75 轮）：把外部锚另存一份到别处 —— 用户点得到的交付入口。
            $crate::ipc::deliver_anchor_copy,
            // G-86 的 ③ 最后一块（第 89 轮）：段落归属的写入入口 ——
            // 没有它，"段落徽章"就没有任何真实数据可显示（只有演示数据）。
            $crate::ipc::build_set_track_owner_op,
        ]
    };
}

/// 构造一条**最小合法 op** 的 JSON 文本（前端与测试构造 op 时用）。
///
/// 提供它不是为了"方便"，而是因为 opId 必须由持有逻辑时钟的那一端分配 ——
/// 前端**不该**自己拼 `id`。走这个命令，`id` 由外壳生成。
#[tauri::command]
pub fn build_insert_op(
    state: SharedShell<'_>,
    clip_id: String,
    track_id: String,
    asset_id: String,
    source_in_us: i64,
    source_out_us: i64,
) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    let clip = draftlink_model::Clip {
        clip_id,
        track_id,
        asset_id,
        source_in: draftlink_model::Rational::micros(source_in_us),
        source_out: draftlink_model::Rational::micros(source_out_us),
        anchor: draftlink_model::Anchor::tail(),
        order_clock: None,
        start: draftlink_model::Rational::ZERO,
        cut_clock: None,
        place_clock: None,
        properties: Vec::new(),
        tombstone: None,
    };
    let op = shell
        .build_local(Operation::InsertClip(Box::new(
            draftlink_model::InsertClipOp {
                clip,
                anchor: draftlink_model::Anchor::tail(),
                on_anchor_deleted: draftlink_model::DeletePolicy::Recycle,
            },
        )))
        .map_err(|e| e.to_string())?;
    Ok(draftlink_sync::op_json::op_to_text(&op))
}

/// `build_move_op`：构造一条移动 op（同样由外壳分配 opId）。
///
/// # 参数是"二选一"的（G-99；第 90 轮）
///
/// - 目标轨道是**序列型** ⇒ 传 `anchorClipId`（空串 = 轨道头/尾）+ `anchorBefore`；
/// - 目标轨道是**时间型** ⇒ 传 `toStartUs`（整数微秒）。
///
/// 混用会被外壳**拒绝**并给出可操作理由（见 `ShellState::build_place_clip_op`）——
/// 静默忽略一半参数会让"我给的落点"与"实际落点"不一致，而那种缺陷没有任何报错。
#[tauri::command]
pub fn build_move_op(
    state: SharedShell<'_>,
    clip_id: String,
    to_track_id: String,
    to_start_us: Option<i64>,
    anchor_clip_id: Option<String>,
    anchor_before: Option<bool>,
) -> IpcResult<String> {
    let anchor = match (anchor_clip_id, anchor_before) {
        // 空串 = 轨道端点（与 proto 同一条约定）：`before` 决定头/尾。
        (Some(clip_id), before) => {
            let before = before.unwrap_or(false);
            if clip_id.is_empty() {
                if before {
                    Some(draftlink_model::Anchor::head())
                } else {
                    Some(draftlink_model::Anchor::tail())
                }
            } else if before {
                Some(draftlink_model::Anchor::before_clip(clip_id))
            } else {
                Some(draftlink_model::Anchor::after_clip(clip_id))
            }
        }
        (None, _) => None,
    };
    let mut shell = lock(&state)?;
    let op = shell
        .build_place_clip_op(&clip_id, &to_track_id, to_start_us, anchor)
        .map_err(|e| e.to_string())?;
    Ok(draftlink_sync::op_json::op_to_text(&op))
}

/// `build_set_track_owner_op`：设置/清除一条轨道的**段落归属**（段落徽章的数据来源）。
///
/// 与其它 `build_*` 命令同一个形状：只**构造** op（opId 与逻辑时钟由外壳分配），
/// 应用由前端随后调 `apply_op` 完成。`owner_hint` 可省略 / `null` / 空串 ⇒ 清除归属。
#[tauri::command]
pub fn build_set_track_owner_op(
    state: SharedShell<'_>,
    track_id: String,
    owner_hint: Option<String>,
) -> IpcResult<String> {
    let mut shell = lock(&state)?;
    let op = shell
        .build_set_track_owner_op(&track_id, owner_hint)
        .map_err(|e| e.to_string())?;
    Ok(draftlink_sync::op_json::op_to_text(&op))
}

// ---------------------------------------------------------------------------
// 判据：**两份命令清单必须一一对应**（B-75）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    /// 本文件**自己的源码**。
    ///
    /// 为什么读源码而不是"导出两份清单再比"：那两份清单就是这里的源码本身 ——
    /// 一个宏里的手写列表 + 一堆属性标注。要让"它们相等"成为判据，只能读源码。
    const SOURCE: &str = include_str!("ipc.rs");

    /// 声明了命令属性的函数名（按出现顺序）。
    fn declared_commands(source: &str) -> Vec<String> {
        let lines: Vec<&str> = source.lines().collect();
        let mut found = Vec::new();
        for (position, line) in lines.iter().enumerate() {
            if line.trim() != "#[tauri::command]" {
                continue;
            }
            // 属性与 `pub fn` 之间允许有别的属性/注释 ⇒ 往后找有限行数。
            for candidate in lines.iter().skip(position.saturating_add(1)).take(6) {
                let trimmed = candidate.trim();
                if let Some(rest) = trimmed.strip_prefix("pub fn ") {
                    let name = rest.split(['(', '<', ' ']).next().unwrap_or("").trim();
                    if !name.is_empty() {
                        found.push(name.to_string());
                    }
                    break;
                }
            }
        }
        found
    }

    /// 宏里注册的命令名（按出现顺序）。
    fn registered_commands(source: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut inside = false;
        for line in source.lines() {
            let trimmed = line.trim();
            if !inside {
                if trimmed.contains("tauri::generate_handler![") {
                    inside = true;
                }
                continue;
            }
            if trimmed.starts_with(']') {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix("$crate::ipc::") {
                let name = rest.trim_end_matches(',').trim();
                if !name.is_empty() {
                    found.push(name.to_string());
                }
            }
        }
        found
    }

    /// **两条清单必须一一对应**（B-75 的回归判据）。
    ///
    /// 它守的是一件**编译期不保证**的事：`#[tauri::command]` 加在未注册的函数上照样编译通过，
    /// 而前端拿到的是 "command not found"（读起来像前端写错了）。
    #[test]
    fn every_tauri_command_is_registered_in_the_handler() {
        let declared = declared_commands(SOURCE);
        let registered = registered_commands(SOURCE);
        // 夹具自检：解析器必须真的读到了东西（否则"相等"毫无意义）。
        assert!(
            declared.len() >= 25,
            "只解析到 {} 条命令声明 —— 解析器可能坏了（B-75 之后应当 ≥ 25）",
            declared.len()
        );
        assert!(!registered.is_empty(), "注册清单一条都没解析到");
        let missing: Vec<&String> = declared
            .iter()
            .filter(|name| !registered.contains(name))
            .collect();
        let extra: Vec<&String> = registered
            .iter()
            .filter(|name| !declared.contains(name))
            .collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "命令清单与实现必须一一对应：\n声明了但**没注册** = {missing:?}\n注册了但没有实现 = {extra:?}\n\
             （B-75：这件事没有编译期保证，只能由判据守 —— 见 known-gaps.md）"
        );
    }

    /// **判据自检**：从注册清单里删掉一条，上面那条判据必须看得出来。
    ///
    /// 一个"永远通过"的检查比没有检查更糟 —— 它会让"清单已经对齐了"变成错觉。
    #[test]
    fn the_checker_notices_a_missing_registration() {
        let mutated = SOURCE.replace("            $crate::ipc::open_journal,\n", "");
        assert_ne!(mutated, SOURCE, "夹具自检：这一改必须真的改了源码文本");
        let declared = declared_commands(&mutated);
        let registered = registered_commands(&mutated);
        assert!(
            declared.iter().any(|name| !registered.contains(name)),
            "少注册一条命令必须被发现（否则那条判据没有牙齿）"
        );
    }
}
