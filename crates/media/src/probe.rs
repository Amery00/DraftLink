//! 素材探测：调用外部 `ffprobe` 读取时长 / 帧率 / 分辨率 / 色彩空间。
//!
//! 设计条目：**WS3-01**（素材登记需要元数据）、**WS3-02**（代理计划需要工程级统一的帧率/分辨率/色彩空间）、
//! **VS-06**（探测结果进取证包，便于复现现场）。
//!
//! 硬性要求（本模块的验收点）：
//! - 没有 ffprobe 时**优雅降级**为 [`MediaError::FfprobeUnavailable`]（中文可读、带排查提示），
//!   **绝不 panic**、绝不因为探测失败就中断素材导入。
//! - 解析 ffprobe 的 JSON 输出时**不使用浮点**：`"12.345000"` 解析成精确有理数 `2469/200`，
//!   而不是 f64 —— 时间量进模型前必须零漂移。

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use draftlink_model::Rational;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::MediaError;
use crate::units::Seconds;

/// 用于覆盖 ffprobe 路径的环境变量（部署时 ffprobe 常常不在 PATH 里）。
pub const FFPROBE_ENV: &str = "DRAFTLINK_FFPROBE";

/// 默认从 PATH 里找的可执行文件名。
pub const DEFAULT_FFPROBE: &str = "ffprobe";

/// stderr 截断长度（字符），避免一次失败就把日志冲爆。
const STDERR_LIMIT: usize = 2000;

/// 一条视频流的探测结果。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoStreamInfo {
    /// ffprobe 的流序号。
    pub index: u32,
    /// 编码名，如 `"h264"`。
    pub codec_name: Option<String>,
    /// 像素宽。
    pub width: Option<u32>,
    /// 像素高。
    pub height: Option<u32>,
    /// 名义帧率（`r_frame_rate`），有理数精确表示。
    pub frame_rate: Option<Rational>,
    /// 平均帧率（`avg_frame_rate`），用于诊断 VFR 素材。
    pub avg_frame_rate: Option<Rational>,
    /// 色彩空间标签（如 `"bt709"` / `"bt2020nc"`）。
    pub color_space: Option<String>,
    /// 传输特性（如 `"bt709"` / `"smpte2084"`）。
    pub color_transfer: Option<String>,
    /// 原色（如 `"bt709"`）。
    pub color_primaries: Option<String>,
    /// 像素格式（如 `"yuv420p"`）。
    pub pixel_format: Option<String>,
    /// 该流时长（**秒**，见 [`Seconds`]）。
    ///
    /// 单位写在类型里而不是注释里：`Rational` 在本仓的其余地方表示**微秒**，
    /// 而 ffprobe 给的是秒 —— 混用一次就是 B-57（波形成了一条零线，且不报错）。
    pub duration: Option<Seconds>,
    /// 旋转角度（取自 `tags.rotate` 或 `side_data_list.rotation`）。
    pub rotation_degrees: Option<i32>,
}

/// 一条音频流的探测结果。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioStreamInfo {
    /// ffprobe 的流序号。
    pub index: u32,
    /// 编码名，如 `"aac"`。
    pub codec_name: Option<String>,
    /// 采样率。
    pub sample_rate: Option<u32>,
    /// 声道数。
    pub channels: Option<u32>,
    /// 该流时长（**秒**，见 [`Seconds`]）。
    pub duration: Option<Seconds>,
}

/// 一次素材探测的完整结果。
///
/// 设计条目：WS3-01 / WS3-02。字段全部是 `Option`，因为 ffprobe 对某些容器/流可能给不出值 ——
/// **「不知道」必须能被表达出来**，而不是用 0 冒充。0 会静默地污染代理计划与投影。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaProbe {
    /// 被探测的素材路径。
    pub asset_path: PathBuf,
    /// 实际使用的 ffprobe（取证用：不同版本的 ffprobe 结论可能不同）。
    pub ffprobe: PathBuf,
    /// 容器格式名（`format.format_name`），如 `"mov,mp4,m4a,3gp,3g2,mj2"`。
    pub format_name: Option<String>,
    /// 整体时长（优先 `format.duration`），**单位是秒**（见 [`Seconds`]）。
    ///
    /// 类型上的单位是刻意的：全仓其余地方的时间量是微秒，而这里来自 ffprobe 的
    /// 十进制秒。要微秒必须显式换算（`Seconds::to_micros`）—— B-57 的错法编译不过。
    pub duration: Option<Seconds>,
    /// 整体码率。
    pub bit_rate: Option<u64>,
    /// 首条可用视频流（跳过封面图流）。
    pub video: Option<VideoStreamInfo>,
    /// 首条音频流。
    pub audio: Option<AudioStreamInfo>,
}

