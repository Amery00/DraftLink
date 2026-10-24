//! 编辑操作集（op 协议的内核侧表示）。
//!
//! 与 `proto/draftlink/op.proto` 一一对应。**阶段 0 说明**：proto 生成物尚未生成
//! （见 `docs/process/known-gaps.md`），所以这里是同名同语义的本地 Rust 类型；
//! proto 生成物落地后，本模块改为从 `draftlink-proto` 转换而来，语义不变。
//!
//! 纪律：**op 是唯一能修改模型的入口**（手册 §3）。UI 不得旁路内核直接改字段。

use serde::{Deserialize, Serialize};

use crate::time::{LogicalClock, OpId, Rational};
use crate::types::{Anchor, Clip, Comment, DeletePolicy, EffectIntent, PropertyValue, Track};

/// 移动片段（纵切骨架要打通的第一个闭环）。
///
/// 序列型轨道看 `to_anchor`，时间型轨道看 `to_start`；两者不可混用。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MoveClipOp {
    /// 目标片段。
    pub clip_id: String,
    /// 目标轨道。
    pub to_track_id: String,
    /// 序列型：新锚点。
    pub to_anchor: Anchor,
    /// 时间型：新起点。
    pub to_start: Rational,
    /// 音视频联动是否保持。
    pub keep_linkage: bool,
}

/// 插入片段。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InsertClipOp {
    /// 新片段。
    pub clip: Clip,
    /// 插入锚点。与 `clip.anchor` 同时存在时**以本字段为准**，避免两处真相。
    pub anchor: Anchor,
    /// 锚点被并发删除时的策略。
    pub on_anchor_deleted: DeletePolicy,
}

/// 裁剪（意图保持三件套之三：trim 边界夹取）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrimClipOp {
    /// 目标片段。
    pub clip_id: String,
    /// 新入点。
    pub new_source_in: Rational,
    /// 新出点。
    pub new_source_out: Rational,
    /// 波纹裁剪：后续片段是否顺移。
    pub ripple: bool,
}

/// 删除。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeleteClipOp {
    /// 目标片段。
    pub clip_id: String,
    /// 删除策略。
    pub policy: DeletePolicy,
    /// 回收窗口（毫秒）。`Recycle` 才有意义。
    pub recycle_window_ms: u64,
}

/// 属性变更。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetPropertyOp {
    /// `clip_id` 或 `project_id`。
    pub target_id: String,
    /// 属性键。
    pub key: String,
    /// 属性值。
    pub value: PropertyValue,
}

/// 轨道结构变更。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetTrackOp {
    /// 轨道。
    pub track: Track,
}

/// 效果意图：写入或更新一条（CHG-2026-006，协议 0.5.0）。
///
/// 按 `intent.intent_id` 幂等覆盖；并发写同一条时按 `last_write`（LWW）决胜 ——
/// 与属性覆盖**同一条规则**，不另立一套。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetEffectIntentOp {
    /// 意图本体。
    pub intent: EffectIntent,
}

/// 删除一条效果意图（CHG-2026-006，协议 0.5.0）。
///
/// **没有回收区**（与 [`DeleteClipOp`] 相反）：意图是**标注**，不是素材 ——
/// 删掉它就是"这里不需要效果了"，不存在"并发插入还要锚定到它"的问题。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoveEffectIntentOp {
    /// 目标意图 id。
    pub intent_id: String,
}

/// 批注：写入或更新一条（CHG-2026-008，协议 0.7.0）。
///
/// 按 `comment.comment_id` 幂等覆盖；并发写同一条时按 `last_write`（LWW）决胜 ——
/// 与属性覆盖、效果意图**同一条规则**，不另立一套。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetCommentOp {
    /// 批注本体。
    pub comment: Comment,
}

/// 删除一条批注（CHG-2026-008，协议 0.7.0）。
///
/// **没有回收区**（与 [`DeleteClipOp`] 相反）：批注不是素材，删除是"这句话不需要了"，
/// 不存在"并发插入还要锚定到它"的问题。语义与效果意图的删除**逐条相同**：
/// LWW 元素集合 + 墓碑（删一条还没写到的批注必须留下痕迹，否则结果取决于到达顺序）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoveCommentOp {
    /// 目标批注 id。
    pub comment_id: String,
}

/// 撤销 / 重做。**按人独立**（WS1-05）：逆操作栈只影响本人的操作。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UndoOp {
    /// 发起人。
    pub actor: String,
    /// 被撤销的、**属于发起人本人**的 op。为空表示"撤销本人最近一条"。
    pub undone_op_ids: Vec<OpId>,
    /// `true` = 重做。
    pub redo: bool,
}

