//! 幂等去重：同一 `opId` 重复投递只生效一次（WS2-02）。
//!
//! ## 为什么必须是显式集合
//!
//! 一个常见的错误实现是「记住每个 actor 见过的最大 seq，`seq <= max` 就跳过」。
//! 这在乱序到达下会**丢掉合法操作**：设某 actor 的 op 序列是 seq=1..5，
//! 若 seq=3 先到并把 max 推到 3，随后到达的 seq=2 会被误判为重复而丢弃 ——
//! 两端就此分歧。
//!
//! 所以这里用 `(actor, seq)` 的**显式集合**（[`crate::dedup::DedupSet`]）。
//! 代价是内存随 op 数增长；收缩需要因果稳定前沿，属 B1 工作
//! （见 [`DedupSet::compact`]）。

use std::collections::BTreeSet;

// 幂等去重键的唯一定义处是 `draftlink_model::time`（proto `Op.id.clock` 的 `(actor, seq)` 投影）。
use draftlink_model::OpKey;

use crate::error::{SyncError, SyncResult};

/// 幂等去重集合。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DedupSet {
    seen: BTreeSet<OpKey>,
}

impl DedupSet {
    /// 空集合。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一个 op 键。
    ///
    /// 返回 `true` 表示**首次见到**（调用方应当让它生效）；
    /// 返回 `false` 表示重复投递（调用方必须**不产生任何副作用**）。
    pub fn insert(&mut self, key: &OpKey) -> bool {
        self.seen.insert(key.clone())
    }

    /// 是否已见过。
    #[must_use]
    pub fn contains(&self, key: &OpKey) -> bool {
        self.seen.contains(key)
    }

    /// 已记录的 op 数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    /// 并集合并（用于快照 / 状态差分同步）。
    pub fn merge(&mut self, other: &Self) {
        self.seen.extend(other.seen.iter().cloned());
    }

    /// 收缩去重集合。
    ///
    /// **尚未实现**：安全收缩需要「因果稳定前沿」（所有副本都已确认看过这些 op），
    /// 需要服务端维护并下发稳定前沿，属 B1 工作。阶段 0 保留全集。
    pub fn compact(&mut self, _stable_lamport: u64) -> SyncResult<usize> {
        Err(SyncError::not_implemented(
            "去重集合收缩（需要因果稳定前沿）",
            "B1",
        ))
    }
}
