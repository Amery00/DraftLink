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

use crate::time::{LogicalClock, Rational};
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

/// 一条"别人的播放头"观测（WS3-05：共享播放）。
///
/// `at` 是**逻辑时钟**，用来拒绝迟到的旧观测：presence 是**搭车送达**的
///（`CHG-2026-002`：收方的下一次请求才带回别人的位置），因此到达顺序**不等于**产生顺序。
/// 没有这条，一次乱序到达就能让跟随者**往后跳**。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayheadObservation {
    /// 谁的位置。
    pub actor: String,
    /// 时间线播放头（微秒，有理数）。
    pub playhead: Rational,
    /// 产生这条位置的逻辑时钟（越大越新）。
    pub at: LogicalClock,
}

/// 采纳一条观测的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObserveOutcome {
    /// 采纳（它比已有的观测更新）。
    Accepted,
    /// **拒绝：迟到的旧观测**（到达顺序 ≠ 产生顺序）。
    RejectedStale,
    /// 不是当前跟随对象发的（别人的位置与我无关）。
    NotFollowing,
}

/// 跟随统计（判据与界面都读它）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowStats {
    /// 采纳的观测数。
    pub accepted: u64,
    /// 拒绝的迟到观测数。
    pub rejected_stale: u64,
    /// 决定"不纠正"的次数（下面三个子计数之和）。
    pub holds: u64,
    /// 其中：漂移在**理想带**（±容差）内。
    pub holds_in_tolerance: u64,
    /// 其中：漂移落在**在途模糊带**（容差..纠正阈值）——**故意不纠正**，
    /// 界面可以据此显示"略慢于对方"，而不是去抖一下。
    pub holds_ambiguous_band: u64,
    /// 其中：**信号陈旧**（太久没收到新观测 ⇒ 对方可能暂停/掉线，此刻纠正只会乱跳）。
    pub holds_stale_signal: u64,
    /// 决定"跳"的次数。
    pub seeks: u64,
}

/// 跟随策略给出的动作。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlayheadAction {
    /// **不纠正**：没有跟随对象、漂移在容差内、落在在途模糊带、或信号已陈旧。
    /// 具体是哪种看 [`FollowStats`]（四个计数分别是四档）。
    Hold {
        /// 有符号漂移（`目标的播放头 - 我的播放头`）。
        drift: Rational,
    },
    /// 跳到目标位置（漂移超出"在途延迟能解释"的上界）。
    Seek {
        /// 目标播放头。
        to: Rational,
        /// 有符号漂移。
        drift: Rational,
        /// 触发它的原因（取证与判据都要看得见）。
        reason: SeekReason,
    },
}

/// 为什么要跳。
///
/// 目前只有一种：漂移大到**在途延迟解释不了**（见 [`SharedPlayhead`] 的三档说明）。
/// 将来若加"调速追赶"（rate adaptation），它会成为第二种动作而不是第二种原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeekReason {
    /// 漂移超过纠正阈值（远大于任何合理的在途延迟）。
    Jump,
}

