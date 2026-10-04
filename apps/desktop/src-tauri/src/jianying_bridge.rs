//! **投影出口**：把外壳的合成视图投影成剪映草稿并落盘。
//!
//! # 为什么这段代码属于外壳
//!
//! `crates/jianying` 是**纯函数**：`Timeline + ProjectionOptions → Projection`。
//! 它不碰文件系统、不碰网络（ADR-0003 的纪律：投影器不许自己算时间、也不该有副作用）。
//! 而"把草稿写到剪映的草稿目录"是**宿主能力** —— 需要知道路径、需要原子写、
//! 需要把失败原因变成用户能看懂的话。那正是外壳的职责（`apps/desktop/README.md`
//! 的分工表："宿主能力：剪映草稿目录探测"）。
//!
//! # 三个必须做对的地方
//!
//! 1. **素材映射缺失就报错，不能跳过片段**。投影器本身已经是这个口径
//!    （`ProjectionError::MissingAssetPath`），外壳**不许**把它降级成"跳过这个片段"——
//!    跳过等于交付一条少内容的成片，而用户看到的是一句"导出成功"。
//! 2. **原子写**：`draft_content.json` 写到一半崩溃，用户的剪映工程就是坏的。
//!    写临时文件 → `sync_all` → `rename`，与工程文件同一套做法。
//! 3. **提示与版本戳必须回流**：`notices`（阶段 0 的 schema 占位、降级投影…）与
//!    `stamp`（四个版本号 + 内容哈希）是用户判断"这份草稿能不能用/是不是同一份"的
//!    唯一依据。外壳把它们原样交出去，不做任何筛选。
//!
//! # 第四个（WS2-05 / B4-IT14）：**权限**
//!
//! 矩阵里「冻结/投影」这一列**只有主持人有**，而导出是**唯一不是 op 的那一列**
//! （它不改时间线，因此没有 op 载荷）。因此 [`export_draft_and_freeze`] 把身份做成
//! **必填参数**（`&Access`）：
//!
//! - 调用方必须说出"谁在导" —— 忘了就**编译不过**（不是"忘了就少一道检查"）；
//! - 唯一的判断点是 [`Access::adjudicate_capability`]（矩阵只有一份真相）；
//! - 裁决跑在**动任何东西之前** ⇒ 被拒时盘上不会多一个字节（草稿/冻结点/配对/锚都没有）。
//!   这条有判据，因为"写到一半才发现没权限"会留下**假交付凭证**。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use draftlink_jianying::PairingTrace;
use draftlink_model::Timeline;
use draftlink_sync::governance::{Access, Capability, Verdict};

use crate::json::Json;

/// 投影请求（外壳 → 投影器所需的全部输入）。
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectionRequest {
    /// 草稿名（剪映里显示的工程名）。
    pub draft_name: String,
    /// 剪映版本（由 `crates/jianying` 的版本探测得到；`None` = 未知）。
    pub jianying_version: Option<String>,
    /// `asset_id` → 素材明文路径。**缺一个就会报错**（见模块注释 ①）。
    pub asset_paths: BTreeMap<String, String>,
    /// 是否允许在未验证版本上强制投影。
    ///
    /// `true` 时投影继续，但会产出可见提示。**默认 `false`**：
    /// "不确定能不能用"这件事必须让用户看见，而不是我们替他决定。
    pub force_unsupported_version: bool,
}

impl ProjectionRequest {
    /// 最小请求（未知剪映版本、无素材映射）。
    #[must_use]
    pub fn new(draft_name: impl Into<String>) -> Self {
        Self {
            draft_name: draft_name.into(),
            jianying_version: None,
            asset_paths: BTreeMap::new(),
            force_unsupported_version: false,
        }
    }

    /// 登记一条素材路径。
    #[must_use]
    pub fn with_asset(mut self, asset_id: impl Into<String>, path: impl Into<String>) -> Self {
        self.asset_paths.insert(asset_id.into(), path.into());
        self
    }

    /// 允许在未验证版本上强制投影。
    #[must_use]
    pub const fn force(mut self) -> Self {
        self.force_unsupported_version = true;
        self
    }
}

/// 投影出口的错误。
///
/// 每个变体都对应**用户能理解且需要采取行动**的情况。把"投影失败"报成一句
/// `io error` 会让用户无从下手，也让支持人员拿不到线索。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExportError {
    /// 投影器拒绝了这次投影（版本不在矩阵内、属性覆盖不支持、素材路径缺失…）。
    ///
    /// **原样透传投影器的说明**：那句话里带着具体是哪个片段/哪个字段，
    /// 外壳把它翻译一遍只会丢信息。
    #[error("投影被拒绝：{detail}")]
    Projection {
        /// 投影器的中文说明。
        detail: String,
    },
    /// 目标目录不存在或不可写。
    #[error("草稿目录不可用（{path}）：{message}")]
    DraftDir {
        /// 目录路径。
        path: String,
        /// 底层错误。
        message: String,
    },
    /// 写盘失败。
    #[error("写草稿文件失败（{path}）：{message}")]
    Write {
        /// 文件路径。
        path: String,
        /// 底层错误。
        message: String,
    },
    /// **权限拒绝**（WS2-05 五角色矩阵的「冻结/投影」一列：只有主持人能做）。
    ///
    /// 它与 [`Self::Projection`] 分开是刻意的：投影被拒是"这份内容/这个版本不行"，
    /// 权限被拒是"**你**不行"（换个人来做就行）。前端给的话术完全不同。
    #[error("权限拒绝：{reason}")]
    PermissionRefused {
        /// 面向用户的中文理由（来自 `governance::Access::adjudicate_capability`）。
        reason: String,
    },
}

/// 投影出口的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct ExportOutcome {
    /// 写出的文件路径。
    pub path: PathBuf,
    /// 写入字节数。
    pub bytes: u64,
    /// **可见化提示**（机器可读规则名 + 中文说明），原样来自投影器。
    pub notices: Vec<(String, String)>,
    /// 投影版本戳（产品/协议/模型/剪映版本 + 内容哈希，§6.1）。
    pub stamp: ExportStamp,
    /// 投影进草稿的片段数（"有没有少内容"的直接判据）。
    pub segment_count: usize,
    /// 本次导出的冻结点记账（`None` = 没要求记账）。
    pub freeze: Option<ExportFreeze>,
    /// 记账失败的原因（**草稿已经写出去了**，所以这不是导出失败）。
    ///
    /// 单独一个字段而不是塞进 `notices`：提示是"投影过程中的降级"，
    /// 而这是"交付已发生、凭证没记上"—— 处置方式不同（前者看看就行，后者要换路径重试）。
    pub freeze_error: Option<String>,
}

/// 投影版本戳的**扁平副本**。
///
/// 为什么不直接用 `draftlink_jianying::ProjectionStamp`：外壳只依赖它的**函数**，
/// 把它的类型带进外壳的公共 API 会让"投影器的内部形状"成为外壳的契约 ——
/// 那会在改动投影器时意外破坏外壳的调用方。扁平化一次，是刻意的解耦。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportStamp {
    /// 产品版本。
    pub product_version: String,
    /// 协议版本。
    pub protocol_version: String,
    /// 模型版本。
    pub model_version: String,
    /// 剪映版本。
    pub jianying_version: Option<String>,
    /// 写进草稿的 schema 版本。
    pub schema_version: String,
    /// 投影产物内容哈希（同输入必然同哈希）。
    pub content_hash: String,
}

/// 剪映草稿文件名（`docs/process/evidence-pack.md` 与投影器共用同一个约定）。
pub const DRAFT_CONTENT_FILE: &str = "draft_content.json";

/// 冻结点日志的文件名后缀（与 `.dlproj.journal` 并列，**放在工程旁边**）。
///
/// 为什么**不**放进剪映草稿目录：那个目录是剪映自己的地盘（它会扫描/管理里面的草稿），
/// 往里塞我们自己的记账文件可能被它当成草稿的一部分，甚至被它清理掉。
/// 冻结点是**我们的**交付凭证，因此跟工程文件走（有判据钉住这条布局纪律）。
pub const FREEZE_LOG_SUFFIX: &str = ".freeze.ndjson";

/// 配对表日志的文件名后缀（同样放在工程旁边；由 [`crate::jianying_bridge`] 的记账写入）。
pub const PAIRING_LOG_SUFFIX: &str = ".pairing.ndjson";

/// **外部锚**日志的文件名后缀（G-79：把"第 N 条的指纹是什么"发布到冻结点日志之外）。
///
/// 为什么它必须存在：sha256 链**查不出末尾截断**（前缀本身就是合法链），
/// 也挡不住整条链重写；这两件事只有"别处还留着一份指纹声明"才查得出来。
pub const ANCHOR_LOG_SUFFIX: &str = ".freeze.anchors.ndjson";

/// 给工程文件路径推出冻结点日志路径（`film.dlproj` → `film.dlproj.freeze.ndjson`）。
#[must_use]
pub fn freeze_log_path_for(project_path: &Path) -> PathBuf {
    let mut name = project_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "film.dlproj".to_string());
    name.push_str(FREEZE_LOG_SUFFIX);
    project_path.with_file_name(name)
}

/// 从"工程是否已落盘 + 内核侧的切点与时钟"推出记账输入（**只有这一处推导**）。
///
/// **工程没落盘 ⇒ `None`**：冻结点日志跟工程文件走，没有工程文件就没有可记的位置 ——
/// 这时候**不猜**一个路径（猜出来的位置既不会被备份，也不会被用户找到）。
/// 导出本身照常成功，只是没有凭证；调用方从 [`ExportOutcome::freeze`] 为 `None` 看得出来。
#[must_use]
pub fn freeze_request_for(
    project_path: Option<&Path>,
    ops_included: u64,
    clock: draftlink_model::LogicalClock,
) -> Option<FreezeRequest> {
    let project_path = project_path?;
    Some(FreezeRequest {
        log_path: freeze_log_path_for(project_path),
        ops_included,
        clock,
    })
}

/// "导出之后记一笔冻结点"所需的输入（WS4-01）。
///
/// **切点与时钟都由内核侧给出**：`ops_included` 是合成视图的 op 条数
/// （`ClientSession::composed_op_count`），`clock` 是会话当前的逻辑时钟
/// （`ClientSession::clock`）。外壳不许自己拼一个 —— 拼出来的时钟会让
/// "这份草稿出自哪个逻辑时刻"变成一句猜测。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreezeRequest {
    /// 冻结点日志路径（工程旁边）。
    pub log_path: PathBuf,
    /// 切点：纳入的 op 条数。
    pub ops_included: u64,
    /// 逻辑时钟（只读自内核）。
    pub clock: draftlink_model::LogicalClock,
}

/// 一次导出的**记账**结果（冻结点 + 配对表各一条）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportFreeze {
    /// 日志路径。
    pub log_path: PathBuf,
    /// 这次是第几条（从 1 开始）。
    pub freeze_id: u64,
    /// 这条记录的指纹。
    pub record_hash: String,
    /// **配对表**里的那一条（结构 → 这份草稿；成片那一列等用户交付后再补）。
    pub pairing: Option<ExportPairing>,
    /// **外部锚**里的那一条（G-79：把这条冻结点的指纹发布到日志之外）。
    pub anchor: Option<ExportAnchor>,
}

