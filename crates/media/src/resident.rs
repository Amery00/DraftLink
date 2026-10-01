//! **常驻解码器**（播放级的解码吞吐；`known-gaps.md` 的 **G-76 ④**，B2/IT11）。
//!
//! [`crate::decode`] 那一版**每帧起一次 ffmpeg**：正确、确定、可判，但吞吐不是播放级的。
//! 实测（本机，320×240 的 `testsrc`，30fps，120 帧）：
//!
//! | 取帧路径 | 每帧耗时 | 120 帧的进程数 |
//! |---|---|---|
//! | 每帧一次 `ffmpeg -ss …`（旧路径） | **88.66 ms** | 120 |
//! | 一个常驻进程顺序读（本模块） | **0.97 ms** | **1** |
//!
//! 预算（60fps）是 **16.6 ms/帧**：旧路径超预算 5 倍以上，常驻路径余量 17 倍。
//! 也就是说：**"60fps"不再只靠提前量 + 缓存，也可以靠吞吐本身**。
//!
//! # 三条设计决定（每条都有对应判据）
//!
//! 1. **按帧号顺序读**：常驻进程从素材开头顺序吐帧，"要第 i 帧"就往前读到第 i 帧。
//!    帧号由 [`crate::decode::frame_index_at`] 算（取帧语义只有一处实现，见那里的 B-66）。
//!    往前跳的代价是**要读掉中间的帧**（`discarded` 会计可见），但每帧只要 1 ms 上下。
//! 2. **回看走环形缓冲**：已经吐出去的最近若干帧留在环里，往回看（回放、预取打乱顺序、
//!    播放头抖动）走**内存拷贝**而不是重启进程。环有**帧数**与**字节**两个上界
//!    （4K 素材一帧 25 MB，只按帧数限容会吃掉几百 MB）。
//! 3. **环不够才重启进程**：用 `-ss <该帧起点>` 重开一个进程再读一帧，代价是一次进程启动
//!    （几十毫秒），因此**记数**（`restarts`）—— 随机跳转贵在哪，一眼看得见。
//!
//! # 诚实边界（写给下一个改这里的人）
//!
//! - 这里是**单线程、按需读**：没有解码线程、没有"提前解好"的缓冲。
//!   真实播放器通常还要一个**解码线程 + 环形缓冲**把读取与被显示解耦；本模块把
//!   "读到哪一帧"做成显式游标，正是为了将来接线程时不必改语义（登记在 G-76 ④）；
//! - **常驻进程的 stderr 被丢弃**（`Stdio::null()`）：长驻进程若把 stderr 管道写满会**死锁**
//!   在写端。代价是失败信息只有"读到 0 字节"与退出码 —— 因此把"流提前结束"做成
//!   一条**响亮**的错误（[`MediaError::FrameStreamEnded`]），并在判据里指向一个垃圾文件验证它；
//! - **不合成、不上屏**：本模块只到"像素到手"为止（G-76 ②⑤）；
//! - 顺序读的前提仍是**素材内位置随时间单调**（轨道内的正常播放）。跨素材、跨轨道的
//!   层切换由调用方（[`crate::decode::LayerDecoder`]）按资产分池处理。

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

use crate::decode::{FrameRequest, FrameSource, ResolvedAsset};
use crate::error::MediaError;
use crate::proxy_plan::GLOBAL_FFMPEG_OPTIONS;
use crate::proxy_run::{ffmpeg_binary, FFMPEG_ENV};
use crate::thumbnail::micros_to_timestamp;

/// 环形缓冲默认保留的帧数（回看多少帧不必重启进程）。
pub const DEFAULT_RING_FRAMES: usize = 8;

/// 环形缓冲默认的字节上界（64 MiB：4K 的 `RGB24` 一帧约 25 MB，因此最多两三帧）。
pub const DEFAULT_RING_BYTES: usize = 64 * 1024 * 1024;

/// 一个常驻解码器要解的目标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResidentSpec {
    /// 素材 id（池按它分池）。
    pub asset_id: String,
    /// 本地文件路径（代理 / 原件 / 远端本地缓存 —— 由调用方解析好）。
    pub path: PathBuf,
    /// 输出宽。
    pub width: u32,
    /// 输出高。
    pub height: u32,
}

impl ResidentSpec {
    /// 构造。
    #[must_use]
    pub fn new(
        asset_id: impl Into<String>,
        path: impl Into<PathBuf>,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            asset_id: asset_id.into(),
            path: path.into(),
            width,
            height,
        }
    }

    /// 一帧的字节数（`RGB24`）。
    #[must_use]
    pub fn frame_bytes(&self) -> usize {
        let pixels = u64::from(self.width).saturating_mul(u64::from(self.height));
        usize::try_from(pixels.saturating_mul(3)).unwrap_or(usize::MAX)
    }
}

/// **一条按顺序吐帧的流**（可注入）。
///
/// 真实实现是 ffmpeg 子进程的 stdout（[`FfmpegResident`]）；判据用确定性的假实现，
/// 因此"游标 + 环 + 重启"的会计等式**不依赖 ffmpeg**，在没有 ffmpeg 的 CI 上照样在跑
/// （与 [`crate::decode::FrameSource`] 同一个套路）。
pub trait ResidentStream {
    /// 读下一帧（长度必须恰好 `bytes`）。
    ///
    /// # Errors
    /// [`MediaError::FrameStreamEnded`]：流结束（进程退出 / 素材坏了 / EOF）。
    fn next_frame(&mut self, bytes: usize) -> Result<Vec<u8>, MediaError>;

    /// 从某一时刻**重新开始**（真实实现 = 重开进程并 `-ss`）。
    ///
    /// # Errors
    /// 同 [`Self::next_frame`]（重开失败同样是显式错误）。
    fn restart_at(&mut self, at_micros: i64) -> Result<(), MediaError>;
}

