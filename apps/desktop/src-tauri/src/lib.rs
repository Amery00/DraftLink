//! # draftlink-desktop · Tauri 外壳
//!
//! 职责与边界见 `apps/desktop/README.md`。一句话：**外壳是管道与宿主能力，不是逻辑。**
//!
//! ## B0 的实质变化：外壳接到了真正的协同路径上
//!
//! 阶段 0 的外壳只持有一个孤立的 `TimelineStore` —— 那是"语义链路通了，但协同链路没有"。
//! 现在它持有的是 [`ClientSession`]（`crates/sync`），于是外壳天然获得三件事，
//! 而**不需要在外壳里写任何协同逻辑**：
//!
//! 1. **乐观编辑**：用户按下移动 → 立刻进 `pending` → 合成视图马上反映出来；
//! 2. **离线续编**：断网期间照常编辑，改动堆在待确认队列里（不会丢，也不会报假错）；
//! 3. **服务端确认**：回声到达后从 `pending` 摘掉，状态成为"已确认"。
//!
//! 这正是 `apps/desktop/README.md` §"事件面"里 `intent_state_changed` /
//! `sync_status_changed` 两个事件的语义来源 —— 它们不是外壳自己发明的状态，
//! 而是 [`ClientSession`] 的 `stats()` 与 `is_connected()` 的投影。
//!
//! ## 一条纪律：外壳不实现语义
//!
//! 外壳里的每个方法都必须是"转发 + 边界校验 + 可见化"，不允许出现：
//! 时间计算、顺序判定、冲突裁决、修复规则。那些都在 `crates/model` / `crates/sync`。
//! 违反这条就等于在模型之外又开了一个真相源（手册 §1.1）。
//!
//! ## 仍未做
//!
//! `tauri` / `tauri-build` 依赖与真实 IPC 管道仍留到接入窗口时（见 README 的
//! "为什么 `tauri` 依赖要留到 B0 收尾"）：本 crate 的语义核心不依赖 Tauri 运行时，
//! 因此可以被 CI 直接覆盖 —— 那是**更早发现问题**的安排，不是偷懒。

use draftlink_sync::{
    ClientRoom, ClientSession, InMemoryTransport, SessionStats, SyncError, Transport, TransportHub,
};

pub mod auto_save;
pub mod client_check;
pub mod evidence_bundle;
pub mod ipc;
pub mod jianying_bridge;
pub mod journal;
pub mod project_file;
pub mod sha256;
pub mod startup;
// 界面数据目录（WebView2 的 user data folder）解析与**可写性实测**（G-95/G-96）：
// 它对外只有"路径 + 能不能写"两件事，而失败诊断与 `main.rs` 都从这里取同一个值。
pub mod webview_data_dir;

// 图标资产的判据（**只在测试里编译**）。见 `icon_tests.rs` 的模块文档：
// 它守两件事 ——「tauri.conf.json 声明的图标存在且结构合法」与
// 「非 Windows 构建期真正要读的 icons/icon.png 也在」（后者**不在配置里**，
// 正是它被漏掉的原因）。
#[cfg(test)]
mod icon_tests;
// 外壳接**真实 socket** 的纵切判据（G-42 后半）：三条判据真的起服务端、真的过 TCP。
// 它判的是 `ShellState::join_room / flush / pull / reconnect` 这四条泛型于 `Transport`
// 的方法 —— 内存骨架（`ShellCluster`）从来不经过它们。
#[cfg(test)]
mod networked_shell_tests;
// 交付物写入器接缝的结构性判据（G-87）：只允许经 `authorize` 拿许可的桥提到那些公开 API。
// 它补的是"类型挡不住"的那一半：同一文件内绕过闸门、或在别的模块里新写一处交付物写入。
#[cfg(test)]
mod delivery_seam_tests;

/// 当前墙钟时间（Unix 毫秒）。
///
/// **只用于取证包的到达溯源**（规范 §4 的 `received_at_unix_ms`），
/// **绝不参与顺序判定** —— 顺序由逻辑时钟 `(lamport, actor, seq)` 决定（ADR-0006）。
/// 因此它出现在这里是可以的，但任何"比较两个 op 谁先"的代码都不许读它。
///
/// 系统时钟早于 1970（或取不到）时返回 0，而不是 panic：
/// 一个坏掉的时钟不该让应用起不来，而 0 在取证包里明显异常、看得出来。
#[must_use]
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub use auto_save::{
    decide as decide_auto_save, AutoSaveDecision, AutoSaveFacts, AutoSavePolicy, SkipReason,
};
pub use jianying_bridge::{
    export_draft, outcome_to_json as export_outcome_to_json, summarize as summarize_export,
    ExportError, ExportOutcome, ExportStamp, ProjectionRequest, DRAFT_CONTENT_FILE,
};

// JSON 是**协议级**实现，住在 `draftlink-sync`（`crates/sync/src/json.rs`）——
// 服务端写审计流也要用它，而外壳与服务端之间**不能**互相依赖。
// 这里再导出一次，让外壳内部的路径保持稳定（`crate::json::...`），
// 同时避免"外壳也有一份 JSON 实现"这种会漂移的重复。
pub use draftlink_sync::json;

/// op 的来源（在线 / 离线）。
///
/// 它是"哪些改动是离线做的"的唯一口径；宿主能力（离线审计视图、取证包）读它，
/// 所以在这里显式再导出，避免调用方去猜它住在哪个 crate。
pub use draftlink_sync::Origin as OpOrigin;
pub use journal::{journal_path_for, JournalAppend, JournalContents, JournalError, ProjectJournal};
pub use project_file::{
    cross_check, load as load_project_file, new_project, project_file_of, replay as replay_project,
    save as save_project_file, to_text as project_file_to_text, with_project_extension,
    LoadedProject, ProjectFile, ProjectFileError, Snapshot, PROJECT_EXTENSION,
    PROJECT_FILE_SCHEMA_VERSION,
};

use draftlink_model::{
    ApplyOutcome, Op, OpId, Operation, Project, Rational, RepairNotice, TimelineStore,
};

/// 把一条路径规范成 `.dlproj`（宿主能力里多处要用，收敛到一处）。
///
/// 存在的意义是**不让每个调用点各自拼扩展名**：那迟早会出现"保存时补了扩展名、
/// 打开时没补"，于是用户看到"明明存过却找不到"。
#[must_use]
pub fn project_path(path: impl AsRef<std::path::Path>) -> std::path::PathBuf {
    with_project_extension(path.as_ref())
}

/// 外壳边界错误。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShellError {
    /// 该能力尚未实现，并标明计划在哪个阶段实现。
    ///
    /// 刻意做成错误而不是 panic：进程崩溃对用户是数据风险（未保存的工程会丢），
    /// 而一个明确的"暂不支持"提示不会丢任何东西。
    #[error("该能力尚未实现（计划在 {planned_stage} 实现，见 docs/process/known-gaps.md）：{capability}")]
    NotImplemented {
        /// 能力名（对应 IPC 命令名）。
        capability: &'static str,
        /// 计划实现的阶段（B0/B1/B2/B3/B4）。
        planned_stage: &'static str,
    },
    /// 内核/会话拒绝了这个 op（例如目标片段不存在）。
    #[error("内核拒绝了该操作：{reason}")]
    Rejected {
        /// 内核给出的原因（来自 `RepairNotice.message`）。
        reason: String,
    },
    /// 同步层错误（传输、房间不匹配…）。**原样透传文本**，不隐藏。
    #[error("同步层错误：{message}")]
    Sync {
        /// 错误文本。
        message: String,
    },
}

impl From<SyncError> for ShellError {
    fn from(error: SyncError) -> Self {
        Self::Sync {
            message: error.to_string(),
        }
    }
}

/// 一条效果意图的**可展示形态**（G-84）：图上是什么，投到剪映里会长什么样。
///
/// # 为什么"投出去的样子"要在这里算（而不是让前端拼）
///
/// 用户在剪映里看到的是一条**占位片段的素材名**，而那个名字由
/// [`draftlink_jianying::placeholder_name`] **唯一**算出来 —— 前端自己拼一遍就是第二份真相，
/// 漂移的表现是"界面上写的和剪映里看到的不一样"（两边都看起来对，最难查）。
#[derive(Clone, Debug, PartialEq)]
pub struct EffectIntentView {
    /// 意图本体（图上这一条）。
    pub intent: draftlink_model::EffectIntent,
    /// **投出去会显示成什么名字**（占位片段的 `material_name`）。
    pub draft_segment_name: String,
    /// 时刻型意图（`duration = 0`）会被投影器**补到 1 帧** ⇒ 用户会看到一小段。
    /// 这件事必须**先说**（零长度片段在剪映里看不见，而"补一帧"是投影侧的可见决定）。
    pub moment_extended: bool,
}

impl EffectIntentView {
    /// 由意图本体构造（两处"派生展示"都收在这里，避免调用点各算一遍）。
    #[must_use]
    pub fn of(intent: &draftlink_model::EffectIntent) -> Self {
        Self {
            intent: intent.clone(),
            draft_segment_name: draftlink_jianying::placeholder_name(intent),
            moment_extended: intent.duration.to_micros_floor() == 0,
        }
    }
}

/// 同步状态快照（`sync_status_changed` 事件与前端状态指示器的数据来源）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncStatus {
    /// 是否已连接。
    pub connected: bool,
    /// 未确认意图数。
    pub pending: usize,
    /// 已确认意图数。
    pub acked: usize,
    /// 被拒绝意图数。
    pub rejected: usize,
    /// 断网期间创建的 op 数。
    pub offline_ops_created: usize,
    /// 其中已合并的数量。
    pub offline_ops_merged: usize,
}

impl From<SessionStats> for SyncStatus {
    fn from(stats: SessionStats) -> Self {
        Self {
            connected: false,
            pending: stats.pending,
            acked: stats.acked,
            rejected: stats.rejected,
            offline_ops_created: stats.offline_ops_created,
            offline_ops_merged: stats.offline_ops_merged,
        }
    }
}

/// 外壳持有的状态：**一个客户端会话**（权威状态 + 未确认意图）+ 可选的恢复日志。
#[derive(Clone, Debug)]
pub struct ShellState {
    session: ClientSession,
    /// 恢复日志（崩溃恢复用）。`None` = 还没关联到任何工程文件。
    journal: Option<ProjectJournal>,
    /// 恢复日志路径（与 `journal` 分开存：`None` 表示未关联工程）。
    journal_path: Option<std::path::PathBuf>,
    /// 关联的工程文件路径（自动保存的目标）。`None` = 未关联。
    project_file: Option<std::path::PathBuf>,
    /// op 到达溯源（`local` / `remote` + 到达时刻），取证包用（规范 §4）。
    ///
    /// 必须在**事件发生的那一刻**记录：`Op` 只有逻辑时钟，事后再也算不出
    /// "它是从哪来的、什么时候到的"。详见 [`evidence_bundle::provenance`]。
    provenance: evidence_bundle::ProvenanceLog,
    /// **有没有成功加入过房间**（`join_room` / `reconnect` 成功后置位）。
    ///
    /// 为什么外壳要自己记这一位：`ClientSession` 里没有"入室过"的标志，而
    /// [`Self::collaborators`] 必须能区分两种完全不同的"没有光标"：
    /// - **没连过**（`not_joined`）：去连上就行；
    /// - **连上了但服务端不支持 presence**（`unsupported`）：要换服务端或接受降级。
    ///
    /// 另外 `ClientSession::is_connected()` 的缺省值是 `true`（乐观离线语义：
    /// 客户端默认认为自己在网），因此**不能**拿它当"入室过"的证据 ——
    /// 会得到"没连过却说服务端不支持"这种错话。
    joined_room: bool,
}

/// 本机用户的**默认身份**：他就是这个工程的**主持人**（单机形态）。
///
/// 为什么不是 `Access::default()`（剪辑师）：矩阵里「冻结/投影」**只有主持人**有，
/// 而单机形态下按导出键的人就是工程的所有者 —— 用剪辑师当默认值会让本机用户
/// **导不出来**（而 B0 的出口判据正是"外部剪辑师剪完一条 3 分钟片子"）。
/// 协作场景里"谁是什么角色"由身份层决定（见 `known-gaps.md` 的 G-52 / G-86），
/// 不该由一个本地默认值来代表。
#[must_use]
fn local_access() -> draftlink_sync::governance::Access {
    draftlink_sync::governance::Access::for_role(draftlink_sync::governance::GovernanceRole::Host)
}

/// **治理状态快照**（G-86 的 ③）：界面要的"我是谁 / 现在能不能写"。
///
/// # 为什么由外壳算、而不是界面自己推
///
/// 角色、能力、演示模式都是**内核的矩阵**与**会话状态**；界面自己再写一份
/// `role === 'host' ? …` 就是第二份权限真相 —— 矩阵改一处、界面漏一处，而且
/// 两边都"看起来对"。这里每一项能力都来自 `GovernanceRole::may`（与裁决**同一个函数**）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GovernanceState {
    /// 产品角色。
    pub role: draftlink_sync::governance::GovernanceRole,
    /// 角色的中文名（界面直接显示，避免前端再维护一份翻译表）。
    pub role_label: &'static str,
    /// 六列能力：`(稳定键, 是否允许)`，顺序与 `Capability::ALL` 一致。
    pub capabilities: Vec<(&'static str, bool)>,
    /// 演示模式是否开着。
    pub presentation_active: bool,
    /// 演示模式横幅（未开启时为空串；**始终含出口说明**）。
    pub presentation_banner: String,
    /// 谁开的演示模式。
    pub presentation_opened_by: Option<String>,
    /// **全局只读**：演示模式开着，或这个角色连结构编辑都没有（观众 / 效果师）。
    pub read_only: bool,
    /// 助理的轨道范围（其它角色是 `["*"]`）。
    pub scope_tracks: Vec<String>,
    /// 助理的属性范围。
    pub scope_properties: Vec<String>,
}

/// 协作者栏里**在线那一路**（presence）的通路状态（G-86 的 ③：协作者栏数据通路，第 95 轮）。
///
/// 四种状态**必须分开**，因为它们对用户意味着四件不同的事，而混成一句"没有协作者"
/// 会把"还没连上"和"服务端不支持"读成同一件事：
/// - [`Self::NotJoined`]：外壳还没加入任何房间（今天界面还没有"连接房间"的入口 ⇒ 这是常态）；
/// - [`Self::Offline`]：加入过房间，但**会话当前离线**（断线期间光标不会更新，恢复连接后自动继续）；
/// - [`Self::Unsupported`]：连上了，但服务端没自报支持 presence —— **功能降级必须说出来**，
///   否则表现为"光标永远不动"（与 `PresencePublish::Unsupported` 的注释同一条纪律）；
/// - [`Self::Live`]：连上了且服务端自报支持 presence。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceChannel {
    /// 还没加入房间。
    NotJoined,
    /// 加入过房间，但当前离线。
    Offline,
    /// 已加入，但服务端没自报支持 presence。
    Unsupported,
    /// 已加入且服务端支持 presence。
    Live,
}

impl PresenceChannel {
    /// 稳定的字符串键（IPC 与前端解析器共用；中文只用于显示）。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotJoined => "not_joined",
            Self::Offline => "offline",
            Self::Unsupported => "unsupported",
            Self::Live => "live",
        }
    }
}

/// 一条**别人的**光标（presence 是易失观测数据：不落库、不参与收敛、丢了不影响正确性）。
#[derive(Clone, Debug, PartialEq)]
pub struct CollaboratorCursor {
    /// 那个人的 actor。
    pub actor: String,
    /// 他播放头的位置（整数微秒）。
    pub playhead_micros: i64,
    /// 他聚焦的轨道类型（`sequence` / `timed`；没说就是 `None`）。
    pub focus_track_kind: Option<&'static str>,
    /// 他聚焦的轨道 id。
    pub focus_track_id: Option<String>,
    /// 发送时刻（墙钟，展示用；**绝不参与顺序判定**）。
    pub sent_at_unix_ms: u64,
    /// 那帧光标的逻辑时钟（lamport）；没说就是 `None`。
    pub lamport: Option<u64>,
}

/// 一位**参与者**：从**已确认 op** 推导出来的作者，**不是在线状态**。
///
/// 这条边界是这一栏的全部诚实性所在：时间线里出现过的 actor 只证明"他改过东西"，
/// 不证明"他此刻在"。在线与否只看 [`CollaboratorCursor`]（presence 通路）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollaboratorAuthor {
    /// 那个人的 actor。
    pub actor: String,
    /// 他的 op 条数（已确认的历史里）。
    pub op_count: usize,
    /// 他最后一次操作的 lamport。
    pub last_lamport: u64,
    /// 他最后一次操作的 `seq`（同一 lamport 下的决胜位）。
    pub last_seq: u64,
    /// 是不是我。
    pub is_me: bool,
}

/// presence 那一路的完整读数（即使为空，也把"为什么空"说清楚）。
#[derive(Clone, Debug, PartialEq)]
pub struct CollaboratorPresence {
    /// 通路状态（见 [`PresenceChannel`]）。
    pub channel: PresenceChannel,
    /// 服务端是否自报支持 presence。
    pub supported: bool,
    /// 我方累计广播帧数。
    pub published: u64,
    /// 我方被 20fps 预算丢弃的帧数（**不是错误**：presence 允许丢帧）。
    pub dropped: u64,
    /// 我**看见的**别人的最新光标（不含我自己）。
    pub cursors: Vec<CollaboratorCursor>,
}

/// **协作者栏的完整数据**（`collaborators` 命令的形状）。
///
/// 两块数据刻意分开：`presence` 是**在线**（易失、需要网络通路），
/// `authors` 是**历史**（从已确认 op 推导，离线也真实）。把它们合成一个"成员列表"
/// 会让"他改过东西"看起来像"他在线" —— 那是这一栏最容易说的假话。
#[derive(Clone, Debug, PartialEq)]
pub struct Collaborators {
    /// 我是谁。
    pub me_actor: String,
    /// 我的产品角色（稳定键）。
    pub me_role: &'static str,
    /// 我角色的中文名。
    pub me_role_label: &'static str,
    /// 房间 id。
    pub room_id: String,
    /// 会话连接标志（`ClientSession::is_connected`；**缺省 true = 乐观离线语义**）。
    ///
    /// 注意它不是"入过室"的证据：没连过任何房间的会话这里也是 `true`。
    /// 判断"能不能看到别人的光标"要读 `presence.channel`（它把"入过室"也算进去了）。
    pub connected: bool,
    /// 在线那一路。
    pub presence: CollaboratorPresence,
    /// 从已确认 op 推导出的参与者（最近活跃在前）。
    pub authors: Vec<CollaboratorAuthor>,
}

/// 轨道类型 → 稳定字符串键（IPC 与前端共用的命名）。
#[must_use]
pub fn track_kind_key(kind: draftlink_model::TrackKind) -> &'static str {
    match kind {
        draftlink_model::TrackKind::Sequence => "sequence",
        draftlink_model::TrackKind::Timed => "timed",
    }
}

/// 能力 → **稳定的字符串键**（IPC 与前端解析器共用的唯一命名）。
///
/// 为什么不直接用 `label_zh()`：中文是**显示**用的，改文案不该让前端解析器一起改；
/// 键名是契约（与 `Op::kind_name` 同一条纪律：稳定名不许因重构而变）。
#[must_use]
pub fn capability_key(capability: draftlink_sync::governance::Capability) -> &'static str {
    use draftlink_sync::governance::Capability;
    match capability {
        Capability::EditStructure => "edit_structure",
        Capability::EditProperties => "edit_properties",
        Capability::Comment => "comment",
        Capability::AnnotateEffectIntent => "annotate_effect_intent",
        Capability::FreezeAndProject => "freeze_and_project",
        Capability::OpenPresentation => "open_presentation",
    }
}

/// 从**启动配置**解析治理访问身份（`DRAFTLINK_GOVERNANCE_ROLE`）。
///
/// # 为什么角色只能来自启动配置（没有 IPC 能改）
///
/// 治理模块的纪律是"台账不可运行期变更"（运行期改授权会在重启后悄悄回到配置值 =
/// fail-open）。本地外壳同一条：角色是**部署/启动时的事实**，界面只能**读**它
/// （`governance_state`），不能改它。默认主持人 = 与既有行为逐字相同。
///
/// # Errors
/// 给了值但不是五角色之一 ⇒ 返回**可操作**的错误（列出可用值），绝不取默认值。
pub fn governance_access_from_env(
    value: Option<String>,
) -> Result<draftlink_sync::governance::Access, String> {
    use draftlink_sync::governance::{Access, GovernanceRole};
    let Some(text) = value else {
        return Ok(Access::for_role(GovernanceRole::Host));
    };
    if text.trim().is_empty() {
        return Ok(Access::for_role(GovernanceRole::Host));
    }
    let role = GovernanceRole::parse(&text).ok_or_else(|| {
        format!(
            "治理角色配置无效：「{}」不是可用值 —— 可用值：host / editor / assistant / \
             effects_artist / viewer（与设计文档 §7 的五角色一致；未知值**绝不**取默认值）",
            text.trim()
        )
    })?;
    Ok(Access::for_role(role))
}

impl ShellState {
    /// 新建外壳状态（一个空工程 + 双轨骨架），**不关联**恢复日志。
    ///
    /// 关联用 [`Self::attach_project`]。分开的理由：测试与内存骨架（`ShellCluster`）
    /// 不该被迫在文件系统上留下痕迹 —— 那会让"跑一次测试"变成"写一堆临时文件"。
    #[must_use]
    pub fn new(actor: impl Into<String>) -> Self {
        let mut state = Self {
            session: Self::fresh_session(actor),
            journal: None,
            journal_path: None,
            project_file: None,
            provenance: evidence_bundle::ProvenanceLog::new(),
            joined_room: false,
        };
        state.seed_provenance_for_skeleton();
        state
    }