impl MediaProbe {
    /// 是否为纯音频素材（无视频流）。
    #[must_use]
    pub const fn is_audio_only(&self) -> bool {
        self.video.is_none()
    }

    /// 用于代理与投影判定的有效色彩空间标签：`color_space` 优先，退化到 `color_transfer`。
    ///
    /// 设计条目：WS3-02（工程级统一色彩空间）。两者都不存在时返回 `None` —— 调用方必须
    /// 把它当成「未知」，走「只读预览并提示」而不是静默按工程值统一。
    #[must_use]
    pub fn effective_color_space(&self) -> Option<&str> {
        let video = self.video.as_ref()?;
        video
            .color_space
            .as_deref()
            .or(video.color_transfer.as_deref())
    }
}

/// 决定用哪个 ffprobe：`DRAFTLINK_FFPROBE` 优先，否则 PATH 里的 `ffprobe`。
#[must_use]
pub fn ffprobe_binary() -> OsString {
    match std::env::var_os(FFPROBE_ENV) {
        Some(value) if !value.is_empty() => value,
        _ => OsString::from(DEFAULT_FFPROBE),
    }
}

/// 用默认 ffprobe 探测素材。
///
/// # Errors
/// 见 [`probe_with`]；ffprobe 不可用时返回 [`MediaError::FfprobeUnavailable`]（可安全降级）。
pub fn probe(asset_path: &Path) -> Result<MediaProbe, MediaError> {
    let binary = ffprobe_binary();
    probe_with(Path::new(&binary), asset_path)
}

/// 导入流程用的降级入口：ffprobe 不可用时返回 `Ok(None)`，**不中断导入**。
///
/// 设计条目：WS3-01 / §1.2（降级必须可见：调用方拿到 `None` 就必须把素材标记为
/// 「元数据未知」，并在 UI 上显示提示，而不是当它是一份正常素材）。
///
/// # Errors
/// 除「ffprobe 不可用」以外的失败（素材损坏、输出不可解析等）仍然是 `Err`。
pub fn probe_or_degrade(asset_path: &Path) -> Result<Option<MediaProbe>, MediaError> {
    match probe(asset_path) {
        Ok(found) => Ok(Some(found)),
        Err(err) if err.is_ffprobe_unavailable() => Ok(None),
        Err(other) => Err(other),
    }
}

/// 用指定的 ffprobe 可执行文件探测素材。
///
/// # Errors
/// - [`MediaError::FfprobeUnavailable`]：可执行文件不存在或不可执行（**不 panic**）。
/// - [`MediaError::FfprobeFailed`]：ffprobe 非零退出（stderr 截断后带回，便于取证）。
/// - [`MediaError::FfprobeOutputInvalid`]：输出不是合法 JSON。
pub fn probe_with(ffprobe: &Path, asset_path: &Path) -> Result<MediaProbe, MediaError> {
    let output = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(asset_path)
        .output();

    match output {
        Ok(out) => {
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(MediaError::FfprobeFailed {
                    code: out.status.code().unwrap_or(-1),
                    stderr: truncate_stderr(stderr.trim()),
                });
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            let mut probed = parse_probe_json(asset_path, &stdout)?;
            probed.ffprobe = ffprobe.to_path_buf();
            Ok(probed)
        }
        // 「找不到可执行文件」= 可降级情形：给出中文排查提示，绝不 panic。
        Err(err) if err.kind() == ErrorKind::NotFound => Err(MediaError::FfprobeUnavailable {
            hint: format!("PATH 与 {FFPROBE_ENV} 里都没有找到 `{}`", ffprobe.display()),
            env: FFPROBE_ENV,
        }),
        Err(err) if err.kind() == ErrorKind::PermissionDenied => {
            Err(MediaError::FfprobeUnavailable {
                hint: format!("`{}` 存在但没有执行权限", ffprobe.display()),
                env: FFPROBE_ENV,
            })
        }
        Err(source) => Err(MediaError::Io {
            path: asset_path.to_path_buf(),
            source,
        }),
    }
}

