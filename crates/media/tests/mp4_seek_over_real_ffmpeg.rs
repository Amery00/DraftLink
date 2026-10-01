//! **真链路判据**：随机跳取（WS3-04；`known-gaps.md` 的 **G-74 ③**，B2/IT12）。
//!
//! 这一轮把"某一时刻要取哪几个字节"做出来了（`crates/media/src/mp4.rs` 读 `moov` 的样本表）。
//! 判据必须回答两个问题，而且都要有**独立来源的期望值**：
//!
//! 1. **表算对了吗**：把解析出来的每个样本的 `(offset, size, 关键帧)` 与 **ffprobe 的包表**
//!    逐条比对（900 个样本，一条不差）。ffprobe 是**另一个实现**，它的包表不是从我的代码
//!    推出来的 —— 这正是"独立口径"；
//! 2. **窗口够不够**：只取回"`moov` + 目标帧所在的那个窗口"，然后用真 ffmpeg 从这份
//!    **只有那几段字节**的本地文件里解出那一帧，与"完整文件解出的那一帧"**逐字节相同**。
//!    这条是**因果**判据：窗口算错了（少了关键帧、少了目标样本）就必然解不出同一帧。
//!
//! # 缺工具时的行为（G-74 的纪律）
//!
//! `ffmpeg` / `ffprobe` 在 CI 上**不存在**：缺工具时每条判据打印 `SKIP:` 并返回 ——
//! 一份**可见的缺跑记录**，不是"通过"。

// 判据代码允许 unwrap/expect/panic：它们失败的方式就是"测试红"。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;

use draftlink_media::{
    fetch_window_for_time, probe, FfmpegFrameSource, FrameKey, FrameRequest, Mp4Index, RangeCache,
    RangeFetcher, ResolveVia, ResolvedAsset, SourceRates,
};
use draftlink_model::Rational;

/// 取窗口时留的余量：**解码器要读一点窗口外的字节**。
///
/// 这个数字是量出来的，不是猜的（本轮实测）：
/// **余量 0 ⇒ 真 ffmpeg 解不出来**（窗口边界不够它读完一个 NAL / 探一点相邻字节）；
/// **4 KiB ⇒ 够**（与完整文件解出的那一帧逐字节相同，取回总量 26‰）；
/// 64 KiB 也够但明显浪费（取回总量 158‰）。
const WINDOW_MARGIN: u64 = 4 * 1024;

