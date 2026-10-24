//! # draftlink-model · 时间线内核（三方共享的唯一一份工程模型）
//!
//! 手册 §1.1 的纪律：**任何一端需要"再写一遍工程模型"的设计，一律否决**。
//! 所以客户端、服务端、SimClient、投影器全部依赖这一个 crate。
//!
//! ## 本 crate 负责什么
//! - 时间与逻辑时钟（有理数时间量、lamport 全序）—— 见 [`time`]
//! - 数据模型与 op 协议的内核侧表示 —— 见 [`operations`]
//! - 时间线状态、派生引擎、约束修复、`apply` 唯一入口 —— 见 [`timeline`]
//! - 具体 op 的应用规则、锚点保持、重叠推后、撤销栈 —— 见 [`apply`]
//! - 播放计划（某一时刻渲染哪些层、每层对应素材哪一刻）—— 见 [`playback`]
//!
//! ## 本 crate 不负责什么
//! - 网络收发、去重、重连（那是 `draftlink-sync`）
//! - 投影到剪映草稿（那是 `draftlink-jianying`）
//! - **解码 / 代理选择 / 上屏**（那是 `crates/media` 与客户端外壳）：[`playback`] 只算
//!   "某素材的某一刻"，它不认识文件、缓存或 ffmpeg
//! - 任何 UI 呈现
//!
//! ## 三条硬性质（违反其一，协同结论全部失效）
//! 1. `apply` 幂等：同一 opId 重复投递只生效一次。
//! 2. 收敛与到达顺序无关：同一 op 集合，任意顺序 → 相同状态指纹。
//! 3. 修复必须可见：夹取/推后/回退都产出 [`RepairNotice`]，绝不静默。

pub mod apply;
pub mod operations;
pub mod playback;
pub mod time;
pub mod timeline;
pub mod types;

pub use apply::{
    apply_operation, apply_with_history, clock_total_order, orphan_clips, repair_overlaps,
    replay_fingerprint, resolve_track_anchors, skeleton_timeline, ActorStack, History,
    SKELETON_ROOM,
};
pub use operations::{
    add_time, clock_of, envelope, is_from, DeleteClipOp, InsertClipOp, Intent, IntentState,
    MoveClipOp, Op, Operation, RemoveCommentOp, RemoveEffectIntentOp, SetCommentOp,
    SetEffectIntentOp, SetPropertyOp, SetTrackOp, TrimClipOp, UndoOp,
};
pub use playback::{
    frame_duration, frame_time, FollowStats, FrameDelta, FrameLayer, FramePlan, LayerId,
    ObserveOutcome, PlaybackIndex, PlayheadAction, PlayheadObservation, PrefetchItem, PrefetchPlan,
    SeekReason, SharedPlayhead, SkipReason, SkippedSpan,
};
pub use time::{LogicalClock, OpId, OpKey, Rational};
pub use timeline::{
    ApplyOutcome, ModelError, OpStatus, Project, RepairNotice, Timeline, TimelineStore,
    REPAIRS_HISTORY_CAP,
};
pub use types::{
    logical_ticks_from_millis, Anchor, AnnotatedAnchor, Clip, Comment, DeletePolicy, DerivedSpan,
    EffectIntent, PropertyOverride, PropertyValue, ResolutionVia, Tombstone, Track, TrackKind,
};

/// 模型版本。与 `proto/draftlink/VERSION`、`versions.lock.toml` 的 `model_version` 同源，
/// CI 的生成物一致性校验会核这三者（手册 §4.2 第 3 条）。
pub const MODEL_VERSION: &str = env!("CARGO_PKG_VERSION");
