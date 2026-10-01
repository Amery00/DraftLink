//! **真链路判据**：多轨合成（WS3-03 的"合成"半边；`known-gaps.md` 的 **G-76 ②**，B2/IT11）。
//!
//! 前面（`resident_over_real_ffmpeg.rs`）验的是"像素到手有多快"，这里验的是
//! **"到手之后画面对不对"**，而且是**端到端**的：内核算计划 → 常驻解码 → 合成 → 交给上屏那一跳。
//!
//! 判的是四件事：
//!
//! 1. **画序**：两条轨道同时有内容时，轨道 `index` 大的那一层**真的**盖住小的
//!    （合成结果与上层像素逐字节相同，且与下层**不同** —— 后半句才是判据的牙齿）；
//! 2. **缩放**：解码尺寸（640×360）与画布尺寸（320×180）不同时，整数盒式滤波的结果
//!    **保面积均值**（逐通道均值差 ≤ 1），而且 `resampled_pixels` 如实记下"这一帧真的缩放过"；
//! 3. **少一层像素 ⇒ 显式失败**（绝不"少画一层"）；
//! 4. **端到端**（L4，`#[ignore]`）：120 个工程帧的"计划 + 解码 + 合成 + 拷贝"每帧耗时。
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
    compose, probe, CacheFirstResolver, Canvas, ComposeLayer, DecodedFrame, FrameComposer,
    LayerDecoder, MediaError, Rect, ResidentFrameSource, ResidentPool, SourceRates,
};
use draftlink_model::{
    Anchor, Clip, FrameLayer, LayerId, PlaybackIndex, Project, Rational, Timeline, Track, TrackKind,
};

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
                "SKIP：本机没有可用的 ffmpeg / ffprobe —— 判据「{judgement}」本次**未执行**（G-76 ② 的可见缺跑记录）"
            );
            None
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-compose-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 现场生成一段 `testsrc` 视频（内容随时间变化 ⇒ 不同位置像素不同）。
fn make_testsrc(
    tools: &Tools,
    dir: &Path,
    name: &str,
    seconds: u32,
    width: u32,
    height: u32,
) -> Option<PathBuf> {
    let source = format!("testsrc=size={width}x{height}:rate=30:duration={seconds}");
    encode(tools, dir, name, &source)
}

/// 现场生成一段**纯色**视频（"上层盖住下层"这条判据要一个一眼可辨的图案）。
fn make_solid(
    tools: &Tools,
    dir: &Path,
    name: &str,
    seconds: u32,
    width: u32,
    height: u32,
    color: &str,
) -> Option<PathBuf> {
    let source = format!("color=c={color}:size={width}x{height}:rate=30:duration={seconds}");
    encode(tools, dir, name, &source)
}

