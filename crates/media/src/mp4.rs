//! **MP4 样本表**：把"某一时刻"变成"要取回哪几个字节"（WS3-04 的随机跳取；`known-gaps.md` 的 **G-74 ③**）。
//!
//! 上一轮把"按范围取字节"做好了（[`crate::remote`]）：缺什么取什么、不重复取。
//! 但**取哪一段**当时只能顺序补齐前缀 —— 跳到片子中段等于把前面的字节全拉回来。
//! 这一轮补上那一步：读 `moov` 里的样本表，算出"要显示第 t 秒，需要从哪个字节取到哪个字节"。
//!
//! # 表怎么变成时间与字节
//!
//! MP4 的视频样本表在 `moov/trak/mdia/minf/stbl` 下（本模块只认这一条路径）：
//!
//! | 盒子 | 给出什么 | 本模块怎么用 |
//! |---|---|---|
//! | `mdhd` | 媒体时间刻度（`timescale`，如 15360） | 时刻 ↔ tick 的换算（有理数、零漂移） |
//! | `stts` | 每个样本的**时长**（游程表） | 样本的 DTS；**VFR 也精确**（游程表天然支持变长） |
//! | `ctts` | 合成偏移（可选） | PTS = DTS + 偏移；没有它就 PTS = DTS |
//! | `stsz` | 每个样本的**字节数**（可常量） | 样本在自己的 chunk 里的偏移 |
//! | `stsc` | "第几个 chunk 起、每 chunk 几个样本" | 样本 → chunk |
//! | `stco`/`co64` | 每个 chunk 的**文件绝对偏移** | 样本的字节偏移（`chunk 偏移 + chunk 内累计大小`） |
//! | `stss` | 同步样本（1-based，可选） | 解码必须从**同步样本**开始 ⇒ 窗口的左端 |
//!
//! 于是"要显示时刻 t"的窗口是：
//!
//! ```text
//! target   = 呈现区间 [pts, pts + 时长) 包含 t 的那个样本
//! last     = max{ 解码序号 : pts ≤ pts(target) }      ← B 帧重排下这一步是**保守**的
//! keyframe = last 之前（含）最近的同步样本
//! 字节窗口 = [样本[keyframe] 的偏移, 样本[last] 的偏移 + 大小 - 1]
//! ```
//!
//! **为什么 `last` 用那个式子**：解码器是**按解码顺序**往前解的，而 B 帧会让"显示更早"的帧
//! 有更大的解码序号。取"所有呈现不晚于目标的样本里最大的解码序号"，就保证"解到那个序号为止"
//! 一定已经解出了目标帧 —— 代价是可能多取几个样本（保守但**不会漏**）。
//!
//! # 诚实边界（写给下一个改这里的人）
//!
//! - **`edts/elst` 只接受"恒等"**：编辑列表能把媒体时间轴整体平移（`media_time != 0`）或截断。
//!   本模块**显式拒绝**这种文件（[`MediaError::Mp4Unsupported`]）而不是按错的轴去取字节 ——
//!   "看起来在播、其实差了几秒"是最坏的那种错。`-movflags +faststart` 产出的文件是恒等的
//!   （实测 `seg_duration=10000, media_time=0, rate=1.0`，见真链路判据）；
//! - **分片 MP4（`moof`）不支持**：它的样本表散在分片里，`stbl` 为空 ⇒ 显式拒绝；
//! - **只认第一条视频 `trak`**（`hdlr` = `vide`）：音视频交织、多视频轨的取窗口是另一件事；
//! - **窗口不留余量这件事由调用方决定**：解码器常常要读一点窗口外的字节（下一个盒子的头、
//!   扫描用的少量字节）⇒ [`fetch_window_for_time`] 带一个显式的 `margin_bytes`，判据量出够不够。

use std::collections::BTreeSet;

use crate::error::MediaError;
use crate::remote::{RangeCache, RangeFetcher};

/// 一张样本表最多接受的样本数（防呆：一张坏表不该让内存爆掉）。
///
/// 100 万样本 ≈ 9 小时的 30fps 素材 —— 远超"一条片子"的量级，而展开后的偏移表约 8 MB。
pub const MAX_SAMPLES: u32 = 1_000_000;

/// 一个 MP4 盒子（`size` 与 `type`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoxHeader {
    /// 四字节类型（如 `moov`）。
    pub kind: [u8; 4],
    /// 盒子起点（在给定字节切片里的偏移）。
    pub start: u64,
    /// 整个盒子的字节数（含头）。
    pub size: u64,
    /// 头长度（8 或 16）。
    pub header_len: u64,
}

impl BoxHeader {
    /// 负载起点。
    #[must_use]
    pub fn payload_start(&self) -> u64 {
        self.start.saturating_add(self.header_len)
    }

    /// 负载长度。
    #[must_use]
    pub fn payload_len(&self) -> u64 {
        self.size.saturating_sub(self.header_len)
    }

    /// 盒子的结束位置（不含）。
    #[must_use]
    pub fn end(&self) -> u64 {
        self.start.saturating_add(self.size)
    }
}

/// 走一遍 `[start, end)` 里的**同级**盒子（`size == 1` 走 64 位长度，`size == 0` 到末尾）。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：盒子长度非法（0、超出父容器、头被截断）。
pub fn walk_boxes(bytes: &[u8], start: u64, end: u64) -> Result<Vec<BoxHeader>, MediaError> {
    let mut boxes = Vec::new();
    let mut cursor = start;
    while cursor.saturating_add(8) <= end {
        let header = read_box_header(bytes, cursor, end)?;
        if header.size < header.header_len {
            return Err(MediaError::Mp4Malformed {
                detail: format!(
                    "盒子 {} 的长度 {} 小于头长 {}（起点 {cursor}）",
                    kind_text(&header.kind),
                    header.size,
                    header.header_len
                ),
            });
        }
        boxes.push(header);
        if header.size == 0 {
            break;
        }
        cursor = cursor.saturating_add(header.size);
    }
    Ok(boxes)
}

/// 读一个盒子的头。
fn read_box_header(bytes: &[u8], start: u64, limit: u64) -> Result<BoxHeader, MediaError> {
    let head = slice_at(bytes, start, 8)?;
    let size32 = read_u32(head, 0)?;
    let kind = read_kind(head, 4)?;
    let mut header = BoxHeader {
        kind,
        start,
        size: u64::from(size32),
        header_len: 8,
    };
    if size32 == 1 {
        let large = slice_at(bytes, start, 16)?;
        header.size = read_u64(large, 8)?;
        header.header_len = 16;
    } else if size32 == 0 {
        header.size = limit.saturating_sub(start);
    }
    if header.size == 0 || header.end() > limit {
        return Err(MediaError::Mp4Malformed {
            detail: format!(
                "盒子 {} 声明的长度 {} 越出容器（起点 {start}，容器结束 {limit}）",
                kind_text(&header.kind),
                header.size
            ),
        });
    }
    Ok(header)
}

/// 在给定的同级盒子里找一个类型。
#[must_use]
pub fn find_box(boxes: &[BoxHeader], kind: &[u8; 4]) -> Option<BoxHeader> {
    boxes.iter().copied().find(|header| &header.kind == kind)
}

/// 一层层往下找（如 `moov → trak → mdia → minf → stbl`），返回最后那个盒子。
///
/// # Errors
/// [`MediaError::Mp4IndexMissing`]：路径上缺一个盒子；[`MediaError::Mp4Malformed`]：盒子长度非法。
pub fn descend(bytes: &[u8], path: &[[u8; 4]]) -> Result<BoxHeader, MediaError> {
    let mut current: Option<BoxHeader> = None;
    for (depth, kind) in path.iter().enumerate() {
        let (start, end) = match current {
            Some(header) => (header.payload_start(), header.end()),
            None => (0, u64::try_from(bytes.len()).unwrap_or(0)),
        };
        let boxes = walk_boxes(bytes, start, end)?;
        let Some(found) = find_box(&boxes, kind) else {
            return Err(MediaError::Mp4IndexMissing {
                what: kind_text(kind),
                detail: format!(
                    "第 {} 层（父容器 {}..{end}）里没有这个盒子",
                    depth + 1,
                    start
                ),
            });
        };
        current = Some(found);
    }
    current.ok_or_else(|| MediaError::Mp4IndexMissing {
        what: "stbl".to_string(),
        detail: "空的查找路径".to_string(),
    })
}

/// 盒子的负载（借用原始字节）。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：负载越出给定字节。
pub fn payload<'a>(bytes: &'a [u8], header: &BoxHeader) -> Result<&'a [u8], MediaError> {
    let start = header.payload_start();
    let end = header.end();
    slice_range(bytes, start, end)
}

/// `stts` 的一条游程。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SttsRun {
    /// 这一条覆盖多少个样本。
    pub count: u32,
    /// 每个样本的时长（tick）。
    pub delta: u32,
}

/// `stsc` 的一条游程。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StscRun {
    /// 从第几个 chunk 开始（1-based）。
    pub first_chunk: u32,
    /// 每个 chunk 里有多少样本。
    pub samples_per_chunk: u32,
}

