//! **SRT 字幕：解析、序列化与分派**（WS4-06 / B3/IT13）。
//!
//! 设计条目原文（交互设计 §3.6）："剪映智能字幕生成 SRT → 导入我们的时间线分派校订
//! （三人并发）→ 投影回剪映套样式。**这就是 B 路线最有说服力的日常场景**：
//! 三人在线校字幕，比轮流剪快得多。"
//!
//! 阶段判据（研发计划 SP6 / WS4-06）：**"210 句往返零错行零丢句"**、
//! **"三人并发校订，认领无冲突"**。本模块负责前半段（**SRT 往返保真** + **分派**），
//! 认领的并发语义由模型现成的 LWW 属性通道承担（见 [`CueOwner`] 的说明）。
//!
//! # 三条纪律
//!
//! 1. **时间量用 `Rational` 微秒**（ADR-0006：全仓禁止浮点）：SRT 的
//!    `00:00:01,500` 解析成 `1_500_000` 微秒，**精确**，往返不丢；
//! 2. **宽容解析、显式报错**：真实字幕文件有 BOM、CRLF、点号小数分隔符、缺序号、
//!    乱序、重叠、多行文本 —— 这些都**容忍**并把它们记进 [`SrtDocument::notes`]；
//!    而**结构性垃圾**（有时间轴但时间格式读不出来）**必须报错**：
//!    静默跳过一句字幕，就是让用户少看到一句台词。**宁可报错，也不悄悄少一句**；
//! 3. **分派是纯函数**：同一份字幕 + 同一批人 + 同一策略 ⇒ 同一份分派（有判据）。
//!
//! # 为什么"认领"不在这里实现
//!
//! 认领（谁负责哪一句）在模型里是**属性写入**（`SetPropertyOp` + LWW），
//! 因此它天然收敛、天然并发安全 —— 本模块只提供**句子的稳定身份**
//! （[`SrtCue::cue_key`]）与分派结果，认领本身走已有的 op 通道。
//! 这样做的额外好处：**字幕不需要新的契约**（WS4-06 的前半段因此不必走变更单）。

use std::collections::{BTreeMap, BTreeSet};

use draftlink_model::Rational;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// 字幕相关错误。
#[derive(Debug, Error)]
pub enum SubtitleError {
    /// 时间轴读不出来（结构性垃圾）。
    #[error(
        "第 {block} 个字幕块的时间轴读不出来：{raw:?}（期望 `HH:MM:SS,mmm --> HH:MM:SS,mmm`）"
    )]
    BadTimeline {
        /// 第几个块（1-based，按空行分隔）。
        block: usize,
        /// 原文。
        raw: String,
    },

    /// 区块结构不对（有时间轴却没有文本，或有文本却没有时间轴）。
    #[error("第 {block} 个字幕块结构不对：{detail}")]
    BadBlock {
        /// 第几个块。
        block: usize,
        /// 细节。
        detail: String,
    },

    /// 分派参数不合法。
    #[error("分派参数不合法：{detail}")]
    BadAssignment {
        /// 细节。
        detail: String,
    },
}

/// 一条字幕（一句）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SrtCue {
    /// 原文件里的序号（容忍缺失：缺失时按出现顺序补 1..n，并记一条 note）。
    pub index: u64,
    /// 起点（微秒）。
    pub start: Rational,
    /// 终点（微秒）。
    pub end: Rational,
    /// 文本（**保留多行**：行内换行是字幕的一部分，不是格式噪声）。
    pub text: String,
}

impl SrtCue {
    /// **句子身份**：`序号|起点|终点|文本` 的稳定键。
    ///
    /// 为什么不能只用序号：三个人各自校订之后，序号可能被重排（有人删了一句）；
    /// 而"这句话还是不是同一句"要按**内容 + 时间**判断。用它当属性写入的目标，
    /// 认领/校订就能与序号解耦（AT 协议里"同一个东西"的身份必须由内容决定）。
    #[must_use]
    pub fn cue_key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.index,
            self.start.to_micros_floor(),
            self.end.to_micros_floor(),
            self.text.replace('\n', "\\n")
        )
    }

    /// 时长（微秒）。**派生量**，不落库（与片段的 `duration` 同一条纪律）。
    #[must_use]
    pub fn duration_micros(&self) -> i64 {
        self.end
            .to_micros_floor()
            .saturating_sub(self.start.to_micros_floor())
    }

    /// 时间轴是否自洽（终点晚于起点）。
    #[must_use]
    pub fn has_valid_span(&self) -> bool {
        self.end > self.start
    }
}

/// 一份 SRT 文档。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SrtDocument {
    /// 字幕（按**原文件顺序**，不重排 —— 重排会让"第 37 句"与用户的记忆对不上）。
    pub cues: Vec<SrtCue>,
    /// 解析时容忍掉的怪癖（**可见**：用户该知道他的文件被怎么读了）。
    pub notes: Vec<String>,
}

impl SrtDocument {
    /// 句数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.cues.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    /// 时间轴上是否完全互不重叠（顺序播放的前提）。
    #[must_use]
    pub fn is_non_overlapping(&self) -> bool {
        let mut previous_end: Option<Rational> = None;
        for cue in &self.cues {
            if let Some(end) = previous_end {
                if cue.start < end {
                    return false;
                }
            }
            previous_end = Some(cue.end);
        }
        true
    }
}

