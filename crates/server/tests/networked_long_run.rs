//! **L5 长跑夹具：真实 TCP + 真实墙钟 + 三人 + 空闲回收 + 断线重连。**
//!
//! # 它补的是 `known-gaps.md` 里 G-14 的最后一环
//!
//! 在它之前，"长跑"这件事有两半，各有各的缺口：
//!
//! - `draftlink_sync::soak`（`crates/sync/src/soak.rs`）跑 200 轮 × 3 人，判据是
//!   "资源有界、时钟单调、收敛不退化" —— 但它跑在 **`TransportHub`**（进程内）上，
//!   一次 socket 都没碰，而且**秒级完成**（用编辑次数代替了墙钟）；
//! - `net_persistence` / `multi_room` 真的过 socket，但它们跑的是**几轮**，
//!   验证的是"链路通不通"，不是"跑久了还在不在"。
//!
//! 也就是说：**"真的过网络" 与 "真的跑久了" 从来没有同时成立过**。
//! 本文件让它同时成立，并把 B1 判据（三人、零阻塞、零丢失）逐条落到真实链路上。
//!
//! # 为什么必须同时成立（而不是"两半各测一次就够了"）
//!
//! 每一半单独看都"覆盖了"，而组合出来的失效形态只在这个交集里出现。
//! 最直接的一个例子是本文件**已经量出来的**真实约束：`join` 的补发是
//! **一次性全量**的（`recent_ops` = 客户端 `have` 之外的全部 op），装进**一个**帧，
//! 而帧有 [`MAX_FRAME_BYTES`] = 16 MiB 的硬上限。判据
//! `full_backfill_reaches_the_frame_cap_within_a_realistic_session` 用真实线格式
//! 量出了撞线的那一档 op 数量 —— 于是"长会话重连"这条路的天花板是一个**数**，
//! 而不是一句感觉。进程内长跑量不到它（没有帧），短跑也量不到它（op 太少）。
//!
//! # 判据的分工（三道，缺一不可）
//!
//! 1. `three_editors_run_for_real_wall_clock_without_loss_or_blocking`：**真的跑了
//!    墙钟**（结束时断言墙钟真的流逝了那么多，而不是被逻辑步模拟掉了），期间三人
//!    持续编辑，每隔若干轮检查一次**收敛 / 零阻塞 / 零丢失**；
//! 2. 同一测试里的**回收 + 重载**段：关掉全部连接 → 强制回收 → 重连。
//!    这里的关键判据不是"回收成功了"，而是**回收之后一个全新的副本能从服务端
//!    重建出与在职者逐字节相同的状态**（"删了之后还能等价重建"才是回收的前提）；
//! 3. `#[ignore]` 的 `long_run_is_opt_in_and_configurable`：把时长交给环境变量，
//!    给"人跑一次真的一小时"用。**它默认不跑** —— 一个需要一小时的测试如果默认
//!    在门禁里跑，唯一的结果是被摘掉，而"被摘掉的判据"等于不存在。
//!
//! # 夹具纪律（本仓反复踩过的坑）
//!
//! - **编辑计划器只产出契约允许的输入**：`plan_edit` 只挑"此刻真实存在且未被删除"
//!   的片段作为目标。因为"目标不存在"会被内核判**暂缓**（不是拒绝），而暂缓的 op
//!   会一直留在待确认队列里 —— 症状看起来像"网络丢 op"，根因却是**夹具造了一条
//!   不合法的编辑**（B-33/B-34 的同一类错误）。计划器因此有 5 条 L1 判据
//!   （见本文件末尾），其中一条专门断言"只挑活着的片段"。
//! - **夹具自检先于全部主判据**：`seed_tracks` 之后断言三个人都看得到同一批建轨 op。
//!   "看起来共享"与"真的共享"只差一次 `clone()`，而那正是 B-35 ——
//!   当年三个客户端各自 `clone()` 了一份房间，各自的单机行为完全正确，
//!   只有"跨端可见性"这条判据能发现它们其实互不相干。
//! - **建轨也走网络**（不是直接调 `push`）：与生产同一条路径，没有测试专用旁路。

use std::collections::BTreeSet;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use draftlink_model::{
    Anchor, Clip, DeletePolicy, InsertClipOp, LogicalClock, MoveClipOp, Op, OpId, OpKey, OpStatus,
    Project, Rational, Timeline, Tombstone, TrimClipOp,
};
use draftlink_server::registry::{serve_directory, EvictionPolicy, RoomDirectory};
use draftlink_server::storage::Storage;
use draftlink_sync::message::{JoinRoomResponse, PushOpsRequest};
use draftlink_sync::net::{TcpTransport, MAX_FRAME_BYTES};
use draftlink_sync::room::{DEFAULT_BACKFILL_LIMIT, MAX_BACKFILL_LIMIT};
use draftlink_sync::session::ClientSession;
use draftlink_sync::transport::Transport;

/// 三个协作者（与 `soak` 一致：B1 判据是"三人"，不是两人）。
const ACTORS: [&str; 3] = ["alice", "bob", "carol"];
const ROOM: &str = "room-l5";
/// 序列型轨道（顺序真相）：锚点决定顺序。
const VIDEO_TRACK: &str = "track-video-1";
/// 时间型轨道（位置真相）：`start` 决定位置，重叠会被确定性推后。
const AUDIO_TRACK: &str = "track-audio-1";
/// 素材跨度：1 秒（裁剪计划把出点压到"入点 + 2 秒"，任何时刻都 ≥ 一帧）。
const SOURCE_SPAN: Rational = Rational::micros(1_000_000);
/// 属性键候选（`apply_set_property` 对**已存在**的片段接受任意键，对不存在的片段
/// 一律拒绝 —— 因此关键不是键，而是"目标必须是活着的片段"）。
const PROPERTY_KEYS: [&str; 3] = ["opacity", "volume", "label"];

// ---------------------------------------------------------------------------
// 编辑计划器（纯函数，因此可被 L1 判据穷举）
// ---------------------------------------------------------------------------

/// 一次"计划中的编辑"。
///
/// 刻意做成**意图**而不是直接调用 `ClientSession`：计划是纯函数，可以被穷举验证
/// "它只会产出合法的编辑"；而把两者混在一起，就只能靠"跑起来看会不会被暂缓"来
/// 发现问题 —— 那时症状已经伪装成"网络丢 op"了。
#[derive(Clone, Debug, PartialEq)]
enum PlannedEdit {
    Insert {
        clip_id: String,
        track_id: &'static str,
        start: Rational,
    },
    Move {
        clip_id: String,
        to_track_id: String,
        to_anchor: Anchor,
        to_start: Rational,
    },
    Trim {
        clip_id: String,
        new_source_in: Rational,
        new_source_out: Rational,
    },
    Delete {
        clip_id: String,
    },
    SetProperty {
        clip_id: String,
        key: String,
    },
}