/// 常驻解码器的会计口径。
///
/// 恒等式（有 L1/L2 判据）：
///
/// ```text
/// reads == (returns_fresh + discarded)          读出来的帧要么交出去、要么被跳过
/// returns == returns_fresh + replays            交出去的帧要么是新读的、要么来自环
/// restarts <= spawns                            重启必须发生在已经开过的进程上
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResidentStats {
    /// 开过几个常驻进程（含重启）。
    pub spawns: u64,
    /// 从环里回看的次数（没有读、没有重启）。
    pub replays: u64,
    /// 重启进程的次数（往回跳超出环）。
    pub restarts: u64,
    /// 从流里成功读出的帧数（含被跳过的）。
    pub reads: u64,
    /// 读出来但没交出去的帧数（为了让游标前进而跳过的）。
    pub discarded: u64,
    /// 交出去的帧数（新读的 + 环里回看的）。
    pub returns: u64,
    /// 交出去的帧里**新读出来的**那些。
    pub returns_fresh: u64,
    /// 读出的总字节数。
    pub bytes_read: u64,
    /// 因为超过帧数上界被挤出环的帧数。
    pub ring_evictions: u64,
    /// 环里当前保留的帧数。
    pub ring_len: u64,
    /// 环里当前占用的字节数。
    pub ring_bytes: u64,
}

impl ResidentStats {
    /// 平均每交出一帧读了几帧（千分比；1.000 = 每帧读一帧）。
    ///
    /// "顺序播放"的这一项应当接近 1000‰ 而**不超过**（超过说明同一个源帧被反复读，
    /// 即环没兜住）—— 判据拿它当"环有没有起作用"的读数。
    #[must_use]
    pub fn read_per_return_permille(&self) -> u64 {
        if self.returns == 0 {
            return 0;
        }
        self.reads.saturating_mul(1000) / self.returns
    }
}

/// 一个素材的常驻游标：**按帧号顺序读 + 环形缓冲 + 环不够才重启**。
pub struct ResidentCursor<S: ResidentStream> {
    stream: S,
    spec: ResidentSpec,
    /// 下一个要读的帧号（== 已经读出来的帧数）。
    cursor: i64,
    ring: Vec<(i64, Vec<u8>)>,
    ring_frames: usize,
    ring_bytes_cap: usize,
    ring_bytes: usize,
    stats: ResidentStats,
}

