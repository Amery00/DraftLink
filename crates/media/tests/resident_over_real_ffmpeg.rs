//! **真链路判据**：常驻解码器（WS3-03 的吞吐半边，`known-gaps.md` 的 **G-76 ④**）。
//!
//! 前面那些判据验的是会计（游标、环、重启），这里验的是**结论**：
//!
//! 1. **逐字节等价**：常驻路径解出来的帧与"每帧起一次 ffmpeg"那条路径**逐字节相同**
//!    （等价判据 —— 常驻进程换掉了进程模型，就不能换掉像素）；
//! 2. **真的只起一个进程**：120 帧顺序播放 = 1 次 `spawn`（旧路径 = 120 次）；
//! 3. **吞吐进预算**：每帧耗时必须落进 16.6 ms（60fps）之内，并与旧路径的数量级对比；
//! 4. **回看与随机访问**：环内回看零重启、环外恰好重启一次，且仍然是对的帧；
//! 5. **失败是响亮的**：垃圾输入不许"读到一帧空画面"，也不许挂住；
//! 6. **帧率前提有牙齿**：故意声明错帧率 ⇒ 画面确实错位（所以"探测得到的帧率"不是装饰）。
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

use std::path::{Path, PathBuf};
use std::process::Command;

use draftlink_media::{
    frame_index_at, frame_time_of_index, probe, CacheFirstResolver, FfmpegFrameSource, FrameKey,
    FrameRequest, LayerDecoder, MediaError, ResidentPool, ResidentSpec, ResolveVia, ResolvedAsset,
    SourceRates,
};
use draftlink_model::{Anchor, Clip, PlaybackIndex, Project, Rational, Timeline, Track, TrackKind};

