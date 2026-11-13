//! 客户端会话：**已确认状态 + 未确认意图**的合成视图（WS2-02 / WS2-03）。
//!
//! # 它要解决的两个真实问题
//!
//! 1. **乐观编辑**：用户按下"移动"到看到画面变化之间的这段延迟不该存在。
//!    所以本地立刻生效（进 [`ClientSession::pending`]），服务端确认后才并入已确认状态。
//!    UI 显示的是**合成结果**（[`ClientSession::compose`]），于是"我说的"和"世界说的"
//!    是同一幅画面。
//!
//! 2. **离线续编**：断网时用户必须能继续剪。断网期间产生的 op 全部堆在待确认队列里，
//!    重连时一次性补发；`offline_ops_created` / `offline_ops_merged` 就是回答
//!    "断网期间的改动有没有 100% 合并"的两个计数（WS2-02 的判据）。
//!
//! # 一条容易做错的边界：**"没送到" ≠ "被拒绝"**
//!
//! - 服务端**接受**了 → `acked`（从 pending 摘掉，状态成为已确认）；
//! - 服务端**拒绝了**（目标是非法/不存在）→ `rejected`，**必须可见地提示用户**
//!   （§1.2 修复可见化）—— 静默把用户的编辑吞掉是 D0 级事故；
//! - 链路**断了**（没送到）→ **仍然留在 pending**，什么都不变。
//!
//! 把第三种当成第一种，用户会以为"已经保存了"；当成第二种，用户会看到一堆
//! 假报错。两种都错，所以三态必须分开记。

use std::collections::BTreeSet;

use draftlink_model::{
    envelope, Anchor, Clip, DeleteClipOp, DeletePolicy, InsertClipOp, Intent, IntentState,
    MoveClipOp, Op, OpKey, OpStatus, Rational, RepairNotice, SetPropertyOp, SetTrackOp,
    TimelineStore, Track, TrimClipOp,
};

use crate::error::{SyncError, SyncResult};
use crate::governance::{Access, Verdict};
use crate::message::{
    Cursor, JoinRoomRequest, PresenceFrame, PresenceUpdateRequest, PullOpsRequest, PushOpsRequest,
    PushOpsResponse,
};
use crate::presence::{PresenceBudget, PresenceChannel, PresenceRelay, PublishOutcome};
use crate::transport::Transport;

/// 一次 presence 发布的结果（CHG-2026-002）。
///
/// # 为什么"没发出去"要分成两个变体，而不是一个 `bool`
///
/// 三种情形的**处置完全不同**，合成一个"没发"会让调用方无从下手：
///
/// | 变体 | 含义 | 调用方该怎么办 |
/// |---|---|---|
/// | [`PresencePublish::Sent`] | 真发出去了 | 什么都不用做（`others` 是带回的别人位置数） |
/// | [`PresencePublish::Throttled`] | 本地预算挡下（**不是错误**） | 什么都不用做：位置已合并，下次带出去 |
/// | [`PresencePublish::Unsupported`] | 服务端没自报支持 | **必须让用户看见**"光标不共享"，否则表现为功能静默失效 |
///
/// 把 `Throttled` 当成错误会让 20fps 预算变成噪声源（正常协同每秒都在"报错"）；
/// 把 `Unsupported` 当成 `Throttled` 则会让"这个服务端不支持光标"变成一个查不出的谜。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresencePublish {
    /// 已发出，并被带回 `others` 条别人的最新位置。
    Sent {
        /// 本次带回的别人位置条数（**不含**我自己）。
        others: usize,
    },
    /// 被本地预算节流（丢帧是允许的，位置已合并）。
    Throttled {
        /// 距上一次真正广播过去了多少毫秒。
        since_last_ms: u64,
    },
    /// 服务端未自报支持 presence：**一个字节都没发**。
    Unsupported,
}

/// op 的来源（本地记账，**不是** wire 契约字段）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    /// 在线时创建。
    Online,
    /// **断网期间**创建（`offline_ops_created` 的来源）。
    Offline,
}

/// 一条待确认意图。
#[derive(Clone, Debug, PartialEq)]
pub struct PendingIntent {
    /// 原始意图（含 `created_at_unix_ms`，**只用于展示**，不参与任何顺序判定）。
    pub intent: Intent,
    /// 来源。
    pub origin: Origin,
}

/// 统计口径（与 `tests/timeline-scenarios/README.md` §1.5 的断言一致）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionStats {
    /// 未确认意图数（`pending_intents`）。
    pub pending: usize,
    /// 已确认意图数（`acked_intents`）。
    pub acked: usize,
    /// 被拒绝意图数（`rejected_intents`）。
    pub rejected: usize,
    /// 断网期间创建的 op 数（`offline_ops_created`）。
    pub offline_ops_created: usize,
    /// 其中最终被服务端确认的数量（`offline_ops_merged`）。
    pub offline_ops_merged: usize,
}

/// 一个 op 的处置结果（`apply_remote` 的返回值）。
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteOutcome {
    /// 处置。
    pub status: OpStatus,
    /// 该 op 是否被算作"服务端确认"（`Duplicate` 也算：服务端见过它）。
    pub confirmed: bool,
    /// 服务端/内核产生的修复项（原样透传，绝不静默）。
    pub repairs: Vec<RepairNotice>,
}

/// 从一个**内核状态**里导出"实际生效过的 op 流"（确定顺序）。
///
/// # 为什么是自由函数而不是只做 `ClientSession` 的方法
///
/// 起始状态（骨架时间线）在成为会话之前就是一份 `TimelineStore`。要把那份状态
/// 交给另一个副本，就必须导出它的 op 流 —— 而这条逻辑与"会话导出自己的 op"完全
/// 相同。写成自由函数，两边共用一份；写成两份，"种子 op 流"与"会话 op 流"迟早会
/// 出现细微差别，然后表现为"另开一个实例看到的起始状态不一致"这种极难查的问题。
///
/// 顺序按 `(lamport, actor, seq)`：**因果安全**（同一 actor 的先后不会颠倒），
/// 跨 actor 的并发 op 本来就没有因果顺序。
///
/// 房间号会被**统一改写**为目标房间：`history` 里的 op 带的是创建时的房间，不改写
/// 会让跨房间播种被服务端以 `RoomMismatch` 拒绝 —— 而那是**正确**的房间隔离，
/// 所以这里显式统一，而不是去放宽服务端的校验。
#[must_use]
pub fn confirmed_ops_of(store: &TimelineStore, room_id: &str) -> Vec<Op> {
    let mut ops: Vec<Op> = store
        .history
        .ops
        .values()
        .filter(|op| store.seen.contains(&op.key()))
        .cloned()
        .collect();
    ops.sort_by(|a, b| a.id.clock.cmp(&b.id.clock));
    for op in &mut ops {
        op.room_id = room_id.to_string();
    }
    ops
}

