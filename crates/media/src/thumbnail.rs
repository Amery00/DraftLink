//! 缩略图 —— **真实实现**（B2/IT8，设计条目 **WS3-02**，配套 WS3-03 边缘渲染播放器）。
//!
//! # 它做什么
//!
//! 用 ffmpeg 从素材里取**一帧**，缩放成请求尺寸，编码成 PNG，按内容寻址缓存。
//! 取帧位置用**有理数微秒**（[`draftlink_model::Rational`]），送给 ffmpeg 时转成
//! `HH:MM:SS.ffffff` 文本 —— 全过程**不做浮点运算**（workspace lint `float_arithmetic = deny`）。
//!
//! # 四条纪律（每条都有对应的判据）
//!
//! 1. **尺寸不符是缺陷，不是"差不多能用"**。请求 `160×90` 就必须拿到 `160×90`：
//!    时间线按请求尺寸排版，尺寸变了画面就错位。因此产物落缓存**之前**先校验 PNG
//!    结构与尺寸，不合格的不许进缓存（否则之后每一次命中都会无声地把坏图交给界面）。
//! 2. **时间码是文本上的整数运算**。`at` 是微秒整数，格式化成 `HH:MM:SS.ffffff`；
//!    格式化与解析互为逆运算，有判据钉住往返（浮点在这里会让"第几帧"随平台漂移）。
//! 3. **缓存命中不碰素材**。键是请求 `(asset_id, at, 宽, 高, 格式版本)`，`asset_id` 本身是
//!    内容哈希（WS3-01）⇒ 同一份字节同一张图。于是素材被移走/断网时缩略图照旧出得来，
//!    而判据可以用"把源文件删掉再取一次"证明**这次没有调 ffmpeg**（要调的话会失败）。
//! 4. **`-ss` 的位置由选项类别决定**：它是**输入**选项（快速定位 + 默认精确到目标帧），
//!    因此必须在 `-i` **之前**；`-frames:v 1` / `-vf` / `-f image2` / `-vcodec png` 是
//!    **输出**选项，必须在 `-i` 之后。B-54 的教训就在这里：顺序错了 ffmpeg 直接拒绝，
//!    而"计划从未被执行过"时没人发现。
//!
//! # 键的归一化（写清楚，避免"同一帧两份缓存"或"不同帧共用一份"）
//!
//! 送给 ffmpeg 的位置只有**微秒**分辨率，因此缓存键也用 `at` 的微秒下取整
//! （[`Rational::to_micros_floor`]）。两个只差亚微秒的请求会命中同一份缓存 —— 那是**对的**：
//! 它们送给 ffmpeg 的时间码本来就一样。条目里记下**实际用到**的微秒（可取证）。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use draftlink_model::Rational;
use serde::{Deserialize, Serialize};

use crate::content_hash::sha256_hex;
use crate::error::MediaError;
use crate::proxy_plan::{asset_id_to_path_component, GLOBAL_FFMPEG_OPTIONS};
use crate::proxy_run::{ffmpeg_binary, FFMPEG_ENV};

/// 缓存格式版本：编码参数或键的构成变了就必须抬它（否则旧的图会一直命中）。
pub const THUMBNAIL_FORMAT_VERSION: u32 = 1;

/// 缩略图缓存的子目录名（放在缓存根下）。
pub const THUMBNAIL_CACHE_DIR: &str = "thumbnails";

/// 缓存文件后缀（PNG）。
pub const THUMBNAIL_CACHE_SUFFIX: &str = ".png";

/// PNG 文件头（8 字节签名）。
pub const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// 缩略图请求。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThumbnailRequest {
    /// 素材 id（内容寻址，WS3-01）。
    pub asset_id: String,
    /// 取帧位置：素材内时间（有理数微秒，禁止浮点）。
    pub at: Rational,
    /// 目标宽。
    pub width: u32,
    /// 目标高。
    pub height: u32,
}

