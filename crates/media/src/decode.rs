//! **按播放计划驱动解码**（WS3-03 的解码半边；`known-gaps.md` 的 **G-76 ①**）。
//!
//! 输入是内核算出来的 [`FramePlan`]（"这一时刻有哪些层、每层对应素材里的哪一刻"），
//! 输出是**真的像素**：`RGB24`、尺寸恰好等于工程规格。中间做三件事：
//!
//! 1. **本地优先的素材解析**（[`CacheFirstResolver`]）：先看内容寻址的**代理**（小、快、已按工程
//!    规格统一），没有代理再退到**原始素材**，两者都没有就**显式失败**（[`MediaError::AssetUnresolved`]）。
//!    "本地解码优先"这条要求因此不是一句口号 —— 每一层都记着它走的是哪条路（[`ResolveVia`]）。
//! 2. **有界帧缓存**（[`FrameCache`]）：按**字节**限容，淘汰顺序确定（最久未取用，平局按键决胜）。
//!    命中**完全不碰素材文件**（缓存键是内容哈希 + 微秒位置），因此移动过素材目录、断网的现场，
//!    已经把帧放进缓存的那些位置**照旧出得来**。
//! 3. **解码提前量**（[`LayerDecoder::prewarm_plans`]）：播放头前进时，先把**将来**几帧解码好。
//!    这是"60fps"在解码侧的全部秘密：稳定播放不是因为解码变快了，而是因为
//!    **显示那一刻要的帧早就解好了**。判据因此是**命中率会计等式**（见 [`DecodeStats`]），
//!    不是墙钟：
//!
//!    | 场景 | `decodes` | 显示路径的 `misses` |
//!    |---|---|---|
//!    | 无提前量 | == 显示请求数 | == 显示请求数（每一帧都在显示时现解） |
//!    | 提前 1 帧（容量够） | == **不同**帧数 | **1**（只有第一帧） |
//!
//!    也就是说：**同一个"总解码量"下，提前量把"显示时现解"变成了"提前解好"** ——
//!    前者会掉帧，后者不会。
//!
//! # 取哪一帧：**这一刻属于哪一帧**（不是"离哪一帧最近"）
//!
//! 显示语义只有一条：某一时刻 `t` 屏幕上那一帧是**包含 `t` 的那一帧**，即
//! `帧号 = floor(t ÷ 1e6 × 帧率)`（[`frame_index_at`]）—— 与模型已经写死的
//! `Rational::to_frames_floor` 是**同一条式子**。媒体层不许另立一套。
//!
//! 这条式子必须由**精确有理数**算一遍，而不能拿微秒下取整后的值再算：
//! 29.97fps 第 1 帧的起点是 `100100/3 = 33366.67` 微秒，下取整成 `33366` 之后
//! `floor(33366 × 30000 ÷ 1e9) = 0` —— **落回上一帧**。因此帧号随请求一起传递
//! （[`FrameRequest::frame_index`]），而不是让每个解码器各自从微秒倒推。
//!
//! # 一次真实的取帧语义缺陷（B-66，已修）
//!
//! 修之前这里是"把请求时刻直接交给 `ffmpeg -ss`"。`-ss` 的语义是
//! **"把目标时刻对齐到最近的流时间刻度，然后取第一个 pts ≥ 它的帧"** —— 于是请求
//! 只要**落在某帧区间内部**（不是恰好落在帧起点上），拿到的就是**下一帧**。
//! 实测（30fps 素材，帧 9 的区间是 `[300000, 333333)` 微秒）：
//!
//! | 请求时刻（微秒） | 这一时刻属于第几帧 | `-ss` 实际给出的帧 |
//! |---|---|---|
//! | 300000（恰好帧起点） | 9 | 9 ✅ |
//! | **310000**（区间内） | **9** | **10** ❌ 下一帧 |
//! | 316666 / 320000 / 333332 | 9 | 10 ❌ |
//! | 999999 | 29 | 30 ❌ |
//! | 1000000（恰好帧起点） | 30 | 30 ✅ |
//! | 3966666 | 118 | 119 ❌ |
//!
//! 也就是说：**60fps 工程播放 30fps 素材时，凡奇数帧都取到了下一帧**
//! （偶数帧的源时刻恰好落在 30fps 的帧起点上）。上一轮的判据没发现它，因为那些判据
//! 用的位置恰好全是帧起点（第 6 帧、第 48 帧）—— 与 **B-61** 同族：
//! **判据看起来在判边界，实际只喂了最不容易出错的那几个点**。
//!
//! 现在的做法：请求先把时刻换算成**帧号**与**该帧起点**（[`frame_index_at`] /
//! [`frame_time_of_index`]），`-ss` 拿到的永远是帧起点 ⇒ 取到的永远是**包含该时刻的那一帧**。
//!
//! # 诚实边界（写给下一个改这里的人）
//!
//! - 本模块**每帧起一次 ffmpeg**（按需解码）。它正确、确定、可判，但**吞吐**不是播放级的：
//!   一帧一次进程启动，实测在几十毫秒量级（见 L4 判据）。播放级的吞吐在
//!   [`crate::resident`]（**常驻解码器**，B2/IT11 落地）：同一个素材一个长驻进程、
//!   顺序读帧、回看走环形缓冲、随机跳转才重启进程。两者**逐字节等价**，有真链路判据钉住；
//! - **代理与原素材必须同一时间轴**：`source_time` 直接送给代理解码，前提是代理是**整段**转码
//!   （`proxy_plan` 就是这么产出的）。这条前提有判据（真实 ffprobe 比时长），因为一旦将来的
//!   代理改成"只转某段"，位置就会**静默错位**；
//! - 本模块**不合成、不上屏**（多轨叠加、缩放、色彩、GPU）—— 同样登记在 G-76。

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use draftlink_model::{FramePlan, Rational};
use serde::{Deserialize, Serialize};

use crate::error::MediaError;
use crate::proxy_plan::GLOBAL_FFMPEG_OPTIONS;
use crate::proxy_run::{ffmpeg_binary, ProxyIndex, FFMPEG_ENV};
use crate::thumbnail::micros_to_timestamp;

/// 一层素材**实际**从哪来。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolveVia {
    /// 内容寻址的代理产物（本地优先的那一份）。
    Proxy,
    /// 原始素材（没有代理时的退路）。
    Original,
    /// **远端素材的本地缓存文件**（WS3-04：按范围取回、攒在本地稀疏文件里，
    /// 解码器读的仍然是文件 —— 见 [`crate::remote`]）。
    Remote,
}

/// 解析结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedAsset {
    /// 素材 id。
    pub asset_id: String,
    /// 本地文件路径。
    pub path: PathBuf,
    /// 走的是哪条路（取证与判据都要看它）。
    pub via: ResolveVia,
}

/// 素材解析器：把 `asset_id` 变成"可以交给解码器的本地文件"。
///
/// 定成 trait 是为了让判据能注入确定性的假解析器（L2 的那些会计等式因此**不依赖 ffmpeg**，
/// 在没有 ffmpeg 的 CI 上照样在跑）。
pub trait AssetResolver {
    /// 解析一个素材。
    ///
    /// # Errors
    /// [`MediaError::AssetUnresolved`]：两条路都没有。
    fn resolve(&self, asset_id: &str) -> Result<ResolvedAsset, MediaError>;
}

/// **本地优先**的解析器：代理缓存 → 原始素材 → 显式失败。
#[derive(Clone, Debug, Default)]
pub struct CacheFirstResolver {
    proxy_root: Option<PathBuf>,
    index: ProxyIndex,
    originals: BTreeMap<String, PathBuf>,
}

impl CacheFirstResolver {
    /// 只用代理缓存（没有原始素材表）。
    #[must_use]
    pub fn from_proxy_cache(root: impl Into<PathBuf>, index: ProxyIndex) -> Self {
        Self {
            proxy_root: Some(root.into()),
            index,
            originals: BTreeMap::new(),
        }
    }

    /// 空解析器（判据从零开始搭时用）。
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// 换一份重链索引。
    #[must_use]
    pub fn with_index(mut self, index: ProxyIndex) -> Self {
        self.index = index;
        self
    }

    /// 登记一条原始素材路径（`asset_id → 文件`）。
    #[must_use]
    pub fn with_original(mut self, asset_id: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        self.originals.insert(asset_id.into(), path.into());
        self
    }

    /// 有代理的素材数。
    #[must_use]
    pub fn proxy_count(&self) -> usize {
        self.index.len()
    }

    /// 代理缓存根。
    #[must_use]
    pub fn proxy_root(&self) -> Option<&Path> {
        self.proxy_root.as_deref()
    }

    /// 代理产物的绝对路径（索引里查不到时为 `None`）。
    #[must_use]
    pub fn proxy_path(&self, asset_id: &str) -> Option<PathBuf> {
        let root = self.proxy_root.as_ref()?;
        let entry = self.index.get(asset_id)?;
        Some(root.join(&entry.relative_path))
    }
}

