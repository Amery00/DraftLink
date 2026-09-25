//! L3 · 时间线时序回放驱动（**用例数据 → 内核执行 → 逐条判定**）。
//!
//! 这是 `tests/timeline-scenarios/` 那 8 组 JSON 用例的**驱动**：
//! 数据是验收基线唯一的载体，本文件只负责把它喂给内核并判定断言。
//!
//! # 数据来源与纪律
//!
//! - 用例目录：`tests/timeline-scenarios/scenarios/*.json`
//! - schema：`tests/timeline-scenarios/README.md`（字段口径、锚点解析、分组定序、断言迷你语言）
//! - **禁止为了让用例通过而放宽驱动**：断言失败就是失败。若判定表明确实是"数据与规范
//!   不一致"，改动 `expect` 等价于改验收基线，必须按 README §4 第 4 条走流程。
//!
//! # 判定表（README §1.5）与支持状态
//!
//! | path | 状态 |
//! |---|---|
//! | `clip.<id>.anchor.{clip_id,before,fallback_anchor}` | ✅ |
//! | `clip.<id>.track_id` / `.source_in` / `.source_out` / `.deleted` / `.property.<key>` | ✅ |
//! | `track.<id>.{kind,index,locked,owner_hint}` | ✅ |
//! | `order.<id>`（存活片段顺序） | ✅ |
//! | `resolved.<id>.{target,before,via}` | ✅ |
//! | `applied_ops` | ✅（**世界口径**：至少在一个副本上生效过的 step 实例数；逐副本口径见 `applied_ops.<actor>`） |
//! | `duplicates_skipped` | ✅（该副本收到但被判幂等的投递次数） |
//! | `wall_clock_seen_ms` | ✅（仅记录/审计，**不参与顺序**） |
//! | `version_vector.<actor>.lamport` | ✅（该副本观测到的该 actor 最大 lamport） |
//! | `all_replicas_equal` | ✅（各副本 + 服务端的状态指纹逐字节相等） |
//! | `pending_intents` / `acked_intents` / `rejected_intents` | ✅（**只认服务端的回复**：接受 → `acknowledge`；带回了拒绝原因 → `refuse_intent`；两者都没有 → 留在 pending。G-57 后半已修好，`S2-06` 因此会红） |
//! | `offline_ops_created` / `offline_ops_merged` | ✅（来自 [`ClientSession`] 的离线记账） |
//!
//! **判定表已全部实现**（B0 收尾）。曾经未实现的那五项依赖 `draftlink-sync` 的
//! `ClientSession`；它已落地，所以驱动现在走的是**真实的会话路径**：
//! 本地 op 进 pending → 服务端回声确认 → 从 pending 摘掉。
//! 驱动不再有任何"未支持"的旁路 —— 若将来又出现，`evaluate` 会返回
//! `Unsupported` 而不是静默跳过。

pub mod json;

use std::collections::{BTreeMap, BTreeSet};

use draftlink_model::{
    envelope, resolve_track_anchors, Anchor, Clip, DeleteClipOp, DeletePolicy, InsertClipOp,
    LogicalClock, MoveClipOp, Op, OpId, OpKey, OpStatus, Operation, Project, PropertyValue,
    Rational, SetPropertyOp, SetTrackOp, TimelineStore, Track, TrackKind, TrimClipOp, UndoOp,
};
use draftlink_sync::message::PushOpsRequest;
use draftlink_sync::{ClientRoom, ClientSession};
use json::Json;

use super::ROOT;

/// 用例加载 / 回放过程中的错误。**一律显式**，绝不静默跳过。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaseError {
    /// schema 不合法（字段缺失、类型不对、引用不存在的 id…）。
    Schema(String),
    /// 断言不成立。
    Assertion {
        /// 用例 id。
        case: String,
        /// 断言原文。
        assertion: String,
        /// 期望。
        expected: String,
        /// 实际。
        actual: String,
    },
    /// 判定表中的路径尚未实现（缺口 G-27）。
    Unsupported {
        /// 用例 id。
        case: String,
        /// 未支持的 path。
        path: String,
        /// 关闭它的缺口编号。
        gap: &'static str,
    },
}

impl core::fmt::Display for CaseError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Schema(m) => write!(f, "schema 错误：{m}"),
            Self::Assertion {
                case,
                assertion,
                expected,
                actual,
            } => write!(
                f,
                "{case} 断言失败：{assertion}\n    期望 = {expected}\n    实际 = {actual}"
            ),
            Self::Unsupported { case, path, gap } => write!(
                f,
                "{case} 的断言 path `{path}` 尚未实现（缺口 {gap}）：需要 draftlink-sync 的 \
                 ClientSession（离线暂存 / 乐观意图），见 docs/process/known-gaps.md"
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// 用例模型
// ---------------------------------------------------------------------------

/// 一个已展开的 step 实例（`repeat` 已按 §1.3 展开，占位符已替换）。
#[derive(Clone, Debug)]
pub struct StepInstance {
    /// 实例 id：`s1` 或 `s1#3`。
    pub id: String,
    /// 操作者。
    pub actor: String,
    /// `online` / `offline`。
    pub offline: bool,
    /// wall clock（仅记录）。
    pub wall_clock_ms: Option<u64>,
    /// op（信封已填好）。
    pub op: Op,
}

/// 一条断言。
#[derive(Clone, Debug)]
pub struct Expectation {
    /// 原始 JSON 文本（报错时原样回显，便于对账）。
    pub raw: String,
    /// 省略 = 全局/服务端口径。
    pub actor: Option<String>,
    /// 路径。
    pub path: String,
    /// 判定操作符与取值。
    pub op: ExpectOp,
}

/// 判定操作符（README §1.6）。
#[derive(Clone, Debug)]
pub enum ExpectOp {
    /// 深比较相等。
    Eq(Json),
    /// 深比较不等。
    Ne(Json),
    /// 值 ∈ 数组（此时 `Json` 是数组）。
    In(Json),
    /// 与另一个 actor 在该 path 上的值相等。
    SameAs(String),
    /// 整数 `>=`。
    Gte(i64),
    /// 整数 `<=`。
    Lte(i64),
}

/// 一个已加载并校验过的用例。
#[derive(Clone, Debug)]
pub struct Case {
    /// 用例 id。
    pub id: String,
    /// 源文件路径（相对仓库根）。
    pub path: String,
    /// 标题。
    pub title: String,
    /// 操作者列表。
    pub actors: Vec<String>,
    /// 初始时间线。
    pub timeline: draftlink_model::Timeline,
    /// 初始片段对应的 op（按 README §2.5 的 OpId 规则生成，**顺序即 clips 数组顺序**）。
    ///
    /// 必须保存下来：各副本重建初始时间线时要投递**同一批** op，
    /// 否则"定序身份"（`Clip::order_clock`）在起始状态就不一致，任何顺序断言都会假失败。
    pub initial_ops: Vec<Op>,
    /// 展开后的 step 实例（按 step 顺序）。
    pub instances: Vec<StepInstance>,
    /// 每个副本的到达顺序（实例 id 序列）。
    pub delivery: BTreeMap<String, Vec<String>>,
    /// 断言。
    pub expectations: Vec<Expectation>,
    /// `expect.final_order`（可选）。
    pub final_order: BTreeMap<String, Vec<String>>,
    /// `expect.converged`。
    pub converged: bool,
}

// ---------------------------------------------------------------------------
// 加载与校验
// ---------------------------------------------------------------------------

fn schema_err(msg: impl Into<String>) -> CaseError {
    CaseError::Schema(msg.into())
}

fn need<'a>(value: &'a Json, key: &str, ctx: &str) -> Result<&'a Json, CaseError> {
    value
        .get(key)
        .ok_or_else(|| schema_err(format!("{ctx} 缺少必填字段 `{key}`")))
}

fn need_str(value: &Json, key: &str, ctx: &str) -> Result<String, CaseError> {
    need(value, key, ctx)?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| schema_err(format!("{ctx} 的 `{key}` 必须是字符串")))
}

fn need_u64(value: &Json, key: &str, ctx: &str) -> Result<u64, CaseError> {
    need(value, key, ctx)?
        .as_u64()
        .ok_or_else(|| schema_err(format!("{ctx} 的 `{key}` 必须是非负整数")))
}

fn rational_of(value: &Json, ctx: &str) -> Result<Rational, CaseError> {
    let num = need(value, "num", ctx)?
        .as_i64()
        .ok_or_else(|| schema_err(format!("{ctx}.num 必须是整数")))?;
    let den = need(value, "den", ctx)?
        .as_i64()
        .ok_or_else(|| schema_err(format!("{ctx}.den 必须是整数")))?;
    Rational::new(num, den)
        .ok_or_else(|| schema_err(format!("{ctx} 的分母必须为正（num={num}, den={den}）")))
}

/// JSON 空串 ↔ 内核 `None` 的**唯一转换点**（K-02：不允许各调用点自己判断）。
fn optional_id(value: &Json, key: &str) -> Result<Option<String>, CaseError> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Str(s)) if s.is_empty() => Ok(None),
        Some(Json::Str(s)) => Ok(Some(s.clone())),
        Some(other) => Err(schema_err(format!(
            "`{key}` 必须是字符串，实际 {}",
            other.type_name()
        ))),
    }
}

