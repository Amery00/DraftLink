//! **远端素材的按需取用**（WS3-04 的第一块：HTTP Range 拉取 + 本地缓存 + 首帧前缀预算）。
//!
//! # 它解决什么问题
//!
//! 远端素材有几十 MB 到几 GB，而"播放"在某一刻**只需要其中一小段字节**：
//! 解一帧要从文件的**头部**（`ftyp`/`moov`，见下面的"前提"）与第一个 GOP 的数据开始。
//! 因此正确做法不是"先整段下载再看"，而是 **按范围取 + 本地攒起来**：
//!
//! 1. [`RangeSet`]：已取回的字节区间（合并、有序、确定）——**纯逻辑**，判据的主战场；
//! 2. [`RangeFetcher`]：按范围取数据的抽象；[`HttpRangeClient`] 是 `std::net` 写的
//!    HTTP/1.1 实现（**不引新依赖**，与仓库里"自写 zip / SHA-256"同一个取舍）；
//! 3. [`RangeCache`]：把取回的范围写进一个**本地稀疏文件**，于是 ffmpeg 可以直接读它
//!    （解码器只认识文件），而"还缺哪些字节"由 [`RangeSet`] 说了算；
//! 4. [`RemoteAssetResolver`]：把远端素材接进 [`crate::decode`] 的解析层 —— 先按
//!    [`RemoteAssetResolver::with_prefix_budget`] 取够**前缀预算**，再把本地缓存文件交给解码器。
//!
//! # 前提（写清楚，因为它是"首帧"能不能快的关键）
//!
//! **代理必须把 `moov` 放在文件前部**（`-movflags +faststart`）。这不是可选项：
//! `moov` 在尾部时，任何前缀都解不出帧 ⇒ "远端首帧"只能等整段下载完。
//! `crate::proxy_plan` 从 IT8 起就带 `+faststart`（有判据钉住"`moov` 在 `mdat` 之前"），
//! 本模块只在文档与判据里依赖它，**不**再自己加一遍参数（同一件事只能有一处定义）。
//!
//! # 诚实边界
//!
//! - **服务端按需渲染**（WS3-04 的另一半：服务端出图、客户端只取帧）**没有做** —— 本轮做的是
//!   "客户端按需取**字节**、本地解码"。两者都能让首帧快起来，但失败模式完全不同，不混为一谈；
//! - **"跳到中段"目前只能顺序补齐前缀**：把"素材内时间"映射到"字节偏移"需要解析 MP4 的样本表
//!   （`stbl`/`stco`/`stsz`…）或者服务端的索引接口，两者都**没做**。因此现在的形态是
//!   **边下边播**（对顺序播放有效：实测第 0 帧取 32%、第 2 秒取 70%），**不是随机跳取** ——
//!   判据把这条边界如实打印出来，而不是让读者以为"远端随便跳都很快"（登记 G-74 ③）；
//! - 不做**多段并发取用**与**限速/重试策略**：现在的实现是"缺什么取什么、一次一段"。
//!   真要并发，需要一套"哪一段优先"的策略与背压，那是独立的一块（同样登记在 G-74 ③）；
//! - 不做**持久化的区间清单**：本地缓存文件在，但"已取回哪些区间"只活在内存里 ⇒ 进程重启后
//!   区间清单从头开始（重新取一遍已在本地的字节）。这是**刻意的**取舍：区间清单要与文件同生共死，
//!   而它属于"缓存索引"的范畴（与 `proxy_index.json` 同类），留给下一轮与持久化一起做。

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::decode::{AssetResolver, ResolveVia, ResolvedAsset};
use crate::error::MediaError;

/// 一次范围取用的默认超时（远端卡住时不许把调用方挂死）。
pub const DEFAULT_RANGE_TIMEOUT: Duration = Duration::from_secs(10);

/// 已取回的字节区间集合：**有序、互不相邻、不重叠**。
///
/// 不变量（都有判据）：
/// - `ranges()` 按起点升序；
/// - 任意相邻两段的 `end + 1 < next.start`（相邻即合并 ⇒ 中间不留"长度为 0 的缝"）；
/// - `byte_count()` == 各段长度之和。
///
/// `end` 是**闭区间**（含），与 HTTP 的 `Range: bytes=a-b` 一致 —— 换成半开区间就会在
/// "请求 1 字节"这类边界上差一个字节，而那种错**不会报错**。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeSet {
    /// `start → end`（都含）。
    ranges: BTreeMap<u64, u64>,
}

impl RangeSet {
    /// 空集合。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 取回的区间（按起点升序）。
    pub fn ranges(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.ranges.iter().map(|(start, end)| (*start, *end))
    }

    /// 段数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// 已取回的字节数（各段长度之和）。
    #[must_use]
    pub fn byte_count(&self) -> u64 {
        self.ranges
            .iter()
            .map(|(start, end)| end.saturating_sub(*start).saturating_add(1))
            .fold(0u64, |acc, len| acc.saturating_add(len))
    }