impl ThumbnailRequest {
    /// 归一化后的取帧位置（微秒，下取整）—— 送给 ffmpeg 的时间码就是它。
    #[must_use]
    pub fn at_micros(&self) -> i64 {
        self.at.to_micros_floor()
    }

    /// 校验请求本身是否可用（位置必须非负、尺寸必须为正）。
    ///
    /// # Errors
    /// [`MediaError::InvalidMediaRequest`]。
    pub fn validate(&self) -> Result<(), MediaError> {
        if self.width == 0 || self.height == 0 {
            return Err(MediaError::InvalidMediaRequest {
                detail: format!(
                    "缩略图尺寸必须是正整数，请求的是 {}×{}",
                    self.width, self.height
                ),
            });
        }
        if self.at_micros() < 0 {
            return Err(MediaError::InvalidMediaRequest {
                detail: format!("取帧位置不能是负数（请求的是 {} 微秒）", self.at_micros()),
            });
        }
        Ok(())
    }
}

/// 缩略图结果（PNG 字节）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThumbnailImage {
    /// 实际宽（从 PNG 的 IHDR 里读出来的，不是"我以为的宽"）。
    pub width: u32,
    /// 实际高。
    pub height: u32,
    /// 实际取帧位置（微秒，归一化后的值）。
    pub at_micros: i64,
    /// PNG 编码字节。
    pub png_bytes: Vec<u8>,
}

/// 缩略图渲染器接口。
pub trait ThumbnailRenderer {
    /// 渲染一张缩略图。
    ///
    /// # Errors
    /// 见 [`FfmpegThumbnailRenderer::render_cached`]。
    fn render(
        &self,
        request: &ThumbnailRequest,
        asset_path: &Path,
    ) -> Result<ThumbnailImage, MediaError>;
}

/// 微秒 → ffmpeg 时间码文本（`HH:MM:SS.ffffff`），**纯整数运算**。
///
/// 用时间码而不是十进制秒数：`-ss 1.5` 与 `-ss 00:00:01.500000` 对 ffmpeg 等价，
/// 但后者把"时/分/秒/微秒"写死在文本里，读日志的人不会把它误读成别的刻度。
///
/// # Errors
/// [`MediaError::InvalidMediaRequest`]：负微秒（时间轴上不存在这一刻）。
pub fn micros_to_timestamp(micros: i64) -> Result<String, MediaError> {
    if micros < 0 {
        return Err(MediaError::InvalidMediaRequest {
            detail: format!("取帧位置不能是负数（{micros} 微秒）"),
        });
    }
    let micros = u64::try_from(micros).map_err(|_| MediaError::InvalidMediaRequest {
        detail: format!("取帧位置超出可表示范围：{micros}"),
    })?;
    let fraction = micros % 1_000_000;
    let total_seconds = micros / 1_000_000;
    let seconds = total_seconds % 60;
    let minutes = (total_seconds / 60) % 60;
    let hours = total_seconds / 3600;
    Ok(format!(
        "{hours:02}:{minutes:02}:{seconds:02}.{fraction:06}"
    ))
}

/// [`micros_to_timestamp`] 的逆运算（**整数解析，不许经浮点**）。
///
/// 输入必须是本模块产出的形状：`HH:MM:SS.ffffff` 或少一位的变体（`HH:MM:SS`）。
/// 认不出来返回 `None` —— 调用方必须按"认不出来"处理，而不是猜一个时间。
#[must_use]
pub fn parse_timestamp(text: &str) -> Option<i64> {
    let (clock, fraction) = match text.split_once('.') {
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (text, None),
    };
    let mut fields = clock.split(':');
    let hours: u64 = fields.next()?.parse().ok()?;
    let minutes: u64 = fields.next()?.parse().ok()?;
    let seconds: u64 = fields.next()?.parse().ok()?;
    if fields.next().is_some() {
        return None;
    }
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    let micros = match fraction {
        None => 0u64,
        Some(digits) => {
            if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let value: u64 = digits.parse().ok()?;
            // 补齐到微秒（`":5"` = 500000 微秒，而不是 5 微秒）。
            let missing = 6usize.saturating_sub(digits.len());
            value.checked_mul(10u64.checked_pow(u32::try_from(missing).ok()?)?)?
        }
    };
    let total = hours
        .checked_mul(3600)?
        .checked_add(minutes.checked_mul(60)?)?
        .checked_add(seconds)?
        .checked_mul(1_000_000)?
        .checked_add(micros)?;
    i64::try_from(total).ok()
}

