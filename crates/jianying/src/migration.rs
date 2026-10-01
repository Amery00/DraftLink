//! **二次结构改动的人工迁移清单**（WS4-05；B3/IT12）。
//!
//! 设计条目原文（手册 §5-5 / 设计文档 §5-5）：
//!
//! > 二次结构改动：允许，但明确提示"将从冻结点 v12 派生 v13，**已应用于 D3 的剪映效果
//! > 不会自动迁移**"，并给出**人工迁移清单**（受影响片段 + 需重做的效果意图）。
//! > **宁可让用户重做一次，也不假装能自动迁移。**
//!
//! 本模块因此只做一件事：**把"哪两个结构之间有区别、区别在哪"算清楚**，并给出可操作的中文提示。
//! 它**刻意不提供**任何"自动迁移/自动改写剪映草稿"的入口 —— 那个入口一旦存在，
//! 就会有人用它，而"效果在剪映里已经做过了"这件事**不是**我们这边的结构能表达的。
//!
//! # 比较口径（三条，都写进判据）
//!
//! 1. **位置只读派生结果**（ADR-0003）：快照里的 `derived_start_micros` / `derived_duration_micros`
//!    **一律**来自 [`Timeline::derive_track`]，不读 `Clip::start`（那是意图，不是结果）；
//! 2. **已删除的片段不算片段**（`tombstone`）—— 它不该出现在清单里让人去"迁移"；
//! 3. **顺序确定**：轨道按 `index` 升序、轨道内按派生顺序、片段 id 字典序 ⇒ 同一对输入
//!    永远给同一份清单（用户看到的东西不会因为一次刷新而变）。
//!
//! # 变化分类的"既要全、也要准"
//!
//! 每个变化都带**一组**类型（[`ClipChangeKind`]），而不是硬塞一个：
//! 一次裁剪常常同时改变时长与后续片段的位置。判据对分类做了两件事：
//! **可靠性**（报了某一类，对应的差异必须真的存在）与**完整性**（差异存在，必须报出来）——
//! 两条都由判据独立算一遍，而不是相信分类函数。
//!
//! # 诚实边界（写给下一个改这里的人）
//!
//! - **"需重做的效果意图"这一列已经会列出来了**（WS4-03 / CHG-2026-006 落地后）：
//!   新增的要做、删除的**要人工决定是否撤**（剪映里可能已经做过了）、变了的要核对位置 ——
//!   三种各自的动作用 [`IntentChangeKind::label_zh`] 写清。**注意**：这一列描述的是
//!   **结构上的差异**，"剪映里到底做过哪些效果"仍然只有人知道；
//! - **剪映侧到底做了哪些效果，我们不知道**：清单只能基于**结构**的差异。哪条差异会导致剪映里
//!   哪个效果失效，需要**人**判断（这正是"人工迁移清单"这五个字的含义）；
//! - **不比较素材内容**：素材换了（同一个 `asset_id` 不可能变；换了就是新 `asset_id`）在这里
//!   表现为"片段被删 + 新增"，这是刻意的（内容哈希才是素材身份）。

use std::collections::{BTreeMap, BTreeSet};

use draftlink_model::{Timeline, TrackKind};
use serde::{Deserialize, Serialize};

/// 变化的类型（一条变化可以同时属于多类）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ClipChangeKind {
    /// 新加的片段。
    Added,
    /// 删掉的片段。
    Removed,
    /// 换了轨道（同一片段从一条轨搬到另一条）。
    TrackChanged,
    /// 位置变了（含序列轨的波纹位移）。
    Moved,
    /// 时长/入出点变了（裁剪）。
    Trimmed,
    /// 片段属性变了（音量、不透明度、速度…）。
    PropertyChanged,
}

impl ClipChangeKind {
    /// 中文名（给用户看的清单里用）。
    #[must_use]
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Added => "新增片段",
            Self::Removed => "删除片段",
            Self::TrackChanged => "换了轨道",
            Self::Moved => "位置变了",
            Self::Trimmed => "裁剪变了",
            Self::PropertyChanged => "属性变了",
        }
    }
}

/// 一个片段在某个结构里的快照（**位置一律取派生结果**）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipSnapshot {
    /// 所在轨道。
    pub track_id: String,
    /// 派生起点（微秒）。
    pub derived_start_micros: i64,
    /// 派生时长（微秒）。
    pub derived_duration_micros: i64,
    /// 素材内入点（微秒）。
    pub source_in_micros: i64,
    /// 素材内出点（微秒）。
    pub source_out_micros: i64,
    /// 素材（内容寻址 id）。
    pub asset_id: String,
    /// 属性（键值，按键排序）。
    pub properties: Vec<(String, String)>,
}

/// 一条"这个片段变了"。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipChange {
    /// 片段 id。
    pub clip_id: String,
    /// 涉及哪些轨道（换了轨道时有两个：前、后）。
    pub track_ids: Vec<String>,
    /// 变化类型（**至少一个**，可能同时属于多类）。
    pub kinds: Vec<ClipChangeKind>,
    /// 旧快照（新增的片段为 `None`）。
    pub before: Option<ClipSnapshot>,
    /// 新快照（删除的片段为 `None`）。
    pub after: Option<ClipSnapshot>,
    /// 中文说明：具体差在哪（位移多少、时长差多少、哪些属性变了）。
    pub detail: String,
}

