//! **Presence 广播通道**（WS2-03）：光标 / "谁在看哪一段"的 20fps 预算控制。
//!
//! # 它为什么可以"丢帧"
//!
//! Presence 与 op **不是一类东西**，这条边界是整个模块的设计前提：
//!
//! | | op（协同编辑） | presence（光标/视口） |
//! |---|---|---|
//! | 丢了会怎样 | **丢改动**（§5.2 最贵的形态） | 光标**跳一下**，下一次广播就纠正回来 |
//! | 落库 | 必须（§5.3 取证链路） | **绝不** |
//! | 参与收敛判定 | 是（状态指纹的一部分） | **绝不** |
//! | 节流 | 不可以 | **必须**（20fps 预算，见 [`PresenceBudget`]） |
//!
//! 因此本模块**刻意不持有**任何 `TimelineStore` / 审计流 / 房间的引用 ——
//! "presence 不影响正确性"这件事不是靠自觉，而是**结构上没有路径**。
//!
//! # 丢帧之后为什么不是"补发队列"
//!
//! 被预算丢掉的帧代表**过时的位置**，把它们排队补发出去只会让对端看到一串
//! 越来越旧的光标（"追着光标跑"）。正确做法是**合并**：永远只保留**最新**位置，
//! 下一次允许广播时把它带出去。`latest` 就是为此存在的。
//!
//! # 与协议的关系
//!
//! `PresenceFrame` / `Cursor` 的消息定义**早已在 `proto/` 里**
//!（`op.proto` 的 `PresenceFrame`、`timeline.proto` 的 `Cursor`），
//! 本模块只补上**通道与预算**，并把载荷接到线格式（[`crate::wire`]）。
//! **仍然缺**的是"presence 帧走哪条网络帧" —— 那需要新增一个帧标签
//!（`MessageTag`），属**协议变更**，因此单独登记为 G-59 而不是顺手塞进来。

use std::collections::BTreeMap;

use crate::message::{Cursor, PresenceFrame};

/// 20fps 预算（WS2-03）。
///
/// # 为什么预算是**纯函数**而不是内嵌 `Instant::now()`
///
/// "什么时候允许广播"是本模块唯一的策略，而策略必须能被**穷举测试**。
/// 把时钟藏进判定里会让它不可测（本仓在 `decide_auto_save` 上已经吃过这条教训：
/// 一个"平时不触发、出问题时才重要"的机制，靠人盯着看是最不可靠的验证方式）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresenceBudget {
    /// 两次广播之间的最小间隔（毫秒）。
    pub min_interval_ms: u64,
}

impl Default for PresenceBudget {
    fn default() -> Self {
        Self::fps(20)
    }
}

impl PresenceBudget {
    /// 按目标帧率构造。
    ///
    /// 用**整数除法**取整（`1000 / fps`），因此实际帧率**不低于**目标值：
    /// 20fps → 50ms（正好），30fps → 33ms（≈30.3fps，略快）。
    /// 宁可略快也不要略慢 —— 略慢会让光标在快动作下明显拖尾。
    #[must_use]
    pub const fn fps(fps: u32) -> Self {
        let fps = if fps == 0 { 1 } else { fps };
        Self {
            min_interval_ms: 1000 / fps as u64,
        }
    }

    /// 不节流（测试与"本地单人"场景用；**不是**给协同用的默认值）。
    #[must_use]
    pub const fn unlimited() -> Self {
        Self { min_interval_ms: 0 }
    }

    /// 距上次广播 `since_last_ms` 之后，现在允许广播吗。
    ///
    /// `None` 表示"此前从未广播过" ⇒ **永远允许**（第一次必须能发出去，
    /// 否则用户的光标要等一个预算周期才出现）。
    ///
    /// 边界取**闭区间**：`since_last_ms == min_interval_ms` 就允许 ——
    /// 20fps 意味着"每 50ms 一帧"，第 50ms 那一帧必须算数。
    #[must_use]
    pub const fn allows(self, since_last_ms: Option<u64>) -> bool {
        match since_last_ms {
            None => true,
            Some(elapsed) => elapsed >= self.min_interval_ms,
        }
    }
}

