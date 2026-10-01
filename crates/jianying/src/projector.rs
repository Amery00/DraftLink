//! 投影器：模型 → 剪映明文草稿（设计条目 **WS4-02**；确定性依据 **WS4-01**）。
//!
//! # 三条不可妥协的规则
//! 1. **不自己算时间**。片段位置一律来自 `Timeline::derive_track`（内核派生引擎），
//!    投影器只做「有理数 → 整数微秒」的边界量化。理由：手册 §1.1「任何一端需要再写一遍
//!    工程模型的设计，一律否决」—— 投影器里再算一次位置，就一定会和内核算出不一样的位置，
//!    那正是"两端看起来不同"的经典成因。
//! 2. **字节级确定性**。同输入 → 字节相同：集合全部用 `BTreeMap`/`Vec`，字段顺序固定，
//!    所有 id 由内容哈希派生（见 [`deterministic_uuid`]），不用任何时间戳/随机数/
//!    机器信息（`DraftContent` 里刻意没有 create_time 之类的字段）。
//! 3. **不假装支持**。没覆盖的输入返回 [`ProjectionError::Unsupported`]，并且**必须**能提示到用户；
//!    绝不"跳过这个片段"了事（跳过 = 静默丢内容 = D0，§5.2）。
//!
//! # 时间量化边界
//! 剪映草稿的 `timerange` 是整数微秒，而契约里的时间量是有理数微秒（如 29.97fps 下一帧
//! = 1001000/30000 µs = 33.3667 µs）。这里的量化规则是**就近取整（half-up）**，
//! 误差 ≤ 0.5µs，相对一帧（33.37ms）是 1.5e-5 帧 —— 永不跨帧，所以时间码零漂移成立。
//! 只要发生了不精确量化，就会产出一条可见的 [`ProjectionNotice`]（规则名 `micros_rounded`）。

use std::collections::BTreeMap;

use draftlink_model::{Rational, Timeline, TrackKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::schema::{
    decimal_number, integer_number, AudioMaterial, AxisPair, CanvasConfig, DraftContent,
    DraftMaterials, DraftSegment, DraftTrack, FlipFlags, HdrSettings, PlatformInfo,
    SegmentClipTransform, TimeRange, UniformScale, VideoMaterial,
};
use crate::version::{SupportMatrix, VersionSupport};

/// 协议版本标识：来自 `proto/draftlink/op.proto` 的 `package draftlink.v1`。
///
/// 投影版本戳要记录它（§6.1：协议版本与模型版本必须分开管理）。
pub const PROTOCOL_VERSION: &str = "draftlink.v1";

/// 产品版本（本 crate 版本，随 workspace 走）。
pub const PRODUCT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 帧率写成十进制文本时保留的最大小数位（29.970029… → `29.970030`）。
const FPS_FRACTION_DIGITS: u32 = 6;

/// 投影错误。**每一个变体都代表"不能按原样投影"，且都必须能被提示给用户**。
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ProjectionError {
    /// 引擎已知但阶段 0 未覆盖的输入（属性覆盖、bt2020、零时长片段…）。
    #[error(
        "投影不支持：{detail}（设计条目 WS4-02：阶段 0 只覆盖最小子集。宁可报错提示，也不静默跳过片段 —— 跳过等于丢内容）"
    )]
    Unsupported {
        /// 中文可读说明（含具体片段/字段）。
        detail: String,
    },

    /// 剪映版本不在支持矩阵内（或探测不到）。
    #[error(
        "剪映版本「{version}」不在支持矩阵内：{hint}。不假装支持（WS4-07）：如需强制投影，请显式设置 force_unsupported_version 并接受只读预览提示。"
    )]
    UnsupportedVersion {
        /// 探测到的版本（未知时是 `"未知"`）。
        version: String,
        /// 处置建议。
        hint: String,
    },

    /// 素材缺少明文路径或路径信息不完整：写出去也是打不开的草稿。
    #[error(
        "素材 {asset_id} 没有可用的明文路径：投影会写出打不开的草稿。请先完成素材重链/落盘（WS3-06），或把该素材从时间线上移除。"
    )]
    MissingAssetPath {
        /// 内容寻址 id。
        asset_id: String,
    },

    /// 输入结构非法（片段时间为负、总时长溢出、轨道里出现未知片段…）。
    #[error("投影输入非法：{detail}")]
    Invalid {
        /// 中文可读说明。
        detail: String,
    },

    /// 序列化失败。
    #[error("投影序列化失败：{detail}")]
    Serialize {
        /// 细节。
        detail: String,
    },
}

/// 素材的明文信息（由桌面端/媒体层提供；`width`/`height` 未知时传 `None`）。
///
/// 阶段 0 说明：本结构刻意不依赖 `draftlink-media`，避免投影器被媒体管线的类型绑住；
/// 桌面端把 `media::probe` 的结果映射成它即可。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetMaterialInfo {
    /// 明文绝对路径（剪映需要能直接打开）。
    pub path: String,
    /// 素材宽（未知 = `None`）。
    pub width: Option<u32>,
    /// 素材高（未知 = `None`）。
    pub height: Option<u32>,
    /// 是否含音频。
    pub has_audio: bool,
}

/// 剪映 schema 版本档案。
///
/// **重要**：`content_version` 是剪映判断"能不能打开这份草稿"的依据，必须来自实测。
/// 阶段 0 用占位值（[`DraftSchemaProfile::stage0_placeholder`]），并会在投影结果里产出
/// `stage0_schema_profile_placeholder` 提示 —— 值未经验证这件事必须被看见（WS4-07 / VS-05）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftSchemaProfile {
    /// `draft_content.json` 的 `version`（十进制文本）。
    pub content_version: String,
    /// `new_version`。
    pub new_version: String,
    /// 平台信息里的应用版本。
    pub app_version: String,
    /// 应用 id。
    pub app_id: u64,
    /// 来源标记。
    pub app_source: String,
    /// 操作系统。
    pub os: String,
    /// 系统版本。
    pub os_version: String,
    /// `true` = 该档案是阶段 0 占位值（投影会提示）。
    pub placeholder: bool,
}

impl DraftSchemaProfile {
    /// 阶段 0 占位档案。
    ///
    /// 这些值**不是**从剪映安装里读出来的，而是为了让纵切骨架能产出结构完整的草稿；
    /// 真正的值必须由 VS-05 版本回归矩阵用真草稿读出来（WS4-07）。
    #[must_use]
    pub fn stage0_placeholder() -> Self {
        Self {
            content_version: "360000".to_string(),
            new_version: "11.0.0".to_string(),
            app_version: "5.9.0".to_string(),
            app_id: 3704,
            app_source: "lv".to_string(),
            os: "windows".to_string(),
            os_version: "10.0".to_string(),
            placeholder: true,
        }
    }

