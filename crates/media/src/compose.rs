//! **多轨合成**（WS3-03 的"合成"半边；`known-gaps.md` 的 **G-76 ②**，B2/IT11）。
//!
//! 输入是内核算出来的 [`FramePlan`]（这一时刻有哪些层、每层是哪份素材的哪一刻）
//! 与每层**解出来的像素**，输出是**一块画布**（`RGB24`）。这一层只做光栅运算，
//! 它**不认识** `Timeline`/`Clip`/op/CRDT —— 那些属于内核（[`crate::decode`] 同一个归属理由）。
//!
//! # 画序是**渲染器宣布的规则**，不是模型语义
//!
//! `crates/model/src/playback.rs` 的 [`FramePlan::layers`] 明确写着：层序是
//! "轨道 `index` 升序 → 轨道内派生顺序"，而**刻意不声明**"后面的盖住前面的"——
//! 那是渲染器的决定。本模块把这条决定**写在一处并配判据**：
//!
//! > **画序 = 层列表的顺序，从下往上画**（先画的在下），因此轨道 `index` 大的在上。
//!
//! 为什么必须显式写出来：内核给的只是"顺序确定且与到达顺序无关"，而"谁盖住谁"是用户
//! 看得见的语义。把它藏在某次遍历里，将来任何一次"顺手按 id 排一下"都会静默改变画面
//! （B-35/G-57 那一族：两处各写一遍）。
//!
//! # 三条设计决定
//!
//! 1. **画布初始是不透明的黑**（零填充）：没有任何层时输出的是一帧确定的黑，而
//!    "什么都没画"由 [`ComposeStats::layers_drawn`] 表达 —— **画面全黑**与**没有画东西**
//!    是两件事，都看得见。
//! 2. **缩放用整数盒式滤波**（面积平均，`(sum + count/2) / count`）：全整数、确定、
//!    与墙钟无关。上采样时源盒退化为 1 像素（即最近邻）—— 这是刻意的：预览要的是
//!    **确定且快**，"更好的重采样"属于代理/投影那条路（`-vf scale`）。
//! 3. **不透明度由调用方给出**（`0..=1000`，半像素上取整的整数混合）。**刻意不从
//!    `Clip.properties` 里读 `opacity`**：模型没有定义这个属性的类型/量纲/范围
//!    （它在 L5 与 sync 的判据里只是个任意字符串属性），从字符串里猜语义就是
//!    "静默统一"。这条缺口登记为 **G-77**。
//!
//! # 诚实边界（写给下一个改这里的人）
//!
//! - **上屏（GPU/窗口）没做**：本模块到"画布在手"为止，[`Canvas::copy_into`] 是"交给
//!   上屏那一跳"的接缝（内存拷贝）。因此能说的是"解码 + 合成进预算"，**不是**
//!   "屏幕上 60fps"（G-76 ⑤ 仍开）；
//! - **每层的矩形与不透明度"从哪来"还没有契约**（G-77）：今天 [`FrameComposer::compose_plan`]
//!   一律按**整幅、不透明**画 ⇒ 结果等于"最上面那一层"。多轨叠加的光栅能力（`ComposeLayer`
//!   的矩形与不透明度）已经有判据，但**没有**模型属性的映射；
//! - **色彩管理没做**：本模块按 `RGB24` 原样处理，不做色彩空间转换（工程级统一在
//!   代理生成时已经做过，见 [`crate::proxy_plan`]）。

use std::collections::BTreeMap;

use draftlink_model::{FrameLayer, FramePlan, LayerId};

use crate::decode::DecodedFrame;
use crate::error::MediaError;

/// 不透明（千分比）。
pub const OPAQUE_PERMILLE: u16 = 1000;

/// 一块 `RGB24` 画布。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Canvas {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

impl Canvas {
    /// 建一块**不透明的黑**画布。
    ///
    /// # Errors
    /// [`MediaError::InvalidMediaRequest`]：尺寸为 0 或字节数溢出。
    pub fn new(width: u32, height: u32) -> Result<Self, MediaError> {
        Self::filled(width, height, [0, 0, 0])
    }

    /// 建一块纯色画布。
    ///
    /// # Errors
    /// 同 [`Self::new`]。
    pub fn filled(width: u32, height: u32, color: [u8; 3]) -> Result<Self, MediaError> {
        let mut canvas = Self {
            width,
            height,
            rgb: vec![0u8; frame_bytes(width, height)?],
        };
        canvas.fill(color);
        Ok(canvas)
    }

    /// 宽。
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// 高。
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// 像素字节（**只读**：画布只经 [`compose_into`] 改，免得别处写出半个像素）。
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.rgb
    }

    /// 像素数。
    #[must_use]
    pub fn pixel_count(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    /// 整幅填充一个颜色。
    pub fn fill(&mut self, color: [u8; 3]) {
        for (index, byte) in self.rgb.iter_mut().enumerate() {
            *byte = *color.get(index % 3).unwrap_or(&0);
        }
    }

    /// **交给上屏的那一跳**：把画布整幅拷进调用方的缓冲（GPU/窗口前的最后一跳）。
    ///
    /// # Errors
    /// [`MediaError::InvalidMediaRequest`]：目标缓冲长度不等于画布字节数。
    pub fn copy_into(&self, out: &mut [u8]) -> Result<(), MediaError> {
        if out.len() != self.rgb.len() {
            return Err(MediaError::InvalidMediaRequest {
                detail: format!(
                    "上屏缓冲长度不对：画布 {}×{} 需要 {} 字节，收到 {}",
                    self.width,
                    self.height,
                    self.rgb.len(),
                    out.len()
                ),
            });
        }
        out.copy_from_slice(&self.rgb);
        Ok(())
    }
}

/// 画布上的矩形（`RGB24` 的目标区域）。坐标允许是负数（层可以有一部分在画布外）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    /// 左上角 x（画布坐标，可负）。
    pub x: i64,
    /// 左上角 y（画布坐标，可负）。
    pub y: i64,
    /// 宽（像素）。
    pub width: u32,
    /// 高（像素）。
    pub height: u32,
}

