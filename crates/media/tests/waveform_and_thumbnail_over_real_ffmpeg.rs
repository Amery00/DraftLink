//! **真链路判据**：波形与缩略图走真的 ffmpeg / ffprobe / 真的落盘缓存（B2/IT8，WS3-02）。
//!
//! 这一层在媒体侧扮演的角色，与 L3 时序回放在内核侧扮演的角色相同：前面那些判据验的是
//! **规则**（纯函数、argv、缓存键），这里验的是**结论** —— 真的解出一段音频的包络、
//! 真的从视频里取到目标帧、真的在缓存里命中，而且期望值是**从我们让 ffmpeg 生成的那段信号
//! 独立推出来的**，不是从实现倒推的。
//!
//! # 期望值是怎么来的
//!
//! 夹具现场让 ffmpeg 生成三段素材（不依赖网络、不依赖预置文件）：
//!
//! | 素材 | 内容 | 期望值 |
//! |---|---|---|
//! | `tone.wav` | `sine=440Hz` **1 秒** + `apad` 补齐到 **2 秒**（后半段是数字静音），PCM s16le 48kHz | 8 个桶时：**前 4 桶有声音**（|峰值| ≈ 满幅），**后 4 桶恰好是 0** |
//! | `clip.mp4` | `testsrc` 320×240@30 + 音频 | 两个不同位置取到的帧**必须不同**（否则 `-ss` 没起作用） |
//! | `video_only.mp4` | 只有 `testsrc` | 波形必须报 `NoAudioStream`，**不是**一条零线 |
//!
//! 用 WAV/PCM 而不是 AAC 来判波形，是为了让"后半段是静音"这条期望**逐位成立**：
//! 有损编码的静音可能带一点噪声底，那样判据就变成"差不多安静"，而不是"这里没有样本"。
//!
//! # 缺工具时的行为（G-74 的纪律）
//!
//! `ffmpeg` / `ffprobe` 在 CI 上**不存在**。缺工具时每条判据打印 `SKIP:` 并返回 ——
//! 那是一份**可见的缺跑记录**，不是"通过"。媒体层的真链路覆盖在 CI 上由此明确为空。

// 判据代码允许 unwrap/expect/panic：它们失败的方式就是"测试红"，而生产路径由 workspace lint 禁止。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::{Path, PathBuf};
use std::process::Command;

use draftlink_media::{
    png_dimensions, AudioPeaks, FfmpegPeakExtractor, FfmpegThumbnailRenderer, MediaError,
    PeakExtractor, ThumbnailRenderer, ThumbnailRequest, DECODE_SAMPLE_RATE,
};
use draftlink_model::Rational;

