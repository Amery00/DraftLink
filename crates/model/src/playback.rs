//! 播放计划（WS3-03 的**派生**半边）：某一时刻要渲染哪些层、每层对应素材里的哪一刻。
//!
//! # 为什么它在内核，而不是 UI 或媒体层
//!
//! 「某一时刻有哪些层、各自对应素材的哪一刻」是**时间线的纯函数**。让它出现在两个地方
//! （UI 里一套 TS、外壳里一套 Rust）就是两个真相源 —— 而本仓为「同一个判断写两遍」付过的
//! 代价已经写在 [`known-gaps.md`](../../../docs/process/known-gaps.md) 里：G-57 / G-72 / B-35
//! 都是「驱动自己重写了一遍被测路径」，于是被测路径**结构性不在覆盖面上**。
//!
//! 位置一律取**派生结果**（[`Timeline::derive_track`]）：这是
//! `tests/timeline-scenarios/SEMANTIC-ALIGNMENT.md` 的 K-06 与 ADR-0003 定死的分层 ——
//! 对外位置只读 `DerivedSpan`，不读 `Clip::start`、更不读位置意图。
//! **序列型轨道上这一点尤其明显**：它的位置是"顺序时长的累计和"（顺序是真相、位置是结果），
//! 而 `Clip::start` 在那个轨道上根本不是位置（有判据钉住）。
//!
//! 媒体层仍然**不认识** `Timeline`：它只收到"某素材（`asset_id`）的某一刻（`source_time`）"。
//! 解码、代理选择、缓存命中都在 `crates/media`（IT8 已落地）。
//!
//! # "1000 片段稳定 60fps" 的两个可判定半边
//!
//! 1. **每帧的工作量与片段总数无关**：索引按 `start` 排序 + 前缀最大结束点，
//!    查一层是 `O(log n + 命中数)`。判据用 [`FramePlan::examined`]（这一帧检查过多少个候选跨度）
//!    而**不是墙钟** —— 计数是确定的，墙钟不是（1000 片段下它必须远小于 1000）。
//!    墙钟那半边留给 L4（`#[ignore]`，由人或定时任务跑）。
//! 2. **相邻帧之间只有变化的部分需要动**：[`FramePlan::delta_from`] 给出新增/移除/保持，
//!    于是"播放稳定"在渲染侧是一条可判定的会计等式，而不是一句体感。
//!
//! # 诚实边界（不留给读者猜）
//!
//! - 本模块只覆盖**计划**。真实解码 / 合成 / 上屏与它们的时间预算**不在**这里 ——
//!   登记为 `known-gaps.md` 的 **G-76**；
//! - 半开区间：一个层的活跃区间是 `[start, start + duration)`。因此"上一个片段刚结束、
//!   下一个片段同时开始"的时刻**只有一个层**，不会闪两帧（有判据）；
//! - 时长为 0（或负）的跨度**永远不出现**，但**会被记下来**（[`PlaybackIndex::skipped`]）：
//!   静默跳过等于把"修复器没跑"这件事藏起来（§1.2 修复可见化）。

use serde::{Deserialize, Serialize};

use crate::time::Rational;
use crate::timeline::Timeline;
use crate::types::DerivedSpan;

/// 一层的身份：轨道 + 片段。用于[增量](FramePlan::delta_from)比较（**不用下标**：
/// 下标会在层集合变化时全部错位，而"哪一层进来了/出去了"才是渲染侧真正要知道的）。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LayerId {
    /// 轨道 id。
    pub track_id: String,
    /// 片段 id。
    pub clip_id: String,
}

/// 某一帧的一个渲染层。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameLayer {
    /// 身份。
    pub id: LayerId,
    /// 素材（内容寻址）。解码器按它打开。
    pub asset_id: String,
    /// **派生**落点（真相来自 `derive_track`，不是 `Clip::start` / 位置意图）。
    pub span: DerivedSpan,
    /// 素材内时间：`source_in + (at - span.start)`，精确有理数，**零漂移**。
    pub source_time: Rational,
    /// 该片段的素材内入点（预取/解码器 seek 的起点）。
    pub source_in: Rational,
}

/// 某一时刻的渲染计划。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FramePlan {
    /// 计划对应的时刻（微秒，有理数）。
    pub at: Rational,
    /// 层，按**层序**排列：轨道 `index` 升序 → 轨道内派生顺序（`start` 升序）。
    ///
    /// 刻意**不**声明"后面的盖住前面的"这类合成语义：那是渲染器的决定，
    /// 不是模型的语义（本模块只保证顺序**确定**且与到达顺序无关）。
    pub layers: Vec<FrameLayer>,
    /// 这一帧检查过多少个候选跨度 —— 复杂度判据就建立在它上面（见模块文档）。
    pub examined: usize,
    /// `source_time` 因算术溢出而退回入点的层数（现实中不可达；不为 0 说明数据坏得很厉害）。
    pub degraded: usize,
}