/// 60fps 一帧的预算（纳秒）—— WS3-03 的出口判据。
const FRAME_BUDGET_NS: u128 = 16_666_667;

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
                "SKIP：本机没有可用的 ffmpeg / ffprobe —— 判据「{judgement}」本次**未执行**（G-76 ④ 的可见缺跑记录）"
            );
            None
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-resident-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 现场生成一段 `testsrc` 视频（30fps；`rate` 显式写死，判据的期望值依赖它）。
fn make_clip(
    tools: &Tools,
    dir: &Path,
    name: &str,
    seconds: u32,
    width: u32,
    height: u32,
) -> Option<PathBuf> {
    let out = dir.join(name);
    let path = out.to_string_lossy().into_owned();
    let source = format!("testsrc=size={width}x{height}:rate=30:duration={seconds}");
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
            "-pix_fmt",
            "yuv420p",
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

fn us(micros: i64) -> Rational {
    Rational::micros(micros)
}

fn rate_30() -> Rational {
    Rational::frames_per_second(30, 1).unwrap_or(Rational::micros(33_333))
}

fn rate_60() -> Rational {
    Rational::frames_per_second(60, 1).unwrap_or(Rational::micros(16_667))
}

/// 夹具自检：素材必须探测得出帧率（探不出来就让判据红 —— B-62 的教训）。
fn rates_of(asset: &Path, asset_id: &str) -> SourceRates {
    let probed = probe(asset).expect("探测夹具素材");
    SourceRates::from_probe(asset_id, &probed).expect("夹具自检：素材必须探测得出帧率")
}

fn spec_of(asset_id: &str, path: &Path, width: u32, height: u32) -> ResidentSpec {
    ResidentSpec::new(asset_id, path, width, height)
}

/// 第 `index` 帧的起点（微秒）—— 用精确有理数算，不用微秒倒推（见 `decode.rs` 的 B-66）。
fn start_of(rate: Rational, index: i64) -> i64 {
    frame_time_of_index(rate, index).expect("帧起点")
}

/// 一次性路径（每帧起一次 ffmpeg）解第 `index` 帧：判据的**独立对照**。
fn one_shot_frame(
    tools: &Tools,
    asset: &Path,
    rate: Rational,
    index: i64,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let source = FfmpegFrameSource::with_ffmpeg(&tools.ffmpeg, width, height);
    let resolved = ResolvedAsset {
        asset_id: "asset-resident".to_string(),
        path: asset.to_path_buf(),
        via: ResolveVia::Original,
    };
    let exact = Rational::frame_duration(rate)
        .and_then(|duration| duration.checked_mul(Rational::micros(index)))
        .expect("精确帧起点");
    let key = FrameKey::new("asset-resident", exact, width, height);
    let request = FrameRequest::new(key, index, start_of(rate, index));
    source
        .decode_frame(&resolved, &request)
        .expect("一次性解码")
}

fn count_differing(left: &[u8], right: &[u8]) -> usize {
    left.iter()
        .zip(right.iter())
        .filter(|(a, b)| a != b)
        .count()
}

/// **等价判据（核心）**：常驻路径与"每帧起一次 ffmpeg"路径**逐字节相同**。
#[test]
fn resident_frames_are_byte_identical_to_the_one_shot_path() {
    let Some(tools) = tools_or_skip("常驻解码与一次性解码逐字节等价") else {
        return;
    };
    let dir = temp_dir("equivalence");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 2, 320, 240) else {
        return;
    };
    let rate = rate_30();
    let mut pool = ResidentPool::with_ffmpeg(&tools.ffmpeg);
    let spec = spec_of("asset-resident", &clip, 64, 36);
    for index in [0i64, 1, 7, 29, 30, 31, 59] {
        let resident = pool
            .frame_at_index(&spec, index, start_of(rate, index))
            .expect("常驻取帧");
        let reference = one_shot_frame(&tools, &clip, rate, index, 64, 36);
        assert_eq!(resident.len(), 64 * 36 * 3, "尺寸必须恰好是 64×36 的 RGB24");
        let differing = count_differing(&resident, &reference);
        assert_eq!(
            differing, 0,
            "第 {index} 帧：常驻路径与一次性路径必须逐字节相同（实测差 {differing} 字节）"
        );
    }
    let stats = pool.stats();
    println!(
        "实况：7 个位置逐字节等价 · 常驻进程 {} 次 · 读取 {} 帧 · 重启 {} 次 · 回看 {} 次 · 池里开着 {} 个素材",
        stats.spawns, stats.reads, stats.restarts, stats.replays, pool.open_assets()
    );
    assert_eq!(
        stats.spawns, 1,
        "同一素材一个常驻进程（7 个位置不该起 7 个）"
    );
    assert_eq!(stats.restarts, 0, "顺序前进不需要重启");
    assert_eq!(pool.open_assets(), 1);
    pool.close_all();
    assert_eq!(pool.open_assets(), 0, "close_all 之后不许留活着的常驻进程");
    let _ = std::fs::remove_dir_all(&dir);
}