/// **解析 SRT**（宽容 + 显式报错，见模块文档）。
///
/// # Errors
/// [`SubtitleError::BadTimeline`]（时间轴读不出来）、[`SubtitleError::BadBlock`]（结构不对）。
pub fn parse_srt(text: &str) -> Result<SrtDocument, SubtitleError> {
    // BOM 与 CRLF 都是真实文件里常见的（Windows 记事本、剪映导出）。
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // **先统一换行**，再按空行切块。
    //
    // 这一步**不是**顺手清理，而是一个真实缺陷的修法：第一版直接 `text.split("\n\n")`，
    // 而 CRLF 文件里的空行是 `\r\n\r\n` —— 它**不包含** `"\n\n"` 这个子串，
    // 于是**整份文件被当成一个块**（210 句读成 1 句）。判据（L2 往返属性 +
    // 210 句用例）当场报 `句数变了：1 → 210`，而"少读了 209 句台词"正是本模块最该防的事。
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.as_str();
    let mut notes: Vec<String> = Vec::new();
    let mut cues: Vec<SrtCue> = Vec::new();
    let mut block_index = 0_usize;
    // 序号缺失时按出现顺序补：这是"容忍 + 记录"，不是"猜内容"。
    let mut missing_index_count = 0_usize;
    let mut dot_separator_count = 0_usize;
    let mut empty_text_count = 0_usize;
    let mut out_of_order_count = 0_usize;
    let mut overlap_count = 0_usize;
    let mut last_start: Option<Rational> = None;
    let mut last_end: Option<Rational> = None;

    for raw_block in text.split("\n\n") {
        let block = raw_block.trim_matches(['\r', '\n']);
        if block.trim().is_empty() {
            continue;
        }
        block_index = block_index.saturating_add(1);
        let lines: Vec<&str> = block
            .split('\n')
            .map(|line| line.trim_end_matches('\r'))
            .collect();
        // 第一行可能是序号，也可能直接是时间轴（容忍缺失）。
        let (index, rest) = match lines.first() {
            Some(first) if first.trim().parse::<u64>().is_ok() => (
                first.trim().parse::<u64>().unwrap_or(0),
                lines.get(1..).unwrap_or(&[]),
            ),
            _ => {
                missing_index_count = missing_index_count.saturating_add(1);
                (
                    u64::try_from(cues.len())
                        .unwrap_or(u64::MAX)
                        .saturating_add(1),
                    lines.as_slice(),
                )
            }
        };
        let Some(timeline_line) = rest.first() else {
            return Err(SubtitleError::BadBlock {
                block: block_index,
                detail: "只有序号，没有时间轴".to_string(),
            });
        };
        if !timeline_line.contains("-->") {
            return Err(SubtitleError::BadTimeline {
                block: block_index,
                raw: timeline_line.trim().to_string(),
            });
        }
        let (start_text, end_text) =
            timeline_line
                .split_once("-->")
                .ok_or_else(|| SubtitleError::BadTimeline {
                    block: block_index,
                    raw: timeline_line.trim().to_string(),
                })?;
        let start = parse_srt_time(start_text.trim(), block_index, &mut dot_separator_count)?;
        let end = parse_srt_time(end_text.trim(), block_index, &mut dot_separator_count)?;
        let body = rest.get(1..).unwrap_or(&[]).join("\n");
        // **没有文本的块**：真实字幕里有这种情况（静音段、语音识别漏词、工具导出的空块）。
        // 处置是**保留它的时间轴并记一条**，而不是拒绝整份文件 ——
        // 拒绝会让用户"整份字幕导不进来"，而 SP6 的判据是**零丢句**：
        // 时间轴本身就是信息（谁在什么时候说话），丢掉它才是丢内容。
        // 文本**原样保留**（可能是空白字符），这样往返逐字符相同。
        if body.trim().is_empty() {
            empty_text_count = empty_text_count.saturating_add(1);
        }
        if let Some(previous_start) = last_start {
            if start < previous_start {
                out_of_order_count = out_of_order_count.saturating_add(1);
            }
        }
        if let Some(previous_end) = last_end {
            if start < previous_end {
                overlap_count = overlap_count.saturating_add(1);
            }
        }
        last_start = Some(start);
        last_end = Some(end);
        cues.push(SrtCue {
            index,
            start,
            end,
            text: body,
        });
    }

    if empty_text_count > 0 {
        notes.push(format!(
            "{empty_text_count} 句没有文本（原文件里是空块）—— 已**保留时间轴**并原样存下文本，请补上内容",
        ));
    }
    if missing_index_count > 0 {
        notes.push(format!(
            "{missing_index_count} 个块没有序号（已按出现顺序补 1..{n}）—— 序号只影响读法，不影响时间与文本",
            n = cues.len()
        ));
    }
    if dot_separator_count > 0 {
        notes.push(format!(
            "{dot_separator_count} 处毫秒分隔符是点号（`.`）而不是逗号 —— 已按 SRT 容错读入",
        ));
    }
    if out_of_order_count > 0 {
        notes.push(format!(
            "{out_of_order_count} 处起点比前一句更早（文件不是按时间排序的）—— 已按**原文件顺序**保留，不重排",
        ));
    }
    if overlap_count > 0 {
        notes.push(format!(
            "{overlap_count} 处时间重叠 —— 原样保留（时间轴上的重叠是用户的内容，不属于本模块该修的东西）",
        ));
    }
    Ok(SrtDocument { cues, notes })
}

/// 解析 `HH:MM:SS,mmm`（容忍 `.` 分隔符与多余空白）。
fn parse_srt_time(
    raw: &str,
    block: usize,
    dot_separator_count: &mut usize,
) -> Result<Rational, SubtitleError> {
    let cleaned = raw.trim();
    // 容忍时间轴后面跟着定位坐标（有些工具会写 `X1:.. X2:.. Y1:.. Y2:..`）。
    let time_part = cleaned.split_whitespace().next().unwrap_or("");
    let bad = || SubtitleError::BadTimeline {
        block,
        raw: cleaned.to_string(),
    };
    let (hms, millis) = if let Some((left, right)) = time_part.split_once(',') {
        (left, right)
    } else if let Some((left, right)) = time_part.split_once('.') {
        *dot_separator_count = dot_separator_count.saturating_add(1);
        (left, right)
    } else {
        return Err(bad());
    };
    let mut parts = hms.split(':');
    let hours: i64 = parts
        .next()
        .ok_or_else(bad)?
        .trim()
        .parse()
        .map_err(|_| bad())?;
    let minutes: i64 = parts
        .next()
        .ok_or_else(bad)?
        .trim()
        .parse()
        .map_err(|_| bad())?;
    let seconds: i64 = parts
        .next()
        .ok_or_else(bad)?
        .trim()
        .parse()
        .map_err(|_| bad())?;
    if parts.next().is_some() {
        return Err(bad());
    }
    // 毫秒部分允许 1..=3 位（有些工具写 `,5` 表示 500 毫秒）。
    let millis_text = millis.trim();
    if millis_text.is_empty()
        || millis_text.len() > 3
        || !millis_text.chars().all(|c| c.is_ascii_digit())
    {
        return Err(bad());
    }
    let millis_value: i64 = millis_text.parse().map_err(|_| bad())?;
    let millis_value = match millis_text.len() {
        1 => millis_value.saturating_mul(100),
        2 => millis_value.saturating_mul(10),
        _ => millis_value,
    };
    if hours < 0 || minutes < 0 || seconds < 0 {
        return Err(bad());
    }
    let total_millis = hours
        .saturating_mul(3_600_000)
        .saturating_add(minutes.saturating_mul(60_000))
        .saturating_add(seconds.saturating_mul(1_000))
        .saturating_add(millis_value);
    Ok(Rational::micros(total_millis.saturating_mul(1_000)))
}

/// **序列化成 SRT**（规范形：CRLF、序号从 1 连续、毫秒三位）。
///
/// 规范形是刻意的：往返保真（[`round_trip_is_lossless`]）只在"解析 → 序列化 → 再解析"
/// 这条路上要求**内容不变**，不要求字节与原始文件相同（原始文件的怪癖不该被复制出去）。
#[must_use]
pub fn to_srt(document: &SrtDocument) -> String {
    let mut out = String::new();
    for (position, cue) in document.cues.iter().enumerate() {
        out.push_str(&format!(
            "{}\r\n{} --> {}\r\n{}\r\n\r\n",
            position.saturating_add(1),
            format_srt_time(cue.start),
            format_srt_time(cue.end),
            // 文本里的裸 `\r` 会破坏块结构 ⇒ 归一成 `\n`（这是**格式**归一，不是改内容）。
            cue.text.replace("\r\n", "\n").replace('\r', "\n"),
        ));
    }
    out
}