    /// 由探测结果构造（能拿到多少用多少，拿不到的沿用占位值并保持 `placeholder = true`）。
    #[must_use]
    pub fn from_detected(info: &crate::version::DraftVersionInfo) -> Self {
        let mut profile = Self::stage0_placeholder();
        if let Some(version) = info.content_schema_version.clone() {
            profile.content_version = version;
        }
        if let Some(new_version) = info.new_version.clone() {
            profile.new_version = new_version;
        }
        if let Some(app_version) = info.app_version.clone() {
            profile.app_version = app_version;
        }
        profile.placeholder = info.quality != crate::version::DetectionQuality::Complete;
        profile
    }
}

impl Default for DraftSchemaProfile {
    fn default() -> Self {
        Self::stage0_placeholder()
    }
}

/// 投影选项。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionOptions {
    /// 草稿名。
    pub draft_name: String,
    /// 剪映版本（来自 [`crate::version::detect_draft_version`]；`None` = 未知）。
    pub jianying_version: Option<String>,
    /// 剪映 schema 档案。
    pub schema: DraftSchemaProfile,
    /// `asset_id` → 素材明文信息。缺一个就报 [`ProjectionError::MissingAssetPath`]。
    pub asset_materials: BTreeMap<String, AssetMaterialInfo>,
    /// 是否允许在未验证/未知版本上强制投影（默认 `false`）。
    ///
    /// `true` 时投影继续，但会产出一条"降级投影"提示 —— 未支持版本是**提示**而不是崩溃，
    /// 但也绝不能是静默（WS4-07）。
    pub force_unsupported_version: bool,
}

impl ProjectionOptions {
    /// 构造最小选项。
    #[must_use]
    pub fn new(draft_name: impl Into<String>) -> Self {
        Self {
            draft_name: draft_name.into(),
            jianying_version: None,
            schema: DraftSchemaProfile::stage0_placeholder(),
            asset_materials: BTreeMap::new(),
            force_unsupported_version: false,
        }
    }
}

/// 投影过程中产生的可见化提示（对齐内核的 `RepairNotice` 精神：任何降级都要看得见）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionNotice {
    /// 规则名（机器可读）。
    pub rule: String,
    /// 面向用户的中文说明。
    pub message_zh: String,
}

/// 投影版本戳（§6.1：`产品版本 + 协议版本 + 模型版本 + 剪映版本 + 哈希`）。
///
/// 有了它，任何一份草稿都能回答"它是由哪个结构版本、哪个剪映版本产生的"（§6.2 溯源）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionStamp {
    /// 产品版本（本 crate）。
    pub product_version: String,
    /// 协议版本（op.proto 的 package）。
    pub protocol_version: String,
    /// 模型版本（来自 `Project.model_version`）。
    pub model_version: String,
    /// 剪映版本（探测到的应用版本）。
    pub jianying_version: Option<String>,
    /// 写进草稿的 schema 版本。
    pub schema_version: String,
    /// 投影产物内容哈希（同输入必然同哈希）。
    pub content_hash: String,
}

/// 投影结果。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Projection {
    /// 草稿内容（可直接写成 `draft_content.json`）。
    pub content: DraftContent,
    /// 可见化提示。
    pub notices: Vec<ProjectionNotice>,
    /// 版本戳。
    pub stamp: ProjectionStamp,
}

impl Projection {
    /// 紧凑 JSON 字节（**字节级确定性**，用于写盘与回归比对）。
    ///
    /// # Errors
    /// 序列化失败时返回 [`ProjectionError::Serialize`]。
    pub fn to_bytes(&self) -> Result<Vec<u8>, ProjectionError> {
        self.content
            .to_bytes()
            .map_err(|detail| ProjectionError::Serialize { detail })
    }

    /// 缩进 JSON 文本（人工排查用）。
    ///
    /// # Errors
    /// 序列化失败时返回 [`ProjectionError::Serialize`]。
    pub fn to_pretty_string(&self) -> Result<String, ProjectionError> {
        self.content
            .to_pretty_string()
            .map_err(|detail| ProjectionError::Serialize { detail })
    }

    /// 投影产物哈希。
    #[must_use]
    pub fn content_hash(&self) -> &str {
        &self.stamp.content_hash
    }
}

/// 取整结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicrosConversion {
    /// 量化后的整数微秒。
    pub micros: u64,
    /// 是否**精确**（`den` 整除 `num * 1e6`）。
    pub exact: bool,
}

/// 有理数 → 整数微秒（就近取整，half-up，**全程整数运算**）。
///
/// 设计条目：WS4-02（投影时间码零漂移）。
///
/// # ⚠️ 单位：模型的 `Rational` 已经是**微秒**，这里只做"取整"
///
/// 先前实现把分子乘了 `1e6`（把"秒"换成微秒）—— 那是**多乘了一次**：
/// 模型的时间量本来就以微秒为基（见 `adr/0006`），`micros(1_000_000)` 就是 1 秒。
/// 多乘 1e6 的结果是投影时间码偏 100 万倍（1 秒变成 11.5 天），
/// 而且会把合法的 `source_in = 0` 判成非法。这类错误不会崩，只会写出完全错的草稿。
///
/// # Errors
/// - **负**时间量 → [`ProjectionError::Invalid`]（负时长属于非法输入，必须由修复器处理，
///   投影器不替它做决定）。
/// - 超出 `u64` 微秒范围 → [`ProjectionError::Invalid`]。
pub fn rational_to_micros(value: Rational) -> Result<MicrosConversion, ProjectionError> {
    // 注意：零是合法的（`source_in = 0` 表示从素材开头开始，`start = 0` 表示轨道起点）。
    // 只有**负**值才需要报错交给修复器。
    if value.num() < 0 {
        return Err(ProjectionError::Invalid {
            detail: format!(
                "出现负的时间量 {}/{}：请先让约束修复器处理（零/负时长 → 1 帧），投影器不替它决定",
                value.num(),
                value.den()
            ),
        });
    }
    let num = i128::from(value.num());
    let den = i128::from(value.den());
    let exact = num % den == 0;
    // half-up：den 恒正，加半个分母再整除即就近取整。
    let rounded = (num + den / 2) / den;
    let micros = u64::try_from(rounded).map_err(|_| ProjectionError::Invalid {
        detail: format!(
            "时间量 {}/{} 换算成微秒后超出 u64 范围",
            value.num(),
            value.den()
        ),
    })?;
    Ok(MicrosConversion { micros, exact })
}

