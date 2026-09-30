// 未编译验证：本机无 Rust 工具链（阶段 0 记录，见 docs/process/known-gaps.md）
//! DraftLink 媒体管线 crate（手册 §1.1：`crates/media` = FFmpeg 管线、哈希、波形、缩略图）。
//!
//! # 阶段 0（B0 纵切）的实际范围
//!
//! | 能力 | 状态 | 设计条目 |
//! |---|---|---|
//! | 内容寻址哈希（流式 sha256 + 长度） | **真实实现** | WS3-01 |
//! | ffprobe 探测（时长/帧率/分辨率/色彩空间） | **真实实现**（缺 ffprobe 时优雅降级） | WS3-01 / WS3-02 |
//! | 代理转码计划（工程级统一设置 + 不一致判定） | **真实实现**（纯函数，不调 ffmpeg） | WS3-02 |
//! | **代理生成执行器 + 内容寻址缓存 + 重链索引**（B2/IT8） | **真实实现**（真调 ffmpeg；缺工具时**显式失败**，不留空位） | WS3-02 / WS3-06 |
//! | 音频波形峰值 | **未实现**，返回 [`MediaError::NotImplemented`] | WS3-02（B2） |
//! | 缩略图 | **未实现**，返回 [`MediaError::NotImplemented`] | WS3-02（B2） |
//!
//! # 三条纪律
//! 1. **时间量禁止浮点**：ffprobe 的 `"12.345000"` 解析成精确有理数，帧率 `30000/1001` 原样保留。
//!    投影到剪映的时间码必须零漂移，所以媒体层不能是漂移的源头。
//! 2. **不静默统一**：素材与工程级设置不一致时，[`proxy_plan`] 返回「需只读预览」的判定，
//!    由调用方提示用户（WS3-02）。
//! 3. **不假装实现**：波形与缩略图只提供签名 + 显式错误，绝不返回假数据（手册 §1.2）。
//!
//! # 依赖说明
//! 只依赖 `draftlink-model` 的 `Rational` 值类型（契约要求「有理数微秒」，不允许再写一份），
//! 不依赖 `draftlink-proto`（阶段 0 生成物尚未落地）、不依赖 sync/server。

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

pub mod content_hash;
pub mod error;
pub mod probe;
pub mod proxy_plan;
pub mod proxy_run;
pub mod thumbnail;
pub mod waveform;

pub use content_hash::{
    content_hash_bytes, content_hash_file, content_hash_reader, parse_asset_id, sha256_hex,
    ContentHash, ASSET_ID_SCHEME, HASH_ALGORITHM, HASH_CHUNK_BYTES,
};
pub use error::MediaError;
pub use probe::{
    ffprobe_binary, parse_decimal_rational, parse_probe_json, parse_rational, probe,
    probe_or_degrade, probe_with, AudioStreamInfo, MediaProbe, VideoStreamInfo, FFPROBE_ENV,
};
pub use proxy_plan::{
    asset_id_to_path_component, canonical_color_space, plan_proxy, AssetVideoSpec, ConformMismatch,
    MismatchKind, ProjectVideoSpec, ProxyDecision, ProxyEncoding, ProxyJob, ProxyNotice, ProxyPlan,
    COLOR_SPACE_BT2020, COLOR_SPACE_BT709,
};
pub use proxy_run::{
    ffmpeg_binary, ProxyArtifact, ProxyIndex, ProxyIndexEntry, ProxyRunOutcome, ProxyRunner,
    DEFAULT_FFMPEG, FFMPEG_ENV, PROXY_INDEX_FILE,
};
pub use thumbnail::{render_thumbnail, ThumbnailImage, ThumbnailRenderer, ThumbnailRequest};
pub use waveform::{extract_audio_peaks, AudioPeaks, PeakBucket, PeakExtractor};