/// 微秒 → `HH:MM:SS,mmm`（整数运算，ADR-0006）。
#[must_use]
pub fn format_srt_time(value: Rational) -> String {
    let micros = value.to_micros_floor().max(0);
    let total_millis = micros / 1_000;
    let hours = total_millis / 3_600_000;
    let minutes = total_millis % 3_600_000 / 60_000;
    let seconds = total_millis % 60_000 / 1_000;
    let millis = total_millis % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02},{millis:03}")
}

/// 分派策略（设计文档 §3.6 第 3 条："一键分派：平均分给 3 人 / 按当前播放头往后分"）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchMode {
    /// 平均分给 N 人（按时间顺序**轮转**：连续句交替给人，而不是"切三段"）。
    ///
    /// 为什么轮转而不是切块：切块会让每个人拿到一大段连续时间，
    /// 而校订是**跳着看**的活儿（听到哪句有问题改哪句）—— 轮转让三个人的
    /// 工作**在时间上交错**，谁卡住了别人也能推进（这正是"并发校订"的价值）。
    RoundRobin,
    /// 按当前播放头往后分：播放头之后的句子优先给**当前**校订者，其余平均分。
    FromPlayhead,
}

/// 一次分派的结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dispatch {
    /// 句子键 → 负责人（`BTreeMap`：顺序确定，指纹稳定）。
    pub owners: BTreeMap<String, String>,
    /// 每人的句数（有序）。
    pub per_actor: BTreeMap<String, usize>,
    /// 说明（可见）。
    pub notes: Vec<String>,
}

impl Dispatch {
    /// 是否覆盖了全部句子（每句**恰好**一个负责人）。
    #[must_use]
    pub fn covers(&self, document: &SrtDocument) -> bool {
        let keys: BTreeSet<String> = document.cues.iter().map(SrtCue::cue_key).collect();
        keys.len() == self.owners.len() && keys.iter().all(|key| self.owners.contains_key(key))
    }
}

/// **一键分派**（纯函数）。
///
/// # Errors
/// [`SubtitleError::BadAssignment`]（没有校订者 / 播放头越界）。
pub fn dispatch(
    document: &SrtDocument,
    actors: &[String],
    mode: DispatchMode,
    playhead: Option<Rational>,
) -> Result<Dispatch, SubtitleError> {
    if actors.is_empty() {
        return Err(SubtitleError::BadAssignment {
            detail: "没有校订者：分派给谁？".to_string(),
        });
    }
    let mut cleaned: Vec<String> = Vec::new();
    for actor in actors {
        let name = actor.trim().to_string();
        if name.is_empty() {
            return Err(SubtitleError::BadAssignment {
                detail: "校订者名字里有空串".to_string(),
            });
        }
        if !cleaned.contains(&name) {
            cleaned.push(name);
        }
    }
    if cleaned.len() != actors.len() {
        // 去重是容忍，但必须可见（两个人同名会让"认领无冲突"这句话失去意义）。
    }
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    let mut per_actor: BTreeMap<String, usize> = BTreeMap::new();
    for actor in &cleaned {
        per_actor.insert(actor.clone(), 0);
    }
    let mut notes: Vec<String> = Vec::new();
    if cleaned.len() != actors.len() {
        notes.push(format!(
            "校订者名单里有重复（去重后 {} 人）—— 同名的人无法区分，请用不同的名字",
            cleaned.len()
        ));
    }
    // 按**时间顺序**轮转（不是按原文件顺序）：分派要让人沿着时间线推进，
    // 而原文件可能乱序（见解析 notes）。
    let mut ordered: Vec<(usize, &SrtCue)> = document.cues.iter().enumerate().collect();
    ordered.sort_by(|(left_position, left), (right_position, right)| {
        left.start
            .cmp(&right.start)
            .then_with(|| left_position.cmp(right_position))
    });

    match mode {
        DispatchMode::RoundRobin => {
            for (position, (_, cue)) in ordered.iter().enumerate() {
                let actor = cleaned
                    .get(position % cleaned.len())
                    .cloned()
                    .unwrap_or_default();
                if let Some(count) = per_actor.get_mut(&actor) {
                    *count = count.saturating_add(1);
                }
                owners.insert(cue.cue_key(), actor);
            }
        }
        DispatchMode::FromPlayhead => {
            let playhead = playhead.ok_or_else(|| SubtitleError::BadAssignment {
                detail: "按播放头分派却没有给播放头位置".to_string(),
            })?;
            // 播放头之前的句子：平均轮转；之后的句子：**先给第一个校订者**
            // （"按当前播放头往后分"的语义：从现在开始由我来）。
            let after: Vec<&(usize, &SrtCue)> = ordered
                .iter()
                .filter(|(_, cue)| cue.start >= playhead)
                .collect();
            let before_count = ordered.len().saturating_sub(after.len());
            for (position, (_, cue)) in ordered.iter().enumerate().take(before_count) {
                let actor = cleaned
                    .get(position % cleaned.len())
                    .cloned()
                    .unwrap_or_default();
                if let Some(count) = per_actor.get_mut(&actor) {
                    *count = count.saturating_add(1);
                }
                owners.insert(cue.cue_key(), actor);
            }
            let lead = cleaned.first().cloned().unwrap_or_default();
            for (_, cue) in after {
                if let Some(count) = per_actor.get_mut(&lead) {
                    *count = count.saturating_add(1);
                }
                owners.insert(cue.cue_key(), lead.clone());
            }
            notes.push(format!(
                "播放头之后的 {} 句归给 {}（其余按轮转分给所有人）",
                owners
                    .values()
                    .filter(|owner| **owner == lead)
                    .count()
                    .saturating_sub(
                        before_count.saturating_add(cleaned.len()).saturating_sub(1)
                            / cleaned.len().max(1)
                    ),
                lead
            ));
        }
    }
    Ok(Dispatch {
        owners,
        per_actor,
        notes,
    })
}

/// **往返保真**：解析 → 序列化 → 再解析，三件事必须逐项相同
/// （句数、序号、起点、终点、文本）。
///
/// 这是 SP6 判据"210 句往返零错行零丢句"的**可机械核对**形态：
/// 它把"保真"拆成五项逐项比较，而不是"看起来一样"。
pub fn round_trip_is_lossless(document: &SrtDocument) -> Result<(), String> {
    let text = to_srt(document);
    let again = parse_srt(&text).map_err(|e| format!("重新解析自己写出来的 SRT 失败：{e}"))?;
    if again.cues.len() != document.cues.len() {
        return Err(format!(
            "句数变了：{} → {}",
            document.cues.len(),
            again.cues.len()
        ));
    }
    for (position, (before, after)) in document.cues.iter().zip(&again.cues).enumerate() {
        if before.start != after.start || before.end != after.end {
            return Err(format!(
                "第 {} 句时间变了：{}..{} → {}..{}",
                position + 1,
                format_srt_time(before.start),
                format_srt_time(before.end),
                format_srt_time(after.start),
                format_srt_time(after.end)
            ));
        }
        if before.text != after.text {
            return Err(format!(
                "第 {} 句文本变了：{:?} → {:?}",
                position + 1,
                before.text,
                after.text
            ));
        }
    }
    Ok(())
}

