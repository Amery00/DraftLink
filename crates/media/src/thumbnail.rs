//! 缩略图 —— **阶段 0 未实现**（B2 阶段实现，设计条目 **WS3-02**，配套 WS3-03 边缘渲染播放器）。
//!
//! 为什么不糊一个占位图：缩略图是剪辑师判断"这段是什么"的主要依据。用单色图或首帧冒充
//! 会造成误删/误移动（数据事故的常见上游原因）。阶段 0 只提供签名 + 显式未实现错误。
//!
//! B2 落地路线：`ffmpeg -ss <t> -i <asset> -frames:v 1 -vf scale=... -f image2pipe -vcodec png`，
//! 输出 PNG 字节；请求位置用有理数微秒（零漂移），缓存键 `(asset_id, at, size, 投影版本)`。

use std::path::Path;

use draftlink_model::Rational;
use serde::{Deserialize, Serialize};

use crate::error::MediaError;

/// 计划实现阶段。
pub const PLANNED_STAGE: &str = "B2";

/// 对应设计条目。
pub const DESIGN_ITEM: &str = "WS3-02";

/// 缩略图请求。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThumbnailRequest {
    /// 素材 id（内容寻址，WS3-01）。
    pub asset_id: String,
    /// 取帧位置：素材内时间（有理数微秒，禁止浮点）。
    pub at: Rational,
    /// 目标宽。
    pub width: u32,
    /// 目标高。
    pub height: u32,
}

/// 缩略图结果（PNG 字节）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThumbnailImage {
    /// 实际宽。
    pub width: u32,
    /// 实际高。
    pub height: u32,
    /// PNG 编码字节。
    pub png_bytes: Vec<u8>,
}

/// 缩略图渲染器接口（B2 接真实实现）。
pub trait ThumbnailRenderer {
    /// 渲染一张缩略图。
    ///
    /// # Errors
    /// 阶段 0 恒返回 [`MediaError::NotImplemented`]。
    fn render(
        &self,
        request: &ThumbnailRequest,
        asset_path: &Path,
    ) -> Result<ThumbnailImage, MediaError>;
}

/// 阶段 0 的占位实现：**明确失败**，绝不返回占位图。
#[derive(Clone, Copy, Debug, Default)]
pub struct UnimplementedThumbnailRenderer;

impl ThumbnailRenderer for UnimplementedThumbnailRenderer {
    fn render(
        &self,
        request: &ThumbnailRequest,
        asset_path: &Path,
    ) -> Result<ThumbnailImage, MediaError> {
        let _ = (request, asset_path);
        Err(not_implemented())
    }
}

/// 便捷函数形式。
///
/// **B2 阶段实现（WS3-02）**：届时本函数改为调用 ffmpeg 抽帧。
///
/// # Errors
/// 阶段 0 恒返回 [`MediaError::NotImplemented`]。
pub fn render_thumbnail(
    request: &ThumbnailRequest,
    asset_path: &Path,
) -> Result<ThumbnailImage, MediaError> {
    UnimplementedThumbnailRenderer.render(request, asset_path)
}

/// 构造统一的「未实现」错误。
#[must_use]
pub fn not_implemented() -> MediaError {
    MediaError::NotImplemented {
        feature: "缩略图渲染（thumbnail::render_thumbnail）",
        planned_stage: PLANNED_STAGE,
        design_item: DESIGN_ITEM,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_reports_not_implemented_instead_of_placeholder_image() {
        let request = ThumbnailRequest {
            asset_id: "asset-1".to_string(),
            at: Rational::micros(1_500_000),
            width: 160,
            height: 90,
        };
        let result = render_thumbnail(&request, Path::new("D:/media/a.mp4"));
        assert!(
            matches!(result, Err(MediaError::NotImplemented { .. })),
            "阶段 0 必须显式失败，不能返回占位图（会造成误判素材内容）"
        );
    }
}
