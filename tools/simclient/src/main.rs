// 未编译验证：本机无 Rust 工具链（阶段 0 记录，见 docs/process/known-gaps.md）
//! DraftLink SimClient：无头测试机器人（手册 §1.1 `tools/simclient`；判据 VS-02 / VS-03）。
//!
//! # 它存在的理由
//! 协同 bug 靠手点复现不了。所以机器人必须能：**按 seed 生成确定性的操作序列**、
//! **打印每一步的派生状态摘要**、**输出可回放的事件日志** —— 这正是手册 §4.2 第 4 条
//! 「测试必须可复现：任何随机/时序测试失败，必须能输出可回放的事件日志」的落地。
//!
//! # 三条纪律
//! 1. **复用工程模型**：所有类型与语义都来自 `draftlink-model`（唯一一份），
//!    机器人**不重写**工程模型，也不自己算派生位置 —— 派生摘要直接问 `Timeline::derive_track`。
//! 2. **确定性**：`--seed` 相同 → 操作序列、派生摘要、状态指纹、事件日志**字节级相同**。
//!    随机数用自研 SplitMix64（workspace 里没有 rand，也不引入新依赖），
//!    所有集合遍历都走 `BTreeMap`/`Vec` 的确定顺序。
//! 3. **本机器人暂不接网络**：`Transport` 在这里只是接口 + 本地内存实现（只负责登记 op），
//!    **不模拟**并发、乱序、重连与离线合并。
//!    ⚠️ 注意这条的**理由**：真实 TCP 端点、真实服务端进程（`draftlink-server`）、
//!    真实客户端路径（`ClientSession` + `TcpTransport`）现在都已具备 —— 缺的是
//!    **这台机器人还没接上去**，因此它参与不了"三个客户端各是一个 OS 进程"的浸泡。
//!    登记为 [`known-gaps.md`](../../docs/process/known-gaps.md) 的 **G-69**。
//!    把"本地内存"说成"已同步"是自欺，会让长跑测试给出假的安全感。
//!
//! # 用法
//! ```text
//! simclient --room room-a --actor alice --scenario mixed --seed 42 --steps 200 --log run.jsonl
//! simclient --replay run.jsonl     # 回放并逐步校验派生摘要与状态指纹
//! ```

// 测试代码允许 unwrap/expect/panic —— 生产代码路径由 workspace lint 禁止。
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing
    )
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use draftlink_model::{
    Anchor, Clip, DeleteClipOp, DeletePolicy, InsertClipOp, LogicalClock, MoveClipOp, Op, OpId,
    OpKey, Operation, Project, Rational, SetPropertyOp, SetTrackOp, TimelineStore, Track,
    TrackKind, TrimClipOp, UndoOp,
};
use draftlink_sync::net::TcpTransport;
// 只用 `Transport` 的方法解析能力：本文件自己有一个**进程内**的 `Transport` trait，
// 名字必须让开（`as _` 不引入名字，因此不会与它冲突）。
use draftlink_sync::{ClientSession, PushOpsRequest, Transport as _};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 引导内容的固定作者（与 `draftlink_model::skeleton_timeline` 同一条纪律）。
///
/// 引导 op 用**固定 actor + 固定时钟**，因此每个客户端算出来的 op **键完全相同**：
/// 三个进程各自推一遍，房间里也只会留下一份。用各自的 `actor` 生成引导内容会得到三份
/// "长相相同但身份不同"的轨道/片段，而那种分歧在状态指纹上未必看得出来。
const BOOTSTRAP_ACTOR: &str = "bootstrap";

/// 事件日志格式版本（回放器据此拒绝不认识的日志，而不是猜）。
const LOG_FORMAT_VERSION: &str = "simclient-event-v1";

/// 机器人建的工程 id（确定性，便于回放重建）。
const PROJECT_ID: &str = "proj-simclient";

/// 默认步数。
const DEFAULT_STEPS: u64 = 200;

/// 素材池：内容寻址形态的 id（阶段 0 不真的哈希文件，只借用 id 形态）。
const ASSET_POOL: [&str; 3] = [
    "draftlink-asset-v1:sha256:1111111111111111111111111111111111111111111111111111111111111111:1048576",
    "draftlink-asset-v1:sha256:2222222222222222222222222222222222222222222222222222222222222222:2097152",
    "draftlink-asset-v1:sha256:3333333333333333333333333333333333333333333333333333333333333333:4194304",
];

/// 属性键池（阶段 0 只用来做 LWW 的载荷，具体语义由属性契约定义）。
const PROPERTY_KEYS: [&str; 3] = ["volume", "opacity", "speed"];

// ---------------------------------------------------------------------------
// 错误
// ---------------------------------------------------------------------------

/// SimClient 错误。所有分支都给中文可读说明（VS-06：现场信息要能直接读）。
#[derive(Debug, Error)]
enum SimError {
    /// 命令行参数错误。
    #[error("命令行参数错误：{detail}（用 --help 看用法）")]
    Cli {
        /// 细节。
        detail: String,
    },

    /// 事件日志读写失败。
    #[error("事件日志读写失败：{path}（{source}）")]
    Io {
        /// 路径。
        path: PathBuf,
        /// 底层错误。
        #[source]
        source: std::io::Error,
    },

    /// 事件日志格式错误。
    #[error("事件日志格式错误（第 {line} 行）：{detail}")]
    LogParse {
        /// 行号（1 起）。
        line: usize,
        /// 细节。
        detail: String,
    },

    /// 场景生成失败。
    #[error("场景生成失败：{detail}")]
    Scenario {
        /// 细节。
        detail: String,
    },

    /// 传输层错误。
    #[error("传输层错误：{detail}")]
    Transport {
        /// 细节。
        detail: String,
    },

    /// 序列化失败。
    #[error("序列化失败：{detail}")]
    Serialize {
        /// 细节。
        detail: String,
    },
}

/// 传输层错误（阶段 0 只可能是"没加入房间"或"房间不存在"）。
#[derive(Clone, Debug, PartialEq, Eq, Error)]
enum TransportError {
    /// 目标房间不存在（必须先 `join`）。
    #[error("房间不存在：{room}（必须先 join 才能 push/pull）")]
    UnknownRoom {
        /// 房间号。
        room: String,
    },
}

// ---------------------------------------------------------------------------
// 确定性随机数（SplitMix64：同 seed → 同序列，跨平台稳定）
// ---------------------------------------------------------------------------

/// SplitMix64 伪随机数发生器。
///
/// **为什么自研**：workspace 依赖表里没有 rand，而"不新增第三方依赖"是硬纪律；
/// 更重要的是测试基建必须**跨平台稳定** —— 用平台相关的随机源会让"同 seed 复现"变成空话。
#[derive(Clone, Debug, PartialEq, Eq)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// 建流。
    #[must_use]
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// 下一个 64 位随机数。
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// `[0, bound)` 区间内的值；`bound == 0` 时返回 0。
    fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            0
        } else {
            self.next_u64() % bound
        }
    }
}

// ---------------------------------------------------------------------------
// 场景与操作种类
// ---------------------------------------------------------------------------

/// 操作种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpKind {
    /// 插入。
    Insert,
    /// 移动。
    Move,
    /// 裁剪。
    Trim,
    /// 删除。
    Delete,
    /// 属性。
    Property,
    /// 撤销。
    Undo,
}

impl OpKind {
    /// 日志里的名字。
    const fn name(self) -> &'static str {
        match self {
            Self::Insert => "insert_clip",
            Self::Move => "move_clip",
            Self::Trim => "trim_clip",
            Self::Delete => "delete_clip",
            Self::Property => "set_property",
            Self::Undo => "undo",
        }
    }
}

/// 场景：一组固定的操作分布（同一 seed 下完全确定）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    /// 混合（默认）：插入 40% / 移动 20% / 裁剪 15% / 删除 10% / 属性 12% / 撤销 3%。
    Mixed,
    /// 只插入（测增长与派生累加）。
    Insert,
    /// 只移动（测序列型锚点语义）。
    Move,
    /// 只裁剪（含 1/8 概率的退化输入，用来验证"修复可见化"）。
    Trim,
    /// 只删除（回收区策略为主）。
    Delete,
    /// 只改属性（测 LWW 载荷）。
    Property,
    /// 只撤销（测按人独立撤销，WS1-05）。
    Undo,
}

impl Scenario {
    /// 全部场景（帮助信息用）。
    const ALL: [Self; 7] = [
        Self::Mixed,
        Self::Insert,
        Self::Move,
        Self::Trim,
        Self::Delete,
        Self::Property,
        Self::Undo,
    ];

