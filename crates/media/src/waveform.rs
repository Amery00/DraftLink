//! 音频波形峰值 —— **真实实现**（B2/IT8，设计条目 **WS3-02**，配套播放器 WS3-03）。
//!
//! # 它做什么
//!
//! 用 ffmpeg 把素材的音频解码成**定点单声道 PCM**（`s16le`，固定采样率，见
//! [`DECODE_SAMPLE_RATE`]），在**流式**读取的过程中按固定**时间桶宽**聚合每桶的
//! `min/max`，得到界面画波形所需的那条包络。结果按内容寻址缓存：同一素材 + 同一桶数
//! **不会**再解一次码。
//!
//! # 四条纪律（每条都有对应的判据）
//!
//! 1. **禁止浮点**（workspace lint `float_arithmetic = deny`）。桶边界用整数微秒除法算，
//!    采样值本身就是 `i16`。浮点在这里不只是风格问题：不同平台的浮点格式化会让"同一素材
//!    的波形"字节不同，而它是会被缓存的产物。
//! 2. **桶边界按时间定义，不按"每 k 个采样"**。按采样数切会让同一段音频在不同解码采样率下
//!    得到不同形状的波形，而"我们解码成多少采样率"是实现细节，不该改变用户看到的东西。
//!    代价必须写清楚：**桶边界依赖素材时长**，时长未知时本模块**显式失败**，不猜一个。
//! 3. **解码采样率固定**（[`DECODE_SAMPLE_RATE`]）。让 ffmpeg 自己挑输出采样率，等于把
//!    "波形长什么样"交给本机 ffmpeg 的默认值。
//! 4. **没有音频流 ≠ 静音**。前者返回 [`MediaError::NoAudioStream`]，后者是一条真的零线。
//!    两者在界面上必须能分开 —— 把前者画成零线等于告诉用户"这段素材没声音"。
//!
//! # 缓存键与"取不到素材也要能出波形"
//!
//! 缓存键是**请求**：`(asset_id, buckets, 解码采样率, 格式版本)`。`asset_id` 本身是内容哈希
//! （WS3-01），同一份字节的时长自然相同，因此键里**不需要**再放时长 —— 这一点很重要：
//! 它让"缓存命中"**完全不碰素材文件**。移动过素材目录、断网的现场，波形照旧出得来；
//! 反过来说，判据可以用"把源文件删掉再取一次"来证明这次真的没有调 ffmpeg。
//!
//! **诚实边界**：探测工具（ffprobe）的版本差异可能给出略微不同的时长读数，而时长决定桶边界。
//! 那属于"探测结论不同"，本模块的处理是：把**实际用到的时长**写进缓存条目（可取证），
//! 并在聚合规则本身变化时抬 [`PEAKS_FORMAT_VERSION`]（届时旧缓存全部失效）。
//!
//! # 本模块**不**做的事
//!
//! - 不做**音频响度/频谱**（`ebur128`、`showspectrum` 之类）：波形是包络，不是测量；
//! - 不做**降采样缓存复用**（请求 800 桶与 1600 桶各有一份缓存）：两者是不同的问题
//!   （"画多细"），共用一份会逼其中一方接受另一样的精度。

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::content_hash::sha256_hex;
use crate::error::MediaError;
use crate::probe::{ffprobe_binary, probe_with};
use crate::proxy_plan::{asset_id_to_path_component, GLOBAL_FFMPEG_OPTIONS};
use crate::proxy_run::{ffmpeg_binary, FFMPEG_ENV};

/// 波形解码的**固定**采样率：让同一素材在任何机器上得到同一份峰值。
pub const DECODE_SAMPLE_RATE: u32 = 48_000;

/// `s16le` 每个采样占的字节数。
pub const SAMPLE_BYTES: usize = 2;

/// 缓存格式版本。
///
/// 它是缓存键的一部分：**聚合规则变了就必须抬它**，否则旧的峰值会一直命中，
/// 而"波形和以前不一样了"会被缓存掩盖成"其实一样"。
pub const PEAKS_FORMAT_VERSION: u32 = 1;

/// 波形缓存的子目录名（放在缓存根下）。
pub const PEAKS_CACHE_DIR: &str = "waveform";

/// 缓存文件名后缀。
pub const PEAKS_CACHE_SUFFIX: &str = ".peaks.json";

/// 流式解码时每次读取的字节数（也是判据里"分块不变性"的现实档位）。
pub const READ_CHUNK_BYTES: usize = 64 * 1024;

/// 单个波形桶的峰值（Q15 定点，避免浮点）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeakBucket {
    /// 该桶内最小样本（Q15）。
    pub min_q15: i16,
    /// 该桶内最大样本（Q15）。
    pub max_q15: i16,
}

/// 一条素材的波形峰值。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPeaks {
    /// 素材 id（内容寻址，WS3-01）。
    pub asset_id: String,
    /// 解码采样率（恒为 [`DECODE_SAMPLE_RATE`]）。
    pub sample_rate: u32,
    /// 桶数量（调用方要求的值；`buckets.len()` **必须**等于它）。
    pub requested_buckets: u32,
    /// 聚合桶边界时实际用到的时长（微秒）—— 取证用：桶边界是时长的函数。
    pub duration_us: u64,
    /// 峰值序列。
    pub buckets: Vec<PeakBucket>,
}

impl AudioPeaks {
    /// 桶数量（等于 `buckets.len()`，与 `requested_buckets` 一致是构造时的不变量）。
    #[must_use]
    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    /// 是否没有任何桶（构造路径不允许，保留给调用方的穷尽判断）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    /// 全体桶的峰值绝对值（Q15）的**最大值** —— "这段有没有声音"的粗判据。
    #[must_use]
    pub fn peak_amplitude(&self) -> i16 {
        self.buckets
            .iter()
            .map(|b| b.min_q15.saturating_abs().max(b.max_q15.saturating_abs()))
            .max()
            .unwrap_or(0)
    }

    /// 是否全程静音（这是**真的**静音：采样都是 0）。
    #[must_use]
    pub fn is_silent(&self) -> bool {
        self.buckets
            .iter()
            .all(|b| b.min_q15 == 0 && b.max_q15 == 0)
    }
}

