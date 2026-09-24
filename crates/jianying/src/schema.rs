//! 剪映草稿 Schema：**阶段 0 最小子集** + 版本探测用的宽容读取头。
//!
//! 设计条目：**WS4-02**（投影器：模型 → 剪映明文草稿）、**WS4-07**（版本适配层）、
//! **VS-05**（版本回归矩阵）。
//!
//! # 两个方向，两套类型
//! - **写**（投影输出）：[`DraftContent`] 及其子结构。剪映要求 `draft_content.json` 里有大量字段，
//!   阶段 0 只落地最小子集；缺失字段导致打不开的部分属于 B3 的打开矩阵要补的清单
//!   （见 `docs/process/known-gaps.md`）。这里**绝不**写"看起来完整"的假字段。
//! - **读**（版本探测）：[`DraftContentHeader`] / [`DraftMetaInfoHeader`] 是**宽容**类型：
//!   只声明我们关心的字段，其余字段 serde 默认忽略；全部 `#[serde(default)]`，
//!   所以任何版本的草稿都不会让解析失败（解析失败也要变成"未知版本"，不能 panic）。
//!
//! # 浮点纪律
//! 剪映 schema 里确实有 JSON 浮点字段（`fps` / `speed` / `alpha` …），所以本模块用
//! [`serde_json::Number`] 承载它们，并提供 [`decimal_number`] 从**精确十进制文本**构造
//! （文本由整数运算生成，见 [`crate::projector::rational_decimal_string`]），
//! **不做任何 f32/f64 运算**（workspace lint `float_arithmetic = deny`）。
//! 时间量（`TimeRange`）一律是整数微秒 —— 与契约的「有理数微秒」同源，投影零漂移。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Number;

// ---------------------------------------------------------------------------
// 写方向：投影输出的最小草稿结构
// ---------------------------------------------------------------------------

/// 画布配置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CanvasConfig {
    /// 画布宽。
    pub width: u32,
    /// 画布高。
    pub height: u32,
    /// 画面比例策略；`"original"` = 跟随素材。
    pub ratio: String,
}

impl CanvasConfig {
    /// 按工程分辨率构造。
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            ratio: "original".to_string(),
        }
    }
}

/// 剪映的整数时间区间（**微秒**）。
///
/// 为什么是整数微秒：剪映草稿的 `timerange` 就是整数微秒；契约里的时间量是「有理数微秒」，
/// 两者之间只差一次**可见的** µs 量化（见 [`crate::projector::rational_to_micros`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRange {
    /// 起点（微秒）。
    pub start: u64,
    /// 时长（微秒）。
    pub duration: u64,
}

/// 片段的画面变换（阶段 0 全是恒等值，字段存在的意义是让剪映有完整结构可读）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SegmentClipTransform {
    /// 不透明度（`"1.0"` 文本转数字）。
    pub alpha: Number,
    /// 旋转角。
    pub rotation: Number,
    /// 缩放。
    pub scale: AxisPair,
    /// 位移。
    pub transform: AxisPair,
    /// 水平/垂直翻转。
    pub flip: FlipFlags,
}

/// 两轴数值（scale / transform 共用）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AxisPair {
    /// x 轴。
    pub x: Number,
    /// y 轴。
    pub y: Number,
}

/// 翻转开关。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlipFlags {
    /// 水平翻转。
    pub horizontal: bool,
    /// 垂直翻转。
    pub vertical: bool,
}

/// 统一缩放标记。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UniformScale {
    /// 是否开启。
    pub on: bool,
    /// 缩放值。
    pub value: Number,
}

/// HDR 设置（阶段 0 用剪映默认档位）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HdrSettings {
    /// 模式。
    pub mode: u32,
    /// 亮度。
    pub nits: Number,
    /// 强度。
    pub intensity: Number,
}

/// 一条片段（segment）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DraftSegment {
    /// 片段 id（确定性 UUID，见 projector）。
    pub id: String,
    /// 引用的素材 id（指向 `materials` 里的条目）。
    pub material_id: String,
    /// 素材内取用区间；图片/贴纸类可以为 `null`，视频必须有。
    pub source_timerange: Option<TimeRange>,
    /// 时间线上的位置与时长（**由派生引擎算出的位置，投影不自己算时间**）。
    pub target_timerange: TimeRange,
    /// 渲染顺序。
    pub render_index: i32,
    /// 所属轨道的渲染序号。
    pub track_render_index: u32,
    /// 速度（`"1.0"`）。
    pub speed: Number,
    /// 音量（`"1.0"`）。
    pub volume: Number,
    /// 是否可见。
    pub visible: bool,
    /// 画面变换。
    pub clip: SegmentClipTransform,
    /// 关联的额外素材（转场/滤镜/动画等）。阶段 0 为空数组。
    pub extra_material_refs: Vec<String>,
    /// 关键帧（阶段 0 为空）。
    pub common_keyframes: Vec<serde_json::Value>,
    /// 关键帧引用（阶段 0 为空）。
    pub keyframe_refs: Vec<serde_json::Value>,
    /// 统一缩放。
    pub uniform_scale: UniformScale,
    /// 是否为占位片段。
    pub is_placeholder: bool,
    /// 模板场景。
    pub template_scene: String,
    /// 轨道属性。
    pub track_attribute: u32,
    /// 是否倒放。
    pub reverse: bool,
    /// 是否强化音频。
    pub intensifies_audio: bool,
    /// 分组 id（空串 = 不分组）。
    pub group_id: String,
    /// HDR 设置。
    pub hdr_settings: HdrSettings,
}

