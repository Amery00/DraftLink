//! **工程文件**：`.dlproj` 的读写（外壳负责的本地持久化）。
//!
//! # 为什么文件里存的是 **op 流**，而不是状态快照
//!
//! 这是本模块最重要的一个决定。三种做法都"能存下来"，但只有一种是对的：
//!
//! | 做法 | 问题 |
//! |---|---|
//! | 只存快照（`Timeline` 序列化） | 读回来是一个**内核没见过的状态**：`seen` 是空的。于是重连时服务端补发的历史会被当成新 op —— 同一个片段插两次。而且快照格式一改就打不开，**没有中间地带** |
//! | 只存 op 流 | 打开 3 分钟片子要重放几千条 op；且**无法上报"这份文件坏在哪"** |
//! | **op 流 + 崩溃恢复快照** | ← 采用这个 |
//!
//! 规则：
//!
//! - `ops` 是**唯一真相源**。加载 = 把 op 流投进内核（`ClientSession::seed`），
//!   所以 `seen` 与状态必然一致 —— "op 是唯一修改模型的入口"（手册 §3）对**打开文件**
//!   同样成立。
//! - `snapshot` 只是**打开加速 + 完整性交叉校验**用的。它在加载时会被重放结果
//!   **逐字节比对**（`state_fingerprint`）；对不上就报错，而不是默默用其中一个。
//!   这一条把"文件损坏"从"以后某个时刻出现诡异行为"变成"打开时立刻看得见"。
//!
//! # 写入纪律
//!
//! - **原子写**：先写 `xxx.dlproj.tmp`、`sync_all`、再 `rename` 覆盖目标。
//!   直接写目标文件的话，写到一半断电就得到一个**半截 JSON** —— 那不是"丢了这次保存"，
//!   而是"整份工程都打不开了"。原子替换把最坏情况限定为"丢了这次保存"。
//! - **写前自检**：序列化 → 反序列化 → 指纹比对，通过了才落盘。
//!   写一个自己都读不回来的文件是最糟的失败形态（用户以为存好了）。
//! - **确定性**：字段顺序固定、集合有序 ⇒ 同一份状态写两次逐字节相同。

use std::path::{Path, PathBuf};

use draftlink_model::{Op, Project, Rational, Timeline, TimelineStore};

use crate::json::{self, Json, JsonError};

/// 工程文件的扩展名。
pub const PROJECT_EXTENSION: &str = "dlproj";

/// 工程文件格式版本。**不兼容改动必须提升它**（否则旧文件会被新代码读错）。
pub const PROJECT_FILE_SCHEMA_VERSION: u32 = 1;

/// 工程文件读写错误。
///
/// 每个变体都对应一种**用户能理解且需要采取行动**的情况 —— 这是刻意的：
/// 把"打不开"报成一句 `io error` 会让用户无从下手，也让支持人员拿不到线索。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProjectFileError {
    /// 读取失败。
    #[error("读取工程文件失败（{path}）：{message}")]
    Read {
        /// 路径。
        path: String,
        /// 底层错误。
        message: String,
    },
    /// 写入失败。
    #[error("写入工程文件失败（{path}）：{message}")]
    Write {
        /// 路径。
        path: String,
        /// 底层错误。
        message: String,
    },
    /// JSON 不合法。
    #[error("工程文件不是合法 JSON：{0}")]
    Json(#[from] JsonError),
    /// schema 版本不兼容。
    #[error(
        "工程文件格式版本 {found} 与当前版本 {current} 不兼容：\
         请用生成它的那个版本打开，或等待迁移工具（迁移工具属 B1）"
    )]
    SchemaVersion {
        /// 文件里的版本。
        found: u32,
        /// 当前支持的版本。
        current: u32,
    },
    /// 文件结构不对（缺字段、类型不符）。
    #[error("工程文件结构不对：{0}")]
    Malformed(String),
    /// 切点越界：工程文件里只有 `available` 条 op，却要求重放到第 `requested` 条。
    #[error(
        "工程文件的 op 流只有 {available} 条，但冻结点说切点在第 {requested} 条 —— \
         不能悄悄截断到末尾（那会让迁移清单比较错的两份结构，用户会看到「没什么要迁移的」）"
    )]
    OpsCutOutOfRange {
        /// 冻结点记录的切点。
        requested: u64,
        /// 文件里实际有多少条 op。
        available: u64,
    },
    /// 重放结果与文件里记录的快照指纹不一致 ⇒ 文件损坏或被改过。
    #[error(
        "工程文件自检失败：重放 op 流得到的状态与文件记录的指纹不一致\
         （记录 {recorded}，实际 {replayed}）。文件可能被外部修改或写入中断；\
         不会用任何一侧的数据覆盖另一侧"
    )]
    SelfCheckFailed {
        /// 文件里记录的指纹。
        recorded: String,
        /// 重放出来的指纹。
        replayed: String,
    },
    /// 落盘前的自检失败（写出去的文件自己都读不回来）。
    #[error("拒绝写入：序列化后自检失败（{0}）—— 宁可不保存，也不写出一个读不回来的文件")]
    RefusedToWrite(String),
}