/// 有理数 → **精确十进制文本**（整数运算，禁止浮点）。
///
/// 用途：剪映的 `fps` 是 JSON 数字，而契约不允许我们用 f64 去算它。
/// 这里用整数缩放 + half-up 取整生成文本，再由 [`crate::schema::decimal_number`] 变成 JSON 数字。
#[must_use]
pub fn rational_decimal_string(value: Rational, max_frac_digits: u32) -> String {
    let num = i128::from(value.num());
    // `den` 恒正（Rational 的不变量），但类型是 i128；统一取成 u128 再参与整数运算，
    // 避免 "cannot add i128 to u128" 这类类型不匹配。
    let den = i128::from(value.den()).unsigned_abs();
    let negative = num < 0;
    let abs = num.unsigned_abs();
    let scale = 10_u128.saturating_pow(max_frac_digits);
    // half-up 取整：加半个除数再整除（全程整数，禁止浮点）。
    let rounded = abs.saturating_mul(scale).saturating_add(den / 2) / den;

    let frac_len = usize::try_from(max_frac_digits).unwrap_or(0);
    let digits = rounded.to_string();
    let mut out = if digits.len() <= frac_len {
        let zeros = "0".repeat(frac_len.saturating_sub(digits.len()));
        format!("0.{zeros}{digits}")
    } else {
        let split = digits.len().saturating_sub(frac_len);
        let (int_part, frac_part) = digits.split_at(split);
        format!("{int_part}.{frac_part}")
    };

    if out.contains('.') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    if negative && out != "0" {
        out.insert(0, '-');
    }
    out
}

/// 由内容哈希派生确定性 UUID（8-4-4-4-12，v4 形态但完全由输入决定）。
///
/// 设计条目：WS4-02 的确定性要求。剪映要求 id 是 UUID 形状，而"随机 UUID"会让
/// 同一份时间线两次投影产出不同字节 —— 那样"投影产物可复现"就是假的（§6.1 投影版本）。
#[must_use]
pub fn deterministic_uuid(namespace: &str, key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(namespace.as_bytes());
    hasher.update(b"|");
    hasher.update(key.as_bytes());
    let digest = hex::encode(hasher.finalize());

    // UUID 形态 = 8-4-4-4-12（共 36 字符、4 个连字符）。
    //
    // 注意这里的分组**不是** SHA-256 摘要的 4 字符一组：摘要是 64 个 hex 字符，
    // 按 4 字符切成 16 组。若要 8-4-4-4-12 的形态，必须按 8/4/4/4/12 重新切。
    // 先前代码按 4 字符一组拼成 "8-4-4-4-4"（多了一组、少了 4 个字符），
    // 于是长度是 37 而不是 36 —— 剪映不接受这个形状的 id。
    let hex_digest = digest.as_str();
    let slice = |start: usize, len: usize| -> String {
        hex_digest
            .get(start..start + len)
            .unwrap_or_default()
            .to_string()
    };
    let mut g3_chars: Vec<char> = slice(16, 4).chars().collect();
    if let Some(first) = g3_chars.first_mut() {
        *first = '8'; // variant 位
    }
    format!(
        "{}-{}-4{}-{}-{}",
        slice(0, 8),
        slice(8, 4),
        // 版本位：把第 3 组的首位替换成 '4'（v4 形态）
        slice(12, 3),
        g3_chars.into_iter().collect::<String>(),
        slice(20, 12)
    )
}