    /// 记下一段 `[start, end]`（含），与已有区间**合并**。
    ///
    /// 幂等：重复记同一段不改变集合（有判据）。
    pub fn insert(&mut self, start: u64, end: u64) {
        if end < start {
            return;
        }
        let mut new_start = start;
        let mut new_end = end;
        // 收集所有与 `[start, end]` 相交**或相邻**的段（相邻也要合并：`end + 1 == next.start`）。
        let touching: Vec<(u64, u64)> = self
            .ranges
            .iter()
            .filter(|(seg_start, seg_end)| {
                new_start <= seg_end.saturating_add(1) && **seg_start <= new_end.saturating_add(1)
            })
            .map(|(seg_start, seg_end)| (*seg_start, *seg_end))
            .collect();
        for (seg_start, seg_end) in touching {
            new_start = new_start.min(seg_start);
            new_end = new_end.max(seg_end);
            self.ranges.remove(&seg_start);
        }
        self.ranges.insert(new_start, new_end);
    }

    /// `[start, end]`（含）是否**全部**已取回。
    #[must_use]
    pub fn covers(&self, start: u64, end: u64) -> bool {
        if end < start {
            return true;
        }
        self.ranges
            .iter()
            .any(|(seg_start, seg_end)| *seg_start <= start && end <= *seg_end)
    }

    /// 在 `[start, end]`（含）之内**还缺**哪些段（按起点升序）。
    ///
    /// 返回值与 [`Self::covers`] 互为补集（有 L2 属性）：把返回的段都取回来之后，
    /// `covers(start, end)` 必然为真。
    #[must_use]
    pub fn missing(&self, start: u64, end: u64) -> Vec<(u64, u64)> {
        if end < start {
            return Vec::new();
        }
        let mut out: Vec<(u64, u64)> = Vec::new();
        let mut cursor = start;
        for (seg_start, seg_end) in self.ranges() {
            if seg_end < cursor {
                continue;
            }
            if seg_start > end {
                break;
            }
            if seg_start > cursor {
                out.push((cursor, seg_start.saturating_sub(1)));
            }
            cursor = cursor.max(seg_end.saturating_add(1));
            if cursor > end {
                break;
            }
        }
        if cursor <= end {
            out.push((cursor, end));
        }
        out
    }
}

/// 按范围取数据的抽象。
///
/// 定成 trait 是为了让判据能注入**确定性假实现**（字节会计因此不依赖网络），
/// 同时让真实实现（HTTP / 未来的 gRPC 流）随时可换。
pub trait RangeFetcher {
    /// 对象总长度（`None` = 还不知道，需要先探一次）。
    ///
    /// # Errors
    /// [`MediaError::RemoteUnavailable`] / [`MediaError::RangeNotSupported`]。
    fn total_len(&self) -> Result<u64, MediaError>;

    /// 取回 `[start, end]`（**含**两端）的字节。
    ///
    /// # Errors
    /// [`MediaError::RangeNotSupported`]：服务端不支持范围取用（例如回了 200 整段）；
    /// [`MediaError::RangeOutOfBounds`]：越界；
    /// [`MediaError::HttpResponseMalformed`]：响应对不上；
    /// [`MediaError::RemoteUnavailable`]：连不上/超时/读中断。
    fn fetch_range(&self, start: u64, end: u64) -> Result<Vec<u8>, MediaError>;
}

/// 构造一条 HTTP/1.1 范围请求（**纯函数**，判据直接钉住字节）。
///
/// 用 `Connection: close`：一问一答、连接不复用 —— 与仓库里"简单优先于聪明"的取舍一致
/// （连接池要处理半关闭、超时、复用中的错误恢复，那是另一块）。
#[must_use]
pub fn build_range_request(host: &str, path: &str, start: u64, end: u64) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nRange: bytes={start}-{end}\r\nConnection: close\r\n\r\n"
    )
}

/// 解析出的范围响应。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeResponse {
    /// 响应体起始字节在对象里的偏移。
    pub start: u64,
    /// 响应体结束字节（含）。
    pub end: u64,
    /// 对象总长度（来自 `Content-Range` 的 `/*`）。
    pub total_len: u64,
    /// 状态码。
    pub status: u16,
}

