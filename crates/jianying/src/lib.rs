//! DraftLink 剪映适配层（手册 §1.1：`crates/jianying` = 草稿 Schema 适配层 + 投影器 + 版本探测）。
//!
//! # 阶段 0（B0）的实际范围
//!
//! | 能力 | 状态 | 设计条目 |
//! |---|---|---|
//! | 剪映版本 / 草稿 schema 探测 | **真实实现**（读真实文件、宽容解析；文件缺失 = 「未知版本」，不报错） | WS4-07 |
//! | 支持矩阵（白名单制 + 降级判定） | **真实实现**（矩阵本身是阶段 0 占位，须由 VS-05 校正） | WS4-07 / VS-05 |
//! | 草稿 Schema 类型（最小子集） | **真实定义**（只写我们确实会写的字段，不写假字段） | WS4-02 |
//! | 模型 → 明文草稿投影器 | **真实实现**（字节级确定性；未覆盖输入返回 `Unsupported`） | WS4-02 / WS4-01 |
//! | **冻结点与结构版本记录**（只追加 + 链校验 + 字节级复现核对，B3/IT11） | **真实实现**（改一个字段/删一条/换序/跳号/中间坏行都**必须失败**；末尾半截尾巴可见且会被下一次追加截掉） | WS4-01 |
//! | **冻结点的外部锚**（G-79：把"第 N 条的指纹"发布到日志之外，B4） | **真实实现**（`ExternalAnchor` + `AnchorLog`：锚自己也是只追加链式日志；`verify_against` 让**末尾截断**与**整链重写**变为可判定；⚠️ 锚必须真的离开本机才算数） | WS4-01 / G-79 |
//! | 冻结点的**消费者** | **已接进外壳的导出流程**（`apps/desktop` 的 `export_draft_and_freeze`：原子写成功之后追加一条记录 + 一条配对 + 一个锚，日志跟工程文件走） | WS4-01 / WS4-04 |
//! | **真实剪映环境探测**（草稿目录 / 本机版本 / 既有草稿内容可读性，B3/IT11） | **真实实现**（三处来源按序推导 + 只接受存在的目录 + 版本是配置推断且来源可见；本机实测 9.5.0 的草稿内容是**加密**的 ⇒ 见 G-80） | WS4-07 / G-47 |
//! | **配对表**（结构 ↔ 我们的草稿 ↔ 成片；成片由人登记，B3/IT12） | **真实实现**（只追加 + 链校验；三列各自可溯源；空身份拒绝、同一成片两份候选都返回） | WS4-04 |
//! | **只追加链式日志**（冻结点与配对表共用的那一份实现） | **真实实现**（记录指纹 / 链 / 编号三道关；末尾半截尾巴可见并会被截掉；**末尾截断与整链重写要靠外部锚**才查得出 —— 锚机制见下一行） | WS4-01 / WS4-04 |
//! | **效果意图（占位片段 + 片段名说明）** | **真实实现**（每条意图 → 追加轨「效果意图（占位）」上的 `is_placeholder` 片段，片段名含**种类 + 说明 + 时间点**；未知种类原样写；时刻型补 1 帧且**可见**；真实轨道的片段逐字节不变；`projection_version` 随之 0.0.0 → 0.1.0） | WS4-03 |
//!
//! # 三条纪律
//! 1. **不重写工程模型**：投影位置一律取自 `draftlink-model` 的派生引擎
//!    （`Timeline::derive_track`），投影器只做「有理数 → 整数微秒」的边界量化。
//! 2. **确定性**：同输入 → 字节相同。所有集合有序、id 由内容哈希派生、无时间戳/随机数。
//! 3. **不假装支持**：未覆盖的输入与未验证的剪映版本都返回显式错误/提示，绝不静默跳过片段。
//!
//! # 依赖纪律
//! 只依赖 `draftlink-model`（唯一一份工程模型），**不依赖** `draftlink-sync` / `draftlink-server`
//! —— 投影器不在同步栈里，也不该被网络类型污染。

// 测试代码允许 unwrap/expect/panic —— 生产代码路径由 workspace lint 禁止。
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing
    )
)]

pub mod chain;
pub mod delivery;
pub mod env;
pub mod freeze;
pub mod migration;
pub mod pairing;
pub mod projector;
pub mod schema;
pub mod version;
pub mod versions;

pub use chain::{
    sha256_hex, AnchorLog, ChainedLog, ChainedRecord, ExternalAnchor, LogError,
    ANCHOR_FORMAT_VERSION,
};
pub use delivery::{
    classify_placement, deliver_anchors, delivery_note, matches_expected, read_delivered_anchors,
    verify_delivered_anchors, DeliveredAnchors, DeliveredVerification, DeliveryError, Placement,
    DELIVERY_EXTENSION,
};
pub use env::{
    classify_draft_content, detect_env, detect_env_in, draft_dirs_in, looks_like_version,
    read_app_version, read_draft_index, read_draft_root, read_ini_value, unescape_ini_path,
    user_data_under, version_from_key_suffix, DraftContentKind, DraftEntry, DraftRoot,
    DraftRootSource, JianyingEnv, CONTENT_FILE, DEFAULT_DRAFT_ROOT, DRAFT_INDEX_FILE,
    GLOBAL_SETTING_FILE, JIANYING_LOCAL_DIR, UPDATE_INFO_FILE, USER_DATA_DIR,
};

pub use freeze::{
    freeze, freeze_inputs, verify_reproduction, FreezeAnchorLog, FreezeError, FreezeLog,
    FreezeMismatch, FreezeRecord, FREEZE_FORMAT_VERSION, FREEZE_LOG_SUFFIX,
};

pub use migration::{
    plan_migration, AffectedDelivery, ClipChange, ClipChangeKind, ClipSnapshot, MigrationList,
    TrackShift, NO_AUTOMATION_NOTICE,
};
pub use pairing::{
    DeliveredFile, PairingError, PairingInput, PairingLog, PairingRecord, PairingTrace,
    PAIRING_FORMAT_VERSION, PAIRING_LOG_SUFFIX,
};
pub use projector::{
    deterministic_uuid, placeholder_name, project, rational_decimal_string, rational_to_micros,
    AssetMaterialInfo, DraftSchemaProfile, MicrosConversion, Projection, ProjectionError,
    ProjectionNotice, ProjectionOptions, ProjectionStamp, PRODUCT_VERSION, PROTOCOL_VERSION,
};
pub use schema::{
    decimal_number, empty_materials, integer_number, AudioMaterial, AxisPair, CanvasConfig,
    DraftContent, DraftContentHeader, DraftMaterials, DraftMetaInfoHeader, DraftSegment,
    DraftTrack, FlipFlags, HdrSettings, MaterialTable, PlatformHeader, PlatformInfo,
    SegmentClipTransform, TimeRange, UniformScale, VideoMaterial,
};
pub use version::{
    classify_support, classify_support_with, detect_draft_version, read_content_header,
    read_meta_header, support_hint, DetectionQuality, DraftVersionInfo, SupportMatrix,
    VersionSupport, DRAFT_CONTENT_FILE, DRAFT_META_FILE,
};
pub use versions::{
    four_versions, model_version, product_version, projection_version, protocol_version,
    FourVersions, FourVersionsError,
};
