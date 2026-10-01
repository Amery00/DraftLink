//! **只追加 + 链校验的日志**（冻结点与配对表共用的那一份实现）。
//!
//! 为什么要有这个模块：`freeze.rs` 的冻结点日志（WS4-01）与 `pairing.rs` 的配对表（WS4-04）
//! 需要**同一件事** —— "只追加、不可变、能发现自己被改过"。这件事**只该有一份实现**
//! （G-57 / B-35 那一族：两处各写一遍，早晚会分叉）。于是把它抽出来：
//!
//! | 机制 | 说明 |
//! |---|---|
//! | **记录指纹** | 每条记录算一个"除指纹字段之外全部内容"的 sha256（规范化 JSON） |
//! | **链** | 每条记录把上一条的指纹写进自己 ⇒ 删/插/换序都会断 |
//! | **编号** | 从 1 开始连续递增 |
//! | **半截尾巴** | 崩溃写了一半的**末尾**行：可见（[`ChainedLog::torn_tail_bytes`]）、不算历史、下一次追加先截掉 |
//! | **中间坏行** | **必须失败**（那不是崩溃，那是有人动了文件） |
//!
//! 打开一份被人改过的日志**必须失败**，而不是"尽力读出能读的部分"：
//! 这类日志是**交付凭证**，静默接受被改写的历史比拒绝服务更糟。
//!
//! # 诚实边界
//!
//! sha256 链能发现"改过"，但**查不出"末尾截断"**（前缀本身就是合法链），
//! 也挡不住"整条链重写"（有写权限的人可以重做一遍）—— 真正的防篡改要**外部锚**
//! （发布记录 / 对方副本 / 签名），登记在 `known-gaps.md` 的 **G-79**。

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// 日志相关的错误。
#[derive(Debug, Error)]
pub enum LogError {
    /// 记录自身的指纹对不上（这一行被改过）。
    #[error("记录自身的指纹对不上（第 {index} 条，编号 {record_id}）—— 这一行被改过")]
    RecordHashMismatch {
        /// 第几条（1-based，文件里的位置）。
        index: usize,
        /// 记录声明的编号。
        record_id: u64,
    },

    /// 链断了。
    #[error(
        "日志的链断了（第 {index} 条，编号 {record_id}）：previous_hash 应为 {expected}，实际 {found:?} —— 历史被改写（删/插/换序）"
    )]
    BrokenChain {
        /// 第几条。
        index: usize,
        /// 记录声明的编号。
        record_id: u64,
        /// 期望的上一条指纹。
        expected: String,
        /// 实际写着的。
        found: Option<String>,
    },

    /// 编号不连续。
    #[error("记录编号必须从 1 开始连续递增：第 {index} 条是 {found}（期望 {expected}）")]
    BadSequence {
        /// 第几条。
        index: usize,
        /// 期望的编号。
        expected: u64,
        /// 实际写着的。
        found: u64,
    },

    /// 中间有一行坏数据（不是末尾的半截尾巴）。
    #[error(
        "日志第 {index} 行不是合法记录：{detail}（这一行**不在末尾** ⇒ 不是崩溃留下的半截尾巴）"
    )]
    MalformedRecord {
        /// 第几行（1-based）。
        index: usize,
        /// 解析器的抱怨。
        detail: String,
    },

    /// 格式版本不认识。
    #[error("记录的格式版本不认识：{found}（本 crate 支持 {supported}）")]
    UnsupportedFormat {
        /// 记录里的版本。
        found: u32,
        /// 本 crate 支持的版本。
        supported: u32,
    },

    /// 读写失败。
    #[error("日志读写失败：{path}（{source}）")]
    Io {
        /// 出问题的路径。
        path: PathBuf,
        /// 底层错误。
        #[source]
        source: std::io::Error,
    },

    /// 序列化失败。
    #[error("记录序列化失败：{detail}")]
    Serialize {
        /// 细节。
        detail: String,
    },
}