fn anchor_of(value: &Json, ctx: &str) -> Result<Anchor, CaseError> {
    let clip_id = optional_id(value, "clip_id")?;
    let before = need(value, "before", ctx)?
        .as_bool()
        .ok_or_else(|| schema_err(format!("{ctx}.before 必须是 bool")))?;
    let fallback_anchor = optional_id(value, "fallback_anchor")?;
    // 自锚点是数据错误（内核会归一化并报可见修复），用例里出现它一定是写错了。
    if clip_id.is_some() && clip_id == fallback_anchor {
        return Err(schema_err(format!(
            "{ctx} 的 fallback_anchor 与 clip_id 相同（无意义）"
        )));
    }
    Ok(Anchor {
        clip_id,
        before,
        fallback_anchor,
    })
}

fn track_kind_of(value: &Json, ctx: &str) -> Result<TrackKind, CaseError> {
    match value.get("kind").and_then(Json::as_str) {
        Some("sequence") => Ok(TrackKind::Sequence),
        Some("timed") => Ok(TrackKind::Timed),
        Some(other) => Err(schema_err(format!(
            "{ctx} 的 kind 必须是 `sequence` / `timed`，实际 {other:?}"
        ))),
        None => Err(schema_err(format!("{ctx} 缺少 kind"))),
    }
}

fn delete_policy_of(text: &str, ctx: &str) -> Result<DeletePolicy, CaseError> {
    match text {
        "eager" => Ok(DeletePolicy::Eager),
        "recycle" => Ok(DeletePolicy::Recycle),
        other => Err(schema_err(format!(
            "{ctx} 必须是 `eager` / `recycle`，实际 {other:?}"
        ))),
    }
}

fn track_of(value: &Json, ctx: &str) -> Result<Track, CaseError> {
    let index = need_u64(value, "index", ctx)?;
    Ok(Track {
        track_id: need_str(value, "track_id", ctx)?,
        kind: track_kind_of(value, ctx)?,
        index: u32::try_from(index)
            .map_err(|_| schema_err(format!("{ctx}.index 超出 u32：{index}")))?,
        locked: value.get("locked").and_then(Json::as_bool).unwrap_or(false),
        owner_hint: optional_id(value, "owner_hint")?,
    })
}

fn clip_of(value: &Json, ctx: &str) -> Result<Clip, CaseError> {
    Ok(Clip {
        clip_id: need_str(value, "clip_id", ctx)?,
        track_id: need_str(value, "track_id", ctx)?,
        asset_id: need_str(value, "asset_id", ctx)?,
        source_in: rational_of(need(value, "source_in", ctx)?, &format!("{ctx}.source_in"))?,
        source_out: rational_of(
            need(value, "source_out", ctx)?,
            &format!("{ctx}.source_out"),
        )?,
        anchor: anchor_of(need(value, "anchor", ctx)?, &format!("{ctx}.anchor"))?,
        // 定序身份由 `apply_insert` 从 opId 写入；用例数据里的片段**不带**它。
        order_clock: None,
        start: match value.get("start") {
            Some(start) => rational_of(start, &format!("{ctx}.start"))?,
            None => Rational::ZERO,
        },
        cut_clock: None,
        place_clock: None,
        properties: Vec::new(),
        tombstone: None,
    })
}

