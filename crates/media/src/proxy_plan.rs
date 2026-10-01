//! 代理转码计划（设计条目 **WS3-02**：代理生成管线，工程级统一帧率/分辨率/色彩空间）。
//!
//! 做什么：**纯函数**。输入「工程级视频设置 + 素材元数据 + 编码参数」，输出
//! 可直接喂给 ffmpeg 的转码参数结构体；同输入必然同输出（含指纹），以便代理缓存按内容寻址复用。
//!
//! 不做什么（这是本模块最重要的设计决定）：
//! - **不做静默统一**。素材的帧率/分辨率/色彩空间与工程设置不一致时，返回
//!   [`ProxyDecision::ReadOnlyPreview`]，并由调用方在 UI 上提示「该工程只读预览」。理由：把 25fps 素材
//!   硬塞进 29.97 工程会改变时间语义，把 bt2020 素材当 bt709 处理会改变观感 —— 用户必须看见这件事，
//!   而不是发现"我的片子和素材不一样了"（手册 §1.2；WS3-02 判据「不一致工程只读预览并提示」）。
//! - 不读盘、不起进程。真正的 ffmpeg 调用在 B2（WS3-02）接上，本模块只产出参数。
//!
//! 阶段 0 说明：这里刻意不依赖 `draftlink-model::Project` 的结构，只借用它的 `Rational`；
//! 工程设置由调用方（jianying / 桌面端）从 `Project` 的
//! `frame_rate / resolution_width / resolution_height / color_space` 四个字段映射过来。

use std::path::{Path, PathBuf};

use draftlink_model::Rational;
use serde::{Deserialize, Serialize};

use crate::content_hash::sha256_hex;
use crate::error::MediaError;
use crate::probe::MediaProbe;

/// bt.709（阶段 0 支持的色彩空间）。
pub const COLOR_SPACE_BT709: &str = "bt709";

/// bt.2020（阶段 0 支持的色彩空间）。
pub const COLOR_SPACE_BT2020: &str = "bt2020";

/// 代理输出目录（相对代理缓存根），保持结构固定以便确定性输出。
const PROXY_SUBDIR: &str = "proxies";

/// 工程级视频设置：**一个工程一个帧率/分辨率/色彩空间**（WS3-02）。
///
/// 这是 `Project` 四个字段的只读视图。字段是 `pub` 以便反序列化，但构造请走
/// [`ProjectVideoSpec::new`]（会校验），使用前 [`plan_proxy`] 还会再校验一次 ——
/// 因为反序列化可以绕过构造函数。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectVideoSpec {
    /// 工程帧率（有理数，如 `30000/1001`）。
    pub frame_rate: Rational,
    /// 工程分辨率宽。
    pub width: u32,
    /// 工程分辨率高。
    pub height: u32,
    /// 色彩空间标签（如 `"bt709"` / `"bt2020"`）。
    pub color_space: String,
}

impl ProjectVideoSpec {
    /// 构造并校验。
    ///
    /// # Errors
    /// 帧率非正、分辨率为 0、色彩空间不在阶段 0 支持矩阵内 → [`MediaError::InvalidProjectSpec`]。
    pub fn new(
        frame_rate: Rational,
        width: u32,
        height: u32,
        color_space: impl Into<String>,
    ) -> Result<Self, MediaError> {
        let spec = Self {
            frame_rate,
            width,
            height,
            color_space: color_space.into(),
        };
        spec.validate()?;
        Ok(spec)
    }

    /// 校验：任何非法值都**响亮失败**，绝不回退到默认值。
    ///
    /// # Errors
    /// 见 [`ProjectVideoSpec::new`]。
    pub fn validate(&self) -> Result<(), MediaError> {
        if self.frame_rate.is_non_positive() {
            return Err(MediaError::InvalidProjectSpec {
                detail: format!(
                    "帧率必须是正的有理数，当前为 {}/{}",
                    self.frame_rate.num(),
                    self.frame_rate.den()
                ),
            });
        }
        if self.width == 0 || self.height == 0 {
            return Err(MediaError::InvalidProjectSpec {
                detail: format!("分辨率不能为 0，当前为 {}x{}", self.width, self.height),
            });
        }
        if canonical_color_space(&self.color_space).is_none() {
            return Err(MediaError::InvalidProjectSpec {
                detail: format!(
                    "不支持的色彩空间 `{}`（阶段 0 只支持 {COLOR_SPACE_BT709} / {COLOR_SPACE_BT2020}）。\
                     拒绝猜测：猜错色彩空间会让画面观感与素材不一致。",
                    self.color_space
                ),
            });
        }
        Ok(())
    }