/// `ctts` 的一条游程。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CttsRun {
    /// 覆盖多少样本。
    pub count: u32,
    /// 合成偏移（tick，可负）。
    pub offset: i64,
}

/// 一个样本在文件里的位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleRef {
    /// 样本序号（0-based，解码顺序）。
    pub index: u32,
    /// 文件里的绝对偏移。
    pub offset: u64,
    /// 字节数。
    pub size: u64,
    /// 是不是同步样本（关键帧）。
    pub is_sync: bool,
    /// 解码时间戳（tick）。
    pub dts: i64,
    /// 呈现时间戳（tick）。
    pub pts: i64,
    /// 时长（tick）。
    pub duration: u64,
}

/// "要显示某一时刻"需要的字节窗口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleWindow {
    /// 目标样本（呈现区间包含该时刻的那个）。
    pub target: u32,
    /// 窗口要解到哪个样本（含）—— B 帧重排下可能比 `target` 大（保守）。
    pub last: u32,
    /// 从这个同步样本开始解（含）。
    pub keyframe: u32,
    /// 要取回的第一个字节。
    pub start_offset: u64,
    /// 要取回的最后一个字节（含）。
    pub end_offset: u64,
    /// 窗口覆盖多少个样本。
    pub samples: u32,
    /// 窗口的字节数。
    pub bytes: u64,
}

/// **一条视频轨的样本表**（把"时刻"变成"字节窗口"的唯一落点）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mp4Index {
    timescale: u32,
    sizes: Vec<u64>,
    offsets: Vec<u64>,
    stts: Vec<SttsRun>,
    /// 每个样本的 DTS（tick）—— 由 `stts` 展开（游程表可能很长，展开后查询是 O(1)）。
    dts: Vec<i64>,
    /// 每个样本的 PTS（tick）—— 由 `dts + ctts` 得到。
    pts: Vec<i64>,
    /// 同步样本（0-based，升序）。空 = 全是同步样本。
    sync: Vec<u32>,
    /// 按 PTS 升序的样本序号（**空 = 呈现顺序 == 解码顺序**，即没有 B 帧重排）。
    pts_order: Vec<u32>,
    /// 呈现顺序前缀里的最大解码序号（与 `pts_order` 等长；B 帧重排下算窗口用）。
    pts_prefix_max: Vec<u32>,
    /// 样本序号 → 它在 `pts_order` 里的位置（B 帧重排下算窗口用）。
    pts_position: Vec<u32>,
}

impl Mp4Index {
    /// 从一段字节里解析（**必须包含完整的 `moov`**；远端情形给它前缀即可）。
    ///
    /// # Errors
    /// - [`MediaError::Mp4IndexMissing`]：缺 `moov`/`trak`/`stbl`/表；
    /// - [`MediaError::Mp4Malformed`]：盒子或表结构非法（长度越界、条数与内容不符）；
    /// - [`MediaError::Mp4Unsupported`]：分片 MP4、非恒等编辑列表、没有视频轨、样本数超上限。
    pub fn parse(bytes: &[u8]) -> Result<Self, MediaError> {
        // 分片 MP4：顶层有 `moof` ⇒ 样本表散在分片里，本模块不认。
        let top = walk_boxes(bytes, 0, u64::try_from(bytes.len()).unwrap_or(0))?;
        if find_box(&top, b"moof").is_some() {
            return Err(MediaError::Mp4Unsupported {
                detail: "分片 MP4（顶层有 `moof`）：样本表散在分片里，本模块只认普通 MP4"
                    .to_string(),
            });
        }
        let moov = find_box(&top, b"moov").ok_or_else(|| MediaError::Mp4IndexMissing {
            what: "moov".to_string(),
            detail: "给定字节里没有 `moov`（远端情形要先取回前缀，见 crate::remote）".to_string(),
        })?;
        let tracks = walk_boxes(bytes, moov.payload_start(), moov.end())?;
        let mut chosen: Option<(BoxHeader, BoxHeader)> = None;
        for trak in tracks.iter().filter(|header| &header.kind == b"trak") {
            let Ok(mdia) = descend_from(bytes, *trak, &[*b"mdia"]) else {
                continue;
            };
            let mdia_boxes = walk_boxes(bytes, mdia.payload_start(), mdia.end())?;
            let Some(hdlr) = find_box(&mdia_boxes, b"hdlr") else {
                continue;
            };
            let kind = parse_hdlr_kind(payload(bytes, &hdlr)?)?;
            if &kind == b"vide" {
                chosen = Some((*trak, mdia));
                break;
            }
        }
        let Some((trak, mdia)) = chosen else {
            return Err(MediaError::Mp4Unsupported {
                detail: "没有 `hdlr = vide` 的视频轨（本模块只认第一条视频轨）".to_string(),
            });
        };
        // 编辑列表：只接受"恒等"。
        check_edit_list(bytes, trak)?;

        let mdia_boxes = walk_boxes(bytes, mdia.payload_start(), mdia.end())?;
        let mdhd = find_box(&mdia_boxes, b"mdhd").ok_or_else(|| MediaError::Mp4IndexMissing {
            what: "mdhd".to_string(),
            detail: "视频轨里没有 `mdhd`（拿不到时间刻度）".to_string(),
        })?;
        let timescale = parse_mdhd_timescale(payload(bytes, &mdhd)?)?;
        if timescale == 0 {
            return Err(MediaError::Mp4Malformed {
                detail: "`mdhd` 的时间刻度是 0".to_string(),
            });
        }

        let minf = find_box(&mdia_boxes, b"minf").ok_or_else(|| MediaError::Mp4IndexMissing {
            what: "minf".to_string(),
            detail: "视频轨里没有 `minf`".to_string(),
        })?;
        let minf_boxes = walk_boxes(bytes, minf.payload_start(), minf.end())?;
        let stbl = find_box(&minf_boxes, b"stbl").ok_or_else(|| MediaError::Mp4IndexMissing {
            what: "stbl".to_string(),
            detail: "视频轨里没有 `stbl`（分片 MP4 会是这样）".to_string(),
        })?;
        let stbl_boxes = walk_boxes(bytes, stbl.payload_start(), stbl.end())?;

        let stts_header = require_box(&stbl_boxes, b"stts")?;
        let stts = parse_stts(payload(bytes, &stts_header)?)?;
        let stsz_header = require_box(&stbl_boxes, b"stsz")?;
        let sizes = parse_stsz(payload(bytes, &stsz_header)?)?;
        let stsc_header = require_box(&stbl_boxes, b"stsc")?;
        let stsc = parse_stsc(payload(bytes, &stsc_header)?)?;
        let chunk_offsets = match find_box(&stbl_boxes, b"stco") {
            Some(header) => parse_stco(payload(bytes, &header)?)?,
            None => {
                let header = require_box(&stbl_boxes, b"co64")?;
                parse_co64(payload(bytes, &header)?)?
            }
        };
        let sync = match find_box(&stbl_boxes, b"stss") {
            Some(header) => parse_stss(payload(bytes, &header)?)?,
            None => Vec::new(),
        };
        let ctts = match find_box(&stbl_boxes, b"ctts") {
            Some(header) => parse_ctts(payload(bytes, &header)?)?,
            None => Vec::new(),
        };

        let sample_count = u32::try_from(sizes.len()).unwrap_or(u32::MAX);
        if sample_count == 0 {
            return Err(MediaError::Mp4Malformed {
                detail: "样本数是 0（`stsz` 给不出任何样本）".to_string(),
            });
        }
        if sample_count > MAX_SAMPLES {
            return Err(MediaError::Mp4Unsupported {
                detail: format!("样本数 {sample_count} 超过上限 {MAX_SAMPLES}"),
            });
        }
        let dts = expand_dts(&stts, sample_count)?;
        let pts = apply_ctts(&dts, &ctts)?;
        let offsets = compute_offsets(&sizes, &stsc, &chunk_offsets)?;
        let (pts_order, pts_prefix_max, pts_position) = build_pts_order(&pts, &ctts);
        Ok(Self {
            timescale,
            sizes,
            offsets,
            stts,
            dts,
            pts,
            sync,
            pts_order,
            pts_prefix_max,
            pts_position,
        })
    }

    /// 媒体时间刻度（tick/秒）。
    #[must_use]
    pub fn timescale(&self) -> u32 {
        self.timescale
    }

    /// 样本数。
    #[must_use]
    pub fn sample_count(&self) -> u32 {
        u32::try_from(self.sizes.len()).unwrap_or(u32::MAX)
    }

    /// 同步样本数（空表示"全是同步样本"）。
    #[must_use]
    pub fn sync_count(&self) -> usize {
        self.sync.len()
    }

    /// `stts` 的游程表（判据与诊断用）。
    #[must_use]
    pub fn stts(&self) -> &[SttsRun] {
        &self.stts
    }