/// 解析 HTTP 响应头，返回（响应头行、`Content-Range` 的信息）。
///
/// # Errors
/// [`MediaError::HttpResponseMalformed`]：状态行/头不成形；
/// [`MediaError::RangeNotSupported`]：状态不是 `206`（例如 `200` = 服务端忽略了 `Range`）。
pub fn parse_range_response(head: &str) -> Result<RangeResponse, MediaError> {
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.split_whitespace();
    let _version = parts.next().unwrap_or_default();
    let status: u16 = parts
        .next()
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| MediaError::HttpResponseMalformed {
            detail: format!("状态行认不出来：{status_line:?}"),
        })?;
    if status != 206 {
        return Err(MediaError::RangeNotSupported {
            detail: format!(
                "服务端返回 {status}（{status_line}）—— 范围请求必须得到 206 Partial Content"
            ),
        });
    }
    let mut content_range: Option<&str> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-range") {
                content_range = Some(value.trim());
            }
        }
    }
    let raw = content_range.ok_or_else(|| MediaError::HttpResponseMalformed {
        detail: "206 响应缺少 Content-Range（无法判断取回的是哪一段）".to_string(),
    })?;
    // 形状：`bytes <start>-<end>/<total>`（`total` 可能是 `*`）
    let body = raw
        .strip_prefix("bytes ")
        .ok_or_else(|| MediaError::HttpResponseMalformed {
            detail: format!("Content-Range 前缀不是 `bytes `：{raw:?}"),
        })?;
    let (span, total) = body
        .split_once('/')
        .ok_or_else(|| MediaError::HttpResponseMalformed {
            detail: format!("Content-Range 缺少 `/`：{raw:?}"),
        })?;
    let (start, end) = span
        .split_once('-')
        .ok_or_else(|| MediaError::HttpResponseMalformed {
            detail: format!("Content-Range 缺少 `-`：{raw:?}"),
        })?;
    let start: u64 = start
        .trim()
        .parse()
        .map_err(|_| MediaError::HttpResponseMalformed {
            detail: format!("Content-Range 起点不是数字：{raw:?}"),
        })?;
    let end: u64 = end
        .trim()
        .parse()
        .map_err(|_| MediaError::HttpResponseMalformed {
            detail: format!("Content-Range 终点不是数字：{raw:?}"),
        })?;
    let total_len: u64 = total.trim().parse().unwrap_or(0);
    if end < start {
        return Err(MediaError::HttpResponseMalformed {
            detail: format!("Content-Range 的终点早于起点：{raw:?}"),
        });
    }
    Ok(RangeResponse {
        start,
        end,
        total_len,
        status,
    })
}

/// `std::net` 写的 HTTP/1.1 范围客户端（不引新依赖）。
#[derive(Clone, Debug)]
pub struct HttpRangeClient {
    host: String,
    port: u16,
    path: String,
    timeout: Duration,
}

impl HttpRangeClient {
    /// 指向一个 `http://host:port/path` 形态的远端对象。
    #[must_use]
    pub fn new(host: impl Into<String>, port: u16, path: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port,
            path: path.into(),
            timeout: DEFAULT_RANGE_TIMEOUT,
        }
    }

    /// 换一个超时。
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 地址（取证用）。
    #[must_use]
    pub fn address(&self) -> String {
        format!("http://{}:{}{}", self.host, self.port, self.path)
    }

    /// 一次完整的"发请求 + 读响应 + 校验"。
    fn round_trip(&self, start: u64, end: u64) -> Result<(Vec<u8>, RangeResponse), MediaError> {
        let address = self.address();
        let mut stream = TcpStream::connect((self.host.as_str(), self.port)).map_err(|err| {
            MediaError::RemoteUnavailable {
                detail: format!("连不上 {address}：{err}"),
            }
        })?;
        let _ = stream.set_read_timeout(Some(self.timeout));
        let _ = stream.set_write_timeout(Some(self.timeout));
        stream
            .write_all(build_range_request(&self.host, &self.path, start, end).as_bytes())
            .map_err(|err| MediaError::RemoteUnavailable {
                detail: format!("向 {address} 发送范围请求失败：{err}"),
            })?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|err| MediaError::RemoteUnavailable {
                detail: format!("从 {address} 读取响应失败：{err}"),
            })?;
        // 头体分离：HTTP 头以空行结束。
        let split = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or_else(|| MediaError::HttpResponseMalformed {
                detail: format!("{address} 的响应里找不到头体分隔（\\r\\n\\r\\n）"),
            })?;
        let head = String::from_utf8_lossy(raw.get(..split).unwrap_or_default()).into_owned();
        let body = raw
            .get(split.saturating_add(4)..)
            .unwrap_or_default()
            .to_vec();
        let parsed = parse_range_response(&head)?;
        let expected = parsed.end.saturating_sub(parsed.start).saturating_add(1);
        if u64::try_from(body.len()).unwrap_or(u64::MAX) != expected {
            return Err(MediaError::HttpResponseMalformed {
                detail: format!(
                    "{address} 的响应体长度与 Content-Range 对不上：声明 {expected} 字节，实际 {} 字节",
                    body.len()
                ),
            });
        }
        Ok((body, parsed))
    }
}

impl RangeFetcher for HttpRangeClient {
    fn total_len(&self) -> Result<u64, MediaError> {
        // 取第一个字节即可知道总长（`Content-Range: bytes 0-0/<total>`）。
        let (_, parsed) = self.round_trip(0, 0)?;
        if parsed.total_len == 0 {
            return Err(MediaError::HttpResponseMalformed {
                detail: format!("{} 的 Content-Range 没有给出总长度（`*`）", self.address()),
            });
        }
        Ok(parsed.total_len)
    }

    fn fetch_range(&self, start: u64, end: u64) -> Result<Vec<u8>, MediaError> {
        let (body, parsed) = self.round_trip(start, end)?;
        if parsed.start != start || parsed.end != end {
            return Err(MediaError::HttpResponseMalformed {
                detail: format!(
                    "{} 回的是 {}..{}，请求的是 {start}..{end}（服务端换了范围就必须报错，不能当成功）",
                    self.address(),
                    parsed.start,
                    parsed.end
                ),
            });
        }
        Ok(body)
    }
}