    /// 规范化后的色彩空间标签。
    #[must_use]
    pub fn canonical_color_space(&self) -> Option<&'static str> {
        canonical_color_space(&self.color_space)
    }

    /// 帧率的精确显示形式（如 `30000/1001`，不用浮点）。
    #[must_use]
    pub fn frame_rate_text(&self) -> String {
        format!("{}/{}", self.frame_rate.num(), self.frame_rate.den())
    }

    /// 分辨率显示形式（如 `3840x2160`）。
    #[must_use]
    pub fn resolution_text(&self) -> String {
        format!("{}x{}", self.width, self.height)
    }
}

/// 单个素材的视频元数据视图（缺的字段是 `None`，代表「不知道」而不是 0）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetVideoSpec {
    /// 内容寻址 id（WS3-01）。
    pub asset_id: String,
    /// 素材帧率。
    pub frame_rate: Option<Rational>,
    /// 素材宽。
    pub width: Option<u32>,
    /// 素材高。
    pub height: Option<u32>,
    /// 素材色彩空间标签。
    pub color_space: Option<String>,
}

impl AssetVideoSpec {
    /// 从探测结果构造。探测不到的字段保持 `None` —— 代理计划会把它们判为「需只读预览」。
    #[must_use]
    pub fn from_probe(asset_id: impl Into<String>, probe: &MediaProbe) -> Self {
        let video = probe.video.as_ref();
        Self {
            asset_id: asset_id.into(),
            frame_rate: video.and_then(|v| v.frame_rate),
            width: video.and_then(|v| v.width),
            height: video.and_then(|v| v.height),
            color_space: probe.effective_color_space().map(str::to_string),
        }
    }

    /// 规范化后的色彩空间标签；`None` = 未识别/未知。
    #[must_use]
    pub fn canonical_color_space(&self) -> Option<&'static str> {
        self.color_space.as_deref().and_then(canonical_color_space)
    }

    /// 素材的精确帧率文本；未知时返回 `"unknown"`（用于提示文案，不参与计算）。
    #[must_use]
    pub fn frame_rate_text(&self) -> String {
        match self.frame_rate {
            Some(rate) => format!("{}/{}", rate.num(), rate.den()),
            None => "unknown".to_string(),
        }
    }

    /// 素材分辨率文本；未知时返回 `"unknown"`。
    #[must_use]
    pub fn resolution_text(&self) -> String {
        match (self.width, self.height) {
            (Some(width), Some(height)) => format!("{width}x{height}"),
            _ => "unknown".to_string(),
        }
    }
}

/// 代理编码参数。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyEncoding {
    /// 容器扩展名/格式（如 `"mp4"`）。
    pub container: String,
    /// 视频编码器（如 `"libx264"`）。
    pub video_codec: String,
    /// 恒定质量参数。
    pub crf: u32,
    /// 编码预设。
    pub preset: String,
    /// 像素格式（剪映/预览链路最稳的是 `yuv420p`）。
    pub pixel_format: String,
    /// 音频编码器。
    pub audio_codec: String,
    /// 音频码率（kbps）。
    pub audio_bitrate_kbps: u32,
    /// 音频采样率。
    pub audio_sample_rate: u32,
    /// 音频声道数。
    pub audio_channels: u32,
}

impl Default for ProxyEncoding {
    /// 阶段 0 默认代理参数：H.264 中等质量，够结构判断与预览（WS3-02 画质目标在 B2 标定）。
    fn default() -> Self {
        Self {
            container: "mp4".to_string(),
            video_codec: "libx264".to_string(),
            crf: 20,
            preset: "veryfast".to_string(),
            pixel_format: "yuv420p".to_string(),
            audio_codec: "aac".to_string(),
            audio_bitrate_kbps: 192,
            audio_sample_rate: 48_000,
            audio_channels: 2,
        }
    }
}

/// 不一致的种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MismatchKind {
    /// 帧率不一致（会改变时间语义 → 绝不允许自动统一）。
    FrameRate,
    /// 分辨率不一致（像素级差异，不改变时间语义）。
    Resolution,
    /// 色彩空间不一致（会改变观感 → 绝不允许自动统一）。
    ColorSpace,
    /// 元数据未知（例如 ffprobe 不可用）：无法验证一致性，按"不一致"处理。
    Undetected,
}

/// 一条「素材 vs 工程」的不一致记录。**必须可见化**（对齐 op.proto 的 `RepairNotice` 精神）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConformMismatch {
    /// 素材 id。
    pub asset_id: String,
    /// 不一致种类。
    pub kind: MismatchKind,
    /// 工程侧取值（文本形式，精确表示）。
    pub project_value: String,
    /// 素材侧取值（文本形式；未知时为 `"unknown"`）。
    pub asset_value: String,
    /// 是否只是像素级差异（B2 可以给「仅缩放」快路径）。
    ///
    /// 帧率、色彩空间、未知一律为 `false`：这一类差异**没有**安全的自动处理方式。
    pub conformable: bool,
    /// 面向用户的中文说明。
    pub notice_zh: String,
}