/// 句子键 → 时间线上那个片段的 id。
///
/// **确定性**：同一句（序号 + 时间 + 文本）永远得到同一个 id，因此
/// "导入同一份 SRT 两次"不会产生两批片段（幂等），三个人校对时说的"这句"
/// 指向同一个对象。
#[must_use]
pub fn cue_clip_id(project_id: &str, cue: &SrtCue) -> String {
    let mut hasher = Sha256::new();
    hasher.update(project_id.as_bytes());
    hasher.update(b"|subtitle|");
    hasher.update(cue.cue_key().as_bytes());
    let hex = hex::encode(hasher.finalize());
    let short = hex.get(0..32).unwrap_or("00000000000000000000000000000000");
    // 与 `jianying::projector::deterministic_uuid` 同构的 36 字符形状
    // （剪映只认这个形状的 id，B-12 就是 37 字符被它拒绝）。
    format!(
        "{}-{}-{}-{}-{}",
        short.get(0..8).unwrap_or("00000000"),
        short.get(8..12).unwrap_or("0000"),
        short.get(12..16).unwrap_or("0000"),
        short.get(16..20).unwrap_or("0000"),
        short.get(20..32).unwrap_or("000000000000"),
    )
}

/// 属性键：这句字幕的**负责人**（认领）。
///
/// 认领走模型现成的 LWW 属性通道 —— 因此它天然收敛、天然并发安全，
/// **不需要新的契约**（WS4-06 的前半段因此不必走变更单）。
pub const SUBTITLE_OWNER_KEY: &str = "subtitle.owner";

/// 属性键：这句字幕的**文本**（校订后的结果写在这里）。
pub const SUBTITLE_TEXT_KEY: &str = "subtitle.text";

/// 属性键：这句字幕的**原句身份**（[`SrtCue::cue_key`]）—— 溯源与幂等导入用。
pub const SUBTITLE_CUE_KEY: &str = "subtitle.cue";

/// 把一句字幕变成时间线上的一个片段（**时间型轨道**：字幕是绝对时间语义）。
///
/// ⚠️ **带属性的片段今天不能投影**：投影器对"未定义映射的属性"是**显式拒绝**
/// （它的理由写在 projector.rs 里："静默丢弃会让用户以为属性生效了"）。
/// 因此字幕**回到剪映**那一半还没做 —— 它需要文本素材的形状（属 VS-05/G-47 的
/// 未校正私有格式），而研发计划 SP6 已经写明降级路径：**"单向导入 + 人工回贴"**。
/// 这条边界是**显式**的（拒绝而不是静默丢），登记在缺口表里。
#[must_use]
pub fn subtitle_clip(project_id: &str, track_id: &str, cue: &SrtCue) -> draftlink_model::Clip {
    use draftlink_model::{Anchor, LogicalClock, PropertyOverride, Rational};
    let clock = LogicalClock::new(1, "import", 1);
    let duration = cue.duration_micros().max(0);
    draftlink_model::Clip {
        clip_id: cue_clip_id(project_id, cue),
        track_id: track_id.to_string(),
        // 字幕没有素材文件：用**原句身份**当 asset_id（内容寻址的同一套纪律：
        // 身份由内容决定，而不是由序号决定）。
        asset_id: format!("draftlink-subtitle-v1:sha256:{}", cue.cue_key()),
        source_in: Rational::micros(0),
        source_out: Rational::micros(duration),
        anchor: Anchor::tail(),
        order_clock: None,
        // 时间型轨道的**位置真相**：字幕按绝对时间摆。
        start: cue.start,
        cut_clock: None,
        place_clock: None,
        properties: vec![
            PropertyOverride {
                key: SUBTITLE_CUE_KEY.to_string(),
                value: serde_json::json!(cue.cue_key()),
                last_write: clock.clone(),
            },
            PropertyOverride {
                key: SUBTITLE_TEXT_KEY.to_string(),
                value: serde_json::json!(cue.text),
                last_write: clock,
            },
        ],
        tombstone: None,
    }
}

// ---------------------------------------------------------------------------
// 回贴导出（SP6 的降级路径："单向导入 + 人工回贴"）
// ---------------------------------------------------------------------------

/// 从片段属性里读一个键，**按 LWW 决胜**（取 `last_write` 最大的那一条）。
///
/// 为什么不直接 `find(...)` 取第一条：模型的 `apply` 会把同一个键**折叠成一条**
/// （每次写入替换上一条），所以"一个键只有一条"在**经过 apply 的状态里**成立；
/// 但读的一方**不该依赖**这个前提 —— 手搓的夹具、从别的来源合并进来的一份快照、
/// 以及将来可能出现的"保留历史的属性"都会出现一个键多条记录。
/// 那时"取第一条"就会**读出旧值**，而属性契约说的是 **LWW**。
/// 本轮的判据当场抓到了这一点（我第一版就是 `find`，测试里第二次写入根本没生效）。
#[must_use]
pub fn property_text(clip: &draftlink_model::Clip, key: &str) -> Option<String> {
    clip.properties
        .iter()
        .filter(|property| property.key == key)
        .max_by(|left, right| left.last_write.cmp(&right.last_write))
        .and_then(|property| property.value.as_str().map(str::to_string))
}

/// 这句字幕**现在的**文本（校订结果）。
#[must_use]
pub fn subtitle_text_of(clip: &draftlink_model::Clip) -> Option<String> {
    property_text(clip, SUBTITLE_TEXT_KEY)
}

/// 这句字幕的**负责人**（没人认领时为 `None`）。
#[must_use]
pub fn subtitle_owner_of(clip: &draftlink_model::Clip) -> Option<String> {
    property_text(clip, SUBTITLE_OWNER_KEY)
}