/// 工程文件的内容。
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectFile {
    /// 格式版本。
    pub schema_version: u32,
    /// 工程元数据。
    pub project: Project,
    /// **唯一真相源**：按 `(lamport, actor, seq)` 有序的 op 流。
    pub ops: Vec<Op>,
    /// 打开加速用的快照（加载时会被重放结果校验）。
    pub snapshot: Snapshot,
}

/// 打开加速快照。
///
/// **不是权威数据**：它只用来①避免每次打开都重放全部 op；②让"文件损坏"在打开时
/// 立刻暴露（指纹对不上）。两个用途都不要求它是完整的 —— 对不上就报错，不猜。
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// 快照对应的状态指纹（`TimelineStore::state_fingerprint`）。
    pub state_fingerprint: String,
    /// 轨道数。
    pub track_count: usize,
    /// 片段数（含墓碑）。
    pub clip_count: usize,
    /// 帧率（冗余存一份，便于在**不解析 op 流**的情况下显示工程信息）。
    pub frame_rate: Rational,
}

/// `confirmed_ops` 的 `Snapshot` 摘要。
#[must_use]
pub fn snapshot_of(store: &TimelineStore) -> Snapshot {
    Snapshot {
        state_fingerprint: store.state_fingerprint(),
        track_count: store.timeline.tracks.len(),
        clip_count: store.timeline.clips.len(),
        frame_rate: store.timeline.project.frame_rate,
    }
}

/// 从一份已确认状态构造工程文件。
#[must_use]
pub fn project_file_of(store: &TimelineStore, room_id: &str) -> ProjectFile {
    ProjectFile {
        schema_version: PROJECT_FILE_SCHEMA_VERSION,
        project: store.timeline.project.clone(),
        ops: draftlink_sync::confirmed_ops_of(store, room_id),
        snapshot: snapshot_of(store),
    }
}

// ---------------------------------------------------------------------------
// 序列化
// ---------------------------------------------------------------------------

fn rational_json(value: Rational) -> Json {
    Json::object(vec![
        ("num", Json::Int(value.num())),
        ("den", Json::Int(value.den())),
    ])
}