/// 一条轨道上的"整体位移"（序列轨的波纹效应）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackShift {
    /// 轨道 id。
    pub track_id: String,
    /// 轨道类型（`Sequence` = 顺序即真相，插入会让后面整体后移）。
    pub kind: TrackKind,
    /// 整体位移（微秒；正 = 后移）。
    pub shift_micros: i64,
    /// 跟着动的片段数。
    pub affected: usize,
}

/// 一条受影响的**已交付**记录（来自配对表）。
///
/// 它回答的是设计文档里那句话的具体含义：**"已应用于 D3 的剪映效果不会自动迁移"** ——
/// D3 到底是哪一份草稿、哪一份成片，由配对表说得清清楚楚。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AffectedDelivery {
    /// 配对表里的编号。
    pub pairing_id: u64,
    /// 当时交出去的草稿哈希。
    pub draft_hash: String,
    /// 当时的成片（还没交付时为空）。
    pub delivered: Option<crate::pairing::DeliveredFile>,
}

/// 一条受影响的效果意图（WS4-03 落地后这一列不再为空 —— 见 G-82）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentChange {
    /// 意图 id。
    pub intent_id: String,
    /// 种类（开放集合，原样）。
    pub kind: String,
    /// 说明。
    pub label: String,
    /// 变化类型。
    pub kind_of_change: IntentChangeKind,
    /// 中文说明（这条意图在剪映里要不要重做）。
    pub detail: String,
}

/// 效果意图的变化类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum IntentChangeKind {
    /// 新增：剪映里还没做过 ⇒ 要新做。
    Added,
    /// 删除：剪映里可能已经做过了 ⇒ 需要**人工决定**是否撤掉。
    Removed,
    /// 位置/跨度/说明变了：剪映里做过的效果位置可能已经不对 ⇒ 要核对。
    Moved,
}

impl IntentChangeKind {
    /// 中文名。
    #[must_use]
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Added => "新增意图（剪映里还没做）",
            Self::Removed => "意图已删除（剪映里可能做过 —— 请人工决定是否撤掉）",
            Self::Moved => "意图变了（位置/跨度/说明）—— 剪映里做过的要核对",
        }
    }
}

/// 人工迁移清单。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationList {
    /// 旧结构的切点（已知时给出；`None` = 只比较了两份结构，不知道它们对应第几条 op）。
    pub from_ops_included: Option<u64>,
    /// 旧结构指纹。
    pub from_fingerprint: String,
    /// 新结构指纹。
    pub to_fingerprint: String,
    /// 变化（按轨道 `index`、轨道内派生顺序、片段 id 排序 ⇒ 确定的顺序）。
    pub changes: Vec<ClipChange>,
    /// 各轨道的整体位移。
    pub track_shifts: Vec<TrackShift>,
    /// 面向用户的中文提示（可操作）。
    pub notices: Vec<String>,
    /// **受影响的已交付记录**：由调用方从配对表填（纯结构比较看不到账本）。
    pub affected_deliveries: Vec<AffectedDelivery>,
    /// **需重做的效果意图**（WS4-03 / CHG-2026-006 落地后**真的会列出来**）：
    /// 新增的要做、删除的要人工决定是否撤、变了的要核对 —— 三种都写清理由。
    pub pending_effect_intents: Vec<IntentChange>,
}

impl MigrationList {
    /// 受影响片段数。
    #[must_use]
    pub fn affected_clips(&self) -> usize {
        self.changes.len()
    }

    /// 有没有要迁移的东西。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// 某一类变化有几条。
    #[must_use]
    pub fn count_of(&self, kind: ClipChangeKind) -> usize {
        self.changes
            .iter()
            .filter(|change| change.kinds.contains(&kind))
            .count()
    }
}

/// 提示里那句必须出现的话（"宁可让用户重做一次，也不假装能自动迁移"）。
pub const NO_AUTOMATION_NOTICE: &str =
    "这些改动**不会自动迁移**已应用于剪映的效果 —— 请按下面的清单人工迁移。";