impl AssetResolver for CacheFirstResolver {
    fn resolve(&self, asset_id: &str) -> Result<ResolvedAsset, MediaError> {
        // ① 代理优先：它是内容寻址的、已按工程规格统一过的那一份。
        if let Some(path) = self.proxy_path(asset_id) {
            // 索引里有、文件却不在 ⇒ 索引与磁盘不一致：**退到原始素材**而不是当作命中
            // （否则会拿着一份不存在的路径去解码，错误信息还会误导成"素材坏了"）。
            if path.is_file() {
                return Ok(ResolvedAsset {
                    asset_id: asset_id.to_string(),
                    path,
                    via: ResolveVia::Proxy,
                });
            }
        }
        // ② 退到原始素材（本地解码优先的第二档）。
        if let Some(path) = self.originals.get(asset_id) {
            if path.is_file() {
                return Ok(ResolvedAsset {
                    asset_id: asset_id.to_string(),
                    path: path.clone(),
                    via: ResolveVia::Original,
                });
            }
        }
        Err(MediaError::AssetUnresolved {
            asset_id: asset_id.to_string(),
        })
    }
}

/// 缓存键：**归一化**后的取帧位置（微秒下取整）+ 尺寸。
///
/// 归一化是刻意的：送给 ffmpeg 的时间码只有微秒分辨率（`HH:MM:SS.ffffff`），
/// 因此"只差亚微秒"的两个请求本来就该命中同一帧。尺寸进键是因为
/// **同一素材在不同预览尺寸下是不同的像素**（缩略图同一套约定）。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FrameKey {
    /// 素材（内容寻址）。
    pub asset_id: String,
    /// 素材内位置（微秒，下取整）。
    pub source_micros: i64,
    /// 目标宽。
    pub width: u32,
    /// 目标高。
    pub height: u32,
}

impl FrameKey {
    /// 从"某素材的某一刻 + 目标尺寸"构造键（位置按微秒下取整）。
    #[must_use]
    pub fn new(
        asset_id: impl Into<String>,
        source_time: Rational,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            asset_id: asset_id.into(),
            source_micros: source_time.to_micros_floor(),
            width,
            height,
        }
    }

    /// 该键这一帧的字节数（`RGB24`）。
    #[must_use]
    pub fn frame_bytes(&self) -> usize {
        let pixels = u64::from(self.width).saturating_mul(u64::from(self.height));
        usize::try_from(pixels.saturating_mul(3)).unwrap_or(usize::MAX)
    }
}

/// **时刻 → 源帧号**：`floor(微秒 ÷ 1e6 × 帧率)`。
///
/// 与模型的 `Rational::to_frames_floor` 是**同一条式子**（这里只是把它包成"媒体层的取帧口径"，
/// 并把两种失败显式化）：负数时刻、溢出。禁止在媒体层另写一套取整规则 ——
/// 模型说"某一时刻属于哪一帧"，解码就必须取那一帧。
///
/// # Errors
/// - [`MediaError::InvalidMediaRequest`]：时刻为负；
/// - [`MediaError::InvalidMediaRequest`]：帧率为 0/负，或换算溢出（**不许回绕**）。
pub fn frame_index_at(rate: Rational, source_time: Rational) -> Result<i64, MediaError> {
    if source_time.num() < 0 {
        return Err(MediaError::InvalidMediaRequest {
            detail: format!("取帧时刻不能是负数：{source_time:?} 微秒"),
        });
    }
    if rate.num() <= 0 {
        return Err(MediaError::InvalidMediaRequest {
            detail: format!("源帧率必须是正的帧/秒，收到 {rate:?}"),
        });
    }
    source_time
        .to_frames_floor(rate)
        .ok_or_else(|| MediaError::InvalidMediaRequest {
            detail: format!("帧号换算溢出：时刻 {source_time:?} 微秒 × 帧率 {rate:?}"),
        })
}

/// **源帧号 → 该帧起点**（微秒，**下取整**）。
///
/// 返回值要送给 `ffmpeg -ss`，也必须落在"该帧自己的区间"里：下取整只会把它往**左**挪
/// 不到 1 微秒，而 `-ss` 把目标对齐到流时间刻度（实数容器通常是 1/15360 秒）后取
/// "第一个 pts ≥ 它"的帧 —— 因此仍然落在同一帧上（有真链路判据逐个位置钉住）。
///
/// # Errors
/// [`MediaError::InvalidMediaRequest`]：帧号为负、帧率非正、或换算溢出。
pub fn frame_time_of_index(rate: Rational, index: i64) -> Result<i64, MediaError> {
    if index < 0 {
        return Err(MediaError::InvalidMediaRequest {
            detail: format!("源帧号不能是负数：{index}"),
        });
    }
    let duration =
        Rational::frame_duration(rate).ok_or_else(|| MediaError::InvalidMediaRequest {
            detail: format!("源帧率不合法，算不出一帧的时长：{rate:?}"),
        })?;
    duration
        .checked_mul(Rational::micros(index))
        .ok_or_else(|| MediaError::InvalidMediaRequest {
            detail: format!("帧起点换算溢出：第 {index} 帧 × 帧率 {rate:?}"),
        })
        .map(|start| start.to_micros_floor())
}

/// **素材 → 源帧率**（单位：帧/秒，与 `Project.frame_rate` 同一约定）。
///
/// 为什么必须有这张表、而且必须由探测结果填：取帧语义（[`frame_index_at`]）的前提是
/// **源帧率是真的**。声明错了，每一帧都会静默错位（"看起来在播放，其实一直差一帧"）。
/// 因此**没有登记帧率的素材不许猜**：解码显式失败（[`MediaError::SourceRateUnknown`]），
/// 这正是 WS3-02 的"未知 ≠ 一致"。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRates {
    rates: BTreeMap<String, Rational>,
}

impl SourceRates {
    /// 空表。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一条（链式）。
    #[must_use]
    pub fn with(mut self, asset_id: impl Into<String>, rate: Rational) -> Self {
        self.rates.insert(asset_id.into(), rate);
        self
    }

    /// 登记一条。
    pub fn set(&mut self, asset_id: impl Into<String>, rate: Rational) {
        self.rates.insert(asset_id.into(), rate);
    }

    /// 查一条。
    #[must_use]
    pub fn get(&self, asset_id: &str) -> Option<Rational> {
        self.rates.get(asset_id).copied()
    }

    /// 查一条，查不到就是错误（调用方不必自己编错误信息）。
    ///
    /// # Errors
    /// [`MediaError::SourceRateUnknown`]。
    pub fn require(&self, asset_id: &str) -> Result<Rational, MediaError> {
        self.get(asset_id)
            .ok_or_else(|| MediaError::SourceRateUnknown {
                asset_id: asset_id.to_string(),
            })
    }

    /// 已登记素材数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.rates.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rates.is_empty()
    }

    /// 从探测结果登记一条：**只认探测给出的帧率**，给不出就显式失败。
    ///
    /// 优先 `r_frame_rate`（名义帧率，逐帧播放按它走），退化到 `avg_frame_rate`。
    ///
    /// # Errors
    /// [`MediaError::SourceRateUnknown`]：探测结果里没有帧率（VFR 素材也可能给不出）。
    pub fn from_probe(
        asset_id: &str,
        probe: &crate::probe::MediaProbe,
    ) -> Result<Self, MediaError> {
        let video = probe.video.as_ref();
        let rate = video
            .and_then(|v| v.frame_rate.or(v.avg_frame_rate))
            .ok_or_else(|| MediaError::SourceRateUnknown {
                asset_id: asset_id.to_string(),
            })?;
        Ok(Self::new().with(asset_id, rate))
    }
}

/// 一次取帧请求：**帧号与帧起点由调用方（[`LayerDecoder`]）算好**，解码器只管取。
///
/// 定成结构体而不是三个参数，是为了让"缓存键（请求身份）"与"取哪一帧（显示语义）"
/// 两件事在类型上分得开：`key.source_micros` 是**请求来的时刻**（缓存身份，微秒下取整），
/// `frame_start_micros` 是**那一帧的起点**（送给解码器的时间码）。两者不是一回事：
/// 同一个源帧区间里的任何时刻都指向同一个 `frame_index`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameRequest {
    /// 请求身份（缓存键）。
    pub key: FrameKey,
    /// 源帧号（`floor(时刻 × 帧率 ÷ 1e6)`）。
    pub frame_index: i64,
    /// 该帧起点（微秒，下取整）。
    pub frame_start_micros: i64,
}

impl FrameRequest {
    /// 构造。
    #[must_use]
    pub fn new(key: FrameKey, frame_index: i64, frame_start_micros: i64) -> Self {
        Self {
            key,
            frame_index,
            frame_start_micros,
        }
    }

    /// 素材 id（转发键里的）。
    #[must_use]
    pub fn asset_id(&self) -> &str {
        &self.key.asset_id
    }