/// PNG 的 `IHDR` 尺寸；不是 PNG 或结构不合法时返回 `None`。
///
/// 只做**结构**校验（签名 + 第一个块必须是 `IHDR` + 尺寸非零）：这是"这份产物真的是一张
/// 声明了宽高的 PNG"的判据，而不是完整的解码器。**校验失败必须响亮失败**（见模块文档第 1 条）。
#[must_use]
pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..8)? != PNG_SIGNATURE.as_slice() {
        return None;
    }
    // IHDR 必须是第一个块：长度 13（4 字节大端）+ 类型 "IHDR"。
    if bytes.get(8..12)? != 13u32.to_be_bytes().as_slice() {
        return None;
    }
    if bytes.get(12..16)? != b"IHDR".as_slice() {
        return None;
    }
    let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// 缩略图缓存键的规范化文本。
///
/// 五个分量缺一不可：格式版本、`asset_id`、**归一化后的**取帧位置、宽、高。
#[must_use]
pub fn thumbnail_cache_key(request: &ThumbnailRequest) -> String {
    format!(
        "draftlink-thumbnail-v{THUMBNAIL_FORMAT_VERSION}|{}|{}|{}|{}",
        request.asset_id,
        request.at_micros(),
        request.width,
        request.height
    )
}

/// 缩略图缓存的**相对路径**（相对缓存根）：确定、可移植、不含绝对路径。
///
/// 文件名用键的**完整** sha256：截断会带来"命中别人的图"的可能，而那种错误是完全静默的。
#[must_use]
pub fn thumbnail_cache_relative_path(request: &ThumbnailRequest) -> String {
    let key = thumbnail_cache_key(request);
    format!(
        "{THUMBNAIL_CACHE_DIR}/{}/{}{THUMBNAIL_CACHE_SUFFIX}",
        asset_id_to_path_component(&request.asset_id),
        sha256_hex(key.as_bytes())
    )
}

/// 抽帧的 argv：`ffmpeg <全局> -ss <时间码> -i <输入> <输出选项> <输出>`。
///
/// 全局选项与代理执行器**共用一份定义**（[`GLOBAL_FFMPEG_OPTIONS`]）。
///
/// # Errors
/// [`MediaError::InvalidMediaRequest`]：请求本身非法（尺寸为 0 / 位置为负）。
pub fn thumbnail_argv(
    ffmpeg: &Path,
    input: &Path,
    request: &ThumbnailRequest,
    output: &Path,
) -> Result<Vec<OsString>, MediaError> {
    request.validate()?;
    let timestamp = micros_to_timestamp(request.at_micros())?;
    let mut argv: Vec<OsString> = Vec::with_capacity(GLOBAL_FFMPEG_OPTIONS.len() + 16);
    argv.push(ffmpeg.as_os_str().to_os_string());
    for option in GLOBAL_FFMPEG_OPTIONS {
        argv.push(OsString::from(option));
    }
    argv.push(OsString::from("-v"));
    argv.push(OsString::from("error"));
    // `-ss` 是**输入**选项 ⇒ 必须在 `-i` 之前（快速定位，且 ffmpeg 默认精确到目标帧）。
    argv.push(OsString::from("-ss"));
    argv.push(OsString::from(timestamp));
    argv.push(OsString::from("-i"));
    argv.push(input.as_os_str().to_os_string());
    // 以下都是**输出**选项 ⇒ 必须在 `-i` 之后。
    // `-an`：缩略图不需要音频（某些容器缺音频流时，不带它的命令会失败）。
    for option in ["-an", "-frames:v", "1", "-vf"] {
        argv.push(OsString::from(option));
    }
    argv.push(OsString::from(format!(
        "scale={}:{}",
        request.width, request.height
    )));
    for option in ["-f", "image2", "-vcodec", "png"] {
        argv.push(OsString::from(option));
    }
    argv.push(output.as_os_str().to_os_string());
    Ok(argv)
}