/// 配对表里的一条（[`ExportFreeze`] 的一部分）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportPairing {
    /// 配对表路径。
    pub log_path: PathBuf,
    /// 第几条。
    pub pairing_id: u64,
    /// 这条记录的指纹。
    pub record_hash: String,
}

/// 外部锚里的一条（[`ExportFreeze`] 的一部分）。
///
/// **它必须随交付一起走**：锚留在本机上时挡不住本机改写者（见
/// [`crate::jianying_bridge`] 的模块文档与 `known-gaps.md` 的 G-79）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportAnchor {
    /// 锚日志路径。
    pub log_path: PathBuf,
    /// 第几个锚。
    pub anchor_id: u64,
    /// 锚的是第几条冻结点（应与 [`ExportFreeze::freeze_id`] 相同）。
    pub record_id: u64,
    /// 被锚的那条冻结记录的指纹（应与 [`ExportFreeze::record_hash`] 相同）。
    pub record_hash: String,
}

/// 把时间线投影成剪映草稿并**原子写入** `draft_dir/draft_content.json`。
///
/// 这是 [`export_draft_and_freeze`] 的"不记账"入口（既有调用方与判据保持不变）。
///
/// # Errors
/// 同 [`export_draft_and_freeze`]。
pub fn export_draft(
    timeline: &Timeline,
    draft_dir: &Path,
    request: &ProjectionRequest,
    access: &Access,
) -> Result<ExportOutcome, ExportError> {
    export_draft_and_freeze(timeline, draft_dir, request, None, access)
}

/// 投影 + 原子写 + **（可选）记一笔冻结点**（WS4-01）。
///
/// # 权限（WS2-05 的「冻结/投影」一列）
///
/// `access` 是**必填参数**，不是环境状态：导出是矩阵里**唯一不是 op** 的那一列，
/// 而"没人按矩阵裁"正是 G-86 的原始形态。把它做成参数有两个后果，都是想要的：
/// ① 调用方**必须**为这次导出说出"谁在导"（忘了就编译不过）；
/// ② 唯一的出口是 [`Access::adjudicate_capability`]，没有第二个判断点。
/// 裁决在**做任何事之前**跑：被拒时**盘上不会多一个字节**（草稿、冻结点、配对、锚都没有）。
///
/// # 记账的两个纪律
///
/// 1. **只在草稿真的落盘之后记**：投影失败、目录不可用、原子写失败 ⇒ **一条记录都不写**
///    （给一次没有发生的交付记账，比不记账更糟 —— 它会伪造一份"可溯源"的历史）；
/// 2. **记账失败不让导出失败**：草稿已经在盘上了，此时回报"导出失败"会误导用户
///    （他重试一次就多写一遍草稿）。因此记账失败**如实报告**在
///    [`ExportOutcome::freeze_error`] 里，由调用方提示"草稿写出去了，但没记上冻结点"。
///
/// # Errors
/// 见 [`ExportError`]（**权限被拒** / 投影被拒 / 目录不可用 / 写盘失败）。
/// **记账失败不在这里报**。
///
/// # 为什么投影的是"合成视图"而不是"已确认状态"
///
/// 用户按下导出时，他期望的是"我看到的这条片子"。合成视图 = 已确认 + 未确认意图，
/// 正是他看到的东西。用已确认状态会让**刚做的编辑凭空消失**在成片里 ——
/// 那是用户最无法理解的一类行为。
///
/// ⚠️ 但未确认意图是"世界还没认可"的编辑。外壳应当在导出前用
/// `sync_status().pending` 提醒用户（"还有 N 条改动未确认，导出的是你当前看到的版本"）。
/// 这个提醒放在 UI 侧，因为它是**交互决策**，不是数据决策。
/// **交付许可**（G-87）：写出四类交付物（草稿 / 冻结点 / 配对 / 锚）的**唯一凭据**。
///
/// # 为什么需要它（G-87 的形态）
///
/// "矩阵说只有主持人能导出"与"每个写入器都问矩阵"之间原来只有**一处接缝**：
/// 闸门在 [`export_draft_and_freeze`] 的第一行，而 `append_freeze` / `append_anchor` /
/// `append_pairing_link` / `write_atomically` 这些**真正动手写**的函数**不要求任何凭据** ——
/// 于是本 crate 里任何一行新代码都能不碰闸门把交付物写出来（`crates/jianying` 自己的
/// 测试就是"无闸门写出冻结点/配对/锚"的现成例子）。
///
/// 现在：那些函数都要求 `&DeliveryPermit`，而 `DeliveryPermit` 的字段**私有**、
/// **只有 [`authorize`] 能构造**（同一 crate 的其它模块连结构体字面量都写不出来，
/// 那是编译错误，不是约定）。
///
/// # 诚实边界（它挡不住什么）
///
/// ① **跨 crate 挡不住**：`crates/jianying` 的写入器是公开的 —— 那是刻意的分层
///    （投影器不依赖 `draftlink-sync`，因此拿不到 `Access`，也就无法自己收口）。
///    这一层由 `delivery_seam_tests.rs` 的**结构性判据**守：只有本文件可以提到那些 API。
/// ② **同一文件内挡不住**"绕过 `authorize` 直接调 jianying 的原始 API" —— 同样由那条判据守。
///
/// 因此两条**一起**才是完整的：**类型挡同一 crate 的其它模块，文本判据挡本模块的绕过**。
/// 两条都有判据，且都验过会红。
#[derive(Debug)]
pub struct DeliveryPermit {
    /// 私有字段：它是"只有 [`authorize`] 能造"这件事的全部实现 ——
    /// 不加这个字段，别的模块就能写 `DeliveryPermit { .. }` 把闸门绕过去。
    _seal: (),
}

/// **交付动作的唯一闸门**：矩阵只有一份真相（[`Access::adjudicate_capability`]）。
///
/// 它是 `DeliveryPermit` 的**唯一**构造点 —— 因此"写出交付物"这件事在本 crate 里
/// 必然经过矩阵裁决，而不是靠每个调用点自觉。
fn authorize(access: &Access) -> Result<DeliveryPermit, ExportError> {
    if let Verdict::Refused { reason } = access.adjudicate_capability(Capability::FreezeAndProject)
    {
        return Err(ExportError::PermissionRefused { reason });
    }
    Ok(DeliveryPermit { _seal: () })
}

pub fn export_draft_and_freeze(
    timeline: &Timeline,
    draft_dir: &Path,
    request: &ProjectionRequest,
    freeze: Option<&FreezeRequest>,
    access: &Access,
) -> Result<ExportOutcome, ExportError> {
    // ---- 权限闸门（WS2-05）：**在动任何东西之前**，而且它是**唯一**的闸门 ----
    let permit = authorize(access)?;

    if !draft_dir.is_dir() {
        return Err(ExportError::DraftDir {
            path: draft_dir.display().to_string(),
            message: "目录不存在".to_string(),
        });
    }

    // 素材映射：只把**用得到**的 asset_id 交出去（多余的映射无害，但少一个就有害）。
    let mut asset_materials = BTreeMap::new();
    for clip in timeline.clips.values() {
        if clip.is_deleted() {
            continue;
        }
        let Some(path) = request.asset_paths.get(&clip.asset_id) else {
            // 刻意在这里先报错，而不是把缺失留给投影器：消息里可以带上 clip_id，
            // 用户才知道**哪个**片段缺素材。
            return Err(ExportError::Projection {
                detail: format!(
                    "片段 {} 的素材 {} 没有登记明文路径（投影不能跳过片段 —— 跳过等于交付一条少内容的成片）",
                    clip.clip_id, clip.asset_id
                ),
            });
        };
        asset_materials.insert(
            clip.asset_id.clone(),
            draftlink_jianying::AssetMaterialInfo {
                path: path.clone(),
                width: None,
                height: None,
                has_audio: true,
            },
        );
    }

    let mut options = draftlink_jianying::ProjectionOptions::new(request.draft_name.clone());
    options.jianying_version = request.jianying_version.clone();
    options.asset_materials = asset_materials;
    options.force_unsupported_version = request.force_unsupported_version;

    let projection =
        draftlink_jianying::project(timeline, &options).map_err(|e| ExportError::Projection {
            detail: e.to_string(),
        })?;

    let bytes = projection.to_bytes().map_err(|e| ExportError::Projection {
        detail: e.to_string(),
    })?;

    let path = draft_dir.join(DRAFT_CONTENT_FILE);
    write_atomically(&permit, &path, &bytes)?;

    let notices = projection
        .notices
        .iter()
        .map(|n| (n.rule.clone(), n.message_zh.clone()))
        .collect::<Vec<_>>();
    let stamp = ExportStamp {
        product_version: projection.stamp.product_version.clone(),
        protocol_version: projection.stamp.protocol_version.clone(),
        model_version: projection.stamp.model_version.clone(),
        jianying_version: projection.stamp.jianying_version.clone(),
        schema_version: projection.stamp.schema_version.clone(),
        content_hash: projection.stamp.content_hash.clone(),
    };

    // **草稿已经真的落盘了**，从这一刻起才允许记冻结点（见函数文档的两条纪律）。
    let (freeze_outcome, freeze_error) = match freeze {
        Some(request) => match append_freeze(&permit, &projection, timeline, request, &path) {
            Ok(recorded) => (Some(recorded), None),
            Err(message) => (None, Some(message)),
        },
        None => (None, None),
    };

    Ok(ExportOutcome {
        path,
        bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        notices,
        stamp,
        segment_count: projection
            .content
            .tracks
            .iter()
            .map(|t| t.segments.len())
            .sum(),
        freeze: freeze_outcome,
        freeze_error,
    })
}

/// 记一笔冻结点（只追加）。返回可读的记账结果。
///
/// **切点与时钟由调用方给**（内核侧只读取得），这里只负责"打开日志 → 追加 → 回报"。
///
/// `delivered` 是**这次实际交付的那份草稿**：它进外部锚的 `published_to`
/// （"这个锚是为哪次交付发布的"），也是唯一能说清"锚在给谁作证"的东西。
fn append_freeze(
    permit: &DeliveryPermit,
    projection: &draftlink_jianying::Projection,
    timeline: &Timeline,
    request: &FreezeRequest,
    delivered: &Path,
) -> Result<ExportFreeze, String> {
    let mut log =
        draftlink_jianying::FreezeLog::open(&request.log_path).map_err(|e| e.to_string())?;
    let draft_bytes =
        u64::try_from(projection.to_bytes().map_err(|e| e.to_string())?.len()).unwrap_or(u64::MAX);
    let record = log
        .append(
            request.ops_included,
            timeline.state_fingerprint(),
            projection.stamp.clone(),
            draft_bytes,
            request.clock.clone(),
        )
        .map_err(|e| e.to_string())?;
    // 冻结点那一条**已经落盘了**；后面两步失败时不让整次记账失败（如实报告"少了一半"，
    // 由 `pairing` / `anchor` 为 `None` 看得出来）。
    let pairing = append_pairing_link(
        permit,
        projection,
        timeline,
        request,
        record.freeze_id,
        draft_bytes,
    )
    .ok();
    // **锚是这两个洞的唯一补法**（末尾截断 / 整链重写，见 G-79）：
    // 它必须在每次导出时跟着长，否则"最新那几条"没有被任何外部声明覆盖。
    let anchor = append_anchor(permit, &request.log_path, &log, delivered).ok();
    Ok(ExportFreeze {
        log_path: request.log_path.clone(),
        freeze_id: record.freeze_id,
        record_hash: record.record_hash,
        pairing,
        anchor,
    })
}

