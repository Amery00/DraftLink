//! **真链路判据**：按播放计划**真的解码出像素**（WS3-03 的解码半边，`known-gaps.md` 的 G-76 ①）。
//!
//! 前面那些判据验的是规则（argv、缓存会计、解析优先级），这里验的是**结论**：
//! 真的从素材里取到目标那一帧、真的优先用代理、真的在缓存里命中、
//! 而且**提前量真的把显示路径从"现解"变成"命中"**。
//!
//! 期望值来自夹具自己让 ffmpeg 生成的那段素材（`testsrc` 是随时间变化的图案），
//! 因此"两个位置取到的像素不同"是一条**独立**的事实，不是从实现倒推的。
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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use draftlink_media::{
    frame_index_at, frame_time_of_index, plan_proxy, probe, AssetResolver, AssetVideoSpec,
    CacheFirstResolver, FfmpegFrameSource, FrameKey, FrameRequest, FrameSource, LayerDecoder,
    MediaError, ProjectVideoSpec, ProxyDecision, ProxyEncoding, ProxyRunner, ResolveVia,
    SourceRates,
};
use draftlink_model::{
    Anchor, Clip, DerivedSpan, FrameLayer, FramePlan, LayerId, PlaybackIndex, Project, Rational,
    Timeline, Track, TrackKind,
};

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
                "SKIP：本机没有可用的 ffmpeg / ffprobe —— 判据「{judgement}」本次**未执行**（G-76 的可见缺跑记录）"
            );
            None
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-decode-l3-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn us(micros: i64) -> Rational {
    Rational::micros(micros)
}