    /// 一个样本。
    ///
    /// # Errors
    /// [`MediaError::Mp4Malformed`]：序号越界。
    pub fn sample(&self, index: u32) -> Result<SampleRef, MediaError> {
        let position = usize::try_from(index).unwrap_or(usize::MAX);
        let size = *self
            .sizes
            .get(position)
            .ok_or_else(|| self.out_of_range(index))?;
        let offset = *self
            .offsets
            .get(position)
            .ok_or_else(|| self.out_of_range(index))?;
        let dts = *self
            .dts
            .get(position)
            .ok_or_else(|| self.out_of_range(index))?;
        let pts = *self
            .pts
            .get(position)
            .ok_or_else(|| self.out_of_range(index))?;
        let duration = u64::from(self.duration_ticks(index)?);
        Ok(SampleRef {
            index,
            offset,
            size,
            is_sync: self.is_sync(index),
            dts,
            pts,
            duration,
        })
    }

    /// 样本时长（tick）。
    ///
    /// # Errors
    /// [`MediaError::Mp4Malformed`]：序号越界。
    pub fn duration_ticks(&self, index: u32) -> Result<u32, MediaError> {
        let mut remaining = index;
        for run in &self.stts {
            if remaining < run.count {
                return Ok(run.delta);
            }
            remaining = remaining.saturating_sub(run.count);
        }
        Err(self.out_of_range(index))
    }

    /// 是不是同步样本。
    #[must_use]
    pub fn is_sync(&self, index: u32) -> bool {
        if self.sync.is_empty() {
            return true;
        }
        self.sync.binary_search(&index).is_ok()
    }

    /// 微秒 → tick（**向下取整**，精确有理数、无浮点）。
    ///
    /// # Errors
    /// [`MediaError::InvalidMediaRequest`]：负时刻。
    pub fn micros_to_ticks(&self, micros: i64) -> Result<i64, MediaError> {
        if micros < 0 {
            return Err(MediaError::InvalidMediaRequest {
                detail: format!("取窗口的时刻不能是负数：{micros} 微秒"),
            });
        }
        let scaled = i128::from(micros) * i128::from(self.timescale);
        i64::try_from(scaled / 1_000_000).map_err(|_| MediaError::InvalidMediaRequest {
            detail: format!("时刻 {micros} 微秒换算成 tick 溢出"),
        })
    }

    /// tick → 微秒（**向下取整**）。
    #[must_use]
    pub fn ticks_to_micros(&self, ticks: i64) -> i64 {
        let scaled = i128::from(ticks) * 1_000_000;
        i64::try_from(scaled / i128::from(self.timescale)).unwrap_or(i64::MAX)
    }

    /// 呈现区间包含 `ticks` 的那个样本（超出末尾则取最后一个）。
    ///
    /// 没有 `ctts` 时 PTS 随解码序号单调 ⇒ 直接对 `pts` 二分；
    /// 有 B 帧重排时按 `pts_order` 二分（呈现顺序）。
    ///
    /// # Errors
    /// [`MediaError::Mp4Malformed`]：表是空的（构造时已经挡掉，这里是防御）。
    pub fn sample_at_pts(&self, ticks: i64) -> Result<u32, MediaError> {
        if self.sample_count() == 0 {
            return Err(MediaError::Mp4Malformed {
                detail: "样本表是空的".to_string(),
            });
        }
        let pick = |position: usize| -> i64 {
            if self.pts_order.is_empty() {
                self.pts.get(position).copied().unwrap_or(0)
            } else {
                let index = self.pts_order.get(position).copied().unwrap_or(0);
                self.pts
                    .get(usize::try_from(index).unwrap_or(0))
                    .copied()
                    .unwrap_or(0)
            }
        };
        let mut low = 0usize;
        let mut high = usize::try_from(self.sample_count()).unwrap_or(0);
        while low < high {
            let middle = low + (high - low) / 2;
            if pick(middle) <= ticks {
                low = middle.saturating_add(1);
            } else {
                high = middle;
            }
        }
        let position = low.saturating_sub(1);
        if self.pts_order.is_empty() {
            Ok(u32::try_from(position).unwrap_or(0))
        } else {
            Ok(self.pts_order.get(position).copied().unwrap_or(0))
        }
    }

    /// **要显示某一时刻，解码必须覆盖到哪个样本（含）**。
    ///
    /// 没有 `ctts`（PTS == DTS）时就是目标样本本身；有 B 帧重排时，取
    /// "呈现顺序里到目标为止的最大解码序号" —— 保守但**不会漏**（见模块文档）。
    ///
    /// # Errors
    /// [`MediaError::Mp4Malformed`]：目标样本不在呈现顺序表里。
    pub fn last_needed_sample(&self, target: u32) -> Result<u32, MediaError> {
        if self.pts_order.is_empty() {
            return Ok(target);
        }
        let position = self
            .pts_position
            .get(usize::try_from(target).unwrap_or(usize::MAX))
            .copied()
            .ok_or_else(|| MediaError::Mp4Malformed {
                detail: format!("目标样本 {target} 不在呈现顺序表里"),
            })?;
        Ok(self
            .pts_prefix_max
            .get(usize::try_from(position).unwrap_or(usize::MAX))
            .copied()
            .unwrap_or(target))
    }

    /// `last` 之前（含）最近的同步样本（没有 `stss` 时返回 `last` 本身）。
    ///
    /// # Errors
    /// - [`MediaError::Mp4Malformed`]：序号越界；
    /// - [`MediaError::Mp4Malformed`]：**`last` 之前一个同步样本都没有** ——
    ///   那张表说明这些样本根本解不出来，所以不许"从 0 开始试"（返回 0 会让窗口左端
    ///   落在一个非同步样本上，而解码器需要关键帧；这条正是 L2 属性当场判出来的）。
    pub fn keyframe_at_or_before(&self, last: u32) -> Result<u32, MediaError> {
        if last >= self.sample_count() {
            return Err(self.out_of_range(last));
        }
        if self.sync.is_empty() {
            return Ok(last);
        }
        let found = self
            .sync
            .iter()
            .rev()
            .find(|candidate| **candidate <= last)
            .copied();
        found.ok_or_else(|| MediaError::Mp4Malformed {
            detail: format!("第 {last} 个样本之前没有任何同步样本 —— 这些样本解不出来"),
        })
    }

    /// **把"某一时刻"变成"要取回哪几个字节"**（本模块的核心）。
    ///
    /// # Errors
    /// - [`MediaError::InvalidMediaRequest`]：负时刻；
    /// - [`MediaError::Mp4Malformed`]：样本表自相矛盾（越界、空表）。
    pub fn window_for_time_micros(&self, micros: i64) -> Result<SampleWindow, MediaError> {
        let ticks = self.micros_to_ticks(micros)?;
        let target = self.sample_at_pts(ticks)?;
        let last = self.last_needed_sample(target)?;
        let keyframe = self.keyframe_at_or_before(last)?;
        let first = self.sample(keyframe)?;
        let final_sample = self.sample(last)?;
        let end_offset = final_sample
            .offset
            .saturating_add(final_sample.size)
            .saturating_sub(1);
        let bytes = end_offset.saturating_sub(first.offset).saturating_add(1);
        Ok(SampleWindow {
            target,
            last,
            keyframe,
            start_offset: first.offset,
            end_offset,
            samples: last.saturating_sub(keyframe).saturating_add(1),
            bytes,
        })
    }

    /// 越界错误（统一口径）。
    fn out_of_range(&self, index: u32) -> MediaError {
        MediaError::Mp4Malformed {
            detail: format!(
                "样本序号 {index} 越界（一共 {} 个样本）",
                self.sample_count()
            ),
        }
    }
}

/// 一次"为某个时刻取窗口"的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FetchedWindow {
    /// 算出来的窗口。
    pub window: SampleWindow,
    /// 实际取回的字节区间（含余量、已截断到对象长度内）。
    pub start: u64,
    /// 同上，末字节（含）。
    pub end: u64,
    /// 本次**新取回**的字节数。
    pub fetched: u64,
    /// 取回之后本地覆盖率（千分比）。
    pub coverage_permille: u64,
}

/// 为某个时刻取回"够解码那一帧"的字节（**只取窗口，不取整段**）。
///
/// `margin_bytes` 是刻意的余量：解码器常常要读一点窗口外的字节（下一个盒子的头、
/// 扫描用的少量字节）—— 余量够不够由真链路判据量出来，而不是猜。
///
/// # Errors
/// - [`MediaError::RangeOutOfBounds`]：算出来的窗口越出对象长度（说明索引与文件不是一份）；
/// - 其余见 [`RangeCache::ensure`]。
pub fn fetch_window_for_time(
    fetcher: &impl RangeFetcher,
    cache: &mut RangeCache,
    index: &Mp4Index,
    micros: i64,
    margin_bytes: u64,
) -> Result<FetchedWindow, MediaError> {
    let window = index.window_for_time_micros(micros)?;
    let start = window.start_offset.saturating_sub(margin_bytes);
    let end = window
        .end_offset
        .saturating_add(margin_bytes)
        .min(cache.total_len().saturating_sub(1));
    if end < start {
        return Err(MediaError::RangeOutOfBounds {
            start,
            end,
            total_len: cache.total_len(),
        });
    }
    let fetched = cache.ensure(fetcher, start, end)?;
    Ok(FetchedWindow {
        window,
        start,
        end,
        fetched,
        coverage_permille: cache.coverage_permille(),
    })
}