/// 算出两份结构之间的人工迁移清单。
///
/// **纯函数**：同一对输入永远给同一份清单（顺序、文字都确定）。它**不写任何东西**、
/// 也**不提供**任何自动迁移入口（见模块文档）。
#[must_use]
pub fn plan_migration(old: &Timeline, new: &Timeline) -> MigrationList {
    let before = snapshots(old);
    let after = snapshots(new);
    let ids: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let mut changes = Vec::new();
    for clip_id in ids {
        let left = before.get(clip_id);
        let right = after.get(clip_id);
        if left == right {
            continue;
        }
        if let Some(change) = classify(clip_id, left, right) {
            changes.push(change);
        }
    }
    // 确定的顺序：轨道 index（拿不到就用轨道 id）→ 派生起点 → 片段 id。
    let order: BTreeMap<String, u32> = new
        .tracks
        .values()
        .chain(old.tracks.values())
        .map(|track| (track.track_id.clone(), track.index))
        .collect();
    changes.sort_by(|a, b| {
        let key = |change: &ClipChange| {
            let track = change.track_ids.first().cloned().unwrap_or_default();
            let index = order.get(&track).copied().unwrap_or(u32::MAX);
            let start = change
                .after
                .as_ref()
                .or(change.before.as_ref())
                .map(|snapshot| snapshot.derived_start_micros)
                .unwrap_or(i64::MAX);
            (index, start, change.clip_id.clone())
        };
        key(a).cmp(&key(b))
    });

    let track_shifts = ripple_shifts(&before, &after, new);
    let pending_effect_intents = intent_changes(old, new);
    let mut notices = build_notices(&changes, &track_shifts);
    if !pending_effect_intents.is_empty() && !notices.is_empty() {
        notices.push(format!(
            "效果意图有 {} 条要处理（新增 {} / 删除 {} / 变更 {}）—— 剪映里做过的效果**不会自动迁移**，\
             请逐条核对。",
            pending_effect_intents.len(),
            count_intent_kind(&pending_effect_intents, IntentChangeKind::Added),
            count_intent_kind(&pending_effect_intents, IntentChangeKind::Removed),
            count_intent_kind(&pending_effect_intents, IntentChangeKind::Moved)
        ));
    }
    MigrationList {
        from_ops_included: None,
        from_fingerprint: old.state_fingerprint(),
        to_fingerprint: new.state_fingerprint(),
        changes,
        track_shifts,
        notices,
        // 账本里的事实（哪些草稿/成片交付过）由**调用方**填 —— 纯结构比较看不到日志。
        affected_deliveries: Vec::new(),
        pending_effect_intents,
    }
}

/// 两份结构之间的**效果意图差异**（WS4-03 落地后的那一列）。
///
/// 三种变化各自对应一句"要做什么"（[`IntentChangeKind::label_zh`]），因为对效果师来说
/// 它们的**动作不同**：新增的要新做、删除的要人工决定是否撤、变了的要核对位置。
///
/// 顺序确定：按 id 字典序（同一对输入永远同一份清单）。
fn intent_changes(old: &Timeline, new: &Timeline) -> Vec<IntentChange> {
    let ids: BTreeSet<&String> = old
        .effect_intents
        .keys()
        .chain(new.effect_intents.keys())
        .collect();
    let mut out = Vec::new();
    for intent_id in ids {
        let before = old.effect_intents.get(intent_id);
        let after = new.effect_intents.get(intent_id);
        let (kind_of_change, detail) = match (before, after) {
            (None, Some(intent)) => (
                IntentChangeKind::Added,
                format!(
                    "新增：{}（位置 {} 微秒）—— 剪映里还没做",
                    intent.kind,
                    intent.at.to_micros_floor()
                ),
            ),
            (Some(intent), None) => (
                IntentChangeKind::Removed,
                format!(
                    "已删除：{}（原来在 {} 微秒）—— 剪映里可能已经做过了，请人工决定是否撤掉",
                    intent.kind,
                    intent.at.to_micros_floor()
                ),
            ),
            (Some(before), Some(after)) => {
                let mut what: Vec<String> = Vec::new();
                if before.at != after.at || before.duration != after.duration {
                    what.push(format!(
                        "位置 {} → {} 微秒、跨度 {} → {} 微秒",
                        before.at.to_micros_floor(),
                        after.at.to_micros_floor(),
                        before.duration.to_micros_floor(),
                        after.duration.to_micros_floor()
                    ));
                }
                if before.kind != after.kind {
                    what.push(format!("种类 {} → {}", before.kind, after.kind));
                }
                if before.label != after.label {
                    what.push(format!("说明「{}」→「{}」", before.label, after.label));
                }
                if what.is_empty() {
                    continue;
                }
                (
                    IntentChangeKind::Moved,
                    format!("变更：{}", what.join("；")),
                )
            }
            (None, None) => continue,
        };
        let intent = after.or(before);
        out.push(IntentChange {
            intent_id: intent_id.clone(),
            kind: intent.map(|value| value.kind.clone()).unwrap_or_default(),
            label: intent.map(|value| value.label.clone()).unwrap_or_default(),
            kind_of_change,
            detail,
        });
    }
    out
}

fn count_intent_kind(changes: &[IntentChange], kind: IntentChangeKind) -> usize {
    changes
        .iter()
        .filter(|change| change.kind_of_change == kind)
        .count()
}

/// 把一份结构里的片段拍成快照（**位置取派生结果**，跳过已删除的片段）。
fn snapshots(timeline: &Timeline) -> BTreeMap<String, ClipSnapshot> {
    let mut out = BTreeMap::new();
    for track in timeline.tracks.values() {
        for (clip_id, span) in timeline.derive_track(&track.track_id) {
            let Some(clip) = timeline.clips.get(&clip_id) else {
                continue;
            };
            if clip.is_deleted() {
                continue;
            }
            let mut properties: Vec<(String, String)> = clip
                .properties
                .iter()
                .map(|property| (property.key.clone(), format!("{:?}", property.value)))
                .collect();
            properties.sort();
            out.insert(
                clip_id,
                ClipSnapshot {
                    track_id: track.track_id.clone(),
                    derived_start_micros: span.start.to_micros_floor(),
                    derived_duration_micros: span.duration.to_micros_floor(),
                    source_in_micros: clip.source_in.to_micros_floor(),
                    source_out_micros: clip.source_out.to_micros_floor(),
                    asset_id: clip.asset_id.clone(),
                    properties,
                },
            );
        }
    }
    out
}