/// 现场生成一段 `testsrc` 视频（图案随时间变化 ⇒ 不同位置像素不同）。
///
/// 显式打上 **bt709** 三个标签：`plan_proxy` 的原则是"未知 ≠ 一致"，
/// 不打标签时素材的色彩空间是"未知"，会被判成不一致而**给不出代理计划**
///（判据因此拿不到代理 —— 那正是本文件第一次运行时暴露的问题，见下面的断言）。
fn make_clip(tools: &Tools, dir: &Path, name: &str, seconds: u32) -> Option<PathBuf> {
    let out = dir.join(name);
    let path = out.to_string_lossy().into_owned();
    let source = format!("testsrc=size=320x240:rate=30:duration={seconds}");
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

/// 一条**真实**的时间线：`t1` 上一个时长 `duration_us` 的片段（位置从 0 开始）。
fn timeline_with_one_clip(asset_id: &str, duration_us: i64) -> Timeline {
    let mut timeline = Timeline::empty(Project::empty("p-decode", "解码"));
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

fn rate_60() -> Rational {
    Rational::frames_per_second(60, 1).unwrap_or(Rational::micros(16_667))
}

/// 夹具素材的源帧率（`make_clip` 用 `rate=30` 生成）。
fn rate_30() -> Rational {
    Rational::frames_per_second(30, 1).unwrap_or(Rational::micros(33_333))
}

/// 夹具的源帧率必须**探测得到**（30fps 的 `testsrc`）。
///
/// 刻意 `expect` 而不是退回一个写死的 30fps：取帧语义完全依赖源帧率是真的
/// （B-66 的同族），"探测不出来"应当让判据**响亮失败**，而不是让判据继续跑在一个假设上
/// （B-62 的教训：夹具的问题必须让判据红）。
fn rates_of(asset: &Path, asset_id: &str) -> SourceRates {
    let probed = probe(asset).expect("探测夹具素材");
    SourceRates::from_probe(asset_id, &probed)
        .expect("夹具自检：素材必须探测得出帧率（make_clip 用 rate=30 生成）")
}

/// 手工构造一次取帧请求（判据要绕开 `LayerDecoder` 直接问解码源时用它）。
fn request_at(
    asset_id: &str,
    rate: Rational,
    source_time: Rational,
    width: u32,
    height: u32,
) -> FrameRequest {
    let key = FrameKey::new(asset_id, source_time, width, height);
    let index = frame_index_at(rate, source_time).expect("帧号");
    let start = frame_time_of_index(rate, index).expect("帧起点");
    FrameRequest::new(key, index, start)
}

/// 手工构造"第 `index` 帧"的请求：帧时刻用**精确有理数** `index × 一帧时长`。
///
/// 不用微秒倒推帧号是刻意的：29.97fps 这类帧率下，帧起点的微秒下取整会把帧号算回上一帧
/// （见 `decode.rs` 的实测）。判据要的是"确定的那一帧"，因此帧号自己给。
fn request_of_index(
    asset_id: &str,
    rate: Rational,
    index: i64,
    width: u32,
    height: u32,
) -> FrameRequest {
    let start = frame_time_of_index(rate, index).expect("帧起点");
    let exact = Rational::frame_duration(rate)
        .and_then(|duration| duration.checked_mul(Rational::micros(index)))
        .expect("精确帧起点");
    let key = FrameKey::new(asset_id, exact, width, height);
    FrameRequest::new(key, index, start)
}

fn project_spec_of(asset: &Path) -> Option<ProjectVideoSpec> {
    let probed = probe(asset).ok()?;
    let video = probed.video.as_ref()?;
    let frame_rate = video.frame_rate?;
    let width = video.width?;
    let height = video.height?;
    let color_space = probed.effective_color_space().unwrap_or("bt709");
    ProjectVideoSpec::new(frame_rate, width, height, color_space).ok()
}

/// 计划 → 解码：**真的拿到"这一层这一刻"的像素**，而且位置真的换帧。
#[test]
fn a_planned_frame_decodes_to_exactly_the_requested_pixels() {
    let Some(tools) = tools_or_skip("计划 → 解码：尺寸精确、位置真的换帧") else {
        return;
    };
    let dir = temp_dir("plan-decode");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 2) else {
        return;
    };

    // 内核算出来的计划（位置只读派生结果）。
    let timeline = timeline_with_one_clip("asset-clip", 2_000_000);
    let index = PlaybackIndex::build(&timeline);
    let rate = rate_60();
    let early = index.plan_at_frame(6, rate).expect("第 6 帧计划");
    let late = index.plan_at_frame(48, rate).expect("第 48 帧计划");
    assert_eq!(early.len(), 1);
    assert_eq!(late.len(), 1);
    assert_ne!(
        early.layers[0].source_time, late.layers[0].source_time,
        "夹具自检：两个帧的素材内位置必须不同"
    );

    let resolver = CacheFirstResolver::empty().with_original("asset-clip", &clip);
    let mut decoder = LayerDecoder::new(
        FfmpegFrameSource::with_ffmpeg(&tools.ffmpeg, 64, 36),
        64,
        36,
        8 * 64 * 36 * 3,
    )
    .with_rates(rates_of(&clip, "asset-clip"));

    let first = decoder
        .frame_owned(
            &early.layers[0].asset_id,
            early.layers[0].source_time,
            &resolver,
        )
        .expect("解码第 6 帧");
    assert_eq!(first.len(), 64 * 36 * 3, "必须恰好是 64×36 的 RGB24");
    assert_eq!((first.width(), first.height()), (64, 36));
    assert_eq!(first.via, ResolveVia::Original, "没有代理时走原始素材");
    assert_eq!(
        first.source_micros,
        early.layers[0].source_time.to_micros_floor(),
        "记录的位置必须是归一化后的实际位置"
    );
    assert!(
        first.frame_start_micros <= first.source_micros,
        "帧起点不可能晚于请求时刻（它属于这一帧）"
    );

    let second = decoder
        .frame_owned(
            &late.layers[0].asset_id,
            late.layers[0].source_time,
            &resolver,
        )
        .expect("解码第 48 帧");
    let differing = first
        .rgb
        .iter()
        .zip(second.rgb.iter())
        .filter(|(a, b)| a != b)
        .count();
    let permille = differing * 1000 / first.rgb.len().max(1);
    println!(
        "实况：第 6 帧（素材内 {} µs）与第 48 帧（{} µs）· 像素差 {} 字节（{}‰）",
        first.source_micros, second.source_micros, differing, permille
    );
    assert!(
        permille >= 10,
        "两个不同位置的画面至少有 1% 像素不同（实测 {permille}‰）—— 几乎相同说明位置没起作用"
    );

    // 同一位置两次 ⇒ 逐字节相同（可复现），并且第二次是**命中**。
    let again = decoder
        .frame_owned(
            &early.layers[0].asset_id,
            early.layers[0].source_time,
            &resolver,
        )
        .expect("再解一次");
    assert_eq!(again.rgb, first.rgb, "同一位置的像素必须逐字节相同");
    let stats = decoder.stats();
    assert_eq!(stats.decodes, 2, "两个不同位置各解一次");
    assert_eq!(stats.hits, 1, "重复请求必须命中缓存");
    let _ = std::fs::remove_dir_all(&dir);
}

/// **本地解码优先**：有代理就用代理，而且**原件消失之后仍然能解码**（因果判据）。
#[test]
fn the_proxy_is_preferred_and_decoding_survives_the_original_disappearing() {
    let Some(tools) = tools_or_skip("代理优先：原件删掉之后仍能解码") else {
        return;
    };
    let dir = temp_dir("proxy-first");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 2) else {
        return;
    };
    let Some(spec) = project_spec_of(&clip) else {
        println!("SKIP：ffprobe 不可用，无法构造与素材一致的工程设置");
        return;
    };
    // 生成一份代理（分辨率缩到一半 ⇒ 与原件不是同一个文件、内容也不同）。
    let cache_root = dir.join("cache");
    let assets = [AssetVideoSpec::from_probe(
        "asset-clip",
        &probe(&clip).expect("探测"),
    )];
    let decision = plan_proxy(&spec, &assets, &ProxyEncoding::default()).expect("代理计划");
    // **夹具自检**：给不出计划说明夹具写错了（例如素材缺色彩标签 ⇒ "未知 ≠ 一致"）。
    // 这里刻意**响亮失败**而不是打印 SKIP —— 第一次运行时它就是这样被发现的：
    // 素材没打 bt709 标签 ⇒ 判不出计划 ⇒ 整条判据"ok"但**什么都没验**。
    assert!(
        matches!(decision, ProxyDecision::Planned(_)),
        "夹具自检：素材必须与工程设置一致，实际不一致项：{:?}",
        decision.mismatches()
    );
    let ProxyDecision::Planned(plan) = decision else {
        return;
    };
    let runner = ProxyRunner::new(&cache_root);
    let mut inputs = BTreeMap::new();
    inputs.insert("asset-clip".to_string(), clip.clone());
    let outcome = runner.run_plan(&plan, &inputs).expect("生成代理");
    assert_eq!(outcome.generated, 1);

    // ① 代理与原素材**必须同一时间轴**（否则 source_time 会静默错位）。
    let proxy_path = cache_root.join(&outcome.artifacts[0].relative_path);
    let original_probe = probe(&clip).expect("探测原件");
    let proxy_probe = probe(&proxy_path).expect("探测代理");
    assert_eq!(
        original_probe.duration, proxy_probe.duration,
        "代理必须整段转码（时长与原件一致）—— 否则素材内位置会静默错位"
    );

    // ② 有代理 ⇒ 走代理。
    let resolver = CacheFirstResolver::from_proxy_cache(&cache_root, outcome.index.clone())
        .with_original("asset-clip", &clip);
    let source = FfmpegFrameSource::with_ffmpeg(&tools.ffmpeg, 48, 36);
    let resolved = resolver.resolve("asset-clip").expect("解析");
    assert_eq!(resolved.via, ResolveVia::Proxy);
    assert_eq!(resolved.path, proxy_path);
    let key = draftlink_media::FrameKey::new("asset-clip", us(500_000), 48, 36);
    let request = request_at("asset-clip", rate_30(), us(500_000), 48, 36);
    assert_eq!(request.key, key, "判据自检：键必须与手工构造的一致");
    assert_eq!(request.frame_index, 15, "500000 微秒在 30fps 下是第 15 帧");
    let frame = source
        .decode_frame(&resolved, &request)
        .expect("从代理解码");
    assert_eq!(frame.len(), 48 * 36 * 3);

    // ③ **因果判据**：把原件删掉，再解一个**新的**位置（必然未命中）——仍然成功。
    std::fs::remove_file(&clip).expect("删掉原件");
    let mut decoder = LayerDecoder::new(
        FfmpegFrameSource::with_ffmpeg(&tools.ffmpeg, 48, 36),
        48,
        36,
        8 * 48 * 36 * 3,
    )
    .with_rate("asset-clip", rate_30());
    let after = decoder
        .frame_owned("asset-clip", us(1_200_000), &resolver)
        .expect("原件不在也必须能解码（走的是代理）");
    assert_eq!(after.via, ResolveVia::Proxy);
    assert_eq!(after.len(), 48 * 36 * 3);

    // ④ 没有代理、原件也没了 ⇒ **显式失败**（不许返回一张空图）。
    let orphan = CacheFirstResolver::empty().with_original("asset-clip", &clip);
    let err = decoder
        .frame_owned("asset-clip", us(1_500_000), &orphan)
        .expect_err("两条路都没有必须报错");
    assert!(matches!(err, MediaError::AssetUnresolved { .. }), "{err:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// **命中不碰素材**：删掉源文件之后再取同一个位置，仍从缓存出得来且逐字节相同。
#[test]
fn a_cache_hit_needs_no_source_file() {
    let Some(tools) = tools_or_skip("命中不碰素材（删掉源文件后仍可命中）")
    else {
        return;
    };
    let dir = temp_dir("cache-hit");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 2) else {
        return;
    };
    let resolver = CacheFirstResolver::empty().with_original("asset-clip", &clip);
    let mut decoder = LayerDecoder::new(
        FfmpegFrameSource::with_ffmpeg(&tools.ffmpeg, 32, 24),
        32,
        24,
        8 * 32 * 24 * 3,
    )
    .with_rates(rates_of(&clip, "asset-clip"));
    let first = decoder
        .frame_owned("asset-clip", us(400_000), &resolver)
        .expect("第一次解码");
    std::fs::remove_file(&clip).expect("删掉源文件");
    let second = decoder
        .frame_owned("asset-clip", us(400_000), &resolver)
        .expect("源文件不在也必须能从缓存取到");
    assert_eq!(second.rgb, first.rgb, "命中必须逐字节相同");
    assert_eq!(decoder.stats().hits, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// **提前量把显示路径从"现解"变成"命中"**（真素材上重做一遍单测里的会计等式）。
#[test]
fn prewarming_keeps_the_display_path_off_the_decoder_on_real_media() {
    let Some(tools) = tools_or_skip("真素材上的提前量：显示路径只有第一帧现解")
    else {
        return;
    };
    let dir = temp_dir("prewarm");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 2) else {
        return;
    };
    let timeline = timeline_with_one_clip("asset-clip", 2_000_000);
    let index = PlaybackIndex::build(&timeline);
    let rate = rate_60();
    let frames: Vec<FramePlan> = (0..12)
        .filter_map(|frame| index.plan_at_frame(frame, rate))
        .collect();
    assert_eq!(frames.len(), 12, "夹具自检：12 帧计划都要有内容");

    let resolver = CacheFirstResolver::empty().with_original("asset-clip", &clip);
    // 容量按文档要求：活动层 1 + 提前量 2 + 上一帧 1 = 4 帧。
    let mut decoder = LayerDecoder::new(
        FfmpegFrameSource::with_ffmpeg(&tools.ffmpeg, 32, 24),
        32,
        24,
        4 * 32 * 24 * 3,
    )
    .with_rates(rates_of(&clip, "asset-clip"));
    for (position, current) in frames.iter().enumerate() {
        let ahead: Vec<FramePlan> = frames.iter().skip(position + 1).take(2).cloned().collect();
        decoder.prewarm_plans(&ahead, &resolver).expect("预取");
        for layer in &current.layers {
            decoder
                .ensure(&layer.asset_id, layer.source_time, &resolver)
                .expect("显示路径");
        }
    }
    let stats = decoder.stats();
    println!(
        "实况：12 帧 · 请求 {} · 命中 {} · 显示路径现解 {} · 总解码 {} · 淘汰 {} · 命中率 {}‰",
        stats.requests,
        stats.hits,
        stats.misses,
        stats.decodes,
        stats.evictions,
        stats.hit_rate_permille()
    );
    assert_eq!(stats.requests, 12);
    assert_eq!(
        stats.misses, 1,
        "有提前量时只有第一帧在显示路径上现解（其余必须命中）"
    );
    assert_eq!(stats.decodes, 12, "12 个不同帧各解一次，一帧不多");
    assert_eq!(stats.evictions, stats.decodes - stats.entries);
    assert!(stats.used_bytes <= 4 * 32 * 24 * 3);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 缺 ffmpeg ⇒ **显式失败**（不是一张黑图，也不是静默跳过）。
#[test]
fn a_missing_ffmpeg_is_an_explicit_error_not_a_blank_frame() {
    let Some(tools) = tools_or_skip("缺 ffmpeg ⇒ 解码显式失败") else {
        return;
    };
    let dir = temp_dir("missing-ffmpeg");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 1) else {
        return;
    };
    let resolver = CacheFirstResolver::empty().with_original("asset-clip", &clip);
    let mut decoder = LayerDecoder::new(
        FfmpegFrameSource::with_ffmpeg(dir.join("definitely-not-ffmpeg"), 32, 24),
        32,
        24,
        1024 * 1024,
    )
    .with_rates(rates_of(&clip, "asset-clip"));
    let err = decoder
        .frame_owned("asset-clip", us(100_000), &resolver)
        .expect_err("缺 ffmpeg 必须显式失败");
    println!("实况：{err}");
    assert!(
        matches!(err, MediaError::FfmpegUnavailable { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("DRAFTLINK_FFMPEG"), "{err}");
    assert_eq!(decoder.stats().entries, 0, "失败不许在缓存里留下空位");
    let _ = std::fs::remove_dir_all(&dir);
}

/// **L4（默认不跑）**：命中缓存的显示路径比"现解"快几个数量级。
///
/// 请显式跑：`cargo test -p draftlink-media --test decode_over_real_ffmpeg -- --ignored --nocapture`
#[test]
#[ignore = "L4 性能：墙钟判据默认不进门禁，由人或定时任务显式跑（--ignored）"]
fn a_cache_hit_is_orders_of_magnitude_cheaper_than_decoding() {
    let Some(tools) = tools_or_skip("L4：命中 vs 现解的耗时对比") else {
        return;
    };
    let dir = temp_dir("l4-budget");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 2) else {
        return;
    };
    let resolver = CacheFirstResolver::empty().with_original("asset-clip", &clip);
    let mut decoder = LayerDecoder::new(
        FfmpegFrameSource::with_ffmpeg(&tools.ffmpeg, 64, 36),
        64,
        36,
        16 * 64 * 36 * 3,
    )
    .with_rates(rates_of(&clip, "asset-clip"));
    // 现解一次（计时）。
    let started = std::time::Instant::now();
    decoder
        .ensure("asset-clip", us(300_000), &resolver)
        .expect("解码");
    let cold = started.elapsed();
    // 命中若干次（计时）。
    let started = std::time::Instant::now();
    for _ in 0..100 {
        decoder
            .ensure("asset-clip", us(300_000), &resolver)
            .expect("命中");
    }
    let warm = started.elapsed() / 100;
    println!(
        "实况：现解一帧 {cold:?} · 命中一帧 {warm:?}（缓存 {} 帧 / {} 字节，预算 16.6 ms/帧）",
        decoder.cache().len(),
        decoder.cache().used_bytes()
    );
    assert!(warm < cold, "命中必须比现解便宜");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 判据用的最小 `FrameLayer` 构造（判据不依赖内核的 op 路径时用它）。
#[allow(dead_code)]
fn layer_for(asset_id: &str, source: Rational) -> FrameLayer {
    FrameLayer {
        id: LayerId {
            track_id: "t1".to_string(),
            clip_id: "c1".to_string(),
        },
        asset_id: asset_id.to_string(),
        span: DerivedSpan {
            start: Rational::ZERO,
            duration: Rational::micros(1_000_000),
            revision: 0,
        },
        source_time: source,
        source_in: Rational::ZERO,
    }
}

/// 判据用的最小 `FramePlan` 构造。
#[allow(dead_code)]
fn plan_for(at: Rational, layers: Vec<FrameLayer>) -> FramePlan {
    FramePlan {
        at,
        layers,
        examined: 0,
        degraded: 0,
    }
}

/// 直接使用 [`FrameSource`] 的转发路径（判据同时钉住 trait 与固有方法一致）。
#[allow(dead_code)]
fn decode_via_trait<S: FrameSource>(
    source: &S,
    resolved: &draftlink_media::ResolvedAsset,
    request: &FrameRequest,
) -> Result<Vec<u8>, MediaError> {
    source.decode(resolved, request)
}

/// 两帧之间有多少字节不同（判据的失败信息不该把几 MB 像素倒出来 —— 那会把真正的
/// 结论淹掉；这条教训来自本轮第一次证伪实验，见 B-66）。
fn count_differing(left: &[u8], right: &[u8]) -> usize {
    left.iter()
        .zip(right.iter())
        .filter(|(a, b)| a != b)
        .count()
}

/// **B-66 回归判据（真链路）**：60fps 工程播 30fps 素材时，
/// **奇数工程帧必须仍然是"包含它的那一帧"**，而不是下一帧。
///
/// # 这条判据为什么必须存在
///
/// 修之前解码路径把请求时刻直接交给 `ffmpeg -ss`，而 `-ss` 的语义是"对齐到最近的流时间刻度，
/// 再取第一个 pts ≥ 它的帧" ⇒ 只要请求落在帧区间**内部**（不是恰好帧起点），拿到的就是
/// **下一帧**。实况（本轮开工前用真 ffmpeg 量出来的原始记录）：
///
/// ```text
/// t=310000 微秒（30fps 第 9 帧区间内部）  -> 第 10 帧
/// t=999999 微秒（第 29 帧区间内部）        -> 第 30 帧
/// t=3966666 微秒（第 118 帧区间内部）      -> 第 119 帧
/// t=300000 / 1000000 / 2000000（恰在帧起点）-> 对（所以过去的判据没发现它）
/// ```
///
/// 60fps 工程的**奇数**帧源时刻恰好落在 30fps 帧区间的内部（例如第 1 帧 = `50000/3`
/// 微秒），因此"每隔一帧取错一帧"是**持续性**的，不是边缘情形。
///
/// # 期望值从哪来（不依赖实现）
///
/// 30fps 素材 + 60fps 工程 ⇒ **每个源帧应当被显示两次**。因此：
/// ① 奇数工程帧的像素必须与**前一个**偶数工程帧**逐字节相同**；
/// ② 而且必须与"真正的下一源帧"**不同**（否则说明它取的就是下一帧 —— 正是要排除的形态）。
#[test]
fn odd_project_frames_show_the_containing_source_frame_not_the_next_one() {
    let Some(tools) = tools_or_skip("取帧语义：奇数工程帧必须是包含它的那一源帧")
    else {
        return;
    };
    let dir = temp_dir("frame-semantics");
    let Some(clip) = make_clip(&tools, &dir, "clip.mp4", 2) else {
        return;
    };
    let timeline = timeline_with_one_clip("asset-clip", 2_000_000);
    let index = PlaybackIndex::build(&timeline);
    let source_rate = rate_30();
    let resolver = CacheFirstResolver::empty().with_original("asset-clip", &clip);
    let decoder_source = FfmpegFrameSource::with_ffmpeg(&tools.ffmpeg, 64, 36);
    let resolved = resolver.resolve("asset-clip").expect("解析");
    let mut decoder = LayerDecoder::new(
        FfmpegFrameSource::with_ffmpeg(&tools.ffmpeg, 64, 36),
        64,
        36,
        8 * 64 * 36 * 3,
    )
    .with_rates(rates_of(&clip, "asset-clip"));

    let mut previous: Option<draftlink_media::DecodedFrame> = None;
    for project_frame in 0..8i64 {
        let plan = index
            .plan_at_frame(project_frame, rate_60())
            .expect("工程帧计划");
        let layer = plan.layers.first().expect("一层");
        let decoded = decoder
            .frame_owned(&layer.asset_id, layer.source_time, &resolver)
            .expect("解码");
        // ① 帧号必须是 `floor(时刻 × 源帧率 ÷ 1e6)`：60fps 的第 k 帧 ⇒ 源第 k/2 帧。
        assert_eq!(
            decoded.frame_index,
            project_frame / 2,
            "工程第 {project_frame} 帧必须是源素材第 {} 帧（实际帧起点 {} 微秒）",
            project_frame / 2,
            decoded.frame_start_micros
        );
        assert_eq!(
            decoded.frame_start_micros,
            frame_time_of_index(source_rate, project_frame / 2).expect("帧起点"),
            "seek 必须打到那一帧的起点"
        );
        if project_frame % 2 == 1 {
            // ② 与前一个工程帧**逐字节相同**（同一个源帧被显示两次）。
            let even = previous.as_ref().expect("奇数帧之前一定有偶数帧");
            let differing = count_differing(&decoded.rgb, &even.rgb);
            assert_eq!(
                differing, 0,
                "工程第 {project_frame} 帧与第 {} 帧必须是同一个源帧（30fps 素材每帧显示两次），实测有 {differing} 字节不同",
                project_frame - 1
            );
            assert_eq!(decoded.frame_index, even.frame_index);
            // ③ 而且**不是**下一源帧（修之前它恰好就是下一帧）。
            let next_index = decoded.frame_index + 1;
            let next_request = request_of_index("asset-clip", source_rate, next_index, 64, 36);
            assert_eq!(next_request.frame_index, next_index, "判据自检");
            let next_rgb = decoder_source
                .decode_frame(&resolved, &next_request)
                .expect("解下一帧（判据的对照）");
            let versus_next = count_differing(&decoded.rgb, &next_rgb);
            assert!(
                versus_next > 0,
                "工程第 {project_frame} 帧取到的是**下一源帧**（第 {next_index} 帧）—— 这正是 B-66 的形态"
            );
            println!(
                "实况：工程第 {project_frame} 帧 == 工程第 {} 帧（同一源帧，差 0 字节）· 与下一源帧（第 {next_index} 帧）差 {versus_next} 字节",
                project_frame - 1
            );
        }
        previous = Some(decoded);
    }
    // 会计：8 个工程帧、8 个不同请求位置（键）各解一次 —— 同一个源帧的两个工程帧是两个键。
    let stats = decoder.stats();
    println!(
        "实况：60fps 工程播 30fps 素材 · 8 个工程帧的源帧号 0,0,1,1,2,2,3,3 · 请求 {} · 现解 {} · 每一帧的 seek 时间码都是该帧起点",
        stats.requests, stats.decodes
    );
    assert_eq!(stats.requests, 8);
    assert_eq!(
        stats.decodes, 8,
        "8 个请求位置各自解一次（缓存键是请求身份）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
