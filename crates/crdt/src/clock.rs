//! 逻辑时钟的**派生工具**（类型本身不在这里）。
//!
//! 纪律（手册 §1.1）：`LogicalClock` / `OpId` / `OpKey` 的**唯一定义处**是
//! `draftlink_model::time`。本模块只重新导出它们，并提供 model 没提供的增量件：
//!
//! - 具名全序入口 [`compare_clock`]（委托给 model 类型的 `Ord`，而不是另写一套比较）；
//! - 本地自增 / 接收合并的纯函数 [`tick_local`] / [`join`] / [`observe`]；
//! - 有状态的本地时钟生成器 [`LocalClock`]；
//! - [`VersionVector`]：proto `repeated LogicalClock have` 的本地表示，
//!   断线重连「只补发缺失部分」（WS2-02）与回收窗口判定（WS1-02）都要它。
//!
//! ## 绝不读 wall clock（WS2-01）
//!
//! 顺序判定所需的信息全部在 `(lamport, actor, seq)` 三个字段里。本模块（以及整个
//! crate）不出现任何 `std::time` 引用 —— 三台机器系统时钟漂移 ±5 分钟也不会影响
//! 两端的顺序判定结果。

use core::cmp::Ordering;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use draftlink_model::{LogicalClock, OpId, OpKey};

/// 具名全序比较：`(lamport, actor, seq)`。
///
/// 直接委托给 model 类型的 `Ord`（`LogicalClock` 的字段声明顺序就是全序），
/// 因此**不存在第二套比较规则**。
///
/// 注：model 另外导出了 `clock_total_order`（`draftlink_model::apply`）。
/// 待确认其签名与本函数的用途是否完全重合后，应删除其中之一（见交付报告的待裁决项）。
#[must_use]
pub fn compare_clock(left: &LogicalClock, right: &LogicalClock) -> Ordering {
    left.cmp(right)
}

/// 本地自增：`lamport + 1`、`seq + 1`，actor 不变。
///
/// 溢出时饱和 —— 协同内核里任何 panic 路径都是 D0 风险（§5.2）。
#[must_use]
pub fn tick_local(clock: &LogicalClock) -> LogicalClock {
    LogicalClock::new(
        clock.lamport.saturating_add(1),
        clock.actor.clone(),
        clock.seq.saturating_add(1),
    )
}

/// 纯格合并（join）：取 `lamport` 最大值；actor 相同时再取 `seq` 最大值。
///
/// 幂等、可交换、可结合。这是「已观测到的最大时钟」的合并规则。
/// **不自增**：要产生新 op 请用 [`observe`]。
#[must_use]
pub fn join(local: &LogicalClock, remote: &LogicalClock) -> LogicalClock {
    let seq = if local.actor == remote.actor {
        local.seq.max(remote.seq)
    } else {
        // 不同 actor 的 seq 不可比，保持自身序号。
        local.seq
    };
    LogicalClock::new(local.lamport.max(remote.lamport), local.actor.clone(), seq)
}

/// 观测到远端时钟后，本地**下一次**自增得到的时钟：`join` 再 `tick_local`。
///
/// 语义与 model 的 `LogicalClock::observe` 一致；差别仅在「同 actor 时先取 `max(seq)`」
/// （更保守，见交付报告的待裁决项）。
#[must_use]
pub fn observe(local: &LogicalClock, remote: &LogicalClock) -> LogicalClock {
    tick_local(&join(local, remote))
}

/// op 键的展示标签（仅用于诊断与摘要，**不参与任何决胜判定**）。
#[must_use]
pub fn op_key_label(key: &OpKey) -> String {
    format!("{}#{}", key.actor, key.seq)
}

/// 有状态的本地时钟生成器：把「本 actor 的下一个 opId」收在一个地方，
/// 避免调用点各自拼 lamport/seq 而拼错。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalClock {
    clock: LogicalClock,
}

impl LocalClock {
    /// 新建：`lamport = 0, seq = 0`，因此第一次 [`LocalClock::next_id`] 产出 `(1, actor, 1)`。
    #[must_use]
    pub fn new(actor: impl Into<String>) -> Self {
        Self {
            clock: LogicalClock::new(0, actor, 0),
        }
    }

    /// 操作者。
    #[must_use]
    pub fn actor(&self) -> &str {
        &self.clock.actor
    }

    /// 当前时钟。
    #[must_use]
    pub const fn current(&self) -> &LogicalClock {
        &self.clock
    }