impl<S: ResidentStream> std::fmt::Debug for ResidentCursor<S> {
    /// 手写而不用 `derive`（流不要求 `Debug`，与 `LayerDecoder` 同一个理由）。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResidentCursor")
            .field("asset_id", &self.spec.asset_id)
            .field("cursor", &self.cursor)
            .field("ring_len", &self.ring.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl<S: ResidentStream> ResidentCursor<S> {
    /// 用一个已经打开的流建游标（流当前必须在**素材开头**）。
    #[must_use]
    pub fn new(stream: S, spec: ResidentSpec) -> Self {
        Self {
            stream,
            spec,
            cursor: 0,
            ring: Vec::new(),
            ring_frames: DEFAULT_RING_FRAMES,
            ring_bytes_cap: DEFAULT_RING_BYTES,
            ring_bytes: 0,
            stats: ResidentStats {
                spawns: 1,
                ..ResidentStats::default()
            },
        }
    }

    /// 换环形缓冲的两个上界（链式；判据用它把失效形态做出来）。
    #[must_use]
    pub fn with_ring(mut self, frames: usize, bytes: usize) -> Self {
        self.ring_frames = frames;
        self.ring_bytes_cap = bytes;
        self.trim_ring();
        self
    }

    /// 素材。
    #[must_use]
    pub fn spec(&self) -> &ResidentSpec {
        &self.spec
    }

    /// 下一个要读的帧号。
    #[must_use]
    pub fn cursor(&self) -> i64 {
        self.cursor
    }

    /// 会计快照（把环的当前占用也带上，判据不必分别读）。
    #[must_use]
    pub fn stats(&self) -> ResidentStats {
        ResidentStats {
            ring_len: u64::try_from(self.ring.len()).unwrap_or(u64::MAX),
            ring_bytes: u64::try_from(self.ring_bytes).unwrap_or(u64::MAX),
            ..self.stats
        }
    }

    /// 环里当前保留的帧号（升序；判据用它看"回看窗口"有多大）。
    #[must_use]
    pub fn ring_indices(&self) -> Vec<i64> {
        self.ring.iter().map(|(index, _)| *index).collect()
    }

    /// 取第 `index` 帧的像素。
    ///
    /// 三种路径，优先级从便宜到贵：
    /// ① 环里有 ⇒ `replays` + 1，一次拷贝；
    /// ② 环外但在游标前面/正好 ⇒ 顺序读过去（中间那些记 `discarded`）；
    /// ③ 已经读过头了 ⇒ 用 `start_micros` 重启进程（`restarts` + 1，`spawns` + 1）。
    ///
    /// # Errors
    /// - [`MediaError::InvalidMediaRequest`]：帧号为负；
    /// - [`MediaError::FrameStreamEnded`]：流提前结束（**不返回空帧**）。
    pub fn frame_at_index(&mut self, index: i64, start_micros: i64) -> Result<Vec<u8>, MediaError> {
        if index < 0 {
            return Err(MediaError::InvalidMediaRequest {
                detail: format!("常驻解码的帧号不能是负数：{index}"),
            });
        }
        // ① 环里回看（最便宜）。
        if let Some(position) = self.ring.iter().position(|(held, _)| *held == index) {
            let rgb = self
                .ring
                .get(position)
                .map(|(_, rgb)| rgb.clone())
                .ok_or_else(|| MediaError::InvalidMediaRequest {
                    detail: format!("环里第 {index} 帧在取用时不见了"),
                })?;
            self.stats.replays = self.stats.replays.saturating_add(1);
            self.stats.returns = self.stats.returns.saturating_add(1);
            return Ok(rgb);
        }
        // ③ 已经读过头了 ⇒ 只能重启（代价：一次进程启动）。
        if index < self.cursor {
            self.stream.restart_at(start_micros)?;
            self.stats.restarts = self.stats.restarts.saturating_add(1);
            self.stats.spawns = self.stats.spawns.saturating_add(1);
            self.cursor = index;
            self.ring.clear();
            self.ring_bytes = 0;
        }
        // ② 顺序读到目标帧；中间那些是"为了让游标前进"而读掉的。
        let bytes = self.spec.frame_bytes();
        while self.cursor < index {
            let skipped = self.stream.next_frame(bytes)?;
            self.stats.reads = self.stats.reads.saturating_add(1);
            self.stats.bytes_read = self
                .stats
                .bytes_read
                .saturating_add(u64::try_from(skipped.len()).unwrap_or(u64::MAX));
            self.stats.discarded = self.stats.discarded.saturating_add(1);
            self.cursor = self.cursor.saturating_add(1);
            // 跳过的帧不进环：环是"刚看过的窗口"，不是"读过的全部"。
        }
        // 走到这里 `cursor == index`（环命中与重启两条分支都保证 `cursor <= index`）。
        let rgb = self.stream.next_frame(bytes)?;
        self.stats.reads = self.stats.reads.saturating_add(1);
        self.stats.bytes_read = self
            .stats
            .bytes_read
            .saturating_add(u64::try_from(rgb.len()).unwrap_or(u64::MAX));
        self.stats.returns = self.stats.returns.saturating_add(1);
        self.stats.returns_fresh = self.stats.returns_fresh.saturating_add(1);
        self.cursor = self.cursor.saturating_add(1);
        self.push_ring(index, rgb.clone());
        Ok(rgb)
    }

    /// 把一帧放进环（并保持在两个上界之内）。
    fn push_ring(&mut self, index: i64, rgb: Vec<u8>) {
        self.ring_bytes = self.ring_bytes.saturating_add(rgb.len());
        self.ring.push((index, rgb));
        self.trim_ring();
    }

    /// 把环修剪到两个上界之内（丢掉最旧的）。
    fn trim_ring(&mut self) {
        while self.ring.len() > self.ring_frames
            || (self.ring_bytes > self.ring_bytes_cap && self.ring.len() > 1)
        {
            if self.ring.is_empty() {
                break;
            }
            let (_, dropped) = self.ring.remove(0);
            self.ring_bytes = self.ring_bytes.saturating_sub(dropped.len());
            self.stats.ring_evictions = self.stats.ring_evictions.saturating_add(1);
        }
    }
}

/// **真实实现**：一个长驻 ffmpeg，顺序把 `RGB24` 帧写到 stdout。
pub struct FfmpegResident {
    ffmpeg: PathBuf,
    child: Option<Child>,
    stdout: Option<ChildStdout>,
    spec: ResidentSpec,
}

impl std::fmt::Debug for FfmpegResident {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FfmpegResident")
            .field("ffmpeg", &self.ffmpeg)
            .field("asset_id", &self.spec.asset_id)
            .field("has_child", &self.child.is_some())
            .finish_non_exhaustive()
    }
}

impl FfmpegResident {
    /// 用默认 ffmpeg 打开（`DRAFTLINK_FFMPEG` → PATH）。
    ///
    /// # Errors
    /// 见 [`Self::with_ffmpeg`]。
    pub fn open(spec: ResidentSpec) -> Result<Self, MediaError> {
        Self::with_ffmpeg(PathBuf::from(ffmpeg_binary()), spec)
    }

    /// 用指定的 ffmpeg 打开（判据用它注入不存在的路径）。
    ///
    /// # Errors
    /// - [`MediaError::FfmpegUnavailable`]：可执行文件不存在 / 不可执行；
    /// - [`MediaError::InvalidMediaRequest`]：尺寸为 0 或路径为空；
    /// - [`MediaError::Io`]：进程起不来。
    pub fn with_ffmpeg(ffmpeg: impl Into<PathBuf>, spec: ResidentSpec) -> Result<Self, MediaError> {
        let ffmpeg = ffmpeg.into();
        let mut resident = Self {
            ffmpeg,
            child: None,
            stdout: None,
            spec,
        };
        resident.spawn(0)?;
        Ok(resident)
    }

    /// 常驻进程是否还活着（判据用它验"关掉之后真的不在了"）。
    ///
    /// 需要 `&mut self`：`try_wait` 会顺带回收已退出的子进程（那正是我们想知道的）。
    #[must_use]
    pub fn is_running(&mut self) -> bool {
        matches!(
            self.child.as_mut().map(std::process::Child::try_wait),
            Some(Ok(None))
        )
    }