/// 给一个片段的变化分类并写出中文说明。
fn classify(
    clip_id: &str,
    before: Option<&ClipSnapshot>,
    after: Option<&ClipSnapshot>,
) -> Option<ClipChange> {
    let mut kinds: Vec<ClipChangeKind> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut track_ids: Vec<String> = Vec::new();
    match (before, after) {
        (None, Some(right)) => {
            kinds.push(ClipChangeKind::Added);
            track_ids.push(right.track_id.clone());
            notes.push(format!(
                "新增于 {}（起点 {} 微秒、时长 {} 微秒）",
                right.track_id, right.derived_start_micros, right.derived_duration_micros
            ));
        }
        (Some(left), None) => {
            kinds.push(ClipChangeKind::Removed);
            track_ids.push(left.track_id.clone());
            notes.push(format!(
                "已从 {} 删除（原来起点 {} 微秒）",
                left.track_id, left.derived_start_micros
            ));
        }
        (Some(left), Some(right)) => {
            if left.track_id != right.track_id {
                kinds.push(ClipChangeKind::TrackChanged);
                notes.push(format!("从 {} 换到 {}", left.track_id, right.track_id));
            }
            track_ids.push(left.track_id.clone());
            if left.track_id != right.track_id {
                track_ids.push(right.track_id.clone());
            }
            if left.derived_start_micros != right.derived_start_micros {
                kinds.push(ClipChangeKind::Moved);
                let delta = right
                    .derived_start_micros
                    .saturating_sub(left.derived_start_micros);
                notes.push(format!(
                    // `format_delta` 自带单位 ⇒ 这里**不再**补"微秒"（补了会变成"前移 1 微秒 微秒"）。
                    "位置从 {} 微秒变成 {} 微秒（{}）",
                    left.derived_start_micros,
                    right.derived_start_micros,
                    format_delta(delta)
                ));
            }
            if left.derived_duration_micros != right.derived_duration_micros
                || left.source_in_micros != right.source_in_micros
                || left.source_out_micros != right.source_out_micros
            {
                kinds.push(ClipChangeKind::Trimmed);
                notes.push(format!(
                    "时长 {} → {} 微秒（素材内 {}..{} → {}..{}）",
                    left.derived_duration_micros,
                    right.derived_duration_micros,
                    left.source_in_micros,
                    left.source_out_micros,
                    right.source_in_micros,
                    right.source_out_micros
                ));
            }
            if left.properties != right.properties {
                kinds.push(ClipChangeKind::PropertyChanged);
                let changed = changed_property_keys(left, right);
                notes.push(format!("属性变化：{}", changed.join("、")));
            }
            if left.asset_id != right.asset_id {
                // 素材变了（内容寻址 ⇒ 换了素材就是新 id）：这**不是**"迁移"，是要重做。
                notes.push(format!(
                    "素材换了（{} → {}）—— 剪映里这个片段要重新对素材",
                    left.asset_id, right.asset_id
                ));
                if !kinds.contains(&ClipChangeKind::PropertyChanged) {
                    kinds.push(ClipChangeKind::PropertyChanged);
                }
            }
        }
        (None, None) => return None,
    }
    if kinds.is_empty() {
        return None;
    }
    kinds.sort();
    kinds.dedup();
    track_ids.sort();
    track_ids.dedup();
    Some(ClipChange {
        clip_id: clip_id.to_string(),
        track_ids,
        kinds,
        before: before.cloned(),
        after: after.cloned(),
        detail: notes.join("；"),
    })
}

fn changed_property_keys(left: &ClipSnapshot, right: &ClipSnapshot) -> Vec<String> {
    let left_map: BTreeMap<&str, &str> = left
        .properties
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let right_map: BTreeMap<&str, &str> = right
        .properties
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let keys: BTreeSet<&str> = left_map.keys().chain(right_map.keys()).copied().collect();
    keys.into_iter()
        .filter(|key| left_map.get(key) != right_map.get(key))
        .map(str::to_string)
        .collect()
}

/// `+1000 微秒` / `-1000 微秒`（中文说明里用，避免 "-0"）。
fn format_delta(delta: i64) -> String {
    if delta < 0 {
        format!("前移 {} 微秒", delta.saturating_abs())
    } else {
        format!("后移 {delta} 微秒")
    }
}