/// 波形提取器接口。
///
/// 定成 trait 是为了让调用方（外壳、测试）能注入实现：真实实现要调 ffmpeg，
/// 而"界面拿到峰值之后怎么用"不该被"这台机器有没有 ffmpeg"绑住。
pub trait PeakExtractor {
    /// 提取 `asset_path` 的波形峰值，切成 `buckets` 个桶。
    ///
    /// # Errors
    /// 见 [`FfmpegPeakExtractor::extract_peaks_cached`]。
    fn extract_peaks(
        &self,
        asset_id: &str,
        asset_path: &Path,
        buckets: u32,
    ) -> Result<AudioPeaks, MediaError>;
}

/// 每个桶覆盖的时间跨度（微秒）。
///
/// 整数除法：`buckets` 个桶**恰好**铺满 `duration_us`，除不尽的部分全归**最后一个**桶
/// （因此最后一个桶可能略宽）。`duration_us == 0` 时退化为 1 微秒 —— 调用方不该走到这里
/// （时长未知是显式错误），保留 1 只是为了让本函数是**全函数**、不会除零。
#[must_use]
pub fn bucket_span_us(duration_us: u64, buckets: u32) -> u64 {
    if buckets == 0 {
        return 1;
    }
    (duration_us / u64::from(buckets)).max(1)
}

/// 第 `sample_index` 个采样落在哪个桶里（**纯整数运算，禁止浮点**）。
///
/// 判定依据是该采样在**时间轴**上的位置：`ts_us = index * 1e6 / sample_rate`，
/// 再除以桶宽。超出时长的采样被**夹到最后一个桶**（容器时长读数可能略短于实际解码长度，
/// 那不该让尾部采样凭空消失）。
///
/// `sample_rate == 0` 或 `buckets == 0` 时返回 0：调用方（[`WaveformAccumulator::new`]）
/// 会先把这两种情形判成 `InvalidMediaRequest`，因此这里不必 panic，也不会被走到。
#[must_use]
pub fn bucket_of_sample(sample_index: u64, sample_rate: u32, span_us: u64, buckets: u32) -> u32 {
    if buckets <= 1 || sample_rate == 0 || span_us == 0 {
        return 0;
    }
    let ts_us = (u128::from(sample_index) * 1_000_000) / u128::from(sample_rate);
    let bucket = ts_us / u128::from(span_us);
    let last = u128::from(buckets - 1);
    u32::try_from(bucket.min(last)).unwrap_or(0)
}

/// 流式峰值聚合器：**分块喂进来的结果与一次性喂完全相同**。
///
/// 这是本模块的核心：它同时被"一次性聚合纯函数"（[`peaks_from_pcm`]）与"边解码边聚合"
/// （[`FfmpegPeakExtractor`]）使用 —— 两条入口说的是同一件事，因此不存在"纯函数判据全绿、
/// 真实解码路径另有 bug"的缝。
///
/// 跨块**半个采样**由 `tail` 携带（`s16le` 是 2 字节，读取边界不保证落在采样边界上；
/// 丢掉那半个字节会让波形从中间开始错位，且没有任何提示）。
#[derive(Clone, Debug)]
pub struct WaveformAccumulator {
    sample_rate: u32,
    buckets: u32,
    span_us: u64,
    duration_us: u64,
    samples: u64,
    tail: Option<u8>,
    finished: bool,
    mins: Vec<i16>,
    maxs: Vec<i16>,
}

impl WaveformAccumulator {
    /// 建一个聚合器。`duration_us` 必须 > 0（桶边界是时长的函数，见模块文档第 2 条纪律）。
    ///
    /// # Errors
    /// [`MediaError::InvalidMediaRequest`]：桶数为 0、采样率为 0、或时长为 0。
    pub fn new(sample_rate: u32, buckets: u32, duration_us: u64) -> Result<Self, MediaError> {
        if buckets == 0 {
            return Err(MediaError::InvalidMediaRequest {
                detail: "波形桶数必须是正整数（0 个桶无法表达任何包络）".to_string(),
            });
        }
        if sample_rate == 0 {
            return Err(MediaError::InvalidMediaRequest {
                detail: "解码采样率必须是正整数".to_string(),
            });
        }
        if duration_us == 0 {
            return Err(MediaError::InvalidMediaRequest {
                detail: "素材时长为 0 或未知：桶边界按时间定义，没有时长就只能猜一个（本模块不猜）"
                    .to_string(),
            });
        }
        let count = usize::try_from(buckets).map_err(|_| MediaError::InvalidMediaRequest {
            detail: format!("桶数 {buckets} 超出本机可表示的范围"),
        })?;
        Ok(Self {
            sample_rate,
            buckets,
            span_us: bucket_span_us(duration_us, buckets),
            duration_us,
            samples: 0,
            tail: None,
            finished: false,
            mins: vec![i16::MAX; count],
            maxs: vec![i16::MIN; count],
        })
    }

    /// 每个桶覆盖的时间跨度（微秒）。
    #[must_use]
    pub fn span_us(&self) -> u64 {
        self.span_us
    }

    /// 已经吃进来的采样数。
    #[must_use]
    pub fn samples(&self) -> u64 {
        self.samples
    }