/// 把时间线投影成剪映明文草稿（确定性纯函数，不读盘、不写盘、不起进程）。
///
/// 设计条目：WS4-02。
///
/// # Errors
/// - [`ProjectionError::UnsupportedVersion`]：剪映版本未知或不在矩阵内（除非显式 force）。
/// - [`ProjectionError::Unsupported`]：阶段 0 未覆盖的输入（属性覆盖、bt2020、非正时长…）。
/// - [`ProjectionError::MissingAssetPath`]：素材没有明文路径。
/// - [`ProjectionError::Invalid`] / [`ProjectionError::Serialize`]：结构非法 / 序列化失败。
pub fn project(
    timeline: &Timeline,
    options: &ProjectionOptions,
) -> Result<Projection, ProjectionError> {
    let mut notices: Vec<ProjectionNotice> = Vec::new();

    // ---- 1. 版本闸门（WS4-07：未支持版本降级为提示而非崩溃，但绝不静默） ----
    let support = SupportMatrix::stage0().classify(options.jianying_version.as_deref());
    match support {
        VersionSupport::Supported => {}
        VersionSupport::Degraded => notices.push(ProjectionNotice {
            rule: "jianying_version_degraded".to_string(),
            message_zh: format!(
                "剪映版本「{}」为降级支持：投影产物请按只读预览使用，并核对时间码。",
                options.jianying_version.as_deref().unwrap_or("未知")
            ),
        }),
        VersionSupport::Unsupported | VersionSupport::Unknown => {
            if !options.force_unsupported_version {
                return Err(ProjectionError::UnsupportedVersion {
                    version: options
                        .jianying_version
                        .clone()
                        .unwrap_or_else(|| "未知".to_string()),
                    hint: crate::version::support_hint(support).to_string(),
                });
            }
            notices.push(ProjectionNotice {
                rule: "jianying_version_forced".to_string(),
                message_zh: format!(
                    "已在未验证的剪映版本「{}」上强制投影（{}）：产物仅供诊断，请勿直接用于交付。",
                    options.jianying_version.as_deref().unwrap_or("未知"),
                    crate::version::support_hint(support)
                ),
            });
        }
    }

    // ---- 2. 工程级设置 ----
    //
    // ---- 2.0 效果意图：**今天不投影，但绝不允许静默丢弃** ----
    //
    // 效果意图（WS4-03 / CHG-2026-006）已经是**结构的一部分**（在内核里、在指纹里、
    // 在快照里），但"把它变成剪映草稿里的占位片段 + 片段名说明"这一步**还没做**。
    // 因此这里产出一条**可见**提示，而不是安静地把它们丢掉 ——
    // 用户标注了"这里要一个卡点转场"，导出后草稿里没有它，他必须能看出来，
    // 而不是在剪映里发现少了一条说明（那种"静默丢内容"正是本仓库最忌讳的失败形态）。
    //
    // 每一条意图都点名（种类 + 位置），因为"有几条没投影"与"是哪几条"是两件事。
    for intent in timeline.effect_intents.values() {
        notices.push(ProjectionNotice {
            rule: "effect_intent_not_projected".to_string(),
            message_zh: format!(
                "效果意图「{}」（{}，位置 {} 微秒）**未投影到草稿**：占位片段与说明这一步还没实现（WS4-03）。\
                 它在结构里、在冻结点里都在，但这个草稿里没有它 —— 请人工记下这一条。",
                intent.kind,
                if intent.label.is_empty() {
                    "无说明"
                } else {
                    intent.label.as_str()
                },
                intent.at.to_micros_floor()
            ),
        });
    }
    if timeline.project.frame_rate.is_non_positive() {
        return Err(ProjectionError::Invalid {
            detail: format!(
                "工程帧率非法：{}/{}",
                timeline.project.frame_rate.num(),
                timeline.project.frame_rate.den()
            ),
        });
    }
    if timeline.project.resolution_width == 0 || timeline.project.resolution_height == 0 {
        return Err(ProjectionError::Invalid {
            detail: "工程分辨率为 0，无法建立画布".to_string(),
        });
    }
    let color_space = match timeline
        .project
        .color_space
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "bt709" | "srgb" => 0_u32,
        other => {
            // 用块体而不是 `=> return Err(...)`：后者的花括号风格在 rustfmt 1.98 与
            // 1.83 之间不一致（1.98 会补上块），会让 fmt --check 在一个版本下红。
            // 块体在两个版本下格式一致，所以这里刻意写成块。
            return Err(ProjectionError::Unsupported {
                detail: format!(
                    "工程色彩空间 `{other}` 需要 HDR/色域映射设置块，阶段 0 未覆盖（WS4-02 最小子集）"
                ),
            });
        }
    };

    let fps_text = rational_decimal_string(timeline.project.frame_rate, FPS_FRACTION_DIGITS);
    let fps = decimal_number(&fps_text).ok_or_else(|| ProjectionError::Invalid {
        detail: format!("帧率无法写成 JSON 数字：{fps_text}"),
    })?;

    // ---- 3. 素材表（按 asset_id 有序：确定性；同一素材只登记一次：内容寻址去重） ----
    let mut videos: BTreeMap<String, VideoMaterial> = BTreeMap::new();
    let mut audios: BTreeMap<String, AudioMaterial> = BTreeMap::new();
    let mut max_source_out: BTreeMap<String, u64> = BTreeMap::new();
    let mut inexact_micros: u64 = 0;
    let mut unknown_size: u64 = 0;

    // ---- 4. 轨道与片段 ----
    let mut tracks: Vec<DraftTrack> = Vec::new();
    let mut total_micros: u64 = 0;

    for track in timeline.tracks.values() {
        let kind_text = match track.kind {
            TrackKind::Sequence => "video",
            TrackKind::Timed => {
                notices.push(ProjectionNotice {
                    rule: "timed_track_mapped_to_audio".to_string(),
                    message_zh: format!(
                        "时间型轨道 {} 在阶段 0 投影为剪映 audio 轨（贴纸/效果轨属于 B3，WS4-02）",
                        track.track_id
                    ),
                });
                "audio"
            }
        };

        let mut segments: Vec<DraftSegment> = Vec::new();
        let derived = timeline.derive_track(&track.track_id);
        for (position, (clip_id, span)) in derived.iter().enumerate() {
            let Some(clip) = timeline.clips.get(clip_id) else {
                return Err(ProjectionError::Invalid {
                    detail: format!(
                        "派生结果引用了不存在的片段 {clip_id}（轨道 {}）",
                        track.track_id
                    ),
                });
            };

            if !clip.properties.is_empty() {
                let keys: Vec<&str> = clip
                    .properties
                    .iter()
                    .map(|property| property.key.as_str())
                    .collect();
                return Err(ProjectionError::Unsupported {
                    detail: format!(
                        "片段 {clip_id} 带属性覆盖 [{}]：阶段 0 尚未定义属性 → 剪映字段的映射（WS4-02 最小子集），\
                         静默丢弃会让用户以为属性生效了",
                        keys.join(", ")
                    ),
                });
            }

            // ADR-0003（投影器是翻译器，不是计算器）：片段的**位置与时长**都以派生引擎为准。
            //
            // 这里刻意**不**读 `clip.duration()`（= source_out - source_in，那是"用户意图"）：
            // 一旦约束修复器介入了时长（例如 `zero_duration_to_one_frame` 的 1 帧夹取），
            // 意图时长与实际落点时长就会不同，用前者投影出来的草稿会和预览对不上 —— 那正是
            // ADR-0003 要防的那类 bug。派生时长是唯一权威。
            //
            // 「投影前体检」的选择：**不**在这里另加一条 `source_out < source_in` 的检查。
            // 理由：(1) 那个检查在正常流程里永远不触发（`apply` 已经把非正时长修好了），
            // 留着就是"看起来在检查、其实永远不触发"的死分支；(2) 真正需要拦住的情形是
            // "派生时长非正"，下面的检查就是它，而且它必然生效（派生时长来自当前状态）。
            if span.duration.is_non_positive() {
                return Err(ProjectionError::Unsupported {
                    detail: format!(
                        "片段 {clip_id} 的派生时长为零或负（{}/{}）：必须先由约束修复器处理成 ≥ 1 帧，\
                         投影器不替它决定",
                        span.duration.num(),
                        span.duration.den()
                    ),
                });
            }

            let source_in = rational_to_micros(clip.source_in)?;
            let target_start = rational_to_micros(span.start)?;
            // 时长只量化**一次**，source 与 target 共用：两遍独立量化有可能不一致，
            // 那会让剪映里"素材取用区间"与"时间线占位区间"差 1µs。
            let duration_micros = rational_to_micros(span.duration)?;
            if !(source_in.exact && duration_micros.exact && target_start.exact) {
                inexact_micros = inexact_micros.saturating_add(1);
            }

            let info = options.asset_materials.get(&clip.asset_id).ok_or_else(|| {
                ProjectionError::MissingAssetPath {
                    asset_id: clip.asset_id.clone(),
                }
            })?;
            if info.path.trim().is_empty() {
                return Err(ProjectionError::MissingAssetPath {
                    asset_id: clip.asset_id.clone(),
                });
            }
            let (width, height) = match (info.width, info.height) {
                (Some(width), Some(height)) if width > 0 && height > 0 => (width, height),
                _ => {
                    unknown_size = unknown_size.saturating_add(1);
                    (
                        timeline.project.resolution_width,
                        timeline.project.resolution_height,
                    )
                }
            };

            // 素材 id 的命名空间必须与轨道类型一致：剪映的 video 轨指向 `materials.videos`，
            // audio 轨指向 `materials.audios`，指错了剪映会直接判定草稿损坏。
            let file_name = file_name_of(&info.path, &clip.asset_id);
            let material_id = if track.kind == TrackKind::Timed {
                let id = deterministic_uuid("audio-material", &clip.asset_id);
                audios
                    .entry(clip.asset_id.clone())
                    .or_insert_with(|| AudioMaterial {
                        id: id.clone(),
                        material_name: file_name.clone(),
                        path: info.path.clone(),
                        duration: duration_micros.micros,
                        kind: "audio".to_string(),
                        material_id: clip.asset_id.clone(),
                    });
                id
            } else {
                let id = deterministic_uuid("video-material", &clip.asset_id);
                videos
                    .entry(clip.asset_id.clone())
                    .or_insert_with(|| VideoMaterial {
                        id: id.clone(),
                        material_name: file_name,
                        path: info.path.clone(),
                        duration: duration_micros.micros,
                        width,
                        height,
                        has_audio: info.has_audio,
                        kind: "video".to_string(),
                        material_id: clip.asset_id.clone(),
                    });
                id
            };
            // 素材总时长取该素材所有片段的 source_out 最大值（确定性，且不会短于任一取用区间）。
            let out_micros = rational_to_micros(clip.source_out)?.micros;
            max_source_out
                .entry(clip.asset_id.clone())
                .and_modify(|current| *current = (*current).max(out_micros))
                .or_insert(out_micros);

            let segment_id = deterministic_uuid(
                "segment",
                &format!("{}|{}", timeline.project.project_id, clip.clip_id),
            );
            segments.push(DraftSegment {
                id: segment_id,
                material_id,
                source_timerange: Some(TimeRange {
                    start: source_in.micros,
                    duration: duration_micros.micros,
                }),
                target_timerange: TimeRange {
                    start: target_start.micros,
                    duration: duration_micros.micros,
                },
                render_index: i32::try_from(position).unwrap_or(i32::MAX),
                track_render_index: track.index,
                speed: decimal_number("1.0").unwrap_or_else(|| integer_number(1)),
                volume: decimal_number("1.0").unwrap_or_else(|| integer_number(1)),
                visible: true,
                clip: identity_transform(),
                extra_material_refs: Vec::new(),
                common_keyframes: Vec::new(),
                keyframe_refs: Vec::new(),
                uniform_scale: UniformScale {
                    on: true,
                    value: decimal_number("1.0").unwrap_or_else(|| integer_number(1)),
                },
                is_placeholder: false,
                template_scene: "default".to_string(),
                track_attribute: 0,
                reverse: false,
                intensifies_audio: false,
                group_id: String::new(),
                hdr_settings: HdrSettings {
                    mode: 1,
                    nits: integer_number(1000),
                    intensity: decimal_number("1.0").unwrap_or_else(|| integer_number(1)),
                },
            });

            // 草稿总长 = 所有片段「派生起点 + 派生时长」的最大值。
            //
            // ADR-0003 说明：这是全文件**唯一**一处时间加法，它是剪映 `duration` 字段要求的
            // 汇总值（rollup），**不参与任何片段定位** —— 片段的位置与时长都直接来自派生引擎，
            // 这里只是把已经算好的派生结果取最大值上报。它不是"投影器自己算时间"。
            total_micros =
                total_micros.max(target_start.micros.saturating_add(duration_micros.micros));
        }

        tracks.push(DraftTrack {
            id: deterministic_uuid(
                "track",
                &format!("{}|{}", timeline.project.project_id, track.track_id),
            ),
            kind: kind_text.to_string(),
            attribute: 0,
            flag: 0,
            is_default_name: true,
            name: track.track_id.clone(),
            segments,
        });
    }

    // 素材时长以 source_out 的最大值为准（写入时统一修正，保持一次遍历的确定性）。
    for (asset_id, out_micros) in &max_source_out {
        if let Some(material) = videos.get_mut(asset_id) {
            material.duration = material.duration.max(*out_micros);
        }
        if let Some(material) = audios.get_mut(asset_id) {
            material.duration = material.duration.max(*out_micros);
        }
    }

    // ---- 5. 可见化提示 ----
    if inexact_micros > 0 {
        notices.push(ProjectionNotice {
            rule: "micros_rounded".to_string(),
            message_zh: format!(
                "{inexact_micros} 个片段时间量在微秒边界上做了就近取整（误差 ≤ 0.5µs，\
                 相对一帧约 1.5e-5 帧，永不跨帧）：时间码零漂移成立。"
            ),
        });
    }
    if unknown_size > 0 {
        notices.push(ProjectionNotice {
            rule: "asset_size_unknown".to_string(),
            message_zh: format!(
                "{unknown_size} 个片段缺少素材分辨率信息（探测未完成），已暂用工程分辨率 {}x{} 写入草稿；\
                 请在 B2 接入媒体探测后重新投影（WS3-02）。",
                timeline.project.resolution_width, timeline.project.resolution_height
            ),
        });
    }
    if options.schema.placeholder {
        notices.push(ProjectionNotice {
            rule: "stage0_schema_profile_placeholder".to_string(),
            message_zh: "剪映 schema 档案（version/new_version/平台信息）是阶段 0 占位值，\
                         必须由 VS-05 版本回归矩阵用真草稿校正后才可用于交付（WS4-07）。"
                .to_string(),
        });
    }

    let content = DraftContent {
        canvas_config: CanvasConfig::new(
            timeline.project.resolution_width,
            timeline.project.resolution_height,
        ),
        color_space,
        duration: total_micros,
        fps,
        id: deterministic_uuid(
            "draft",
            &format!(
                "{}|{}|{}",
                timeline.project.project_id, timeline.project.model_version, timeline.project.name
            ),
        ),
        name: options.draft_name.clone(),
        new_version: options.schema.new_version.clone(),
        platform: PlatformInfo {
            app_id: options.schema.app_id,
            app_source: options.schema.app_source.clone(),
            app_version: options.schema.app_version.clone(),
            os: options.schema.os.clone(),
            os_version: options.schema.os_version.clone(),
        },
        relationships: Vec::new(),
        tracks,
        materials: DraftMaterials {
            audios: audios.into_values().collect(),
            videos: videos.into_values().collect(),
        },
        version: decimal_number(&options.schema.content_version),
        video_mute: false,
        source: "default".to_string(),
        extra_info: String::new(),
    };

    let bytes = content
        .to_bytes()
        .map_err(|detail| ProjectionError::Serialize { detail })?;
    let content_hash = hex::encode(Sha256::digest(&bytes));

    Ok(Projection {
        content,
        stamp: ProjectionStamp {
            product_version: PRODUCT_VERSION.to_string(),
            protocol_version: PROTOCOL_VERSION.to_string(),
            model_version: timeline.project.model_version.clone(),
            jianying_version: options.jianying_version.clone(),
            schema_version: options.schema.content_version.clone(),
            content_hash,
        },
        notices,
    })
}