    /// 产生下一个 op 的 id（自增）。
    pub fn next_id(&mut self) -> OpId {
        self.clock = tick_local(&self.clock);
        OpId::new(self.clock.clone())
    }

    /// 观测远端时钟（收到 op / 拉取到新 op 后调用），保证之后产生的时钟领先于已见者。
    pub fn observe(&mut self, remote: &LogicalClock) {
        self.clock = observe(&self.clock, remote);
    }

    /// 观测一批时钟。
    pub fn observe_all<'a, I>(&mut self, remotes: I)
    where
        I: IntoIterator<Item = &'a LogicalClock>,
    {
        for remote in remotes {
            self.observe(remote);
        }
    }
}

impl Default for LocalClock {
    fn default() -> Self {
        Self::new("")
    }
}

/// 版本向量：proto `repeated LogicalClock have` 的本地表示。
///
/// 每个 actor 只保留一个「已观测到的最大时钟」。它服务于两件事：
///
/// 1. `JoinRoomRequest.have` / `PullOpsRequest.have` —— 断线重连时告诉服务端
///    「我已经有什么」，服务端据此只补发缺失部分（WS2-02「断网 30 分钟改动 100% 合并」）；
/// 2. 回收窗口判定要的「当前观测到的最大 lamport」（[`VersionVector::max_lamport`]）——
///    用逻辑时钟而不是 wall clock，保证窗口判定两端一致（WS2-01）。
///
/// **注意**：这是 model 没有提供的类型，属于本 crate 的增量价值。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionVector {
    /// actor → 已观测到的最大时钟。
    entries: BTreeMap<String, LogicalClock>,
}

impl VersionVector {
    /// 空向量。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 从 `repeated LogicalClock` 构造（proto `have` 字段的直接映射）。
    #[must_use]
    pub fn from_clocks<'a, I>(clocks: I) -> Self
    where
        I: IntoIterator<Item = &'a LogicalClock>,
    {
        let mut vector = Self::new();
        vector.observe_all(clocks);
        vector
    }

    /// 观测一个时钟：同一 actor 取 `(lamport, seq)` 字典序较大者。
    pub fn observe(&mut self, clock: &LogicalClock) {
        let replace = match self.entries.get(&clock.actor) {
            Some(existing) => (existing.lamport, existing.seq) < (clock.lamport, clock.seq),
            None => true,
        };
        if replace {
            self.entries.insert(clock.actor.clone(), clock.clone());
        }
    }

    /// 观测一批时钟。
    pub fn observe_all<'a, I>(&mut self, clocks: I)
    where
        I: IntoIterator<Item = &'a LogicalClock>,
    {
        for clock in clocks {
            self.observe(clock);
        }
    }

    /// 取某 actor 的最大时钟。
    #[must_use]
    pub fn get(&self, actor: &str) -> Option<&LogicalClock> {
        self.entries.get(actor)
    }

    /// 某 actor 的最大 lamport（未见过则为 0）。
    #[must_use]
    pub fn lamport_of(&self, actor: &str) -> u64 {
        self.entries.get(actor).map_or(0, |clock| clock.lamport)
    }

    /// 全局最大 lamport（回收窗口判定的输入）。
    #[must_use]
    pub fn max_lamport(&self) -> u64 {
        self.entries
            .values()
            .map(|clock| clock.lamport)
            .max()
            .unwrap_or(0)
    }

    /// 条目数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 格合并（并集取 max）。幂等、可交换、可结合。
    pub fn merge(&mut self, other: &Self) {
        for clock in other.entries.values() {
            self.observe(clock);
        }
    }

    /// 本向量是否覆盖给定时钟（即该 op 已被观测过）。
    #[must_use]
    pub fn covers(&self, clock: &LogicalClock) -> bool {
        match self.entries.get(&clock.actor) {
            Some(mine) => (mine.lamport, mine.seq) >= (clock.lamport, clock.seq),
            None => false,
        }
    }

    /// 转成 `repeated LogicalClock` 形状（按 actor 排序，输出稳定）。
    #[must_use]
    pub fn to_clocks(&self) -> Vec<LogicalClock> {
        self.entries.values().cloned().collect()
    }

    /// 返回 `remote` 中**不被本向量覆盖**的条目，供服务端计算补发集合。
    #[must_use]
    pub fn missing_from(&self, remote: &Self) -> Vec<LogicalClock> {
        remote
            .entries
            .values()
            .filter(|clock| !self.covers(clock))
            .cloned()
            .collect()
    }
}