/// 一次 `publish` 的结果。
#[derive(Clone, Debug, PartialEq)]
pub enum PublishOutcome {
    /// 允许广播：调用方把它发给订阅者。
    Sent(PresenceFrame),
    /// 被预算**丢弃**：这不是错误 —— presence 允许丢帧（WS2-03）。
    ///
    /// 但它对应的事实必须可见（§1.2）：调用方可以据此在自己的诊断里记账，
    /// 而"最新位置"已经合并进 [`PresenceChannel::latest_frame`]，
    /// 下一次允许广播时会把它带出去。
    Dropped {
        /// 距上一次真正广播过去了多少毫秒。
        since_last_ms: u64,
    },
}

impl PublishOutcome {
    /// 是否真的上了广播。
    #[must_use]
    pub const fn was_sent(&self) -> bool {
        matches!(self, Self::Sent(_))
    }

    /// 被丢弃时距上次广播的毫秒数（发出时为 `None`）。
    #[must_use]
    pub const fn dropped_after_ms(&self) -> Option<u64> {
        match self {
            Self::Sent(_) => None,
            Self::Dropped { since_last_ms } => Some(*since_last_ms),
        }
    }
}

/// 一个房间的 presence 通道。
///
/// **按 actor 独立计预算**：三个人各自 20fps，而不是"三个人合计 20fps"——
/// 后者会让第四个人进来时每个人的光标都变卡，而那与"我自己的光标流畅度"
/// 完全无关（一个参与者不该因为别人加入而变慢）。
#[derive(Clone, Debug)]
pub struct PresenceChannel {
    budget: PresenceBudget,
    /// 每个 actor 最后一次**真正发出**的时刻（毫秒）。
    last_sent_ms: BTreeMap<String, u64>,
    /// 每个 actor 的**最新位置**（不管有没有发出去）—— 合并语义的载体。
    latest: BTreeMap<String, PresenceFrame>,
    /// 真正广播出去的帧数（累计）。
    published: u64,
    /// 被预算丢弃的帧数（累计，**对调用方可见**）。
    dropped: u64,
}

impl Default for PresenceChannel {
    fn default() -> Self {
        Self::new(PresenceBudget::default())
    }
}

impl PresenceChannel {
    /// 新建（默认 20fps）。
    #[must_use]
    pub fn new(budget: PresenceBudget) -> Self {
        Self {
            budget,
            last_sent_ms: BTreeMap::new(),
            latest: BTreeMap::new(),
            published: 0,
            dropped: 0,
        }
    }

    /// 当前预算。
    #[must_use]
    pub const fn budget(&self) -> PresenceBudget {
        self.budget
    }

    /// 累计广播帧数。
    #[must_use]
    pub const fn published_count(&self) -> u64 {
        self.published
    }

    /// 累计丢弃帧数（budget 生效的证据；诊断与判据都读它）。
    #[must_use]
    pub const fn dropped_count(&self) -> u64 {
        self.dropped
    }

    /// 当前在频道里的 actor（有序）。
    #[must_use]
    pub fn subscribers(&self) -> Vec<String> {
        self.latest.keys().cloned().collect()
    }

    /// 某个 actor 的**最新位置**（含那些没被广播出去的更新）。
    #[must_use]
    pub fn latest_frame(&self, actor: &str) -> Option<&PresenceFrame> {
        self.latest.get(actor)
    }

    /// 频道里每个 actor 的最新位置（有序，按 actor）。
    #[must_use]
    pub fn latest_frames(&self) -> Vec<&PresenceFrame> {
        self.latest.values().collect()
    }

    /// 广播一次光标。
    ///
    /// # 两条语义都要紧
    ///
    /// 1. **无条件更新最新位置**：无论这一帧发不发得出去，`latest` 都记下它 ——
    ///    否则被丢掉的更新会永久丢失（那就成了"丢帧"而不是"降帧"；
    ///    presence 允许降帧，不允许丢状态）；
    /// 2. **按预算决定发不发**：不允许时计入 `dropped` 并返回 [`PublishOutcome::Dropped`]。
    pub fn publish(&mut self, cursor: Cursor, room_id: &str, now_ms: u64) -> PublishOutcome {
        let frame = PresenceFrame {
            room_id: room_id.to_string(),
            cursor,
            sent_at_unix_ms: now_ms,
        };
        let actor = frame.cursor.actor.clone();
        // ① 最新位置先落下（与"发不发"无关）。
        self.latest.insert(actor.clone(), frame.clone());

        // ② 预算判定。
        let since_last = self
            .last_sent_ms
            .get(&actor)
            .map(|last| now_ms.saturating_sub(*last));
        if self.budget.allows(since_last) {
            self.last_sent_ms.insert(actor, now_ms);
            self.published = self.published.saturating_add(1);
            PublishOutcome::Sent(frame)
        } else {
            self.dropped = self.dropped.saturating_add(1);
            PublishOutcome::Dropped {
                since_last_ms: since_last.unwrap_or(0),
            }
        }
    }