impl FramePlan {
    /// 这一帧有没有内容。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// 层数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.layers.len()
    }

    /// 某一层的身份序列（判据与 UI 都常用）。
    #[must_use]
    pub fn layer_ids(&self) -> Vec<LayerId> {
        self.layers.iter().map(|layer| layer.id.clone()).collect()
    }

    /// 与上一帧的差：渲染侧只需要动变化的部分。
    ///
    /// **"未变"指的是层集合**（打开的解码器不变），**不是像素**：播放头前进时
    /// `source_time` 当然会变，渲染器仍要从同一个解码器取下一帧。把这两件事混起来
    /// 会让人把"层集合稳定"读成"画面不用重画"—— G-37 那一类误读的教训。
    #[must_use]
    pub fn delta_from(&self, previous: &FramePlan) -> FrameDelta {
        let now: Vec<LayerId> = self.layer_ids();
        let before: Vec<LayerId> = previous.layer_ids();
        let added = now
            .iter()
            .filter(|id| !before.contains(id))
            .cloned()
            .collect::<Vec<LayerId>>();
        let removed = before
            .iter()
            .filter(|id| !now.contains(id))
            .cloned()
            .collect::<Vec<LayerId>>();
        let kept = now.len().saturating_sub(added.len());
        let layer_set_unchanged = self.layers.len() == previous.layers.len() && added.is_empty();
        FrameDelta {
            added,
            removed,
            kept,
            layer_set_unchanged,
            previous_at: previous.at,
            at: self.at,
        }
    }
}

/// 两帧之间的层集合变化。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameDelta {
    /// 新出现的层（渲染侧要**打开**解码器）。
    pub added: Vec<LayerId>,
    /// 消失的层（渲染侧要**释放**解码器）。
    pub removed: Vec<LayerId>,
    /// 两帧都在的层数。
    pub kept: usize,
    /// 层集合是否完全一致（**不是**"画面没变"）。
    pub layer_set_unchanged: bool,
    /// 上一帧的时刻。
    pub previous_at: Rational,
    /// 这一帧的时刻。
    pub at: Rational,
}

/// 预取项：`(at, at + horizon]` 之内**将要开始**的层（解码要提前，不能等到它出现）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefetchItem {
    /// 身份。
    pub id: LayerId,
    /// 素材。
    pub asset_id: String,
    /// 它将在何时开始。
    pub start: Rational,
    /// 时长（`None` = 算术溢出，按"无界"处理）。
    pub duration: Rational,
    /// 素材内入点：解码器从这里 seek。
    pub source_in: Rational,
    /// 还有多久开始（`start - at`）—— 预解码预算就按它排。
    pub lead: Rational,
}

/// 一份预取计划。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefetchPlan {
    /// 计划起点。
    pub at: Rational,
    /// 预取视野（`None` = 无界，表示"从 `at` 往后全部"）。
    pub horizon: Option<Rational>,
    /// 按 `(start, track_id, clip_id)` 升序：**最快开始的排在前面**。
    pub items: Vec<PrefetchItem>,
    /// 检查过多少候选跨度。
    pub examined: usize,
}

impl PrefetchPlan {
    /// 项数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// 被跳过的跨度：它**不会**出现在任何一帧里，但调用方必须能看见"为什么"。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedSpan {
    /// 轨道。
    pub track_id: String,
    /// 片段。
    pub clip_id: String,
    /// 派生出来的时长（非正）。
    pub duration: Rational,
    /// 跳过原因。
    pub reason: SkipReason,
}

/// 跳过原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SkipReason {
    /// 时长为 0 或负 —— 它不可能出现在任何一帧里。
    ///
    /// **这是"修复器没跑"的信号**：模型的规则是把 0 时长恢复成一帧
    ///（`zero_duration_to_one_frame`），因此正常路径上不该出现。
    ZeroDuration,
}

/// 播放索引：把一份时间线编译成"按时间查层"的结构。
///
/// 构建一次、每帧查询。**它不改时间线**，因此可以随时重建（重建一次是 `O(n log n)`，
/// 而每帧查询与 n 基本无关）。
#[derive(Clone, Debug)]
pub struct PlaybackIndex {
    tracks: Vec<TrackSpans>,
    skipped: Vec<SkippedSpan>,
    segments: usize,
}

#[derive(Clone, Debug)]
struct TrackSpans {
    track_id: String,
    /// 按 `start` 升序（`derive_track` 的后置条件，见 [`PlaybackIndex::build`]）。
    spans: Vec<SpanEntry>,
    /// `max_end[i]` = `spans[0..=i]` 里最大的结束点。
    ///
    /// 它是"往回走"能安全停下的依据：更早的跨度里最大的结束点都不超过 `at`，
    /// 那么更早的**全都不活跃**。没有它就只能假设"轨道内不重叠"—— 而那是**假设**，
    /// 一旦不成立（例如有人直接构造了重叠的时间线）就会静默漏层。
    /// `None` = 无界（出现过算术溢出的结束点 ⇒ 永远不能提前停）。
    max_end: Vec<Option<Rational>>,
}

#[derive(Clone, Debug)]
struct SpanEntry {
    clip_id: String,
    asset_id: String,
    source_in: Rational,
    span: DerivedSpan,
}

impl SpanEntry {
    /// 结束点（`None` = 溢出，按"无界"处理）。
    fn end(&self) -> Option<Rational> {
        self.span.start.checked_add(self.span.duration)
    }