    /// 主动关闭（杀掉子进程并等它退出；判据与池的清理都走它）。
    pub fn close(&mut self) {
        self.stdout = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// 起一个进程（`at_micros == 0` ⇒ 从头开始）。
    fn spawn(&mut self, at_micros: i64) -> Result<(), MediaError> {
        self.close();
        let argv = resident_argv(&self.ffmpeg, &self.spec, at_micros)?;
        let Some((program, args)) = argv.split_first() else {
            return Err(MediaError::FfmpegUnavailable {
                hint: "常驻解码没有给出任何 ffmpeg 参数".to_string(),
                env: FFMPEG_ENV,
            });
        };
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // stderr 刻意丢弃：长驻进程把 stderr 管道写满会死锁在写端（见模块文档）。
            .stderr(Stdio::null());
        let mut child = match command.spawn() {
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
        let stdout = child.stdout.take();
        self.child = Some(child);
        self.stdout = stdout;
        Ok(())
    }
}

impl ResidentStream for FfmpegResident {
    fn next_frame(&mut self, bytes: usize) -> Result<Vec<u8>, MediaError> {
        let mut buffer = vec![0u8; bytes];
        let stdout = self
            .stdout
            .as_mut()
            .ok_or_else(|| MediaError::FrameStreamEnded {
                asset_id: self.spec.asset_id.clone(),
                frames_read: 0,
                hint: "常驻进程的 stdout 已经关闭".to_string(),
            })?;
        let mut filled = 0usize;
        while filled < bytes {
            // `get_mut` 而不是 `[..]`：媒体层不许有切片 panic 路径（workspace lint）。
            let Some(rest) = buffer.get_mut(filled..) else {
                return Err(MediaError::InvalidMediaRequest {
                    detail: format!("读帧缓冲的长度不对：{filled} 越过了 {bytes}"),
                });
            };
            match stdout.read(rest) {
                Ok(0) => {
                    // 进程退出或素材读完了：**显式失败**，绝不把半截缓冲当成一帧。
                    let code = self
                        .child
                        .as_mut()
                        .and_then(|child| child.try_wait().ok().flatten())
                        .and_then(|status| status.code());
                    let hint = match code {
                        Some(code) => format!("ffmpeg 已退出（退出码 {code}）"),
                        None => "ffmpeg 还在跑却不再输出（素材只有这些帧？）".to_string(),
                    };
                    return Err(MediaError::FrameStreamEnded {
                        asset_id: self.spec.asset_id.clone(),
                        frames_read: 0,
                        hint: format!("{hint}；期望 {bytes} 字节，只读到 {filled}"),
                    });
                }
                Ok(read) => filled = filled.saturating_add(read),
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(source) => {
                    return Err(MediaError::Io {
                        path: self.spec.path.clone(),
                        source,
                    });
                }
            }
        }
        Ok(buffer)
    }

    fn restart_at(&mut self, at_micros: i64) -> Result<(), MediaError> {
        self.spawn(at_micros)
    }
}

impl Drop for FfmpegResident {
    fn drop(&mut self) {
        // 常驻进程必须随对象一起消失：留一个孤儿 ffmpeg 会在后台一直解码（数据与 CPU 都在漏）。
        self.close();
    }
}

/// 常驻解码的 argv：`ffmpeg <全局> [-ss <起点>] -i <输入> <输出选项> -`。
///
/// 与 [`crate::decode::frame_argv`] 的区别只有一处：**没有 `-frames:v 1`** ——
/// 这个进程要一直吐帧（顺序读）。`-ss` 仍然必须在 `-i` 之前（B-54 的教训）。
///
/// # Errors
/// [`MediaError::InvalidMediaRequest`]：尺寸为 0、序号为负。
pub fn resident_argv(
    ffmpeg: &Path,
    spec: &ResidentSpec,
    at_micros: i64,
) -> Result<Vec<OsString>, MediaError> {
    if spec.width == 0 || spec.height == 0 {
        return Err(MediaError::InvalidMediaRequest {
            detail: format!("解码尺寸必须是正整数，收到 {}×{}", spec.width, spec.height),
        });
    }
    let mut argv: Vec<OsString> = Vec::with_capacity(GLOBAL_FFMPEG_OPTIONS.len() + 16);
    argv.push(ffmpeg.as_os_str().to_os_string());
    for option in GLOBAL_FFMPEG_OPTIONS {
        argv.push(OsString::from(option));
    }
    argv.push(OsString::from("-v"));
    argv.push(OsString::from("error"));
    if at_micros > 0 {
        argv.push(OsString::from("-ss"));
        argv.push(OsString::from(micros_to_timestamp(at_micros)?));
    }
    argv.push(OsString::from("-i"));
    argv.push(spec.path.as_os_str().to_os_string());
    argv.push(OsString::from("-an"));
    argv.push(OsString::from("-vf"));
    argv.push(OsString::from(format!(
        "scale={}:{}",
        spec.width, spec.height
    )));
    for option in ["-f", "rawvideo", "-pix_fmt", "rgb24", "-"] {
        argv.push(OsString::from(option));
    }
    Ok(argv)
}

/// **一个素材一个常驻进程**的池。
///
/// 池是"播放器"需要的那一层：同一素材连续取帧**不会**每次重开进程；
/// 素材的解析结果（代理/原件/远端缓存）或目标尺寸变了 ⇒ 关掉重开，并把 `reopens` 记数
/// （"为什么偶尔卡一下"因此可归因，而不是靠猜）。
pub struct ResidentPool {
    ffmpeg: PathBuf,
    cursors: BTreeMap<String, ResidentCursor<FfmpegResident>>,
    stats: ResidentStats,
    reopens: u64,
    ring: Option<(usize, usize)>,
}

impl std::fmt::Debug for ResidentPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResidentPool")
            .field("ffmpeg", &self.ffmpeg)
            .field("open_assets", &self.cursors.len())
            .field("reopens", &self.reopens)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl ResidentPool {
    /// 用默认 ffmpeg 建池。
    #[must_use]
    pub fn new() -> Self {
        Self::with_ffmpeg(PathBuf::from(ffmpeg_binary()))
    }

    /// 用指定的 ffmpeg 建池。
    #[must_use]
    pub fn with_ffmpeg(ffmpeg: impl Into<PathBuf>) -> Self {
        Self {
            ffmpeg: ffmpeg.into(),
            cursors: BTreeMap::new(),
            stats: ResidentStats::default(),
            reopens: 0,
            ring: None,
        }
    }

    /// 当前开着的素材数。
    #[must_use]
    pub fn open_assets(&self) -> usize {
        self.cursors.len()
    }

    /// 因为"素材/尺寸变了"而**重开**的次数。
    ///
    /// 单独记它是因为它是最容易变成"偶尔卡一下"的那种次数：代理刚生成好、远端缓存文件
    /// 刚攒够、窗口尺寸变了 —— 每一次都会让那个素材的常驻进程重开（几十毫秒）。
    #[must_use]
    pub fn reopens(&self) -> u64 {
        self.reopens
    }

    /// 会计快照：**池自己的**（重开）与**各游标累计的**（读/回看/重启）合在一起。
    #[must_use]
    pub fn stats(&self) -> ResidentStats {
        let mut total = self.stats;
        for cursor in self.cursors.values() {
            let local = cursor.stats();
            total.spawns = total.spawns.saturating_add(local.spawns);
            total.replays = total.replays.saturating_add(local.replays);
            total.restarts = total.restarts.saturating_add(local.restarts);
            total.reads = total.reads.saturating_add(local.reads);
            total.discarded = total.discarded.saturating_add(local.discarded);
            total.returns = total.returns.saturating_add(local.returns);
            total.returns_fresh = total.returns_fresh.saturating_add(local.returns_fresh);
            total.bytes_read = total.bytes_read.saturating_add(local.bytes_read);
            total.ring_evictions = total.ring_evictions.saturating_add(local.ring_evictions);
            total.ring_len = total.ring_len.saturating_add(local.ring_len);
            total.ring_bytes = total.ring_bytes.saturating_add(local.ring_bytes);
        }
        total
    }

    /// 换环形缓冲的两个上界（对**之后打开**的游标生效，链式）。
    #[must_use]
    pub fn with_ring(mut self, frames: usize, bytes: usize) -> Self {
        self.ring = Some((frames, bytes));
        self
    }

    /// 取某素材第 `index` 帧的像素（必要时打开/重开该素材的常驻进程）。
    ///
    /// # Errors
    /// - [`MediaError::FfmpegUnavailable`] / [`MediaError::Io`]：进程起不来；
    /// - [`MediaError::FrameStreamEnded`]：流提前结束；
    /// - [`MediaError::InvalidMediaRequest`]：帧号为负。
    pub fn frame_at_index(
        &mut self,
        spec: &ResidentSpec,
        index: i64,
        start_micros: i64,
    ) -> Result<Vec<u8>, MediaError> {
        let needs_open = match self.cursors.get(&spec.asset_id) {
            Some(cursor) => cursor.spec() != spec,
            None => true,
        };
        if needs_open {
            if self.cursors.remove(&spec.asset_id).is_some() {
                self.reopens = self.reopens.saturating_add(1);
            }
            let stream = FfmpegResident::with_ffmpeg(&self.ffmpeg, spec.clone())?;
            let mut cursor = ResidentCursor::new(stream, spec.clone());
            if let Some((frames, bytes)) = self.ring {
                cursor = cursor.with_ring(frames, bytes);
            }
            self.cursors.insert(spec.asset_id.clone(), cursor);
        }
        let cursor = self.cursors.get_mut(&spec.asset_id).ok_or_else(|| {
            MediaError::InvalidMediaRequest {
                detail: format!("常驻池里没有 {} 的游标", spec.asset_id),
            }
        })?;
        cursor.frame_at_index(index, start_micros)
    }

    /// 关掉全部常驻进程（外壳退出、切换工程时用）。
    pub fn close_all(&mut self) {
        for (_, mut cursor) in std::mem::take(&mut self.cursors) {
            cursor.stream.close();
        }
    }
}

impl Default for ResidentPool {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ResidentPool {
    fn drop(&mut self) {
        self.close_all();
    }
}

/// 把常驻池接到 [`FrameSource`] 上，于是["缓存 + 提前量"那一套](crate::decode::LayerDecoder)
/// 可以原样用常驻解码器。
///
/// **一个真实的取舍**：常驻流是**顺序**的，而"提前量"（预取将来几帧）会**打乱请求顺序**。
/// 打乱得越远，回跳就越多 —— 回跳超出环形缓冲就要重启进程（几十毫秒）。
/// 因此：**常驻解码器自己就是提前量**，配它时应当以顺序显示路径为主。
/// 代价与数字由判据量出来（`resident_over_real_ffmpeg.rs` 里的两种配置对比），不靠猜。
pub struct ResidentFrameSource {
    pool: std::cell::RefCell<ResidentPool>,
}

impl std::fmt::Debug for ResidentFrameSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResidentFrameSource")
            .field("pool", &self.pool)
            .finish_non_exhaustive()
    }
}

impl ResidentFrameSource {
    /// 用默认 ffmpeg 建源。
    #[must_use]
    pub fn new() -> Self {
        Self::with_pool(ResidentPool::new())
    }

