//! DraftLink 媒体管线 crate（手册 §1.1：`crates/media` = FFmpeg 管线、哈希、波形、缩略图）。
//!
//! # 能力表（截至 B2/IT8；缺口登记见 `docs/process/known-gaps.md` 的 G-06 / G-74）
//!
//! | 能力 | 状态 | 设计条目 |
//! |---|---|---|
//! | 内容寻址哈希（流式 sha256 + 长度） | **真实实现** | WS3-01 |
//! | ffprobe 探测（时长/帧率/分辨率/色彩空间） | **真实实现**（缺 ffprobe 时优雅降级） | WS3-01 / WS3-02 |
//! | 代理转码计划（工程级统一设置 + 不一致判定） | **真实实现**（纯函数，不调 ffmpeg） | WS3-02 |
//! | **代理生成执行器 + 内容寻址缓存 + 重链索引**（B2/IT8） | **真实实现**（真调 ffmpeg；缺工具时**显式失败**，不留空位） | WS3-02 / WS3-06 |
//! | **音频波形峰值**（定点聚合 + 内容寻址缓存，B2/IT8） | **真实实现**（真调 ffmpeg 解码；无音轨 ⇒ 显式 `NoAudioStream`，**不画零线**） | WS3-02 |
//! | **缩略图**（有理数取帧 + PNG 结构/尺寸校验 + 内容寻址缓存，B2/IT8） | **真实实现**（真调 ffmpeg 抽帧；尺寸不符 ⇒ 显式失败） | WS3-02 |
//! | **按播放计划驱动解码**（本地优先解析 + 有界帧缓存 + 解码提前量，B2/IT9） | **真实实现**（真调 ffmpeg 解出 `RGB24`；命中不碰素材） | WS3-03 |
//! | **取帧语义**（某一时刻属于哪一帧 = `floor(时刻 × 帧率 ÷ 1e6)`，与模型同一条式子；B2/IT11） | **真实实现**（B-66 修复：`-ss` 打到**帧起点**，不再取到下一帧；没登记源帧率 ⇒ 显式失败） | WS3-03 |
//! | **常驻解码器**（一个素材一个长驻进程 + 环形缓冲回看 + 超环才重启，B2/IT11） | **真实实现**（实测 0.97 ms/帧 vs 每帧起进程 88.66 ms；预算 16.6 ms/帧） | WS3-03 |
//! | **多轨合成**（画序 + 整数盒式缩放 + 整数不透明度混合 + 会计，B2/IT11） | **真实实现**（纯函数，不依赖 ffmpeg ⇒ 判据在 CI 上照样跑；**上屏**未做） | WS3-03 |
//! | **远端素材按需取用**（HTTP `Range` + 本地稀疏缓存 + 首帧前缀预算，B2/IT10） | **真实实现**（`std::net` 写的 HTTP/1.1，不引新依赖；服务端不支持 `Range` ⇒ 显式失败） | WS3-04 |
//! | **随机跳取**（读 `moov` 的样本表把"某一时刻"算成**字节窗口**，B2/IT12） | **真实实现**（900/900 样本与 ffprobe 包表逐条一致；窗口取回 12‰~24‰，解出的是同一帧） | WS3-04 |
//! | **服务端按需渲染 / GPU 上屏 / 属性→变换的映射**（60fps 与"首帧"的另外半边） | **未做**，登记在 `docs/process/known-gaps.md` 的 G-74 ③ 与 G-76 ②⑤（映射另立 G-77） | WS3-03/04 |
//!
//! # 三条纪律
//! 1. **时间量禁止浮点**：ffprobe 的 `"12.345000"` 解析成精确有理数，帧率 `30000/1001` 原样保留。
//!    投影到剪映的时间码必须零漂移，所以媒体层不能是漂移的源头。波形的桶边界也用整数微秒除，
//!    取帧位置用整数微秒算成 `HH:MM:SS.ffffff`。
//! 2. **不静默统一**：素材与工程级设置不一致时，[`proxy_plan`] 返回「需只读预览」的判定，
//!    由调用方提示用户（WS3-02）。
//! 3. **不假装实现 / 降级必须可见**：没有音轨时波形返回 [`MediaError::NoAudioStream`] 而不是
//!    一条零线；缩略图尺寸不符时返回 [`MediaError::ThumbnailSizeMismatch`] 而不是"差不多能用"；
//!    缺 ffmpeg 时返回 [`MediaError::FfmpegUnavailable`] 而不是静默跳过（手册 §1.2）。
//!
//! # 依赖说明
//! 只依赖 `draftlink-model` 的 `Rational` 值类型（契约要求「有理数微秒」，不允许再写一份），
//! 外加**播放描述**类型（`FramePlan`/`FrameLayer`：解码器要知道"这一层是哪份素材的哪一刻"）。
//! 它**不**依赖 `Project`/`Timeline`/op/CRDT 任何结构 —— 媒体层不该跟着模型版本漂移，
//! 也不该知道时间线是怎么被编辑出来的。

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

