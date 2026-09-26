//! op 的**到达溯源**：它是在本端产生的，还是从远端到达的，以及**什么时候**到达的。
//!
//! # 为什么需要单独记这个
//!
//! `docs/process/evidence-pack.md` §4 要求 `events/ops.ndjson` 每条带两个字段：
//!
//! - `received_at_unix_ms` —— 该端**收到**的时间（用于判断乱序到达，**不参与顺序判定**）；
//! - `source` —— `local` / `remote`（区分本地产出与远端到达）。
//!
//! 这两个值在模型里**无处可取**：`Op` 只有逻辑时钟 `(lamport, actor, seq)`，
//! 而逻辑时钟**故意**与墙钟无关（ADR：顺序由逻辑时钟定，不靠时间）。
//! 所以它们必须在"op 进入本端"的那一刻**采集下来**，事后再也算不出来。
//!
//! # 为什么不能在导出时"现编"
//!
//! 导出时编一个 `received_at_unix_ms = now` 会让所有 op 看起来**同时到达**，
//! 于是"乱序到达"这类缺陷在取证包里被抹平 —— 那正是支持人员最需要看到的信息。
//! 溯源必须在**事件发生时**记录，这是它唯一有价值的形式。
//!
//! # 有界（这一点是刻意的，且**不静默**）
//!
//! 每个已确认 op 记一条，长会话会一路涨。因此日志有上限（[`ProvenanceLog::capacity`]），
//! 超限时**按 OpId 序淘汰最早的一批**并递增 `dropped`：
//!
//! - 淘汰是**可见的** —— 导出时 `provenance_dropped > 0` 会出现在 manifest 里，
//!   且受影响的 op 在 `ops.ndjson` 里 `source = "unknown"`，绝不假装成 `local`；
//! - 选 OpId 序而不是到达序，是为了让"淘汰了什么"**确定性**可复现
//!   （到达序在不同端不同，等于把不确定性写进取证包）。
//!
//! 「静默丢失」是本项目的 P0 违纪；这里宁可让字段变成刺眼的 `unknown`。

use std::collections::{BTreeMap, VecDeque};

use draftlink_model::{Op, OpId};

/// op 的来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// 本端产生（用户在本机做的编辑）。
    Local,
    /// 从远端到达（服务端回声或对端推送）。
    Remote,
    /// 溯源已不可用（记录被淘汰、或该 op 未经由本模块记录）。
    ///
    /// **这个值存在是为了不被误读**：把它写成 `Local` 会让"这条到底从哪来"
    /// 变成一句假话，而假信息比缺信息更贵。
    Unknown,
}

impl Source {
    /// 写进 `ops.ndjson` 的取值（`local` / `remote` / `unknown`）。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
            Self::Unknown => "unknown",
        }
    }

    /// 从盘上读回的取值（`as_str` 的逆）。
    ///
    /// **认不出来一律 [`Source::Unknown`]**：猜一个来源（"看着像本端"）会让证据
    /// 变成假话，而假信息比缺信息更贵 —— 本文件顶部那条纪律对读路径同样成立。
    #[must_use]
    pub fn from_tag(tag: &str) -> Self {
        match tag {
            "local" => Self::Local,
            "remote" => Self::Remote,
            _ => Self::Unknown,
        }
    }
}

/// 一条溯源记录。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Provenance {
    /// 该端**收到**该 op 的墙钟时间（Unix 毫秒）。
    pub received_at_unix_ms: u64,
    /// 来源。
    pub source: Source,
}

impl Provenance {
    /// 新建。
    #[must_use]
    pub const fn new(received_at_unix_ms: u64, source: Source) -> Self {
        Self {
            received_at_unix_ms,
            source,
        }
    }

    /// 溯源不可用（被淘汰 / 未记录）。
    #[must_use]
    pub const fn unknown() -> Self {
        Self {
            received_at_unix_ms: 0,
            source: Source::Unknown,
        }
    }
}

/// 默认容量。65536 条 ≈ 长会话几天量级的 op 数，每条几十字节 ⇒ 几 MB 上限。
pub const DEFAULT_CAPACITY: usize = 65_536;