/// **一个进程播 120 帧**：`spawns == 1`，而且每一帧都是对的（与一次性路径对照抽查）。
#[test]
fn one_resident_process_plays_a_hundred_and_twenty_frames() {
    let Some(tools) = tools_or_skip("一个常驻进程播 120 帧（旧路径要 120 个进程）")
    else {
        return;
    };
    let dir = temp_dir("sequential");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 4, 320, 240) else {
        return;
    };
    let rate = rate_30();
    let mut pool = ResidentPool::with_ffmpeg(&tools.ffmpeg);
    let spec = spec_of("asset-resident", &clip, 320, 240);

    let mut checksum = 0u64;
    for index in 0..120i64 {
        let rgb = pool
            .frame_at_index(&spec, index, start_of(rate, index))
            .expect("顺序取帧");
        checksum = checksum.wrapping_add(u64::from(rgb.first().copied().unwrap_or(0)));
    }
    let stats = pool.stats();
    println!(
        "实况：120 帧顺序播放 · 常驻进程 {} 次 · 读取 {} 帧 · 跳过 {}(应为 0) · 重启 {} 次 · 回看 {} 次 · 读出 {} 字节（首字节校验 {checksum}）",
        stats.spawns, stats.reads, stats.discarded, stats.restarts, stats.replays, stats.bytes_read
    );
    assert_eq!(stats.spawns, 1, "120 帧只该起一个进程");
    assert_eq!(stats.reads, 120, "顺序播放恰好读 120 帧");
    assert_eq!(stats.discarded, 0, "顺序播放不跳过任何帧");
    assert_eq!(stats.restarts, 0);
    assert_eq!(stats.returns, 120);
    // 抽查：中间几帧与一次性路径逐字节相同（"跑完了"不等于"跑对了"）。
    // 环只有默认的 8 帧 ⇒ 第 119 帧是**回看**（零重启），第 0 / 57 帧是**环外回看**（各重启一次）。
    for index in [119i64, 0, 57] {
        let rgb = pool
            .frame_at_index(&spec, index, start_of(rate, index))
            .expect("回看取帧");
        let reference = one_shot_frame(&tools, &clip, rate, index, 320, 240);
        assert_eq!(
            count_differing(&rgb, &reference),
            0,
            "第 {index} 帧（回看）必须与一次性路径逐字节相同"
        );
    }
    let after = pool.stats();
    println!(
        "实况：120 帧之后回看 119（环内）/ 0 / 57 · 回看 {} 次 · 重启 {} 次 · 读取 {} 帧 · 跳过 {} 帧",
        after.replays, after.restarts, after.reads, after.discarded
    );
    assert_eq!(after.replays, 1, "只有第 119 帧还在环里（默认环 8 帧）");
    assert_eq!(
        after.restarts, 1,
        "只有第 0 帧需要重启（它在游标后面且不在环里）"
    );
    // 第 57 帧**不需要**重启：重启到第 0 帧之后游标在第 1 帧，57 在前面 ⇒ 顺序读过去，
    // 代价是 56 帧被跳过（这就是"两种回看代价"的对照：一次进程启动 vs 读掉中间的帧）。
    assert_eq!(after.discarded, 56, "为了到第 57 帧读掉了 1..=56");
    assert_eq!(
        after.reads,
        120 + 1 + 57,
        "120（顺序）+ 1（重启后读到第 0 帧）+ 57（读到第 57 帧）"
    );
    pool.close_all();
    assert_eq!(pool.open_assets(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// **随机访问**：环内回看零重启、环外恰好重启一次，且两处都仍然是对的帧。
///
/// 环的大小由判据显式设小（2 帧），这样"超出环"这件事**一定能被制造出来**
/// —— 靠默认参数碰运气不是判据（B-61 的教训）。
#[test]
fn scrubbing_back_inside_the_ring_replays_and_outside_it_restarts_once() {
    let Some(tools) = tools_or_skip("环内回看不重启、环外回看重启一次") else {
        return;
    };
    let dir = temp_dir("scrub");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 4, 320, 240) else {
        return;
    };
    let rate = rate_30();
    let mut pool = ResidentPool::with_ffmpeg(&tools.ffmpeg).with_ring(2, 2 * 320 * 240 * 3);
    let spec = spec_of("asset-resident", &clip, 320, 240);
    for index in 0..30i64 {
        pool.frame_at_index(&spec, index, start_of(rate, index))
            .expect("先顺序播到第 29 帧");
    }
    // ① 环内回看：第 29 帧刚读过。
    let before = pool.stats();
    let replay = pool
        .frame_at_index(&spec, 29, start_of(rate, 29))
        .expect("环内回看");
    let inside = pool.stats();
    assert_eq!(inside.restarts, before.restarts, "环内回看不该重启");
    assert_eq!(inside.replays, before.replays + 1, "环内回看记 replays");
    assert_eq!(inside.reads, before.reads, "环内回看不该再读");

    // ② 环外回看：第 3 帧（离游标 26 帧远，环只有 2 帧）。
    let scrub = pool
        .frame_at_index(&spec, 3, start_of(rate, 3))
        .expect("环外回看");
    let outside = pool.stats();
    assert_eq!(
        outside.restarts,
        before.restarts + 1,
        "环外回看恰好重启一次（多一次都是浪费）"
    );
    assert_eq!(outside.reads, before.reads + 1, "重启之后读一帧就够");
    // ③ 两处都仍然是对的帧。
    for (label, rgb, index) in [("环内回看", &replay, 29i64), ("环外回看", &scrub, 3)] {
        let reference = one_shot_frame(&tools, &clip, rate, index, 320, 240);
        assert_eq!(
            count_differing(rgb, &reference),
            0,
            "{label}第 {index} 帧必须与一次性路径逐字节相同"
        );
    }
    println!(
        "实况：顺序读到第 29 帧（环 2 帧）· 环内回看：重启 0 次、重读 0 帧 · 环外回看：重启恰好 1 次、重读 1 帧 · 两处像素都与一次性路径一致"
    );
    pool.close_all();
    let _ = std::fs::remove_dir_all(&dir);
}

/// 垃圾输入 ⇒ **响亮的失败**（不是一帧全零，也不挂住）。
///
/// 常驻解码的失败形态与"每帧起一次进程"不同：进程活着、素材坏了 ⇒ 每一次读都失败，
/// 若把它当成"读到一帧空画面"，表现就是"播到某一刻之后画面冻住/变黑"而没有任何错误。
#[test]
fn a_garbage_input_ends_the_stream_loudly() {
    let Some(tools) = tools_or_skip("垃圾输入 ⇒ FrameStreamEnded（不是空帧、不挂住）")
    else {
        return;
    };
    let dir = temp_dir("garbage");
    let junk = dir.join("not-a-video.mp4");
    std::fs::write(&junk, b"this is definitely not a video file").expect("写垃圾文件");
    let mut pool = ResidentPool::with_ffmpeg(&tools.ffmpeg);
    let spec = spec_of("asset-resident", &junk, 64, 36);
    let err = pool
        .frame_at_index(&spec, 0, 0)
        .expect_err("垃圾输入必须显式失败");
    println!("实况：垃圾输入 → {err}");
    assert!(
        matches!(err, MediaError::FrameStreamEnded { .. }),
        "必须是「流提前结束」这条可归因的错误：{err:?}"
    );
    assert!(err.to_string().contains("asset-resident"), "{err}");
    let stats = pool.stats();
    assert_eq!(stats.returns, 0, "失败不许交出一帧");
    assert_eq!(stats.reads, 0, "会计不撒谎：一帧都没读成");
    pool.close_all();
    let _ = std::fs::remove_dir_all(&dir);
}

/// **帧率前提有牙齿**：声明错帧率 ⇒ 取到的画面确实错位。
///
/// 这条判据的作用不是"实现正确"，而是**证明取帧语义真的依赖源帧率**：
/// 如果把 30fps 素材声明成 25fps，`floor(时刻 × 25 ÷ 1e6)` 会指向另一帧，
/// 而**没有任何一步会报错** —— 这正是必须"探测得到帧率，否则显式失败"的理由。
#[test]
fn a_wrong_declared_rate_shifts_the_picture() {
    let Some(tools) = tools_or_skip("声明错帧率 ⇒ 画面确实错位（前提有牙齿）")
    else {
        return;
    };
    let dir = temp_dir("rate-premise");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 2, 320, 240) else {
        return;
    };
    let truth = rate_30();
    let wrong = Rational::frames_per_second(25, 1).unwrap_or(Rational::ZERO);
    // 取一个"两种帧率下帧号不同"的时刻：1.0 秒 ⇒ 真值第 30 帧；声明 25fps ⇒ 第 25 帧。
    let at = us(1_000_000);
    let true_index = frame_index_at(truth, at).expect("真帧号");
    let wrong_index = frame_index_at(wrong, at).expect("错帧号");
    assert_ne!(
        true_index, wrong_index,
        "判据自检：两种帧率必须给出不同帧号"
    );

    let mut pool = ResidentPool::with_ffmpeg(&tools.ffmpeg);
    let spec = spec_of("asset-resident", &clip, 320, 240);
    let wrong_frame = pool
        .frame_at_index(&spec, wrong_index, start_of(wrong, wrong_index))
        .expect("按错帧率取帧");
    let true_frame = one_shot_frame(&tools, &clip, truth, true_index, 320, 240);
    let differing = count_differing(&wrong_frame, &true_frame);
    println!(
        "实况：1.0 秒在 30fps 下是第 {true_index} 帧、在 25fps 下是第 {wrong_index} 帧 ⇒ 画面差 {differing} 字节（{}‰）",
        differing * 1000 / true_frame.len().max(1)
    );
    assert!(
        differing > 0,
        "声明错帧率必须真的换一帧（否则这条前提就是装饰）"
    );
    pool.close_all();
    let _ = std::fs::remove_dir_all(&dir);
}