/// **共享播放的跟随策略**（WS3-05：播放头广播、**±2 帧容差**）。
///
/// # 为什么"漂了就跳"是错的（这一条是判据逼出来的，见 B-65）
///
/// presence 是 20fps 的**搭车**通道（`CHG-2026-002`）⇒ 我拿到的位置是对方**最多 50 ms 之前**
/// 的位置；而 ±2 帧的容差在 60fps 下只有 **33 ms**。也就是说**在途延迟本身就落在容差量级上**，
/// 于是：
///
/// - **"一超容差就跳"**：跳完我落在对方的**旧位置**上，下一个观测又显示我落后 ≈ 在途延迟
///   ⇒ 再跳 ⇒ **永久抖动**（用户看到"共享看片一直在顿"）；
/// - **"连续两次超容差才跳"**（第一版实现）：每来一条新观测就把计数清零，而在途延迟**不收缩**
///   ⇒ 在途带里的漂移**永远等不到确认** ⇒ 反向的毛病：**永远不纠正**。
///
/// 根因是**同一条观测里分不出"在途延迟"与"真漂移"** —— 两者都不收缩。因此策略改成
/// **只纠正"在途延迟解释不了"的那一档**：
///
/// | 漂移量级 | 处置 | 理由 |
/// |---|---|---|
/// | ≤ `tolerance_frames`（2 帧 = 33 ms） | [`PlayheadAction::Hold`]（理想带） | 容差内的差异**故意不纠正**，纠正只会更抖 |
/// | ≤ `jump_frames`（12 帧 = 200 ms） | [`PlayheadAction::Hold`]（在途模糊带） | 与在途延迟不可区分；**宁可稍慢，也不要永久抖动** |
/// | > `jump_frames` | [`PlayheadAction::Seek`]（[`SeekReason::Jump`]） | 这个量级只可能是对方暂停/跳转/我刚加入 |
///
/// 代价必须写明：**恒定且小于 200 ms 的真实落后不会被纠正**（两个观者相差不到 0.2 秒）。
/// 要把它压到 ±2 帧以内，需要**调速追赶**（播放速率微调）——那没做（登记 G-74 ③）。
///
/// # 信号陈旧
///
/// 若连续 `stale_after_decisions` 次决策都没有收到**新**观测，就不再纠正：
/// 对方可能暂停或掉线，此时"追一个不动的位置"只会让画面乱跳。这一档如实计入
/// [`FollowStats::holds_stale_signal`]。
///
/// # 时钟纪律
///
/// 本类型**不读墙钟**：判断只依赖传入的播放头、逻辑时钟与帧率 ⇒ 同一串观测必然得到同一串决策
///（判据可以精确断言次数，而不是"大概不抖"）。
#[derive(Clone, Debug)]
pub struct SharedPlayhead {
    leader: Option<String>,
    tolerance_frames: i64,
    jump_frames: i64,
    stale_after_decisions: u32,
    latest: Option<PlayheadObservation>,
    decisions_since_observation: u32,
    stats: FollowStats,
}

impl SharedPlayhead {
    /// 默认容差：**±2 帧**（WS3-05 的验收口径）。
    pub const DEFAULT_TOLERANCE_FRAMES: i64 = 2;

    /// 默认"纠正阈值"：12 帧（60fps 下 200 ms，**远大于** any 合理的在途延迟）。
    pub const DEFAULT_JUMP_FRAMES: i64 = 12;

    /// 默认"信号陈旧"判定：60 次决策没收到新观测（60fps 下约 1 秒 = 20 个 presence 周期）。
    pub const DEFAULT_STALE_AFTER_DECISIONS: u32 = 60;

    /// 用默认参数建策略（±2 帧容差 / 12 帧纠正阈值）。
    #[must_use]
    pub fn new() -> Self {
        Self::with_bands(
            Self::DEFAULT_TOLERANCE_FRAMES,
            Self::DEFAULT_JUMP_FRAMES,
            Self::DEFAULT_STALE_AFTER_DECISIONS,
        )
    }

    /// 自定义参数（判据用它把三档边界钉死）。
    ///
    /// `tolerance_frames` 夹到 `>= 0`；`jump_frames` 至少是容差（否则中间那一档为空）。
    #[must_use]
    pub fn with_bands(tolerance_frames: i64, jump_frames: i64, stale_after_decisions: u32) -> Self {
        let tolerance = tolerance_frames.max(0);
        Self {
            leader: None,
            tolerance_frames: tolerance,
            jump_frames: jump_frames.max(tolerance),
            stale_after_decisions: stale_after_decisions.max(1),
            latest: None,
            decisions_since_observation: 0,
            stats: FollowStats::default(),
        }
    }

    /// 跟随谁。**换人时清掉旧观测**（否则会拿着上一个人的位置去纠正自己）。
    ///
    /// 返回是否真的换了人（同一个人的重复调用返回 `false`，且**不清观测**）。
    pub fn follow(&mut self, actor: impl Into<String>) -> bool {
        let actor = actor.into();
        if self.leader.as_deref() == Some(actor.as_str()) {
            return false;
        }
        self.leader = Some(actor);
        self.latest = None;
        self.decisions_since_observation = 0;
        true
    }

    /// 不再跟随任何人。
    pub fn unfollow(&mut self) {
        self.leader = None;
        self.latest = None;
        self.decisions_since_observation = 0;
    }

    /// 当前跟随对象。
    #[must_use]
    pub fn leader(&self) -> Option<&str> {
        self.leader.as_deref()
    }

    /// 最新的那条观测。
    #[must_use]
    pub fn latest(&self) -> Option<&PlayheadObservation> {
        self.latest.as_ref()
    }

    /// 统计快照。
    #[must_use]
    pub fn stats(&self) -> FollowStats {
        self.stats
    }

    /// 容差（帧）。
    #[must_use]
    pub fn tolerance_frames(&self) -> i64 {
        self.tolerance_frames
    }