    /// 用给定的池建源（判据用它注入不存在的 ffmpeg、或换环形缓冲上界）。
    #[must_use]
    pub fn with_pool(pool: ResidentPool) -> Self {
        Self {
            pool: std::cell::RefCell::new(pool),
        }
    }

    /// 池的会计快照（`spawns` / `restarts` / `replays` 都在这里）。
    ///
    /// # Panics
    /// 如果同一个源正在被并行借用（本类型内部只在 `decode` 里借用一次，不会发生）。
    #[must_use]
    pub fn stats(&self) -> ResidentStats {
        self.pool.borrow().stats()
    }

    /// 关掉全部常驻进程。
    pub fn close_all(&self) {
        self.pool.borrow_mut().close_all();
    }

    /// 池里当前开着的素材数。
    #[must_use]
    pub fn open_assets(&self) -> usize {
        self.pool.borrow().open_assets()
    }
}

impl Default for ResidentFrameSource {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameSource for ResidentFrameSource {
    fn decode(
        &self,
        resolved: &ResolvedAsset,
        request: &FrameRequest,
    ) -> Result<Vec<u8>, MediaError> {
        let spec = ResidentSpec::new(
            resolved.asset_id.clone(),
            resolved.path.clone(),
            request.width(),
            request.height(),
        );
        // 借用是**短**的：池内部会读写游标并阻塞在子进程的 stdout 上，
        // 但整个 `decode` 只借用一次（没有嵌套借用 ⇒ 不会 panic）。
        let mut pool = self.pool.borrow_mut();
        pool.frame_at_index(&spec, request.frame_index, request.frame_start_micros)
    }
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use std::cell::RefCell;

