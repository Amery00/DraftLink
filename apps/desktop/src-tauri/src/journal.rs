//! **恢复日志**（crash recovery journal）。
//!
//! # 它补的是哪个洞
//!
//! 工程文件（`project_file`）解决的是"**用户记得保存**然后关掉"。它没有解决的是
//! 最常见的那类事故：**用户没来得及保存，程序就走了**（崩溃 / 强杀 / 断电）。
//! 手册 §5.2 把"可能丢用户剪辑"定为唯一的最高优先级级别（D0），
//! 而"忘记保存"恰恰是最主要的入口 —— 单靠"提醒用户多点保存"是流程措施，
//! 不是工程措施。
//!
//! # 设计：**只追加已确认的 op，保存成功即截断**
//!
//! ```text
//!   film.dlproj          ← 用户显式保存的完整工程（op 流 + 快照）
//!   film.dlproj.journal  ← 本次会话里**每一批已确认 op 的增量**
//! ```
//!
//! 规则：
//!
//! 1. 每批 op 进入**已确认**状态时追加进日志（未确认意图**不进** —— 见下）；
//! 2. 保存成功后**截断**日志（那条日志里的东西已经全在工程文件里了）；
//! 3. 打开时若日志存在且**非空**，说明上次会话没有干净退出 ⇒ 报告可恢复的增量。
//!
//! # 三个关键决定
//!
//! ## ① 为什么只记**已确认**的 op，不记未确认意图
//!
//! 未确认意图是"用户想做但世界还没认可"的编辑。把它们写进日志会在下次打开时
//! 制造一批**来源不明**的 op —— 而"这条 op 到底有没有被服务端接受"这个问题，
//! 在崩溃之后就再也无法回答了。宁可恢复得少一点，也不恢复出一份
//! **自己都不敢确定是否合法**的状态。
//!
//! ## ② 为什么用"长度前缀 + 一行一条"，而不是纯 NDJSON
//!
//! 崩溃几乎总会把**最后一条写入**截断。纯 JSON 行格式下，截断的行是个语法错误，
//! 解析器必须"丢掉最后一行"—— 但那需要额外的猜测（比如"是不是只有最后一行坏了"）。
//! 长度前缀让它变成**可判定的**：读出长度 N，若剩余字节不足 N，就明确知道
//! 这条记录不完整、且**后面不可能还有完整记录**，可以安全停止。
//!
//! 格式（单行，便于人眼查看与 `grep`）：
//!
//! ```text
//! <十进制长度>:<JSON 文本>\n
//! ```
//!
//! 分隔符用 `:` 而不是 `/`：`/` 在 JSON 文本里出现得太频繁（路径、URL、分数），
//! 用 `split_once('/')` 会把**正文里的斜杠**误当成前缀结束 —— 这个坑在写测试时
//! 就踩到了一次（`replacen("1/", ...)` 匹配到了正文里的 `"1/"` 而不是长度前缀）。
//! 冒号几乎不会出现在长度前缀该被解析的位置，误判概率低得多。
//!
//! ## ③ 为什么坏记录只丢**尾部**，中间损坏要停下
//!
//! 尾部截断是崩溃的正常后果，丢它是**安全**的（那条 op 从未被确认）。但
//! **中间**出现坏记录说明文件被外部改过或发生了更严重的问题 —— 那时**必须停下并报告**，
//! 而不是跳过它继续读。跳过等于默默接受一份有洞的历史，而历史有洞正是协同系统
//! 最不能容忍的事。

use std::io::Write as _;
use std::path::{Path, PathBuf};

use draftlink_model::Op;

use crate::json;
use crate::project_file::{op_to_json, ProjectFileError};

/// 日志文件的扩展名后缀（拼在工程文件名之后）。
pub const JOURNAL_SUFFIX: &str = ".journal";

/// 一批被追加的 op 的处置结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalAppend {
    /// 实际写入的 op 数。
    pub written: usize,
    /// 跳过的 op 数（已经记过的，见 [`ProjectJournal::append`]）。
    pub skipped: usize,
}