impl Rect {
    /// 构造。
    #[must_use]
    pub fn new(x: i64, y: i64, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// 整幅画布。
    #[must_use]
    pub fn full(width: u32, height: u32) -> Self {
        Self::new(0, 0, width, height)
    }

    /// 面积（像素数）。
    #[must_use]
    pub fn area(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    /// 与画布求交（半开区间 `[x, x+width)`）。完全在外或面积为 0 ⇒ `None`。
    #[must_use]
    pub fn intersection(&self, canvas_width: u32, canvas_height: u32) -> Option<PixelRect> {
        let x0 = i128::from(self.x).max(0);
        let y0 = i128::from(self.y).max(0);
        let x1 = (i128::from(self.x) + i128::from(self.width)).min(i128::from(canvas_width));
        let y1 = (i128::from(self.y) + i128::from(self.height)).min(i128::from(canvas_height));
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some(PixelRect {
            x0: i64::try_from(x0).unwrap_or(0),
            y0: i64::try_from(y0).unwrap_or(0),
            x1: i64::try_from(x1).unwrap_or(i64::MAX),
            y1: i64::try_from(y1).unwrap_or(i64::MAX),
        })
    }
}

/// 与画布相交之后的像素范围（半开区间，画布坐标）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    /// 起始 x（含）。
    pub x0: i64,
    /// 起始 y（含）。
    pub y0: i64,
    /// 结束 x（不含）。
    pub x1: i64,
    /// 结束 y（不含）。
    pub y1: i64,
}

impl PixelRect {
    /// 像素数。
    #[must_use]
    pub fn area(&self) -> u64 {
        let width = u64::try_from(self.x1.saturating_sub(self.x0)).unwrap_or(0);
        let height = u64::try_from(self.y1.saturating_sub(self.y0)).unwrap_or(0);
        width.saturating_mul(height)
    }
}

/// 一层要画什么：源像素 + 目标矩形 + 不透明度。
///
/// 源尺寸与目标尺寸**不必相同**（预览尺寸常常小于解码尺寸）⇒ 走整数盒式滤波缩放。
#[derive(Clone, Copy, Debug)]
pub struct ComposeLayer<'a> {
    /// `RGB24` 源像素（长度必须恰好 `source_width × source_height × 3`）。
    pub rgb: &'a [u8],
    /// 源宽。
    pub source_width: u32,
    /// 源高。
    pub source_height: u32,
    /// 画到哪儿。
    pub dest: Rect,
    /// 不透明度（千分比，`0..=1000`；`1000` = 直接覆盖）。
    pub opacity_permille: u16,
}

impl<'a> ComposeLayer<'a> {
    /// 不透明的一层。
    #[must_use]
    pub fn opaque(rgb: &'a [u8], source_width: u32, source_height: u32, dest: Rect) -> Self {
        Self {
            rgb,
            source_width,
            source_height,
            dest,
            opacity_permille: OPAQUE_PERMILLE,
        }
    }

    /// 带不透明度的一层。
    #[must_use]
    pub fn with_opacity(
        rgb: &'a [u8],
        source_width: u32,
        source_height: u32,
        dest: Rect,
        opacity_permille: u16,
    ) -> Self {
        Self {
            rgb,
            source_width,
            source_height,
            dest,
            opacity_permille,
        }
    }

    /// 从解出来的一帧取源像素。
    #[must_use]
    pub fn from_frame(frame: &'a DecodedFrame, dest: Rect, opacity_permille: u16) -> Self {
        Self::with_opacity(
            &frame.rgb,
            frame.width(),
            frame.height(),
            dest,
            opacity_permille,
        )
    }
}

/// 合成的会计口径（**判据就建立在这些数上**，不是建立在"看起来对"上）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ComposeStats {
    /// 交进来的层数。
    pub layers: u64,
    /// 至少写进一个像素的层数。
    pub layers_drawn: u64,
    /// 一个像素都没写进去的层数（全在画布外，或高/宽为 0）。
    pub layers_skipped: u64,
    /// 写过的像素总数（同一像素被覆盖多次就计多次）。
    pub pixels_drawn: u64,
    /// 写过的字节数（恒等于 `pixels_drawn × 3`）。
    pub bytes_written: u64,
    /// 画布面积（像素）。
    pub canvas_pixels: u64,
    /// 走了"源盒 > 1 像素"的目标像素数 —— **缩放真的发生过**的证据。
    pub resampled_pixels: u64,
}

impl ComposeStats {
    /// 覆盖率（千分比）：写过的像素数 ÷ 画布面积（可超过 1000‰ —— 那是"被覆盖多次"）。
    #[must_use]
    pub fn coverage_permille(&self) -> u64 {
        if self.canvas_pixels == 0 {
            return 0;
        }
        self.pixels_drawn.saturating_mul(1000) / self.canvas_pixels
    }
}

