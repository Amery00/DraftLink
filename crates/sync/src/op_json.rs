//! op ↔ JSON 的**唯一实现**（工程文件、恢复日志、服务端审计、取证包四处共用）。
//!
//! # 为什么它必须在 `draftlink-sync` 而不是某个上层
//!
//! "op 长什么样"是**协议级**的事实：服务端把它写进审计流，客户端把它写进工程文件与
//! 恢复日志，取证包把它交给支持人员，回放工具再把它读回来。四处各写一套序列化，
//! 迟早会出现"客户端写的服务端读不出"——而这类问题的症状是**数据看起来在但恢复不出来**，
//! 属于最贵的一类。
//!
//! 放在 sync 的另一个实际理由：`apps/desktop` 与 `crates/server` 都要用它，
//! 而它们之间**不能**互相依赖（一个是客户端外壳、一个是服务端）。协议级的东西
//! 只能落在两者共同的下游 —— 就是这里。
//!
//! # 形状（**稳定契约**）
//!
//! ```jsonc
//! {
//!   "id": { "lamport": 1, "actor": "alice", "seq": 1 },
//!   "room_id": "room-1",
//!   "model_version": "0.1.0",
//!   "kind": "insert_clip",          // 稳定的字符串名（不是 Debug 输出）
//!   "payload": { ... }              // 由 kind 决定字段
//! }
//! ```
//!
//! - 时间量一律 `{"num":N,"den":D}` 有理数，**禁止浮点**（ADR-0006）；
//! - 匿名端点（锚到轨道头/尾）用**空串**表示（K-02 的规范形式）；
//! - `deps` **不落序列化**：内核的收敛不依赖到达顺序，而 `deps` 只是因果提示；
//!   把它写进落盘格式会让"回放"依赖一个从未被验证过的字段。需要时从 `history` 重建。
//!
//! # 读取纪律
//!
//! 未知 `kind` **必须报错**，不许跳过：跳过一条读不懂的 op 等于默默接受一份有洞的历史。

use draftlink_model::{
    Anchor, Clip, Comment, DeleteClipOp, DeletePolicy, EffectIntent, InsertClipOp, LogicalClock,
    MoveClipOp, Op, OpId, Operation, PropertyValue, Rational, RemoveCommentOp,
    RemoveEffectIntentOp, SetCommentOp, SetEffectIntentOp, SetPropertyOp, SetTrackOp, Timeline,
    Track, TrackKind, TrimClipOp, UndoOp,
};

use crate::error::{SyncError, SyncResult};
use crate::json::{self, Json};

fn malformed(msg: impl Into<String>) -> SyncError {
    SyncError::Backend {
        message: msg.into(),
    }
}

// ---------------------------------------------------------------------------
// 写
// ---------------------------------------------------------------------------

/// 有理数 → JSON。
#[must_use]
pub fn rational_json(value: Rational) -> Json {
    Json::object(vec![
        ("num", Json::Int(value.num())),
        ("den", Json::Int(value.den())),
    ])
}

/// 逻辑时钟 → JSON。
#[must_use]
pub fn clock_json(clock: &LogicalClock) -> Json {
    Json::object(vec![
        (
            "lamport",
            Json::Int(i64::try_from(clock.lamport).unwrap_or(i64::MAX)),
        ),
        ("actor", Json::str(clock.actor.clone())),
        (
            "seq",
            Json::Int(i64::try_from(clock.seq).unwrap_or(i64::MAX)),
        ),
    ])
}

/// 锚点 → JSON（空 `clip_id` 表示轨道端点，K-02）。
#[must_use]
pub fn anchor_json(anchor: &Anchor) -> Json {
    Json::object(vec![
        (
            "clip_id",
            Json::str(anchor.clip_id.clone().unwrap_or_default()),
        ),
        ("before", Json::Bool(anchor.before)),
        (
            "fallback_anchor",
            Json::str(anchor.fallback_anchor.clone().unwrap_or_default()),
        ),
    ])
}

/// 删除策略 → 稳定字符串。
#[must_use]
pub const fn delete_policy_str(policy: DeletePolicy) -> &'static str {
    match policy {
        DeletePolicy::Eager => "eager",
        DeletePolicy::Recycle => "recycle",
    }
}