/// 读取日志时的错误。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum JournalError {
    /// 日志**中间**出现坏记录（不是尾部截断）。
    #[error(
        "恢复日志在第 {record} 条记录处损坏（{path}）：{message}。\
         中间损坏说明文件被外部修改过，不会跳过它继续读 —— 那等于默默接受一份有洞的历史"
    )]
    Corrupt {
        /// 日志路径。
        path: String,
        /// 第几条记录（从 1 起）。
        record: usize,
        /// 说明。
        message: String,
    },
    /// 读写出错。
    #[error("恢复日志读写失败（{path}）：{message}")]
    Io {
        /// 路径。
        path: String,
        /// 底层错误。
        message: String,
    },
}

impl From<JournalError> for ProjectFileError {
    fn from(error: JournalError) -> Self {
        Self::Read {
            path: String::new(),
            message: error.to_string(),
        }
    }
}

/// 某工程文件对应的恢复日志路径。
#[must_use]
pub fn journal_path_for(project_path: &Path) -> PathBuf {
    let mut name = project_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "project".to_string());
    name.push_str(JOURNAL_SUFFIX);
    project_path.with_file_name(name)
}

/// 读取日志的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct JournalContents {
    /// 完整的 op 记录（按写入顺序）。
    pub ops: Vec<Op>,
    /// 被丢弃的**尾部**不完整记录数（0 或 1）——崩溃的正常后果，不是错误。
    pub truncated_tail: usize,
}

/// 恢复日志：某工程文件的增量 op 流。
#[derive(Clone, Debug)]
pub struct ProjectJournal {
    path: PathBuf,
    /// 已经写进文件的 op 键（避免同一批 op 被追加两次）。
    ///
    /// 为什么用键集合而不是"文件里读出来的条数"：`apply_remote` 可能对同一条 op
    /// 调用多次（回声 + 补发），而日志里重复记一遍没有坏处（内核幂等），
    /// 但会让"这次会话到底改了多少"这个数字虚高。用集合更准确。
    recorded: std::collections::BTreeSet<draftlink_model::OpKey>,
}

impl ProjectJournal {
    /// 打开（或创建）某工程文件对应的日志。
    ///
    /// 不立即读文件内容：初始化时只需要知道"记过哪些"。
    pub fn open(project_path: &Path) -> Result<Self, JournalError> {
        let path = journal_path_for(project_path);
        let recorded = if path.exists() {
            read_ops(&path)?.ops.iter().map(Op::key).collect()
        } else {
            std::collections::BTreeSet::new()
        };
        Ok(Self { path, recorded })
    }