    /// 喂一块 PCM（`s16le`）：块边界可以在采样中间。
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        if let Some(low) = self.tail.take() {
            // 携带过来的那一个字节是**低字节**（它是上一个不完整采样的第一个字节），
            // 本块的首字节才是高字节。B-56 就是这里写反了：单采样 0x7FFF 被流式读成 -129
            // （`from_le_bytes([高, 低])`），而"分块不变性"判据当场把它判了出来。
            let Some((&high, remainder)) = rest.split_first() else {
                // 整块只有一个字节的一半：继续携带。
                self.tail = Some(low);
                return;
            };
            self.push_sample(i16::from_le_bytes([low, high]));
            rest = remainder;
        }
        let mut chunks = rest.chunks_exact(SAMPLE_BYTES);
        for chunk in &mut chunks {
            if let [low, high] = chunk {
                self.push_sample(i16::from_le_bytes([*low, *high]));
            }
        }
        // 尾部不足一个采样的字节留到下一块（可能来自"这一块正好切在采样中间"）。
        self.tail = chunks.remainder().first().copied();
    }

    /// 收尾：产出定长 `buckets` 条峰值。**只能调用一次**（第二次是显式错误，不是空结果）。
    ///
    /// # Errors
    /// [`MediaError::MalformedPcm`]：一个采样都没解出来（有音频流却零采样）、
    /// 尾部残留半个采样（解码流被截断 —— 静默丢掉它等于悄悄缩短了波形）、或重复收尾。
    pub fn finish(&mut self) -> Result<Vec<PeakBucket>, MediaError> {
        if self.finished {
            return Err(MediaError::MalformedPcm {
                detail: "同一个聚合器被收尾了两次（第二次只会拿到空结果，因此这里明确拒绝）"
                    .to_string(),
            });
        }
        if let Some(_stray) = self.tail {
            return Err(MediaError::MalformedPcm {
                detail: format!(
                    "解码流长度不是 {} 的整数倍（尾部残留 1 字节）⇒ 解码被截断，本次波形不可信",
                    SAMPLE_BYTES
                ),
            });
        }
        if self.samples == 0 {
            return Err(MediaError::MalformedPcm {
                detail: "有音频流却没有解出任何采样（0 字节 PCM）—— 不把它当成『静音』".to_string(),
            });
        }
        self.finished = true;
        let buckets = std::mem::take(&mut self.mins)
            .into_iter()
            .zip(std::mem::take(&mut self.maxs))
            // 空桶（该时间段里没有采样）= 0/0。这是**正确值**而不是假数据：
            // 这一段时间里确实没有样本，包络就是零。
            .map(|(min, max)| {
                if min > max {
                    PeakBucket {
                        min_q15: 0,
                        max_q15: 0,
                    }
                } else {
                    PeakBucket {
                        min_q15: min,
                        max_q15: max,
                    }
                }
            })
            .collect();
        Ok(buckets)
    }

    /// 记一个采样进它的桶。
    fn push_sample(&mut self, sample: i16) {
        let bucket = bucket_of_sample(self.samples, self.sample_rate, self.span_us, self.buckets);
        let index = usize::try_from(bucket).unwrap_or(0);
        if let (Some(min), Some(max)) = (self.mins.get_mut(index), self.maxs.get_mut(index)) {
            *min = (*min).min(sample);
            *max = (*max).max(sample);
        }
        self.samples = self.samples.saturating_add(1);
    }

    /// 聚合用的时长（构造时给定）。
    #[must_use]
    pub fn duration_us(&self) -> u64 {
        self.duration_us
    }
}

/// 从 PCM（`s16le`、单声道）聚合出 `buckets` 个 `min/max` 峰值。
///
/// **纯函数、无浮点、无 IO**：这是"聚合规则"的唯一实现，真实解码路径也走它（分块喂入）。
///
/// # Errors
/// [`MediaError::InvalidMediaRequest`]（桶数/采样率/时长为 0）、
/// [`MediaError::MalformedPcm`]（空 PCM、尾部半个采样）。
pub fn peaks_from_pcm(
    pcm: &[u8],
    sample_rate: u32,
    buckets: u32,
    duration_us: u64,
) -> Result<Vec<PeakBucket>, MediaError> {
    let mut accumulator = WaveformAccumulator::new(sample_rate, buckets, duration_us)?;
    accumulator.feed(pcm);
    accumulator.finish()
}

/// 波形解码的 argv：`ffmpeg <全局> <输出选项> -i <输入> <输出>`。
///
/// 三个"全局"选项与代理执行器**共用一份定义**（[`GLOBAL_FFMPEG_OPTIONS`]）：
/// `-v error` 是本模块额外要的（波形走管道，正常运行时 stderr 不该有噪声）。
///
/// **顺序是结构性保证的**（B-54 的教训：把输出选项放在 `-i` 之前，ffmpeg 会直接拒绝，
/// 而那正是"计划从未被执行过"才会漏掉的错误）：
/// 全局选项 → `-i <输入>` → 输出选项 → 输出目标 `-`（stdout）。
///
/// 输出选项的含义：`-vn` 丢掉视频；`-ac 1` 混成单声道（包络不需要声道维度）；
/// `-ar <rate>` **固定**解码采样率；`-f s16le -acodec pcm_s16le` 定点裸流；
/// `-` 是输出目标（管道）。
#[must_use]
pub fn pcm_argv(ffmpeg: &Path, input: &Path, sample_rate: u32) -> Vec<OsString> {
    let mut argv: Vec<OsString> = Vec::with_capacity(GLOBAL_FFMPEG_OPTIONS.len() + 15);
    argv.push(ffmpeg.as_os_str().to_os_string());
    for option in GLOBAL_FFMPEG_OPTIONS {
        argv.push(OsString::from(option));
    }
    argv.push(OsString::from("-v"));
    argv.push(OsString::from("error"));
    argv.push(OsString::from("-i"));
    argv.push(input.as_os_str().to_os_string());
    for option in ["-vn", "-ac", "1", "-ar"] {
        argv.push(OsString::from(option));
    }
    // 采样率紧跟 `-ar`：顺序由这里保证，不由调用点保证。
    argv.push(OsString::from(sample_rate.to_string()));
    for option in ["-f", "s16le", "-acodec", "pcm_s16le", "-"] {
        argv.push(OsString::from(option));
    }
    argv
}

/// 波形缓存键的规范化文本（**它是缓存路径的唯一来源**）。
///
/// 四个分量缺一不可：`asset_id`（内容身份）、`buckets`（画多细）、
/// `sample_rate`（解码口径）、[`PEAKS_FORMAT_VERSION`]（聚合规则版本）。
#[must_use]
pub fn peaks_cache_key(asset_id: &str, buckets: u32, sample_rate: u32) -> String {
    format!("draftlink-waveform-v{PEAKS_FORMAT_VERSION}|{asset_id}|{buckets}|{sample_rate}")
}

/// 波形缓存的**相对路径**（相对缓存根）：确定、可移植、不含绝对路径。
///
/// 文件名用缓存键的**完整** sha256（不是截断）：截断会带来"命中别人的波形"的可能，
/// 而那种错误是完全静默的 —— 用户看到一条属于别的素材的包络，没有任何提示。
#[must_use]
pub fn peaks_cache_relative_path(asset_id: &str, buckets: u32, sample_rate: u32) -> String {
    let key = peaks_cache_key(asset_id, buckets, sample_rate);
    format!(
        "{PEAKS_CACHE_DIR}/{}/{}{PEAKS_CACHE_SUFFIX}",
        asset_id_to_path_component(asset_id),
        sha256_hex(key.as_bytes())
    )
}