/// 真实实现：用 ffmpeg 抽帧 + PNG 结构校验 + 内容寻址缓存。
#[derive(Clone, Debug)]
pub struct FfmpegThumbnailRenderer {
    cache_root: Option<PathBuf>,
    ffmpeg: PathBuf,
}

impl FfmpegThumbnailRenderer {
    /// 带缓存根（ffmpeg 走环境变量或 PATH）。
    #[must_use]
    pub fn new(cache_root: impl Into<PathBuf>) -> Self {
        Self::with_ffmpeg(Some(cache_root.into()), PathBuf::from(ffmpeg_binary()))
    }

    /// 不带缓存（每次真的抽帧）。
    #[must_use]
    pub fn uncached() -> Self {
        Self::with_ffmpeg(None, PathBuf::from(ffmpeg_binary()))
    }

    /// 显式指定 ffmpeg 与缓存根（判据用它注入"不存在的 ffmpeg"来验降级可见）。
    #[must_use]
    pub fn with_ffmpeg(cache_root: Option<PathBuf>, ffmpeg: impl Into<PathBuf>) -> Self {
        Self {
            cache_root,
            ffmpeg: ffmpeg.into(),
        }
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

    /// 某请求的缓存绝对路径（无缓存根时 `None`）。
    #[must_use]
    pub fn cache_path(&self, request: &ThumbnailRequest) -> Option<PathBuf> {
        self.cache_root
            .as_ref()
            .map(|root| root.join(thumbnail_cache_relative_path(request)))
    }

    /// 渲染一张缩略图，并报告**是否命中缓存**。
    ///
    /// 顺序刻意是"**先查缓存、再看素材**"：缓存命中完全不碰源文件（素材移走/断网照旧可用），
    /// 判据因此可以用"删掉源文件再取一次"证明这次没有偷偷调 ffmpeg。
    ///
    /// # Errors
    /// - [`MediaError::InvalidMediaRequest`]：尺寸为 0 或位置为负；
    /// - [`MediaError::FfmpegUnavailable`]：没有可用的 ffmpeg（显式失败，不静默跳过）；
    /// - [`MediaError::FfmpegFailed`]：ffmpeg 非零退出（stderr 截断带回）；
    /// - [`MediaError::ThumbnailMalformed`]：没产出文件、不是 PNG、或缓存内容坏了；
    /// - [`MediaError::ThumbnailSizeMismatch`]：产物尺寸不等于请求尺寸；
    /// - [`MediaError::Io`]：读写落盘失败。
    pub fn render_cached(
        &self,
        request: &ThumbnailRequest,
        asset_path: &Path,
    ) -> Result<(ThumbnailImage, bool), MediaError> {
        request.validate()?;
        if let Some(path) = self.cache_path(request) {
            match std::fs::read(&path) {
                Ok(bytes) => {
                    // 坏缓存**不许**被当成"没缓存"（否则它会一直被覆盖、现场证据消失），
                    // 也不许被当成"一张图"直接交给界面。
                    let (width, height) =
                        png_dimensions(&bytes).ok_or_else(|| MediaError::ThumbnailMalformed {
                            detail: format!("缓存文件不是合法的 PNG：{}", path.display()),
                        })?;
                    self.check_size(request, width, height)?;
                    let image = ThumbnailImage {
                        width,
                        height,
                        at_micros: request.at_micros(),
                        png_bytes: bytes,
                    };
                    return Ok((image, true));
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(MediaError::Io { path, source }),
            }
        }
        Ok((self.render_uncached(request, asset_path)?, false))
    }

    /// 真的抽一帧（不查缓存、不写缓存）—— 产物已经过 PNG 结构与尺寸校验。
    ///
    /// # Errors
    /// 同 [`Self::render_cached`]（缓存读写相关的除外）。
    pub fn render_uncached(
        &self,
        request: &ThumbnailRequest,
        asset_path: &Path,
    ) -> Result<ThumbnailImage, MediaError> {
        request.validate()?;
        // 输出先落 `.partial`：校验通过才改名进缓存（坏图不许进缓存）。
        let target = match self.cache_path(request) {
            Some(path) => path,
            // 无缓存时也要有个确定的落点：按"进程 + 线程"分目录，避免并行判据互相覆盖。
            None => std::env::temp_dir()
                .join(format!(
                    "draftlink-thumb-{}-{:?}",
                    std::process::id(),
                    std::thread::current().id()
                ))
                .join(thumbnail_cache_relative_path(request)),
        };
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|source| MediaError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let partial = partial_path(&target);
        let _ = std::fs::remove_file(&partial);

        let argv = thumbnail_argv(&self.ffmpeg, asset_path, request, &partial)?;
        let Some((program, args)) = argv.split_first() else {
            return Err(MediaError::FfmpegUnavailable {
                hint: "抽帧没有给出任何 ffmpeg 参数".to_string(),
                env: FFMPEG_ENV,
            });
        };
        match Command::new(program).args(args).output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let _ = std::fs::remove_file(&partial);
                return Err(MediaError::FfmpegFailed {
                    code: out.status.code().unwrap_or(-1),
                    stderr: truncate(&String::from_utf8_lossy(&out.stderr)),
                });
            }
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
        }

        let bytes = std::fs::read(&partial).map_err(|source| {
            let _ = std::fs::remove_file(&partial);
            MediaError::ThumbnailMalformed {
                detail: format!(
                    "ffmpeg 报告成功却没有产出缩略图（{}）：{source}。位置可能超出素材时长（WS3-02）",
                    partial.display()
                ),
            }
        })?;
        let (width, height) =
            png_dimensions(&bytes).ok_or_else(|| MediaError::ThumbnailMalformed {
                detail: format!(
                    "ffmpeg 的产物不是合法的 PNG（{} 字节，路径 {}）",
                    bytes.len(),
                    partial.display()
                ),
            })?;
        // 尺寸不符 **不许** 进缓存，也不许当成"差不多能用"。
        if let Err(err) = self.check_size(request, width, height) {
            let _ = std::fs::remove_file(&partial);
            return Err(err);
        }
        // 只有校验通过的完整文件才会出现在缓存路径上。
        if self.cache_root.is_some() {
            std::fs::rename(&partial, &target).map_err(|source| MediaError::Io {
                path: target.clone(),
                source,
            })?;
        } else {
            let _ = std::fs::remove_file(&partial);
        }
        Ok(ThumbnailImage {
            width,
            height,
            at_micros: request.at_micros(),
            png_bytes: bytes,
        })
    }