/// 把若干层**按给定顺序**（从下往上）画到画布上。
///
/// 画序语义见模块文档：**后面的盖住前面的**。
///
/// # Errors
/// - [`MediaError::InvalidMediaRequest`]：某层的不透明度 > 1000、或源像素长度不等于
///   `宽 × 高 × 3`（**显式失败**，绝不"差不多画一下"）。
pub fn compose_into(
    canvas: &mut Canvas,
    layers: &[ComposeLayer<'_>],
) -> Result<ComposeStats, MediaError> {
    compose_into_with(canvas, layers, true)
}

/// [`compose_into`] 的实现，`allow_row_copy` 是**判据用的证伪开关**：
/// 关掉它就走通用的逐像素路径，于是"两条路径必须逐字节相同"这条判据判得出来。
///
/// # Errors
/// 同 [`compose_into`]。
fn compose_into_with(
    canvas: &mut Canvas,
    layers: &[ComposeLayer<'_>],
    allow_row_copy: bool,
) -> Result<ComposeStats, MediaError> {
    let mut stats = ComposeStats {
        layers: u64::try_from(layers.len()).unwrap_or(u64::MAX),
        canvas_pixels: canvas.pixel_count(),
        ..ComposeStats::default()
    };
    for layer in layers {
        draw_layer(canvas, layer, &mut stats, allow_row_copy)?;
    }
    Ok(stats)
}

/// 一次到位的便捷入口（判据与小工具用）。
///
/// # Errors
/// 同 [`compose_into`]（另外建画布本身也可能失败）。
pub fn compose(
    width: u32,
    height: u32,
    layers: &[ComposeLayer<'_>],
) -> Result<(Canvas, ComposeStats), MediaError> {
    let mut canvas = Canvas::new(width, height)?;
    let stats = compose_into(&mut canvas, layers)?;
    Ok((canvas, stats))
}

/// 画一层。
fn draw_layer(
    canvas: &mut Canvas,
    layer: &ComposeLayer<'_>,
    stats: &mut ComposeStats,
    allow_row_copy: bool,
) -> Result<(), MediaError> {
    if layer.opacity_permille > OPAQUE_PERMILLE {
        return Err(MediaError::InvalidMediaRequest {
            detail: format!(
                "不透明度必须落在 0..={OPAQUE_PERMILLE} 千分比，收到 {}",
                layer.opacity_permille
            ),
        });
    }
    let source_width = u64::from(layer.source_width);
    let source_height = u64::from(layer.source_height);
    let expected = source_width
        .checked_mul(source_height)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(|| MediaError::InvalidMediaRequest {
            detail: format!(
                "源尺寸过大：{}×{} 的 RGB24 字节数溢出",
                layer.source_width, layer.source_height
            ),
        })?;
    if u64::try_from(layer.rgb.len()).unwrap_or(u64::MAX) != expected {
        return Err(MediaError::InvalidMediaRequest {
            detail: format!(
                "源像素长度不对：{}×{} 的 RGB24 需要 {expected} 字节，收到 {}",
                layer.source_width,
                layer.source_height,
                layer.rgb.len()
            ),
        });
    }
    let dest_width = u64::from(layer.dest.width);
    let dest_height = u64::from(layer.dest.height);
    if dest_width == 0 || dest_height == 0 {
        stats.layers_skipped = stats.layers_skipped.saturating_add(1);
        return Ok(());
    }
    let Some(overlap) = layer.dest.intersection(canvas.width, canvas.height) else {
        stats.layers_skipped = stats.layers_skipped.saturating_add(1);
        return Ok(());
    };
    let alpha = u64::from(layer.opacity_permille);
    let canvas_width = u64::from(canvas.width);
    let mut written = 0u64;
    let mut resampled = 0u64;

    // **1:1 且不透明** ⇒ 逐行整段拷贝（这是真实播放里最常见的那一档：代理/预览尺寸
    // 恰好等于画布尺寸）。它不是"另一套算法"：同样的裁剪、同样的字节，只是把
    // 每行 640 次逐像素写入换成一次 `copy_from_slice` —— 而且**有判据**钉住
    // "两条路径逐字节相同"（`allow_row_copy = false` 就是那条判据的开关）。
    if allow_row_copy
        && alpha == u64::from(OPAQUE_PERMILLE)
        && source_width == dest_width
        && source_height == dest_height
    {
        return draw_layer_one_to_one(canvas, layer, overlap, stats);
    }

    for dest_y in overlap.y0..overlap.y1 {
        // 目标像素在**矩形内**的下标（裁剪只决定画哪些目标像素，不改变映射）。
        let rect_y = u64::try_from(dest_y - layer.dest.y).unwrap_or(0);
        let (source_y0, source_y1) = source_range(rect_y, dest_height, source_height);
        for dest_x in overlap.x0..overlap.x1 {
            let rect_x = u64::try_from(dest_x - layer.dest.x).unwrap_or(0);
            let (source_x0, source_x1) = source_range(rect_x, dest_width, source_width);
            let box_pixels = (source_x1 - source_x0).saturating_mul(source_y1 - source_y0);
            if box_pixels > 1 {
                resampled = resampled.saturating_add(1);
            }
            let sum = box_sum(
                layer.rgb,
                source_width,
                source_x0,
                source_x1,
                source_y0,
                source_y1,
            );
            let count = box_pixels.max(1);
            let canvas_base = ((u64::try_from(dest_y).unwrap_or(0) * canvas_width
                + u64::try_from(dest_x).unwrap_or(0))
                * 3) as usize;
            let Some(target) = canvas
                .rgb
                .get_mut(canvas_base..canvas_base.saturating_add(3))
            else {
                return Err(MediaError::InvalidMediaRequest {
                    detail: format!("画布坐标越界：({dest_x}, {dest_y})"),
                });
            };
            for (channel, value) in target.iter_mut().enumerate() {
                let source = average(sum, channel, count);
                *value = blend(source, *value, alpha);
            }
            written = written.saturating_add(1);
        }
    }
    if written == 0 {
        stats.layers_skipped = stats.layers_skipped.saturating_add(1);
    } else {
        stats.layers_drawn = stats.layers_drawn.saturating_add(1);
        stats.pixels_drawn = stats.pixels_drawn.saturating_add(written);
        stats.bytes_written = stats
            .bytes_written
            .saturating_add(written.saturating_mul(3));
        stats.resampled_pixels = stats.resampled_pixels.saturating_add(resampled);
    }
    Ok(())
}

/// **1:1 不透明**的整行拷贝路径（与逐像素路径逐字节等价，有判据）。
fn draw_layer_one_to_one(
    canvas: &mut Canvas,
    layer: &ComposeLayer<'_>,
    overlap: PixelRect,
    stats: &mut ComposeStats,
) -> Result<(), MediaError> {
    let source_width = u64::from(layer.source_width);
    let canvas_width = u64::from(canvas.width);
    let row_pixels = u64::try_from(overlap.x1.saturating_sub(overlap.x0)).unwrap_or(0);
    let row_bytes = row_pixels.saturating_mul(3);
    let mut written = 0u64;
    for dest_y in overlap.y0..overlap.y1 {
        // 1:1 ⇒ 目标行与源行是同一行，列也是同一列（裁剪只改区间的两端）。
        let source_y = u64::try_from(dest_y - layer.dest.y).unwrap_or(0);
        let source_x = u64::try_from(overlap.x0 - layer.dest.x).unwrap_or(0);
        let source_base = ((source_y
            .saturating_mul(source_width)
            .saturating_add(source_x))
            * 3) as usize;
        let canvas_base = ((u64::try_from(dest_y).unwrap_or(0) * canvas_width
            + u64::try_from(overlap.x0).unwrap_or(0))
            * 3) as usize;
        let length = usize::try_from(row_bytes).unwrap_or(0);
        let (Some(source), Some(target)) = (
            layer
                .rgb
                .get(source_base..source_base.saturating_add(length)),
            canvas
                .rgb
                .get_mut(canvas_base..canvas_base.saturating_add(length)),
        ) else {
            return Err(MediaError::InvalidMediaRequest {
                detail: format!(
                    "1:1 拷贝越界：源 {source_base}+{length} / 目标 {canvas_base}+{length}"
                ),
            });
        };
        target.copy_from_slice(source);
        written = written.saturating_add(row_pixels);
    }
    if written == 0 {
        stats.layers_skipped = stats.layers_skipped.saturating_add(1);
    } else {
        stats.layers_drawn = stats.layers_drawn.saturating_add(1);
        stats.pixels_drawn = stats.pixels_drawn.saturating_add(written);
        stats.bytes_written = stats
            .bytes_written
            .saturating_add(written.saturating_mul(3));
    }
    Ok(())
}

/// 目标下标 `index`（0..dest_len）对应的**源盒** `[start, end)`（整数、至少 1 像素）。
///
/// `start = floor(index × source / dest)`、`end = ceil((index+1) × source / dest)`
/// —— 面积平均的经典口径，全整数、无浮点。
fn source_range(index: u64, dest_len: u64, source_len: u64) -> (u64, u64) {
    let start = index.saturating_mul(source_len) / dest_len;
    let end = (index.saturating_add(1))
        .saturating_mul(source_len)
        .saturating_add(dest_len.saturating_sub(1))
        / dest_len;
    let end = end.max(start.saturating_add(1)).min(source_len.max(1));
    (start.min(source_len.saturating_sub(1)), end)
}

/// 源盒内三个通道的和。
fn box_sum(
    rgb: &[u8],
    source_width: u64,
    source_x0: u64,
    source_x1: u64,
    source_y0: u64,
    source_y1: u64,
) -> [u64; 3] {
    let mut sum = [0u64; 3];
    for source_y in source_y0..source_y1 {
        let row_start = source_y
            .saturating_mul(source_width)
            .saturating_add(source_x0);
        let row_end = source_y
            .saturating_mul(source_width)
            .saturating_add(source_x1);
        for pixel in row_start..row_end {
            let base = pixel.saturating_mul(3);
            let end = base.saturating_add(3);
            let Some(triple) = rgb.get(base as usize..(end as usize).min(rgb.len())) else {
                continue;
            };
            for (channel, value) in triple.iter().enumerate() {
                if let Some(slot) = sum.get_mut(channel) {
                    *slot = slot.saturating_add(u64::from(*value));
                }
            }
        }
    }
    sum
}

/// 盒式平均（半像素上取整）：`(sum + count/2) / count`。
fn average(sum: [u64; 3], channel: usize, count: u64) -> u8 {
    let total = sum.get(channel).copied().unwrap_or(0);
    let rounded = total.saturating_add(count / 2) / count.max(1);
    u8::try_from(rounded.min(255)).unwrap_or(255)
}

/// 整数混合（半像素上取整）：`(src × a + dst × (1000-a) + 500) / 1000`。
///
/// `a == 1000` 时**必须**逐字节等于源像素（有判据）—— 因此这里不做捷径，
/// 免得"不透明的层"与"直接拷贝"两条路悄悄分叉。
fn blend(source: u8, dest: u8, alpha_permille: u64) -> u8 {
    let source = u64::from(source);
    let dest = u64::from(dest);
    let value = source
        .saturating_mul(alpha_permille)
        .saturating_add(dest.saturating_mul(OPAQUE_PERMILLE as u64 - alpha_permille))
        .saturating_add(OPAQUE_PERMILLE as u64 / 2)
        / OPAQUE_PERMILLE as u64;
    u8::try_from(value.min(255)).unwrap_or(255)
}

/// 按播放计划合成的渲染器（把"计划 + 每层的像素"变成"一块画布"）。
///
/// # 画序规则（本渲染器宣布，且只有这一处）
///
/// 按 [`FramePlan::layers`] 的**顺序**从下往上画（列表靠后的盖住靠前的）；
/// 内核保证这个顺序是"轨道 `index` 升序"⇒ **轨道 index 大的在上**。
///
/// # 本轮的限制（登记为 G-77，不许被读成"已经支持变换"）
///
/// **每一层都按整幅画布、完全不透明**画：模型还没有定义"每层的矩形/不透明度从哪来"
/// （`Clip.properties` 里的 `opacity` 是个没有类型/量纲约定的字符串属性，从它猜语义
/// 就是静默统一）。多轨叠加的光栅能力在 [`ComposeLayer`] 上已经有判据，
/// 缺的只是**属性 → 矩形/不透明度**那一步契约。
pub struct FrameComposer {
    canvas: Canvas,
    stats: ComposeStats,
}

impl std::fmt::Debug for FrameComposer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameComposer")
            .field("canvas", &(self.canvas.width, self.canvas.height))
            .field("stats", &self.stats)
            .finish()
    }
}

impl FrameComposer {
    /// 建一个渲染器（画布尺寸通常取工程/预览尺寸）。
    ///
    /// # Errors
    /// [`MediaError::InvalidMediaRequest`]：尺寸为 0 或字节数溢出。
    pub fn new(width: u32, height: u32) -> Result<Self, MediaError> {
        Ok(Self {
            canvas: Canvas::new(width, height)?,
            stats: ComposeStats::default(),
        })
    }

    /// 画布（只读）。
    #[must_use]
    pub fn canvas(&self) -> &Canvas {
        &self.canvas
    }

    /// 最近一次合成的会计。
    #[must_use]
    pub fn stats(&self) -> ComposeStats {
        self.stats
    }

    /// 按计划合成一帧。
    ///
    /// `frame_of` 给出每层解出来的像素（播放器在这一步之前已经确保它们在手 ——
    /// 顺序与提前量见 [`crate::decode::LayerDecoder`] 与 [`crate::resident`]）。
    ///
    /// # Errors
    /// - [`MediaError::LayerFrameMissing`]：某一层**没有**像素可画 —— 显式失败，
    ///   绝不"少画一层"（用户会看到一层凭空消失而没有任何解释，§1.2）；
    /// - 同 [`compose_into`]。
    pub fn compose_plan<'f>(
        &mut self,
        plan: &FramePlan,
        frame_of: &impl Fn(&FrameLayer) -> Option<&'f DecodedFrame>,
    ) -> Result<ComposeStats, MediaError> {
        let full = Rect::full(self.canvas.width, self.canvas.height);
        let mut layers: Vec<ComposeLayer<'_>> = Vec::with_capacity(plan.layers.len());
        for layer in &plan.layers {
            let Some(frame) = frame_of(layer) else {
                return Err(MediaError::LayerFrameMissing {
                    track_id: layer.id.track_id.clone(),
                    clip_id: layer.id.clip_id.clone(),
                });
            };
            layers.push(ComposeLayer::from_frame(frame, full, OPAQUE_PERMILLE));
        }
        let stats = compose_into(&mut self.canvas, &layers)?;
        self.stats = stats;
        Ok(stats)
    }
}