    /// 确定性假流：第 i 帧 = 由 i 推出的字节；可以**重开**（回到某个起点）。
    ///
    /// 它的行为刻意与"真实 ffmpeg + `-ss` 到帧起点"一致：`restart_at` 之后读到的
    /// **就是**那一帧（真链路判据负责证明真实 ffmpeg 也是这样）。
    struct FakeStream {
        /// 下一个要吐的帧号。
        next: i64,
        /// 每帧字节数。
        bytes: usize,
        /// 记录每次读出的帧号（判据看它有没有跳读/重读）。
        reads: RefCell<Vec<i64>>,
        /// 记录每次重开的时间码。
        restarts: RefCell<Vec<i64>>,
        /// 到这个帧号之后就"流结束"（判据用它验显式失败）。
        end_after: Option<i64>,
    }

    impl FakeStream {
        fn new(bytes: usize) -> Self {
            Self {
                next: 0,
                bytes,
                reads: RefCell::new(Vec::new()),
                restarts: RefCell::new(Vec::new()),
                end_after: None,
            }
        }
    }

    impl ResidentStream for FakeStream {
        fn next_frame(&mut self, bytes: usize) -> Result<Vec<u8>, MediaError> {
            if let Some(limit) = self.end_after {
                if self.next > limit {
                    return Err(MediaError::FrameStreamEnded {
                        asset_id: "asset-1".to_string(),
                        frames_read: u64::try_from(self.next).unwrap_or(0),
                        hint: "判据设的流末尾".to_string(),
                    });
                }
            }
            assert_eq!(bytes, self.bytes, "判据与实现必须用同一个帧字节数");
            let mut rgb = vec![0u8; bytes];
            let seed = u8::try_from(self.next.rem_euclid(251)).unwrap_or(0);
            rgb.fill(seed);
            self.reads.borrow_mut().push(self.next);
            self.next = self.next.saturating_add(1);
            Ok(rgb)
        }

        fn restart_at(&mut self, at_micros: i64) -> Result<(), MediaError> {
            self.restarts.borrow_mut().push(at_micros);
            // 判据里的假流用"帧号 = 微秒 / 100000"当约定（见 `stream_start_micros`）。
            self.next = at_micros / 100_000;
            Ok(())
        }
    }

    fn spec() -> ResidentSpec {
        ResidentSpec::new("asset-1", "D:/media/never-read.mp4", 4, 2)
    }

    /// 假流的时间约定：帧 `i` 的起点是 `i × 100000` 微秒（判据自己用，不进生产代码）。
    fn start_of(index: i64) -> i64 {
        index * 100_000
    }

    /// 判据用的游标：环按**帧数**限容（字节上界给足，单独的那条判据再压它）。
    fn cursor(frames: usize, bytes: usize) -> ResidentCursor<FakeStream> {
        ResidentCursor::new(FakeStream::new(bytes), spec()).with_ring(frames, bytes * frames)
    }

    /// 顺序读：**一帧不多读、零回看、零重启**，而且交出来的的确是那几帧。
    #[test]
    fn sequential_playback_reads_each_frame_exactly_once() {
        let mut cursor = cursor(8, 24);
        for index in 0..5i64 {
            let rgb = cursor
                .frame_at_index(index, start_of(index))
                .expect("顺序取帧");
            assert_eq!(
                rgb.first().copied(),
                Some(u8::try_from(index).unwrap_or(0)),
                "第 {index} 帧的内容必须来自第 {index} 帧"
            );
        }
        let stats = cursor.stats();
        assert_eq!(stats.reads, 5, "5 帧就读 5 次");
        assert_eq!(stats.returns, 5);
        assert_eq!(stats.returns_fresh, 5);
        assert_eq!(stats.discarded, 0, "顺序播放不跳过任何帧");
        assert_eq!(stats.replays, 0);
        assert_eq!(stats.restarts, 0);
        assert_eq!(stats.spawns, 1, "一个素材一个进程");
        assert_eq!(cursor.cursor(), 5);
        assert_eq!(stats.ring_len, 5);
        assert_eq!(stats.ring_bytes, 5 * 24);
        assert_eq!(
            cursor.ring_indices(),
            vec![0, 1, 2, 3, 4],
            "环里留下的是刚看过的窗口"
        );
    }

    /// 往前跳：中间的帧要被读掉并记成 `discarded`（代价可见），零重启。
    #[test]
    fn skipping_forward_discards_the_frames_in_between() {
        let mut cursor = cursor(8, 24);
        cursor.frame_at_index(0, start_of(0)).expect("第 0 帧");
        cursor
            .frame_at_index(5, start_of(5))
            .expect("第 5 帧（跳着要）");
        let stats = cursor.stats();
        assert_eq!(stats.reads, 6, "读了 0..=5 共 6 帧");
        assert_eq!(stats.returns, 2);
        assert_eq!(stats.discarded, 4, "1..=4 这 4 帧是为了对上游标而读掉的");
        assert_eq!(stats.restarts, 0, "往前跳不需要重启");
        assert_eq!(
            stats.reads,
            stats.returns_fresh + stats.discarded,
            "读出来的帧要么交出去、要么被跳过"
        );
        assert_eq!(stats.returns, stats.returns_fresh + stats.replays);
    }