/// 面向用户的提示（规则名 + 中文说明）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyNotice {
    /// 规则名（机器可读，用于日志聚合与回归断言）。
    pub rule: String,
    /// 面向用户的中文说明。
    pub message_zh: String,
}

/// **全局** ffmpeg 开关：属于**执行器**，不属于任务参数（因此不进指纹，也不进 `ffmpeg_options`）。
///
/// 三个都是"机器无关的执行策略"：不打 banner、不读 stdin（否则批处理会被 stdin 吃掉）、
/// 覆盖输出（覆盖是安全的 —— 半截产物只会写进 `.partial`，见 `proxy_run`）。
pub const GLOBAL_FFMPEG_OPTIONS: [&str; 3] = ["-hide_banner", "-nostdin", "-y"];

/// 单个素材的代理转码任务（参数化，不含本机路径）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyJob {
    /// 素材 id。
    pub asset_id: String,
    /// 相对代理缓存根的输出路径（确定性；把 asset_id 里的非法文件名字符替换掉）。
    pub output_relative_path: String,
    /// 缩放滤镜（阶段 0 只在完全一致时出计划，所以是 `null` 滤镜）。
    pub scale_filter: String,
    /// **输出**选项：放在 `-i <输入>` **之后**、输出路径**之前**。
    ///
    /// 不含 `-i <输入>` 与输出路径：本机路径不进指纹，代理缓存才能跨机器复用。
    /// 也不含 [`GLOBAL_FFMPEG_OPTIONS`]（那是执行器的策略，见那里的说明）。
    pub ffmpeg_options: Vec<String>,
    /// 任务指纹：`(工程设置 + 编码参数 + 本任务)` 的 sha256，内容寻址（WS3-02 代理缓存）。
    pub fingerprint: String,
}

impl ProxyJob {
    /// 组装完整 argv：`ffmpeg <全局开关> -i <输入> <输出选项> <输出>`。
    ///
    /// # 顺序是判据，不是风格（B-54）
    ///
    /// 阶段 0 的第一版把选项整体放在 `-i` **之前**（`ffmpeg <options> -i <in> <out>`），
    /// 而其中 `-vf` / `-c:v` 都是**输出**选项 —— 真实执行时 ffmpeg 直接拒绝：
    /// "you are trying to apply an input option to an output file or vice versa"。
    /// 那份 argv 从来没有被执行过（B2/IT8 才第一次真的跑 ffmpeg），所以没人发现。
    /// 现在顺序由本函数**结构性**保证，并由判据钉住。
    #[must_use]
    pub fn ffmpeg_argv(&self, ffmpeg: &Path, input: &Path, output: &Path) -> Vec<String> {
        let mut argv =
            Vec::with_capacity(self.ffmpeg_options.len() + GLOBAL_FFMPEG_OPTIONS.len() + 4);
        argv.push(ffmpeg.to_string_lossy().into_owned());
        argv.extend(GLOBAL_FFMPEG_OPTIONS.iter().map(|s| (*s).to_string()));
        argv.push("-i".to_string());
        argv.push(input.to_string_lossy().into_owned());
        argv.extend(self.ffmpeg_options.iter().cloned());
        argv.push(output.to_string_lossy().into_owned());
        argv
    }
}

/// 一份完整、确定性的代理转码计划。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyPlan {
    /// 工程级视频设置（所有代理统一到它）。
    pub project: ProjectVideoSpec,
    /// 编码参数。
    pub encoding: ProxyEncoding,
    /// 任务列表，按 `asset_id` 升序（确定性输出，与输入顺序无关）。
    pub jobs: Vec<ProxyJob>,
    /// 计划指纹：`(工程设置 + 编码参数 + 全部任务)` 的 sha256。
    pub fingerprint: String,
}

impl ProxyPlan {
    /// 取某个素材的任务。
    #[must_use]
    pub fn job_for(&self, asset_id: &str) -> Option<&ProxyJob> {
        self.jobs.iter().find(|job| job.asset_id == asset_id)
    }

    /// 计算某个素材的代理输出绝对路径。
    #[must_use]
    pub fn output_path_for(&self, cache_root: &Path, asset_id: &str) -> Option<PathBuf> {
        self.job_for(asset_id)
            .map(|job| cache_root.join(&job.output_relative_path))
    }
}

/// 代理计划的判定结果。
///
/// 「不一致 → 只读预览」是一条**产品级**规则，不是实现细节：它保证用户的片子不会被静默改写。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ProxyDecision {
    /// 全部素材与工程设置一致 → 可以生成代理。
    Planned(ProxyPlan),
    /// 存在不一致（或元数据未知）→ 工程只读预览 + 必须提示用户（WS3-02 / §8-11）。
    ReadOnlyPreview {
        /// 提示内容。
        notice: ProxyNotice,
        /// 逐条不一致明细（按 `asset_id`、种类排序，确定性）。
        mismatches: Vec<ConformMismatch>,
    },
}