/// 能进"只追加链式日志"的记录。
///
/// 实现者只需要回答四件事：格式版本、编号、链上的前后指纹，以及"把指纹字段清掉之后的自己"
/// （用来重算指纹）。
pub trait ChainedRecord: Clone + Serialize + DeserializeOwned {
    /// 本 crate 支持的格式版本（`validate` 拿它挡不认识的版本）。
    const SUPPORTED_FORMAT_VERSION: u32;

    /// 记录里的格式版本。
    fn format_version(&self) -> u32;

    /// 记录编号（1-based）。
    fn record_id(&self) -> u64;

    /// 上一条记录的指纹（第一条为 `None`）。
    fn previous_hash(&self) -> Option<&str>;

    /// 记录里存着的指纹。
    fn stored_hash(&self) -> &str;

    /// 把指纹字段清空之后的自己（**指纹是"除它以外全部内容"的 sha256**）。
    fn with_hash_cleared(&self) -> Self;

    /// 写回指纹。
    fn set_hash(&mut self, hash: String);

    /// 重算指纹（规范化 JSON 的 sha256）。
    ///
    /// # Errors
    /// [`LogError::Serialize`]。
    fn compute_hash(&self) -> Result<String, LogError> {
        let bare = self.with_hash_cleared();
        let bytes = serde_json::to_vec(&bare).map_err(|err| LogError::Serialize {
            detail: err.to_string(),
        })?;
        Ok(sha256_hex(&bytes))
    }

    /// 这一行自不自洽（版本 + 指纹）。
    ///
    /// # Errors
    /// [`LogError::UnsupportedFormat`] / [`LogError::RecordHashMismatch`]。
    fn validate(&self, index: usize) -> Result<(), LogError> {
        if self.format_version() != Self::SUPPORTED_FORMAT_VERSION {
            return Err(LogError::UnsupportedFormat {
                found: self.format_version(),
                supported: Self::SUPPORTED_FORMAT_VERSION,
            });
        }
        if self.compute_hash()? != self.stored_hash() {
            return Err(LogError::RecordHashMismatch {
                index,
                record_id: self.record_id(),
            });
        }
        Ok(())
    }
}

/// **只追加**的链式日志（内存态 + 可选落盘）。
pub struct ChainedLog<T: ChainedRecord> {
    records: Vec<T>,
    path: Option<PathBuf>,
    torn_tail_bytes: u64,
}

impl<T: ChainedRecord> std::fmt::Debug for ChainedLog<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChainedLog")
            .field("records", &self.records.len())
            .field("path", &self.path)
            .field("torn_tail_bytes", &self.torn_tail_bytes)
            .finish()
    }
}