/// 加载一个用例文件。
pub fn load(rel_path: &str) -> Result<Case, CaseError> {
    let full = format!("{ROOT}/{}", rel_path.replace('\\', "/"));
    let text = std::fs::read_to_string(&full)
        .map_err(|e| schema_err(format!("读取用例失败 {full}：{e}")))?;
    let root =
        json::parse(&text).map_err(|e| schema_err(format!("{rel_path} JSON 解析失败：{e}")))?;

    let id = need_str(&root, "id", "顶层")?;
    let stem = rel_path
        .rsplit('/')
        .next()
        .unwrap_or(rel_path)
        .trim_end_matches(".json");
    if !stem.starts_with(&id) {
        return Err(schema_err(format!(
            "{rel_path} 的 id {id:?} 必须与文件名前缀一致（README §1.1）"
        )));
    }
    let schema_version = need_u64(&root, "schema_version", "顶层")?;
    if schema_version != 1 {
        return Err(schema_err(format!(
            "{id} 的 schema_version 必须是 1，实际 {schema_version}"
        )));
    }

    let actors: Vec<String> = need(&root, "actors", "顶层")?
        .as_array()
        .ok_or_else(|| schema_err(format!("{id} 的 actors 必须是数组")))?
        .iter()
        .map(|a| {
            a.as_str()
                .map(str::to_string)
                .ok_or_else(|| schema_err(format!("{id} 的 actors 元素必须是字符串")))
        })
        .collect::<Result<_, _>>()?;
    if actors.is_empty() {
        return Err(schema_err(format!("{id} 的 actors 不能为空")));
    }
    let unique: BTreeSet<&String> = actors.iter().collect();
    if unique.len() != actors.len() {
        return Err(schema_err(format!("{id} 的 actors 元素必须唯一")));
    }

    // --- 初始时间线 -------------------------------------------------------
    // 顶层的 `tracks` / `clips` **不是** op：它们是"起始内容"。
    // 驱动不能直接把它们塞进 `timeline`（那会绕过"op 是唯一入口"，手册 §3），
    // 所以这里把它们**翻译成初始 op**（用 `__init__` actor + lamport 0 的固定时钟），
    // 再走 `TimelineStore::apply` 装上。这样"起始时间线"和"增量 op"走的是同一条路径，
    // 不会出现"只有测试才有的状态来源"。
    let mut timeline = draftlink_model::Timeline::empty(Project::empty(
        format!("proj-{id}"),
        format!("用例 {id}"),
    ));
    let mut track_ops: Vec<Op> = Vec::new();
    let mut seen_indices: BTreeSet<u32> = BTreeSet::new();
    for track_json in need(&root, "tracks", "顶层")?
        .as_array()
        .ok_or_else(|| schema_err(format!("{id} 的 tracks 必须是数组")))?
    {
        let track = track_of(track_json, &format!("{id} 的 track"))?;
        if !seen_indices.insert(track.index) {
            return Err(schema_err(format!(
                "{id} 的 tracks 层序重复：{}（同一层序只能有一条轨道）",
                track.index
            )));
        }
        track_ops.push(envelope(
            OpId::new(LogicalClock::new(0, INIT_ACTOR, track_seq(track.index))),
            format!("room-{id}"),
            env!("CARGO_PKG_VERSION"),
            Operation::SetTrack(SetTrackOp { track }),
        ));
    }
    let mut clip_ops = Vec::new();
    for (i, clip_json) in need(&root, "clips", "顶层")?
        .as_array()
        .ok_or_else(|| schema_err(format!("{id} 的 clips 必须是数组")))?
        .iter()
        .enumerate()
    {
        let clip = clip_of(clip_json, &format!("clips[{i}]"))?;
        // README §2.5：初始片段的 OpId = (lamport 0, actor `__init__`, seq = 下标 + 1)。
        // 这样"初始片段之间谁先谁后"就按 clips 数组下标决定 —— 与定序身份（order_clock）
        // 的规则一致，且与任何真实 actor 的时钟空间不重叠。
        let op_id = OpId::new(LogicalClock::new(
            0,
            INIT_ACTOR,
            u64::try_from(i).unwrap_or(u64::MAX).saturating_add(1),
        ));
        clip_ops.push(envelope(
            op_id,
            format!("room-{id}"),
            env!("CARGO_PKG_VERSION"),
            Operation::InsertClip(Box::new(InsertClipOp {
                anchor: clip.anchor.clone(),
                clip,
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        ));
    }
    let mut initial_ops = track_ops;
    {
        let mut store = TimelineStore::new(timeline.project.clone(), INIT_ACTOR);
        for op in initial_ops.iter().chain(clip_ops.iter()) {
            let outcome = store.apply(op);
            if outcome.status != OpStatus::Applied {
                return Err(schema_err(format!(
                    "{id} 的初始 op 未生效（{}）：{:?}",
                    op.kind_name(),
                    outcome.status
                )));
            }
        }
        timeline = store.timeline;
    }
    // 从**已应用**的时间线里反推初始片段 op（`order_clock` 里存着当初的 OpId），
    // 这样"加载时"与"回放时"的定序身份必然逐位相同。
    initial_ops.extend(initial_ops_of(&timeline, &format!("room-{id}")));

    // --- step 展开 --------------------------------------------------------
    let raw_steps = need(&root, "steps", "顶层")?
        .as_array()
        .ok_or_else(|| schema_err(format!("{id} 的 steps 必须是数组")))?
        .to_vec();
    if raw_steps.is_empty() {
        return Err(schema_err(format!("{id} 的 steps 不能为空")));
    }

    let mut instances: Vec<StepInstance> = Vec::new();
    // 每个 actor 的本地计数器：lamport / seq 未显式给出时按该 actor 自增（README §1.3）。
    let mut counters: BTreeMap<String, u64> = BTreeMap::new();
    // opId → step 实例 id（`undo` 的 `undone_op_ids` 引用它）。
    let mut op_ids: BTreeMap<String, OpId> = BTreeMap::new();
    // step id → 该 step 全部实例 id（校验 delivery 的 `#*` 展开）。
    let mut step_instances: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // 尚未解析 undo 的 step：需要两趟（undo 可能引用后面的 step？不允许 —— 只许引用本 actor 已出现的 step）。
    let mut pending_undo: Vec<(usize, Vec<String>)> = Vec::new();

    for (si, step) in raw_steps.iter().enumerate() {
        let ctx = format!("steps[{si}]");
        let base_id = need_str(step, "id", &ctx)?;
        let actor = need_str(step, "actor", &ctx)?;
        if !actors.contains(&actor) {
            return Err(schema_err(format!(
                "{id} 的 {ctx} actor {actor:?} 不在 actors 列表里"
            )));
        }
        let repeat = match step.get("repeat") {
            Some(v) => v
                .as_u64()
                .ok_or_else(|| schema_err(format!("{ctx}.repeat 必须是非负整数")))?,
            None => 1,
        };
        if repeat == 0 {
            return Err(schema_err(format!("{ctx}.repeat 必须 >= 1")));
        }
        let offline = match step.get("connection").and_then(Json::as_str) {
            Some("offline") => true,
            Some("online") | None => false,
            Some(other) => {
                return Err(schema_err(format!(
                    "{ctx}.connection 必须是 online/offline，实际 {other:?}"
                )))
            }
        };
        let wall_clock_ms = match step.get("wall_clock_ms") {
            Some(v) => Some(
                v.as_u64()
                    .ok_or_else(|| schema_err(format!("{ctx}.wall_clock_ms 必须是非负整数")))?,
            ),
            None => None,
        };

        let mut ids = Vec::new();
        for n in 1..=repeat {
            let instance_id = if repeat == 1 {
                base_id.clone()
            } else {
                format!("{base_id}#{n}")
            };
            let clock_value = counters.entry(actor.clone()).or_insert(0);
            *clock_value = clock_value.saturating_add(1);
            let lamport = match step.get("lamport") {
                Some(v) => v
                    .as_u64()
                    .ok_or_else(|| schema_err(format!("{ctx}.lamport 必须是非负整数")))?,
                None => *clock_value,
            };
            let seq = match step.get("seq") {
                Some(v) => v
                    .as_u64()
                    .ok_or_else(|| schema_err(format!("{ctx}.seq 必须是非负整数")))?,
                None => *clock_value,
            };
            let (op, undo_refs) = op_of(
                need(step, "op", &ctx)?,
                &format!("{ctx}.op"),
                &actor,
                lamport,
                seq,
                &format!("room-{id}"),
                n,
            )?;
            if let Some(refs) = undo_refs {
                pending_undo.push((instances.len(), refs));
            }
            op_ids.insert(instance_id.clone(), op.id.clone());
            ids.push(instance_id.clone());
            instances.push(StepInstance {
                id: instance_id,
                actor: actor.clone(),
                offline,
                wall_clock_ms,
                op,
            });
        }
        step_instances.insert(base_id, ids);
    }

    // undo 的 `undone_op_ids` 是 **step id**，在这里解析成 OpId（必须先全部展开完）。
    for (index, refs) in pending_undo {
        let mut resolved = Vec::new();
        for r in refs {
            let target = op_ids
                .get(&r)
                .ok_or_else(|| schema_err(format!("{id} 的 undo 引用了不存在的 step {r:?}")))?;
            resolved.push(target.clone());
        }
        if let Some(instance) = instances.get_mut(index) {
            if let Operation::Undo(undo) = &mut instance.op.kind {
                undo.undone_op_ids.clone_from(&resolved);
            }
        }
    }

    // --- delivery ---------------------------------------------------------
    let delivery_json = need(&root, "delivery", "顶层")?;
    let mut delivery: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for actor in &actors {
        let list = delivery_json
            .get(actor)
            .ok_or_else(|| schema_err(format!("{id} 的 delivery 缺少 actor {actor:?}")))?
            .as_array()
            .ok_or_else(|| schema_err(format!("{id} 的 delivery.{actor} 必须是数组")))?;
        let mut expanded = Vec::new();
        for item in list {
            let raw = item
                .as_str()
                .ok_or_else(|| schema_err(format!("{id} 的 delivery.{actor} 元素必须是字符串")))?;
            match raw.strip_suffix("#*") {
                Some(base) => {
                    let ids = step_instances.get(base).ok_or_else(|| {
                        schema_err(format!("{id} 的 delivery 引用了不存在的 step {base:?}"))
                    })?;
                    expanded.extend(ids.iter().cloned());
                }
                None => {
                    if !op_ids.contains_key(raw) {
                        return Err(schema_err(format!(
                            "{id} 的 delivery.{actor} 引用了不存在的 step 实例 {raw:?}"
                        )));
                    }
                    expanded.push(raw.to_string());
                }
            }
        }
        delivery.insert(actor.clone(), expanded);
    }
    // README §1.1：每个 step 实例必须在**每一个** actor 的列表里至少出现一次，
    // 否则副本之间必然不同步，`all_replicas_equal` 会失败 —— 那是数据错误，不是内核问题。
    for instance_id in op_ids.keys() {
        for actor in &actors {
            let seen = delivery
                .get(actor)
                .map(|list| list.iter().any(|id| id == instance_id))
                .unwrap_or(false);
            if !seen {
                return Err(schema_err(format!(
                    "{id} 的 delivery.{actor} 缺少 step 实例 {instance_id:?}（README §1.1 第 3 条）"
                )));
            }
        }
    }

    // --- reconnect 信息性校验 --------------------------------------------
    if let Some(reconnect) = root.get("reconnect") {
        let actor = need_str(reconnect, "actor", "reconnect")?;
        if !actors.contains(&actor) {
            return Err(schema_err(format!(
                "{id} 的 reconnect.actor 不在 actors 里"
            )));
        }
        for key in ["held_steps", "merged_steps"] {
            let list = need(reconnect, key, "reconnect")?
                .as_array()
                .ok_or_else(|| schema_err(format!("{id} 的 reconnect.{key} 必须是数组")))?;
            for item in list {
                let raw = item
                    .as_str()
                    .ok_or_else(|| schema_err(format!("reconnect.{key} 元素必须是字符串")))?;
                let base = raw.strip_suffix("#*").unwrap_or(raw);
                let ids = step_instances.get(base).ok_or_else(|| {
                    schema_err(format!(
                        "{id} 的 reconnect.{key} 引用不存在的 step {base:?}"
                    ))
                })?;
                // 约束：必须是**该 actor 的、且 connection 为 offline 的** step。
                for instance_id in ids {
                    let instance = instances
                        .iter()
                        .find(|s| &s.id == instance_id)
                        .ok_or_else(|| schema_err(format!("内部错误：实例 {instance_id} 丢失")))?;
                    if instance.actor != actor || !instance.offline {
                        return Err(schema_err(format!(
                            "{id} 的 reconnect.{key} 引用的 {instance_id:?} 不是 \
                             actor={actor} 的 offline step（README §1.4）"
                        )));
                    }
                }
            }
        }
    }

    // --- expect -----------------------------------------------------------
    let expect = need(&root, "expect", "顶层")?;
    let converged = need(expect, "converged", "expect")?
        .as_bool()
        .ok_or_else(|| schema_err(format!("{id} 的 expect.converged 必须是 bool")))?;
    if !converged {
        return Err(schema_err(format!(
            "{id} 的 expect.converged 必须为 true（README §1.1）"
        )));
    }
    let mut final_order = BTreeMap::new();
    if let Some(order) = expect.get("final_order") {
        let Json::Object(fields) = order else {
            return Err(schema_err(format!("{id} 的 expect.final_order 必须是对象")));
        };
        for (track_id, list) in fields {
            let ids: Vec<String> = list
                .as_array()
                .ok_or_else(|| schema_err(format!("{id} 的 final_order.{track_id} 必须是数组")))?
                .iter()
                .map(|v| {
                    v.as_str().map(str::to_string).ok_or_else(|| {
                        schema_err(format!("final_order.{track_id} 元素必须是字符串"))
                    })
                })
                .collect::<Result<_, _>>()?;
            final_order.insert(track_id.clone(), ids);
        }
    }

    let mut expectations = Vec::new();
    for (ei, raw) in need(expect, "assertions", "expect")?
        .as_array()
        .ok_or_else(|| schema_err(format!("{id} 的 expect.assertions 必须是数组")))?
        .iter()
        .enumerate()
    {
        let ctx = format!("expect.assertions[{ei}]");
        let path = need_str(raw, "path", &ctx)?;
        let actor = optional_id(raw, "actor")?;
        if let Some(a) = &actor {
            if !actors.contains(a) {
                return Err(schema_err(format!(
                    "{id} 的 {ctx} actor {a:?} 不在 actors 列表里"
                )));
            }
        }
        let operators: Vec<&str> = ["eq", "ne", "in", "same_as", "gte", "lte"]
            .into_iter()
            .filter(|k| raw.get(k).is_some())
            .collect();
        if operators.len() != 1 {
            return Err(schema_err(format!(
                "{id} 的 {ctx} 必须恰好给一个判定操作符（eq/ne/in/same_as/gte/lte），实际 {:?}",
                operators
            )));
        }
        let op = match operators.first().copied().unwrap_or("eq") {
            "eq" => ExpectOp::Eq(need(raw, "eq", &ctx)?.clone()),
            "ne" => ExpectOp::Ne(need(raw, "ne", &ctx)?.clone()),
            "in" => {
                let value = need(raw, "in", &ctx)?;
                if value.as_array().is_none() {
                    return Err(schema_err(format!("{id} 的 {ctx}.in 必须是数组")));
                }
                ExpectOp::In(value.clone())
            }
            "same_as" => ExpectOp::SameAs(need_str(raw, "same_as", &ctx)?),
            "gte" => ExpectOp::Gte(
                need(raw, "gte", &ctx)?
                    .as_i64()
                    .ok_or_else(|| schema_err(format!("{id} 的 {ctx}.gte 必须是整数")))?,
            ),
            "lte" => ExpectOp::Lte(
                need(raw, "lte", &ctx)?
                    .as_i64()
                    .ok_or_else(|| schema_err(format!("{id} 的 {ctx}.lte 必须是整数")))?,
            ),
            other => return Err(schema_err(format!("未知操作符 {other:?}"))),
        };
        expectations.push(Expectation {
            raw: format!("{raw:?}"),
            actor,
            path,
            op,
        });
    }
    if expectations.is_empty() {
        return Err(schema_err(format!("{id} 的 expect.assertions 不能为空")));
    }

    Ok(Case {
        id,
        path: rel_path.to_string(),
        title: need_str(&root, "title", "顶层")?,
        actors,
        timeline,
        instances,
        delivery,
        expectations,
        final_order,
        converged,
        initial_ops,
    })
}

/// 初始片段的 actor（README §2.5）。与 `apply::BOOTSTRAP_ACTOR` 是**不同**的角色：
/// 引导 op 是"每端自己生成的轨道结构"，初始片段是"用例给的起始内容"。
pub const INIT_ACTOR: &str = "__init__";

/// 初始**轨道** op 的 `seq`：与初始片段 op 的 `seq` 共用 `__init__` actor 的号码空间，
/// 因此必须错开 —— 否则"建轨 op"与"插片段 op"会撞同一个幂等键 `(actor, seq)`，
/// 后者会被判 `Duplicate` 静默丢掉（那正是"测试在骗自己"的典型形态）。
fn track_seq(index: u32) -> u64 {
    u64::from(index).saturating_add(1_000_000)
}

/// 解析一个 op；同时返回 `undo` 需要的 step 引用（延后解析）。
fn op_of(
    value: &Json,
    ctx: &str,
    actor: &str,
    lamport: u64,
    seq: u64,
    room: &str,
    instance_no: u64,
) -> Result<(Op, Option<Vec<String>>), CaseError> {
    let kind = need_str(value, "kind", ctx)?;
    let op_id = OpId::new(LogicalClock::new(lamport, actor, seq));
    // `${i}` 占位符只在字符串字段里替换（README §1.3）。
    let subst = |s: String| s.replace("${i}", &instance_no.to_string());

    let mut undo_refs: Option<Vec<String>> = None;
    let operation = match kind.as_str() {
        "insert_clip" => {
            let clip_json = need(value, "clip", ctx)?;
            let mut clip = clip_of(clip_json, &format!("{ctx}.clip"))?;
            clip.clip_id = subst(clip.clip_id);
            clip.track_id = subst(clip.track_id);
            clip.asset_id = subst(clip.asset_id);
            let anchor = Anchor {
                clip_id: clip.anchor.clip_id.as_deref().map(|s| subst(s.to_string())),
                before: clip.anchor.before,
                fallback_anchor: clip
                    .anchor
                    .fallback_anchor
                    .as_deref()
                    .map(|s| subst(s.to_string())),
            };
            let policy = delete_policy_of(
                &need_str(value, "on_anchor_deleted", ctx)?,
                &format!("{ctx}.on_anchor_deleted"),
            )?;
            Operation::InsertClip(Box::new(InsertClipOp {
                clip,
                anchor,
                on_anchor_deleted: policy,
            }))
        }
        "move_clip" => Operation::MoveClip(Box::new(MoveClipOp {
            clip_id: subst(need_str(value, "clip_id", ctx)?),
            to_track_id: subst(need_str(value, "to_track_id", ctx)?),
            to_anchor: {
                let raw = anchor_of(need(value, "to_anchor", ctx)?, &format!("{ctx}.to_anchor"))?;
                Anchor {
                    clip_id: raw.clip_id.as_deref().map(|s| subst(s.to_string())),
                    before: raw.before,
                    fallback_anchor: raw.fallback_anchor.as_deref().map(|s| subst(s.to_string())),
                }
            },
            to_start: rational_of(need(value, "to_start", ctx)?, &format!("{ctx}.to_start"))?,
            keep_linkage: need(value, "keep_linkage", ctx)?
                .as_bool()
                .ok_or_else(|| schema_err(format!("{ctx}.keep_linkage 必须是 bool")))?,
        })),
        "trim_clip" => Operation::TrimClip(TrimClipOp {
            clip_id: subst(need_str(value, "clip_id", ctx)?),
            new_source_in: rational_of(
                need(value, "new_source_in", ctx)?,
                &format!("{ctx}.new_source_in"),
            )?,
            new_source_out: rational_of(
                need(value, "new_source_out", ctx)?,
                &format!("{ctx}.new_source_out"),
            )?,
            ripple: need(value, "ripple", ctx)?
                .as_bool()
                .ok_or_else(|| schema_err(format!("{ctx}.ripple 必须是 bool")))?,
        }),
        "delete_clip" => Operation::DeleteClip(DeleteClipOp {
            clip_id: subst(need_str(value, "clip_id", ctx)?),
            policy: delete_policy_of(&need_str(value, "policy", ctx)?, &format!("{ctx}.policy"))?,
            recycle_window_ms: need_u64(value, "recycle_window_ms", ctx)?,
        }),
        "set_property" => {
            let target_id = subst(need_str(value, "target_id", ctx)?);
            let key = need_str(value, "key", ctx)?;
            // 先替换 `${i}` **再**当 JSON 解析：占位符可能出现在值内部
            // （`"\"take-${i}\""` → `"\"take-7\""`），而 README §1.3 说"op 内所有字符串
            // 字段里的占位符"都要替换 —— 漏掉嵌套的这一层，100 次离线写会全部写同一个值，
            // "最后一次写入生效"就变成一句空话（实测正是这样被抓出来的）。
            let raw_value = subst(need_str(value, "value_json", ctx)?);
            let parsed: PropertyValue = serde_json::from_str(&raw_value).map_err(|e| {
                schema_err(format!(
                    "{ctx}.value_json 不是合法 JSON 字面量：{raw_value:?}（{e}）"
                ))
            })?;
            Operation::SetProperty(SetPropertyOp {
                target_id,
                key,
                value: parsed,
            })
        }
        "set_track" => Operation::SetTrack(SetTrackOp {
            track: track_of(need(value, "track", ctx)?, &format!("{ctx}.track"))?,
        }),
        "undo" => {
            let undo_actor = need_str(value, "actor", ctx)?;
            // ⚠️ 这里**故意不校验** `undo_actor == step.actor`。
            //
            // 早先的加载器把"替别人撤销"当 schema 错误拒掉了。那看起来更严格，
            // 实际上把一个**必须被验证的内核行为**挡在门外：手册 WS1-05 定死
            // "撤销只能作用于本人的操作"，而这条纪律只有在构造出"替别人撤销"的 op 时
            // 才验证得了 —— 内核必须**拒绝它并产出可见修复** `undo_actor_mismatch`，
            // 而不是让加载器提前报"用例写错了"。
            //
            // 加载器该管的是**数据形状**（字段在不在、类型对不对），不是**语义裁决**。
            // 语义裁决属于内核，而门禁的价值就在于让它真的跑一遍。
            let _ = &undo_actor;
            let refs: Vec<String> = need(value, "undone_op_ids", ctx)?
                .as_array()
                .ok_or_else(|| schema_err(format!("{ctx}.undone_op_ids 必须是数组")))?
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| schema_err(format!("{ctx}.undone_op_ids 元素必须是字符串")))
                })
                .collect::<Result<_, _>>()?;
            let redo = need(value, "redo", ctx)?
                .as_bool()
                .ok_or_else(|| schema_err(format!("{ctx}.redo 必须是 bool")))?;
            undo_refs = Some(refs);
            Operation::Undo(UndoOp {
                actor: undo_actor,
                undone_op_ids: Vec::new(),
                redo,
            })
        }
        other => {
            return Err(schema_err(format!(
                "{ctx}.kind 未知：{other:?}（README §1.2 的七种之一）"
            )))
        }
    };

    Ok((
        envelope(op_id, room, env!("CARGO_PKG_VERSION"), operation),
        undo_refs,
    ))
}

