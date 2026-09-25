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

#[cfg(test)]
mod tests;