/// 纯函数：把 ffprobe 的 JSON 输出解析成 [`MediaProbe`]（便于单测与回放）。
///
/// # Errors
/// 输出不是合法 JSON 时返回 [`MediaError::FfprobeOutputInvalid`]。
pub fn parse_probe_json(asset_path: &Path, json: &str) -> Result<MediaProbe, MediaError> {
    let root: Value =
        serde_json::from_str(json).map_err(|err| MediaError::FfprobeOutputInvalid {
            detail: err.to_string(),
        })?;

    let streams: Vec<Value> = root
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut video: Option<VideoStreamInfo> = None;
    let mut audio: Option<AudioStreamInfo> = None;
    for stream in &streams {
        match stream.get("codec_type").and_then(Value::as_str) {
            // 封面图（attached_pic）不是可剪辑的视频流，跳过它，否则"分辨率/帧率"会全错。
            Some("video") if video.is_none() && !is_attached_pic(stream) => {
                video = Some(video_stream_info(stream));
            }
            Some("audio") if audio.is_none() => {
                audio = Some(audio_stream_info(stream));
            }
            _ => {}
        }
    }

    let format = root.get("format");
    // 时长字段一律走 `get_seconds`：把"ffprobe 的十进制秒"这一步**封在一处**，
    // 于是探测结果里再也不会出现"单位不明的 Rational"（B-57 / G-75）。
    let duration = format
        .and_then(|f| get_seconds(f, "duration"))
        .or_else(|| video.as_ref().and_then(|v| v.duration))
        .or_else(|| audio.as_ref().and_then(|a| a.duration));

    Ok(MediaProbe {
        asset_path: asset_path.to_path_buf(),
        ffprobe: PathBuf::from(DEFAULT_FFPROBE),
        format_name: format.and_then(|f| get_str(f, "format_name")),
        duration,
        bit_rate: format.and_then(|f| get_u64(f, "bit_rate")),
        video,
        audio,
    })
}

/// 解析帧率/时长这类有理数字段：`"30000/1001"` 直接取精确有理数。
///
/// 接受 `"30/1"` 与 `"29.97"` 两种形态；`"0/0"`、`"N/A"`、空串一律返回 `None`（表达"不知道"）。
#[must_use]
pub fn parse_rational(raw: &str) -> Option<Rational> {
    let text = raw.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("n/a") {
        return None;
    }
    match text.split_once('/') {
        Some((num, den)) => {
            let num = num.trim().parse::<i64>().ok()?;
            let den = den.trim().parse::<i64>().ok()?;
            // den <= 0（含 "0/0"）由 Rational::new 挡掉。
            Rational::new(num, den)
        }
        None => parse_decimal_rational(text),
    }
}

/// 解析十进制秒（如 `"12.345000"`、`"1e-06"`）为**精确**有理数。
///
/// 全程整数运算：把小数位搬进分子，指数搬进分子或分母。**不使用 f64**
/// （契约：时间量禁止浮点；否则投影时间码会漂移）。
#[must_use]
pub fn parse_decimal_rational(raw: &str) -> Option<Rational> {
    let text = raw.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("n/a") {
        return None;
    }

    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(idx) => {
            let (head, tail) = text.split_at(idx);
            (head, tail.get(1..)?.parse::<i32>().ok()?)
        }
        None => (text, 0_i32),
    };

    let negative = mantissa.starts_with('-');
    let body = mantissa.strip_prefix(['-', '+']).unwrap_or(mantissa);
    let (int_part, frac_part) = match body.split_once('.') {
        Some((int_part, frac_part)) => (int_part, frac_part),
        None => (body, ""),
    };
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }

    let mut num: i64 = 0;
    for ch in int_part.chars().chain(frac_part.chars()) {
        let digit = i64::from(ch.to_digit(10)?);
        num = num.checked_mul(10)?.checked_add(digit)?;
    }

    let frac_digits = u32::try_from(frac_part.len()).ok()?;
    let mut den: i64 = 10_i64.checked_pow(frac_digits)?;
    if exponent > 0 {
        num = num.checked_mul(10_i64.checked_pow(u32::try_from(exponent).ok()?)?)?;
    } else if exponent < 0 {
        den = den.checked_mul(10_i64.checked_pow(exponent.unsigned_abs())?)?;
    }
    if negative {
        num = num.checked_neg()?;
    }
    Rational::new(num, den)
}

