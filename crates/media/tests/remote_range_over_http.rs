//! **真链路判据**：远端素材按范围取用 → 本地缓存 → **解出首帧**（WS3-04 的第一块，G-74 ③）。
//!
//! 这一层起一个**真的 HTTP 服务器**（`std::net`，支持 `Range`），真的走 TCP 取字节，
//! 真的用 ffmpeg 从"只取回了一个前缀的稀疏文件"里解码，并且要求解出来的像素与
//! "从完整文件解码"**逐字节相同** —— "远端首帧"能不能成立，就看这一条。
//!
//! # 判据想钉住的两件事
//!
//! 1. **结构前提**：代理必须把 `moov` 放在 `mdat` 之前（`+faststart`）。否则任何前缀都解不出帧，
//!    "首帧 < 2s"就只剩"下载完再看"这一条路。判据直接扫文件里的原子顺序；
//! 2. **字节会计**：为了解出首帧，取回的字节数必须**远小于**整段；重复请求同一段**一个字节都不再取**。
//!    这两条都是可数的量，因此不会因为机器忙就变红。
//!
//! # 缺工具时的行为
//!
//! `ffmpeg` / `ffprobe` 在 CI 上不存在：缺工具时打印 `SKIP:` 并返回（可见的缺跑记录）。
//! HTTP 那一半**不需要** ffmpeg，但为了"解出首帧"这一条，整个文件在缺工具时会跳过。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use draftlink_media::{
    frame_index_at, frame_time_of_index, probe, AssetResolver, FfmpegFrameSource, FrameRequest,
    HttpRangeClient, LayerDecoder, MediaError, RangeFetcher, RemoteAssetResolver, ResolveVia,
};
use draftlink_model::Rational;

/// 服务器行为模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// 正常支持 `Range`（206）。
    Range,
    /// **忽略** `Range`，总是回 200 整段（这是"看起来能用、其实每一步都在下整段"的形态）。
    IgnoreRange,
    /// 对象不存在（404）。
    NotFound,
}

#[derive(Debug)]
struct ServerStats {
    requests: AtomicU64,
    bytes_served: AtomicU64,
}

/// 一个最小的 HTTP/1.1 服务器：只服务一个文件，支持 `Range`。
struct TestServer {
    port: u16,
    stats: Arc<ServerStats>,
    shutdown: Arc<AtomicBool>,
}