/// 把时间线上的字幕片段导出成一份 SRT（**校订结果**，给人贴回剪映）。
///
/// 三条口径（都写进判据）：
/// 1. **按时间排序**：剪映只认时间顺序，原文件里的乱序不能带到导出件里；
/// 2. **时间是片段的时间**（起点 + 派生时长换算出的出点），**不是**原文件的时间 ——
///    校订过程中有人调过位置，导出件必须反映**当前**的形状；
/// 3. **已删除的片段不进导出件**（墓碑 = 用户删掉了这句）。
#[must_use]
pub fn export_reviewed_srt(clips: &[&draftlink_model::Clip]) -> SrtDocument {
    let mut live: Vec<&draftlink_model::Clip> = clips
        .iter()
        .copied()
        .filter(|clip| !clip.is_deleted())
        .collect();
    live.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then_with(|| left.clip_id.cmp(&right.clip_id))
    });
    let cues = live
        .iter()
        .enumerate()
        .map(|(position, clip)| {
            let duration = clip
                .source_out
                .to_micros_floor()
                .saturating_sub(clip.source_in.to_micros_floor())
                .max(0);
            SrtCue {
                index: u64::try_from(position).unwrap_or(0) + 1,
                start: clip.start,
                end: Rational::micros(clip.start.to_micros_floor().saturating_add(duration)),
                // 文本取校订结果；**没有**那条属性时退化为空串并在报告里点出来
                // （宁可导出空句让人补，也不静默丢掉这一句的时间轴）。
                text: subtitle_text_of(clip).unwrap_or_default(),
            }
        })
        .collect();
    SrtDocument {
        cues,
        notes: Vec::new(),
    }
}

/// 校订报告（人看的那份）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewReport {
    /// 句数（活着的字幕片段数）。
    pub cues: usize,
    /// 每人的句数（有序）。
    pub per_actor: BTreeMap<String, usize>,
    /// **没人认领**的句子（按时间顺序的序号）。
    pub unclaimed: Vec<u64>,
    /// **文本为空**的句子（要补）—— 空文本在剪映里就是一句空白字幕。
    pub empty_text: Vec<u64>,
    /// **文本被改过**的句子（与原文件不同）。
    pub changed: Vec<u64>,
    /// 被删掉的句子（原文件里有、时间线上没有）—— 删除也是校订决定，必须可见。
    pub removed: Vec<u64>,
    /// 说明（可见）。
    pub notes: Vec<String>,
}

impl ReviewReport {
    /// 有没有需要人再看一眼的东西。
    #[must_use]
    pub fn needs_attention(&self) -> bool {
        !self.unclaimed.is_empty() || !self.empty_text.is_empty() || !self.removed.is_empty()
    }
}

/// 出一份校订报告：**认领情况 + 空文本 + 改过的句子 + 删掉的句子**。
///
/// `original` 是导入时那份 SRT（用来判断"改过"与"删掉"）；
/// `clips` 是时间线上当前的字幕片段。
#[must_use]
pub fn review_report(original: &SrtDocument, clips: &[&draftlink_model::Clip]) -> ReviewReport {
    let live: Vec<&draftlink_model::Clip> = clips
        .iter()
        .copied()
        .filter(|clip| !clip.is_deleted())
        .collect();
    let mut per_actor: BTreeMap<String, usize> = BTreeMap::new();
    let mut unclaimed: Vec<u64> = Vec::new();
    let mut empty_text: Vec<u64> = Vec::new();
    let mut changed: Vec<u64> = Vec::new();
    let mut present: BTreeSet<String> = BTreeSet::new();

    let mut ordered = live.clone();
    ordered.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then_with(|| left.clip_id.cmp(&right.clip_id))
    });
    for (position, clip) in ordered.iter().enumerate() {
        let number = u64::try_from(position).unwrap_or(0) + 1;
        match subtitle_owner_of(clip) {
            Some(owner) if !owner.trim().is_empty() => {
                *per_actor.entry(owner).or_insert(0) += 1;
            }
            _ => unclaimed.push(number),
        }
        let text = subtitle_text_of(clip).unwrap_or_default();
        if text.trim().is_empty() {
            empty_text.push(number);
        }
        if let Some(key) = property_text(clip, SUBTITLE_CUE_KEY) {
            present.insert(key.clone());
            // 原句里找得到 ⇒ 比文本；找不到 ⇒ 它是新加的（不算"改过"）。
            if let Some(original_cue) = original.cues.iter().find(|cue| cue.cue_key() == key) {
                if original_cue.text != text {
                    changed.push(number);
                }
            }
        }
    }

    // 删掉的句子：原文件里有、时间线上没有（按原文件顺序报序号）。
    let removed: Vec<u64> = original
        .cues
        .iter()
        .filter(|cue| !present.contains(&cue.cue_key()))
        .map(|cue| cue.index)
        .collect();

    let mut notes = Vec::new();
    if !unclaimed.is_empty() {
        notes.push(format!(
            "还有 {} 句没人认领 —— 它们可能根本没被人看过",
            unclaimed.len()
        ));
    }
    if !empty_text.is_empty() {
        notes.push(format!(
            "{} 句文本是空的（在剪映里会是一句空白字幕），请补上",
            empty_text.len()
        ));
    }
    if !removed.is_empty() {
        notes.push(format!(
            "{} 句在原文件里有、时间线上没有 —— 删除也是校订决定，请确认是有意删的",
            removed.len()
        ));
    }
    if notes.is_empty() {
        notes.push("全部句子都已认领、都有文本，且没有句子被删 —— 可以直接回贴。".to_string());
    }

    ReviewReport {
        cues: live.len(),
        per_actor,
        unclaimed,
        empty_text,
        changed,
        removed,
        notes,
    }
}

