//! 音频波形峰值 —— **阶段 0 未实现**（B2 阶段实现，设计条目 **WS3-02**，配套播放器 WS3-03）。
//!
//! 为什么不在这里写一个"看起来能用"的实现：波形峰值看起来无害，但它直接决定用户看到的
//! 音频形状。用假数据（全零、随机数、按文件大小估算）会让剪辑师以为"这段没声音"，
//! 属于典型的静默错误。所以阶段 0 只提供**签名 + 显式未实现错误**
//! （[`MediaError::NotImplemented`]），调用方必须处理它并在 UI 上给出「波形暂不可用」的降级提示
//! （手册 §1.2：修复/降级必须对用户可见）。
//!
//! B2 落地时的实现路线（写在这里避免遗忘）：
//! 1. 用 ffmpeg 解码出 PCM（`-f s16le`，单声道混合）；
//! 2. 按固定桶宽聚合 `min/max`；
//! 3. 用 Q15 定点（i16）表示，**不用浮点**（workspace lint `float_arithmetic = deny`；
//!    也避免不同平台浮点格式化导致波形缓存指纹不一致）；
//! 4. 结果按 `(asset_id, buckets)` 内容寻址缓存。

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::MediaError;

/// 计划实现阶段（写进错误信息，便于把"未实现"追到计划上）。
pub const PLANNED_STAGE: &str = "B2";

/// 对应设计条目。
pub const DESIGN_ITEM: &str = "WS3-02";

/// 单个波形桶的峰值（Q15 定点，避免浮点）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeakBucket {
    /// 该桶内最小样本（Q15）。
    pub min_q15: i16,
    /// 该桶内最大样本（Q15）。
    pub max_q15: i16,
}

/// 一条素材的波形峰值。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPeaks {
    /// 素材 id（内容寻址，WS3-01）。
    pub asset_id: String,
    /// 解码采样率。
    pub sample_rate: u32,
    /// 桶数量（调用方要求的值）。
    pub requested_buckets: u32,
    /// 峰值序列。
    pub buckets: Vec<PeakBucket>,
}

/// 波形提取器接口（B2 接真实实现；阶段 0 的 [`UnimplementedPeakExtractor`] 只会返回未实现错误）。
///
/// 定成 trait 是为了让测试可以注入假实现，而不必在阶段 0 就写死 ffmpeg 解码路径。
pub trait PeakExtractor {
    /// 提取 `asset_path` 的波形峰值，切成 `buckets` 个桶。
    ///
    /// # Errors
    /// 阶段 0 恒返回 [`MediaError::NotImplemented`]。
    fn extract_peaks(
        &self,
        asset_id: &str,
        asset_path: &Path,
        buckets: u32,
    ) -> Result<AudioPeaks, MediaError>;
}

/// 阶段 0 的占位实现：**明确失败**，绝不返回空波形冒充"没有声音"。
#[derive(Clone, Copy, Debug, Default)]
pub struct UnimplementedPeakExtractor;

impl PeakExtractor for UnimplementedPeakExtractor {
    fn extract_peaks(
        &self,
        asset_id: &str,
        asset_path: &Path,
        buckets: u32,
    ) -> Result<AudioPeaks, MediaError> {
        let _ = (asset_id, asset_path, buckets);
        Err(not_implemented())
    }
}

/// 便捷函数形式（等价于 [`UnimplementedPeakExtractor`]）。
///
/// **B2 阶段实现（WS3-02）**：届时本函数改为调用真实的 ffmpeg 解码管线。
///
/// # Errors
/// 阶段 0 恒返回 [`MediaError::NotImplemented`]。
pub fn extract_audio_peaks(
    asset_id: &str,
    asset_path: &Path,
    buckets: u32,
) -> Result<AudioPeaks, MediaError> {
    UnimplementedPeakExtractor.extract_peaks(asset_id, asset_path, buckets)
}

/// 构造统一的「未实现」错误。
#[must_use]
pub fn not_implemented() -> MediaError {
    MediaError::NotImplemented {
        feature: "音频波形峰值提取（waveform::extract_audio_peaks）",
        planned_stage: PLANNED_STAGE,
        design_item: DESIGN_ITEM,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_reports_not_implemented_instead_of_fake_data() {
        let result = extract_audio_peaks("asset-1", Path::new("D:/media/a.mp4"), 800);
        assert!(
            matches!(result, Err(MediaError::NotImplemented { .. })),
            "阶段 0 必须显式失败，不能返回空波形冒充『没有声音』"
        );
        if let Err(err) = result {
            assert!(err.to_string().contains("B2"));
        }
    }
}