/// 两个外部工具的实际路径。
#[derive(Clone, Debug)]
struct Tools {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

impl Tools {
    /// 探测工具是否可用（`-version` 真的跑一次，而不是"PATH 里看起来有"）。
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

/// 缺工具时打印**可见的缺跑记录**并返回 `None`。
fn tools_or_skip(judgement: &str) -> Option<Tools> {
    match Tools::detect() {
        Some(tools) => Some(tools),
        None => {
            println!(
                "SKIP：本机没有可用的 ffmpeg / ffprobe（DRAFTLINK_FFMPEG / DRAFTLINK_FFPROBE 或 PATH）—— \
                 判据「{judgement}」本次**未执行**。这不是通过，只是一条缺跑记录（G-74）。"
            );
            None
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-media-l3-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 跑一条 ffmpeg 命令；失败时返回 `stderr`（不 panic：调用方要打印缺跑记录）。
fn run_ffmpeg(ffmpeg: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new(ffmpeg)
        .args(args)
        .output()
        .map_err(|err| format!("无法执行 ffmpeg：{err}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).into_owned())
}

/// 生成 `tone.wav`：1 秒 440Hz 正弦 + 1 秒数字静音（合计恰好 2 秒）。
///
/// `volume=8` 是**实测**出来的，不是猜的：本机 ffmpeg 的 `sine` 源默认振幅只有 −18.1 dB
/// （≈ 满幅的 1/8，实测 `max_volume: -18.1 dB`、采样峰值 4095），×8 之后达到 32760
/// （满幅 32767，**不削顶**）。这样"前半段有声音"才能被判成"接近满幅"而不是"有一点点响"；
/// 而如果换个 ffmpeg 版本的 `sine` 本来就是满幅，×8 只会削顶到 32767，判据照样成立。
fn make_tone(tools: &Tools, dir: &Path) -> Option<PathBuf> {
    let out = dir.join("tone.wav");
    let path = out.to_string_lossy().into_owned();
    let args = [
        "-hide_banner",
        "-nostdin",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=1:sample_rate=48000,volume=8,apad=whole_dur=2",
        "-c:a",
        "pcm_s16le",
        "-ar",
        "48000",
        "-ac",
        "1",
        &path,
    ];
    match run_ffmpeg(&tools.ffmpeg, &args) {
        Ok(()) => Some(out),
        Err(stderr) => {
            println!("SKIP：现场生成测试音频失败：{stderr}");
            None
        }
    }
}

/// 生成一段视频（`with_audio` 决定有没有音轨）。
fn make_video(tools: &Tools, dir: &Path, name: &str, with_audio: bool) -> Option<PathBuf> {
    let out = dir.join(name);
    let path = out.to_string_lossy().into_owned();
    let mut args = vec![
        "-hide_banner",
        "-nostdin",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=320x240:rate=30:duration=2",
    ];
    if with_audio {
        args.extend_from_slice(&[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=220:duration=2:sample_rate=48000",
            "-c:a",
            "aac",
            "-shortest",
        ]);
    }
    args.extend_from_slice(&[
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        &path,
    ]);
    match run_ffmpeg(&tools.ffmpeg, &args) {
        Ok(()) => Some(out),
        Err(stderr) => {
            println!("SKIP：现场生成测试视频失败：{stderr}");
            None
        }
    }
}

/// 把一张 PNG 解成 RGB24 原始像素（用来判"两个位置取到的是不是不同的帧"）。
fn decode_png_rgb(tools: &Tools, png: &Path) -> Option<Vec<u8>> {
    let out = Command::new(&tools.ffmpeg)
        .args([
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-i",
            &png.to_string_lossy(),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(out.stdout)
}

fn differing_bytes(left: &[u8], right: &[u8]) -> usize {
    left.iter()
        .zip(right.iter())
        .filter(|(a, b)| a != b)
        .count()
}

/// 峰值包络必须**如实反映信号**：满幅正弦的 4 个桶有声音，数字静音的 4 个桶恰好是 0。
///
/// 期望值来自夹具自己让 ffmpeg 生成的 `sine + apad`（见文件头表格），与实现无关。
#[test]
fn a_waveform_of_a_tone_then_silence_matches_the_signal_we_asked_for() {
    let Some(tools) = tools_or_skip("满幅正弦 + 数字静音 ⇒ 前 4 桶有声、后 4 桶恰好为 0")
    else {
        return;
    };
    let dir = temp_dir("waveform-shape");
    let Some(tone) = make_tone(&tools, &dir) else {
        return;
    };
    let extractor = FfmpegPeakExtractor::with_tools(
        Some(dir.join("cache")),
        tools.ffmpeg.clone(),
        tools.ffprobe.clone(),
    );
    let peaks: AudioPeaks = extractor
        .extract_peaks("asset-tone", &tone, 8)
        .expect("真 ffmpeg 必须能解出波形");

    println!(
        "实况：桶数 {} · 采样率 {} · 时长 {} 微秒 · 峰值 {} · 静音 {}",
        peaks.len(),
        peaks.sample_rate,
        peaks.duration_us,
        peaks.peak_amplitude(),
        peaks.is_silent()
    );
    for (index, bucket) in peaks.buckets.iter().enumerate() {
        println!("  桶 {index}: [{}, {}]", bucket.min_q15, bucket.max_q15);
    }

    assert_eq!(peaks.len(), 8, "桶数必须恰好等于请求值");
    assert_eq!(peaks.sample_rate, DECODE_SAMPLE_RATE, "解码采样率必须固定");
    assert_eq!(
        peaks.duration_us, 2_000_000,
        "桶边界用的时长必须等于素材时长（2 秒）"
    );
    assert!(!peaks.is_silent(), "前半段是满幅正弦，绝不能被判成全静音");

    let loud = peaks.buckets.get(..4).expect("前四桶");
    let silent = peaks.buckets.get(4..).expect("后四桶");
    for (index, bucket) in loud.iter().enumerate() {
        let amplitude = bucket.min_q15.saturating_abs().max(bucket.max_q15);
        assert!(
            amplitude >= 30_000,
            "第 {index} 桶落在满幅正弦里（|峰值| 应当接近 32767），实测 {bucket:?}"
        );
        assert!(
            bucket.min_q15 < 0 && bucket.max_q15 > 0,
            "正弦跨越零点，桶的 min/max 必须一负一正：{bucket:?}"
        );
    }
    for (index, bucket) in silent.iter().enumerate() {
        assert_eq!(
            (bucket.min_q15, bucket.max_q15),
            (0, 0),
            "第 {} 桶落在数字静音里，必须是**恰好** 0（PCM 夹具没有编码噪声）：{bucket:?}",
            index + 4
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// **缓存命中不碰素材**：把源文件删掉之后再取一次，结果必须逐字段相同。
///
/// 这是"这次真的没有调 ffmpeg"的**因果**判据：真去解码的话，输入已经不存在，必然失败。
#[test]
fn the_waveform_cache_answers_without_the_source_file() {
    let Some(tools) = tools_or_skip("删掉源文件后波形仍从缓存命中") else {
        return;
    };
    let dir = temp_dir("waveform-cache");
    let Some(tone) = make_tone(&tools, &dir) else {
        return;
    };
    let cache = dir.join("cache");
    let extractor = FfmpegPeakExtractor::with_tools(
        Some(cache.clone()),
        tools.ffmpeg.clone(),
        tools.ffprobe.clone(),
    );

    let (first, from_cache) = extractor
        .extract_peaks_cached("asset-tone", &tone, 32)
        .expect("第一次必须真的解码");
    assert!(!from_cache, "第一次不该命中缓存");
    let cache_path = extractor.cache_path("asset-tone", 32).expect("有缓存根");
    assert!(
        cache_path.is_file(),
        "波形必须落盘：{}",
        cache_path.display()
    );

    std::fs::remove_file(&tone).expect("删掉源文件");
    let (second, from_cache) = extractor
        .extract_peaks_cached("asset-tone", &tone, 32)
        .expect("源文件不在了也必须能从缓存取到波形");
    assert!(from_cache, "第二次必须命中缓存");
    assert_eq!(second, first, "缓存命中必须逐字段相同");

    // 中间件不许留在缓存里（半截文件会伪装成"已经生成过"）。
    assert!(
        !cache_path.to_string_lossy().contains(".partial"),
        "落盘路径不许带中间件后缀"
    );
    let leftovers: Vec<String> = std::fs::read_dir(cache.join("waveform"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains(".partial"))
                .collect()
        })
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "缓存里不许留下中间件：{leftovers:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 没有音轨的素材：**显式报 NoAudioStream**，绝不返回一条零线冒充"这段没声音"。
#[test]
fn a_video_only_asset_is_reported_as_having_no_audio_stream() {
    let Some(tools) = tools_or_skip("无音轨素材 ⇒ NoAudioStream（不是零线）") else {
        return;
    };
    let dir = temp_dir("waveform-no-audio");
    let Some(clip) = make_video(&tools, &dir, "video_only.mp4", false) else {
        return;
    };
    let extractor = FfmpegPeakExtractor::with_tools(
        Some(dir.join("cache")),
        tools.ffmpeg.clone(),
        tools.ffprobe.clone(),
    );
    let err = extractor
        .extract_peaks("asset-video-only", &clip, 16)
        .expect_err("没有音轨必须失败，而不是返回零线");
    println!("实况：{err}");
    assert!(err.is_no_audio_stream(), "必须是 NoAudioStream：{err:?}");
    let text = err.to_string();
    assert!(
        text.contains("没有音频流"),
        "错误文案必须说清是「没有音轨」而不是「没有声音」：{text}"
    );
    assert!(
        !dir.join("cache").join("waveform").exists(),
        "失败不该在缓存里留下任何东西（否则下一次会命中一份假波形）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 缩略图必须是**真的 PNG、尺寸恰好等于请求**，而且**位置真的换了帧**。
///
/// "位置换了帧"这条期望值来自夹具：`testsrc` 是随时间变化的图案（含移动元素与时间码），
/// 因此 0.2s 与 0.9s 两帧的像素**必须不同**（相同就说明 `-ss` 没起作用 —— 那是"看起来取到了图"）。
#[test]
fn a_thumbnail_is_a_real_png_at_the_requested_size_and_the_position_selects_the_frame() {
    let Some(tools) = tools_or_skip("缩略图：真 PNG + 尺寸相符 + 位置换帧") else {
        return;
    };
    let dir = temp_dir("thumbnail");
    let Some(clip) = make_video(&tools, &dir, "clip.mp4", true) else {
        return;
    };
    let renderer =
        FfmpegThumbnailRenderer::with_ffmpeg(Some(dir.join("cache")), tools.ffmpeg.clone());

    let earlier = ThumbnailRequest {
        asset_id: "asset-clip".to_string(),
        at: Rational::micros(200_000),
        width: 160,
        height: 90,
    };
    let later = ThumbnailRequest {
        at: Rational::micros(900_000),
        ..earlier.clone()
    };

    let first = renderer.render(&earlier, &clip).expect("必须取到一帧");
    assert_eq!(
        (first.width, first.height),
        (160, 90),
        "尺寸必须恰好等于请求值"
    );
    assert_eq!(first.at_micros, 200_000);
    assert_eq!(
        png_dimensions(&first.png_bytes),
        Some((160, 90)),
        "PNG 的 IHDR 必须与请求尺寸一致"
    );
    assert!(first.png_bytes.len() > 100, "PNG 不该只有几十个字节");

    let second = renderer.render(&later, &clip).expect("必须取到另一帧");
    assert_eq!((second.width, second.height), (160, 90));
    assert_ne!(
        second.png_bytes, first.png_bytes,
        "两个不同位置取到的 PNG 不该逐字节相同（图案随时间变化）"
    );

    // 把内存里的字节落临时文件再解回像素：判"取到的是不是同一帧"必须看像素，不能看压缩字节
    // （压缩流不同不等于画面不同，反之亦然）。
    let probe_a = dir.join("a.png");
    let probe_b = dir.join("b.png");
    std::fs::write(&probe_a, &first.png_bytes).expect("写临时 PNG");
    std::fs::write(&probe_b, &second.png_bytes).expect("写临时 PNG");
    let pixels_a = decode_png_rgb(&tools, &probe_a).expect("PNG 必须能被解回像素");
    let pixels_b = decode_png_rgb(&tools, &probe_b).expect("PNG 必须能被解回像素");
    assert_eq!(
        pixels_a.len(),
        160 * 90 * 3,
        "解回来的像素数必须等于 160×90×3（不是一张被缩过的图）"
    );
    let diff = differing_bytes(&pixels_a, &pixels_b);
    let ratio_permille = diff * 1000 / pixels_a.len().max(1);
    println!(
        "实况：两张缩略图 {} 字节 / {} 字节 · 像素差 {} 字节（{}‰）",
        first.png_bytes.len(),
        second.png_bytes.len(),
        diff,
        ratio_permille
    );
    assert!(
        ratio_permille >= 10,
        "0.2s 与 0.9s 的画面至少该有 1% 的像素不同（实测 {ratio_permille}‰）—— \
         几乎相同说明 -ss 没有真的换到别的帧"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 缩略图缓存：命中时不碰素材（删掉源文件仍然能取到**逐字节相同**的图）。
#[test]
fn the_thumbnail_cache_answers_without_the_source_file() {
    let Some(tools) = tools_or_skip("删掉源文件后缩略图仍从缓存命中") else {
        return;
    };
    let dir = temp_dir("thumbnail-cache");
    let Some(clip) = make_video(&tools, &dir, "clip.mp4", true) else {
        return;
    };
    let cache = dir.join("cache");
    let renderer = FfmpegThumbnailRenderer::with_ffmpeg(Some(cache.clone()), tools.ffmpeg.clone());
    let request = ThumbnailRequest {
        asset_id: "asset-clip".to_string(),
        at: Rational::micros(500_000),
        width: 96,
        height: 54,
    };

    let (first, from_cache) = renderer
        .render_cached(&request, &clip)
        .expect("第一次必须真的抽帧");
    assert!(!from_cache, "第一次不该命中缓存");
    let cache_path = renderer.cache_path(&request).expect("有缓存根");
    assert!(
        cache_path.is_file(),
        "缩略图必须落盘：{}",
        cache_path.display()
    );

    std::fs::remove_file(&clip).expect("删掉源文件");
    let (second, from_cache) = renderer
        .render_cached(&request, &clip)
        .expect("源文件不在了也必须能从缓存取到缩略图");
    assert!(from_cache, "第二次必须命中缓存");
    assert_eq!(second.png_bytes, first.png_bytes, "命中缓存必须逐字节相同");
    assert_eq!((second.width, second.height), (96, 54));

    // 同一请求两次 ⇒ 同一路径（缓存的全部意义）。
    assert_eq!(
        renderer.cache_path(&request),
        Some(cache_path),
        "同一请求必须指向同一个缓存文件"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// **降级必须可见**（§1.2）：没有 ffmpeg 时波形与缩略图都显式失败，并点名环境变量。
///
/// 这条判据同时守住"两者都走真的调用"：如果哪一条偷偷返回了假数据/占位图，它就不会报这个错。
#[test]
fn a_missing_ffmpeg_is_an_explicit_error_for_both_waveform_and_thumbnail() {
    let Some(tools) = tools_or_skip("缺 ffmpeg ⇒ 波形与缩略图都显式失败") else {
        return;
    };
    let dir = temp_dir("missing-ffmpeg");
    let Some(clip) = make_video(&tools, &dir, "clip.mp4", true) else {
        return;
    };
    let missing = dir.join("definitely-not-ffmpeg");

    let peaks = FfmpegPeakExtractor::with_tools(
        Some(dir.join("cache-peaks")),
        missing.clone(),
        tools.ffprobe.clone(),
    );
    let err = peaks
        .extract_peaks("asset-clip", &clip, 16)
        .expect_err("缺 ffmpeg 时波形必须显式失败");
    println!("实况（波形）：{err}");
    assert!(
        matches!(err, MediaError::FfmpegUnavailable { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("DRAFTLINK_FFMPEG"), "{err}");

    let thumbnail = FfmpegThumbnailRenderer::with_ffmpeg(Some(dir.join("cache-thumbs")), missing);
    let err = thumbnail
        .render(
            &ThumbnailRequest {
                asset_id: "asset-clip".to_string(),
                at: Rational::micros(0),
                width: 64,
                height: 36,
            },
            &clip,
        )
        .expect_err("缺 ffmpeg 时缩略图必须显式失败");
    println!("实况（缩略图）：{err}");
    assert!(
        matches!(err, MediaError::FfmpegUnavailable { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("DRAFTLINK_FFMPEG"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 同一请求在**两次独立抽帧**下必须得到**逐字节相同**的 PNG。
///
/// 这条判据守的是"缩略图可以作为内容寻址的产物"：只要 ffmpeg 的 PNG 编码里混进了时间戳之类
/// 的东西，这条就会红 —— 那时正确做法是关掉那个可变字段，而不是把判据放宽。
#[test]
fn the_same_thumbnail_request_produces_byte_identical_pngs() {
    let Some(tools) = tools_or_skip("同一请求两次抽帧 ⇒ 逐字节相同的 PNG") else {
        return;
    };
    let dir = temp_dir("thumbnail-determinism");
    let Some(clip) = make_video(&tools, &dir, "clip.mp4", true) else {
        return;
    };
    let request = ThumbnailRequest {
        asset_id: "asset-clip".to_string(),
        at: Rational::micros(400_000),
        width: 128,
        height: 72,
    };
    // 两个**没有缓存**的渲染器：每次都真的调 ffmpeg（缓存命中不能证明编码确定性）。
    let first = FfmpegThumbnailRenderer::with_ffmpeg(None, tools.ffmpeg.clone())
        .render(&request, &clip)
        .expect("第一次抽帧");
    let second = FfmpegThumbnailRenderer::with_ffmpeg(None, tools.ffmpeg.clone())
        .render(&request, &clip)
        .expect("第二次抽帧");
    assert_eq!(
        second.png_bytes, first.png_bytes,
        "两次独立抽帧的 PNG 必须逐字节相同（否则它不能当内容寻址的产物）"
    );
    assert_eq!((second.width, second.height), (128, 72));
    let _ = std::fs::remove_dir_all(&dir);
}