    /// 回看：**环里有的**走内存拷贝（零读、零重启），会计上算 `replays`。
    #[test]
    fn looking_back_inside_the_ring_replays_without_reading_or_restarting() {
        let mut cursor = cursor(8, 24);
        for index in 0..6i64 {
            cursor
                .frame_at_index(index, start_of(index))
                .expect("顺序取帧");
        }
        let before = cursor.stats();
        let rgb = cursor.frame_at_index(3, start_of(3)).expect("回看第 3 帧");
        assert_eq!(
            rgb.first().copied(),
            Some(3),
            "回看必须拿到**那一帧**，而不是当前帧"
        );
        let after = cursor.stats();
        assert_eq!(after.replays, before.replays + 1);
        assert_eq!(after.reads, before.reads, "回看不许再读");
        assert_eq!(after.restarts, before.restarts, "环里有的不许重启");
        assert_eq!(after.returns, before.returns + 1);
    }

    /// 回看**超出环**：只能重启进程（记 `restarts`），而且读到的还是那一帧。
    #[test]
    fn looking_back_outside_the_ring_restarts_the_process() {
        // 环只留 2 帧。
        let mut cursor = cursor(2, 24);
        for index in 0..6i64 {
            cursor
                .frame_at_index(index, start_of(index))
                .expect("顺序取帧");
        }
        assert_eq!(cursor.ring_indices(), vec![4, 5], "环只留最近 2 帧");
        let before = cursor.stats();
        let rgb = cursor.frame_at_index(1, start_of(1)).expect("回看超环");
        assert_eq!(rgb.first().copied(), Some(1));
        let after = cursor.stats();
        assert_eq!(after.restarts, before.restarts + 1, "超环回看必须重启");
        assert_eq!(after.spawns, before.spawns + 1);
        assert_eq!(after.reads, before.reads + 1, "重启之后读一帧就够");
        assert_eq!(cursor.cursor(), 2, "重启之后游标落在第 1 帧之后");
        // 重启的时间码必须是**那一帧的起点**（不是"当前时刻"）。
        assert_eq!(
            cursor.stream.restarts.borrow().as_slice(),
            &[start_of(1)],
            "重启必须打到目标帧的起点"
        );
    }

    /// 同一个帧重复要：第二次走环（`replays`），**不重读、不重启**。
    ///
    /// 这条正是"60fps 工程播 30fps 素材"的形态：每个源帧会被显示两次。
    #[test]
    fn a_repeated_request_is_served_from_the_ring() {
        let mut cursor = cursor(8, 24);
        for index in [0i64, 0, 1, 1, 2, 2] {
            cursor.frame_at_index(index, start_of(index)).expect("取帧");
        }
        let stats = cursor.stats();
        assert_eq!(stats.reads, 3, "三个不同的源帧只读三次");
        assert_eq!(stats.replays, 3, "另外三次是环里回看");
        assert_eq!(stats.restarts, 0);
        assert_eq!(stats.returns, 6);
        assert_eq!(stats.reads, stats.returns_fresh + stats.discarded);
        assert_eq!(stats.returns, stats.returns_fresh + stats.replays);
    }

    /// 流提前结束 ⇒ **显式失败**，而且会计不撒谎（`reads` 只记成功的那些）。
    #[test]
    fn an_ended_stream_is_an_explicit_error_and_the_accounting_still_holds() {
        let mut fake = FakeStream::new(24);
        fake.end_after = Some(2);
        let mut cursor = ResidentCursor::new(fake, spec()).with_ring(8, 96);
        cursor.frame_at_index(0, start_of(0)).expect("第 0 帧");
        cursor.frame_at_index(2, start_of(2)).expect("第 2 帧");
        let err = cursor
            .frame_at_index(3, start_of(3))
            .expect_err("越过流末尾必须报错");
        assert!(
            matches!(err, MediaError::FrameStreamEnded { .. }),
            "{err:?}"
        );
        let text = err.to_string();
        assert!(text.contains("asset-1"), "{text}");
        assert!(text.contains("提前结束"), "{text}");
        let stats = cursor.stats();
        assert_eq!(stats.reads, 3, "只记成功的三次读");
        assert_eq!(stats.returns, 2);
        assert_eq!(stats.discarded, 1);
        assert_eq!(
            stats.reads,
            stats.returns_fresh + stats.discarded,
            "失败之后会计等式照样成立"
        );
        // 失败不许把游标推过去（否则下一次请求会静默错位）。
        assert_eq!(cursor.cursor(), 3, "游标停在第 3 帧，等下一次重试");
    }

    /// 退化输入：负帧号 ⇒ 显式失败（不许把它当成"回到 0"）。
    #[test]
    fn a_negative_index_is_rejected() {
        let mut cursor = cursor(8, 24);
        let err = cursor.frame_at_index(-1, 0).expect_err("负帧号必须报错");
        assert!(
            matches!(err, MediaError::InvalidMediaRequest { .. }),
            "{err:?}"
        );
        assert_eq!(cursor.stats().reads, 0);
    }