/// **与缓存/提前量组合**：60fps 工程播 30fps 素材（每个源帧显示两次）。
///
/// 两个配置都判：**顺序显示**（不预取）与**带提前量**（预取 2 帧）。
/// 常驻流是顺序的，而提前量会打乱请求顺序 —— 环就是为这件事存在的，
/// 因此这里断言的是"打乱之后**仍然只有 1 个进程、0 次重启**"（代价被环兜住了）。
#[test]
fn the_resident_source_composes_with_the_cache_and_the_prefetch_window() {
    let Some(tools) = tools_or_skip("常驻源 + 帧缓存 + 提前量：一个进程、零重启")
    else {
        return;
    };
    let dir = temp_dir("compose");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 2, 320, 240) else {
        return;
    };
    // 60fps 工程、2 秒、一条 30fps 素材的轨道 ⇒ 120 个工程帧。
    let timeline = timeline_with_one_clip("asset-resident", 2_000_000);
    let index = PlaybackIndex::build(&timeline);
    let project_rate = rate_60();
    let frames: Vec<_> = (0..120)
        .filter_map(|frame| index.plan_at_frame(frame, project_rate))
        .collect();
    assert_eq!(frames.len(), 120, "夹具自检：120 个工程帧都要有内容");

    let resolver = CacheFirstResolver::empty().with_original("asset-resident", &clip);
    for (label, prefetch) in [("顺序显示", 0usize), ("带提前量 2 帧", 2usize)] {
        let pool = ResidentPool::with_ffmpeg(&tools.ffmpeg);
        let source = draftlink_media::ResidentFrameSource::with_pool(pool);
        let mut decoder = LayerDecoder::new(source, 320, 240, 8 * 320 * 240 * 3)
            .with_rates(rates_of(&clip, "asset-resident"));
        for (position, current) in frames.iter().enumerate() {
            if prefetch > 0 {
                let ahead: Vec<_> = frames
                    .iter()
                    .skip(position + 1)
                    .take(prefetch)
                    .cloned()
                    .collect();
                decoder.prewarm_plans(&ahead, &resolver).expect("预取");
            }
            for layer in &current.layers {
                decoder
                    .ensure(&layer.asset_id, layer.source_time, &resolver)
                    .expect("显示路径");
            }
        }
        let decode_stats = decoder.stats();
        let resident = decoder_source_stats(&decoder);
        println!(
            "实况（{label}）：120 个工程帧 · 常驻进程 {} 次 · 读取 {} 帧 · 回看 {} 次 · 重启 {} 次 · 跳过 {} 帧 · 缓存请求 {} / 命中 {} / 现解 {}",
            resident.spawns,
            resident.reads,
            resident.replays,
            resident.restarts,
            resident.discarded,
            decode_stats.requests,
            decode_stats.hits,
            decode_stats.decodes
        );
        assert_eq!(resident.spawns, 1, "{label}：整段播放只该起一个常驻进程");
        assert_eq!(
            resident.restarts, 0,
            "{label}：环必须兜住请求顺序的变化（重启是几十毫秒级的卡顿）"
        );
        assert!(
            resident.reads <= 60 + 1,
            "{label}：30fps 素材最多 60 个不同帧，读帧数不该超过它（实测 {}）",
            resident.reads
        );
        assert!(
            resident.replays >= 60,
            "{label}：每个源帧显示两次 ⇒ 至少一半请求应当由回看承担（实测 {}）",
            resident.replays
        );
        decoder_source_close(&decoder);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 取常驻源在解码器里的会计快照（`LayerDecoder` 不暴露源，判据用 trait 转发读它）。
fn decoder_source_stats(
    decoder: &LayerDecoder<draftlink_media::ResidentFrameSource>,
) -> draftlink_media::ResidentStats {
    decoder.source().stats()
}

fn decoder_source_close(decoder: &LayerDecoder<draftlink_media::ResidentFrameSource>) {
    decoder.source().close_all();
}

/// **L4（默认不跑）**：常驻解码的每帧耗时必须落进 60fps 的预算，并与旧路径对比。
///
/// 请显式跑：`cargo test -p draftlink-media --test resident_over_real_ffmpeg -- --ignored --nocapture`
#[test]
#[ignore = "L4 性能：墙钟判据默认不进门禁，由人或定时任务显式跑（--ignored）"]
fn the_resident_decoder_stays_inside_the_frame_budget() {
    let Some(tools) = tools_or_skip("L4：常驻解码每帧耗时 vs 16.6 ms 预算") else {
        return;
    };
    let dir = temp_dir("l4");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 4, 640, 360) else {
        return;
    };
    let rate = rate_30();
    let mut pool = ResidentPool::with_ffmpeg(&tools.ffmpeg).with_ring(8, 8 * 640 * 360 * 3);
    let spec = spec_of("asset-resident", &clip, 640, 360);

    // ① 常驻路径：120 帧顺序播放（含第一帧的进程启动）。
    let started = std::time::Instant::now();
    for index in 0..120i64 {
        pool.frame_at_index(&spec, index, start_of(rate, index))
            .expect("常驻取帧");
    }
    let sequential = started.elapsed();
    let per_frame = sequential / 120;
    let stats = pool.stats();

    // ② 旧路径：同一素材抽 6 帧（每帧一个进程），量出每帧成本。
    let started = std::time::Instant::now();
    for index in [0i64, 20, 40, 60, 80, 100] {
        let _ = one_shot_frame(&tools, &clip, rate, index, 640, 360);
    }
    let one_shot = started.elapsed() / 6;

    println!(
        "实况：常驻解码 120 帧共 {sequential:?}（每帧 {per_frame:?}，预算 {FRAME_BUDGET_NS} ns）· 旧路径每帧 {one_shot:?} · 进程数 {} vs 120 · 读取 {} 帧 · 重启 {} · 回看 {} · 读出 {} 字节",
        stats.spawns, stats.reads, stats.restarts, stats.replays, stats.bytes_read
    );
    assert_eq!(stats.spawns, 1, "120 帧只该起一个进程");
    assert!(
        per_frame.as_nanos() < FRAME_BUDGET_NS,
        "常驻解码每帧 {per_frame:?} 必须落进 60fps 的预算（{FRAME_BUDGET_NS} ns）"
    );
    assert!(
        one_shot.as_nanos() > FRAME_BUDGET_NS,
        "旧路径（每帧起一次 ffmpeg）本来就该超预算 —— 否则这条对比没有意义：{one_shot:?}"
    );
    pool.close_all();
    let _ = std::fs::remove_dir_all(&dir);
}

/// 一条**真实**的时间线：`t1` 上一个时长 `duration_us` 的片段（位置从 0 开始）。
fn timeline_with_one_clip(asset_id: &str, duration_us: i64) -> Timeline {
    let mut timeline = Timeline::empty(Project::empty("p-resident", "常驻解码"));
    timeline.tracks.insert(
        0,
        Track {
            track_id: "t1".to_string(),
            kind: TrackKind::Timed,
            index: 0,
            locked: false,
            owner_hint: None,
        },
    );
    timeline.clips.insert(
        "c1".to_string(),
        Clip {
            clip_id: "c1".to_string(),
            track_id: "t1".to_string(),
            asset_id: asset_id.to_string(),
            source_in: us(0),
            source_out: us(duration_us),
            anchor: Anchor::tail(),
            order_clock: None,
            place_clock: None,
            start: us(0),
            cut_clock: None,
            properties: Vec::new(),
            tombstone: None,
        },
    );
    timeline
}