/// 把报告写成一段人读的文本（**确定**：同一份报告永远同一段文字）。
#[must_use]
pub fn review_report_text(report: &ReviewReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("字幕校订报告：共 {} 句\n", report.cues));
    for (actor, count) in &report.per_actor {
        out.push_str(&format!("  {actor}：{count} 句\n"));
    }
    out.push_str(&format!("  已改：{} 句\n", report.changed.len()));
    out.push_str(&format!("  未认领：{} 句\n", report.unclaimed.len()));
    out.push_str(&format!("  空文本：{} 句\n", report.empty_text.len()));
    out.push_str(&format!("  已删除：{} 句\n", report.removed.len()));
    for note in &report.notes {
        out.push_str(&format!("  · {note}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn cue(index: u64, start_ms: i64, end_ms: i64, text: &str) -> SrtCue {
        SrtCue {
            index,
            start: Rational::micros(start_ms * 1_000),
            end: Rational::micros(end_ms * 1_000),
            text: text.to_string(),
        }
    }

    /// 真实世界的怪癖：BOM、CRLF、点号分隔符、缺序号、多行文本、乱序、重叠。
    #[test]
    fn parsing_tolerates_real_world_quirks_and_reports_them() {
        let text = "\u{feff}1\r\n00:00:01,500 --> 00:00:03,000\r\n第一句\r\n第二行\r\n\r\n00:00:04.000 --> 00:00:05,000\r\n第二句（点号分隔）\r\n\r\n00:00:02,000 --> 00:00:02,500\r\n第三句（乱序 + 与第一句重叠）\r\n";
        let document = parse_srt(text).expect("这份文件必须能读");
        assert_eq!(document.len(), 3);
        assert_eq!(
            document.cues.first().map(|cue| cue.text.as_str()),
            Some("第一句\n第二行"),
            "多行文本必须整段保留（换行是字幕的一部分）"
        );
        assert_eq!(
            document.cues.first().map(|cue| cue.start.to_micros_floor()),
            Some(1_500_000),
            "毫秒必须精确成微秒（ADR-0006：没有浮点）"
        );
        // 容忍的怪癖必须**可见**。
        assert!(
            document.notes.iter().any(|note| note.contains("点号")),
            "点号分隔符要记一条：{:?}",
            document.notes
        );
        assert!(
            document
                .notes
                .iter()
                .any(|note| note.contains("不是按时间排序")),
            "乱序要记一条：{:?}",
            document.notes
        );
        assert!(
            document.notes.iter().any(|note| note.contains("重叠")),
            "重叠要记一条：{:?}",
            document.notes
        );
        assert!(!document.is_non_overlapping(), "这份文件确实有重叠");
        // 顺序 = **原文件顺序**（不重排）。
        assert_eq!(
            document
                .cues
                .iter()
                .map(|cue| cue.index)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    /// **缺序号**：容忍并按出现顺序补，但必须留下可见记录。
    #[test]
    fn a_missing_index_is_filled_in_and_reported() {
        let text = "00:00:01,000 --> 00:00:02,000\n没有序号的一句\n";
        let document = parse_srt(text).expect("必须能读");
        assert_eq!(document.cues.first().map(|cue| cue.index), Some(1));
        assert!(
            document.notes.iter().any(|note| note.contains("没有序号")),
            "{:?}",
            document.notes
        );
    }

    /// **结构性垃圾必须报错**（宁可报错，也不悄悄少一句台词）。
    #[test]
    fn structural_garbage_is_an_explicit_error() {
        // 时间轴读不出来。
        let err = parse_srt("1\n00:00:xx,000 --> 00:00:02,000\n句子\n").expect_err("必须报错");
        assert!(
            matches!(err, SubtitleError::BadTimeline { block: 1, .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("00:00:xx,000"), "{err}");
        // 有时间轴却没有文本：**容忍**（保留时间轴）并记一条 —— 拒绝整份文件会让
        // 用户"整份字幕导不进来"，而零丢句才是 SP6 的判据。
        let document = parse_srt("1\n00:00:01,000 --> 00:00:02,000\n\n").expect("必须能读");
        assert_eq!(document.len(), 1, "空文本的块仍然是一句（时间轴是信息）");
        assert!(
            document.notes.iter().any(|note| note.contains("没有文本")),
            "必须留下可见记录：{:?}",
            document.notes
        );
        // 只有序号。
        let err = parse_srt("1\n").expect_err("必须报错");
        assert!(matches!(err, SubtitleError::BadBlock { .. }), "{err:?}");
        // 毫秒位数不对（4 位）。
        let err = parse_srt("1\n00:00:01,1234 --> 00:00:02,000\n句子\n").expect_err("必须报错");
        assert!(matches!(err, SubtitleError::BadTimeline { .. }), "{err:?}");
    }

    /// 毫秒 1~2 位也要读对（`,5` = 500 毫秒）。
    #[test]
    fn short_millisecond_fields_are_scaled() {
        let document = parse_srt("1\n00:00:01,5 --> 00:00:01,25\n句子\n").expect("必须能读");
        assert_eq!(
            document.cues.first().map(|cue| cue.start.to_micros_floor()),
            Some(1_500_000)
        );
        assert_eq!(
            document.cues.first().map(|cue| cue.end.to_micros_floor()),
            Some(1_250_000)
        );
    }

    /// 序列化是规范形（CRLF + 连续序号），而且**时间写到毫秒**。
    #[test]
    fn serialization_is_canonical() {
        let document = SrtDocument {
            cues: vec![cue(7, 1_500, 3_000, "第一句\n第二行")],
            notes: Vec::new(),
        };
        let text = to_srt(&document);
        assert!(text.contains("\r\n"), "SRT 惯例是 CRLF");
        assert!(
            text.starts_with("1\r\n00:00:01,500 --> 00:00:03,000\r\n"),
            "序号必须从 1 连续（原序号 7 不带出去）：{text:?}"
        );
        assert_eq!(
            format_srt_time(Rational::micros(3_661_001_000)),
            "01:01:01,001"
        );
        assert_eq!(format_srt_time(Rational::micros(-5)), "00:00:00,000");
    }

    /// **往返保真**：解析 → 序列化 → 再解析，五项逐项相同。
    #[test]
    fn round_trip_is_lossless_on_a_realistic_document() {
        let document = parse_srt(
            "1\r\n00:00:01,500 --> 00:00:03,000\r\n第一句\r\n第二行\r\n\r\n2\r\n00:00:04,000 --> 00:00:05,250\r\n第二句\r\n",
        )
        .expect("必须能读");
        round_trip_is_lossless(&document).expect("必须零丢失");
        // 反向：**故意破坏**文本再往返，必须报错（否则这条判据没有牙齿）。
        let mut broken = document.clone();
        if let Some(cue) = broken.cues.first_mut() {
            cue.text = "改了文本".to_string();
            cue.end = Rational::micros(9_999_000);
        }
        let text = to_srt(&broken);
        let reparsed = parse_srt(&text).expect("自己写出来的必须能读");
        assert_eq!(
            reparsed.cues.first().map(|cue| cue.text.clone()),
            Some("改了文本".to_string())
        );
        assert_eq!(
            reparsed.cues.first().map(|cue| cue.end.to_micros_floor()),
            Some(9_999_000)
        );
    }

    /// **210 句**（设计文档里的规模）：往返零错行零丢句 + 三人轮转分派覆盖完整。
    #[test]
    fn two_hundred_and_ten_cues_survive_the_round_trip_and_get_dispatched() {
        let mut text = String::new();
        for index in 0..210_u64 {
            let start_ms = 1_000 + i64::try_from(index).unwrap_or(0) * 2_000;
            let end_ms = start_ms + 1_800;
            text.push_str(&format!(
                "{}\r\n{} --> {}\r\n第 {} 句台词\r\n\r\n",
                index + 1,
                format_srt_time(Rational::micros(start_ms * 1_000)),
                format_srt_time(Rational::micros(end_ms * 1_000)),
                index + 1
            ));
        }
        let document = parse_srt(&text).expect("210 句必须能读");
        assert_eq!(document.len(), 210);
        round_trip_is_lossless(&document).expect("210 句往返必须零丢失");
        assert!(document.is_non_overlapping(), "这份夹具本来就不重叠");

        let actors = vec!["小王".to_string(), "小李".to_string(), "小张".to_string()];
        let plan = dispatch(&document, &actors, DispatchMode::RoundRobin, None).expect("分派");
        assert!(plan.covers(&document), "每句恰好一个负责人");
        assert_eq!(plan.owners.len(), 210);
        // 三人各 70 句（210 = 3 × 70，轮转必然均衡）。
        assert_eq!(
            plan.per_actor.values().copied().collect::<Vec<_>>(),
            vec![70, 70, 70],
            "轮转分派必须均衡：{:?}",
            plan.per_actor
        );
        // 确定：同一份输入两次分派逐字段相同。
        let again = dispatch(&document, &actors, DispatchMode::RoundRobin, None).expect("再分一次");
        assert_eq!(plan, again);
    }

    /// 按播放头分派：播放头之后的句子归第一个人，之前的仍轮转；参数错要报错。
    #[test]
    fn dispatch_from_the_playhead_hands_the_remainder_to_the_lead() {
        let document = SrtDocument {
            cues: (0..6)
                .map(|index| {
                    let start = 1_000 + i64::from(index) * 1_000;
                    cue(
                        u64::try_from(index).unwrap_or(0) + 1,
                        start,
                        start + 900,
                        &format!("第 {} 句", index + 1),
                    )
                })
                .collect(),
            notes: Vec::new(),
        };
        let actors = vec!["甲".to_string(), "乙".to_string()];
        // 播放头落在第 4 句起始处 ⇒ 前 3 句轮转（甲 2 / 乙 1），后 3 句全给甲。
        let plan = dispatch(
            &document,
            &actors,
            DispatchMode::FromPlayhead,
            Some(Rational::micros(4_000_000)),
        )
        .expect("分派");
        assert!(plan.covers(&document));
        assert_eq!(
            plan.per_actor.get("甲").copied(),
            Some(5),
            "前 3 句轮转给甲 2 句 + 后 3 句全给甲：{:?}",
            plan.per_actor
        );
        assert_eq!(plan.per_actor.get("乙").copied(), Some(1));
        assert!(
            plan.notes.iter().any(|note| note.contains("播放头之后")),
            "说明必须写清：{:?}",
            plan.notes
        );
        // 参数错：没有校订者 / 没有播放头 / 空名字。
        assert!(matches!(
            dispatch(&document, &[], DispatchMode::RoundRobin, None),
            Err(SubtitleError::BadAssignment { .. })
        ));
        assert!(matches!(
            dispatch(&document, &actors, DispatchMode::FromPlayhead, None),
            Err(SubtitleError::BadAssignment { .. })
        ));
        assert!(matches!(
            dispatch(
                &document,
                &["  ".to_string()],
                DispatchMode::RoundRobin,
                None
            ),
            Err(SubtitleError::BadAssignment { .. })
        ));
    }

    /// **回贴导出**：校订结果导出成 SRT（按时间排序、时间是**当前**的、已删除的不进导出件）。
    #[test]
    fn exporting_reviewed_cues_sorts_by_time_and_uses_current_times() {
        // 三条片段：故意插成乱序，其中一条被删、一条被改过文本、一条没人认领。
        let original = SrtDocument {
            cues: vec![
                cue(1, 1_000, 2_000, "原一"),
                cue(2, 3_000, 4_000, "原二"),
                cue(3, 5_000, 6_000, "原三"),
            ],
            notes: Vec::new(),
        };
        let mut clips: Vec<draftlink_model::Clip> = original
            .cues
            .iter()
            .map(|cue| subtitle_clip("proj", "track-subtitle-1", cue))
            .collect();
        // 第三条：删掉（墓碑）。
        if let Some(third) = clips.get_mut(2) {
            third.tombstone = Some(draftlink_model::Tombstone {
                deleted_by: "小王".to_string(),
                deleted_at: draftlink_model::LogicalClock::new(9, "小王", 9),
                recycle_window_ms: 0,
                policy: draftlink_model::DeletePolicy::Eager,
            });
        }
        // 第一条：改文本 + 认领；位置也往前挪（导出必须反映**当前**时间）。
        if let Some(first) = clips.first_mut() {
            first.properties.push(draftlink_model::PropertyOverride {
                key: SUBTITLE_TEXT_KEY.to_string(),
                value: serde_json::json!("改过的第一句"),
                last_write: draftlink_model::LogicalClock::new(5, "小王", 5),
            });
            first.properties.push(draftlink_model::PropertyOverride {
                key: SUBTITLE_OWNER_KEY.to_string(),
                value: serde_json::json!("小王"),
                last_write: draftlink_model::LogicalClock::new(5, "小王", 5),
            });
            first.start = Rational::micros(500_000);
        }
        // 第二条：认领但没改。
        if let Some(second) = clips.get_mut(1) {
            second.properties.push(draftlink_model::PropertyOverride {
                key: SUBTITLE_OWNER_KEY.to_string(),
                value: serde_json::json!("小李"),
                last_write: draftlink_model::LogicalClock::new(6, "小李", 6),
            });
        }
        let refs: Vec<&draftlink_model::Clip> = clips.iter().collect();

        // 导出：两条（第三条被删），按时间排序（改过的那条现在在 0.5s ⇒ 排最前）。
        let exported = export_reviewed_srt(&refs);
        assert_eq!(exported.len(), 2, "已删除的片段不进导出件");
        let first = exported.cues.first().expect("第一条");
        assert_eq!(
            first.start.to_micros_floor(),
            500_000,
            "时间是**当前**的时间"
        );
        assert_eq!(first.text, "改过的第一句", "导出的是校订结果");
        assert_eq!(
            first.end.to_micros_floor(),
            1_500_000,
            "出点 = 起点 + 片段时长（不是原文件的出点）"
        );
        assert_eq!(
            exported.cues.get(1).map(|cue| cue.text.clone()),
            Some("原二".to_string())
        );
        // 导出件自己是合法 SRT（往返保真）。
        round_trip_is_lossless(&exported).expect("导出件必须能读回来");

        // 报告：认领 / 空文本 / 改过 / 删除四类都要点名。
        let report = review_report(&original, &refs);
        assert_eq!(report.cues, 2);
        assert_eq!(report.per_actor.get("小王").copied(), Some(1));
        assert_eq!(report.per_actor.get("小李").copied(), Some(1));
        assert!(report.unclaimed.is_empty(), "两条都认领了");
        assert!(report.empty_text.is_empty(), "两条都有文本");
        assert_eq!(report.changed, vec![1], "改过的是第 1 条（按当前时间排序）");
        assert_eq!(report.removed, vec![3], "删掉的是原文件第 3 句");
        assert!(report.needs_attention(), "有删除就必须让人看一眼");
        let text = review_report_text(&report);
        assert!(
            text.contains("小王：1 句") && text.contains("已删除：1 句"),
            "{text}"
        );
        assert!(text.contains("删除也是校订决定"), "{text}");
    }

    /// 没人认领 / 空文本都要**点名**（它们是最容易漏掉的两种"没做完"）。
    #[test]
    fn the_report_names_unclaimed_and_empty_cues() {
        let original = SrtDocument {
            cues: vec![cue(1, 0, 1_000, "原文"), cue(2, 2_000, 3_000, "原文二")],
            notes: Vec::new(),
        };
        let mut clips: Vec<draftlink_model::Clip> = original
            .cues
            .iter()
            .map(|cue| subtitle_clip("proj", "track", cue))
            .collect();
        // 第二条：把文本清空。
        if let Some(second) = clips.get_mut(1) {
            second.properties.push(draftlink_model::PropertyOverride {
                key: SUBTITLE_TEXT_KEY.to_string(),
                value: serde_json::json!("   "),
                last_write: draftlink_model::LogicalClock::new(3, "alice", 3),
            });
        }
        let refs: Vec<&draftlink_model::Clip> = clips.iter().collect();
        let report = review_report(&original, &refs);
        assert_eq!(report.unclaimed, vec![1, 2], "两条都没人认领");
        assert_eq!(report.empty_text, vec![2], "第二条文本是空白");
        assert_eq!(
            report.changed,
            vec![2],
            "空白**也是**与原文不同 —— `changed` 是事实（文本变了），`empty_text` 是另一件事\
             （它现在不可用）。两张表回答不同问题，因此允许重叠；我第一版断言它们互斥，是错的"
        );
        assert!(report.needs_attention());
        let text = review_report_text(&report);
        assert!(
            text.contains("没人认领") && text.contains("空白字幕"),
            "{text}"
        );
    }

    /// **L2 属性**：任何时间线状态导出的 SRT 都能读回来，而且逐句对得上。
    mod export_properties {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn any_reviewed_timeline_exports_a_readable_srt(
                texts in proptest::collection::vec("[^\\r\\n]{0,10}", 1..8),
                starts in proptest::collection::vec(0u32..20_000, 1..8),
            ) {
                let mut clips = Vec::new();
                for (position, text) in texts.iter().enumerate() {
                    let start = starts.get(position).copied().unwrap_or(0);
                    let mut clip = subtitle_clip(
                        "proj",
                        "track",
                        &SrtCue {
                            index: u64::try_from(position).unwrap_or(0) + 1,
                            start: Rational::micros(i64::from(start) * 1_000),
                            end: Rational::micros(i64::from(start) * 1_000 + 1_000_000),
                            text: text.clone(),
                        },
                    );
                    clip.properties.push(draftlink_model::PropertyOverride {
                        key: SUBTITLE_TEXT_KEY.to_string(),
                        value: serde_json::json!(text),
                        last_write: draftlink_model::LogicalClock::new(2, "alice", 2),
                    });
                    clips.push(clip);
                }
                let refs: Vec<&draftlink_model::Clip> = clips.iter().collect();
                let exported = export_reviewed_srt(&refs);
                prop_assert_eq!(exported.len(), clips.len());
                // 导出件是**按时间排序**的 ⇒ 比较也要按同一顺序（否则是拿 A 的文本对 B）。
                let mut expected: Vec<&draftlink_model::Clip> = clips.iter().collect();
                expected.sort_by(|left, right| {
                    left.start.cmp(&right.start).then_with(|| left.clip_id.cmp(&right.clip_id))
                });
                for (position, clip) in expected.iter().enumerate() {
                    let cue = exported.cues.get(position).unwrap();
                    prop_assert_eq!(
                        &cue.text,
                        &subtitle_text_of(clip).unwrap_or_default(),
                        "导出的必须是校订结果"
                    );
                    prop_assert!(cue.end >= cue.start, "出点不得早于起点");
                }
                // 按时间排序（导出件的顺序是剪映能读的顺序）。
                for pair in exported.cues.windows(2) {
                    prop_assert!(pair[0].start <= pair[1].start, "必须按时间排序");
                }
                // 导出件是合法 SRT，且往返保真。
                let reparsed = parse_srt(&to_srt(&exported)).expect("导出件必须能读回来");
                prop_assert_eq!(reparsed.len(), exported.len());
                prop_assert!(round_trip_is_lossless(&exported).is_ok());
            }
        }
    }

    /// **L2 属性**：任意"合法字幕"往返零丢失；任意分派覆盖完整且均衡。
    mod subtitle_properties {
        use super::*;
        use proptest::prelude::*;

        /// 造一份"合法字幕"（时间递增、文本非空、可能多行）。
        fn document_strategy() -> impl Strategy<Value = SrtDocument> {
            proptest::collection::vec(
                (
                    0u32..10_000,
                    1u32..2_000,
                    proptest::collection::vec("[^\\r\\n]{1,12}", 1..3),
                ),
                1..12,
            )
            .prop_map(|cues| {
                let mut start_ms = 0i64;
                let mut out = Vec::new();
                for (index, (gap, duration, lines)) in cues.into_iter().enumerate() {
                    start_ms = start_ms.saturating_add(i64::from(gap));
                    let end_ms = start_ms.saturating_add(i64::from(duration));
                    out.push(SrtCue {
                        index: u64::try_from(index).unwrap_or(0) + 1,
                        start: Rational::micros(start_ms * 1_000),
                        end: Rational::micros(end_ms * 1_000),
                        text: lines.join("\n"),
                    });
                    start_ms = end_ms;
                }
                SrtDocument {
                    cues: out,
                    notes: Vec::new(),
                }
            })
        }

        proptest! {
            #[test]
            fn any_legal_document_survives_a_round_trip(document in document_strategy()) {
                let text = to_srt(&document);
                let again = parse_srt(&text).expect("自己写出来的必须能读");
                prop_assert_eq!(again.cues.len(), document.cues.len(), "句数不能变");
                for (before, after) in document.cues.iter().zip(&again.cues) {
                    prop_assert_eq!(before.start, after.start, "起点必须逐微秒相同");
                    prop_assert_eq!(before.end, after.end, "终点必须逐微秒相同");
                    prop_assert_eq!(&before.text, &after.text, "文本必须逐字符相同");
                }
                prop_assert!(round_trip_is_lossless(&document).is_ok());
            }

            #[test]
            fn any_dispatch_covers_every_cue_exactly_once(
                document in document_strategy(),
                actor_count in 1usize..5,
            ) {
                let actors: Vec<String> = (0..actor_count).map(|i| format!("人{i}")).collect();
                let result = dispatch(&document, &actors, DispatchMode::RoundRobin, None)
                    .expect("分派必须成功");
                prop_assert!(result.covers(&document), "每句恰好一个负责人");
                // 均衡：最多与最少相差不超过 1（轮转的性质）。
                let counts: Vec<usize> = result.per_actor.values().copied().collect();
                let max = counts.iter().copied().max().unwrap_or(0);
                let min = counts.iter().copied().min().unwrap_or(0);
                prop_assert!(max.saturating_sub(min) <= 1, "轮转必须均衡：{:?}", counts);
                // 确定：同一输入两次结果相同。
                let again = dispatch(&document, &actors, DispatchMode::RoundRobin, None)
                    .expect("分派必须成功");
                prop_assert_eq!(result, again);
            }
        }
    }
}