fn video_stream_info(stream: &Value) -> VideoStreamInfo {
    VideoStreamInfo {
        index: get_u32(stream, "index").unwrap_or(0),
        codec_name: get_str(stream, "codec_name"),
        width: get_u32(stream, "width"),
        height: get_u32(stream, "height"),
        frame_rate: get_rational(stream, "r_frame_rate"),
        avg_frame_rate: get_rational(stream, "avg_frame_rate"),
        color_space: get_str(stream, "color_space"),
        color_transfer: get_str(stream, "color_transfer"),
        color_primaries: get_str(stream, "color_primaries"),
        pixel_format: get_str(stream, "pix_fmt"),
        duration: get_seconds(stream, "duration"),
        rotation_degrees: rotation_degrees(stream),
    }
}

fn audio_stream_info(stream: &Value) -> AudioStreamInfo {
    AudioStreamInfo {
        index: get_u32(stream, "index").unwrap_or(0),
        codec_name: get_str(stream, "codec_name"),
        sample_rate: get_u32(stream, "sample_rate"),
        channels: get_u32(stream, "channels"),
        duration: get_seconds(stream, "duration"),
    }
}

/// 旋转角度：优先 `tags.rotate`，其次 `side_data_list[].rotation`（保留 ffprobe 原始符号）。
fn rotation_degrees(stream: &Value) -> Option<i32> {
    if let Some(rotate) = stream.get("tags").and_then(|tags| get_i32(tags, "rotate")) {
        return Some(rotate);
    }
    stream
        .get("side_data_list")
        .and_then(Value::as_array)
        .and_then(|list| list.iter().find_map(|item| get_i32(item, "rotation")))
}

/// 封面图流（如 mp3 的内嵌 jpeg）没有时间线语义，必须跳过。
fn is_attached_pic(stream: &Value) -> bool {
    stream
        .get("disposition")
        .and_then(|disposition| get_u64(disposition, "attached_pic"))
        .is_some_and(|value| value != 0)
}

fn get_str(node: &Value, key: &str) -> Option<String> {
    node.get(key).and_then(|value| match value {
        Value::String(text) if !text.is_empty() && !text.eq_ignore_ascii_case("n/a") => {
            Some(text.clone())
        }
        _ => None,
    })
}

fn get_u64(node: &Value, key: &str) -> Option<u64> {
    node.get(key).and_then(json_u64)
}

fn get_u32(node: &Value, key: &str) -> Option<u32> {
    get_u64(node, key).and_then(|value| u32::try_from(value).ok())
}

fn get_i32(node: &Value, key: &str) -> Option<i32> {
    node.get(key)
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
        .and_then(|value| i32::try_from(value).ok())
}

fn get_rational(node: &Value, key: &str) -> Option<Rational> {
    node.get(key)
        .and_then(Value::as_str)
        .and_then(parse_rational)
}

/// 取一个**秒**为单位的字段（ffprobe 的 `duration` 都是十进制秒）。
///
/// 只在这一处把 `Rational` 包成 [`Seconds`]：包的那一下就是"这个数是秒"的声明，
/// 而消费方要微秒必须调 `Seconds::to_micros`（见 B-57 / G-75）。
fn get_seconds(node: &Value, key: &str) -> Option<Seconds> {
    get_rational(node, key).map(Seconds::seconds_value)
}