/// 有界的 op 溯源日志。
///
/// 迭代顺序 = `OpId` 序（`BTreeMap`）⇒ **确定性**。
#[derive(Clone, Debug)]
pub struct ProvenanceLog {
    records: BTreeMap<OpId, Provenance>,
    /// 到达顺序（仅用于"淘汰最早到达的"，不作为对外迭代序）。
    arrival: VecDeque<OpId>,
    capacity: usize,
    dropped: u64,
}

impl Default for ProvenanceLog {
    fn default() -> Self {
        Self::new()
    }
}

impl ProvenanceLog {
    /// 新建（默认容量）。
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }

    /// 新建并指定容量（容量 0 视为 1：日志退化成"只记最后一条"，但不会除零/越界）。
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            records: BTreeMap::new(),
            arrival: VecDeque::new(),
            capacity: capacity.max(1),
            dropped: 0,
        }
    }

    /// 容量。
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// 记录数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// 被淘汰的记录数（> 0 时导出必须可见）。
    #[must_use]
    pub const fn dropped(&self) -> u64 {
        self.dropped
    }

    /// 记录一条 op 的到达溯源。
    ///
    /// **幂等且"先到先得"**：同一个 `OpId` 重复记录时保留**第一次**的值。
    /// 理由：第一次到达才是真正的事件（后续都是重放/重复投递），
    /// 覆盖它会把"其实先到了"改写成"后到了"，正好丢掉乱序证据。
    pub fn record(&mut self, id: &OpId, provenance: Provenance) {
        if self.records.contains_key(id) {
            return;
        }
        self.records.insert(id.clone(), provenance);
        self.arrival.push_back(id.clone());
        self.evict_if_needed();
    }

    /// 从一条 op 记录（`local` / `remote` 由其来源决定）。
    pub fn record_op(&mut self, op: &Op, received_at_unix_ms: u64, source: Source) {
        self.record(&op.id, Provenance::new(received_at_unix_ms, source));
    }

    /// 取某条 op 的溯源；缺失或已淘汰时返回 [`Provenance::unknown`]。
    ///
    /// **返回 `unknown` 而不是 `None`**，是为了让调用点无法"忘了处理缺失" ——
    /// `ops.ndjson` 的每条都必须有 `source` 字段，缺字段会让回放工具解析失败。
    #[must_use]
    pub fn get(&self, id: &OpId) -> Provenance {
        self.records
            .get(id)
            .copied()
            .unwrap_or_else(Provenance::unknown)
    }

    /// 按 `OpId` 序导出 `(OpId, Provenance)`（确定性）。
    ///
    /// 不加 `#[must_use]`：返回的是 `impl Iterator`，它本身已被标记 `must_use`，
    /// 再加一次会被 clippy 判为冗余（而冗余的 lint 注解会让人开始忽略 lint）。
    pub fn iter(&self) -> impl Iterator<Item = (&OpId, &Provenance)> {
        self.records.iter()
    }

    /// 清空（打开另一个工程时用：旧工程的溯源对新工程毫无意义）。
    pub fn clear(&mut self) {
        self.records.clear();
        self.arrival.clear();
        // `dropped` **不清零**：它记录的是"这个进程总共丢过多少"，
        // 清零会让"曾经丢过"这件事在导出时消失。
    }

    /// 超限时按**到达序**淘汰最早的一批（到达序与 OpId 序在正常情况下同向增长）。
    fn evict_if_needed(&mut self) {
        while self.records.len() > self.capacity {
            let Some(oldest) = self.arrival.pop_front() else {
                // 理论不可达：records 非空时 arrival 必然非空。
                // 但不能 `unwrap`（deny 级），也不能死循环 —— 直接收手。
                break;
            };
            if self.records.remove(&oldest).is_some() {
                self.dropped = self.dropped.saturating_add(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use draftlink_model::LogicalClock;

    fn id(lamport: u64, actor: &str, seq: u64) -> OpId {
        OpId::new(LogicalClock::new(lamport, actor, seq))
    }

    #[test]
    fn records_and_reads_back() {
        let mut log = ProvenanceLog::new();
        let a = id(1, "zhang", 1);
        log.record(&a, Provenance::new(1000, Source::Local));

        assert_eq!(log.len(), 1);
        assert_eq!(
            log.get(&a),
            Provenance::new(1000, Source::Local),
            "记录必须原样读回"
        );
        // 未记录的返回 unknown，而不是 None（调用点无法"忘了处理"）。
        assert_eq!(log.get(&id(99, "li", 9)).source, Source::Unknown);
    }

    #[test]
    fn first_arrival_wins_so_out_of_order_evidence_survives() {
        let mut log = ProvenanceLog::new();
        let a = id(5, "li", 2);
        // 先作为 remote 到达，随后又被重复投递一次
        log.record(&a, Provenance::new(2000, Source::Remote));
        log.record(&a, Provenance::new(3000, Source::Local));

        assert_eq!(log.len(), 1, "重复记录不得增加条目");
        assert_eq!(
            log.get(&a),
            Provenance::new(2000, Source::Remote),
            "第一次到达才是真事件；覆盖它等于丢掉乱序证据"
        );
    }

    #[test]
    fn iteration_is_deterministic_by_op_id() {
        let mut log = ProvenanceLog::new();
        // 故意乱序插入
        log.record(&id(3, "b", 1), Provenance::new(30, Source::Remote));
        log.record(&id(1, "a", 1), Provenance::new(10, Source::Local));
        log.record(&id(2, "a", 2), Provenance::new(20, Source::Local));

        let order: Vec<u64> = log.iter().map(|(k, _)| k.clock.lamport).collect();
        assert_eq!(order, vec![1, 2, 3], "必须按 OpId 序，不按到达序");
    }

    #[test]
    fn overflow_evicts_oldest_and_is_visible() {
        let mut log = ProvenanceLog::with_capacity(3);
        for i in 1..=5u64 {
            log.record(&id(i, "a", i), Provenance::new(i * 10, Source::Local));
        }

        assert_eq!(log.len(), 3, "容量必须被尊重");
        assert_eq!(log.dropped(), 2, "淘汰数必须可见 —— 静默丢失是 P0 违纪");
        // 淘汰的是最早到达的两条（lamport 1、2）
        assert_eq!(log.get(&id(1, "a", 1)).source, Source::Unknown);
        assert_eq!(log.get(&id(2, "a", 2)).source, Source::Unknown);
        // 后三条仍在，且值正确
        assert_eq!(log.get(&id(5, "a", 5)), Provenance::new(50, Source::Local));
    }

    #[test]
    fn capacity_zero_degrades_gracefully_instead_of_panicking() {
        // 传入 0 是调用方的错，但**不该 panic**（deny 级禁止 panic 路径）——
        // 退化成容量 1 并继续工作，同时淘汰数是可见的。
        let mut log = ProvenanceLog::with_capacity(0);
        assert_eq!(log.capacity(), 1);
        log.record(&id(1, "a", 1), Provenance::new(1, Source::Local));
        log.record(&id(2, "a", 2), Provenance::new(2, Source::Local));
        assert_eq!(log.len(), 1);
        assert_eq!(log.dropped(), 1);
    }

    #[test]
    fn clear_drops_entries_but_keeps_the_dropped_counter() {
        let mut log = ProvenanceLog::with_capacity(2);
        for i in 1..=3u64 {
            log.record(&id(i, "a", i), Provenance::new(i, Source::Local));
        }
        assert_eq!(log.dropped(), 1);

        log.clear();
        assert!(log.is_empty());
        assert_eq!(
            log.dropped(),
            1,
            "清零 dropped 会让『曾经丢过』这件事在导出时消失"
        );
    }

    #[test]
    fn source_strings_match_the_spec() {
        // 规范 §4 写死是小写 local / remote；拼错会让回放工具读不出来。
        assert_eq!(Source::Local.as_str(), "local");
        assert_eq!(Source::Remote.as_str(), "remote");
        assert_eq!(Source::Unknown.as_str(), "unknown");
    }
}