    /// 尺寸校验（请求尺寸是契约，实际尺寸是事实，两者必须相等）。
    fn check_size(
        &self,
        request: &ThumbnailRequest,
        width: u32,
        height: u32,
    ) -> Result<(), MediaError> {
        if width == request.width && height == request.height {
            return Ok(());
        }
        Err(MediaError::ThumbnailSizeMismatch {
            requested_width: request.width,
            requested_height: request.height,
            actual_width: width,
            actual_height: height,
        })
    }
}

impl ThumbnailRenderer for FfmpegThumbnailRenderer {
    fn render(
        &self,
        request: &ThumbnailRequest,
        asset_path: &Path,
    ) -> Result<ThumbnailImage, MediaError> {
        self.render_cached(request, asset_path)
            .map(|(image, _from_cache)| image)
    }
}

/// 便捷函数形式（**不带缓存**，每次都真的抽帧）。
///
/// # Errors
/// 同 [`FfmpegThumbnailRenderer::render_cached`]。
pub fn render_thumbnail(
    request: &ThumbnailRequest,
    asset_path: &Path,
) -> Result<ThumbnailImage, MediaError> {
    FfmpegThumbnailRenderer::uncached().render(request, asset_path)
}

/// `.partial` 中间件路径（后缀插在最后那个扩展名**之前**，与代理执行器同一规则）。
fn partial_path(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "thumb".to_string());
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

    fn request(at_micros: i64, width: u32, height: u32) -> ThumbnailRequest {
        ThumbnailRequest {
            asset_id: "sha256:abc".to_string(),
            at: Rational::micros(at_micros),
            width,
            height,
        }
    }

    /// 时间码：整数运算、零漂移、往返恒等（含 24 小时以上的时数不进位到天）。
    #[test]
    fn the_timecode_round_trips_without_any_float() {
        assert_eq!(micros_to_timestamp(0).unwrap(), "00:00:00.000000");
        assert_eq!(micros_to_timestamp(1).unwrap(), "00:00:00.000001");
        assert_eq!(micros_to_timestamp(1_500_000).unwrap(), "00:00:01.500000");
        assert_eq!(
            micros_to_timestamp(3_599_999_999).unwrap(),
            "00:59:59.999999"
        );
        assert_eq!(
            micros_to_timestamp(3_600_000_000).unwrap(),
            "01:00:00.000000"
        );
        assert_eq!(
            micros_to_timestamp(90_061_500_000).unwrap(),
            "25:01:01.500000",
            "超过一天时小时继续累加（素材可以比一天长）"
        );
        for micros in [
            0i64,
            1,
            999_999,
            1_000_000,
            1_000_001,
            33_366,
            100_100,
            3_600_000_000,
            90_061_500_000,
        ] {
            let text = micros_to_timestamp(micros).unwrap();
            assert_eq!(
                parse_timestamp(&text),
                Some(micros),
                "{micros} 微秒 → {text} → 必须回到同一个值"
            );
        }
        // 负位置是显式错误（不是"从 0 开始"）。
        assert!(matches!(
            micros_to_timestamp(-1),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        // 解析器认不出来的形状返回 None（不猜）。
        for bad in [
            "",
            "1:2",
            "1:2:3:4",
            "00:60:00.000000",
            "00:00:61.000000",
            "x",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad:?} 不该被解析成功");
        }
        // 亚微秒归一：`Rational` 的单位是**微秒**（`Rational::micros` = `new(us, 1)`），
        // 因此 1e6/3 微秒会下取整到 333333。
        let finer = ThumbnailRequest {
            asset_id: "a".to_string(),
            at: Rational::new(1_000_000, 3).unwrap(),
            width: 8,
            height: 8,
        };
        assert_eq!(finer.at_micros(), 333_333);
        // 真正的"亚微秒"（不足 1 微秒）会被下取整到 0 —— 文档里写明的归一化。
        let sub_micro = ThumbnailRequest {
            asset_id: "a".to_string(),
            at: Rational::new(1, 3).unwrap(),
            width: 8,
            height: 8,
        };
        assert_eq!(sub_micro.at_micros(), 0);
    }

    /// PNG 结构校验：签名 / IHDR / 尺寸都要对，任何一处不对都返回 `None`。
    #[test]
    fn png_structure_validation_rejects_almost_pngs() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&PNG_SIGNATURE);
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&160u32.to_be_bytes());
        bytes.extend_from_slice(&90u32.to_be_bytes());
        assert_eq!(png_dimensions(&bytes), Some((160, 90)));

        // 签名错
        let mut broken = bytes.clone();
        if let Some(first) = broken.first_mut() {
            *first = 0;
        }
        assert_eq!(png_dimensions(&broken), None);
        // 第一个块不是 IHDR
        let mut wrong_chunk = bytes.clone();
        wrong_chunk.truncate(16);
        wrong_chunk.extend_from_slice(b"IDAT");
        assert_eq!(png_dimensions(&wrong_chunk), None);
        // 截断
        assert_eq!(png_dimensions(&bytes[..20]), None);
        // 尺寸为 0
        let mut zero = bytes.clone();
        for slot in zero.iter_mut().skip(16).take(4) {
            *slot = 0;
        }
        assert_eq!(png_dimensions(&zero), None);
        assert_eq!(png_dimensions(b"not a png at all"), None);
    }

    /// 请求非法 ⇒ 显式拒绝（不猜尺寸、不把负位置当成 0）。
    #[test]
    fn degenerate_requests_are_refused_instead_of_guessed() {
        assert!(matches!(
            request(0, 0, 90).validate(),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        assert!(matches!(
            request(0, 160, 0).validate(),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        assert!(matches!(
            request(-1, 160, 90).validate(),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
        let err = thumbnail_argv(
            Path::new("ffmpeg"),
            Path::new("D:/media/a.mp4"),
            &request(0, 0, 90),
            Path::new("D:/cache/t.png"),
        )
        .expect_err("尺寸为 0 必须被拒");
        assert!(
            matches!(err, MediaError::InvalidMediaRequest { .. }),
            "{err:?}"
        );
    }

    /// argv：**顺序由这个函数保证**（`-ss` 是输入选项 ⇒ 在 `-i` 之前；其余在之后）。
    #[test]
    fn the_argv_puts_the_seek_before_the_input_and_output_options_after_it() {
        let argv = thumbnail_argv(
            Path::new("ffmpeg"),
            Path::new("D:/media/a.mp4"),
            &request(1_500_000, 160, 90),
            Path::new("D:/cache/t.partial.png"),
        )
        .unwrap();
        let text: Vec<String> = argv
            .iter()
            .map(|part| part.to_string_lossy().into_owned())
            .collect();
        assert_eq!(text.first().map(String::as_str), Some("ffmpeg"));
        let seek = text.iter().position(|p| p == "-ss").expect("必须有 -ss");
        let input = text.iter().position(|p| p == "-i").expect("必须有 -i");
        assert_eq!(
            text.get(seek + 1).map(String::as_str),
            Some("00:00:01.500000"),
            "时间码必须是整数运算产出的那个文本"
        );
        assert!(seek < input, "-ss 是输入选项，必须在 -i 之前：{text:?}");
        assert_eq!(
            text.get(input + 1).map(String::as_str),
            Some("D:/media/a.mp4")
        );
        for option in ["-an", "-frames:v", "-vf", "-f", "-vcodec"] {
            let position = text.iter().position(|p| p == option).expect(option);
            assert!(
                position > input,
                "{option} 是输出选项，必须在 -i 之后：{text:?}"
            );
        }
        assert!(text.iter().any(|p| p == "scale=160:90"), "{text:?}");
        assert_eq!(
            text.last().map(String::as_str),
            Some("D:/cache/t.partial.png"),
            "输出路径必须排在最后"
        );
        for option in GLOBAL_FFMPEG_OPTIONS {
            let position = text.iter().position(|p| p == option).expect(option);
            assert!(
                position < input,
                "全局选项 {option} 必须在 -i 之前：{text:?}"
            );
        }
        // 同一请求 ⇒ 逐字节相同的 argv（缓存与判据都依赖它）。
        assert_eq!(
            thumbnail_argv(
                Path::new("ffmpeg"),
                Path::new("D:/media/a.mp4"),
                &request(1_500_000, 160, 90),
                Path::new("D:/cache/t.partial.png"),
            )
            .unwrap(),
            argv
        );
    }

    /// 缓存键：五个分量都在里面；路径安全；文件名是完整 sha256。
    #[test]
    fn the_cache_key_covers_every_dimension_and_the_path_is_safe() {
        let base = thumbnail_cache_key(&request(1_500_000, 160, 90));
        assert_ne!(base, thumbnail_cache_key(&request(1_500_001, 160, 90)));
        assert_ne!(base, thumbnail_cache_key(&request(1_500_000, 161, 90)));
        assert_ne!(base, thumbnail_cache_key(&request(1_500_000, 160, 91)));
        let mut other_asset = request(1_500_000, 160, 90);
        other_asset.asset_id = "sha256:def".to_string();
        assert_ne!(base, thumbnail_cache_key(&other_asset));
        assert!(
            base.contains(&format!("v{THUMBNAIL_FORMAT_VERSION}")),
            "{base}"
        );

        let path = thumbnail_cache_relative_path(&other_asset);
        assert!(path.starts_with("thumbnails/"), "{path}");
        assert!(!path.contains(".."), "{path}");
        assert!(!path.contains(':'), "Windows 文件名不许有冒号：{path}");
        assert!(path.ends_with(THUMBNAIL_CACHE_SUFFIX), "{path}");
        let stem = path
            .trim_start_matches("thumbnails/")
            .split('/')
            .nth(1)
            .unwrap()
            .trim_end_matches(THUMBNAIL_CACHE_SUFFIX);
        assert_eq!(stem.len(), 64, "缓存文件名必须是完整 sha256：{path}");
    }

    /// **L2 属性**：时间码往返恒等 + 归一化后只差亚微秒的请求共用缓存键。
    mod timecode_and_key_properties {
        use super::super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn the_timecode_is_a_bijection_on_micros(micros in 0i64..100_000_000_000) {
                let text = micros_to_timestamp(micros).unwrap();
                prop_assert_eq!(parse_timestamp(&text), Some(micros));
                // 形状：HH:MM:SS.ffffff（两位时、两位分、两位秒、六位微秒）。
                let (clock, fraction) = text.split_once('.').unwrap();
                prop_assert_eq!(fraction.len(), 6);
                prop_assert_eq!(clock.split(':').count(), 3);
                // 字典序 == 时间序（日志按文本排序也说得通）。
                if micros > 0 {
                    prop_assert!(micros_to_timestamp(micros - 1).unwrap() < text);
                }
            }

            #[test]
            fn sub_microsecond_offsets_share_the_same_key(
                numerator in 0i64..1_000_000,
                width in 1u32..4096,
                height in 1u32..4096,
            ) {
                let base = ThumbnailRequest {
                    asset_id: "sha256:x".to_string(),
                    at: Rational::micros(numerator),
                    width,
                    height,
                };
                // 同一个微秒位置的**不同有理数表示** ⇒ 同一份缓存（送给 ffmpeg 的时间码相同）。
                let same = ThumbnailRequest {
                    at: Rational::new(numerator.saturating_mul(1001), 1001).unwrap(),
                    ..base.clone()
                };
                prop_assert_eq!(same.at_micros(), numerator);
                prop_assert_eq!(thumbnail_cache_key(&base), thumbnail_cache_key(&same));
                // 尺寸或位置变了 ⇒ 必须是另一份（否则会拿到错尺寸/错帧的图）。
                let resized = ThumbnailRequest {
                    width: width.saturating_add(1),
                    ..base.clone()
                };
                prop_assert_ne!(thumbnail_cache_key(&base), thumbnail_cache_key(&resized));
                let moved = ThumbnailRequest {
                    at: Rational::micros(numerator.saturating_add(1)),
                    ..base.clone()
                };
                prop_assert_ne!(thumbnail_cache_key(&base), thumbnail_cache_key(&moved));
                prop_assert!(base.validate().is_ok());
            }
        }
    }
}