impl ProxyDecision {
    /// 是否降级为只读预览。
    #[must_use]
    pub const fn is_read_only_preview(&self) -> bool {
        matches!(self, Self::ReadOnlyPreview { .. })
    }

    /// 计划（仅在不需只读预览时存在）。
    #[must_use]
    pub const fn plan(&self) -> Option<&ProxyPlan> {
        match self {
            Self::Planned(plan) => Some(plan),
            Self::ReadOnlyPreview { .. } => None,
        }
    }

    /// 不一致明细。
    #[must_use]
    pub fn mismatches(&self) -> &[ConformMismatch] {
        match self {
            Self::Planned(_) => &[],
            Self::ReadOnlyPreview { mismatches, .. } => mismatches,
        }
    }
}

/// 生成代理转码计划（纯函数）。
///
/// 设计条目：WS3-02。输入相同 → 输出字节级相同（任务按 `asset_id` 升序、参数顺序固定、无哈希表遍历）。
/// 同一 `asset_id` 在入参里出现多次只会产生一个任务（内容寻址去重，WS3-01）。
///
/// # Errors
/// - [`MediaError::InvalidProjectSpec`]：工程设置非法（帧率非正、分辨率为 0、色彩空间不支持）。
/// - [`MediaError::MissingAssetId`]：素材没有 `asset_id`，无法建立缓存键。
/// - [`MediaError::Serialization`]：计算指纹时序列化失败（理论上不会发生）。
pub fn plan_proxy(
    project: &ProjectVideoSpec,
    assets: &[AssetVideoSpec],
    encoding: &ProxyEncoding,
) -> Result<ProxyDecision, MediaError> {
    project.validate()?;
    let project_color =
        project
            .canonical_color_space()
            .ok_or_else(|| MediaError::InvalidProjectSpec {
                detail: format!("不支持的色彩空间 `{}`", project.color_space),
            })?;

    // 去重 + 排序：BTreeMap 保证遍历顺序与输入顺序无关（确定性输出的前提）。
    let mut unique: std::collections::BTreeMap<&str, &AssetVideoSpec> =
        std::collections::BTreeMap::new();
    for asset in assets {
        if asset.asset_id.trim().is_empty() {
            return Err(MediaError::MissingAssetId {
                detail: "传入的素材元数据里有一条 asset_id 为空".to_string(),
            });
        }
        unique.entry(asset.asset_id.as_str()).or_insert(asset);
    }

    let mut mismatches: Vec<ConformMismatch> = Vec::new();
    for asset in unique.values() {
        // `values()` 给的是 `&&AssetVideoSpec`，函数参数不会自动解引用，这里显式解一层。
        collect_mismatches(project, project_color, asset, &mut mismatches);
    }

    if !mismatches.is_empty() {
        return Ok(ProxyDecision::ReadOnlyPreview {
            notice: conform_notice(project, &unique, &mismatches),
            mismatches,
        });
    }

    let mut jobs: Vec<ProxyJob> = Vec::with_capacity(unique.len());
    for asset in unique.values() {
        jobs.push(build_job(project, encoding, asset)?);
    }

    let canonical_jobs: Vec<CanonicalJob<'_>> = jobs.iter().map(CanonicalJob::from).collect();
    let fingerprint = hash_canonical(&(project, encoding, &canonical_jobs))?;

    Ok(ProxyDecision::Planned(ProxyPlan {
        project: project.clone(),
        encoding: encoding.clone(),
        jobs,
        fingerprint,
    }))
}

/// 把 `asset_id` 转成安全的文件名片段（Windows 不允许文件名里有 `:`）。
///
/// 只做字符替换，不做哈希截断：可读性对现场排查很重要（VS-06）。
///
/// **两处 Windows/路径语义的坑必须在这里收口**（B-55，由波形的缓存路径判据判出）：
/// 1. `.` 与 `..` 是**路径语义**而不是名字 —— 若替换后整段只剩点，它就会指向当前目录/父目录，
///    产物会落到别处（`waveform/../x.json`）。因此全点（含空串）一律映射为 `_`；
/// 2. Windows 会**静默吃掉结尾的点**（`abc.` 与 `abc` 是同一个目录）⇒ 两个不同的素材会撞进
///    同一个缓存目录。因此结尾的点替换为 `_`（`abc.` → `abc_`）。
///
/// 这两条都不是"理论风险"：`plan_proxy` 只校验 `asset_id` 非空，不校验形状，
/// 因此工程文件里的一个 `".."` 就能走到这里。
#[must_use]
pub fn asset_id_to_path_component(asset_id: &str) -> String {
    let mapped: String = asset_id
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => ch,
            _ => '_',
        })
        .collect();
    let stem = mapped.trim_end_matches('.');
    if stem.is_empty() {
        // 空串、`.`、`..`、`...` 全部落在这一支。
        return "_".to_string();
    }
    if stem.len() == mapped.len() {
        return mapped;
    }
    format!("{stem}_")
}