    /// 目标宽。
    #[must_use]
    pub fn width(&self) -> u32 {
        self.key.width
    }

    /// 目标高。
    #[must_use]
    pub fn height(&self) -> u32 {
        self.key.height
    }
}

/// 解码出来的一帧。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedFrame {
    /// 身份（含归一化位置与尺寸）。
    pub key: FrameKey,
    /// 请求来的位置（微秒，归一化后的值）。
    pub source_micros: i64,
    /// 源帧号（**实际取到的那一帧**）。
    pub frame_index: i64,
    /// 该帧起点（微秒，下取整）—— 送给解码器的时间码。
    pub frame_start_micros: i64,
    /// `RGB24` 像素，长度恒为 `width × height × 3`（有判据）。
    pub rgb: Vec<u8>,
    /// 这一帧来自代理解码还是原始素材。
    pub via: ResolveVia,
}

impl DecodedFrame {
    /// 宽。
    #[must_use]
    pub fn width(&self) -> u32 {
        self.key.width
    }

    /// 高。
    #[must_use]
    pub fn height(&self) -> u32 {
        self.key.height
    }

    /// 字节数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.rgb.len()
    }

    /// 是否没有任何像素（构造路径不允许；留给调用方的穷尽判断）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rgb.is_empty()
    }
}

/// 解码统计 —— **命中率判据的会计口径**。
///
/// `hits + misses == requests` 恒成立（有 L2 属性）。`decodes` 是**真的起过几次解码**，
/// 因此"提前量有没有起作用"是 `decodes` 与 `misses` 之间的关系，而不是一句体感。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodeStats {
    /// 显示路径的请求次数（`frame()` 调用）。
    pub requests: u64,
    /// 显示路径命中缓存的次数。
    pub hits: u64,
    /// 显示路径没命中、因而**当场解码**的次数（这些是潜在的掉帧点）。
    pub misses: u64,
    /// 预取触发的解码次数。
    pub prewarm_decodes: u64,
    /// 总解码次数（`misses + prewarm_decodes`）。
    pub decodes: u64,
    /// 被淘汰出缓存的帧数。
    pub evictions: u64,
    /// 当前占用字节数。
    pub used_bytes: u64,
    /// 当前帧数。
    pub entries: u64,
}

impl DecodeStats {
    /// 命中率（千分比，整数运算，避免浮点）。
    #[must_use]
    pub fn hit_rate_permille(&self) -> u64 {
        if self.requests == 0 {
            return 0;
        }
        self.hits.saturating_mul(1000) / self.requests
    }
}

/// 有界帧缓存。
///
/// 淘汰策略：**最久未被取用**（LRU），平局按 [`FrameKey`] 决胜 ⇒ 完全确定，与墙钟无关。
/// 容量按**字节**（而不是帧数）：一帧的大小随分辨率变化，按帧数限容会让 1080p 的缓存
/// 悄悄吃掉几 GB。
#[derive(Clone, Debug)]
pub struct FrameCache {
    capacity_bytes: usize,
    used_bytes: usize,
    tick: u64,
    entries: BTreeMap<FrameKey, (DecodedFrame, u64)>,
    stats: DecodeStats,
}

impl FrameCache {
    /// 建一个按字节限容的缓存。
    #[must_use]
    pub fn new(capacity_bytes: usize) -> Self {
        Self {
            capacity_bytes,
            used_bytes: 0,
            tick: 0,
            entries: BTreeMap::new(),
            stats: DecodeStats::default(),
        }
    }

    /// 容量（字节）。
    #[must_use]
    pub fn capacity_bytes(&self) -> usize {
        self.capacity_bytes
    }

    /// 当前占用（字节）。
    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// 帧数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 统计快照（把当前占用与帧数也带上，判据不必分别读）。
    #[must_use]
    pub fn stats(&self) -> DecodeStats {
        DecodeStats {
            used_bytes: u64::try_from(self.used_bytes).unwrap_or(u64::MAX),
            entries: u64::try_from(self.entries.len()).unwrap_or(u64::MAX),
            ..self.stats
        }
    }

    /// 记一次**显示请求**并更新"最近使用"顺序；返回是否命中。
    ///
    /// 记账与取像素拆成两个方法（[`Self::peek`] 不记账）是刻意的：
    /// 合成一个"既记账又借出引用"的方法会让调用方在需要返回引用时**重复计数**
    /// （那样的会计等式看起来对、实际对不上）。
    pub fn touch(&mut self, key: &FrameKey) -> bool {
        self.stats.requests = self.stats.requests.saturating_add(1);
        self.tick = self.tick.saturating_add(1);
        let tick = self.tick;
        match self.entries.get_mut(key) {
            Some((_, last_use)) => {
                *last_use = tick;
                self.stats.hits = self.stats.hits.saturating_add(1);
                true
            }
            None => {
                self.stats.misses = self.stats.misses.saturating_add(1);
                false
            }
        }
    }

    /// 只读查询：**不记账**、不改 LRU 顺序（判据与内部取像素用它）。
    #[must_use]
    pub fn peek(&self, key: &FrameKey) -> Option<&DecodedFrame> {
        self.entries.get(key).map(|(frame, _)| frame)
    }

    /// **保鲜**：把已在缓存里的帧标成"刚用过"（不记账）。
    ///
    /// # 为什么预取必须做这件事（这是一个真实的失效形态）
    ///
    /// 纯 LRU 下，"提前解好但还没轮到显示"的帧，它的"最近使用"时刻停留在**解码那一刻**。
    /// 播放头往前走几帧之后，这些帧反而成了最久未用的 ⇒ **在被显示之前就被淘汰**，
    /// 于是每一帧仍然要在显示路径上现解 —— 提前量白做了，而且看不出来（命中率悄悄掉）。
    /// 因此预取不只是"把将来的帧解好"，还要让**窗口内的帧保持新鲜**。
    pub fn refresh(&mut self, key: &FrameKey) -> bool {
        self.tick = self.tick.saturating_add(1);
        let tick = self.tick;
        match self.entries.get_mut(key) {
            Some((_, last_use)) => {
                *last_use = tick;
                true
            }
            None => false,
        }
    }

    /// 放进一帧（容量不够就先淘汰）。返回淘汰掉的字节数。
    ///
    /// 超过单帧容量的帧**仍然会放进去**（否则一个字段配错就会让缓存永远空着，而"永远空着"
    /// 表现成"每一帧都在现解" —— 那正是最该被发现的形态，不该被静默吞掉）。
    pub fn insert(&mut self, frame: DecodedFrame) -> usize {
        let bytes = frame.len();
        let key = frame.key.clone();
        self.tick = self.tick.saturating_add(1);
        let tick = self.tick;
        if let Some((old, _)) = self.entries.insert(key, (frame, tick)) {
            self.used_bytes = self.used_bytes.saturating_sub(old.len());
        }
        self.used_bytes = self.used_bytes.saturating_add(bytes);
        self.evict_to_fit()
    }

    /// 记一次**预取解码**（缓存不负责解码，只负责记账 —— 解码由 [`LayerDecoder`] 做）。
    pub fn record_prewarm_decode(&mut self) {
        self.stats.decodes = self.stats.decodes.saturating_add(1);
        self.stats.prewarm_decodes = self.stats.prewarm_decodes.saturating_add(1);
    }

    /// 记一次**显示路径的解码**（`get` 未命中之后调用）。
    pub fn record_display_decode(&mut self) {
        self.stats.decodes = self.stats.decodes.saturating_add(1);
    }

    /// 淘汰到容量之内。返回淘汰掉的字节数。
    fn evict_to_fit(&mut self) -> usize {
        let mut freed = 0usize;
        while self.used_bytes > self.capacity_bytes {
            // 最久未被取用者；平局按键决胜（**不许**依赖 `BTreeMap` 的遍历顺序之外的任何东西）。
            let victim = self
                .entries
                .iter()
                .min_by(|(key_a, (_, use_a)), (key_b, (_, use_b))| {
                    use_a.cmp(use_b).then_with(|| key_a.cmp(key_b))
                })
                .map(|(key, _)| key.clone());
            let Some(victim) = victim else { break };
            if let Some((frame, _)) = self.entries.remove(&victim) {
                self.used_bytes = self.used_bytes.saturating_sub(frame.len());
                self.stats.evictions = self.stats.evictions.saturating_add(1);
                freed = freed.saturating_add(frame.len());
            } else {
                break;
            }
        }
        freed
    }
}

/// 真正产出像素的那一步（可注入）。
///
/// 判据用它换成**确定性假实现**：命中率与容量的会计等式因此**不依赖 ffmpeg**，
/// 在没有 ffmpeg 的 CI 上照样在跑（媒体层别的真链路判据只能 `SKIP`）。
pub trait FrameSource {
    /// 解出请求指定的那一帧。
    ///
    /// **帧号是算好的**（[`FrameRequest::frame_index`]）：解码器不需要自己从时刻倒推
    /// "这一刻属于哪一帧" —— 那条规则只该有一处实现（见模块文档的 B-66）。
    ///
    /// # Errors
    /// 见 [`FfmpegFrameSource::decode_frame`]。
    fn decode(
        &self,
        resolved: &ResolvedAsset,
        request: &FrameRequest,
    ) -> Result<Vec<u8>, MediaError>;
}