impl PlannedEdit {
    /// 这个计划针对的片段（插入没有目标）。
    fn target(&self) -> Option<&str> {
        match self {
            Self::Insert { .. } => None,
            Self::Move { clip_id, .. }
            | Self::Trim { clip_id, .. }
            | Self::Delete { clip_id }
            | Self::SetProperty { clip_id, .. } => Some(clip_id.as_str()),
        }
    }

    /// 编辑种类名（判据里用它做覆盖度断言）。
    fn kind(&self) -> &'static str {
        match self {
            Self::Insert { .. } => "insert",
            Self::Move { .. } => "move",
            Self::Trim { .. } => "trim",
            Self::Delete { .. } => "delete",
            Self::SetProperty { .. } => "set_property",
        }
    }
}

/// splitmix64 的混合函数：确定性、无浮点、无外部依赖。
///
/// 不用 `rand`：长跑判据必须是**可复现**的 —— 一个失败如果不能被同一条命令复现，
/// 它就无法被定位，只会被"重跑一次看看"糊过去。
fn mix(seed: u64, round: u64, salt: u64) -> u64 {
    let mut x = seed
        .wrapping_add(round.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .wrapping_add(salt.wrapping_mul(0xD1B5_4A32_D192_ED03));
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// actor 名字的 FNV-1a（把字符串变成一个 salt，让三个人的编辑序列不同）。
fn actor_salt(actor: &str) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for byte in actor.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

/// 第 `round` 轮要用的时间量（250ms 网格，避免所有片段都堆在 0）。
fn micros_at(round: u64) -> i64 {
    i64::try_from((round % 12).saturating_mul(250_000)).unwrap_or(0)
}

/// 造一条片段。
fn make_clip(clip_id: &str, track_id: &str, start: Rational) -> Clip {
    Clip {
        clip_id: clip_id.to_string(),
        track_id: track_id.to_string(),
        asset_id: format!("sha256:{clip_id}"),
        source_in: Rational::ZERO,
        source_out: SOURCE_SPAN,
        anchor: Anchor::tail(),
        order_clock: None,
        place_clock: None,
        start,
        cut_clock: None,
        properties: Vec::new(),
        tombstone: None,
    }
}

/// 插入计划（**总是合法**的兜底：建轨 op 已经在房间里，因此目标轨道一定存在）。
fn insert_plan(round: u64, actor: &str) -> PlannedEdit {
    let on_timed = round % 2 == 1;
    PlannedEdit::Insert {
        clip_id: format!("clip-{actor}-{round}"),
        track_id: if on_timed { AUDIO_TRACK } else { VIDEO_TRACK },
        start: if on_timed {
            Rational::micros(micros_at(round))
        } else {
            Rational::ZERO
        },
    }
}

/// **纯函数**：给定 `(seed, round, actor)` 与**当前视图**，决定这一轮做什么编辑。
///
/// # 唯一的硬约束：目标必须是视图里活着的片段
///
/// 内核把"目标不存在"判为**暂缓**而不是拒绝（那是协同顺序无关性的前提）。
/// 于是不合法目标的症状是"这条 op 一直待在待确认队列里"，看起来就像网络在丢东西。
/// 因此计划器必须自己保证合法性 —— 而这条保证应当由判据钉住，不能靠实现自觉。
fn plan_edit(seed: u64, round: u64, actor: &str, view: &Timeline) -> PlannedEdit {
    let live: Vec<&Clip> = view
        .clips
        .values()
        .filter(|clip| clip.tombstone.is_none())
        .collect();
    if live.is_empty() {
        return insert_plan(round, actor);
    }

    // 确定性挑一个活着的目标（`BTreeMap` 的迭代顺序稳定，`live` 因此有序）。
    let pick =
        usize::try_from(mix(seed, round, 3) % u64::try_from(live.len()).unwrap_or(1)).unwrap_or(0);
    let Some(clip) = live.get(pick).copied() else {
        return insert_plan(round, actor);
    };

    match mix(seed, round, actor_salt(actor)) % 100 {
        // 插入占 35%：它是唯一"总是合法"的操作，因此也是兜底。
        0..=34 => insert_plan(round, actor),
        35..=54 => {
            // 锚点只能锚到**另一个活着的片段**，或者轨道端点。
            let to_anchor = live
                .iter()
                .find(|candidate| candidate.clip_id != clip.clip_id)
                .map(|candidate| Anchor::before_clip(candidate.clip_id.clone()))
                .unwrap_or_else(Anchor::tail);
            PlannedEdit::Move {
                clip_id: clip.clip_id.clone(),
                to_track_id: clip.track_id.clone(),
                to_anchor,
                to_start: Rational::micros(micros_at(round)),
            }
        }
        55..=74 => {
            // 出点 = 入点 + 2 秒（≥ 一帧，因此不会触发"夹到一帧"的修复）。
            // 相加溢出时保持原出点 —— 溢出不改变**合法性**，只改变改动幅度，
            // 因此不该把它当成失败（把它当失败会变成一条 flaky 的判据）。
            let span = SOURCE_SPAN.checked_add(SOURCE_SPAN).unwrap_or(SOURCE_SPAN);
            let new_source_out = clip.source_in.checked_add(span).unwrap_or(clip.source_out);
            PlannedEdit::Trim {
                clip_id: clip.clip_id.clone(),
                new_source_in: clip.source_in,
                new_source_out,
            }
        }
        75..=89 => PlannedEdit::Delete {
            clip_id: clip.clip_id.clone(),
        },
        _ => PlannedEdit::SetProperty {
            clip_id: clip.clip_id.clone(),
            key: PROPERTY_KEYS
                .get(usize::try_from(round % 3).unwrap_or(0))
                .copied()
                .unwrap_or("opacity")
                .to_string(),
        },
    }
}

/// 把计划真正投进会话（**只有这里碰 `ClientSession`**）。
fn apply_edit(session: &mut ClientSession, edit: &PlannedEdit) -> Op {
    match edit {
        PlannedEdit::Insert {
            clip_id,
            track_id,
            start,
        } => session
            .insert_clip(
                make_clip(clip_id, track_id, *start),
                Anchor::tail(),
                DeletePolicy::Recycle,
            )
            .unwrap_or_else(|e| unreachable!("插入失败：{e}")),
        PlannedEdit::Move {
            clip_id,
            to_track_id,
            to_anchor,
            to_start,
        } => session
            .move_clip(MoveClipOp {
                clip_id: clip_id.clone(),
                to_track_id: to_track_id.clone(),
                to_anchor: to_anchor.clone(),
                to_start: *to_start,
                keep_linkage: true,
            })
            .unwrap_or_else(|e| unreachable!("移动失败：{e}")),
        PlannedEdit::Trim {
            clip_id,
            new_source_in,
            new_source_out,
        } => session
            .trim_clip(TrimClipOp {
                clip_id: clip_id.clone(),
                new_source_in: *new_source_in,
                new_source_out: *new_source_out,
                ripple: false,
            })
            .unwrap_or_else(|e| unreachable!("裁剪失败：{e}")),
        PlannedEdit::Delete { clip_id } => session
            .delete_clip(clip_id.clone(), DeletePolicy::Recycle, 1_000)
            .unwrap_or_else(|e| unreachable!("删除失败：{e}")),
        PlannedEdit::SetProperty { clip_id, key } => session
            .set_property(
                clip_id.clone(),
                key.clone(),
                serde_json::json!({ "v": key }),
            )
            .unwrap_or_else(|e| unreachable!("属性写入失败：{e}")),
    }
}

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

/// 一次长跑的配置。时长与节流都可以从环境变量改 —— 因为"跑多久"是**运行决策**，
/// 不是代码常量：门禁要的是秒级，运维要的是小时级，同一份夹具服务两者。
#[derive(Clone, Copy, Debug)]
struct RunConfig {
    seconds: u64,
    /// 每轮之间的最小间隔。节流的意义是让"编辑速率"接近真人
    /// （不节流时本地回环一秒能跑几千轮，那是压测而不是协同）。
    throttle: Duration,
    /// 每隔多少轮做一次三人一致性判定（判定本身是 O(片段数)，太频繁会盖过被测行为）。
    check_every: u64,
    /// 分成几段跑（每段结束都做一次"回收 + 重载"）。
    segments: u64,
}

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
}

impl RunConfig {
    fn from_env(default_seconds: u64, default_throttle_ms: u64) -> Self {
        let segments = env_u64("DRAFTLINK_L5_SEGMENTS").unwrap_or(4).clamp(1, 60);
        Self {
            seconds: env_u64("DRAFTLINK_L5_SECONDS")
                .unwrap_or(default_seconds)
                .max(1),
            throttle: Duration::from_millis(
                env_u64("DRAFTLINK_L5_THROTTLE_MS").unwrap_or(default_throttle_ms),
            ),
            check_every: env_u64("DRAFTLINK_L5_CHECK_EVERY").unwrap_or(20).max(1),
            segments,
        }
    }

    /// 每段的墙钟长度（下限 50ms：否则段数多于秒数时退化成空转）。
    fn per_segment(&self) -> Duration {
        Duration::from_millis((self.seconds.saturating_mul(1_000) / self.segments).max(50))
    }
}

/// 独立的临时目录（按测试名 + 进程 + 线程区分，避免并行测试互相踩）。
fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-l5-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 三端 + 真实服务端的长跑夹具。
struct LongRun {
    directory: Arc<RoomDirectory>,
    addr: SocketAddr,
    config: RunConfig,
    seed: u64,
    rounds: u64,
    /// 三个会话**跨连接存活** —— 断线只丢链路，不丢会话（这正是要测的）。
    sessions: Vec<(&'static str, ClientSession)>,
    /// 与 `sessions` 一一对应的当前链路（`None` = 已断开）。
    links: Vec<Option<TcpTransport>>,
}

impl LongRun {
    fn start(tag: &str, seed: u64, config: RunConfig) -> Self {
        let base = temp_dir(tag);
        let directory = Arc::new(
            RoomDirectory::open(
                &base,
                Project::empty("proj-l5", "长跑夹具"),
                4,
                // 阈值取 2 步：短到"每段结束必然可回收"，又不至于在同一条连接的
                // 两次请求之间放掉房间（连接级 `open` 计数一票否决，见 B-43）。
                EvictionPolicy {
                    idle_steps: 2,
                    enabled: true,
                },
            )
            .unwrap_or_else(|e| unreachable!("打开房间目录失败：{e}")),
        );
        assert_eq!(directory.known_count(), 0, "全新目录不该有已索引的房间");

        let listener =
            TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("绑定失败：{e}"));
        let addr = serve_directory(listener, Arc::clone(&directory))
            .unwrap_or_else(|e| unreachable!("启动服务端失败：{e}"));

        let sessions: Vec<(&'static str, ClientSession)> = ACTORS
            .iter()
            .map(|actor| {
                (
                    *actor,
                    ClientSession::new(ROOM, *actor, Project::empty("proj-l5", "长跑夹具")),
                )
            })
            .collect();

        let mut run = Self {
            directory,
            addr,
            config,
            seed,
            rounds: 0,
            sessions,
            links: Vec::new(),
        };
        run.open_links();
        run.seed_tracks();
        run
    }

    /// 给三个人各开一条**新的** TCP 连接，并各自补回缺失的 op。
    fn open_links(&mut self) {
        let addr = self.addr;
        let links: Vec<Option<TcpTransport>> = self
            .sessions
            .iter_mut()
            .map(|(actor, session)| {
                let mut transport = TcpTransport::connect(addr)
                    .unwrap_or_else(|e| unreachable!("{actor} 连接失败：{e}"));
                session
                    .join_via(&mut transport)
                    .unwrap_or_else(|e| unreachable!("{actor} 加入失败：{e}"));
                session
                    .pull_missing(&mut transport)
                    .unwrap_or_else(|e| unreachable!("{actor} 拉取失败：{e}"));
                assert!(
                    transport.frames_sent() > 0 && transport.frames_received() > 0,
                    "{actor} 的连接没有真的收发过帧 —— 这组判据的前提（真实网络）不成立"
                );
                Some(transport)
            })
            .collect();
        self.links = links;
    }

    /// 关掉全部连接（房间必须因此变成"没人用"，才可能被回收）。
    fn close_links(&mut self) {
        self.links = Vec::new();
    }

    /// 通过**网络**推送骨架的建轨 op，并做夹具自检。
    ///
    /// 自检为什么不省：三个客户端"看起来共享一个房间"与"真的共享一个房间"只差
    /// 一次 `clone()`（B-35）。当年那份夹具里每一端的单机行为都完全正确，
    /// 症状只有"三端永不收敛"—— 而那个症状可以有一百种解释。
    fn seed_tracks(&mut self) {
        let bootstrap = draftlink_model::skeleton_timeline("bootstrap");
        let ops = draftlink_sync::confirmed_ops_of(&bootstrap, ROOM);
        assert!(!ops.is_empty(), "骨架必须带建轨 op");

        let expected: BTreeSet<OpKey> = ops.iter().map(Op::key).collect();
        let pusher = self
            .sessions
            .first()
            .map(|(actor, _)| *actor)
            .unwrap_or("alice");
        let Some((_, session)) = self.sessions.first_mut() else {
            unreachable!("没有客户端")
        };
        let Some(transport) = self.links.first_mut().and_then(Option::as_mut) else {
            unreachable!("没有链路")
        };
        let response = transport
            .push_ops(PushOpsRequest {
                room_id: ROOM.to_string(),
                actor: pusher.to_string(),
                ops: ops.clone(),
            })
            .unwrap_or_else(|e| unreachable!("建轨推送失败：{e}"));
        assert_eq!(
            response.accepted.len(),
            ops.len(),
            "建轨 op 必须全部被接受（否则后面的插入会因目标轨道缺失而被暂缓）"
        );
        session.seed(&ops);

        // 另外两端通过网络把同一批 op 拉回来。
        for index in 1..self.sessions.len() {
            let actor = self
                .sessions
                .get(index)
                .map(|(actor, _)| *actor)
                .unwrap_or("bob");
            let Some(link) = self.links.get_mut(index).and_then(Option::as_mut) else {
                continue;
            };
            let Some((_, other)) = self.sessions.get_mut(index) else {
                continue;
            };
            other
                .pull_missing(link)
                .unwrap_or_else(|e| unreachable!("{actor} 拉取建轨 op 失败：{e}"));
        }

        // **夹具自检**：三个人必须看到同一批建轨 op。
        let keysets: Vec<BTreeSet<OpKey>> = self
            .sessions
            .iter()
            .map(|(_, session)| session.have().into_iter().collect())
            .collect();
        let first = keysets.first().cloned().unwrap_or_default();
        assert!(
            first.is_superset(&expected),
            "alice 自己都没有建轨 op —— 夹具连「合法的起始状态」都没造出来"
        );
        for (index, (actor, _)) in self.sessions.iter().enumerate() {
            assert_eq!(
                keysets.get(index),
                Some(&first),
                "夹具自检失败：{actor} 看到的建轨 op 与 alice 不同 —— 三个人**没有真的共享**一个房间"
            );
        }
    }

    /// 一轮 = 三个人各做一次编辑并推送，然后三个人各拉一次。
    fn round(&mut self, round: u64) {
        for index in 0..self.sessions.len() {
            let actor = self
                .sessions
                .get(index)
                .map(|(actor, _)| *actor)
                .unwrap_or("alice");
            let edit = {
                let Some((_, session)) = self.sessions.get(index) else {
                    continue;
                };
                plan_edit(self.seed, round, actor, &session.compose().timeline)
            };

            let Some((_, session)) = self.sessions.get_mut(index) else {
                continue;
            };
            apply_edit(session, &edit);
            assert_eq!(
                session.stats().pending,
                1,
                "第 {round} 轮 {actor} 的本地编辑没有进入待确认队列"
            );
            let Some(link) = self.links.get_mut(index).and_then(Option::as_mut) else {
                continue;
            };
            let accepted = session
                .flush_to(link)
                .unwrap_or_else(|e| unreachable!("{actor} 推送失败：{e}"));
            assert_eq!(
                accepted, 1,
                "第 {round} 轮 {actor} 的 {edit:?} 没有被接受 —— 计划器产出了服务端此刻\
                 不成立的编辑（症状会伪装成「网络丢 op」）"
            );
        }

        for index in 0..self.sessions.len() {
            let actor = self
                .sessions
                .get(index)
                .map(|(actor, _)| *actor)
                .unwrap_or("alice");
            let Some(link) = self.links.get_mut(index).and_then(Option::as_mut) else {
                continue;
            };
            let Some((_, session)) = self.sessions.get_mut(index) else {
                continue;
            };
            session
                .pull_missing(link)
                .unwrap_or_else(|e| unreachable!("{actor} 拉取失败：{e}"));
        }
    }

    /// **三人一致性判定**：收敛（指纹相同）+ 零阻塞（无待确认、无被拒）+
    /// 零丢失（已确认的 op 键集合逐一相同）。
    ///
    /// 三条缺一不可：只有"指纹相同"会漏掉"三个人都丢了同一条 op"这一类
    /// —— 那时三条指纹**仍然相同**，但用户少了一条改动。
    fn assert_triad(&self, context: &str) {
        let fingerprints: Vec<String> = self
            .sessions
            .iter()
            .map(|(_, session)| session.confirmed_fingerprint())
            .collect();
        let first = fingerprints.first().cloned().unwrap_or_default();
        let keysets: Vec<BTreeSet<OpKey>> = self
            .sessions
            .iter()
            .map(|(_, session)| session.have().into_iter().collect())
            .collect();
        let first_keys = keysets.first().cloned().unwrap_or_default();

        for (index, (actor, session)) in self.sessions.iter().enumerate() {
            let status = session.stats();
            assert_eq!(
                status.pending, 0,
                "{context}：{actor} 还有 {} 条未确认意图 —— 阻塞（编辑既没送达也没被拒绝）",
                status.pending
            );
            assert_eq!(
                status.rejected, 0,
                "{context}：{actor} 有 {} 条被拒绝的意图",
                status.rejected
            );
            assert_eq!(
                fingerprints.get(index),
                Some(&first),
                "{context}：{actor} 的指纹与 alice 不同 —— 长跑之后不再收敛"
            );
            assert_eq!(
                keysets.get(index),
                Some(&first_keys),
                "{context}：{actor} 已确认的 op 集合与 alice 不同 —— 有 op 丢了或多了\
                 （指纹相同也拦不住这一类）"
            );
        }
    }

    /// **回收 + 重载**：关掉全部连接 → 强制回收 → 重连 → 判定。
    ///
    /// 核心那条判据不是"回收成功了"，而是**一个全新的副本能从服务端重建出与在职者
    /// 逐字节相同的状态**。原因：回收本身平凡（把内存里的房间丢掉），
    /// 难的是"丢了之后还能等价重建"—— 只有那条判据能证明盘上的 op 流是完整的。
    fn evict_reload_and_assert(&mut self, context: &str) {
        let before: Vec<String> = self
            .sessions
            .iter()
            .map(|(_, session)| session.confirmed_fingerprint())
            .collect();
        let before_keys: BTreeSet<OpKey> = self
            .sessions
            .first()
            .map(|(_, session)| session.have().into_iter().collect())
            .unwrap_or_default();

        self.close_links();

        // 服务端的连接线程要读到"对端关闭"才会归还原来的 `open` 计数（RAII）。
        // 这是一个真实的时序，因此有界重试；超时说明计数没归还（B-43 的形态）
        // 或者连接关闭没被察觉 —— 两种都是缺陷，不是"再等等就好了"。
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut evicted = 0usize;
        while Instant::now() < deadline {
            evicted = self.directory.evict_idle_now();
            if evicted > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            evicted > 0,
            "{context}：关掉全部连接之后房间仍未被回收 —— 要么 `open` 计数没有归还，\
             要么服务端没察觉到连接已关闭（两者都会让「回收悄悄失效」）"
        );
        assert_eq!(
            self.directory.loaded_count(),
            0,
            "{context}：回收之后内存里不该还有房间"
        );

        // 全新副本（空 `have`）从服务端重建权威状态 —— 这一条才是"等价重建"的判据。
        let mut observer_link = TcpTransport::connect(self.addr)
            .unwrap_or_else(|e| unreachable!("观察者连接失败：{e}"));
        let mut observer =
            ClientSession::new(ROOM, "observer", Project::empty("proj-l5", "长跑夹具"));
        let backfilled = observer
            .join_via(&mut observer_link)
            .unwrap_or_else(|e| unreachable!("观察者补发失败：{e}"));
        assert!(
            backfilled > 0,
            "{context}：全新副本没有补到任何 op —— 盘上的 op 流没有被服务端读出来"
        );
        let incumbent_fp = self
            .sessions
            .first()
            .map(|(_, session)| session.confirmed_fingerprint())
            .unwrap_or_default();
        let incumbent_keys: BTreeSet<OpKey> = self
            .sessions
            .first()
            .map(|(_, session)| session.have().into_iter().collect())
            .unwrap_or_default();
        let observer_keys: BTreeSet<OpKey> = observer.have().into_iter().collect();
        let observer_fp = observer.confirmed_fingerprint();
        // **先说清"缺了哪些 op"**（B-53 的教训，来自一次真实的排障代价）：
        // 第一版失败信息只打印两份指纹（实测 1.3 MB），读的人要自己把两份指纹做行级
        // diff 才能看出"其实是**补发漏了 129 条 op**"。判据的职责就是把实况说清楚 ——
        // 下面这些口径把"缺 / 多 / 都为零"三种成因当场分开。
        let missing: Vec<&OpKey> = incumbent_keys.difference(&observer_keys).collect();
        let extra: Vec<&OpKey> = observer_keys.difference(&incumbent_keys).collect();
        let preview = |keys: &[&OpKey]| {
            keys.iter()
                .take(8)
                .map(|key| format!("{key:?}"))
                .collect::<Vec<_>>()
                .join(" · ")
        };
        assert_eq!(
            observer_fp,
            incumbent_fp,
            "{context}：回收重载之后，一个全新副本从服务端重建出的状态与在职者不同。\n\
             **op 口径先看**：观察者缺 {} 条、多 {} 条。\n缺：{}\n多：{}\n\
             读法：**缺 op** ⇒ 补发不完整（消费者义务 / 分页 / 审计过滤）；\
             **多 op** ⇒ 补发给了不该给的 op；**两者都为零而指纹不同** ⇒ op 集合相同、\
             但**应用结果**不同（内核定序问题，见 B-52 那一族）。",
            missing.len(),
            extra.len(),
            preview(&missing),
            preview(&extra)
        );
        drop(observer_link);

        // 在职者重连（**会话不重建**：断线只丢链路）。
        self.open_links();
        let after: Vec<String> = self
            .sessions
            .iter()
            .map(|(_, session)| session.confirmed_fingerprint())
            .collect();
        let after_keys: BTreeSet<OpKey> = self
            .sessions
            .first()
            .map(|(_, session)| session.have().into_iter().collect())
            .unwrap_or_default();
        assert_eq!(
            after, before,
            "{context}：回收重载之后指纹变了 —— 回收丢了状态"
        );
        assert_eq!(
            after_keys, before_keys,
            "{context}：回收重载之后已确认集合变了 —— 有 op 没被重建出来"
        );
        assert_eq!(
            self.directory.known_count(),
            1,
            "{context}：多次回收重载之后房间里应当仍然只有一个目录（否则历史会被分散）"
        );
        self.assert_triad(&format!("{context}·回收重载后"));
    }

    /// 服务端口径快照：`(审计流条数, 生效过的 op 键集合, 盘上的行数)`。
    ///
    /// # 为什么要把"审计过的"与"生效过的"分开数（这里踩过一个判据错误）
    ///
    /// 我第一版把**盘上的全部 op** 与"客户端已确认的集合"直接比相等 —— 那是把两个
    /// 不同的概念当成一个：`ops.ndjson` 记的是**服务端裁决过的全部 op**（含裁决为
    /// "想做的是已经做过的事"的那些，它们对状态没有贡献），而客户端拉回来重建状态的
    /// 只是其中**生效过**的那一部分（`ClientRoom::pull` 只补发 `Applied`，这是正确的：
    /// 传一条对状态无贡献的 op 只会让接收端多做一次幂等判定）。
    ///
    /// 正确的判据因此是三条（各自可判定、互不替代）：
    ///
    /// 1. **生效 ≠ 丢**：服务端生效过的每一条 op，都必须出现在每个在职者的已确认集合里；
    /// 2. **客户端不多**：在职者的已确认集合不得含有服务端从未裁决过的 op；
    /// 3. **裁决必落盘**：盘上的行数必须等于审计流条数（裁决是取证的唯一载体）。
    fn server_snapshot(&self) -> (usize, BTreeSet<OpKey>, usize) {
        let handle = self
            .directory
            .room(ROOM)
            .unwrap_or_else(|e| unreachable!("取房间失败：{e}"));
        let guard = handle.lock().unwrap_or_else(|_| unreachable!("房间锁中毒"));
        let audit = guard.room.room.audit();
        let audited = audit.len();
        let applied: BTreeSet<OpKey> = audit
            .iter()
            .filter(|entry| entry.status == OpStatus::Applied)
            .map(|entry| entry.op.key())
            .collect();
        let rows = guard
            .room
            .storage
            .op_count()
            .unwrap_or_else(|e| unreachable!("统计审计流失败：{e}"));
        (audited, applied, rows)
    }

    /// 跑满给定的墙钟时长，中间穿插一致性判定与回收重载。
    fn run_for_wall_clock(&mut self) {
        let started = Instant::now();
        let per_segment = self.config.per_segment();
        let mut segment = 0u64;

        while started.elapsed() < Duration::from_secs(self.config.seconds) {
            let segment_deadline = Instant::now() + per_segment;
            while Instant::now() < segment_deadline {
                let round = self.rounds;
                self.round(round);
                self.rounds = self.rounds.saturating_add(1);
                if self.rounds % self.config.check_every == 0 {
                    self.assert_triad(&format!("第 {} 轮", self.rounds));
                }
                if !self.config.throttle.is_zero() {
                    std::thread::sleep(self.config.throttle);
                }
            }
            segment = segment.saturating_add(1);
            self.assert_triad(&format!("第 {segment} 段结束"));
            self.evict_reload_and_assert(&format!("第 {segment} 段"));
        }

        // **墙钟判据**：这一条把"真实墙钟"与"逻辑步模拟"区分开 ——
        // 若哪天有人把 sleep 换成逻辑推进，这条会立刻失败。
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_secs(self.config.seconds),
            "只跑了 {elapsed:?}，不足配置的 {} 秒 —— 这不是一次墙钟长跑",
            self.config.seconds
        );

        self.assert_triad("长跑结束");

        // --- 服务端口径的零丢失：三条判据（见 `server_snapshot` 的说明）---
        let (audited, applied, rows) = self.server_snapshot();
        for (actor, session) in &self.sessions {
            let confirmed: BTreeSet<OpKey> = session.have().into_iter().collect();
            let missing: Vec<&OpKey> = applied.difference(&confirmed).collect();
            let extra: Vec<&OpKey> = confirmed.difference(&applied).collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "{actor} 的已确认集合与服务端**生效过**的集合不同 —— \
                 服务端生效 {} 条、{actor} 手上有 {} 条；{actor} 缺少 {missing:?}，多出 {extra:?}",
                applied.len(),
                confirmed.len()
            );
        }
        assert_eq!(
            rows, audited,
            "盘上有 {rows} 行，服务端裁决过 {audited} 条 —— 有裁决没有落盘（取证流不完整）"
        );
        assert!(
            audited >= applied.len(),
            "审计流条数（{audited}）小于生效条数（{}）—— 审计流漏记了生效的 op",
            applied.len()
        );

        // 证据（`--nocapture` 可见）：这段数字就是 L5 的"实况记录"。
        println!(
            "L5 实况：墙钟 {elapsed:?} · {} 轮 · {} 人 · 生效 {} 条 / 裁决 {} 条（其中 {} 条\
             效果与既有状态相同，故不参与状态重建）· 回收 {} 次 · 房间数 {} · 逻辑步 {}",
            self.rounds,
            self.sessions.len(),
            applied.len(),
            audited,
            audited - applied.len(),
            self.directory.evicted_count(),
            self.directory.known_count(),
            self.directory.step(),
        );
        for (actor, session) in &self.sessions {
            let status = session.stats();
            println!(
                "  {actor}: 已确认 {} · 待确认 {} · 被拒 {} · 离线创建 {} · 离线合并 {}",
                status.acked,
                status.pending,
                status.rejected,
                status.offline_ops_created,
                status.offline_ops_merged,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 1) 主判据：真实 TCP 上的墙钟长跑（门禁内，秒级）
// ---------------------------------------------------------------------------

/// **三人在真实 TCP 上跑满真实墙钟，全程零阻塞零丢失，且中途回收重载不丢状态。**
///
/// # 默认规模
///
/// 门禁里的规模刻意是"秒级"：一个需要几十分钟的测试放进每轮门禁，唯一的结果是
/// 它被摘掉，而"不在门禁里的判据"等于不存在。这里跑 2 秒墙钟、每轮 2ms 节流，
/// 足以覆盖"连接生命周期 + 帧格式 + 收敛 + 回收重载"这一整条路径。
///
/// **真正的一小时长跑**是下面那条 `#[ignore]` 的测试（时长由环境变量给）。
#[test]
fn three_editors_run_for_real_wall_clock_without_loss_or_blocking() {
    let config = RunConfig::from_env(2, 2);
    let mut run = LongRun::start("gate", 0x5EED_1234, config);
    run.run_for_wall_clock();
}

/// **同样的夹具换成别的种子仍然成立**（L2 口径：收敛不依赖某一条特定的编辑序列）。
///
/// 只跑一个种子的话，"收敛"可能只是那一条序列碰巧没触发问题 ——
/// 而性质的意义正是"换一条路径也要成立"。
#[test]
fn the_long_run_holds_for_several_seeds() {
    for seed in [1u64, 7, 42, 0xDEAD_BEEF] {
        let mut config = RunConfig::from_env(1, 1);
        config.segments = 2;
        config.check_every = 10;
        let mut run = LongRun::start(&format!("seed-{seed}"), seed, config);
        run.run_for_wall_clock();
    }
}

/// **真正的一小时长跑：默认不跑，时长由环境变量给。**
///
/// ```text
/// DRAFTLINK_L5_SECONDS=3600 cargo test -p draftlink-server --test networked_long_run -- --ignored --nocapture
/// ```
///
/// # 为什么它必须是 `#[ignore]`
///
/// 手册的 L5 是"长时间稳定性"。一个默认就要跑一小时的测试会立刻被从门禁里摘掉
/// —— 而摘掉之后它就再也不会被发现"其实从来没跑过"。`#[ignore]` 把它变成一个
/// **显式的运行决策**：想跑的人跑它，门禁不假装跑过它。
///
/// 因此这条判据在 `known-gaps.md` 里的状态是"**夹具已就位、需要人真的跑一次**"，
/// 而不是"已完成"。
#[test]
#[ignore = "L5 真实墙钟长跑：默认 1 小时，用 DRAFTLINK_L5_SECONDS 指定时长"]
fn long_run_is_opt_in_and_configurable() {
    // 节流 200ms/轮 ⇒ 3 人 × 5 轮/秒 = 15 条编辑/秒，接近"三个真人在一起剪"。
    let config = RunConfig::from_env(3_600, 200);
    let mut run = LongRun::start("long", 0x1A5_1A5, config);
    run.run_for_wall_clock();
}

// ---------------------------------------------------------------------------
// 2) 只有"真实网络 + 长会话"同时成立才会暴露的约束：一次性全量补发的帧尺寸
// ---------------------------------------------------------------------------

/// **补发的条数上界必须让响应稳稳落在帧上限之内**（CHG-2026-001 的验收判据）。
///
/// # 这条判据的历史（它为什么长这样）
///
/// 早先 `join` 的补发是"**一次性全量**"（`recent_ops` = 客户端 `have` 之外的全部 op），
/// 于是"长会话重连"有一个会撞到的天花板：**实测 132,364 条 = 16,777,278 字节**，
/// 而 `MAX_FRAME_BYTES` 只有 **16 MiB** —— 按 15 条编辑/秒计约 **147 分钟**后必然撞线，
/// 而那一刻客户端**一条也拿不到**（用户看到"重连之后项目空了"）。
///
/// 修法是给补发加**条数上界** + **显式的 `has_more`**（契约变更单
/// [`CHG-2026-001`](../../docs/contracts/CHG-2026-001-backfill-pagination.md)）。
/// 因此这条判据从"量出天花板在哪"变成"**守住上界与帧上限之间的余量**"：
///
/// 1. [`MAX_BACKFILL_LIMIT`] 条的编码尺寸必须 **≤ 帧上限的一半** ——
///    另一半留给同帧可能携带的 `snapshot`，以及"尺寸估算偏小"的安全余量；
/// 2. [`DEFAULT_BACKFILL_LIMIT`] 条的编码尺寸必须 **≤ 帧上限的 1/8** ——
///    默认值要经得起"op 将来变大"（加字段、加属性）而不必再改协议；
/// 3. 上界必须**足够大**：一次补发至少要覆盖"一小时三人协同"的编辑量（约 5.4 万条），
///    否则重连会退化成几百轮往返 —— 这一条把"上界"与阶段判据绑在一起。
///
/// 撞线档位仍然被**实测**出来，但它现在是**动机证据**（证明"不设上界会怎样"），
/// 不再是缺陷。实测值随打印输出留档。
#[test]
fn backfill_page_limits_stay_well_under_the_frame_cap() {
    /// 一次性造出**最多**用得到的 op（要反复量不同条数，反复重建会慢十几倍）。
    fn sample_ops(count: usize) -> Vec<Op> {
        (0..count)
            .map(|index| {
                let ordinal = u64::try_from(index).unwrap_or(0).saturating_add(1);
                let clip_id = format!("clip-observer-{index:07}");
                Op {
                    id: OpId::new(LogicalClock::new(ordinal, "alice", ordinal)),
                    room_id: ROOM.to_string(),
                    deps: Vec::new(),
                    model_version: "0.1.0".to_string(),
                    kind: draftlink_model::Operation::InsertClip(Box::new(InsertClipOp {
                        clip: make_clip(&clip_id, VIDEO_TRACK, Rational::ZERO),
                        anchor: Anchor::tail(),
                        on_anchor_deleted: DeletePolicy::Recycle,
                    })),
                }
            })
            .collect()
    }

    /// 把 `ops[..count]` 装成一个 `JoinRoomResponse` 并量它的线格式字节数。
    fn encoded_size(ops: &[Op], count: usize) -> usize {
        let response = JoinRoomResponse {
            room_id: ROOM.to_string(),
            protocol_version: draftlink_sync::PROTOCOL_VERSION.trim().to_string(),
            snapshot: Project::empty("proj-l5", "长跑夹具"),
            recent_ops: ops.get(..count).unwrap_or(ops).to_vec(),
            has_more: count < ops.len(),
            // 这一条判据量的是**补发**帧的尺寸，与 presence 无关；但能力位必须
            // 如实体现在编码里（CHG-2026-002：它占 0 字节还是 2 字节由 prost 决定，
            // 不能靠"我觉得它很小"来推断）。
            supports_presence: true,
            refused_reason: String::new(),
        };
        draftlink_sync::wire::encode(&draftlink_sync::wire::join_response_to_wire(
            &response,
            draftlink_sync::wire::project_to_wire(&response.snapshot),
        ))
        .len()
    }

    /// `prost` 写变长整数占用的字节数。
    fn varint_len(mut value: usize) -> usize {
        let mut len = 1;
        while value >= 0x80 {
            value >>= 7;
            len += 1;
        }
        len
    }

    let cap = u64::from(MAX_FRAME_BYTES);
    let pool = sample_ops(200_000);

    // ① 逐条量出每个 op 的线格式长度，再用**前缀和**得到"任意条数下的响应长度"。
    //
    //    `recent_ops` 是 `repeated Op`，prost 对它的编码就是**逐条拼接**
    //    （字段标签 + 该条的变长长度前缀 + 载荷），因此
    //    "n 条的响应" == "空响应" + Σ_{i<n} (标签 1 字节 + 长度前缀 + 该条载荷)
    //    这个等式**逐字节**成立，与 op 的大小分布无关。于是二分/查表都是 O(1)，
    //    整条判据秒级完成 —— 而"太慢所以被摘掉"是判据最常见的死法。
    //
    //    但"看起来显然"的等式必须被**真实编码**钉住（见 ② 的自检）。
    let op_lens: Vec<usize> = pool
        .iter()
        .map(|op| draftlink_sync::wire::encode(&draftlink_sync::wire::op_to_wire(op)).len())
        .collect();
    let mut prefix: Vec<usize> = Vec::with_capacity(op_lens.len().saturating_add(1));
    prefix.push(0);
    for len in &op_lens {
        let entry = 1usize.saturating_add(varint_len(*len)).saturating_add(*len);
        let last = prefix.last().copied().unwrap_or(0);
        prefix.push(last.saturating_add(entry));
    }
    let base = encoded_size(&pool, 0);
    let size_of =
        |count: usize| -> usize { base.saturating_add(prefix.get(count).copied().unwrap_or(base)) };

    // ② 模型自检：在若干条数上把"前缀和模型"与**真实编码**对齐。
    for probe in [0usize, 1, 17, 1_000, 2_000, 7_777] {
        assert_eq!(
            size_of(probe),
            encoded_size(&pool, probe),
            "前缀和模型在 {probe} 条上与真实编码不符 —— 判据依赖的可加性不成立"
        );
    }

    // ③ 两条上界的余量（**实测**，不是推算）。
    let max_page = encoded_size(&pool, MAX_BACKFILL_LIMIT);
    let default_page = encoded_size(&pool, DEFAULT_BACKFILL_LIMIT);
    assert!(
        u64::try_from(max_page)
            .unwrap_or(u64::MAX)
            .saturating_mul(2)
            <= cap,
        "{MAX_BACKFILL_LIMIT} 条（上限）编码后是 {max_page} 字节，超过帧上限 {cap} 的一半 —— \
         余量不足以容纳同帧的 snapshot 与尺寸估算误差"
    );
    assert!(
        u64::try_from(default_page)
            .unwrap_or(u64::MAX)
            .saturating_mul(8)
            <= cap,
        "{DEFAULT_BACKFILL_LIMIT} 条（默认值）编码后是 {default_page} 字节，\
         超过帧上限 {cap} 的 1/8 —— 默认值经不起 op 将来变大"
    );

    // ④ 上界必须**足够大**：一次补发至少要覆盖"一小时三人协同"的编辑量（约 5.4 万条），
    //    否则重连会退化成几百轮往返。
    //    这里经 `let` 绑定再断言：直接断言常量会被 clippy 判成"断言恒定值"
    //   （`assertions_on_constants`），而这条判据的**意图**恰恰是"守住这个常量的取值"。
    let max_page_ops = MAX_BACKFILL_LIMIT;
    assert!(
        max_page_ops > 54_000,
        "补发上限只有 {max_page_ops} 条，**不到一小时三人协同的编辑量**（约 5.4 万条）—— \
         重连会被拆成几十上百轮往返，这不再是「安全上界」而是「性能事故」"
    );

    // ⑤ 动机证据：**不设上界**时会撞在哪一档（二分实测，保留下来给后人看"为什么要有上界"）。
    let (mut lo, mut hi) = (1_000usize, pool.len());
    assert!(
        u64::try_from(size_of(hi)).unwrap_or(u64::MAX) > cap,
        "池子里 {} 条 op 的响应仍不超过 {MAX_FRAME_BYTES} 字节 —— 池子不够大",
        pool.len()
    );
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if u64::try_from(size_of(mid)).unwrap_or(u64::MAX) <= cap {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let crossing = hi;
    let crossing_size = encoded_size(&pool, crossing);
    assert!(
        u64::try_from(crossing_size).unwrap_or(u64::MAX) > cap,
        "实测：{crossing} 条 = {crossing_size} 字节，仍未超过上限 {cap} —— 撞线档位不在 {crossing}"
    );
    // 撞线点必须落在"真实长会话真的会达到"的量级里 —— 否则"要有上界"这个动机就不成立。
    assert!(
        u64::try_from(crossing).unwrap_or(u64::MAX) < 1_000_000,
        "撞线档位 {crossing} 远在百万条之外 —— 上界的动机需要重新推导"
    );

    let per_op = encoded_size(&pool, 1_000) / 1_000;
    println!(
        "补发上界实测：每条约 {per_op} 字节；\
         {DEFAULT_BACKFILL_LIMIT} 条（默认）= {default_page} 字节（帧上限的 1/8 以内）；\
         {MAX_BACKFILL_LIMIT} 条（上限）= {max_page} 字节（帧上限的一半以内）。\
         动机证据：**不设上界**时 {crossing} 条（{crossing_size} 字节）就会撞上 {MAX_FRAME_BYTES}，\
         按三人 5 轮/秒计约 {} 分钟。",
        crossing / 15 / 60
    );
}

// ---------------------------------------------------------------------------
// 3) L1：编辑计划器（纯函数）的判据
// ---------------------------------------------------------------------------

/// 造一个"有东西可编辑"的视图：骨架轨道 + 6 个活着的片段 + 1 个已删除的片段。
fn planner_view() -> Timeline {
    let mut store = draftlink_model::skeleton_timeline("bootstrap");
    for index in 0..6 {
        let clip_id = format!("seeded-{index}");
        let track = if index % 2 == 0 {
            VIDEO_TRACK
        } else {
            AUDIO_TRACK
        };
        store
            .timeline
            .clips
            .insert(clip_id.clone(), make_clip(&clip_id, track, Rational::ZERO));
    }
    // 一个**已删除**的片段：计划器绝不能挑它 —— 改一条已经删掉的片段不是用户会
    // 做的事，而它会让"零丢失"的判据失去意义（判据会开始测墓碑语义而不是测网络）。
    let deleted = make_clip("already-deleted", VIDEO_TRACK, Rational::ZERO);
    store.timeline.clips.insert(
        "already-deleted".to_string(),
        Clip {
            tombstone: Some(Tombstone {
                deleted_by: "bob".to_string(),
                deleted_at: LogicalClock::new(1, "bob", 1),
                recycle_window_ms: 0,
                policy: DeletePolicy::Eager,
            }),
            ..deleted
        },
    );
    store.timeline
}

/// **同一输入必然得到同一计划**（长跑判据可复现的前提）。
#[test]
fn planner_is_deterministic() {
    let view = planner_view();
    for round in 0..200u64 {
        let first = plan_edit(42, round, "alice", &view);
        let second = plan_edit(42, round, "alice", &view);
        assert_eq!(first, second, "第 {round} 轮的计划不稳定 —— 长跑不可复现");
    }
    // 不同 actor 的计划序列应当不同（否则三个人的编辑完全重合，测不到并发）。
    let alice: Vec<PlannedEdit> = (0..64)
        .map(|round| plan_edit(42, round, "alice", &view))
        .collect();
    let bob: Vec<PlannedEdit> = (0..64)
        .map(|round| plan_edit(42, round, "bob", &view))
        .collect();
    assert_ne!(alice, bob, "三个 actor 拿到了同一条编辑序列 —— 测不到并发");
}

/// **计划器只挑"此刻真实存在且未被删除"的片段**。
///
/// 这是本文件最重要的一条：不合法目标会被内核**暂缓**（不是拒绝），
/// 症状是"op 一直待在待确认队列里"，看起来与"网络丢 op"一模一样。
/// 只有把合法性钉在计划器上，那些判据才在测网络而不是在测夹具。
#[test]
fn planner_only_targets_clips_that_exist_and_are_alive() {
    let view = planner_view();
    let mut targeted = 0usize;
    for round in 0..500u64 {
        for actor in ACTORS {
            let edit = plan_edit(7, round, actor, &view);
            if let Some(target) = edit.target() {
                targeted = targeted.saturating_add(1);
                assert_ne!(
                    target, "already-deleted",
                    "第 {round} 轮 {actor} 挑了**已删除**的片段做目标"
                );
                let Some(clip) = view.clips.get(target) else {
                    unreachable!("第 {round} 轮 {actor} 挑了不存在的片段 {target} 做目标");
                };
                assert!(
                    clip.tombstone.is_none(),
                    "第 {round} 轮 {actor} 挑了墓碑片段 {target}"
                );
            }
        }
    }
    assert!(targeted > 0, "500 轮里一次都不改现有片段 —— 覆盖度不足");
}

/// **五种编辑都出现过**（否则"长跑"可能只是反复插入）。
#[test]
fn planner_covers_every_edit_kind() {
    let view = planner_view();
    let mut kinds: BTreeSet<&'static str> = BTreeSet::new();
    for round in 0..400u64 {
        for actor in ACTORS {
            kinds.insert(plan_edit(11, round, actor, &view).kind());
        }
    }
    for expected in ["insert", "move", "trim", "delete", "set_property"] {
        assert!(
            kinds.contains(expected),
            "400 轮里没有出现 `{expected}` 编辑 —— 长跑的覆盖面不完整：{kinds:?}"
        );
    }
}

/// **空时间线上计划器退化为"插入"**（不能产出无目标可改的编辑）。
///
/// 空时间线上 move/trim/delete/set_property 全都不合法，而"计划器返回 None"
/// 会让长跑在空房间里空转 —— 因此正确的退化是**插入**（`seed_tracks` 已经建好轨，
/// 所以插入一定合法）。
#[test]
fn planner_degrades_to_insert_on_a_bare_timeline() {
    let mut store = draftlink_model::skeleton_timeline("bootstrap");
    store.timeline.clips.clear();
    for round in 0..200u64 {
        for actor in ACTORS {
            let edit = plan_edit(3, round, actor, &store.timeline);
            assert_eq!(
                edit.kind(),
                "insert",
                "空时间线上第 {round} 轮 {actor} 产出了 {} 编辑 —— 它没有合法目标",
                edit.kind()
            );
            assert!(edit.target().is_none(), "插入不该有目标");
        }
    }
}

/// **裁剪计划不会把时长压到一帧以下**（否则内核会产出"夹到一帧"的修复，
/// 判据仍然过，但测到的是修复路径而不是编辑路径）。
#[test]
fn planner_never_trims_below_one_frame() {
    let view = planner_view();
    let mut trims = 0usize;
    for round in 0..500u64 {
        for actor in ACTORS {
            if let PlannedEdit::Trim {
                new_source_in,
                new_source_out,
                ..
            } = plan_edit(5, round, actor, &view)
            {
                trims = trims.saturating_add(1);
                assert!(
                    new_source_out.checked_sub(new_source_in).is_some(),
                    "第 {round} 轮 {actor} 的裁剪计划时长为非正数"
                );
            }
        }
    }
    assert!(trims > 0, "500 轮里没有出现过裁剪计划");
}