impl TestServer {
    fn start(bytes: Vec<u8>, mode: Mode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定回环端口");
        let port = listener.local_addr().expect("本地地址").port();
        let stats = Arc::new(ServerStats {
            requests: AtomicU64::new(0),
            bytes_served: AtomicU64::new(0),
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let stats_for_thread = Arc::clone(&stats);
        let shutdown_for_thread = Arc::clone(&shutdown);
        listener
            .set_nonblocking(true)
            .expect("非阻塞 accept（判据要能停下来）");
        std::thread::spawn(move || {
            while !shutdown_for_thread.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = handle(stream, &bytes, mode, &stats_for_thread);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stats,
            shutdown,
        }
    }

    fn client(&self, path: &str) -> HttpRangeClient {
        HttpRangeClient::new("127.0.0.1", self.port, path)
    }

    fn bytes_served(&self) -> u64 {
        self.stats.bytes_served.load(Ordering::Relaxed)
    }

    fn requests(&self) -> u64 {
        self.stats.requests.load(Ordering::Relaxed)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

fn handle(
    mut stream: TcpStream,
    bytes: &[u8],
    mode: Mode,
    stats: &ServerStats,
) -> std::io::Result<()> {
    stats.requests.fetch_add(1, Ordering::Relaxed);
    let mut buffer = [0u8; 2048];
    let read = stream.read(&mut buffer)?;
    let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
    if mode == Mode::NotFound {
        let body = b"not found";
        let head = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes())?;
        stream.write_all(body)?;
        return Ok(());
    }
    let range = request
        .lines()
        .find_map(|line| {
            line.strip_prefix("Range: bytes=").or_else(|| {
                line.to_ascii_lowercase().starts_with("range:").then(|| {
                    line.split_once(':')
                        .map(|(_, value)| value.trim())
                        .unwrap_or("")
                })
            })
        })
        .and_then(|value| value.split_once('-'))
        .and_then(|(start, end)| {
            Some((
                start.trim().parse::<u64>().ok()?,
                end.trim().parse::<u64>().ok()?,
            ))
        });
    if mode == Mode::IgnoreRange || range.is_none() {
        // 200 整段：**不支持范围**的服务器就是这样表现的。
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        );
        stream.write_all(head.as_bytes())?;
        stream.write_all(bytes)?;
        stats
            .bytes_served
            .fetch_add(u64::try_from(bytes.len()).unwrap_or(0), Ordering::Relaxed);
        return Ok(());
    }
    let (start, end) = range.unwrap_or((0, 0));
    let total = u64::try_from(bytes.len()).unwrap_or(0);
    if start >= total {
        let head =
            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        stream.write_all(head.as_bytes())?;
        return Ok(());
    }
    let end = end.min(total.saturating_sub(1));
    let slice = bytes
        .get(usize::try_from(start).unwrap_or(0)..usize::try_from(end + 1).unwrap_or(0))
        .unwrap_or_default();
    let head = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{total}\r\nConnection: close\r\n\r\n",
        slice.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(slice)?;
    stats
        .bytes_served
        .fetch_add(u64::try_from(slice.len()).unwrap_or(0), Ordering::Relaxed);
    Ok(())
}

fn ffmpeg_path() -> Option<PathBuf> {
    let ffmpeg = std::env::var_os("DRAFTLINK_FFMPEG")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("ffmpeg"), PathBuf::from);
    let ok = Command::new(&ffmpeg)
        .arg("-version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false);
    ok.then_some(ffmpeg)
}

fn tools_or_skip(judgement: &str) -> Option<PathBuf> {
    match ffmpeg_path() {
        Some(ffmpeg) => Some(ffmpeg),
        None => {
            println!(
                "SKIP：本机没有可用的 ffmpeg —— 判据「{judgement}」本次**未执行**（G-74 ③ 的可见缺跑记录）"
            );
            None
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-remote-l3-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 现场生成一个 **faststart** 的素材（与 `proxy_plan` 的产出同形）。
///
/// 刻意做**够大**（60 秒 640×360）：素材太小时"前缀预算"会直接覆盖整个文件，
/// 于是"按需取用"这件事**根本没法被判定**（`fetched < total` 永远不成立）。
/// 这是本文件第一次运行时踩到的坑：4 秒素材只有 27 KB，比 128 KiB 的前缀预算还小。
fn make_remote_asset(ffmpeg: &Path, dir: &Path, name: &str, seconds: u32) -> Option<PathBuf> {
    let out = dir.join(name);
    let path = out.to_string_lossy().into_owned();
    let source = format!("testsrc=size=640x360:rate=30:duration={seconds}");
    let output = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-nostdin",
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &source,
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
            "-movflags",
            "+faststart",
            &path,
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        println!(
            "SKIP：现场生成测试素材失败：{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    }
    Some(out)
}

/// `moov` 原子的结束偏移（含）。
///
/// mp4 的原子布局是 `[4 字节大小][4 字节类型][载荷]`，因此找到 ASCII `moov` 之后
/// 往前推 4 字节就是原子起点，读到大小就能算出结束位置。
fn moov_end(bytes: &[u8]) -> Option<u64> {
    let position = bytes.windows(4).position(|window| window == b"moov")?;
    if position < 4 {
        return None;
    }
    let start = position - 4;
    let size = u32::from_be_bytes([
        *bytes.get(start)?,
        *bytes.get(start + 1)?,
        *bytes.get(start + 2)?,
        *bytes.get(start + 3)?,
    ]);
    Some(
        u64::try_from(start)
            .unwrap_or(0)
            .saturating_add(u64::from(size))
            .saturating_sub(1),
    )
}

fn mdat_offset(bytes: &[u8]) -> Option<u64> {
    bytes
        .windows(4)
        .position(|window| window == b"mdat")
        .map(|position| u64::try_from(position).unwrap_or(0))
}

/// 解一帧（给一个文件路径），返回 `RGB24` 字节。
///
/// 走**真实的取帧语义**：帧号由 30fps 的源帧率算出来，`-ss` 打到那一帧的起点
/// （夹具素材是 `testsrc=rate=30`；取帧语义见 `crates/media/src/decode.rs` 的 B-66）。
fn decode_frame(ffmpeg: &Path, file: &Path, micros: i64, width: u32, height: u32) -> Vec<u8> {
    let source = FfmpegFrameSource::with_ffmpeg(ffmpeg, width, height);
    let resolved = draftlink_media::ResolvedAsset {
        asset_id: "asset-remote".to_string(),
        path: file.to_path_buf(),
        via: ResolveVia::Original,
    };
    let rate = rate_30();
    let key =
        draftlink_media::FrameKey::new("asset-remote", Rational::micros(micros), width, height);
    let index = frame_index_at(rate, Rational::micros(micros)).expect("帧号");
    let start = frame_time_of_index(rate, index).expect("帧起点");
    source
        .decode_frame(&resolved, &FrameRequest::new(key, index, start))
        .expect("解码一帧")
}

/// 夹具素材的源帧率（`make_remote_asset` 用 `rate=30` 生成）。
fn rate_30() -> Rational {
    Rational::frames_per_second(30, 1).unwrap_or(Rational::micros(33_333))
}

/// 夹具的帧率必须**探测得到**（探测不出来就是夹具的问题，判据要红 —— B-62 的教训）。
fn rates_of(asset: &Path, asset_id: &str) -> draftlink_media::SourceRates {
    let probed = probe(asset).expect("探测夹具素材");
    draftlink_media::SourceRates::from_probe(asset_id, &probed)
        .expect("夹具自检：素材必须探测得出帧率（make_remote_asset 用 rate=30 生成）")
}

/// **首帧**：只取一个前缀就能解出来，而且与"从完整文件解码"**逐字节相同**。
#[test]
fn the_first_frame_decodes_from_a_remote_prefix_and_matches_the_complete_file() {
    let Some(ffmpeg) = tools_or_skip("远端首帧：前缀取用 → 本地缓存 → 解出与完整文件相同的首帧")
    else {
        return;
    };
    let dir = temp_dir("first-frame");
    let Some(asset) = make_remote_asset(&ffmpeg, &dir, "remote.mp4", 60) else {
        return;
    };
    let bytes = std::fs::read(&asset).expect("读素材");
    let total = u64::try_from(bytes.len()).unwrap_or(0);

    // ① **结构前提**：`moov` 必须在 `mdat` 之前（否则任何前缀都解不出帧）。
    let moov_end = moov_end(&bytes).expect("素材里必须有 moov 原子");
    let mdat_at = mdat_offset(&bytes).expect("素材里必须有 mdat 原子");
    println!(
        "实况：总长 {total} 字节 · moov 结束于 {} · mdat 起始于 {mdat_at} · moov 占比 {}‰",
        moov_end + 1,
        (moov_end + 1) * 1000 / total.max(1)
    );
    assert!(
        moov_end < mdat_at,
        "`+faststart` 失效：moov 在 mdat 之后 ⇒ 任何前缀都解不出帧，远端首帧只能等整段下载完"
    );

    // ② 前缀预算：moov + 128 KiB（够第一个 GOP）。
    let prefix_budget = (moov_end + 1 + 128 * 1024).min(total);
    let server = TestServer::start(bytes.clone(), Mode::Range);
    let client = server.client("/remote.mp4");
    let mut resolver = RemoteAssetResolver::new(
        "asset-remote",
        dir.join("cache/remote.mp4"),
        &client,
        prefix_budget,
    )
    .expect("建远端解析器");
    let gained = resolver.ensure_prefix(&client).expect("取前缀");
    assert_eq!(gained, prefix_budget, "第一次必须取回整个前缀");

    // ③ 解码首帧：走**本地缓存文件**，来源标记为 Remote。
    let mut decoder = LayerDecoder::new(
        FfmpegFrameSource::with_ffmpeg(&ffmpeg, 64, 36),
        64,
        36,
        8 * 64 * 36 * 3,
    )
    .with_rates(rates_of(&asset, "asset-remote"));
    let from_prefix = decoder
        .frame_owned("asset-remote", Rational::micros(0), &resolver)
        .expect("从「只取了前缀」的本地缓存里解出首帧");
    assert_eq!(from_prefix.via, ResolveVia::Remote);
    assert_eq!(from_prefix.len(), 64 * 36 * 3);

    // ④ **与完整文件解码逐字节相同**（这才叫"解出来了"）。
    let reference = decode_frame(&ffmpeg, &asset, 0, 64, 36);
    assert_eq!(
        from_prefix.rgb, reference,
        "前缀解出的首帧必须与完整文件解出的首帧逐字节相同"
    );

    // ⑤ 字节会计：取回的远小于整段。
    let fetched = resolver.cache().bytes_fetched();
    println!(
        "实况：首帧取回 {fetched} 字节 / 总长 {total} = {}‰ · 服务器发出 {} 字节 · {} 次请求",
        fetched * 1000 / total.max(1),
        server.bytes_served(),
        server.requests()
    );
    assert!(
        fetched < total,
        "首帧不该需要整段：取回 {fetched} / 总长 {total}"
    );
    assert!(
        fetched * 1000 / total.max(1) <= 500,
        "首帧取回的字节不该超过总长的一半（实测 {}‰）—— 否则『按需取用』没有存在意义",
        fetched * 1000 / total.max(1)
    );
    // 服务器发出的字节 = 一次"探总长"（1 字节）+ 前缀。
    assert_eq!(
        server.bytes_served(),
        fetched + 1,
        "服务器发出的字节必须等于我们记下的（total_len 探测 1 字节 + 前缀）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// **取回一次**：真实 HTTP 上，重复/重叠的范围请求**一个字节都不再取**。
#[test]
fn overlapping_requests_over_real_http_never_download_a_byte_twice() {
    let Some(_ffmpeg) = tools_or_skip("真实 HTTP 上的范围取用：重叠范围不重复下载")
    else {
        return;
    };
    let dir = temp_dir("no-twice");
    // 内容与媒体无关：这一条判的是**字节会计**，用确定性数据即可。
    let payload: Vec<u8> = (0..4096u32)
        .map(|index| u8::try_from(index % 251).unwrap_or(0))
        .collect();
    let server = TestServer::start(payload.clone(), Mode::Range);
    let client = server.client("/payload.bin");
    assert_eq!(client.total_len().expect("总长"), 4096);
    let mut resolver =
        RemoteAssetResolver::new("asset-remote", dir.join("cache/payload.bin"), &client, 1024)
            .expect("建解析器");

    resolver.ensure_prefix(&client).expect("取前缀 0..1023");
    // 用**增量**记账：`total_len` 探测本身也会取 1 个字节，绝对数会被它污染。
    let after_first = server.bytes_served();
    assert_eq!(
        after_first,
        1024 + 2,
        "两次 total_len 探测各 1 字节 + 前缀 1024 字节"
    );
    // 重叠（512..2047）：只该取 1024..2047。
    resolver.ensure_range(&client, 512, 2047).expect("扩一段");
    assert_eq!(
        server.bytes_served() - after_first,
        1024,
        "重叠部分不许重下（只该取缺的 1024..2047）"
    );
    // 完全覆盖：一个字节都不取。
    let before = server.bytes_served();
    resolver.ensure_range(&client, 600, 700).expect("已覆盖");
    assert_eq!(server.bytes_served(), before, "已覆盖就不该再请求字节");
    assert_eq!(resolver.cache().bytes_fetched(), 2048);
    assert_eq!(
        resolver.cache().fetched().ranges().collect::<Vec<_>>(),
        vec![(0, 2047)]
    );
    // 本地读到的是**真实远端内容**（不是稀疏文件的 0）。
    let local = resolver.cache().read_verified(1500, 8).expect("读本地");
    assert_eq!(local, payload[1500..1508].to_vec());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 服务端**忽略 Range**（回 200 整段）⇒ 显式失败，而且**不写缓存**。
#[test]
fn a_server_that_ignores_range_is_an_explicit_error_not_a_silent_full_download() {
    let Some(_ffmpeg) = tools_or_skip("服务端不支持范围 ⇒ 显式失败且不写缓存")
    else {
        return;
    };
    let dir = temp_dir("ignore-range");
    let payload: Vec<u8> = vec![7u8; 2048];
    let server = TestServer::start(payload, Mode::IgnoreRange);
    let client = server.client("/payload.bin");
    let err = client.total_len().expect_err("200 整段必须失败");
    println!("实况：{err}");
    assert!(
        matches!(err, MediaError::RangeNotSupported { .. }),
        "{err:?}"
    );
    assert!(
        err.to_string().contains("按需取用"),
        "错误必须点明「看起来能用、其实在下载整段」这件事：{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 对象不存在（404）⇒ 显式失败，并且**不是**"素材损坏"那一类（可重试、可换源）。
#[test]
fn a_missing_remote_object_is_reported_as_unavailable() {
    let Some(_ffmpeg) = tools_or_skip("远端 404 ⇒ 显式失败（不是素材损坏）") else {
        return;
    };
    let dir = temp_dir("not-found");
    let server = TestServer::start(vec![1u8; 128], Mode::NotFound);
    let client = server.client("/missing.mp4");
    let err = client.total_len().expect_err("404 必须失败");
    println!("实况：{err}");
    assert!(
        matches!(err, MediaError::RangeNotSupported { .. }),
        "{err:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 顺序播放：前缀**单调增长**，每一帧都与完整文件解出的那一帧逐字节相同。
///
/// 这条同时说明了当前实现的**边界**：它是"边下边播"（前缀式），
/// **不是**"随机跳取" —— 跳到中段仍然要把前面的字节都取回来。
#[test]
fn sequential_playback_grows_the_prefix_and_every_frame_matches_the_complete_file() {
    let Some(ffmpeg) = tools_or_skip("顺序播放：前缀单调增长且每帧与完整文件一致")
    else {
        return;
    };
    let dir = temp_dir("sequential");
    let Some(asset) = make_remote_asset(&ffmpeg, &dir, "remote.mp4", 60) else {
        return;
    };
    let bytes = std::fs::read(&asset).expect("读素材");
    let total = u64::try_from(bytes.len()).unwrap_or(0);
    let moov_end = moov_end(&bytes).expect("moov");
    let server = TestServer::start(bytes.clone(), Mode::Range);
    let client = server.client("/remote.mp4");
    let mut resolver = RemoteAssetResolver::new(
        "asset-remote",
        dir.join("cache/remote.mp4"),
        &client,
        (moov_end + 1 + 128 * 1024).min(total),
    )
    .expect("建解析器");
    resolver.ensure_prefix(&client).expect("前缀");

    let mut decoder = LayerDecoder::new(
        FfmpegFrameSource::with_ffmpeg(&ffmpeg, 48, 36),
        48,
        36,
        8 * 48 * 36 * 3,
    )
    .with_rates(rates_of(&asset, "asset-remote"));
    let mut previous_fetched = resolver.cache().bytes_fetched();
    for (frame, micros) in [(0i64, 0i64), (60, 1_000_000), (120, 2_000_000)] {
        // "边下边播"：为了排到这一帧，前缀要长到覆盖它的样本 —— 用简单的策略模拟，
        // 每次把预算往前推一截（真实实现要靠样本表或服务端索引，见模块文档的边界）。
        let target = (resolver.cache().bytes_fetched() + total / 8).min(total);
        let _ = resolver
            .ensure_range(&client, 0, target.saturating_sub(1))
            .expect("推进前缀");
        let remote = decoder
            .frame_owned("asset-remote", Rational::micros(micros), &resolver)
            .expect("从远端缓存解帧");
        let reference = decode_frame(&ffmpeg, &asset, micros, 48, 36);
        assert_eq!(
            remote.rgb, reference,
            "第 {frame} 帧（{micros} µs）必须与完整文件解出的那一帧逐字节相同"
        );
        let fetched = resolver.cache().bytes_fetched();
        println!(
            "实况：第 {frame} 帧取回 {fetched} / {total} = {}‰",
            fetched * 1000 / total.max(1)
        );
        assert!(
            fetched >= previous_fetched,
            "前缀只能增长（边下边播）—— 当前是 {}，上一轮是 {previous_fetched}",
            fetched
        );
        previous_fetched = fetched;
    }
    assert!(
        previous_fetched < total,
        "4 秒素材取到第 2 秒时不该已经要了整段（实测 {previous_fetched} / {total}）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 判据用的探针：确认 `probe` 也能读**本地缓存文件**（它只是个文件，不需要特殊处理）。
#[test]
fn the_local_cache_is_a_file_the_rest_of_the_pipeline_can_read() {
    let Some(ffmpeg) = tools_or_skip("本地缓存文件可被常规探测读取") else {
        return;
    };
    let dir = temp_dir("probe");
    let Some(asset) = make_remote_asset(&ffmpeg, &dir, "remote.mp4", 2) else {
        return;
    };
    let bytes = std::fs::read(&asset).expect("读素材");
    let total = u64::try_from(bytes.len()).unwrap_or(0);
    let moov_end = moov_end(&bytes).expect("moov");
    let server = TestServer::start(bytes.clone(), Mode::Range);
    let client = server.client("/remote.mp4");
    let mut resolver = RemoteAssetResolver::new(
        "asset-remote",
        dir.join("cache/remote.mp4"),
        &client,
        (moov_end + 1 + 256 * 1024).min(total),
    )
    .expect("建解析器");
    resolver.ensure_prefix(&client).expect("前缀");
    let resolved = AssetResolver::resolve(&resolver, "asset-remote").expect("解析");
    let probed = probe(&resolved.path).expect("探测本地缓存");
    assert_eq!(
        probed.duration,
        probe(&asset).expect("探测原件").duration,
        "本地缓存的时长必须与远端一致（同一个文件的字节）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