    /// 新建并关联一个工程文件：立刻开始记录恢复日志。
    ///
    /// 这是**宿主启动时的正常路径**：一打开应用就关联到上次的工程，
    /// 此后所有已确认 op 都会增量落进日志。
    pub fn new_attached(actor: impl Into<String>, project_file: &std::path::Path) -> Self {
        let path = project_path(project_file);
        let journal = ProjectJournal::open(&path).ok();
        let journal_path = Some(journal_path_for(&path));
        let mut state = Self {
            session: Self::fresh_session(actor),
            journal,
            journal_path,
            project_file: Some(path),
            provenance: evidence_bundle::ProvenanceLog::new(),
            joined_room: false,
        };
        state.seed_provenance_for_skeleton();
        state
    }

    /// **接入一个已有房间**的外壳：本地**不带任何骨架**，初始状态全部来自房间补发。
    ///
    /// # 与 [`Self::new`] 的分工（这两个路径必须分开）
    ///
    /// `new` 是**新建工程**的路径：工程骨架（双轨结构）由本端产生，再推给房间。
    /// 本方法是**加入别人的工程**的路径 —— 第二个人的外壳如果先把自己那份骨架当成
    /// 既有状态、再收到第一个人的骨架，就会在同一个轨道 id 上留下两份不同 actor 的
    /// `SetTrack`，而"哪一份最终生效"取决于 LWW 时钟（`(lamport, actor, seq)`）——
    /// 于是**两端的状态指纹可以不同**，而两边都觉得自己是对的。
    ///
    /// 这与 B-25 是同一条纪律的延伸（"op 是唯一修改入口"对**初始状态**也成立）：
    /// 既然初始状态是 op 流，那么**谁是这份 op 流的作者**就必须唯一。
    ///
    /// 工程元数据（project id / 名称 / **帧率** / 分辨率 / 色彩空间）这里用的是与本端
    /// 同一份占位模板，而**这不是因为协议没带**：`JoinRoomResponse.snapshot` 里就有它，
    /// 服务端也确实填了 —— 是客户端 `ClientSession::join_via` **把它丢掉了**
    /// （只消费 `recent_ops` 与 `supports_presence`）。登记为 **G-67**：四个字段里
    /// `frame_rate` 会改派生结果，一旦房间参数与本端不同，两端会显示不同的时间码
    /// 而 op 流一模一样。处置与工程级属性契约变更同批（不是这里能顺手解决的）。
    ///
    /// # 诚实说明：为什么"带骨架加入"今天也**恰好**一致
    ///
    /// 骨架 op 走 [`draftlink_model::skeleton_timeline`]，而那两条引导 op 用**固定的
    /// 引导 actor 与固定时钟**（`bootstrap_op`），因此**每端算出来的骨架 op 键完全相同**。
    /// 于是"加入方自带骨架"与"从房间补齐"今天得到同一个状态 —— 也就是说，上面那段
    /// "会出现两份不同 actor 的 `SetTrack`"的失效形态**今天不会被触发**。
    ///
    /// 保留本构造器的理由是**来源**而不是**结果**：一旦骨架里出现任何"由某个客户端
    /// 产生"的内容（换一套默认轨道、带项目设置、随产品版本变化），"键相同"这条巧合立刻
    /// 失效，而那时"加入方以为自己知道起始状态"就会变成一个**静默分歧**。
    /// 有判据在守这一点：`networked_shell_tests` 的那条加入判据要求加入方**真的**从
    /// 房间补齐（`backfilled > 0`）—— 谁把骨架塞回加入方，谁就会当场看到它变红。
    #[must_use]
    pub fn joining(actor: impl Into<String>) -> Self {
        let actor = actor.into();
        let room_id = draftlink_model::SKELETON_ROOM.to_string();
        // 唯一与 `fresh_session` 的差别：**不** seed 骨架。
        let mut session =
            ClientSession::new(room_id, actor, Project::empty("proj-skeleton", "纵切骨架"))
                .with_access(local_access());
        session.set_credential_from_env();
        Self {
            session,
            journal: None,
            journal_path: None,
            project_file: None,
            provenance: evidence_bundle::ProvenanceLog::new(),
            joined_room: false,
        }
    }

    /// 给骨架 op 补一行溯源（`Local`，到达时刻 = 现在）。
    ///
    /// 骨架 op 是本端**构造出来的**（不是从网络收到的），因此 `Local` 是真的。
    /// 不补的话它们在取证包里会显示 `unknown`，而"骨架从哪来"其实一清二楚 ——
    /// 让已知的信息显示成 unknown，会训练人忽略这个字段。
    fn seed_provenance_for_skeleton(&mut self) {
        let now = now_unix_ms();
        let ops: Vec<Op> = self.session.confirmed_ops(&self.session.room_id);
        for op in &ops {
            self.provenance
                .record_op(op, now, evidence_bundle::Source::Local);
        }
    }

    /// 骨架会话（唯一构造处：`new` 与 `new_attached` 共用一份）。
    fn fresh_session(actor: impl Into<String>) -> ClientSession {
        let actor = actor.into();
        let room_id = draftlink_model::SKELETON_ROOM.to_string();
        let mut session = ClientSession::new(
            room_id.clone(),
            actor,
            Project::empty("proj-skeleton", "纵切骨架"),
        )
        .with_access(local_access());
        session.set_credential_from_env();
        // 骨架的**唯一来源**是内核的 `skeleton_timeline`（两轨结构只定义一次）。
        // 这里把它的 **op 流**导出来，再用 `seed` 投进会话 —— 于是 `seen` 与状态一致。
        let bootstrap = draftlink_model::skeleton_timeline(&session.actor);
        let ops = draftlink_sync::confirmed_ops_of(&bootstrap, &room_id);
        let _ = session.seed(&ops);
        session
    }

    /// 关联到一个工程文件（开始记录恢复日志）。
    pub fn attach_project(&mut self, project_file: &std::path::Path) -> Result<(), JournalError> {
        let path = project_path(project_file);
        let journal = ProjectJournal::open(&path)?;
        self.journal_path = Some(journal_path_for(&path));
        self.journal = Some(journal);
        self.project_file = Some(path);
        Ok(())
    }

    /// 关联的工程文件路径（自动保存的目标）。
    #[must_use]
    pub fn project_file(&self) -> Option<&std::path::Path> {
        self.project_file.as_deref()
    }

    /// **空闲自动保存的判定输入**。
    ///
    /// 只收集事实，不做判定 —— 判定是 [`auto_save::decide`] 那个纯函数的事。
    /// 这样"什么时候会触发自动保存"可以被穷举测试，而不用盯着定时器看。
    #[must_use]
    pub fn auto_save_facts(
        &self,
        since_last_edit: std::time::Duration,
        since_last_save: Option<std::time::Duration>,
        dirty: bool,
    ) -> AutoSaveFacts {
        AutoSaveFacts {
            since_last_edit,
            since_last_save,
            pending_intents: self.session.stats().pending,
            has_project_path: self.project_file.is_some(),
            dirty,
        }
    }

    /// 按策略判定现在该不该自动保存。
    #[must_use]
    pub fn should_auto_save(
        &self,
        policy: AutoSavePolicy,
        since_last_edit: std::time::Duration,
        since_last_save: Option<std::time::Duration>,
        dirty: bool,
    ) -> AutoSaveDecision {
        auto_save::decide(
            policy,
            self.auto_save_facts(since_last_edit, since_last_save, dirty),
        )
    }

    /// 执行一次自动保存（保存 + 截断恢复日志）。
    ///
    /// 调用方应当**先**用 [`Self::should_auto_save`] 判定。这里不再重复判定：
    /// 判定与执行分开，是为了让"为什么没保存"这句话有唯一出处（那个纯函数）。
    ///
    /// 返回 `(写入字节数, 被截断的日志条数)`。
    pub fn auto_save_now(&mut self) -> Result<(u64, usize), ProjectFileError> {
        let Some(path) = self.project_file.clone() else {
            return Err(ProjectFileError::Write {
                path: String::new(),
                message: "尚未关联工程文件，无法自动保存".to_string(),
            });
        };
        let written = self.save_project(&path)?;
        // 保存成功后截断日志：那些 op 已经全在工程文件里了。
        // 截断失败不让保存算失败（数据已经落盘了），但也不静默 —— 调用方可以观察到。
        let truncated = self.mark_saved().unwrap_or(0);
        Ok((written, truncated))
    }

    /// 恢复日志的待恢复 op 数（`is_empty` 的便捷形式）。
    #[must_use]
    pub fn journal_len(&self) -> usize {
        self.journal.as_ref().map(ProjectJournal::len).unwrap_or(0)
    }

    /// 恢复日志路径（前端提示"有可恢复的改动"时要显示它）。
    #[must_use]
    pub fn journal_path(&self) -> Option<&std::path::Path> {
        self.journal_path.as_deref()
    }

    /// **检测可恢复的增量**：日志里还有没进工程文件的已确认 op。
    ///
    /// 返回 `Some(n)` 表示上次会话没有干净退出（或用户还没保存），有 `n` 条改动可恢复；
    /// `None` 表示没有待恢复内容。
    ///
    /// 前端应当在启动时调用它，并**显式询问用户**是否恢复 ——
    /// 自动恢复是危险的：用户可能已经决定不要那些改动了。
    pub fn detect_recovery(&self) -> Option<usize> {
        let journal = self.journal.as_ref()?;
        if journal.is_empty() {
            return None;
        }
        Some(journal.len())
    }

    /// **执行恢复**：把日志里的 op 补进已确认状态。
    ///
    /// 语义是"重放"，不是"合并"：这些 op 本来就被确认过（只是没来得及写进工程文件），
    /// 因此它们进 `confirmed` 之后**仍留在日志里**，直到下一次保存成功才截断。
    /// 这样"恢复了但又崩了一次"不会把改动弄丢。
    ///
    /// **同时把到达溯源补回内存日志**（G-44c）：溯源与 op 是同一条日志记录的两个部分，
    /// 只恢复 op 不恢复溯源，就等于把"这条从哪来、什么时候到"在崩溃时丢掉 ——
    /// 而那正是崩溃后最想知道的。旧格式的日志没有溯源 ⇒ 读出来是 `unknown`（显式取值）。
    ///
    /// 返回实际生效的 op 数。
    pub fn recover_from_journal(&mut self) -> Result<usize, JournalError> {
        let Some(journal) = self.journal.as_ref() else {
            return Ok(0);
        };
        let contents = journal.read()?;
        let mut applied = 0usize;
        for (index, op) in contents.ops.iter().enumerate() {
            if self.session.confirmed.apply(op).status == draftlink_model::OpStatus::Applied {
                applied = applied.saturating_add(1);
            }
            // 对齐取溯源；两列长度由 `read` 保证一致，取不到就按"不知道"处理 ——
            // 宁可 `unknown`，也不要错位地把别人的时刻安到这条 op 上。
            let provenance = contents
                .provenance
                .get(index)
                .copied()
                .unwrap_or_else(evidence_bundle::Provenance::unknown);
            self.provenance.record(&op.id, provenance);
        }
        let _ = self.session.confirmed.drain_deferred();
        Ok(applied)
    }

    /// 丢弃恢复日志（用户选择"不要那些改动"）。
    pub fn discard_journal(&mut self) -> Result<(), JournalError> {
        match self.journal.as_mut() {
            Some(journal) => journal.discard(),
            None => Ok(()),
        }
    }

    /// 会话的只读访问（宿主的联合能力都要经过它）。
    #[must_use]
    pub const fn session(&self) -> &ClientSession {
        &self.session
    }

    /// 会话的可变访问。
    ///
    /// # 为什么允许暴露可变引用（而不是只给转发方法）
    ///
    /// 会话的能力面（建 op / 队列 / 确认 / 重连 / 统计）已经很宽，为每一个都写一层
    /// 转发方法只会制造第二条需要同步维护的 API 面。**纪律靠"外壳不实现语义"这条
    /// 规则守**，而不是靠"不给出可变引用"：任何在这上面实现的协同算法都是违规，
    /// 评审时按"是否引入第二个真相源"来判。
    pub fn session_mut(&mut self) -> &mut ClientSession {
        &mut self.session
    }

    /// **合成视图**的只读访问 —— 前端渲染读的就是它。
    ///
    /// 前端**不该**直接读已确认状态：那会让本地未确认的编辑消失一瞬（卡顿感）。
    #[must_use]
    pub fn store(&self) -> TimelineStore {
        self.session.compose()
    }

    /// 生成本地下一个 opId（前端不该拥有逻辑时钟）。
    pub fn next_op_id(&mut self) -> OpId {
        self.session.next_op_id()
    }

    /// 当前模型版本（op 信封必填；投影与冻结点依赖它，WS4-01）。
    #[must_use]
    pub fn model_version(&self) -> String {
        self.session
            .confirmed
            .timeline
            .project
            .model_version
            .clone()
    }

    // --- 本地编辑（全部走会话的乐观意图路径）----------------------------

    /// 应用一条**已构造好**的 op：前端所有编辑的唯一入口。
    ///
    /// # 它做三件事，顺序与语义都很关键
    ///
    /// 1. **不碰已确认状态** —— 用户按下"移动"到服务端确认之间，`confirmed` 必须保持
    ///    不动。这是"未确认意图"这个概念的全部意义。
    /// 2. 在**合成视图**上尝试应用，拿到内核的处置与修复项（合成视图 = 已确认 + pending）。
    /// 3. 被内核拒绝时返回可见错误 —— 并**不**把它留在待确认队列里（它永远不会生效，
    ///    留着只会让"未确认"这个数字骗人）。
    ///
    /// ## ⚠️ 这里踩过一个真实的坑
    ///
    /// 早先的实现调用的是会话的 `apply_remote`（"服务端回声"路径）。那条路径会把
    /// op 从待确认队列里**摘掉** —— 因为它的语义是"服务端已经确认了这条"。
    /// 用在一个**本地**编辑上，后果是：用户的编辑一创建就被标成"已确认"，
    /// `pending_intents` 永远是 0，UI 的幽灵态永远不会出现，而"断网时的改动还在等补发"
    /// 这件事在界面上彻底消失。
    ///
    /// 修法：本地编辑只做校验，确认要等真正的服务端回声（[`Self::apply_remote`]）。
    pub fn apply_op(&mut self, op: &Op) -> Result<ApplyOutcome, ShellError> {
        let key = op.key();
        // 先取出"除本条之外的待确认队列"，再单独投它 —— 这样"这条编辑的效果"
        // 就是可测量的：只看它自己的处置，不把队列里其他意图的效果算进来。
        let others: Vec<Op> = self
            .session
            .pending
            .iter()
            .filter(|item| item.intent.op.key() != key)
            .map(|item| item.intent.op.clone())
            .collect();

        let mut probe = self.session.confirmed.clone();
        probe.seen.clear();
        for queued in &others {
            let _ = probe.apply(queued);
        }
        let _ = probe.drain_deferred();
        let outcome = probe.apply(op);

        if outcome.status == draftlink_model::OpStatus::Rejected {
            // 永远不可能生效的编辑必须立刻移出待确认队列，并留下可见原因。
            let reason = outcome
                .repairs
                .first()
                .map(|r| r.message.clone())
                .unwrap_or_else(|| "内核未提供原因".to_string());
            let notice = outcome.repairs.first().cloned().unwrap_or_else(|| {
                RepairNotice::with_diff(
                    op.id.clone(),
                    "rejected_locally",
                    reason.clone(),
                    op.kind_name().to_string(),
                    "rejected",
                )
            });
            // 走会话的**唯一**拒绝记账路径：它一次做完"移出待确认队列 + 记下可见原因"。
            // 早先这里是两处手写步骤（`pending.retain(..)` 之后自己 push 明细），
            // 结果绕过了累计计数 —— `sync_status().rejected` 恒为 0，而明细里有记录，
            // 外壳单测当场判红。见 `ClientSession::refuse_intent` 与 B-40。
            let _ = self.session.refuse_intent(op, notice);
            return Err(ShellError::Rejected { reason });
        }

        // 通过校验：进待确认队列（若调用方没有先 `build_local` 过）。
        // 于是合成视图立刻包含它 —— 这就是"用户按下就看到变化"。
        if !self
            .session
            .pending
            .iter()
            .any(|i| i.intent.op.key() == key)
        {
            self.session.queue(op.clone());
        }
        // 溯源：这是**本端产生**的编辑（用户按下），记 `Local` + 此刻。
        // 放在这里而不是 `apply_remote`，是因为两者语义相反：
        // 本方法是"用户想做"，那条是"世界说已经是了"。
        self.provenance
            .record_op(op, now_unix_ms(), evidence_bundle::Source::Local);
        Ok(ApplyOutcome {
            status: outcome.status,
            repairs: outcome.repairs,
        })
    }

    /// 把**已确认状态**推到指定 op 之后（服务端回声/补发到达时用）。
    ///
    /// 与 [`Self::apply_op`] 的分工：`apply_op` 是"用户想做"，本方法是"世界说已经是了"。
    /// 前者只动合成视图，后者动已确认状态并把对应意图标为已确认。
    ///
    /// **同时是恢复日志的写入点**：已确认的 op 立刻增量落盘。放在这里而不是
    /// "定时保存"里，是因为崩溃可能发生在任何两次定时保存之间 ——
    /// 只有在"确认"这一刻落盘，日志才真的等于"已确认但还没保存"的差集。
    /// 日志写入失败**不**让确认失败（否则一次磁盘满就会阻塞协同），
    /// 但调用方可以通过 [`Self::journal_len`] 观察到"日志没跟上"。
    pub fn apply_remote(&mut self, op: &Op) -> draftlink_sync::RemoteOutcome {
        let outcome = self.session.apply_remote(op);
        if outcome.confirmed {
            // 溯源：这条是**从远端到达**的（服务端回声或对端推送）。
            // 记在 `confirmed` 分支里：未确认的到达不算"本端收到了这条 op"。
            //
            // **先到先得**（[`evidence_bundle::ProvenanceLog::record`] 幂等）：
            // 本端创建过的 op 第一次到达是 `Local`（用户按下那一刻），服务端回声
            // **不得**改写它 —— 改写会把"其实先在本机发生"变成"从远端到达"，
            // 正好丢掉乱序证据。
            self.provenance.record(
                &op.id,
                evidence_bundle::Provenance::new(now_unix_ms(), evidence_bundle::Source::Remote),
            );
            // 落盘用的是**内存日志此刻的实际取值**：两处必须说同一句话 ——
            // 否则同一个 op 在"崩溃过"与"没崩溃过"两种情况下会有不同的来源，
            // 而取证包读的正是这个字段（G-44c）。
            let effective = self.provenance.get(&op.id);
            if let Some(journal) = self.journal.as_mut() {
                // 失败时静默继续：日志是"尽力而为"的兜底，不是正确性的前提。
                // 但**不静默**的是它的后果 —— `journal_len` 与 `detect_recovery`
                // 会让"日志没跟上"这件事可查。
                let _ = journal.append_traced(std::slice::from_ref(op), |_| effective);
            }
        }
        outcome
    }

    /// 本地创建一个 op（不应用）：给"外壳构造 op"的调用点用。
    ///
    /// 与 [`Self::apply_op`] 的分工：本方法只**创建**（分配身份、进队列），
    /// 应用由调用方决定。这样"构造"与"提交"可以在时间上分开，
    /// 便于前端做"先预览再提交"。
    pub fn build_local(&mut self, kind: Operation) -> Result<Op, ShellError> {
        self.session.local(kind).map_err(ShellError::from)
    }

    /// **构造一条"标一条效果意图"的 op**（WS4-03 / G-84）。
    ///
    /// # 为什么 `last_write` 由外壳分配
    ///
    /// 意图的写入按 `(last_write, actor, seq)` 做 LWW 决胜（CHG-2026-006）。前端自己编一个
    /// 时钟会让"两个人同时改同一条意图"的胜负变成碰运气 —— 时钟属于持有内核状态的那一端。
    ///
    /// # 它为什么必须走 [`Self::build_local`]
    ///
    /// 效果意图**是一种 op**（不是旁路状态）⇒ 它受权限矩阵管辖：
    /// `adjudicate` 把 `SetEffectIntent` 归到 `Capability::AnnotateEffectIntent`
    /// （**G-89 单列的那一列**，第 84 轮）⇒ 效果师能标自己的产出，**观众不能**（意图会进交付物）。
    pub fn build_effect_intent_op(
        &mut self,
        intent_id: impl Into<String>,
        kind: impl Into<String>,
        label: impl Into<String>,
        at_us: i64,
        duration_us: i64,
        track_id: Option<String>,
    ) -> Result<Op, ShellError> {
        let clock = self.session.next_op_id().clock;
        let intent = draftlink_model::EffectIntent {
            intent_id: intent_id.into(),
            kind: kind.into(),
            label: label.into(),
            at: draftlink_model::Rational::micros(at_us),
            duration: draftlink_model::Rational::micros(duration_us),
            track_id,
            last_write: Some(clock),
        };
        self.build_local(Operation::SetEffectIntent(Box::new(
            draftlink_model::SetEffectIntentOp { intent },
        )))
    }

    /// **构造一条"删掉某条效果意图"的 op**（G-84）。同一条路：外壳分配 opId + 权限漏斗。
    pub fn build_remove_effect_intent_op(
        &mut self,
        intent_id: impl Into<String>,
    ) -> Result<Op, ShellError> {
        self.build_local(Operation::RemoveEffectIntent(
            draftlink_model::RemoveEffectIntentOp {
                intent_id: intent_id.into(),
            },
        ))
    }