    /// 日志路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 已记录 op 数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.recorded.len()
    }

    /// 是否为空（没有待恢复的增量）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.recorded.is_empty()
    }

    /// 追加一批 op（**幂等**：已记过的会跳过）。
    ///
    /// 调用时机：一批 op 进入**已确认**状态之后。未确认意图**不要**传进来
    /// （理由见模块注释 ①）。
    pub fn append(&mut self, ops: &[Op]) -> Result<JournalAppend, JournalError> {
        let mut to_write: Vec<&Op> = Vec::new();
        let mut skipped = 0usize;
        for op in ops {
            if self.recorded.contains(&op.key()) {
                skipped = skipped.saturating_add(1);
            } else {
                to_write.push(op);
            }
        }
        if to_write.is_empty() {
            return Ok(JournalAppend {
                written: 0,
                skipped,
            });
        }

        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| JournalError::Io {
                path: self.path.display().to_string(),
                message: e.to_string(),
            })?;

        for op in &to_write {
            let text = json::to_string_pretty(&op_to_json(op));
            // 记录之间的换行是分隔符；JSON 文本本身的多行缩进不影响解析，
            // 因为我们用**长度前缀**定位，而不是靠换行。
            let record = format!("{}:{}\n", text.len(), text);
            file.write_all(record.as_bytes())
                .map_err(|e| JournalError::Io {
                    path: self.path.display().to_string(),
                    message: e.to_string(),
                })?;
        }
        // 崩溃恢复日志必须真的落盘：只写进 OS 缓存的话，进程被强杀时日志也没了，
        // 而那正是它唯一要防的场景。
        file.sync_all().map_err(|e| JournalError::Io {
            path: self.path.display().to_string(),
            message: e.to_string(),
        })?;

        for op in &to_write {
            self.recorded.insert(op.key());
        }
        Ok(JournalAppend {
            written: to_write.len(),
            skipped,
        })
    }

    /// 把 `ops` 当作"已经全部记过"（用于日志刚被重写之后的记账对齐）。
    pub fn mark_recorded(&mut self, ops: &[Op]) {
        for op in ops {
            self.recorded.insert(op.key());
        }
    }

    /// 截断：清空日志（保存成功后调用）。
    ///
    /// `keep` 用来保留"保存那一刻仍未确认"的 op —— 正常情况下传空切片即可。
    /// 之所以留这个口子，是因为"保存"这件事不强制要求所有意图都已确认；
    /// 若调用方希望把某些 op 继续留在日志里（例如"保存前刚创建、还没来得及确认"），
    /// 它们不该被静默丢掉。
    pub fn truncate(&mut self, keep: &[Op]) -> Result<(), JournalError> {
        self.recorded.clear();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)
            .map_err(|e| JournalError::Io {
                path: self.path.display().to_string(),
                message: e.to_string(),
            })?;
        for op in keep {
            let text = json::to_string_pretty(&op_to_json(op));
            let record = format!("{}:{}\n", text.len(), text);
            file.write_all(record.as_bytes())
                .map_err(|e| JournalError::Io {
                    path: self.path.display().to_string(),
                    message: e.to_string(),
                })?;
            self.recorded.insert(op.key());
        }
        file.sync_all().map_err(|e| JournalError::Io {
            path: self.path.display().to_string(),
            message: e.to_string(),
        })?;
        Ok(())
    }

    /// 删除日志文件（用户选择"丢弃恢复"时用）。
    pub fn discard(&mut self) -> Result<(), JournalError> {
        self.recorded.clear();
        if !self.path.exists() {
            return Ok(());
        }
        std::fs::remove_file(&self.path).map_err(|e| JournalError::Io {
            path: self.path.display().to_string(),
            message: e.to_string(),
        })
    }

    /// 读回日志里的 op（用于恢复）。
    pub fn read(&self) -> Result<JournalContents, JournalError> {
        if !self.path.exists() {
            return Ok(JournalContents {
                ops: Vec::new(),
                truncated_tail: 0,
            });
        }
        read_ops(&self.path)
    }
}