/// 用 ffmpeg 抽一帧 `RGB24` 的真实实现。
#[derive(Clone, Debug)]
pub struct FfmpegFrameSource {
    ffmpeg: PathBuf,
    width: u32,
    height: u32,
}

impl FfmpegFrameSource {
    /// 用默认 ffmpeg（`DRAFTLINK_FFMPEG` → PATH）。
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            ffmpeg: PathBuf::from(ffmpeg_binary()),
            width,
            height,
        }
    }

    /// 指定 ffmpeg 可执行文件（判据用它注入不存在的路径来验"降级可见"）。
    #[must_use]
    pub fn with_ffmpeg(ffmpeg: impl Into<PathBuf>, width: u32, height: u32) -> Self {
        Self {
            ffmpeg: ffmpeg.into(),
            width,
            height,
        }
    }

    /// 实际使用的 ffmpeg。
    #[must_use]
    pub fn ffmpeg(&self) -> &Path {
        &self.ffmpeg
    }

    /// 解一帧（**真实实现**；trait 版本只是转发到这里）。
    ///
    /// 时间码取 [`FrameRequest::frame_start_micros`]（**该帧的起点**），而不是请求来的时刻 ——
    /// 这是 B-66 的修法：`-ss` 对"帧区间内部的时刻"会给出**下一帧**（见模块文档的实测表）。
    ///
    /// # Errors
    /// - [`MediaError::FfmpegUnavailable`]：没有可用的 ffmpeg（显式失败，不静默跳过）；
    /// - [`MediaError::FfmpegFailed`]：ffmpeg 非零退出（stderr 截断带回）；
    /// - [`MediaError::FrameSizeMismatch`]：字节数不是 `宽 × 高 × 3`；
    /// - [`MediaError::Io`]：无法启动进程。
    pub fn decode_frame(
        &self,
        resolved: &ResolvedAsset,
        request: &FrameRequest,
    ) -> Result<Vec<u8>, MediaError> {
        let argv = frame_argv(
            &self.ffmpeg,
            &resolved.path,
            request.frame_start_micros,
            self.width,
            self.height,
        )?;
        let Some((program, args)) = argv.split_first() else {
            return Err(MediaError::FfmpegUnavailable {
                hint: "抽帧没有给出任何 ffmpeg 参数".to_string(),
                env: FFMPEG_ENV,
            });
        };
        let output = match Command::new(program).args(args).output() {
            Ok(output) => output,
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
        if !output.status.success() {
            return Err(MediaError::FfmpegFailed {
                code: output.status.code().unwrap_or(-1),
                stderr: truncate(&String::from_utf8_lossy(&output.stderr)),
            });
        }
        let expected = request.key.frame_bytes();
        if output.stdout.len() != expected {
            return Err(MediaError::FrameSizeMismatch {
                asset_id: request.key.asset_id.clone(),
                expected_width: self.width,
                expected_height: self.height,
                expected_bytes: expected,
                actual_bytes: output.stdout.len(),
            });
        }
        Ok(output.stdout)
    }
}

impl FrameSource for FfmpegFrameSource {
    fn decode(
        &self,
        resolved: &ResolvedAsset,
        request: &FrameRequest,
    ) -> Result<Vec<u8>, MediaError> {
        self.decode_frame(resolved, request)
    }
}

/// 抽帧的 argv：`ffmpeg <全局> -ss <时间码> -i <输入> <输出选项> -`（`RGB24` 走 stdout）。
///
/// 顺序由这个函数**结构性**保证（B-54 的教训：选项类别决定位置）：
/// `-ss` 是**输入**选项 ⇒ 必须在 `-i` 之前；`-frames:v` / `-vf` / `-f rawvideo` /
/// `-pix_fmt` 都是**输出**选项 ⇒ 必须在 `-i` 之后。
///
/// **传进来的 `source_micros` 必须是帧起点**（[`frame_time_of_index`]）：
/// `-ss` 对"帧区间内部的时刻"给出的是**下一帧**（B-66）。
///
/// # Errors
/// [`MediaError::InvalidMediaRequest`]：位置为负；[`MediaError::InvalidMediaRequest`]：尺寸为 0。
pub fn frame_argv(
    ffmpeg: &Path,
    input: &Path,
    source_micros: i64,
    width: u32,
    height: u32,
) -> Result<Vec<OsString>, MediaError> {
    if width == 0 || height == 0 {
        return Err(MediaError::InvalidMediaRequest {
            detail: format!("解码尺寸必须是正整数，收到 {width}×{height}"),
        });
    }
    let timestamp = micros_to_timestamp(source_micros)?;
    let mut argv: Vec<OsString> = Vec::with_capacity(GLOBAL_FFMPEG_OPTIONS.len() + 18);
    argv.push(ffmpeg.as_os_str().to_os_string());
    for option in GLOBAL_FFMPEG_OPTIONS {
        argv.push(OsString::from(option));
    }
    argv.push(OsString::from("-v"));
    argv.push(OsString::from("error"));
    argv.push(OsString::from("-ss"));
    argv.push(OsString::from(timestamp));
    argv.push(OsString::from("-i"));
    argv.push(input.as_os_str().to_os_string());
    for option in ["-an", "-frames:v", "1", "-vf"] {
        argv.push(OsString::from(option));
    }
    argv.push(OsString::from(format!("scale={width}:{height}")));
    for option in ["-f", "rawvideo", "-pix_fmt", "rgb24", "-"] {
        argv.push(OsString::from(option));
    }
    Ok(argv)
}

/// 按播放计划驱动解码的解码器。
///
/// 它同时是**取帧语义的唯一落点**：把"某一时刻"换算成"源帧号 + 该帧起点"
/// （[`frame_index_at`] / [`frame_time_of_index`]），再把 [`FrameRequest`] 交给解码源。
/// 解码源因此不需要、也不许自己再算一遍"这一刻属于哪一帧"。
pub struct LayerDecoder<S: FrameSource> {
    source: S,
    cache: FrameCache,
    width: u32,
    height: u32,
    rates: SourceRates,
}

impl<S: FrameSource> std::fmt::Debug for LayerDecoder<S> {
    /// 手写而不用 `derive`：解码源**不要求** `Debug`（真实实现持有的是 ffmpeg 路径，
    /// 假实现持有内部计数器；两者都不该为了日志方便而被迫实现 `Debug`）。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LayerDecoder")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("assets_with_rate", &self.rates.len())
            .field("capacity_bytes", &self.cache.capacity_bytes())
            .field("stats", &self.cache.stats())
            .finish_non_exhaustive()
    }
}

impl<S: FrameSource> LayerDecoder<S> {
    /// 建一个解码器：解码源 + 目标尺寸 + 缓存容量（字节）。
    ///
    /// 帧率表一开始是空的 ⇒ 任何取帧都会显式失败（[`MediaError::SourceRateUnknown`]）。
    /// 用 [`Self::with_rate`] / [`Self::with_rates`] 登记真实帧率（来自探测）。
    #[must_use]
    pub fn new(source: S, width: u32, height: u32, cache_bytes: usize) -> Self {
        Self {
            source,
            cache: FrameCache::new(cache_bytes),
            width,
            height,
            rates: SourceRates::new(),
        }
    }

    /// 登记一个素材的源帧率（链式）。
    #[must_use]
    pub fn with_rate(mut self, asset_id: impl Into<String>, rate: Rational) -> Self {
        self.rates.set(asset_id, rate);
        self
    }

    /// 换一整张帧率表。
    #[must_use]
    pub fn with_rates(mut self, rates: SourceRates) -> Self {
        self.rates = rates;
        self
    }

    /// 帧率表（只读）。
    #[must_use]
    pub fn rates(&self) -> &SourceRates {
        &self.rates
    }

    /// 这一帧的键（调用方要预取时用它）。
    ///
    /// **这是请求身份，不是"哪一帧"**：同一个源帧区间里的两个不同时刻会得到两个键
    /// （缓存里各占一条），但它们指向同一个 `frame_index`（[`Self::frame_index_of`]）。
    #[must_use]
    pub fn key(&self, asset_id: &str, source_time: Rational) -> FrameKey {
        FrameKey::new(asset_id, source_time, self.width, self.height)
    }

    /// 这一时刻属于**源素材的第几帧**（`floor(时刻 × 帧率 ÷ 1e6)`）。
    ///
    /// # Errors
    /// [`MediaError::SourceRateUnknown`]：该素材没登记帧率（**不许猜**）；
    /// [`MediaError::InvalidMediaRequest`]：时刻为负或换算溢出。
    pub fn frame_index_of(&self, asset_id: &str, source_time: Rational) -> Result<i64, MediaError> {
        let rate = self.rates.require(asset_id)?;
        frame_index_at(rate, source_time)
    }