/// 真实实现：用 ffmpeg 解码 + 内容寻址缓存。
///
/// 没有缓存根（[`Self::uncached`]）时每次都真的解码 —— 判据与非交互场景用它。
#[derive(Clone, Debug)]
pub struct FfmpegPeakExtractor {
    cache_root: Option<PathBuf>,
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    sample_rate: u32,
}

impl FfmpegPeakExtractor {
    /// 带缓存根（ffmpeg / ffprobe 走环境变量或 PATH）。
    #[must_use]
    pub fn new(cache_root: impl Into<PathBuf>) -> Self {
        Self::with_tools(
            Some(cache_root.into()),
            PathBuf::from(ffmpeg_binary()),
            PathBuf::from(ffprobe_binary()),
        )
    }

    /// 不带缓存（每次都真的解码）。
    #[must_use]
    pub fn uncached() -> Self {
        Self::with_tools(
            None,
            PathBuf::from(ffmpeg_binary()),
            PathBuf::from(ffprobe_binary()),
        )
    }

    /// 显式指定两个工具与缓存根（判据用它注入"不存在的 ffmpeg"来验降级可见）。
    #[must_use]
    pub fn with_tools(
        cache_root: Option<PathBuf>,
        ffmpeg: impl Into<PathBuf>,
        ffprobe: impl Into<PathBuf>,
    ) -> Self {
        Self {
            cache_root,
            ffmpeg: ffmpeg.into(),
            ffprobe: ffprobe.into(),
            sample_rate: DECODE_SAMPLE_RATE,
        }
    }

    /// 换一个解码采样率（默认 [`DECODE_SAMPLE_RATE`]；换它会让缓存键不同）。
    #[must_use]
    pub fn with_sample_rate(mut self, sample_rate: u32) -> Self {
        self.sample_rate = sample_rate;
        self
    }

    /// 缓存根（无缓存时为 `None`）。
    #[must_use]
    pub fn cache_root(&self) -> Option<&Path> {
        self.cache_root.as_deref()
    }

    /// 本次实际使用的 ffmpeg。
    #[must_use]
    pub fn ffmpeg(&self) -> &Path {
        &self.ffmpeg
    }

    /// 解码采样率。
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// 缓存的绝对路径（无缓存根时返回 `None`）。
    #[must_use]
    pub fn cache_path(&self, asset_id: &str, buckets: u32) -> Option<PathBuf> {
        self.cache_root.as_ref().map(|root| {
            root.join(peaks_cache_relative_path(
                asset_id,
                buckets,
                self.sample_rate,
            ))
        })
    }

    /// 提取峰值，并报告**是否命中缓存**。
    ///
    /// 顺序是刻意的：**先查缓存、再看素材**。于是"缓存命中"完全不碰源文件 ——
    /// 素材被移走/断网时波形照旧出得来；判据也用"删掉源文件再取一次"来证明没有偷偷重解码。
    ///
    /// # Errors
    /// - [`MediaError::InvalidMediaRequest`]：桶数为 0、或素材时长未知（桶边界要时长）；
    /// - [`MediaError::FfprobeUnavailable`] / [`MediaError::FfprobeFailed`]：探测失败；
    /// - [`MediaError::NoAudioStream`]：素材没有音频流（**不是**静音）；
    /// - [`MediaError::FfmpegUnavailable`]：没有可用的 ffmpeg（显式失败，不静默跳过）；
    /// - [`MediaError::FfmpegFailed`]：ffmpeg 非零退出（stderr 截断带回）；
    /// - [`MediaError::MalformedPcm`]：解出的 PCM 形状不合法；
    /// - [`MediaError::Serialization`] / [`MediaError::Io`]：缓存读写失败。
    pub fn extract_peaks_cached(
        &self,
        asset_id: &str,
        asset_path: &Path,
        buckets: u32,
    ) -> Result<(AudioPeaks, bool), MediaError> {
        if buckets == 0 {
            return Err(MediaError::InvalidMediaRequest {
                detail: "波形桶数必须是正整数".to_string(),
            });
        }
        if let Some(path) = self.cache_path(asset_id, buckets) {
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    // 坏缓存**不许**被当成"没缓存"：那会让"缓存格式坏了"伪装成"每次重算"，
                    // 而重算又会把它覆盖掉 —— 现场证据就此消失（与 `ProxyIndex` 同一条纪律）。
                    let peaks: AudioPeaks =
                        serde_json::from_str(&text).map_err(|err| MediaError::Serialization {
                            detail: format!("波形缓存解析失败（{}）：{err}", path.display()),
                        })?;
                    return Ok((peaks, true));
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(MediaError::Io { path, source }),
            }
        }

        // 时长与"有没有音频流"都来自探测：前者是桶边界的依据，后者决定"零线"能不能出现。
        let probed = probe_with(&self.ffprobe, asset_path)?;
        if probed.audio.is_none() {
            return Err(MediaError::NoAudioStream {
                path: asset_path.to_path_buf(),
            });
        }
        let duration_us = duration_us_of(&probed).ok_or_else(|| MediaError::InvalidMediaRequest {
            detail: format!(
                "素材时长未知（探测结果里没有可用时长）：{}。波形桶边界按时间定义，没有时长只能猜（WS3-02）",
                asset_path.display()
            ),
        })?;