/// 色彩空间标签规范化：`"bt2020nc"` / `"BT2020"` → `"bt2020"`，`"bt709"` → `"bt709"`。
///
/// 未识别的标签返回 `None`（表达「不知道」，调用方必须按未知处理）。
#[must_use]
pub fn canonical_color_space(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("bt2020") || lower.contains("2020") {
        Some(COLOR_SPACE_BT2020)
    } else if lower.contains("bt709") || lower.contains("709") || lower == "srgb" {
        Some(COLOR_SPACE_BT709)
    } else {
        None
    }
}

fn collect_mismatches(
    project: &ProjectVideoSpec,
    project_color: &'static str,
    asset: &AssetVideoSpec,
    out: &mut Vec<ConformMismatch>,
) {
    let asset_id = asset.asset_id.clone();

    match asset.frame_rate {
        None => out.push(ConformMismatch {
            asset_id: asset_id.clone(),
            kind: MismatchKind::Undetected,
            project_value: project.frame_rate_text(),
            asset_value: "unknown".to_string(),
            conformable: false,
            notice_zh: format!(
                "素材 {asset_id} 的帧率未知（可能是 ffprobe 不可用）：无法验证与工程帧率 {} 是否一致，按「不一致」处理。",
                project.frame_rate_text()
            ),
        }),
        Some(rate) if rate != project.frame_rate => out.push(ConformMismatch {
            asset_id: asset_id.clone(),
            kind: MismatchKind::FrameRate,
            project_value: project.frame_rate_text(),
            asset_value: format!("{}/{}", rate.num(), rate.den()),
            conformable: false,
            notice_zh: format!(
                "素材 {asset_id} 是 {}/{} 帧，工程要求 {}：帧率不一致会改变时间语义，不做静默统一，需人工确认。",
                rate.num(),
                rate.den(),
                project.frame_rate_text()
            ),
        }),
        Some(_) => {}
    }

    match (asset.width, asset.height) {
        (Some(width), Some(height)) if width == project.width && height == project.height => {}
        (Some(width), Some(height)) => out.push(ConformMismatch {
            asset_id: asset_id.clone(),
            kind: MismatchKind::Resolution,
            project_value: project.resolution_text(),
            asset_value: format!("{width}x{height}"),
            conformable: true,
            notice_zh: format!(
                "素材 {asset_id} 是 {width}x{height}，工程要求 {}：这是像素级差异（不改变时间语义），但阶段 0 仍不自动统一，请在提示后确认。",
                project.resolution_text()
            ),
        }),
        _ => out.push(ConformMismatch {
            asset_id: asset_id.clone(),
            kind: MismatchKind::Undetected,
            project_value: project.resolution_text(),
            asset_value: "unknown".to_string(),
            conformable: false,
            notice_zh: format!(
                "素材 {asset_id} 的分辨率未知：无法验证与工程分辨率 {} 是否一致，按「不一致」处理。",
                project.resolution_text()
            ),
        }),
    }

    match asset.canonical_color_space() {
        Some(color) if color == project_color => {}
        Some(color) => out.push(ConformMismatch {
            asset_id: asset_id.clone(),
            kind: MismatchKind::ColorSpace,
            project_value: project_color.to_string(),
            asset_value: color.to_string(),
            conformable: false,
            notice_zh: format!(
                "素材 {asset_id} 是 {color}，工程要求 {project_color}：色彩空间不一致需要色域映射，会影响观感，不做静默统一，需人工确认。"
            ),
        }),
        None => out.push(ConformMismatch {
            asset_id,
            kind: MismatchKind::Undetected,
            project_value: project_color.to_string(),
            asset_value: "unknown".to_string(),
            conformable: false,
            notice_zh: format!(
                "素材的色彩空间未知（原始值 {}）：无法验证与工程色彩空间 {project_color} 是否一致，按「不一致」处理。",
                asset.color_space.as_deref().unwrap_or("unknown")
            ),
        }),
    }
}

fn conform_notice(
    project: &ProjectVideoSpec,
    assets: &std::collections::BTreeMap<&str, &AssetVideoSpec>,
    mismatches: &[ConformMismatch],
) -> ProxyNotice {
    ProxyNotice {
        rule: "proxy_conform_mismatch".to_string(),
        message_zh: format!(
            "工程级统一设置为 帧率 {} / 分辨率 {} / 色彩空间 {}，但有 {} 个素材与设置不一致（共 {} 条差异）：\
             按 WS3-02 不做静默统一 —— 该工程降级为**只读预览**，请人工确认这些素材后再生成代理。",
            project.frame_rate_text(),
            project.resolution_text(),
            project.color_space,
            assets.len(),
            mismatches.len()
        ),
    }
}