// ---------------------------------------------------------------------------
// 回放
// ---------------------------------------------------------------------------

/// 一个副本的运行统计。
#[derive(Clone, Debug, Default)]
pub struct ReplicaStats {
    /// 去重后真正生效的 op 数（`OpStatus::Applied`）。
    pub applied_ops: u64,
    /// 收到但被判幂等的投递次数。
    pub duplicates_skipped: u64,
    /// 被暂缓（目标还不存在，会重试）的投递次数。
    pub deferred: u64,
    /// 被**终局拒绝**（重试也不会成立，例如替别人撤销、工程级属性写入）的投递次数。
    ///
    /// 与 `deferred` 分开的理由是 G-56 的核心：两者在客户端侧都表现为"没生效"，
    /// 但一类**会**随时间解决、另一类**不会**。混在一起就无法断言"这条 op 没有被
    /// 扔进那个永远推不动的队列里"，而那正是这条判据要守的东西。
    pub refused: u64,
    /// 收到过的 wall clock 最大值（仅记录）。
    pub wall_clock_seen_ms: u64,
    /// 每个 step 实例的处置（诊断用；也用于"重复投递的第二次必须是 Duplicate"这类结构性检查）。
    pub outcomes: BTreeMap<String, OpStatus>,
    /// **本副本在 op 生效当时**解析到的锚点：`clip_id → 解析结果`。
    ///
    /// # 为什么不能"事后重算"
    ///
    /// 回收窗口按**逻辑时钟上界**开合，而逻辑时钟只会前进 —— 事后重算永远得到
    /// "窗口已关"。用例 S0-07 正是用这一点守语义的：`cNew` 在窗口内插入（via `recycle`），
    /// `cLate` 在窗口关闭后插入（via `fallback`）；**同一份数据、同一个终态**，
    /// 区别只在"插入那一刻窗口开着没有"。事后重算会把两者都算成 `fallback`，
    /// 于是那条断言失去意义 —— 这是驱动设计里最容易做错的一步。
    pub anchor_trace: BTreeMap<String, draftlink_model::AnnotatedAnchor>,
}