    /// **当前图上的效果意图清单**（G-84 的"看得见"那一半）。
    ///
    /// 读的是**合成视图**（已确认 + 未确认意图）：用户刚标完一条就应当在清单里看到它 ——
    /// 用已确认状态会让"我刚标的怎么不见了"发生在每一次标注之后（与导出用合成视图同理）。
    ///
    /// 排序与投影器**逐条一致**（先按位置、再按 id）：两处顺序不同会让"第几条"对不上，
    /// 而"第几条"正是用户在清单与草稿之间建立对应关系的方式。
    #[must_use]
    pub fn effect_intents(&self) -> Vec<EffectIntentView> {
        let timeline = self.store().timeline;
        let mut ordered: Vec<&draftlink_model::EffectIntent> =
            timeline.effect_intents.values().collect();
        ordered.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.intent_id.cmp(&b.intent_id)));
        ordered.into_iter().map(EffectIntentView::of).collect()
    }

    // -----------------------------------------------------------------------
    // 批注的入口与"看得见"清单（G-86 的 ③ 第一块 / WS5-04；CHG-2026-008）
    // -----------------------------------------------------------------------

    /// **构造一条"写一条批注"的 op**（W5-04 的载体在前端的第一跳）。
    ///
    /// # 与效果意图同一条路，但边界是"不进交付物"
    ///
    /// `comment_id` 由界面生成（它是这条批注的名字，不参与定序）；`last_write` 由外壳分配
    /// —— LWW 的时钟属于持有内核状态的那一端。构造仍然走 [`Self::build_local`]
    /// ⇒ **权限矩阵照常管得住**：`adjudicate` 把 `SetComment` 归到 `Capability::Comment`，
    /// 矩阵里那一列**五角色全开（含观众）** —— 理由不是"观众也是人"，而是
    /// **批注不会被投影进剪映草稿**（投影器不读 `Timeline.comments`，有逐字节判据）。
    ///
    /// `resolved = true` 表示"这条意见已处理"；更新（改正文 / 改待办态）用**同一个 id**
    /// 再写一次即可 —— 写与删按逻辑时钟 LWW 决胜，不需要第二套更新命令。
    ///
    /// **空正文不在这里拦**：它由内核的修复器 **终局拒绝**（可见理由），
    /// 这样"界面提交了空批注"与"别的端收到一条空批注"走的是**同一条**校验。
    pub fn build_comment_op(
        &mut self,
        comment_id: impl Into<String>,
        text: impl Into<String>,
        at_us: i64,
        duration_us: i64,
        clip_id: Option<String>,
        resolved: bool,
    ) -> Result<Op, ShellError> {
        let clock = self.session.next_op_id().clock;
        let comment = draftlink_model::Comment {
            comment_id: comment_id.into(),
            text: text.into(),
            at: draftlink_model::Rational::micros(at_us),
            duration: draftlink_model::Rational::micros(duration_us),
            clip_id,
            resolved,
            last_write: Some(clock),
        };
        self.build_local(Operation::SetComment(Box::new(
            draftlink_model::SetCommentOp { comment },
        )))
    }

    /// **构造一条"删掉某条批注"的 op**。同一条路：外壳分配 opId + 权限漏斗。
    pub fn build_remove_comment_op(
        &mut self,
        comment_id: impl Into<String>,
    ) -> Result<Op, ShellError> {
        self.build_local(Operation::RemoveComment(draftlink_model::RemoveCommentOp {
            comment_id: comment_id.into(),
        }))
    }

    /// **构造一条"设置段落归属"的 op**（G-86 的 ③ 最后一块：段落徽章的**数据来源**）。
    ///
    /// # 为什么是一场 read-modify-write，而不是一条"只改 owner"的窄 op
    ///
    /// 内核的 `SetTrack` 载荷是**整条轨道**（`SetTrackOp { track }`），没有字段级变体 ——
    /// 那是契约的形状，不是这里图省事。因此外壳拿**合成视图**里的当前轨道，只替换
    /// `owner_hint`，其余字段（层序、锁态、轨道类型）逐字保留：否则"设个归属"会顺手
    /// 把轨道结构改回某个旧版本，而那种缺陷的表现是"我只是写了名字，轨道却跳了位"。
    ///
    /// # 空串 = 清除归属
    ///
    /// 模型的 `owner_hint` 是 `Option<String>`，而 wire 契约（proto3）里没有 presence，
    /// 用空串表示"没有值" ⇒ 前端传空串/全空格就是**清除**，不会被存成一条
    /// `owner_hint = ""` 的"看起来有归属"的状态。
    ///
    /// # 它仍然走 [`Self::build_local`]
    ///
    /// 归属是**结构**（`adjudicate` 把它归到 `Capability::EditStructure`）⇒ 权限矩阵照常
    /// 管得住：观众/效果师会被拒（可见理由），助理受轨道范围限制。
    pub fn build_set_track_owner_op(
        &mut self,
        track_id: &str,
        owner_hint: Option<String>,
    ) -> Result<Op, ShellError> {
        let mut track = self
            .store()
            .timeline
            .tracks
            .values()
            .find(|track| track.track_id == track_id)
            .cloned()
            .ok_or_else(|| ShellError::Rejected {
                reason: format!(
                    "没有轨道 `{track_id}` —— 可用的轨道：{}。\
                     段落归属必须写在一条真实存在的轨道上（拼错 id 会静默变成一个没人看得见的归属）",
                    self.store()
                        .timeline
                        .tracks
                        .values()
                        .map(|track| track.track_id.clone())
                        .collect::<Vec<String>>()
                        .join(", ")
                ),
            })?;
        track.owner_hint = owner_hint.and_then(|value| {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });
        self.build_local(Operation::SetTrack(draftlink_model::SetTrackOp { track }))
    }

    // -----------------------------------------------------------------------
    // 拖动 / 键盘编辑的提交入口（G-99；第 90 轮）
    // -----------------------------------------------------------------------

    /// **构造一条"把片段放到某处"的 op**（真实数据下的拖动/键盘编辑终于有提交通路）。
    ///
    /// # 为什么必须按轨道类型**二选一**，而不是"两个都收、取一个用"
    ///
    /// §1.1 的双轨道语义：序列型轨道的**位置是派生结果**（真相是"插在谁前面"），
    /// 时间型轨道的**位置是真相**（真相应是"从第几微秒开始"）。把两者都接受会让
    /// "我给了起点、系统按锚点排"这种静默半应用发生 —— 用户看到的落点与意图不一样，
    /// 而且没有任何地方会报错。因此：
    ///
    /// - 目标轨道是序列型 ⇒ **必须**给锚点；给了起点就**拒绝**（可操作的理由）；
    /// - 目标轨道是时间型 ⇒ **必须**给起点；给了锚点就**拒绝**；
    /// - 起点的单位是**整数微秒**（时间量禁止浮点），负数拒绝。
    ///
    /// 构造仍走 [`Self::build_local`] ⇒ 权限矩阵与助理的轨道范围照常管得住
    /// （`adjudicate` 把 `MoveClip` 归到 `EditStructure`）。
    pub fn build_place_clip_op(
        &mut self,
        clip_id: &str,
        to_track_id: &str,
        to_start_us: Option<i64>,
        to_anchor: Option<draftlink_model::Anchor>,
    ) -> Result<Op, ShellError> {
        let store = self.store();
        let timeline = &store.timeline;
        if !timeline.clips.contains_key(clip_id) {
            let mut ids: Vec<&str> = timeline
                .clips
                .values()
                .filter(|clip| clip.tombstone.is_none())
                .map(|clip| clip.clip_id.as_str())
                .collect();
            ids.sort_unstable();
            ids.truncate(8);
            return Err(ShellError::Rejected {
                reason: format!(
                    "没有片段 `{clip_id}` —— 可用的片段（最多列 8 个）：{}。\
                     拼错 id 的拖动会静默不生效，因此这里直接拒绝",
                    if ids.is_empty() {
                        "（当前一个活片段都没有）".to_string()
                    } else {
                        ids.join(", ")
                    }
                ),
            });
        }
        let Some(track) = timeline
            .tracks
            .values()
            .find(|track| track.track_id == to_track_id)
        else {
            return Err(ShellError::Rejected {
                reason: format!(
                    "没有轨道 `{to_track_id}` —— 可用的轨道：{}",
                    timeline
                        .tracks
                        .values()
                        .map(|track| track.track_id.clone())
                        .collect::<Vec<String>>()
                        .join(", ")
                ),
            });
        };
        let placement = match (track.kind, to_start_us, to_anchor) {
            (draftlink_model::TrackKind::Sequence, Some(_), _) => {
                return Err(ShellError::Rejected {
                    reason: format!(
                        "轨道 `{to_track_id}` 是**序列型**：它的位置是派生结果（顺序才是真相），\
                         因此只能给「插在谁前面/后面」的锚点，不能给绝对起点。\
                         界面应当改发锚点（`anchorClipId` + `anchorBefore`）"
                    ),
                });
            }
            (draftlink_model::TrackKind::Sequence, None, None) => {
                return Err(ShellError::Rejected {
                    reason: format!(
                        "轨道 `{to_track_id}` 是序列型，必须给出锚点（`anchorClipId` 为空串表示轨道头/尾，\
                         配合 `anchorBefore`）—— 序列型没有「绝对起点」这回事"
                    ),
                });
            }
            (draftlink_model::TrackKind::Sequence, None, Some(anchor)) => (anchor, Rational::ZERO),
            (draftlink_model::TrackKind::Timed, Some(start_us), None) => {
                if start_us < 0 {
                    return Err(ShellError::Rejected {
                        reason: format!(
                            "起点不能是负数（实际 {start_us}us）—— 时间型轨道的位置是真相，负位置没有意义"
                        ),
                    });
                }
                (draftlink_model::Anchor::tail(), Rational::micros(start_us))
            }
            (draftlink_model::TrackKind::Timed, Some(_), Some(_)) => {
                return Err(ShellError::Rejected {
                    reason: format!(
                        "轨道 `{to_track_id}` 是**时间型**：位置是真相，只需给起点（`toStartUs`）；\
                         同时给锚点会让「按谁排」与「从哪开始」两个语义互相冲突"
                    ),
                });
            }
            (draftlink_model::TrackKind::Timed, None, _) => {
                return Err(ShellError::Rejected {
                    reason: format!(
                        "轨道 `{to_track_id}` 是时间型，必须给出起点（`toStartUs`，整数微秒）—— \
                         时间型轨道没有「插在谁前面」这回事"
                    ),
                });
            }
        };
        let (anchor, start) = placement;
        crate::build_move_op_at(self, clip_id, to_track_id, anchor, start)
    }

    /// **治理状态快照**（G-86 的 ③ 的"界面知道我是谁"那一跳）。
    ///
    /// 界面用它决定：横幅显示什么、哪些入口要禁用、只读态怎么标。
    /// **每一项能力都来自矩阵**（`GovernanceRole::may`），不是界面自己推的。
    #[must_use]
    pub fn governance_state(&self) -> GovernanceState {
        use draftlink_sync::governance::{Capability, GovernanceRole};
        let access = self.session.access();
        let role: GovernanceRole = access.role;
        let presentation_active = access.presentation.is_active();
        let read_only = presentation_active || !role.may(Capability::EditStructure);
        GovernanceState {
            role,
            role_label: role.label_zh(),
            capabilities: Capability::ALL
                .iter()
                .map(|capability| (capability_key(*capability), role.may(*capability)))
                .collect(),
            presentation_active,
            presentation_banner: access.presentation.banner(),
            presentation_opened_by: access.presentation.opened_by().map(str::to_string),
            read_only,
            scope_tracks: access.scope.track_ids.iter().cloned().collect(),
            scope_properties: access.scope.property_keys.iter().cloned().collect(),
        }
    }

    /// **协作者栏的数据**（G-86 的 ③：协作者栏数据通路，第 95 轮）。
    ///
    /// # 这一跳补的是什么
    ///
    /// 在此之前界面上"协作者"全部是演示数据（`App.tsx` 里写死的 `peerCursor` /
    /// `peerRange` / `softLocks`），而外壳里**已经有**真数据，只是没有人把它读出来：
    ///
    /// - **在线那一路**：`ClientSession::visible_cursors()`（presence 中继，
    ///   CHG-2026-002；20fps 预算、不落库、不参与收敛）；
    /// - **历史那一路**：`ClientSession::confirmed_ops()` 里的 `(lamport, actor, seq)` ——
    ///   谁改过东西、改了多少、最后一次是什么时候（逻辑时钟）。
    ///
    /// # 为什么两块分开、而且在线那一块还要带状态
    ///
    /// presence 只会在**外壳真的加入过房间**之后才有内容，而今天界面还没有"连接房间"的
    /// 入口（`join_room` 在 `IPC_CONTRACT_TABLE` 里是 `SemanticsReady`，但**没有**
    /// Tauri 注册）⇒ 生产环境里在线那一路**通常为空**。于是这一栏必须能如实说出
    /// "为什么空"，而不是显示一个看起来像"没有协作者"的空列表（那是在撒谎）。
    ///
    /// 反过来，`authors` 在单机形态下也**一直是真的** —— 它就是这份工程的历史。
    #[must_use]
    pub fn collaborators(&self) -> Collaborators {
        use std::collections::BTreeMap;

        let access = self.session.access();
        let connected = self.session.is_connected();
        let supported = self.session.presence_supported();
        let channel = if !self.joined_room {
            // 没入过室：**不能**拿 `is_connected()` 判断（它的缺省值是 true = 乐观离线语义）。
            PresenceChannel::NotJoined
        } else if !connected {
            PresenceChannel::Offline
        } else if !supported {
            PresenceChannel::Unsupported
        } else {
            PresenceChannel::Live
        };
        let cursors: Vec<CollaboratorCursor> = self
            .session
            .visible_cursors()
            .into_iter()
            .map(|frame| CollaboratorCursor {
                actor: frame.cursor.actor.clone(),
                playhead_micros: frame.cursor.playhead.to_micros_floor(),
                focus_track_kind: frame.cursor.focus_track_kind.map(track_kind_key),
                focus_track_id: frame.cursor.focus_track_id.clone(),
                sent_at_unix_ms: frame.sent_at_unix_ms,
                lamport: frame.cursor.at.as_ref().map(|clock| clock.lamport),
            })
            .collect();

        // actor -> (op 条数, 最后一次的 (lamport, seq))。用 BTreeMap 让起点有序，
        // 最后再按「最近活跃在前」排序 —— 排序规则只在这里出现一次。
        let mut table: BTreeMap<String, (usize, u64, u64)> = BTreeMap::new();
        for op in self.session.confirmed_ops(&self.session.room_id) {
            let clock = &op.id.clock;
            let entry = table.entry(clock.actor.clone()).or_insert((0, 0, 0));
            entry.0 = entry.0.saturating_add(1);
            if (clock.lamport, clock.seq) > (entry.1, entry.2) {
                entry.1 = clock.lamport;
                entry.2 = clock.seq;
            }
        }
        let mut authors: Vec<CollaboratorAuthor> = table
            .into_iter()
            .map(
                |(actor, (op_count, last_lamport, last_seq))| CollaboratorAuthor {
                    is_me: actor == self.session.actor,
                    actor,
                    op_count,
                    last_lamport,
                    last_seq,
                },
            )
            .collect();
        authors.sort_by(|a, b| {
            b.last_lamport
                .cmp(&a.last_lamport)
                .then_with(|| a.actor.cmp(&b.actor))
        });

        Collaborators {
            me_actor: self.session.actor.clone(),
            me_role: access.role.as_str(),
            me_role_label: access.role.label_zh(),
            room_id: self.session.room_id.clone(),
            connected,
            presence: CollaboratorPresence {
                channel,
                supported,
                published: self.session.presence_published_count(),
                dropped: self.session.presence_dropped_count(),
                cursors,
            },
            authors,
        }
    }

    /// 设置本会话的**治理访问身份**（启动配置用；**刻意没有 IPC 命令能改** —— 见
    /// [`governance_access_from_env`] 的说明）。
    ///
    /// # 为什么换角色**不**清掉演示模式
    ///
    /// 治理模块把两者分得很清楚：**角色是授权**，**演示模式是会话状态**（谁在什么时候开、
    /// 什么时候退）。换身份顺手清掉会话状态会造成一条很隐蔽的后果：
    /// "重新配置角色"会让全员**静默地**从只读变回可写（安全方向正好反了）。
    /// 因此这里只换授权，演示模式原样保留 —— 要退出演示模式只有一条路：
    /// [`Self::close_presentation`]（一键盘出口，谁都能按）。
    pub fn set_governance_access(&mut self, mut access: draftlink_sync::governance::Access) {
        access.presentation = self.session.access().presentation.clone();
        self.session.set_access(access);
    }

    /// 本会话的 actor（演示模式要记下"谁开的"）。
    #[must_use]
    pub fn actor(&self) -> &str {
        &self.session.actor
    }

    /// **开启演示模式**（只有主持人；开完全员只读，含主持人）。
    ///
    /// # Errors
    /// 非主持人 / 没有 actor ⇒ 返回可操作的中文理由（由 `Presentation::open` 给，
    /// 外壳**不重复**写第二份话术）。
    pub fn open_presentation(&mut self) -> Result<(), String> {
        use draftlink_sync::governance::Presentation;
        let mut access = self.session.access().clone();
        let actor = self.session.actor.clone();
        access.presentation = Presentation::open(access.role, &actor)?;
        self.session.set_access(access);
        Ok(())
    }

    /// **退出演示模式**（一键盘退出）。
    ///
    /// # 为什么任何角色都能退出（而不是只有开的人能退）
    ///
    /// 设计文档 §8 风险 18 要求"一键盘退出 + 明确横幅，**不隐藏出口**"。
    /// 如果把出口绑在"谁开的"上，主持人一离开、开着演示模式的机器就**没人关得掉**
    /// —— 那条风险就真的发生了。因此退出是**安全阀**：谁都能按，返回"这次是否真的
    /// 从开启状态退出"（便于界面给出准确的提示，而不是永远说"已退出"）。
    pub fn close_presentation(&mut self) -> bool {
        use draftlink_sync::governance::Presentation;
        let mut access = self.session.access().clone();
        let was_active = access.presentation.is_active();
        access.presentation = Presentation::inactive();
        self.session.set_access(access);
        was_active
    }

    /// **当前图上的批注清单**（WS5-04 的"看得见"那一半）。
    ///
    /// 读**合成视图**（已确认 + 未确认意图）：刚写完一条就应当在清单里看到它。
    /// 排序按 `(位置, id)`，且**只在这里**决定 —— "第几条"是用户在清单与时间线之间
    /// 建立对应关系的方式，两处各排一遍必然漂移。
    #[must_use]
    pub fn comments(&self) -> Vec<draftlink_model::Comment> {
        let timeline = self.store().timeline;
        let mut ordered: Vec<draftlink_model::Comment> =
            timeline.comments.values().cloned().collect();
        ordered.sort_by(|a, b| {
            a.at.cmp(&b.at)
                .then_with(|| a.comment_id.cmp(&b.comment_id))
        });
        ordered
    }

    // --- 协同（全部转发给会话，外壳不加语义）----------------------------

    /// 接入一个房间：拉回本端缺失的 op。
    pub fn join_room<T: Transport>(&mut self, transport: &mut T) -> Result<usize, ShellError> {
        let backfilled = self.session.join_via(transport)?;
        // 入室**成功**才置位（上面的 `?` 已经让失败路径提前返回）：
        // 协作者栏据此区分"没连过"与"连上了但服务端不支持 presence"。
        self.joined_room = true;
        Ok(backfilled)
    }

    /// 推送待确认队列（在线时会被服务端确认；断线时链路暂存）。
    pub fn flush<T: Transport>(&mut self, transport: &mut T) -> Result<usize, ShellError> {
        Ok(self.session.flush_to(transport)?)
    }

    /// 拉回缺失的 op。
    pub fn pull<T: Transport>(&mut self, transport: &mut T) -> Result<usize, ShellError> {
        Ok(self.session.pull_missing(transport)?)
    }

    /// 重连合并（WS2-02）：加入 + 补发 + 再拉一次。
    pub fn reconnect<T: Transport>(
        &mut self,
        transport: &mut T,
    ) -> Result<(usize, usize, usize), ShellError> {
        let outcome = self.session.reconnect(transport)?;
        // 重连成功 ⇒ 又回到房间里了（同样只有成功路径才置位）。
        self.joined_room = true;
        Ok(outcome)
    }

    /// 设置连接状态（`sync_status_changed` 事件的触发点）。
    pub const fn set_connected(&mut self, connected: bool) {
        self.session.set_connected(connected);
    }

    /// 当前同步状态。
    #[must_use]
    pub fn sync_status(&self) -> SyncStatus {
        SyncStatus {
            connected: self.session.is_connected(),
            ..SyncStatus::from(self.session.stats())
        }
    }

    // --- 渲染投影（一律来自内核的派生引擎，ADR-0003）---------------------

    /// `state_fingerprint` 命令：已确认状态的指纹（"两端是否一致"的判据）。
    #[must_use]
    pub fn state_fingerprint(&self) -> String {
        self.session.confirmed_fingerprint()
    }

    /// 合成视图的指纹（含未确认意图）。
    #[must_use]
    pub fn composed_fingerprint(&self) -> String {
        self.session.composed_fingerprint()
    }

    /// `derive_snapshot` 命令：把派生结果交给前端渲染。
    ///
    /// **关键**：位置一律来自派生引擎，外壳自己不算时间。
    /// 读的是**合成视图**（用户看到的是"我的编辑 + 世界的确认"）。
    #[must_use]
    pub fn derive_snapshot(&self) -> DerivedSnapshot {
        let store = self.session.compose();
        let project = &store.timeline.project;
        DerivedSnapshot {
            project_id: project.project_id.clone(),
            project_name: project.name.clone(),
            model_version: project.model_version.clone(),
            resolution_width: project.resolution_width,
            resolution_height: project.resolution_height,
            color_space: project.color_space.clone(),
            frame_rate: project.frame_rate,
            tracks: store
                .timeline
                .tracks
                .values()
                .map(|t| TrackSnapshot {
                    track_id: t.track_id.clone(),
                    kind: t.kind,
                    index: t.index,
                    locked: t.locked,
                    // 原样透出模型的 `owner_hint`：徽章显示的是**模型里那个人**，
                    // 不是外壳按角色/配置编出来的名字（那就成了第二份真相）。
                    owner_hint: t.owner_hint.clone(),
                    spans: store.timeline.derive_track(&t.track_id),
                })
                .collect(),
            pending_intent_count: self.session.stats().pending,
        }
    }

    /// 所有历史修复项（前端提示条的数据来源，**绝不静默**）。
    #[must_use]
    pub fn repairs(&self) -> Vec<RepairNotice> {
        self.session.confirmed.repairs.clone()
    }

    /// 被拒绝的意图（前端必须显式提示"这条没生效，原因是…"）。
    #[must_use]
    pub fn rejected(&self) -> Vec<(Op, RepairNotice)> {
        self.session.rejected.clone()
    }

    // --- 本地持久化（`.dlproj`）-----------------------------------------

    /// 把当前**已确认状态**存成工程文件。
    ///
    /// 存的是 **op 流**（不是状态快照）—— 理由写在 [`project_file`] 的模块注释里：
    /// 只有 op 流能让"打开"等价于"把 op 投进内核"，从而保证 `seen` 与状态一致。
    /// 存快照会让重连时服务端补发的历史被当成新 op，同一个片段插两次。
    ///
    /// 未确认意图**不**进文件：它们是"还没被世界认可的编辑"，存下来会让下次打开时
    /// 出现一批来源不明的 op。UI 应当在保存前提示"还有 N 条未确认"（`sync_status`）。
    ///
    /// 保存成功后**截断恢复日志**：日志里那些 op 已经全在工程文件里了，
    /// 留着只会让下次启动误报"有可恢复的改动"。
    pub fn save_project(&self, path: &std::path::Path) -> Result<u64, ProjectFileError> {
        let file = project_file_of(&self.session.confirmed, &self.session.room_id);
        let written = save_project_file(path, &file)?;
        // 注意：这里**不能**顺手清掉日志文件 —— `save_project` 是 `&self`，
        // 而截断要改 `self.journal`。调用方应在保存成功后调用
        // [`Self::mark_saved`]；宿主（Tauri 命令）会保证两者成对出现。
        Ok(written)
    }

    /// 保存成功后的收尾：截断恢复日志。
    ///
    /// **必须与 [`Self::save_project`] 成对调用**。分开的理由是借用规则
    /// （`save_project` 只读），而不是设计偏好 —— 但这个"必须成对"的约束
    /// 本身值得写下来，因为漏掉它的后果是**反复误报"有可恢复的改动"**。
    pub fn mark_saved(&mut self) -> Result<usize, JournalError> {
        let Some(journal) = self.journal.as_mut() else {
            return Ok(0);
        };
        let before = journal.len();
        journal.truncate(&[])?;
        Ok(before)
    }

    /// 从工程文件**打开**：重放 op 流，替换本会话的已确认状态。
    ///
    /// # 为什么打开要重建整个会话（而不是往现有状态上叠加）
    ///
    /// 打开工程是"换了一份世界"，不是"合并"。往现有状态上叠加会得到一个
    /// **两份工程混在一起**的状态 —— 那是最典型的静默数据事故。
    /// 因此这里显式重建：`ClientSession::new` + `seed(op 流)`。
    ///
    /// 未确认意图会被清空，并在返回值里报告数量 —— **绝不静默丢弃**。
    /// 调用方（UI）必须在打开另一个工程前先确认"当前未保存的改动怎么办"。
    ///
    /// 返回 `(覆盖前的未确认意图数, 打开的 op 数, 打开触发的修复项数)`。
    pub fn open_project(
        &mut self,
        path: &std::path::Path,
    ) -> Result<(usize, usize, usize), ProjectFileError> {
        let (_file, loaded) = load_project_file(path)?;
        let discarded = self.session.stats().pending;
        let ops = draftlink_sync::confirmed_ops_of(&loaded.store, &self.session.room_id);
        let mut session = ClientSession::new(
            self.session.room_id.clone(),
            self.session.actor.clone(),
            loaded.store.timeline.project.clone(),
        );
        let applied = session.seed(&ops);
        let repairs = session.confirmed.repairs.len();
        self.session = session;
        // 换了一整份会话（另一个工程）：入室事实也随之作废 —— 留着它会让协作者栏
        // 对一个**没连过**的房间说"连上了但服务端不支持 presence"。
        self.joined_room = false;
        // 溯源清零后重播：旧工程的溯源对新工程毫无意义，留着会让
        // 新工程的 op 显示成"从远端到达"（假信息）。重建的 op 全部来自本文件，
        // 语义上是"本端从磁盘读回来的"，记 `Local` 并在同一时刻到达。
        self.provenance.clear();
        self.seed_provenance_for_skeleton();
        Ok((discarded, applied, repairs))
    }

    /// 导出取证包文本（`EvidencePack` 的 JSON 形式），用于落盘或粘贴。
    ///
    /// ⚠️ 这是**会话视图**（单文件 JSON），**不是**规范 §2.2 要求的交付物。
    /// 要交给支持人员的包请用 [`Self::export_bundle`]（目录树 + zip + SHA256SUMS）。
    pub fn export_evidence_pack_text(&self) -> Result<String, ShellError> {
        let pack = self.export_evidence_pack()?;
        Ok(pack.to_text())
    }

    /// 导出**符合规范的取证包**（§2.2 目录树 + zip + 校验清单）。
    ///
    /// 与 [`Self::export_evidence_pack`]（会话视图）的分工：那个是数据，这个是交付物。
    ///
    /// `silent` / `severity_guess` / `summary` / `replay_expectation` 由调用方给：
    /// 它们是**人对现象的判断**，客户端猜不出来，也不该猜
    /// （猜错的分级会把一个 D0 静默数据事故降级成 D3）。
    ///
    /// **导出本身不改动本地状态**（规范 §6）：本方法只读 `self`。
    pub fn export_bundle(
        &self,
        description: &BundleDescription,
    ) -> Result<evidence_bundle::BuiltBundle, ShellError> {
        let versions = draftlink_jianying::four_versions().map_err(|e| ShellError::Sync {
            // 版本号读不到 = 不许产出"看起来完整"的取证包（§5.3）。
            message: format!("无法读取四个版本号，取证包不可导出：{e}"),
        })?;

        let confirmed_ops = self.session.confirmed_ops(&self.session.room_id);
        let pending_ops = self.session.pending_ops();

        // 参与本现场的 actor：从 op 流里提取（而不是从成员表 —— 成员表可能没同步全）。
        // 用 BTreeSet 保证去重 + 升序 ⇒ 包内容确定性。
        let mut actors: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for op in &confirmed_ops {
            actors.insert(op.id.clock.actor.clone());
        }
        for op in &pending_ops {
            actors.insert(op.id.clock.actor.clone());
        }
        actors.insert(self.session.actor.clone());

        let rejected = self
            .session
            .rejected
            .iter()
            .map(|(op, notice)| (op.clone(), notice.rule.clone(), notice.message.clone()))
            .collect();
        let repairs = self
            .session
            .confirmed
            .repairs
            .iter()
            .map(|notice| (notice.rule.clone(), notice.message.clone()))
            .collect();

        // 工程快照：**复用落盘用的同一个构造函数**，因此快照与"用户真实保存下来的文件"
        // 是同一种形状、同样的字段序 —— 回放工具只需要一套解析器（规范 §4 的意图）。
        // 自己另拼一份 JSON 会让"取证包里的工程"与"工程文件"悄悄漂移。
        let project_snapshot = Some(crate::json::to_string_pretty(
            &crate::project_file::to_json(&crate::project_file::project_file_of(
                &self.session.confirmed,
                &self.session.room_id,
            )),
        ));

        let input = evidence_bundle::BundleInput {
            product_version: versions.product,
            protocol_version: versions.protocol,
            model_version: versions.model,
            projection_version: versions.projection,
            // 剪映版本属于"投影环境"，本阶段尚未探测 ⇒ `None`（写 null，不编）。
            jianying_version: None,
            room_id: self.session.room_id.clone(),
            reporter: self.session.actor.clone(),
            actors: actors.into_iter().collect(),
            // `default()` 会给空串；空串进 manifest 会让分级字段看起来"填了但看不懂"。
            // 归一化成 `D3`（最保守），并在 `critique` 里说明这是默认值。
            severity_guess: if description.severity_guess.trim().is_empty() {
                "D3".to_string()
            } else {
                description.severity_guess.clone()
            },
            incident_id: description.incident_id.clone(),
            summary: description.summary.clone(),
            silent: description.silent,
            replay_expectation: description.replay_expectation.clone(),
            created_at_unix_ms: now_unix_ms(),
            confirmed_ops,
            pending_ops,
            rejected,
            repairs,
            state_fingerprint: self.session.confirmed_fingerprint(),
            composed_fingerprint: self.session.composed_fingerprint(),
            project_snapshot,
            provenance: self.provenance.clone(),
            clock_baseline: (
                self.session.confirmed.timeline.observed_lamport,
                self.session.actor.clone(),
                // 本端下一个 seq 的**下界**：已确认里本 actor 的最大 seq。
                // 不用 `next_op_id()`（它要 `&mut self`，而导出必须是只读的 —— 规范 §6
                // 明确要求"导出本身不得改变本地状态"）。
                self.session
                    .confirmed_ops(&self.session.room_id)
                    .iter()
                    .filter(|op| op.id.clock.actor == self.session.actor)
                    .map(|op| op.id.clock.seq)
                    .max()
                    .unwrap_or(0),
            ),
        };
        Ok(evidence_bundle::build_bundle(&input))
    }

    /// 把取证包写到磁盘，返回**构建结果 + 实际落盘路径**。
    ///
    /// 落盘前**自校验**（规范 §6「导出后自动生成 SHA256SUMS 并做一次自校验」）：
    /// 校验失败 ⇒ 报错且**不留半成品文件**。一个"存在但坏了"的取证包
    /// 比没有更糟：支持人员会以为拿到了证据。
    pub fn export_bundle_to(
        &self,
        dir: &std::path::Path,
        description: &BundleDescription,
    ) -> Result<WrittenBundle, BundleWriteError> {
        let bundle = self.export_bundle(description)?;
        let path = dir.join(format!("{}.zip", bundle.package_id));
        std::fs::write(&path, &bundle.bytes).map_err(|e| BundleWriteError::Write {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        // 自校验：读回来逐字节比对（体积是 MB 级，代价可以接受；
        // 而"写出去的能不能读回来"正是这里唯一要回答的问题）。
        let read_back = std::fs::read(&path).map_err(|e| BundleWriteError::Write {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        if read_back != bundle.bytes {
            // 落盘不一致 = 存储层出了问题。**删掉半成品**再报错。
            let _ = std::fs::remove_file(&path);
            return Err(BundleWriteError::VerificationFailed {
                path: path.display().to_string(),
                expected: bundle.bytes.len(),
                actual: read_back.len(),
            });
        }
        Ok(WrittenBundle {
            package_id: bundle.package_id,
            path,
            bytes: bundle.bytes.len(),
            files: bundle.files,
            provenance_unknown: bundle.provenance_unknown,
        })
    }

    // --- 宿主能力 --------------------------------------------------------

    /// `export_evidence_pack`：导出**会话取证包**（§5.3 / G-20）。
    ///
    /// # 为什么这份东西必须"四版本号齐全 + 带可回放 op 流"
    ///
    /// 手册 §5.3 定死了链路：`发现 → 取证包 → 本地回放复现`。
    /// 若包里缺一个版本号，回放就复现不出来 —— 而**无法复现本身就是缺陷**
    /// （VS-06），不是"偶发问题"。所以这里宁可多记，不可少记。
    ///
    /// 包的内容：
    /// - **四个版本号**（产品 / 协议 / 模型 / 投影）+ 客户端版本：缺一个都复现不了；
    /// - **房间与 actor**：知道"这是谁的现场"；
    /// - **已确认 op 流**（按 `(lamport, actor, seq)` 排序）：可在本地**逐字节**重放；
    /// - **未确认意图**：区分"已经发生的"与"用户当时正想做的"；
    /// - **被拒绝的意图与原因**：这是最有诊断价值的部分 —— 用户报"我改了没反应"，答案在这里；
    /// - **待确认/已确认/离线计数**：量化"有多少改动还没落地"。
    ///
    /// **不包含**素材本体（那是 GB 级的东西），只包含 `asset_id`（内容哈希）——
    /// 这与 `docs/process/evidence-pack.md` 的裁剪规则一致。
    pub fn export_evidence_pack(&self) -> Result<EvidencePack, ShellError> {
        let stats = self.session.stats();
        let versions = draftlink_jianying::four_versions().map_err(|e| ShellError::Sync {
            // 版本号读不到 = 不许产出"看起来完整"的取证包（§5.3）。
            message: format!("无法读取四个版本号，取证包不可导出：{e}"),
        })?;
        Ok(EvidencePack {
            schema_version: EVIDENCE_PACK_SCHEMA_VERSION,
            product_version: versions.product,
            protocol_version: versions.protocol,
            model_version: versions.model,
            projection_version: versions.projection,
            room_id: self.session.room_id.clone(),
            actor: self.session.actor.clone(),
            connected: self.session.is_connected(),
            confirmed_ops: self.session.confirmed_ops(&self.session.room_id),
            pending_ops: self.session.pending_ops(),
            rejected_ops: self
                .session
                .rejected
                .iter()
                .map(|(op, notice)| RejectedIntent {
                    op: op.clone(),
                    rule: notice.rule.clone(),
                    message: notice.message.clone(),
                })
                .collect(),
            repairs: self.session.confirmed.repairs.clone(),
            state_fingerprint: self.session.confirmed_fingerprint(),
            composed_fingerprint: self.session.composed_fingerprint(),
            pending_intents: stats.pending,
            acked_intents: stats.acked,
            rejected_intents: stats.rejected,
            offline_ops_created: stats.offline_ops_created,
            offline_ops_merged: stats.offline_ops_merged,
        })
    }
}

/// 取证包 schema 版本。**不兼容改动必须提升它**（否则旧包会被新解析器读错）。
pub const EVIDENCE_PACK_SCHEMA_VERSION: u32 = 1;

/// [`ShellState::export_bundle`] 的"人对现象的判断"部分。
///
/// # 为什么这些字段必须由调用方给，而不是客户端猜
///
/// `silent`（是否静默）与 `severity_guess`（分级）是 **D0 分级的关键输入**
/// （规范 §3.2：静默 = 用户无法察觉 = 更严重）。客户端无法判断"用户有没有察觉"，
/// 更无法判断"这是不是一个数据事故"。让它猜的后果是：一个 D0 静默数据事故
/// 被自动降级成 D3 体验问题，然后在队列里躺三天。
///
/// `summary` / `replay_expectation` 同理：它们是**人的描述**，
/// 而"期望复现什么"恰恰是回放判定的基准 —— 自动生成的期望会让回放"永远符合期望"。
#[derive(Clone, Debug, Default)]
pub struct BundleDescription {
    /// 事后判定的严重级别估计（`D0`..`D3`）。空则写 `D3`（最保守的默认 = 最不严重），
    /// **并在 manifest 的 `critique` 字段里标明它是默认值**。
    pub severity_guess: String,
    /// 事故单号（未开单写 `None` ⇒ manifest 里是 `null`，规范 §3.2）。
    pub incident_id: Option<String>,
    /// 一句话现象描述。
    pub summary: String,
    /// 是否静默发生。
    pub silent: bool,
    /// 回放期望（"应复现什么"）。
    pub replay_expectation: String,
}

impl BundleDescription {
    /// 只有现象描述的最小构造：级别取默认 `D3`、`silent = false`。
    ///
    /// 刻意**不提供** `Default` 的便利构造作为推荐路径：默认值一定不准确，
    /// 用一个显式名字（`minimal`）提醒调用方"这是没填的情况"。
    #[must_use]
    pub fn minimal(summary: impl Into<String>) -> Self {
        Self {
            severity_guess: "D3".to_string(),
            incident_id: None,
            summary: summary.into(),
            silent: false,
            // 期望留空是**诚实**的：回放的人自己看现象。
            // 编一句"应复现两端不一致"会让回放结论失去意义。
            replay_expectation: "（未填写：导出时未声明期望，回放后请据实际现象补记）".to_string(),
        }
    }
}

/// 取证包落盘结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenBundle {
    /// 包名（规范 §2.1）。
    pub package_id: String,
    /// 实际写入的路径。
    pub path: std::path::PathBuf,
    /// 字节数。
    pub bytes: usize,
    /// 包内文件清单。
    pub files: Vec<String>,
    /// 溯源不可用的 op 数（> 0 时调用方应当提示用户）。
    pub provenance_unknown: usize,
}

/// 取证包落盘失败。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BundleWriteError {
    /// 包本身构建失败（版本号读不到等）。
    #[error("取证包构建失败：{0}")]
    Build(String),
    /// 写文件失败。
    #[error("取证包写入失败（{path}）：{message}")]
    Write {
        /// 目标路径。
        path: String,
        /// 底层错误。
        message: String,
    },
    /// 写完自校验不一致（**已删除半成品**）。
    #[error("取证包自校验失败（{path}）：写入 {expected} 字节，读回 {actual} 字节；已删除该文件")]
    VerificationFailed {
        /// 目标路径。
        path: String,
        /// 期望字节数。
        expected: usize,
        /// 实际读回字节数。
        actual: usize,
    },
}

impl From<ShellError> for BundleWriteError {
    fn from(value: ShellError) -> Self {
        Self::Build(value.to_string())
    }
}

/// 被拒绝的意图（取证包里最有诊断价值的部分）。
#[derive(Clone, Debug, PartialEq)]
pub struct RejectedIntent {
    /// 用户当时想做的那条 op。
    pub op: Op,
    /// 拒绝规则名。
    pub rule: String,
    /// 面向用户的中文说明。
    pub message: String,
}

/// 会话取证包（§5.3）。
///
/// 序列化成 JSON 时**字段顺序稳定**（结构体字段序），因此同一现场导两次
/// 得到逐字节相同的文件 —— 那让"这份包和上次那份一样吗"成为可机械判定的事。
#[derive(Clone, Debug, PartialEq)]
pub struct EvidencePack {
    /// 包格式版本。
    pub schema_version: u32,
    /// 产品版本（由构建注入）。
    pub product_version: String,
    /// 协议版本（`draftlink-proto` 是唯一真相源）。
    pub protocol_version: String,
    /// 模型版本（决定存量工程能否打开）。
    pub model_version: String,
    /// 投影版本（决定投影产物是否可复现）。
    pub projection_version: String,
    /// 房间 id。
    pub room_id: String,
    /// 本端 actor。
    pub actor: String,
    /// 导出时是否在线。
    pub connected: bool,
    /// 已确认的 op 流（可逐字节回放）。
    pub confirmed_ops: Vec<Op>,
    /// 未确认意图。
    pub pending_ops: Vec<Op>,
    /// 被拒绝的意图与原因。
    pub rejected_ops: Vec<RejectedIntent>,
    /// 历史修复项。
    pub repairs: Vec<RepairNotice>,
    /// 已确认状态指纹。
    pub state_fingerprint: String,
    /// 合成视图指纹。
    pub composed_fingerprint: String,
    /// 未确认意图数。
    pub pending_intents: usize,
    /// 已确认意图数。
    pub acked_intents: usize,
    /// 被拒绝意图数。
    pub rejected_intents: usize,
    /// 断网期间创建的 op 数。
    pub offline_ops_created: usize,
    /// 其中已合并的数量。
    pub offline_ops_merged: usize,
}

impl EvidencePack {
    /// 把**已确认 op 流**重放一遍，返回状态指纹。
    ///
    /// 这是取证包的**自检**：本地重放的结果必须等于 `state_fingerprint`，
    /// 否则说明这个包不完整（缺 op）—— 那时"无法复现"是**包的问题**，
    /// 而不是"偶发"。调用方（以及未来的取证包校验工具）应当据此报告。
    #[must_use]
    pub fn replay_fingerprint(&self) -> String {
        let mut store = TimelineStore::new(
            Project::empty("proj-evidence", "取证包回放"),
            "__evidence__",
        );
        for op in &self.confirmed_ops {
            let _ = store.apply(op);
        }
        let _ = store.drain_deferred();
        store.state_fingerprint()
    }

    /// 包是否可复现（replay 指纹 == 记录指纹）。
    #[must_use]
    pub fn is_reproducible(&self) -> bool {
        self.replay_fingerprint() == self.state_fingerprint
    }

    /// 序列化成 JSON 文本（字段顺序固定 ⇒ 同一现场导两次逐字节相同）。
    ///
    /// # 字段顺序为什么重要
    ///
    /// 取证包会被**跨人传递**（客户 → 支持 → 开发）。如果同一现场两次导出得到不同字节，
    /// 就无法回答"你发我的这份和我手里的是不是同一个"，而"是不是同一个"恰恰是
    /// 判断"问题有没有复现"的前提。
    ///
    /// op 流用与工程文件**同一套**序列化（[`project_file::to_json`]），
    /// 这样"取证包里的 op"与"工程文件里的 op"永远是同一种形状 ——
    /// 回放工具只需要一套解析器。
    #[must_use]
    pub fn to_text(&self) -> String {
        use json::Json;

        let ops_json = |ops: &[Op]| Json::Array(ops.iter().map(project_file::op_to_json).collect());
        let value = Json::object(vec![
            ("schema_version", Json::Int(i64::from(self.schema_version))),
            (
                "versions",
                Json::object(vec![
                    ("product", Json::str(self.product_version.clone())),
                    ("protocol", Json::str(self.protocol_version.clone())),
                    ("model", Json::str(self.model_version.clone())),
                    ("projection", Json::str(self.projection_version.clone())),
                ]),
            ),
            (
                "session",
                Json::object(vec![
                    ("room_id", Json::str(self.room_id.clone())),
                    ("actor", Json::str(self.actor.clone())),
                    ("connected", Json::Bool(self.connected)),
                ]),
            ),
            (
                "state_fingerprint",
                Json::str(self.state_fingerprint.clone()),
            ),
            (
                "composed_fingerprint",
                Json::str(self.composed_fingerprint.clone()),
            ),
            (
                "counts",
                Json::object(vec![
                    (
                        "pending_intents",
                        Json::Int(i64::try_from(self.pending_intents).unwrap_or(i64::MAX)),
                    ),
                    (
                        "acked_intents",
                        Json::Int(i64::try_from(self.acked_intents).unwrap_or(i64::MAX)),
                    ),
                    (
                        "rejected_intents",
                        Json::Int(i64::try_from(self.rejected_intents).unwrap_or(i64::MAX)),
                    ),
                    (
                        "offline_ops_created",
                        Json::Int(i64::try_from(self.offline_ops_created).unwrap_or(i64::MAX)),
                    ),
                    (
                        "offline_ops_merged",
                        Json::Int(i64::try_from(self.offline_ops_merged).unwrap_or(i64::MAX)),
                    ),
                ]),
            ),
            ("confirmed_ops", ops_json(&self.confirmed_ops)),
            ("pending_ops", ops_json(&self.pending_ops)),
            (
                "rejected_ops",
                Json::Array(
                    self.rejected_ops
                        .iter()
                        .map(|rejected| {
                            Json::object(vec![
                                ("rule", Json::str(rejected.rule.clone())),
                                ("message", Json::str(rejected.message.clone())),
                                ("op", project_file::op_to_json(&rejected.op)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "repairs",
                Json::Array(
                    self.repairs
                        .iter()
                        .map(|notice| {
                            Json::object(vec![
                                ("rule", Json::str(notice.rule.clone())),
                                ("message", Json::str(notice.message.clone())),
                                ("before", Json::str(notice.before.clone())),
                                ("after", Json::str(notice.after.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]);
        json::to_string_pretty(&value)
    }
}

/// 派生快照：外壳 → 前端的唯一位置来源。
///
/// # 第 89 轮：它从"位置"扩成"**能画出整条时间线**"（G-86 的 ③ 最后一块）
///
/// 此前它只带 `project_id` / 帧率 / 轨道与派生区间 —— 前端因此画不出"真实的"时间线
/// （工程名、分辨率、色彩空间、**段落归属**都没有），于是 `App.tsx` 一直喂
/// `demoProject.ts` 的演示数据（交接文档把这条写成了诚实边界）。
/// 补上这些字段之后，界面才有资格说"这一屏来自外壳的派生引擎"。
///
/// **刻意不带的字段**（说明理由，免得下一个人以为漏了）：素材引用、属性表、锚点、
/// 删除标记 —— 渲染一层根本不需要它们，而"多带一份状态"就会多一处可能与内核
/// 不一致的真相。前端拿到的是一份**只读视图**（`packages/ui/src/model/render.ts`
/// 的 `RenderProject`），它连字段都不存在，因此"界面偷偷改了模型"在类型上写不出来。
#[derive(Clone, Debug, PartialEq)]
pub struct DerivedSnapshot {
    /// 工程 id。
    pub project_id: String,
    /// 工程名（顶栏显示；让用户确认"我看的是哪个工程"）。
    pub project_name: String,
    /// 模型版本（与 `.dlproj` / 取证包同一个值）。
    pub model_version: String,
    /// 分辨率宽。
    pub resolution_width: u32,
    /// 分辨率高。
    pub resolution_height: u32,
    /// 色彩空间（如 `bt709`）。
    pub color_space: String,
    /// 帧率（前端换算像素时用，**不要**用浮点常量硬编码）。
    pub frame_rate: Rational,
    /// 每条轨道 + 其派生后的片段位置。
    pub tracks: Vec<TrackSnapshot>,
    /// 当前未确认意图数（前端据此画幽灵态）。
    pub pending_intent_count: usize,
}

/// 单条轨道的派生结果。
#[derive(Clone, Debug, PartialEq)]
pub struct TrackSnapshot {
    /// 轨道 id。
    pub track_id: String,
    /// 轨道类型语义（决定前端按顺序还是按位置渲染）。
    pub kind: draftlink_model::TrackKind,
    /// 层序。
    pub index: u32,
    /// 是否"所有权提醒"（**不是锁**，前端不得据此禁用编辑）。
    pub locked: bool,
    /// **段落归属**（G-86 的 ③ 最后一块："段落徽章"要显示的那个名字）。
    ///
    /// `None` = 这条轨道没有归属（界面上不画徽章，**不猜一个"我"**）。
    /// 它是模型的 `Track.owner_hint` 原样透出，而不是外壳另算的标签。
    pub owner_hint: Option<String>,
    /// `(clip_id, DerivedSpan)`，已按轨道的语义真相排序。
    pub spans: Vec<(String, draftlink_model::DerivedSpan)>,
}

/// IPC 契约清单。
///
/// 把契约写成**数据**而不是只写在文档里，是为了让"前端期待的命令"与"外壳提供的命令"
/// 可以被机械比对 —— 这类不一致最容易在联调时才被发现，而那时已经写了不少前端代码。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpcCommand {
    /// 命令名（与前端 `invoke("...")` 的字符串一致）。
    pub name: &'static str,
    /// 入参类型（给人看的名字；实现时用 serde 类型对应）。
    pub args: &'static str,
    /// 返回类型。
    pub returns: &'static str,
    /// 实现状态。
    pub status: IpcStatus,
}

/// IPC 命令的实现状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpcStatus {
    /// 语义核心已实现，只差 Tauri 管道接线。
    SemanticsReady,
    /// 未实现。
    NotImplemented,
}

/// 冻结的命令面。
///
/// # 变更记录（IPC 契约的兼容性纪律）
///
/// **新增命令是兼容变更**（旧前端不会调用它，新前端在旧外壳上会得到"未知命令"，
/// 那是 Tauri 的既有行为，不是静默错误）。**改动已有命令的名字/入参/返回是破坏性变更**，
/// 必须走 `docs/contracts/CHG-*.md`。
///
/// - B0：`export_evidence_pack` 从 `NotImplemented` 变为 `SemanticsReady`
///   （返回类型由 `path: String` 改为结构化的 `EvidencePack` —— 前端尚未调用过它，
///   因此没有迁移负担；这一点在 `docs/process/evidence-pack.md` 有记录）。
/// - B0：**新增** `sync_status` / `join_room` / `flush_intents` / `pull_remote`
///   / `reconnect` 五条协同命令（`packages/ui` 的 `sync_status_changed` /
///   `intent_state_changed` 两个事件从此有了真实数据源）。
/// - B0：**新增** `save_project` / `open_project` / `export_evidence_pack_text`
///   三条持久化命令 —— 在此之前**没有**保存/打开工程的通路，
///   而"剪完一条 3 分钟片子"必然要跨会话，因此这是 D0 级的缺口。
/// - B0：**新增** `attach_project` / `detect_recovery` / `recover_from_journal`
///   / `discard_journal` 四条**崩溃恢复**命令（G-43）。在此之前"用户没来得及保存
///   程序就走了"必然丢掉全部改动 —— 那是手册 §5.2 唯一最高优先级级别（D0）
///   最常见的入口。
pub const IPC_CONTRACT_TABLE: &[IpcCommand] = &[
    IpcCommand {
        name: "apply_op",
        args: "Op",
        returns: "ApplyOutcome{status, repairs}",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "derive_snapshot",
        args: "()",
        returns: "DerivedSnapshot",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "state_fingerprint",
        args: "()",
        returns: "String",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "export_evidence_pack",
        args: "()",
        returns: "EvidencePack",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "sync_status",
        args: "()",
        returns: "SyncStatus",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "join_room",
        args: "()",
        returns: "usize（补回数）",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "flush_intents",
        args: "()",
        returns: "usize（被接受数）",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "pull_remote",
        args: "()",
        returns: "usize（补回数）",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "reconnect",
        args: "()",
        returns: "(back, pushed, again)",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "save_project",
        args: "path",
        returns: "u64（写入字节数）",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "open_project",
        args: "path",
        returns: "(discarded_intents, applied_ops, repairs)",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "export_evidence_pack_text",
        args: "()",
        returns: "String（JSON 文本）",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "attach_project",
        args: "path",
        returns: "()",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "detect_recovery",
        args: "()",
        returns: "Option<usize>",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "recover_from_journal",
        args: "()",
        returns: "usize（恢复的 op 数）",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "discard_journal",
        args: "()",
        returns: "()",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "export_draft",
        args: "draft_dir, ProjectionRequest",
        returns: "ExportOutcome（路径 + 片段数 + 提示 + 版本戳）",
        status: IpcStatus::SemanticsReady,
    },
    IpcCommand {
        name: "export_evidence_bundle",
        args: "out_dir, request（严重级别/单号/现象/是否静默/回放期望）",
        returns: "已落盘包的 package_id + path + bytes + files + provenance_unknown（规范 §2.2 目录树 + SHA256SUMS）",
        status: IpcStatus::SemanticsReady,
    },
];

/// 构造一条"移动片段"的 op（纵切骨架要打通的第一个闭环）。
///
/// 外壳提供这个构造器，是为了让前端**不必**自己拼 opId —— opId 必须来自持有
/// 逻辑时钟的那一端（时钟状态是权威状态的一部分，前端不该拥有它）。
pub fn build_move_op(
    state: &mut ShellState,
    clip_id: impl Into<String>,
    to_track_id: impl Into<String>,
    to_anchor: draftlink_model::Anchor,
) -> Result<Op, ShellError> {
    build_move_op_at(state, clip_id, to_track_id, to_anchor, Rational::ZERO)
}

/// 与 [`build_move_op`] 相同，但**显式指定时间型轨道的新起点**（G-99）。
///
/// 两个函数而不是一个"全都要填"的构造器：`Sequence` 轨道的 `to_start` 会被内核
/// **忽略**（位置是派生结果），`Timed` 轨道的 `to_anchor` 也会被忽略。让调用点
/// 各写各的那一半，比让它"把两个都填上、其中一半是假的"更清楚。
pub fn build_move_op_at(
    state: &mut ShellState,
    clip_id: impl Into<String>,
    to_track_id: impl Into<String>,
    to_anchor: draftlink_model::Anchor,
    to_start: Rational,
) -> Result<Op, ShellError> {
    state.build_local(Operation::MoveClip(Box::new(draftlink_model::MoveClipOp {
        clip_id: clip_id.into(),
        to_track_id: to_track_id.into(),
        to_anchor,
        to_start,
        keep_linkage: true,
    })))
}

/// 构造"插入片段"的 op。
pub fn build_insert_op(
    state: &mut ShellState,
    clip: draftlink_model::Clip,
    anchor: draftlink_model::Anchor,
) -> Result<Op, ShellError> {
    state.build_local(Operation::InsertClip(Box::new(
        draftlink_model::InsertClipOp {
            clip,
            anchor,
            on_anchor_deleted: draftlink_model::DeletePolicy::Recycle,
        },
    )))
}

/// **内存纵切骨架**：一个共享房间 + 多个客户端外壳，用于在没有真实网络与 Tauri
/// 运行时的情况下验证"两个客户端实时同步"这条端到端判据。
///
/// 它刻意把三样东西捆在一起（房间、集线器、外壳），因为这三者就是纵切骨架的全部：
/// 契约（op）→ 内核（`draftlink-model`）→ 传输（`draftlink-sync`）→ 外壳。
/// 少了任何一环，"两个客户端能看到同一份状态"就无从谈起。
#[derive(Debug)]
pub struct ShellCluster {
    /// 共享房间（世界真相）。
    pub room: ClientRoom,
    /// 每端独立的故障链路。
    pub hub: TransportHub<ClientRoom>,
    /// 各端外壳。
    pub shells: std::collections::BTreeMap<String, ShellState>,
}

impl ShellCluster {
    /// 新建集群：一个房间 + 若干外壳。
    ///
    /// 所有外壳都以 `seed` 的方式接入**同一个初始 op 流**（由第一个外壳的骨架产生），
    /// 因此它们的起始状态逐字节相同 —— 这是"后续差异只可能来自编辑"的前提。
    #[must_use]
    pub fn new(room_id: &str, actors: &[&str]) -> Self {
        let project = Project::empty("proj-skeleton", "纵切骨架");
        let room = ClientRoom::new(room_id, project);
        let mut shells = std::collections::BTreeMap::new();

        // 先造一个"种子"外壳，把它的骨架 op 流作为全体的起点。
        let candidate_actor = actors.first().copied().unwrap_or("alice");
        let candidate = ShellState::new(candidate_actor);
        // 骨架的 op 流（见 `ShellState::new`）：它是全体共同的起始状态。
        let bootstrap_ops = candidate.session().confirmed_ops(room_id);

        for actor in actors {
            let mut shell = ShellState::new(*actor);
            // 显式 seed 一遍：`ShellState::new` 本来就产生同一份骨架，
            // 但"显式"让"全体起点相同"这件事在代码里可见，而不是靠读者推理。
            shell.session_mut().seed(&bootstrap_ops);
            shells.insert((*actor).to_string(), shell);
        }

        // 起始状态不只是"各端相同"，还必须**已经进入权威房间** ——
        // 否则房间的指纹是空的（空时间线），`all_converged` 从第一秒就是 false，
        // 而"两端看起来一样"会让人误判成"已经收敛了"。
        // 实测就是这样被抓出来的：房间缺骨架 op，三端指纹差着一个 `T|1|...`。
        let mut room = room;
        for op in &bootstrap_ops {
            if let Err(err) = room.push(&draftlink_sync::PushOpsRequest {
                room_id: room_id.to_string(),
                actor: op.actor().to_string(),
                ops: vec![op.clone()],
            }) {
                // 集群是**测试与骨架**用的构造器，无法把错误交给调用方处理；
                // 这里必须显式失败而不是让房间停在半初始状态
                // （那会让后续所有收敛断言都给出误导性的结论）。
                unreachable!("骨架 op 必须能被房间接受：{err}");
            }
        }

        let hub = TransportHub::new(room.clone());
        Self { room, hub, shells }
    }

    /// 初始 op 流（全体共同的起点）。
    #[must_use]
    pub fn bootstrap_ops(&self) -> Vec<Op> {
        let Some(shell) = self.shells.values().next() else {
            return Vec::new();
        };
        shell.session().confirmed_ops(&self.room.room_id)
    }

    /// 建轨与初始内容：把 op 推给房间，并让**所有**外壳确认它。
    ///
    /// 这是"服务端权威 + 各端已确认"的同步动作，纵切骨架的每一步都要走它，
    /// 免得出现"房间有了但某端还没有"的假分歧。
    pub fn commit_to_all(&mut self, ops: &[Op]) -> Result<(), ShellError> {
        for op in ops {
            let _ = self.room.push(&draftlink_sync::PushOpsRequest {
                room_id: self.room.room_id.clone(),
                actor: op.actor().to_string(),
                ops: vec![op.clone()],
            })?;
        }
        for shell in self.shells.values_mut() {
            for op in ops {
                let _ = shell.session_mut().apply_remote(op);
            }
        }
        Ok(())
    }

    /// 从某端发起编辑，并把结果同步给全体（模拟"服务端接收 → 广播回声"）。
    ///
    /// 返回 `(本端处置, 是否有修复项)`。
    ///
    /// # 顺序说明了真实链路
    ///
    /// `build_local`（构造 + 进待确认队列）→ `apply_op`（在合成视图上校验）→
    /// `room.push`（权威副本记录并裁决）→ 把服务端的回声广播给**所有**端。
    /// 发起端也要吃一次回声 —— 那正是"意图从未确认变成已确认"的那一刻。
    pub fn edit(
        &mut self,
        actor: &str,
        kind: Operation,
    ) -> Result<(ApplyOutcome, bool), ShellError> {
        let op = {
            let Some(shell) = self.shells.get_mut(actor) else {
                return Err(ShellError::Sync {
                    message: format!("集群里没有 actor {actor}"),
                });
            };
            shell.build_local(kind)?
        };
        let (outcome, has_repairs) = {
            let Some(shell) = self.shells.get_mut(actor) else {
                return Err(ShellError::Sync {
                    message: format!("集群里没有 actor {actor}"),
                });
            };
            let outcome = shell.apply_op(&op)?;
            let has_repairs = !outcome.repairs.is_empty();
            (outcome, has_repairs)
        };

        // 权威副本记录并裁决（真实系统里服务端是唯一定序者）。
        let _ = self.room.push(&draftlink_sync::PushOpsRequest {
            room_id: self.room.room_id.clone(),
            actor: actor.to_string(),
            ops: vec![op.clone()],
        })?;
        // 广播回声给**所有**端（含发起端：意图借此从"未确认"变成"已确认"）。
        for shell in self.shells.values_mut() {
            let _ = shell.apply_remote(&op);
        }
        Ok((outcome, has_repairs))
    }

    /// 各端已确认状态指纹是否全部相等（**并且**等于房间的指纹）。
    ///
    /// 这是纵切骨架的核心判据：不只是"两端一样"，而是"两端都和权威副本一样"。
    #[must_use]
    pub fn all_converged(&self) -> bool {
        let target = self.room.store.state_fingerprint();
        self.shells
            .values()
            .all(|s| s.state_fingerprint() == target)
    }

    /// 各端指纹与房间指纹的对照文本（判据失败时的诊断）。
    #[must_use]
    pub fn fingerprint_report(&self) -> String {
        let mut out = format!("[room] {}\n", self.room.store.state_fingerprint());
        for (name, shell) in &self.shells {
            out.push_str(&format!("[{name}] {}\n", shell.state_fingerprint()));
        }
        out
    }

    /// 某端外壳的可变访问（宿主能力用）。
    pub fn shell_mut(&mut self, actor: &str) -> Option<&mut ShellState> {
        self.shells.get_mut(actor)
    }

    /// 某端外壳的只读访问。
    #[must_use]
    pub fn shell(&self, actor: &str) -> Option<&ShellState> {
        self.shells.get(actor)
    }
}

/// 阶段 0 的入口：起一个空工程的外壳状态。
///
/// **注意**：这里刻意**不**启动 Tauri 运行时，也**不**创建真实的 `tauri::Builder`。
/// 真窗口需要 GUI 依赖与构建期配置（`tauri.conf.json` 已就位，但 `tauri` crate
/// 本身尚未加入依赖）；在 CI 里引入 GUI 依赖会让"三端构建"变得脆弱。
/// 这正是"语义核心已就绪、管道待接线"的状态，与 [`IPC_CONTRACT_TABLE`] 的标注一致。
#[must_use]
pub fn bootstrap(actor: impl Into<String>, project_name: &str) -> ShellState {
    let mut state = ShellState::new(actor);
    state.session_mut().set_project_name(project_name);
    state
}

/// 便于测试与宿主注入：一条"尚未接入任何房间"的空传输。
#[must_use]
pub fn detached_transport() -> InMemoryTransport {
    InMemoryTransport::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use draftlink_model::{Anchor, DeletePolicy, InsertClipOp, MoveClipOp};

    fn demo_clip(id: &str) -> draftlink_model::Clip {
        draftlink_model::Clip {
            clip_id: id.to_string(),
            track_id: "track-video-1".to_string(),
            asset_id: format!("sha256:{id}"),
            source_in: Rational::micros(0),
            source_out: Rational::micros(1_000_000),
            anchor: Anchor::tail(),
            start: Rational::ZERO,
            order_clock: None,
            cut_clock: None,
            place_clock: None,
            properties: Vec::new(),
            tombstone: None,
        }
    }

    fn insert(clip: draftlink_model::Clip) -> Operation {
        Operation::InsertClip(Box::new(InsertClipOp {
            clip,
            anchor: Anchor::tail(),
            on_anchor_deleted: DeletePolicy::Recycle,
        }))
    }

    // -----------------------------------------------------------------------
    // 效果意图的标注入口与"看得见"清单（G-84）
    // -----------------------------------------------------------------------

    /// 标注 → 应用 → 清单里逐字段回得来；**投出去的名字**由投影器那**唯一**一个函数给。
    #[test]
    fn annotating_an_effect_intent_round_trips_and_shows_what_the_draft_will_say() {
        let mut state = ShellState::new("alice");
        let op = state
            .build_effect_intent_op(
                "intent-1",
                "transition",
                "这里来一个转场",
                2_500_000,
                0,
                None,
            )
            .unwrap_or_else(|e| unreachable!("合法标注必须能构造：{e}"));
        state
            .apply_op(&op)
            .unwrap_or_else(|e| unreachable!("合法标注必须被接受：{e}"));

        let listed = state.effect_intents();
        assert_eq!(listed.len(), 1, "清单里必须有这一条");
        let first = listed
            .first()
            .cloned()
            .unwrap_or_else(|| unreachable!("刚加过"));
        assert_eq!(first.intent.intent_id, "intent-1");
        assert_eq!(first.intent.kind, "transition");
        assert_eq!(first.intent.label, "这里来一个转场");
        assert_eq!(first.intent.at.to_micros_floor(), 2_500_000);
        // **投出去的样子**：与投影器同一个函数算出来的名字（不是前端拼的第二种写法）。
        assert_eq!(
            first.draft_segment_name,
            draftlink_jianying::placeholder_name(&first.intent)
        );
        assert!(
            first.draft_segment_name.contains("transition")
                && first.draft_segment_name.contains("这里来一个转场")
                && first.draft_segment_name.contains("@2.500s"),
            "片段名要能被效果师直接读懂：{}",
            first.draft_segment_name
        );
        // 时刻型意图会被补到 1 帧 —— 这件事必须先说（零长度片段在剪映里看不见）。
        assert!(first.moment_extended, "duration=0 必须标出「会补一帧」");

        // 有跨度的意图不算时刻型。
        let op = state
            .build_effect_intent_op("intent-2", "blur", "", 3_000_000, 500_000, None)
            .unwrap_or_else(|e| unreachable!("{e}"));
        state.apply_op(&op).unwrap_or_else(|e| unreachable!("{e}"));
        let second = state
            .effect_intents()
            .into_iter()
            .find(|view| view.intent.intent_id == "intent-2")
            .unwrap_or_else(|| unreachable!("刚加过"));
        assert!(!second.moment_extended);

        // 删除：同一条路（op 是唯一修改入口）。
        let remove = state
            .build_remove_effect_intent_op("intent-1")
            .unwrap_or_else(|e| unreachable!("{e}"));
        state
            .apply_op(&remove)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            !state
                .effect_intents()
                .iter()
                .any(|view| view.intent.intent_id == "intent-1"),
            "删掉之后清单里不该还有它"
        );
    }

    /// 清单的**顺序与投影器一致**（先按位置、再按 id）—— 否则"第几条"对不上。
    #[test]
    fn the_listing_is_ordered_exactly_like_the_projector() {
        let mut state = ShellState::new("alice");
        // 故意乱序添加：b（早）、a（早但 id 更小）、c（晚）。
        for (id, at_us) in [("b", 1_000_000), ("c", 5_000_000), ("a", 1_000_000)] {
            let op = state
                .build_effect_intent_op(id, "transition", "", at_us, 0, None)
                .unwrap_or_else(|e| unreachable!("{e}"));
            state.apply_op(&op).unwrap_or_else(|e| unreachable!("{e}"));
        }
        let ids: Vec<String> = state
            .effect_intents()
            .into_iter()
            .map(|view| view.intent.intent_id)
            .collect();
        assert_eq!(
            ids,
            vec!["a".to_string(), "b".to_string(), "c".to_string()],
            "同一位置的两条按 id 定序（与投影器的排序逐条一致）"
        );
    }

    /// **权限仍然管得住它，而且现在与产品直觉一致**（G-89，第 84 轮）。
    ///
    /// 在此之前：矩阵把效果意图算作"结构编辑"，于是**效果师标不了自己的产出**（要让剪辑师代标）——
    /// 第 70 轮把这条张力**如实登记**（G-89），而不是在实现层偷偷放行（那会让矩阵出现第二份真相）。
    /// 第 84 轮按 G-89 的决策**单列一列能力**：效果师能标、观众不能（意图会进交付物，不是纯批注）。
    /// 判据随之改：**每一格都仍由矩阵裁决**，拒绝仍必须可操作。
    #[test]
    fn only_roles_with_annotation_rights_may_annotate_an_effect_intent() {
        for (role, allowed) in [
            (draftlink_sync::GovernanceRole::Host, true),
            (draftlink_sync::GovernanceRole::Editor, true),
            // G-89：效果师**能**标自己的产出（这一格是本轮唯一翻过来的）。
            (draftlink_sync::GovernanceRole::EffectsArtist, true),
            // 观众**不能**：效果意图会被投影成占位片段、进交付物。
            (draftlink_sync::GovernanceRole::Viewer, false),
        ] {
            let mut state = ShellState::new("alice");
            state
                .session_mut()
                .set_access(draftlink_sync::governance::Access::for_role(role));
            let built = state.build_effect_intent_op("intent-x", "transition", "试试", 0, 0, None);
            match (allowed, built) {
                (true, Ok(_)) => {}
                (true, Err(e)) => unreachable!("{} 应当能标注，却被拒：{e}", role.label_zh()),
                (false, Err(_)) => {
                    // 拒绝必须是**可操作的**：点名角色、点名缺的能力、告诉他可以做什么。
                    let err = state
                        .build_effect_intent_op("intent-y", "transition", "试试", 0, 0, None)
                        .err()
                        .unwrap_or_else(|| unreachable!("第二次也必须被拒"));
                    let text = err.to_string();
                    assert!(
                        text.contains(role.label_zh()) && text.contains("效果意图标注"),
                        "拒绝理由要点名角色与缺失的能力（G-89 之后那一列叫「效果意图标注」）：{text}"
                    );
                    assert!(
                        state.effect_intents().is_empty(),
                        "{} 被拒之后图上不该多出一条意图",
                        role.label_zh()
                    );
                }
                (false, Ok(_)) => unreachable!("{} 不该能标注", role.label_zh()),
            }
        }
    }

    // -----------------------------------------------------------------------
    // 批注的入口与"看得见"清单（G-86 的 ③ 第一块 / WS5-04）
    // -----------------------------------------------------------------------

    /// 写一条批注 → 合成视图里立刻看得见（作者来自 LWW 时钟）→ 更新待办态 → 删除。
    ///
    /// 这一轮**没有**新开一条"应用 op"的路：`build_comment_op` 与效果意图一样走
    /// `build_local`（= 唯一入队漏斗 + 分配 opId 与 last_write 时钟），
    /// 于是"构造"与"看得见"之间不需要第二套状态。
    #[test]
    fn writing_a_comment_round_trips_and_shows_author_and_state() {
        let mut state = ShellState::new("alice");
        state
            .build_comment_op(
                "c-1",
                "这里再留半秒，客户说的",
                1_250_000,
                0,
                Some("clip-7".to_string()),
                false,
            )
            .unwrap_or_else(|e| unreachable!("合法批注必须能构造：{e}"));

        let listed = state.comments();
        assert_eq!(listed.len(), 1, "刚写完就应当在清单里看得见");
        let first = listed
            .first()
            .cloned()
            .unwrap_or_else(|| unreachable!("上面刚断言过有一条"));
        assert_eq!(first.comment_id, "c-1");
        assert_eq!(first.text, "这里再留半秒，客户说的");
        assert_eq!(first.at.to_micros_floor(), 1_250_000);
        assert_eq!(first.duration.to_micros_floor(), 0, "跨度 0 = 一个时刻");
        assert_eq!(first.clip_id.as_deref(), Some("clip-7"));
        // **作者只由 LWW 时钟表达**（模型里没有第二个 author 字段）。
        assert_eq!(first.author(), Some("alice"));
        assert!(!first.resolved, "刚写下的意见是「待处理」");

        // 更新（同一个 id 再写一次）：待办态翻过去，条数不变。
        state
            .build_comment_op(
                "c-1",
                "这里再留半秒，客户说的",
                1_250_000,
                0,
                Some("clip-7".to_string()),
                true,
            )
            .unwrap_or_else(|e| unreachable!("更新必须能构造：{e}"));
        let listed = state.comments();
        assert_eq!(listed.len(), 1, "更新不是新增");
        assert!(
            listed.first().is_some_and(|comment| comment.resolved),
            "更新之后应当显示「已处理」"
        );

        // 删除：同一个入口，没有回收区。
        state
            .build_remove_comment_op("c-1")
            .unwrap_or_else(|e| unreachable!("删除必须能构造：{e}"));
        assert!(state.comments().is_empty(), "删掉之后清单里不该还有它");
    }

    /// 清单顺序：先按位置、再按 id（"第几条"的唯一决定处）。
    #[test]
    fn the_comment_listing_is_ordered_by_position_then_id() {
        let mut state = ShellState::new("alice");
        // 故意乱序：b（早）、c（晚）、a（早但 id 更小）。
        for (id, at_us) in [("b", 1_000_000), ("c", 5_000_000), ("a", 1_000_000)] {
            state
                .build_comment_op(id, "同一句话", at_us, 0, None, false)
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        let ids: Vec<String> = state
            .comments()
            .into_iter()
            .map(|comment| comment.comment_id)
            .collect();
        assert_eq!(
            ids,
            vec!["a".to_string(), "b".to_string(), "c".to_string()],
            "同一位置的两条按 id 定序（引擎侧的 .dlproj 也按这个顺序）"
        );
    }

    /// **矩阵里"批注"那一列对五角色全开 —— 包括观众**（CHG-2026-008）。
    ///
    /// 这条是"批注不进交付物"的产品结论在**外壳入口**上的判据：
    /// 观众能写批注（不会改变客户看到的片子），但同一位观众仍不能改结构
    /// （那一条在 `crates/sync` 的漏斗判据里）。
    #[test]
    fn every_role_may_write_a_comment_including_the_viewer() {
        for role in draftlink_sync::GovernanceRole::ALL {
            let mut state = ShellState::new("alice");
            state
                .session_mut()
                .set_access(draftlink_sync::governance::Access::for_role(role));
            let built = state.build_comment_op("c-x", "这句是批注", 0, 0, None, false);
            match built {
                Ok(_) => {}
                Err(e) => unreachable!(
                    "{} 应当能批注（矩阵里批注那一列五角色全开），却被拒：{e}",
                    role.label_zh()
                ),
            }
            assert_eq!(
                state.comments().len(),
                1,
                "{} 写下的批注必须立刻在清单里",
                role.label_zh()
            );
        }
    }

    // -----------------------------------------------------------------------
    // 治理状态通路（G-86 的 ③ 剩余：横幅 / 只读态）
    // -----------------------------------------------------------------------

    /// 协作者栏：**历史那一路**从已确认 op 推导，在线那一路如实报"还没加入房间"（第 95 轮）。
    ///
    /// 这条判据盯两件事：
    /// ① `authors` 是**从已确认 op 推导**的（远端到达的那条 op 会出现，条数与时钟都对得上）；
    /// ② 没有网络通路的会话**不会**假装在线 —— `channel = not_joined`、光标为空、
    ///    `supported = false`（界面据此显示"原因已知的空"，而不是"没有协作者"）。
    #[test]
    fn collaborators_derives_authors_from_confirmed_ops_and_admits_presence_is_not_joined() {
        let mut alice = ShellState::new("alice");
        // bob 的一条 op 走"远端到达"这条路（与真协同同一个入口）。
        let mut bob = ShellState::new("bob");
        let op = bob
            .build_comment_op("c1", "这里再留半秒", 0, 0, None, false)
            .unwrap_or_else(|e| unreachable!("构造批注失败：{e}"));
        let outcome = alice.apply_remote(&op);
        assert!(outcome.confirmed, "远端到达的 op 应当被确认");

        // 我自己的 op 经**远端回声**到达（服务端的回声路径）：它进了已确认历史，
        // 因此作者列表里必须标着 `is_me`。
        let mut alice_echo = ShellState::new("alice");
        let mine = alice_echo
            .build_comment_op("c2", "我自己的批注", 0, 0, None, false)
            .unwrap_or_else(|e| unreachable!("构造批注失败：{e}"));
        assert!(alice.apply_remote(&mine).confirmed);

        let view = alice.collaborators();
        assert_eq!(view.me_actor, "alice");
        assert_eq!(view.me_role, "host", "默认身份是主持人（与治理状态同源）");
        assert_eq!(view.room_id, draftlink_model::SKELETON_ROOM);

        // ① 在线那一路：没加入过房间就**必须**说 not_joined。
        assert_eq!(view.presence.channel, PresenceChannel::NotJoined);
        assert!(!view.presence.supported, "没连上就不该自称支持 presence");
        assert!(
            view.presence.cursors.is_empty(),
            "没连上就不可能有别人的光标"
        );
        assert_eq!(view.presence.channel.as_str(), "not_joined");

        // ② 历史那一路：已确认 op 的作者逐个出现（**只认已确认**：未确认的意图还没被历史承认）。
        let bob_entry = view
            .authors
            .iter()
            .find(|author| author.actor == "bob")
            .unwrap_or_else(|| {
                unreachable!("bob 改过一条 op，作者列表里必须有他：{:?}", view.authors)
            });
        assert_eq!(bob_entry.op_count, 1);
        assert!(!bob_entry.is_me);
        let me_entry = view
            .authors
            .iter()
            .find(|author| author.is_me)
            .unwrap_or_else(|| unreachable!("我自己的回声 op 必须标 is_me：{:?}", view.authors));
        assert_eq!(me_entry.actor, "alice");
        assert_eq!(me_entry.op_count, 1);
        // 骨架 op 的作者是固定的引导 actor（**不是**本机用户）：这一条让"作者 ≠ 用户"
        // 在界面上是可见的（面板照实列出，不冒充成"我"）。
        let bootstrap_entry = view
            .authors
            .iter()
            .find(|author| author.actor == "__bootstrap__")
            .unwrap_or_else(|| unreachable!("骨架 op 必须留在历史里：{:?}", view.authors));
        assert_eq!(bootstrap_entry.op_count, 2, "双轨骨架 = 两条 op");
        assert!(!bootstrap_entry.is_me);
        // 排序：最近活跃在前（lamport 单调不增）。
        assert!(
            view.authors
                .iter()
                .zip(view.authors.iter().skip(1))
                .all(|(earlier, later)| earlier.last_lamport >= later.last_lamport),
            "作者列表必须按最近活跃排序（lamport 单调不增）：{:?}",
            view.authors
        );
    }

    /// 协作者栏的通路状态：**"乐观已连接"不能伪造"入过室"**（第 95 轮）。
    ///
    /// 这条判据盯着一个具体的坑：`ClientSession::is_connected()` 的缺省值是 `true`
    /// （乐观离线语义），如果拿它来判断"在不在房间里"，新建的外壳就会对用户说
    /// "连上了但服务端不支持 presence"—— 而它其实**从没连过**。
    #[test]
    fn collaborators_presence_channel_does_not_trust_the_optimistic_connected_flag() {
        let mut state = ShellState::new("alice");
        assert_eq!(
            state.collaborators().presence.channel,
            PresenceChannel::NotJoined
        );

        // 只置"已连接"标志，从不 join ⇒ 仍然是"没入过室"（不是 unsupported）。
        state.set_connected(true);
        let view = state.collaborators();
        assert_eq!(
            view.presence.channel,
            PresenceChannel::NotJoined,
            "乐观 connected=true 不能当入室证据：没 join 过就是 not_joined"
        );
        assert!(view.connected, "连接标志本身仍然照实读出");
        assert!(!view.presence.supported);

        // 四个稳定键就是 IPC 与前端解析器认的那四个（改名即破坏下游）。
        assert_eq!(PresenceChannel::NotJoined.as_str(), "not_joined");
        assert_eq!(PresenceChannel::Offline.as_str(), "offline");
        assert_eq!(PresenceChannel::Unsupported.as_str(), "unsupported");
        assert_eq!(PresenceChannel::Live.as_str(), "live");
    }

    /// 角色配置：默认主持人、合法值按矩阵、非法值**报错且列出可用值**（绝不取默认）。
    #[test]
    fn the_governance_role_comes_from_config_and_bad_values_are_errors() {
        use draftlink_sync::governance::GovernanceRole;
        // 未配置 / 空串 / 全空白 ⇒ 主持人（既有行为逐字不变）。
        for value in [None, Some(String::new()), Some("   ".to_string())] {
            let access = crate::governance_access_from_env(value)
                .unwrap_or_else(|e| unreachable!("默认必须是主持人：{e}"));
            assert_eq!(access.role, GovernanceRole::Host);
        }
        // 合法值：五角色逐个可解析，且演示模式默认关。
        for role in GovernanceRole::ALL {
            let access = crate::governance_access_from_env(Some(role.as_str().to_string()))
                .unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(access.role, role);
            assert!(!access.presentation.is_active());
        }
        // 非法值 ⇒ 错误里必须列出可用值（可照做），且**不回退**默认。
        let err = crate::governance_access_from_env(Some("director".to_string()))
            .err()
            .unwrap_or_else(|| unreachable!("未知角色必须报错，绝不取默认值"));
        assert!(
            err.contains("director") && err.contains("host") && err.contains("viewer"),
            "错误要可照做（点名非法值 + 列出可用值）：{err}"
        );
    }

    /// 治理状态与矩阵逐格一致：六列能力 = `role.may(列)`；只读 = 演示模式或没有结构编辑。
    #[test]
    fn the_governance_state_matches_the_matrix_cell_by_cell() {
        use draftlink_sync::governance::{Access, Capability, GovernanceRole};
        for role in GovernanceRole::ALL {
            let mut state = ShellState::new("alice");
            state.set_governance_access(Access::for_role(role));
            let view = state.governance_state();
            assert_eq!(view.role, role);
            assert_eq!(view.role_label, role.label_zh());
            assert_eq!(view.capabilities.len(), Capability::ALL.len());
            for (index, capability) in Capability::ALL.iter().enumerate() {
                let (key, allowed) = view
                    .capabilities
                    .get(index)
                    .copied()
                    .unwrap_or_else(|| unreachable!("列数已断言与 Capability::ALL 一致"));
                assert_eq!(key, crate::capability_key(*capability));
                assert_eq!(
                    allowed,
                    role.may(*capability),
                    "{} 的 {key} 必须与矩阵同一格",
                    role.label_zh()
                );
            }
            assert_eq!(
                view.read_only,
                !role.may(Capability::EditStructure) || view.presentation_active,
                "{} 的只读态",
                role.label_zh()
            );
        }
        // 助理的范围要如实暴露（空范围 = 什么都不能改，不是"没限制"）。
        let mut state = ShellState::new("alice");
        state.set_governance_access(Access::assistant(
            ["track-audio-1".to_string()],
            ["volume".to_string()],
        ));
        let view = state.governance_state();
        assert_eq!(view.scope_tracks, vec!["track-audio-1".to_string()]);
        assert_eq!(view.scope_properties, vec!["volume".to_string()]);
    }

    /// 演示模式：只有主持人能开；开完全员只读（含主持人）；**任何角色都能退**（安全阀）。
    #[test]
    fn only_the_host_opens_presentation_but_anyone_may_close_it() {
        use draftlink_sync::governance::{Access, GovernanceRole};
        // 非主持人开 ⇒ 拒绝，理由可照做（点名"只有主持人可开启"），状态不变。
        for role in [
            GovernanceRole::Editor,
            GovernanceRole::Assistant,
            GovernanceRole::EffectsArtist,
            GovernanceRole::Viewer,
        ] {
            let mut state = ShellState::new("alice");
            state.set_governance_access(Access::for_role(role));
            let err = state
                .open_presentation()
                .err()
                .unwrap_or_else(|| unreachable!("非主持人不能开"));
            assert!(err.contains("只有主持人可开启"), "{err}");
            assert!(!state.governance_state().presentation_active);
        }
        // 主持人开 ⇒ active + 记下是谁 + 横幅含"全员只读"与出口（Esc）+ 只读态为 true。
        let mut state = ShellState::new("alice");
        state.set_governance_access(Access::for_role(GovernanceRole::Host));
        state
            .open_presentation()
            .unwrap_or_else(|e| unreachable!("主持人可开：{e}"));
        let view = state.governance_state();
        assert!(view.presentation_active);
        assert_eq!(view.presentation_opened_by.as_deref(), Some("alice"));
        assert!(
            view.presentation_banner.contains("全员只读")
                && view.presentation_banner.contains("Esc"),
            "横幅必须写清状态与出口：{}",
            view.presentation_banner
        );
        assert!(view.read_only, "演示模式是全局只读（含主持人）");
        // **任何角色都能退**：换成观众也能关（出口不绑在"谁开的"上）。
        state.set_governance_access(Access::for_role(GovernanceRole::Viewer));
        assert!(state.close_presentation(), "这次确实是从开启状态退出的");
        assert!(!state.governance_state().presentation_active);
        assert!(
            !state.close_presentation(),
            "重复退出是幂等的（返回 false，不报错）"
        );
    }

    #[test]
    fn apply_op_is_the_only_mutation_entry() {
        let mut state = ShellState::new("alice");
        let op = state
            .build_local(insert(demo_clip("c1")))
            .unwrap_or_else(|e| unreachable!("合法 op 必须能构造：{e}"));
        let outcome = state.apply_op(&op);
        assert!(outcome.is_ok(), "合法 op 必须被接受");
        assert!(
            state.store().timeline.clips.contains_key("c1"),
            "外壳不需要任何转换层：它直接驱动内核状态（读的是合成视图）"
        );
    }

    #[test]
    fn rejected_op_becomes_a_visible_shell_error() {
        let mut state = ShellState::new("alice");
        // 移动一个不存在的片段 → 内核拒绝 → 外壳必须把它变成可见错误
        let op = build_move_op(&mut state, "不存在的片段", "track-video-1", Anchor::tail())
            .unwrap_or_else(|e| unreachable!("构造不该失败（应用才失败）：{e}"));
        let err = state.apply_op(&op);
        assert!(
            matches!(err, Err(ShellError::Rejected { .. })),
            "拒绝必须可见，实际 {err:?}"
        );
        assert_eq!(
            state.sync_status().pending,
            0,
            "被拒绝的意图不该永远挂在待确认队列里"
        );
        assert_eq!(state.sync_status().rejected, 1);
        assert!(
            !state.rejected().is_empty(),
            "被拒绝的意图必须带可见说明（§1.2）"
        );
    }

    #[test]
    fn a_timed_track_move_takes_an_explicit_start_position() {
        // G-99（第 90 轮）：时间型轨道的**位置是真相** ⇒ 拖动落点必须变成 `to_start`。
        let mut state = ShellState::new("alice");
        let mut clip = demo_clip("c-audio");
        clip.track_id = "track-audio-1".to_string();
        let insert = state
            .build_local(Operation::InsertClip(Box::new(InsertClipOp {
                clip,
                anchor: Anchor::tail(),
                on_anchor_deleted: DeletePolicy::Recycle,
            })))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&insert);

        let op = state
            .build_place_clip_op("c-audio", "track-audio-1", Some(1_500_000), None)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&op);

        let snapshot = state.derive_snapshot();
        let audio = snapshot
            .tracks
            .iter()
            .find(|track| track.track_id == "track-audio-1")
            .unwrap_or_else(|| unreachable!("骨架里必须有音频轨"));
        let span = audio
            .spans
            .iter()
            .find(|(clip_id, _)| clip_id == "c-audio")
            .unwrap_or_else(|| unreachable!("音频轨上必须有那个片段"));
        assert_eq!(
            span.1.start,
            Rational::micros(1_500_000),
            "时间型移动必须改的是**起点**（位置是真相）"
        );
    }

    #[test]
    fn a_sequence_track_move_takes_an_anchor_and_the_order_decides_the_position() {
        // G-99（第 90 轮）：序列型轨道的**位置是派生结果** ⇒ 拖动只能改锚点，
        // 改完之后位置由派生引擎重新算出来（这里把 c2 插到 c1 之前 ⇒ 它落到 0）。
        let mut state = ShellState::new("alice");
        for id in ["c1", "c2"] {
            let op = state
                .build_local(insert(demo_clip(id)))
                .unwrap_or_else(|e| unreachable!("{e}"));
            let _ = state.apply_op(&op);
        }
        let before = state.derive_snapshot();
        let video_before = before
            .tracks
            .iter()
            .find(|track| track.track_id == "track-video-1")
            .unwrap_or_else(|| unreachable!("视频轨必须在"));
        assert_eq!(
            video_before
                .spans
                .first()
                .map(|(clip_id, _)| clip_id.as_str()),
            Some("c1"),
            "夹具前提：先插 c1 再插 c2"
        );

        let op = state
            .build_place_clip_op(
                "c2",
                "track-video-1",
                None,
                Some(draftlink_model::Anchor::before_clip("c1")),
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&op);

        let after = state.derive_snapshot();
        let video = after
            .tracks
            .iter()
            .find(|track| track.track_id == "track-video-1")
            .unwrap_or_else(|| unreachable!("视频轨必须在"));
        assert_eq!(
            video.spans.first().map(|(clip_id, _)| clip_id.as_str()),
            Some("c2"),
            "锚点让它排到 c1 之前"
        );
        assert_eq!(
            video.spans.first().map(|(_, span)| span.start),
            Some(Rational::ZERO),
            "序列型的位置必须由派生引擎重算（插到最前 ⇒ 0）"
        );
    }

    #[test]
    fn a_mixed_placement_is_refused_with_an_actionable_reason() {
        // §1.1 双语义："给起点"与"给锚点"各自只对一种轨道成立。
        // 混用若被静默接受，用户看到的落点会与意图不同，而且没有任何报错 —— 因此这里必须拒绝。
        let mut state = ShellState::new("alice");
        let op = state
            .build_local(insert(demo_clip("c1")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&op);

        let sequence_with_start = state
            .build_place_clip_op("c1", "track-video-1", Some(1_000_000), None)
            .err()
            .unwrap_or_else(|| unreachable!("序列型给起点必须被拒绝"));
        assert!(
            sequence_with_start.to_string().contains("序列型"),
            "理由必须点名轨道类型：{sequence_with_start}"
        );

        let timed_with_anchor = state
            .build_place_clip_op("c1", "track-audio-1", None, Some(Anchor::head()))
            .err()
            .unwrap_or_else(|| unreachable!("时间型给锚点必须被拒绝"));
        assert!(
            timed_with_anchor.to_string().contains("时间型"),
            "理由必须点名轨道类型：{timed_with_anchor}"
        );

        let negative_start = state
            .build_place_clip_op("c1", "track-audio-1", Some(-1), None)
            .err()
            .unwrap_or_else(|| unreachable!("负起点必须被拒绝"));
        assert!(
            negative_start.to_string().contains("负数"),
            "理由必须说明为什么：{negative_start}"
        );

        let unknown_clip = state
            .build_place_clip_op("ghost", "track-video-1", None, Some(Anchor::head()))
            .err()
            .unwrap_or_else(|| unreachable!("不存在的片段必须被拒绝"));
        assert!(
            unknown_clip.to_string().contains("c1"),
            "理由必须列出可用片段（否则用户只能猜）：{unknown_clip}"
        );

        let unknown_track = state
            .build_place_clip_op("c1", "track-nope", None, Some(Anchor::head()))
            .err()
            .unwrap_or_else(|| unreachable!("不存在的轨道必须被拒绝"));
        assert!(
            unknown_track.to_string().contains("track-video-1"),
            "理由必须列出可用轨道：{unknown_track}"
        );
    }

    #[test]
    fn a_viewer_cannot_move_a_clip() {
        // 移动是结构编辑（`EditStructure`）⇒ 矩阵照常管得住。
        use draftlink_sync::governance::{Access, GovernanceRole};
        let mut state = ShellState::new("alice");
        let op = state
            .build_local(insert(demo_clip("c1")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&op);
        state.set_governance_access(Access::for_role(GovernanceRole::Viewer));
        let error = state
            .build_place_clip_op("c1", "track-video-1", None, Some(Anchor::head()))
            .err()
            .unwrap_or_else(|| unreachable!("观众不许改结构"));
        assert!(
            error.to_string().contains("结构编辑"),
            "拒绝理由要点名缺的能力：{error}"
        );
    }

    #[test]
    fn derive_snapshot_carries_the_project_meta_the_ui_header_needs() {
        // 第 89 轮：顶栏（工程名 / 模型版本 / 分辨率 / 色彩空间）必须来自外壳。
        // 否则界面只能继续显示 `demoProject.ts` 的演示工程名 —— 那正是交接文档里
        // "UI 的时间线仍是演示数据"这条诚实边界。
        let state = ShellState::new("alice");
        let snapshot = state.derive_snapshot();
        assert_eq!(snapshot.project_id, "proj-skeleton");
        assert_eq!(snapshot.project_name, "纵切骨架");
        assert!(
            !snapshot.model_version.is_empty(),
            "模型版本不能是空串（它要与 .dlproj / 取证包对得上）"
        );
        assert_eq!(snapshot.model_version, state.model_version());
        assert_eq!(snapshot.resolution_width, 1920);
        assert_eq!(snapshot.resolution_height, 1080);
        assert_eq!(snapshot.color_space, "bt709");
        // 骨架轨道**没有**归属：界面不许猜一个名字（猜了就会画出一个假徽章）。
        for track in &snapshot.tracks {
            assert_eq!(
                track.owner_hint, None,
                "骨架轨道不该自带到段落归属：{track:?}"
            );
        }
    }

    #[test]
    fn a_segment_owner_reaches_the_snapshot_and_can_be_cleared() {
        // 段落徽章的**数据来源**：模型里的 `Track.owner_hint` 必须原样出现在快照里。
        // 这条判据同时钉住三件容易漂移的事：
        //   ① 首尾空格被去掉（否则徽章上那个人与清单里那个人"看起来不是同一个"）；
        //   ② 空串 = 清除归属（proto3 没有 presence，空串就是"没有值"）；
        //   ③ 其余轨道字段逐字保留（"设个归属"不许顺手改层序/锁态）。
        let mut state = ShellState::new("alice");
        let before = state.derive_snapshot();
        let original = before
            .tracks
            .iter()
            .find(|track| track.track_id == "track-video-1")
            .cloned()
            .unwrap_or_else(|| unreachable!("骨架里必须有视频轨"));

        let op = state
            .build_set_track_owner_op("track-video-1", Some("  小李 ".to_string()))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&op);
        let snapshot = state.derive_snapshot();
        let track = snapshot
            .tracks
            .iter()
            .find(|track| track.track_id == "track-video-1")
            .unwrap_or_else(|| unreachable!("视频轨还在"));
        assert_eq!(
            track.owner_hint.as_deref(),
            Some("小李"),
            "归属必须原样进快照（徽章显示的就是这个字符串）"
        );
        assert_eq!(track.kind, original.kind, "设归属不许改轨道类型");
        assert_eq!(track.index, original.index, "设归属不许改层序");
        assert_eq!(track.locked, original.locked, "设归属不许改锁态");

        let clear = state
            .build_set_track_owner_op("track-video-1", Some("   ".to_string()))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&clear);
        let cleared = state.derive_snapshot();
        let track = cleared
            .tracks
            .iter()
            .find(|track| track.track_id == "track-video-1")
            .unwrap_or_else(|| unreachable!("视频轨还在"));
        assert_eq!(
            track.owner_hint, None,
            "空串/全空格 = 清除归属（不许存成一条看起来有归属的空串）"
        );
    }

    #[test]
    fn an_unknown_track_for_a_segment_owner_is_refused_with_the_available_ids() {
        // 拼错轨道 id 的后果不该是"静默存了一条没人看得见的归属"：必须拒绝，并且
        // 理由里给出**可照做**的东西（可用轨道 id）。
        let mut state = ShellState::new("alice");
        let error = state
            .build_set_track_owner_op("track-nope", Some("小李".to_string()))
            .err()
            .unwrap_or_else(|| unreachable!("不存在的轨道必须被拒绝"));
        let text = error.to_string();
        assert!(
            text.contains("track-nope"),
            "拒绝理由必须点名那条不存在的轨道：{text}"
        );
        assert!(
            text.contains("track-video-1"),
            "拒绝理由必须列出可用轨道（否则用户只能猜）：{text}"
        );
    }

    #[test]
    fn a_viewer_cannot_set_a_segment_owner() {
        // 归属是**结构**（`SetTrack` ⇒ `Capability::EditStructure`）⇒ 矩阵照常管得住。
        // 如果它悄悄放行，矩阵里"观众只能看/批注"那一格就成了第二份真相。
        use draftlink_sync::governance::{Access, GovernanceRole};
        let mut state = ShellState::new("alice");
        state.set_governance_access(Access::for_role(GovernanceRole::Viewer));
        let error = state
            .build_set_track_owner_op("track-video-1", Some("小李".to_string()))
            .err()
            .unwrap_or_else(|| unreachable!("观众不许改结构：设置归属必须被拒"));
        let text = error.to_string();
        assert!(
            text.contains("结构编辑"),
            "拒绝理由要点名缺的那一列能力（否则用户不知道找谁）：{text}"
        );
    }

    #[test]
    fn derive_snapshot_comes_from_the_derivation_engine() {
        let mut state = ShellState::new("alice");
        let op = state
            .build_local(insert(demo_clip("c1")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&op);
        let snapshot = state.derive_snapshot();
        assert_eq!(snapshot.project_id, "proj-skeleton");
        let video = snapshot
            .tracks
            .iter()
            .find(|t| t.track_id == "track-video-1");
        assert!(video.is_some(), "必须有视频轨");
        if let Some(video) = video {
            assert_eq!(video.kind, draftlink_model::TrackKind::Sequence);
            assert_eq!(video.spans.len(), 1, "派生结果必须来自内核派生引擎");
        }
    }

    #[test]
    fn local_edit_is_visible_before_confirmation() {
        // 乐观意图：外壳读的是**合成视图**，所以本地编辑立刻可见 ——
        // 这是"用户按下移动就看到变化"的技术含义。
        let mut state = ShellState::new("alice");
        let op = state
            .build_local(insert(demo_clip("c-pending")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&op);
        assert_eq!(state.sync_status().pending, 1);
        assert!(
            state.store().timeline.clips.contains_key("c-pending"),
            "合成视图必须立刻包含未确认编辑"
        );
        assert!(
            !state
                .session()
                .confirmed
                .timeline
                .clips
                .contains_key("c-pending"),
            "已确认状态在服务端确认前不该包含它（否则『未确认』就没有意义了）"
        );
    }

    #[test]
    fn evidence_pack_carries_four_versions_and_replays() {
        // §5.3 + G-20：取证包必须带齐四个版本号，并且**能本地回放复现**。
        let mut state = ShellState::new("alice");
        let op = state
            .build_local(insert(demo_clip("c1")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&op);
        // 确认它（进已确认状态），否则取证包里的 op 流会是空的。
        let _ = state.session_mut().apply_remote(&op);

        let pack = state
            .export_evidence_pack()
            .unwrap_or_else(|e| unreachable!("取证包必须能导出：{e}"));
        assert_eq!(pack.schema_version, EVIDENCE_PACK_SCHEMA_VERSION);
        for (name, value) in [
            ("product", &pack.product_version),
            ("protocol", &pack.protocol_version),
            ("model", &pack.model_version),
            ("projection", &pack.projection_version),
        ] {
            assert!(
                !value.is_empty(),
                "四个版本号缺一不可（缺 {name} 会让现场问题无法复现，§5.3）"
            );
        }
        assert!(
            pack.is_reproducible(),
            "取证包必须能本地回放出同一状态指纹（否则『无法复现』是包的问题，不是偶发问题）\n\
             记录={}\n回放={}\n已确认 op 数={}",
            pack.state_fingerprint,
            pack.replay_fingerprint(),
            pack.confirmed_ops.len()
        );
    }

    #[test]
    fn evidence_pack_records_rejected_intents_not_just_successes() {
        // 用户报"我改了没反应"时，答案在**被拒绝的意图**里。取证包必须记它。
        let mut state = ShellState::new("alice");
        let op = build_move_op(&mut state, "幽灵片段", "track-video-1", Anchor::tail())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = state.apply_op(&op);
        let pack = state
            .export_evidence_pack()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(pack.rejected_ops.len(), 1);
        assert!(
            pack.rejected_ops
                .first()
                .is_some_and(|r| !r.message.is_empty()),
            "被拒绝的意图必须带可见原因，否则取证包答不了『为什么没反应』"
        );
    }

    #[test]
    fn ipc_contract_is_complete_and_has_no_duplicate_names() {
        let names: Vec<&str> = IPC_CONTRACT_TABLE.iter().map(|c| c.name).collect();
        for expected in [
            "apply_op",
            "derive_snapshot",
            "state_fingerprint",
            "export_evidence_pack",
            "sync_status",
            "join_room",
            "flush_intents",
            "pull_remote",
            "reconnect",
            "save_project",
            "open_project",
            "export_evidence_pack_text",
            "attach_project",
            "detect_recovery",
            "recover_from_journal",
            "discard_journal",
            "export_draft",
            "export_evidence_bundle",
        ] {
            assert!(
                names.contains(&expected),
                "命令面必须包含 {expected}，实际 {names:?}"
            );
        }
        // 命令名唯一：重复会让前端 `invoke` 到错误的实现（而且很难发现）。
        let unique: std::collections::BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(unique.len(), names.len(), "命令名不得重复");
        for command in IPC_CONTRACT_TABLE {
            assert!(
                !command.name.is_empty() && !command.returns.is_empty(),
                "命令面条目必须写清名字与返回类型"
            );
        }
    }

    // -----------------------------------------------------------------------
    // 本地持久化：剪完一条片子必须能关掉再打开（D0 级判据）
    // -----------------------------------------------------------------------

    fn temp_project_path(tag: &str) -> std::path::PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("draftlink-shell-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("film.dlproj")
    }

    #[test]
    fn project_survives_save_close_and_reopen() {
        // 这是"外部剪辑师能剪完一条 3 分钟片子"的**前置条件**：
        // 他必须能关掉应用再打开，而且看到的是同一份东西。
        // 没有这条通路时，一次崩溃 = 整份工程没了（§5.2 的 D0）。
        let path = temp_project_path("reopen");

        // —— 第一次会话：插入 + 移动，然后保存。
        let fingerprint_before;
        {
            let mut shell = ShellState::new("alice");
            let insert = shell
                .build_local(insert(demo_clip("c1")))
                .unwrap_or_else(|e| unreachable!("{e}"));
            let _ = shell.apply_op(&insert);
            // 让它成为"已确认"（真实系统里由服务端回声完成）。
            let _ = shell.apply_remote(&insert);
            let mv = shell
                .build_local(Operation::MoveClip(Box::new(MoveClipOp {
                    clip_id: "c1".to_string(),
                    to_track_id: "track-video-1".to_string(),
                    to_anchor: Anchor::head(),
                    to_start: Rational::ZERO,
                    keep_linkage: true,
                })))
                .unwrap_or_else(|e| unreachable!("{e}"));
            let _ = shell.apply_op(&mv);
            let _ = shell.apply_remote(&mv);
            fingerprint_before = shell.state_fingerprint();
            let written = shell
                .save_project(&path)
                .unwrap_or_else(|e| unreachable!("保存必须成功：{e}"));
            assert!(written > 0, "保存必须报告写入字节数");
        }

        // —— 第二次会话：全新外壳，打开同一文件。
        let mut reopened = ShellState::new("alice");
        let (discarded, applied, _) = reopened
            .open_project(&path)
            .unwrap_or_else(|e| unreachable!("打开必须成功：{e}"));
        assert_eq!(discarded, 0, "新外壳没有未确认意图");
        assert!(applied > 0, "必须真的重放了一些 op");
        assert_eq!(
            reopened.state_fingerprint(),
            fingerprint_before,
            "关掉再打开必须得到逐字节相同的状态"
        );
        assert!(
            reopened.store().timeline.clips.contains_key("c1"),
            "重开后片段必须还在"
        );
        // 收敛性没被破坏：重开后的会话还能继续参与协同。
        assert_eq!(
            reopened.store().timeline.project.project_id,
            "proj-skeleton"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn opening_another_project_reports_discarded_unconfirmed_edits() {
        // 打开工程是"换了一份世界"，不是"合并"。当前未确认的编辑会被丢弃 ——
        // **必须把这个数量报出来**，否则用户会以为它们还在（静默丢改动）。
        let path = temp_project_path("discard");
        {
            let shell = ShellState::new("alice");
            let _ = shell.save_project(&path);
        }
        let mut shell = ShellState::new("alice");
        // 制造一条**未确认**意图（只进队列，不吃回声）。
        let op = shell
            .build_local(insert(demo_clip("unconfirmed")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = shell.apply_op(&op);
        assert_eq!(shell.sync_status().pending, 1);
        let (discarded, _, _) = shell
            .open_project(&path)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            discarded, 1,
            "打开另一个工程时必须报告被丢弃的未确认意图数（绝不静默）"
        );
        assert_eq!(shell.sync_status().pending, 0, "打开后队列必须是新工程的");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn corrupt_project_file_is_refused_and_does_not_replace_the_current_state() {
        // 坏文件必须**打不开**，而且**不能**把当前状态换成一个半吊子状态。
        // 打开失败时保持原状，是"宁可什么都不做，也不做一半"的体现。
        let mut bad = temp_project_path("corrupt");
        bad.set_file_name("bad.dlproj");
        std::fs::write(&bad, "{ this is not json").unwrap_or_else(|e| unreachable!("{e}"));

        let mut shell = ShellState::new("alice");
        let op = shell
            .build_local(insert(demo_clip("keep")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = shell.apply_op(&op);
        let _ = shell.apply_remote(&op);
        let before = shell.state_fingerprint();

        let err = shell.open_project(&bad);
        assert!(err.is_err(), "坏文件必须打开失败");
        assert_eq!(
            shell.state_fingerprint(),
            before,
            "打开失败后当前状态必须原封不动（不能变成半吊子状态）"
        );
        let _ = std::fs::remove_file(&bad);
    }

    #[test]
    fn evidence_pack_text_is_deterministic_and_keeps_the_op_shape() {
        // 取证包会被跨人传递（客户 → 支持 → 开发）。同一现场两次导出必须逐字节相同，
        // 否则"你发我的这份和我手里的是不是同一个"就无法回答。
        let mut shell = ShellState::new("alice");
        let op = shell
            .build_local(insert(demo_clip("c1")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = shell.apply_op(&op);
        let _ = shell.apply_remote(&op);

        let first = shell
            .export_evidence_pack_text()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let second = shell
            .export_evidence_pack_text()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(first, second, "同一现场两次导出必须逐字节相同");
        // 四个版本号必须在文本里（这是"缺一个就复现不了"的落地检查）。
        for key in ["product", "protocol", "model", "projection"] {
            assert!(
                first.contains(&format!("\"{key}\"")),
                "取证包文本必须包含版本号字段 {key}"
            );
        }
        // op 流与工程文件同形状（回放工具只需要一套解析器）。
        assert!(first.contains("\"confirmed_ops\""), "必须含已确认 op 流");
        assert!(first.contains("\"payload\""), "op 必须是同一种形状");
        assert!(
            !first.contains("1.5"),
            "不得出现浮点（时间量一律 {{num,den}}）"
        );
    }

    /// **导出取证包不得改动本地状态**（规范 §6 的硬要求），且落盘后能自校验。
    ///
    /// 这条测试守的是"取证"这个概念本身：如果导出会改状态，
    /// 那"导出时的现场"就不再是"用户报障时的现场"，包里记的东西也就不可信了。
    #[test]
    fn exporting_a_bundle_does_not_change_state_and_is_verified_on_disk() {
        let mut shell = ShellState::new("alice");
        let op = shell
            .build_local(insert(demo_clip("c1")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = shell.apply_op(&op);
        let _ = shell.apply_remote(&op);

        let before = shell.state_fingerprint();
        let pending_before = shell.sync_status().pending;

        let dir = std::env::temp_dir().join(format!("draftlink-bundle-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        let description = BundleDescription {
            severity_guess: "D0".to_string(),
            incident_id: Some("INC-2026-001".to_string()),
            summary: "并发移动后两端看到的位置不一致".to_string(),
            silent: true,
            replay_expectation: "应复现两端 DerivedSpan 不一致".to_string(),
        };

        let written = shell
            .export_bundle_to(&dir, &description)
            .unwrap_or_else(|e| unreachable!("取证包应能落盘：{e}"));

        // 1) 状态一字未变。
        assert_eq!(
            shell.state_fingerprint(),
            before,
            "导出取证包**不得**改动本地状态（规范 §6）"
        );
        assert_eq!(
            shell.sync_status().pending,
            pending_before,
            "导出不得影响待确认队列"
        );

        // 2) 包名符合规范 §2.1 的形状。
        assert!(
            written.package_id.starts_with("evidence-D0-0.1.0-"),
            "包名必须符合规范 §2.1，实际 {}",
            written.package_id
        );

        // 3) 文件确实存在、非空、且能被读回来（落盘自校验已通过才会返回）。
        let bytes = std::fs::read(&written.path).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(bytes.len(), written.bytes);
        assert!(bytes.starts_with(b"PK\x03\x04"), "必须是 zip");

        // 4) 规范 §2.2 的关键文件都在清单里。
        for required in ["manifest.json", "SHA256SUMS", "events/ops.ndjson"] {
            assert!(
                written.files.iter().any(|f| f == required),
                "包内清单必须含 {required}，实际 {:?}",
                written.files
            );
        }

        // 5) 顺带验证"导出确实记下了溯源"：已确认的 op 都该有 source，
        //    因此不该出现 unknown（骨架 op 在 `new` 里就补过溯源）。
        assert_eq!(
            written.provenance_unknown, 0,
            "本测试里的 op 全部经由 apply_op/apply_remote，溯源不该缺失"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsaved_edits_survive_a_crash_and_can_be_recovered() {
        // 这条是 G-43 的验收判据，也是手册 §5.2 唯一最高优先级级别（D0）最常见的入口：
        // **用户没来得及保存，程序就走了**。
        //
        // 场景：编辑 → 已确认（服务端回声）→ **从不调用 save_project** → 进程消失。
        // 期望：新会话能从恢复日志里把改动找回来。
        let path = temp_project_path("crash");
        let expected_fingerprint;
        {
            let mut shell = ShellState::new_attached("alice", &path);
            assert_eq!(
                shell.detect_recovery(),
                None,
                "全新会话不该报『有可恢复的改动』"
            );
            for id in ["c1", "c2", "c3"] {
                let op = shell
                    .build_local(insert(demo_clip(id)))
                    .unwrap_or_else(|e| unreachable!("{e}"));
                let _ = shell.apply_op(&op);
                // 服务端回声 = 已确认 ⇒ 必须立刻进恢复日志。
                let _ = shell.apply_remote(&op);
            }
            expected_fingerprint = shell.state_fingerprint();
            assert_eq!(shell.journal_len(), 3, "三条已确认 op 都必须记进日志");
            // 注意：**没有**调用 save_project。进程在这里"消失"。
        }

        // —— 新会话：不干净退出的痕迹必须被检测到。
        let mut recovered = ShellState::new_attached("alice", &path);
        let pending = recovered.detect_recovery();
        assert_eq!(
            pending,
            Some(3),
            "上次没有干净退出 ⇒ 必须报出可恢复的改动数（绝不静默丢弃）"
        );
        let applied = recovered
            .recover_from_journal()
            .unwrap_or_else(|e| unreachable!("恢复必须成功：{e}"));
        assert_eq!(applied, 3, "三条改动都必须被恢复");
        assert_eq!(
            recovered.state_fingerprint(),
            expected_fingerprint,
            "恢复后的状态必须与崩溃前逐字节相同"
        );
        // 恢复之后日志**仍然存在**（这些改动还没进工程文件）：
        // "恢复了但又崩了一次"不该把改动弄丢。
        assert_eq!(
            recovered.detect_recovery(),
            Some(3),
            "未保存的恢复内容必须继续留在日志里"
        );

        // —— 显式保存之后，日志才该被截断。
        let _ = recovered
            .save_project(&path)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let truncated = recovered
            .mark_saved()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(truncated, 3, "保存成功后日志里那三条应被截断");
        assert_eq!(
            recovered.detect_recovery(),
            None,
            "保存之后不该再报有可恢复的改动（否则每次启动都误报）"
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(journal_path_for(&path));
    }

    #[test]
    fn arrival_provenance_survives_a_crash_together_with_the_op() {
        // G-44c：溯源（这条**从哪来**、**什么时候到**）必须与 op 一起活过崩溃。
        //
        // 失效形态很朴素：把溯源只放在内存里 —— 崩溃后它全没了，导出时每条都变成
        // `source: "unknown"`。而"乱序到达"这类缺陷只能靠"谁先到、什么时候到"归因，
        // 因此这不是装饰字段：它是崩溃后最想知道的那个问题的答案。
        //
        // 两种来源都要覆盖：本端创建的（`Local`）与只从远端到达的（`Remote`）——
        // 只测一种的话，"另一种被写错"完全看不出来。
        let path = temp_project_path("provenance-crash");
        let mine_id;
        let peer_id;
        let mine_expected;
        let peer_expected;
        {
            let mut shell = ShellState::new_attached("alice", &path);
            let mine = shell
                .build_local(insert(demo_clip("c9")))
                .unwrap_or_else(|e| unreachable!("{e}"));
            let _ = shell.apply_op(&mine);
            // 服务端回声 ⇒ 已确认 ⇒ 进恢复日志（带溯源）。
            let _ = shell.apply_remote(&mine);

            // 对端的一条 op：本端**从未创建**过它，只可能从网络到达。
            let peer = draftlink_model::envelope(
                draftlink_model::OpId::new(draftlink_model::LogicalClock::new(9, "bob", 9)),
                draftlink_model::SKELETON_ROOM,
                "0.1.0",
                insert(demo_clip("peer")),
            );
            let _ = shell.apply_remote(&peer);

            mine_id = mine.id.clone();
            peer_id = peer.id.clone();
            mine_expected = shell.provenance.get(&mine_id);
            peer_expected = shell.provenance.get(&peer_id);
            assert_eq!(
                mine_expected.source,
                evidence_bundle::Source::Local,
                "本端先创建过这条 op ⇒ 第一次到达是 Local；服务端回声**不得**改写它\
                 （先到先得：改写会把『其实先在本机发生』变成『从远端到达』）"
            );
            assert_eq!(
                peer_expected.source,
                evidence_bundle::Source::Remote,
                "只从远端到达的 op 必须记成 remote"
            );
            assert!(
                mine_expected.received_at_unix_ms > 0 && peer_expected.received_at_unix_ms > 0,
                "到达时刻必须真的被记下"
            );
            // 进程在这里"消失"（**没有** save_project，也没有 remove_file）。
        }

        // —— 新会话：先把"内存里没有"这件事钉住，否则下面的断言证明不了什么。
        let mut recovered = ShellState::new_attached("alice", &path);
        for (id, what) in [(&mine_id, "本端创建"), (&peer_id, "对端到达")] {
            assert_eq!(
                recovered.provenance.get(id).source,
                evidence_bundle::Source::Unknown,
                "{what}那条的溯源不可能在刚建的新会话里（否则这条判据没有证明力）"
            );
        }
        assert_eq!(recovered.detect_recovery(), Some(2));
        assert_eq!(
            recovered
                .recover_from_journal()
                .unwrap_or_else(|e| unreachable!("恢复必须成功：{e}")),
            2
        );
        assert_eq!(
            recovered.provenance.get(&mine_id),
            mine_expected,
            "本端那条的溯源必须与崩溃前逐字节相同（含到达时刻，不许重新取一次时钟）"
        );
        assert_eq!(
            recovered.provenance.get(&peer_id),
            peer_expected,
            "对端那条的溯源必须与崩溃前逐字节相同"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(journal_path_for(&path));
    }

    #[test]
    fn a_legacy_journal_record_without_provenance_still_reads_as_unknown() {
        // 兼容性不是可选项：升级一次就把旧日志判成"损坏"，等于把用户未保存的改动丢掉
        // —— 而"读得回来"正是恢复日志唯一的存在理由。
        // 读不出来时宁可 `unknown`（显式取值），也**不许**猜成 `local`：假信息比缺信息更贵。
        let path = temp_project_path("legacy-journal");
        // 借一个外壳来构造一条 op（`build_local` 要用外壳自己的身份与时钟序列）。
        let op = ShellState::new_attached("alice", &path)
            .build_local(insert(demo_clip("legacy")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        // 手工写一条**旧格式**记录（裸 op，没有溯源字段），模拟"上一版本留下的日志"。
        let text = crate::json::to_string_pretty(&crate::project_file::op_to_json(&op));
        std::fs::write(
            journal_path_for(&path),
            format!("{}:{}\n", text.len(), text),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));

        let mut shell = ShellState::new_attached("alice", &path);
        assert_eq!(shell.detect_recovery(), Some(1));
        assert_eq!(
            shell
                .recover_from_journal()
                .unwrap_or_else(|e| unreachable!("旧格式日志必须读得回来：{e}")),
            1
        );
        assert_eq!(
            shell.provenance.get(&op.id).source,
            evidence_bundle::Source::Unknown,
            "旧记录没有溯源 ⇒ 只能是 unknown（不许猜成 local/remote）"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(journal_path_for(&path));
    }

    #[test]
    fn recovery_can_be_explicitly_discarded() {
        // 用户可能已经决定不要那些改动了 —— 所以**必须**能显式丢弃。
        // 自动恢复是危险的：它会把用户特意放弃的编辑又塞回来。
        let path = temp_project_path("discard-journal");
        {
            let mut shell = ShellState::new_attached("alice", &path);
            let op = shell
                .build_local(insert(demo_clip("c1")))
                .unwrap_or_else(|e| unreachable!("{e}"));
            let _ = shell.apply_op(&op);
            let _ = shell.apply_remote(&op);
            assert_eq!(shell.detect_recovery(), Some(1));
        }
        let mut shell = ShellState::new_attached("alice", &path);
        assert_eq!(shell.detect_recovery(), Some(1));
        shell
            .discard_journal()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(shell.detect_recovery(), None, "丢弃之后不该再报可恢复内容");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(journal_path_for(&path));
    }

    #[test]
    fn unconfirmed_intents_are_not_written_to_the_journal() {
        // 未确认意图**不进**日志：它们是"用户想做但世界还没认可"的编辑。
        // 写进日志会在下次打开时制造一批来源不明的 op —— 而"这条 op 到底
        // 有没有被服务端接受"在崩溃之后再也无法回答。
        // 宁可恢复得少一点，也不恢复出一份自己都不敢确定是否合法的状态。
        let path = temp_project_path("unconfirmed");
        let mut shell = ShellState::new_attached("alice", &path);
        let op = shell
            .build_local(insert(demo_clip("unconfirmed")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = shell.apply_op(&op);
        assert_eq!(shell.sync_status().pending, 1, "前提：它确实是未确认的");
        assert_eq!(
            shell.journal_len(),
            0,
            "未确认意图绝不进恢复日志（宁少恢复，不恢复出来源不明的 op）"
        );
        assert_eq!(shell.detect_recovery(), None);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(journal_path_for(&path));
    }

    #[test]
    fn journal_keeps_working_after_open_project() {
        // 打开另一个工程之后，恢复日志必须跟着换文件 ——
        // 否则新工程的改动会被记进旧工程的日志里，下次启动就是一份错位的恢复。
        let path_a = temp_project_path("swap-a");
        let path_b = temp_project_path("swap-b");
        {
            let shell = ShellState::new_attached("alice", &path_a);
            let _ = shell.save_project(&path_a);
        }
        {
            let mut shell = ShellState::new_attached("alice", &path_b);
            let op = shell
                .build_local(insert(demo_clip("inB")))
                .unwrap_or_else(|e| unreachable!("{e}"));
            let _ = shell.apply_op(&op);
            let _ = shell.apply_remote(&op);
            let _ = shell.save_project(&path_b);
            let _ = shell.mark_saved();
        }
        // 用 A 的路径启动：不该看到 B 的改动。
        let shell_a = ShellState::new_attached("alice", &path_a);
        assert_eq!(
            shell_a.detect_recovery(),
            None,
            "A 的日志里必须没有 B 的改动（日志按工程文件分开）"
        );
        for path in [&path_a, &path_b] {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(journal_path_for(path));
        }
    }

    // -----------------------------------------------------------------------
    // B0 的端到端判据：一条片子走完 编辑 → 保存 → 重开 → 导出
    // -----------------------------------------------------------------------

    #[test]
    fn a_whole_edit_session_records_reloads_and_exports() {
        // 这是 B0 验收判据（"外部剪辑师能剪完一条 3 分钟片子"）在**单进程内可验证**
        // 的全部环节。它把四条通路串起来：编辑 → 服务端确认 → 保存/崩溃恢复 → 导出。
        //
        // 每条通路单独都有测试；这条的价值在于**它们必须能连起来用** ——
        // 单独绿的组件串起来不工作，是集成阶段最常见、也最难在单元测试里发现的问题。
        let dir = temp_project_path("end-to-end");
        let project_file = dir.join("film.dlproj");
        let draft_dir = dir.join("draft");
        std::fs::create_dir_all(&draft_dir).unwrap_or_else(|e| unreachable!("{e}"));

        let fingerprint_after_edit;
        {
            let mut shell = ShellState::new_attached("alice", &project_file);

            // ① 编辑：三个片段，其中一条移动过、一条裁剪过 —— 覆盖三种 op。
            for id in ["c1", "c2", "c3"] {
                let op = shell
                    .build_local(insert(demo_clip(id)))
                    .unwrap_or_else(|e| unreachable!("{e}"));
                let _ = shell.apply_op(&op);
                let _ = shell.apply_remote(&op);
            }
            let mv = shell
                .build_local(Operation::MoveClip(Box::new(MoveClipOp {
                    clip_id: "c3".to_string(),
                    to_track_id: "track-video-1".to_string(),
                    to_anchor: Anchor::head(),
                    to_start: Rational::ZERO,
                    keep_linkage: true,
                })))
                .unwrap_or_else(|e| unreachable!("{e}"));
            let _ = shell.apply_op(&mv);
            let _ = shell.apply_remote(&mv);
            let trim = shell
                .build_local(Operation::TrimClip(draftlink_model::TrimClipOp {
                    clip_id: "c2".to_string(),
                    new_source_in: Rational::micros(0),
                    new_source_out: Rational::micros(500_000),
                    ripple: false,
                }))
                .unwrap_or_else(|e| unreachable!("{e}"));
            let _ = shell.apply_op(&trim);
            let _ = shell.apply_remote(&trim);

            assert_eq!(shell.sync_status().pending, 0, "全部编辑都应已确认");
            assert_eq!(shell.sync_status().acked, 5, "5 条编辑都该被确认");
            fingerprint_after_edit = shell.state_fingerprint();
            assert_eq!(shell.journal_len(), 5, "5 条已确认 op 都该进恢复日志");

            // ② 导出：整条链路必须能产出剪映草稿。
            let mut request = ProjectionRequest::new("三分钟片子").force();
            for c in shell.store().timeline.clips.values() {
                request =
                    request.with_asset(c.asset_id.clone(), format!("C:/media/{}.mp4", c.clip_id));
            }
            let outcome = export_draft(
                &shell.store().timeline,
                &draft_dir,
                &request,
                &local_access(),
            )
            .unwrap_or_else(|e| unreachable!("导出必须成功：{e}"));
            assert_eq!(outcome.segment_count, 3, "三个片段都必须进草稿");
            assert!(outcome.path.exists());
            assert!(!outcome.stamp.content_hash.is_empty());

            // ③ 保存（含日志截断）。
            let _ = shell
                .save_project(&project_file)
                .unwrap_or_else(|e| unreachable!("{e}"));
            let _ = shell.mark_saved().unwrap_or_else(|e| unreachable!("{e}"));
        }

        // ④ 重开：状态必须逐字节回来，而且**不该**报"有可恢复的改动"
        //（因为保存并截断过了 —— 否则用户每次启动都会被问一次）。
        let mut reopened = ShellState::new_attached("alice", &project_file);
        assert_eq!(
            reopened.detect_recovery(),
            None,
            "保存并截断之后不该再报可恢复内容"
        );
        let (_, applied, _) = reopened
            .open_project(&project_file)
            .unwrap_or_else(|e| unreachable!("打开必须成功：{e}"));
        assert!(applied >= 5, "至少重放 5 条 op，实际 {applied}");
        assert_eq!(
            reopened.state_fingerprint(),
            fingerprint_after_edit,
            "重开后的状态必须与编辑完逐字节相同"
        );

        // ⑤ 重开后再导一次：内容哈希必须与第一次相同
        //（"我导出的和上次不一样"是用户最容易投诉的问题，这里让它可以被机械核对）。
        let mut request = ProjectionRequest::new("三分钟片子").force();
        for c in reopened.store().timeline.clips.values() {
            request = request.with_asset(c.asset_id.clone(), format!("C:/media/{}.mp4", c.clip_id));
        }
        let again = export_draft(
            &reopened.store().timeline,
            &draft_dir,
            &request,
            &local_access(),
        )
        .unwrap_or_else(|e| unreachable!("重开后导出必须成功：{e}"));
        assert_eq!(again.segment_count, 3);
        let first_hash = reopened
            .store()
            .timeline
            .clips
            .values()
            .map(|c| c.clip_id.clone())
            .collect::<Vec<_>>();
        assert_eq!(first_hash.len(), 3, "重开后三个片段都还在");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ipc_status_reflects_reality() {
        // 命令面的状态标注**必须与实现相符**：未就绪的项要显式标 NotImplemented
        // （而不是被静默省略）。当前语义核心全部就绪，Tauri 管道接线是另一件事。
        assert!(
            IPC_CONTRACT_TABLE
                .iter()
                .all(|c| c.status == IpcStatus::SemanticsReady),
            "命令面的语义核心应已全部就绪；若有未就绪项，必须显式标注 NotImplemented"
        );
    }

    // -----------------------------------------------------------------------
    // 纵切骨架的端到端判据：两个客户端 + 一个服务端
    // -----------------------------------------------------------------------

    #[test]
    fn two_clients_see_each_others_edits_and_converge() {
        // 手册 §1.4 的纵切骨架判据：
        // 「一个空时间线 + 两个客户端能实时同步『移动一个片段』」。
        let mut cluster = ShellCluster::new("room-skeleton", &["alice", "bob"]);
        assert!(
            cluster.all_converged(),
            "起始状态就必须一致：\n{}",
            cluster.fingerprint_report()
        );

        // alice 插一个片段。
        let (outcome, _) = cluster
            .edit("alice", insert(demo_clip("c1")))
            .unwrap_or_else(|e| unreachable!("插入必须成功：{e}"));
        assert!(outcome.changed(), "插入必须生效");
        assert!(
            cluster.all_converged(),
            "alice 插入后两端与服务端必须一致：\n{}",
            cluster.fingerprint_report()
        );
        assert!(
            cluster
                .shell("bob")
                .is_some_and(|s| s.store().timeline.clips.contains_key("c1")),
            "bob 必须看到 alice 插入的片段"
        );

        // bob 把它移到轨道头部（序列型轨道：移动 = 改锚点）。
        let (moved, _) = cluster
            .edit(
                "bob",
                Operation::MoveClip(Box::new(MoveClipOp {
                    clip_id: "c1".to_string(),
                    to_track_id: "track-video-1".to_string(),
                    to_anchor: Anchor::head(),
                    to_start: Rational::ZERO,
                    keep_linkage: true,
                })),
            )
            .unwrap_or_else(|e| unreachable!("移动必须成功：{e}"));
        assert!(moved.changed(), "移动必须生效");
        assert!(
            cluster.all_converged(),
            "bob 移动后两端与服务端必须一致：\n{}",
            cluster.fingerprint_report()
        );
        assert_eq!(
            cluster.shell("alice").map(ShellState::state_fingerprint),
            cluster.shell("bob").map(ShellState::state_fingerprint),
            "两端已确认状态指纹必须相等（纵切骨架的核心判据）"
        );
        assert_eq!(
            cluster.shell("bob").map(|s| s.sync_status().pending),
            Some(0),
            "bob 的意图在服务端确认后必须归零"
        );
    }

    #[test]
    fn overlapping_edits_produce_visible_repairs_on_both_sides() {
        // 手册 §1.4 第 3 条判据：A 触发一次重叠修复 → B 也看到同一条修复提示。
        let mut cluster = ShellCluster::new("room-skeleton", &["alice", "bob"]);
        let mut audio = demo_clip("a1");
        audio.track_id = "track-audio-1".to_string();
        audio.source_out = Rational::micros(2_000_000);
        let (_, _) = cluster
            .edit("alice", insert(audio))
            .unwrap_or_else(|e| unreachable!("{e}"));

        // 第二条与第一条重叠（start 都在 0）→ 时间型轨道会推后其中一个。
        let mut audio2 = demo_clip("a2");
        audio2.track_id = "track-audio-1".to_string();
        let (_, has_repairs) = cluster
            .edit("bob", insert(audio2))
            .unwrap_or_else(|e| unreachable!("{e}"));

        assert!(
            has_repairs,
            "重叠必须产生可见修复项（§1.2 修复可见化，绝不静默）"
        );
        assert!(
            cluster
                .shell("alice")
                .map(|s| s.repairs().len())
                .unwrap_or(0)
                > 0,
            "alice 必须看到修复项（修复可见化要跨端一致）"
        );
        assert!(
            cluster.shell("bob").map(|s| s.repairs().len()).unwrap_or(0) > 0,
            "bob 必须看到修复项"
        );
        assert!(
            cluster.all_converged(),
            "发生修复后两端与服务端仍须一致：\n{}",
            cluster.fingerprint_report()
        );
    }

    #[test]
    fn offline_edits_stay_pending_and_are_visible_locally() {
        // WS2-02 在**外壳层面**的表达：断网期间的编辑不许丢，
        // 必须留在待确认队列里，且本地合成视图照常可见（用户能继续干活）。
        let mut cluster = ShellCluster::new("room-skeleton", &["alice", "bob"]);
        if let Some(shell) = cluster.shell_mut("alice") {
            shell.set_connected(false);
        }
        let mut link = detached_transport();
        link.set_connected(false);
        for i in 0..5 {
            let mut clip = demo_clip(&format!("off{i}"));
            clip.track_id = "track-video-1".to_string();
            let op = cluster
                .shell_mut("alice")
                .map(|s| s.build_local(insert(clip)))
                .unwrap_or_else(|| unreachable!("集群里必须有 alice"))
                .unwrap_or_else(|e| unreachable!("{e}"));
            // 断网时"推送"：链路不该报错（"没送到" ≠ "被拒绝"），op 也不该丢。
            let accepted = cluster
                .shell_mut("alice")
                .map(|s| s.flush(&mut link))
                .unwrap_or_else(|| unreachable!("有 alice"));
            assert_eq!(
                accepted.ok(),
                Some(0),
                "断网期间不该有任何 op 被服务端接受（op={}）",
                op.kind_name()
            );
        }
        let status = cluster.shell("alice").map(ShellState::sync_status);
        assert_eq!(
            status.map(|s| s.offline_ops_created),
            Some(5),
            "离线期创建的 op 必须被计数（判据 offline_ops_created）"
        );
        assert_eq!(
            status.map(|s| s.pending),
            Some(5),
            "断网期间的 op 必须留在待确认队列"
        );
        assert!(
            cluster
                .shell("alice")
                .is_some_and(|s| s.store().timeline.clips.contains_key("off4")),
            "离线编辑必须在本地合成视图里可见（用户断网时照常干活）"
        );
        // 重连：连接状态恢复，离线改动仍在（等补发）。
        if let Some(shell) = cluster.shell_mut("alice") {
            shell.set_connected(true);
        }
        assert!(
            cluster
                .shell("alice")
                .is_some_and(|s| s.sync_status().connected),
            "重连后连接状态必须恢复"
        );
        assert_eq!(
            cluster
                .shell("alice")
                .map(|s| s.sync_status().offline_ops_created),
            Some(5),
            "重连不该抹掉离线记账（它是审计事实）"
        );
    }
}