    /// 半开区间 `[start, end)` 是否包含 `at`。
    fn is_active(&self, at: Rational) -> bool {
        if at < self.span.start {
            return false;
        }
        match self.end() {
            Some(end) => at < end,
            // 结束点溢出：只能认为它一直有效（宁可多渲染一层，也不静默漏掉一层）。
            None => true,
        }
    }

    fn id(&self, track_id: &str) -> LayerId {
        LayerId {
            track_id: track_id.to_string(),
            clip_id: self.clip_id.clone(),
        }
    }
}

/// 一帧的时长：`1e6 / rate`（`rate` 是**帧/秒**）。零漂移的起点。
///
/// # Errors
/// `None`：`rate` 非正、或除法溢出。
#[must_use]
pub fn frame_duration(rate: Rational) -> Option<Rational> {
    Rational::frame_duration(rate)
}

/// 第 `frame` 帧的**起始时刻**（微秒）。
///
/// 逐帧乘而不是累加：29.97fps 下第 30 帧是 `1001000` 微秒（= 1.001 秒），
/// 而"累加 30 次 100100/3"在浮点里会漂到 `1000999.99…` —— 投影时间码就是这么漂掉的。
///
/// # Errors
/// `None`：`frame < 0`、`rate` 非正、或乘法溢出。
#[must_use]
pub fn frame_time(frame: i64, rate: Rational) -> Option<Rational> {
    if frame < 0 {
        return None;
    }
    frame_duration(rate)?.checked_mul(Rational::micros(frame))
}

impl PlaybackIndex {
    /// 从时间线编译索引。
    ///
    /// 位置一律来自 [`Timeline::derive_track`]（K-06：对外位置只读派生结果）。
    /// **轨道内 `start` 必须非降** —— 这是 `derive_track` 的后置条件：
    /// 时间型轨道按 `(start, clip_id)` 排序，序列型轨道的位置是累计和（时长 > 0 ⇒ 严格递增）。
    #[must_use]
    pub fn build(timeline: &Timeline) -> Self {
        let mut tracks: Vec<TrackSpans> = Vec::new();
        let mut skipped: Vec<SkippedSpan> = Vec::new();
        let mut segments = 0usize;
        // 层序 = 轨道 index 升序（`tracks` 是 `BTreeMap<u32, Track>`，键就是 index）。
        for track in timeline.tracks.values() {
            let derived = timeline.derive_track(&track.track_id);
            let mut spans: Vec<SpanEntry> = Vec::with_capacity(derived.len());
            let mut max_end: Vec<Option<Rational>> = Vec::with_capacity(derived.len());
            let mut running: Option<Rational> = None;
            let mut unbounded = false;
            for (clip_id, span) in derived {
                let Some(clip) = timeline.clips.get(&clip_id) else {
                    // `derive_track` 的成员必然来自 `clips`，因此不可达；
                    // 真到了这里说明派生与片段表不一致，跳过而不是造一个假层。
                    continue;
                };
                if span.duration.is_non_positive() {
                    skipped.push(SkippedSpan {
                        track_id: track.track_id.clone(),
                        clip_id,
                        duration: span.duration,
                        reason: SkipReason::ZeroDuration,
                    });
                    continue;
                }
                match span.start.checked_add(span.duration) {
                    Some(end) => running = Some(running.map_or(end, |best| best.max(end))),
                    None => unbounded = true,
                }
                max_end.push(if unbounded { None } else { running });
                segments = segments.saturating_add(1);
                spans.push(SpanEntry {
                    clip_id,
                    asset_id: clip.asset_id.clone(),
                    source_in: clip.source_in,
                    span,
                });
            }
            if !spans.is_empty() {
                tracks.push(TrackSpans {
                    track_id: track.track_id.clone(),
                    spans,
                    max_end,
                });
            }
        }
        Self {
            tracks,
            skipped,
            segments,
        }
    }

    /// 层数（片段总数）。
    #[must_use]
    pub fn segment_count(&self) -> usize {
        self.segments
    }

    /// 有内容的轨道数。
    #[must_use]
    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    /// 被跳过的跨度（时长为 0 等）—— **必须被调用方看见**，不许静默。
    #[must_use]
    pub fn skipped(&self) -> &[SkippedSpan] {
        &self.skipped
    }

    /// 时间线内容的结束点（所有轨道里最大的结束点；`None` = 空，或存在无界跨度）。
    #[must_use]
    pub fn end(&self) -> Option<Rational> {
        let mut end: Option<Rational> = None;
        for track in &self.tracks {
            let last = track.max_end.last().copied().flatten()?;
            end = Some(end.map_or(last, |current| current.max(last)));
        }
        end
    }

    /// 某一时刻的渲染计划。
    ///
    /// 复杂度：每条轨道 `O(log n + 该时刻命中的层数)`（见 [`FramePlan::examined`]）。
    #[must_use]
    pub fn plan(&self, at: Rational) -> FramePlan {
        let mut layers: Vec<FrameLayer> = Vec::new();
        let mut examined = 0usize;
        let mut degraded = 0usize;
        for track in &self.tracks {
            self.collect_active(track, at, &mut layers, &mut examined, &mut degraded);
        }
        FramePlan {
            at,
            layers,
            examined,
            degraded,
        }
    }