fn build_job(
    project: &ProjectVideoSpec,
    encoding: &ProxyEncoding,
    asset: &AssetVideoSpec,
) -> Result<ProxyJob, MediaError> {
    let component = asset_id_to_path_component(&asset.asset_id);
    let output_relative_path = format!("{PROXY_SUBDIR}/{component}/proxy.{}", encoding.container);
    // 计划只在完全一致时生成，所以不需要真正的缩放；保留 `null` 滤镜让参数位固定。
    let scale_filter = "null".to_string();

    // 工程设置在 plan_proxy 里已校验过；这里仍然响亮失败而不是回退到默认值 ——
    // 「悄悄用 bt709 顶上」正是本模块要禁止的静默统一。
    let project_color =
        project
            .canonical_color_space()
            .ok_or_else(|| MediaError::InvalidProjectSpec {
                detail: format!("不支持的色彩空间 `{}`", project.color_space),
            })?;
    let ffmpeg_options = vec![
        "-vf".to_string(),
        scale_filter.clone(),
        "-c:v".to_string(),
        encoding.video_codec.clone(),
        "-preset".to_string(),
        encoding.preset.clone(),
        "-crf".to_string(),
        encoding.crf.to_string(),
        "-pix_fmt".to_string(),
        encoding.pixel_format.clone(),
        "-r".to_string(),
        project.frame_rate_text(),
        "-colorspace".to_string(),
        project_color.to_string(),
        "-color_primaries".to_string(),
        project_color.to_string(),
        "-color_trc".to_string(),
        project_color.to_string(),
        "-c:a".to_string(),
        encoding.audio_codec.clone(),
        "-b:a".to_string(),
        format!("{}k", encoding.audio_bitrate_kbps),
        "-ar".to_string(),
        encoding.audio_sample_rate.to_string(),
        "-ac".to_string(),
        encoding.audio_channels.to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
    ];

    let canonical = CanonicalJob {
        asset_id: asset.asset_id.as_str(),
        output_relative_path: output_relative_path.as_str(),
        scale_filter: scale_filter.as_str(),
        ffmpeg_options: ffmpeg_options.as_slice(),
    };
    let fingerprint = hash_canonical(&(project, encoding, &canonical))?;

    Ok(ProxyJob {
        asset_id: asset.asset_id.clone(),
        output_relative_path,
        scale_filter,
        ffmpeg_options,
        fingerprint,
    })
}

/// 指纹输入：单个任务（不含本机路径、不含自身指纹）。
///
/// 工程与编码参数**不**进本结构：它们由调用方作为元组的一部分参与哈希，
/// 这样「同一任务在不同工程设置下」必然得到不同指纹，而结构本身保持最小。
#[derive(Serialize)]
struct CanonicalJob<'a> {
    asset_id: &'a str,
    output_relative_path: &'a str,
    scale_filter: &'a str,
    ffmpeg_options: &'a [String],
}

impl<'a> From<&'a ProxyJob> for CanonicalJob<'a> {
    fn from(job: &'a ProxyJob) -> Self {
        Self {
            asset_id: job.asset_id.as_str(),
            output_relative_path: job.output_relative_path.as_str(),
            scale_filter: job.scale_filter.as_str(),
            ffmpeg_options: job.ffmpeg_options.as_slice(),
        }
    }
}