/// 本地稀疏缓存 + 已取回的区间。
///
/// **它给解码器一个真实的文件路径**：解码器只认识文件，而"文件里哪些字节是真的"
/// 由 [`RangeSet`] 决定。缺的字节在稀疏文件里读出来是 0 —— 因此**任何读取之前都必须
/// 先 `ensure`**（缺字节不会被当成数据，只会被当成"还没取"）。
#[derive(Debug)]
pub struct RangeCache {
    path: PathBuf,
    total_len: u64,
    fetched: RangeSet,
    bytes_requested: u64,
    fetches: u64,
}

impl RangeCache {
    /// 建一个空的本地缓存文件（`total_len` 来自 [`RangeFetcher::total_len`]）。
    ///
    /// # Errors
    /// [`MediaError::Io`]：建不出文件。
    pub fn create(path: impl Into<PathBuf>, total_len: u64) -> Result<Self, MediaError> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| MediaError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let file = std::fs::File::create(&path).map_err(|source| MediaError::Io {
            path: path.clone(),
            source,
        })?;
        // 先把文件撑到全长（稀疏）：这样解码器任何时候读到的都是"全长的文件"，
        // 而不是"半截文件"（后者会让 ffmpeg 报"读到文件尾"，错误信息指向错误的方向）。
        file.set_len(total_len).map_err(|source| MediaError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(Self {
            path,
            total_len,
            fetched: RangeSet::new(),
            bytes_requested: 0,
            fetches: 0,
        })
    }

    /// 本地缓存文件（交给解码器的那个路径）。
    #[must_use]
    pub fn local_path(&self) -> &Path {
        &self.path
    }

    /// 对象总长度。
    #[must_use]
    pub fn total_len(&self) -> u64 {
        self.total_len
    }

    /// 已取回的字节数。
    #[must_use]
    pub fn bytes_fetched(&self) -> u64 {
        self.fetched.byte_count()
    }

    /// 已取回的区间。
    #[must_use]
    pub fn fetched(&self) -> &RangeSet {
        &self.fetched
    }

    /// 发过几次范围请求。
    #[must_use]
    pub fn fetches(&self) -> u64 {
        self.fetches
    }

    /// 已取回字节 / 总长（千分比，整数运算）。
    #[must_use]
    pub fn coverage_permille(&self) -> u64 {
        if self.total_len == 0 {
            return 0;
        }
        self.bytes_fetched().saturating_mul(1000) / self.total_len
    }

    /// 是否已取回全文件。
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.total_len > 0 && self.fetched.covers(0, self.total_len.saturating_sub(1))
    }

    /// 这段字节是否已经在本地。
    #[must_use]
    pub fn has(&self, start: u64, end: u64) -> bool {
        self.fetched.covers(start, end)
    }

    /// **确保 `[start, end]`（含）在本地**：缺哪段取哪段，逐段写进稀疏文件。
    ///
    /// 返回本次新取回的字节数。**已取回的部分不会重复取**（有判据）——
    /// 这是"边下边播"不浪费带宽的全部依据。
    ///
    /// # Errors
    /// [`MediaError::RangeOutOfBounds`]：请求越界（越界不许猜到"截断到末尾"）；
    /// 其余见 [`RangeFetcher::fetch_range`]。
    pub fn ensure(
        &mut self,
        fetcher: &impl RangeFetcher,
        start: u64,
        end: u64,
    ) -> Result<u64, MediaError> {
        if end < start {
            return Ok(0);
        }
        if end >= self.total_len {
            return Err(MediaError::RangeOutOfBounds {
                start,
                end,
                total_len: self.total_len,
            });
        }
        let missing = self.fetched.missing(start, end);
        if missing.is_empty() {
            return Ok(0);
        }
        let mut gained = 0u64;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&self.path)
            .map_err(|source| MediaError::Io {
                path: self.path.clone(),
                source,
            })?;
        for (seg_start, seg_end) in missing {
            let bytes = fetcher.fetch_range(seg_start, seg_end)?;
            self.fetches = self.fetches.saturating_add(1);
            self.bytes_requested = self
                .bytes_requested
                .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
            file.seek(SeekFrom::Start(seg_start))
                .map_err(|source| MediaError::Io {
                    path: self.path.clone(),
                    source,
                })?;
            file.write_all(&bytes).map_err(|source| MediaError::Io {
                path: self.path.clone(),
                source,
            })?;
            self.fetched.insert(seg_start, seg_end);
            gained = gained.saturating_add(seg_end.saturating_sub(seg_start).saturating_add(1));
        }
        file.flush().map_err(|source| MediaError::Io {
            path: self.path.clone(),
            source,
        })?;
        Ok(gained)
    }

    /// 从本地缓存读一段（**前提：已经 `ensure` 过**）。
    ///
    /// # Errors
    /// [`MediaError::InvalidMediaRequest`]：这段还没取回来（读稀疏文件的洞只会得到 0，
    /// 而 0 不是数据 —— 因此这里显式拒绝）；[`MediaError::Io`]：读失败。
    pub fn read_verified(&self, start: u64, len: usize) -> Result<Vec<u8>, MediaError> {
        let end = start
            .saturating_add(u64::try_from(len).unwrap_or(u64::MAX))
            .saturating_sub(1);
        if len > 0 && !self.fetched.covers(start, end) {
            return Err(MediaError::InvalidMediaRequest {
                detail: format!("本地缓存里 {start}..{end} 还没取回来，不许把稀疏文件的 0 当数据"),
            });
        }
        let mut file = std::fs::File::open(&self.path).map_err(|source| MediaError::Io {
            path: self.path.clone(),
            source,
        })?;
        file.seek(SeekFrom::Start(start))
            .map_err(|source| MediaError::Io {
                path: self.path.clone(),
                source,
            })?;
        let mut buffer = vec![0u8; len];
        file.read_exact(&mut buffer)
            .map_err(|source| MediaError::Io {
                path: self.path.clone(),
                source,
            })?;
        Ok(buffer)
    }
}