/// 读取日志文件。
///
/// # 错误口径（这是本模块最重要的行为）
///
/// - **尾部**不完整 ⇒ 丢它，计入 `truncated_tail`（崩溃的正常后果）；
/// - **中间**出现坏记录 ⇒ 返回 [`JournalError::Corrupt`]，**不跳过**。
fn read_ops(path: &Path) -> Result<JournalContents, JournalError> {
    let text = std::fs::read_to_string(path).map_err(|e| JournalError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    let mut ops = Vec::new();
    let mut rest = text.as_str();
    let mut record_index = 0usize;

    while !rest.is_empty() {
        // 允许记录之间出现空行（追加写可能留下）。
        let trimmed = rest.trim_start_matches(['\n', '\r', ' ', '\t']);
        if trimmed.is_empty() {
            break;
        }
        rest = trimmed;
        record_index = record_index.saturating_add(1);

        let Some((len_text, after_len)) = rest.split_once(':') else {
            // 连长度前缀都没有 ⇒ 尾部截断。
            return Ok(JournalContents {
                ops,
                truncated_tail: 1,
            });
        };
        let Ok(len) = len_text.parse::<usize>() else {
            return Err(JournalError::Corrupt {
                path: path.display().to_string(),
                record: record_index,
                message: format!("长度前缀不是合法整数：{len_text:?}"),
            });
        };
        let bytes = after_len.as_bytes();
        if bytes.len() < len {
            // 长度说有 len 字节，但剩下的不够 ⇒ **尾部**被截断。这是崩溃的正常形态。
            return Ok(JournalContents {
                ops,
                truncated_tail: 1,
            });
        }
        let (body, tail) = after_len.split_at(len);
        let op = match json::parse(body)
            .map_err(|e| e.to_string())
            .and_then(|v| crate::project_file::op_from_json(&v).map_err(|e| e.to_string()))
        {
            Ok(op) => op,
            Err(message) => {
                // 记录长度完整、内容却解析不了 ⇒ 这不是截断，是**内容坏了**。
                return Err(JournalError::Corrupt {
                    path: path.display().to_string(),
                    record: record_index,
                    message,
                });
            }
        };
        ops.push(op);
        rest = tail.trim_start_matches(['\n', '\r']);
    }

    Ok(JournalContents {
        ops,
        truncated_tail: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use draftlink_model::{
        envelope, Anchor, DeletePolicy, InsertClipOp, LogicalClock, OpId, Operation, Rational,
    };

    fn temp_path(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("draftlink-journal-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("film.dlproj")
    }

    fn insert_op(seq: u64, clip_id: &str) -> Op {
        envelope(
            OpId::new(LogicalClock::new(seq, "alice", seq)),
            "room-1",
            "0.1.0",
            Operation::InsertClip(Box::new(InsertClipOp {
                clip: draftlink_model::Clip {
                    clip_id: clip_id.to_string(),
                    track_id: "v1".to_string(),
                    asset_id: format!("asset:{clip_id}"),
                    source_in: Rational::micros(0),
                    source_out: Rational::micros(1000),
                    anchor: Anchor::tail(),
                    order_clock: None,
                    start: Rational::ZERO,
                    cut_clock: None,
                    place_clock: None,
                    properties: Vec::new(),
                    tombstone: None,
                },
                anchor: Anchor::tail(),
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        )
    }

    #[test]
    fn round_trips_appended_ops() {
        let project = temp_path("roundtrip");
        let mut journal = ProjectJournal::open(&project).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(journal.is_empty());

        let ops = vec![insert_op(1, "c1"), insert_op(2, "c2")];
        let appended = journal.append(&ops).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(appended.written, 2);
        assert_eq!(appended.skipped, 0);
        assert_eq!(journal.len(), 2);

        let read = journal.read().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(read.ops, ops, "读回来必须与写进去的逐字节等价");
        assert_eq!(read.truncated_tail, 0);

        // 重新打开（模拟下一次会话）也要能读回同样的东西。
        let reopened = ProjectJournal::open(&project).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(reopened.len(), 2);
        let _ = std::fs::remove_file(journal_path_for(&project));
    }

    #[test]
    fn append_is_idempotent_for_the_same_ops() {
        // 同一批 op 被追加两次（回声 + 补发会让 `apply_remote` 走两遍）不该重复记账。
        let project = temp_path("idempotent");
        let mut journal = ProjectJournal::open(&project).unwrap_or_else(|e| unreachable!("{e}"));
        let ops = vec![insert_op(1, "c1")];
        let first = journal.append(&ops).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(first.written, 1);
        let second = journal.append(&ops).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(second.written, 0, "同一条 op 不该重复写入");
        assert_eq!(second.skipped, 1);
        assert_eq!(journal.read().map(|c| c.ops.len()), Ok(1));
        let _ = std::fs::remove_file(journal_path_for(&project));
    }

    #[test]
    fn truncated_tail_is_dropped_silently_but_middle_corruption_is_reported() {
        // 这是本模块最重要的行为：
        //  · 尾部截断 = 崩溃的正常后果 ⇒ 丢它，不报错；
        //  · 中间损坏 = 文件被外部改过 ⇒ 必须停下报告，不许跳过继续读。
        let project = temp_path("corrupt");
        let mut journal = ProjectJournal::open(&project).unwrap_or_else(|e| unreachable!("{e}"));
        let _ = journal
            .append(&[insert_op(1, "c1"), insert_op(2, "c2")])
            .unwrap_or_else(|e| unreachable!("{e}"));
        let path = journal_path_for(&project);
        let full = std::fs::read_to_string(&path).unwrap_or_default();

        // ① 砍掉最后一行的后半截（模拟"写到一半断电"）。
        let cut = full.len().saturating_sub(20);
        let truncated: String = full.chars().take(cut).collect();
        std::fs::write(&path, &truncated).unwrap_or_else(|e| unreachable!("{e}"));
        let read = read_ops(&path).unwrap_or_else(|e| unreachable!("尾部截断不该报错：{e}"));
        assert_eq!(read.ops.len(), 1, "完整的第 1 条必须保留");
        assert_eq!(read.truncated_tail, 1, "尾部截断必须被记下来（供诊断）");

        // ② 把**第一条记录的长度前缀**改成非法值。
        //
        // 用 `find(':')` 精确定位前缀，不要用字符串替换 —— 正文里同样可能出现
        // "<数字>:"（例如 `"source_in": {"num": 10, "den": 1}`），
        // 第一次写这条测试时 `replacen("1:", ...)` 就匹配到了正文而不是前缀。
        let prefix_end = full.find(':').unwrap_or(0);
        let broken = format!("X{}", full.get(prefix_end..).unwrap_or_default());
        std::fs::write(&path, broken).unwrap_or_else(|e| unreachable!("{e}"));
        let err = read_ops(&path);
        assert!(
            matches!(err, Err(JournalError::Corrupt { .. })),
            "中间损坏必须报 Corrupt（不跳过），实际 {err:?}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn truncate_clears_the_journal_and_keep_retains_given_ops() {
        let project = temp_path("truncate");
        let mut journal = ProjectJournal::open(&project).unwrap_or_else(|e| unreachable!("{e}"));
        let _ = journal
            .append(&[insert_op(1, "c1"), insert_op(2, "c2")])
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(journal.len(), 2);

        // 保存成功：日志应被清空（那些 op 已经全在工程文件里了）。
        journal
            .truncate(&[])
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(journal.is_empty());
        assert_eq!(
            journal.read().map(|c| c.ops.len()),
            Ok(0),
            "截断后日志必须为空"
        );

        // 保留模式：把某条 op 留在日志里（"保存那一刻还没确认"的情形不属于这里，
        // 但接口要能表达"我确实想留着它"）。
        journal
            .truncate(&[insert_op(3, "c3")])
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(journal.len(), 1);
        assert_eq!(journal.read().map(|c| c.ops.len()), Ok(1));
        let _ = std::fs::remove_file(journal_path_for(&project));
    }

    #[test]
    fn discard_removes_the_file_and_is_idempotent() {
        let project = temp_path("discard");
        let mut journal = ProjectJournal::open(&project).unwrap_or_else(|e| unreachable!("{e}"));
        let _ = journal
            .append(&[insert_op(1, "c1")])
            .unwrap_or_else(|e| unreachable!("{e}"));
        let path = journal_path_for(&project);
        assert!(path.exists());
        journal.discard().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!path.exists());
        // 再调一次不该报错（幂等）。
        journal.discard().unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn journal_path_sits_next_to_the_project_file() {
        // 同目录很重要：`rename` 与"用户把工程拷走"都要求两者在一起，
        // 跨目录会让"拷了工程却漏了日志"变成隐性数据丢失。
        let p = PathBuf::from("a/b/film.dlproj");
        let j = journal_path_for(&p);
        assert_eq!(j, PathBuf::from("a/b/film.dlproj.journal"));
        assert_eq!(j.parent(), p.parent());
    }
}