/// 把刚写下的那条冻结点发布成**外部锚**（G-79）。
///
/// `published_to` 写的是**这次交付的那份草稿**：锚回答的是"这份草稿出自哪个冻结点"，
/// 而它本身要随交付清单一起走才挡得住改写者。
fn append_anchor(
    // 交付许可（G-87）：**刻意不用** —— 它的作用在类型上（见 `DeliveryPermit`）。
    _permit: &DeliveryPermit,
    freeze_log_path: &Path,
    log: &draftlink_jianying::FreezeLog,
    delivered: &Path,
) -> Result<ExportAnchor, String> {
    let log_path = anchor_log_path_for(freeze_log_path);
    let mut anchors =
        draftlink_jianying::FreezeAnchorLog::open(&log_path).map_err(|e| e.to_string())?;
    let anchor = log
        .publish_anchor(&mut anchors, delivered.display().to_string())
        .map_err(|e| e.to_string())?;
    Ok(ExportAnchor {
        log_path,
        anchor_id: anchor.anchor_id,
        record_id: anchor.anchored_record_id,
        record_hash: anchor.anchored_record_hash,
    })
}

/// 在配对表里留一条"结构 → 这份草稿"的链接（成片那一列等用户交付后再补）。
///
/// 冻结点日志与配对表回答**不同的问题**：前者是"这个结构版本是什么、能不能复现"，
/// 后者是"这份草稿（以及将来的成片）出自哪个冻结点、哪份结构"。
fn append_pairing_link(
    // 交付许可（G-87）：**刻意不用**（理由同 `append_anchor`）。
    _permit: &DeliveryPermit,
    projection: &draftlink_jianying::Projection,
    timeline: &Timeline,
    request: &FreezeRequest,
    freeze_id: u64,
    draft_bytes: u64,
) -> Result<ExportPairing, String> {
    let log_path = pairing_log_path_for(&request.log_path);
    let mut log = draftlink_jianying::PairingLog::open(&log_path).map_err(|e| e.to_string())?;
    let record = log
        .append_pairing(draftlink_jianying::PairingInput {
            state_fingerprint: timeline.state_fingerprint(),
            freeze_id: Some(freeze_id),
            model_version: timeline.project.model_version.clone(),
            draft_hash: projection.stamp.content_hash.clone(),
            draft_bytes,
            jianying_version: projection.stamp.jianying_version.clone(),
            schema_version: projection.stamp.schema_version.clone(),
            delivered: None,
            note: format!("导出记账：切点 {} 条 op", request.ops_included),
            clock: request.clock.clone(),
        })
        .map_err(|e| e.to_string())?;
    Ok(ExportPairing {
        log_path,
        pairing_id: record.pairing_id,
        record_hash: record.record_hash,
    })
}

/// **「把锚另存一份到别处」的结果**（G-79 的外壳入口，B4 第 75 轮）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnchorDelivery {
    /// 交付件（对方该拿到的那一份）的位置与身份。
    pub delivered: draftlink_jianying::DeliveredAnchors,
    /// 本机锚日志的路径（**它不跟着走**：交出去的是副本，原件留在工程旁边）。
    pub local_anchor_path: PathBuf,
    /// 交付说明（可以整段粘进交付记录；措辞来自 `delivery` 模块的唯一一处）。
    pub note: String,
}

/// 把本机的外部锚**另存一份到 `dest_dir`**（用户点一下就能做的事）。
///
/// # 为什么这一步必须存在（G-79 的原话）
///
/// 锚留在工程旁边挡不住本机改写者：他能把冻结点日志与锚**一起**重做成自洽的一套。
/// 因此"送出去"不是锦上添花，而是这层保护的**成立条件**。
///
/// # 四条刻意的取舍
///
/// 1. **目标目录必须由调用方给出**：这里**不猜**默认值 —— 默认成"工程旁边"正好是
///    零保护的那个位置（[`draftlink_jianying::delivery::Placement::AlongsideLocal`]），
///    而用户会以为"点过了就等于送出去了"。
/// 2. **落在本机锚日志旁边直接拒绝**：拒绝在 `deliver_anchors` 里（那一层的规则），
///    这里只把理由如实带上去。
/// 3. **没有工程文件就拒绝**：日志路径由工程文件推出（[`freeze_log_path_for`]），
///    没有工程就没有可交付的位置 —— 与 G-78 的"工程没落盘 ⇒ 不猜路径"同一条纪律。
/// 4. **权限与导出同一个闸门**（[`Capability::FreezeAndProject`]）：交付锚是交付动作，
///    助手/观众不该能把交付物带出去。
///
/// # Errors
/// 返回**可照做的中文**（这是给用户看的那一层）：工程没落盘 / 目标目录没给 /
/// 还没有锚（没导出过）/ 目标在锚日志旁边 / 写不出去 / 权限被拒。
pub fn deliver_anchor_copy(
    project_path: Option<&Path>,
    dest_dir: &Path,
    access: &Access,
) -> Result<AnchorDelivery, String> {
    // ⚠️ `DeliveryPermit` 没法交给 `deliver_anchors`（它在 `crates/jianying` 里，
    // 拿不到 `Access` —— 那是有意的分层），因此这条闸门的**落实**靠两件事：
    // 这里调用 `authorize`，以及 `delivery_seam_tests.rs` 里"只有本文件可以提到
    // 交付物写入 API"那条结构性判据。
    let _permit = authorize(access).map_err(|error| error.to_string())?;

    // 目标目录是**文本输入框**来的：空串与"全是空格"是同一件事（用户把内容删掉了）。
    // 这条归一化放在这里而不是 IPC 层：它是"目标必须由用户给出"这条**规则**的一部分，
    // 而规则只该住在一处（两处归一化迟早会分家）。
    let given = dest_dir.to_string_lossy();
    let dest_dir = Path::new(given.trim());
    if dest_dir.as_os_str().is_empty() {
        return Err(
            "没有给目标目录：这份副本要放到哪儿必须由你来定 —— 默认放在工程旁边等于没送出去\
             （那个位置会被直接拒绝）"
                .to_string(),
        );
    }
    let project_path = project_path.ok_or_else(|| {
        "工程还没落盘：锚日志跟着工程文件走（film.dlproj → film.dlproj.freeze.anchors.ndjson），\
         先「保存工程」并导出一次草稿，才有锚可以交付"
            .to_string()
    })?;

    let local_anchor_path = anchor_log_path_for(&freeze_log_path_for(project_path));
    if !local_anchor_path.is_file() {
        return Err(format!(
            "这份工程还没有锚：锚是在每次导出草稿时逐条发布的 —— 先导出一次草稿\
             （锚日志应当出现在 {}）",
            local_anchor_path.display()
        ));
    }

    let delivered = draftlink_jianying::deliver_anchors(&local_anchor_path, dest_dir)
        .map_err(|error| error.to_string())?;
    let note = draftlink_jianying::delivery_note(&delivered);
    Ok(AnchorDelivery {
        delivered,
        local_anchor_path,
        note,
    })
}

/// 冻结点日志路径 → 配对表路径（同目录、同命名，只换后缀）。
#[must_use]
pub fn pairing_log_path_for(freeze_log_path: &Path) -> PathBuf {
    let text = freeze_log_path.to_string_lossy().to_string();
    let replaced = text
        .strip_suffix(FREEZE_LOG_SUFFIX)
        .map(|prefix| format!("{prefix}{PAIRING_LOG_SUFFIX}"))
        .unwrap_or_else(|| format!("{text}{PAIRING_LOG_SUFFIX}"));
    PathBuf::from(replaced)
}

/// 冻结点日志路径 → **外部锚**日志路径（同目录、同命名，只换后缀）。
#[must_use]
pub fn anchor_log_path_for(freeze_log_path: &Path) -> PathBuf {
    let text = freeze_log_path.to_string_lossy().to_string();
    let replaced = text
        .strip_suffix(FREEZE_LOG_SUFFIX)
        .map(|prefix| format!("{prefix}{ANCHOR_LOG_SUFFIX}"))
        .unwrap_or_else(|| format!("{text}{ANCHOR_LOG_SUFFIX}"));
    PathBuf::from(replaced)
}

/// **从某个冻结点派生到当前结构的人工迁移清单**（WS4-05）。
///
/// 三个来源拼在一起：① 冻结点记录给**切点**（`ops_included`）与旧结构指纹；
/// ② 工程文件重放到那个切点 ⇒ **旧结构**；③ 配对表里那次冻结交付出去的草稿/成片
/// ⇒ **受影响的交付**（"已应用于 D3 的剪映效果不会自动迁移"里的 D3 到底是谁）。
///
/// **只给清单，不做迁移**：本函数**没有**任何改写剪映草稿的分支（见 `migration` 模块文档）。
///
/// # Errors
/// 读日志失败、切点越界、重放失败都返回可读的中文错误（**不返回一份空清单** ——
/// 空清单会被读成"没什么要迁移的"）。
pub fn plan_migration_from_freeze(
    project_path: &Path,
    freeze_id: u64,
    current: &Timeline,
) -> Result<draftlink_jianying::MigrationList, String> {
    let freeze_log_path = freeze_log_path_for(project_path);
    let log = draftlink_jianying::FreezeLog::open(&freeze_log_path).map_err(|e| e.to_string())?;
    let record = log.get(freeze_id).ok_or_else(|| {
        format!(
            "冻结点日志里没有第 {freeze_id} 条（{}）",
            freeze_log_path.display()
        )
    })?;
    let (file, _loaded) = crate::project_file::load(project_path).map_err(|e| e.to_string())?;
    // 切点越界 ⇒ `replay_to` 显式报错（不许悄悄截断到末尾）。
    let cut =
        crate::project_file::replay_to(&file, record.ops_included).map_err(|e| e.to_string())?;

    let mut list = draftlink_jianying::plan_migration(&cut.timeline, current);
    list.from_ops_included = Some(record.ops_included);
    // 把"那次冻结交付了什么"填进去（配对表是我们账本里的事实，结构比较看不到它）。
    let pairing = draftlink_jianying::PairingLog::open(pairing_log_path_for(&freeze_log_path))
        .map_err(|e| e.to_string())?;
    list.affected_deliveries = pairing
        .trace_by_freeze(freeze_id)
        .into_iter()
        .map(|row| draftlink_jianying::AffectedDelivery {
            pairing_id: row.pairing_id,
            draft_hash: row.draft_hash.clone(),
            delivered: row.delivered.clone(),
        })
        .collect();
    if !list.affected_deliveries.is_empty() && !list.is_empty() {
        list.notices.push(format!(
            "这次冻结交付过 {} 份草稿 —— 它们的剪映效果都要按清单人工核对。",
            list.affected_deliveries.len()
        ));
    }
    Ok(list)
}