/// 序列轨的整体位移（插入/删除会让后面的片段一起动）。
fn ripple_shifts(
    before: &BTreeMap<String, ClipSnapshot>,
    after: &BTreeMap<String, ClipSnapshot>,
    new: &Timeline,
) -> Vec<TrackShift> {
    let mut shifts = Vec::new();
    for track in new.tracks.values() {
        let mut deltas: Vec<i64> = Vec::new();
        for (clip_id, right) in after {
            if right.track_id != track.track_id {
                continue;
            }
            let Some(left) = before.get(clip_id) else {
                continue;
            };
            if left.track_id != right.track_id {
                continue;
            }
            deltas.push(
                right
                    .derived_start_micros
                    .saturating_sub(left.derived_start_micros),
            );
        }
        if deltas.len() < 2 {
            // 只有一个片段"位移"时，那是它自己动了，不是整条轨在动。
            continue;
        }
        let first = deltas.first().copied().unwrap_or(0);
        if first == 0 || deltas.iter().any(|delta| *delta != first) {
            continue;
        }
        shifts.push(TrackShift {
            track_id: track.track_id.clone(),
            kind: track.kind,
            shift_micros: first,
            affected: deltas.len(),
        });
    }
    shifts.sort_by(|a, b| a.track_id.cmp(&b.track_id));
    shifts
}

/// 面向用户的提示（可操作、带数字）。
fn build_notices(changes: &[ClipChange], shifts: &[TrackShift]) -> Vec<String> {
    let mut notices = Vec::new();
    if changes.is_empty() {
        notices.push("两份结构完全一致：没有需要迁移的内容。".to_string());
        return notices;
    }
    notices.push(NO_AUTOMATION_NOTICE.to_string());
    notices.push(format!(
        "受影响片段 {} 个：新增 {}、删除 {}、位置变化 {}、裁剪变化 {}、属性变化 {}。",
        changes.len(),
        count_kind(changes, ClipChangeKind::Added),
        count_kind(changes, ClipChangeKind::Removed),
        count_kind(changes, ClipChangeKind::Moved),
        count_kind(changes, ClipChangeKind::Trimmed),
        count_kind(changes, ClipChangeKind::PropertyChanged)
    ));
    for shift in shifts {
        let direction = if shift.shift_micros < 0 {
            format!("前移 {} 微秒", shift.shift_micros.saturating_abs())
        } else {
            format!("后移 {} 微秒", shift.shift_micros)
        };
        notices.push(format!(
            "轨道 {} 整体{direction}（{} 个片段跟着动，类型 {:?}）—— 剪映里对应片段的时间码要一起调。",
            shift.track_id, shift.affected, shift.kind
        ));
    }
    notices
}