    /// 尺寸为 0 的 argv、以及缺 ffmpeg 的显式失败（真实路径的降级可见）。
    #[test]
    fn the_resident_argv_guards_its_shape_and_reports_a_missing_ffmpeg() {
        let bad = ResidentSpec::new("asset-1", "D:/media/a.mp4", 0, 2);
        assert!(matches!(
            resident_argv(Path::new("ffmpeg"), &bad, 0),
            Err(MediaError::InvalidMediaRequest { .. })
        ));

        let good = spec();
        let argv = resident_argv(Path::new("ffmpeg"), &good, 1_000_000).expect("argv");
        let text: Vec<String> = argv
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let seek = text.iter().position(|p| p == "-ss").expect("-ss");
        let input = text.iter().position(|p| p == "-i").expect("-i");
        assert!(seek < input, "-ss 是输入选项：{text:?}");
        assert_eq!(
            text.get(seek + 1).map(String::as_str),
            Some("00:00:01.000000")
        );
        assert!(
            !text.iter().any(|p| p == "-frames:v"),
            "常驻进程要一直吐帧，不许限制帧数：{text:?}"
        );
        for option in ["-an", "-vf", "-f", "-pix_fmt"] {
            let position = text.iter().position(|p| p == option).expect(option);
            assert!(position > input, "{option} 是输出选项：{text:?}");
        }
        assert!(text.iter().any(|p| p == "scale=4:2"), "{text:?}");
        assert_eq!(text.last().map(String::as_str), Some("-"));
        // 从头开始时**没有** `-ss`。
        let from_zero = resident_argv(Path::new("ffmpeg"), &good, 0).expect("argv");
        assert!(!from_zero.iter().any(|p| p == "-ss"));

        // 缺 ffmpeg ⇒ 显式失败（不是"读到一帧空画面"）。
        let err = FfmpegResident::with_ffmpeg("draftlink-definitely-missing-ffmpeg-xyz", good)
            .expect_err("缺 ffmpeg 必须显式失败");
        assert!(
            matches!(err, MediaError::FfmpegUnavailable { .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains(FFMPEG_ENV), "{err}");
    }

    /// 池：**一个素材一个进程**；素材身份变了（路径/尺寸）⇒ 关掉重开并记 `reopens`。
    ///
    /// 这条判据用一个**注入的假池**做不到 —— 池持有真实 ffmpeg。因此这里只验
    /// "缺 ffmpeg 时池的第一个动作是显式失败"，进程复用与重开由真链路判据钉住。
    #[test]
    fn the_pool_reports_a_missing_ffmpeg_before_anything_else() {
        let mut pool = ResidentPool::with_ffmpeg("draftlink-definitely-missing-ffmpeg-xyz");
        let err = pool
            .frame_at_index(&spec(), 0, 0)
            .expect_err("缺 ffmpeg 必须显式失败");
        assert!(
            matches!(err, MediaError::FfmpegUnavailable { .. }),
            "{err:?}"
        );
        assert_eq!(pool.open_assets(), 0, "失败不许在池里留下半个游标");
        assert_eq!(pool.stats().spawns, 0);
        pool.close_all();
    }

    /// 会计等式与"取对的帧"（L2 属性，**不依赖 ffmpeg**）。
    ///
    /// 这条性质是常驻游标的地基：**任意**取帧脚本下
    /// ①`reads == returns_fresh + discarded`、②`returns == returns_fresh + replays`、
    /// ③`restarts <= spawns`、④环的两个上界都守住，
    /// ⑤ 而且**交出来的每一帧都是那一帧**（帧号 → 内容，独立算一遍）。
    mod resident_properties {
        use super::*;
        use proptest::prelude::*;

        fn script() -> impl Strategy<Value = Vec<i64>> {
            proptest::collection::vec(0i64..20, 1..40)
        }

        proptest! {
            #[test]
            fn the_accounting_identities_always_hold(
                indices in script(),
                ring_frames in 1usize..6,
            ) {
                let bytes = 24usize;
                let mut cursor = ResidentCursor::new(FakeStream::new(bytes), spec())
                    .with_ring(ring_frames, bytes * ring_frames);
                for index in &indices {
                    let rgb = cursor
                        .frame_at_index(*index, start_of(*index))
                        .expect("假流永远给得出这一帧");
                    // ⑤ 交出来的是**那一帧**（内容由帧号独立算出）。
                    let expected = u8::try_from(index.rem_euclid(251)).unwrap_or(0);
                    prop_assert!(rgb.iter().all(|byte| *byte == expected));
                    let stats = cursor.stats();
                    prop_assert_eq!(stats.reads, stats.returns_fresh + stats.discarded);
                    prop_assert_eq!(stats.returns, stats.returns_fresh + stats.replays);
                    prop_assert!(stats.restarts <= stats.spawns);
                    prop_assert!(stats.ring_len <= ring_frames as u64);
                    prop_assert!(stats.ring_bytes <= (bytes * ring_frames) as u64);
                }
            }
        }
    }

    /// 被丢弃的帧**不进环**：环是"刚看过的窗口"，不是"读过的全部"。
    #[test]
    fn discarded_frames_do_not_enter_the_ring() {
        let mut cursor = cursor(8, 24);
        cursor.frame_at_index(0, start_of(0)).expect("第 0 帧");
        cursor.frame_at_index(3, start_of(3)).expect("跳过 1、2");
        assert_eq!(
            cursor.ring_indices(),
            vec![0, 3],
            "环里只有真正交出去过的帧"
        );
    }

    /// 字节上界（而不是帧数）才是内存的硬约束：**4K 一帧 25 MB**，
    /// 只按帧数限容会让一个 8 帧的环吃掉 200 MB。
    ///
    /// 但"全部挤掉"也不行：环至少要留住**最近那一帧**，否则连"回看一帧"都要重启进程。
    #[test]
    fn the_ring_keeps_at_least_one_frame_even_when_it_exceeds_the_byte_cap() {
        // 一帧（24 字节）比 1 字节的上界大得多：环仍要留住**最近那一帧**
        // （否则"回看一帧"都会重启进程），但绝不无限增长。
        let mut cursor = ResidentCursor::new(FakeStream::new(24), spec()).with_ring(8, 1);
        cursor.frame_at_index(0, start_of(0)).expect("第 0 帧");
        cursor.frame_at_index(1, start_of(1)).expect("第 1 帧");
        let stats = cursor.stats();
        assert_eq!(stats.ring_len, 1, "字节上界把它压到只剩最近一帧");
        assert_eq!(stats.ring_evictions, 1);
        // 最近一帧仍然可以回看（零重启）。
        let before = cursor.stats();
        cursor.frame_at_index(1, start_of(1)).expect("回看最近一帧");
        assert_eq!(cursor.stats().restarts, before.restarts);
        assert_eq!(cursor.stats().replays, before.replays + 1);
    }
}