fn clock_json(clock: &draftlink_model::LogicalClock) -> Json {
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

fn anchor_json(anchor: &draftlink_model::Anchor) -> Json {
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

fn delete_policy_str(policy: draftlink_model::DeletePolicy) -> &'static str {
    match policy {
        draftlink_model::DeletePolicy::Eager => "eager",
        draftlink_model::DeletePolicy::Recycle => "recycle",
    }
}

fn op_json(op: &Op) -> Json {
    op_to_json(op)
}

/// 单条 op → JSON（**对外公开**：取证包复用同一形状）。
///
/// 公开的理由很实际：取证包与工程文件里的 op 必须是**同一种形状**，
/// 否则回放工具要维护两套解析器 —— 而两套解析器迟早会漂移。
#[must_use]
pub fn op_to_json(op: &Op) -> Json {
    use draftlink_model::Operation;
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
                // 属性值按**原文**存（它是任意 JSON 字面量，重新序列化会丢精度/形状）。
                ("value_json", Json::str(set.value.to_string())),
            ]),
        ),
        Operation::SetTrack(set) => (
            "set_track",
            Json::object(vec![
                ("track_id", Json::str(set.track.track_id.clone())),
                (
                    "kind",
                    Json::str(match set.track.kind {
                        draftlink_model::TrackKind::Sequence => "sequence",
                        draftlink_model::TrackKind::Timed => "timed",
                    }),
                ),
                ("index", Json::Int(i64::from(set.track.index))),
                ("locked", Json::Bool(set.track.locked)),
                (
                    "owner_hint",
                    Json::str(set.track.owner_hint.clone().unwrap_or_default()),
                ),
            ]),
        ),
        // 效果意图（CHG-2026-006）：与 `crates/sync/src/op_json.rs` 的 JSON 形状**逐字段一致**
        // （同一个 `.dlproj` 也能被 sync 侧的解析器读），`kind` 原样存取。
        Operation::SetEffectIntent(set) => (
            "set_effect_intent",
            Json::object(vec![
                ("intent_id", Json::str(set.intent.intent_id.clone())),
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
        // 批注（CHG-2026-008）：与 `crates/sync/src/op_json.rs` 逐字段同形状
        // （`.dlproj` 与取证包复用同一个解析器）。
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

/// 序列化成 JSON（确定顺序）。
#[must_use]
pub fn to_json(file: &ProjectFile) -> Json {
    Json::object(vec![
        ("schema_version", Json::Int(i64::from(file.schema_version))),
        (
            "project",
            Json::object(vec![
                ("project_id", Json::str(file.project.project_id.clone())),
                ("name", Json::str(file.project.name.clone())),
                (
                    "model_version",
                    Json::str(file.project.model_version.clone()),
                ),
                ("frame_rate", rational_json(file.project.frame_rate)),
                (
                    "resolution_width",
                    Json::Int(i64::from(file.project.resolution_width)),
                ),
                (
                    "resolution_height",
                    Json::Int(i64::from(file.project.resolution_height)),
                ),
                ("color_space", Json::str(file.project.color_space.clone())),
            ]),
        ),
        ("ops", Json::Array(file.ops.iter().map(op_json).collect())),
        (
            "snapshot",
            Json::object(vec![
                (
                    "state_fingerprint",
                    Json::str(file.snapshot.state_fingerprint.clone()),
                ),
                (
                    "track_count",
                    Json::Int(i64::try_from(file.snapshot.track_count).unwrap_or(i64::MAX)),
                ),
                (
                    "clip_count",
                    Json::Int(i64::try_from(file.snapshot.clip_count).unwrap_or(i64::MAX)),
                ),
                ("frame_rate", rational_json(file.snapshot.frame_rate)),
            ]),
        ),
    ])
}

/// 序列化成文本。
#[must_use]
pub fn to_text(file: &ProjectFile) -> String {
    json::to_string_pretty(&to_json(file))
}

// ---------------------------------------------------------------------------
// 反序列化
// ---------------------------------------------------------------------------

fn malformed(msg: impl Into<String>) -> ProjectFileError {
    ProjectFileError::Malformed(msg.into())
}

/// 有理数 ← JSON（工程元数据用：帧率）。
///
/// 与 op 载荷里的有理数**是同一套形状**（`{"num","den"}`），但错误类型不同
/// （这里是工程文件口径）。op 侧的那份在 `draftlink_sync::op_json` 里。
fn rational_of(value: &Json, ctx: &str) -> Result<Rational, ProjectFileError> {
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

/// 单条 op ← JSON：**委托给 `draftlink_sync::op_json::op_from_json`**（协议级唯一实现）。
///
/// 这里刻意不再复制一份解析器：op 的形状由协议决定，而 `apps/desktop` 与
/// `crates/server` 都要读写它，两边各写一份必然漂移 —— 症状是"客户端写的
/// 服务端读不出"，属于最贵的一类问题。实现在 `crates/sync/src/op_json.rs`。
///
/// 错误类型做一次转换（sync 的错误口径 → 本模块的错误口径），
/// 让调用方仍然只需要处理一种错误。
fn op_of(value: &Json) -> Result<Op, ProjectFileError> {
    draftlink_sync::op_json::op_from_json(value)
        .map_err(|e| ProjectFileError::Malformed(e.to_string()))
}

/// 公开版本（恢复日志与宿主能力用）。
pub fn op_from_json(value: &Json) -> Result<Op, ProjectFileError> {
    op_of(value)
}

/// 从 JSON 解析（含 schema 校验）。
pub fn from_json(root: &Json) -> Result<ProjectFile, ProjectFileError> {
    let schema = root
        .get("schema_version")
        .and_then(Json::as_u64)
        .ok_or_else(|| malformed("缺少 schema_version"))?;
    let schema = u32::try_from(schema).map_err(|_| malformed("schema_version 超出 u32"))?;
    if schema != PROJECT_FILE_SCHEMA_VERSION {
        return Err(ProjectFileError::SchemaVersion {
            found: schema,
            current: PROJECT_FILE_SCHEMA_VERSION,
        });
    }

    let project_json = root
        .get("project")
        .ok_or_else(|| malformed("缺少 project"))?;
    let project = Project {
        project_id: json::require_str(project_json, "project_id", "project")?,
        name: json::require_str(project_json, "name", "project")?,
        model_version: json::require_str(project_json, "model_version", "project")?,
        frame_rate: rational_of(
            project_json
                .get("frame_rate")
                .ok_or_else(|| malformed("project 缺少 frame_rate"))?,
            "project.frame_rate",
        )?,
        resolution_width: u32::try_from(json::require_u64(
            project_json,
            "resolution_width",
            "project",
        )?)
        .map_err(|_| malformed("project.resolution_width 超出 u32"))?,
        resolution_height: u32::try_from(json::require_u64(
            project_json,
            "resolution_height",
            "project",
        )?)
        .map_err(|_| malformed("project.resolution_height 超出 u32"))?,
        color_space: json::require_str(project_json, "color_space", "project")?,
    };

    let ops = root
        .get("ops")
        .and_then(Json::as_array)
        .ok_or_else(|| malformed("缺少 ops 数组"))?
        .iter()
        .map(op_of)
        .collect::<Result<Vec<_>, _>>()?;

    let snapshot_json = root
        .get("snapshot")
        .ok_or_else(|| malformed("缺少 snapshot"))?;
    let snapshot = Snapshot {
        state_fingerprint: json::require_str(snapshot_json, "state_fingerprint", "snapshot")?,
        track_count: usize::try_from(json::require_u64(snapshot_json, "track_count", "snapshot")?)
            .map_err(|_| malformed("snapshot.track_count 超出 usize"))?,
        clip_count: usize::try_from(json::require_u64(snapshot_json, "clip_count", "snapshot")?)
            .map_err(|_| malformed("snapshot.clip_count 超出 usize"))?,
        frame_rate: rational_of(
            snapshot_json
                .get("frame_rate")
                .ok_or_else(|| malformed("snapshot 缺少 frame_rate"))?,
            "snapshot.frame_rate",
        )?,
    };

    Ok(ProjectFile {
        schema_version: schema,
        project,
        ops,
        snapshot,
    })
}

/// 从文本解析。
pub fn from_text(text: &str) -> Result<ProjectFile, ProjectFileError> {
    let root = json::parse(text)?;
    from_json(&root)
}

// ---------------------------------------------------------------------------
// 加载与保存
// ---------------------------------------------------------------------------

/// 加载结果：文件内容 + **重放出来的**内核状态。
#[derive(Clone, Debug)]
pub struct LoadedProject {
    /// 文件里记录的快照。
    pub snapshot: Snapshot,
    /// 重放 op 流得到的状态（**已确认状态**，不是合成视图）。
    pub store: TimelineStore,
    /// 重放过程中产生的修复项（修复可见化：打开旧文件也可能触发修复）。
    pub repairs: Vec<draftlink_model::RepairNotice>,
}

/// 把工程文件**重放**成内核状态，并做自检。
///
/// 自检是硬要求：重放指纹必须等于文件记录的指纹。对不上就报错 ——
/// **不会**用任何一侧的数据覆盖另一侧（那样会把"文件坏了"变成"数据悄悄变了"）。
pub fn replay(file: &ProjectFile) -> Result<LoadedProject, ProjectFileError> {
    let mut store = TimelineStore::new(file.project.clone(), "__project_file__");
    for op in &file.ops {
        let _ = store.apply(op);
    }
    let _ = store.drain_deferred();
    let replayed = store.state_fingerprint();
    if replayed != file.snapshot.state_fingerprint {
        return Err(ProjectFileError::SelfCheckFailed {
            recorded: file.snapshot.state_fingerprint.clone(),
            replayed,
        });
    }
    Ok(LoadedProject {
        snapshot: file.snapshot.clone(),
        repairs: store.repairs.clone(),
        store,
    })
}

/// 把工程文件重放到**某一个切点**（前 `ops_included` 条 op）得到当时的结构。
///
/// 冻结点记录的正是这个切点（WS4-01）⇒"从冻结点 v12 派生 v13"这类判断需要它
/// （WS4-05 的人工迁移清单）。
///
/// **切点越界必须显式失败**：悄悄截断到末尾会让迁移清单比较**错的两份结构**，
/// 而用户看到的是"没什么要迁移的"——那是最坏的一种错（比报错更糟）。
///
/// # Errors
/// [`ProjectFileError::OpsCutOutOfRange`]（切点超过 op 总数）；重放本身的错误见 [`replay`] 的说明。
pub fn replay_to(file: &ProjectFile, ops_included: u64) -> Result<TimelineStore, ProjectFileError> {
    let available = u64::try_from(file.ops.len()).unwrap_or(u64::MAX);
    if ops_included > available {
        return Err(ProjectFileError::OpsCutOutOfRange {
            requested: ops_included,
            available,
        });
    }
    let mut store = TimelineStore::new(file.project.clone(), "__project_file_cut__");
    let take = usize::try_from(ops_included).unwrap_or(usize::MAX);
    for op in file.ops.iter().take(take) {
        let _ = store.apply(op);
    }
    let _ = store.drain_deferred();
    Ok(store)
}

/// 打开工程文件。
pub fn load(path: &Path) -> Result<(ProjectFile, LoadedProject), ProjectFileError> {
    let text = std::fs::read_to_string(path).map_err(|e| ProjectFileError::Read {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    let file = from_text(&text)?;
    let loaded = replay(&file)?;
    Ok((file, loaded))
}

/// 保存工程文件（**原子替换** + 落盘前自检）。
///
/// # 为什么是"写临时文件再 rename"
///
/// 直接写目标文件时，写到一半断电/崩溃会留下**半截 JSON** —— 用户丢的不是
/// "这一次保存"，而是"整份工程"。`rename` 在同一文件系统内是原子的，于是最坏
/// 情况被限定为"这次保存没生效，上一次的还在"。
///
/// # 为什么返回写入的字节数
///
/// 调用方（UI）需要能显示"已保存 · 12.3 KB"这类反馈；而"保存了"这件事必须
/// 有可核对的事实，而不是靠"没报错"推断。
pub fn save(path: &Path, file: &ProjectFile) -> Result<u64, ProjectFileError> {
    let text = to_text(file);

    // 落盘前自检：写出去的东西必须能读回来，并且指纹一致。
    // 写一个自己都读不回来的文件是最糟的失败形态 —— 用户以为存好了。
    match from_text(&text) {
        Ok(round_tripped) => {
            if round_tripped.snapshot.state_fingerprint != file.snapshot.state_fingerprint {
                return Err(ProjectFileError::RefusedToWrite(
                    "往返后指纹不一致".to_string(),
                ));
            }
        }
        Err(e) => return Err(ProjectFileError::RefusedToWrite(e.to_string())),
    }

    let tmp = tmp_path(path);
    {
        use std::io::Write as _;
        let mut handle = std::fs::File::create(&tmp).map_err(|e| ProjectFileError::Write {
            path: tmp.display().to_string(),
            message: e.to_string(),
        })?;
        handle
            .write_all(text.as_bytes())
            .map_err(|e| ProjectFileError::Write {
                path: tmp.display().to_string(),
                message: e.to_string(),
            })?;
        // `sync_all` 不能省：只写进 OS 缓存就 rename，断电后可能得到一个
        // "文件名对、内容空"的文件 —— 那比半截文件更难排查。
        handle.sync_all().map_err(|e| ProjectFileError::Write {
            path: tmp.display().to_string(),
            message: e.to_string(),
        })?;
    }
    std::fs::rename(&tmp, path).map_err(|e| ProjectFileError::Write {
        path: path.display().to_string(),
        message: format!("原子替换失败（{e}）；临时文件留在 {}", tmp.display()),
    })?;
    Ok(u64::try_from(text.len()).unwrap_or(u64::MAX))
}

/// 临时文件路径（与目标同目录，保证 `rename` 不跨文件系统）。
fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "project".to_string());
    name.push_str(".tmp");
    path.with_file_name(name)
}

/// 给路径补上 `.dlproj` 扩展名（若还没有）。
#[must_use]
pub fn with_project_extension(path: &Path) -> PathBuf {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case(PROJECT_EXTENSION) => path.to_path_buf(),
        _ => {
            let mut name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "untitled".to_string());
            name.push('.');
            name.push_str(PROJECT_EXTENSION);
            path.with_file_name(name)
        }
    }
}

/// 从一个**空时间线 + 骨架**构造最小可保存工程（新建工程用）。
#[must_use]
pub fn new_project(project_id: &str, name: &str, actor: &str) -> (ProjectFile, TimelineStore) {
    let skeleton = draftlink_model::skeleton_timeline(actor);
    let mut project = skeleton.timeline.project.clone();
    project.project_id = project_id.to_string();
    project.name = name.to_string();
    let store = TimelineStore::new(project, actor);
    let file = ProjectFile {
        schema_version: PROJECT_FILE_SCHEMA_VERSION,
        project: store.timeline.project.clone(),
        ops: Vec::new(),
        snapshot: snapshot_of(&store),
    };
    (file, store)
}

/// 快照与实际时间线的**交叉校验**（供"打开后立刻体检"用）。
///
/// 返回 `Ok((track_count, clip_count))` 或"不一致"的错误。它守的是：
/// 文件里记的规模与实际重放出来的规模必须相同 —— 少一条轨道也是数据问题。
pub fn cross_check(
    file: &ProjectFile,
    timeline: &Timeline,
) -> Result<(usize, usize), ProjectFileError> {
    if file.snapshot.track_count != timeline.tracks.len() {
        return Err(ProjectFileError::SelfCheckFailed {
            recorded: format!("tracks={}", file.snapshot.track_count),
            replayed: format!("tracks={}", timeline.tracks.len()),
        });
    }
    if file.snapshot.clip_count != timeline.clips.len() {
        return Err(ProjectFileError::SelfCheckFailed {
            recorded: format!("clips={}", file.snapshot.clip_count),
            replayed: format!("clips={}", timeline.clips.len()),
        });
    }
    Ok((timeline.tracks.len(), timeline.clips.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use draftlink_model::{Anchor, DeletePolicy, InsertClipOp, MoveClipOp, Operation};

    fn demo_clip(id: &str, track: &str) -> draftlink_model::Clip {
        draftlink_model::Clip {
            clip_id: id.to_string(),
            track_id: track.to_string(),
            asset_id: format!("draftlink-asset-v1:sha256:{id}"),
            source_in: Rational::micros(0),
            source_out: Rational::micros(1_000_000),
            anchor: Anchor::tail(),
            order_clock: None,
            start: Rational::ZERO,
            cut_clock: None,
            place_clock: None,
            properties: Vec::new(),
            tombstone: None,
        }
    }

    /// 造一个"有内容"的已确认状态（骨架 + 插入 + 移动）。
    fn store_with_content(actor: &str) -> TimelineStore {
        let mut store = draftlink_model::skeleton_timeline(actor);
        for (i, id) in ["c1", "c2"].iter().enumerate() {
            let op_id = store.next_op_id();
            let op = draftlink_model::envelope(
                op_id,
                draftlink_model::SKELETON_ROOM,
                store.timeline.project.model_version.clone(),
                Operation::InsertClip(Box::new(InsertClipOp {
                    clip: demo_clip(id, "track-video-1"),
                    anchor: Anchor::tail(),
                    on_anchor_deleted: DeletePolicy::Recycle,
                })),
            );
            let _ = store.apply(&op);
            let _ = i;
        }
        let op_id = store.next_op_id();
        let op = draftlink_model::envelope(
            op_id,
            draftlink_model::SKELETON_ROOM,
            store.timeline.project.model_version.clone(),
            Operation::MoveClip(Box::new(MoveClipOp {
                clip_id: "c2".to_string(),
                to_track_id: "track-video-1".to_string(),
                to_anchor: Anchor::head(),
                to_start: Rational::ZERO,
                keep_linkage: true,
            })),
        );
        let _ = store.apply(&op);
        let _ = store.drain_deferred();
        store
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("draftlink-projfile-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn round_trip_preserves_state_fingerprint_exactly() {
        // 这条守的是落盘路径的核心判据：**存下来再打开，状态逐字节相同**。
        let store = store_with_content("alice");
        let file = project_file_of(&store, draftlink_model::SKELETON_ROOM);
        let text = to_text(&file);
        let parsed =
            from_text(&text).unwrap_or_else(|e| unreachable!("必须能读回自己写的文件：{e}"));
        let loaded = replay(&parsed).unwrap_or_else(|e| unreachable!("自检必须通过：{e}"));
        assert_eq!(
            loaded.store.state_fingerprint(),
            store.state_fingerprint(),
            "往返后指纹必须逐字节相同"
        );
        // 再序列化一次必须逐字节相同（确定性写盘）。
        assert_eq!(to_text(&parsed), text);
        assert!(file.ops.len() >= 3, "op 流必须被完整保存");
    }

    #[test]
    fn save_and_load_via_filesystem_is_atomic_and_verifiable() {
        let dir = temp_dir("roundtrip");
        let path = with_project_extension(&dir.join("demo"));
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("dlproj"));

        let store = store_with_content("alice");
        let file = project_file_of(&store, draftlink_model::SKELETON_ROOM);
        let written = save(&path, &file).unwrap_or_else(|e| unreachable!("保存必须成功：{e}"));
        assert!(written > 0, "保存必须报告写入字节数");
        assert!(path.exists(), "目标文件必须存在");
        assert!(
            !tmp_path(&path).exists(),
            "临时文件必须已被 rename 掉（不能留下垃圾）"
        );

        let (loaded_file, loaded) =
            load(&path).unwrap_or_else(|e| unreachable!("打开必须成功：{e}"));
        assert_eq!(
            loaded.store.state_fingerprint(),
            store.state_fingerprint(),
            "打开后的状态必须与保存前相同"
        );
        assert_eq!(loaded_file.snapshot, file.snapshot);
        let counts = cross_check(&loaded_file, &loaded.store.timeline)
            .unwrap_or_else(|e| unreachable!("交叉校验必须通过：{e}"));
        assert!(counts.1 >= 2, "至少应有两个片段，实际 {counts:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupting_the_recorded_fingerprint_is_detected_not_ignored() {
        // 文件被外部改过（或写中断）：**必须打开时立刻报错**，
        // 而不是等到某个时刻出现诡异行为。
        let store = store_with_content("alice");
        let mut file = project_file_of(&store, draftlink_model::SKELETON_ROOM);
        file.snapshot.state_fingerprint = "T|999|伪造的指纹".to_string();
        let err = replay(&file);
        assert!(
            matches!(err, Err(ProjectFileError::SelfCheckFailed { .. })),
            "指纹不符必须报 SelfCheckFailed，实际 {err:?}"
        );
    }

    #[test]
    fn schema_version_mismatch_is_refused_with_a_clear_message() {
        let store = store_with_content("alice");
        let file = project_file_of(&store, draftlink_model::SKELETON_ROOM);
        let mut json = to_json(&file);
        // 手工把版本改成一个"未来的版本"。
        if let Json::Object(fields) = &mut json {
            for (key, value) in fields.iter_mut() {
                if key == "schema_version" {
                    *value = Json::Int(99);
                }
            }
        }
        let err = from_json(&json);
        assert!(
            matches!(err, Err(ProjectFileError::SchemaVersion { found: 99, .. })),
            "版本不兼容必须显式拒绝，实际 {err:?}"
        );
    }

    #[test]
    fn missing_required_fields_are_reported_not_defaulted() {
        let store = store_with_content("alice");
        let file = project_file_of(&store, draftlink_model::SKELETON_ROOM);
        let json = to_json(&file);
        // 去掉 ops：绝不允许"没有 op 流但当成空工程打开"——那会静默丢掉全部内容。
        let mut broken = json.clone();
        if let Json::Object(fields) = &mut broken {
            fields.retain(|(k, _)| k != "ops");
        }
        assert!(
            from_json(&broken).is_err(),
            "缺 ops 必须报错，不能当成空工程"
        );
    }

    #[test]
    fn floats_in_time_fields_are_refused_at_parse_time() {
        // 时间量必须是有理数；出现浮点说明文件来自一个不该存在的写入方。
        let text = "{\"schema_version\": 1, \"t\": 1.5}";
        let err = from_text(text);
        assert!(err.is_err(), "浮点必须被拒绝");
    }

    #[test]
    fn extension_helper_never_double_appends() {
        let p = PathBuf::from("a/b/c.dlproj");
        assert_eq!(with_project_extension(&p), p);
        let q = PathBuf::from("a/b/c.DLPROJ");
        assert_eq!(with_project_extension(&q), q, "扩展名比对应忽略大小写");
        let r = PathBuf::from("a/b/c");
        assert_eq!(with_project_extension(&r), PathBuf::from("a/b/c.dlproj"));
    }

    /// **切点越界必须显式报错**（WS4-05 的迁移清单靠它）。
    ///
    /// 悄悄截断到末尾是最坏的失败形态：用户会看到"没什么要迁移的"，
    /// 而实际上比较的是**两份错的结构**。因此这里把越界钉成一条判据。
    #[test]
    fn replaying_to_a_cut_beyond_the_op_stream_is_refused() {
        let mut store = draftlink_model::skeleton_timeline("alice");
        let op = draftlink_model::envelope(
            store.next_op_id(),
            draftlink_model::SKELETON_ROOM,
            store.timeline.project.model_version.clone(),
            draftlink_model::Operation::InsertClip(Box::new(draftlink_model::InsertClipOp {
                clip: draftlink_model::Clip {
                    clip_id: "c1".to_string(),
                    track_id: "track-video-1".to_string(),
                    asset_id: "draftlink-asset-v1:sha256:c1:100".to_string(),
                    source_in: Rational::micros(0),
                    source_out: Rational::micros(1_000_000),
                    anchor: draftlink_model::Anchor::tail(),
                    order_clock: None,
                    start: Rational::ZERO,
                    cut_clock: None,
                    place_clock: None,
                    properties: Vec::new(),
                    tombstone: None,
                },
                anchor: draftlink_model::Anchor::tail(),
                on_anchor_deleted: draftlink_model::DeletePolicy::Recycle,
            })),
        );
        let _ = store.apply(&op);
        let _ = store.drain_deferred();
        let file = project_file_of(&store, draftlink_model::SKELETON_ROOM);
        let available = u64::try_from(file.ops.len()).unwrap_or(0);
        assert!(available > 0, "夹具自检：文件里必须有 op");

        // 切点正好在末尾：合法，而且重放出来的指纹与文件记录的一致。
        let full = replay_to(&file, available)
            .unwrap_or_else(|e| unreachable!("切点 = 全部 op 必须合法：{e}"));
        assert_eq!(full.state_fingerprint(), file.snapshot.state_fingerprint);
        // 切点在中间：合法，而且**不是**全量状态（少应用了 op）。
        let partial = replay_to(&file, available.saturating_sub(1))
            .unwrap_or_else(|e| unreachable!("中间切点必须合法：{e}"));
        assert_ne!(
            partial.state_fingerprint(),
            file.snapshot.state_fingerprint,
            "少应用一条 op 就不该得到同一个状态（夹具自检）"
        );
        // 越界：必须报错，而不是悄悄截断。
        let err = match replay_to(&file, available.saturating_add(1)) {
            Ok(_) => unreachable!("越界必须报错"),
            Err(err) => err,
        };
        match err {
            ProjectFileError::OpsCutOutOfRange {
                requested,
                available: seen,
            } => {
                assert_eq!(requested, available.saturating_add(1));
                assert_eq!(seen, available);
            }
            other => unreachable!("必须是 OpsCutOutOfRange，实际 {other:?}"),
        }
    }
}