    /// 第 `frame` 帧的计划（帧时刻由 [`frame_time`] 精确算出）。
    ///
    /// # Errors
    /// `None`：`frame < 0` 或 `rate` 非法（见 [`frame_time`]）。
    #[must_use]
    pub fn plan_at_frame(&self, frame: i64, rate: Rational) -> Option<FramePlan> {
        Some(self.plan(frame_time(frame, rate)?))
    }

    /// 预取计划：`(at, at + horizon]` 之内将要开始的层，按"最快开始"排序。
    ///
    /// 这是"本地解码优先"里**提前量**那一半：解码要在这个层出现**之前**完成，
    /// 因此这里给的是"接下来要打开哪些解码器"，而不是"现在在放什么"。
    ///
    /// `horizon` 为负按 0 处理（只返回空计划）；`at + horizon` 溢出按无界处理。
    #[must_use]
    pub fn prefetch(&self, at: Rational, horizon: Rational) -> PrefetchPlan {
        if horizon.is_non_positive() {
            return PrefetchPlan {
                at,
                horizon: Some(horizon),
                items: Vec::new(),
                examined: 0,
            };
        }
        let until = at.checked_add(horizon);
        let mut items: Vec<PrefetchItem> = Vec::new();
        let mut examined = 0usize;
        for track in &self.tracks {
            // 范围 `(at, until]`：`from` = 第一个 `start > at`，`to` = 第一个 `start > until`。
            let from = upper_bound(&track.spans, at, &mut examined);
            let to = match until {
                Some(limit) => upper_bound(&track.spans, limit, &mut examined),
                None => track.spans.len(),
            };
            for index in from..to {
                let Some(entry) = track.spans.get(index) else {
                    continue;
                };
                let Some(lead) = entry.span.start.checked_sub(at) else {
                    continue;
                };
                items.push(PrefetchItem {
                    id: entry.id(&track.track_id),
                    asset_id: entry.asset_id.clone(),
                    start: entry.span.start,
                    duration: entry.span.duration,
                    source_in: entry.source_in,
                    lead,
                });
            }
        }
        // 最快开始的在前（同刻按轨道与片段 id 决胜 ⇒ 顺序确定）。
        items.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
        PrefetchPlan {
            at,
            horizon: Some(horizon),
            items,
            examined,
        }
    }

    /// 收集某条轨道上活跃的层（按派生顺序 = `start` 升序）。
    fn collect_active(
        &self,
        track: &TrackSpans,
        at: Rational,
        out: &mut Vec<FrameLayer>,
        examined: &mut usize,
        degraded: &mut usize,
    ) {
        let count = track.spans.len();
        // ① 手写二分找"第一个 `start > at`"的位置：`examined` 必须**如实**反映工作量，
        //    复杂度判据建立在它上面（用标准库的 `partition_point` 就数不出比较次数了）。
        let mut lo = 0usize;
        let mut hi = count;
        while lo < hi {
            *examined = examined.saturating_add(1);
            let mid = lo + (hi - lo) / 2;
            match track.spans.get(mid) {
                Some(entry) if entry.span.start <= at => lo = mid + 1,
                Some(_) => hi = mid,
                None => break,
            }
        }
        let upper = lo; // spans[0..upper] 的 start 都 <= at
                        // ② 从 `upper` 往回走，用前缀最大结束点决定什么时候可以停。
        let mut first = upper;
        while first > 0 {
            *examined = examined.saturating_add(1);
            first -= 1;
            match track.max_end.get(first) {
                // 更早的（含自己）最大结束点都不超过 `at` ⇒ 再往前的都不活跃。
                Some(Some(bound)) if *bound <= at => {
                    first += 1;
                    break;
                }
                Some(None) => break, // 无界：只能从头扫（现实不可达）
                _ => {}
            }
        }
        // ③ 正序产出活跃层（层序必须是升序：往回走会把顺序弄反）。
        for entry in track.spans.get(first..upper).unwrap_or(&[]) {
            *examined = examined.saturating_add(1);
            if !entry.is_active(at) {
                continue;
            }
            let source_time = at
                .checked_sub(entry.span.start)
                .and_then(|offset| entry.source_in.checked_add(offset));
            let (source_time, fallback) = match source_time {
                Some(value) => (value, 0usize),
                None => (entry.source_in, 1usize),
            };
            *degraded = degraded.saturating_add(fallback);
            out.push(FrameLayer {
                id: entry.id(&track.track_id),
                asset_id: entry.asset_id.clone(),
                span: entry.span,
                source_time,
                source_in: entry.source_in,
            });
        }
    }
}