    /// 纠正阈值（帧）。
    #[must_use]
    pub fn jump_frames(&self) -> i64 {
        self.jump_frames
    }

    /// 收下一条观测：**只采纳跟随对象的、且比已有观测更新的那条**。
    pub fn observe(&mut self, observation: PlayheadObservation) -> ObserveOutcome {
        match self.leader.as_deref() {
            Some(leader) if leader == observation.actor => {}
            _ => return ObserveOutcome::NotFollowing,
        }
        if let Some(current) = self.latest.as_ref() {
            if observation.at <= current.at {
                self.stats.rejected_stale = self.stats.rejected_stale.saturating_add(1);
                return ObserveOutcome::RejectedStale;
            }
        }
        self.latest = Some(observation);
        self.decisions_since_observation = 0;
        self.stats.accepted = self.stats.accepted.saturating_add(1);
        ObserveOutcome::Accepted
    }

    /// 决定这一刻该不该纠正。调用方每一帧调一次（或每次观测到达后调一次）。
    #[must_use]
    pub fn decide(&mut self, local: Rational, rate: Rational) -> PlayheadAction {
        let Some(latest) = self.latest.as_ref() else {
            self.stats.holds = self.stats.holds.saturating_add(1);
            self.stats.holds_in_tolerance = self.stats.holds_in_tolerance.saturating_add(1);
            return PlayheadAction::Hold {
                drift: Rational::ZERO,
            };
        };
        let drift = latest.playhead.checked_sub(local).unwrap_or(Rational::ZERO);
        let target = latest.playhead;
        self.decisions_since_observation = self.decisions_since_observation.saturating_add(1);
        // ① 信号陈旧：对方可能暂停/掉线 —— 追一个不动的位置只会乱跳。
        if self.decisions_since_observation > self.stale_after_decisions {
            self.stats.holds = self.stats.holds.saturating_add(1);
            self.stats.holds_stale_signal = self.stats.holds_stale_signal.saturating_add(1);
            return PlayheadAction::Hold { drift };
        }
        let Some(frame) = frame_duration(rate) else {
            // 帧率非法就没法把漂移换算成帧 —— 保守处置：不纠正（另有专门判据）。
            self.stats.holds = self.stats.holds.saturating_add(1);
            self.stats.holds_stale_signal = self.stats.holds_stale_signal.saturating_add(1);
            return PlayheadAction::Hold { drift };
        };
        let magnitude = if drift < Rational::ZERO {
            Rational::ZERO.checked_sub(drift).unwrap_or(Rational::ZERO)
        } else {
            drift
        };
        // 完全用有理数比较，**不做除法**：`|drift| <= 容差帧数 × 一帧时长` 就是精确的边界判据，
        // 整除/取整会在这里引入一个"边界少一微秒"的静默错误。
        if let Some(tolerance) = scaled(frame, self.tolerance_frames) {
            if magnitude <= tolerance {
                self.stats.holds = self.stats.holds.saturating_add(1);
                self.stats.holds_in_tolerance = self.stats.holds_in_tolerance.saturating_add(1);
                return PlayheadAction::Hold { drift };
            }
        }
        match scaled(frame, self.jump_frames) {
            Some(jump) if magnitude > jump => {
                self.stats.seeks = self.stats.seeks.saturating_add(1);
                PlayheadAction::Seek {
                    to: target,
                    drift,
                    reason: SeekReason::Jump,
                }
            }
            _ => {
                // 在途模糊带：**故意不纠正**（跳了就会永久抖动）。
                self.stats.holds = self.stats.holds.saturating_add(1);
                self.stats.holds_ambiguous_band = self.stats.holds_ambiguous_band.saturating_add(1);
                PlayheadAction::Hold { drift }
            }
        }
    }
}

impl Default for SharedPlayhead {
    fn default() -> Self {
        Self::new()
    }
}