/// 一条轨道。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DraftTrack {
    /// 轨道 id。
    pub id: String,
    /// 轨道类型（`"video"` / `"audio"` …）。用 `kind` 字段名避免与 Rust 关键字冲突。
    #[serde(rename = "type")]
    pub kind: String,
    /// 轨道属性。
    pub attribute: u32,
    /// 轨道标记。
    pub flag: u32,
    /// 是否使用默认名。
    pub is_default_name: bool,
    /// 轨道名。
    pub name: String,
    /// 片段列表（顺序 = 时间线顺序）。
    pub segments: Vec<DraftSegment>,
}

/// 视频素材。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoMaterial {
    /// 素材 id（确定性 UUID）。
    pub id: String,
    /// 素材名（原文件名）。
    pub material_name: String,
    /// 明文路径。
    pub path: String,
    /// 素材时长（微秒）。
    pub duration: u64,
    /// 宽。
    pub width: u32,
    /// 高。
    pub height: u32,
    /// 是否含音频。
    pub has_audio: bool,
    /// 素材类型标记（剪映用 `"video"`）。
    #[serde(rename = "type")]
    pub kind: String,
    /// 内容寻址 asset_id（放在 `material_id` 里留痕，便于配对表/溯源，WS4-04）。
    pub material_id: String,
}

/// 音频素材。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioMaterial {
    /// 素材 id（确定性 UUID）。
    pub id: String,
    /// 素材名。
    pub material_name: String,
    /// 明文路径。
    pub path: String,
    /// 时长（微秒）。
    pub duration: u64,
    /// 类型标记。
    #[serde(rename = "type")]
    pub kind: String,
    /// 内容寻址 asset_id。
    pub material_id: String,
}

/// 素材容器（剪映只认它认识的数组，阶段 0 只写两个）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DraftMaterials {
    /// 音频素材。
    pub audios: Vec<AudioMaterial>,
    /// 视频素材。
    pub videos: Vec<VideoMaterial>,
}

/// 平台信息（剪映用来判断草稿由哪个客户端产生）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlatformInfo {
    /// 应用 id。
    pub app_id: u64,
    /// 来源标记。
    pub app_source: String,
    /// 应用版本。
    pub app_version: String,
    /// 操作系统。
    pub os: String,
    /// 系统版本。
    pub os_version: String,
}

/// 完整的草稿内容（`draft_content.json`）。
///
/// 序列化字段顺序 = 本结构声明顺序，且所有集合都是 `Vec`/`BTreeMap`，
/// 因此**同输入必然得到字节级相同的输出**（WS4-01/WS4-02 的确定性判据）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DraftContent {
    /// 画布。
    pub canvas_config: CanvasConfig,
    /// 色彩空间标记（剪映用整数；阶段 0 只写 `0` = 默认/bt709）。
    pub color_space: u32,
    /// 总时长（微秒）。
    pub duration: u64,
    /// 帧率（JSON 数字，由精确十进制文本构造）。
    pub fps: Number,
    /// 草稿 id（确定性 UUID）。
    pub id: String,
    /// 草稿名。
    pub name: String,
    /// 新版本标记。
    pub new_version: String,
    /// 平台信息。
    pub platform: PlatformInfo,
    /// 关系表（阶段 0 为空）。
    pub relationships: Vec<serde_json::Value>,
    /// 轨道。
    pub tracks: Vec<DraftTrack>,
    /// 素材。
    pub materials: DraftMaterials,
    /// schema 版本（剪映据此判断能否打开；值来自版本档案，不猜）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<Number>,
    /// 是否静音。
    pub video_mute: bool,
    /// 来源标记。
    pub source: String,
    /// 额外信息（剪映会原样带过；阶段 0 写空串）。
    pub extra_info: String,
}

impl DraftContent {
    /// 紧凑 JSON 字节（**确定性输出**，用于字节级比对与投影指纹）。
    ///
    /// # Errors
    /// 序列化失败时返回字符串说明（结构里没有 map 键非字符串等情形，实际不会失败）。
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|err| err.to_string())
    }

    /// 缩进 JSON 文本（人工排查草稿时用；同样确定性）。
    ///
    /// # Errors
    /// 序列化失败时返回字符串说明。
    pub fn to_pretty_string(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|err| err.to_string())
    }
}

// ---------------------------------------------------------------------------
// 读方向：版本探测用的宽容头
// ---------------------------------------------------------------------------