/// 回放结果：每个 actor 一个副本 + 一个服务端副本。
#[derive(Clone, Debug)]
pub struct Replay {
    /// 副本（含服务端），键是 actor 名或 [`SERVER_REPLICA`]。
    pub stores: BTreeMap<String, TimelineStore>,
    /// 每个副本的统计。
    pub stats: BTreeMap<String, ReplicaStats>,
    /// 每个 actor 的客户端会话（意图/离线计数在这里；服务端没有会话）。
    pub sessions: BTreeMap<String, ClientSession>,
}
/// 服务端副本的名字（`all_replicas_equal` 与全局断言的口径）。
pub const SERVER_REPLICA: &str = "@server";

impl Replay {
    /// 副本名集合（actors + 服务端），有序。
    #[must_use]
    pub fn replica_names(&self) -> Vec<String> {
        self.stores.keys().cloned().collect()
    }

    /// 状态指纹是否全部相等（`all_replicas_equal` 的实现）。
    #[must_use]
    pub fn all_equal(&self) -> bool {
        let mut it = self.stores.values().map(TimelineStore::state_fingerprint);
        match it.next() {
            None => true,
            Some(first) => it.all(|f| f == first),
        }
    }

    /// 各副本指纹不一致时的诊断文本（`all_replicas_equal` 失败时用）。
    #[must_use]
    pub fn fingerprint_diff(&self) -> String {
        let mut out = String::new();
        for (name, store) in &self.stores {
            out.push_str(&format!("  [{name}]\n"));
            for line in store.state_fingerprint().lines() {
                out.push_str(&format!("    {line}\n"));
            }
        }
        out
    }

    /// **世界口径**的生效 op 数：至少在一个副本上被真正应用过的 step 实例数（去重后的并集）。
    ///
    /// 为什么不直接取某一副本的计数：`OpStatus::Applied` 是"该副本这次投递生效了"，
    /// 而"并发移动同一片段"这类用例里败者不会在**任何**副本上生效（LWW 丢弃是正确行为），
    /// 因此逐副本计数天然不等。按语义，`applied_ops` 问的是"这组 op 里有多少条真的生效了"，
    /// 那是**去重并集**。逐副本口径保留在 `applied_ops.<actor>` 上，便于诊断。
    #[must_use]
    pub fn applied_ops_union(&self) -> u64 {
        let mut applied: BTreeSet<&str> = BTreeSet::new();
        for stat in self.stats.values() {
            for (instance, status) in &stat.outcomes {
                if *status == OpStatus::Applied {
                    applied.insert(instance.as_str());
                }
            }
        }
        u64::try_from(applied.len()).unwrap_or(u64::MAX)
    }
}