#[derive(Clone, Debug)]
struct Tools {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

impl Tools {
    fn detect() -> Option<Self> {
        let tools = Self {
            ffmpeg: std::env::var_os("DRAFTLINK_FFMPEG")
                .filter(|v| !v.is_empty())
                .map_or_else(|| PathBuf::from("ffmpeg"), PathBuf::from),
            ffprobe: std::env::var_os("DRAFTLINK_FFPROBE")
                .filter(|v| !v.is_empty())
                .map_or_else(|| PathBuf::from("ffprobe"), PathBuf::from),
        };
        for binary in [&tools.ffmpeg, &tools.ffprobe] {
            let ok = Command::new(binary)
                .arg("-version")
                .output()
                .map(|out| out.status.success())
                .unwrap_or(false);
            if !ok {
                return None;
            }
        }
        Some(tools)
    }
}

fn tools_or_skip(judgement: &str) -> Option<Tools> {
    match Tools::detect() {
        Some(tools) => Some(tools),
        None => {
            println!(
                "SKIP：本机没有可用的 ffmpeg / ffprobe —— 判据「{judgement}」本次**未执行**（G-74 ③ 的可见缺跑记录）"
            );
            None
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-mp4-seek-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 现场生成一段 `testsrc` 视频：**`+faststart`**（moov 在 mdat 之前）＋每 30 帧一个关键帧
/// （1 秒一个 GOP ⇒ 窗口最多 1 秒的数据）。
fn make_clip(tools: &Tools, dir: &Path, seconds: u32) -> Option<PathBuf> {
    let out = dir.join("clip.mp4");
    let path = out.to_string_lossy().into_owned();
    let source = format!("testsrc=size=640x360:rate=30:duration={seconds}");
    let output = Command::new(&tools.ffmpeg)
        .args([
            "-hide_banner",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            &source,
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "30",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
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

/// `moov` 盒子的结束位置（前缀要取到哪里才够解析样本表）。
fn moov_end(bytes: &[u8]) -> Option<u64> {
    let boxes =
        draftlink_media::walk_boxes(bytes, 0, u64::try_from(bytes.len()).unwrap_or(0)).ok()?;
    boxes
        .iter()
        .find(|header| &header.kind == b"moov")
        .map(|header| header.end().saturating_sub(1))
}

/// **本地文件版的范围取用器**（判据用）。
///
/// 刻意不用 HTTP：上一轮已经判过 HTTP `Range` 那条链路；这一轮要判的是
/// **"该取哪一段"**，因此把"从哪取"简化成本地文件读取，并**记账**读了多少字节。
struct FileFetcher {
    bytes: Vec<u8>,
    served: Cell<u64>,
    requests: Cell<u64>,
}

impl FileFetcher {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            served: Cell::new(0),
            requests: Cell::new(0),
        }
    }
}

impl RangeFetcher for FileFetcher {
    fn total_len(&self) -> Result<u64, draftlink_media::MediaError> {
        Ok(u64::try_from(self.bytes.len()).unwrap_or(0))
    }

    fn fetch_range(&self, start: u64, end: u64) -> Result<Vec<u8>, draftlink_media::MediaError> {
        let start = usize::try_from(start).unwrap_or(usize::MAX);
        let end = usize::try_from(end).unwrap_or(usize::MAX);
        let slice = self.bytes.get(start..=end).ok_or_else(|| {
            draftlink_media::MediaError::RangeOutOfBounds {
                start: u64::try_from(start).unwrap_or(u64::MAX),
                end: u64::try_from(end).unwrap_or(u64::MAX),
                total_len: u64::try_from(self.bytes.len()).unwrap_or(0),
            }
        })?;
        self.served.set(
            self.served
                .get()
                .saturating_add(u64::try_from(slice.len()).unwrap_or(0)),
        );
        self.requests.set(self.requests.get().saturating_add(1));
        Ok(slice.to_vec())
    }
}

/// ffprobe 的包表：`(pos, size, 是不是关键帧)`。
fn ffprobe_packets(tools: &Tools, asset: &Path) -> Option<Vec<(u64, u64, bool)>> {
    let output = Command::new(&tools.ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v",
            "-show_packets",
            "-show_entries",
            "packet=pos,size,flags",
            "-of",
            "compact=p=0:nk=0",
        ])
        .arg(asset)
        .output()
        .ok()?;
    if !output.status.success() {
        println!(
            "SKIP：ffprobe 读包表失败：{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut packets = Vec::new();
    for line in text.lines() {
        let mut pos = None;
        let mut size = None;
        let mut key = false;
        for field in line.split('|') {
            let Some((key_name, value)) = field.split_once('=') else {
                continue;
            };
            match key_name {
                "pos" => pos = value.trim().parse::<u64>().ok(),
                "size" => size = value.trim().parse::<u64>().ok(),
                "flags" => key = value.contains('K'),
                _ => {}
            }
        }
        packets.push((pos?, size?, key));
    }
    Some(packets)
}

/// 解一帧（给定文件路径与时刻），返回 `RGB24` 字节。
fn decode_at(tools: &Tools, file: &Path, micros: i64) -> Vec<u8> {
    let probed = probe(file).expect("探测（不解码就不知道帧率）");
    let rates = SourceRates::from_probe("asset", &probed).expect("夹具必须有帧率");
    let rate = rates.get("asset").expect("帧率");
    let key = FrameKey::new("asset", Rational::micros(micros), 320, 180);
    let index = draftlink_media::frame_index_at(rate, Rational::micros(micros)).expect("帧号");
    let start = draftlink_media::frame_time_of_index(rate, index).expect("帧起点");
    let resolved = ResolvedAsset {
        asset_id: "asset".to_string(),
        path: file.to_path_buf(),
        via: ResolveVia::Original,
    };
    let source = FfmpegFrameSource::with_ffmpeg(&tools.ffmpeg, 320, 180);
    source
        .decode_frame(&resolved, &FrameRequest::new(key, index, start))
        .expect("解码")
}

fn count_differing(left: &[u8], right: &[u8]) -> usize {
    left.iter()
        .zip(right.iter())
        .filter(|(a, b)| a != b)
        .count()
}

/// **样本表 == ffprobe 的包表**（逐条比对 900 个样本：偏移、字节数、关键帧）。
///
/// 这是本轮最值钱的一条判据：ffprobe 的包表是**另一个实现**算出来的，
/// 因此"表算对了"这件事有独立来源的期望值，而不是从我的代码倒推。
#[test]
fn the_sample_table_matches_ffprobe_packet_offsets_for_every_sample() {
    let Some(tools) = tools_or_skip("样本表 vs ffprobe 包表（逐条）") else {
        return;
    };
    let dir = temp_dir("oracle");
    let Some(clip) = make_clip(&tools, &dir, 30) else {
        return;
    };
    let bytes = std::fs::read(&clip).expect("读素材");
    let total = u64::try_from(bytes.len()).unwrap_or(0);
    let moov_last = moov_end(&bytes).expect("moov");
    // **只给 moov 那一段字节**：远端情形拿到的前缀就是这个量级。
    let index = Mp4Index::parse(&bytes[..usize::try_from(moov_last + 1).unwrap_or(0)])
        .expect("只用 moov 就能解析样本表");
    let packets = ffprobe_packets(&tools, &clip).expect("ffprobe 包表");

    println!(
        "实况：总长 {total} 字节 · moov 结束于 {moov_last}（{}‰）· 样本表 {} 个样本 · ffprobe 包表 {} 条 · 时间刻度 {}",
        (moov_last + 1) * 1000 / total.max(1),
        index.sample_count(),
        packets.len(),
        index.timescale()
    );
    assert_eq!(
        usize::try_from(index.sample_count()).unwrap_or(0),
        packets.len(),
        "样本数与 ffprobe 的包数必须一致"
    );
    let mut mismatches = Vec::new();
    for (position, (pos, size, key)) in packets.iter().enumerate() {
        let sample = index
            .sample(u32::try_from(position).unwrap_or(0))
            .expect("样本");
        if sample.offset != *pos || sample.size != *size || sample.is_sync != *key {
            mismatches.push(format!(
                "第 {position} 个：我算 ({}, {}, sync={}) vs ffprobe ({pos}, {size}, sync={key})",
                sample.offset, sample.size, sample.is_sync
            ));
        }
    }
    assert!(
        mismatches.is_empty(),
        "样本表与 ffprobe 的包表不一致（{} 处）：{:?}",
        mismatches.len(),
        mismatches.iter().take(5).collect::<Vec<_>>()
    );
    assert!(index.sync_count() > 0, "夹具每 30 帧一个关键帧");
    let _ = std::fs::remove_dir_all(&dir);
}

/// **窗口够不够**（因果判据）：只取 `moov` + 目标帧的窗口 ⇒ 解出的那一帧与完整文件**逐字节相同**。
#[test]
fn a_windowed_fetch_decodes_the_same_frame_as_the_complete_file() {
    let Some(tools) = tools_or_skip("窗口取用 ⇒ 与完整文件解出同一帧") else {
        return;
    };
    let dir = temp_dir("window");
    let Some(clip) = make_clip(&tools, &dir, 30) else {
        return;
    };
    let bytes = std::fs::read(&clip).expect("读素材");
    let total = u64::try_from(bytes.len()).unwrap_or(0);
    let moov_last = moov_end(&bytes).expect("moov");
    let index =
        Mp4Index::parse(&bytes[..usize::try_from(moov_last + 1).unwrap_or(0)]).expect("解析样本表");

    // 两个目标：**正好落在 GOP 边界上**（窗口=1 个样本）与**落在 GOP 中间**
    // （窗口必须从关键帧起、覆盖到目标）—— 后者才是跳取的常态。
    for (label, target_micros) in [
        ("GOP 边界（20.0 秒）", 20_000_000i64),
        ("GOP 中间（20.5 秒）", 20_500_000),
    ] {
        let window = index.window_for_time_micros(target_micros).expect("窗口");
        println!(
            "实况（{label}）：目标样本 {} · 从关键帧 {} 起 · 覆盖 {} 个样本 · 窗口 {} 字节 / 总长 {total} = {}‰",
            window.target,
            window.keyframe,
            window.samples,
            window.bytes,
            window.bytes * 1000 / total.max(1)
        );
        if label.starts_with("GOP 中间") {
            assert!(
                window.keyframe < window.target,
                "GOP 中间的时刻必须从**更早**的关键帧开始解（keyframe {} vs target {}）",
                window.keyframe,
                window.target
            );
            assert!(window.samples > 1, "窗口要覆盖关键帧到目标之间的样本");
        }

        // ① 只有 moov 的数字节（前缀）与目标窗口（带余量）。
        let fetcher = FileFetcher::new(bytes.clone());
        let cache_path = dir.join(format!("cache-{target_micros}.mp4"));
        let mut cache = RangeCache::create(&cache_path, total).expect("建缓存");
        let moov_gained = cache
            .ensure(&fetcher, 0, moov_last)
            .expect("取 moov（前缀）");
        assert_eq!(moov_gained, moov_last + 1, "第一次必须取回整个 moov 段");
        let fetched =
            fetch_window_for_time(&fetcher, &mut cache, &index, target_micros, WINDOW_MARGIN)
                .expect("取窗口");
        let total_fetched = cache.bytes_fetched();
        println!(
            "实况（{label}）：本次取回 {} 字节（moov {} + 窗口 {} + 余量）· 累计覆盖 {}‰ · 请求 {} 次 · 服务器发出 {} 字节",
            fetched.fetched,
            moov_last + 1,
            fetched.window.bytes,
            cache.coverage_permille(),
            fetcher.requests.get(),
            fetcher.served.get()
        );
        assert!(
            total_fetched * 1000 / total.max(1) <= 100,
            "跳到 20 秒处不该取回整段的 10% 以上（实测 {total_fetched} / {total} = {}‰）—— \
             否则「随机跳取」没有存在意义",
            total_fetched * 1000 / total.max(1)
        );

        // ② 从**只有那几段字节**的本地文件里解码那一帧，与完整文件解出的那一帧逐字节相同。
        let from_window = decode_at(&tools, &cache_path, target_micros);
        let reference = decode_at(&tools, &clip, target_micros);
        let differing = count_differing(&from_window, &reference);
        println!(
            "实况（{label}）：从窗口解出的那一帧 {} 字节 · 与完整文件解出的差 {differing} 字节",
            from_window.len()
        );
        assert_eq!(
            differing, 0,
            "窗口解出的那一帧必须与完整文件逐字节相同（差 {differing} 字节 ⇒ 窗口少了关键帧或目标样本）"
        );
        assert_eq!(from_window.len(), 320 * 180 * 3);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// **窗口 vs 顺序补齐前缀**：同一个时刻，两种策略各要下多少字节（把"随机跳取"的收益量出来）。
#[test]
fn a_window_costs_far_less_than_filling_the_prefix_up_to_that_point() {
    let Some(tools) = tools_or_skip("窗口 vs 顺序补齐前缀的字节对比") else {
        return;
    };
    let dir = temp_dir("compare");
    let Some(clip) = make_clip(&tools, &dir, 30) else {
        return;
    };
    let bytes = std::fs::read(&clip).expect("读素材");
    let total = u64::try_from(bytes.len()).unwrap_or(0);
    let moov_last = moov_end(&bytes).expect("moov");
    let index =
        Mp4Index::parse(&bytes[..usize::try_from(moov_last + 1).unwrap_or(0)]).expect("解析样本表");

    for target_micros in [5_000_000i64, 20_000_000, 29_000_000] {
        let window = index.window_for_time_micros(target_micros).expect("窗口");
        // 顺序补齐前缀：moov + 从 mdat 到目标样本末尾的全部字节。
        let prefix_bytes = window
            .end_offset
            .saturating_add(1)
            .saturating_sub(window.start_offset)
            .saturating_add(window.start_offset);
        let window_bytes = window.bytes.saturating_add(moov_last + 1);
        println!(
            "实况：t = {} 秒 ⇒ 窗口策略 {} 字节（{}‰）vs 顺序补齐前缀 {} 字节（{}‰）",
            target_micros / 1_000_000,
            window_bytes,
            window_bytes * 1000 / total.max(1),
            prefix_bytes,
            prefix_bytes * 1000 / total.max(1)
        );
        assert!(
            window_bytes * 4 < prefix_bytes,
            "跳取到 {} 秒时，窗口必须显著小于顺序补齐（窗口 {window_bytes} vs 前缀 {prefix_bytes}）",
            target_micros / 1_000_000
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
