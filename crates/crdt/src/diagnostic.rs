//! 诊断流：**所有**非平凡的裁决都必须可见。
//!
//! 设计原则来自 §1.2「修复可见化」：内核不得静默改动用户意图。凡是
//! 「某个 op 没有按字面生效」「两笔并发写发生了确定性冲突」「破了环」
//! 这类裁决，都必须留下一条 [`Diagnostic`]，供 UI 呈现与审计取证。
//!
//! 注意：诊断是**状态的函数**，不是副作用日志 —— 相同状态在任何端点产生相同诊断，
//! 所以诊断本身也是可收敛、可回放的。

use serde::{Deserialize, Serialize};

use crate::clock::OpId;

// ---------------------------------------------------------------------------
// 规则名（稳定字符串：会出现在审计流与 UI 提示里，改动等于契约变更）
// ---------------------------------------------------------------------------

/// 组内定序遇到环，按最小 `OpId` 破环。
pub const RULE_CYCLE_BREAK_BY_OP_ID: &str = "cycle_break_by_op_id";
/// 片段把自己当锚点（自环），该边被忽略。
pub const RULE_SELF_ANCHOR_IGNORED: &str = "self_anchor_ignored";
/// 锚点回溯链超过安全上限，退化为轨道边界。
pub const RULE_ANCHOR_CHAIN_TOO_DEEP: &str = "anchor_chain_too_deep";
/// 撤销的目标不属于发起者本人（WS1-05：撤销按人独立，绝不跨人回滚）。
pub const RULE_UNDO_FOREIGN_TARGET_IGNORED: &str = "undo_foreign_target_ignored";
/// 撤销 op 的 `actor` 与 op 自身时钟的 actor 不一致，整条 op 被忽略。
pub const RULE_UNDO_ACTOR_MISMATCH: &str = "undo_actor_mismatch";
/// 撤销的目标是结构性 op（插入/删除）。
pub const RULE_UNDO_STRUCTURAL_TARGET_DEFERRED: &str = "undo_structural_target_deferred";
/// 撤销的目标 op 尚未到达本副本。
pub const RULE_UNDO_TARGET_UNKNOWN: &str = "undo_target_unknown";
/// 同一 `OpKey` 带着不同值第二次到达，按确定性规则保留较大者。
pub const RULE_CONFLICTING_DUPLICATE_KEPT_MAX: &str = "conflicting_duplicate_kept_max";
/// 同一个 `clip_id` 被插入两次，两条插入被合并。
pub const RULE_DUPLICATE_CLIP_INSERT_MERGED: &str = "duplicate_clip_insert_merged";
/// 针对已删除片段的属性写入：值被保留，但视图里被删除优先压制。
pub const RULE_PROPERTY_ON_DELETED_CLIP: &str = "property_on_deleted_clip";
/// 删除策略在并发删除合并时被放宽为 `Recycle`（偏序 max）。
pub const RULE_DELETE_POLICY_WIDENED: &str = "delete_policy_widened";
/// `TrimClipOp.ripple` 的波纹后移不在 crdt 实现（属派生/修复，由 crates/model 负责）。
pub const RULE_TRIM_RIPPLE_DEFERRED_TO_MODEL: &str = "trim_ripple_deferred_to_model";
/// 输入 op 携带派生缓存（`Clip.derived`），被忽略（proto 明示其不参与收敛）。
pub const RULE_DERIVED_CACHE_IGNORED: &str = "derived_cache_ignored";
/// `MoveClipOp` 的 `to_anchor` 与 `to_start` **都**缺失，移动没有目标（必须可见）。
pub const RULE_MOVE_MISSING_TARGET: &str = "move_missing_target";
/// 空 `to_track_id` 的移动：轨道归属未变更。
pub const RULE_MOVE_EMPTY_TRACK_IGNORED: &str = "move_empty_track_ignored";
/// 乱序到达：结构性 op（`MoveClipOp` / `TrimClipOp`）早于 `InsertClipOp`，
/// 已建占位记录等插入补齐。
pub const RULE_OP_BEFORE_INSERT_PLACEHOLDER: &str = "op_before_insert_placeholder";
/// `DeleteClipOp.policy` 未指定，已按片段默认策略规范化。
pub const RULE_UNSPECIFIED_DELETE_POLICY: &str = "unspecified_delete_policy";
/// 乱序到达：`DeleteClipOp` 早于对应的 `InsertClipOp`（墓碑独立存在，删除优先）。
pub const RULE_DELETE_BEFORE_INSERT: &str = "delete_before_insert";

/// 一条诊断。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// 规则名（[`RULE_CYCLE_BREAK_BY_OP_ID`] 等稳定字符串）。
    pub rule: String,
    /// 面向用户的中文说明。
    pub message: String,
    /// 触发该诊断的 op（状态级诊断可能没有具体 op）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<OpId>,
}

impl Diagnostic {
    /// 构造。
    #[must_use]
    pub fn new(rule: &str, message: impl Into<String>, op: Option<OpId>) -> Self {
        Self {
            rule: rule.to_owned(),
            message: message.into(),
            op,
        }
    }
}