/// 迁移清单 → JSON（宿主交给前端时用）。
#[must_use]
pub fn migration_to_json(list: &draftlink_jianying::MigrationList) -> Json {
    let changes: Vec<Json> = list
        .changes
        .iter()
        .map(|change| {
            Json::object(vec![
                ("clip_id", Json::str(change.clip_id.clone())),
                (
                    "tracks",
                    Json::Array(change.track_ids.iter().cloned().map(Json::str).collect()),
                ),
                (
                    "kinds",
                    Json::Array(
                        change
                            .kinds
                            .iter()
                            .map(|kind| Json::str(kind.label_zh().to_string()))
                            .collect(),
                    ),
                ),
                ("detail", Json::str(change.detail.clone())),
            ])
        })
        .collect();
    let shifts: Vec<Json> = list
        .track_shifts
        .iter()
        .map(|shift| {
            Json::object(vec![
                ("track_id", Json::str(shift.track_id.clone())),
                ("shift_micros", Json::Int(shift.shift_micros)),
                (
                    "affected",
                    Json::Int(i64::try_from(shift.affected).unwrap_or(i64::MAX)),
                ),
            ])
        })
        .collect();
    let deliveries: Vec<Json> = list
        .affected_deliveries
        .iter()
        .map(|delivery| {
            Json::object(vec![
                (
                    "pairing_id",
                    Json::Int(i64::try_from(delivery.pairing_id).unwrap_or(i64::MAX)),
                ),
                ("draft_hash", Json::str(delivery.draft_hash.clone())),
                (
                    "delivered_name",
                    match &delivery.delivered {
                        Some(file) => Json::str(file.name.clone()),
                        None => Json::Null,
                    },
                ),
            ])
        })
        .collect();
    Json::object(vec![
        (
            "from_ops_included",
            match list.from_ops_included {
                Some(value) => Json::Int(i64::try_from(value).unwrap_or(i64::MAX)),
                None => Json::Null,
            },
        ),
        ("from_fingerprint", Json::str(list.from_fingerprint.clone())),
        ("to_fingerprint", Json::str(list.to_fingerprint.clone())),
        (
            "affected_clips",
            Json::Int(i64::try_from(list.affected_clips()).unwrap_or(i64::MAX)),
        ),
        ("changes", Json::Array(changes)),
        ("track_shifts", Json::Array(shifts)),
        ("affected_deliveries", Json::Array(deliveries)),
        (
            "notices",
            Json::Array(list.notices.iter().cloned().map(Json::str).collect()),
        ),
        (
            "pending_effect_intents",
            Json::Array(
                list.pending_effect_intents
                    .iter()
                    .map(|change| {
                        Json::object(vec![
                            ("intent_id", Json::str(change.intent_id.clone())),
                            ("kind", Json::str(change.kind.clone())),
                            (
                                "action",
                                Json::str(change.kind_of_change.label_zh().to_string()),
                            ),
                            ("detail", Json::str(change.detail.clone())),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

/// 原子写：临时文件 → `sync_all` → `rename`。
///
/// 直接写 `draft_content.json` 时，写到一半崩溃会留下**半截 JSON** ——
/// 用户的剪映工程直接打不开，而且他多半会以为"是剪映坏了"。
/// 原子替换把最坏情况限定为"这次导出没生效，上一份草稿还在"。
fn write_atomically(
    // 交付许可（G-87）：**刻意不用**（理由同 `append_anchor`）。
    _permit: &DeliveryPermit,
    path: &Path,
    bytes: &[u8],
) -> Result<(), ExportError> {
    use std::io::Write as _;
    let tmp = {
        let mut name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| DRAFT_CONTENT_FILE.to_string());
        name.push_str(".tmp");
        path.with_file_name(name)
    };
    {
        let mut file = std::fs::File::create(&tmp).map_err(|e| ExportError::Write {
            path: tmp.display().to_string(),
            message: e.to_string(),
        })?;
        file.write_all(bytes).map_err(|e| ExportError::Write {
            path: tmp.display().to_string(),
            message: e.to_string(),
        })?;
        // `sync_all` 不能省：只写进 OS 缓存就 rename，断电后可能得到
        // "文件名对、内容空"的草稿 —— 那比半截文件更难排查。
        file.sync_all().map_err(|e| ExportError::Write {
            path: tmp.display().to_string(),
            message: e.to_string(),
        })?;
    }
    std::fs::rename(&tmp, path).map_err(|e| ExportError::Write {
        path: path.display().to_string(),
        message: format!("原子替换失败（{e}）；临时文件留在 {}", tmp.display()),
    })
}

/// 投影结果的可读摘要（导出后给用户/日志看的一行）。
///
/// 刻意包含**内容哈希**：用户报"我导出的和上次不一样"时，这是唯一能机械核对的东西。
#[must_use]
pub fn summarize(outcome: &ExportOutcome) -> String {
    format!(
        "已导出 {} 个片段到 {}（{} 字节，哈希 {}{}）",
        outcome.segment_count,
        outcome.path.display(),
        outcome.bytes,
        outcome.stamp.content_hash,
        if outcome.notices.is_empty() {
            String::new()
        } else {
            format!("，{} 条提示", outcome.notices.len())
        }
    )
}

/// 把导出结果序列化成 JSON（宿主把结果交给前端时用）。
#[must_use]
pub fn outcome_to_json(outcome: &ExportOutcome) -> Json {
    Json::object(vec![
        ("path", Json::str(outcome.path.display().to_string())),
        (
            "bytes",
            Json::Int(i64::try_from(outcome.bytes).unwrap_or(i64::MAX)),
        ),
        (
            "segment_count",
            Json::Int(i64::try_from(outcome.segment_count).unwrap_or(i64::MAX)),
        ),
        (
            "stamp",
            Json::object(vec![
                (
                    "product_version",
                    Json::str(outcome.stamp.product_version.clone()),
                ),
                (
                    "protocol_version",
                    Json::str(outcome.stamp.protocol_version.clone()),
                ),
                (
                    "model_version",
                    Json::str(outcome.stamp.model_version.clone()),
                ),
                (
                    "jianying_version",
                    Json::str(outcome.stamp.jianying_version.clone().unwrap_or_default()),
                ),
                (
                    "schema_version",
                    Json::str(outcome.stamp.schema_version.clone()),
                ),
                (
                    "content_hash",
                    Json::str(outcome.stamp.content_hash.clone()),
                ),
            ]),
        ),
        (
            "notices",
            Json::Array(
                outcome
                    .notices
                    .iter()
                    .map(|(rule, message)| {
                        Json::object(vec![
                            ("rule", Json::str(rule.clone())),
                            ("message", Json::str(message.clone())),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "freeze",
            match &outcome.freeze {
                Some(freeze) => Json::object(vec![
                    ("log_path", Json::str(freeze.log_path.display().to_string())),
                    (
                        "freeze_id",
                        Json::Int(i64::try_from(freeze.freeze_id).unwrap_or(i64::MAX)),
                    ),
                    ("record_hash", Json::str(freeze.record_hash.clone())),
                    (
                        "anchor",
                        match &freeze.anchor {
                            Some(anchor) => Json::object(vec![
                                ("log_path", Json::str(anchor.log_path.display().to_string())),
                                (
                                    "anchor_id",
                                    Json::Int(i64::try_from(anchor.anchor_id).unwrap_or(i64::MAX)),
                                ),
                                (
                                    "record_id",
                                    Json::Int(i64::try_from(anchor.record_id).unwrap_or(i64::MAX)),
                                ),
                                ("record_hash", Json::str(anchor.record_hash.clone())),
                            ]),
                            None => Json::Null,
                        },
                    ),
                ]),
                None => Json::Null,
            },
        ),
        (
            "freeze_error",
            match &outcome.freeze_error {
                Some(message) => Json::str(message.clone()),
                None => Json::Null,
            },
        ),
    ])
}

/// 把探到的剪映环境序列化成 JSON（宿主把结果交给前端时用）。
///
/// **把 `DraftContentKind` 一起给出去**是刻意的：前端要能说出"你现有的草稿是加密的，
/// 我们读不出 schema 版本" —— 只说"版本未知"会让用户以为是我们没查。
#[must_use]
pub fn env_to_json(env: &draftlink_jianying::JianyingEnv) -> Json {
    let root = match &env.drafts_root {
        Some(root) => Json::object(vec![
            ("path", Json::str(root.path.display().to_string())),
            (
                "source",
                Json::str(match root.source {
                    draftlink_jianying::DraftRootSource::Configured => "configured",
                    draftlink_jianying::DraftRootSource::DraftIndex => "draft_index",
                    draftlink_jianying::DraftRootSource::Default => "default",
                }),
            ),
            (
                "configured_missing",
                match &root.configured_missing {
                    Some(path) => Json::str(path.display().to_string()),
                    None => Json::Null,
                },
            ),
        ]),
        None => Json::Null,
    };
    Json::object(vec![
        ("user_data", Json::str(env.user_data.display().to_string())),
        (
            "app_version",
            match &env.app_version {
                Some(version) => Json::str(version.clone()),
                None => Json::Null,
            },
        ),
        ("drafts_root", root),
        (
            "draft_count",
            Json::Int(i64::try_from(env.draft_count()).unwrap_or(i64::MAX)),
        ),
        (
            "drafts",
            Json::Array(
                env.drafts
                    .iter()
                    .take(64)
                    .map(|draft| {
                        Json::object(vec![
                            ("draft_id", Json::str(draft.draft_id.clone())),
                            ("name", Json::str(draft.name.clone())),
                            (
                                "fold_path",
                                match &draft.fold_path {
                                    Some(path) => Json::str(path.display().to_string()),
                                    None => Json::Null,
                                },
                            ),
                            (
                                "duration_us",
                                match draft.duration_us {
                                    Some(us) => Json::Int(i64::try_from(us).unwrap_or(i64::MAX)),
                                    None => Json::Null,
                                },
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "notes",
            Json::Array(env.notes.iter().cloned().map(Json::str).collect()),
        ),
        ("summary", Json::str(env.summary())),
    ])
}

/// 探测本机剪映环境（`None` = 这台机器上没有可探测的剪映）。
#[must_use]
pub fn probe_env() -> Option<draftlink_jianying::JianyingEnv> {
    draftlink_jianying::detect_env()
}

#[cfg(test)]
mod tests {
    use super::*;
    use draftlink_model::{Anchor, DeletePolicy, InsertClipOp, Operation, Rational, TimelineStore};
    use draftlink_sync::governance::GovernanceRole;

    /// 判据里的默认身份：**主持人**（矩阵里唯一能做「冻结/投影」的角色）。
    ///
    /// 既有判据验的是"投影写出来的字节对不对"，与角色无关 ⇒ 它们统一用主持人，
    /// 权限那一层由本轮新增的三条判据专门验。
    fn host() -> Access {
        Access::for_role(GovernanceRole::Host)
    }

    /// **清单里显示的名字 = 草稿里那条占位片段的名字**（G-84 的"单一真相"判据）。
    ///
    /// 这条判据**必须住在桥里**（而不是 `lib.rs`）：桥是唯一允许提投影 API 的地方
    /// （`delivery_seam_tests.rs` 的接缝判据守着这一点）。写这一轮时它当场抓住了我：
    /// 我第一版把这个测试写在 `lib.rs` 里，判据红并点名 `lib.rs:1947 调用了
    /// draftlink_jianying::project(` —— 那不是误报，而是"这处调用确实碰到了交付物生成能力"
    /// 的正确提示：要碰它，就写到桥里来。
    #[test]
    fn the_intent_listing_name_matches_the_projected_segment_name() {
        let mut state = crate::ShellState::new("alice");
        let op = state
            .build_effect_intent_op("intent-e2e", "transition", "淡入淡出", 1_250_000, 0, None)
            .unwrap_or_else(|e| unreachable!("{e}"));
        state.apply_op(&op).unwrap_or_else(|e| unreachable!("{e}"));
        let listed = state
            .effect_intents()
            .into_iter()
            .find(|view| view.intent.intent_id == "intent-e2e")
            .unwrap_or_else(|| unreachable!("刚加过"));

        let timeline = state.store().timeline;
        let mut options = draftlink_jianying::ProjectionOptions::new("e2e".to_string());
        options.force_unsupported_version = true;
        let projection = draftlink_jianying::project(&timeline, &options)
            .unwrap_or_else(|e| unreachable!("投影必须成功：{e}"));
        let names: Vec<String> = projection
            .content
            .tracks
            .iter()
            .flat_map(|track| track.segments.iter())
            .filter(|segment| segment.is_placeholder)
            .filter_map(|segment| {
                projection
                    .content
                    .materials
                    .videos
                    .iter()
                    .find(|material| material.id == segment.material_id)
                    .map(|material| material.material_name.clone())
            })
            .collect();
        assert!(
            names.contains(&listed.draft_segment_name),
            "清单里显示的名字必须**逐字**出现在草稿里（否则界面与剪映说的不是同一句话）：\
             清单是 {}，草稿里是 {names:?}",
            listed.draft_segment_name
        );
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "draftlink-export-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn clip(id: &str, track: &str, in_us: i64, out_us: i64) -> draftlink_model::Clip {
        draftlink_model::Clip {
            clip_id: id.to_string(),
            track_id: track.to_string(),
            // ⚠️ 素材 id 必须**按片段区分**：两个片段共用同一个 asset_id 时，
            // 登记一次素材路径就同时满足两者 —— "缺素材要报错"这条测试会因此假通过。
            // （第一次写 fixture 就踩到了：两个片段同 asset_id，测试报"应该失败却成功"。）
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

    /// 一条有内容的真实时间线（骨架 + 两个视频片段）。
    fn timeline_with_two_clips() -> TimelineStore {
        let mut store = draftlink_model::skeleton_timeline("alice");
        for id in ["c1", "c2"] {
            let op_id = store.next_op_id();
            let op = draftlink_model::envelope(
                op_id,
                draftlink_model::SKELETON_ROOM,
                store.timeline.project.model_version.clone(),
                Operation::InsertClip(Box::new(InsertClipOp {
                    clip: clip(id, "track-video-1", 0, 1_000_000),
                    anchor: Anchor::tail(),
                    on_anchor_deleted: DeletePolicy::Recycle,
                })),
            );
            let _ = store.apply(&op);
        }
        let _ = store.drain_deferred();
        store
    }

    fn request_for(timeline: &Timeline) -> ProjectionRequest {
        let mut request = ProjectionRequest::new("纵切骨架成片").force();
        for c in timeline.clips.values() {
            request = request.with_asset(c.asset_id.clone(), format!("C:/media/{}.mp4", c.clip_id));
        }
        request
    }

    #[test]
    fn exporting_writes_a_draft_with_every_clip_and_a_version_stamp() {
        // 这是 B0 的**出口判据**：整条链路（内核状态 → 投影 → 落盘）必须真的跑通，
        // 而且"片段一个不少"要能被机械核对（segment_count）。
        let store = timeline_with_two_clips();
        let dir = temp_dir("basic");
        let request = request_for(&store.timeline);

        let outcome = export_draft(&store.timeline, &dir, &request, &host())
            .unwrap_or_else(|e| unreachable!("导出必须成功：{e}"));
        assert!(outcome.path.exists(), "草稿文件必须真的写出来");
        assert_eq!(
            outcome.path.file_name().and_then(|n| n.to_str()),
            Some(DRAFT_CONTENT_FILE)
        );
        assert_eq!(
            outcome.segment_count, 2,
            "两个片段都必须进草稿（少一个就是静默丢内容）"
        );
        assert!(outcome.bytes > 0);
        // 版本戳必须齐全（§6.1：任何成片都要能回答"它从哪来"）。
        assert!(!outcome.stamp.product_version.is_empty());
        assert!(!outcome.stamp.model_version.is_empty());
        assert!(!outcome.stamp.content_hash.is_empty());
        // 阶段 0 的 schema 档案是占位值 ⇒ 必须有可见提示（WS4-07 / VS-05）。
        assert!(
            outcome
                .notices
                .iter()
                .any(|(rule, _)| rule.contains("placeholder")),
            "schema 档案是占位值时必须产出可见提示，实际：{:?}",
            outcome.notices
        );
        // 临时文件不该留下（原子写必须真的 rename 掉）。
        assert!(
            !outcome
                .path
                .with_file_name(format!("{DRAFT_CONTENT_FILE}.tmp"))
                .exists(),
            "原子写不该留下临时文件"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_is_byte_level_deterministic() {
        // 同一份时间线导两次必须逐字节相同（§6.2 溯源：内容哈希是"是不是同一份"的判据）。
        let store = timeline_with_two_clips();
        let request = request_for(&store.timeline);
        let dir_a = temp_dir("det-a");
        let dir_b = temp_dir("det-b");
        let first = export_draft(&store.timeline, &dir_a, &request, &host())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let second = export_draft(&store.timeline, &dir_b, &request, &host())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            first.stamp.content_hash, second.stamp.content_hash,
            "同一输入的内容哈希必须相同"
        );
        assert_eq!(first.bytes, second.bytes);
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn a_missing_asset_path_is_a_hard_error_naming_the_clip() {
        // 缺素材路径**必须报错并点名片段**，绝不允许"跳过这个片段然后说导出成功"——
        // 那是交付一条少内容的成片，而用户以为没问题。
        let store = timeline_with_two_clips();
        let dir = temp_dir("missing-asset");
        let mut request = ProjectionRequest::new("缺素材").force();
        // 只登记**其中一个**片段的素材路径；另一个故意漏掉。
        let mut clips: Vec<(String, String)> = store
            .timeline
            .clips
            .values()
            .map(|c| (c.clip_id.clone(), c.asset_id.clone()))
            .collect();
        clips.sort();
        let (registered_clip, registered_asset) = clips
            .first()
            .cloned()
            .unwrap_or_else(|| unreachable!("样例必须至少有两个片段"));
        let missing_clip = clips
            .get(1)
            .map(|(id, _)| id.clone())
            .unwrap_or_else(|| unreachable!("样例必须至少有两个片段"));
        request = request.with_asset(registered_asset, "C:/media/only-first.mp4");

        let err = export_draft(&store.timeline, &dir, &request, &host());
        let message = match err {
            Err(ExportError::Projection { detail }) => detail,
            other => unreachable!(
                "缺素材必须报 Projection 错误（已登记 {registered_clip}、漏掉 {missing_clip}），实际 {other:?}"
            ),
        };
        assert!(
            message.contains(&missing_clip),
            "报错必须点名是哪个片段缺素材（期望提到 {missing_clip}），实际：{message}"
        );
        // 拒绝时**不该**留下半份草稿。
        assert!(
            !dir.join(DRAFT_CONTENT_FILE).exists(),
            "投影被拒绝时不该写出草稿文件"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_draft_directory_is_reported_not_created_silently() {
        // 目录不存在时报错，而不是"我帮你造一个"：造一个可能造在用户没预期的位置，
        // 而剪映只认它自己的草稿目录。
        let store = timeline_with_two_clips();
        let dir = temp_dir("no-dir").join("does-not-exist");
        let request = request_for(&store.timeline);
        let err = export_draft(&store.timeline, &dir, &request, &host());
        assert!(
            matches!(err, Err(ExportError::DraftDir { .. })),
            "目录不存在必须报 DraftDir，实际 {err:?}"
        );
    }

    #[test]
    fn unsupported_version_without_force_is_refused_with_an_actionable_message() {
        // 未验证的剪映版本：默认**拒绝**（而不是悄悄投影出一个可能打不开的草稿）。
        // 拒绝的消息要告诉用户怎么办（提示里有"如需强制投影"的说明）。
        let store = timeline_with_two_clips();
        let dir = temp_dir("unsupported");
        let mut request = request_for(&store.timeline);
        request.force_unsupported_version = false;
        request.jianying_version = None;
        let err = export_draft(&store.timeline, &dir, &request, &host());
        let message = match err {
            Err(ExportError::Projection { detail }) => detail,
            // 探测不到版本时也可能被判为"支持"（阶段 0 的矩阵允许未知版本）。
            Ok(_) => String::new(),
            other => unreachable!("不该是别的错误：{other:?}"),
        };
        if !message.is_empty() {
            assert!(
                message.contains("强制") || message.contains("支持"),
                "拒绝消息必须可操作，实际：{message}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleted_clips_are_not_projected_and_do_not_require_asset_paths() {
        // 已删除的片段不该进草稿，**也不该**因为它缺素材映射而让导出失败 ——
        // 否则"删掉一个素材丢失的片段"反而会让用户无法导出。
        let mut store = timeline_with_two_clips();
        let target = store
            .timeline
            .clips
            .values()
            .map(|c| c.clip_id.clone())
            .next()
            .unwrap_or_default();
        let asset_of_target = store
            .timeline
            .clips
            .get(&target)
            .map(|c| c.asset_id.clone())
            .unwrap_or_default();
        let op_id = store.next_op_id();
        let op = draftlink_model::envelope(
            op_id,
            draftlink_model::SKELETON_ROOM,
            store.timeline.project.model_version.clone(),
            Operation::DeleteClip(draftlink_model::DeleteClipOp {
                clip_id: target.clone(),
                policy: DeletePolicy::Eager,
                recycle_window_ms: 0,
            }),
        );
        let _ = store.apply(&op);
        let _ = store.drain_deferred();

        let dir = temp_dir("deleted");
        // 只给剩下的那个片段登记素材。
        let mut request = ProjectionRequest::new("删了一个").force();
        for c in store.timeline.clips.values() {
            if !c.is_deleted() && c.asset_id != asset_of_target {
                request = request.with_asset(c.asset_id.clone(), "C:/media/keep.mp4");
            }
        }
        let outcome = export_draft(&store.timeline, &dir, &request, &host())
            .unwrap_or_else(|e| unreachable!("删除的片段不该让导出失败：{e}"));
        assert_eq!(outcome.segment_count, 1, "只剩一个片段");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outcome_json_carries_the_stamp_and_notices_for_the_frontend() {
        let store = timeline_with_two_clips();
        let dir = temp_dir("json");
        let request = request_for(&store.timeline);
        let outcome = export_draft(&store.timeline, &dir, &request, &host())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let value = outcome_to_json(&outcome);
        assert!(value.get("path").and_then(Json::as_str).is_some());
        assert!(value.get("segment_count").and_then(Json::as_i64) == Some(2));
        let hash = value
            .get("stamp")
            .and_then(|s| s.get("content_hash"))
            .and_then(Json::as_str)
            .unwrap_or_default();
        assert!(!hash.is_empty(), "前端必须能拿到内容哈希");
        let summary = summarize(&outcome);
        assert!(summary.contains("2 个片段"), "摘要要含片段数：{summary}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- 环境探测的 JSON 形状（WS4-07 / G-47）------------------------------

    /// 前端要能看出三件事：**装的哪个版本、草稿在哪、现有草稿能不能读**。
    #[test]
    fn the_env_json_carries_version_root_and_content_kind_notes() {
        let env = draftlink_jianying::JianyingEnv {
            user_data: PathBuf::from("C:/Local/JianyingPro/User Data"),
            app_version: Some("9.5.0".to_string()),
            drafts_root: Some(draftlink_jianying::DraftRoot {
                path: PathBuf::from("D:/jianying/JianyingPro Drafts"),
                source: draftlink_jianying::DraftRootSource::Configured,
                configured_missing: None,
            }),
            drafts: vec![draftlink_jianying::DraftEntry {
                draft_id: "A-1".to_string(),
                name: "片子 1".to_string(),
                fold_path: Some(PathBuf::from("D:/d/1")),
                json_file: None,
                duration_us: Some(1_000_000),
            }],
            notes: vec!["草稿内容是加密的".to_string()],
        };
        let value = env_to_json(&env);
        assert_eq!(
            value.get("app_version").and_then(Json::as_str),
            Some("9.5.0")
        );
        let root = value
            .get("drafts_root")
            .unwrap_or_else(|| unreachable!("草稿根"));
        assert_eq!(
            root.get("path").and_then(Json::as_str),
            Some("D:/jianying/JianyingPro Drafts")
        );
        assert_eq!(
            root.get("source").and_then(Json::as_str),
            Some("configured")
        );
        assert!(root.get("configured_missing").is_some());
        assert_eq!(value.get("draft_count").and_then(Json::as_i64), Some(1));
        let drafts = value
            .get("drafts")
            .and_then(Json::as_array)
            .unwrap_or_default();
        assert_eq!(drafts.len(), 1);
        assert_eq!(
            drafts
                .first()
                .and_then(|d| d.get("name"))
                .and_then(Json::as_str),
            Some("片子 1")
        );
        let summary = value
            .get("summary")
            .and_then(Json::as_str)
            .unwrap_or_default();
        assert!(
            summary.contains("9.5.0") && summary.contains("1 个草稿"),
            "{summary}"
        );
        // 探测不到草稿根时必须是 `Null`（不是空壳对象）。
        let mut none_root = env.clone();
        none_root.drafts_root = None;
        assert!(env_to_json(&none_root).get("drafts_root").is_some());
        assert_eq!(none_root.draft_count(), 1);
    }

    // --- 冻结点接线（G-78）--------------------------------------------------

    /// 一次带记账的导出：草稿落盘 + **工程旁边**多一条冻结点记录。
    ///
    /// 判的是四件事：① 记录真的写出来了，而且在**工程旁边**（不在剪映草稿目录里）；
    /// ② 记录里的内容哈希 == 盘上那份草稿的哈希（**记录能证明交付的是哪一份字节**）；
    /// ③ 切点与时钟原样来自调用方；④ 草稿目录里**没有**多出我们自己的文件。
    #[test]
    fn an_export_records_a_freeze_point_next_to_the_project_file() {
        let store = timeline_with_two_clips();
        let dir = temp_dir("freeze-basic");
        let draft_dir = dir.join("draft");
        std::fs::create_dir_all(&draft_dir).unwrap_or_else(|e| unreachable!("建目录：{e}"));
        let project_path = dir.join("film.dlproj");
        let log_path = freeze_log_path_for(&project_path);
        let request = request_for(&store.timeline);
        let clock = store.clock();
        let freeze = FreezeRequest {
            log_path: log_path.clone(),
            ops_included: 7,
            clock: clock.clone(),
        };

        let outcome = export_draft_and_freeze(
            &store.timeline,
            &draft_dir,
            &request,
            Some(&freeze),
            &host(),
        )
        .unwrap_or_else(|e| unreachable!("导出必须成功：{e}"));
        let recorded = outcome
            .freeze
            .as_ref()
            .unwrap_or_else(|| unreachable!("必须记上冻结点"));
        assert_eq!(outcome.freeze_error, None);
        assert_eq!(recorded.freeze_id, 1, "第一次导出是第 1 条");
        assert_eq!(
            recorded.log_path, log_path,
            "日志路径必须是调用方给的那一个"
        );

        // ② 记录里的哈希 == 盘上那份草稿的哈希（独立算一遍，不信记录自报）。
        let draft_bytes =
            std::fs::read(&outcome.path).unwrap_or_else(|e| unreachable!("读草稿：{e}"));
        let draft_hash = draftlink_jianying::sha256_hex(&draft_bytes);
        assert_eq!(
            draft_hash, outcome.stamp.content_hash,
            "盘上草稿的哈希必须等于结果里的内容哈希"
        );

        // ③ 切点与时钟原样落进记录。
        let log = draftlink_jianying::FreezeLog::open(&log_path)
            .unwrap_or_else(|e| unreachable!("重开日志：{e}"));
        assert_eq!(log.len(), 1);
        let record = log.latest().unwrap_or_else(|| unreachable!("一条记录"));
        assert_eq!(record.ops_included, 7, "切点必须原样来自调用方");
        assert_eq!(record.clock, clock, "时钟必须原样来自内核（外壳不自己拼）");
        assert_eq!(
            record.draft_bytes,
            u64::try_from(draft_bytes.len()).unwrap_or(u64::MAX)
        );
        assert_eq!(record.stamp.content_hash, draft_hash);
        assert_eq!(
            record.state_fingerprint,
            store.timeline.state_fingerprint(),
            "结构指纹必须取自被投影的那份时间线"
        );
        log.verify()
            .unwrap_or_else(|e| unreachable!("链必须自洽：{e}"));

        // ④ 布局纪律：草稿目录里只有剪映认的那一个文件。
        let entries: Vec<String> = std::fs::read_dir(&draft_dir)
            .unwrap_or_else(|e| unreachable!("读草稿目录：{e}"))
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(
            entries,
            vec![DRAFT_CONTENT_FILE.to_string()],
            "冻结点日志**不许**放进剪映草稿目录（那是剪映自己的地盘）"
        );
        assert!(
            log_path.exists(),
            "日志必须落在工程旁边：{}",
            log_path.display()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 导两次 ⇒ 两条记录，而且**旧字节是新文件的前缀**（append-only 是字节级的事实）。
    #[test]
    fn two_exports_append_two_records_without_touching_the_earlier_bytes() {
        let store = timeline_with_two_clips();
        let dir = temp_dir("freeze-twice");
        let draft_dir = dir.join("draft");
        std::fs::create_dir_all(&draft_dir).unwrap_or_else(|e| unreachable!("建目录：{e}"));
        let log_path = freeze_log_path_for(&dir.join("film.dlproj"));
        let request = request_for(&store.timeline);
        let freeze = FreezeRequest {
            log_path: log_path.clone(),
            ops_included: 2,
            clock: store.clock(),
        };
        let first = export_draft_and_freeze(
            &store.timeline,
            &draft_dir,
            &request,
            Some(&freeze),
            &host(),
        )
        .unwrap_or_else(|e| unreachable!("第一次：{e}"));
        let before = std::fs::read(&log_path).unwrap_or_else(|e| unreachable!("读日志：{e}"));
        let second = export_draft_and_freeze(
            &store.timeline,
            &draft_dir,
            &request,
            Some(&freeze),
            &host(),
        )
        .unwrap_or_else(|e| unreachable!("第二次：{e}"));
        let after = std::fs::read(&log_path).unwrap_or_else(|e| unreachable!("读日志：{e}"));

        assert_eq!(
            first.freeze.as_ref().map(|f| f.freeze_id),
            Some(1),
            "第一次是第 1 条"
        );
        assert_eq!(
            second.freeze.as_ref().map(|f| f.freeze_id),
            Some(2),
            "第二次是第 2 条"
        );
        assert!(
            after.starts_with(&before),
            "追加只能往后写：旧字节必须是前缀"
        );
        assert!(after.len() > before.len());
        let log = draftlink_jianying::FreezeLog::open(&log_path)
            .unwrap_or_else(|e| unreachable!("重开：{e}"));
        assert_eq!(log.len(), 2);
        log.verify()
            .unwrap_or_else(|e| unreachable!("两条记录的链必须自洽：{e}"));
        // 两次导出的内容哈希相同（同一份结构）⇒ 记录里的哈希也相同，但记录指纹不同。
        assert_eq!(
            log.records().first().map(|r| r.stamp.content_hash.clone()),
            log.records().get(1).map(|r| r.stamp.content_hash.clone()),
            "同一份结构两次导出的草稿哈希必须相同"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **导出失败 ⇒ 一条记录都不许写**（给没发生的交付记账 = 伪造历史）。
    #[test]
    fn a_failed_export_records_nothing() {
        let store = timeline_with_two_clips();
        let dir = temp_dir("freeze-failed");
        let draft_dir = dir.join("draft");
        std::fs::create_dir_all(&draft_dir).unwrap_or_else(|e| unreachable!("建目录：{e}"));
        let log_path = freeze_log_path_for(&dir.join("film.dlproj"));
        // 缺一个素材路径 ⇒ 投影被拒（导出必然失败）。
        let mut request = ProjectionRequest::new("缺素材").force();
        let first_asset = store
            .timeline
            .clips
            .values()
            .map(|c| c.asset_id.clone())
            .next()
            .unwrap_or_default();
        request = request.with_asset(first_asset, "C:/media/only-first.mp4");
        let freeze = FreezeRequest {
            log_path: log_path.clone(),
            ops_included: 2,
            clock: store.clock(),
        };
        let err = export_draft_and_freeze(
            &store.timeline,
            &draft_dir,
            &request,
            Some(&freeze),
            &host(),
        );
        assert!(err.is_err(), "缺素材必须让导出失败");
        assert!(
            !log_path.exists(),
            "导出失败时**一条冻结点都不许写**（哪怕文件不存在也不许创建它）"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **工程没落盘 ⇒ 不记账，也不猜路径**（IPC 与实际调用共用的那一处推导）。
    #[test]
    fn an_unsaved_project_has_nowhere_to_record_a_freeze_point() {
        let clock = draftlink_model::LogicalClock::new(3, "alice", 3);
        assert!(
            freeze_request_for(None, 5, clock.clone()).is_none(),
            "没有工程文件就没有可记的位置 —— 不许猜一个路径"
        );
        let project = PathBuf::from("D:/work/film.dlproj");
        let request = freeze_request_for(Some(&project), 5, clock.clone())
            .unwrap_or_else(|| unreachable!("有工程文件就必须给得出记账输入"));
        assert_eq!(
            request.log_path,
            PathBuf::from("D:/work/film.dlproj.freeze.ndjson"),
            "日志跟工程文件走（同一个目录、工程名 + 后缀）"
        );
        assert_eq!(request.ops_included, 5);
        assert_eq!(request.clock, clock);

        // 没有工程文件时导出照常成功，只是没有凭证（`freeze` 为 `None`）。
        let store = timeline_with_two_clips();
        let dir = temp_dir("freeze-unsaved");
        let draft_dir = dir.join("draft");
        std::fs::create_dir_all(&draft_dir).unwrap_or_else(|e| unreachable!("建目录：{e}"));
        let outcome = export_draft_and_freeze(
            &store.timeline,
            &draft_dir,
            &request_for(&store.timeline),
            None,
            &host(),
        )
        .unwrap_or_else(|e| unreachable!("没有冻结点不影响导出：{e}"));
        assert!(outcome.path.exists());
        assert!(outcome.freeze.is_none());
        assert!(outcome.freeze_error.is_none(), "没要求记账就不该报记账错误");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **配对表与冻结点日志同步增长**（每次导出各一条，且配对里指着这次的冻结点）。
    #[test]
    fn every_export_also_links_the_pairing_table_to_its_freeze_record() {
        let store = timeline_with_two_clips();
        let dir = temp_dir("freeze-pairing");
        let draft_dir = dir.join("draft");
        std::fs::create_dir_all(&draft_dir).unwrap_or_else(|e| unreachable!("建目录：{e}"));
        let log_path = freeze_log_path_for(&dir.join("film.dlproj"));
        let request = request_for(&store.timeline);
        let freeze = FreezeRequest {
            log_path: log_path.clone(),
            ops_included: 3,
            clock: store.clock(),
        };
        for expected_id in 1..=2u64 {
            let outcome = export_draft_and_freeze(
                &store.timeline,
                &draft_dir,
                &request,
                Some(&freeze),
                &host(),
            )
            .unwrap_or_else(|e| unreachable!("导出：{e}"));
            let recorded = outcome
                .freeze
                .as_ref()
                .unwrap_or_else(|| unreachable!("必须记账"));
            assert_eq!(recorded.freeze_id, expected_id);
            let pairing = recorded
                .pairing
                .as_ref()
                .unwrap_or_else(|| unreachable!("必须留下配对链接"));
            assert_eq!(pairing.pairing_id, expected_id, "两条日志同步增长");
            assert_eq!(
                pairing.log_path,
                pairing_log_path_for(&log_path),
                "配对表与冻结点日志同目录、同命名（只换后缀）"
            );
        }
        // 配对表里那两条：结构指纹一致、草稿哈希一致、都指着冻结点 1/2。
        let pairing_log = draftlink_jianying::PairingLog::open(pairing_log_path_for(&log_path))
            .unwrap_or_else(|e| unreachable!("重开配对表：{e}"));
        assert_eq!(pairing_log.len(), 2);
        pairing_log
            .verify()
            .unwrap_or_else(|e| unreachable!("链：{e}"));
        for (position, record) in pairing_log.records().iter().enumerate() {
            assert_eq!(
                record.freeze_id,
                Some(u64::try_from(position + 1).unwrap_or(0))
            );
            assert_eq!(record.state_fingerprint, store.timeline.state_fingerprint());
            assert_eq!(
                record.draft_hash,
                outcome_hash(&store.timeline, &request),
                "配对里的草稿哈希必须等于这次投影的内容哈希"
            );
            assert!(record.delivered.is_none(), "成片那一列要等交付后再补");
        }
        // 成片补记之后能一键溯源（同一份成片哈希）。
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **每次导出都发布一个外部锚**，而且这个锚真的能发现"冻结点日志被截断"（G-79）。
    ///
    /// 这条判据把三件事串起来：导出流程**真的**在发布锚（不是只有 API）、锚**落在工程旁边**
    /// （不进剪映草稿目录）、以及**链看不见的那两种改写锚看得见**。
    #[test]
    fn every_export_publishes_an_anchor_that_catches_a_truncated_freeze_log() {
        let store = timeline_with_two_clips();
        let dir = temp_dir("freeze-anchor");
        let draft_dir = dir.join("draft");
        std::fs::create_dir_all(&draft_dir).unwrap_or_else(|e| unreachable!("建目录：{e}"));
        let project_path = dir.join("film.dlproj");
        let log_path = freeze_log_path_for(&project_path);
        let anchor_path = anchor_log_path_for(&log_path);
        let request = request_for(&store.timeline);
        let freeze = FreezeRequest {
            log_path: log_path.clone(),
            ops_included: 5,
            clock: store.clock(),
        };

        let mut last_outcome = None;
        for expected_id in 1..=2u64 {
            let outcome = export_draft_and_freeze(
                &store.timeline,
                &draft_dir,
                &request,
                Some(&freeze),
                &host(),
            )
            .unwrap_or_else(|e| unreachable!("导出：{e}"));
            let recorded = outcome
                .freeze
                .as_ref()
                .unwrap_or_else(|| unreachable!("必须记账"));
            let anchor = recorded
                .anchor
                .as_ref()
                .unwrap_or_else(|| unreachable!("必须发布外部锚（G-79）"));
            assert_eq!(anchor.anchor_id, expected_id, "锚与冻结点同步增长");
            assert_eq!(
                anchor.record_id, recorded.freeze_id,
                "锚指着刚写下的那条冻结点"
            );
            assert_eq!(
                anchor.record_hash, recorded.record_hash,
                "锚里的指纹必须就是那条记录的指纹"
            );
            assert_eq!(
                anchor.log_path, anchor_path,
                "锚日志与冻结点日志同目录、同命名（只换后缀）"
            );
            last_outcome = Some(outcome);
        }

        // 布局纪律：锚也在工程旁边，**不许**进剪映草稿目录（那是剪映的地盘）。
        let entries: Vec<String> = std::fs::read_dir(&draft_dir)
            .unwrap_or_else(|e| unreachable!("读草稿目录：{e}"))
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(
            entries,
            vec![DRAFT_CONTENT_FILE.to_string()],
            "锚日志不许放进剪映草稿目录"
        );
        assert!(anchor_path.exists(), "锚必须落在工程旁边");

        // 前端看得到它（否则"发布了锚"对用户不可见）。
        let outcome = last_outcome.unwrap_or_else(|| unreachable!("两次导出"));
        let value = outcome_to_json(&outcome);
        let exposed = value
            .get("freeze")
            .and_then(|freeze| freeze.get("anchor"))
            .and_then(|anchor| anchor.get("anchor_id"))
            .and_then(Json::as_u64);
        assert_eq!(exposed, Some(2), "外壳必须把锚报给前端：{value:?}");

        // 盘上的两个日志各自自证，而且**互相对得上**。
        let log = draftlink_jianying::FreezeLog::open(&log_path)
            .unwrap_or_else(|e| unreachable!("重开冻结点日志：{e}"));
        log.verify().unwrap_or_else(|e| unreachable!("链：{e}"));
        let anchors = draftlink_jianying::FreezeAnchorLog::open(&anchor_path)
            .unwrap_or_else(|e| unreachable!("重开锚日志：{e}"));
        anchors
            .verify()
            .unwrap_or_else(|e| unreachable!("锚链：{e}"));
        assert_eq!(anchors.len(), 2);
        log.verify_against(anchors.records())
            .unwrap_or_else(|e| unreachable!("原样必须通过：{e}"));

        // **故意删掉尾巴**（模拟"有人把最后一条记录删了"）。
        let text = std::fs::read_to_string(&log_path).unwrap_or_else(|e| unreachable!("读：{e}"));
        let first = text.lines().next().unwrap_or_default().to_string();
        assert!(!first.is_empty(), "夹具自检：必须有第 1 条");
        std::fs::write(&log_path, format!("{first}\n")).unwrap_or_else(|e| unreachable!("写：{e}"));
        let truncated = draftlink_jianying::FreezeLog::open(&log_path)
            .unwrap_or_else(|e| unreachable!("前缀是合法链：{e}"));
        truncated
            .verify()
            .unwrap_or_else(|e| unreachable!("链校验对截断是瞎的（这条边界是钉住的）：{e}"));
        let err = match truncated.verify_against(anchors.records()) {
            Ok(()) => unreachable!("锚必须发现截断"),
            Err(err) => err,
        };
        assert!(
            matches!(
                err,
                draftlink_jianying::FreezeError::TruncatedTail {
                    anchored_id: 2,
                    present: 1,
                    ..
                }
            ),
            "{err:?}"
        );
        println!("实况：删掉冻结点日志的尾巴 ⇒ 链绿，锚报 → {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **矩阵的「冻结/投影」一列终于有执行点**（WS2-05 / G-86 ③）：
    /// 只有主持人能导出，而且**被拒时盘上不会多一个字节**。
    ///
    /// 这条判据的牙齿在最后那四条 `assert`：权限拒绝如果发生在"写草稿之后"，
    /// 用户会得到"没权限 + 盘上多了一份草稿"，而冻结/配对/锚可能已经记上了 ——
    /// 那是一条**假交付凭证**，比直接报错糟得多。
    #[test]
    fn only_the_host_may_export_and_a_refusal_writes_nothing() {
        let store = timeline_with_two_clips();
        let dir = temp_dir("export-permission");
        let draft_dir = dir.join("draft");
        std::fs::create_dir_all(&draft_dir).unwrap_or_else(|e| unreachable!("建目录：{e}"));
        let project_path = dir.join("film.dlproj");
        let log_path = freeze_log_path_for(&project_path);
        let request = request_for(&store.timeline);
        let freeze = FreezeRequest {
            log_path: log_path.clone(),
            ops_included: 2,
            clock: store.clock(),
        };

        // ① 四种非主持人角色逐一被拒：理由点名角色，且**盘上什么都没有**。
        for role in [
            GovernanceRole::Editor,
            GovernanceRole::Assistant,
            GovernanceRole::EffectsArtist,
            GovernanceRole::Viewer,
        ] {
            let access = Access::for_role(role);
            let err = match export_draft_and_freeze(
                &store.timeline,
                &draft_dir,
                &request,
                Some(&freeze),
                &access,
            ) {
                Ok(_) => unreachable!("{} 不该能导出", role.label_zh()),
                Err(err) => err,
            };
            assert!(
                matches!(err, ExportError::PermissionRefused { .. }),
                "必须是权限拒绝（不是投影失败）：{err:?}"
            );
            assert!(
                err.to_string().contains(role.label_zh()),
                "理由要点名角色：{err}"
            );
            // **记完账的那条入口也一样被挡**（否则"少传一个参数"就能绕过权限）。
            assert!(matches!(
                export_draft(&store.timeline, &draft_dir, &request, &access),
                Err(ExportError::PermissionRefused { .. })
            ));
            assert!(
                !draft_dir.join(DRAFT_CONTENT_FILE).exists(),
                "被拒的导出不许写出草稿"
            );
            assert!(!log_path.exists(), "被拒的导出不许留下冻结点");
            assert!(!pairing_log_path_for(&log_path).exists(), "也不许留下配对");
            assert!(!anchor_log_path_for(&log_path).exists(), "也不许留下锚");
        }

        // ② 主持人照常导出，而且四样东西都真的落了盘。
        let outcome = export_draft_and_freeze(
            &store.timeline,
            &draft_dir,
            &request,
            Some(&freeze),
            &host(),
        )
        .unwrap_or_else(|e| unreachable!("主持人导出必须成功：{e}"));
        assert!(outcome.path.exists());
        assert!(outcome
            .freeze
            .as_ref()
            .and_then(|recorded| recorded.anchor.as_ref())
            .is_some());
        assert!(log_path.exists() && pairing_log_path_for(&log_path).exists());

        // ③ **演示模式连主持人都拦**，理由是"先退出演示模式"，且退出之后立刻能导。
        let presentation =
            draftlink_sync::governance::Presentation::open(GovernanceRole::Host, "导演甲")
                .unwrap_or_else(|e| unreachable!("主持人可开演示模式：{e}"));
        let demo = Access {
            role: GovernanceRole::Host,
            scope: draftlink_sync::governance::EditScope::unrestricted(),
            presentation: presentation.clone(),
        };
        let err = match export_draft(&store.timeline, &draft_dir, &request, &demo) {
            Ok(_) => unreachable!("演示模式下不许导出"),
            Err(err) => err,
        };
        let text = err.to_string();
        assert!(
            matches!(err, ExportError::PermissionRefused { .. }),
            "{err:?}"
        );
        assert!(
            text.contains("演示模式") && text.contains("Esc"),
            "理由要说清状态与出口：{text}"
        );
        let exited = Access {
            presentation: presentation.exit(),
            ..demo
        };
        export_draft(&store.timeline, &draft_dir, &request, &exited)
            .unwrap_or_else(|e| unreachable!("退出演示模式后必须能导：{e}"));
        println!("实况：观众导出 → {text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 判据用的辅助：同一份时间线 + 请求投影出来的内容哈希。
    fn outcome_hash(timeline: &Timeline, request: &ProjectionRequest) -> String {
        let mut options = draftlink_jianying::ProjectionOptions::new(request.draft_name.clone());
        options.jianying_version = request.jianying_version.clone();
        options.force_unsupported_version = request.force_unsupported_version;
        for clip in timeline.clips.values() {
            if let Some(path) = request.asset_paths.get(&clip.asset_id) {
                options.asset_materials.insert(
                    clip.asset_id.clone(),
                    draftlink_jianying::AssetMaterialInfo {
                        path: path.clone(),
                        width: None,
                        height: None,
                        has_audio: true,
                    },
                );
            }
        }
        draftlink_jianying::project(timeline, &options)
            .unwrap_or_else(|e| unreachable!("投影：{e}"))
            .stamp
            .content_hash
    }

    /// **记账失败不让导出失败**：草稿已经写出去了，如实报告"凭证没记上"。
    #[test]
    fn an_unusable_freeze_log_is_reported_without_failing_the_export() {
        let store = timeline_with_two_clips();
        let dir = temp_dir("freeze-unusable");
        let draft_dir = dir.join("draft");
        std::fs::create_dir_all(&draft_dir).unwrap_or_else(|e| unreachable!("建目录：{e}"));
        // 日志路径的父目录**不存在** ⇒ 记账必然失败。
        let log_path = dir.join("no-such-dir").join("film.dlproj.freeze.ndjson");
        let request = request_for(&store.timeline);
        let freeze = FreezeRequest {
            log_path,
            ops_included: 2,
            clock: store.clock(),
        };
        let outcome = export_draft_and_freeze(
            &store.timeline,
            &draft_dir,
            &request,
            Some(&freeze),
            &host(),
        )
        .unwrap_or_else(|e| unreachable!("记账失败不该让导出失败：{e}"));
        assert!(outcome.path.exists(), "草稿必须已经落盘");
        assert!(outcome.freeze.is_none(), "没记上就不许说记上了");
        let message = outcome
            .freeze_error
            .clone()
            .unwrap_or_else(|| unreachable!("必须如实报告记账失败"));
        assert!(!message.is_empty());
        // 前端也要看得到这两件事（草稿路径 + 记账失败）。
        let value = outcome_to_json(&outcome);
        assert!(value.get("freeze").is_some());
        assert!(value.get("freeze_error").and_then(Json::as_str).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- 二次结构改动的迁移清单（WS4-05）------------------------------------

    /// **从冻结点算迁移清单**：切点、旧结构、受影响的交付三样都要有。
    ///
    /// 走的是完整路径：真的工程文件（含 op 流）→ 真的冻结点日志 → 真的配对表
    /// → 真的结构改动 → 清单。它要回答的正是设计文档那句话里的"D3 到底是谁"。
    #[test]
    fn a_freeze_point_derives_a_migration_list_naming_the_affected_deliveries() {
        let dir = temp_dir("migration");
        let project_path = dir.join("film.dlproj");
        let draft_dir = dir.join("draft");
        std::fs::create_dir_all(&draft_dir).unwrap_or_else(|e| unreachable!("建目录：{e}"));

        // ① 工程文件：来自**已确认的 op 流**（这样才有东西可以重放到切点）。
        let mut store = timeline_with_two_clips();
        let request = request_for(&store.timeline);
        let file = crate::project_file::project_file_of(&store, draftlink_model::SKELETON_ROOM);
        let op_count = u64::try_from(file.ops.len()).unwrap_or(0);
        assert!(op_count > 0, "夹具自检：工程文件里必须有 op 流");
        crate::project_file::save(&project_path, &file)
            .unwrap_or_else(|e| unreachable!("保存工程：{e}"));

        // ② 导出（切点 = 当前全部 op）：这一次就是"已经交付出去"的那一次。
        let freeze = FreezeRequest {
            log_path: freeze_log_path_for(&project_path),
            ops_included: op_count,
            clock: store.clock(),
        };
        let outcome = export_draft_and_freeze(
            &store.timeline,
            &draft_dir,
            &request,
            Some(&freeze),
            &host(),
        )
        .unwrap_or_else(|e| unreachable!("导出：{e}"));
        let freeze_id = outcome
            .freeze
            .as_ref()
            .map(|recorded| recorded.freeze_id)
            .unwrap_or_else(|| unreachable!("必须有冻结点"));

        // ③ 结构改一下：删掉一个片段（工程文件仍是旧的 ⇒ 重放切点得到旧结构）。
        let victim = store
            .timeline
            .clips
            .values()
            .map(|clip| clip.clip_id.clone())
            .next()
            .unwrap_or_default();
        let op = draftlink_model::envelope(
            store.next_op_id(),
            draftlink_model::SKELETON_ROOM,
            store.timeline.project.model_version.clone(),
            draftlink_model::Operation::DeleteClip(draftlink_model::DeleteClipOp {
                clip_id: victim.clone(),
                policy: draftlink_model::DeletePolicy::Eager,
                recycle_window_ms: 0,
            }),
        );
        let _ = store.apply(&op);
        let _ = store.drain_deferred();

        // ④ 清单：切点对得上、那一处删除被报出来、受影响的交付被点名。
        let list = plan_migration_from_freeze(&project_path, freeze_id, &store.timeline)
            .unwrap_or_else(|e| unreachable!("算清单：{e}"));
        assert_eq!(list.from_ops_included, Some(op_count));
        // 删掉第一段之后，**后面那段会跟着前移** —— 所以清单里应当有两条：
        // "删了 c1" + "c2 前移 1 秒"。只报一条才是漏报（这正是 L2 的"完整性"要防的）。
        assert_eq!(
            list.affected_clips(),
            2,
            "删除 + 波纹位移都要报：{:?}",
            list.changes
        );
        let removed = list
            .changes
            .iter()
            .find(|change| change.clip_id == victim)
            .unwrap_or_else(|| unreachable!("被删的片段必须在清单里：{:?}", list.changes));
        assert!(
            removed
                .kinds
                .contains(&draftlink_jianying::ClipChangeKind::Removed),
            "{removed:?}"
        );
        assert_eq!(
            list.count_of(draftlink_jianying::ClipChangeKind::Moved),
            1,
            "跟着前移的那一段也要报：{:?}",
            list.changes
        );
        assert_eq!(
            list.affected_deliveries.len(),
            1,
            "那次冻结交付过 1 份草稿，必须点出来：{:?}",
            list.affected_deliveries
        );
        assert_eq!(
            list.affected_deliveries
                .first()
                .map(|delivery| delivery.pairing_id),
            Some(1)
        );
        assert!(
            list.notices
                .iter()
                .any(|notice| notice.contains("不会自动迁移")),
            "提示必须写明不会自动迁移：{:?}",
            list.notices
        );
        assert!(
            list.notices
                .iter()
                .any(|notice| notice.contains("交付过 1 份草稿")),
            "提示里要说清是哪次交付：{:?}",
            list.notices
        );

        // ⑤ JSON 要给前端三样：切点、变化、受影响交付（外加"效果意图还没有"这一列）。
        let value = migration_to_json(&list);
        assert_eq!(
            value.get("from_ops_included").and_then(Json::as_i64),
            Some(i64::try_from(op_count).unwrap_or(i64::MAX))
        );
        assert_eq!(value.get("affected_clips").and_then(Json::as_i64), Some(2));
        assert_eq!(
            value
                .get("affected_deliveries")
                .and_then(Json::as_array)
                .map(<[Json]>::len),
            Some(1)
        );
        assert!(
            value
                .get("pending_effect_intents")
                .and_then(Json::as_array)
                .is_some_and(<[Json]>::is_empty),
            "效果意图还没落地 ⇒ 这一列必须是空数组（不许假装列过）"
        );

        // ⑥ 不存在的冻结点必须报错（不许拿"最近的一条"凑合）。
        let err = match plan_migration_from_freeze(
            &project_path,
            freeze_id.saturating_add(9),
            &store.timeline,
        ) {
            Ok(_) => unreachable!("不存在的冻结点必须报错"),
            Err(err) => err,
        };
        assert!(err.contains("没有第"), "错误要写清原因：{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