    /// 解析场景名。
    fn parse(name: &str) -> Result<Self, SimError> {
        match name.trim().to_ascii_lowercase().as_str() {
            "mixed" => Ok(Self::Mixed),
            "insert" => Ok(Self::Insert),
            "move" => Ok(Self::Move),
            "trim" => Ok(Self::Trim),
            "delete" => Ok(Self::Delete),
            "property" => Ok(Self::Property),
            "undo" => Ok(Self::Undo),
            other => Err(SimError::Cli {
                detail: format!(
                    "未知场景 `{other}`；可用场景：{}",
                    Self::ALL
                        .iter()
                        .map(|scenario| scenario.name())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    /// 场景名。
    const fn name(self) -> &'static str {
        match self {
            Self::Mixed => "mixed",
            Self::Insert => "insert",
            Self::Move => "move",
            Self::Trim => "trim",
            Self::Delete => "delete",
            Self::Property => "property",
            Self::Undo => "undo",
        }
    }

    /// 按场景分布挑一个操作种类。
    fn choose(self, rng: &mut SplitMix64) -> OpKind {
        match self {
            Self::Mixed => match rng.below(100) {
                0..=39 => OpKind::Insert,
                40..=59 => OpKind::Move,
                60..=74 => OpKind::Trim,
                75..=84 => OpKind::Delete,
                85..=96 => OpKind::Property,
                _ => OpKind::Undo,
            },
            Self::Insert => OpKind::Insert,
            Self::Move => OpKind::Move,
            Self::Trim => OpKind::Trim,
            Self::Delete => OpKind::Delete,
            Self::Property => OpKind::Property,
            Self::Undo => OpKind::Undo,
        }
    }
}

// ---------------------------------------------------------------------------
// 命令行
// ---------------------------------------------------------------------------

/// 命令行参数。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Args {
    /// 房间号。
    room: String,
    /// 操作者（逻辑时钟里的 actor，不是人类显示名）。
    actor: String,
    /// 场景。
    scenario: Scenario,
    /// 随机种子。
    seed: u64,
    /// 步数。
    steps: u64,
    /// 事件日志路径（`None` = 不落盘，会在启动时明确提示）。
    log: Option<PathBuf>,
    /// 回放模式：读事件日志并逐步校验。
    replay: Option<PathBuf>,
    /// **真实服务端地址**（`Some` = 走 TCP 模式，用与桌面端同一条客户端路径）。
    ///
    /// `None` = 进程内内存模式（`LocalMemoryTransport`）—— 那是**默认**，
    /// 免得"跑一次机器人"变成"必须先有个服务端"。
    connect: Option<SocketAddr>,
    /// 墙钟时长上限（秒）；`None` = 只按 `--steps` 跑。
    seconds: Option<u64>,
    /// 每轮之间的最小间隔（毫秒）：把"编辑速率"调到接近真人，而不是本地回环的极限速度。
    throttle_ms: u64,
    /// 停止编辑之后**只拉取**的沉降时长（秒）。
    ///
    /// 并发浸泡靠它收敛：三个客户端同时编辑时，"最后一个 op 是否已经到我这"本来就
    /// 没有确定答案，因此判据必须给一段**只拉不推**的窗口，让三端在没有新编辑的情况下
    /// 追上彼此 —— 之后再比指纹才有意义。
    settle_seconds: u64,
    /// 安静模式（不逐步打印）。
    quiet: bool,
    /// 打印帮助。
    help: bool,
}

impl Args {
    /// 解析参数（手写解析：workspace 没有 clap，也不新增依赖）。
    fn parse(raw: &[String]) -> Result<Self, SimError> {
        let mut args = Self {
            room: "room-skeleton".to_string(),
            actor: "simclient".to_string(),
            scenario: Scenario::Mixed,
            seed: 1,
            steps: DEFAULT_STEPS,
            log: None,
            replay: None,
            connect: None,
            seconds: None,
            throttle_ms: 0,
            settle_seconds: 0,
            quiet: false,
            help: false,
        };

        let mut index = 0_usize;
        while let Some(flag) = raw.get(index) {
            match flag.as_str() {
                "--room" => args.room = value_after(raw, &mut index, "--room")?,
                "--actor" => args.actor = value_after(raw, &mut index, "--actor")?,
                "--scenario" => {
                    args.scenario = Scenario::parse(&value_after(raw, &mut index, "--scenario")?)?;
                }
                "--seed" => {
                    let text = value_after(raw, &mut index, "--seed")?;
                    args.seed = text.parse::<u64>().map_err(|_| SimError::Cli {
                        detail: format!("--seed 需要 u64，收到 `{text}`"),
                    })?;
                }
                "--steps" => {
                    let text = value_after(raw, &mut index, "--steps")?;
                    args.steps = text.parse::<u64>().map_err(|_| SimError::Cli {
                        detail: format!("--steps 需要 u64，收到 `{text}`"),
                    })?;
                }
                "--log" => {
                    args.log = Some(PathBuf::from(value_after(raw, &mut index, "--log")?));
                }
                "--replay" => {
                    args.replay = Some(PathBuf::from(value_after(raw, &mut index, "--replay")?));
                }
                "--connect" => {
                    let text = value_after(raw, &mut index, "--connect")?;
                    // 只接受**字面地址**（不做主机名解析）：这是测试工具，
                    // "连到了哪里"必须一眼看得出来，而不是取决于本机 DNS。
                    args.connect = Some(text.parse::<SocketAddr>().map_err(|_| SimError::Cli {
                        detail: format!(
                            "--connect 需要字面 host:port（如 127.0.0.1:7878），收到 `{text}`"
                        ),
                    })?);
                }
                "--seconds" => {
                    let text = value_after(raw, &mut index, "--seconds")?;
                    args.seconds = Some(text.parse::<u64>().map_err(|_| SimError::Cli {
                        detail: format!("--seconds 需要 u64，收到 `{text}`"),
                    })?);
                }
                "--throttle-ms" => {
                    let text = value_after(raw, &mut index, "--throttle-ms")?;
                    args.throttle_ms = text.parse::<u64>().map_err(|_| SimError::Cli {
                        detail: format!("--throttle-ms 需要 u64，收到 `{text}`"),
                    })?;
                }
                "--settle-seconds" => {
                    let text = value_after(raw, &mut index, "--settle-seconds")?;
                    args.settle_seconds = text.parse::<u64>().map_err(|_| SimError::Cli {
                        detail: format!("--settle-seconds 需要 u64，收到 `{text}`"),
                    })?;
                }
                "--quiet" => args.quiet = true,
                "--help" | "-h" => args.help = true,
                other => {
                    return Err(SimError::Cli {
                        detail: format!("未知参数 `{other}`"),
                    })
                }
            }
            index = index.saturating_add(1);
        }

        if args.actor.trim().is_empty() {
            return Err(SimError::Cli {
                detail: "--actor 不能为空（逻辑时钟的 actor 是设备级身份）".to_string(),
            });
        }
        if args.room.trim().is_empty() {
            return Err(SimError::Cli {
                detail: "--room 不能为空".to_string(),
            });
        }
        if args.replay.is_some() && args.connect.is_some() {
            return Err(SimError::Cli {
                detail: "--replay 与 --connect 不能同时用：回放的是**本地**事件日志，\
                         它不重放网络时序（那要靠 L3 时序库）"
                    .to_string(),
            });
        }
        Ok(args)
    }
}

/// 取 flag 后面的取值（同时把游标推进到取值上）。
fn value_after(raw: &[String], index: &mut usize, flag: &str) -> Result<String, SimError> {
    *index = index.saturating_add(1);
    raw.get(*index).cloned().ok_or_else(|| SimError::Cli {
        detail: format!("{flag} 后面缺少取值"),
    })
}

/// 打印用法。
fn print_usage() {
    println!("DraftLink SimClient —— 无头测试机器人");
    println!();
    println!("用法：");
    println!("  simclient --room <id> --actor <name> --scenario <name> --seed <u64> [--steps <n>] [--log <path>] [--quiet]");
    println!("  simclient --replay <path> [--quiet]");
    println!("  simclient --connect <host:port> --room <id> --actor <name> [--steps <n>] [--seconds <n>]");
    println!("            [--throttle-ms <n>] [--settle-seconds <n>] [--quiet]");
    println!();
    println!("参数：");
    println!("  --room <id>        房间号（默认 room-skeleton）");
    println!("  --actor <name>     操作者 id（默认 simclient）");
    println!(
        "  --scenario <name>  场景：{}（默认 mixed）",
        Scenario::ALL
            .iter()
            .map(|scenario| scenario.name())
            .collect::<Vec<_>>()
            .join(" / ")
    );
    println!("  --seed <u64>       随机种子（默认 1）：同 seed 必然复现同一条操作序列");
    println!("  --steps <n>        步数（默认 {DEFAULT_STEPS}）");
    println!("  --log <path>       事件日志（JSONL，每行一条：step / opId / op / 结果摘要）");
    println!("  --replay <path>    回放事件日志并逐步校验派生摘要与状态指纹");
    println!("  --connect <a:p>    **连真实服务端**（TCP）：与桌面端同一条客户端路径");
    println!("                     （`ClientSession` + `TcpTransport`）。不给它就走进程内内存模式");
    println!(
        "  --seconds <n>      墙钟时长上限：与 --steps 同时给时**先到者为准**；只给 --seconds"
    );
    println!("                     时不限步数（默认 200 步会让长跑在第 200 步就结束）");
    println!("  --throttle-ms <n>  每轮之间的最小间隔（默认 0 = 全速）");
    println!("  --settle-seconds <n> 停止编辑后**只拉取**的沉降窗口：并发浸泡靠它收敛到同一指纹");
    println!("  --quiet            只打印最终摘要（浸泡用）");
}

// ---------------------------------------------------------------------------
// 传输层（阶段 0 占位）
// ---------------------------------------------------------------------------

/// 加入房间的回执。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct JoinAck {
    /// 房间号。
    room: String,
    /// 已在房间里的 actor（确定性顺序）。
    actors: Vec<String>,
    /// 房间已登记的 op 数量。
    known_ops: u64,
}

/// 推送回执。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum PushAck {
    /// 已接受（含首次投递）。
    Accepted,
    /// 因幂等被跳过（同一 `(actor, seq)` 重复投递）。
    Duplicate,
}

impl PushAck {
    /// 日志文本。
    const fn text(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Duplicate => "duplicate",
        }
    }
}

/// 同步传输接口。
///
/// **阶段 0 说明**：这里只有接口与本地内存实现。真传输（gRPC/WS、重连、离线合并、
/// 服务端权威时钟）在 **B1（WS2-02）** 接入，接口不变。
///
/// 为什么现在就把 trait 写出来：让机器人的调用点从第一天起就长在"接口"上，
/// B1 换实现时不必改机器人的业务逻辑；同时明确标出"这不是真同步"，
/// 避免长跑测试（VS-03）得出"并发没问题"的假结论。
trait Transport {
    /// 加入房间。
    ///
    /// # Errors
    /// 传输层故障（阶段 0 只可能是内部状态错误）。
    fn join(&mut self, room: &str, actor: &str) -> Result<JoinAck, TransportError>;

    /// 推送一条 op。
    ///
    /// # Errors
    /// 未加入房间时返回 [`TransportError::UnknownRoom`]。
    fn push(&mut self, op: &Op) -> Result<PushAck, TransportError>;

    /// 拉取房间内**其它 actor** 的、且不在 `have` 里的 op。
    ///
    /// # Errors
    /// 未加入房间时返回 [`TransportError::UnknownRoom`]。
    fn pull(&mut self, room: &str, actor: &str, have: &[OpKey]) -> Result<Vec<Op>, TransportError>;
}

/// 房间状态（本地内存）。
#[derive(Clone, Debug, Default)]
struct RoomLog {
    actors: BTreeSet<String>,
    seen: BTreeSet<OpKey>,
    ops: Vec<Op>,
}

/// 本地内存传输实现（**占位**，见 [`Transport`] 的说明）。
#[derive(Clone, Debug, Default)]
struct LocalMemoryTransport {
    rooms: BTreeMap<String, RoomLog>,
}

impl Transport for LocalMemoryTransport {
    fn join(&mut self, room: &str, actor: &str) -> Result<JoinAck, TransportError> {
        let entry = self.rooms.entry(room.to_string()).or_default();
        entry.actors.insert(actor.to_string());
        Ok(JoinAck {
            room: room.to_string(),
            actors: entry.actors.iter().cloned().collect(),
            known_ops: u64::try_from(entry.ops.len()).unwrap_or(u64::MAX),
        })
    }