    /// 某个 actor 离开（关掉光标，不留残影）。
    ///
    /// 返回是否真的移除了它 —— 重复离开是幂等的。
    ///
    /// **预算历史也一并清掉**：否则"离开又回来"的新会话，它的第一个光标会被上一次
    /// 会话的残留历史拦下，用户看到的是"我回来了但光标不动"。
    pub fn leave(&mut self, actor: &str) -> bool {
        self.last_sent_ms.remove(actor);
        self.latest.remove(actor).is_some()
    }
}

/// **服务端扇出表**（CHG-2026-002）：房间里每个 actor 的最新位置。
///
/// # 它为什么与 [`PresenceChannel`] 是两个类型
///
/// 两者都叫"最新位置"，但**职责的边界不同**，合并成一个会立刻出现两个问题：
///
/// | | `PresenceChannel`（客户端） | `PresenceRelay`（服务端） |
/// |---|---|---|
/// | 管什么 | 我方**发不发**（预算、丢帧计数） | 别人**看见什么**（扇出） |
/// | 有没有节流 | 有（20fps 预算） | **没有**：节流是发送方的义务 |
/// | 有没有计数器 | 有（`published` / `dropped`） | **没有**：服务端不做质量判断 |
///
/// 服务端**不做**预算，理由是预算属于"多少帧值得发"，而服务端**没有权利**
/// 决定用户的光标流畅度（那是产品决策）；它只做一件有界的事：记住每个 actor
/// 的最新一条，谁问我，我就把**别人的**最新一条给他。
///
/// # 为什么没有"每接收者的水位线"（这是刻意的）
///
/// 有了水位线就得为**每个 (接收者, 发送者) 对**存一个位置：那是 O(n²) 的状态，
/// 而且它会在"有人断线再也不回来"时永久泄漏。没有水位线的代价只是
/// **同一条最新帧可能被重复返回** —— 而 presence 本来就允许重复
/// （[`crate::message::PresenceUpdateResponse`] 的消费者义务第 1 条：
/// 按 actor 取最新，不得当事件流）。
///
/// 于是存储是 **O(参与者数)**，响应也是 **O(参与者数)**，与帧率、会话时长无关。
/// 扇出表最多记住多少个 actor（超过就淘汰**最久没更新**的那个）。
///
/// # 为什么必须有上界（而"参与者不会很多"不是理由）
///
/// 表是按 **actor** 记的，而 actor 是**客户端自报**的（`net.rs` 顶部已写明本阶段
/// 没有认证）。于是任何人都可以用一批 actor 名把这张表撑大 —— 没有上界就是
/// "连接即内存增长"的又一个入口。取 64：远超一个剪辑房间的真实人数
/// （B1 是 3 人），又不至于让"谁的光标在哪"这件事占掉可观内存。
///
/// 淘汰是**可见**的（[`PresenceRelay::evicted_count`]）：静默淘汰会让
/// "某个人的光标从此再也不出现"变成一个无法解释的现象。
pub const MAX_RELAY_ACTORS: usize = 64;

#[derive(Clone, Debug, Default)]
pub struct PresenceRelay {
    /// `actor → 该 actor 的最新一帧`。`BTreeMap` 保证扇出顺序确定（可判据）。
    latest: BTreeMap<String, PresenceFrame>,
    /// `actor → 本表内部的自增更新序号`。
    ///
    /// # 为什么不用 `sent_at_unix_ms` 排序（这是刻意的）
    ///
    /// 它是**客户端**的墙钟：三台机器的钟不可能对齐，用别人的钟决定淘汰顺序
    /// 等于把"淘汰谁"变成一个无法复现的量（判据会时红时绿）。用本表的自增序号
    /// 则完全确定：同一串输入必然淘汰同一个 actor。
    order: BTreeMap<String, u64>,
    /// 下一个自增序号。
    next_seq: u64,
    /// 累计淘汰数（可见，不静默）。
    evicted: u64,
}