/// 编辑操作。
///
/// # 为什么 `InsertClip` 与 `MoveClip` 的载荷要装箱
///
/// `InsertClipOp` 内嵌整个 `Clip`（含 `Anchor`、两个 `Rational`、属性表…），
/// 实测约 **424 字节**；而 `SetPropertyOp` 只有 80 字节。若都不装箱，`Operation`
/// 这个枚举就要按**最大变体**占空间 —— 而它每次广播都要克隆、每条 op 都要进
/// 审计日志与事件日志。为两个大载荷加一次间接寻址，换掉其余变体的浪费，是划算的。
///
/// （clippy 的 `large_enum_variant` 正是用来指出这种浪费的；这条注释是为了让
/// 后来的人知道"为什么这里有个 Box"，而不是把它当成随手加的多余间接层。）
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Operation {
    /// 移动。
    MoveClip(Box<MoveClipOp>),
    /// 插入。
    InsertClip(Box<InsertClipOp>),
    /// 裁剪。
    TrimClip(TrimClipOp),
    /// 删除。
    DeleteClip(DeleteClipOp),
    /// 属性。
    SetProperty(SetPropertyOp),
    /// 轨道。
    SetTrack(SetTrackOp),
    /// 效果意图：写入 / 更新（CHG-2026-006）。
    SetEffectIntent(Box<SetEffectIntentOp>),
    /// 效果意图：删除（CHG-2026-006）。
    RemoveEffectIntent(RemoveEffectIntentOp),
    /// 批注：写入 / 更新（CHG-2026-008）。
    SetComment(Box<SetCommentOp>),
    /// 批注：删除（CHG-2026-008）。
    RemoveComment(RemoveCommentOp),
    /// 撤销 / 重做。
    Undo(UndoOp),
}

/// 带信封的操作。信封字段的存在是刻意的：
/// 幂等去重（`id`）、房间隔离（`room_id`）、因果提示（`deps`）、
/// 投影可复现（`model_version`）都是**同步层必需**的信息，不能塞进操作本体。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Op {
    /// 唯一标识。
    pub id: OpId,
    /// 房间。
    pub room_id: String,
    /// 语义上依赖的前序 op（因果提示，**不强制到达顺序**）。
    pub deps: Vec<OpId>,
    /// 模型版本（冻结点与投影需要，WS4-01）。
    pub model_version: String,
    /// 操作本体。
    pub kind: Operation,
}

impl Op {
    /// 幂等去重键：`(actor, seq)`。
    #[must_use]
    pub fn key(&self) -> crate::time::OpKey {
        crate::time::OpKey::from(&self.id)
    }

    /// 操作者。
    #[must_use]
    pub fn actor(&self) -> &str {
        &self.id.clock.actor
    }

    /// 操作类型名（稳定的字符串，用于审计日志、修复项文案与测试断言）。
    ///
    /// 给一个稳定名字而不是靠 `{:?}`：`Debug` 输出会随重构变化，
    /// 而审计与用户可见文案不应该因为"换了个枚举形状"就变了。
    #[must_use]
    pub fn kind_name(&self) -> &'static str {
        match &self.kind {
            Operation::MoveClip(_) => "move_clip",
            Operation::InsertClip(_) => "insert_clip",
            Operation::TrimClip(_) => "trim_clip",
            Operation::DeleteClip(_) => "delete_clip",
            Operation::SetProperty(_) => "set_property",
            Operation::SetTrack(_) => "set_track",
            Operation::SetEffectIntent(_) => "set_effect_intent",
            Operation::RemoveEffectIntent(_) => "remove_effect_intent",
            Operation::SetComment(_) => "set_comment",
            Operation::RemoveComment(_) => "remove_comment",
            Operation::Undo(_) => "undo",
        }
    }
}

/// 意图状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IntentState {
    /// 本地已生效，尚未被服务端确认。
    Pending,
    /// 已确认。
    Acked,
    /// 被修复器拒绝（必须可见化提示）。
    Rejected,
}

/// 本地意图：UI 显示的是「已确认状态 + 未确认意图」的合成结果（幽灵态的基础）。
///
/// `created_at_unix_ms` 只用于本地超时提示与排序展示，
/// **绝不参与顺序判定**（顺序只能由逻辑时钟决定，WS2-01）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Intent {
    /// 操作。
    pub op: Op,
    /// 产生时间。
    pub created_at_unix_ms: u64,
    /// 状态。
    pub state: IntentState,
}

/// 时间换算工具：把 op 里的时间量安全地做加法（溢出返回 `None` 而不是 panic）。
///
/// 放在 op 模块是因为 op 载荷是唯一"外部时间量"进入系统的地方，
/// 在这里做一次边界检查，比在几十个调用点各查一次可靠。
#[must_use]
pub fn add_time(a: Rational, b: Rational) -> Option<Rational> {
    a.checked_add(b)
}

/// 供同步层使用：判断一条 op 是否来自指定 actor。
#[must_use]
pub fn is_from(op: &Op, actor: &str) -> bool {
    op.actor() == actor
}

/// 构造一个最小 op（测试与 SimClient 共用，避免各处重复拼信封）。
#[must_use]
pub fn envelope(
    id: OpId,
    room_id: impl Into<String>,
    model_version: impl Into<String>,
    kind: Operation,
) -> Op {
    Op {
        id,
        room_id: room_id.into(),
        deps: Vec::new(),
        model_version: model_version.into(),
        kind,
    }
}

/// 逻辑时钟辅助：取 op 的时钟。
#[must_use]
pub fn clock_of(op: &Op) -> &LogicalClock {
    &op.id.clock
}