fn count_kind(changes: &[ClipChange], kind: ClipChangeKind) -> usize {
    changes
        .iter()
        .filter(|change| change.kinds.contains(&kind))
        .count()
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use draftlink_model::{
        envelope, Anchor, Clip, DeletePolicy, InsertClipOp, LogicalClock, Operation, Project,
        Rational, SetTrackOp, TimelineStore, Track,
    };

    fn track(id: &str, kind: TrackKind, index: u32) -> Track {
        Track {
            track_id: id.to_string(),
            kind,
            index,
            locked: false,
            owner_hint: None,
        }
    }

    fn clip(id: &str, track_id: &str, in_us: i64, out_us: i64) -> Clip {
        Clip {
            clip_id: id.to_string(),
            track_id: track_id.to_string(),
            asset_id: format!("draftlink-asset-v1:sha256:{id}:100"),
            source_in: Rational::micros(in_us),
            source_out: Rational::micros(out_us),
            anchor: Anchor::tail(),
            order_clock: None,
            start: Rational::ZERO,
            cut_clock: None,
            place_clock: None,
            properties: Vec::new(),
            tombstone: None,
        }
    }

    fn property(key: &str, value: serde_json::Value) -> draftlink_model::PropertyOverride {
        draftlink_model::PropertyOverride {
            key: key.to_string(),
            value,
            last_write: LogicalClock::new(1, "alice", 1),
        }
    }

    /// 通过**公开 op API** 建一份结构：序列轨的顺序由 apply 维护在 `timeline.sequences` 里
    /// （判据直接摆 `clips` 是**不成立**的 —— 那样序列轨根本没有顺序）。
    fn build(clips: Vec<(Clip, Anchor)>) -> Timeline {
        let mut store = TimelineStore::new(Project::empty("proj-migration", "迁移用例"), "alice");
        for (index, (id, kind)) in [
            ("track-seq", TrackKind::Sequence),
            ("track-timed", TrackKind::Timed),
        ]
        .iter()
        .enumerate()
        {
            let op = envelope(
                store.next_op_id(),
                "room-1",
                store.timeline.project.model_version.clone(),
                Operation::SetTrack(SetTrackOp {
                    track: track(id, *kind, u32::try_from(index).unwrap_or(0) + 1),
                }),
            );
            let _ = store.apply(&op);
        }
        for (mut piece, anchor) in clips {
            piece.anchor = anchor.clone();
            let op = envelope(
                store.next_op_id(),
                "room-1",
                store.timeline.project.model_version.clone(),
                Operation::InsertClip(Box::new(InsertClipOp {
                    clip: piece,
                    anchor,
                    on_anchor_deleted: DeletePolicy::Recycle,
                })),
            );
            let _ = store.apply(&op);
        }
        let _ = store.drain_deferred();
        store.timeline
    }

    /// 便捷：按"片段 + 锚点"建（锚点默认轨道尾部 ⇒ 顺序 = 传入顺序）。
    fn in_order(pieces: Vec<Clip>) -> Timeline {
        let mut prepared: Vec<(Clip, Anchor)> = Vec::new();
        let mut previous: Option<String> = None;
        for piece in pieces {
            let anchor = match &previous {
                Some(id) => Anchor::after_clip(id.clone()),
                None => Anchor::tail(),
            };
            previous = Some(piece.clip_id.clone());
            prepared.push((piece, anchor));
        }
        build(prepared)
    }

    /// 每一类变化都要报出来，而且说明是可读的（不是"有东西变了"）。
    #[test]
    fn every_change_kind_is_reported_with_a_usable_detail() {
        let old = in_order(vec![
            clip("c1", "track-seq", 0, 1_000_000),
            clip("c2", "track-seq", 0, 500_000),
        ]);
        // 新：c1 裁剪 + 改属性；c2 被删；c3 新增。
        let mut new = old.clone();
        if let Some(c1) = new.clips.get_mut("c1") {
            c1.source_out = Rational::micros(2_000_000);
            c1.properties
                .push(property("opacity", serde_json::json!(0.5)));
        }
        if let Some(c2) = new.clips.get_mut("c2") {
            c2.tombstone = Some(draftlink_model::Tombstone {
                deleted_by: "alice".to_string(),
                deleted_at: LogicalClock::new(2, "alice", 2),
                recycle_window_ms: 0,
                policy: DeletePolicy::Eager,
            });
        }
        new.clips
            .insert("c3".to_string(), clip("c3", "track-timed", 0, 250_000));

        let list = plan_migration(&old, &new);
        assert_eq!(
            list.affected_clips(),
            3,
            "三处变化都要报出来：{:?}",
            list.changes
        );
        assert_eq!(list.count_of(ClipChangeKind::Added), 1);
        assert_eq!(list.count_of(ClipChangeKind::Removed), 1);
        assert_eq!(list.count_of(ClipChangeKind::Trimmed), 1);
        assert_eq!(list.count_of(ClipChangeKind::PropertyChanged), 1);
        assert!(
            list.changes
                .iter()
                .all(|change| !change.kinds.is_empty() && !change.detail.is_empty()),
            "每条变化都要有类型与可读说明"
        );
        assert!(
            list.notices
                .iter()
                .any(|notice| notice.contains("不会自动迁移")),
            "提示必须写明不会自动迁移：{:?}",
            list.notices
        );
        assert!(
            list.pending_effect_intents.is_empty(),
            "效果意图还没有模型契约 ⇒ 这一列今天必须为空（不许假装列过）"
        );
        assert_eq!(list.from_fingerprint, old.state_fingerprint());
        assert_eq!(list.to_fingerprint, new.state_fingerprint());
        assert_eq!(list.from_ops_included, None, "纯函数不知道切点");
    }

    /// 完全相同的结构 ⇒ 空清单 + 一句"没有需要迁移的内容"。
    #[test]
    fn identical_structures_produce_an_empty_list() {
        let timeline = in_order(vec![clip("c1", "track-seq", 0, 1_000_000)]);
        let list = plan_migration(&timeline, &timeline);
        assert!(list.is_empty());
        assert_eq!(list.affected_clips(), 0);
        assert_eq!(list.track_shifts.len(), 0);
        assert_eq!(list.notices.len(), 1);
        assert!(
            list.notices
                .first()
                .is_some_and(|notice| notice.contains("没有需要迁移的内容")),
            "{:?}",
            list.notices
        );
    }

    /// 序列轨的波纹：在头部插一个片段 ⇒ 后面的片段**整体**后移。
    #[test]
    fn a_sequence_insert_shows_up_as_a_track_wide_shift() {
        let old = in_order(vec![
            clip("c1", "track-seq", 0, 1_000_000),
            clip("c2", "track-seq", 0, 1_000_000),
        ]);
        // 新：c0 插在头部（1 秒）⇒ c1/c2 整体后移 1 秒。
        let mut new = old.clone();
        new.clips
            .insert("c0".to_string(), clip("c0", "track-seq", 0, 1_000_000));
        if let Some(c1) = new.clips.get_mut("c1") {
            c1.anchor = Anchor::after_clip("c0");
        }
        // 顺序真相在 `sequences` 里：c0 插到最前，其余跟着。
        new.sequences.insert(
            "track-seq".to_string(),
            vec!["c0".to_string(), "c1".to_string(), "c2".to_string()],
        );

        // 夹具自检：老结构里 c1 从 0 开始，新结构里 c1 让位给 c0 后从 1 秒开始。
        assert_eq!(
            snapshots(&old).get("c1").map(|s| s.derived_start_micros),
            Some(0)
        );
        assert_eq!(
            snapshots(&new).get("c1").map(|s| s.derived_start_micros),
            Some(1_000_000),
            "序列轨的顺序由锚点决定"
        );

        let list = plan_migration(&old, &new);
        let shift = list
            .track_shifts
            .iter()
            .find(|shift| shift.track_id == "track-seq")
            .unwrap_or_else(|| unreachable!("序列轨必须报出整体位移：{:?}", list.track_shifts));
        assert_eq!(shift.shift_micros, 1_000_000, "整体后移 1 秒");
        assert_eq!(shift.kind, TrackKind::Sequence);
        assert_eq!(shift.affected, 2, "两个老片段跟着动（c0 是新加的，不算）");
        assert!(
            list.notices.iter().any(|notice| notice.contains("整体")),
            "提示里要说清「整条轨在动」：{:?}",
            list.notices
        );
    }

    /// 换轨道与换素材都要被看出来（换素材不是"迁移"，是重做）。
    #[test]
    fn track_changes_and_asset_swaps_are_visible() {
        let old = in_order(vec![clip("c1", "track-seq", 0, 1_000_000)]);
        let mut new = old.clone();
        if let Some(c1) = new.clips.get_mut("c1") {
            c1.track_id = "track-timed".to_string();
            c1.asset_id = "draftlink-asset-v1:sha256:other:999".to_string();
        }
        new.sequences.remove("track-seq");
        let list = plan_migration(&old, &new);
        assert_eq!(list.affected_clips(), 1);
        let change = list.changes.first().expect("一条变化");
        assert!(
            change.kinds.contains(&ClipChangeKind::TrackChanged),
            "{change:?}"
        );
        assert!(
            change.detail.contains("素材换了"),
            "换素材必须写进说明：{}",
            change.detail
        );
        assert_eq!(change.track_ids, vec!["track-seq", "track-timed"]);
        assert_eq!(
            change.before.as_ref().map(|s| s.derived_start_micros),
            Some(0)
        );
    }

    /// 只有第一段变长（后面跟着动）**不**算"整条轨位移"，但"跟着动"仍然要报。
    #[test]
    fn a_single_clip_growing_is_not_a_track_wide_shift_but_the_ripple_is_reported() {
        let old = in_order(vec![
            clip("c1", "track-seq", 0, 1_000_000),
            clip("c2", "track-seq", 0, 1_000_000),
        ]);
        let mut new = old.clone();
        if let Some(c1) = new.clips.get_mut("c1") {
            c1.source_out = Rational::micros(2_000_000);
        }
        let list = plan_migration(&old, &new);
        assert!(
            list.track_shifts.is_empty(),
            "这不是整体位移（是首段变长）：{:?}",
            list.track_shifts
        );
        assert_eq!(
            list.count_of(ClipChangeKind::Moved),
            1,
            "但 c2 真的动了，必须报：{:?}",
            list.changes
        );
    }

    /// 变化的说明里**不许出现重复单位**（"前移 1 微秒 微秒"这种低级错误会被用户看到）。
    #[test]
    fn details_never_repeat_the_unit() {
        let old = in_order(vec![
            clip("c1", "track-seq", 0, 1_000_000),
            clip("c2", "track-seq", 0, 1_000_000),
        ]);
        let mut new = old.clone();
        if let Some(c1) = new.clips.get_mut("c1") {
            c1.source_out = Rational::micros(500_000);
        }
        let list = plan_migration(&old, &new);
        for change in &list.changes {
            assert!(
                !change.detail.contains("微秒 微秒"),
                "说明里重复了单位：{}",
                change.detail
            );
            assert!(
                !change.detail.contains("微秒微秒"),
                "说明里重复了单位：{}",
                change.detail
            );
        }
        assert!(
            list.changes
                .iter()
                .any(|change| change.detail.contains("前移")),
            "第二段跟着前移，说明里应当写出来：{:?}",
            list.changes
        );
    }

    /// **效果意图那一列真的会列出来**（WS4-03 落地后；三种变化各有各的动作）。
    #[test]
    fn intent_changes_are_listed_with_the_action_for_each() {
        let old = in_order(vec![clip("c1", "track-seq", 0, 1_000_000)]);
        let mut new = old.clone();
        // 新增一条、删掉另一条、改第三条（位置变了）。
        let kept = draftlink_model::EffectIntent {
            intent_id: "keep".to_string(),
            kind: "卡点转场".to_string(),
            label: "转场".to_string(),
            at: Rational::micros(0),
            duration: Rational::ZERO,
            track_id: None,
            last_write: None,
        };
        new.effect_intents.insert("added".to_string(), {
            let mut intent = kept.clone();
            intent.intent_id = "added".to_string();
            intent.at = Rational::micros(500_000);
            intent
        });
        new.effect_intents.insert("keep".to_string(), {
            let mut intent = kept.clone();
            intent.at = Rational::micros(800_000);
            intent
        });
        let mut old_with_intents = old.clone();
        old_with_intents
            .effect_intents
            .insert("keep".to_string(), kept);
        old_with_intents.effect_intents.insert("gone".to_string(), {
            let mut intent = draftlink_model::EffectIntent {
                intent_id: "gone".to_string(),
                kind: "贴纸跟随".to_string(),
                label: String::new(),
                at: Rational::micros(1_000_000),
                duration: Rational::ZERO,
                track_id: None,
                last_write: None,
            };
            intent.at = Rational::micros(1_000_000);
            intent
        });

        let list = plan_migration(&old_with_intents, &new);
        assert_eq!(
            list.pending_effect_intents.len(),
            3,
            "新增/删除/变更各一条：{:?}",
            list.pending_effect_intents
        );
        let by_id = |id: &str| {
            list.pending_effect_intents
                .iter()
                .find(|change| change.intent_id == id)
                .unwrap_or_else(|| {
                    unreachable!("{id} 必须在清单里：{:?}", list.pending_effect_intents)
                })
        };
        assert_eq!(by_id("added").kind_of_change, IntentChangeKind::Added);
        assert_eq!(by_id("gone").kind_of_change, IntentChangeKind::Removed);
        assert_eq!(by_id("keep").kind_of_change, IntentChangeKind::Moved);
        assert!(
            by_id("keep").detail.contains("位置 0 → 800000 微秒"),
            "变更必须说清差在哪：{}",
            by_id("keep").detail
        );
        assert!(
            by_id("gone").detail.contains("人工决定"),
            "删除必须说清要人工决定（剪映里可能做过了）：{}",
            by_id("gone").detail
        );
        assert!(
            list.notices
                .iter()
                .any(|notice| notice.contains("效果意图有 3 条要处理")),
            "提示里要给出条数与分类：{:?}",
            list.notices
        );
        // 顺序确定：按 id 字典序（added / gone / keep）。
        assert_eq!(
            list.pending_effect_intents
                .iter()
                .map(|change| change.intent_id.as_str())
                .collect::<Vec<_>>(),
            vec!["added", "gone", "keep"]
        );
        // 没有意图差异时这一列是空的（"没有"与"没算"必须能区分）。
        assert!(plan_migration(&old_with_intents, &old_with_intents)
            .pending_effect_intents
            .is_empty());
    }

    /// **L2 属性**：分类既要"报了就真"（可靠），也要"真了就报"（完整），而且完全确定。
    mod migration_properties {
        use super::*;
        use proptest::prelude::*;

        /// 随机造一对结构：同一批片段 id，第二份带一点扰动。
        fn pair() -> impl Strategy<Value = (Timeline, Timeline)> {
            proptest::collection::vec(("[a-c]", 0u8..2, 0i64..2_000_000, 0u8..2), 1..5).prop_map(
                |plan| {
                    let build = |plan: &Vec<(String, u8, i64, u8)>, tweak: bool| {
                        let mut pieces = Vec::new();
                        for (id, track_index, in_us, extra) in plan {
                            let mut piece = clip(
                                id,
                                if *track_index == 0 {
                                    "track-seq"
                                } else {
                                    "track-timed"
                                },
                                *in_us,
                                2_000_000i64.saturating_add(i64::from(*extra) * 100_000),
                            );
                            if tweak {
                                piece
                                    .properties
                                    .push(property("volume", serde_json::json!(0.5)));
                                if *extra == 0 {
                                    piece.source_in = Rational::micros(in_us.saturating_add(1));
                                }
                            }
                            pieces.push(piece);
                        }
                        in_order(pieces)
                    };
                    (build(&plan, false), build(&plan, true))
                },
            )
        }

        proptest! {
            #[test]
            fn classification_is_sound_complete_and_deterministic((old, new) in pair()) {
                let list = plan_migration(&old, &new);
                let before = snapshots(&old);
                let after = snapshots(&new);

                // ① **可靠**：报了某一类，对应的差异必须真的存在。
                for change in &list.changes {
                    let left = before.get(&change.clip_id);
                    let right = after.get(&change.clip_id);
                    prop_assert_ne!(left, right, "只报真变化：{}", change.clip_id);
                    prop_assert!(!change.kinds.is_empty());
                    if change.kinds.contains(&ClipChangeKind::Added) {
                        prop_assert!(left.is_none() && right.is_some());
                    }
                    if change.kinds.contains(&ClipChangeKind::Removed) {
                        prop_assert!(left.is_some() && right.is_none());
                    }
                    if change.kinds.contains(&ClipChangeKind::TrackChanged) {
                        prop_assert_ne!(
                            left.map(|snapshot| snapshot.track_id.clone()),
                            right.map(|snapshot| snapshot.track_id.clone())
                        );
                    }
                    if change.kinds.contains(&ClipChangeKind::Moved) {
                        prop_assert_ne!(
                            left.map(|snapshot| snapshot.derived_start_micros),
                            right.map(|snapshot| snapshot.derived_start_micros)
                        );
                    }
                    if change.kinds.contains(&ClipChangeKind::Trimmed) {
                        let (left, right) = (left.unwrap(), right.unwrap());
                        prop_assert!(
                            left.derived_duration_micros != right.derived_duration_micros
                                || left.source_in_micros != right.source_in_micros
                                || left.source_out_micros != right.source_out_micros
                        );
                    }
                    if change.kinds.contains(&ClipChangeKind::PropertyChanged) {
                        let (left, right) = (left.unwrap(), right.unwrap());
                        prop_assert!(
                            left.properties != right.properties || left.asset_id != right.asset_id
                        );
                    }
                }

                // ② **完整**：两份结构里任何一处差异都必须出现在清单里。
                let mut ids: Vec<&String> = before.keys().chain(after.keys()).collect();
                ids.sort();
                ids.dedup();
                for id in ids {
                    if before.get(id) == after.get(id) {
                        continue;
                    }
                    prop_assert!(
                        list.changes.iter().any(|change| change.clip_id == *id),
                        "差异必须报出来：{}",
                        id
                    );
                }

                // ③ **确定**：同一对输入 ⇒ 逐字段相同的清单（顺序也一样）。
                prop_assert_eq!(list.clone(), plan_migration(&old, &new));
            }
        }
    }
}