//! | **SRT 字幕：解析 / 序列化 / 分派 / 回贴导出**（B3/IT13） | **真实实现**（宽容解析 BOM/CRLF/点号/缺序号/空文本块并**逐条可见**；结构性垃圾**显式报错**；210 句真文件往返零丢句；认领走模型现成的 LWW 属性通道 ⇒ **不需要新契约**；**回贴导出**：校订后的 SRT + 校订报告（认领/改过/空文本/删除四类点名），真文件闭环有判据 —— 它是 SP6 的降级路径"单向导入 + 人工回贴"） | WS4-06 |
pub mod compose;
pub mod content_hash;
pub mod decode;
pub mod error;
pub mod mp4;
pub mod probe;
pub mod proxy_plan;
pub mod proxy_run;
pub mod remote;
pub mod resident;
pub mod subtitle;
pub mod thumbnail;
pub mod units;
pub mod waveform;

pub use compose::{
    compose, compose_into, frame_bytes, Canvas, ComposeLayer, ComposeStats, FrameComposer,
    FramesByLayer, PixelRect, Rect, OPAQUE_PERMILLE,
};
pub use content_hash::{
    content_hash_bytes, content_hash_file, content_hash_reader, parse_asset_id, sha256_hex,
    ContentHash, ASSET_ID_SCHEME, HASH_ALGORITHM, HASH_CHUNK_BYTES,
};
pub use decode::{
    frame_argv, frame_index_at, frame_time_of_index, AssetResolver, CacheFirstResolver,
    DecodeStats, DecodedFrame, FfmpegFrameSource, FrameCache, FrameKey, FrameRequest, FrameSource,
    LayerDecoder, ResolveVia, ResolvedAsset, SourceRates,
};
pub use error::MediaError;
pub use mp4::{
    descend, fetch_window_for_time, find_box, parse_co64, parse_ctts, parse_hdlr_kind,
    parse_mdhd_timescale, parse_stco, parse_stsc, parse_stss, parse_stsz, parse_stts, walk_boxes,
    BoxHeader, CttsRun, FetchedWindow, Mp4Index, SampleRef, SampleWindow, StscRun, SttsRun,
    MAX_SAMPLES,
};
pub use probe::{
    ffprobe_binary, parse_decimal_rational, parse_probe_json, parse_rational, probe,
    probe_or_degrade, probe_with, AudioStreamInfo, MediaProbe, VideoStreamInfo, FFPROBE_ENV,
};
pub use proxy_plan::{
    asset_id_to_path_component, canonical_color_space, plan_proxy, AssetVideoSpec, ConformMismatch,
    MismatchKind, ProjectVideoSpec, ProxyDecision, ProxyEncoding, ProxyJob, ProxyNotice, ProxyPlan,
    COLOR_SPACE_BT2020, COLOR_SPACE_BT709, GLOBAL_FFMPEG_OPTIONS,
};
pub use proxy_run::{
    ffmpeg_binary, ProxyArtifact, ProxyIndex, ProxyIndexEntry, ProxyRunOutcome, ProxyRunner,
    DEFAULT_FFMPEG, FFMPEG_ENV, PROXY_INDEX_FILE,
};
pub use remote::{
    build_range_request, parse_range_response, HttpRangeClient, RangeCache, RangeFetcher,
    RangeResponse, RangeSet, RemoteAssetResolver, DEFAULT_RANGE_TIMEOUT,
};
pub use resident::{
    resident_argv, FfmpegResident, ResidentCursor, ResidentFrameSource, ResidentPool, ResidentSpec,
    ResidentStats, ResidentStream, DEFAULT_RING_BYTES, DEFAULT_RING_FRAMES,
};
pub use thumbnail::{
    micros_to_timestamp, parse_timestamp, png_dimensions, render_thumbnail, thumbnail_argv,
    thumbnail_cache_key, thumbnail_cache_relative_path, FfmpegThumbnailRenderer, ThumbnailImage,
    ThumbnailRenderer, ThumbnailRequest, PNG_SIGNATURE, THUMBNAIL_CACHE_DIR,
    THUMBNAIL_CACHE_SUFFIX, THUMBNAIL_FORMAT_VERSION,
};
pub use units::Seconds;
pub use waveform::{
    bucket_of_sample, bucket_span_us, extract_audio_peaks, pcm_argv, peaks_cache_key,
    peaks_cache_relative_path, peaks_from_pcm, AudioPeaks, FfmpegPeakExtractor, PeakBucket,
    PeakExtractor, WaveformAccumulator, DECODE_SAMPLE_RATE, PEAKS_CACHE_DIR, PEAKS_CACHE_SUFFIX,
    PEAKS_FORMAT_VERSION, READ_CHUNK_BYTES, SAMPLE_BYTES,
};