impl PresenceRelay {
    /// 空表。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前登记在案的 actor 数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.latest.len()
    }

    /// 每个 actor 的最新位置（按 actor 升序）。
    #[must_use]
    pub fn frames(&self) -> Vec<&PresenceFrame> {
        self.latest.values().collect()
    }

    /// 记下**别人**的最新位置（客户端侧的视图：收到什么就覆盖什么）。
    ///
    /// 与 [`PresenceRelay::update`] 的区别只在返回值：这里不需要扇出，
    /// 因此不返回别人的帧（那会白白克隆一遍）。上界与淘汰规则完全共用。
    pub fn remember(&mut self, frame: PresenceFrame) {
        let actor = frame.cursor.actor.clone();
        if !self.latest.contains_key(&actor) {
            self.evict_oldest_if_full();
        }
        self.latest.insert(actor.clone(), frame);
        self.next_seq = self.next_seq.saturating_add(1);
        self.order.insert(actor, self.next_seq);
    }

    /// 是否没有任何人在广播。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.latest.is_empty()
    }

    /// 某个 actor 的最新位置。
    #[must_use]
    pub fn latest_frame(&self, actor: &str) -> Option<&PresenceFrame> {
        self.latest.get(actor)
    }

    /// **一次发布 + 一次扇出**（服务端处理一帧 `PresenceUpdateRequest` 的全部语义）。
    ///
    /// - `actor` 是本次请求的发起者（来自请求，与帧内的 `cursor.actor` **同源**，
    ///   这里以请求的 `actor` 为准：它是路由身份，帧内的字段只是载荷）；
    /// - `frames` 是本请求携带的位置，**只取最后一条**：同一次请求里给多个位置
    ///   没有意义（中间那些已经过时），而"取最后一条"与客户端"合并而非排队"
    ///   是同一个決策的两面；
    /// - `frames` **可以为空** = 只收不发（只读观察者）。
    ///
    /// 返回：房间里**其他** actor 各自的最新位置（不含 `actor` 自己），按 actor 升序。
    ///
    /// # 为什么"不含自己"必须写进语义而不是留给调用方过滤
    ///
    /// 自己给自己回一份光标没有意义，而且它会**掩盖**一个真实缺陷：
    /// 若服务端把请求者的位置也回传，客户端"别人的光标"里就会多出一个自己的影子 ——
    /// 界面上的表现是"多了一个光标在跟着我动"。让服务端从源头排除，
    /// 调用方就没有机会写错这一条。
    pub fn update(&mut self, actor: &str, frames: &[PresenceFrame]) -> Vec<PresenceFrame> {
        if let Some(frame) = frames.last() {
            // 新 actor 且表已满 → 先腾位置（淘汰最久没更新的那个）。
            if !self.latest.contains_key(actor) {
                self.evict_oldest_if_full();
            }
            self.latest.insert(actor.to_string(), frame.clone());
            self.next_seq = self.next_seq.saturating_add(1);
            self.order.insert(actor.to_string(), self.next_seq);
        }
        self.latest
            .iter()
            .filter(|(other, _)| other.as_str() != actor)
            .map(|(_, frame)| frame.clone())
            .collect()
    }

    /// 某个 actor 离开房间：**必须**清掉它的位置。
    ///
    /// 不清的后果是"幽灵光标"：那个人已经走了，光标还停在最后的位置上，
    /// 而界面上没有任何东西能解释它为什么不动。返回是否真的移除了（幂等）。
    pub fn leave(&mut self, actor: &str) -> bool {
        self.order.remove(actor);
        self.latest.remove(actor).is_some()
    }

    /// 累计淘汰数（表满时挤掉最久没更新的 actor）。
    #[must_use]
    pub const fn evicted_count(&self) -> u64 {
        self.evicted
    }

    /// 表满时淘汰**最久没更新**的那个 actor（按本表自增序号，与任何时钟无关）。
    fn evict_oldest_if_full(&mut self) {
        if self.latest.len() < MAX_RELAY_ACTORS {
            return;
        }
        // 序号唯一 ⇒ `min_by_key` 必然选出唯一的一个，没有并列。
        let victim = self
            .order
            .iter()
            .min_by_key(|(_, seq)| **seq)
            .map(|(actor, _)| actor.clone());
        if let Some(victim) = victim {
            self.latest.remove(&victim);
            self.order.remove(&victim);
            self.evicted = self.evicted.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod relay_tests;