fn encode(tools: &Tools, dir: &Path, name: &str, lavfi: &str) -> Option<PathBuf> {
    let out = dir.join(name);
    let path = out.to_string_lossy().into_owned();
    let output = Command::new(&tools.ffmpeg)
        .args([
            "-hide_banner",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            lavfi,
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

fn rate_60() -> Rational {
    Rational::frames_per_second(60, 1).unwrap_or(Rational::micros(16_667))
}

/// 夹具自检：素材必须探测得出帧率（探不出来就让判据红 —— B-62 的教训）。
fn rates_of(assets: &[(&str, &Path)]) -> SourceRates {
    let mut rates = SourceRates::new();
    for (asset_id, path) in assets {
        let probed = probe(path).expect("探测夹具素材");
        let one =
            SourceRates::from_probe(asset_id, &probed).expect("夹具自检：素材必须探测得出帧率");
        if let Some(rate) = one.get(asset_id) {
            rates.set(*asset_id, rate);
        }
    }
    rates
}

/// 两条视频轨道，各自一个铺满整段的片段（**同时有内容** ⇒ 每帧两层）。
fn timeline_with_two_tracks(low_asset: &str, high_asset: &str, duration_us: i64) -> Timeline {
    let mut timeline = Timeline::empty(Project::empty("p-compose", "合成"));
    for (index, track_id) in [(0u32, "t0"), (1u32, "t1")] {
        timeline.tracks.insert(
            index,
            Track {
                track_id: track_id.to_string(),
                kind: TrackKind::Timed,
                index,
                locked: false,
                owner_hint: None,
            },
        );
    }
    for (clip_id, track_id, asset_id) in [("c-low", "t0", low_asset), ("c-high", "t1", high_asset)]
    {
        timeline.clips.insert(
            clip_id.to_string(),
            Clip {
                clip_id: clip_id.to_string(),
                track_id: track_id.to_string(),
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
    }
    timeline
}

/// 每一层解出来的像素（按轨道 id 索引；判据用它当 `frame_of`）。
struct LayerFrames {
    low: DecodedFrame,
    high: DecodedFrame,
}

impl LayerFrames {
    fn find(&self, layer: &FrameLayer) -> Option<&DecodedFrame> {
        match layer.id.track_id.as_str() {
            "t0" => Some(&self.low),
            "t1" => Some(&self.high),
            _ => None,
        }
    }
}

/// **画序（真像素）**：轨道 `index` 大的层盖住小的 —— 合成结果与上层逐字节相同，
/// 且与下层**不同**（后半句才是判据的牙齿：一个"只画了底层"的实现会被它抓住）。
#[test]
fn the_higher_track_covers_the_lower_one_on_real_pixels() {
    let Some(tools) = tools_or_skip("画序：轨道 index 大的盖住小的（真像素）")
    else {
        return;
    };
    let dir = temp_dir("paint-order");
    let Some(low_clip) = make_testsrc(&tools, &dir, "low.mp4", 2, 640, 360) else {
        return;
    };
    let Some(high_clip) = make_solid(&tools, &dir, "high.mp4", 2, 640, 360, "0x102030") else {
        return;
    };
    let timeline = timeline_with_two_tracks("asset-low", "asset-high", 2_000_000);
    let index = PlaybackIndex::build(&timeline);
    let plan = index
        .plan_at_frame(30, rate_60())
        .expect("第 30 个工程帧的计划");
    assert_eq!(plan.layers.len(), 2, "夹具自检：这一时刻必须有两层");
    assert_eq!(
        plan.layers.first().map(|layer| layer.id.track_id.as_str()),
        Some("t0"),
        "内核层序是轨道 index 升序 ⇒ t0 在前（先画 = 在下）"
    );

    let resolver = CacheFirstResolver::empty()
        .with_original("asset-low", &low_clip)
        .with_original("asset-high", &high_clip);
    let rates = rates_of(&[("asset-low", &low_clip), ("asset-high", &high_clip)]);
    let mut decoder = LayerDecoder::new(
        ResidentFrameSource::with_pool(ResidentPool::with_ffmpeg(&tools.ffmpeg)),
        640,
        360,
        8 * 640 * 360 * 3,
    )
    .with_rates(rates);

    let mut frames: Vec<(LayerId, DecodedFrame)> = Vec::new();
    for layer in &plan.layers {
        let frame = decoder
            .frame_owned(&layer.asset_id, layer.source_time, &resolver)
            .expect("解码一层");
        frames.push((layer.id.clone(), frame));
    }
    let low = frames
        .iter()
        .find(|(id, _)| id.track_id == "t0")
        .map(|(_, frame)| frame.clone())
        .expect("下层像素");
    let high = frames
        .iter()
        .find(|(id, _)| id.track_id == "t1")
        .map(|(_, frame)| frame.clone())
        .expect("上层像素");
    assert_ne!(
        low.rgb, high.rgb,
        "夹具自检：两层的像素必须不同（否则这条判据判不出东西 —— B-64 的教训）"
    );
    let layer_frames = LayerFrames { low, high };

    let mut composer = FrameComposer::new(640, 360).expect("渲染器");
    let stats = composer
        .compose_plan(&plan, &|layer| layer_frames.find(layer))
        .expect("合成");
    assert_eq!(stats.layers, 2);
    assert_eq!(stats.layers_drawn, 2);
    assert_eq!(stats.pixels_drawn, 2 * 640 * 360, "两层各铺满一次");
    assert_eq!(stats.bytes_written, stats.pixels_drawn * 3);
    assert_eq!(
        composer.canvas().pixels(),
        layer_frames.high.rgb.as_slice(),
        "合成结果必须与**上层**（轨道 index 大）逐字节相同"
    );
    assert_ne!(
        composer.canvas().pixels(),
        layer_frames.low.rgb.as_slice(),
        "合成结果不许等于下层（否则说明画序反了）"
    );
    // 交给上屏那一跳：整幅拷贝，逐字节相同。
    let mut out = vec![0u8; 640 * 360 * 3];
    composer.canvas().copy_into(&mut out).expect("上屏拷贝");
    assert_eq!(out.as_slice(), composer.canvas().pixels());
    println!(
        "实况：两轨两层（上层纯色 0x102030）· 合成结果 == 上层逐字节 · 与下层不同 · 写入 {} 像素 / {} 字节 · 覆盖率 {}‰",
        stats.pixels_drawn,
        stats.bytes_written,
        stats.coverage_permille()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// **缩放（真像素）**：解码 640×360、画布 320×180 ⇒ 整数盒式滤波，
/// 而且**保面积均值**（逐通道均值差 ≤ 1，这是最近邻做不到的独立事实）。
#[test]
fn downscaling_a_real_frame_preserves_the_channel_means() {
    let Some(tools) = tools_or_skip("缩放：盒式滤波保面积均值（真像素）") else {
        return;
    };
    let dir = temp_dir("resample");
    let Some(clip) = make_testsrc(&tools, &dir, "clip.mp4", 2, 640, 360) else {
        return;
    };
    let timeline = timeline_with_two_tracks("asset-low", "asset-low", 2_000_000);
    let index = PlaybackIndex::build(&timeline);
    let plan = index.plan_at_frame(20, rate_60()).expect("工程帧计划");
    let resolver = CacheFirstResolver::empty().with_original("asset-low", &clip);
    let rates = rates_of(&[("asset-low", &clip)]);
    let mut decoder = LayerDecoder::new(
        ResidentFrameSource::with_pool(ResidentPool::with_ffmpeg(&tools.ffmpeg)),
        640,
        360,
        4 * 640 * 360 * 3,
    )
    .with_rates(rates);
    let layer = plan.layers.first().expect("一层");
    let frame = decoder
        .frame_owned(&layer.asset_id, layer.source_time, &resolver)
        .expect("解码");

    let (canvas, stats) = compose(
        320,
        180,
        &[ComposeLayer::from_frame(
            &frame,
            Rect::full(320, 180),
            draftlink_media::OPAQUE_PERMILLE,
        )],
    )
    .expect("缩放合成");
    assert_eq!(canvas.pixels().len(), 320 * 180 * 3);
    assert_eq!(
        stats.resampled_pixels,
        320 * 180,
        "每一个目标像素都必须走「源盒 > 1」的路径（缩放真的发生了）"
    );
    let source_means = channel_means(&frame.rgb);
    let canvas_means = channel_means(canvas.pixels());
    // 盒式滤波的均值误差上界是"每个目标像素最多半个字节的取整" ⇒ 整幅误差 < 1 字节。
    // 判据用**千分比**表达（1 字节 = 1000‰），因此容差是 1000‰。
    for channel in 0..3 {
        let left = source_means.get(channel).copied().unwrap_or(0);
        let right = canvas_means.get(channel).copied().unwrap_or(0);
        assert!(
            left.abs_diff(right) <= 1000,
            "盒式滤波必须保面积均值（通道 {channel}：源 {left}‰ vs 结果 {right}‰，相差超过 1 个字节）"
        );
    }
    // 作为**对照**（信息，不是断言）：最近邻在同一输入上的均值误差。
    let nearest = nearest_neighbour_downscale(&frame.rgb, 640, 360, 320, 180);
    let nearest_means = channel_means(&nearest);
    let box_error: Vec<u64> = (0..3)
        .map(|channel| {
            source_means
                .get(channel)
                .copied()
                .unwrap_or(0)
                .abs_diff(canvas_means.get(channel).copied().unwrap_or(0))
        })
        .collect();
    let nearest_error: Vec<u64> = (0..3)
        .map(|channel| {
            source_means
                .get(channel)
                .copied()
                .unwrap_or(0)
                .abs_diff(nearest_means.get(channel).copied().unwrap_or(0))
        })
        .collect();
    println!(
        "实况：640×360 → 320×180 · 缩放像素 {} · 逐通道均值 源 {source_means:?} 结果 {canvas_means:?}（千分比）· 均值误差 盒式 {box_error:?} vs 最近邻 {nearest_error:?}（千分比）",
        stats.resampled_pixels
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 同一输入上的**最近邻**下采样（判据的对照，用于比较均值误差）。
fn nearest_neighbour_downscale(
    rgb: &[u8],
    source_width: u32,
    source_height: u32,
    dest_width: u32,
    dest_height: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity((dest_width as usize) * (dest_height as usize) * 3);
    for dest_y in 0..dest_height {
        for dest_x in 0..dest_width {
            let source_x = (u64::from(dest_x) * u64::from(source_width) / u64::from(dest_width))
                .min(u64::from(source_width) - 1);
            let source_y = (u64::from(dest_y) * u64::from(source_height) / u64::from(dest_height))
                .min(u64::from(source_height) - 1);
            let base = ((source_y * u64::from(source_width) + source_x) * 3) as usize;
            out.extend_from_slice(rgb.get(base..base + 3).unwrap_or(&[0, 0, 0]));
        }
    }
    out
}

/// 逐通道均值的**千分比**（整数运算，避免浮点）。
fn channel_means(rgb: &[u8]) -> [u64; 3] {
    let mut sums = [0u64; 3];
    let mut pixels = 0u64;
    for pixel in rgb.chunks_exact(3) {
        for (channel, value) in pixel.iter().enumerate() {
            if let Some(slot) = sums.get_mut(channel) {
                *slot = slot.saturating_add(u64::from(*value));
            }
        }
        pixels = pixels.saturating_add(1);
    }
    let mut means = [0u64; 3];
    for (channel, sum) in sums.iter().enumerate() {
        if let Some(slot) = means.get_mut(channel) {
            *slot = sum.saturating_mul(1000).checked_div(pixels).unwrap_or(0);
        }
    }
    means
}

/// 少一层像素 ⇒ **显式失败**（绝不"少画一层"）。
#[test]
fn a_plan_layer_without_pixels_fails_loudly() {
    let Some(tools) = tools_or_skip("少一层像素 ⇒ 显式失败") else {
        return;
    };
    let dir = temp_dir("missing");
    let Some(clip) = make_testsrc(&tools, &dir, "clip.mp4", 1, 320, 240) else {
        return;
    };
    let timeline = timeline_with_two_tracks("asset-low", "asset-low", 1_000_000);
    let index = PlaybackIndex::build(&timeline);
    let plan = index.plan_at_frame(0, rate_60()).expect("计划");
    let mut composer = FrameComposer::new(320, 240).expect("渲染器");
    // 只给上层像素（t1），下层（t0）缺席。
    let resolver = CacheFirstResolver::empty().with_original("asset-low", &clip);
    let rates = rates_of(&[("asset-low", &clip)]);
    let mut decoder = LayerDecoder::new(
        ResidentFrameSource::with_pool(ResidentPool::with_ffmpeg(&tools.ffmpeg)),
        320,
        240,
        4 * 320 * 240 * 3,
    )
    .with_rates(rates);
    let high = decoder
        .frame_owned("asset-low", us(0), &resolver)
        .expect("解一帧");
    let frames = LayerFrames {
        low: high.clone(),
        high,
    };
    let err = composer
        .compose_plan(&plan, &|layer| {
            if layer.id.track_id == "t1" {
                frames.find(layer)
            } else {
                None
            }
        })
        .expect_err("少一层必须显式失败");
    println!("实况：少一层 → {err}");
    assert!(
        matches!(err, MediaError::LayerFrameMissing { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("t0"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// **L4（默认不跑）**：端到端 —— 计划 + 常驻解码 + 合成 + 交给上屏那一跳，每帧耗时。
///
/// 请显式跑：`cargo test -p draftlink-media --test compose_over_real_ffmpeg -- --ignored --nocapture`
///
/// **诚实边界**：这里的"上屏"是**内存拷贝**（[`Canvas::copy_into`]），不含 GPU 与窗口
/// ⇒ 量到的是"解码 + 合成进预算"，不是"屏幕上 60fps"（G-76 ⑤ 仍开）。
#[test]
#[ignore = "L4 性能：墙钟判据默认不进门禁，由人或定时任务显式跑（--ignored）"]
fn the_whole_chain_stays_inside_the_frame_budget() {
    let Some(tools) = tools_or_skip("L4：计划 + 解码 + 合成 + 拷贝的每帧耗时") else {
        return;
    };
    let dir = temp_dir("l4");
    let Some(low_clip) = make_testsrc(&tools, &dir, "low.mp4", 4, 640, 360) else {
        return;
    };
    let Some(high_clip) = make_solid(&tools, &dir, "high.mp4", 4, 640, 360, "0x203040") else {
        return;
    };
    let timeline = timeline_with_two_tracks("asset-low", "asset-high", 4_000_000);
    let index = PlaybackIndex::build(&timeline);
    let project_rate = rate_60();
    let plans: Vec<_> = (0..120)
        .filter_map(|frame| index.plan_at_frame(frame, project_rate))
        .collect();
    assert_eq!(plans.len(), 120, "夹具自检：120 个工程帧都要有内容");

    let resolver = CacheFirstResolver::empty()
        .with_original("asset-low", &low_clip)
        .with_original("asset-high", &high_clip);
    let rates = rates_of(&[("asset-low", &low_clip), ("asset-high", &high_clip)]);
    let pool = ResidentPool::with_ffmpeg(&tools.ffmpeg);
    let source = ResidentFrameSource::with_pool(pool);
    let mut decoder = LayerDecoder::new(source, 640, 360, 8 * 640 * 360 * 3).with_rates(rates);
    let mut composer = FrameComposer::new(640, 360).expect("渲染器");
    let mut present = vec![0u8; 640 * 360 * 3];

    let started = std::time::Instant::now();
    let mut decode_time = std::time::Duration::ZERO;
    let mut compose_time = std::time::Duration::ZERO;
    let mut present_time = std::time::Duration::ZERO;
    for plan in &plans {
        let mut frames: Vec<(String, DecodedFrame)> = Vec::with_capacity(plan.layers.len());
        let mark = std::time::Instant::now();
        for layer in &plan.layers {
            let frame = decoder
                .frame_owned(&layer.asset_id, layer.source_time, &resolver)
                .expect("解码一层");
            frames.push((layer.id.track_id.clone(), frame));
        }
        decode_time += mark.elapsed();
        let mark = std::time::Instant::now();
        composer
            .compose_plan(plan, &|layer| {
                frames
                    .iter()
                    .find(|(track, _)| *track == layer.id.track_id)
                    .map(|(_, frame)| frame)
            })
            .expect("合成");
        compose_time += mark.elapsed();
        let mark = std::time::Instant::now();
        composer.canvas().copy_into(&mut present).expect("上屏拷贝");
        present_time += mark.elapsed();
    }
    let elapsed = started.elapsed();
    let per_frame = elapsed / 120;
    let resident = decoder.source().stats();
    let decode_stats = decoder.stats();
    let compose_stats = composer.stats();
    println!(
        "实况：120 个工程帧（两轨两层，640×360，60fps 工程 / 30fps 素材）共 {elapsed:?}（每帧 {per_frame:?}，预算 {FRAME_BUDGET_NS} ns）· 分解：解码/取帧 {decode_time:?} · 合成 {compose_time:?} · 上屏拷贝 {present_time:?} · 常驻进程 {} 次 · 读取 {} 帧 · 回看 {} 次 · 重启 {} 次 · 缓存现解 {} / 命中 {} · 合成写入 {} 像素（覆盖率 {}‰）",
        resident.spawns,
        resident.reads,
        resident.replays,
        resident.restarts,
        decode_stats.decodes,
        decode_stats.hits,
        compose_stats.pixels_drawn,
        compose_stats.coverage_permille()
    );
    assert_eq!(
        resident.spawns, 2,
        "两个素材两个常驻进程（120 帧不该起 240 个）"
    );
    assert_eq!(resident.restarts, 0, "顺序播放不该重启常驻进程");
    assert!(
        per_frame.as_nanos() < FRAME_BUDGET_NS,
        "端到端每帧 {per_frame:?} 必须落进 60fps 的预算（{FRAME_BUDGET_NS} ns）"
    );
    assert_eq!(present.len(), composer.canvas().pixels().len());

    // ② **缩放路径的代价**（诚实边界：1:1 走整行拷贝，缩放走逐像素盒式滤波）。
    // 只量**合成**那一步（解码已经在上面的分解里量过），输入帧在计时之外先解好。
    let scaled_frame = decoder
        .frame_owned("asset-low", us(500_000), &resolver)
        .expect("解一帧（缩放路径的输入）");
    let rounds = 20u32;
    let mut scaled_stats = draftlink_media::ComposeStats::default();
    let started = std::time::Instant::now();
    for _ in 0..rounds {
        let (canvas, stats) = compose(
            320,
            180,
            &[ComposeLayer::from_frame(
                &scaled_frame,
                Rect::full(320, 180),
                draftlink_media::OPAQUE_PERMILLE,
            )],
        )
        .expect("缩放合成");
        assert_eq!(canvas.pixels().len(), 320 * 180 * 3);
        scaled_stats = stats;
    }
    let scaled_per_round = started.elapsed() / rounds;
    println!(
        "实况（缩放路径）：640×360 → 320×180 每帧合成 {scaled_per_round:?}（缩放像素 {}，逐像素盒式滤波；1:1 那一档走整行拷贝）",
        scaled_stats.resampled_pixels
    );
    // 这条断言是**盯数量级的**，因此对构建档位显式：逐像素盒式滤波在 debug 下慢一个数量级
    // （本轮实测 23.2 ms），而产品是 release 构建（本轮实测 1.23 ms）。
    // 不把 debug 的宽松上限藏起来：两个数字都印在上面，回归一个数量级两条都会红。
    let scale_bound = if cfg!(debug_assertions) {
        2 * FRAME_BUDGET_NS
    } else {
        FRAME_BUDGET_NS
    };
    assert!(
        scaled_per_round.as_nanos() < scale_bound,
        "缩放合成 {scaled_per_round:?} 超出本次的上限（{scale_bound} ns）—— 逐像素路径退化了一个数量级？"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 判据用的最小画布构造（空画布也能交给上屏）。
#[allow(dead_code)]
fn blank_canvas(width: u32, height: u32) -> Canvas {
    Canvas::new(width, height).expect("空画布")
}