/// 客户端会话。
///
/// **两个 store 的关系**：`confirmed` 是"服务端已经确认的世界"，`compose()` 返回
/// "叠加了本地未确认意图之后的画面"。UI 只应该读 `compose()` —— 直接读 `confirmed`
/// 会让用户刚做的编辑消失一瞬（这是"卡顿感"最常见的来源）。
#[derive(Clone, Debug)]
pub struct ClientSession {
    /// room id。
    pub room_id: String,
    /// actor。
    pub actor: String,
    /// 已确认状态（服务端权威状态在本地的投影）。
    pub confirmed: TimelineStore,
    /// 待确认意图（按创建顺序）。
    pub pending: Vec<PendingIntent>,
    /// 已确认意图的**累计条数**。
    ///
    /// # 为什么是计数而不是 `Vec<OpId>`（这里踩过一个真实的增长问题）
    ///
    /// 早先这里存 `Vec<OpId>`，而**唯一的用途是 `.len()`** —— 没有任何调用点
    /// 读过里面的 id（`stats().acked` 是唯一的对外口径）。后果是它随编辑次数
    /// **无界增长**：浸泡测试实测 20 轮 → 200 轮时它恰好从 20 涨到 200（10 倍，
    /// 见 B-39）。一个 1 小时会话里几千次编辑就是几千条 `OpId`（每条含一个
    /// actor 字符串），而**一个计数器就够**。
    ///
    /// 教训：**"我只是想要个数"的地方不要顺便存下明细** —— 明细会被当成
    /// "以后可能要用"的借口留下，然后变成内存事故。真要查历史，正确的去处是
    /// 服务端审计流（它就是为这件事存在的、且已持久化）。
    pub acked_count: u64,
    /// 被拒绝的意图（含原因），**只保留最近若干条**（见 [`REJECTED_HISTORY_CAP`]）。
    ///
    /// UI 要显示"最近被拒绝的原因"，因此这里必须留明细而不只是计数；
    /// 但留多少必须有界 —— 拒绝通常是错误路径，不该成为增长的来源。
    pub rejected: Vec<(Op, RepairNotice)>,
    /// 被拒绝的**累计条数**（明细被裁剪后，计数仍然准确）。
    rejected_count: u64,
    /// 连接状态。
    connected: bool,
    /// 断网期间创建的 op 的**键**（只要键，不要 op 本体）。
    ///
    /// # 为什么只留键（这里也踩过）
    ///
    /// 早先是 `BTreeMap<OpKey, Op>` —— 每条离线 op 克隆**整个 op**
    /// （含 `Clip`、属性表、锚点，实测约 400 字节）。而它的**唯一用途**
    /// 是 `contains_key`（判断"这条是不是断网期创建的"）。
    /// 键就够，值纯属浪费，而且同样是**无界**的。见 B-39。
    offline_created: BTreeSet<OpKey>,
    /// 断网期间创建的 op 的**累计条数**。
    offline_created_count: u64,
    /// 已被确认的断网期 op 的键。
    ///
    /// 这个集合**必须**保留键而不能只留计数：`apply_remote` 可能对同一条 op
    /// 被调用多次（重复投递、重连补拉），只计数会把同一条算成好几条，
    /// 于是 `offline_ops_merged` 会报出一个大于实际的值。
    offline_acked: BTreeSet<OpKey>,
    /// 本地"最近一次创建意图"的 wall clock（**仅展示**）。
    wall_clock_ms: u64,
    /// 我方的 presence 发布预算与计数器（CHG-2026-002）。
    ///
    /// **只装我方**：它回答"我该不该发、发了几帧、丢了几帧"。
    presence: PresenceChannel,
    /// 我**看见的**别人的最新光标（CHG-2026-002）。
    ///
    /// 与 `presence` 分开是刻意的：一个是我方的发送状态，一个是别人的到达状态。
    /// 合成一个结构会立刻产生"我自己的光标出现在'别人'列表里"这类错误，
    /// 而那种错误的表现是界面上多一个跟着自己动的影子 —— 很难联想到根因。
    ///
    /// 用 [`PresenceRelay`] 而不是裸 `BTreeMap`：它自带**上界与可见淘汰**
    /// （actor 是客户端自报的，没有上界就是"连接即内存增长"）。
    presence_view: PresenceRelay,
    /// 服务端是否自报支持 presence（来自 `JoinRoomResponse.supports_presence`）。
    ///
    /// 缺省 `false`：**在拿到服务端的确切答复之前，一律不发标签 4**。
    /// 对旧服务端发标签 4 会被判"不认识的帧"而终止连接（见 `net.rs`）。
    presence_supported: bool,
    /// **访问身份**（WS2-05：角色 + 编辑范围 + 演示模式）。
    ///
    /// 默认 = 剪辑师 / 不受限 / 演示模式关 ⇒ **接上裁决不改变既有行为**
    /// （只有显式降级或开启演示模式时才会被拦）。
    access: Access,
    /// 权限拒绝的**累计条数**（明细在 `rejected` 里，与"服务端拒绝"共用同一张表）。
    permission_refusal_count: u64,
    /// **入室凭证摘要**（CHG-2026-007）。
    ///
    /// 存的是 `hex(sha256(…))`，**不是口令本身** —— 会话对象会被打印/被断言比较，
    /// 让口令在其中流通等于把它散播到日志与失败信息里。缺省空串 = 不带凭证
    /// （服务端**只在该 actor 配了口令**时才因此拒绝，见 `credentials` 模块）。
    credential: String,
}

/// `queue` 的结果（**不许静默丢弃**）。
#[derive(Clone, Debug, PartialEq)]
pub enum Queued {
    /// 已入待确认队列。
    Enqueued(Op),
    /// **被权限拒绝**：没有入队，理由给调用方（同时记进 `rejected`）。
    Refused {
        /// 被拒的那条 op（原样返回，调用方要能重试或换个身份再做）。
        op: Op,
        /// 面向用户的中文理由。
        reason: String,
    },
}

impl Queued {
    /// 是否入队了。
    #[must_use]
    pub fn is_enqueued(&self) -> bool {
        matches!(self, Self::Enqueued(_))
    }

    /// 被拒的理由（入队时为 `None`）。
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Enqueued(_) => None,
            Self::Refused { reason, .. } => Some(reason.as_str()),
        }
    }
}

/// 被拒绝意图的明细保留上限。
///
/// 取 64：用户要查的是"最近为什么没生效"，64 条足够覆盖一次误操作的排查；
/// 而拒绝是**错误路径**（正常情况下一条都没有），因此这个上界不会被正常用户碰到。
/// 累计条数另有 `rejected_count`，不受裁剪影响。
pub const REJECTED_HISTORY_CAP: usize = 64;

/// 补发循环的轮数上界（CHG-2026-001）。
///
/// 分页的**协议不变量**是"每页至少推进一条"，因此轮数的自然上界就是"缺失 op 数"。
/// 这个常量只是**防御性兜底**：服务端若因为 bug 一直回 `has_more=true`，
/// 客户端必须在有限步内**显式失败**，而不是转圈（那是"看起来在忙、其实永远完不成"）。
///
/// 取 4096：按默认页大小 8192 条算，足够覆盖 3000 万条 op 的补发 —— 远超任何真实工程。
pub const MAX_BACKFILL_ROUNDS: usize = 4_096;