        let peaks = self.decode_peaks(asset_id, asset_path, buckets, duration_us)?;
        if let Some(path) = self.cache_path(asset_id, buckets) {
            self.write_cache(&path, &peaks)?;
        }
        Ok((peaks, false))
    }

    /// 真的解码一次（不查缓存、不写缓存）。
    fn decode_peaks(
        &self,
        asset_id: &str,
        asset_path: &Path,
        buckets: u32,
        duration_us: u64,
    ) -> Result<AudioPeaks, MediaError> {
        let mut accumulator = WaveformAccumulator::new(self.sample_rate, buckets, duration_us)?;
        self.decode_into(&mut accumulator, asset_path)?;
        Ok(AudioPeaks {
            asset_id: asset_id.to_string(),
            sample_rate: self.sample_rate,
            requested_buckets: buckets,
            duration_us,
            buckets: accumulator.finish()?,
        })
    }

    /// 起 ffmpeg，**流式**喂进聚合器（不把整段 PCM 留在内存里：一小时的 48k 单声道
    /// `s16le` 是 345 MB，而波形只需要每个桶的极值）。
    ///
    /// stderr 由**另一条线程**排空：管道缓冲区满会让子进程阻塞，而我们正在读 stdout，
    /// 于是两边互等 —— 那是"看起来卡住、没有任何错误"的形态（与 B-38 同一族的教训：
    /// 不要把 IO 等待放进必须成对推进的结构里）。
    fn decode_into(
        &self,
        accumulator: &mut WaveformAccumulator,
        asset_path: &Path,
    ) -> Result<(), MediaError> {
        let argv = pcm_argv(&self.ffmpeg, asset_path, self.sample_rate);
        let Some((program, args)) = argv.split_first() else {
            return Err(MediaError::FfmpegUnavailable {
                hint: "波形解码没有给出任何 ffmpeg 参数".to_string(),
                env: FFMPEG_ENV,
            });
        };
        let mut child = match Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(MediaError::FfmpegUnavailable {
                    hint: format!(
                        "PATH 与 {FFMPEG_ENV} 里都没有找到 `{}`",
                        self.ffmpeg.display()
                    ),
                    env: FFMPEG_ENV,
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(MediaError::FfmpegUnavailable {
                    hint: format!("`{}` 存在但没有执行权限", self.ffmpeg.display()),
                    env: FFMPEG_ENV,
                });
            }
            Err(source) => {
                return Err(MediaError::Io {
                    path: self.ffmpeg.clone(),
                    source,
                });
            }
        };

        let stderr_handle = child.stderr.take().map(|mut stderr| {
            std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let _ = stderr.read_to_end(&mut buffer);
                buffer
            })
        });

        let mut buffer = vec![0u8; READ_CHUNK_BYTES];
        if let Some(mut stdout) = child.stdout.take() {
            loop {
                match stdout.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => match buffer.get(..read) {
                        Some(chunk) => accumulator.feed(chunk),
                        None => break,
                    },
                    Err(source) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(MediaError::Io {
                            path: asset_path.to_path_buf(),
                            source,
                        });
                    }
                }
            }
        }

        let status = child.wait().map_err(|source| MediaError::Io {
            path: self.ffmpeg.clone(),
            source,
        })?;
        let stderr = stderr_handle
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        if !status.success() {
            return Err(MediaError::FfmpegFailed {
                code: status.code().unwrap_or(-1),
                stderr: truncate(&String::from_utf8_lossy(&stderr)),
            });
        }
        Ok(())
    }

    /// 原子写缓存（先写 `.partial` 再改名：读者永远看不到半截 JSON）。
    fn write_cache(&self, path: &Path, peaks: &AudioPeaks) -> Result<(), MediaError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| MediaError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let mut text =
            serde_json::to_string_pretty(peaks).map_err(|err| MediaError::Serialization {
                detail: format!("波形序列化失败：{err}"),
            })?;
        text.push('\n');
        let partial = partial_path(path);
        std::fs::write(&partial, text).map_err(|source| MediaError::Io {
            path: partial.clone(),
            source,
        })?;
        std::fs::rename(&partial, path).map_err(|source| MediaError::Io {
            path: path.to_path_buf(),
            source,
        })
    }
}

impl PeakExtractor for FfmpegPeakExtractor {
    fn extract_peaks(
        &self,
        asset_id: &str,
        asset_path: &Path,
        buckets: u32,
    ) -> Result<AudioPeaks, MediaError> {
        self.extract_peaks_cached(asset_id, asset_path, buckets)
            .map(|(peaks, _from_cache)| peaks)
    }
}

/// 便捷函数形式（**不带缓存**，每次都真的解码）。
///
/// # Errors
/// 同 [`FfmpegPeakExtractor::extract_peaks_cached`]。
pub fn extract_audio_peaks(
    asset_id: &str,
    asset_path: &Path,
    buckets: u32,
) -> Result<AudioPeaks, MediaError> {
    FfmpegPeakExtractor::uncached().extract_peaks(asset_id, asset_path, buckets)
}

/// 素材时长（微秒）：整体时长优先，退化到音频流时长。
///
/// **单位边界就在这里**（B-57）：探测结果里的时长是 [`crate::units::Seconds`]（ffprobe 的十进制秒，
/// 如 `"2.000000"`），而本模块与模型其余部分的时间量是**微秒**
/// （`Rational::micros` / `to_micros_floor`）。少了那一步换算，2 秒会变成 2 微秒 ——
/// 桶宽 1 微秒，几乎所有采样都被夹进最后一个桶，前 7 个桶画出来是一条**零线**
/// （看起来正好是"这段没声音"）。
///
/// 第 76 轮起，那一步换算由**类型**强制：`Seconds` 没有 `to_micros_floor`，
/// 所以"把秒当微秒"这种写法**编译不过**（原文见 `known-gaps.md` 第 76 轮的证伪实验）。
///
/// 返回 `None` 表示"探测没给出来"或"给的不是有效时长"（≤ 0）——
/// 调用方必须按未知处理（不猜）。
#[must_use]
pub fn duration_us_of(probed: &crate::probe::MediaProbe) -> Option<u64> {
    let seconds = probed
        .duration
        .or_else(|| probed.audio.as_ref().and_then(|audio| audio.duration))?;
    // 秒 → 微秒：`Seconds::to_micros` 是**唯一**的换算处（它内部才乘 `Rational::secs(1)`）。
    // 写成 `seconds.to_micros_floor()`（B-57 的原样）会得到
    // `error[E0599]: no method named to_micros_floor found for struct Seconds` ——
    // 编译器还会提示 `to_micros`。**这就是第 76 轮要的东西：那种错写不出来。**
    let micros = seconds.to_micros()?;
    // "0 秒"与"不知道"是两件事：0 不是有效时长（桶宽会是 0），因此按未知处理。
    if micros <= 0 {
        return None;
    }
    u64::try_from(micros).ok()
}

/// `.partial` 中间件路径（后缀插在最后那个扩展名**之前**，与代理执行器同一规则）。
fn partial_path(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "peaks".to_string());
    match path.extension() {
        Some(ext) => {
            let mut name = stem;
            name.push_str(".partial.");
            name.push_str(&ext.to_string_lossy());
            path.with_file_name(name)
        }
        None => {
            let mut name = stem;
            name.push_str(".partial");
            path.with_file_name(name)
        }
    }
}