    /// 把"某一时刻"变成一次取帧请求（帧号 + 帧起点 + 请求键）。
    ///
    /// # Errors
    /// 同 [`Self::frame_index_of`]；另外帧起点换算溢出也是 [`MediaError::InvalidMediaRequest`]。
    pub fn request(
        &self,
        asset_id: &str,
        source_time: Rational,
    ) -> Result<FrameRequest, MediaError> {
        let rate = self.rates.require(asset_id)?;
        let frame_index = frame_index_at(rate, source_time)?;
        let frame_start_micros = frame_time_of_index(rate, frame_index)?;
        Ok(FrameRequest::new(
            self.key(asset_id, source_time),
            frame_index,
            frame_start_micros,
        ))
    }

    /// 统计快照。
    #[must_use]
    pub fn stats(&self) -> DecodeStats {
        self.cache.stats()
    }

    /// 缓存（只读）。
    #[must_use]
    pub fn cache(&self) -> &FrameCache {
        &self.cache
    }

    /// 解码源（只读）。
    ///
    /// 给判据与外壳读源的**会计**用（例如常驻解码器的 `spawns` / `restarts` / `replays`）：
    /// 那些数字不在缓存统计里，但它们正是"这一帧是从哪来的、贵不贵"的答案。
    #[must_use]
    pub fn source(&self) -> &S {
        &self.source
    }

    /// **确保**这一帧在缓存里：命中返回 `true`，未命中则当场解码并返回 `false`。
    ///
    /// **命中不碰素材**：缓存查找只用键（内容哈希 + 微秒），因此源文件被移走/断网时，
    /// 已经解过的位置照旧出得来 —— 判据用"删掉源文件再取一次"证明这一点。
    ///
    /// 刻意把"确保在"与"读出来"分成两个方法（读取用 [`Self::peek`]）：
    /// 一个"既记账又借出引用"的方法会让借用检查与会计等式互相打架
    /// （要么克隆整帧、要么记账两次），而这台机器上每帧是 1.5 MB 量级。
    ///
    /// # Errors
    /// - [`MediaError::AssetUnresolved`]：解析不出本地文件（**未命中**时才会发生）；
    /// - [`MediaError::SourceRateUnknown`]：该素材没登记源帧率；
    /// - [`MediaError::FfmpegUnavailable`] / [`MediaError::FfmpegFailed`] / [`MediaError::FrameSizeMismatch`]。
    pub fn ensure(
        &mut self,
        asset_id: &str,
        source_time: Rational,
        resolver: &impl AssetResolver,
    ) -> Result<bool, MediaError> {
        let request = self.request(asset_id, source_time)?;
        if self.cache.touch(&request.key) {
            return Ok(true);
        }
        let resolved = resolver.resolve(asset_id)?;
        let rgb = self.source.decode(&resolved, &request)?;
        self.cache.record_display_decode();
        let source_micros = request.key.source_micros;
        self.cache.insert(DecodedFrame {
            key: request.key,
            source_micros,
            frame_index: request.frame_index,
            frame_start_micros: request.frame_start_micros,
            rgb,
            via: resolved.via,
        });
        Ok(false)
    }

    /// 读一帧（**不记账**）：调用方必须先 [`Self::ensure`]（或预取）过。
    #[must_use]
    pub fn peek(&self, asset_id: &str, source_time: Rational) -> Option<&DecodedFrame> {
        let key = self.key(asset_id, source_time);
        self.cache.peek(&key)
    }

    /// 确保在缓存里，然后**复制**出来（调用方要跨下一次调用持有数据时用它）。
    ///
    /// # Errors
    /// 同 [`Self::ensure`]。
    pub fn frame_owned(
        &mut self,
        asset_id: &str,
        source_time: Rational,
        resolver: &impl AssetResolver,
    ) -> Result<DecodedFrame, MediaError> {
        self.ensure(asset_id, source_time, resolver)?;
        self.peek(asset_id, source_time)
            .cloned()
            .ok_or_else(|| MediaError::FrameSizeMismatch {
                asset_id: asset_id.to_string(),
                expected_width: self.width,
                expected_height: self.height,
                expected_bytes: self.key(asset_id, source_time).frame_bytes(),
                actual_bytes: 0,
            })
    }

    /// 预取**一份计划**里的全部层（先解好，将来显示时就是命中）。
    ///
    /// 返回真的解码了几帧。已经被缓存的层不会重复解码。
    ///
    /// # Errors
    /// 同 [`Self::frame`]。
    pub fn prewarm_plan(
        &mut self,
        plan: &FramePlan,
        resolver: &impl AssetResolver,
    ) -> Result<usize, MediaError> {
        let mut decoded = 0usize;
        for layer in &plan.layers {
            let request = self.request(&layer.asset_id, layer.source_time)?;
            // 已经在缓存里 ⇒ **保鲜**（见 `FrameCache::refresh`）而不是跳过：
            // 跳过会让它变成"最久未用"，然后在被显示之前淘汰掉。
            if self.cache.refresh(&request.key) {
                continue;
            }
            let resolved = resolver.resolve(&layer.asset_id)?;
            let rgb = self.source.decode(&resolved, &request)?;
            self.cache.record_prewarm_decode();
            decoded = decoded.saturating_add(1);
            let source_micros = request.key.source_micros;
            self.cache.insert(DecodedFrame {
                key: request.key,
                source_micros,
                frame_index: request.frame_index,
                frame_start_micros: request.frame_start_micros,
                rgb,
                via: resolved.via,
            });
        }
        Ok(decoded)
    }

    /// 预取**一串**计划（播放头前方的若干帧）。
    ///
    /// **顺序是刻意的**：从近到远。容量不够时，最远的那些会被后来的淘汰掉，
    /// 而"最近要显示的"必须留下 —— 那正是"提前量"能不能顶用的分水岭。
    ///
    /// # Errors
    /// 同 [`Self::frame`]。
    pub fn prewarm_plans(
        &mut self,
        plans: &[FramePlan],
        resolver: &impl AssetResolver,
    ) -> Result<usize, MediaError> {
        let mut decoded = 0usize;
        for plan in plans {
            decoded = decoded.saturating_add(self.prewarm_plan(plan, resolver)?);
        }
        Ok(decoded)
    }
}