/// `u64` → `usize`（计数换算）。
///
/// 用 `try_from` + 饱和而不是 `as`：32 位平台上 `as` 会**静默截断**
/// （一个 70 亿的计数变成一个奇怪的数）。饱和至少是"明显不对的大数"，
/// 而不是"看起来正常的错数"。
fn usize_from(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

impl ClientSession {
    /// 新建（默认已连接）。
    #[must_use]
    pub fn new(
        room_id: impl Into<String>,
        actor: impl Into<String>,
        project: draftlink_model::Project,
    ) -> Self {
        let actor = actor.into();
        let confirmed = TimelineStore::new(project, actor.clone());
        Self {
            room_id: room_id.into(),
            confirmed,
            actor,
            pending: Vec::new(),
            acked_count: 0,
            rejected: Vec::new(),
            rejected_count: 0,
            connected: true,
            offline_created: BTreeSet::new(),
            offline_created_count: 0,
            offline_acked: BTreeSet::new(),
            wall_clock_ms: 0,
            presence: PresenceChannel::default(),
            presence_view: PresenceRelay::new(),
            // 在 `join_via` 拿到服务端的答复之前，**默认不支持** ——
            // 这个默认值的方向是刻意的（见字段注释：猜错的代价不对称）。
            presence_supported: false,
            access: Access::default(),
            permission_refusal_count: 0,
            credential: String::new(),
        }
    }

    /// 设置连接状态。
    ///
    /// 断开**不会**丢弃任何东西 —— 这正是"离线续编"的定义。
    pub const fn set_connected(&mut self, connected: bool) {
        self.connected = connected;
    }

    /// 是否已连接。
    #[must_use]
    pub const fn is_connected(&self) -> bool {
        self.connected
    }

    /// 设置"当前 wall clock"（仅用于意图的展示字段与审计，**绝不参与顺序判定**）。
    pub const fn set_wall_clock_ms(&mut self, ms: u64) {
        self.wall_clock_ms = ms;
    }

    /// 当前 wall clock（展示用）。
    #[must_use]
    pub const fn wall_clock_ms(&self) -> u64 {
        self.wall_clock_ms
    }

    /// 设置工程名（**展示字段**，不属于时间线语义，因此可以不走 op）。
    ///
    /// 为什么工程名可以例外：它不参与收敛判定、不影响派生位置、也不进状态指纹的
    /// 结构部分（见 `Timeline::state_fingerprint`）。而**帧率/分辨率/色彩空间**不行 ——
    /// 它们改变投影结果，因此必须走 op（阶段 0 的 `apply_set_property` 对工程级属性
    /// 明确返回"需走变更单"，正是这个道理）。
    pub fn set_project_name(&mut self, name: &str) {
        self.confirmed.timeline.project.name = name.to_string();
    }

    /// **接入一个已有的时间线状态**：把它当作本端已确认的基线。
    ///
    /// # 为什么需要它
    ///
    /// "加载一个本地工程"有两种实现，而只有一种是对的：
    ///
    /// - ❌ 把 `Timeline` 直接塞进 `confirmed` 而**不动 `seen`**：内核会认为这份状态
    ///   完全没有对应的 op，于是**任何一条 op 重投都会造成重复插入**（例如"重新加入
    ///   房间"时服务端补发的历史）。这是"两端看起来一模一样、一合并就出两份"的经典成因。
    /// - ✅ 走 [`Self::seed`]：把基线当成 **op 流**投进内核，让 `seen` 与状态一致。
    ///
    /// 这正是"op 是唯一修改模型的入口"（手册 §3）在客户端侧的表达：**连初始状态也不例外**。
    ///
    /// 返回真正生效的 op 数。
    pub fn seed(&mut self, ops: &[Op]) -> usize {
        let mut applied = 0usize;
        for op in ops {
            if self.confirmed.apply(op).status == OpStatus::Applied {
                applied = applied.saturating_add(1);
            }
        }
        let _ = self.confirmed.drain_deferred();
        applied
    }

    /// 本端已确认状态里**实际生效**的 op（确定顺序导出）。
    ///
    /// 用途：把一个已确认状态交给另一个副本（例如"另开一个实例看同一份工程"）。
    /// 导出的是 **op 流**而不是状态快照 —— 只有 op 流才能保证接收端的 `seen`
    /// 与状态一致（见 [`Self::seed`] 的说明）。
    ///
    /// 顺序按 `(lamport, actor, seq)`：这是**因果安全**的（同一 actor 的先后不会颠倒），
    /// 跨 actor 的并发 op 本来就没有因果顺序。
    pub fn confirmed_ops(&self, room_id: &str) -> Vec<Op> {
        confirmed_ops_of(&self.confirmed, room_id)
    }

    /// 合成视图（含未确认意图）的 op 流。
    pub fn composed_ops(&self, room_id: &str) -> Vec<Op> {
        let mut ops = self.confirmed_ops(room_id);
        for item in &self.pending {
            let mut op = item.intent.op.clone();
            op.room_id = room_id.to_string();
            ops.push(op);
        }
        ops
    }

    /// 统计口径。
    ///
    /// 全部来自**计数器**（而不是容器长度），因此不受明细裁剪的影响：
    /// "已经确认过 1234 条"是一个累计事实，不该因为"只保留最近 64 条拒绝明细"
    /// 而变小。见 [`ClientSession::acked_count`] 与 [`REJECTED_HISTORY_CAP`]。
    #[must_use]
    pub fn stats(&self) -> SessionStats {
        SessionStats {
            pending: self.pending.len(),
            acked: usize_from(self.acked_count),
            rejected: usize_from(self.rejected_count),
            offline_ops_created: usize_from(self.offline_created_count),
            offline_ops_merged: self.offline_acked.len(),
        }
    }

    /// **合成视图**：已确认状态 + 全部未确认意图。
    ///
    /// 实现是"克隆已确认状态再按序叠加 pending"。看起来笨，但它是**唯一**能同时
    /// 保证三件事的做法：待确认队列里任一条被确认/被拒绝后，视图自动回到正确状态；
    /// 不需要"撤销某一条待确认 op"这种容易写错的逆操作；也不需要向内核加任何 API。
    ///
    /// # ⚠️ 必须清空克隆体的 `seen`（这里踩过坑）
    ///
    /// `seen` 是内核的幂等去重集合。待确认的 op 是我们**自己刚创建**的，
    /// 它们的键当然已经在 `confirmed.seen` 里（本地乐观应用时就写进去了）。
    /// 若不清空，往克隆体上重放 pending 时，每一条都会被判 `Duplicate` ——
    /// 于是合成视图**永远看不到本地未确认的编辑**，也就是"用户拖了片段，画面不动"。
    ///
    /// 语义上也必须清：`seen` 属于"已确认状态"这一侧，而 pending 恰恰是
    /// **尚未**进入已确认状态的那部分。
    #[must_use]
    pub fn compose(&self) -> TimelineStore {
        let mut store = self.confirmed.clone();
        store.seen.clear();
        for item in &self.pending {
            let _ = store.apply(&item.intent.op);
        }
        let _ = store.drain_deferred();
        store
    }

    /// 生成本地下一个 opId（时钟属于本端，只在本端创建意图时前进）。
    ///
    /// ⚠️ **它不保证与"已确认的 op"不撞键** —— 会话是在收到第一条远端 op **之前**
    /// 就构造出来的（`ClientSession::new`），在此之前它的 `observed` 是空的，
    /// 于是它会从 `(lamport 1, seq 1)` 开始发号；而作者自己的第一条 op 也可能正是
    /// `(lamport 1, seq 1)`。两者撞上，后创建的那条会被幂等层判 `Duplicate` 静默丢弃。
    ///
    /// 因此创建意图请走 [`Self::local`]（它带撞键自检），**不要**自己拼 opId。
    /// 本方法保留给"已经确认过全部既有 op、时钟基线可靠"的调用点（例如驱动的显式
    /// 时钟场景）。
    pub fn next_op_id(&mut self) -> draftlink_model::OpId {
        self.confirmed.next_op_id()
    }

    /// 本地创建一个 op：立刻进待确认队列并生效于合成视图。
    ///
    /// 这是**所有**客户端编辑的唯一入口 —— UI 不得旁路它直接改 `confirmed`
    /// （手册 §3：op 是唯一能修改模型的入口）。
    ///
    /// # 撞键自检（这是一个真实缺陷的修法）
    ///
    /// 若生成的 opId 与**已确认**的某条 op 撞键（同一 actor 同一 seq），这条编辑会被
    /// 幂等层判 `Duplicate` 并**静默丢弃** —— 用户看到的是"我操作了，没反应"。
    /// 所以这里主动跳过已占用的键；真到用尽仍撞（说明本地时钟被外部改坏），
    /// 就返回 `None` 让调用方**显式**处理，而不是继续造一条会被吞掉的 op。
    pub fn try_local(&mut self, kind: draftlink_model::Operation) -> Option<Op> {
        let op = self.build_local_op(kind).ok()?;
        match self.queue(op.clone()) {
            // 入队成功。
            Queued::Enqueued(_) => Some(op),
            // **权限拒绝**：不入队、不返回 op —— 但拒绝**已经记进 `rejected`**（带理由），
            // 而且 `permission_refusal_count` 也加了。因此 `None` 在这里有两种原因
            // （撞键耗尽 / 权限拒绝）；要区分就用 [`Self::local`]（它给确切错误）。
            Queued::Refused { .. } => None,
        }
    }

    /// 构造一条本地 op（**不入队**）：只负责分配 opId 与撞键重试。
    fn build_local_op(&mut self, kind: draftlink_model::Operation) -> SyncResult<Op> {
        for _ in 0..64 {
            let id = self.next_op_id();
            let key = OpKey::from(&id);
            if self.confirmed.seen.contains(&key) {
                continue;
            }
            return Ok(envelope(
                id,
                self.room_id.clone(),
                self.confirmed.timeline.project.model_version.clone(),
                kind,
            ));
        }
        Err(SyncError::Backend {
            message: "无法生成本地 opId：连续 64 次都与已确认的 op 撞键，\
                      说明本端逻辑时钟基线不可信（详见 known-gaps 的 G-36）"
                .to_string(),
        })
    }

    /// 同 [`Self::try_local`]，但撞键耗尽**与权限拒绝**都给出确切错误。
    ///
    /// 返回 `SyncResult` 而不是 `Option`：调用方（UI/驱动）必须能看见"这次编辑
    /// 没能被创建"这件事，而不是拿到一个会被静默吞掉的 op。
    /// **权限拒绝用 [`SyncError::PermissionRefused`]**（带可操作理由），与
    /// "时钟基线不可信"分开 —— 否则前端给不出正确话术。
    pub fn local(&mut self, kind: draftlink_model::Operation) -> SyncResult<Op> {
        let op = self.build_local_op(kind)?;
        match self.queue(op) {
            Queued::Enqueued(op) => Ok(op),
            Queued::Refused { reason, .. } => Err(SyncError::PermissionRefused { reason }),
        }
    }

    /// 把一条已经构造好的 op 放进待确认队列（驱动/SimClient 用）。
    ///
    /// 用于"用例显式给出 lamport/seq"的场景：opId 由调用方决定，但**仍然走同一条
    /// 记账路径**，不会出现"测试专用的旁路"。
    pub fn queue(&mut self, op: Op) -> Queued {
        // ---- 权限闸门（WS2-05）----
        //
        // **这是唯一的入队漏斗**（`local` 与驱动都走它），因此把裁决放在这里
        // 就不可能出现"某条路径绕过了权限"（那正是 G-86 之前的状态）。
        // 裁决用**合成视图**（用户看到的形状）—— 权限判断不该依赖"哪些 op 已被确认"。
        let verdict = self.access.adjudicate(&self.compose().timeline, &op.kind);
        if let Verdict::Refused { reason } = &verdict {
            // 拒绝必须**可见**：记进 `rejected`（与服务端拒绝共用一张表与上限），
            // 并让调用方拿到理由（`Queued::Refused`）。绝不静默丢弃。
            let notice = crate::governance::refusal_notice(op.id.clone(), &verdict);
            if self.rejected.len() >= REJECTED_HISTORY_CAP {
                self.rejected.remove(0);
            }
            self.rejected.push((op.clone(), notice));
            self.rejected_count = self.rejected_count.saturating_add(1);
            self.permission_refusal_count = self.permission_refusal_count.saturating_add(1);
            return Queued::Refused {
                op,
                reason: reason.clone(),
            };
        }

        let origin = if self.connected {
            Origin::Online
        } else {
            Origin::Offline
        };
        if origin == Origin::Offline {
            // 只记键（不克隆 op 本体）：唯一用途是 `contains_key`，见字段文档。
            // 计数只在**首次**插入时递增：同一条 op 重复入队不该算两次
            // （`offline_ops_created` 的口径是"创建了多少条离线 op"）。
            if self.offline_created.insert(op.key()) {
                self.offline_created_count = self.offline_created_count.saturating_add(1);
            }
        }
        self.pending.push(PendingIntent {
            intent: Intent {
                op: op.clone(),
                created_at_unix_ms: self.wall_clock_ms,
                state: IntentState::Pending,
            },
            origin,
        });
        Queued::Enqueued(op)
    }

    /// 当前的访问身份。
    #[must_use]
    pub fn access(&self) -> &Access {
        &self.access
    }

    /// 设置访问身份（角色降级/升级、助理范围、演示模式开关）。
    #[must_use]
    pub fn with_access(mut self, access: Access) -> Self {
        self.access = access;
        self
    }

    /// **就地**设置访问身份（可变借用版本，外壳用）。
    pub fn set_access(&mut self, access: Access) {
        self.access = access;
    }

    /// 权限拒绝的累计条数（明细在 `rejected` 里）。
    #[must_use]
    pub const fn permission_refusal_count(&self) -> u64 {
        self.permission_refusal_count
    }

    // --- 便捷构造（本地编辑）------------------------------------------------

    /// 插入片段。
    pub fn insert_clip(
        &mut self,
        clip: Clip,
        anchor: Anchor,
        on_anchor_deleted: DeletePolicy,
    ) -> SyncResult<Op> {
        self.local(draftlink_model::Operation::InsertClip(Box::new(
            InsertClipOp {
                clip,
                anchor,
                on_anchor_deleted,
            },
        )))
    }

    /// 移动片段。
    pub fn move_clip(&mut self, mv: MoveClipOp) -> SyncResult<Op> {
        self.local(draftlink_model::Operation::MoveClip(Box::new(mv)))
    }

    /// 裁剪片段。
    pub fn trim_clip(&mut self, trim: TrimClipOp) -> SyncResult<Op> {
        self.local(draftlink_model::Operation::TrimClip(trim))
    }

    /// 删除片段。
    pub fn delete_clip(
        &mut self,
        clip_id: impl Into<String>,
        policy: DeletePolicy,
        window_ms: u64,
    ) -> SyncResult<Op> {
        self.local(draftlink_model::Operation::DeleteClip(DeleteClipOp {
            clip_id: clip_id.into(),
            policy,
            recycle_window_ms: window_ms,
        }))
    }

    /// 设置属性。
    pub fn set_property(
        &mut self,
        target_id: impl Into<String>,
        key: impl Into<String>,
        value: serde_json::Value,
    ) -> SyncResult<Op> {
        self.local(draftlink_model::Operation::SetProperty(SetPropertyOp {
            target_id: target_id.into(),
            key: key.into(),
            value,
        }))
    }

    /// 设置轨道。
    pub fn set_track(&mut self, track: Track) -> SyncResult<Op> {
        self.local(draftlink_model::Operation::SetTrack(SetTrackOp { track }))
    }

    /// 时间用量（供构造 `MoveClipOp.to_start` 时避免浮点）。
    #[must_use]
    pub const fn zero() -> Rational {
        Rational::ZERO
    }

    /// 应用一条**来自服务端**的 op（确认流）。
    ///
    /// 关键点：**必须把确认也应用到已确认状态**。很多实现只把它从 pending 里摘掉，
    /// 结果"确认后画面回退"（因为 confirmed 里从来没有这条 op）。
    pub fn apply_remote(&mut self, op: &Op) -> RemoteOutcome {
        let key = op.key();
        // 已确认状态先吃下这条 op。
        let outcome = self.confirmed.apply(op);
        let status = outcome.status;

        // 如果这条 op 是**本人**创建的，它从待确认变成已确认。
        let is_mine = self.pending.iter().any(|p| p.intent.op.key() == key);
        // `Refused` **不算**已确认：它没有生效（终局拒绝）。它走下面的拒绝分支。
        let confirmed = status.is_confirmed();
        if confirmed {
            if is_mine {
                self.acked_count = self.acked_count.saturating_add(1);
            }
            if self.offline_created.contains(&key) {
                self.offline_acked.insert(key.clone());
            }
        }

        match status {
            OpStatus::Applied | OpStatus::Duplicate => {
                // 从待确认队列摘掉（含重复投递的情形：服务端见过 = 已确认）。
                self.pending.retain(|p| p.intent.op.key() != key);
            }
            OpStatus::Rejected | OpStatus::Refused => {
                // **没生效**：不静默丢弃，也不无限重试 —— 移出 pending，
                // 记入 rejected 并带一条可见说明（走唯一那条记账路径）。
                //
                // 两类拒绝在客户端侧的处置**相同**（都要让用户看到原因并停止等待），
                // 区别在服务端审计流与内核的暂缓队列里：`Rejected` 会被重放，
                // `Refused` 永远不会。客户端多推一次 `Refused` 的 op 也没有意义 ——
                // 服务端的终局裁决不会变，而 `seen` 保留了它（重投直接判幂等）。
                if is_mine {
                    let notice = outcome.repairs.first().cloned().unwrap_or_else(|| {
                        RepairNotice::with_diff(
                            op.id.clone(),
                            "server_rejected_op",
                            "服务端拒绝了这条操作（目标不存在或非法），它没有生效；请检查后重做",
                            op.kind_name().to_string(),
                            "rejected",
                        )
                    });
                    let _ = self.refuse_intent(op, notice);
                }
            }
        }

        RemoteOutcome {
            status,
            confirmed,
            repairs: outcome.repairs,
        }
    }

    /// 记下一条被拒绝的意图：**累计计数 + 有界的明细**。
    ///
    /// # 为什么要分开记（这里踩过真实的增长问题）
    ///
    /// 早先只 push 进 `rejected: Vec`，而 `stats().rejected` 就是它的 `.len()` ——
    /// 于是这个明细列表**同时承担两个职责**：给 UI 展示最近的原因，以及回答
    /// "一共被拒了多少条"。前者需要明细但必须**有界**，后者只需要一个数。
    /// 混在一起的结果是：要么明细无界（内存问题），要么裁剪明细就把计数也改了（口径错）。
    ///
    /// 现在：`rejected_count` 是累计事实（不受裁剪影响），`rejected` 只保留最近
    /// [`REJECTED_HISTORY_CAP`] 条供 UI 展示。
    ///
    /// # 为什么是 `pub`（而不是让调用点自己 push）
    ///
    /// 外壳（`apps/desktop`）也会遇到"本地校验直接拒绝"的情形，它需要把那条记进
    /// 同一个明细里。若让它自己 `session.rejected.push(..)`，就绕过了这里的计数与
    /// 裁剪 —— 而**绕过计数正是本缺陷的成因**（实测：改完之后外壳的
    /// `sync_status().rejected` 变成 0，而 `rejected` 里有 1 条，测试当场判红）。
    ///
    /// 因此记账路径只能有一条：**谁要记拒绝，都必须走这个方法**。
    ///
    /// # 裁剪为什么保住第 0 条
    ///
    /// UI 要的是"最近一次为什么没生效"，因此丢最旧的；但 `rejected.first()`
    /// 被调用点用来回答"这个会话有没有被拒过、第一次是什么原因"，而**第一次**
    /// 往往最接近根因（后面的拒绝通常是同一条错误路径的重复）。
    /// 因此裁剪时保住第 0 条，从下标 1 开始丢。
    pub fn remember_rejection(&mut self, op: Op, notice: RepairNotice) {
        self.rejected_count = self.rejected_count.saturating_add(1);
        self.rejected.push((op, notice));
        if self.rejected.len() > REJECTED_HISTORY_CAP {
            self.rejected.remove(1);
        }
    }

    /// 服务端对 `apply_remote` 的确认（当服务端用 wire 响应而非 echo 时使用）。
    ///
    /// 语义：把 `accepted` 里的 opId 从待确认队列移入已确认 —— 但**不**重复应用
    /// （op 本体已经通过 `apply_remote` 或本地乐观应用生效过）。
    pub fn acknowledge(&mut self, accepted: &[draftlink_model::OpId]) {
        let keys: BTreeSet<OpKey> = accepted.iter().map(OpKey::from).collect();
        // 先整体取出再回填：`drain` 的借用期覆盖整个循环，循环里再 `push` 会冲突。
        // （这不是风格问题，是 Rust 借用规则逼出来的正确写法。）
        let drained = std::mem::take(&mut self.pending);
        for item in drained {
            let key = item.intent.op.key();
            if keys.contains(&key) {
                self.acked_count = self.acked_count.saturating_add(1);
                if self.offline_created.contains(&key) {
                    self.offline_acked.insert(key);
                }
            } else {
                // 没被接受的仍然留在队列里（可能只是还没送到）。
                self.pending.push(item);
            }
        }
    }

    /// **一条意图被拒绝**：把它移出待确认队列，并记下可见原因。
    ///
    /// # 为什么需要它（这是 [`Self::acknowledge`] 的对称面）
    ///
    /// 线格式的推送响应只有 `{ accepted, repairs }`：客户端能直接知道"哪些被接受"，
    /// 而"哪些被拒绝"只能从**没有出现在 `accepted` 里、却带回了修复项**推出来。
    /// 于是"被拒绝"这件事在客户端侧是两步：**移出待确认队列 + 记下原因**。
    ///
    /// 早先这两步散在各个调用点（外壳自己 `pending.retain(..)` 之后再
    /// `remember_rejection(..)`），而**散开的记账迟早会漏掉一半** ——
    /// 这正是 B-40 的成因：外壳直接 `rejected.push(..)`，绕过了累计计数，
    /// 于是明细里有记录而 `sync_status().rejected` 恒为 0。
    ///
    /// 因此这里把两步合成**唯一**一条路径：谁要拒一条意图，都必须走这个方法。
    ///
    /// 返回**是否真的摘掉了一条待确认意图**（对同一个 op 重复拒绝会返回 `false`，
    /// 但计数与明细仍按"又收到一次拒绝"记录 —— 服务端确实又裁决了一次）。
    pub fn refuse_intent(&mut self, op: &Op, notice: RepairNotice) -> bool {
        let key = op.key();
        let before = self.pending.len();
        self.pending.retain(|item| item.intent.op.key() != key);
        let removed = before != self.pending.len();
        self.remember_rejection(op.clone(), notice);
        removed
    }

    /// 待确认队列里的 op（按创建顺序）。
    #[must_use]
    pub fn pending_ops(&self) -> Vec<Op> {
        self.pending.iter().map(|p| p.intent.op.clone()).collect()
    }

    /// 加入房间的请求（`have` = 本端已确认的全部 op 键，用于"只补发缺失"）。
    #[must_use]
    pub fn join_request(&self) -> JoinRoomRequest {
        JoinRoomRequest {
            room_id: self.room_id.clone(),
            actor: self.actor.clone(),
            client_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: draftlink_proto::PROTOCOL_VERSION.trim().to_string(),
            have: self.have(),
            credential: self.credential.clone(),
        }
    }

    /// **配置入室口令**（CHG-2026-007）：把口令算成摘要存下来，原样口令不留在这个对象里。
    ///
    /// 口令的来源在本阶段是**部署侧**（外壳从 `DRAFTLINK_ACTOR_SECRET` 取，
    /// 见 `apps/desktop` 与 `crates/server/README.md`）；"让用户手输口令"的界面
    /// 属 G-84 同族的前端缺口。
    pub fn set_credential_secret(&mut self, secret: &str) {
        self.credential = if secret.trim().is_empty() {
            String::new()
        } else {
            crate::credentials::credential_digest(&self.actor, secret)
        };
    }

    /// 直接给摘要（驱动/判据用：`SimClient` 与 L3 场景构造成员时可以走这条路，
    /// 免得它们各自再算一遍摘要 —— 摘要公式只应有一处）。
    pub fn set_credential_digest(&mut self, digest: impl Into<String>) {
        self.credential = digest.into();
    }

    /// 从环境变量 `DRAFTLINK_ACTOR_SECRET` 取口令（**本阶段唯一的生产入口**）。
    ///
    /// # 为什么是环境变量，而不是一个 IPC 命令
    ///
    /// "让用户在界面里输入口令"需要先决定一串产品问题（口令存在哪、怎么不落盘、
    /// 怎么提示"口令错了"、多个房间要不要分别存）—— 那属 **G-84** 同族的前端缺口。
    /// 而"没有入口"会让这一整条链在生产里**不可达**（那正是 G-86③ 的形态：
    /// 机制齐了、没人能打开它）。环境变量是**可达且不承诺产品语义**的最小入口：
    /// 部署方在启动客户端时给一个变量即可。
    ///
    /// 空值/缺失 = 不带凭证（服务端只在该 actor 配了口令时才因此拒绝）。
    pub fn set_credential_from_env(&mut self) {
        let secret = std::env::var("DRAFTLINK_ACTOR_SECRET").unwrap_or_default();
        self.set_credential_secret(&secret);
    }

    /// 本端会出示的凭证摘要（诊断用；它**不是**口令）。
    #[must_use]
    pub fn credential_digest(&self) -> &str {
        &self.credential
    }

    /// 本端**已确认**的 op 键集合。
    ///
    /// 直接取已确认内核的 `seen`：那是内核唯一权威的"我处理过哪些 op"记录。
    /// 另建一份本地副本会立刻产生"两份真相"，而它们迟早会漂移。
    ///
    /// ⚠️ **绝不能用"每个 actor 的最大时钟"代替**：乱序到达时客户端可能见过
    /// seq=3 却从未见过 seq=2，最大值会让服务端把 seq=2 当成"已送达"而永久不发。
    /// 详见 [`JoinRoomRequest::have`] 的说明。
    #[must_use]
    pub fn have(&self) -> Vec<OpKey> {
        self.confirmed.seen.iter().cloned().collect()
    }

    /// 加入房间：把服务端补发的 op 逐条确认进已确认状态。
    ///
    /// 返回补发并确认的 op 数。
    ///
    /// # ⚠️ 补发是**分页**的：只看第一页就会**静默**少半份历史（B-53）
    ///
    /// `JoinRoomResponse.recent_ops` 至多 [`crate::room::DEFAULT_BACKFILL_LIMIT`] 条，
    /// 并用 `has_more` 明说"这只是第一页"。这是 [`CHG-2026-001`] 建立的**消费者义务**：
    /// **只要 `has_more` 为真就必须继续请求**，直到它为假。
    ///
    /// 这里曾经只应用第一页就返回 —— 而 `pull_missing` 有完整的循环。同一件事两条路径、
    /// 只有一条做对了，于是：**长跑跑到第 4 段（op 越过 8192 条）时，一个全新副本从服务端
    /// 重建出的状态与在职者不同**（小时级 L5 判红；用失败现场遗留的 8321 条审计流在本地
    /// 逐字节复现，差异正好是"第一页之外的那 129 条 op"）。而"回收之后项目看起来少了一截"
    /// 是 §5.2 意义上最贵的形态。
    ///
    /// 修法刻意**复用 `pull_missing`**：循环只留**一处**实现。两处循环（`join` 一份、`pull` 一份）
    /// 迟早会有一处忘记处理某个边界，而"哪一处漏了"没有任何机制能发现 —— 本缺陷就是这么来的。
    ///
    /// [`CHG-2026-001`]: ../../docs/contracts/CHG-2026-001-backfill-pagination.md
    pub fn join_via<T: Transport>(&mut self, transport: &mut T) -> SyncResult<usize> {
        let response = transport.join(self.join_request())?;
        // **入室被拒 ⇒ 当场返回，一个字节都不采纳**（CHG-2026-007）。
        //
        // 顺序是刻意的：这一句必须在**任何**状态改动之前（`supports_presence`、
        // 工程参数、op 流全都不动）。否则被拒之后本端会留下"半进门"的状态：
        // 能力位被置上、工程参数被替换 —— 而调用方拿到的只是一个错误，
        // 它没有任何理由去回滚这些东西。
        //
        // 错误类型是 `Unauthenticated`（而不是 `Backend`）：用户要看到的是
        // "找主持人要口令/核对口令"，不是"网络出错了请重试"。
        if !response.refused_reason.trim().is_empty() {
            return Err(SyncError::Unauthenticated {
                reason: response.refused_reason.clone(),
            });
        }
        // 能力位**只在这里**被记录：它是服务端对"我能不能发标签 4"的唯一权威答复。
        // 写在别处（例如让调用方自己 set）会多出一处真相，而它一旦漂移，
        // 后果是"对旧服务端发了新标签 ⇒ 连接被终止"。
        self.presence_supported = response.supports_presence;

        // **采纳房间的工程参数**（G-67）：服务端是工程参数的权威，`JoinRoomResponse.snapshot`
        // 就是它交给新客户端的唯一一份工程定义。此前这里把 snapshot 整个丢掉了 ——
        // 于是加入方一直用自己那份**占位工程**，后果不只是"名字不对"：
        //
        // · 以**工程**为目标的 op（例如工程级属性写入：`target_id == project_id`）
        //   会指向另一个 id。在服务端看来目标片段"还不存在" ⇒ **暂缓**
        //   ⇒ 这条意图永久挂在待确认队列里（看起来像网络卡住，实为 id 对不上）；
        // · 帧率/分辨率/色彩空间不同 ⇒ 两端对同一条 op 算出不同的派生位置。
        //
        // 为什么可以在这里直接改工程元数据（而不走 op）：工程**身份与参数**是房间级的
        // 事实，服务端是唯一权威；时间线内容仍然只走 op。这与 `set_project_name` 的
        // 例外是同一条理由（它不参与收敛判定，见那里的说明）。
        //
        // **参数不一致时拒绝加入**：帧率决定派生位置与投影时间码，悄悄采纳它等于让
        // 用户看到的和权威的不一致以最难查的方式发生。宁可当场报错（调用方可见），
        // 也不静默改语义。
        {
            let local = &self.confirmed.timeline.project;
            let incoming = &response.snapshot;
            let same_parameters = local.frame_rate == incoming.frame_rate
                && local.resolution_width == incoming.resolution_width
                && local.resolution_height == incoming.resolution_height
                && local.color_space == incoming.color_space;
            if !same_parameters {
                return Err(SyncError::Backend {
                    message: format!(
                        "拒绝加入房间 {}：本端工程参数与房间不一致（帧率 {:?}→{:?}、分辨率 {}×{}→{}×{}、\
                         色彩空间 {}→{}）。工程参数是房间级事实，静默采纳会让两端对同一条 op \
                         算出不同的派生位置；请改用与房间一致的工程打开",
                        response.room_id,
                        local.frame_rate,
                        incoming.frame_rate,
                        local.resolution_width,
                        local.resolution_height,
                        incoming.resolution_width,
                        incoming.resolution_height,
                        local.color_space,
                        incoming.color_space,
                    ),
                });
            }
            self.confirmed.timeline.project = response.snapshot.clone();
        }

        let mut n = 0usize;
        for op in &response.recent_ops {
            let _ = self.apply_remote(op);
            n = n.saturating_add(1);
        }
        // **分页义务**（CHG-2026-001）：第一页之外还有 ⇒ 必须继续补，直到 `has_more` 为假。
        //
        // 复用 `pull_missing`（它已经是那条"循环到不动点"的唯一实现）：
        // 这里只负责"发现还有更多"，翻页与上界守卫都归它。
        if response.has_more {
            n = n.saturating_add(self.pull_missing(transport)?);
        }
        Ok(n)
    }

    /// 服务端是否自报支持 presence（CHG-2026-002）。
    #[must_use]
    pub const fn presence_supported(&self) -> bool {
        self.presence_supported
    }

    /// 我**看见的**别人的最新光标（不含我自己）。
    #[must_use]
    pub fn visible_cursors(&self) -> Vec<&PresenceFrame> {
        self.presence_view.frames()
    }

    /// 我方累计广播帧数 / 被预算丢弃的帧数（诊断口径，判据读它）。
    #[must_use]
    pub const fn presence_published_count(&self) -> u64 {
        self.presence.published_count()
    }

    /// 我方累计被预算丢弃的帧数。
    #[must_use]
    pub const fn presence_dropped_count(&self) -> u64 {
        self.presence.dropped_count()
    }

    /// 我方的 presence 预算。
    #[must_use]
    pub const fn presence_budget(&self) -> PresenceBudget {
        self.presence.budget()
    }

    /// 发布一次光标，并**在同一次往返里**取回别人的最新光标（CHG-2026-002）。
    ///
    /// # 三步的顺序是有讲究的
    ///
    /// 1. **先看能力位**：服务端没自报支持就直接返回 [`PresencePublish::Unsupported`]，
    ///    **一个字节都不发**。对旧服务端发标签 4 会被判"不认识的帧"而终止连接 ——
    ///    那表现为"我连不上了"，不是"光标没显示"；
    /// 2. **再过本地预算**：被预算丢掉时**连请求都不发**（这正是预算的意义：
    ///    省掉一次往返），但位置已经合并进 `latest`，下一次允许时带出去
    ///    （丢帧 ≠ 丢状态）；
    /// 3. **最后才发**，并把带回的别人位置**按 actor 合并**（LWW）。
    ///    重复收到同一条最新帧是合法的（服务端不设水位线），因此这里必须是覆盖，
    ///    而不是追加 —— 追加会让"别人的光标"随时间无界增长。
    pub fn publish_presence<T: Transport>(
        &mut self,
        cursor: Cursor,
        now_ms: u64,
        transport: &mut T,
    ) -> SyncResult<PresencePublish> {
        if !self.presence_supported {
            return Ok(PresencePublish::Unsupported);
        }
        let outcome = self.presence.publish(cursor, &self.room_id, now_ms);
        let frame = match outcome {
            PublishOutcome::Dropped { since_last_ms } => {
                return Ok(PresencePublish::Throttled { since_last_ms });
            }
            PublishOutcome::Sent(frame) => frame,
        };
        let response = transport.presence(PresenceUpdateRequest {
            room_id: self.room_id.clone(),
            actor: self.actor.clone(),
            frames: vec![frame],
        })?;
        for their in &response.frames {
            self.presence_view.remember(their.clone());
        }
        Ok(PresencePublish::Sent {
            others: response.frames.len(),
        })
    }

    /// **推送响应的结算**（G-72：`flush_to` 与 L3 场景驱动**共用这一份**实现）。
    ///
    /// # 为什么它是一个独立的公开方法
    ///
    /// L3 的 JSON 场景驱动此前**自己重写了一遍**"推送之后要做的事"：逐条
    /// `confirmed.apply` 回放状态、手工 partition accepted/refused、再手工调用
    /// `acknowledge` / `refuse_intent`。于是"客户端在推送那一刻做了什么"在 L3 里
    /// **结构性不可见** —— 它可以整层漏掉而场景全绿（G-57 / G-72 的同一形态）。
    /// 现在驱动调的就是这里的生产代码：**驱动能看到的处置，就是真实客户端会做的处置**。
    ///
    /// 三件事的顺序是契约（见 [`Self::flush_to`] 的注释）：
    /// ① 接受 → 从待确认队列摘掉；② 服务端裁决出的修复项**当场**落地（去重由内核负责）；
    /// ③ 终局拒绝 → 带服务端理由结清（走 [`Self::refuse_intent`] 这条唯一路径）。
    ///
    /// **刻意不做的事**：不认识 `rejected`（暂缓）—— 线格式里它根本不在响应中，
    /// 那正是"没被接受"与"还没送到"客户端分不出来的地方；它必须**留在 pending**。
    ///
    /// 返回被接受（`accepted`）的条数（`flush_to` 的计数口径）。
    pub fn settle_push_response(&mut self, response: &PushOpsResponse) -> usize {
        let accepted = response.accepted.len();
        self.acknowledge(&response.accepted);

        // **服务端裁决出的修复项必须在推送那一刻落地**（G-68 / CHG-2026-005）。
        //
        // 修复项还有第二条到达路径：拉回其他端的 op 时**本地重放**同样会产出修复通知，
        // 而 UI 读的正是 `confirmed.repairs`。所以丢掉这一句不会让修复**永远不可见**，
        // 只会让它**晚到一轮** —— 而那正是用户看到"我的编辑没了、也没有任何解释"
        // 的那一小段。可见化要的是**当场**，不是"迟早"。
        //
        // 去重由内核负责（`record_repairs_unique`）：回声重放会再算出**一模一样**的一批，
        // 两条路径只算一条 —— 否则同一个修复会在提示条里出现两次、`repairs_total`
        // 也会多记一次（那就是把"可见化"做成了"噪音"）。
        // **同一事实只报一次**（第 93 轮定下的语义，见下）：服务端返回的修复项里，
        // 凡"本端已经为同一条 op、同一条规则报过"的，**不再新增一条**。
        //
        // 为什么需要这一层：修复项有两条到达路径 —— ① 本地乐观应用（`confirmed.apply`）
        // 已经算出一份；② 服务端在推送响应里把它裁决出的那一份带回来。两条路径**描述的
        // 是同一个事实**（G-68 的原文就是"两条路径只算一条 —— 否则同一个修复会在提示条里
        // 出现两次"），但两端的 diff 文本不保证逐字相同 ⇒ 仅靠"整条通知相等"去重挡不住。
        // 因此这里按 **(opId, rule)** 判"是不是同一个事实"：同 op 同规则 ⇒ 跳过服务端那一份；
        // 新增的规则/新增的 op 照常注入。
        //
        // 边界（刻意）：内核仍然允许"一条 op 产生多条同规则通知"（不同来源/不同上下文），
        // 那是内核的口径；这里过滤的是**同一条 op 的同一类事实在两跳之间的重复上报**。
        let already_told: BTreeSet<(OpKey, String)> = self
            .confirmed
            .repairs
            .iter()
            .map(|notice| (OpKey::from(&notice.op_id), notice.rule.clone()))
            .collect();
        let fresh: Vec<RepairNotice> = response
            .repairs
            .iter()
            .filter(|notice| {
                !already_told.contains(&(OpKey::from(&notice.op_id), notice.rule.clone()))
            })
            .cloned()
            .collect();
        let _ = self.confirmed.record_repairs_unique(&fresh);

        // **终局拒绝当场结清**（CHG-2026-003 / B-51）。
        //
        // 为什么不能"等补发"：补发只取服务端**生效过**的 op（那是 B-44 修出来的正确口径 ——
        // `Refused` 会撤回 `seen`，把它塞进补发会让客户端每一轮都收到同一条永远不生效的
        // op，变成永动机）。因此终局拒绝**只能在这次响应里**被告知；不知道的话，这条意图
        // 就永久挂在待确认队列里（界面上是"改了没反应，也没说为什么"）。
        //
        // 记账走 `refuse_intent` 这条**唯一**的路径（移出队列 + 记可见原因一次做完）：
        // 绕过它就漏掉累计计数，而那正是 B-40 的成因。
        for id in &response.refused {
            let Some(item) = self.pending.iter().find(|item| &item.intent.op.id == id) else {
                // 已经不在待确认队列里（例如同一批里被接受过）⇒ 无需结清。
                continue;
            };
            let op = item.intent.op.clone();
            // **服务端给的理由要原样带上**（第 67 轮）。
            //
            // 权威侧拒绝时会附一条说明（权限拒绝是 `permission_refused`：点名角色与能力，
            // 并告诉用户"你可以做什么"）。早先这里一律丢掉它、只发下面那句通用文案，
            // 于是"观众改结构被拒"会被解释成"工程级设置写入属契约级变更" ——
            // **一句与真实原因无关的话比没有理由更糟**：它把人指向错误的方向。
            //
            // 做法是**带上**而不是**替换**：`server_refused_op` 那句"重试也不会变"
            // 是终局拒绝必须传达的信息（用户会一直重试），服务端的具体理由
            // 则是"为什么"。两者都在，才既知道停手又知道找谁。
            let from_authority = response
                .repairs
                .iter()
                .find(|notice| notice.op_id == op.id)
                .map(|notice| notice.message.clone());
            let message = match from_authority {
                Some(reason) => format!(
                    "服务端**终局拒绝**了这条操作：它没有生效，**重试也不会变**。\
                     服务端给的理由：{reason}"
                ),
                None => "服务端**终局拒绝**了这条操作：它没有生效，**重试也不会变**。\
                         请检查后重做（例如工程级设置写入属契约级变更，本阶段不接受）"
                    .to_string(),
            };
            let notice = RepairNotice::with_diff(
                op.id.clone(),
                "server_refused_op",
                message,
                op.kind_name().to_string(),
                "refused",
            );
            let _ = self.refuse_intent(&op, notice);
        }
        accepted
    }

    /// 推送待确认队列。
    ///
    /// - 断线：`Transport` 会把它们暂存在链路里并返回空 `accepted` —— 因此
    ///   它们**仍然留在 pending**（"没送到" ≠ "被拒绝"）；
    /// - 在线：服务端逐条回复接受，已接受的从 pending 摘掉。
    ///
    /// 返回**被服务端接受**的 op 数。
    ///
    /// 顺便说明它**不**返回什么：服务端裁决出的修复项不回传，而是**直接落进
    /// `confirmed.repairs`**（UI 读的正是那里）。返回值是"推送这件事的计数口径"，
    /// 可见化走的是状态通道 —— 两者混在一个返回值里，调用方迟早会只看其一。
    ///
    /// 结算的三件事（接受 / 修复项 / 终局拒绝）**不在这里写第二遍**：由
    /// [`Self::settle_push_response`] 统一实现（G-72：L3 驱动调的就是它）。
    pub fn flush_to<T: Transport>(&mut self, transport: &mut T) -> SyncResult<usize> {
        let ops = self.pending_ops();
        if ops.is_empty() {
            return Ok(0);
        }
        let response = transport.push_ops(PushOpsRequest {
            room_id: self.room_id.clone(),
            actor: self.actor.clone(),
            ops,
        })?;
        Ok(self.settle_push_response(&response))
    }

    /// 拉取缺失的 op（断线重连的第二种补法：客户端主动拉）。
    ///
    /// # ⚠️ 这里**必须**循环（CHG-2026-001 / 协议 0.2.0）
    ///
    /// 补发自协议 0.2.0 起是**分页**的：一次响应至多 [`crate::room::DEFAULT_BACKFILL_LIMIT`]
    /// 条，并用 `has_more` 明说"这只是第一页"。原因：一次性把 13 万条 op 装进一个帧会撞上
    /// [`crate::net::MAX_FRAME_BYTES`]，那一刻客户端**一条也拿不到**（"重连之后项目空了"）。
    ///
    /// **不循环就会静默丢掉半份历史** —— 客户端分不出"补发完了"与"被截断了"，
    /// 唯一的依据就是 `has_more`。因此循环不是优化，是协议义务。
    ///
    /// 每一轮都把**上一轮已应用的** op 并入 `have`（`self.have()` 直接取已确认内核的
    /// `seen`，所以这一点天然成立），因此下一页必然向前推进、不会反复取同一页。
    /// 轮数有上界：服务端若因为 bug 一直回 `has_more`，这里返回**显式错误**而不是转圈。
    pub fn pull_missing<T: Transport>(&mut self, transport: &mut T) -> SyncResult<usize> {
        let mut total = 0usize;
        for _round in 0..MAX_BACKFILL_ROUNDS {
            let response = transport.pull_ops(PullOpsRequest {
                room_id: self.room_id.clone(),
                actor: self.actor.clone(),
                have: self.have(),
            })?;
            if response.ops.is_empty() && !response.has_more {
                return Ok(total);
            }
            for op in &response.ops {
                let _ = self.apply_remote(op);
                total = total.saturating_add(1);
            }
            if !response.has_more {
                return Ok(total);
            }
            // 一轮下来一条都没推进、而服务端还说有更多 ⇒ 再拉也是同一页。
            // 与其转到轮数上限，不如当场报错：那说明 `have` 没有随应用前进。
            if response.ops.is_empty() {
                return Err(SyncError::Backend {
                    message: "服务端报告还有更多补发，但这一页一条都没给出 —— \
                              `have` 没有随已应用的 op 前进（协议不变量被破坏）"
                        .to_string(),
                });
            }
        }
        Err(SyncError::Backend {
            message: format!(
                "补发超过 {MAX_BACKFILL_ROUNDS} 轮仍未结束 —— 服务端的 has_more 没有收敛\
                 （协议不变量被破坏：分页必须保证每页至少推进一条）"
            ),
        })
    }

    /// **重连合并**（WS2-02 的核心动作）：
    /// 1. 重新加入房间（拿回断线期间服务端收到的 op）；
    /// 2. 补发本地待确认的离线改动；
    /// 3. 再拉一次，确保双方一致。
    ///
    /// 返回 `(补回数, 补发被接受数, 再补回数)`。
    pub fn reconnect<T: Transport>(
        &mut self,
        transport: &mut T,
    ) -> SyncResult<(usize, usize, usize)> {
        self.set_connected(true);
        let back = self.join_via(transport)?;
        let pushed = self.flush_to(transport)?;
        let again = self.pull_missing(transport)?;
        Ok((back, pushed, again))
    }

    /// 已确认状态的指纹（收敛判定的客户端口径）。
    #[must_use]
    pub fn confirmed_fingerprint(&self) -> String {
        self.confirmed.state_fingerprint()
    }

    /// 合成视图的指纹。
    #[must_use]
    pub fn composed_fingerprint(&self) -> String {
        self.compose().state_fingerprint()
    }

    /// **当前逻辑时钟**（只读，不推进）—— 转发 [`draftlink_model::TimelineStore::clock`]。
    ///
    /// 冻结点（WS4-01）与取证需要"记一笔当时的状态"，而时钟是**被记下来的事实**之一。
    /// 外壳不许自己拼一个时钟：时钟由内核持有，其余各方只该读它。
    #[must_use]
    pub fn clock(&self) -> draftlink_model::LogicalClock {
        self.confirmed.clock()
    }

    /// 合成视图下的 op 流长度（= 交付切点：重放这么多条 op 就能得到这份结构）。
    ///
    /// 冻结点用它当 `ops_included`。**数的是合成视图**（已确认 + 未确认意图），
    /// 因为导出交给用户看的正是合成视图 —— 数错了，溯源就对不上。
    #[must_use]
    pub fn composed_op_count(&self) -> u64 {
        u64::try_from(self.composed_ops(&self.room_id).len()).unwrap_or(u64::MAX)
    }
}