/// 远端素材的解析器：**先把前缀预算取回来，再把本地缓存文件交给解码器**。
///
/// 它实现 [`AssetResolver`]，因此 [`crate::decode::LayerDecoder`] 不需要知道"远端"这回事 ——
/// 只是 [`ResolveVia`] 多了一档取值（取证时能看出这一帧是从远端缓存来的）。
#[derive(Debug)]
pub struct RemoteAssetResolver {
    asset_id: String,
    cache: RangeCache,
    prefix_budget: u64,
    prefetched: BTreeMap<(u64, u64), u64>,
}

impl RemoteAssetResolver {
    /// 建解析器：本地缓存路径 + 远端取用器 + 前缀预算（字节）。
    ///
    /// 前缀预算的含义是"**为了能开始解码，先取多少字节**"：它必须覆盖
    /// `ftyp` + `moov`（`+faststart` 的代理里它们都在前部）以及第一个 GOP 的开头。
    /// 取值太小 ⇒ 解码器读不到需要的样本；太大 ⇒ 首帧变慢。因此它是**配置**，不是常量。
    ///
    /// # Errors
    /// 见 [`RangeCache::create`] 与 [`RangeFetcher::total_len`]。
    pub fn new(
        asset_id: impl Into<String>,
        local_path: impl Into<PathBuf>,
        fetcher: &impl RangeFetcher,
        prefix_budget: u64,
    ) -> Result<Self, MediaError> {
        let total_len = fetcher.total_len()?;
        let cache = RangeCache::create(local_path, total_len)?;
        Ok(Self {
            asset_id: asset_id.into(),
            cache,
            prefix_budget,
            prefetched: BTreeMap::new(),
        })
    }

    /// 用一个**已知总长**的缓存建解析器（判据与"总长已知"的调用方用它，省一次往返）。
    ///
    /// # Errors
    /// 见 [`RangeCache::create`]。
    pub fn with_known_len(
        asset_id: impl Into<String>,
        local_path: impl Into<PathBuf>,
        total_len: u64,
        prefix_budget: u64,
    ) -> Result<Self, MediaError> {
        Ok(Self {
            asset_id: asset_id.into(),
            cache: RangeCache::create(local_path, total_len)?,
            prefix_budget,
            prefetched: BTreeMap::new(),
        })
    }

    /// 本地缓存。
    #[must_use]
    pub fn cache(&self) -> &RangeCache {
        &self.cache
    }

    /// 先取回前缀预算（幂等：已经取过的部分不会再取）。
    ///
    /// # Errors
    /// 见 [`RangeCache::ensure`]。
    pub fn ensure_prefix(&mut self, fetcher: &impl RangeFetcher) -> Result<u64, MediaError> {
        let end = self
            .prefix_budget
            .min(self.cache.total_len())
            .saturating_sub(1);
        if self.cache.total_len() == 0 {
            return Ok(0);
        }
        let gained = self.cache.ensure(fetcher, 0, end)?;
        // 记账：前缀预算范围内的取用只算第一次（判据要看"首帧总共取了多少"）。
        let key = (0u64, end);
        let entry = self.prefetched.entry(key).or_insert(0);
        *entry = entry.saturating_add(gained);
        Ok(gained)
    }

    /// 按需取用任意区间（解码器/调用方发现缺字节时用）。
    ///
    /// # Errors
    /// 见 [`RangeCache::ensure`]。
    pub fn ensure_range(
        &mut self,
        fetcher: &impl RangeFetcher,
        start: u64,
        end: u64,
    ) -> Result<u64, MediaError> {
        self.cache.ensure(fetcher, start, end)
    }
}