/// 回放一个用例：建初始时间线 → 按 `delivery` 投递 → 跑服务端合并。
///
/// 服务端口径：把**全部**实例各投一次（服务端必须接受任意到达顺序，
/// 因此这里用 step 展开顺序即可），代表"世界真相"。
pub fn replay(case: &Case) -> Result<Replay, CaseError> {
    let mut stores: BTreeMap<String, TimelineStore> = BTreeMap::new();
    let mut stats: BTreeMap<String, ReplicaStats> = BTreeMap::new();
    let mut sessions: BTreeMap<String, ClientSession> = BTreeMap::new();

    for actor in &case.actors {
        let mut session = ClientSession::new(
            format!("room-{}", case.id),
            actor,
            case.timeline.project.clone(),
        );
        // 起始时间线对每个副本都是"已确认状态"的一部分。
        for op in &case.initial_ops {
            let _ = session.apply_remote(op);
        }
        stores.insert(actor.clone(), session.confirmed.clone());
        sessions.insert(actor.clone(), session);
        stats.insert(actor.clone(), ReplicaStats::default());
    }
    // ---------------------------------------------------------------------
    // 服务端：**走真实的 `ClientRoom::push`**（G-57 的修法）
    // ---------------------------------------------------------------------
    //
    // # 为什么不能用裸 `TimelineStore` 代表服务端
    //
    // "接受哪些 op / 拒绝哪些 / 幂等怎么回"这套**裁决与回执策略**住在
    // `ClientRoom::push` 里 —— 而它正是 B-44 的藏身处。用一个裸 store 直接 `apply`，
    // 等于把这一整层排除在 L3 的覆盖面之外；更糟的是它让
    // `pending_intents` / `acked_intents` / `rejected_intents` 这三条断言
    // 变成"夹具照单全收"的读数（旧版本在客户端侧把队列里的**全部**意图一次性
    // `acknowledge`，根本不问服务端接受了什么）。
    //
    // 现在的顺序是：**服务端先按 step 展开顺序逐条 `push` → 客户端再只确认
    // 服务端真的接受了的那些**。于是"服务端裁决"真的进了 L3 的判定里。
    let room_id = format!("room-{}", case.id);
    let mut server_room = ClientRoom::new(room_id.clone(), case.timeline.project.clone());
    stats.insert(SERVER_REPLICA.to_string(), ReplicaStats::default());

    // 初始时间线也必须**走 op** 进权威副本 —— "op 是唯一修改入口"对初始状态同样成立
    //（绕过它会让服务端的 `seen` 与状态脱节，而那正是"重投一次就多一份"的经典成因）。
    {
        let actor = case
            .initial_ops
            .first()
            .map(|op| op.actor().to_string())
            .unwrap_or_else(|| "bootstrap".to_string());
        let _ = server_room
            .push(&PushOpsRequest {
                room_id: room_id.clone(),
                actor,
                ops: case.initial_ops.clone(),
            })
            .map_err(|e| schema_err(format!("服务端装载初始时间线失败：{e}")))?;
    }

    // 逐条投递全部实例（每条一次 `push`：真实链路上 op 就是逐条到达的），
    // **并重试到不动点**。
    //
    // # 为什么必须"看响应"而不是"看 `seen`"
    //
    // 客户端能观察到的事实只有一件：**服务端回复了哪些 opId 为已接受**
    // （`PushOpsResponse.accepted`）。用 `store.seen` 当判据是错的 —— `seen` 只表示
    // "服务端就这条 op 表决过"，而"是否把表决结果告诉客户端"是另一件事：
    // B-44 的第一版实现里，效果幂等的 op **在 `seen` 里却不在 `accepted` 里**，
    // 客户端因此永远清不空待确认队列。判据必须落在客户端能观察到的那一侧。
    //
    // # 为什么必须重试
    //
    // 真实客户端会反复推送仍未确认的 op（`flush_to` 每次回声后都会再推一遍）。
    // 只看第一次投递的结果，会把"先暂缓、依赖补上后重放成功"误判成"被拒绝"
    //（S1-05 正是这个形态）。因此：反复推，直到某一轮**没有任何新的接受**为止 ——
    // 那时仍未接受的 op，就是"客户端会一直重试、而服务端一直不接受"的那一类。
    let mut accepted_keys: BTreeSet<OpKey> = BTreeSet::new();
    // 服务端**真的把效果落进状态**的那些 op（`OpStatus::Applied`）。
    //
    // 这才是客户端 `pull` / `join` 能拿到的集合 —— `ClientRoom::pull` 只补发
    // `Applied`（正确：对状态无贡献的 op 传过去只会让接收端多做一次幂等判定）。
    // 它与 `accepted_keys` **不是**同一个集合，而这个区别恰好是 B-44 的形状：
    // 一条 op 可以被"接受"（客户端据此清掉待确认）却不"生效"（对状态无贡献）。
    let mut served_keys: BTreeSet<OpKey> = BTreeSet::new();
    // 服务端**首轮就判为 Rejected** 的那些实例：它们**必须**带回一条修复项
    //（「拒绝必须可见」，§1.2）。这不是判据本身，而是内核不变量在驱动侧的检查点 ——
    // 少了它，"被拒绝却没有原因"这件事会伪装成"夹具没找到原因"。
    let mut must_have_notice: BTreeSet<OpKey> = BTreeSet::new();
    let mut server_repairs: Vec<draftlink_model::RepairNotice> = Vec::new();
    {
        let stat = stats
            .get_mut(SERVER_REPLICA)
            .ok_or_else(|| schema_err("内部错误：服务端统计未建立"))?;
        let mut outstanding: Vec<usize> = (0..case.instances.len()).collect();
        for round in 0..=SERVER_RETRY_ROUNDS {
            let attempted = outstanding.len();
            let mut next: Vec<usize> = Vec::new();
            for index in outstanding {
                let Some(instance) = case.instances.get(index) else {
                    continue;
                };
                let outcome = server_room
                    .push(&PushOpsRequest {
                        room_id: room_id.clone(),
                        actor: instance.actor.clone(),
                        ops: vec![instance.op.clone()],
                    })
                    .map_err(|e| schema_err(format!("服务端推送失败：{e}")))?;
                let key = instance.op.key();
                let accepted_now = outcome
                    .response
                    .accepted
                    .iter()
                    .any(|id| id == &instance.op.id);
                if accepted_now {
                    accepted_keys.insert(key.clone());
                }
                let status = outcome
                    .statuses
                    .get(&key)
                    .copied()
                    .unwrap_or(OpStatus::Rejected);
                if status == OpStatus::Applied {
                    stat.applied_ops = stat.applied_ops.saturating_add(1);
                    served_keys.insert(key.clone());
                    record_anchor_trace(stat, &server_room.store.timeline, &instance.op);
                }
                if round == 0 {
                    // 首轮处置是这条实例的**到达处置**（诊断口径），保持原样。
                    stat.outcomes.insert(instance.id.clone(), status);
                    // 服务端的三种"没生效"也必须分开记账：`duplicates_skipped` 的语义是
                    // "该副本**收到**但被判幂等的投递次数"，服务端同样收到并裁决。
                    // 只记首轮 —— 重试是同一个夹具在模拟客户端的重推，不是新的投递。
                    if status == OpStatus::Duplicate {
                        stat.duplicates_skipped = stat.duplicates_skipped.saturating_add(1);
                    }
                    if status == OpStatus::Rejected {
                        stat.deferred = stat.deferred.saturating_add(1);
                        must_have_notice.insert(key.clone());
                    }
                    if status == OpStatus::Refused {
                        stat.refused = stat.refused.saturating_add(1);
                        must_have_notice.insert(key.clone());
                    }
                } else if status == OpStatus::Applied {
                    // 重试之后真的生效了：把首轮的"被暂缓"升级成"生效" ——
                    // 服务端确实应用了它，只是晚了一步。
                    stat.outcomes.insert(instance.id.clone(), OpStatus::Applied);
                }
                server_repairs.extend(outcome.response.repairs);
                if !accepted_now {
                    next.push(index);
                }
            }
            // 一轮下来**没有任何新的接受** ⇒ 剩下的永远不会被接受
            //（服务端已经拿到了全部 op，重试只是重复同样的表决）。
            if next.len() == attempted {
                break;
            }
            outstanding = next;
        }
    }
    let _ = server_room.store.drain_deferred();

    stores.insert(SERVER_REPLICA.to_string(), server_room.store.clone());

    let by_id: BTreeMap<&str, &StepInstance> =
        case.instances.iter().map(|s| (s.id.as_str(), s)).collect();

    for actor in &case.actors {
        let order = case.delivery.get(actor).cloned().unwrap_or_default();
        let connectivity = step_connectivity(case, actor);
        let Some(stat) = stats.get_mut(actor) else {
            return Err(schema_err(format!("内部错误：统计 {actor} 未建立")));
        };
        let Some(session) = sessions.get_mut(actor) else {
            return Err(schema_err(format!("内部错误：会话 {actor} 未建立")));
        };
        for instance_id in &order {
            let instance = by_id.get(instance_id.as_str()).ok_or_else(|| {
                schema_err(format!(
                    "{} 的 delivery 引用了未知实例 {instance_id}",
                    case.id
                ))
            })?;
            // 本地创建的 op（`actor == 本副本`）走**乐观意图**路径：
            // 先记来源（在线/离线），状态照旧逐条回放。
            // 远端 op 走"服务端回声"路径：直接并入已确认状态。
            //
            // ⚠️ **本人的 op 不走 `apply_remote`**（G-57 的后半，本轮修好）。
            // `ClientSession::apply_remote` 的语义是"服务端已确认"：它会**无条件**
            // 把该 op 从待确认队列里摘掉并记一笔 `acked`。于是本地编辑自己把自己
            // 确认了（B-24 的同一条纪律），`pending_intents` 恒为 0 —— 无论服务端
            // 回复了什么，`S2-06`（LWW 败者）与 B-44 那一类缺陷在 L3 里都看不出来。
            //
            // 现在把两件事**分开**：
            // - **状态回放**：`session.confirmed.apply(..)` —— 与远端 op 走同一条
            //   内核路径、按 `delivery` 给的到达顺序，这是 L3 判"收敛与到达顺序无关"
            //   的基础（少一次回放，那条判据就失去意义）；
            // - **意图记账**：只认服务端的**回复**（下面那段 partition）。
            let status = if instance.actor == *actor {
                let offline = connectivity
                    .get(instance_id.as_str())
                    .copied()
                    .unwrap_or(instance.offline);
                session.set_connected(!offline);
                session.queue(instance.op.clone());
                session.confirmed.apply(&instance.op).status
            } else {
                session.apply_remote(&instance.op).status
            };
            match status {
                OpStatus::Applied => stat.applied_ops = stat.applied_ops.saturating_add(1),
                OpStatus::Duplicate => {
                    stat.duplicates_skipped = stat.duplicates_skipped.saturating_add(1);
                }
                OpStatus::Rejected => stat.deferred = stat.deferred.saturating_add(1),
                OpStatus::Refused => stat.refused = stat.refused.saturating_add(1),
            }
            stat.outcomes.insert(instance_id.clone(), status);
            if let Some(ms) = instance.wall_clock_ms {
                stat.wall_clock_seen_ms = stat.wall_clock_seen_ms.max(ms);
            }
            // 插入生效**当场**记下该片段解析到的锚点（见 `ReplicaStats::anchor_trace`）。
            // 必须在 apply 之后、下一条 op 之前取：回收窗口只会关闭，事后取不到。
            if status == OpStatus::Applied {
                if let Operation::InsertClip(ins) = &instance.op.kind {
                    let clip_id = ins.clip.clip_id.clone();
                    for (id, info) in draftlink_model::resolve_track_anchors(
                        &session.confirmed.timeline,
                        &ins.clip.track_id,
                    ) {
                        if id == clip_id {
                            stat.anchor_trace.insert(id, info);
                        }
                    }
                }
            }
        }
        // 交付列表跑完后，回到在线状态
        //（真实客户端在"重连"后才推送；用例的 `delivery` 是到达顺序，不是推送时机）。
        session.set_connected(true);
        // **服务端确认（G-57 修正）：只确认服务端真的接受了的那些意图。**
        //
        // 旧版本在这里把队列里的**全部**意图一次性 `acknowledge`（注释写的是
        // "服务端在 `stores` 里同步应用"）—— 于是 `pending_intents` /
        // `acked_intents` / `rejected_intents` 测的是夹具的照单全收，
        // 而不是服务端的裁决。B-44 正好住在被漏掉的那一层里。
        //
        // 现在：被接受的 → 从 pending 摘掉；服务端**没有**接受的 → **留在 pending**
        // 并记一条**服务端给出的**拒绝原因（"暂缓"不是"送达"，但它确实还没被接受）。
        let (accepted_ops, refused_ops): (Vec<Op>, Vec<Op>) = session
            .pending_ops()
            .into_iter()
            .partition(|op| accepted_keys.contains(&op.key()));
        if !accepted_ops.is_empty() {
            let accepted_ids: Vec<OpId> = accepted_ops.iter().map(|op| op.id.clone()).collect();
            session.acknowledge(&accepted_ids);
        }
        for op in refused_ops {
            let notice = server_repairs
                .iter()
                .find(|notice| notice.op_id == op.id)
                .cloned();
            match notice {
                Some(notice) => {
                    // 真被拒绝了（内核给了原因）⇒ 移出待确认队列并记下可见原因。
                    // 走会话的**唯一**拒绝记账路径。
                    let _ = session.refuse_intent(&op, notice);
                }
                None => {
                    // **没有原因**：服务端既没接受、也没说为什么。
                    //
                    // 这正是 B-44 的症状，而它在客户端侧的表现就是**留在待确认队列里**
                    //（客户端只能重试；"没被接受"与"还没送到"它分不出来）。
                    // 因此这里**故意什么都不做** —— 让 `pending_intents` 如实报出来。
                    //
                    // 唯一的例外是"内核明明判了 Rejected 却没给原因"：那是
                    // 「拒绝必须可见」被破坏，属于缺陷而不是待确认状态。
                    if must_have_notice.contains(&op.key()) {
                        return Err(schema_err(format!(
                            "服务端把 {actor} 的 op（{} seq {}）判为 Rejected，\
                             却没有给出任何修复项 —— 「拒绝必须可见」（§1.2）被破坏",
                            op.id.clock.actor, op.id.clock.seq
                        )));
                    }
                }
            }
        }
        // 补回服务端上那些本副本尚未见到的 op（"只补发缺失"）。
        //
        // ⚠️ **只能补"服务端真的生效过"的那些**（`served_keys`）。早先这里是
        // "全部实例里本副本没见过的"，于是它会把一条**服务端从未回复已接受**的 op
        // 也塞进已确认状态 —— 那既不是真实链路的行为（`pull` 只补发 `Applied`），
        // 又恰好会**掩盖 B-44**：败者的意图明明没被确认，却被这一步顺手塞进了
        // `seen`（顺带把它从待确认队列里摘掉），于是"零阻塞"看起来是成立的。
        let server_ops: Vec<Op> = case
            .instances
            .iter()
            .filter(|instance| served_keys.contains(&instance.op.key()))
            .map(|instance| instance.op.clone())
            .filter(|op| !session.confirmed.seen.contains(&op.key()))
            .collect();
        for op in &server_ops {
            let _ = session.apply_remote(op);
        }
        stores.insert(actor.clone(), session.confirmed.clone());
    }

    Ok(Replay {
        stores,
        stats,
        sessions,
    })
}

/// 服务端副本的重试轮数上限。
///
/// 真实客户端会反复推送未确认的 op，因此"服务端最终接受了吗"必须用重试之后的结果判定。
/// 上限只是防御性的：**一轮没有新的接受即停止**（那时剩下的永远不会被接受），
/// 正常情况下一两轮就收敛。
const SERVER_RETRY_ROUNDS: usize = 8;