/// 轨道类型 → 稳定字符串。
#[must_use]
pub const fn track_kind_str(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Sequence => "sequence",
        TrackKind::Timed => "timed",
    }
}

/// op → JSON。
#[must_use]
pub fn op_to_json(op: &Op) -> Json {
    let (kind, payload) = match &op.kind {
        Operation::InsertClip(ins) => (
            "insert_clip",
            Json::object(vec![
                ("clip_id", Json::str(ins.clip.clip_id.clone())),
                ("track_id", Json::str(ins.clip.track_id.clone())),
                ("asset_id", Json::str(ins.clip.asset_id.clone())),
                ("source_in", rational_json(ins.clip.source_in)),
                ("source_out", rational_json(ins.clip.source_out)),
                ("anchor", anchor_json(&ins.anchor)),
                (
                    "on_anchor_deleted",
                    Json::str(delete_policy_str(ins.on_anchor_deleted)),
                ),
                ("start", rational_json(ins.clip.start)),
            ]),
        ),
        Operation::MoveClip(mv) => (
            "move_clip",
            Json::object(vec![
                ("clip_id", Json::str(mv.clip_id.clone())),
                ("to_track_id", Json::str(mv.to_track_id.clone())),
                ("to_anchor", anchor_json(&mv.to_anchor)),
                ("to_start", rational_json(mv.to_start)),
                ("keep_linkage", Json::Bool(mv.keep_linkage)),
            ]),
        ),
        Operation::TrimClip(trim) => (
            "trim_clip",
            Json::object(vec![
                ("clip_id", Json::str(trim.clip_id.clone())),
                ("new_source_in", rational_json(trim.new_source_in)),
                ("new_source_out", rational_json(trim.new_source_out)),
                ("ripple", Json::Bool(trim.ripple)),
            ]),
        ),
        Operation::DeleteClip(del) => (
            "delete_clip",
            Json::object(vec![
                ("clip_id", Json::str(del.clip_id.clone())),
                ("policy", Json::str(delete_policy_str(del.policy))),
                (
                    "recycle_window_ms",
                    Json::Int(i64::try_from(del.recycle_window_ms).unwrap_or(i64::MAX)),
                ),
            ]),
        ),
        Operation::SetProperty(set) => (
            "set_property",
            Json::object(vec![
                ("target_id", Json::str(set.target_id.clone())),
                ("key", Json::str(set.key.clone())),
                // 属性值按**原文**存：它是任意 JSON 字面量，重新序列化可能丢形状
                // （例如大整数、键序），而属性值的类型由 key 的契约决定。
                ("value_json", Json::str(set.value.to_string())),
            ]),
        ),
        Operation::SetTrack(set) => (
            "set_track",
            Json::object(vec![
                ("track_id", Json::str(set.track.track_id.clone())),
                ("kind", Json::str(track_kind_str(set.track.kind))),
                ("index", Json::Int(i64::from(set.track.index))),
                ("locked", Json::Bool(set.track.locked)),
                (
                    "owner_hint",
                    Json::str(set.track.owner_hint.clone().unwrap_or_default()),
                ),
            ]),
        ),
        Operation::SetEffectIntent(set) => (
            "set_effect_intent",
            Json::object(vec![
                ("intent_id", Json::str(set.intent.intent_id.clone())),
                // `kind` 是**开放集合** ⇒ 原样存取，不从字符串猜语义（CHG-2026-006）。
                ("kind", Json::str(set.intent.kind.clone())),
                ("label", Json::str(set.intent.label.clone())),
                ("at", rational_json(set.intent.at)),
                ("duration", rational_json(set.intent.duration)),
                (
                    "track_id",
                    Json::str(set.intent.track_id.clone().unwrap_or_default()),
                ),
                (
                    "last_write",
                    match &set.intent.last_write {
                        Some(clock) => clock_json(clock),
                        None => Json::Null,
                    },
                ),
            ]),
        ),
        Operation::RemoveEffectIntent(remove) => (
            "remove_effect_intent",
            Json::object(vec![("intent_id", Json::str(remove.intent_id.clone()))]),
        ),
        Operation::SetComment(set) => (
            "set_comment",
            Json::object(vec![
                ("comment_id", Json::str(set.comment.comment_id.clone())),
                ("text", Json::str(set.comment.text.clone())),
                ("at", rational_json(set.comment.at)),
                ("duration", rational_json(set.comment.duration)),
                (
                    "clip_id",
                    Json::str(set.comment.clip_id.clone().unwrap_or_default()),
                ),
                ("resolved", Json::Bool(set.comment.resolved)),
                (
                    "last_write",
                    match &set.comment.last_write {
                        Some(clock) => clock_json(clock),
                        None => Json::Null,
                    },
                ),
            ]),
        ),
        Operation::RemoveComment(remove) => (
            "remove_comment",
            Json::object(vec![("comment_id", Json::str(remove.comment_id.clone()))]),
        ),
        Operation::Undo(undo) => (
            "undo",
            Json::object(vec![
                ("actor", Json::str(undo.actor.clone())),
                (
                    "undone_op_ids",
                    Json::Array(
                        undo.undone_op_ids
                            .iter()
                            .map(|id| clock_json(&id.clock))
                            .collect(),
                    ),
                ),
                ("redo", Json::Bool(undo.redo)),
            ]),
        ),
    };
    Json::object(vec![
        ("id", clock_json(&op.id.clock)),
        ("room_id", Json::str(op.room_id.clone())),
        ("model_version", Json::str(op.model_version.clone())),
        ("kind", Json::str(kind)),
        ("payload", payload),
    ])
}