/// 手写 upper bound：返回**第一个 `start > at`** 的位置（`examined` 如实计数）。
///
/// 手写而不用 `partition_point`：复杂度判据要读到"比较了多少次"，标准库不给你这个数。
fn upper_bound(spans: &[SpanEntry], at: Rational, examined: &mut usize) -> usize {
    let mut lo = 0usize;
    let mut hi = spans.len();
    while lo < hi {
        *examined = examined.saturating_add(1);
        let mid = lo + (hi - lo) / 2;
        match spans.get(mid) {
            Some(entry) if entry.span.start <= at => lo = mid + 1,
            Some(_) => hi = mid,
            None => break,
        }
    }
    lo
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply::SKELETON_ROOM;
    use crate::operations::{envelope, InsertClipOp, Operation, SetTrackOp};
    use crate::time::{LogicalClock, OpId};
    use crate::timeline::{Project, TimelineStore};
    use crate::types::{Anchor, Clip, DeletePolicy, Track, TrackKind};

    fn us(micros: i64) -> Rational {
        Rational::micros(micros)
    }

    /// 判据用的时间线：直接构造（**绕过 op 路径**）。
    ///
    /// 绕过是刻意的：`apply` 的重叠推后会把同一轨道上的片段排开，于是"轨道内重叠"
    /// 这种输入**无法**从正常路径产生 —— 而索引仍然必须处理它（否则就是静默假设）。
    struct Builder {
        timeline: crate::timeline::Timeline,
        index: u32,
    }

    impl Builder {
        fn new() -> Self {
            Self {
                timeline: crate::timeline::Timeline::empty(Project::empty("p", "t")),
                index: 0,
            }
        }

        fn track(mut self, track_id: &str, kind: TrackKind) -> Self {
            let index = self.index;
            self.index = self.index.saturating_add(1);
            self.timeline.tracks.insert(
                index,
                Track {
                    track_id: track_id.to_string(),
                    kind,
                    index,
                    locked: false,
                    owner_hint: None,
                },
            );
            if kind == TrackKind::Sequence {
                self.timeline
                    .sequences
                    .insert(track_id.to_string(), Vec::new());
            }
            self
        }

        /// 放一个片段：`(轨道, 片段 id, 素材, 时间线起点, 时长, 素材入点)`。
        ///
        /// 序列型轨道上"时间线起点"只是**存储值**，真实位置由顺序累计决定。
        fn clip(
            mut self,
            track_id: &str,
            clip_id: &str,
            asset_id: &str,
            start: Rational,
            duration: Rational,
            source_in: Rational,
        ) -> Self {
            let clip = Clip {
                clip_id: clip_id.to_string(),
                track_id: track_id.to_string(),
                asset_id: asset_id.to_string(),
                source_in,
                source_out: source_in.checked_add(duration).unwrap_or(source_in),
                anchor: Anchor::tail(),
                order_clock: None,
                place_clock: None,
                start,
                cut_clock: None,
                properties: Vec::new(),
                tombstone: None,
            };
            self.timeline.clips.insert(clip_id.to_string(), clip);
            if let Some(order) = self.timeline.sequences.get_mut(track_id) {
                order.push(clip_id.to_string());
            }
            self
        }

        fn build(self) -> crate::timeline::Timeline {
            self.timeline
        }
    }

    fn ids(plan: &FramePlan) -> Vec<String> {
        plan.layers
            .iter()
            .map(|layer| layer.id.clip_id.clone())
            .collect()
    }

    fn times(plan: &FramePlan) -> Vec<Rational> {
        plan.layers.iter().map(|layer| layer.source_time).collect()
    }

    /// **半开区间**：`[start, start + duration)`。首帧在内，尾帧不在，相邻层不重叠。
    #[test]
    fn a_layer_covers_a_half_open_interval() {
        let timeline = Builder::new()
            .track("t1", TrackKind::Timed)
            .clip("t1", "a", "asset-a", us(0), us(1_000_000), us(0))
            .clip("t1", "b", "asset-b", us(1_000_000), us(1_000_000), us(0))
            .build();
        let index = PlaybackIndex::build(&timeline);

        assert_eq!(ids(&index.plan(us(0))), vec!["a"], "起点属于本层");
        assert_eq!(ids(&index.plan(us(999_999))), vec!["a"]);
        assert_eq!(
            ids(&index.plan(us(1_000_000))),
            vec!["b"],
            "下一层的起点同时是上一层的终点 ⇒ 这一刻**只有一个层**（否则会闪一下）"
        );
        assert_eq!(ids(&index.plan(us(1_999_999))), vec!["b"]);
        assert!(index.plan(us(2_000_000)).is_empty(), "终点之后没有层");
        assert_eq!(index.segment_count(), 2);
    }

    /// **源时间跟随派生落点**：意图说 0、修复把它推到 1 秒 ⇒ 播放必须按 1 秒算。
    ///
    /// 这条判据守的是 B-52 / K-06 的分层：读 `Clip::start`（= 派生）在时间型轨道上恰好一致，
    /// 因此这里刻意构造"意图与派生不同"的状态，钉住"读的是派生结果"。
    #[test]
    fn source_time_follows_the_derived_span_not_the_intent() {
        // 用真实 op 路径产生"被推后"的布局：b 的意图是 0，但 a 占着 [0,1s) ⇒ 被推后。
        let mut store = TimelineStore::new(Project::empty("p", "t"), "alice");
        let track = Track {
            track_id: "t1".to_string(),
            kind: TrackKind::Timed,
            index: 0,
            locked: false,
            owner_hint: None,
        };
        let _ = store.apply(&envelope(
            OpId::new(LogicalClock::new(1, "alice", 1)),
            SKELETON_ROOM,
            "0.1.0",
            Operation::SetTrack(SetTrackOp { track }),
        ));
        for (lamport, clip_id, start) in [(2u64, "a", us(0)), (3, "b", us(0))] {
            let clip = Clip {
                clip_id: clip_id.to_string(),
                track_id: "t1".to_string(),
                asset_id: format!("asset-{clip_id}"),
                source_in: us(0),
                source_out: us(1_000_000),
                anchor: Anchor::tail(),
                order_clock: None,
                place_clock: None,
                start,
                cut_clock: None,
                properties: Vec::new(),
                tombstone: None,
            };
            let _ = store.apply(&envelope(
                OpId::new(LogicalClock::new(lamport, "alice", lamport)),
                SKELETON_ROOM,
                "0.1.0",
                Operation::InsertClip(Box::new(InsertClipOp {
                    clip,
                    anchor: Anchor::tail(),
                    on_anchor_deleted: DeletePolicy::Recycle,
                })),
            ));
        }
        // 夹具自检：布局真的被推开了（否则这条判据什么都没验）。
        let derived = store.timeline.derive_track("t1");
        assert_eq!(
            derived
                .iter()
                .map(|(id, span)| (id.clone(), span.start))
                .collect::<Vec<(String, Rational)>>(),
            vec![("a".to_string(), us(0)), ("b".to_string(), us(1_000_000))],
            "b 的意图是 0，但 a 占着前 1 秒 ⇒ 派生落点必须是 1 秒"
        );
        let intent = store.timeline.placement_intents.get("b").copied();
        assert_eq!(
            intent,
            Some(us(0)),
            "意图仍然是 0（真相），派生落点是 1 秒（结果）"
        );

        let index = PlaybackIndex::build(&store.timeline);
        let plan = index.plan(us(1_200_000));
        assert_eq!(ids(&plan), vec!["b"]);
        // b 在时间线上的落点是 1 秒 ⇒ 播放头 1.2 秒处应当取素材的 0.2 秒。
        assert_eq!(times(&plan), vec![us(200_000)], "源时间必须按派生落点算");
    }

    /// **序列型轨道**：位置是顺序时长的累计和，`Clip::start` 在那里不是位置。
    ///
    /// 这条判据是"读派生结果"的最强形式：构造三个 `start` 全为 0 的片段
    ///（存储值），正确计划必须把它们放在 0 / 1 / 2 秒。
    #[test]
    fn a_sequence_track_renders_at_cumulative_positions_not_the_stored_start() {
        let timeline = Builder::new()
            .track("seq", TrackKind::Sequence)
            .clip("seq", "a", "asset-a", us(0), us(1_000_000), us(0))
            .clip("seq", "b", "asset-b", us(0), us(1_000_000), us(0))
            .clip("seq", "c", "asset-c", us(0), us(1_000_000), us(0))
            .build();
        let index = PlaybackIndex::build(&timeline);
        assert_eq!(ids(&index.plan(us(500_000))), vec!["a"]);
        assert_eq!(ids(&index.plan(us(1_500_000))), vec!["b"]);
        assert_eq!(ids(&index.plan(us(2_500_000))), vec!["c"]);
        assert_eq!(
            index.end(),
            Some(us(3_000_000)),
            "序列轨道的结束点是累计和，不是任何存储值"
        );
    }

    /// 层序：轨道 `index` 升序 → 轨道内 `start` 升序；多轨同刻的层都要出现。
    #[test]
    fn layers_are_ordered_by_track_then_by_start() {
        let timeline = Builder::new()
            .track("lower", TrackKind::Timed)
            .track("upper", TrackKind::Timed)
            .clip("upper", "u1", "asset-u", us(0), us(2_000_000), us(0))
            .clip("lower", "l1", "asset-l", us(0), us(2_000_000), us(0))
            .clip(
                "lower",
                "l2",
                "asset-l2",
                us(500_000),
                us(500_000),
                us(100_000),
            )
            .build();
        let index = PlaybackIndex::build(&timeline);
        let plan = index.plan(us(600_000));
        assert_eq!(
            ids(&plan),
            vec!["l1", "l2", "u1"],
            "轨道 index 升序（lower=0 先于 upper=1），轨道内按 start 升序"
        );
        assert_eq!(
            times(&plan),
            vec![us(600_000), us(200_000), us(600_000)],
            "l2 的素材入点是 0.1 秒 ⇒ 时间线 0.6 秒对应素材 0.2 秒"
        );
        // 轨道内**重叠**（直接构造出来的，op 路径不会产生）：两层都要在，且顺序确定。
        let overlapping = Builder::new()
            .track("t1", TrackKind::Timed)
            .clip("t1", "long", "asset-a", us(0), us(5_000_000), us(0))
            .clip(
                "t1",
                "short",
                "asset-b",
                us(1_000_000),
                us(1_000_000),
                us(0),
            )
            .build();
        let index = PlaybackIndex::build(&overlapping);
        assert_eq!(
            ids(&index.plan(us(1_500_000))),
            vec!["long", "short"],
            "重叠时不许静默丢层（往回走的停止条件不能假设轨道内不重叠）"
        );
        // **边界那一帧**：`short` 的结束点恰好是 2.0s，而 `long` 还在继续。
        // 半开区间 ⇒ 2.0s 处 `short` 必须已经消失（只留 `long`）。
        // 这一条是**证伪实验逼出来的**（B-61）：把 `at < end` 改成 `at <= end` 时，
        // 原来那三条判据**全绿** —— 因为它们都没在"某个跨度恰好结束在探针上、
        // 而更早的跨度还在继续"这个形状上取过值。
        assert_eq!(
            ids(&index.plan(us(2_000_000))),
            vec!["long"],
            "结束点那一帧必须已经退出（半开区间），且不许把更早的长跨度一起丢掉"
        );
        assert_eq!(ids(&index.plan(us(1_999_999))), vec!["long", "short"]);
        assert_eq!(ids(&index.plan(us(3_000_000))), vec!["long"]);
    }

    /// 删除的片段不出现；0 时长的跨度**被记下来**（可见）而不是静默消失。
    #[test]
    fn deleted_and_zero_duration_spans_are_visible_as_such() {
        let mut timeline = Builder::new()
            .track("t1", TrackKind::Timed)
            .clip("t1", "gone", "asset-a", us(0), us(1_000_000), us(0))
            .clip("t1", "zero", "asset-b", us(1_000_000), us(0), us(0))
            .clip(
                "t1",
                "alive",
                "asset-c",
                us(2_000_000),
                us(1_000_000),
                us(0),
            )
            .build();
        if let Some(clip) = timeline.clips.get_mut("gone") {
            clip.tombstone = Some(crate::types::Tombstone {
                deleted_by: "alice".to_string(),
                deleted_at: LogicalClock::new(9, "alice", 9),
                recycle_window_ms: 0,
                policy: DeletePolicy::Eager,
            });
        }
        let index = PlaybackIndex::build(&timeline);
        assert_eq!(ids(&index.plan(us(500_000))), Vec::<String>::new());
        assert_eq!(
            index.segment_count(),
            1,
            "墓碑（derive_track 已经过滤掉）与 0 时长都不进索引，只剩 alive"
        );
        assert_eq!(index.skipped().len(), 1);
        assert_eq!(
            index
                .skipped()
                .iter()
                .map(|skip| (skip.clip_id.clone(), skip.reason))
                .collect::<Vec<(String, SkipReason)>>(),
            vec![("zero".to_string(), SkipReason::ZeroDuration)],
            "0 时长必须**可见地**被跳过（静默跳过等于把『修复器没跑』藏起来）"
        );
        assert_eq!(ids(&index.plan(us(2_500_000))), vec!["alive"]);
    }

    /// 帧时刻是**逐帧精确**的：29.97fps 下第 30 帧是 1.001 秒（不是 1.000 秒）。
    #[test]
    fn frame_times_are_exact_and_do_not_accumulate_error() {
        let rate = Rational::frames_per_second(30_000, 1001).unwrap_or(Rational::ZERO);
        assert_eq!(
            frame_duration(rate),
            Some(Rational::new(100_100, 3).unwrap_or(Rational::ZERO))
        );
        assert_eq!(frame_time(0, rate), Some(us(0)));
        assert_eq!(frame_time(3, rate), Some(us(100_100)));
        assert_eq!(
            frame_time(30, rate),
            Some(us(1_001_000)),
            "30 帧 = 1001000 微秒 = 1.001 秒：逐帧乘，绝不累加"
        );
        // 累加 30 次一帧的时长与"第 30 帧"必须**逐位相同**（29.97 下正好整除）。
        let mut sum = Rational::ZERO;
        for _ in 0..30 {
            sum = sum
                .checked_add(Rational::new(100_100, 3).unwrap_or(Rational::ZERO))
                .unwrap_or(sum);
        }
        assert_eq!(Some(sum), frame_time(30, rate));
        assert_eq!(frame_time(-1, rate), None, "负帧号不是时刻");
        assert_eq!(frame_duration(Rational::ZERO), None, "帧率必须为正");

        // 24fps（除不尽）：累加 3 次与第 3 帧也必须相同 —— 有理数没有漂移的余地。
        let rate24 = Rational::frames_per_second(24, 1).unwrap_or(Rational::ZERO);
        let mut sum24 = Rational::ZERO;
        for _ in 0..3 {
            sum24 = sum24
                .checked_add(Rational::new(1_000_000, 24).unwrap_or(Rational::ZERO))
                .unwrap_or(sum24);
        }
        assert_eq!(Some(sum24), frame_time(3, rate24));
        assert_eq!(
            frame_time(3, rate24),
            Some(Rational::new(125_000, 1).unwrap_or(Rational::ZERO))
        );
    }

    /// `plan_at_frame` 与 `plan(frame_time)` 必须一致（否则播放头与画面会差一帧）。
    #[test]
    fn planning_by_frame_index_agrees_with_planning_by_time() {
        let timeline = Builder::new()
            .track("t1", TrackKind::Timed)
            .clip("t1", "a", "asset-a", us(0), us(1_001_000), us(0))
            .clip("t1", "b", "asset-b", us(1_001_000), us(1_001_000), us(0))
            .build();
        let index = PlaybackIndex::build(&timeline);
        let rate = Rational::frames_per_second(30_000, 1001).unwrap_or(Rational::ZERO);
        for frame in 0..60i64 {
            // `Option<FramePlan>` 直接比：两边同 `None`（帧率非法）或同 `Some(相同计划)`。
            let by_frame = index.plan_at_frame(frame, rate);
            let by_time = frame_time(frame, rate).map(|at| index.plan(at));
            assert_eq!(by_frame, by_time, "第 {frame} 帧两条路径必须一致");
        }
        assert!(index.plan_at_frame(-1, rate).is_none());
    }

    /// 增量：只有变化的层需要动（"层集合不变"与"画面不变"必须分开表述）。
    #[test]
    fn frame_delta_reports_only_what_changed() {
        let timeline = Builder::new()
            .track("t1", TrackKind::Timed)
            .clip("t1", "a", "asset-a", us(0), us(2_000_000), us(0))
            .clip("t1", "b", "asset-b", us(1_000_000), us(2_000_000), us(0))
            .build();
        let index = PlaybackIndex::build(&timeline);
        let first = index.plan(us(0));
        let second = index.plan(us(100_000));
        let delta = second.delta_from(&first);
        assert!(delta.added.is_empty() && delta.removed.is_empty());
        assert!(delta.layer_set_unchanged, "层集合没变（虽然源时间前进了）");
        assert_eq!(delta.kept, 1);
        assert_eq!(delta.previous_at, us(0));
        assert_eq!(delta.at, us(100_000));

        let third = index.plan(us(1_500_000));
        let delta = third.delta_from(&second);
        assert_eq!(
            delta.added,
            vec![LayerId {
                track_id: "t1".to_string(),
                clip_id: "b".to_string()
            }],
            "b 在这一帧进入 ⇒ 渲染侧要打开它的解码器"
        );
        assert!(delta.removed.is_empty());
        assert!(!delta.layer_set_unchanged);
        assert_eq!(delta.kept, 1);

        let fourth = index.plan(us(2_500_000));
        let delta = fourth.delta_from(&third);
        assert_eq!(
            delta.removed,
            vec![LayerId {
                track_id: "t1".to_string(),
                clip_id: "a".to_string()
            }],
            "a 在这一帧离开 ⇒ 渲染侧要释放它的解码器"
        );
        assert!(delta.added.is_empty());
    }

    /// 预取：`(at, at + horizon]` 之内要开始的层**一个都不能漏**（漏了就会卡一下）。
    #[test]
    fn prefetch_covers_every_layer_that_starts_within_the_horizon() {
        let timeline = Builder::new()
            .track("t1", TrackKind::Timed)
            .clip("t1", "a", "asset-a", us(0), us(1_000_000), us(0))
            .clip("t1", "b", "asset-b", us(1_000_000), us(1_000_000), us(0))
            .clip("t1", "c", "asset-c", us(2_000_000), us(1_000_000), us(0))
            .clip("t1", "d", "asset-d", us(9_000_000), us(1_000_000), us(0))
            .build();
        let index = PlaybackIndex::build(&timeline);

        let plan = index.prefetch(us(0), us(2_000_000));
        assert_eq!(
            plan.items
                .iter()
                .map(|item| (item.id.clip_id.clone(), item.lead))
                .collect::<Vec<(String, Rational)>>(),
            vec![
                ("b".to_string(), us(1_000_000)),
                ("c".to_string(), us(2_000_000))
            ],
            "起点在 (0, 2s] 之内的是 b 与 c（a 是**现在**，不是将来；d 太远）"
        );
        assert_eq!(plan.horizon, Some(us(2_000_000)));
        // 站在 a 结尾的前一微秒：b 的提前量应当只剩 1 微秒（预取要能看见"立刻就要"）。
        let tight = index.prefetch(us(999_999), us(1));
        assert_eq!(
            tight.items.first().map(|item| item.lead),
            Some(us(1)),
            "提前量必须精确（它是解码预算的唯一依据）"
        );
        assert!(index.prefetch(us(0), Rational::ZERO).items.is_empty());
        assert!(index.prefetch(us(0), us(-1)).items.is_empty());
    }

    /// **复杂度判据**：1000 个片段的轨道上，一帧检查的候选跨度必须是**对数级**。
    ///
    /// 这条判据代替墙钟：计数是确定的，墙钟不是。线性扫描会得到 ~1000 ⇒ 当场判红。
    #[test]
    fn a_frame_examines_a_logarithmic_number_of_spans_with_a_thousand_layers() {
        let mut builder = Builder::new().track("t1", TrackKind::Timed);
        for index in 0..1000i64 {
            let clip_id = format!("c{index}");
            builder = builder.clip(
                "t1",
                &clip_id,
                &format!("asset-{index}"),
                us(index * 1_000_000),
                us(1_000_000),
                us(0),
            );
        }
        let index = PlaybackIndex::build(&builder.build());
        assert_eq!(index.segment_count(), 1000);
        assert_eq!(index.end(), Some(us(1_000_000_000)));

        let mut worst = 0usize;
        for frame in 0..1000i64 {
            let plan = index.plan(us(frame * 1_000_000 + 500_000));
            assert_eq!(plan.len(), 1);
            worst = worst.max(plan.examined);
        }
        // log2(1000) ≈ 10：加常数与回走，给到 64 已经很宽松。
        assert!(
            worst <= 64,
            "一帧检查的候选跨度必须是 O(log n)（实测最坏 {worst}）—— 线性扫描会到 1000"
        );
        // 时间线之外（起点之前）也不该扫全表。
        assert!(index.plan(us(-1)).examined <= 64);
    }
}