/// 插入生效**当场**记下该片段解析到的锚点（`ReplicaStats::anchor_trace`）。
///
/// 必须在 apply 之后、下一条 op 之前取：回收窗口只会关闭，事后取不到。
fn record_anchor_trace(stat: &mut ReplicaStats, timeline: &draftlink_model::Timeline, op: &Op) {
    if let Operation::InsertClip(ins) = &op.kind {
        let clip_id = ins.clip.clip_id.clone();
        for (id, info) in draftlink_model::resolve_track_anchors(timeline, &ins.clip.track_id) {
            if id == clip_id {
                stat.anchor_trace.insert(id, info);
            }
        }
    }
}

/// 每个 step 实例在该副本上的**连接状态**（`connection` 字段的落点）。
///
/// 返回 `实例 id → 是否离线`。`repeat` 展开后的每个实例都继承其 step 的
/// `connection`，因此这里按 `base_id` 查即可。
fn step_connectivity(case: &Case, actor: &str) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    for instance in &case.instances {
        if instance.actor == actor {
            out.insert(instance.id.clone(), instance.offline);
        }
    }
    out
}

/// 初始片段对应的 op 列表（README §2.5 的 OpId 规则）。
///
/// **顺序即 `clips` 数组顺序** —— 用例文件里初始片段的先后由数组下标决定，
/// 所以这里必须按数组顺序遍历，不能按 `BTreeMap` 的字典序重建（那会改变
/// "初始片段之间谁先谁后"这个用户可见的顺序）。
///
/// 输入是"已应用过初始 op 的时间线"：`order_clock` 里已经存着当初的 OpId，
/// 直接复用可以保证"加载时"与"回放时"的定序身份逐位相同。
fn initial_ops_of(timeline: &draftlink_model::Timeline, room: &str) -> Vec<Op> {
    let mut with_clock: Vec<(u64, &Clip)> = timeline
        .clips
        .values()
        .filter_map(|clip| clip.order_clock.as_ref().map(|c| (c.seq, clip)))
        .collect();
    with_clock.sort_by_key(|(seq, _)| *seq);
    with_clock
        .into_iter()
        .map(|(seq, clip)| {
            envelope(
                OpId::new(LogicalClock::new(0, INIT_ACTOR, seq)),
                room,
                env!("CARGO_PKG_VERSION"),
                Operation::InsertClip(Box::new(InsertClipOp {
                    anchor: clip.anchor.clone(),
                    clip: clip.clone(),
                    on_anchor_deleted: DeletePolicy::Recycle,
                })),
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 断言判定
// ---------------------------------------------------------------------------

/// `path` 求值结果。
#[derive(Clone, Debug, PartialEq)]
pub enum PathValue {
    /// 求值成功。
    Value(Json),
    /// 判定表里**没有这个形状**的 path。
    ///
    /// 它与 [`Self::BadPath`] 的分工要说清楚：
    /// - `BadPath`：path 形状**在**判定表里，但引用的对象不存在（用例写错了，或该片段
    ///   在当前状态确实不存在）；
    /// - `Unsupported`：path 形状**不在**判定表里（驱动还没实现这条路）。
    ///
    /// 分开的意义：前者要去改用例，后者要去补驱动。把后者报成前者会让"驱动缺能力"
    /// 伪装成"用例笔误" —— 那正是这套驱动要避免的隐身方式。
    Unsupported(&'static str),
    /// 路径本身不合法（用例写错）。
    BadPath,
}

/// 判定期间需要跨副本对比的口径。
pub struct Judge<'a> {
    /// 回放结果（各副本 + 服务端）。
    pub replay: &'a Replay,
}

impl Judge<'_> {
    fn store(&self, actor: Option<&str>) -> Option<&TimelineStore> {
        match actor {
            Some(a) => self.replay.stores.get(a),
            None => self.replay.stores.get(SERVER_REPLICA),
        }
    }

    fn stat(&self, actor: Option<&str>) -> Option<&ReplicaStats> {
        match actor {
            Some(a) => self.replay.stats.get(a),
            None => self.replay.stats.get(SERVER_REPLICA),
        }
    }

    /// 该副本上全部修复项（`repairs.*` 断言的取值来源）。
    ///
    /// 客户端口径取**已确认状态**的修复记录，而不是合成视图的 —— 因为
    /// "修复是谁产生的"这件事必须有唯一归属；合成视图会叠加未确认意图的修复，
    /// 那会让"服务端确认过几条修复"这个数字随本地未提交编辑而抖动。
    fn repairs(&self, actor: Option<&str>) -> Vec<draftlink_model::RepairNotice> {
        match actor {
            Some(name) => self
                .replay
                .sessions
                .get(name)
                .map(|session| session.confirmed.repairs.clone())
                .unwrap_or_default(),
            None => self
                .replay
                .stores
                .get(SERVER_REPLICA)
                .map(|store| store.repairs.clone())
                .unwrap_or_default(),
        }
    }

    /// 求一个 path 的值（README §1.5 的判定表）。
    pub fn value(&self, actor: Option<&str>, path: &str) -> PathValue {
        // 全局口径 / 服务端口径的 path 与副本无关，先处理。
        match path {
            "all_replicas_equal" => {
                return PathValue::Value(Json::Bool(self.replay.all_equal()));
            }
            "pending_intents"
            | "acked_intents"
            | "rejected_intents"
            | "offline_ops_created"
            | "offline_ops_merged" => {
                // 这五项只有**客户端会话**才有；服务端口径下没有意义。
                let Some(name) = actor else {
                    return PathValue::BadPath;
                };
                let Some(session) = self.replay.sessions.get(name) else {
                    return PathValue::BadPath;
                };
                let stats = session.stats();
                let value = match path {
                    "pending_intents" => stats.pending,
                    "acked_intents" => stats.acked,
                    "rejected_intents" => stats.rejected,
                    "offline_ops_created" => stats.offline_ops_created,
                    _ => stats.offline_ops_merged,
                };
                return PathValue::Value(Json::Int(i64::try_from(value).unwrap_or(i64::MAX)));
            }
            // 修复可见化（§1.2）：用例要能断言"这条规则**确实**留下了记录"，
            // 而不只是"结果看起来对"。少了这一档，"修复静默发生"这类缺陷
            // 在 L3 里就测不出来 —— 而那正是最贵的一类。
            "repairs_total" => {
                return PathValue::Value(Json::Int(
                    i64::try_from(self.repairs(actor).len()).unwrap_or(i64::MAX),
                ));
            }
            _ if path.starts_with("repair.") => {
                let rule = &path["repair.".len()..];
                if rule.is_empty() || rule.contains('.') {
                    return PathValue::BadPath;
                }
                let count = self
                    .repairs(actor)
                    .iter()
                    .filter(|notice| notice.rule == rule)
                    .count();
                return PathValue::Value(Json::Int(i64::try_from(count).unwrap_or(i64::MAX)));
            }
            _ => {}
        }

        let Some(store) = self.store(actor) else {
            return PathValue::BadPath;
        };
        let timeline = &store.timeline;
        let parts: Vec<&str> = path.split('.').collect();

        match parts.as_slice() {
            ["applied_ops"] => PathValue::Value(Json::Int(
                i64::try_from(self.replay.applied_ops_union()).unwrap_or(i64::MAX),
            )),
            ["applied_ops", actor] => {
                self.replay
                    .stats
                    .get(*actor)
                    .map_or(PathValue::BadPath, |stat| {
                        PathValue::Value(Json::Int(
                            i64::try_from(stat.applied_ops).unwrap_or(i64::MAX),
                        ))
                    })
            }
            ["duplicates_skipped"] => self.stat(actor).map_or(PathValue::BadPath, |s| {
                PathValue::Value(Json::Int(
                    i64::try_from(s.duplicates_skipped).unwrap_or(i64::MAX),
                ))
            }),
            // 「没生效」的**两种**归宿必须能分开断言（G-56）：
            // `deferred_ops` 会随时间被解决，`refused_ops` **不会**。
            // 少了这两档，就没法写出"这条 op 没有被扔进那个永远推不动的队列"。
            ["deferred_ops"] => self.stat(actor).map_or(PathValue::BadPath, |s| {
                PathValue::Value(Json::Int(i64::try_from(s.deferred).unwrap_or(i64::MAX)))
            }),
            ["refused_ops"] => self.stat(actor).map_or(PathValue::BadPath, |s| {
                PathValue::Value(Json::Int(i64::try_from(s.refused).unwrap_or(i64::MAX)))
            }),
            ["wall_clock_seen_ms"] => self.stat(actor).map_or(PathValue::BadPath, |s| {
                PathValue::Value(Json::Int(
                    i64::try_from(s.wall_clock_seen_ms).unwrap_or(i64::MAX),
                ))
            }),
            ["version_vector", who, "lamport"] => {
                store
                    .observed
                    .get(*who)
                    .map_or(PathValue::Value(Json::Int(0)), |clock| {
                        PathValue::Value(Json::Int(
                            i64::try_from(clock.lamport).unwrap_or(i64::MAX),
                        ))
                    })
            }
            ["clip", clip_id, rest @ ..] => self.clip_path(timeline, clip_id, rest),
            // 派生位置与时长（ADR-0003：对外位置一律取派生结果，不读 `Clip.start`）。
            //
            // 这一档是**必需**的：时间型轨道上"位置是真相"，而波纹裁剪/重叠推后
            // 改变的是**派生落点**而不是用户意图的 `start`。若用例只能断言 `clip.*`，
            // 就没法验证"后续片段真的被顺移了" —— 而那正是这两条规则的全部意义。
            ["derived", clip_id, field] => {
                let track = track_of_clip(timeline, clip_id);
                let spans = timeline.derive_track(&track);
                let Some((_, span)) = spans.iter().find(|(id, _)| id == clip_id) else {
                    return PathValue::BadPath;
                };
                match *field {
                    "start" => PathValue::Value(rational_json(span.start)),
                    "duration" => PathValue::Value(rational_json(span.duration)),
                    _ => PathValue::Unsupported("derived.* 只支持 start / duration"),
                }
            }
            ["track", track_id, field] => self.track_path(timeline, track_id, field),
            ["order", track_id] => {
                let Some(track) = timeline.tracks.values().find(|t| &t.track_id == track_id) else {
                    return PathValue::BadPath;
                };
                let order: Vec<Json> = timeline
                    .ordered_clips(track_id, track.kind)
                    .into_iter()
                    .map(|c| Json::Str(c.clip_id.clone()))
                    .collect();
                PathValue::Value(Json::Array(order))
            }
            ["resolved", clip_id, field] => {
                // 优先读**插入当时**记下的解析结果（`anchor_trace`）：回收窗口只会关闭，
                // 事后重算永远得到"窗口已关"，`recycle` 这一档就再也测不出来了。
                // 只有当该片段不是本副本的插入产物时，才退回按当前状态解析。
                let traced = self
                    .stat(actor)
                    .and_then(|s| s.anchor_trace.get(*clip_id))
                    .cloned();
                let info = match traced {
                    Some(info) => info,
                    None => {
                        let all =
                            resolve_track_anchors(timeline, &track_of_clip(timeline, clip_id));
                        let Some((_, info)) = all.iter().find(|(id, _)| id == clip_id) else {
                            return PathValue::BadPath;
                        };
                        info.clone()
                    }
                };
                match *field {
                    "target" => PathValue::Value(Json::Str(info.target_name().to_string())),
                    "before" => PathValue::Value(Json::Bool(info.before)),
                    "via" => PathValue::Value(Json::Str(info.via.as_str().to_string())),
                    _ => PathValue::Unsupported(
                        "resolved.* 只支持 target / before / via 三个字段（README §1.5）",
                    ),
                }
            }
            _ => PathValue::Unsupported(
                "该 path 的形状不在 README §1.5 的判定表里（可能是新加的断言形态，或拼错了）",
            ),
        }
    }

    fn clip_path(
        &self,
        timeline: &draftlink_model::Timeline,
        clip_id: &str,
        rest: &[&str],
    ) -> PathValue {
        let Some(clip) = timeline.clips.get(clip_id) else {
            return PathValue::BadPath;
        };
        match rest {
            ["anchor", field] => match *field {
                "clip_id" => {
                    PathValue::Value(Json::Str(clip.anchor.clip_id.clone().unwrap_or_default()))
                }
                "before" => PathValue::Value(Json::Bool(clip.anchor.before)),
                "fallback_anchor" => PathValue::Value(Json::Str(
                    clip.anchor.fallback_anchor.clone().unwrap_or_default(),
                )),
                _ => PathValue::BadPath,
            },
            ["track_id"] => PathValue::Value(Json::Str(clip.track_id.clone())),
            ["source_in"] => PathValue::Value(rational_json(clip.source_in)),
            ["source_out"] => PathValue::Value(rational_json(clip.source_out)),
            ["deleted"] => PathValue::Value(Json::Bool(clip.is_deleted())),
            ["property", key] => match clip.properties.iter().find(|p| p.key == *key) {
                Some(p) => PathValue::Value(json_of_serde(&p.value)),
                // 属性不存在：按"未设置"返回 null，而不是报错 ——
                // "属性还在不在"本身就是断言想查的东西。
                None => PathValue::Value(Json::Null),
            },
            _ => PathValue::BadPath,
        }
    }

    fn track_path(
        &self,
        timeline: &draftlink_model::Timeline,
        track_id: &str,
        field: &str,
    ) -> PathValue {
        let Some(track) = timeline.tracks.values().find(|t| t.track_id == track_id) else {
            return PathValue::BadPath;
        };
        match field {
            "kind" => PathValue::Value(Json::Str(
                match track.kind {
                    TrackKind::Sequence => "sequence",
                    TrackKind::Timed => "timed",
                }
                .to_string(),
            )),
            "index" => PathValue::Value(Json::Int(i64::from(track.index))),
            "locked" => PathValue::Value(Json::Bool(track.locked)),
            "owner_hint" => {
                PathValue::Value(Json::Str(track.owner_hint.clone().unwrap_or_default()))
            }
            _ => PathValue::BadPath,
        }
    }
}

fn track_of_clip(timeline: &draftlink_model::Timeline, clip_id: &str) -> String {
    timeline
        .clips
        .get(clip_id)
        .map(|c| c.track_id.clone())
        .unwrap_or_default()
}

fn rational_json(value: Rational) -> Json {
    Json::Object(vec![
        ("num".to_string(), Json::Int(value.num())),
        ("den".to_string(), Json::Int(value.den())),
    ])
}

/// `serde_json::Value` → 本驱动的 `Json`（断言比较用）。
fn json_of_serde(value: &serde_json::Value) -> Json {
    match value {
        serde_json::Value::Null => Json::Null,
        serde_json::Value::Bool(b) => Json::Bool(*b),
        serde_json::Value::Number(n) => n.as_i64().map_or(Json::Null, Json::Int),
        serde_json::Value::String(s) => Json::Str(s.clone()),
        serde_json::Value::Array(items) => Json::Array(items.iter().map(json_of_serde).collect()),
        serde_json::Value::Object(map) => Json::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), json_of_serde(v)))
                .collect(),
        ),
    }
}