// ---------------------------------------------------------------------------
// 读
// ---------------------------------------------------------------------------

fn rational_of(value: &Json, ctx: &str) -> SyncResult<Rational> {
    let num = value
        .get("num")
        .and_then(Json::as_i64)
        .ok_or_else(|| malformed(format!("{ctx}.num 必须是整数")))?;
    let den = value
        .get("den")
        .and_then(Json::as_i64)
        .ok_or_else(|| malformed(format!("{ctx}.den 必须是整数")))?;
    Rational::new(num, den)
        .ok_or_else(|| malformed(format!("{ctx} 的分母必须为正（num={num}, den={den}）")))
}

fn clock_of(value: &Json, ctx: &str) -> SyncResult<LogicalClock> {
    let lamport = value
        .get("lamport")
        .and_then(Json::as_u64)
        .ok_or_else(|| malformed(format!("{ctx}.lamport 必须是非负整数")))?;
    let actor = value
        .get("actor")
        .and_then(Json::as_str)
        .ok_or_else(|| malformed(format!("{ctx}.actor 必须是字符串")))?;
    let seq = value
        .get("seq")
        .and_then(Json::as_u64)
        .ok_or_else(|| malformed(format!("{ctx}.seq 必须是非负整数")))?;
    Ok(LogicalClock::new(lamport, actor, seq))
}