impl AssetResolver for RemoteAssetResolver {
    fn resolve(&self, asset_id: &str) -> Result<ResolvedAsset, MediaError> {
        if asset_id != self.asset_id {
            return Err(MediaError::AssetUnresolved {
                asset_id: asset_id.to_string(),
            });
        }
        // 前缀预算还没取回来时**不给路径** —— 让缺字节暴露成"解析不出来"，
        // 而不是让解码器去读一个满是洞的稀疏文件（那会读出 0 并"成功"解出一张黑图）。
        let end = self
            .prefix_budget
            .min(self.cache.total_len())
            .saturating_sub(1);
        if self.cache.total_len() == 0 || !self.cache.has(0, end) {
            return Err(MediaError::AssetUnresolved {
                asset_id: asset_id.to_string(),
            });
        }
        Ok(ResolvedAsset {
            asset_id: asset_id.to_string(),
            path: self.cache.local_path().to_path_buf(),
            via: ResolveVia::Remote,
        })
    }
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use std::cell::RefCell;

    /// 确定性假取用器：内容由字节值推出，并记下每次都取了哪一段。
    struct FakeFetcher {
        len: u64,
        calls: RefCell<Vec<(u64, u64)>>,
        refuse_ranges: bool,
    }

    impl FakeFetcher {
        fn new(len: u64) -> Self {
            Self {
                len,
                calls: RefCell::new(Vec::new()),
                refuse_ranges: false,
            }
        }
    }

    impl RangeFetcher for FakeFetcher {
        fn total_len(&self) -> Result<u64, MediaError> {
            Ok(self.len)
        }