/// 恒等画面变换（阶段 0 不做缩放/位移：任何变换都会改变画面，必须由用户显式设置）。
fn identity_transform() -> SegmentClipTransform {
    let one = || decimal_number("1.0").unwrap_or_else(|| integer_number(1));
    let zero = || decimal_number("0.0").unwrap_or_else(|| integer_number(0));
    SegmentClipTransform {
        alpha: one(),
        rotation: zero(),
        scale: AxisPair { x: one(), y: one() },
        transform: AxisPair {
            x: zero(),
            y: zero(),
        },
        flip: FlipFlags {
            horizontal: false,
            vertical: false,
        },
    }
}

/// 从明文路径取文件名；拿不到时退回 asset_id 的可读短标识。
fn file_name_of(path: &str, asset_id: &str) -> String {
    let normalized = path.replace('\\', "/");
    match normalized.rsplit('/').next() {
        Some(name) if !name.trim().is_empty() => name.to_string(),
        _ => asset_id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use draftlink_model::{
        envelope, Anchor, Clip, DeletePolicy, InsertClipOp, LogicalClock, Op, OpId, OpStatus,
        Operation, Project, SetTrackOp, Timeline, TimelineStore, Track, TrimClipOp,
    };
    use proptest::prelude::*;
    // 投影的验收点之一是"字节级相同"，所以断言用 pretty_assertions 出可读 diff。
    use pretty_assertions::assert_eq;
    use std::collections::BTreeSet;

    fn project_with_tracks() -> Timeline {
        let mut timeline = Timeline::empty(Project::empty("proj-1", "测试工程"));
        let mut video = Track {
            track_id: "track-video-1".to_string(),
            kind: TrackKind::Sequence,
            index: 1,
            locked: false,
            owner_hint: None,
        };
        timeline.tracks.insert(video.index, video.clone());
        video.track_id = "track-audio-1".to_string();
        video.kind = TrackKind::Timed;
        video.index = 2;
        timeline.tracks.insert(video.index, video);
        timeline
    }

    fn clip(id: &str, track: &str, in_us: i64, out_us: i64) -> Clip {
        Clip {
            clip_id: id.to_string(),
            track_id: track.to_string(),
            asset_id: "draftlink-asset-v1:sha256:aa:100".to_string(),
            source_in: Rational::micros(in_us),
            source_out: Rational::micros(out_us),
            anchor: Anchor::tail(),
            start: Rational::ZERO,
            order_clock: None,
            cut_clock: None,
            place_clock: None,
            properties: Vec::new(),
            tombstone: None,
        }
    }

    fn options() -> ProjectionOptions {
        let mut options = ProjectionOptions::new("纵切骨架");
        // 版本闸门：测试里显式强制，避免把"版本矩阵"混进投影逻辑的断言。
        options.force_unsupported_version = true;
        options
    }

    fn material() -> AssetMaterialInfo {
        AssetMaterialInfo {
            path: "D:/media/a.mp4".to_string(),
            width: Some(1920),
            height: Some(1080),
            has_audio: true,
        }
    }

    fn with_material(options: &mut ProjectionOptions) {
        options
            .asset_materials
            .insert("draftlink-asset-v1:sha256:aa:100".to_string(), material());
    }

    /// 通过**公开 API** 建一个 1 条序列轨 + 1 个 2 秒片段的 store（修复路径测试用）。
    fn store_with_clip() -> TimelineStore {
        let mut store = TimelineStore::new(Project::empty("proj-repair", "修复用例"), "alice");
        let room = "room-repair";
        let model_version = store.timeline.project.model_version.clone();

        let track = Track {
            track_id: "track-video-1".to_string(),
            kind: TrackKind::Sequence,
            index: 1,
            locked: false,
            owner_hint: None,
        };
        let op = envelope(
            store.next_op_id(),
            room,
            model_version.clone(),
            Operation::SetTrack(SetTrackOp { track }),
        );
        let _ = store.apply(&op);

        let anchor = Anchor::tail();
        let op = envelope(
            store.next_op_id(),
            room,
            model_version,
            Operation::InsertClip(Box::new(InsertClipOp {
                clip: clip("clip-1", "track-video-1", 0, 2_000_000),
                anchor,
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        );
        let _ = store.apply(&op);
        store
    }

    #[test]
    fn derived_duration_wins_over_raw_op_intent() {
        // ADR-0003：位置与时长都以派生引擎为准。
        //
        // 先讲清一件事实，免得写出"永远通过"的假测试：在当前模型里 `Timeline::derive_track`
        // 的 `DerivedSpan.duration` 正是 `Clip::duration()`（见 crates/model/src/timeline.rs），
        // 所以「派生时长 != clip.duration()」这种状态**无法通过公开 API 构造** ——
        // 派生是 clip 状态的纯函数，两者同源。
        //
        // 能构造、而且是真实风险点的差异是：**op 里的意图时长 != 修复后的实际时长**。
        // 这里用"零时长裁剪"制造它（`apply_trim` 的规则 `zero_duration_to_one_frame`
        // 会把不足一帧的裁剪夹成 1 帧），再断言投影取的是**修复后的派生时长**（29.97fps 下 1 帧
        // = 1001000/30000 秒 → 33367µs），而不是 op 里的意图值 0。
        let mut store = store_with_clip();
        let room = "room-repair";
        let model_version = store.timeline.project.model_version.clone();
        let op = envelope(
            store.next_op_id(),
            room,
            model_version,
            Operation::TrimClip(TrimClipOp {
                clip_id: "clip-1".to_string(),
                new_source_in: Rational::micros(500_000),
                // 意图：时长 0（修复器必须把它夹成 1 帧）
                new_source_out: Rational::micros(500_000),
                ripple: false,
            }),
        );
        let outcome = store.apply(&op);
        assert_eq!(outcome.status, OpStatus::Applied);
        assert!(
            outcome
                .repairs
                .iter()
                .any(|repair| repair.rule == "zero_duration_to_one_frame"),
            "修复必须可见（op 意图时长 0）：{:?}",
            outcome.repairs
        );

        let derived_duration = store
            .timeline
            .derive_track("track-video-1")
            .first()
            .map(|(_, span)| span.duration)
            .expect("派生结果必须存在");
        let expected = rational_to_micros(derived_duration).expect("派生时长可量化");
        assert!(expected.micros > 0, "修复后的派生时长必须为正");

        let mut options = options();
        with_material(&mut options);
        let projected = project(&store.timeline, &options).expect("投影应当成功");
        let segment = projected
            .content
            .tracks
            .iter()
            .flat_map(|track| track.segments.iter())
            .next()
            .expect("应当有片段");

        assert_eq!(
            segment.target_timerange.duration, expected.micros,
            "时长必须取派生值（ADR-0003：投影器是翻译器，不是计算器）"
        );
        assert_eq!(
            segment.source_timerange.map(|range| range.duration),
            Some(expected.micros),
            "source 与 target 时长必须共用同一次量化，否则两遍量化可能差 1µs"
        );
        assert_ne!(
            segment.target_timerange.duration, 0,
            "不得把 op 里的意图时长（0）投影出去"
        );
        assert_eq!(
            segment.source_timerange.map(|range| range.start),
            Some(500_000),
            "素材内入点仍取自 Clip：它是素材内切点，不是派生量"
        );
    }

    #[test]
    fn micros_conversion_rounds_half_up_without_floats() {
        // 29.97fps 下一帧 = 100100/3 ≈ 33366.67 微秒 → half-up 取整 33367，且标记"非精确"。
        let one_frame = Rational::new(100_100, 3).expect("29.97 的一帧");
        let converted = rational_to_micros(one_frame).expect("可换算");
        assert_eq!(converted.micros, 33_367, "100100/3 = 33366.67 → 就近取整");
        assert!(!converted.exact);

        // 整数微秒必须原样返回且标记精确（**不再乘 1e6**：模型的 Rational 已是微秒基准）。
        let exact = rational_to_micros(Rational::micros(1_500_000)).expect("可换算");
        assert_eq!(exact.micros, 1_500_000, "微秒基准的值必须原样通过");
        assert!(exact.exact);

        // 零是合法的（source_in=0 / start=0），不能报错。
        let zero = rational_to_micros(Rational::ZERO).expect("零应合法");
        assert_eq!(zero.micros, 0);

        // 负值非法：必须由修复器处理，投影器不替它决定。
        assert!(
            rational_to_micros(Rational::micros(-1)).is_err(),
            "负时间量必须报错"
        );
    }

    #[test]
    fn decimal_string_is_integer_math() {
        let rate = Rational::new(30_000, 1001).expect("29.97");
        assert_eq!(rational_decimal_string(rate, 6), "29.97003");
        let whole = Rational::new(30, 1).expect("30");
        assert_eq!(rational_decimal_string(whole, 6), "30");
    }

    #[test]
    fn deterministic_uuid_is_stable_and_uuid_shaped() {
        let first = deterministic_uuid("segment", "proj-1|clip-1");
        let second = deterministic_uuid("segment", "proj-1|clip-1");
        let other = deterministic_uuid("segment", "proj-1|clip-2");
        assert_eq!(first, second);
        assert_ne!(first, other);
        assert_eq!(first.len(), 36);
        assert_eq!(first.chars().filter(|c| *c == '-').count(), 4);
    }

    /// **效果意图今天不投影，但绝不允许静默丢弃**（WS4-03 / CHG-2026-006）。
    ///
    /// 两条断言缺一不可：
    /// ① 每一条意图都产出**点名**的提示（种类 + 位置）；② 草稿字节与"没有意图"时**相同**
    /// —— 后者是诚实的边界声明：今天意图**不**改变产物，因此"我们的内容哈希"不能用来
    /// 区分两份只差意图的结构（实体身份由冻结点的 `state_fingerprint` 承担）。
    #[test]
    fn effect_intents_are_reported_as_not_projected_and_do_not_change_the_draft() {
        let mut timeline = project_with_tracks();
        timeline.clips.insert(
            "clip-1".to_string(),
            clip("clip-1", "track-video-1", 0, 1_000_000),
        );
        timeline
            .sequences
            .insert("track-video-1".to_string(), vec!["clip-1".to_string()]);
        let mut options = options();
        with_material(&mut options);
        let without = project(&timeline, &options).expect("无意图时必须能投影");

        timeline.effect_intents.insert(
            "i1".to_string(),
            draftlink_model::EffectIntent {
                intent_id: "i1".to_string(),
                kind: "卡点转场".to_string(),
                label: "这里要一个转场".to_string(),
                at: Rational::micros(500_000),
                duration: Rational::ZERO,
                track_id: None,
                last_write: None,
            },
        );
        let with_intent = project(&timeline, &options).expect("有意图时也必须能投影");

        let notice = with_intent
            .notices
            .iter()
            .find(|notice| notice.rule == "effect_intent_not_projected")
            .unwrap_or_else(|| {
                unreachable!(
                    "有未投影的意图时必须产出可见提示，实际：{:?}",
                    with_intent.notices
                )
            });
        assert!(
            notice.message_zh.contains("卡点转场") && notice.message_zh.contains("500000"),
            "提示必须点名是哪一条、在哪：{}",
            notice.message_zh
        );
        assert_eq!(
            with_intent.to_bytes().ok(),
            without.to_bytes().ok(),
            "今天意图不改变草稿字节（这是边界，必须写明而不是靠猜）"
        );
        assert!(
            without
                .notices
                .iter()
                .all(|notice| notice.rule != "effect_intent_not_projected"),
            "没有意图时不该出现这条提示"
        );
    }

    #[test]
    fn projection_is_byte_level_deterministic() {
        let mut timeline = project_with_tracks();
        timeline.clips.insert(
            "clip-1".to_string(),
            clip("clip-1", "track-video-1", 0, 1_000_000),
        );
        timeline.clips.insert(
            "clip-2".to_string(),
            clip("clip-2", "track-video-1", 1_000_000, 2_500_000),
        );
        timeline.sequences.insert(
            "track-video-1".to_string(),
            vec!["clip-1".into(), "clip-2".into()],
        );
        let mut options = options();
        with_material(&mut options);

        let first = project(&timeline, &options).expect("投影成功");
        let second = project(&timeline, &options).expect("投影成功");
        assert_eq!(
            first.to_bytes().ok(),
            second.to_bytes().ok(),
            "同输入必须字节级相同（WS4-01/WS4-02）"
        );
        assert_eq!(
            first.content_hash(),
            second.content_hash(),
            "投影哈希必须稳定"
        );

        // 位置来自派生引擎：clip-2 紧接 clip-1（1s 处）
        let video_track = first.content.tracks.iter().find(|t| t.kind == "video");
        let segments = video_track.map(|t| t.segments.clone()).unwrap_or_default();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments.first().map(|s| s.target_timerange.start), Some(0));
        assert_eq!(
            segments.get(1).map(|s| s.target_timerange.start),
            Some(1_000_000),
            "第二个片段的起点必须等于派生引擎算出的位置"
        );
    }

    #[test]
    fn projection_does_not_depend_on_clip_insertion_order() {
        let mut forward = project_with_tracks();
        forward.clips.insert(
            "clip-1".to_string(),
            clip("clip-1", "track-video-1", 0, 1_000_000),
        );
        forward.clips.insert(
            "clip-2".to_string(),
            clip("clip-2", "track-video-1", 1_000_000, 2_000_000),
        );
        forward.sequences.insert(
            "track-video-1".to_string(),
            vec!["clip-1".into(), "clip-2".into()],
        );

        let mut backward = project_with_tracks();
        backward.clips.insert(
            "clip-2".to_string(),
            clip("clip-2", "track-video-1", 1_000_000, 2_000_000),
        );
        backward.clips.insert(
            "clip-1".to_string(),
            clip("clip-1", "track-video-1", 0, 1_000_000),
        );
        backward.sequences.insert(
            "track-video-1".to_string(),
            vec!["clip-1".into(), "clip-2".into()],
        );

        let mut options = options();
        with_material(&mut options);
        assert_eq!(
            project(&forward, &options)
                .ok()
                .and_then(|p| p.to_bytes().ok()),
            project(&backward, &options)
                .ok()
                .and_then(|p| p.to_bytes().ok()),
            "集合插入顺序不得影响投影字节"
        );
    }

    #[test]
    fn unknown_version_is_refused_unless_forced() {
        let timeline = project_with_tracks();
        let strict = ProjectionOptions::new("严格模式");
        assert!(matches!(
            project(&timeline, &strict),
            Err(ProjectionError::UnsupportedVersion { .. })
        ));

        let forced = options();
        let projected = project(&timeline, &forced);
        assert!(projected.is_ok(), "强制投影必须能产出结果");
        if let Ok(projected) = projected {
            assert!(projected
                .notices
                .iter()
                .any(|notice| notice.rule == "jianying_version_forced"));
        }
    }

    #[test]
    fn missing_asset_path_is_a_hard_error() {
        let mut timeline = project_with_tracks();
        timeline.clips.insert(
            "clip-1".to_string(),
            clip("clip-1", "track-video-1", 0, 1_000_000),
        );
        timeline
            .sequences
            .insert("track-video-1".to_string(), vec!["clip-1".into()]);
        assert!(matches!(
            project(&timeline, &options()),
            Err(ProjectionError::MissingAssetPath { .. })
        ));
    }

    #[test]
    fn property_overrides_are_reported_as_unsupported() {
        use draftlink_model::{PropertyOverride, PropertyValue};

        let mut timeline = project_with_tracks();
        let mut with_property = clip("clip-1", "track-video-1", 0, 1_000_000);
        with_property.properties.push(PropertyOverride {
            key: "volume".to_string(),
            // 用 JSON 字符串承载（这里只验证"带属性 → 报 Unsupported"，不引入任何浮点字面量）
            value: PropertyValue::from("0.5"),
            last_write: LogicalClock::new(1, "alice", 1),
        });
        timeline.clips.insert("clip-1".to_string(), with_property);
        timeline
            .sequences
            .insert("track-video-1".to_string(), vec!["clip-1".into()]);
        let mut options = options();
        with_material(&mut options);
        let result = project(&timeline, &options);
        assert!(
            matches!(result, Err(ProjectionError::Unsupported { .. })),
            "属性覆盖不得被静默丢弃：{result:?}"
        );
    }

    #[test]
    fn bt2020_project_is_unsupported_in_stage0() {
        let mut timeline = project_with_tracks();
        timeline.project.color_space = "bt2020".to_string();
        let mut options = options();
        with_material(&mut options);
        assert!(matches!(
            project(&timeline, &options),
            Err(ProjectionError::Unsupported { .. })
        ));
    }

    #[test]
    fn stamp_records_versions_for_traceability() {
        let mut timeline = project_with_tracks();
        timeline.clips.insert(
            "clip-1".to_string(),
            clip("clip-1", "track-video-1", 0, 1_000_000),
        );
        timeline
            .sequences
            .insert("track-video-1".to_string(), vec!["clip-1".into()]);
        let mut options = options();
        with_material(&mut options);
        if let Ok(projected) = project(&timeline, &options) {
            assert_eq!(projected.stamp.protocol_version, PROTOCOL_VERSION);
            assert_eq!(
                projected.stamp.model_version,
                timeline.project.model_version
            );
            assert!(!projected.content_hash().is_empty());
            assert!(projected.stamp.jianying_version.is_none());
        }
    }

    #[test]
    fn deleted_clips_are_not_projected() {
        use draftlink_model::Tombstone;

        let mut timeline = project_with_tracks();
        let mut deleted = clip("clip-1", "track-video-1", 0, 1_000_000);
        deleted.tombstone = Some(Tombstone {
            deleted_by: "alice".to_string(),
            deleted_at: LogicalClock::new(2, "alice", 2),
            recycle_window_ms: 5_000,
            policy: draftlink_model::DeletePolicy::Recycle,
        });
        timeline.clips.insert("clip-1".to_string(), deleted);
        timeline
            .sequences
            .insert("track-video-1".to_string(), vec!["clip-1".into()]);
        let mut options = options();
        with_material(&mut options);
        if let Ok(projected) = project(&timeline, &options) {
            let segments: usize = projected
                .content
                .tracks
                .iter()
                .map(|track| track.segments.len())
                .sum();
            assert_eq!(segments, 0, "已删除片段不得进入投影");
        }
    }

    #[test]
    fn unused_model_op_constructors_stay_available_for_simclient() {
        // 这条测试只是防止 model 的 op 信封构造被误删（simclient 依赖它生成事件日志）。
        let op = Op {
            id: OpId::new(LogicalClock::new(1, "alice", 1)),
            room_id: "room-1".to_string(),
            deps: Vec::new(),
            model_version: "0.1.0".to_string(),
            kind: Operation::SetTrack(SetTrackOp {
                track: Track {
                    track_id: "t".to_string(),
                    kind: TrackKind::Sequence,
                    index: 1,
                    locked: false,
                    owner_hint: None,
                },
            }),
        };
        assert_eq!(op.actor(), "alice");
    }

    #[test]
    fn segment_material_ids_resolve_inside_the_right_material_table() {
        let mut timeline = project_with_tracks();
        timeline.clips.insert(
            "clip-v".to_string(),
            clip("clip-v", "track-video-1", 0, 1_000_000),
        );
        timeline.clips.insert(
            "clip-a".to_string(),
            clip("clip-a", "track-audio-1", 0, 1_000_000),
        );
        timeline
            .sequences
            .insert("track-video-1".to_string(), vec!["clip-v".into()]);
        let mut options = options();
        with_material(&mut options);

        let projected = project(&timeline, &options).expect("投影应当成功");
        let video_ids: BTreeSet<&str> = projected
            .content
            .materials
            .videos
            .iter()
            .map(|material| material.id.as_str())
            .collect();
        let audio_ids: BTreeSet<&str> = projected
            .content
            .materials
            .audios
            .iter()
            .map(|material| material.id.as_str())
            .collect();
        assert!(!video_ids.is_empty());
        assert!(!audio_ids.is_empty());
        for track in &projected.content.tracks {
            for segment in &track.segments {
                if track.kind == "video" {
                    assert!(
                        video_ids.contains(segment.material_id.as_str()),
                        "video 轨的片段必须指向 materials.videos（否则剪映判定草稿损坏）"
                    );
                } else {
                    assert!(
                        audio_ids.contains(segment.material_id.as_str()),
                        "audio 轨的片段必须指向 materials.audios"
                    );
                }
            }
        }
    }

    proptest! {
        /// 属性测试（对齐 VS-01 的精神，作用域只有投影器）：
        /// 任意片段时长组合下，投影必须 (a) 字节级可复现，(b) 序列型轨道的派生起点单调不减。
        #[test]
        fn projection_is_deterministic_and_monotonic(
            durations in proptest::collection::vec(1_i64..2_000_000, 1..6),
        ) {
            let mut timeline = project_with_tracks();
            let mut ids: Vec<String> = Vec::new();
            let mut cursor: i64 = 0;
            for (index, duration) in durations.iter().enumerate() {
                let id = format!("clip-{index}");
                timeline
                    .clips
                    .insert(id.clone(), clip(&id, "track-video-1", cursor, cursor + duration));
                ids.push(id);
                cursor = cursor.saturating_add(*duration);
            }
            timeline.sequences.insert("track-video-1".to_string(), ids);

            let mut options = options();
            with_material(&mut options);
            let first = project(&timeline, &options);
            let second = project(&timeline, &options);
            prop_assert_eq!(
                first.as_ref().ok().and_then(|p| p.to_bytes().ok()),
                second.as_ref().ok().and_then(|p| p.to_bytes().ok()),
                "同输入必须字节级相同"
            );

            if let Ok(projected) = first {
                let starts: Vec<u64> = projected
                    .content
                    .tracks
                    .iter()
                    .flat_map(|track| track.segments.iter().map(|s| s.target_timerange.start))
                    .collect();
                prop_assert!(
                    starts.windows(2).all(|pair| pair[0] <= pair[1]),
                    "序列型轨道的派生起点必须单调不减：{:?}",
                    starts
                );
            }
        }
    }
}