/// 截断 stderr（与 `probe.rs` / `proxy_run.rs` 同一个上限：取证要能读，日志不能炸）。
fn truncate(text: &str) -> String {
    const LIMIT: usize = 2000;
    let trimmed = text.trim();
    if trimmed.len() <= LIMIT {
        return trimmed.to_string();
    }
    let mut cut = LIMIT;
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut = cut.saturating_sub(1);
    }
    format!(
        "{}…（已截断 {} 字节）",
        &trimmed[..cut],
        trimmed.len() - cut
    )
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// 把 `i16` 序列编成 `s16le` 字节。
    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect::<Vec<u8>>()
    }

    /// 从 `i16::MIN` 线性升到 `i16::MAX`（跨越整个量程，便于用解析式推期望值）。
    fn ramp(count: usize) -> Vec<i16> {
        let span = i32::from(i16::MAX) - i32::from(i16::MIN);
        (0..count)
            .map(|i| {
                let numerator = i64::from(span) * i64::try_from(i).unwrap();
                let denominator = i64::try_from(count.saturating_sub(1).max(1)).unwrap();
                let offset = i32::try_from(numerator / denominator).unwrap_or(0);
                i16::try_from(i32::from(i16::MIN) + offset).unwrap_or(0)
            })
            .collect()
    }

    /// **桶边界是时间的函数**：1 秒 48kHz、4 个桶 ⇒ 每桶 250000 微秒 = 12000 个采样。
    #[test]
    fn bucket_boundaries_are_time_based_and_integral() {
        assert_eq!(bucket_span_us(1_000_000, 4), 250_000);
        // 除不尽时全归最后一个桶（桶数是请求值，不许多一个少一个）。
        assert_eq!(bucket_span_us(1_000_001, 4), 250_000);
        assert_eq!(bucket_span_us(0, 4), 1, "时长为 0 不许除零");

        // 采样 → 桶的映射：前 11999 个采样在桶 0，第 12000 个进桶 1。
        assert_eq!(bucket_of_sample(0, 48_000, 250_000, 4), 0);
        assert_eq!(bucket_of_sample(11_999, 48_000, 250_000, 4), 0);
        assert_eq!(bucket_of_sample(12_000, 48_000, 250_000, 4), 1);
        assert_eq!(bucket_of_sample(47_999, 48_000, 250_000, 4), 3);
        // 超出时长的采样夹进最后一个桶（容器时长读数可能略短于实际解码长度）。
        assert_eq!(bucket_of_sample(1_000_000, 48_000, 250_000, 4), 3);
        assert_eq!(bucket_of_sample(0, 48_000, 250_000, 1), 0, "单桶时恒为 0");
    }

    /// **解析式期望值**：斜坡信号下，每个桶的 min/max 必须等于该桶首尾采样的值。
    ///
    /// 期望值是**独立推**出来的（"第 k 桶头 = MIN + span*k*桶内采样数/总数"），
    /// 不是从实现倒推的。
    #[test]
    fn a_ramp_produces_exactly_the_analytically_expected_envelope() {
        let count = 48_000usize; // 1 秒 @ 48kHz
        let samples = ramp(count);
        let peaks = peaks_from_pcm(&pcm(&samples), 48_000, 4, 1_000_000).unwrap();
        assert_eq!(peaks.len(), 4, "桶数必须恰好等于请求值");
        let per_bucket = count / 4;
        for (index, bucket) in peaks.iter().enumerate() {
            let first = samples.get(index * per_bucket).copied().unwrap();
            let last = samples.get((index + 1) * per_bucket - 1).copied().unwrap();
            assert_eq!(bucket.min_q15, first, "第 {index} 桶的下界必须是桶内首采样");
            assert_eq!(bucket.max_q15, last, "第 {index} 桶的上界必须是桶内末采样");
        }
        assert_eq!(peaks.first().unwrap().min_q15, i16::MIN);
        assert_eq!(peaks.last().unwrap().max_q15, i16::MAX);
    }

    /// 静音是一条约等于 0 的线；**空桶**（该段时间里没有采样）也必须是 0/0 而不是极端值。
    #[test]
    fn silence_is_a_zero_line_and_buckets_without_samples_are_zero() {
        let samples = vec![0i16; 48_000];
        let peaks = peaks_from_pcm(&pcm(&samples), 48_000, 8, 1_000_000).unwrap();
        assert!(peaks.iter().all(|b| b.min_q15 == 0 && b.max_q15 == 0));
        assert_eq!(peaks.len(), 8);

        // 只有 1000 个采样（≈20.8ms）却要 8 个桶：前 7 个桶大概率空着，
        // 但**不许**出现 i16::MAX/i16::MIN 这种"未初始化"的痕迹。
        let short = vec![1000i16; 1000];
        let peaks = peaks_from_pcm(&pcm(&short), 48_000, 8, 1_000_000).unwrap();
        assert_eq!(peaks.len(), 8);
        for bucket in &peaks {
            assert!(
                bucket.min_q15 <= bucket.max_q15,
                "空桶/有样桶都必须满足 min ≤ max：{bucket:?}"
            );
            assert!(
                bucket.min_q15 != i16::MAX && bucket.max_q15 != i16::MIN,
                "未初始化的累加器不该泄漏到结果里：{bucket:?}"
            );
        }
        let non_zero = peaks
            .iter()
            .filter(|b| b.max_q15 == 1000 && b.min_q15 == 1000)
            .count();
        assert_eq!(non_zero, 1, "全部采样都在第一个桶里：{peaks:?}");
    }

    /// **流式形状的判据**：尾部半个采样必须被携带，不许丢掉，也不许被算成一个采样。
    #[test]
    fn a_split_sample_is_carried_across_chunks_instead_of_dropped() {
        let samples = vec![100i16, -200, 300, -400];
        let bytes = pcm(&samples);
        let mut accumulator = WaveformAccumulator::new(48_000, 1, 1_000_000).unwrap();
        accumulator.feed(&bytes);
        assert_eq!(accumulator.samples(), 4);
        let peaks = accumulator.finish().unwrap();
        assert_eq!(peaks.first().unwrap().min_q15, -400);
        assert_eq!(peaks.first().unwrap().max_q15, 300);

        // 解码流被截断（残留 1 字节）必须**站出来说**，而不是悄悄少一个采样。
        let mut truncated = WaveformAccumulator::new(48_000, 1, 1_000_000).unwrap();
        truncated.feed(&bytes);
        truncated.feed(&[7u8]);
        let err = truncated.finish().expect_err("尾部半个采样必须报错");
        assert!(matches!(err, MediaError::MalformedPcm { .. }), "{err:?}");

        // 一个采样都没有 ⇒ 也是显式错误（不返回零线冒充静音）。
        let mut empty = WaveformAccumulator::new(48_000, 4, 1_000_000).unwrap();
        let err = empty.finish().expect_err("零采样必须报错");
        assert!(matches!(err, MediaError::MalformedPcm { .. }), "{err:?}");
        // 重复收尾：第二次只会拿到空结果 ⇒ 明确拒绝（而不是悄悄返回空波形）。
        let mut once = WaveformAccumulator::new(48_000, 2, 1_000_000).unwrap();
        once.feed(&pcm(&[1, 2, 3, 4]));
        assert!(once.finish().is_ok());
        assert!(matches!(
            once.finish(),
            Err(MediaError::MalformedPcm { .. })
        ));
    }

    /// 时长为 0 / 桶数为 0 / 采样率为 0：**显式拒绝**，不猜默认值。
    #[test]
    fn degenerate_requests_are_refused_instead_of_guessed() {
        assert!(matches!(
            WaveformAccumulator::new(48_000, 0, 1_000_000),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        assert!(matches!(
            WaveformAccumulator::new(48_000, 4, 0),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        assert!(matches!(
            WaveformAccumulator::new(0, 4, 1_000_000),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        assert!(matches!(
            peaks_from_pcm(&[0, 0], 48_000, 0, 1_000_000),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
    }

    /// 解码 argv：**顺序由这个函数保证**（B-54 的教训）。
    #[test]
    fn the_decode_argv_puts_output_options_after_the_input() {
        let argv = pcm_argv(Path::new("ffmpeg"), Path::new("D:/media/a.mp4"), 48_000);
        let text: Vec<String> = argv
            .iter()
            .map(|part| part.to_string_lossy().into_owned())
            .collect();
        assert_eq!(text.first().map(String::as_str), Some("ffmpeg"));
        let input = text.iter().position(|p| p == "-i").expect("必须有 -i");
        assert_eq!(
            text.get(input + 1).map(String::as_str),
            Some("D:/media/a.mp4")
        );
        assert!(text.iter().any(|p| p == "48000"), "必须显式给出采样率");
        let format = text.iter().position(|p| p == "-f").expect("-f 必须在");
        assert!(input < format, "-i 必须排在输出选项之前：{text:?}");
        // `-vn` / `-ac` 都是**输出**选项，放在 `-i` 之前会被 ffmpeg 直接拒绝。
        for option in ["-vn", "-ac", "-ar", "-f", "-acodec"] {
            let position = text.iter().position(|p| p == option).expect(option);
            assert!(position > input, "{option} 必须排在 -i 之后：{text:?}");
        }
        assert_eq!(
            text.last().map(String::as_str),
            Some("-"),
            "输出目标是 stdout"
        );
        // 全局选项（含共用定义）必须全在 `-i` 之前。
        for option in GLOBAL_FFMPEG_OPTIONS {
            let position = text.iter().position(|p| p == option).expect(option);
            assert!(
                position < input,
                "全局选项 {option} 必须排在 -i 之前：{text:?}"
            );
        }
        // 同一份输入 + 同一采样率 ⇒ 逐字节相同的 argv（缓存与判据都依赖它）。
        assert_eq!(
            pcm_argv(Path::new("ffmpeg"), Path::new("D:/media/a.mp4"), 48_000),
            argv
        );
    }

    /// **单位边界判据**（B-57 / G-75）：探测结果的时长是**秒**，桶边界要的是**微秒**。
    ///
    /// 少了那一步换算，2 秒会变成 2 微秒 ⇒ 桶宽 1 微秒 ⇒ 前 7 个桶全是零线
    /// （看起来正好是"这段没声音"）。第 76 轮起这一步由**类型**保证：
    /// `Seconds` 没有 `to_micros_floor`，因此"把秒当微秒"**编译不过** ——
    /// 而这条判据守住的是**能写出来的那一半**：换算结果必须对。
    #[test]
    fn the_probed_duration_is_converted_from_seconds_to_micros() {
        use crate::probe::{AudioStreamInfo, MediaProbe};
        use crate::units::Seconds;
        use draftlink_model::Rational;

        let mut probed = MediaProbe {
            asset_path: PathBuf::from("D:/media/a.wav"),
            ffprobe: PathBuf::from("ffprobe"),
            format_name: Some("wav".to_string()),
            // ffprobe 给的是十进制**秒**：`12.345000` ⇒ `12345/1000`。
            duration: Some(Seconds::seconds_value(
                Rational::new(12_345, 1_000).unwrap(),
            )),
            bit_rate: None,
            video: None,
            audio: None,
        };
        assert_eq!(
            duration_us_of(&probed),
            Some(12_345_000),
            "12.345 秒必须是 12345000 微秒，而不是 12"
        );

        // 整体时长缺失时退化到音频流时长（**同一个单位**：也是"十进制秒"解析出来的裸秒数）。
        probed.duration = None;
        probed.audio = Some(AudioStreamInfo {
            index: 0,
            codec_name: Some("pcm_s16le".to_string()),
            sample_rate: Some(48_000),
            channels: Some(1),
            duration: Some(Seconds::seconds_value(Rational::new(2, 1).unwrap())),
        });
        assert_eq!(duration_us_of(&probed), Some(2_000_000));

        // **陷阱本身仍然要钉住**（G-75）：`Rational::secs(2)` 与"2 秒"是**两个不相等的数**
        // （前者是"2 秒在微秒单位下的数值"，2000000）。因此才有了 `Seconds` 这个类型：
        // 单位不明的 `Rational` 一旦流进这里，两个数之间只差一次乘除，而且**不报错**。
        assert_eq!(Rational::secs(2).to_micros_floor(), 2_000_000);
        assert_ne!(
            Rational::secs(2),
            Rational::new(2, 1).unwrap(),
            "秒的两种表示**不相等** —— 这正是必须把单位写进类型（而不是注释）的理由"
        );

        // 时长真的不知道时返回 None（调用方必须按未知处理，不许猜一个默认值）。
        probed.audio = None;
        assert_eq!(duration_us_of(&probed), None);
        probed.duration = Some(Seconds::ZERO);
        assert_eq!(duration_us_of(&probed), None, "0 秒不是有效时长");
        // 负时长（损坏的元数据）也不是有效时长。
        probed.duration = Some(Seconds::seconds_value(Rational::new(-1, 1).unwrap()));
        assert_eq!(duration_us_of(&probed), None, "负时长不是有效时长");
    }

    /// 缓存键：四个分量都在里面，路径不含绝对路径、不含目录穿越。
    #[test]
    fn the_cache_key_covers_every_dimension_and_the_path_is_safe() {
        let base = peaks_cache_key("asset-1", 800, 48_000);
        assert_ne!(base, peaks_cache_key("asset-2", 800, 48_000));
        assert_ne!(base, peaks_cache_key("asset-1", 801, 48_000));
        assert_ne!(base, peaks_cache_key("asset-1", 800, 44_100));
        assert!(base.contains(&format!("v{PEAKS_FORMAT_VERSION}")), "{base}");

        let path = peaks_cache_relative_path("sha256:aa/../bb", 800, 48_000);
        assert!(path.starts_with("waveform/"), "{path}");
        assert!(!path.contains(':'), "Windows 文件名不许有冒号：{path}");
        assert!(path.ends_with(PEAKS_CACHE_SUFFIX), "{path}");
        // **目录段不许是路径语义**（`.`/`..` 会让产物落到别的目录里）—— B-55。
        let segments: Vec<&str> = path.split('/').collect();
        assert_eq!(
            segments.len(),
            3,
            "形状必须是 waveform/<素材>/<文件>：{path}"
        );
        assert_ne!(segments[1], ".", "{path}");
        assert_ne!(segments[1], "..", "{path}");
        assert!(!segments[1].is_empty(), "{path}");
        assert!(
            !segments[1].ends_with('.'),
            "Windows 会静默吃掉结尾的点 ⇒ 两个素材会撞进同一个目录：{path}"
        );
        let hostile = peaks_cache_relative_path("..", 800, 48_000);
        let hostile_segments: Vec<&str> = hostile.split('/').collect();
        assert_ne!(
            hostile_segments[1], "..",
            "对抗性 asset_id 不许上跳目录：{hostile}"
        );
        assert_eq!(hostile_segments[1], "_", "{hostile}");
        // 文件名是**完整** sha256（截断会静默命中别人的波形）。
        let stem = path
            .trim_start_matches("waveform/")
            .split('/')
            .nth(1)
            .unwrap()
            .trim_end_matches(PEAKS_CACHE_SUFFIX);
        assert_eq!(stem.len(), 64, "缓存文件名必须是完整 sha256：{path}");
        // 同一请求两次 ⇒ 同一路径（缓存的全部意义）。
        assert_eq!(
            peaks_cache_relative_path("asset-1", 800, 48_000),
            peaks_cache_relative_path("asset-1", 800, 48_000)
        );
    }

    /// **L2 属性**：分块喂入与一次性喂入必须逐桶相同，且桶的记账恒等式成立。
    ///
    /// 这条性质不吃环境（没有 ffmpeg 也在跑），守的是"流式解码路径与纯函数是同一条规则"。
    mod accumulation_properties {
        use super::super::*;
        use proptest::prelude::*;

        fn samples() -> impl Strategy<Value = Vec<i16>> {
            (
                1usize..6_000,
                proptest::collection::vec(any::<i16>(), 1..6_000),
            )
                .prop_map(|(count, mut values)| {
                    values.truncate(count);
                    if values.len() < 2 {
                        // **至少两个采样**：只有一个元素时 `first_mut` 与 `last_mut` 是同一个位置，
                        // MIN 会被 MAX 覆盖 ⇒ 输入里其实只有一侧极值，恒等式又回到那个坑里。
                        values = vec![i16::MIN, i16::MAX];
                    }
                    // **极值必须总是掺进去**（B-58，判据侧缺陷）：后面的记账恒等式
                    // （"全局极值一定落在某个桶里"）只在"采样不全是同一侧"时成立 ——
                    // 否则**空桶**的 0 会盖过全局极值，判据会去指责一段正确的实现。
                    // 让极值出现在输入里，恒等式就与"有没有空桶"无关。
                    if let Some(first) = values.first_mut() {
                        *first = i16::MIN;
                    }
                    if let Some(last) = values.last_mut() {
                        *last = i16::MAX;
                    }
                    values
                })
        }

        proptest! {
            #[test]
            fn chunking_never_changes_the_peaks(
                values in samples(),
                buckets in 1u32..64,
                chunk in 1usize..7,
            ) {
                let duration_us = 1_000_000u64;
                let pcm: Vec<u8> = values.iter().flat_map(|s| s.to_le_bytes()).collect();
                let reference = peaks_from_pcm(&pcm, 48_000, buckets, duration_us).unwrap();

                // 用**互质于 2 的块长**切（奇数块长会让块边界频繁落在采样中间）。
                let mut accumulator = WaveformAccumulator::new(48_000, buckets, duration_us).unwrap();
                for piece in pcm.chunks(chunk) {
                    accumulator.feed(piece);
                }
                prop_assert_eq!(accumulator.samples(), values.len() as u64);
                let streamed = accumulator.finish().unwrap();
                prop_assert_eq!(streamed.clone(), reference.clone(), "分块不得改变峰值");

                // 桶数恒等于请求值；每条都满足 min ≤ max。
                prop_assert_eq!(streamed.len(), buckets as usize);
                for bucket in &streamed {
                    prop_assert!(bucket.min_q15 <= bucket.max_q15, "{:?}", bucket);
                }

                // **记账恒等式**：全局最小值与最大值必须落在某个桶里（一个采样都不许丢）。
                let global_min = values.iter().copied().min().unwrap();
                let global_max = values.iter().copied().max().unwrap();
                prop_assert_eq!(streamed.iter().map(|b| b.min_q15).min().unwrap(), global_min);
                prop_assert_eq!(streamed.iter().map(|b| b.max_q15).max().unwrap(), global_max);

                // 时间单调：采样序号越大，桶号不得回退（包络不能"倒着画"）。
                let span = bucket_span_us(duration_us, buckets);
                let mut previous = 0u32;
                for index in 0..values.len() as u64 {
                    let current = bucket_of_sample(index, 48_000, span, buckets);
                    prop_assert!(current >= previous, "桶号必须单调不减：{} < {}", current, previous);
                    previous = current;
                }
            }
        }
    }
}