impl<T: ChainedRecord> Default for ChainedLog<T> {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl<T: ChainedRecord> ChainedLog<T> {
    /// 一份不落盘的日志（判据与小工具用；真正交付时用 [`Self::open`]）。
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            records: Vec::new(),
            path: None,
            torn_tail_bytes: 0,
        }
    }

    /// 打开（或新建）一份日志：**读入并校验**，绝不改写已有内容。
    ///
    /// # Errors
    /// 见 [`LogError`]（读不了 / 不可信）。
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, LogError> {
        let path = path.into();
        let mut log = Self {
            records: Vec::new(),
            path: Some(path.clone()),
            torn_tail_bytes: 0,
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(log),
            Err(source) => return Err(LogError::Io { path, source }),
        };
        log.load(&bytes)?;
        Ok(log)
    }

    /// 从字节里装载并校验（判据直接喂字节，不碰盘）。
    ///
    /// # Errors
    /// 同 [`Self::open`] 的解析类错误。
    pub fn load(&mut self, bytes: &[u8]) -> Result<(), LogError> {
        self.records.clear();
        self.torn_tail_bytes = 0;
        let text = String::from_utf8_lossy(bytes);
        let ends_with_newline = text.ends_with('\n');
        let mut lines: Vec<&str> = text.split('\n').collect();
        // `split` 在末尾一定会多出一个空片段（文件以换行结尾时）⇒ 去掉它。
        let tail = lines.pop().unwrap_or("");
        if !ends_with_newline && !tail.is_empty() {
            // 末尾半截：记下来（**可见**），但不当成历史。
            self.torn_tail_bytes = u64::try_from(tail.len()).unwrap_or(0);
        }
        for (position, line) in lines.iter().enumerate() {
            let trimmed = line.trim_end_matches('\r');
            if trimmed.trim().is_empty() {
                continue;
            }
            let index = position.saturating_add(1);
            let record: T =
                serde_json::from_str(trimmed).map_err(|err| LogError::MalformedRecord {
                    index,
                    detail: err.to_string(),
                })?;
            record.validate(index)?;
            self.push_checked(record, index)?;
        }
        Ok(())
    }

    /// 校验链（已装载的记录）。判据与外壳在读完之后都可以再调一次。
    ///
    /// # Errors
    /// 见 [`LogError`] 的链类变体。
    pub fn verify(&self) -> Result<(), LogError> {
        let mut expected_previous: Option<String> = None;
        for (position, record) in self.records.iter().enumerate() {
            let index = position.saturating_add(1);
            record.validate(index)?;
            let expected_id = u64::try_from(index).unwrap_or(0);
            if record.record_id() != expected_id {
                return Err(LogError::BadSequence {
                    index,
                    expected: expected_id,
                    found: record.record_id(),
                });
            }
            if record.previous_hash() != expected_previous.as_deref() {
                return Err(LogError::BrokenChain {
                    index,
                    record_id: record.record_id(),
                    expected: expected_previous.unwrap_or_default(),
                    found: record.previous_hash().map(str::to_string),
                });
            }
            expected_previous = Some(record.stored_hash().to_string());
        }
        Ok(())
    }

    /// 追加一条（**只增**）：`make` 拿到"下一个编号 + 上一条指纹"，由它**封好指纹**
    /// 再返回（因此落盘的那一行一定是封好的）；先落盘、再进内存（落盘失败时内存也不变）。
    ///
    /// # Errors
    /// - `make` 自己的失败（通常是序列化）；
    /// - [`LogError::Io`]：写盘失败。
    pub fn append(
        &mut self,
        make: impl FnOnce(u64, Option<String>) -> Result<T, LogError>,
    ) -> Result<T, LogError> {
        let next_id = u64::try_from(self.records.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        let previous_hash = self
            .records
            .last()
            .map(|record| record.stored_hash().to_string());
        let record = make(next_id, previous_hash)?;
        if let Some(path) = self.path.clone() {
            self.write_record(&path, &record)?;
        }
        self.records.push(record.clone());
        Ok(record)
    }

    /// 记录（只读）。
    #[must_use]
    pub fn records(&self) -> &[T] {
        &self.records
    }

    /// 条数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// 是否空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// 最新一条。
    #[must_use]
    pub fn latest(&self) -> Option<&T> {
        self.records.last()
    }

    /// 按编号取一条。
    #[must_use]
    pub fn get(&self, record_id: u64) -> Option<&T> {
        let position = usize::try_from(record_id).ok()?.checked_sub(1)?;
        self.records.get(position)
    }

    /// 打开时发现的**末尾半截行**的字节数（0 = 没有）。
    ///
    /// 它是"上次写到一半崩了"的证据：**可见**，但不算历史。
    #[must_use]
    pub fn torn_tail_bytes(&self) -> u64 {
        self.torn_tail_bytes
    }

    /// 日志路径（内存日志为 `None`）。
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// 把一条记录写成一行（**含换行**，且保证行内不含换行）。
    ///
    /// # Errors
    /// [`LogError::Serialize`]。
    pub fn encode_record(record: &T) -> Result<Vec<u8>, LogError> {
        let mut bytes = serde_json::to_vec(record).map_err(|err| LogError::Serialize {
            detail: err.to_string(),
        })?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// 从一行解析（末端的 `\r`/`\n` 会被去掉）。
    ///
    /// # Errors
    /// [`LogError::MalformedRecord`]。
    pub fn parse_line(line: &str, index: usize) -> Result<T, LogError> {
        serde_json::from_str(line.trim_end_matches(['\r', '\n'])).map_err(|err| {
            LogError::MalformedRecord {
                index,
                detail: err.to_string(),
            }
        })
    }

    /// 落盘一行：先（必要时）截掉半截尾巴，再 `write_all` + `sync_data`。
    ///
    /// `sync_data` 是刻意的：这类日志是**交付凭证**，如果它随着一次崩溃消失，
    /// 而草稿/成片已经交出去了，那"这份东西出自哪个结构版本"就永远答不上来了。
    fn write_record(&mut self, path: &Path, record: &T) -> Result<(), LogError> {
        if self.torn_tail_bytes > 0 {
            let valid_prefix = std::fs::metadata(path)
                .map(|meta| meta.len())
                .map_err(|source| LogError::Io {
                    path: path.to_path_buf(),
                    source,
                })?
                .saturating_sub(self.torn_tail_bytes);
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(|source| LogError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
            file.set_len(valid_prefix).map_err(|source| LogError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            self.torn_tail_bytes = 0;
        }
        let line = Self::encode_record(record)?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|source| LogError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        use std::io::Write as _;
        file.write_all(&line).map_err(|source| LogError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        file.sync_data().map_err(|source| LogError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

    /// 把一条校验过的记录接进来（编号与链必须对得上）。
    fn push_checked(&mut self, record: T, index: usize) -> Result<(), LogError> {
        let expected_id = u64::try_from(self.records.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        if record.record_id() != expected_id {
            return Err(LogError::BadSequence {
                index,
                expected: expected_id,
                found: record.record_id(),
            });
        }
        let expected_previous = self
            .records
            .last()
            .map(|last| last.stored_hash().to_string());
        if record.previous_hash() != expected_previous.as_deref() {
            return Err(LogError::BrokenChain {
                index,
                record_id: record.record_id(),
                expected: expected_previous.unwrap_or_default(),
                found: record.previous_hash().map(str::to_string),
            });
        }
        self.records.push(record);
        Ok(())
    }
}

/// sha256 十六进制。
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use serde::{Deserialize, Serialize};

    /// 判据用的最小记录（只用来验"链机制本身"）。
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Toy {
        format_version: u32,
        record_id: u64,
        payload: String,
        previous_hash: Option<String>,
        record_hash: String,
    }

    impl Toy {
        fn seal(id: u64, payload: &str, previous: Option<String>) -> Self {
            let mut record = Self {
                format_version: 1,
                record_id: id,
                payload: payload.to_string(),
                previous_hash: previous,
                record_hash: String::new(),
            };
            let hash = record.compute_hash().expect("指纹");
            record.record_hash = hash;
            record
        }
    }

    impl ChainedRecord for Toy {
        const SUPPORTED_FORMAT_VERSION: u32 = 1;
        fn format_version(&self) -> u32 {
            self.format_version
        }
        fn record_id(&self) -> u64 {
            self.record_id
        }
        fn previous_hash(&self) -> Option<&str> {
            self.previous_hash.as_deref()
        }
        fn stored_hash(&self) -> &str {
            &self.record_hash
        }
        fn with_hash_cleared(&self) -> Self {
            let mut bare = self.clone();
            bare.record_hash = String::new();
            bare
        }
        fn set_hash(&mut self, hash: String) {
            self.record_hash = hash;
        }
    }

    fn chain(count: u64) -> Vec<Toy> {
        let mut records = Vec::new();
        let mut previous: Option<String> = None;
        for id in 1..=count {
            let next = Toy::seal(id, &format!("p{id}"), previous.clone());
            previous = Some(next.record_hash.clone());
            records.push(next);
        }
        records
    }

    fn bytes_of(records: &[Toy]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for record in records {
            bytes.extend_from_slice(&ChainedLog::<Toy>::encode_record(record).expect("编码"));
        }
        bytes
    }

    /// 追加、重开、校验：链是自洽的，而且**只增**。
    #[test]
    fn appending_builds_a_verifiable_chain() {
        let mut log = ChainedLog::<Toy>::in_memory();
        assert!(log.is_empty() && log.latest().is_none());
        log.verify().expect("空日志必须自洽");
        for id in 1..=3u64 {
            let record = log
                .append(|next, previous| Ok(Toy::seal(next, &format!("p{id}"), previous)))
                .expect("追加");
            assert_eq!(record.record_id, id);
        }
        assert_eq!(log.len(), 3);
        assert_eq!(log.get(2).map(|r| r.payload.as_str()), Some("p2"));
        log.verify().expect("链必须自洽");

        let mut loaded = ChainedLog::<Toy>::in_memory();
        loaded.load(&bytes_of(log.records())).expect("装载");
        assert_eq!(loaded.records(), log.records());
        loaded.verify().expect("装载后仍然自洽");
    }

    /// 三类篡改都必须失败（指纹 / 链 / 编号），中间坏行也算。
    #[test]
    fn tampering_is_refused() {
        let good = chain(3);
        // ① 改内容。
        let mut tampered = good.clone();
        tampered[1].payload = "改过".to_string();
        let err = ChainedLog::<Toy>::in_memory()
            .load(&bytes_of(&tampered))
            .expect_err("改内容必须失败");
        assert!(
            matches!(err, LogError::RecordHashMismatch { index: 2, .. }),
            "{err:?}"
        );
        // ② 删中间一条（编号跳）。
        let mut dropped = good.clone();
        dropped.remove(1);
        let err = ChainedLog::<Toy>::in_memory()
            .load(&bytes_of(&dropped))
            .expect_err("删中间必须失败");
        assert!(matches!(err, LogError::BadSequence { .. }), "{err:?}");
        // ③ 换序。
        let mut swapped = good.clone();
        swapped.swap(0, 1);
        let err = ChainedLog::<Toy>::in_memory()
            .load(&bytes_of(&swapped))
            .expect_err("换序必须失败");
        assert!(matches!(err, LogError::BadSequence { .. }), "{err:?}");
        // ④ 中间坏行。
        let mut bytes = ChainedLog::<Toy>::encode_record(&good[0]).expect("编码");
        bytes.extend_from_slice(b"{ not json }\n");
        bytes.extend_from_slice(&ChainedLog::<Toy>::encode_record(&good[1]).expect("编码"));
        let err = ChainedLog::<Toy>::in_memory()
            .load(&bytes)
            .expect_err("坏行必须失败");
        assert!(
            matches!(err, LogError::MalformedRecord { index: 2, .. }),
            "{err:?}"
        );
        // ⑤ 版本不认识。
        let mut future = good.clone();
        future[0].format_version = 99;
        let hash = future[0].compute_hash().expect("重算");
        future[0].set_hash(hash);
        let err = ChainedLog::<Toy>::in_memory()
            .load(&bytes_of(&future))
            .expect_err("版本必须挡住");
        assert!(
            matches!(err, LogError::UnsupportedFormat { found: 99, .. }),
            "{err:?}"
        );
    }

    /// 末尾半截尾巴：可见、不算历史；**末尾截断本身查不出来**（前缀也是合法链）。
    #[test]
    fn a_torn_tail_is_visible_and_truncation_is_undetectable() {
        let good = chain(2);
        let mut bytes = bytes_of(&good);
        let torn = br#"{"format_version":1,"record_id":3,"payl"#;
        bytes.extend_from_slice(torn);
        let mut log = ChainedLog::<Toy>::in_memory();
        log.load(&bytes).expect("半截尾巴不该让装载失败");
        assert_eq!(log.len(), 2);
        assert_eq!(
            log.torn_tail_bytes(),
            u64::try_from(torn.len()).unwrap_or(0)
        );
        // 前缀仍是合法链 ⇒ 截断查不出来（这条边界与 G-79 一起登记）。
        let mut truncated = ChainedLog::<Toy>::in_memory();
        truncated
            .load(&bytes_of(&good[..1]))
            .expect("前缀必须能装载");
        assert_eq!(truncated.len(), 1);
        truncated.verify().expect("前缀自洽");
    }
}