/// 截断 stderr（与 `probe.rs` / `proxy_run.rs` 同一个上限）。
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
    use std::cell::RefCell;

    /// 确定性假解码源：像素由**帧号**推出（同一帧永远同一份字节），并记下真的解了几帧。
    #[derive(Default)]
    struct FakeSource {
        decodes: RefCell<Vec<FrameRequest>>,
        fail: Option<String>,
    }

    impl FrameSource for FakeSource {
        fn decode(
            &self,
            _resolved: &ResolvedAsset,
            request: &FrameRequest,
        ) -> Result<Vec<u8>, MediaError> {
            self.decodes.borrow_mut().push(request.clone());
            if let Some(asset_id) = self.fail.as_ref() {
                return Err(MediaError::AssetUnresolved {
                    asset_id: asset_id.clone(),
                });
            }
            let seed = u8::try_from(request.frame_index.rem_euclid(251)).unwrap_or(0);
            Ok(vec![seed; request.key.frame_bytes()])
        }
    }

    struct FixedResolver {
        via: ResolveVia,
        fail: bool,
    }

    impl AssetResolver for FixedResolver {
        fn resolve(&self, asset_id: &str) -> Result<ResolvedAsset, MediaError> {
            if self.fail {
                return Err(MediaError::AssetUnresolved {
                    asset_id: asset_id.to_string(),
                });
            }
            Ok(ResolvedAsset {
                asset_id: asset_id.to_string(),
                path: PathBuf::from("D:/media/never-read.raw"),
                via: self.via,
            })
        }
    }

    fn us(micros: i64) -> Rational {
        Rational::micros(micros)
    }

    fn layer(
        asset_id: &str,
        source: Rational,
        track: &str,
        clip: &str,
    ) -> draftlink_model::FrameLayer {
        draftlink_model::FrameLayer {
            id: draftlink_model::LayerId {
                track_id: track.to_string(),
                clip_id: clip.to_string(),
            },
            asset_id: asset_id.to_string(),
            span: draftlink_model::DerivedSpan {
                start: Rational::ZERO,
                duration: Rational::micros(1_000_000),
                revision: 0,
            },
            source_time: source,
            source_in: Rational::ZERO,
        }
    }

    fn plan(at: i64, layers: Vec<draftlink_model::FrameLayer>) -> FramePlan {
        FramePlan {
            at: us(at),
            layers,
            examined: 0,
            degraded: 0,
        }
    }

    /// 30fps（判据里最常用的源帧率）。
    fn rate_30() -> Rational {
        Rational::frames_per_second(30, 1).unwrap_or(Rational::ZERO)
    }

    /// 29.97fps：一帧 = `100100/3` 微秒（除不尽 —— 单位陷阱的常客）。
    fn rate_2997() -> Rational {
        Rational::frames_per_second(30_000, 1001).unwrap_or(Rational::ZERO)
    }

    /// 60fps（工程帧率，显示语义判据用它）。
    fn rate_60() -> Rational {
        Rational::frames_per_second(60, 1).unwrap_or(Rational::ZERO)
    }

    /// 判据用的解码器：30fps 源素材 `asset-1`。
    fn decoder_with(
        source: FakeSource,
        width: u32,
        height: u32,
        cache_bytes: usize,
    ) -> LayerDecoder<FakeSource> {
        LayerDecoder::new(source, width, height, cache_bytes).with_rate("asset-1", rate_30())
    }

    /// argv：**顺序由函数保证**（`-ss` 在 `-i` 之前；输出选项在 `-i` 之后；输出目标是 `-`）。
    #[test]
    fn the_frame_argv_puts_the_seek_before_the_input_and_output_options_after_it() {
        let argv = frame_argv(
            Path::new("ffmpeg"),
            Path::new("D:/media/a.mp4"),
            1_500_000,
            160,
            90,
        )
        .expect("合法请求必须给出 argv");
        let text: Vec<String> = argv
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(text.first().map(String::as_str), Some("ffmpeg"));
        let seek = text.iter().position(|p| p == "-ss").expect("-ss");
        let input = text.iter().position(|p| p == "-i").expect("-i");
        assert!(seek < input, "-ss 是输入选项：{text:?}");
        assert_eq!(
            text.get(seek + 1).map(String::as_str),
            Some("00:00:01.500000")
        );
        assert_eq!(
            text.get(input + 1).map(String::as_str),
            Some("D:/media/a.mp4")
        );
        for option in ["-an", "-frames:v", "-vf", "-f", "-pix_fmt"] {
            let position = text.iter().position(|p| p == option).expect(option);
            assert!(position > input, "{option} 是输出选项：{text:?}");
        }
        assert!(text.iter().any(|p| p == "scale=160:90"), "{text:?}");
        assert!(text.iter().any(|p| p == "rgb24"), "{text:?}");
        assert_eq!(
            text.last().map(String::as_str),
            Some("-"),
            "输出目标是 stdout"
        );
        // 同一请求 ⇒ 逐字节相同的 argv。
        assert_eq!(
            frame_argv(
                Path::new("ffmpeg"),
                Path::new("D:/media/a.mp4"),
                1_500_000,
                160,
                90
            )
            .expect("argv"),
            argv
        );
        // 退化请求：尺寸为 0 / 位置为负 ⇒ 显式拒绝。
        assert!(matches!(
            frame_argv(Path::new("ffmpeg"), Path::new("a.mp4"), 0, 0, 90),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        assert!(matches!(
            frame_argv(Path::new("ffmpeg"), Path::new("a.mp4"), -1, 160, 90),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
    }

    /// **取帧语义**：某一时刻属于哪一帧 = `floor(时刻 × 帧率 ÷ 1e6)`（与模型同一条式子）。
    ///
    /// 期望值全部手算（不是从实现倒推）：
    /// - 30fps：一帧 = `1000000/30` 微秒 ⇒ 第 `k` 帧覆盖 `[k×33333.33…, (k+1)×33333.33…)`；
    /// - 29.97fps：一帧 = `100100/3` 微秒，除不尽 ⇒ 第 1 帧起点 `33366.67` 微秒；
    /// - 60fps 工程播 30fps 素材：第 1 帧（`50000/3 = 16666.67` 微秒）落在**第 0 帧**区间内。
    #[test]
    fn the_frame_index_mapping_is_floor_of_time_times_rate() {
        let r30 = rate_30();
        let r2997 = rate_2997();
        let r60 = rate_60();

        // 30fps：精确的帧起点落在自己那一帧上。
        for (micros, expected) in [
            (0i64, 0i64),
            (33_333, 0), // 尚在 [0, 33333.33) 内（下取整也算得回来）
            (33_334, 1), // 过了第 0 帧的终点
            (100_000, 3),
            (1_000_000, 30),
        ] {
            assert_eq!(
                frame_index_at(r30, us(micros)).expect("换算"),
                expected,
                "30fps 下 {micros} 微秒"
            );
        }

        // 29.97fps：帧起点是除不尽的分数 —— 用精确有理数算才是对的。
        let frame_1_start = Rational::new(100_100, 3).expect("100100/3");
        assert_eq!(
            frame_index_at(r2997, frame_1_start).expect("换算"),
            1,
            "精确的帧起点必须落在自己那一帧"
        );
        assert_eq!(
            frame_index_at(r2997, Rational::new(100_099, 3).expect("100099/3")).expect("换算"),
            0,
            "比帧起点早 1/3 微秒 ⇒ 仍在上一帧"
        );
        // **微秒下取整会掉回上一帧** —— 这就是帧号必须由精确有理数算、
        // 并随 `FrameRequest` 一起传递、而不许从微秒倒推的原因。
        let start_micros = frame_time_of_index(r2997, 1).expect("帧起点");
        assert_eq!(start_micros, 33_366, "100100/3 微秒下取整");
        assert_eq!(
            frame_index_at(r2997, us(start_micros)).expect("换算"),
            0,
            "拿下取整后的微秒倒推会掉回第 0 帧（B-66 的同族陷阱）"
        );

        // 60fps 工程播 30fps 素材：工程帧 k 的源时刻是 **精确有理数** `k×50000/3` 微秒。
        // 偶数 k 恰好落在源帧起点上，奇数 k 落在源帧区间**内部**（修之前这里会取到下一帧）。
        for (k, micros, expected) in [
            (0i64, Rational::ZERO, 0i64),
            (1, Rational::new(50_000, 3).expect("50000/3"), 0),
            (2, Rational::new(100_000, 3).expect("100000/3"), 1),
            (3, Rational::new(150_000, 3).expect("150000/3"), 1),
            (4, Rational::new(200_000, 3).expect("200000/3"), 2),
        ] {
            assert_eq!(
                frame_index_at(r30, micros).expect("换算"),
                expected,
                "60fps 第 {k} 帧（{micros:?} 微秒）落在源素材的第 {expected} 帧"
            );
        }
        // 60fps 的帧率自己也要能用：60fps 的第 1 帧起点是 `50000/3` 微秒 ⇒ 帧号 1。
        assert_eq!(
            frame_index_at(r60, Rational::new(50_000, 3).expect("50000/3")).expect("换算"),
            1
        );
        assert_eq!(
            frame_index_at(r60, Rational::new(100_000, 3).expect("100000/3")).expect("换算"),
            2
        );

        // 退化输入：负时刻、负帧号、零帧率、溢出 ⇒ 全部显式失败。
        assert!(matches!(
            frame_index_at(r30, us(-1)),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        assert!(matches!(
            frame_time_of_index(r30, -1),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        assert!(matches!(
            frame_index_at(Rational::ZERO, us(0)),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        assert!(
            frame_index_at(
                Rational::frames_per_second(i64::MAX, 1).unwrap_or(Rational::ZERO),
                Rational::micros(i64::MAX)
            )
            .is_err(),
            "溢出必须显式失败，不许回绕成一个看起来合法的帧号"
        );
    }

    /// 帧起点：**该帧自己的区间里**、且相邻两帧起点严格递增（预算与 seek 都靠它）。
    #[test]
    fn frame_starts_are_inside_their_own_frame_and_strictly_increasing() {
        for rate in [rate_30(), rate_2997(), rate_60()] {
            let mut previous = -1i64;
            for index in 0..40i64 {
                let start = frame_time_of_index(rate, index).expect("帧起点");
                assert!(start > previous, "{rate:?} 第 {index} 帧起点必须严格递增");
                previous = start;
                // 帧起点落在自己那一帧：用它自己（微秒）去问"这是第几帧"，
                // 允许因为下取整掉回上一帧 1 次（29.97fps 就是这种情形），但绝不许更远。
                let back = frame_index_at(rate, us(start)).expect("换算");
                assert!(
                    back == index || back == index - 1,
                    "{rate:?} 第 {index} 帧起点 {start} 微秒问回来是第 {back} 帧（差超过 1 帧）"
                );
            }
            // 第 0 帧的起点必须是 0（否则播放头一开始就会取到"负帧"）。
            assert_eq!(frame_time_of_index(rate, 0).expect("第 0 帧起点"), 0);
        }
    }

    /// **B-66 的修法在 L1 层面可见**：请求被换算成"帧号 + 帧起点"，而不是原样时刻。
    ///
    /// 一半的工程帧（60fps 的奇数帧）落在源帧区间内部 ⇒ 修之前 `-ss` 会给**下一帧**。
    #[test]
    fn a_request_carries_the_containing_frame_and_its_exact_start() {
        let source = FakeSource::default();
        let decoder = LayerDecoder::new(source, 4, 2, 1024)
            .with_rate("asset-1", rate_30())
            .with_rate("asset-60", rate_60());
        // 30fps 素材：请求时刻在帧区间内部 ⇒ 仍然是**这一帧**。
        let request = decoder.request("asset-1", us(310_000)).expect("请求");
        assert_eq!(request.frame_index, 9, "310000 微秒仍在第 9 帧区间内");
        assert_eq!(
            request.frame_start_micros, 300_000,
            "seek 必须打到第 9 帧起点"
        );
        assert_eq!(request.key.source_micros, 310_000, "缓存键保留请求来的时刻");

        // 60fps 工程播 30fps 素材：奇数帧与偶数帧指向同一源帧。
        let even = decoder.request("asset-1", us(33_333)).expect("请求");
        let odd = decoder.request("asset-1", us(50_000)).expect("请求");
        assert_eq!(even.frame_index, 0, "33333 微秒在第 0 帧内");
        assert_eq!(odd.frame_index, 1, "50000 微秒恰好是第 1 帧起点");
        assert_ne!(even.key, odd.key, "不同请求时刻是两个缓存身份");
        assert_eq!(even.key.source_micros, 33_333);
        assert_eq!(odd.key.source_micros, 50_000);

        // 同一源帧区间内的两个时刻 ⇒ 同一个帧号与同一个帧起点（只是缓存身份不同）。
        let inside_a = decoder.request("asset-1", us(300_001)).expect("请求");
        let inside_b = decoder.request("asset-1", us(333_332)).expect("请求");
        assert_eq!(inside_a.frame_index, inside_b.frame_index);
        assert_eq!(
            inside_a.frame_start_micros, inside_b.frame_start_micros,
            "同一个源帧的 seek 时间码必须一致"
        );

        // `-ss` 用的时间码就是帧起点（不是请求时刻）—— 判据把这件事钉在 argv 上。
        let argv = frame_argv(
            Path::new("ffmpeg"),
            Path::new("D:/media/a.mp4"),
            request.frame_start_micros,
            4,
            2,
        )
        .expect("argv");
        let text: Vec<String> = argv
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let seek = text.iter().position(|p| p == "-ss").expect("-ss");
        assert_eq!(
            text.get(seek + 1).map(String::as_str),
            Some("00:00:00.300000"),
            "seek 时间码必须是第 9 帧的起点，而不是 310000 微秒"
        );
    }

    /// 没有登记源帧率 ⇒ **显式失败**（不许猜 25fps 那种"默认值"）。
    #[test]
    fn an_unknown_source_rate_is_explicit_instead_of_guessed() {
        let source = FakeSource::default();
        let mut decoder = LayerDecoder::new(source, 4, 2, 1024);
        let resolver = FixedResolver {
            via: ResolveVia::Proxy,
            fail: false,
        };
        let err = decoder
            .ensure("asset-1", us(0), &resolver)
            .expect_err("没登记帧率必须报错");
        assert!(
            matches!(err, MediaError::SourceRateUnknown { .. }),
            "取帧语义的前提是「源帧率是真的」，猜一个就会静默错位：{err:?}"
        );
        let text = err.to_string();
        assert!(text.contains("asset-1"), "{text}");
        assert!(text.contains("帧率"), "{text}");
        // 帧率表本身：查不到就是查不到，`require` 与 `get` 一致。
        assert!(decoder.rates().get("asset-1").is_none());
        assert!(decoder.rates().require("asset-1").is_err());
        let rates = SourceRates::new().with("asset-1", rate_30());
        assert_eq!(rates.require("asset-1").expect("登记过"), rate_30());
        assert_eq!(rates.len(), 1);
        assert!(!rates.is_empty());
    }

    /// 解析：**代理优先**，没有代理退到原始素材，都没有则显式失败。
    #[test]
    fn resolution_prefers_the_proxy_then_falls_back_to_the_original() {
        // 空解析器：两条路都没有 ⇒ 显式失败（绝不返回一个不存在的路径）。
        assert!(matches!(
            CacheFirstResolver::empty().resolve("asset-1"),
            Err(MediaError::AssetUnresolved { .. })
        ));

        // 真实文件：原始素材 + 代理产物（解析器要求文件**真的在**，否则早失败早说话）。
        let dir = std::env::temp_dir().join(format!(
            "draftlink-decode-resolve-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let original = dir.join("a.mp4");
        let proxy = dir.join("cache/proxy/asset-1/proxy.mp4");
        std::fs::create_dir_all(proxy.parent().unwrap_or(&dir)).expect("建目录");
        std::fs::write(&original, b"orig").expect("写原始素材");
        std::fs::write(&proxy, b"proxy").expect("写代理");

        // 只有原始素材 ⇒ 走原始。
        let only_original = CacheFirstResolver::empty().with_original("asset-1", &original);
        assert_eq!(
            only_original.resolve("asset-1").expect("原始素材").via,
            ResolveVia::Original
        );

        // 索引里有、文件不在 ⇒ 退到原始素材（不许把"索引与磁盘不一致"当成命中）。
        let mut index = ProxyIndex::new();
        index.insert_artifact(&crate::proxy_run::ProxyArtifact {
            asset_id: "asset-1".to_string(),
            relative_path: "proxy/asset-1/proxy.mp4".to_string(),
            fingerprint: "fp".to_string(),
            bytes: 1,
            from_cache: false,
        });
        let stale = CacheFirstResolver::from_proxy_cache(dir.join("nowhere"), index.clone())
            .with_original("asset-1", &original);
        assert_eq!(
            stale.resolve("asset-1").expect("退路").via,
            ResolveVia::Original
        );

        // 代理文件真的在 ⇒ 优先代理（这是"本地解码优先"的那一份）。
        let both = CacheFirstResolver::from_proxy_cache(dir.join("cache"), index)
            .with_original("asset-1", &original);
        let resolved = both.resolve("asset-1").expect("解析");
        assert_eq!(resolved.via, ResolveVia::Proxy, "有代理就必须用代理");
        assert_eq!(resolved.path, proxy);

        // 原始素材也没了 ⇒ 显式失败（而不是拿一个不存在的路径去解码）。
        std::fs::remove_file(&original).expect("删原始素材");
        let proxy_gone = CacheFirstResolver::empty().with_original("asset-1", &original);
        assert!(matches!(
            proxy_gone.resolve("asset-1"),
            Err(MediaError::AssetUnresolved { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 会计等式（L1 版）：请求数 = 命中 + 未命中；命中**不再解码**；重复请求只解一次。
    #[test]
    fn requests_split_into_hits_and_misses_and_each_frame_decodes_once() {
        let source = FakeSource::default();
        let mut decoder = decoder_with(source, 4, 2, 1024);
        let resolver = FixedResolver {
            via: ResolveVia::Proxy,
            fail: false,
        };
        // 四次请求、两个不同位置 ⇒ 两次解码、两次命中。
        for at in [0i64, 100_000, 0, 100_000] {
            decoder.ensure("asset-1", us(at), &resolver).expect("取帧");
        }
        let stats = decoder.stats();
        assert_eq!(stats.requests, 4);
        assert_eq!(stats.misses, 2);
        assert_eq!(stats.hits, 2);
        assert_eq!(stats.decodes, 2, "同一个位置只许解一次");
        assert_eq!(stats.decodes, stats.misses + stats.prewarm_decodes);
        assert_eq!(stats.hit_rate_permille(), 500);
        assert_eq!(
            stats.entries, 2,
            "容量 1024 字节 / 每帧 4×2×3 = 24 字节 ⇒ 两个位置都留得住"
        );
        assert_eq!(stats.used_bytes, 48);
        // 亚微秒差异归一化到同一帧（键按微秒下取整）。
        let key_a = decoder.key(
            "asset-1",
            Rational::new(1_000_000, 3).unwrap_or(Rational::ZERO),
        );
        let key_b = decoder.key("asset-1", us(333_333));
        assert_eq!(key_a, key_b, "亚微秒必须归一化到同一帧");
    }

    /// 预取：**提前解好的帧在显示时必须是命中** —— 这是"60fps"在解码侧的全部秘密。
    ///
    /// 容量按**文档要求**给足：`活动层数(1) + 提前量(2) + 上一帧(1) = 4` 帧。
    #[test]
    fn prewarming_turns_every_display_request_except_the_first_into_a_hit() {
        let source = FakeSource::default();
        // 容量足够放 4 帧（活动 1 + 提前 2 + 上一帧 1）；提前量 2 帧。
        let mut decoder = decoder_with(source, 4, 2, 24 * 4);
        let resolver = FixedResolver {
            via: ResolveVia::Original,
            fail: false,
        };
        let frames: Vec<FramePlan> = (0..10)
            .map(|index| {
                plan(
                    index * 100_000,
                    vec![layer("asset-1", us(index * 100_000), "t1", "c1")],
                )
            })
            .collect();

        for (index, current) in frames.iter().enumerate() {
            // 提前 1..3 帧解码（从近到远）。
            let ahead: Vec<FramePlan> = frames.iter().skip(index + 1).take(2).cloned().collect();
            decoder.prewarm_plans(&ahead, &resolver).expect("预取");
            let layer = current.layers.first().expect("层");
            decoder
                .ensure(&layer.asset_id, layer.source_time, &resolver)
                .expect("取帧");
        }
        let stats = decoder.stats();
        assert_eq!(stats.requests, 10);
        assert_eq!(
            stats.misses, 1,
            "有提前量时，只有第一帧在显示路径上现解（其余全部命中）"
        );
        assert_eq!(stats.hits, 9);
        assert_eq!(
            stats.decodes, 10,
            "总解码量 = 不同帧数（提前解 + 第一帧现解），一帧不多一帧不少"
        );
        // 窗口是滑动的：**已经离开窗口的帧必须被淘汰**（否则缓存会一直涨）。
        // 恒等式：每解码一帧就产生一个条目，它要么还在、要么已被淘汰。
        assert_eq!(
            stats.evictions,
            stats.decodes - stats.entries,
            "淘汰数必须等于'解过但已不在缓存里'的帧数：{stats:?}"
        );
        assert_eq!(stats.hit_rate_permille(), 900);
    }

    /// 容量不足时：**提前量会失效**（这正是它最常见的失效形态，因此必须可见、可判）。
    ///
    /// 文档要求 `容量 ≥ 活动层数 + 提前量 + 1（上一帧）`。给不够时，LRU 会在帧被显示**之前**
    /// 把它淘汰掉 ⇒ 显示路径重新现解 ⇒ 命中率悄悄掉下去（没有任何报错）。
    #[test]
    fn a_cache_smaller_than_the_prefetch_window_makes_prewarming_useless() {
        let source = FakeSource::default();
        // 只给 2 帧（要求是 4）：必然淘汰到"提前解好的那一帧"头上。
        let mut decoder = decoder_with(source, 4, 2, 24 * 2);
        let resolver = FixedResolver {
            via: ResolveVia::Proxy,
            fail: false,
        };
        let frames: Vec<FramePlan> = (0..10)
            .map(|index| {
                plan(
                    index * 100_000,
                    vec![layer("asset-1", us(index * 100_000), "t1", "c1")],
                )
            })
            .collect();
        for (index, current) in frames.iter().enumerate() {
            let ahead: Vec<FramePlan> = frames.iter().skip(index + 1).take(2).cloned().collect();
            decoder.prewarm_plans(&ahead, &resolver).expect("预取");
            let layer = current.layers.first().expect("层");
            decoder
                .ensure(&layer.asset_id, layer.source_time, &resolver)
                .expect("取帧");
        }
        let stats = decoder.stats();
        assert!(
            stats.misses > 3,
            "容量不够时，许多帧仍然要在显示路径上现解（这正是要看见的失效形态）：{stats:?}"
        );
        assert!(
            stats.hits < 7,
            "容量不够时命中率必须明显低于容量充足的情形：{stats:?}"
        );
        // 但会计等式**永远**成立（缓存再小也不许撒谎）。
        assert_eq!(stats.hits + stats.misses, stats.requests);
        assert!(stats.used_bytes <= 48, "占用不许超过容量：{stats:?}");
    }

    /// 没有提前量时：**每一帧都在显示路径上现解**（那正是会掉帧的形态）。
    #[test]
    fn without_prewarming_every_display_request_is_a_miss() {
        let source = FakeSource::default();
        let mut decoder = decoder_with(source, 4, 2, 24 * 8);
        let resolver = FixedResolver {
            via: ResolveVia::Proxy,
            fail: false,
        };
        for index in 0..6i64 {
            decoder
                .ensure("asset-1", us(index * 100_000), &resolver)
                .expect("取帧");
        }
        let stats = decoder.stats();
        assert_eq!(stats.requests, 6);
        assert_eq!(stats.misses, 6);
        assert_eq!(stats.hits, 0);
        assert_eq!(stats.prewarm_decodes, 0);
    }

    /// 容量不够时淘汰**最久未取用**的，而且占用**永不超过容量**。
    #[test]
    fn eviction_is_by_least_recent_use_and_never_exceeds_capacity() {
        let source = FakeSource::default();
        // 容量 = 2 帧（每帧 24 字节）。
        let mut decoder = decoder_with(source, 4, 2, 48);
        let resolver = FixedResolver {
            via: ResolveVia::Proxy,
            fail: false,
        };
        for index in 0..3i64 {
            decoder
                .ensure("asset-1", us(index * 100_000), &resolver)
                .expect("取帧");
        }
        let stats = decoder.stats();
        assert_eq!(stats.entries, 2);
        assert!(stats.used_bytes <= 48, "占用必须 ≤ 容量：{stats:?}");
        assert_eq!(stats.evictions, 1);
        // 位置 0 已经被淘汰 ⇒ 再取它要重新解码（未命中）。
        let before = decoder.stats().decodes;
        decoder.ensure("asset-1", us(0), &resolver).expect("取帧");
        assert_eq!(
            decoder.stats().decodes,
            before + 1,
            "被淘汰的帧必须重新解码（否则缓存就在撒谎）"
        );
    }

    /// 未命中时解析失败 / 解码失败都必须**显式报错**，不许返回一张空图。
    #[test]
    fn a_resolution_failure_is_explicit_and_does_not_poison_the_cache() {
        let source = FakeSource::default();
        let mut decoder = decoder_with(source, 4, 2, 1024);
        let broken = FixedResolver {
            via: ResolveVia::Proxy,
            fail: true,
        };
        let err = decoder
            .ensure("asset-missing", us(0), &broken)
            .expect_err("解析不出来必须报错");
        assert!(
            matches!(err, MediaError::SourceRateUnknown { .. }),
            "同一条判据先撞上的是「没登记帧率」：{err:?}"
        );
        // 登记帧率之后，撞上的才是「解析不出本地文件」。
        decoder.rates.set("asset-missing", rate_30());
        let err = decoder
            .ensure("asset-missing", us(0), &broken)
            .expect_err("解析不出来必须报错");
        assert!(matches!(err, MediaError::AssetUnresolved { .. }), "{err:?}");
        assert_eq!(decoder.stats().entries, 0, "失败不许在缓存里留下空位");
        // 但**命中**发生在解析之前：已经解过的位置即使解析器坏了也照旧可取。
        let good = FixedResolver {
            via: ResolveVia::Proxy,
            fail: false,
        };
        decoder.ensure("asset-1", us(0), &good).expect("先解一帧");
        let hit = decoder
            .ensure("asset-1", us(0), &broken)
            .expect("命中不碰素材，因此坏解析器也不影响它");
        assert!(hit, "第二次必须是命中");
        assert_eq!(
            decoder.peek("asset-1", us(0)).map(DecodedFrame::len),
            Some(24)
        );
    }

    /// **L2 属性**：任意"取帧/预取"序列下，会计等式恒成立、占用恒不超容量。
    ///
    /// 这条性质**不依赖 ffmpeg**（用的是假解码源），因此在没有 ffmpeg 的 CI 上照样在跑。
    mod cache_properties {
        use super::*;
        use proptest::prelude::*;

        fn steps() -> impl Strategy<Value = Vec<(u8, u16)>> {
            proptest::collection::vec((0u8..3, 0u16..12), 1..40)
        }

        proptest! {
            #[test]
            fn the_accounting_identities_always_hold(
                script in steps(),
                width in 1u32..8,
                height in 1u32..8,
                capacity_frames in 1usize..4,
            ) {
                let frame_bytes = (width as usize) * (height as usize) * 3;
                let source = FakeSource::default();
                let mut decoder = decoder_with(source, width, height, frame_bytes * capacity_frames);
                let resolver = FixedResolver { via: ResolveVia::Proxy, fail: false };

                for (kind, position) in &script {
                    let at = i64::from(*position).saturating_mul(100_000);
                    match kind {
                        0 | 1 => {
                            let _ = decoder.ensure("asset-1", us(at), &resolver);
                        }
                        _ => {
                            let plan = plan(at, vec![layer("asset-1", us(at), "t1", "c1")]);
                            let _ = decoder.prewarm_plan(&plan, &resolver);
                        }
                    }
                    let stats = decoder.stats();
                    prop_assert_eq!(stats.hits + stats.misses, stats.requests, "请求必须分解为命中 + 未命中");
                    prop_assert_eq!(stats.decodes, stats.misses + stats.prewarm_decodes, "解码次数必须等于两条路径之和");
                    prop_assert!(stats.used_bytes <= (frame_bytes * capacity_frames) as u64, "占用不许超过容量");
                    prop_assert!(stats.entries <= capacity_frames as u64, "帧数不许超过容量（按字节算）");
                    // 每解码一帧就产生一个条目：它要么还在缓存里，要么已被淘汰。
                    prop_assert_eq!(stats.decodes, stats.entries + stats.evictions, "解码 = 还在 + 已淘汰");
                }
            }
        }
    }
}