/// 逐条判定一个用例的全部断言。
///
/// 遇到第一条不成立的断言就返回错误 —— 门禁要的是"哪一条不成立"，
/// 而不是一屏失败列表（后者会让真正的第一条被淹没）。
pub fn evaluate(case: &Case, replay: &Replay) -> Result<(), CaseError> {
    let judge = Judge { replay };

    if case.converged && !replay.all_equal() {
        // 收敛是**最严重**的一类失败（两端状态分歧），因此放在最前面判，
        // 并且把各副本指纹的差异原样打出来，便于立刻定位是哪一处分叉。
        return Err(CaseError::Assertion {
            case: case.id.clone(),
            assertion: "expect.converged = true".to_string(),
            expected: "各副本状态指纹逐字节相等".to_string(),
            actual: format!("指纹不一致：\n{}", replay.fingerprint_diff()),
        });
    }

    // `final_order` 是"存活片段顺序"的简写断言（README §1.1）。
    for (track_id, expected) in &case.final_order {
        let path = format!("order.{track_id}");
        match judge.value(None, &path) {
            PathValue::Value(Json::Array(actual)) => {
                let actual_ids: Vec<String> = actual
                    .iter()
                    .filter_map(Json::as_str)
                    .map(str::to_string)
                    .collect();
                if &actual_ids != expected {
                    return Err(CaseError::Assertion {
                        case: case.id.clone(),
                        assertion: format!("expect.final_order.{track_id}"),
                        expected: format!("{expected:?}"),
                        actual: format!("{actual_ids:?}"),
                    });
                }
            }
            other => {
                return Err(CaseError::Assertion {
                    case: case.id.clone(),
                    assertion: format!("expect.final_order.{track_id}"),
                    expected: "轨道存在且顺序可计算".to_string(),
                    actual: format!("{other:?}"),
                })
            }
        }
    }

    for expectation in &case.expectations {
        let actor = expectation.actor.as_deref();
        let actual = judge.value(actor, &expectation.path);
        let actual = match actual {
            PathValue::Value(v) => v,
            PathValue::Unsupported(gap) => {
                return Err(CaseError::Unsupported {
                    case: case.id.clone(),
                    path: expectation.path.clone(),
                    gap,
                })
            }
            PathValue::BadPath => {
                return Err(CaseError::Schema(format!(
                    "{}（{}）的断言 {} 引用了不存在的路径或对象（path={:?}）",
                    case.id, case.path, expectation.raw, expectation.path
                )))
            }
        };

        let pass = match &expectation.op {
            ExpectOp::Eq(expected) => &actual == expected,
            ExpectOp::Ne(expected) => &actual != expected,
            ExpectOp::In(options) => options
                .as_array()
                .map(|list| list.contains(&actual))
                .unwrap_or(false),
            ExpectOp::SameAs(other) => {
                matches!(judge.value(Some(other), &expectation.path), PathValue::Value(v) if v == actual)
            }
            ExpectOp::Gte(bound) => actual.as_i64().is_some_and(|v| v >= *bound),
            ExpectOp::Lte(bound) => actual.as_i64().is_some_and(|v| v <= *bound),
        };
        if !pass {
            return Err(CaseError::Assertion {
                case: case.id.clone(),
                assertion: expectation.raw.clone(),
                expected: describe_op(&expectation.op),
                actual: format!("{actual:?}"),
            });
        }
    }
    Ok(())
}

fn describe_op(op: &ExpectOp) -> String {
    match op {
        ExpectOp::Eq(v) => format!("eq {v:?}"),
        ExpectOp::Ne(v) => format!("ne {v:?}"),
        ExpectOp::In(v) => format!("in {v:?}"),
        ExpectOp::SameAs(a) => format!("same_as {a}"),
        ExpectOp::Gte(b) => format!("gte {b}"),
        ExpectOp::Lte(b) => format!("lte {b}"),
    }
}

/// 列出用例目录下的全部场景文件（相对仓库根，按文件名排序 → 回放顺序确定）。
pub fn scenario_files() -> Vec<String> {
    let dir = format!("{ROOT}/tests/timeline-scenarios/scenarios");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".json") {
                Some(format!("tests/timeline-scenarios/scenarios/{name}"))
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}