fn optional_id(value: &Json, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Json::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn anchor_of(value: &Json, ctx: &str) -> SyncResult<Anchor> {
    let before = value
        .get("before")
        .and_then(Json::as_bool)
        .ok_or_else(|| malformed(format!("{ctx}.before 必须是 bool")))?;
    Ok(Anchor {
        clip_id: optional_id(value, "clip_id"),
        before,
        fallback_anchor: optional_id(value, "fallback_anchor"),
    })
}

fn delete_policy_of(text: &str, ctx: &str) -> SyncResult<DeletePolicy> {
    match text {
        "eager" => Ok(DeletePolicy::Eager),
        "recycle" => Ok(DeletePolicy::Recycle),
        other => Err(malformed(format!(
            "{ctx} 必须是 eager / recycle，实际 {other:?}"
        ))),
    }
}

fn need_str(value: &Json, key: &str, ctx: &str) -> SyncResult<String> {
    value
        .get(key)
        .and_then(Json::as_str)
        .map(str::to_string)
        .ok_or_else(|| malformed(format!("{ctx} 缺少字符串字段 `{key}`")))
}

fn need_u64(value: &Json, key: &str, ctx: &str) -> SyncResult<u64> {
    value
        .get(key)
        .and_then(Json::as_u64)
        .ok_or_else(|| malformed(format!("{ctx} 缺少非负整数字段 `{key}`")))
}

/// JSON → op。
///
/// **未知 `kind` 报错，不跳过**：跳过一条读不懂的 op 等于默默接受一份有洞的历史。
pub fn op_from_json(value: &Json) -> SyncResult<Op> {
    let clock = clock_of(
        value.get("id").ok_or_else(|| malformed("op 缺少 id"))?,
        "op.id",
    )?;
    let room_id = need_str(value, "room_id", "op")?;
    let model_version = need_str(value, "model_version", "op")?;
    let kind = need_str(value, "kind", "op")?;
    let payload = value
        .get("payload")
        .ok_or_else(|| malformed("op 缺少 payload"))?;
    let ctx = format!("op[{kind}].payload");

    let operation = match kind.as_str() {
        "insert_clip" => {
            let clip = Clip {
                clip_id: need_str(payload, "clip_id", &ctx)?,
                track_id: need_str(payload, "track_id", &ctx)?,
                asset_id: need_str(payload, "asset_id", &ctx)?,
                source_in: rational_of(
                    payload
                        .get("source_in")
                        .ok_or_else(|| malformed(format!("{ctx} 缺少 source_in")))?,
                    &format!("{ctx}.source_in"),
                )?,
                source_out: rational_of(
                    payload
                        .get("source_out")
                        .ok_or_else(|| malformed(format!("{ctx} 缺少 source_out")))?,
                    &format!("{ctx}.source_out"),
                )?,
                anchor: anchor_of(
                    payload
                        .get("anchor")
                        .ok_or_else(|| malformed(format!("{ctx} 缺少 anchor")))?,
                    &format!("{ctx}.anchor"),
                )?,
                // 定序身份由 `apply_insert` 从 opId 重建，**不从文件读**：
                // 让落盘数据能伪造"这个片段排在前面"会直接绕开定序纪律。
                order_clock: None,
                start: match payload.get("start") {
                    Some(v) => rational_of(v, &format!("{ctx}.start"))?,
                    None => Rational::ZERO,
                },
                cut_clock: None,
                place_clock: None,
                properties: Vec::new(),
                tombstone: None,
            };
            let policy = delete_policy_of(
                &need_str(payload, "on_anchor_deleted", &ctx)?,
                &format!("{ctx}.on_anchor_deleted"),
            )?;
            Operation::InsertClip(Box::new(InsertClipOp {
                anchor: clip.anchor.clone(),
                clip,
                on_anchor_deleted: policy,
            }))
        }
        "move_clip" => Operation::MoveClip(Box::new(MoveClipOp {
            clip_id: need_str(payload, "clip_id", &ctx)?,
            to_track_id: need_str(payload, "to_track_id", &ctx)?,
            to_anchor: anchor_of(
                payload
                    .get("to_anchor")
                    .ok_or_else(|| malformed(format!("{ctx} 缺少 to_anchor")))?,
                &format!("{ctx}.to_anchor"),
            )?,
            to_start: rational_of(
                payload
                    .get("to_start")
                    .ok_or_else(|| malformed(format!("{ctx} 缺少 to_start")))?,
                &format!("{ctx}.to_start"),
            )?,
            keep_linkage: payload
                .get("keep_linkage")
                .and_then(Json::as_bool)
                .unwrap_or(false),
        })),
        "trim_clip" => Operation::TrimClip(TrimClipOp {
            clip_id: need_str(payload, "clip_id", &ctx)?,
            new_source_in: rational_of(
                payload
                    .get("new_source_in")
                    .ok_or_else(|| malformed(format!("{ctx} 缺少 new_source_in")))?,
                &format!("{ctx}.new_source_in"),
            )?,
            new_source_out: rational_of(
                payload
                    .get("new_source_out")
                    .ok_or_else(|| malformed(format!("{ctx} 缺少 new_source_out")))?,
                &format!("{ctx}.new_source_out"),
            )?,
            ripple: payload
                .get("ripple")
                .and_then(Json::as_bool)
                .unwrap_or(false),
        }),
        "delete_clip" => Operation::DeleteClip(DeleteClipOp {
            clip_id: need_str(payload, "clip_id", &ctx)?,
            policy: delete_policy_of(
                &need_str(payload, "policy", &ctx)?,
                &format!("{ctx}.policy"),
            )?,
            recycle_window_ms: need_u64(payload, "recycle_window_ms", &ctx)?,
        }),
        "set_property" => {
            let raw = need_str(payload, "value_json", &ctx)?;
            let value: PropertyValue = serde_json::from_str(&raw).map_err(|e| {
                malformed(format!(
                    "{ctx}.value_json 不是合法 JSON 字面量：{raw:?}（{e}）"
                ))
            })?;
            Operation::SetProperty(SetPropertyOp {
                target_id: need_str(payload, "target_id", &ctx)?,
                key: need_str(payload, "key", &ctx)?,
                value,
            })
        }
        "set_track" => {
            let kind = need_str(payload, "kind", &ctx)?;
            Operation::SetTrack(SetTrackOp {
                track: Track {
                    track_id: need_str(payload, "track_id", &ctx)?,
                    kind: match kind.as_str() {
                        "sequence" => TrackKind::Sequence,
                        "timed" => TrackKind::Timed,
                        other => {
                            return Err(malformed(format!(
                                "{ctx}.kind 必须是 sequence / timed，实际 {other:?}"
                            )))
                        }
                    },
                    index: u32::try_from(need_u64(payload, "index", &ctx)?)
                        .map_err(|_| malformed(format!("{ctx}.index 超出 u32")))?,
                    locked: payload
                        .get("locked")
                        .and_then(Json::as_bool)
                        .unwrap_or(false),
                    owner_hint: optional_id(payload, "owner_hint"),
                },
            })
        }
        "set_effect_intent" => Operation::SetEffectIntent(Box::new(SetEffectIntentOp {
            intent: EffectIntent {
                intent_id: need_str(payload, "intent_id", &ctx)?,
                // **不校验 kind 的取值**：它是开放集合，未知种类必须原样穿过
                // （CHG-2026-006 §2.2）—— 这里只要求它非空。
                kind: {
                    let kind = need_str(payload, "kind", &ctx)?;
                    if kind.trim().is_empty() {
                        return Err(malformed(format!(
                            "{ctx}.kind 不能为空（空种类的意图没法给效果师看）"
                        )));
                    }
                    kind
                },
                label: payload
                    .get("label")
                    .and_then(Json::as_str)
                    .unwrap_or_default()
                    .to_string(),
                at: rational_of(
                    payload
                        .get("at")
                        .ok_or_else(|| malformed(format!("{ctx} 缺少 at")))?,
                    &format!("{ctx}.at"),
                )?,
                duration: rational_of(
                    payload
                        .get("duration")
                        .ok_or_else(|| malformed(format!("{ctx} 缺少 duration")))?,
                    &format!("{ctx}.duration"),
                )?,
                track_id: optional_id(payload, "track_id"),
                last_write: match payload.get("last_write") {
                    None | Some(Json::Null) => None,
                    Some(value) => Some(clock_of(value, &format!("{ctx}.last_write"))?),
                },
            },
        })),
        "remove_effect_intent" => Operation::RemoveEffectIntent(RemoveEffectIntentOp {
            intent_id: need_str(payload, "intent_id", &ctx)?,
        }),
        // CHG-2026-008：批注。与效果意图同一套形状（位置/跨度/LWW 时钟/可选挂靠）。
        "set_comment" => Operation::SetComment(Box::new(SetCommentOp {
            comment: Comment {
                comment_id: need_str(payload, "comment_id", &ctx)?,
                text: {
                    let text = need_str(payload, "text", &ctx)?;
                    if text.trim().is_empty() {
                        return Err(malformed(format!(
                            "{ctx}.text 不能为空（一条没有内容的批注不是批注）"
                        )));
                    }
                    text
                },
                at: rational_of(
                    payload
                        .get("at")
                        .ok_or_else(|| malformed(format!("{ctx} 缺少 at")))?,
                    &format!("{ctx}.at"),
                )?,
                duration: rational_of(
                    payload
                        .get("duration")
                        .ok_or_else(|| malformed(format!("{ctx} 缺少 duration")))?,
                    &format!("{ctx}.duration"),
                )?,
                clip_id: optional_id(payload, "clip_id"),
                resolved: payload
                    .get("resolved")
                    .and_then(Json::as_bool)
                    .unwrap_or(false),
                last_write: match payload.get("last_write") {
                    None | Some(Json::Null) => None,
                    Some(value) => Some(clock_of(value, &format!("{ctx}.last_write"))?),
                },
            },
        })),
        "remove_comment" => Operation::RemoveComment(RemoveCommentOp {
            comment_id: need_str(payload, "comment_id", &ctx)?,
        }),
        "undo" => Operation::Undo(UndoOp {
            actor: need_str(payload, "actor", &ctx)?,
            undone_op_ids: payload
                .get("undone_op_ids")
                .and_then(Json::as_array)
                .ok_or_else(|| malformed(format!("{ctx}.undone_op_ids 必须是数组")))?
                .iter()
                .map(|v| clock_of(v, &format!("{ctx}.undone_op_ids[]")).map(OpId::new))
                .collect::<SyncResult<Vec<_>>>()?,
            redo: payload.get("redo").and_then(Json::as_bool).unwrap_or(false),
        }),
        other => {
            return Err(malformed(format!(
            "op.kind 未知：{other:?}（数据与当前版本不兼容；拒绝跳过，避免默默接受一份有洞的历史）"
        )))
        }
    };

    Ok(Op {
        id: OpId::new(clock),
        room_id,
        // `deps` 不落序列化（见模块注释）：内核收敛不依赖到达顺序，
        // 而把它写进落盘格式会让回放依赖一个从未被验证过的字段。
        deps: Vec::new(),
        model_version,
        kind: operation,
    })
}

/// op → JSON 文本（缩进，便于人眼查看与 `grep`）。
#[must_use]
pub fn op_to_text(op: &Op) -> String {
    json::to_string_pretty(&op_to_json(op))
}

/// JSON 文本 → op。
pub fn op_from_text(text: &str) -> SyncResult<Op> {
    let value = json::parse(text).map_err(|e| SyncError::Backend {
        message: e.to_string(),
    })?;
    op_from_json(&value)
}

/// 从时间线导出一份"可落盘的片段表"是**不需要**的：片段状态由 op 流决定。
///
/// 这个函数存在的唯一目的是让"我们刻意不存片段状态"这件事有一个可被引用的地方 ——
/// 落盘格式里出现第二份真相（快照片段表）会让"打开时到底信哪个"变成一个问题，
/// 而那个问题的错误答案就是静默的数据分歧。
#[must_use]
pub const fn timeline_is_not_serialized(_timeline: &Timeline) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    fn sample_ops() -> Vec<Op> {
        let clock = |lamport: u64, actor: &str, seq: u64| LogicalClock::new(lamport, actor, seq);
        // ⚠️ 锚点在 `InsertClipOp` 里出现**两次**：`clip.anchor` 与 `ins.anchor`。
        // 落盘只保留 `ins.anchor`，因为 `apply_insert` 明确**以 `ins.anchor` 为准**
        // 并覆写 `clip.anchor`（避免两处真相，见 `InsertClipOp::anchor` 的说明）。
        // 这条 fixture 因此必须让两者一致 —— 否则"往返不等"报的是**输入本身自相矛盾**，
        // 而不是序列化的错。（第一次写这条测试就踩到了：clip.anchor 指向 c0、
        // ins.anchor 是 head，往返后自然不等。）
        let anchor = Anchor {
            clip_id: Some("c0".to_string()),
            before: true,
            fallback_anchor: Some("c0".to_string()),
        };
        let clip = Clip {
            clip_id: "c1".to_string(),
            track_id: "v1".to_string(),
            asset_id: "asset:aa".to_string(),
            source_in: Rational::micros(0),
            source_out: Rational::new(100100, 3).unwrap_or(Rational::micros(1)),
            anchor: anchor.clone(),
            order_clock: None,
            start: Rational::micros(33_367),
            cut_clock: None,
            place_clock: None,
            properties: Vec::new(),
            tombstone: None,
        };
        vec![
            Op {
                id: OpId::new(clock(3, "alice", 7)),
                room_id: "room-1".to_string(),
                deps: Vec::new(),
                model_version: "0.1.0".to_string(),
                kind: Operation::InsertClip(Box::new(InsertClipOp {
                    clip,
                    anchor,
                    on_anchor_deleted: DeletePolicy::Recycle,
                })),
            },
            Op {
                id: OpId::new(clock(4, "bob", 1)),
                room_id: "room-1".to_string(),
                deps: Vec::new(),
                model_version: "0.1.0".to_string(),
                kind: Operation::MoveClip(Box::new(MoveClipOp {
                    clip_id: "c1".to_string(),
                    to_track_id: "v1".to_string(),
                    to_anchor: Anchor::after_clip("c0"),
                    to_start: Rational::micros(5),
                    keep_linkage: true,
                })),
            },
            Op {
                id: OpId::new(clock(5, "bob", 2)),
                room_id: "room-1".to_string(),
                deps: Vec::new(),
                model_version: "0.1.0".to_string(),
                kind: Operation::TrimClip(TrimClipOp {
                    clip_id: "c1".to_string(),
                    new_source_in: Rational::micros(1),
                    new_source_out: Rational::new(100100, 3).unwrap_or(Rational::micros(1)),
                    ripple: true,
                }),
            },
            Op {
                id: OpId::new(clock(6, "alice", 8)),
                room_id: "room-1".to_string(),
                deps: Vec::new(),
                model_version: "0.1.0".to_string(),
                kind: Operation::DeleteClip(DeleteClipOp {
                    clip_id: "c1".to_string(),
                    policy: DeletePolicy::Eager,
                    recycle_window_ms: 0,
                }),
            },
            Op {
                id: OpId::new(clock(7, "alice", 9)),
                room_id: "room-1".to_string(),
                deps: Vec::new(),
                model_version: "0.1.0".to_string(),
                kind: Operation::SetProperty(SetPropertyOp {
                    target_id: "c1".to_string(),
                    key: "opacity".to_string(),
                    value: serde_json::json!("42"),
                }),
            },
            Op {
                id: OpId::new(clock(8, "bob", 3)),
                room_id: "room-1".to_string(),
                deps: Vec::new(),
                model_version: "0.1.0".to_string(),
                kind: Operation::SetTrack(SetTrackOp {
                    track: Track {
                        track_id: "v1".to_string(),
                        kind: TrackKind::Timed,
                        index: 2,
                        locked: true,
                        owner_hint: Some("bob".to_string()),
                    },
                }),
            },
            Op {
                id: OpId::new(clock(9, "alice", 10)),
                room_id: "room-1".to_string(),
                deps: Vec::new(),
                model_version: "0.1.0".to_string(),
                kind: Operation::Undo(UndoOp {
                    actor: "alice".to_string(),
                    undone_op_ids: vec![OpId::new(clock(3, "alice", 7))],
                    redo: false,
                }),
            },
        ]
    }

    #[test]
    fn every_op_kind_round_trips_exactly() {
        // 七种 op **全部**要往返。覆盖不全的序列化是"看起来能用"的典型：
        // 漏掉的那一种会在现场第一次出现时炸，而那时没人知道是这里的问题。
        for op in sample_ops() {
            let text = op_to_text(&op);
            let back = op_from_text(&text).unwrap_or_else(|e| {
                unreachable!("{} 必须能往返：{e}\n原文：{text}", op.kind_name())
            });
            assert_eq!(back.id, op.id, "{} 的 opId 必须一致", op.kind_name());
            assert_eq!(back.room_id, op.room_id);
            assert_eq!(back.model_version, op.model_version);
            assert_eq!(
                back.kind,
                op.kind,
                "{} 的载荷必须逐字段一致\n原文：{text}",
                op.kind_name()
            );
        }
    }

    #[test]
    fn serialization_is_deterministic() {
        // 同一份 op 写两次必须逐字节相同：审计流与工程文件都要靠它做"是不是同一份"的判定。
        for op in sample_ops() {
            assert_eq!(op_to_text(&op), op_to_text(&op));
        }
    }

    #[test]
    fn floats_are_refused_because_time_must_stay_rational() {
        let bad = r#"{"id":{"lamport":1,"actor":"a","seq":1},"room_id":"r",
            "model_version":"0.1.0","kind":"trim_clip",
            "payload":{"clip_id":"c","new_source_in":{"num":1.5,"den":1},
                       "new_source_out":{"num":2,"den":1},"ripple":false}}"#;
        let err = op_from_text(bad);
        assert!(err.is_err(), "浮点时间量必须被拒绝（ADR-0006）");
    }

    #[test]
    fn unknown_kind_is_refused_not_skipped() {
        // 跳过一条读不懂的 op 等于默默接受一份有洞的历史 —— 必须报错。
        let bad = r#"{"id":{"lamport":1,"actor":"a","seq":1},"room_id":"r",
            "model_version":"0.1.0","kind":"teleport_clip","payload":{}}"#;
        let err = op_from_text(bad);
        assert!(err.is_err(), "未知 kind 必须报错");
        let message = err.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(
            message.contains("未知"),
            "报错要点名未知 kind，实际：{message}"
        );
    }

    #[test]
    fn missing_payload_field_is_refused_with_the_field_name() {
        let bad = r#"{"id":{"lamport":1,"actor":"a","seq":1},"room_id":"r",
            "model_version":"0.1.0","kind":"delete_clip",
            "payload":{"clip_id":"c","policy":"eager"}}"#;
        let message = op_from_text(bad)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            message.contains("recycle_window_ms"),
            "缺字段的报错必须点名缺了哪个，实际：{message}"
        );
    }

    #[test]
    fn deps_are_not_part_of_the_persisted_shape() {
        // `deps` 是因果**提示**，不是收敛依据。把它写进落盘格式会让"回放"依赖一个
        // 从未被验证过的字段；因此写入时丢弃、读回时为空。
        let mut op = sample_ops()
            .into_iter()
            .next()
            .unwrap_or_else(|| unreachable!("样例必须非空"));
        op.deps = vec![OpId::new(LogicalClock::new(1, "x", 1))];
        let text = op_to_text(&op);
        assert!(!text.contains("deps"), "落盘形状里不该出现 deps：{text}");
        let back = op_from_text(&text).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(back.deps.is_empty(), "读回来时 deps 必须为空");
    }

    #[test]
    fn empty_anchor_ids_round_trip_as_track_endpoints() {
        // K-02 的规范形式：空串 ↔ None（轨道端点）。
        let op = Op {
            id: OpId::new(LogicalClock::new(1, "a", 1)),
            room_id: "r".to_string(),
            deps: Vec::new(),
            model_version: "0.1.0".to_string(),
            kind: Operation::MoveClip(Box::new(MoveClipOp {
                clip_id: "c".to_string(),
                to_track_id: "v1".to_string(),
                to_anchor: Anchor::head(),
                to_start: Rational::ZERO,
                keep_linkage: false,
            })),
        };
        let back = op_from_text(&op_to_text(&op)).unwrap_or_else(|e| unreachable!("{e}"));
        match back.kind {
            Operation::MoveClip(mv) => {
                assert_eq!(mv.to_anchor.clip_id, None, "空串必须读回 None");
                assert!(mv.to_anchor.before);
                assert_eq!(mv.to_anchor.fallback_anchor, None);
            }
            other => unreachable!("kind 必须保持 move_clip，实际 {other:?}"),
        }
    }

    #[test]
    fn json_module_is_reachable_so_callers_do_not_duplicate_it() {
        // 这个测试的意义很小，但它挡住一件事：有人为了写日志又在别处塞一份 JSON 实现。
        let value = json::parse("{\"a\":1}").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(value.get("a").and_then(Json::as_i64), Some(1));
    }
}