/// 判据与小工具常用的"按层身份查像素"表。
pub type FramesByLayer = BTreeMap<LayerId, DecodedFrame>;

/// 画布的字节数（`宽 × 高 × 3`）。
///
/// # Errors
/// [`MediaError::InvalidMediaRequest`]：尺寸为 0 或字节数溢出。
pub fn frame_bytes(width: u32, height: u32) -> Result<usize, MediaError> {
    if width == 0 || height == 0 {
        return Err(MediaError::InvalidMediaRequest {
            detail: format!("画布尺寸必须是正整数，收到 {width}×{height}"),
        });
    }
    u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(3))
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or_else(|| MediaError::InvalidMediaRequest {
            detail: format!("画布尺寸过大：{width}×{height} 的 RGB24 字节数溢出"),
        })
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::decode::{FrameKey, ResolveVia};
    use draftlink_model::{DerivedSpan, Rational};

    /// 纯色源（`RGB24`）。
    fn solid(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
        let mut rgb = Vec::new();
        for _ in 0..(width as usize * height as usize) {
            rgb.extend_from_slice(&color);
        }
        rgb
    }

    /// 由像素值表构造（`values[y][x] = 灰阶`）。
    fn gray(values: &[&[u8]]) -> Vec<u8> {
        let mut rgb = Vec::new();
        for row in values {
            for value in row.iter() {
                rgb.extend_from_slice(&[*value, *value, *value]);
            }
        }
        rgb
    }

    fn decoded(width: u32, height: u32, rgb: Vec<u8>) -> DecodedFrame {
        DecodedFrame {
            key: FrameKey {
                asset_id: "asset-1".to_string(),
                source_micros: 0,
                width,
                height,
            },
            source_micros: 0,
            frame_index: 0,
            frame_start_micros: 0,
            rgb,
            via: ResolveVia::Original,
        }
    }

    fn layer_for(asset_id: &str, track: &str, clip: &str) -> FrameLayer {
        FrameLayer {
            id: LayerId {
                track_id: track.to_string(),
                clip_id: clip.to_string(),
            },
            asset_id: asset_id.to_string(),
            span: DerivedSpan {
                start: Rational::ZERO,
                duration: Rational::micros(1_000_000),
                revision: 0,
            },
            source_time: Rational::ZERO,
            source_in: Rational::ZERO,
        }
    }

    /// 一层铺满画布、完全不透明 ⇒ 画布**逐字节等于**源像素。
    #[test]
    fn an_opaque_full_canvas_layer_is_a_byte_exact_copy() {
        let source = gray(&[&[10, 20], &[30, 40]]);
        let (canvas, stats) = compose(
            2,
            2,
            &[ComposeLayer::opaque(&source, 2, 2, Rect::full(2, 2))],
        )
        .expect("合成");
        assert_eq!(
            canvas.pixels(),
            source.as_slice(),
            "1:1 不透明必须是逐字节拷贝"
        );
        assert_eq!(stats.layers, 1);
        assert_eq!(stats.layers_drawn, 1);
        assert_eq!(stats.layers_skipped, 0);
        assert_eq!(stats.pixels_drawn, 4);
        assert_eq!(stats.bytes_written, 12);
        assert_eq!(stats.resampled_pixels, 0, "1:1 不是缩放");
        assert_eq!(stats.coverage_permille(), 1000);
    }

    /// **画序**：后面的盖住前面的（同矩形、都不透明）。
    #[test]
    fn later_layers_cover_earlier_ones() {
        let bottom = solid(1, 1, [1, 2, 3]);
        let top = solid(1, 1, [200, 201, 202]);
        let (canvas, stats) = compose(
            1,
            1,
            &[
                ComposeLayer::opaque(&bottom, 1, 1, Rect::full(1, 1)),
                ComposeLayer::opaque(&top, 1, 1, Rect::full(1, 1)),
            ],
        )
        .expect("合成");
        assert_eq!(canvas.pixels(), top.as_slice(), "后画的必须在上面");
        assert_eq!(stats.layers_drawn, 2);
        assert_eq!(stats.pixels_drawn, 2, "同一个像素被画了两次（会计如实）");
        assert_eq!(stats.coverage_permille(), 2000, "覆盖两次 ⇒ 2000‰");
    }

    /// 上层不铺满 ⇒ **下层在没被盖住的地方可见**（多轨叠加的经典判据）。
    #[test]
    fn the_lower_layer_shows_where_the_upper_does_not_cover() {
        let bottom = solid(2, 2, [10, 10, 10]);
        let top = solid(1, 1, [250, 0, 0]);
        let (canvas, stats) = compose(
            2,
            2,
            &[
                ComposeLayer::opaque(&bottom, 2, 2, Rect::full(2, 2)),
                ComposeLayer::opaque(&top, 1, 1, Rect::new(1, 1, 1, 1)),
            ],
        )
        .expect("合成");
        let pixels = canvas.pixels();
        // 左上三个像素仍是下层，右下角是上层。
        assert_eq!(pixels.get(0..3), Some([10u8, 10, 10].as_slice()));
        assert_eq!(pixels.get(3..6), Some([10u8, 10, 10].as_slice()));
        assert_eq!(pixels.get(6..9), Some([10u8, 10, 10].as_slice()));
        assert_eq!(pixels.get(9..12), Some([250u8, 0, 0].as_slice()));
        assert_eq!(stats.layers_drawn, 2);
        assert_eq!(stats.pixels_drawn, 4 + 1);
        assert_eq!(stats.coverage_permille(), 1250);
    }

    /// **盒式缩放**：2×2 → 1×1 是四个像素的平均（半像素上取整）。
    #[test]
    fn downscaling_averages_the_source_box_with_half_up_rounding() {
        // 10 + 20 + 30 + 40 = 100 ⇒ 平均 25。
        let source = gray(&[&[10, 20], &[30, 40]]);
        let (canvas, stats) = compose(
            1,
            1,
            &[ComposeLayer::opaque(&source, 2, 2, Rect::new(0, 0, 1, 1))],
        )
        .expect("合成");
        assert_eq!(canvas.pixels(), gray(&[&[25]]).as_slice());
        assert_eq!(stats.resampled_pixels, 1, "这一像素确实是缩放出来的");

        // 半像素上取整：1+2 = 3 ⇒ 3/2 = 1.5 ⇒ 2。
        let source = gray(&[&[1, 2]]);
        let (canvas, _) = compose(
            1,
            1,
            &[ComposeLayer::opaque(&source, 2, 1, Rect::new(0, 0, 1, 1))],
        )
        .expect("合成");
        assert_eq!(
            canvas.pixels(),
            gray(&[&[2]]).as_slice(),
            "半像素必须上取整"
        );
    }

    /// 横向缩放：4×1 → 2×1 的源盒是 `[0,1]` 与 `[2,3]`。
    #[test]
    fn horizontal_downscale_uses_exact_source_boxes() {
        let source = gray(&[&[1, 2, 3, 4]]);
        let (canvas, _) = compose(
            2,
            1,
            &[ComposeLayer::opaque(&source, 4, 1, Rect::new(0, 0, 2, 1))],
        )
        .expect("合成");
        // 盒 [1,2] ⇒ (1+2+1)/2 = 2；盒 [3,4] ⇒ (3+4+1)/2 = 4。
        assert_eq!(canvas.pixels(), gray(&[&[2, 4]]).as_slice());
    }

    /// 放大：纯色源在任何目标尺寸下都还是那个颜色（**与缩放比例无关**）。
    #[test]
    fn upscaling_a_solid_color_keeps_exactly_that_color() {
        for (width, height) in [(1u32, 1u32), (3, 5), (16, 9)] {
            let source = solid(1, 1, [7, 128, 254]);
            let (canvas, stats) = compose(
                width,
                height,
                &[ComposeLayer::opaque(
                    &source,
                    1,
                    1,
                    Rect::full(width, height),
                )],
            )
            .expect("合成");
            let expected = solid(width, height, [7, 128, 254]);
            assert_eq!(canvas.pixels(), expected.as_slice(), "{width}×{height}");
            assert_eq!(stats.pixels_drawn, u64::from(width) * u64::from(height));
        }
    }

    /// 不透明度：1000 = 覆盖、0 = 不变、500 = 手算的混合值。
    #[test]
    fn opacity_blends_with_half_up_rounding_and_the_extremes_are_exact() {
        let bottom = solid(1, 1, [100, 100, 100]);
        // 不透明 ⇒ 逐字节等于上层。
        let (canvas, _) = compose(
            1,
            1,
            &[
                ComposeLayer::opaque(&bottom, 1, 1, Rect::full(1, 1)),
                ComposeLayer::with_opacity(
                    &solid(1, 1, [200, 0, 50]),
                    1,
                    1,
                    Rect::full(1, 1),
                    1000,
                ),
            ],
        )
        .expect("合成");
        assert_eq!(canvas.pixels(), solid(1, 1, [200, 0, 50]).as_slice());

        // 全透明 ⇒ 画布**一个字节都不变**（但仍然写了：会计上是 pixels_drawn 2）。
        let (canvas, stats) = compose(
            1,
            1,
            &[
                ComposeLayer::opaque(&bottom, 1, 1, Rect::full(1, 1)),
                ComposeLayer::with_opacity(&solid(1, 1, [200, 0, 50]), 1, 1, Rect::full(1, 1), 0),
            ],
        )
        .expect("合成");
        assert_eq!(canvas.pixels(), bottom.as_slice(), "全透明不该改变画布");
        assert_eq!(stats.layers_drawn, 2, "全透明层也画了（写回原值）");
        assert_eq!(stats.pixels_drawn, 2);

        // 500‰：源 200、底 100 ⇒ (200×500 + 100×500 + 500)/1000 = 150。
        let (canvas, _) = compose(
            1,
            1,
            &[
                ComposeLayer::opaque(&bottom, 1, 1, Rect::full(1, 1)),
                ComposeLayer::with_opacity(
                    &solid(1, 1, [200, 200, 200]),
                    1,
                    1,
                    Rect::full(1, 1),
                    500,
                ),
            ],
        )
        .expect("合成");
        assert_eq!(canvas.pixels(), gray(&[&[150]]).as_slice());
        // 250‰：源 200、底 100 ⇒ (50000 + 75000 + 500)/1000 = 125（半像素上取整到 126？手算：
        // 200×250 = 50000，100×750 = 75000，和 125000 + 500 = 125500 ⇒ ÷1000 = 125）。
        let (canvas, _) = compose(
            1,
            1,
            &[
                ComposeLayer::opaque(&bottom, 1, 1, Rect::full(1, 1)),
                ComposeLayer::with_opacity(
                    &solid(1, 1, [200, 200, 200]),
                    1,
                    1,
                    Rect::full(1, 1),
                    250,
                ),
            ],
        )
        .expect("合成");
        assert_eq!(canvas.pixels(), gray(&[&[125]]).as_slice());
    }

    /// 越界与退化输入：负坐标、部分越界、全在外、零面积、非法长度、非法不透明度。
    #[test]
    fn out_of_canvas_rects_are_clipped_and_bad_input_is_explicit() {
        let source = gray(&[&[1, 2], &[3, 4]]);
        // 负坐标：只有右下那一块落在画布上（2×2 的源画到 (-1,-1)）。
        let (canvas, stats) = compose(
            3,
            3,
            &[ComposeLayer::opaque(&source, 2, 2, Rect::new(-1, -1, 2, 2))],
        )
        .expect("合成");
        assert_eq!(stats.pixels_drawn, 1, "只有一个像素落在画布上");
        assert_eq!(stats.layers_drawn, 1);
        // 只有**一个**像素不是黑：目标 (0,0)（矩形里相对 (1,1) 的那一格 ⇒ 源像素 4）。
        let changed: Vec<usize> = canvas
            .pixels()
            .chunks_exact(3)
            .enumerate()
            .filter(|(_, pixel)| *pixel != [0u8, 0, 0])
            .map(|(index, _)| index)
            .collect();
        assert_eq!(changed, vec![0], "被裁掉之后只有左上角那一个像素被画过");
        assert_eq!(canvas.pixels().get(0..3), Some([4u8, 4, 4].as_slice()));
        // 画布其余部分仍是**确定的黑**（没有层画到那里）。
        assert_eq!(canvas.pixels().get(3..6), Some([0u8, 0, 0].as_slice()));

        // 完全在画布外 ⇒ 一个像素都不画，而且**被记下来**。
        let (canvas, stats) = compose(
            2,
            2,
            &[ComposeLayer::opaque(&source, 2, 2, Rect::new(5, 5, 2, 2))],
        )
        .expect("合成");
        assert_eq!(stats.layers_drawn, 0);
        assert_eq!(stats.layers_skipped, 1);
        assert_eq!(stats.pixels_drawn, 0);
        assert_eq!(canvas.pixels(), solid(2, 2, [0, 0, 0]).as_slice());

        // 零面积 ⇒ 跳过（不是错误）。
        let (_, stats) = compose(
            2,
            2,
            &[ComposeLayer::opaque(&source, 2, 2, Rect::new(0, 0, 0, 2))],
        )
        .expect("合成");
        assert_eq!(stats.layers_skipped, 1);

        // 极端坐标不许溢出（i64::MAX 的矩形）。
        let (_, stats) = compose(
            2,
            2,
            &[ComposeLayer::opaque(
                &source,
                2,
                2,
                Rect::new(i64::MAX - 1, i64::MAX - 1, u32::MAX, u32::MAX),
            )],
        )
        .expect("合成");
        assert_eq!(stats.pixels_drawn, 0, "极端坐标下不许画出任何像素");

        // 源长度不对 ⇒ 显式失败（不许"差不多画一下"）。
        let err = compose(
            2,
            2,
            &[ComposeLayer::opaque(&source, 3, 3, Rect::full(2, 2))],
        )
        .expect_err("源长度不对必须报错");
        assert!(
            matches!(err, MediaError::InvalidMediaRequest { .. }),
            "{err:?}"
        );

        // 不透明度越界 ⇒ 显式失败。
        let err = compose(
            2,
            2,
            &[ComposeLayer::with_opacity(
                &source,
                2,
                2,
                Rect::full(2, 2),
                1001,
            )],
        )
        .expect_err("不透明度越界必须报错");
        assert!(
            matches!(err, MediaError::InvalidMediaRequest { .. }),
            "{err:?}"
        );

        // 画布尺寸为 0 ⇒ 显式失败。
        assert!(matches!(
            Canvas::new(0, 4),
            Err(MediaError::InvalidMediaRequest { .. })
        ));
    }

    /// 交出去的画布可以整幅拷进上屏缓冲；长度不对 ⇒ 显式失败。
    #[test]
    fn the_canvas_can_be_handed_to_presentation_only_at_the_right_size() {
        let (canvas, _) = compose(2, 2, &[]).expect("空合成");
        let mut out = vec![9u8; 12];
        canvas.copy_into(&mut out).expect("上屏拷贝");
        assert_eq!(out, canvas.pixels(), "上屏缓冲必须与画布逐字节相同");
        let err = canvas
            .copy_into(&mut out[..11])
            .expect_err("长度不对必须报错");
        assert!(
            matches!(err, MediaError::InvalidMediaRequest { .. }),
            "{err:?}"
        );
    }

    /// 没有层 ⇒ 一帧**确定的黑**（而不是未初始化内存），且会计如实。
    #[test]
    fn an_empty_plan_paints_a_deterministic_black_frame() {
        let (canvas, stats) = compose(3, 2, &[]).expect("空合成");
        assert_eq!(canvas.pixels(), solid(3, 2, [0, 0, 0]).as_slice());
        assert_eq!(stats.layers, 0);
        assert_eq!(stats.layers_drawn, 0);
        assert_eq!(stats.coverage_permille(), 0);
    }

    /// 渲染器：按计划从下往上画 ⇒ **轨道 index 大的在上面**（内核层序即画序）。
    #[test]
    fn the_composer_paints_the_plan_from_bottom_to_top() {
        let mut composer = FrameComposer::new(1, 1).expect("渲染器");
        let plan = FramePlan {
            at: Rational::ZERO,
            layers: vec![
                layer_for("asset-low", "t0", "c-low"),
                layer_for("asset-high", "t1", "c-high"),
            ],
            examined: 2,
            degraded: 0,
        };
        let low = decoded(1, 1, solid(1, 1, [1, 1, 1]));
        let high = decoded(1, 1, solid(1, 1, [2, 2, 2]));
        let frames: FramesByLayer = [
            (plan.layers[0].id.clone(), low),
            (plan.layers[1].id.clone(), high),
        ]
        .into_iter()
        .collect();
        let stats = composer
            .compose_plan(&plan, &|layer| frames.get(&layer.id))
            .expect("合成计划");
        assert_eq!(stats.layers_drawn, 2);
        assert_eq!(
            composer.canvas().pixels(),
            solid(1, 1, [2, 2, 2]).as_slice(),
            "列表靠后的层（轨道 index 大）必须在上面"
        );
    }

    /// 少一层像素 ⇒ **显式失败**（绝不"少画一层"）。
    #[test]
    fn a_missing_layer_frame_is_an_explicit_error() {
        let mut composer = FrameComposer::new(1, 1).expect("渲染器");
        let plan = FramePlan {
            at: Rational::ZERO,
            layers: vec![layer_for("asset-1", "t0", "c1")],
            examined: 1,
            degraded: 0,
        };
        let frames: FramesByLayer = FramesByLayer::new();
        let err = composer
            .compose_plan(&plan, &|layer| frames.get(&layer.id))
            .expect_err("少了像素必须报错");
        assert!(
            matches!(err, MediaError::LayerFrameMissing { .. }),
            "{err:?}"
        );
        let text = err.to_string();
        assert!(text.contains("t0") && text.contains("c1"), "{text}");
    }

    /// **两条路径必须逐字节相同**：1:1 不透明的"整行拷贝"与通用逐像素路径。
    ///
    /// 这条判据存在的理由：快路径是被 L4 的墙钟逼出来的（逐像素在 debug 下每帧 100 ms），
    /// 而"优化"最容易变成"另一套语义"。`compose_into_with(.., false)` 是它的证伪开关。
    #[test]
    fn the_row_copy_path_and_the_per_pixel_path_agree_byte_for_byte() {
        let source = gray(&[&[1, 2], &[4, 5]]);
        let single = gray(&[&[9]]);
        let cases: Vec<(u32, u32, Vec<ComposeLayer<'_>>)> = vec![
            // 整幅 1:1。
            (
                2,
                2,
                vec![ComposeLayer::opaque(&source, 2, 2, Rect::full(2, 2))],
            ),
            // 1:1 但只占画布一角。
            (
                3,
                3,
                vec![ComposeLayer::opaque(&source, 2, 2, Rect::new(1, 1, 2, 2))],
            ),
            // 1:1 且部分越界（负坐标）。
            (
                2,
                2,
                vec![ComposeLayer::opaque(&source, 2, 2, Rect::new(-1, -1, 2, 2))],
            ),
            // 1:1 叠两层（后画的盖住前面的）。
            (
                2,
                2,
                vec![
                    ComposeLayer::opaque(&source, 2, 2, Rect::full(2, 2)),
                    ComposeLayer::opaque(&source, 2, 2, Rect::new(1, 0, 2, 2)),
                ],
            ),
            // 缩放（快路径不适用）与不透明度（快路径不适用）各一例。
            (
                2,
                2,
                vec![ComposeLayer::opaque(&single, 1, 1, Rect::full(2, 2))],
            ),
            (
                2,
                2,
                vec![ComposeLayer::with_opacity(
                    &source,
                    2,
                    2,
                    Rect::full(2, 2),
                    500,
                )],
            ),
        ];
        for (width, height, layers) in cases {
            let mut fast = Canvas::new(width, height).expect("画布");
            let mut slow = Canvas::new(width, height).expect("画布");
            let fast_stats = compose_into(&mut fast, &layers).expect("快路径");
            let slow_stats = compose_into_with(&mut slow, &layers, false).expect("逐像素路径");
            assert_eq!(
                fast.pixels(),
                slow.pixels(),
                "两条路径的像素必须逐字节相同（{width}×{height}）"
            );
            assert_eq!(fast_stats, slow_stats, "两条路径的会计也必须相同");
        }
    }

    /// **L2 属性**：任意层脚本下，会计恒等式恒成立、且不越界写。
    ///
    /// 四条恒等式（判据独立算一遍）：
    /// ① `layers_drawn + layers_skipped == layers`
    /// ② `bytes_written == pixels_drawn × 3`
    /// ③ `pixels_drawn == Σ 面积(矩形 ∩ 画布)`（只算画进去的层）
    /// ④ `resampled_pixels ≤ pixels_drawn`
    mod compose_properties {
        use super::*;
        use proptest::prelude::*;

        fn script() -> impl Strategy<Value = Vec<(i64, i64, u32, u32, u16)>> {
            proptest::collection::vec((-3i64..6, -3i64..6, 0u32..5, 0u32..5, 0u16..1001), 0..8)
        }

        proptest! {
            #[test]
            fn the_accounting_identities_always_hold(
                rects in script(),
                canvas_width in 1u32..5,
                canvas_height in 1u32..5,
            ) {
                let source = solid(3, 2, [11, 22, 33]);
                let layers: Vec<ComposeLayer<'_>> = rects
                    .iter()
                    .map(|(x, y, width, height, opacity)| {
                        ComposeLayer::with_opacity(
                            &source,
                            3,
                            2,
                            Rect::new(*x, *y, *width, *height),
                            *opacity,
                        )
                    })
                    .collect();
                let (canvas, stats) = compose(canvas_width, canvas_height, &layers).expect("合成");

                prop_assert_eq!(canvas.pixels().len(), (canvas_width as usize) * (canvas_height as usize) * 3);
                prop_assert_eq!(stats.layers_drawn + stats.layers_skipped, stats.layers);
                prop_assert_eq!(stats.bytes_written, stats.pixels_drawn * 3);
                prop_assert!(stats.resampled_pixels <= stats.pixels_drawn);
                prop_assert_eq!(stats.layers, layers.len() as u64);

                // ③ 独立算一遍"应该画了多少像素"。
                let mut expected = 0u64;
                let mut drawn = 0u64;
                for (x, y, width, height, _opacity) in &rects {
                    let area = Rect::new(*x, *y, *width, *height)
                        .intersection(canvas_width, canvas_height)
                        .map_or(0, |overlap| overlap.area());
                    if area > 0 {
                        expected += area;
                        drawn += 1;
                    }
                }
                prop_assert_eq!(stats.pixels_drawn, expected);
                prop_assert_eq!(stats.layers_drawn, drawn);
            }

            /// 两条路径（整行拷贝 / 逐像素）在**随机**层脚本下也必须逐字节相同。
            #[test]
            fn both_drawing_paths_agree_on_random_scripts(
                rects in script(),
                canvas_width in 1u32..5,
                canvas_height in 1u32..5,
                source_width in 1u32..4,
                source_height in 1u32..4,
            ) {
                let source = solid(source_width, source_height, [3, 200, 77]);
                let layers: Vec<ComposeLayer<'_>> = rects
                    .iter()
                    .map(|(x, y, width, height, opacity)| {
                        ComposeLayer::with_opacity(
                            &source,
                            source_width,
                            source_height,
                            Rect::new(*x, *y, *width, *height),
                            *opacity,
                        )
                    })
                    .collect();
                let mut fast = Canvas::new(canvas_width, canvas_height).expect("画布");
                let mut slow = Canvas::new(canvas_width, canvas_height).expect("画布");
                let fast_stats = compose_into(&mut fast, &layers).expect("快路径");
                let slow_stats = compose_into_with(&mut slow, &layers, false).expect("逐像素");
                prop_assert_eq!(fast.pixels(), slow.pixels());
                prop_assert_eq!(fast_stats, slow_stats);
            }
        }
    }
}