fn descend_from(
    bytes: &[u8],
    parent: BoxHeader,
    path: &[[u8; 4]],
) -> Result<BoxHeader, MediaError> {
    let mut current = parent;
    for kind in path {
        let boxes = walk_boxes(bytes, current.payload_start(), current.end())?;
        let Some(found) = find_box(&boxes, kind) else {
            return Err(MediaError::Mp4IndexMissing {
                what: kind_text(kind),
                detail: format!("{} 里没有这个盒子", kind_text(&current.kind)),
            });
        };
        current = found;
    }
    Ok(current)
}

fn require_box(boxes: &[BoxHeader], kind: &[u8; 4]) -> Result<BoxHeader, MediaError> {
    find_box(boxes, kind).ok_or_else(|| MediaError::Mp4IndexMissing {
        what: kind_text(kind),
        detail: format!("`stbl` 里没有 `{}`", kind_text(kind)),
    })
}

/// `hdlr` 的 handler_type（`vide` / `soun` …）。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：负载太短。
pub fn parse_hdlr_kind(payload: &[u8]) -> Result<[u8; 4], MediaError> {
    read_kind(payload, 8)
}

/// `mdhd`/`mvhd` 的时间刻度。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：负载太短或版本不认识。
pub fn parse_mdhd_timescale(payload: &[u8]) -> Result<u32, MediaError> {
    let (version, _) = full_box(payload)?;
    let offset = match version {
        0 => 12,
        1 => 20,
        other => {
            return Err(MediaError::Mp4Malformed {
                detail: format!("`mdhd` 的版本 {other} 不认识"),
            });
        }
    };
    read_u32(payload, offset)
}

/// 检查 `edts/elst` 是不是**恒等**（见模块文档的诚实边界）。
fn check_edit_list(bytes: &[u8], trak: BoxHeader) -> Result<(), MediaError> {
    let boxes = walk_boxes(bytes, trak.payload_start(), trak.end())?;
    let Some(edts) = find_box(&boxes, b"edts") else {
        return Ok(());
    };
    let inner = walk_boxes(bytes, edts.payload_start(), edts.end())?;
    let Some(elst) = find_box(&inner, b"elst") else {
        return Ok(());
    };
    let data = payload(bytes, &elst)?;
    let (version, _) = full_box(data)?;
    let count = read_u32(data, 4)?;
    if count == 0 {
        return Ok(());
    }
    if count > 1 {
        return Err(MediaError::Mp4Unsupported {
            detail: format!("编辑列表有 {count} 条（本模块只接受恒等的单条）"),
        });
    }
    let media_time = match version {
        0 => i64::from(read_u32(data, 12)?),
        1 => read_u64(data, 12)? as i64,
        other => {
            return Err(MediaError::Mp4Malformed {
                detail: format!("`elst` 的版本 {other} 不认识"),
            });
        }
    };
    if media_time != 0 {
        return Err(MediaError::Mp4Unsupported {
            detail: format!(
                "编辑列表把媒体时间轴平移了（media_time = {media_time}）—— 按错的轴取字节会静默错位"
            ),
        });
    }
    Ok(())
}

/// `stts`：每个样本的时长（游程表）。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：长度与条数不符。
pub fn parse_stts(payload: &[u8]) -> Result<Vec<SttsRun>, MediaError> {
    let (_, _) = full_box(payload)?;
    let count = read_u32(payload, 4)?;
    let mut runs = Vec::with_capacity(usize::try_from(count).unwrap_or(0).min(4096));
    for position in 0..count {
        let base = 8usize.saturating_add(usize::try_from(position).unwrap_or(0).saturating_mul(8));
        runs.push(SttsRun {
            count: read_u32(payload, base)?,
            delta: read_u32(payload, base.saturating_add(4))?,
        });
    }
    Ok(runs)
}

/// `ctts`：合成偏移（PTS = DTS + 偏移）。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：长度与条数不符。
pub fn parse_ctts(payload: &[u8]) -> Result<Vec<CttsRun>, MediaError> {
    let (version, _) = full_box(payload)?;
    let count = read_u32(payload, 4)?;
    let mut runs = Vec::with_capacity(usize::try_from(count).unwrap_or(0).min(4096));
    for position in 0..count {
        let base = 8usize.saturating_add(usize::try_from(position).unwrap_or(0).saturating_mul(8));
        let raw = read_u32(payload, base.saturating_add(4))?;
        let offset = if version == 0 {
            i64::from(i32::from_ne_bytes(raw.to_be_bytes()))
        } else {
            i64::from(raw)
        };
        runs.push(CttsRun {
            count: read_u32(payload, base)?,
            offset,
        });
    }
    Ok(runs)
}

/// `stsz`：每个样本的字节数（`sample_size != 0` 时是常量）。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：长度与条数不符。
pub fn parse_stsz(payload: &[u8]) -> Result<Vec<u64>, MediaError> {
    let (_, _) = full_box(payload)?;
    let constant = read_u32(payload, 4)?;
    let count = read_u32(payload, 8)?;
    if count > MAX_SAMPLES {
        return Err(MediaError::Mp4Unsupported {
            detail: format!("`stsz` 声明的样本数 {count} 超过上限 {MAX_SAMPLES}"),
        });
    }
    let total = usize::try_from(count).unwrap_or(0);
    let mut sizes = Vec::with_capacity(total.min(1 << 20));
    if constant != 0 {
        sizes.resize(total, u64::from(constant));
        return Ok(sizes);
    }
    for position in 0..total {
        sizes.push(u64::from(read_u32(
            payload,
            12usize.saturating_add(position.saturating_mul(4)),
        )?));
    }
    Ok(sizes)
}

/// `stsc`：样本 → chunk 的映射。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：长度与条数不符。
pub fn parse_stsc(payload: &[u8]) -> Result<Vec<StscRun>, MediaError> {
    let (_, _) = full_box(payload)?;
    let count = read_u32(payload, 4)?;
    let mut runs = Vec::with_capacity(usize::try_from(count).unwrap_or(0).min(4096));
    for position in 0..count {
        let base = 8usize.saturating_add(usize::try_from(position).unwrap_or(0).saturating_mul(12));
        runs.push(StscRun {
            first_chunk: read_u32(payload, base)?,
            samples_per_chunk: read_u32(payload, base.saturating_add(4))?,
        });
    }
    Ok(runs)
}

/// `stco`：每个 chunk 的文件偏移（32 位）。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：长度与条数不符。
pub fn parse_stco(payload: &[u8]) -> Result<Vec<u64>, MediaError> {
    let (_, _) = full_box(payload)?;
    let count = read_u32(payload, 4)?;
    let mut offsets = Vec::with_capacity(usize::try_from(count).unwrap_or(0).min(1 << 20));
    for position in 0..count {
        let base = 8usize.saturating_add(usize::try_from(position).unwrap_or(0).saturating_mul(4));
        offsets.push(u64::from(read_u32(payload, base)?));
    }
    Ok(offsets)
}

/// `co64`：每个 chunk 的文件偏移（64 位）。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：长度与条数不符。
pub fn parse_co64(payload: &[u8]) -> Result<Vec<u64>, MediaError> {
    let (_, _) = full_box(payload)?;
    let count = read_u32(payload, 4)?;
    let mut offsets = Vec::with_capacity(usize::try_from(count).unwrap_or(0).min(1 << 20));
    for position in 0..count {
        let base = 8usize.saturating_add(usize::try_from(position).unwrap_or(0).saturating_mul(8));
        offsets.push(read_u64(payload, base)?);
    }
    Ok(offsets)
}

/// `stss`：同步样本序号（**1-based**）⇒ 这里转成 0-based。
///
/// # Errors
/// [`MediaError::Mp4Malformed`]：长度与条数不符，或出现 0（非法）。
pub fn parse_stss(payload: &[u8]) -> Result<Vec<u32>, MediaError> {
    let (_, _) = full_box(payload)?;
    let count = read_u32(payload, 4)?;
    let mut sync = BTreeSet::new();
    for position in 0..count {
        let base = 8usize.saturating_add(usize::try_from(position).unwrap_or(0).saturating_mul(4));
        let one_based = read_u32(payload, base)?;
        if one_based == 0 {
            return Err(MediaError::Mp4Malformed {
                detail: "`stss` 里出现 0（样本序号是 1-based）".to_string(),
            });
        }
        sync.insert(one_based.saturating_sub(1));
    }
    Ok(sync.into_iter().collect())
}

/// 把 `stts` 展开成每个样本的 DTS。
fn expand_dts(runs: &[SttsRun], sample_count: u32) -> Result<Vec<i64>, MediaError> {
    let declared: u64 = runs
        .iter()
        .map(|run| u64::from(run.count))
        .fold(0u64, u64::saturating_add);
    if declared != u64::from(sample_count) {
        return Err(MediaError::Mp4Malformed {
            detail: format!(
                "`stts` 一共声明 {declared} 个样本，而 `stsz` 有 {sample_count} 个 —— 两张表对不上"
            ),
        });
    }
    let total = usize::try_from(sample_count).unwrap_or(0);
    let mut dts = Vec::with_capacity(total);
    let mut clock = 0i64;
    for run in runs {
        for _ in 0..run.count {
            dts.push(clock);
            clock = clock.saturating_add(i64::from(run.delta));
        }
    }
    Ok(dts)
}