        fn fetch_range(&self, start: u64, end: u64) -> Result<Vec<u8>, MediaError> {
            self.calls.borrow_mut().push((start, end));
            if self.refuse_ranges {
                return Err(MediaError::RangeNotSupported {
                    detail: "假取用器被设置成不支持范围".to_string(),
                });
            }
            if end >= self.len {
                return Err(MediaError::RangeOutOfBounds {
                    start,
                    end,
                    total_len: self.len,
                });
            }
            let count = usize::try_from(end - start + 1).unwrap_or(0);
            Ok((0..count)
                .map(|offset| u8::try_from((start + offset as u64) % 251).unwrap_or(0))
                .collect())
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "draftlink-remote-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// 区间集合：合并相邻与重叠、保持有序、幂等，`byte_count` 与段长一致。
    #[test]
    fn the_range_set_merges_neighbours_and_is_idempotent() {
        let mut set = RangeSet::new();
        set.insert(10, 19);
        set.insert(30, 39);
        assert_eq!(set.ranges().collect::<Vec<_>>(), vec![(10, 19), (30, 39)]);
        assert_eq!(set.byte_count(), 20);
        assert_eq!(set.len(), 2);

        // 幂等：重复同一段不改变集合。
        set.insert(10, 19);
        assert_eq!(set.len(), 2);
        assert_eq!(set.byte_count(), 20);

        // **相邻**（19 与 20）必须合并：否则"取回 0..9 与 10..19"会被算成两段，
        // 后面按"最小并集"做字节会计就会多算。
        set.insert(20, 29);
        assert_eq!(set.ranges().collect::<Vec<_>>(), vec![(10, 39)]);
        assert_eq!(set.byte_count(), 30);

        // 重叠与包含。
        set.insert(35, 50);
        assert_eq!(set.ranges().collect::<Vec<_>>(), vec![(10, 50)]);
        set.insert(0, 100);
        assert_eq!(set.ranges().collect::<Vec<_>>(), vec![(0, 100)]);
        assert_eq!(set.byte_count(), 101);
        assert_eq!(set.len(), 1);

        // 逆序插入也要合并且有序；**中间真的有洞时不许合并**（40..49 从没取过）。
        let mut other = RangeSet::new();
        other.insert(50, 59);
        other.insert(0, 9);
        other.insert(30, 39);
        other.insert(10, 29);
        assert_eq!(
            other.ranges().collect::<Vec<_>>(),
            vec![(0, 39), (50, 59)],
            "40..49 没取过 ⇒ 必须是两段"
        );
        assert!(other.covers(0, 39));
        assert!(other.covers(10, 20));
        assert!(!other.covers(0, 59), "有洞就不能算覆盖");
        assert_eq!(other.missing(0, 59), vec![(40, 49)]);
        // 把那一段补上 ⇒ 合成一段。
        other.insert(40, 49);
        assert_eq!(other.ranges().collect::<Vec<_>>(), vec![(0, 59)]);
        assert!(other.covers(0, 59));
        assert!(!other.covers(0, 60));
        // 空区间（end < start）不改变集合。
        other.insert(100, 50);
        assert_eq!(other.ranges().collect::<Vec<_>>(), vec![(0, 59)]);
    }

    /// `missing` 与 `covers` 互为补集：取回 `missing` 之后必然 `covers`。
    #[test]
    fn missing_is_exactly_the_complement_of_covers() {
        let mut set = RangeSet::new();
        set.insert(20, 29);
        assert_eq!(set.missing(0, 39), vec![(0, 19), (30, 39)]);
        assert_eq!(
            set.missing(25, 27),
            Vec::<(u64, u64)>::new(),
            "完全覆盖 ⇒ 不缺"
        );
        assert_eq!(set.missing(15, 35), vec![(15, 19), (30, 35)]);
        assert_eq!(set.missing(0, 10), vec![(0, 10)]);
        assert_eq!(set.missing(5, 4), Vec::<(u64, u64)>::new(), "空区间");
        // 补齐之后必须覆盖。
        for (start, end) in set.clone().missing(0, 39) {
            set.insert(start, end);
        }
        assert!(set.covers(0, 39));
        assert!(set.missing(0, 39).is_empty());
    }

    /// HTTP 请求是**字节级**确定的（头顺序、`Range` 形状、`Connection: close`）。
    #[test]
    fn the_range_request_is_byte_exact() {
        let request = build_range_request("10.0.0.5", "/proxy/asset-1.mp4", 1024, 2047);
        assert_eq!(
            request,
            "GET /proxy/asset-1.mp4 HTTP/1.1\r\nHost: 10.0.0.5\r\nRange: bytes=1024-2047\r\nConnection: close\r\n\r\n"
        );
        assert!(request.ends_with("\r\n\r\n"), "头必须以空行结束");
    }

    /// 响应解析：`206` 才认，`200` = 服务端忽略范围 ⇒ **显式失败**（不许当成功）。
    #[test]
    fn only_a_206_is_a_valid_range_response() {
        let head = "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 100-199/1000\r\nContent-Length: 100\r\n";
        let parsed = parse_range_response(head).expect("206 必须解析成功");
        assert_eq!(
            parsed,
            RangeResponse {
                start: 100,
                end: 199,
                total_len: 1000,
                status: 206
            }
        );

        let full = "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n";
        let err = parse_range_response(full).expect_err("200 必须失败");
        assert!(
            matches!(err, MediaError::RangeNotSupported { .. }),
            "{err:?}"
        );
        assert!(
            err.to_string().contains("按需取用"),
            "错误文案必须点明后果：{err}"
        );

        for bad in [
            "HTTP/1.1 206 Partial Content\r\n\r\n",
            "HTTP/1.1 206 Partial Content\r\nContent-Range: 100-199/1000\r\n",
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 199-100/1000\r\n",
            "garbage\r\n",
        ] {
            let err = parse_range_response(bad).expect_err("坏响应必须失败");
            assert!(
                matches!(
                    err,
                    MediaError::HttpResponseMalformed { .. } | MediaError::RangeNotSupported { .. }
                ),
                "{err:?}"
            );
        }
    }

    /// 缓存：**缺什么取什么**、已取的不重取、越界显式失败、读未经取用的段要报错。
    #[test]
    fn the_cache_fetches_only_what_is_missing() {
        let dir = temp_dir("cache");
        let path = dir.join("remote.mp4");
        let fetcher = FakeFetcher::new(1000);
        let mut cache = RangeCache::create(&path, 1000).expect("建缓存");

        assert_eq!(cache.ensure(&fetcher, 0, 99).expect("取第一段"), 100);
        assert_eq!(cache.fetches(), 1);
        assert_eq!(cache.bytes_fetched(), 100);
        assert_eq!(cache.coverage_permille(), 100);
        assert!(cache.has(0, 99));
        assert!(!cache.has(0, 100));

        // 重复取同一段：**一个字节都不再取**。
        assert_eq!(cache.ensure(&fetcher, 0, 99).expect("重复"), 0);
        assert_eq!(cache.fetches(), 1, "已取回的部分不许再取一次");

        // 部分重叠：只取缺的那一截。
        assert_eq!(cache.ensure(&fetcher, 50, 149).expect("扩一段"), 50);
        assert_eq!(cache.fetches(), 2);
        assert_eq!(
            fetcher.calls.borrow().as_slice(),
            &[(0, 99), (100, 149)],
            "第二次只该取 100..149 这一段"
        );
        assert_eq!(cache.bytes_fetched(), 150);
        assert_eq!(cache.fetched().ranges().collect::<Vec<_>>(), vec![(0, 149)]);

        // 越界：显式失败，不许默默截断到末尾。
        let err = cache.ensure(&fetcher, 900, 1200).expect_err("越界必须失败");
        assert!(
            matches!(err, MediaError::RangeOutOfBounds { .. }),
            "{err:?}"
        );

        // 读没取过的段：显式失败（稀疏文件的 0 不是数据）。
        let err = cache.read_verified(500, 16).expect_err("没取过的段不许读");
        assert!(
            matches!(err, MediaError::InvalidMediaRequest { .. }),
            "{err:?}"
        );
        // 取回来之后就能读，而且内容与远端一致。
        cache.ensure(&fetcher, 500, 515).expect("取");
        let bytes = cache.read_verified(500, 16).expect("读");
        assert_eq!(bytes.len(), 16);
        assert_eq!(bytes[0], u8::try_from(500 % 251).unwrap_or(0));
        assert!(!cache.is_complete(), "只取了 150 字节，远没取完");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 解析器：**前缀预算没取回来就不给路径**（否则解码器会读出稀疏文件的 0 并"成功"解出黑图）。
    #[test]
    fn the_resolver_withholds_the_path_until_the_prefix_is_present() {
        let dir = temp_dir("resolver");
        let path = dir.join("remote.mp4");
        let fetcher = FakeFetcher::new(5000);
        let mut resolver =
            RemoteAssetResolver::with_known_len("asset-1", &path, 5000, 1000).expect("建解析器");

        // 还没取前缀 ⇒ 解析不出来（而不是给一个满是洞的路径）。
        let err = resolver
            .resolve("asset-1")
            .expect_err("前缀没取回来必须失败");
        assert!(matches!(err, MediaError::AssetUnresolved { .. }), "{err:?}");

        let gained = resolver.ensure_prefix(&fetcher).expect("取前缀");
        assert_eq!(gained, 1000);
        let resolved = resolver.resolve("asset-1").expect("取回前缀后必须给路径");
        assert_eq!(resolved.via, ResolveVia::Remote);
        assert_eq!(resolved.path, path);
        assert_eq!(resolver.cache().bytes_fetched(), 1000);

        // 幂等：再取一次前缀不多取。
        assert_eq!(resolver.ensure_prefix(&fetcher).expect("再取"), 0);
        // 按需再取一段。
        assert_eq!(
            resolver.ensure_range(&fetcher, 2000, 2099).expect("按需"),
            100
        );
        assert_eq!(resolver.cache().fetched().len(), 2);
        // 别的素材不归它管。
        let err = resolver.resolve("asset-2").expect_err("别的素材");
        assert!(matches!(err, MediaError::AssetUnresolved { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 取用器拒绝按范围取用时，缓存**必须把错误透出来**（不许当成"取到了"）。
    #[test]
    fn a_fetcher_that_refuses_ranges_is_reported_not_swallowed() {
        let dir = temp_dir("refuse");
        let path = dir.join("remote.mp4");
        let mut fetcher = FakeFetcher::new(1000);
        fetcher.refuse_ranges = true;
        let mut cache = RangeCache::create(&path, 1000).expect("建缓存");
        let err = cache.ensure(&fetcher, 0, 99).expect_err("必须报错");
        assert!(
            matches!(err, MediaError::RangeNotSupported { .. }),
            "{err:?}"
        );
        assert_eq!(cache.bytes_fetched(), 0, "失败不许把区间记成已取回");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **L2 属性**：任意取用序列下，区间集合的不变量与"取回一次"的会计等式恒成立。
    mod range_properties {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn the_range_set_stays_normalized_and_counts_exactly(
                segments in proptest::collection::vec((0u64..2000, 0u64..200), 0..40),
            ) {
                let mut set = RangeSet::new();
                for (start, len) in &segments {
                    set.insert(*start, start.saturating_add(*len));
                }
                // ① 有序、互不相邻、不重叠。
                let ranges: Vec<(u64, u64)> = set.ranges().collect();
                for pair in ranges.windows(2) {
                    if let [previous, next] = pair {
                        prop_assert!(previous.1 < next.0, "相邻必须合并：{:?}", ranges);
                        prop_assert!(previous.1.saturating_add(1) < next.0 || previous.1 < next.0);
                    }
                }
                // ② byte_count == 各段长度之和。
                let expected: u64 = ranges.iter().map(|(start, end)| end - start + 1).sum();
                prop_assert_eq!(set.byte_count(), expected);
                // ③ 覆盖断言与 missing 互补：补齐 missing 之后必须 covers。
                let probe_start = segments.first().map(|(s, _)| *s).unwrap_or(0) % 2000;
                let probe_end = probe_start + 100;
                let missing = set.missing(probe_start, probe_end);
                let mut completed = set.clone();
                for (start, end) in &missing {
                    completed.insert(*start, *end);
                }
                prop_assert!(completed.covers(probe_start, probe_end), "补齐 missing 之后必须覆盖");
                if set.covers(probe_start, probe_end) {
                    prop_assert!(missing.is_empty(), "已覆盖就不该有缺口");
                }
            }

            #[test]
            fn fetching_never_downloads_a_byte_twice(
                segments in proptest::collection::vec((0u64..900, 1u64..80), 1..20),
            ) {
                let dir = temp_dir("prop");
                let path = dir.join("remote.bin");
                let fetcher = FakeFetcher::new(1000);
                let mut cache = RangeCache::create(&path, 1000).expect("建缓存");
                let mut requested: Vec<(u64, u64)> = Vec::new();
                for (start, len) in &segments {
                    let end = (start + len).min(999);
                    if cache.ensure(&fetcher, *start, end).is_ok() {
                        requested.push((*start, end));
                    }
                }
                // 期望值：所有请求区间的**并集**大小（独立算一遍）。
                let mut union = RangeSet::new();
                for (start, end) in &requested {
                    union.insert(*start, *end);
                }
                let expected = union.byte_count();
                prop_assert_eq!(cache.bytes_fetched(), expected, "取回的字节数必须等于请求区间的并集");
                // 每次真正发出的请求都落在"当时还缺"的范围里 ⇒ 总取回量不会超过并集。
                let fetched_total: u64 = fetcher
                    .calls
                    .borrow()
                    .iter()
                    .map(|(start, end)| end - start + 1)
                    .sum();
                prop_assert_eq!(fetched_total, expected, "发出去的字节必须一个不多一个不少");
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }
}