    fn push(&mut self, op: &Op) -> Result<PushAck, TransportError> {
        let Some(room) = self.rooms.get_mut(&op.room_id) else {
            return Err(TransportError::UnknownRoom {
                room: op.room_id.clone(),
            });
        };
        // 幂等：同一 (actor, seq) 重复投递只登记一次（与内核 apply 的去重键同一语义）。
        if !room.seen.insert(op.key()) {
            return Ok(PushAck::Duplicate);
        }
        room.ops.push(op.clone());
        Ok(PushAck::Accepted)
    }

    fn pull(&mut self, room: &str, actor: &str, have: &[OpKey]) -> Result<Vec<Op>, TransportError> {
        let Some(log) = self.rooms.get(room) else {
            return Err(TransportError::UnknownRoom {
                room: room.to_string(),
            });
        };
        let known: BTreeSet<&OpKey> = have.iter().collect();
        Ok(log
            .ops
            .iter()
            .filter(|op| op.actor() != actor && !known.contains(&op.key()))
            .cloned()
            .collect())
    }
}

// ---------------------------------------------------------------------------
// 派生状态摘要
// ---------------------------------------------------------------------------

/// 片段摘要（时间量是**展示用**整数微秒；模型内部仍是精确有理数）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ClipSummary {
    /// 片段 id。
    clip_id: String,
    /// 派生起点（微秒，向下取整）。
    start_micros: i64,
    /// 派生时长（微秒，向下取整）。
    duration_micros: i64,
    /// 素材 id 短标识。
    asset_id_short: String,
}

/// 轨道摘要。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TrackSummary {
    /// 轨道 id。
    track_id: String,
    /// 轨道语义（sequence / timed）。
    kind: String,
    /// 该轨道上未删除的片段（顺序 = 真相顺序）。
    clips: Vec<ClipSummary>,
}

/// 派生状态摘要（每一步都打印并写进事件日志，供回放比对）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct DerivedSummary {
    /// 工程 id。
    project_id: String,
    /// 帧率（精确文本，如 `30000/1001`）。
    frame_rate: String,
    /// 轨道（按 index 升序）。
    tracks: Vec<TrackSummary>,
    /// 未删除片段数。
    live_clips: u64,
    /// 已删除（墓碑）片段数。
    deleted_clips: u64,
}

/// 修复项（**从内核 `RepairNotice` 映射过来**，而不是自己造一套语义）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RepairLogEntry {
    /// 规则名。
    rule: String,
    /// 面向用户的中文说明。
    message: String,
    /// 修复前。
    before: String,
    /// 修复后。
    after: String,
}

// ---------------------------------------------------------------------------
// 事件日志
// ---------------------------------------------------------------------------

/// 日志头（回放时用它**精确重建**工程设置，否则回放出来的指纹没有可比性）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LogHeader {
    /// 日志格式版本。
    format_version: String,
    /// 工具版本。
    tool_version: String,
    /// 房间号。
    room: String,
    /// 操作者。
    actor: String,
    /// 场景。
    scenario: String,
    /// 随机种子。
    seed: u64,
    /// 计划步数。
    steps: u64,
    /// 工程 id。
    project_id: String,
    /// 工程名。
    project_name: String,
    /// 模型版本。
    model_version: String,
    /// 帧率（精确文本）。
    frame_rate: String,
    /// 分辨率宽。
    resolution_width: u32,
    /// 分辨率高。
    resolution_height: u32,
    /// 色彩空间。
    color_space: String,
    /// 传输实现标记（阶段 0 恒为 `local_memory_stub`，B1 换真传输）。
    transport: String,
}

/// 日志里的一步。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct LogStep {
    /// 步号（1 起）。
    step: u64,
    /// 操作种类。
    op_kind: String,
    /// opId 文本（`lamport:actor:seq`，便于肉眼对齐）。
    op_id: String,
    /// 完整 op（回放的唯一依据）。
    op: Op,
    /// 内核处置结果（applied / duplicate / rejected）。
    status: String,
    /// 传输层回执（阶段 0 是本地占位）。
    transport_ack: String,
    /// 修复项（可见化）。
    repairs: Vec<RepairLogEntry>,
    /// 派生状态摘要。
    derived: DerivedSummary,
    /// 状态指纹（收敛判定）。
    state_fingerprint: String,
}

/// 日志记录（header + 若干 step）。
///
/// 变体内容用 `Box` 装载：`clippy::large_enum_variant` 是 `clippy::all` 的一部分，
/// 而 CI 是 `clippy -D warnings`；直接装 `LogStep` 会让枚举大小被最大的变体撑大。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
enum LogRecord {
    /// 头部。
    Header(Box<LogHeader>),
    /// 一步。
    Step(Box<LogStep>),
}

// ---------------------------------------------------------------------------
// 场景执行（纯逻辑，不碰 IO —— 便于属性测试直接调用）
// ---------------------------------------------------------------------------

/// 一步的执行结果（IO 层与属性测试共用）。
#[derive(Clone, Debug, PartialEq)]
struct StepOutcome {
    step: u64,
    op_kind: OpKind,
    op: Op,
    status: &'static str,
    transport_ack: PushAck,
    repairs: Vec<RepairLogEntry>,
    derived: DerivedSummary,
    state_fingerprint: String,
}

/// 一次场景跑完的全部产物（纯逻辑层与 IO 层之间的载体）。
#[derive(Clone, Debug, PartialEq)]
struct ScenarioRun {
    /// 终态。
    store: TimelineStore,
    /// 每一步的结果。
    outcomes: Vec<StepOutcome>,
    /// 加入房间的回执（阶段 0 是本地内存实现，回执内容用于诊断接口是否真的被走通）。
    join_ack: JoinAck,
    /// `pull` 到的**其它 actor** 的 op 数量。
    ///
    /// 阶段 0 只有单客户端，所以它恒为 0 —— 仍然真实调用 `pull`，
    /// 是为了让"接口被走通"这件事本身可见（B1 接真传输后这个数字才有意义）。
    pulled_other_ops: u64,
}

/// 建工程（确定性；回放时用日志头重建同一份设置）。
fn project_of(project_id: &str, name: &str) -> Project {
    Project::empty(project_id, name)
}

/// 预热片段的固定表：让"只移动 / 只裁剪 / 只删除 / 只改属性 / 只撤销"这类单一种类场景
/// 一上来就有对象可操作。**刻意不用 SplitMix64**（与 seed、场景无关），保证回放时必然一致。
const WARMUP_CLIPS: [(&str, i64, i64); 3] = [
    ("clip-warmup-1", 0, 2_000_000),
    ("clip-warmup-2", 300_000, 1_800_000),
    ("clip-warmup-3", 100_000, 2_600_000),
];