/// `frame * count`（`count <= 0` 时为零；溢出返回 `None`）。
fn scaled(frame: Rational, count: i64) -> Option<Rational> {
    if count <= 0 {
        return Some(Rational::ZERO);
    }
    frame.checked_mul(Rational::micros(count))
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

    // ---------- 共享播放的跟随策略（WS3-05） ----------

    fn clock(lamport: u64) -> LogicalClock {
        LogicalClock::new(lamport, "alice", lamport)
    }

    fn observation(actor: &str, playhead: Rational, lamport: u64) -> PlayheadObservation {
        PlayheadObservation {
            actor: actor.to_string(),
            playhead,
            at: clock(lamport),
        }
    }

    fn rate_60() -> Rational {
        Rational::frames_per_second(60, 1).unwrap_or(Rational::ZERO)
    }

    /// 60fps 下 `n` 帧的时长（**精确有理数**：一帧是 1e6/60 微秒，不是整数）。
    fn frames(n: i64) -> Rational {
        frame_duration(rate_60())
            .and_then(|frame| frame.checked_mul(Rational::micros(n)))
            .unwrap_or(Rational::ZERO)
    }

    /// 加若干微秒（边界判据要"恰好 +1 微秒"）。
    fn plus_us(value: Rational, delta: i64) -> Rational {
        value.checked_add(us(delta)).unwrap_or(value)
    }

    /// **三档是精确的**：容差内不纠正；在途模糊带**故意不纠正**；超出上界立刻跳。
    ///
    /// 这条判据的每一半都对应一个真实的失效形态（见 [`SharedPlayhead`] 的说明与 B-65）：
    /// 容差内纠正 ⇒ 抖；模糊带里纠正 ⇒ **永久**抖；上界外不纠正 ⇒ 两人越看越远。
    #[test]
    fn the_three_bands_are_exact_and_the_ambiguous_band_never_seeks() {
        let mut follow = SharedPlayhead::new();
        assert!(follow.follow("bob"));
        assert_eq!(follow.tolerance_frames(), 2);
        assert_eq!(follow.jump_frames(), 12);

        // 没有观测 ⇒ 不纠正（不是错误）。
        assert!(matches!(
            follow.decide(us(0), rate_60()),
            PlayheadAction::Hold { .. }
        ));

        // ① 恰好 2 帧：**在容差内**（闭区间），不纠正。
        assert_eq!(
            follow.observe(observation("bob", frames(2), 1)),
            ObserveOutcome::Accepted
        );
        assert!(matches!(
            follow.decide(us(0), rate_60()),
            PlayheadAction::Hold { .. }
        ));
        assert_eq!(follow.stats().holds_in_tolerance, 2);

        // ② 2 帧 + 1 微秒 ⇒ 落入在途模糊带：**仍然不纠正**，而且要能被看出来。
        let ambiguous = plus_us(frames(2), 1);
        assert_eq!(
            follow.observe(observation("bob", ambiguous, 2)),
            ObserveOutcome::Accepted
        );
        assert!(
            matches!(follow.decide(us(0), rate_60()), PlayheadAction::Hold { .. }),
            "在途模糊带绝不跳：那里分不出『在途延迟』与『真漂移』，跳了就会永久抖"
        );
        assert_eq!(follow.stats().holds_ambiguous_band, 1);
        assert_eq!(follow.stats().seeks, 0);

        // ③ 恰好 12 帧：仍是模糊带（闭区间上界）。
        assert_eq!(
            follow.observe(observation("bob", frames(12), 3)),
            ObserveOutcome::Accepted
        );
        assert!(matches!(
            follow.decide(us(0), rate_60()),
            PlayheadAction::Hold { .. }
        ));
        assert_eq!(follow.stats().holds_ambiguous_band, 2);

        // ④ 12 帧 + 1 微秒：超出上界 ⇒ **立刻跳**。
        let beyond = plus_us(frames(12), 1);
        assert_eq!(
            follow.observe(observation("bob", beyond, 4)),
            ObserveOutcome::Accepted
        );
        let action = follow.decide(us(0), rate_60());
        let PlayheadAction::Seek { to, reason, drift } = action else {
            unreachable!("超出上界必须立刻跳：{action:?}")
        };
        assert_eq!(to, beyond);
        assert_eq!(reason, SeekReason::Jump);
        assert_eq!(drift, beyond);
        assert_eq!(follow.stats().seeks, 1);

        // ⑤ 跳完之后（调用方把播放头挪到目标）⇒ 立刻回到"不纠正"。
        assert!(matches!(
            follow.decide(beyond, rate_60()),
            PlayheadAction::Hold { .. }
        ));
        // 计数是**会计等式**：holds = 三档之和。
        let stats = follow.stats();
        assert_eq!(
            stats.holds,
            stats.holds_in_tolerance + stats.holds_ambiguous_band + stats.holds_stale_signal,
            "holds 必须等于四档之和：{stats:?}"
        );
    }

    /// **信号陈旧**：太久没收到新观测就不再纠正（对方可能暂停/掉线）。
    ///
    /// 没有这一档，"对方暂停"会变成"我每隔一秒往前跳一次"（追一个不动的位置）——
    /// 那正是共享看片里最刺眼的一种抖动。
    #[test]
    fn a_stale_signal_stops_correcting_so_a_paused_leader_does_not_cause_repeated_seeks() {
        // 陈旧判定设为 3 次决策（判据要快）。
        let mut follow = SharedPlayhead::with_bands(2, 12, 3);
        assert!(follow.follow("bob"));
        // 对方的位置离我很远（比如他暂停在 30 秒处，我在 5 秒处）。
        assert_eq!(
            follow.observe(observation("bob", us(30_000_000), 1)),
            ObserveOutcome::Accepted
        );
        // 第 1..3 次决策：信号还不算陈旧（阈值 3）⇒ 仍会纠正。
        // 现实中第一次跳就位之后就没漂移了；这里刻意**假设跳不动**（解码没跟上），
        // 那正是这一档要防的场景。
        for round in 1..=3 {
            assert!(
                matches!(
                    follow.decide(us(5_000_000), rate_60()),
                    PlayheadAction::Seek { .. }
                ),
                "第 {round} 次决策：信号还不陈旧 ⇒ 仍然纠正"
            );
        }
        assert!(
            matches!(
                follow.decide(us(5_000_000), rate_60()),
                PlayheadAction::Hold { .. }
            ),
            "第 4 次决策：信号已陈旧 ⇒ 不再追（对方可能只是暂停了）"
        );
        assert!(matches!(
            follow.decide(us(5_000_000), rate_60()),
            PlayheadAction::Hold { .. }
        ));
        let stats = follow.stats();
        assert_eq!(stats.seeks, 3, "只在前三次（信号还算新鲜时）纠正");
        assert!(stats.holds_stale_signal >= 2, "{stats:?}");
        // 来了一条**新**观测 ⇒ 立刻恢复纠正能力。
        assert_eq!(
            follow.observe(observation("bob", us(31_000_000), 2)),
            ObserveOutcome::Accepted
        );
        assert!(matches!(
            follow.decide(us(5_000_000), rate_60()),
            PlayheadAction::Seek { .. }
        ));
    }

    /// **大幅漂移立刻跳**（对方暂停/跳转/我刚加入）—— 那是"在途延迟"解释不了的量级。
    #[test]
    fn a_large_jump_seeks_immediately() {
        let mut follow = SharedPlayhead::new();
        assert!(follow.follow("bob"));
        // 12 帧是"立刻跳"的阈值：正好 12 帧仍在在途带，12 帧 + 1 微秒立刻跳。
        let twelve = frames(12);
        assert_eq!(
            follow.observe(observation("bob", twelve, 1)),
            ObserveOutcome::Accepted
        );
        assert!(
            matches!(follow.decide(us(0), rate_60()), PlayheadAction::Hold { .. }),
            "12 帧仍在在途带（要确认）"
        );
        assert_eq!(
            follow.observe(observation("bob", plus_us(twelve, 1), 2)),
            ObserveOutcome::Accepted
        );
        let action = follow.decide(us(0), rate_60());
        let PlayheadAction::Seek { reason, .. } = action else {
            unreachable!("超阈值必须立刻跳：{action:?}")
        };
        assert_eq!(reason, SeekReason::Jump);
        // 负方向同理（对方往回跳）：符号不影响量级判断。
        let back = Rational::ZERO
            .checked_sub(plus_us(twelve, 1))
            .unwrap_or(Rational::ZERO);
        assert_eq!(
            follow.observe(observation("bob", back, 3)),
            ObserveOutcome::Accepted
        );
        let action = follow.decide(us(0), rate_60());
        let PlayheadAction::Seek { reason, drift, .. } = action else {
            unreachable!("往回跳也必须立刻跳：{action:?}")
        };
        assert_eq!(reason, SeekReason::Jump);
        assert!(drift < Rational::ZERO, "往回跳的漂移是负的：{drift:?}");
    }

    /// **迟到的旧观测必须被拒绝**：presence 是搭车送达的，到达顺序 ≠ 产生顺序。
    ///
    /// 没有这条，一次乱序到达就能让跟随者**往后跳**（用户看到"看片突然倒回去"）。
    #[test]
    fn a_stale_observation_is_rejected_and_never_moves_the_follower_backwards() {
        let mut follow = SharedPlayhead::new();
        assert!(follow.follow("bob"));
        assert_eq!(
            follow.observe(observation("bob", us(5_000_000), 7)),
            ObserveOutcome::Accepted
        );
        // 一条更旧（逻辑时钟更小）的观测：必须被拒。
        assert_eq!(
            follow.observe(observation("bob", us(1_000_000), 3)),
            ObserveOutcome::RejectedStale
        );
        assert_eq!(follow.latest().map(|o| o.playhead), Some(us(5_000_000)));
        // 同一个时钟重投：也算旧（`<=`），不许改变状态。
        assert_eq!(
            follow.observe(observation("bob", us(5_000_000), 7)),
            ObserveOutcome::RejectedStale
        );
        // 别人发的位置：与我无关（既不是接受也不是"旧"）。
        assert_eq!(
            follow.observe(observation("carol", us(9_000_000), 9)),
            ObserveOutcome::NotFollowing
        );
        assert_eq!(follow.stats().rejected_stale, 2);
        assert_eq!(follow.stats().accepted, 1);
        // 我落后 5 秒 ⇒ 大幅跳，且目标是**新的**那条，不是迟到的那条。
        let action = follow.decide(us(0), rate_60());
        let PlayheadAction::Seek { to, .. } = action else {
            unreachable!("落后 5 秒必须立刻跟：{action:?}")
        };
        assert_eq!(to, us(5_000_000));
    }

    /// 换跟随对象**清掉旧观测**（否则会拿上一个人的位置纠正自己）。
    #[test]
    fn switching_the_followed_actor_clears_the_previous_observation() {
        let mut follow = SharedPlayhead::new();
        assert!(follow.follow("bob"));
        assert_eq!(
            follow.observe(observation("bob", us(3_000_000), 4)),
            ObserveOutcome::Accepted
        );
        // 同一个人的重复调用：不算换人、也不清观测。
        assert!(!follow.follow("bob"));
        assert_eq!(follow.latest().map(|o| o.playhead), Some(us(3_000_000)));
        // 换人：观测清空 ⇒ 这一刻无从纠正。
        assert!(follow.follow("carol"));
        assert!(follow.latest().is_none());
        assert!(matches!(
            follow.decide(us(0), rate_60()),
            PlayheadAction::Hold { .. }
        ));
        // 取消跟随同样清空。
        assert_eq!(
            follow.observe(observation("carol", us(8_000_000), 5)),
            ObserveOutcome::Accepted
        );
        follow.unfollow();
        assert!(follow.leader().is_none());
        assert!(follow.latest().is_none());
        assert_eq!(
            follow.observe(observation("carol", us(9_000_000), 6)),
            ObserveOutcome::NotFollowing
        );
    }

    /// 确认/复位的旧判据已被三档语义取代 —— 这里只保留"回到容差内会清零一切"的口径。
    #[test]
    fn returning_inside_tolerance_clears_everything() {
        let mut follow = SharedPlayhead::with_bands(2, 12, 60);
        assert!(follow.follow("bob"));
        let over = plus_us(frames(2), 1);
        assert_eq!(
            follow.observe(observation("bob", over, 1)),
            ObserveOutcome::Accepted
        );
        assert!(matches!(
            follow.decide(us(0), rate_60()),
            PlayheadAction::Hold { .. }
        ));
        assert_eq!(follow.stats().holds_ambiguous_band, 1);
        // 回到容差内 ⇒ 计入理想带。
        assert_eq!(
            follow.observe(observation("bob", frames(1), 2)),
            ObserveOutcome::Accepted
        );
        assert!(matches!(
            follow.decide(us(0), rate_60()),
            PlayheadAction::Hold { .. }
        ));
        assert_eq!(follow.stats().holds_in_tolerance, 1);
        assert_eq!(follow.stats().seeks, 0);
        assert_eq!(follow.stats().rejected_stale, 0);
    }

    /// 帧率非法时**保守不纠正**（不 panic、不猜一个帧率）。
    #[test]
    fn an_invalid_frame_rate_never_causes_a_seek() {
        let mut follow = SharedPlayhead::new();
        assert!(follow.follow("bob"));
        assert_eq!(
            follow.observe(observation("bob", us(9_000_000), 1)),
            ObserveOutcome::Accepted
        );
        assert!(matches!(
            follow.decide(us(0), Rational::ZERO),
            PlayheadAction::Hold { .. }
        ));
        assert_eq!(follow.stats().seeks, 0);
    }
}