fn hash_canonical<T: Serialize>(value: &T) -> Result<String, MediaError> {
    let bytes = serde_json::to_vec(value).map_err(|err| MediaError::Serialization {
        detail: err.to_string(),
    })?;
    Ok(sha256_hex(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> ProjectVideoSpec {
        ProjectVideoSpec::new(
            Rational::new(30_000, 1001).expect("30000/1001 是合法帧率"),
            3840,
            2160,
            COLOR_SPACE_BT709,
        )
        .expect("工程设置合法")
    }

    fn asset(id: &str) -> AssetVideoSpec {
        AssetVideoSpec {
            asset_id: id.to_string(),
            frame_rate: Rational::new(30_000, 1001),
            width: Some(3840),
            height: Some(2160),
            color_space: Some(COLOR_SPACE_BT709.to_string()),
        }
    }

    #[test]
    fn consistent_assets_produce_a_plan() {
        let decision = plan_proxy(
            &spec(),
            &[asset("a"), asset("b")],
            &ProxyEncoding::default(),
        );
        assert!(
            matches!(decision, Ok(ProxyDecision::Planned(_))),
            "一致素材必须给出计划：{decision:?}"
        );
        if let Ok(ProxyDecision::Planned(plan)) = decision {
            assert_eq!(plan.jobs.len(), 2);
            assert_eq!(
                plan.jobs.first().map(|job| job.asset_id.as_str()),
                Some("a")
            );
            assert!(!plan.fingerprint.is_empty(), "计划必须有内容寻址指纹");
            // 输出路径必须可用于 Windows（asset_id 里的 ':' 不能进文件名）
            assert!(plan.output_path_for(Path::new("D:/cache"), "a").is_some());
            for job in &plan.jobs {
                assert!(
                    !job.output_relative_path.contains(':'),
                    "asset_id 里的 ':' 不得进入文件名：{}",
                    job.output_relative_path
                );
            }
        }
    }

    #[test]
    fn plan_is_deterministic_regardless_of_input_order() {
        let first = plan_proxy(
            &spec(),
            &[asset("a"), asset("b")],
            &ProxyEncoding::default(),
        );
        let second = plan_proxy(
            &spec(),
            &[asset("b"), asset("a")],
            &ProxyEncoding::default(),
        );
        assert!(matches!(first, Ok(ProxyDecision::Planned(_))));
        assert_eq!(
            first.as_ref().ok(),
            second.as_ref().ok(),
            "同一集合不同顺序必须得到同一份计划（含指纹）"
        );
    }

    #[test]
    fn duplicate_assets_are_deduplicated_by_content_address() {
        let decision = plan_proxy(
            &spec(),
            &[asset("a"), asset("a"), asset("a")],
            &ProxyEncoding::default(),
        );
        assert!(
            matches!(decision, Ok(ProxyDecision::Planned(_))),
            "一致素材必须出计划：{decision:?}"
        );
        if let Ok(ProxyDecision::Planned(plan)) = decision {
            assert_eq!(
                plan.jobs.len(),
                1,
                "同一 asset_id 只生成一个代理任务（WS3-01 去重）"
            );
        }
    }

    #[test]
    fn frame_rate_mismatch_degrades_to_read_only_preview() {
        let mut pal = asset("a");
        pal.frame_rate = Rational::new(25, 1);
        let decision = plan_proxy(&spec(), &[pal], &ProxyEncoding::default());
        assert!(
            matches!(decision, Ok(ProxyDecision::ReadOnlyPreview { .. })),
            "帧率不一致必须降级为只读预览：{decision:?}"
        );
        if let Ok(decision) = decision {
            assert!(decision.is_read_only_preview());
            assert_eq!(decision.plan(), None, "不一致时不得给出可执行计划");
            let kinds: Vec<MismatchKind> = decision.mismatches().iter().map(|m| m.kind).collect();
            assert!(kinds.contains(&MismatchKind::FrameRate));
            assert!(
                decision
                    .mismatches()
                    .iter()
                    .filter(|m| m.kind == MismatchKind::FrameRate)
                    .all(|m| !m.conformable),
                "帧率差异没有安全的自动处理方式"
            );
        }
    }

    #[test]
    fn resolution_mismatch_is_flagged_as_conformable_but_still_read_only() {
        let mut other = asset("a");
        other.width = Some(1920);
        other.height = Some(1080);
        let decision = plan_proxy(&spec(), &[other], &ProxyEncoding::default());
        assert!(
            matches!(decision, Ok(ProxyDecision::ReadOnlyPreview { .. })),
            "阶段 0 不做静默统一，分辨率差异也要只读预览：{decision:?}"
        );
        if let Ok(decision) = decision {
            assert!(decision
                .mismatches()
                .iter()
                .any(|m| m.kind == MismatchKind::Resolution && m.conformable));
        }
    }

    #[test]
    fn unknown_metadata_is_treated_as_mismatch_not_as_equal() {
        let unknown = AssetVideoSpec {
            asset_id: "a".to_string(),
            frame_rate: None,
            width: None,
            height: None,
            color_space: None,
        };
        let decision = plan_proxy(&spec(), &[unknown], &ProxyEncoding::default());
        assert!(
            matches!(decision, Ok(ProxyDecision::ReadOnlyPreview { .. })),
            "元数据未知不得被当成与工程一致：{decision:?}"
        );
        if let Ok(decision) = decision {
            assert!(decision.is_read_only_preview());
            assert!(decision
                .mismatches()
                .iter()
                .all(|m| m.kind == MismatchKind::Undetected));
        }
    }

    #[test]
    fn invalid_project_spec_fails_loudly() {
        let bad = ProjectVideoSpec {
            frame_rate: Rational::ZERO,
            width: 1920,
            height: 1080,
            color_space: COLOR_SPACE_BT709.to_string(),
        };
        assert!(matches!(
            plan_proxy(&bad, &[], &ProxyEncoding::default()),
            Err(MediaError::InvalidProjectSpec { .. })
        ));

        let unknown_color = ProjectVideoSpec {
            frame_rate: Rational::new(30, 1).expect("30/1 合法"),
            width: 1920,
            height: 1080,
            color_space: "rec2100-hlg".to_string(),
        };
        assert!(
            matches!(
                plan_proxy(&unknown_color, &[], &ProxyEncoding::default()),
                Err(MediaError::InvalidProjectSpec { .. })
            ),
            "不在支持矩阵内的色彩空间必须响亮失败，不能猜"
        );
    }

    #[test]
    fn missing_asset_id_is_refused() {
        let mut anonymous = asset("a");
        anonymous.asset_id = String::new();
        assert!(matches!(
            plan_proxy(&spec(), &[anonymous], &ProxyEncoding::default()),
            Err(MediaError::MissingAssetId { .. })
        ));
    }

    #[test]
    fn asset_id_path_component_is_windows_safe() {
        let component = asset_id_to_path_component("draftlink-asset-v1:sha256:deadbeef:12");
        assert!(!component.contains(':'), "{component}");
        assert_eq!(component, "draftlink-asset-v1_sha256_deadbeef_12");
    }

    /// **路径语义必须在这里收口**（B-55）：`.`/`..` 不是名字而是目录，Windows 还会吃掉结尾的点。
    ///
    /// 这条判据是"对抗性输入"型：它喂的都是**真实可能出现**的 `asset_id`
    /// （工程文件与线格式都是字符串，`plan_proxy` 只校验非空）。
    #[test]
    fn path_components_are_never_directory_references() {
        for hostile in ["", ".", "..", "...", ":", "/", "\\", "a/../..", "..\\.."] {
            let component = asset_id_to_path_component(hostile);
            assert!(!component.is_empty(), "{hostile:?} 不能映射成空文件名");
            assert_ne!(component, ".", "{hostile:?} 会指向当前目录");
            assert_ne!(component, "..", "{hostile:?} 会指向父目录");
            assert!(
                !component.contains('/') && !component.contains('\\'),
                "{hostile:?} 不能带路径分隔符：{component}"
            );
            assert!(
                !component.ends_with('.'),
                "{hostile:?} 结尾的点会被 Windows 静默吃掉：{component}"
            );
        }
        assert_eq!(asset_id_to_path_component(".."), "_");
        assert_eq!(asset_id_to_path_component("."), "_");
        assert_eq!(asset_id_to_path_component("abc."), "abc_");
        // 结尾有点与没有点是**两个不同的目录**（否则两个素材会撞进同一个缓存目录）。
        assert_ne!(
            asset_id_to_path_component("abc."),
            asset_id_to_path_component("abc")
        );
        // 真实形状不受影响（这条修法不许改变正常路径的产物名）。
        assert_eq!(
            asset_id_to_path_component("draftlink-asset-v1:sha256:deadbeef:12"),
            "draftlink-asset-v1_sha256_deadbeef_12"
        );
    }

    #[test]
    fn ffmpeg_argv_is_stable_and_contains_exact_frame_rate() {
        let decision = plan_proxy(&spec(), &[asset("a")], &ProxyEncoding::default());
        assert!(matches!(decision, Ok(ProxyDecision::Planned(_))));
        if let Ok(ProxyDecision::Planned(plan)) = decision {
            if let Some(job) = plan.jobs.first() {
                let argv = job.ffmpeg_argv(
                    Path::new("ffmpeg"),
                    Path::new("D:/in.mp4"),
                    Path::new("D:/out.mp4"),
                );
                assert_eq!(argv.first().map(String::as_str), Some("ffmpeg"));
                assert!(
                    argv.contains(&"30000/1001".to_string()),
                    "帧率必须精确传给 ffmpeg（投影时间码零漂移）"
                );
                // **顺序是判据**（B-54）：把输出选项放在 `-i` 之前会被 ffmpeg 直接拒绝，
                // 而那份 argv 在 B2/IT8 真的执行之前一直"看起来没问题"。
                let position = |needle: &str| {
                    argv.iter()
                        .position(|arg| arg == needle)
                        .unwrap_or_else(|| panic!("argv 缺少 {needle}：{argv:?}"))
                };
                let input_at = position("-i");
                assert_eq!(
                    argv.get(input_at + 1).map(String::as_str),
                    Some("D:/in.mp4"),
                    "`-i` 后面必须紧跟输入路径：{argv:?}"
                );
                assert!(
                    input_at < position("-vf"),
                    "`-i <输入>` 必须排在**输出选项**之前（B-54）：{argv:?}"
                );
                assert!(
                    position("-vf") < argv.len() - 1,
                    "输出选项必须排在输出路径之前：{argv:?}"
                );
                assert_eq!(argv.last().map(String::as_str), Some("D:/out.mp4"));
            }
        }
    }

    #[test]
    fn color_space_canonicalization_accepts_ffprobe_variants() {
        assert_eq!(canonical_color_space("bt2020nc"), Some(COLOR_SPACE_BT2020));
        assert_eq!(canonical_color_space("BT709"), Some(COLOR_SPACE_BT709));
        assert_eq!(canonical_color_space("unknown"), None);
    }
}