/// ffprobe 大多数时候给数字，少数字段给字符串，这里两种都认。
fn json_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn truncate_stderr(text: &str) -> String {
    text.chars().take(STDERR_LIMIT).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "streams": [
        {
          "index": 0,
          "codec_name": "h264",
          "codec_type": "video",
          "width": 3840,
          "height": 2160,
          "pix_fmt": "yuv420p",
          "r_frame_rate": "30000/1001",
          "avg_frame_rate": "30000/1001",
          "color_space": "bt709",
          "color_transfer": "bt709",
          "color_primaries": "bt709",
          "duration": "12.345000",
          "disposition": { "attached_pic": 0 },
          "tags": { "rotate": "90" }
        },
        {
          "index": 1,
          "codec_name": "aac",
          "codec_type": "audio",
          "sample_rate": "48000",
          "channels": 2,
          "duration": "12.345000"
        }
      ],
      "format": {
        "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
        "duration": "12.345000",
        "bit_rate": "48000000"
      }
    }"#;

    #[test]
    fn parses_frame_rate_and_duration_without_floats() {
        // 契约：12.345 秒必须是精确有理数，不是 f64 近似。
        assert_eq!(
            parse_decimal_rational("12.345000"),
            Rational::new(12345, 1000)
        );
        assert_eq!(parse_rational("30000/1001"), Rational::new(30000, 1001));
        assert_eq!(parse_decimal_rational("1e-06"), Rational::new(1, 1_000_000));
        assert_eq!(parse_decimal_rational("N/A"), None);
        assert_eq!(parse_rational("0/0"), None);
        assert_eq!(parse_rational("  "), None);
    }

    #[test]
    fn parses_full_probe_payload() {
        // 测试代码允许 unwrap（crate 根部对 `cfg(test)` 放开了 unwrap_used/expect_used）。
        let probed =
            parse_probe_json(Path::new("D:/media/a.mp4"), SAMPLE).expect("样例 JSON 必须能解析");
        assert_eq!(
            probed.duration,
            Rational::new(12345, 1000).map(Seconds::seconds_value),
            "ffprobe 的 `\"12.345000\"` 是**秒** ⇒ 探测结果里必须原样带着这个单位（不是微秒）"
        );
        assert_eq!(
            probed.duration.and_then(Seconds::to_micros),
            Some(12_345_000),
            "而换成微秒是**显式**的一步（唯一一处：`Seconds::to_micros`）"
        );
        assert_eq!(probed.bit_rate, Some(48_000_000));
        let video = probed.video.as_ref();
        assert_eq!(video.and_then(|v| v.width), Some(3840));
        assert_eq!(video.and_then(|v| v.height), Some(2160));
        assert_eq!(video.and_then(|v| v.frame_rate), Rational::new(30000, 1001));
        assert_eq!(video.and_then(|v| v.rotation_degrees), Some(90));
        assert_eq!(probed.effective_color_space(), Some("bt709"));
        assert_eq!(
            probed.audio.as_ref().and_then(|a| a.sample_rate),
            Some(48_000)
        );
        assert!(!probed.is_audio_only());
    }

    #[test]
    fn attached_pic_is_not_treated_as_video_stream() {
        let json = r#"{
          "streams": [
            { "index": 0, "codec_type": "video", "codec_name": "mjpeg",
              "disposition": { "attached_pic": 1 } },
            { "index": 1, "codec_type": "audio", "codec_name": "mp3" }
          ],
          "format": { "duration": "3.5" }
        }"#;
        let probed =
            parse_probe_json(Path::new("D:/media/song.mp3"), json).expect("音频素材样例必须能解析");
        assert!(probed.is_audio_only(), "封面图流不能被当成视频流");
    }

    #[test]
    fn missing_ffprobe_degrades_instead_of_panicking() {
        // 这个可执行文件在任何机器上都不存在；必须得到「可降级」错误而不是 panic。
        let err = probe_with(
            Path::new("draftlink-definitely-missing-ffprobe-xyz"),
            Path::new("D:/media/a.mp4"),
        );
        assert!(
            matches!(&err, Err(MediaError::FfprobeUnavailable { .. })),
            "缺少 ffprobe 必须降级为 FfprobeUnavailable，实际：{err:?}"
        );
        if let Err(err) = err {
            assert!(err.is_ffprobe_unavailable());
            // 中文可读信息 + 排查指引
            let text = err.to_string();
            assert!(text.contains("ffprobe"), "{text}");
            assert!(text.contains(FFPROBE_ENV), "{text}");
        }
    }
}