/// PTS = DTS + `ctts`。
fn apply_ctts(dts: &[i64], runs: &[CttsRun]) -> Result<Vec<i64>, MediaError> {
    if runs.is_empty() {
        return Ok(dts.to_vec());
    }
    let declared: u64 = runs
        .iter()
        .map(|run| u64::from(run.count))
        .fold(0u64, u64::saturating_add);
    if declared != u64::try_from(dts.len()).unwrap_or(0) {
        return Err(MediaError::Mp4Malformed {
            detail: format!(
                "`ctts` 声明 {declared} 个样本，而样本表有 {} 个 —— 两张表对不上",
                dts.len()
            ),
        });
    }
    let mut pts = Vec::with_capacity(dts.len());
    let mut cursor = 0usize;
    for run in runs {
        for _ in 0..run.count {
            let base = dts.get(cursor).copied().unwrap_or(0);
            pts.push(base.saturating_add(run.offset));
            cursor = cursor.saturating_add(1);
        }
    }
    Ok(pts)
}

/// 样本 → 文件偏移：`chunk 偏移 + chunk 内累计大小`（**同一个 chunk 里可能有很多样本**）。
fn compute_offsets(
    sizes: &[u64],
    stsc: &[StscRun],
    chunk_offsets: &[u64],
) -> Result<Vec<u64>, MediaError> {
    if stsc.is_empty() {
        return Err(MediaError::Mp4Malformed {
            detail: "`stsc` 是空的（样本 → chunk 的映射不存在）".to_string(),
        });
    }
    let mut positions = Vec::with_capacity(sizes.len());
    let mut sample = 0u64;
    let mut chunk = 1u64; // stsc 的 chunk 序号是 1-based
    let total_samples = u64::try_from(sizes.len()).unwrap_or(0);
    while sample < total_samples {
        // 找覆盖当前 chunk 的那一条 stsc 游程（第一条 first_chunk ≤ chunk 的）。
        let run = stsc
            .iter()
            .rev()
            .find(|run| u64::from(run.first_chunk) <= chunk)
            .copied()
            .ok_or_else(|| MediaError::Mp4Malformed {
                detail: format!("`stsc` 覆盖不到第 {chunk} 个 chunk"),
            })?;
        if run.samples_per_chunk == 0 {
            return Err(MediaError::Mp4Malformed {
                detail: format!("第 {chunk} 个 chunk 的样本数是 0"),
            });
        }
        let chunk_index = usize::try_from(chunk.saturating_sub(1)).unwrap_or(usize::MAX);
        let Some(base) = chunk_offsets.get(chunk_index).copied() else {
            return Err(MediaError::Mp4Malformed {
                detail: format!(
                    "`stsc` 说还有第 {chunk} 个 chunk，而偏移表只给了 {} 个",
                    chunk_offsets.len()
                ),
            });
        };
        let mut offset = base;
        for _ in 0..run.samples_per_chunk {
            if sample >= total_samples {
                break;
            }
            positions.push(offset);
            let size = sizes
                .get(usize::try_from(sample).unwrap_or(usize::MAX))
                .copied()
                .ok_or_else(|| MediaError::Mp4Malformed {
                    detail: format!("样本 {sample} 没有大小"),
                })?;
            offset = offset.saturating_add(size);
            sample = sample.saturating_add(1);
        }
        chunk = chunk.saturating_add(1);
    }
    Ok(positions)
}

/// 按 PTS 升序排样本，并给出"呈现前缀里的最大解码序号"与逆排列（B 帧重排下算窗口用）。
///
/// 没有 `ctts` 时呈现顺序 == 解码顺序 ⇒ 三张表都留空（调用方走 O(1) 的恒等快路径）。
fn build_pts_order(pts: &[i64], ctts: &[CttsRun]) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
    if ctts.is_empty() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let n = u32::try_from(pts.len()).unwrap_or(0);
    let mut order: Vec<u32> = (0..n).collect();
    order.sort_by_key(|index| {
        (
            pts.get(usize::try_from(*index).unwrap_or(0))
                .copied()
                .unwrap_or(0),
            *index,
        )
    });
    let mut prefix_max = Vec::with_capacity(order.len());
    let mut best = 0u32;
    for index in &order {
        best = best.max(*index);
        prefix_max.push(best);
    }
    let mut position = vec![0u32; order.len()];
    for (place, index) in order.iter().enumerate() {
        if let Some(slot) = position.get_mut(usize::try_from(*index).unwrap_or(usize::MAX)) {
            *slot = u32::try_from(place).unwrap_or(0);
        }
    }
    (order, prefix_max, position)
}

fn full_box(payload: &[u8]) -> Result<(u8, u32), MediaError> {
    let head = slice_at(payload, 0, 4)?;
    let version = head.first().copied().unwrap_or(0);
    let flags = u32::from(head.get(1).copied().unwrap_or(0)) << 16
        | u32::from(head.get(2).copied().unwrap_or(0)) << 8
        | u32::from(head.get(3).copied().unwrap_or(0));
    Ok((version, flags))
}

fn kind_text(kind: &[u8; 4]) -> String {
    String::from_utf8_lossy(kind).into_owned()
}

fn slice_range(bytes: &[u8], start: u64, end: u64) -> Result<&[u8], MediaError> {
    let start = usize::try_from(start).unwrap_or(usize::MAX);
    let end = usize::try_from(end).unwrap_or(usize::MAX);
    bytes
        .get(start..end)
        .ok_or_else(|| MediaError::Mp4Malformed {
            detail: format!(
                "要读的字节 [{start}, {end}) 越出给定数据（{} 字节）",
                bytes.len()
            ),
        })
}