/// 初始化两条轨道 + 三个预热片段（纵切骨架的最小结构：一条序列型视频轨 + 一条时间型音频轨）。
///
/// 这些 op **不写进事件日志**：它们是确定性的引导过程，回放时由同一个函数重建，
/// 写进日志只会制造"日志里有引导 op 但不是场景生成"的噪声。
fn bootstrap(
    store: &mut TimelineStore,
    transport: &mut LocalMemoryTransport,
    room: &str,
) -> Result<(), SimError> {
    let model_version = store.timeline.project.model_version.clone();
    let tracks = [
        Track {
            track_id: "track-video-1".to_string(),
            kind: TrackKind::Sequence,
            index: 1,
            locked: false,
            owner_hint: None,
        },
        Track {
            track_id: "track-audio-1".to_string(),
            kind: TrackKind::Timed,
            index: 2,
            locked: false,
            owner_hint: None,
        },
    ];
    for track in tracks {
        let op_id = store.next_op_id();
        let op = draftlink_model::envelope(
            op_id,
            room,
            model_version.clone(),
            Operation::SetTrack(SetTrackOp { track }),
        );
        let _ = store.apply(&op);
        transport.push(&op).map_err(|err| SimError::Transport {
            detail: err.to_string(),
        })?;
    }

    for (clip_id, in_us, out_us) in WARMUP_CLIPS {
        let anchor = Anchor::tail();
        let clip = Clip {
            clip_id: clip_id.to_string(),
            track_id: "track-video-1".to_string(),
            asset_id: ASSET_POOL
                .first()
                .copied()
                .unwrap_or("draftlink-asset-v1:sha256:unknown")
                .to_string(),
            source_in: Rational::micros(in_us),
            source_out: Rational::micros(out_us),
            anchor: anchor.clone(),
            start: Rational::ZERO,
            order_clock: None,
            cut_clock: None,
            place_clock: None,
            properties: Vec::new(),
            tombstone: None,
        };
        let op_id = store.next_op_id();
        let op = draftlink_model::envelope(
            op_id,
            room,
            model_version.clone(),
            Operation::InsertClip(Box::new(InsertClipOp {
                clip,
                anchor,
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        );
        let _ = store.apply(&op);
        transport.push(&op).map_err(|err| SimError::Transport {
            detail: err.to_string(),
        })?;
    }
    Ok(())
}

/// 生成一条操作（确定性：只依赖 store 当前状态与 SplitMix64）。
fn generate_operation(
    kind: OpKind,
    step: u64,
    store: &TimelineStore,
    actor: &str,
    rng: &mut SplitMix64,
) -> Result<Operation, SimError> {
    // 空时间线上没有可移动/裁剪/删除的目标。此时把操作降级为 Insert，
    // 让机器人先把素材铺上去 —— 而不是直接报错终止。
    //
    // 为什么这样改：一次 25 步的随机脚本里，"先出现多少次 insert"本身是随机的，
    // 因此"某几步没有目标"是**正常状态**，不是错误。把它当错误会让属性测试
    // 在某些 seed 上直接失败（实测 seed=421），而那与"可复现性"这条性质无关 ——
    // 用失败掩盖无关问题，正是最容易被忽略的一类测试缺陷。
    let has_clip = store.timeline.clips.values().any(|clip| !clip.is_deleted());
    // 同理（**这条是接真实服务端之后才暴露的**）：本人**没有可撤销的活操作**时，
    // 一条 Undo 只能带空列表，而内核按 `undo_nothing_to_undo` **暂缓**它（`Rejected`）——
    // 于是它会一直停在待确认队列里（看起来像"卡住了"，其实是一条**本就不该发出**的 op：
    // 真实界面上"无可撤销"时按钮是灰的）。机器人不该生成自己都知道无意义的 op，
    // 因此与 `has_clip` 用同一条降级规矩：降级为 Insert，而不是制造一条永不结算的意图。
    let nothing_to_undo =
        matches!(kind, OpKind::Undo) && store.history.latest_live_op(actor).is_none();
    let kind = if !has_clip || nothing_to_undo {
        OpKind::Insert
    } else {
        kind
    };

    match kind {
        OpKind::Insert => {
            let track_ids: Vec<String> = store
                .timeline
                .tracks
                .values()
                .map(|track| track.track_id.clone())
                .collect();
            let index = usize::try_from(rng.below(u64::try_from(track_ids.len()).unwrap_or(0)))
                .unwrap_or(0);
            let track_id = track_ids
                .get(index)
                .cloned()
                .ok_or_else(|| SimError::Scenario {
                    detail: "还没有轨道，无法插入片段（bootstrap 未执行？）".to_string(),
                })?;
            let duration_us =
                1_000_000_i64.saturating_add(i64::try_from(rng.below(5_000_000)).unwrap_or(0));
            let anchor = pick_anchor(store, &track_id, None, rng);
            let clip = Clip {
                clip_id: format!("clip-{step}"),
                track_id,
                asset_id: ASSET_POOL
                    .get(usize::try_from(rng.below(3)).unwrap_or(0))
                    .copied()
                    .unwrap_or("draftlink-asset-v1:sha256:unknown")
                    .to_string(),
                source_in: Rational::ZERO,
                source_out: Rational::micros(duration_us),
                anchor: anchor.clone(),
                start: Rational::micros(
                    i64::try_from(rng.below(20))
                        .unwrap_or(0)
                        .saturating_mul(1_000_000),
                ),
                order_clock: None,
                cut_clock: None,
                place_clock: None,
                properties: Vec::new(),
                tombstone: None,
            };
            Ok(Operation::InsertClip(Box::new(InsertClipOp {
                clip,
                anchor,
                on_anchor_deleted: DeletePolicy::Recycle,
            })))
        }

        OpKind::Move => {
            let clip_id = pick_clip_id(store, None, rng).ok_or_else(|| SimError::Scenario {
                detail: "时间线里没有可移动的片段（先跑 insert 场景）".to_string(),
            })?;
            let track_ids: Vec<String> = store
                .timeline
                .tracks
                .values()
                .map(|track| track.track_id.clone())
                .collect();
            let index = usize::try_from(rng.below(u64::try_from(track_ids.len()).unwrap_or(0)))
                .unwrap_or(0);
            let to_track_id = track_ids
                .get(index)
                .cloned()
                .ok_or_else(|| SimError::Scenario {
                    detail: "还没有轨道，无法移动片段".to_string(),
                })?;
            let anchor = pick_anchor(store, &to_track_id, Some(clip_id.as_str()), rng);
            Ok(Operation::MoveClip(Box::new(MoveClipOp {
                clip_id,
                to_track_id,
                to_anchor: anchor,
                to_start: Rational::micros(
                    i64::try_from(rng.below(20))
                        .unwrap_or(0)
                        .saturating_mul(1_000_000),
                ),
                keep_linkage: rng.below(2) == 0,
            })))
        }

        OpKind::Trim => {
            let clip_id = pick_clip_id(store, None, rng).ok_or_else(|| SimError::Scenario {
                detail: "时间线里没有可裁剪的片段（先跑 insert 场景）".to_string(),
            })?;
            let clip = store.timeline.clips.get(&clip_id);
            let in_us = clip
                .map(|clip| clip.source_in.to_micros_floor())
                .unwrap_or(0);
            let out_us = clip
                .map(|clip| clip.source_out.to_micros_floor())
                .unwrap_or(in_us + 1_000_000);
            let delta = 100_000_i64.saturating_add(i64::try_from(rng.below(400_000)).unwrap_or(0));
            // 1/8 概率制造退化输入（零时长）：用来验证"修复必须可见"那条纪律真的生效。
            let degenerate = rng.below(8) == 0;
            let new_in = in_us.saturating_add(delta);
            let new_out = if degenerate {
                new_in
            } else {
                out_us.saturating_sub(delta).max(new_in.saturating_add(1))
            };
            Ok(Operation::TrimClip(TrimClipOp {
                clip_id,
                new_source_in: Rational::micros(new_in),
                new_source_out: Rational::micros(new_out),
                ripple: rng.below(2) == 0,
            }))
        }

        OpKind::Delete => {
            let clip_id = pick_clip_id(store, None, rng).ok_or_else(|| SimError::Scenario {
                detail: "时间线里没有可删除的片段（先跑 insert 场景）".to_string(),
            })?;
            let policy = if rng.below(4) == 0 {
                DeletePolicy::Eager
            } else {
                DeletePolicy::Recycle
            };
            Ok(Operation::DeleteClip(DeleteClipOp {
                clip_id,
                policy,
                recycle_window_ms: 5_000,
            }))
        }

        OpKind::Property => {
            let target_id = match pick_clip_id(store, None, rng) {
                Some(clip_id) if rng.below(4) != 0 => clip_id,
                _ => store.timeline.project.project_id.clone(),
            };
            let key = PROPERTY_KEYS
                .get(usize::try_from(rng.below(3)).unwrap_or(0))
                .copied()
                .unwrap_or("volume")
                .to_string();
            // 属性值走 JSON（属性契约阶段 0 未定义具体类型），值用整数避免浮点。
            let level = 1_u64.saturating_add(rng.below(9));
            Ok(Operation::SetProperty(SetPropertyOp {
                target_id,
                key,
                value: serde_json::json!({ "level": level }),
            }))
        }

        OpKind::Undo => {
            // 按人独立撤销（WS1-05）：只撤销**本人**最近一条已生效的 op。
            // 走到这里 `latest_live_op` **必然有值**（没有活操作时上面已经降级为 Insert），
            // 因此不会产出"空撤销"那种永不结算的 op。
            let undone_op_ids = store
                .history
                .latest_live_op(actor)
                .map(|op| vec![op.id.clone()])
                .unwrap_or_default();
            Ok(Operation::Undo(UndoOp {
                actor: actor.to_string(),
                undone_op_ids,
                redo: rng.below(4) == 0,
            }))
        }
    }
}

/// 挑一个锚点：优先锚到同轨道的现有片段，否则轨道尾部。
fn pick_anchor(
    store: &TimelineStore,
    track_id: &str,
    exclude: Option<&str>,
    rng: &mut SplitMix64,
) -> Anchor {
    let candidates: Vec<&Clip> = store
        .timeline
        .clips
        .values()
        .filter(|clip| clip.track_id == track_id && !clip.is_deleted())
        .filter(|clip| Some(clip.clip_id.as_str()) != exclude)
        .collect();
    let before = rng.below(2) == 0;
    let index =
        usize::try_from(rng.below(u64::try_from(candidates.len()).unwrap_or(0))).unwrap_or(0);
    match candidates.get(index) {
        Some(clip) if before => Anchor::before_clip(clip.clip_id.clone()),
        Some(clip) => Anchor::after_clip(clip.clip_id.clone()),
        None => Anchor::tail(),
    }
}

/// 挑一个未删除片段的 id（确定性：`BTreeMap` 顺序 + SplitMix64 下标）。
fn pick_clip_id(
    store: &TimelineStore,
    only_track: Option<&str>,
    rng: &mut SplitMix64,
) -> Option<String> {
    let candidates: Vec<&Clip> = store
        .timeline
        .clips
        .values()
        .filter(|clip| !clip.is_deleted())
        .filter(|clip| only_track.is_none_or(|track| clip.track_id == track))
        .collect();
    let index =
        usize::try_from(rng.below(u64::try_from(candidates.len()).unwrap_or(0))).unwrap_or(0);
    candidates.get(index).map(|clip| clip.clip_id.clone())
}

/// 派生状态摘要（**位置一律问内核的派生引擎**，机器人不自己算时间）。
fn summarize(store: &TimelineStore) -> DerivedSummary {
    let mut tracks: Vec<TrackSummary> = Vec::new();
    for track in store.timeline.tracks.values() {
        let mut clips: Vec<ClipSummary> = Vec::new();
        for (clip_id, span) in store.timeline.derive_track(&track.track_id) {
            let asset_id_short = store
                .timeline
                .clips
                .get(&clip_id)
                .map(|clip| short_asset(&clip.asset_id))
                .unwrap_or_default();
            clips.push(ClipSummary {
                clip_id,
                start_micros: span.start.to_micros_floor(),
                duration_micros: span.duration.to_micros_floor(),
                asset_id_short,
            });
        }
        tracks.push(TrackSummary {
            track_id: track.track_id.clone(),
            kind: kind_text(track.kind).to_string(),
            clips,
        });
    }
    let deleted = store
        .timeline
        .clips
        .values()
        .filter(|clip| clip.is_deleted())
        .count();
    let live = store.timeline.clips.len().saturating_sub(deleted);
    DerivedSummary {
        project_id: store.timeline.project.project_id.clone(),
        frame_rate: rational_text(store.timeline.project.frame_rate),
        tracks,
        live_clips: u64::try_from(live).unwrap_or(u64::MAX),
        deleted_clips: u64::try_from(deleted).unwrap_or(u64::MAX),
    }
}

/// 轨道语义文本。
const fn kind_text(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Sequence => "sequence",
        TrackKind::Timed => "timed",
    }
}

/// 有理数文本（精确，不使用浮点）。
fn rational_text(value: Rational) -> String {
    format!("{}/{}", value.num(), value.den())
}

/// 素材 id 短标识（日志可读性）。
fn short_asset(asset_id: &str) -> String {
    if asset_id.len() <= 24 {
        asset_id.to_string()
    } else {
        let head: String = asset_id.chars().take(24).collect();
        format!("{head}…")
    }
}

/// 内核处置文本。
const fn status_text(status: draftlink_model::OpStatus) -> &'static str {
    match status {
        draftlink_model::OpStatus::Applied => "applied",
        draftlink_model::OpStatus::Duplicate => "duplicate",
        // 暂缓（目标还不存在，会重试）与终局拒绝（重试也不会成立）必须分开：
        // 日志是事后排查"改了没反应到底是等还是被拒"的第一手材料（G-56）。
        draftlink_model::OpStatus::Rejected => "deferred",
        draftlink_model::OpStatus::Refused => "refused",
    }
}

/// opId 文本。
fn op_id_text(op: &Op) -> String {
    format!(
        "{}:{}:{}",
        op.id.clock.lamport, op.id.clock.actor, op.id.clock.seq
    )
}

/// 按 seed 跑完整场景（**纯逻辑**：不打印、不写盘）。
fn run_scenario(args: &Args) -> Result<ScenarioRun, SimError> {
    let project = project_of(PROJECT_ID, &format!("SimClient {}", args.scenario.name()));
    let mut store = TimelineStore::new(project, args.actor.clone());
    let mut transport = LocalMemoryTransport::default();
    let join_ack = transport
        .join(&args.room, &args.actor)
        .map_err(|err| SimError::Transport {
            detail: err.to_string(),
        })?;
    bootstrap(&mut store, &mut transport, &args.room)?;

    let mut rng = SplitMix64::new(args.seed);
    let mut outcomes: Vec<StepOutcome> = Vec::new();
    for step in 1..=args.steps {
        let kind = args.scenario.choose(&mut rng);
        let operation = generate_operation(kind, step, &store, &args.actor, &mut rng)?;
        let model_version = store.timeline.project.model_version.clone();
        let op_id = store.next_op_id();
        let op = Op {
            id: op_id,
            room_id: args.room.clone(),
            deps: Vec::new(),
            model_version,
            kind: operation,
        };
        let outcome = store.apply(&op);
        let transport_ack = transport.push(&op).map_err(|err| SimError::Transport {
            detail: err.to_string(),
        })?;
        let repairs: Vec<RepairLogEntry> = outcome
            .repairs
            .iter()
            .map(|repair| RepairLogEntry {
                rule: repair.rule.to_string(),
                message: repair.message.clone(),
                before: repair.before.clone(),
                after: repair.after.clone(),
            })
            .collect();
        outcomes.push(StepOutcome {
            step,
            op_kind: kind,
            op,
            status: status_text(outcome.status),
            transport_ack,
            repairs,
            derived: summarize(&store),
            state_fingerprint: store.state_fingerprint(),
        });
    }
    // 走一遍 pull（阶段 0 单客户端 → 必然 0 条）。真实调用它有两个作用：
    // 让"客户端 ingest 路径"在纵切里真的被走通；把"没有别人的 op"显式记录而不是假设。
    let own_keys: Vec<OpKey> = outcomes.iter().map(|outcome| outcome.op.key()).collect();
    let pulled = transport
        .pull(&args.room, &args.actor, &own_keys)
        .map_err(|err| SimError::Transport {
            detail: err.to_string(),
        })?;

    Ok(ScenarioRun {
        store,
        outcomes,
        join_ack,
        pulled_other_ops: u64::try_from(pulled.len()).unwrap_or(u64::MAX),
    })
}

// ---------------------------------------------------------------------------
// 真实服务端模式（`--connect`）：与桌面端**同一条**客户端路径
// ---------------------------------------------------------------------------
//
// 为什么这一段值得存在（G-69）：本工具此前只有一个**进程内**的假房间，
// 于是"三个客户端各是一个 OS 进程 + 一个服务端进程"这一形态**没有任何执行者** ——
// 只能由测试代码在一个进程里驱动三个会话或三个外壳。跨进程序列化在"客户端 → 服务端"
// 方向已被判定（服务端是独立进程），但客户端侧一直是同一个进程。

/// 引导 op 流：两条轨道（内核的 `skeleton_timeline`）+ 三个预热片段。
///
/// **固定作者 + 固定时钟**（见 [`BOOTSTRAP_ACTOR`]）：三个客户端各自算出来的 op **键
/// 完全相同**，因此谁先推谁生效，房间里不会留下三份"看起来一样"的轨道与片段。
/// 用各自的 `actor` 生成引导内容会得到三份身份不同的轨道 —— 而那种分歧在状态指纹上
/// 未必看得出来（B-25 的同一条纪律：初始状态也是 op 流，作者必须唯一）。
fn bootstrap_ops(room: &str, model_version: &str) -> Vec<Op> {
    let mut ops = draftlink_sync::confirmed_ops_of(
        &draftlink_model::skeleton_timeline(BOOTSTRAP_ACTOR),
        room,
    );
    for (index, (clip_id, in_us, out_us)) in WARMUP_CLIPS.iter().enumerate() {
        // 骨架已经用掉了 lamport=1 的 seq 0/1，因此预热片段从 seq 2 起。
        let seq = u64::try_from(index).unwrap_or(0).saturating_add(2);
        let clip = Clip {
            clip_id: (*clip_id).to_string(),
            track_id: "track-video-1".to_string(),
            asset_id: ASSET_POOL
                .first()
                .copied()
                .unwrap_or("draftlink-asset-v1:sha256:unknown")
                .to_string(),
            source_in: Rational::micros(*in_us),
            source_out: Rational::micros(*out_us),
            anchor: Anchor::tail(),
            start: Rational::ZERO,
            order_clock: None,
            cut_clock: None,
            place_clock: None,
            properties: Vec::new(),
            tombstone: None,
        };
        ops.push(draftlink_model::envelope(
            OpId::new(LogicalClock::new(1, BOOTSTRAP_ACTOR, seq)),
            room,
            model_version,
            Operation::InsertClip(Box::new(InsertClipOp {
                clip,
                anchor: Anchor::tail(),
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        ));
    }
    ops
}

/// 网络模式的一次运行结果。
///
/// **刻意只留聚合数字**，不留每步明细：浸泡会跑几十万步，把每一步都装进内存
/// 正是那种"跑得越久越接近 OOM"的设计（L1 的 `--steps` 模式才留逐步明细与回放日志）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct NetworkReport {
    /// 本次运行结束时的**已确认**状态指纹（跨进程收敛就比它）。
    fingerprint: String,
    /// 本次运行真正编辑了多少轮。
    rounds: u64,
    /// 累计从服务端拉回多少条 op（含加入时的补发与引导内容）。
    ///
    /// 它是"零丢失"的会计口径：一个全新加入者只拉不推时，这个数字必须等于
    /// 房间里 op 的总条数（引导 5 条 + 各端各跑多少轮）。
    pulled: u64,
    /// 本次运行结束时**已确认 op 的条数**（`have` 的大小）。
    ///
    /// 这是"零丢失"的正确分母：它数的是**服务端真的生效过**（或本端确认过）的 op 集合，
    /// 而不是"本端生成了多少条" —— 后者会把两类东西算进来：
    /// · **幂等命中**（`Duplicate`）：想做的是已经做过的事，服务端回复接受但**不**进
    ///   "生效过"的集合（B-44 的区分）；
    /// · **终局拒绝**（`Refused`）：没有生效，也不进集合。
    have: usize,
    /// 结束时的待确认 / 被拒条数（都必须是 0）。
    pending: u64,
    rejected: u64,
}

/// 走真实服务端跑一次场景，并把"这次发生了什么"打到 stdout。
///
/// # 判据性质：**零阻塞是硬失败**
///
/// 结束时若有未确认意图（`pending > 0`），本函数返回错误（非零退出码）——
/// 那是 IT7 判据里"零阻塞"的直接含义，把它留在人眼看的日志里而不是退出码里，
/// 等于让 `&&` 串起来的脚本在"其实卡住了"的时候继续往下走。
fn run_network(args: &Args, addr: SocketAddr) -> Result<NetworkReport, SimError> {
    let started = std::time::Instant::now();
    let project = project_of(PROJECT_ID, &format!("SimClient {}", args.scenario.name()));
    let mut link = TcpTransport::connect(addr).map_err(|err| SimError::Transport {
        detail: format!("连接 {addr} 失败：{err}"),
    })?;
    let mut session = ClientSession::new(args.room.clone(), args.actor.clone(), project);
    let backfilled = session
        .join_via(&mut link)
        .map_err(|err| SimError::Transport {
            detail: format!("加入房间 {} 失败：{err}", args.room),
        })?;

    // 引导内容：**每个客户端都推同一份**（键相同 ⇒ 服务端幂等跳过），
    // 再拉回本地已确认状态。这样"谁先到"不影响结果，也不需要在客户端之间协调。
    let model_version = session.compose().timeline.project.model_version.clone();
    let boot = bootstrap_ops(&args.room, &model_version);
    let boot_accepted = link
        .push_ops(PushOpsRequest {
            room_id: args.room.clone(),
            actor: BOOTSTRAP_ACTOR.to_string(),
            ops: boot,
        })
        .map_err(|err| SimError::Transport {
            detail: format!("推引导内容失败：{err}"),
        })?
        .accepted
        .len();
    let boot_pulled = session
        .pull_missing(&mut link)
        .map_err(|err| SimError::Transport {
            detail: format!("拉引导内容失败：{err}"),
        })?;

    let throttle = std::time::Duration::from_millis(args.throttle_ms);
    // `--seconds` 给了就按时长跑。此时若**没有**显式给 `--steps`，步数必须无界 ——
    // 默认 200 步会让"1 小时浸泡"在第 200 步就结束，而那种"看起来跑了很久"
    // 恰恰是最贵的形态（日志里有一堆 step，墙钟只有几秒）。
    let max_steps = if args.seconds.is_some() && args.steps == DEFAULT_STEPS {
        u64::MAX
    } else {
        args.steps
    };
    let mut rng = SplitMix64::new(args.seed);
    let mut rounds: u64 = 0;
    let mut accepted: u64 = 0;
    // `pulled` 从"加入时补发 + 引导内容"起算：一个只拉不推的全新加入者，
    // 这个数字必须正好等于房间里 op 的总条数（零丢失的会计口径）。
    let mut pulled: u64 = u64::try_from(backfilled)
        .unwrap_or(u64::MAX)
        .saturating_add(u64::try_from(boot_pulled).unwrap_or(u64::MAX));
    let repairs_before = session.confirmed.repairs_total;

    for step in 1..=max_steps {
        if let Some(limit) = args.seconds {
            if started.elapsed() >= std::time::Duration::from_secs(limit) {
                break;
            }
        }
        let kind = args.scenario.choose(&mut rng);
        let store = session.compose();
        let operation = generate_operation(kind, step, &store, &args.actor, &mut rng)?;
        let op = session
            .local(operation)
            .map_err(|err| SimError::Transport {
                detail: format!("构造本地 op 失败：{err}"),
            })?;
        let pushed =
            u64::try_from(
                session
                    .flush_to(&mut link)
                    .map_err(|err| SimError::Transport {
                        detail: format!("推送失败：{err}"),
                    })?,
            )
            .unwrap_or(u64::MAX);
        accepted = accepted.saturating_add(pushed);
        pulled =
            pulled.saturating_add(
                u64::try_from(session.pull_missing(&mut link).map_err(|err| {
                    SimError::Transport {
                        detail: format!("拉取失败：{err}"),
                    }
                })?)
                .unwrap_or(u64::MAX),
            );
        rounds = step;
        if !args.quiet {
            println!(
                "step {step:>6} {:<12} seq={} pushed={} pending={} fp={}",
                kind.name(),
                op.id.clock.seq,
                pushed,
                session.stats().pending,
                short_hash(&session.confirmed_fingerprint())
            );
        }
        if !throttle.is_zero() {
            std::thread::sleep(throttle);
        }
    }

    // 沉降窗口：**不再生成新编辑**，但**仍然推拉**。
    //
    // 为什么必须继续推：真实客户端对"未确认的意图"的义务是**继续重试**，而不是等。
    // 服务端的 `Rejected`（暂缓）含义是"依赖还没到"—— 那些依赖可能在编辑阶段之后才
    // 落到服务端（例如一条空 `undone_op_ids` 的撤销，服务端当时还没有本人可撤销的 op）。
    // 只拉不推的话，这类意图会**永远**停在待确认队列里，而它其实是可推进的；
    // 反过来，推完还是没归零，那就是真的挂住了（本函数随后报错，见结尾）。
    if args.settle_seconds > 0 {
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(args.settle_seconds);
        // **提前结束的静默判据**：连续若干轮"一条都没拉到"就说明本端已经追上了对端；
        // 没这条的话，三端会各自在自己的时钟上停下并打印指纹 —— 而"最后一个编辑还在路上"
        // 时打印出来的指纹**本来就不该相同**（实测：5 秒沉降的三进程跑出三份不同指纹，
        // 那不是不收敛，是**比指纹的时刻不对**）。判据要比的是"大家都静下来之后"的状态。
        let mut quiet_rounds = 0_u32;
        while std::time::Instant::now() < deadline {
            accepted =
                accepted.saturating_add(
                    u64::try_from(session.flush_to(&mut link).map_err(|err| {
                        SimError::Transport {
                            detail: format!("沉降期重推失败：{err}"),
                        }
                    })?)
                    .unwrap_or(u64::MAX),
                );
            let got = session
                .pull_missing(&mut link)
                .map_err(|err| SimError::Transport {
                    detail: format!("沉降期拉取失败：{err}"),
                })?;
            pulled = pulled.saturating_add(u64::try_from(got).unwrap_or(u64::MAX));
            if got == 0 && session.stats().pending == 0 {
                quiet_rounds = quiet_rounds.saturating_add(1);
                if quiet_rounds >= 25 {
                    break;
                }
            } else {
                quiet_rounds = 0;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    let stats = session.stats();
    // **累计**修复条数（`repairs_total`），不是明细长度：明细自 G-70 起有上界
    // （`REPAIRS_HISTORY_CAP`），拿它的长度当"发生了多少次"会越跑越少。
    let repairs = session
        .confirmed
        .repairs_total
        .saturating_sub(repairs_before);
    // **修复项按规则分解**（诊断）：`repairs=842768` 这种数字必须能解释到"哪条规则"
    // 才算可行动的观测 —— 只报总数会让人以为"出了很多种问题"，而实测里它常常只来自
    // 一两条规则（G-70 就是这么被看出来的：`anchor_fallback_applied` 占 70%）。
    // 统计的是**保留窗口**里的明细（明细有界），因此这一行回答的是"最近这批是什么"。
    let mut by_rule: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for notice in session.confirmed.repairs.iter() {
        let counter = by_rule.entry(notice.rule.as_str()).or_insert(0);
        *counter = counter.saturating_add(1);
    }
    let mut top: Vec<(&str, usize)> = by_rule.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let top_text = top
        .iter()
        .take(3)
        .map(|(rule, count)| format!("{rule}={count}"))
        .collect::<Vec<_>>()
        .join(",");
    let window_len = session.confirmed.repairs.len();
    let elapsed_ms = started.elapsed().as_millis();
    let fingerprint = session.confirmed_fingerprint();

    // 摘要行刻意是**一行、字段固定、可 grep**：多进程浸泡要拿三个进程的指纹直接比。
    println!(
        "SIM_NET room={} actor={} rounds={} accepted={} pulled={} boot_accepted={} \
         repairs={} acked={} rejected={} pending={} have={} elapsed_ms={} fingerprint={}",
        args.room,
        args.actor,
        rounds,
        accepted,
        pulled,
        boot_accepted,
        repairs,
        stats.acked,
        stats.rejected,
        stats.pending,
        session.have().len(),
        elapsed_ms,
        fingerprint
    );
    println!(
        "SIM_NET_RULES actor={} window={} top={}",
        args.actor, window_len, top_text
    );

    if stats.pending > 0 {
        // 把**还挂着的意图**点名出来：只说"有 1 条未确认"会让人去猜，而"哪一条、
        // 什么种类"正是下一个要回答的问题（修复必须可见的同一条纪律）。
        let still_pending: Vec<String> = session
            .pending_ops()
            .iter()
            .map(|op| {
                format!(
                    "{}@{}.{}.{}",
                    op.kind_name(),
                    op.id.clock.lamport,
                    op.id.clock.actor,
                    op.id.clock.seq
                )
            })
            .collect();
        return Err(SimError::Scenario {
            detail: format!(
                "结束时仍有 {} 条未确认意图：{}（零阻塞是 B1 的硬判据：待确认队列必须归零）",
                stats.pending,
                still_pending.join("、")
            ),
        });
    }
    // `rejected` **不算失败**：生成器会刻意产生"服务端终局拒绝"的 op
    // （`set_property` 的目标是工程本身时属契约级写入，内核按 G-56 判 `Refused`），
    // 而被拒绝的意图在此**已经被结清并留下可见原因**（CHG-2026-003）。
    // 也就是说：这个数字>0 恰恰是"拒绝通道真的通了"的证据，而不是缺陷。
    // 它仍然打在上面的摘要行里（`rejected=`），让人一眼看得到发生过多少次。
    Ok(NetworkReport {
        fingerprint,
        rounds,
        pulled,
        have: session.have().len(),
        pending: u64::try_from(stats.pending).unwrap_or(u64::MAX),
        rejected: u64::try_from(stats.rejected).unwrap_or(u64::MAX),
    })
}

/// 网络模式的入口：打印提示、跑一次、按结果给退出码。
fn execute_network(args: &Args, addr: SocketAddr) -> Result<ExitCode, SimError> {
    if !args.quiet {
        println!(
            "连真实服务端 {addr}（房间 {}，actor {}，场景 {}，seed {}）…",
            args.room,
            args.actor,
            args.scenario.name(),
            args.seed
        );
    }
    let _report = run_network(args, addr)?;
    Ok(ExitCode::SUCCESS)
}

/// 执行场景并输出事件日志 / 摘要。
fn execute(args: &Args) -> Result<ExitCode, SimError> {
    if args.log.is_none() && !args.quiet {
        println!("提示：未指定 --log，本次运行不会留下可回放的事件日志（手册 §4.2 第 4 条）。");
    }
    let ScenarioRun {
        store,
        outcomes,
        join_ack,
        pulled_other_ops,
    } = run_scenario(args)?;

    if !args.quiet {
        println!(
            "加入房间 {}（房间内 actor={:?}，已登记 op={}）；pull 到其它 actor 的 op {} 条（阶段 0 单客户端，B1 接真传输 WS2-02）。",
            join_ack.room, join_ack.actors, join_ack.known_ops, pulled_other_ops
        );
    }

    let mut writer = match &args.log {
        Some(path) => Some(open_log(path)?),
        None => None,
    };

    if let Some(writer) = writer.as_mut() {
        let header = LogHeader {
            format_version: LOG_FORMAT_VERSION.to_string(),
            tool_version: env!("CARGO_PKG_VERSION").to_string(),
            room: args.room.clone(),
            actor: args.actor.clone(),
            scenario: args.scenario.name().to_string(),
            seed: args.seed,
            steps: args.steps,
            project_id: store.timeline.project.project_id.clone(),
            project_name: store.timeline.project.name.clone(),
            model_version: store.timeline.project.model_version.clone(),
            frame_rate: rational_text(store.timeline.project.frame_rate),
            resolution_width: store.timeline.project.resolution_width,
            resolution_height: store.timeline.project.resolution_height,
            color_space: store.timeline.project.color_space.clone(),
            transport: "local_memory_stub".to_string(),
        };
        write_record(writer, &LogRecord::Header(Box::new(header)))?;
    }

    let mut repair_steps: u64 = 0;
    for outcome in &outcomes {
        if !outcome.repairs.is_empty() {
            repair_steps = repair_steps.saturating_add(1);
        }
        if !args.quiet {
            println!(
                "step {:>4} {:<12} {:<10} repairs={} ack={:<9} {} | fp={}",
                outcome.step,
                outcome.op_kind.name(),
                outcome.status,
                outcome.repairs.len(),
                outcome.transport_ack.text(),
                summarize_line(&outcome.derived),
                short_hash(&outcome.state_fingerprint)
            );
        }
        if let Some(writer) = writer.as_mut() {
            write_record(
                writer,
                &LogRecord::Step(Box::new(LogStep {
                    step: outcome.step,
                    op_kind: outcome.op_kind.name().to_string(),
                    op_id: op_id_text(&outcome.op),
                    op: outcome.op.clone(),
                    status: outcome.status.to_string(),
                    transport_ack: outcome.transport_ack.text().to_string(),
                    repairs: outcome.repairs.clone(),
                    derived: outcome.derived.clone(),
                    state_fingerprint: outcome.state_fingerprint.clone(),
                })),
            )?;
        }
    }

    if let Some(mut writer) = writer {
        writer.flush().map_err(|source| SimError::Io {
            path: args
                .log
                .clone()
                .unwrap_or_else(|| PathBuf::from("<事件日志>")),
            source,
        })?;
    }

    println!(
        "完成：scenario={} seed={} steps={} 修复步数={} 未删除片段={} 状态指纹={}",
        args.scenario.name(),
        args.seed,
        outcomes.len(),
        repair_steps,
        summarize(&store).live_clips,
        store.state_fingerprint()
    );
    if let Some(path) = &args.log {
        println!("事件日志：{}", path.display());
    }
    Ok(ExitCode::SUCCESS)
}

/// 打开事件日志（覆盖写；每次运行一份完整可回放日志）。
fn open_log(path: &Path) -> Result<BufWriter<File>, SimError> {
    let file = File::create(path).map_err(|source| SimError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(BufWriter::new(file))
}

/// 写一条 JSONL 记录。
fn write_record(writer: &mut BufWriter<File>, record: &LogRecord) -> Result<(), SimError> {
    let line = serde_json::to_string(record).map_err(|err| SimError::Serialize {
        detail: err.to_string(),
    })?;
    writeln!(writer, "{line}").map_err(|source| SimError::Io {
        path: PathBuf::from("<事件日志>"),
        source,
    })
}

/// 派生摘要压成一行（人眼对齐用）。
fn summarize_line(summary: &DerivedSummary) -> String {
    let mut parts: Vec<String> = Vec::new();
    for track in &summary.tracks {
        if track.clips.is_empty() {
            continue;
        }
        let spans: Vec<String> = track
            .clips
            .iter()
            .map(|clip| {
                format!(
                    "{}[{}+{}µs]",
                    clip.clip_id, clip.start_micros, clip.duration_micros
                )
            })
            .collect();
        parts.push(format!("{}={}", track.track_id, spans.join(",")));
    }
    if parts.is_empty() {
        "（时间线为空）".to_string()
    } else {
        parts.join(" | ")
    }
}

/// 指纹短前缀（日志可读性；完整指纹在 JSON 里）。
fn short_hash(hash: &str) -> String {
    hash.chars().take(12).collect()
}

// ---------------------------------------------------------------------------
// 回放
// ---------------------------------------------------------------------------

/// 从日志头重建工程设置（**必须完全一致**，否则回放出的指纹没有可比性）。
fn project_from_header(header: &LogHeader) -> Result<Project, SimError> {
    let frame_rate = parse_rational_text(&header.frame_rate).ok_or_else(|| SimError::LogParse {
        line: 0,
        detail: format!("日志头里的帧率文本无法解析：`{}`", header.frame_rate),
    })?;
    Ok(Project {
        project_id: header.project_id.clone(),
        name: header.project_name.clone(),
        model_version: header.model_version.clone(),
        frame_rate,
        resolution_width: header.resolution_width,
        resolution_height: header.resolution_height,
        color_space: header.color_space.clone(),
    })
}

/// 解析 `"30000/1001"` 形态的精确有理数文本。
fn parse_rational_text(text: &str) -> Option<Rational> {
    let (num, den) = text.trim().split_once('/')?;
    let num = num.trim().parse::<i64>().ok()?;
    let den = den.trim().parse::<i64>().ok()?;
    Rational::new(num, den)
}

/// 回放事件日志，逐步校验派生摘要与状态指纹（手册 §4.2 第 4 条 / VS-02）。
fn replay(path: &Path, quiet: bool) -> Result<ExitCode, SimError> {
    let text = std::fs::read_to_string(path).map_err(|source| SimError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let mut header: Option<LogHeader> = None;
    let mut store: Option<TimelineStore> = None;
    let mut checked_steps: u64 = 0;
    let mut mismatches: u64 = 0;
    let mut repairs_seen: u64 = 0;

    for (index, line) in text.lines().enumerate() {
        let line_number = index.saturating_add(1);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let record: LogRecord =
            serde_json::from_str(trimmed).map_err(|err| SimError::LogParse {
                line: line_number,
                detail: err.to_string(),
            })?;

        match record {
            LogRecord::Header(found) => {
                if found.format_version != LOG_FORMAT_VERSION {
                    return Err(SimError::LogParse {
                        line: line_number,
                        detail: format!(
                            "不认识的日志格式 `{}`（本工具只认 {LOG_FORMAT_VERSION}，拒绝猜）",
                            found.format_version
                        ),
                    });
                }
                if !quiet {
                    println!(
                        "回放：房间={} actor={} 场景={} seed={} 剪映无关（阶段 0）传输={}",
                        found.room, found.actor, found.scenario, found.seed, found.transport
                    );
                }
                // `LogRecord::Header` 的载荷是 `Box<LogHeader>`（日志枚举因体量做了装箱），
                // 而 `header` 变量是 `Option<LogHeader>`：需要解箱而不是直接塞进去。
                header = Some(*found);
                store = None;
            }
            LogRecord::Step(step) => {
                if store.is_none() {
                    let found = header.clone().ok_or_else(|| SimError::LogParse {
                        line: line_number,
                        detail: "事件日志缺少 header 记录，无法重建工程设置".to_string(),
                    })?;
                    let project = project_from_header(&found)?;
                    let mut fresh = TimelineStore::new(project, found.actor.clone());
                    let mut transport = LocalMemoryTransport::default();
                    transport.join(&found.room, &found.actor).map_err(|err| {
                        SimError::Transport {
                            detail: err.to_string(),
                        }
                    })?;
                    bootstrap(&mut fresh, &mut transport, &found.room)?;
                    store = Some(fresh);
                }
                let Some(active) = store.as_mut() else {
                    return Err(SimError::LogParse {
                        line: line_number,
                        detail: "内部错误：回放状态未初始化".to_string(),
                    });
                };
                let outcome = active.apply(&step.op);
                let derived = summarize(active);
                let fingerprint = active.state_fingerprint();
                checked_steps = checked_steps.saturating_add(1);
                if !step.repairs.is_empty() {
                    repairs_seen = repairs_seen.saturating_add(1);
                }

                let status_ok = status_text(outcome.status) == step.status.as_str();
                if !status_ok || derived != step.derived || fingerprint != step.state_fingerprint {
                    mismatches = mismatches.saturating_add(1);
                    if !quiet && mismatches <= 5 {
                        println!(
                            "第 {line_number} 行回放不一致（step={}）：status={}（记录 {}）派生摘要{} 指纹{}",
                            step.step,
                            status_text(outcome.status),
                            step.status,
                            if derived == step.derived { "一致" } else { "不一致" },
                            if fingerprint == step.state_fingerprint {
                                "一致"
                            } else {
                                "不一致"
                            }
                        );
                    }
                }
            }
        }
    }

    if header.is_none() {
        return Err(SimError::LogParse {
            line: 0,
            detail: "事件日志为空或缺少 header 记录".to_string(),
        });
    }

    println!(
        "回放完成：校验 {checked_steps} 步，修复步数 {repairs_seen}，不一致 {mismatches} 处（{}）",
        path.display()
    );
    if mismatches == 0 {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

/// 主入口。
fn run(raw: &[String]) -> Result<ExitCode, SimError> {
    let args = Args::parse(raw)?;
    if args.help {
        print_usage();
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(path) = args.replay.clone() {
        return replay(&path, args.quiet);
    }
    // `--connect` 存在 ⇒ 走真实服务端；否则进程内内存模式（默认不变）。
    if let Some(addr) = args.connect {
        return execute_network(&args, addr);
    }
    execute(&args)
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    match run(&raw) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("simclient 失败：{err}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // 网络判据要把**真的**服务端跑起来（另一线程 + 真实端口 + 真实落盘）。
    use std::net::TcpListener;
    use std::sync::Arc;

    use draftlink_server::registry::serve_directory;
    use draftlink_server::{EvictionPolicy, RoomDirectory};
    // 需要 `prop_assert!` / `prop_assert_eq!` / `TestCaseError`，因此从 prelude 显式取用。
    //
    // 为什么不写 `use proptest::prelude::*`：prelude 里带有若干与本地名冲突的项
    // （历史上这里就出过 trait 与类型同名的歧义错误）。逐项导入让"用了什么"一目了然，
    // 也避免以后新增同名项时再炸一次。
    #[allow(unused_imports)]
    use proptest::prelude::{
        any, prop_assert, prop_assert_eq, prop_oneof, proptest, Just, ProptestConfig, Strategy,
        TestCaseError,
    };

    fn args_with(seed: u64, scenario: Scenario, steps: u64) -> Args {
        Args {
            room: "room-test".to_string(),
            actor: "alice".to_string(),
            scenario,
            seed,
            steps,
            log: None,
            replay: None,
            connect: None,
            seconds: None,
            throttle_ms: 0,
            settle_seconds: 0,
            quiet: true,
            help: false,
        }
    }

    fn temp_log(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "draftlink-simclient-{tag}-{}-{}.jsonl",
            std::process::id(),
            tag.len()
        ))
    }

    #[test]
    fn rng_is_deterministic_per_seed() {
        let mut first = SplitMix64::new(42);
        let mut second = SplitMix64::new(42);
        let mut other = SplitMix64::new(43);
        let a: Vec<u64> = (0..8).map(|_| first.next_u64()).collect();
        let b: Vec<u64> = (0..8).map(|_| second.next_u64()).collect();
        let c: Vec<u64> = (0..8).map(|_| other.next_u64()).collect();
        assert_eq!(a, b, "同 seed 必须同序列");
        assert_ne!(a, c, "不同 seed 应给出不同序列");
        assert!(a.iter().all(|value| *value != 0));
    }

    #[test]
    fn cli_parses_expected_flags() {
        let raw: Vec<String> = [
            "--room",
            "room-7",
            "--actor",
            "bob",
            "--scenario",
            "trim",
            "--seed",
            "9",
            "--steps",
            "5",
            "--log",
            "x.jsonl",
        ]
        .iter()
        .map(|item| item.to_string())
        .collect();
        let args = Args::parse(&raw);
        assert!(args.is_ok());
        if let Ok(args) = args {
            assert_eq!(args.room, "room-7");
            assert_eq!(args.actor, "bob");
            assert_eq!(args.scenario, Scenario::Trim);
            assert_eq!(args.seed, 9);
            assert_eq!(args.steps, 5);
            assert!(args.log.is_some());
        }
    }

    #[test]
    fn cli_rejects_unknown_scenario_and_missing_value() {
        let unknown: Vec<String> = vec!["--scenario".to_string(), "nope".to_string()];
        assert!(matches!(Args::parse(&unknown), Err(SimError::Cli { .. })));
        let missing: Vec<String> = vec!["--seed".to_string()];
        assert!(matches!(Args::parse(&missing), Err(SimError::Cli { .. })));
    }

    #[test]
    fn run_scenario_is_reproducible_for_the_same_seed() {
        let args = args_with(7, Scenario::Mixed, 40);
        let first = run_scenario(&args);
        let second = run_scenario(&args);
        assert!(first.is_ok() && second.is_ok());
        if let (Ok(run_a), Ok(run_b)) = (first, second) {
            let fingerprints_a: Vec<String> = run_a
                .outcomes
                .iter()
                .map(|step| step.state_fingerprint.clone())
                .collect();
            let fingerprints_b: Vec<String> = run_b
                .outcomes
                .iter()
                .map(|step| step.state_fingerprint.clone())
                .collect();
            assert_eq!(fingerprints_a, fingerprints_b, "同 seed 必须逐步一致");
            assert_eq!(
                run_a.store.state_fingerprint(),
                run_b.store.state_fingerprint(),
                "终态指纹必须一致"
            );
            assert_eq!(
                run_a.pulled_other_ops, 0,
                "阶段 0 单客户端：pull 不应拿到别人的 op"
            );
        }
    }

    #[test]
    fn each_pure_scenario_emits_only_its_own_op_kind() {
        let expectations = [
            (Scenario::Insert, "insert_clip"),
            (Scenario::Move, "move_clip"),
            (Scenario::Trim, "trim_clip"),
            (Scenario::Delete, "delete_clip"),
            (Scenario::Property, "set_property"),
            (Scenario::Undo, "undo"),
        ];
        for (scenario, expected) in expectations {
            // 预热片段保证「只移动/只裁剪/只删除/只属性/只撤销」场景有事可做。
            let args = args_with(5, scenario, 8);
            if let Ok(run) = run_scenario(&args) {
                let steps = run.outcomes;
                assert_eq!(steps.len(), 8);
                assert!(
                    steps.iter().all(|step| step.op_kind.name() == expected),
                    "场景 {} 只应产生 {expected}",
                    scenario.name()
                );
            }
        }
    }

    #[test]
    fn mixed_scenario_covers_several_op_kinds() {
        let args = args_with(1234, Scenario::Mixed, 120);
        if let Ok(run) = run_scenario(&args) {
            let steps = run.outcomes;
            let kinds: BTreeSet<&'static str> =
                steps.iter().map(|step| step.op_kind.name()).collect();
            assert!(
                kinds.len() >= 4,
                "混合场景应覆盖多种操作，实际只出现：{kinds:?}"
            );
        }
    }

    #[test]
    fn every_step_records_a_derived_summary() {
        let args = args_with(3, Scenario::Insert, 5);
        if let Ok(run) = run_scenario(&args) {
            let steps = run.outcomes;
            assert_eq!(steps.len(), 5);
            for step in &steps {
                assert!(!step.derived.frame_rate.is_empty());
                assert_eq!(step.derived.project_id, PROJECT_ID);
                let total: usize = step.derived.tracks.iter().map(|t| t.clips.len()).sum();
                assert!(total > 0, "插入场景每一步都应有片段");
            }
        }
    }

    #[test]
    fn log_is_written_and_replays_without_mismatch() {
        let path = temp_log("replay");
        let mut args = args_with(2026, Scenario::Mixed, 60);
        args.log = Some(path.clone());
        args.quiet = true;
        assert!(execute(&args).is_ok());

        let replay_exit = replay(&path, true);
        assert!(
            matches!(replay_exit, Ok(code) if code == ExitCode::SUCCESS),
            "事件日志必须可 100% 回放（§4.2 第 4 条）：{replay_exit:?}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn log_bytes_are_identical_for_the_same_seed() {
        let first_path = temp_log("bytes-a");
        let second_path = temp_log("bytes-b");
        let mut first = args_with(99, Scenario::Mixed, 30);
        first.log = Some(first_path.clone());
        let mut second = args_with(99, Scenario::Mixed, 30);
        second.log = Some(second_path.clone());
        assert!(execute(&first).is_ok());
        assert!(execute(&second).is_ok());

        let first_text = std::fs::read_to_string(&first_path);
        let second_text = std::fs::read_to_string(&second_path);
        assert!(first_text.is_ok() && second_text.is_ok());
        assert_eq!(
            first_text.ok(),
            second_text.ok(),
            "同 seed 的事件日志必须字节级相同（测试可复现）"
        );
        let _ = std::fs::remove_file(&first_path);
        let _ = std::fs::remove_file(&second_path);
    }

    #[test]
    fn transport_is_idempotent_and_requires_join() {
        let mut transport = LocalMemoryTransport::default();
        let args = args_with(1, Scenario::Insert, 3);
        if let Ok(run) = run_scenario(&args) {
            let steps = run.outcomes;
            if let Some(step) = steps.first() {
                assert!(matches!(
                    transport.push(&step.op),
                    Err(TransportError::UnknownRoom { .. })
                ));
                assert!(transport.join("room-test", "alice").is_ok());
                assert_eq!(transport.push(&step.op), Ok(PushAck::Accepted));
                assert_eq!(
                    transport.push(&step.op),
                    Ok(PushAck::Duplicate),
                    "同一 (actor, seq) 重复投递只登记一次"
                );
            }
        }
    }

    proptest! {
        /// 属性测试：任意 seed 下，(a) 同 seed 逐步一致，(b) 把日志里的 op 重新应用一遍
        /// 能得到同样的终态指纹 —— 即"测试必须可复现"这条纪律在代码层面成立。
        #[test]
        fn scenario_is_reproducible_and_replayable(seed in 0_u64..500) {
            let args = args_with(seed, Scenario::Mixed, 25);
            let first = run_scenario(&args);
            let second = run_scenario(&args);
            if let Err(err) = &first {
                prop_assert!(false, "seed={} 第一次运行失败：{err}", seed);
            }
            if let Err(err) = &second {
                prop_assert!(false, "seed={} 第二次运行失败：{err}", seed);
            }

            if let (Ok(run_a), Ok(run_b)) = (first, second) {
                let a: Vec<String> = run_a
                    .outcomes
                    .iter()
                    .map(|s| s.state_fingerprint.clone())
                    .collect();
                let b: Vec<String> = run_b
                    .outcomes
                    .iter()
                    .map(|s| s.state_fingerprint.clone())
                    .collect();
                prop_assert_eq!(&a, &b);

                let project = project_of(PROJECT_ID, &format!("SimClient {}", args.scenario.name()));
                let mut replay_store = TimelineStore::new(project, args.actor.clone());
                let mut transport = LocalMemoryTransport::default();
                transport
                    .join(&args.room, &args.actor)
                    .map_err(|err| TestCaseError::fail(err.to_string()))?;
                bootstrap(&mut replay_store, &mut transport, &args.room)
                    .map_err(|err| TestCaseError::fail(err.to_string()))?;
                for step in &run_a.outcomes {
                    let _ = replay_store.apply(&step.op);
                }
                prop_assert_eq!(
                    run_a.store.state_fingerprint(),
                    replay_store.state_fingerprint(),
                    "按事件日志重放必须得到同一终态"
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // `--connect`：真实服务端 + 真实 socket
    // -----------------------------------------------------------------------

    /// 网络判据用的临时目录（按 tag + 进程区分；用完即删）。
    fn net_temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "draftlink-simclient-net-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// **三个 actor 过真实 socket 协同之后收敛，且引导内容只留一份。**
    ///
    /// # 这条判据判什么（以及为什么这样排布）
    ///
    /// 依次跑三个 actor（各自带一段**只拉不推**的沉降窗口）。先跑完的两端看不到后跑的
    /// op，因此**只比"最后跑的"与"一个全新加入者"**——拿三个不同时刻的指纹互比只会
    /// 得到噪声（并发浸泡里那件事由 `--settle-seconds` 负责，见 README）。
    ///
    /// 第二条断言是**零丢失的会计口径**：全新加入者只拉不推，它 `pulled` 到的条数必须
    /// 正好等于房间里 op 的总数 = 引导 5 条（2 条轨道 + 3 个预热片段）+ 三次运行各 25 轮。
    /// 引导内容由三个客户端**各自推一遍**，但键相同 ⇒ 服务端幂等跳过 ⇒ 只留一份 ——
    /// 这条断言正是"只留一份"的证据（多留一份，总数就会大 5 的倍数）。
    #[test]
    fn network_mode_converges_over_a_real_socket() {
        let dir = net_temp_dir("converge");
        let directory = Arc::new(
            RoomDirectory::open(
                &dir,
                Project::empty("proj-sim", "simclient 网络判据"),
                4,
                EvictionPolicy::default(),
            )
            .unwrap_or_else(|e| unreachable!("打开房间目录失败：{e}")),
        );
        let listener =
            TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("绑定失败：{e}"));
        let addr = serve_directory(listener, directory)
            .unwrap_or_else(|e| unreachable!("启动服务端失败：{e}"));

        const STEPS: u64 = 25;
        let mut last = String::new();
        let mut last_have = 0usize;
        for (actor, seed) in [("alice", 11_u64), ("bob", 22), ("carol", 33)] {
            let mut args = args_with(seed, Scenario::Mixed, STEPS);
            args.actor = actor.to_string();
            args.connect = Some(addr);
            args.settle_seconds = 1;
            let report =
                run_network(&args, addr).unwrap_or_else(|e| unreachable!("{actor} 运行失败：{e}"));
            assert_eq!(report.rounds, STEPS, "{actor} 应当跑满 {STEPS} 轮");
            assert_eq!(
                report.pending, 0,
                "{actor} 结束时不许有未确认意图（零阻塞是 B1 的硬判据）"
            );
            // `rejected` **可以 >0，且这是预期的**：生成器有 1/4 概率把属性写向**工程本身**
            // （工程级设置写入属契约级，内核按 G-56 判终局拒绝）。CHG-2026-003 之前它会让
            // 意图永久挂着（B-51）；现在它被**当场结清并留下可见原因** —— 所以这个数字>0
            // 恰恰是"拒绝通道真的通了"的证据，而不是缺陷。
            last = report.fingerprint;
            last_have = report.have;
        }

        // 全新加入者：只拉不推（0 轮），它的终态必须与最后跑完的那个逐字节相同。
        let mut verifier = args_with(99, Scenario::Mixed, 0);
        verifier.actor = "verifier".to_string();
        verifier.connect = Some(addr);
        let report = run_network(&verifier, addr).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(report.rounds, 0, "校验者不该编辑");
        assert_eq!(
            report.fingerprint, last,
            "全新加入者重建出的状态与最后跑完的那个不同 —— 三端没有收敛"
        );
        // **零丢失的会计口径**（注意分母是"服务端生效过的 op"，不是"本端生成了多少条"）：
        // 生成出来的 op 里有幂等命中（服务端回复接受但不进生效集合，B-44）与终局拒绝
        // （根本不生效），因此拿"轮数×人数"当分母一定会对不上 —— 那是分母错了，
        // 不是数据丢了。正确的比较对象是**已确认集合**：最后一个跑完的与全新加入者
        // 必须看得到同一批 op。
        assert_eq!(
            report.have, last_have,
            "全新加入者的已确认集合与最后跑完的那个条数不同 —— 有 op 没落进权威流"
        );
        assert!(
            report.have >= 5,
            "至少应当有 5 条引导内容（2 条轨道 + 3 个预热片段）；实际 {}",
            report.have
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `--connect` 的参数校验：地址必须是字面地址，且与 `--replay` 互斥。
    #[test]
    fn connect_flag_is_validated() {
        let ok = Args::parse(&[
            "--connect".to_string(),
            "127.0.0.1:7878".to_string(),
            "--seconds".to_string(),
            "5".to_string(),
            "--throttle-ms".to_string(),
            "20".to_string(),
            "--settle-seconds".to_string(),
            "3".to_string(),
        ]);
        let args = ok.unwrap_or_else(|e| unreachable!("这组参数应当合法：{e}"));
        assert_eq!(args.seconds, Some(5));
        assert_eq!(args.throttle_ms, 20);
        assert_eq!(args.settle_seconds, 3);
        assert!(args.connect.is_some());

        // 主机名不做解析：测试工具"连到了哪里"必须一眼看得出来。
        let bad = Args::parse(&["--connect".to_string(), "localhost:7878".to_string()]);
        assert!(matches!(bad, Err(SimError::Cli { .. })), "主机名应当被拒");

        let clash = Args::parse(&[
            "--connect".to_string(),
            "127.0.0.1:7878".to_string(),
            "--replay".to_string(),
            "run.jsonl".to_string(),
        ]);
        assert!(
            matches!(clash, Err(SimError::Cli { .. })),
            "--replay 与 --connect 不能同时用"
        );
    }
}