/// 宽容的剪映平台信息（写方向用 [`PlatformInfo`]，读方向用它）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlatformHeader {
    /// 应用版本。
    #[serde(default)]
    pub app_version: Option<String>,
    /// 来源标记。
    #[serde(default)]
    pub app_source: Option<String>,
    /// 应用 id。
    #[serde(default)]
    pub app_id: Option<serde_json::Value>,
    /// 操作系统。
    #[serde(default)]
    pub os: Option<String>,
    /// 系统版本。
    #[serde(default)]
    pub os_version: Option<String>,
}

/// `draft_content.json` 的宽容读取头：只取版本探测需要的字段。
///
/// **为什么是"头"而不是完整反序列化**：草稿可以有几十 MB，
/// 用 `serde_json::from_reader` 流式读进一个窄结构，既省内存又不会因为
/// 我们不认识的字段而失败（未知字段 serde 默认忽略）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DraftContentHeader {
    /// schema 版本（不同剪映版本可能是数字或字符串，用 `Value` 承接）。
    #[serde(default)]
    pub version: Option<serde_json::Value>,
    /// 新版本标记。
    #[serde(default)]
    pub new_version: Option<String>,
    /// 平台信息。
    #[serde(default)]
    pub platform: Option<PlatformHeader>,
    /// 最后修改的平台信息（版本探测优先看它）。
    #[serde(default)]
    pub last_modified_platform: Option<PlatformHeader>,
    /// 草稿 id。
    #[serde(default)]
    pub id: Option<String>,
    /// 草稿名。
    #[serde(default)]
    pub name: Option<String>,
    /// 帧率（原样保留，用于诊断）。
    #[serde(default)]
    pub fps: Option<serde_json::Value>,
    /// 总时长（微秒）。
    #[serde(default)]
    pub duration: Option<u64>,
}

/// `draft_meta_info.json` 的宽容读取头。
///
/// 注意（不确定性，必须由 VS-05 版本矩阵确认）：不同剪映版本这里存版本的字段名不一致，
/// 常见的有 `draft_version` / `draft_new_version` / `draft_cloud_caputing`，
/// 所以两个字段都声明为可选，探测结果里会记录实际命中了哪个（[`crate::version::DraftVersionInfo::notes`]）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DraftMetaInfoHeader {
    /// 草稿 id。
    #[serde(default)]
    pub draft_id: Option<String>,
    /// 草稿名。
    #[serde(default)]
    pub draft_name: Option<String>,
    /// 草稿目录。
    #[serde(default)]
    pub draft_fold_path: Option<String>,
    /// 版本（形态不固定）。
    #[serde(default)]
    pub draft_version: Option<serde_json::Value>,
    /// 新版本标记。
    #[serde(default)]
    pub draft_new_version: Option<String>,
    /// 素材清单（原样带过，便于诊断路径问题）。
    #[serde(default)]
    pub draft_materials: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// JSON 数字构造工具（避免任何浮点运算）
// ---------------------------------------------------------------------------

/// 构造 JSON 整数。
#[must_use]
pub fn integer_number(value: u64) -> Number {
    Number::from(value)
}

/// 从**精确十进制文本**构造 JSON 数字（如 `"29.970030"`、`"1.0"`）。
///
/// **不做浮点运算**：文本由整数运算生成（见 [`crate::projector::rational_decimal_string`]），
/// 这里只做 JSON 数字解析。文本非法时返回 `None`（调用方必须显式处理，不得悄悄当成 0）。
#[must_use]
pub fn decimal_number(text: &str) -> Option<Number> {
    serde_json::from_str::<Number>(text.trim()).ok()
}

/// 一个空的素材容器（方便构造）。
#[must_use]
pub fn empty_materials() -> DraftMaterials {
    DraftMaterials {
        audios: Vec::new(),
        videos: Vec::new(),
    }
}

/// 便于外部按 asset_id 有序累积素材的映射类型（`BTreeMap` = 确定性顺序）。
pub type MaterialTable<T> = BTreeMap<String, T>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_number_rejects_garbage_instead_of_zero() {
        assert!(decimal_number("1.0").is_some());
        assert!(decimal_number("29.970030").is_some());
        assert_eq!(decimal_number("not-a-number"), None);
        assert_eq!(decimal_number(""), None);
    }

    #[test]
    fn content_serialization_is_deterministic() {
        let content = DraftContent {
            canvas_config: CanvasConfig::new(1920, 1080),
            color_space: 0,
            duration: 1_000_000,
            fps: decimal_number("29.970030").unwrap_or_else(|| Number::from(30)),
            id: "00000000-0000-4000-8000-000000000000".to_string(),
            name: "draft".to_string(),
            new_version: "11.0.0".to_string(),
            platform: PlatformInfo {
                app_id: 3704,
                app_source: "lv".to_string(),
                app_version: "5.9.0".to_string(),
                os: "windows".to_string(),
                os_version: "10.0".to_string(),
            },
            relationships: Vec::new(),
            tracks: Vec::new(),
            materials: empty_materials(),
            version: Some(integer_number(360_000)),
            video_mute: false,
            source: "default".to_string(),
            extra_info: String::new(),
        };
        let first = content.to_bytes();
        let second = content.to_bytes();
        assert!(first.is_ok());
        assert_eq!(first, second, "同输入必须字节级相同");
    }
}