fn slice_at(bytes: &[u8], start: u64, len: usize) -> Result<&[u8], MediaError> {
    let start = usize::try_from(start).unwrap_or(usize::MAX);
    let end = start.saturating_add(len);
    bytes
        .get(start..end)
        .ok_or_else(|| MediaError::Mp4Malformed {
            detail: format!(
                "要读 {len} 字节（起点 {start}）越出给定数据（{} 字节）",
                bytes.len()
            ),
        })
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, MediaError> {
    let raw = slice_at(bytes, u64::try_from(offset).unwrap_or(u64::MAX), 4)?;
    let mut buffer = [0u8; 4];
    buffer.copy_from_slice(raw);
    Ok(u32::from_be_bytes(buffer))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, MediaError> {
    let raw = slice_at(bytes, u64::try_from(offset).unwrap_or(u64::MAX), 8)?;
    let mut buffer = [0u8; 8];
    buffer.copy_from_slice(raw);
    Ok(u64::from_be_bytes(buffer))
}

fn read_kind(bytes: &[u8], offset: usize) -> Result<[u8; 4], MediaError> {
    let raw = slice_at(bytes, u64::try_from(offset).unwrap_or(u64::MAX), 4)?;
    let mut kind = [0u8; 4];
    kind.copy_from_slice(raw);
    Ok(kind)
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// 造一个盒子：`size + kind + payload`。
    fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let size = u32::try_from(payload.len() + 8).expect("盒子长度");
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    /// 造一个 full box 的负载（version + flags + 内容）。
    fn full(version: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![version, 0, 0, 0];
        out.extend_from_slice(body);
        out
    }

    fn u32s(values: &[u32]) -> Vec<u8> {
        let mut out = Vec::new();
        for value in values {
            out.extend_from_slice(&value.to_be_bytes());
        }
        out
    }

    /// 从一段"整个就是一个盒子"的字节里取出它的头（判据要直接调内部函数时用）。
    fn only_box(bytes: &[u8], kind: &[u8; 4]) -> BoxHeader {
        let boxes = walk_boxes(bytes, 0, u64::try_from(bytes.len()).unwrap_or(0)).expect("游走");
        find_box(&boxes, kind).expect("找到盒子")
    }

    /// `hdlr` 的负载：version/flags + predefined + `vide` + 12 字节保留。
    fn hdlr_payload() -> Vec<u8> {
        let mut body = vec![0u8; 4];
        body.extend_from_slice(b"vide");
        body.extend_from_slice(&[0u8; 12]);
        full(0, &body)
    }

    /// 造一个**完整的小 MP4**（moov/trak/mdia/minf/stbl + 表 + mdat）。
    ///
    /// 每个样本 512 tick（timescale 15360 ⇒ 30fps 的一帧），全在一个 chunk 里
    /// （chunk 偏移 4000）—— 这正是真素材的形状（`stco` 只有一条）。
    fn tiny_mp4_with(sizes: &[u32], sync_one_based: &[u32]) -> Vec<u8> {
        let count = u32::try_from(sizes.len()).unwrap_or(0);
        let mut stts_body = u32s(&[1]);
        stts_body.extend_from_slice(&u32s(&[count, 512]));
        let mut stsz_body = u32s(&[0, count]);
        stsz_body.extend_from_slice(&u32s(sizes));
        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&boxed(b"stsd", &[0; 8]));
        stbl_payload.extend_from_slice(&boxed(b"stts", &full(0, &stts_body)));
        if !sync_one_based.is_empty() {
            let mut stss_body = u32s(&[u32::try_from(sync_one_based.len()).unwrap_or(0)]);
            stss_body.extend_from_slice(&u32s(sync_one_based));
            stbl_payload.extend_from_slice(&boxed(b"stss", &full(0, &stss_body)));
        }
        stbl_payload.extend_from_slice(&boxed(b"stsc", &full(0, &u32s(&[1, 1, count, 1]))));
        stbl_payload.extend_from_slice(&boxed(b"stsz", &full(0, &stsz_body)));
        stbl_payload.extend_from_slice(&boxed(b"stco", &full(0, &u32s(&[1, 4000]))));
        let mut minf_payload = boxed(b"vmhd", &full(0, &[0; 8]));
        minf_payload.extend_from_slice(&boxed(b"stbl", &stbl_payload));
        let mut mdia_payload = boxed(b"mdhd", &full(0, &u32s(&[0, 0, 15360, 2048])));
        mdia_payload.extend_from_slice(&boxed(b"hdlr", &hdlr_payload()));
        mdia_payload.extend_from_slice(&boxed(b"minf", &minf_payload));
        let trak = boxed(b"trak", &boxed(b"mdia", &mdia_payload));
        let mut out = boxed(b"ftyp", b"isom");
        out.extend_from_slice(&boxed(b"moov", &trak));
        let mdat_bytes = u64::from(count).saturating_mul(1024);
        out.extend_from_slice(&boxed(
            b"mdat",
            &vec![0u8; usize::try_from(mdat_bytes).unwrap_or(0)],
        ));
        out
    }

    /// 判据最常用的形状：4 个样本，大小 100/50/60/70。
    fn tiny_mp4(sync_one_based: &[u32]) -> Vec<u8> {
        tiny_mp4_with(&[100, 50, 60, 70], sync_one_based)
    }

    /// 三张表：游程表解析与"同一个 chunk 内累计偏移"。
    #[test]
    fn the_sample_tables_parse_and_offsets_accumulate_inside_a_chunk() {
        // stts：3 个样本 × 512 + 1 个样本 × 256（VFR 也要精确）。
        let mut stts_body = u32s(&[2]);
        stts_body.extend_from_slice(&u32s(&[3, 512, 1, 256]));
        let stts = parse_stts(&full(0, &stts_body)).expect("stts");
        assert_eq!(
            stts,
            vec![
                SttsRun {
                    count: 3,
                    delta: 512
                },
                SttsRun {
                    count: 1,
                    delta: 256
                }
            ]
        );
        assert_eq!(
            expand_dts(&stts, 4).expect("展开"),
            vec![0, 512, 1024, 1536]
        );

        // stsz：4 个大小；以及常量形态（sample_size != 0）。
        let mut stsz_body = u32s(&[0, 4]);
        stsz_body.extend_from_slice(&u32s(&[100, 200, 300, 400]));
        let sizes = parse_stsz(&full(0, &stsz_body)).expect("stsz");
        assert_eq!(sizes, vec![100, 200, 300, 400]);
        assert_eq!(
            parse_stsz(&full(0, &u32s(&[77, 3]))).expect("stsz 常量"),
            vec![77, 77, 77]
        );

        // stsc + stco：一个 chunk 里 4 个样本，chunk 从 1000 起。
        let stsc = parse_stsc(&full(0, &u32s(&[1, 1, 4, 1]))).expect("stsc");
        assert_eq!(
            stsc,
            vec![StscRun {
                first_chunk: 1,
                samples_per_chunk: 4
            }]
        );
        let chunk_offsets = parse_stco(&full(0, &u32s(&[1, 1000]))).expect("stco");
        assert_eq!(chunk_offsets, vec![1000]);
        assert_eq!(
            compute_offsets(&sizes, &stsc, &chunk_offsets).expect("偏移"),
            vec![1000, 1100, 1300, 1600]
        );

        // co64（64 位偏移）。
        let mut co64_body = u32s(&[1]);
        co64_body.extend_from_slice(&9_000_000_000u64.to_be_bytes());
        assert_eq!(
            parse_co64(&full(0, &co64_body)).expect("co64"),
            vec![9_000_000_000]
        );
    }

    /// 跨多个 chunk、每个 chunk 样本数还不同（`stsc` 的多条游程）。
    #[test]
    fn offsets_follow_chunks_when_samples_are_split_across_them() {
        let sizes = vec![10u64, 20, 30, 40, 50];
        // 第 1、2 个 chunk 各 2 个样本（第 2 条游程从第 3 个 chunk 起）；第 3 个 chunk 起各 1 个。
        let stsc = vec![
            StscRun {
                first_chunk: 1,
                samples_per_chunk: 2,
            },
            StscRun {
                first_chunk: 3,
                samples_per_chunk: 1,
            },
        ];
        // 样本 0、1 → chunk 1；样本 2、3 → chunk 2；样本 4 → chunk 3。
        // （chunk 内是**累计大小**：样本 2 从 200 起，样本 3 从 200+30 = 230 起。）
        assert_eq!(
            compute_offsets(&sizes, &stsc, &[100, 200, 300]).expect("偏移"),
            vec![100, 110, 200, 230, 300]
        );
        // 偏移表只给 2 个 chunk，而样本 4 要第 3 个 ⇒ 显式失败（不许静默少算）。
        let err = compute_offsets(&sizes, &stsc, &[100, 200]).expect_err("chunk 不够必须报错");
        assert!(matches!(err, MediaError::Mp4Malformed { .. }), "{err:?}");
        assert!(err.to_string().contains("chunk"), "{err}");
    }

    /// 表对不上 ⇒ 显式失败（`stts` 与 `stsz` 的样本数不一致最容易悄悄错）。
    #[test]
    fn mismatched_tables_fail_loudly() {
        let err = expand_dts(
            &[SttsRun {
                count: 3,
                delta: 512,
            }],
            4,
        )
        .expect_err("样本数对不上必须报错");
        assert!(matches!(err, MediaError::Mp4Malformed { .. }), "{err:?}");
        assert!(err.to_string().contains("stts"), "{err}");

        let err = apply_ctts(
            &[0, 512, 1024],
            &[CttsRun {
                count: 2,
                offset: 0,
            }],
        )
        .expect_err("ctts 对不上必须报错");
        assert!(matches!(err, MediaError::Mp4Malformed { .. }), "{err:?}");

        let err = compute_offsets(&[10, 20], &[], &[100]).expect_err("空 stsc 必须报错");
        assert!(matches!(err, MediaError::Mp4Malformed { .. }), "{err:?}");
    }

    /// 盒子游走：32 位、64 位（`size == 1`）、`size == 0`（到末尾），以及非法长度。
    #[test]
    fn the_box_walker_handles_32_bit_64_bit_and_open_ended_sizes() {
        let mut bytes = boxed(b"ftyp", b"isom");
        bytes.extend_from_slice(&boxed(b"free", &[0; 4]));
        let boxes = walk_boxes(&bytes, 0, u64::try_from(bytes.len()).unwrap_or(0)).expect("游走");
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes.first().map(|b| b.kind), Some(*b"ftyp"));
        assert_eq!(boxes.first().map(BoxHeader::payload_len), Some(4));

        let mut wide = Vec::new();
        wide.extend_from_slice(&1u32.to_be_bytes());
        wide.extend_from_slice(b"mdat");
        wide.extend_from_slice(&24u64.to_be_bytes());
        wide.extend_from_slice(&[7u8; 8]);
        let boxes = walk_boxes(&wide, 0, u64::try_from(wide.len()).unwrap_or(0)).expect("64 位");
        assert_eq!(boxes.first().map(|b| b.header_len), Some(16));
        assert_eq!(boxes.first().map(|b| b.size), Some(24));

        let mut open = Vec::new();
        open.extend_from_slice(&0u32.to_be_bytes());
        open.extend_from_slice(b"mdat");
        open.extend_from_slice(&[1u8; 10]);
        let boxes = walk_boxes(&open, 0, u64::try_from(open.len()).unwrap_or(0)).expect("开放式");
        assert_eq!(boxes.first().map(|b| b.size), Some(18));

        let mut bad = Vec::new();
        bad.extend_from_slice(&9999u32.to_be_bytes());
        bad.extend_from_slice(b"moov");
        let err = walk_boxes(&bad, 0, u64::try_from(bad.len()).unwrap_or(0))
            .expect_err("越界长度必须报错");
        assert!(matches!(err, MediaError::Mp4Malformed { .. }), "{err:?}");
    }

    /// `stss` 是 1-based ⇒ 转成 0-based；出现 0 ⇒ 显式失败。
    #[test]
    fn sync_samples_are_zero_based_and_a_zero_is_malformed() {
        assert_eq!(
            parse_stss(&full(0, &u32s(&[3, 1, 31, 61]))).expect("stss"),
            vec![0, 30, 60]
        );
        let err = parse_stss(&full(0, &u32s(&[1, 0]))).expect_err("0 是非法序号");
        assert!(matches!(err, MediaError::Mp4Malformed { .. }), "{err:?}");
    }

    /// 端到端（纯字节，不调 ffmpeg）：解析 → 时刻 → 字节窗口。
    #[test]
    fn a_window_is_computed_from_the_sample_table() {
        // 同步样本（1-based）= 第 1、3 个 ⇒ 0-based 的 0 与 2。
        let bytes = tiny_mp4(&[1, 3]);
        let index = Mp4Index::parse(&bytes).expect("解析");
        assert_eq!(index.timescale(), 15360);
        assert_eq!(index.sample_count(), 4);
        assert_eq!(index.sync_count(), 2);
        assert!(index.is_sync(0));
        assert!(!index.is_sync(1));
        assert!(index.is_sync(2));
        let offsets: Vec<u64> = (0..4)
            .map(|i| index.sample(i).expect("样本").offset)
            .collect();
        assert_eq!(offsets, vec![4000, 4100, 4150, 4210]);

        // 时刻 ↔ tick（有理数、下取整、零漂移）。
        // 一帧 = 512 tick = 512/15360 秒 = 33333.33 微秒 ⇒ 33333 微秒还在**第 0 帧**里。
        assert_eq!(index.micros_to_ticks(33_333).expect("tick"), 511);
        assert_eq!(index.micros_to_ticks(33_334).expect("tick"), 512);
        assert_eq!(index.micros_to_ticks(1_000_000).expect("tick"), 15360);
        assert_eq!(index.ticks_to_micros(512), 33_333);
        assert!(index.micros_to_ticks(-1).is_err());
        assert_eq!(index.sample_at_pts(511).expect("样本"), 0);
        assert_eq!(index.sample_at_pts(512).expect("样本"), 1);

        // 第 0 帧自己就是同步样本 ⇒ 窗口就是它。
        let window = index.window_for_time_micros(0).expect("窗口");
        assert_eq!((window.target, window.keyframe, window.last), (0, 0, 0));
        assert_eq!((window.start_offset, window.end_offset), (4000, 4099));
        assert_eq!((window.samples, window.bytes), (1, 100));

        // t = 34 毫秒 ⇒ 目标样本 1 不是同步样本 ⇒ 从样本 0 开始，覆盖到 1。
        let window = index.window_for_time_micros(34_000).expect("窗口");
        assert_eq!((window.target, window.keyframe, window.last), (1, 0, 1));
        assert_eq!((window.start_offset, window.end_offset), (4000, 4149));
        assert_eq!(window.bytes, 150);

        // t = 68 毫秒 ⇒ 目标样本 2 自己是同步样本。
        let window = index.window_for_time_micros(68_000).expect("窗口");
        assert_eq!((window.target, window.keyframe, window.last), (2, 2, 2));
        assert_eq!((window.start_offset, window.end_offset), (4150, 4209));

        // 超出末尾 ⇒ 取最后一个样本（不许越界）：样本 3 不是同步样本，
        // 因此窗口从它前面最近的同步样本（样本 2）开始。
        let window = index.window_for_time_micros(10_000_000).expect("窗口");
        assert_eq!((window.target, window.keyframe, window.last), (3, 2, 3));
        assert_eq!((window.start_offset, window.end_offset), (4150, 4279));
        assert_eq!(window.bytes, 130, "从同步样本 2 起到最后一个样本的末尾");
    }

    /// **目标之前一个同步样本都没有 ⇒ 显式失败**（这条由 L2 属性当场判出来）。
    ///
    /// 返回 0 会让窗口左端落在一个非同步样本上 —— 解码器要的是关键帧，
    /// 而"从 0 开始试"会在真实文件上表现为"取回来的字节解不出帧"。
    #[test]
    fn a_target_before_any_sync_sample_is_an_explicit_error() {
        // 同步样本从第 3 个（0-based 2）开始：样本 0、1 根本解不出来。
        let bytes = tiny_mp4(&[3]);
        let index = Mp4Index::parse(&bytes).expect("解析");
        let err = index
            .keyframe_at_or_before(1)
            .expect_err("没有前驱同步样本必须报错");
        assert!(matches!(err, MediaError::Mp4Malformed { .. }), "{err:?}");
        assert!(err.to_string().contains("同步样本"), "{err}");
        // 目标在同步样本之后 ⇒ 正常。
        assert_eq!(index.keyframe_at_or_before(2).expect("同步样本"), 2);
    }

    /// 没有 `stss` ⇒ **全是同步样本**（窗口就是目标自己，不是整段）。
    #[test]
    fn without_stss_every_sample_is_a_sync_sample() {
        let bytes = tiny_mp4(&[]);
        let index = Mp4Index::parse(&bytes).expect("解析");
        assert_eq!(index.sync_count(), 0);
        for sample in 0..4 {
            assert!(index.is_sync(sample));
        }
        let window = index.window_for_time_micros(34_000).expect("窗口");
        assert_eq!((window.target, window.keyframe, window.last), (1, 1, 1));
        assert_eq!(window.bytes, 50, "只取那一帧的字节");
    }

    /// **B 帧重排**（`ctts`）：呈现顺序 ≠ 解码顺序，窗口取"保守但不会漏"的那一端。
    #[test]
    fn composition_offsets_reorder_presentation_and_widen_the_window_conservatively() {
        // 解码顺序：I0 P4 B1 B2 B3 ⇒ dts = [0, 512, 1024, 1536, 2048]，
        // 呈现时刻 = [0, 2048, 512, 1024, 1536]（P4 先解、后显示）。
        let dts = vec![0i64, 512, 1024, 1536, 2048];
        let ctts = vec![
            CttsRun {
                count: 1,
                offset: 0,
            },
            CttsRun {
                count: 1,
                offset: 1536,
            },
            CttsRun {
                count: 3,
                offset: -512,
            },
        ];
        let pts = apply_ctts(&dts, &ctts).expect("ctts");
        assert_eq!(pts, vec![0, 2048, 512, 1024, 1536]);
        let (order, prefix_max, position) = build_pts_order(&pts, &ctts);
        assert_eq!(
            order,
            vec![0, 2, 3, 4, 1],
            "呈现顺序：I0(样本0) → B1 → B2 → B3 → P4(样本1)"
        );
        assert_eq!(prefix_max, vec![0, 2, 3, 4, 4]);
        assert_eq!(position, vec![0, 4, 1, 2, 3]);

        // 借一个 5 个样本的字节形状，换上这份 B 帧时间线（时间映射与字节窗口分开验）。
        let bytes = tiny_mp4_with(&[100, 50, 60, 70, 80], &[1, 2, 4]);
        let mut index = Mp4Index::parse(&bytes).expect("解析");
        assert_eq!(index.sample_count(), 5);
        index.dts = dts;
        index.pts = pts;
        index.pts_order = order;
        index.pts_prefix_max = prefix_max;
        index.pts_position = position;
        // 呈现时刻 512 tick（B1）⇒ 目标是样本 2；解到 2 就够（I0、P4、B1 都解过了）。
        assert_eq!(index.sample_at_pts(512).expect("目标"), 2);
        assert_eq!(index.last_needed_sample(2).expect("解到哪"), 2);
        // 呈现时刻 1024 tick（B2）⇒ 目标样本 3，解到 3。
        assert_eq!(index.sample_at_pts(1024).expect("目标"), 3);
        assert_eq!(index.last_needed_sample(3).expect("解到哪"), 3);
        // 呈现时刻 2048 tick（P4，解码序号 1）⇒ B1..B3 在它前面呈现 ⇒ 必须解到样本 4（保守）。
        assert_eq!(index.sample_at_pts(2048).expect("目标"), 1);
        assert_eq!(index.last_needed_sample(1).expect("解到哪"), 4);
    }

    /// 分片 MP4、缺 `moov`、非恒等编辑列表、缺视频轨 ⇒ 都显式失败。
    #[test]
    fn unsupported_and_malformed_files_fail_loudly() {
        let mut fragmented = boxed(b"ftyp", b"isom");
        fragmented.extend_from_slice(&boxed(b"moof", &[0; 8]));
        let err = Mp4Index::parse(&fragmented).expect_err("分片 MP4 必须拒绝");
        assert!(matches!(err, MediaError::Mp4Unsupported { .. }), "{err:?}");
        assert!(err.to_string().contains("moof"), "{err}");

        let err = Mp4Index::parse(&boxed(b"ftyp", b"isom")).expect_err("缺 moov 必须报错");
        assert!(matches!(err, MediaError::Mp4IndexMissing { .. }), "{err:?}");

        // 非恒等编辑列表：media_time = 512 ⇒ 拒绝（按错的轴取字节会静默错位）。
        let mut elst_body = u32s(&[1]);
        elst_body.extend_from_slice(&u32s(&[2048, 512, 0, 1, 0]));
        let trak = boxed(
            b"trak",
            &boxed(b"edts", &boxed(b"elst", &full(0, &elst_body))),
        );
        let err =
            check_edit_list(&trak, only_box(&trak, b"trak")).expect_err("平移的编辑列表必须拒绝");
        assert!(matches!(err, MediaError::Mp4Unsupported { .. }), "{err:?}");
        assert!(err.to_string().contains("media_time"), "{err}");
        // 恒等的编辑列表可以通过。
        let mut identity_body = u32s(&[1]);
        identity_body.extend_from_slice(&u32s(&[2048, 0, 0, 1, 0]));
        let identity = boxed(
            b"trak",
            &boxed(b"edts", &boxed(b"elst", &full(0, &identity_body))),
        );
        check_edit_list(&identity, only_box(&identity, b"trak")).expect("恒等编辑列表必须通过");

        // 没有视频轨（hdlr = soun）。
        let mut mdia_payload = boxed(b"mdhd", &full(0, &u32s(&[0, 0, 44100, 1000])));
        let mut body = vec![0u8; 4];
        body.extend_from_slice(b"soun");
        body.extend_from_slice(&[0u8; 12]);
        mdia_payload.extend_from_slice(&boxed(b"hdlr", &full(0, &body)));
        let mut sound = boxed(b"ftyp", b"isom");
        sound.extend_from_slice(&boxed(
            b"moov",
            &boxed(b"trak", &boxed(b"mdia", &mdia_payload)),
        ));
        let err = Mp4Index::parse(&sound).expect_err("没有视频轨必须报错");
        assert!(matches!(err, MediaError::Mp4Unsupported { .. }), "{err:?}");
    }

    /// **L2 属性**：任意合法表下，窗口自洽（不越界、端点真实、单调）。
    mod window_properties {
        use super::*;
        use proptest::prelude::*;

        fn tables() -> impl Strategy<Value = (Vec<u32>, Vec<u32>, Vec<u32>)> {
            // (每个样本的字节数, 每个样本的时长 tick, 同步样本的 1-based 序号)
            (
                proptest::collection::vec(1u32..5000, 1..40),
                proptest::collection::vec(1u32..2000, 1..40),
                proptest::collection::vec(1u32..40, 0..6),
            )
        }

        /// 用三张表造一个索引（**唯一**的构造路径：属性判据与回归判据共用一份，
        /// 免得"判据里的夹具"与"属性里的夹具"各自漂移）。
        pub(super) fn index_from(
            sizes: &[u32],
            deltas: &[u32],
            sync_raw: &[u32],
            timescale: u32,
        ) -> (Mp4Index, u32) {
            let count = u32::try_from(sizes.len().min(deltas.len())).expect("样本数");
            let sizes = &sizes[..count as usize];
            let deltas = &deltas[..count as usize];
            // 造表：`stts` 每个样本一条游程（VFR 的极端形态）。
            let mut stts_body = u32s(&[count]);
            for delta in deltas {
                stts_body.extend_from_slice(&u32s(&[1, *delta]));
            }
            let stts = parse_stts(&full(0, &stts_body)).expect("stts");
            let dts = expand_dts(&stts, count).expect("展开");
            let pts = dts.clone();
            let sizes_u64: Vec<u64> = sizes.iter().map(|size| u64::from(*size)).collect();
            let offsets = compute_offsets(
                &sizes_u64,
                &[StscRun {
                    first_chunk: 1,
                    samples_per_chunk: count,
                }],
                &[0],
            )
            .expect("偏移");
            let sync: Vec<u32> = {
                let mut list: Vec<u32> = sync_raw
                    .iter()
                    .filter(|value| **value >= 1 && **value <= count)
                    .map(|value| value - 1)
                    .collect();
                list.sort_unstable();
                list.dedup();
                list
            };
            let index = Mp4Index {
                timescale,
                sizes: sizes_u64,
                offsets,
                stts,
                dts,
                pts,
                sync,
                pts_order: Vec::new(),
                pts_prefix_max: Vec::new(),
                pts_position: Vec::new(),
            };
            (index, count)
        }

        proptest! {
            #[test]
            fn windows_are_self_consistent(
                (sizes, deltas, sync_raw) in tables(),
                timescale in 1u32..90_000,
                probe_micros in 0i64..10_000_000,
            ) {
                let count = u32::try_from(sizes.len().min(deltas.len())).unwrap_or(0);
                prop_assume!(count > 0);
                let (index, count) = index_from(&sizes, &deltas, &sync_raw, timescale);

                // 表可能自相矛盾（例如目标之前没有同步样本）⇒ 那时**必须**是一条
                // `Mp4Malformed`，而且不许产出窗口；能产出窗口时，恒等式必须成立。
                match index.window_for_time_micros(probe_micros) {
                    Ok(window) => {
                        // ① 目标在窗口内，端点有序。
                        prop_assert!(window.keyframe <= window.last);
                        prop_assert!(window.target <= window.last);
                        // ② 窗口端点是真实的样本端点。
                        let first = index.sample(window.keyframe).expect("首样本");
                        let last = index.sample(window.last).expect("末样本");
                        prop_assert_eq!(window.start_offset, first.offset);
                        prop_assert_eq!(window.end_offset, last.offset + last.size - 1);
                        prop_assert_eq!(window.bytes, window.end_offset - window.start_offset + 1);
                        prop_assert_eq!(window.samples, window.last - window.keyframe + 1);
                        // ③ 窗口左端真的是同步样本（这条是本轮抓到真实缺陷的那一条）。
                        prop_assert!(index.is_sync(window.keyframe));
                        // ④ 单调：时刻往后，窗口右端不会倒退。
                        let later = index
                            .window_for_time_micros(probe_micros.saturating_add(500_000))
                            .expect("窗口");
                        prop_assert!(later.last >= window.last);
                        // ⑤ 覆盖整个时长：**表尾之后**的时刻拿到最后一个样本。
                        //
                        // ⚠️ 这里原来写的是 `i64::from(u32::MAX)` 微秒（≈ 4295 秒），并把
                        //    "它很大"当成了"它在表尾之后" —— **那是错的**（B-82）：
                        //    表有多长取决于 `ticks / timescale` 秒，而 timescale 可以小到 1，
                        //    于是 8591 tick 的表有 **8591 秒**长 ⇒ 4295 秒落在**中间**，
                        //    `target` 是中间那个样本，而不是最后一个。这个属性因此**偶发红**
                        //    （timescale 小到 ~5 以下才会撞上，约 0.4%/例；1024 例一轮约 4%）。
                        //    现在按**相对表长**算：表尾再多给一秒。
                        let total_ticks: i64 = deltas.iter().map(|delta| i64::from(*delta)).sum();
                        let beyond_end_micros = index
                            .ticks_to_micros(total_ticks)
                            .saturating_add(1_000_000);
                        let huge = index
                            .window_for_time_micros(beyond_end_micros)
                            .expect("窗口");
                        prop_assert_eq!(huge.target, count - 1);
                    }
                    Err(err) => {
                        prop_assert!(
                            matches!(err, MediaError::Mp4Malformed { .. }),
                            "只允许「表自相矛盾」这一类失败：{:?}",
                            err
                        );
                    }
                }
            }
        }

        /// **B-82 的确定性回归**：把那条偶发红的属性失败钉成一条永远会跑的判据。
        ///
        /// 输入取自 proptest 报出的最小反例（`timescale = 1`，8 个样本，
        /// `probe_micros = i64::from(u32::MAX)`）。它同时钉住两件**看起来矛盾**的事：
        ///
        /// - 探 4295 秒（"很大的微秒数"）在这张 **8591 秒**长的表里落在**中间** ⇒ 第 2 个样本；
        /// - 探**表尾之后**才拿到最后一个样本。
        ///
        /// 也就是说 `target == count - 1` 的前提是"时刻 ≥ 表尾"，而**不是**"数字很大"——
        /// 这正是原属性写错的地方（它偶发红，扫过 1024 例的run有约 96% 的概率看不见它）。
        #[test]
        fn a_large_micros_value_is_not_the_same_as_past_the_end() {
            let sizes = [1u32; 10];
            let deltas = [1793u32, 1028, 1519, 871, 765, 1278, 1336, 1];
            let (index, count) = index_from(&sizes, &deltas, &[], 1);
            assert_eq!(count, 8, "夹具自检：8 个样本");
            let total_ticks: i64 = deltas.iter().map(|delta| i64::from(*delta)).sum();
            assert_eq!(total_ticks, 8591, "夹具自检：表长 8591 tick");
            assert_eq!(
                index.ticks_to_micros(total_ticks),
                8_591_000_000,
                "夹具自检：timescale = 1 ⇒ 表长 8591 **秒**（比 u32::MAX 微秒大得多）"
            );

            // ① "很大的微秒数"落在表中间（原属性就是在这里把结论写错的）。
            let mid = index
                .window_for_time_micros(i64::from(u32::MAX))
                .expect("窗口");
            assert_eq!(
                mid.target, 2,
                "4295 秒在这张 8591 秒的表里是第 2 个样本 —— 它**不是**表尾之后（B-82）"
            );
            assert_ne!(mid.target, count - 1, "而原属性正是把这两件事当成了同一件");

            // ② 表尾之后：拿到最后一个样本（原属性想说的那件事，写法要对）。
            let beyond = index.ticks_to_micros(total_ticks).saturating_add(1_000_000);
            let huge = index.window_for_time_micros(beyond).expect("窗口");
            assert_eq!(huge.target, count - 1);
            // ③ 边界钉子：恰好落在表尾那一 micros 也应当是最后一个样本。
            let at_end = index.window_for_time_micros(index.ticks_to_micros(total_ticks));
            assert_eq!(at_end.expect("窗口").target, count - 1);
        }
    }
}
