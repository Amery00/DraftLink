//! **冻结点与结构版本记录**（WS4-01；`known-gaps.md` 的 **G-78**，B3/IT11）。
//!
//! 设计条目原文（手册 §5-1 / WS4-01）：**冻结点只追加、不可变**，而且
//! **任意冻结点可复现出同一份草稿（字节级确定性）**。本模块就做这两件事。
//!
//! # 一条记录里有什么
//!
//! | 字段 | 回答什么问题 |
//! |---|---|
//! | `freeze_id` | 这是第几次冻结（从 1 开始，**只增**） |
//! | `ops_included` | 切点：纳入了多少条 op（结构版本的边界） |
//! | `state_fingerprint` | 冻结那一刻的**结构指纹**（`Timeline::state_fingerprint`） |
//! | `stamp` | 产品 / 协议 / 模型 / 剪映 / schema **五个版本** + 草稿内容哈希（复用 [`ProjectionStamp`]） |
//! | `draft_bytes` | 交付的那份草稿有多少字节 |
//! | `clock` | 逻辑时钟（**不读墙钟**：WS2-01 的纪律在这里也成立） |
//! | `previous_hash` / `record_hash` | 链：每条记录把上一条的指纹写进自己，自己再算一个指纹 |
//!
//! **没有时间戳字段**，这是刻意的：记录里出现"几点几分"就等于把本地时钟拖进
//! 可复现性判据（机器时区/时钟漂移都会让同一份结构产出不同记录）。
//!
//! # 不可变是怎么保证的（三条判据，都在 [`FreezeLog::verify`] 里）
//!
//! 1. **记录指纹**：`record_hash` 是"除它自己以外全部字段"的 sha256（规范化 JSON）。
//!    改动任何一个字段 ⇒ 指纹对不上（[`FreezeError::RecordHashMismatch`]）；
//! 2. **链**：每条记录的 `previous_hash` 必须等于上一条的 `record_hash`
//!    ⇒ 删掉/插入/换序中间任何一条都会断链（[`FreezeError::BrokenChain`]）；
//! 3. **编号**：`freeze_id` 必须是从 1 开始连续递增（[`FreezeError::BadSequence`]）。
//!
//! 打开一份被人改过的日志时**必须失败**，而不是"尽力读出能读的部分" ——
//! 冻结点是交付凭证，静默接受被改写的历史比拒绝服务更糟。
//!
//! # 崩溃留下的半截尾巴
//!
//! 追加是"一次 `write_all` + `sync_data`"；进程如果在写一半时死掉，文件末尾会留
//! **半行 JSON**。这和"历史被改写"是两件事，必须分开处理：
//!
//! - **末尾**的半行 ⇒ 记为 [`FreezeLog::torn_tail_bytes`]（**可见**）并忽略；
//!   下一次追加会先把它截掉（一条从未写完的记录不算历史，它没有被任何人看到过）；
//! - **中间**的坏行 ⇒ [`FreezeError::MalformedRecord`]：那不是崩溃，那是有人动了文件。
//!
//! # 复现（WS4-01 的出口判据）
//!
//! [`verify_reproduction`] 拿"记录 + 结构 + 投影"三项核对：结构指纹、草稿哈希、草稿字节数
//! **逐项必须相同**。它与"再投影一次"的区别是：它核对的是**记录里写下的那三个数**
//! —— 也就是"当年交付的那份字节，今天还能不能一模一样地做出来"。
//!
//! # 诚实边界（写给下一个改这里的人）
//!
//! - **记录里存的是"切点 + 指纹"，不是 op 流本身**：真正的复现要由持有 op 流的一方
//!   （内核/服务端）先把结构重放到切点，再调本模块核对。本模块**不依赖** `draftlink-sync`，
//!   因此它不会自己去拉 op；
//! - **`ops_included` 不参与复现判据**：它是"切点在哪"，不是"产物是什么"。
//!   同一份结构可能由不同长度的 op 流得到（例如末尾有几条不改变状态的 op）；
//! - **链校验不做防篡改证明**：sha256 链能发现"改过"，但挡不住"整条链重写"。
//!   真正的防篡改要么有外部锚（发布记录、签名），要么有第二份副本 —— 登记在 **G-79**。

use std::io::Write;
use std::path::{Path, PathBuf};

use draftlink_model::{LogicalClock, Timeline};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::projector::{Projection, ProjectionStamp};

/// 冻结日志的文件后缀（与 `.dlproj` 同目录并列，便于一起备份/交付）。
pub const FREEZE_LOG_SUFFIX: &str = ".freeze.ndjson";

/// 记录格式版本（本模块能读的版本）。
pub const FREEZE_FORMAT_VERSION: u32 = 1;

/// 冻结相关的错误。
///
/// 每一个变体都对应"**不能按原样继续**"的情形：读一份不可信的日志比拒绝服务更危险。
#[derive(Debug, Error)]
pub enum FreezeError {
    /// 记录自身的指纹对不上（这一行被改过）。
    #[error("冻结记录自身的指纹对不上（第 {index} 条，编号 {freeze_id}）—— 这一行被改过")]
    RecordHashMismatch {
        /// 第几条（1-based，文件里的位置）。
        index: usize,
        /// 记录声明的编号。
        freeze_id: u64,
    },

    /// 链断了。
    #[error(
        "冻结日志的链断了（第 {index} 条，编号 {freeze_id}）：previous_hash 应为 {expected}，实际 {found:?} —— 历史被改写（删/插/换序）"
    )]
    BrokenChain {
        /// 第几条。
        index: usize,
        /// 记录声明的编号。
        freeze_id: u64,
        /// 期望的上一条指纹。
        expected: String,
        /// 实际写着的。
        found: Option<String>,
    },

    /// 编号不连续。
    #[error("冻结编号必须从 1 开始连续递增：第 {index} 条是 {found}（期望 {expected}）")]
    BadSequence {
        /// 第几条。
        index: usize,
        /// 期望的编号。
        expected: u64,
        /// 实际写着的。
        found: u64,
    },

    /// 中间有一行坏数据（不是末尾的半截尾巴）。
    #[error("冻结日志第 {index} 行不是合法记录：{detail}（这一行**不在末尾** ⇒ 不是崩溃留下的半截尾巴）")]
    MalformedRecord {
        /// 第几行（1-based）。
        index: usize,
        /// 解析器的抱怨。
        detail: String,
    },

    /// 格式版本不认识。
    #[error("冻结记录的格式版本不认识：{found}（本 crate 支持 {supported}）")]
    UnsupportedFormat {
        /// 记录里的版本。
        found: u32,
        /// 本 crate 支持的版本。
        supported: u32,
    },

    /// 投影器自称的内容哈希与它自己的字节算出来的不一致。
    #[error(
        "投影器自称的草稿哈希 {reported} 与它自己的字节算出来的 {computed} 不一致 —— 冻结记录不能写下一个自己都对不上的哈希"
    )]
    HashDisagreement {
        /// 投影器写在版本戳里的哈希。
        reported: String,
        /// 从 `to_bytes()` 重算出来的哈希。
        computed: String,
    },

    /// 读写失败。
    #[error("冻结日志读写失败：{path}（{source}）")]
    Io {
        /// 出问题的路径。
        path: PathBuf,
        /// 底层错误。
        #[source]
        source: std::io::Error,
    },

    /// 序列化失败。
    #[error("冻结记录序列化失败：{detail}")]
    Serialize {
        /// 细节。
        detail: String,
    },
}

/// 复现核对失败的原因（**逐项报**，而不是一句"对不上"）。
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum FreezeMismatch {
    /// 结构指纹不同。
    #[error("结构指纹不同：记录里是 {recorded}，重放出来是 {reproduced}")]
    StateFingerprint {
        /// 记录里的。
        recorded: String,
        /// 重放出来的。
        reproduced: String,
    },
    /// 草稿哈希不同。
    #[error("草稿哈希不同：记录里是 {recorded}，重新投影出来是 {reproduced}")]
    DraftHash {
        /// 记录里的。
        recorded: String,
        /// 重新投影出来的。
        reproduced: String,
    },
    /// 草稿字节数不同。
    #[error("草稿字节数不同：记录里是 {recorded}，重新投影出来是 {reproduced}")]
    DraftBytes {
        /// 记录里的。
        recorded: u64,
        /// 重新投影出来的。
        reproduced: u64,
    },
    /// 版本戳变了（字节可能相同，但产出它的版本不同）。
    #[error("版本戳变了：记录 {recorded:?} vs 现在 {reproduced:?}")]
    StampChanged {
        /// 记录里的戳（可读形式）。
        recorded: String,
        /// 现在的戳。
        reproduced: String,
    },
}

/// 一条冻结记录（**只追加、不可变**）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreezeRecord {
    /// 记录格式版本。
    pub format_version: u32,
    /// 第几次冻结（从 1 开始）。
    pub freeze_id: u64,
    /// 纳入的 op 条数（结构切点）。
    pub ops_included: u64,
    /// 冻结那一刻的结构指纹。
    pub state_fingerprint: String,
    /// 投影版本戳（含草稿内容哈希）。
    pub stamp: ProjectionStamp,
    /// 草稿字节数。
    pub draft_bytes: u64,
    /// 逻辑时钟（不读墙钟）。
    pub clock: LogicalClock,
    /// 上一条记录的指纹（第一条为 `None`）。
    pub previous_hash: Option<String>,
    /// 本条记录的指纹（**由除它自己以外的全部字段算出**）。
    pub record_hash: String,
}

impl FreezeRecord {
    /// 用给定的内容封一条记录（算好 `record_hash`）。
    ///
    /// # Errors
    /// [`FreezeError::Serialize`]：规范化 JSON 序列化失败。
    #[allow(clippy::too_many_arguments)]
    pub fn seal(
        freeze_id: u64,
        ops_included: u64,
        state_fingerprint: impl Into<String>,
        stamp: ProjectionStamp,
        draft_bytes: u64,
        clock: LogicalClock,
        previous_hash: Option<String>,
    ) -> Result<Self, FreezeError> {
        let mut record = Self {
            format_version: FREEZE_FORMAT_VERSION,
            freeze_id,
            ops_included,
            state_fingerprint: state_fingerprint.into(),
            stamp,
            draft_bytes,
            clock,
            previous_hash,
            record_hash: String::new(),
        };
        record.record_hash = record.compute_hash()?;
        Ok(record)
    }

    /// 重算指纹（`record_hash` 置空之后算规范化 JSON 的 sha256）。
    ///
    /// # Errors
    /// [`FreezeError::Serialize`]。
    pub fn compute_hash(&self) -> Result<String, FreezeError> {
        let mut bare = self.clone();
        bare.record_hash = String::new();
        let bytes = serde_json::to_vec(&bare).map_err(|err| FreezeError::Serialize {
            detail: err.to_string(),
        })?;
        Ok(sha256_hex(&bytes))
    }

    /// 指纹对不对。
    #[must_use]
    pub fn hash_is_valid(&self) -> bool {
        self.compute_hash()
            .map(|hash| hash == self.record_hash)
            .unwrap_or(false)
    }

    /// 这一行是不是"整条记录"（版本、指纹、编号都自洽）。
    ///
    /// # Errors
    /// 见 [`FreezeError`]。
    pub fn validate(&self, index: usize) -> Result<(), FreezeError> {
        if self.format_version != FREEZE_FORMAT_VERSION {
            return Err(FreezeError::UnsupportedFormat {
                found: self.format_version,
                supported: FREEZE_FORMAT_VERSION,
            });
        }
        if !self.hash_is_valid() {
            return Err(FreezeError::RecordHashMismatch {
                index,
                freeze_id: self.freeze_id,
            });
        }
        Ok(())
    }
}

/// **只追加**的冻结日志（内存态 + 可选落盘）。
pub struct FreezeLog {
    records: Vec<FreezeRecord>,
    path: Option<PathBuf>,
    torn_tail_bytes: u64,
}

impl std::fmt::Debug for FreezeLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FreezeLog")
            .field("records", &self.records.len())
            .field("path", &self.path)
            .field("torn_tail_bytes", &self.torn_tail_bytes)
            .finish()
    }
}

impl FreezeLog {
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
    /// - [`FreezeError::Io`]：读不了（权限/目录不存在）；
    /// - [`FreezeError::RecordHashMismatch`] / [`FreezeError::BrokenChain`] /
    ///   [`FreezeError::BadSequence`] / [`FreezeError::MalformedRecord`] / [`FreezeError::UnsupportedFormat`]：
    ///   日志不可信（**必须失败**，不许"尽力读一部分"）。
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, FreezeError> {
        let path = path.into();
        let mut log = Self {
            records: Vec::new(),
            path: Some(path.clone()),
            torn_tail_bytes: 0,
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(log),
            Err(source) => return Err(FreezeError::Io { path, source }),
        };
        log.load(&bytes)?;
        Ok(log)
    }

    /// 从字节里装载并校验（判据直接喂字节，不碰盘）。
    ///
    /// # Errors
    /// 同 [`Self::open`] 的解析类错误。
    pub fn load(&mut self, bytes: &[u8]) -> Result<(), FreezeError> {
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
            let record: FreezeRecord =
                serde_json::from_str(trimmed).map_err(|err| FreezeError::MalformedRecord {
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
    /// 见 [`FreezeError`] 的链类变体。
    pub fn verify(&self) -> Result<(), FreezeError> {
        let mut expected_previous: Option<String> = None;
        for (position, record) in self.records.iter().enumerate() {
            let index = position.saturating_add(1);
            record.validate(index)?;
            let expected_id = u64::try_from(index).unwrap_or(0);
            if record.freeze_id != expected_id {
                return Err(FreezeError::BadSequence {
                    index,
                    expected: expected_id,
                    found: record.freeze_id,
                });
            }
            if record.previous_hash != expected_previous {
                return Err(FreezeError::BrokenChain {
                    index,
                    freeze_id: record.freeze_id,
                    expected: expected_previous.unwrap_or_default(),
                    found: record.previous_hash.clone(),
                });
            }
            expected_previous = Some(record.record_hash.clone());
        }
        Ok(())
    }

    /// 追加一条（**只增**）：先落盘、再进内存；落盘失败时内存也不变。
    ///
    /// `state_fingerprint` 与 `stamp`/`draft_bytes` 由调用方从"冻结那一刻的结构与投影"取得
    /// （用 [`freeze`] 一次算好更省事）。
    ///
    /// # Errors
    /// - [`FreezeError::Io`]：写盘失败；
    /// - [`FreezeError::Serialize`]：序列化失败。
    pub fn append(
        &mut self,
        ops_included: u64,
        state_fingerprint: impl Into<String>,
        stamp: ProjectionStamp,
        draft_bytes: u64,
        clock: LogicalClock,
    ) -> Result<FreezeRecord, FreezeError> {
        let next_id = u64::try_from(self.records.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        let previous_hash = self.records.last().map(|record| record.record_hash.clone());
        let record = FreezeRecord::seal(
            next_id,
            ops_included,
            state_fingerprint,
            stamp,
            draft_bytes,
            clock,
            previous_hash,
        )?;
        if let Some(path) = self.path.clone() {
            self.write_record(&path, &record)?;
        }
        self.records.push(record.clone());
        Ok(record)
    }

    /// 记录（只读）。
    #[must_use]
    pub fn records(&self) -> &[FreezeRecord] {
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
    pub fn latest(&self) -> Option<&FreezeRecord> {
        self.records.last()
    }

    /// 按编号取一条。
    #[must_use]
    pub fn get(&self, freeze_id: u64) -> Option<&FreezeRecord> {
        let position = usize::try_from(freeze_id).ok()?.checked_sub(1)?;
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
    /// [`FreezeError::Serialize`]。
    pub fn encode_record(record: &FreezeRecord) -> Result<Vec<u8>, FreezeError> {
        let mut bytes = serde_json::to_vec(record).map_err(|err| FreezeError::Serialize {
            detail: err.to_string(),
        })?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// 从一行解析（末端的 `\r`/`\n` 会被去掉）。
    ///
    /// # Errors
    /// [`FreezeError::MalformedRecord`]。
    pub fn parse_line(line: &str, index: usize) -> Result<FreezeRecord, FreezeError> {
        serde_json::from_str(line.trim_end_matches(['\r', '\n'])).map_err(|err| {
            FreezeError::MalformedRecord {
                index,
                detail: err.to_string(),
            }
        })
    }

    /// 落盘一行：先（必要时）截掉半截尾巴，再 `write_all` + `sync_data`。
    ///
    /// `sync_data` 是刻意的：冻结点是**交付凭证**，如果它随着一次崩溃消失，
    /// 而草稿已经交出去了，那"这份草稿出自哪个结构版本"就永远答不上来了。
    fn write_record(&mut self, path: &Path, record: &FreezeRecord) -> Result<(), FreezeError> {
        if self.torn_tail_bytes > 0 {
            let valid_prefix = std::fs::metadata(path)
                .map(|meta| meta.len())
                .map_err(|source| FreezeError::Io {
                    path: path.to_path_buf(),
                    source,
                })?
                .saturating_sub(self.torn_tail_bytes);
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(|source| FreezeError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
            file.set_len(valid_prefix)
                .map_err(|source| FreezeError::Io {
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
            .map_err(|source| FreezeError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        file.write_all(&line).map_err(|source| FreezeError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        file.sync_data().map_err(|source| FreezeError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

    /// 把一条校验过的记录接进来（编号与链必须对得上）。
    fn push_checked(&mut self, record: FreezeRecord, index: usize) -> Result<(), FreezeError> {
        let expected_id = u64::try_from(self.records.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        if record.freeze_id != expected_id {
            return Err(FreezeError::BadSequence {
                index,
                expected: expected_id,
                found: record.freeze_id,
            });
        }
        let expected_previous = self.records.last().map(|last| last.record_hash.clone());
        if record.previous_hash != expected_previous {
            return Err(FreezeError::BrokenChain {
                index,
                freeze_id: record.freeze_id,
                expected: expected_previous.unwrap_or_default(),
                found: record.previous_hash.clone(),
            });
        }
        self.records.push(record);
        Ok(())
    }
}

/// 用"冻结那一刻的结构 + 投影"造一条记录所需的三样东西。
///
/// **内容哈希要重算一遍**：投影器写在版本戳里的哈希是"它自己说的"，
/// 而记录里要写的是"从它将要交付的那串字节算出来的"。两者不一致 ⇒ 显式失败
/// （[`FreezeError::HashDisagreement`]）—— 这条自查在[真链路判据]里有反例。
///
/// [真链路判据]: https://example.invalid
///
/// # Errors
/// - [`FreezeError::Serialize`]：投影序列化失败；
/// - [`FreezeError::HashDisagreement`]：自称的哈希与算出来的不一致。
pub fn freeze_inputs(
    timeline: &Timeline,
    projection: &Projection,
) -> Result<(String, ProjectionStamp, u64), FreezeError> {
    let state_fingerprint = timeline.state_fingerprint();
    let bytes = projection
        .to_bytes()
        .map_err(|err| FreezeError::Serialize {
            detail: err.to_string(),
        })?;
    let computed = sha256_hex(&bytes);
    if computed != projection.stamp.content_hash {
        return Err(FreezeError::HashDisagreement {
            reported: projection.stamp.content_hash.clone(),
            computed,
        });
    }
    let draft_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    Ok((state_fingerprint, projection.stamp.clone(), draft_bytes))
}

/// 一次到位的冻结：算出结构指纹与草稿哈希，封一条记录。
///
/// # Errors
/// 见 [`freeze_inputs`]；另外 [`FreezeError::Serialize`] / [`FreezeError::HashDisagreement`]。
pub fn freeze(
    freeze_id: u64,
    ops_included: u64,
    timeline: &Timeline,
    projection: &Projection,
    clock: LogicalClock,
    previous_hash: Option<String>,
) -> Result<FreezeRecord, FreezeError> {
    let (state_fingerprint, stamp, draft_bytes) = freeze_inputs(timeline, projection)?;
    FreezeRecord::seal(
        freeze_id,
        ops_included,
        state_fingerprint,
        stamp,
        draft_bytes,
        clock,
        previous_hash,
    )
}

/// **复现核对**：记录里写下的三个数，今天能不能一模一样地做出来。
///
/// # Errors
/// [`FreezeMismatch`]：逐项报告哪里不一样（结构指纹 / 草稿哈希 / 草稿字节数）。
pub fn verify_reproduction(
    record: &FreezeRecord,
    timeline: &Timeline,
    projection: &Projection,
) -> Result<(), FreezeMismatch> {
    let reproduced_fingerprint = timeline.state_fingerprint();
    if reproduced_fingerprint != record.state_fingerprint {
        return Err(FreezeMismatch::StateFingerprint {
            recorded: record.state_fingerprint.clone(),
            reproduced: reproduced_fingerprint,
        });
    }
    let bytes = projection
        .to_bytes()
        .map_err(|err| FreezeMismatch::DraftHash {
            recorded: record.stamp.content_hash.clone(),
            reproduced: format!("投影序列化失败：{err}"),
        })?;
    let reproduced_hash = sha256_hex(&bytes);
    if reproduced_hash != record.stamp.content_hash {
        return Err(FreezeMismatch::DraftHash {
            recorded: record.stamp.content_hash.clone(),
            reproduced: reproduced_hash,
        });
    }
    let reproduced_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if reproduced_bytes != record.draft_bytes {
        return Err(FreezeMismatch::DraftBytes {
            recorded: record.draft_bytes,
            reproduced: reproduced_bytes,
        });
    }
    if projection.stamp != record.stamp {
        return Err(FreezeMismatch::StampChanged {
            recorded: describe_stamp(&record.stamp),
            reproduced: describe_stamp(&projection.stamp),
        });
    }
    Ok(())
}

/// 版本戳的可读形式（只用于错误信息）。
fn describe_stamp(stamp: &ProjectionStamp) -> String {
    format!(
        "产品 {} / 协议 {} / 模型 {} / 剪映 {} / schema {} / 哈希 {}",
        stamp.product_version,
        stamp.protocol_version,
        stamp.model_version,
        stamp.jianying_version.as_deref().unwrap_or("未知"),
        stamp.schema_version,
        stamp.content_hash
    )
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
    use draftlink_model::{Anchor, Clip, Project, Rational, Track, TrackKind};
    use proptest::prelude::*;

    fn clock(lamport: u64, seq: u64) -> LogicalClock {
        LogicalClock::new(lamport, "alice", seq)
    }

    fn stamp(hash: &str) -> ProjectionStamp {
        ProjectionStamp {
            product_version: "0.1.0".to_string(),
            protocol_version: "draftlink.v1".to_string(),
            model_version: "0.1.0".to_string(),
            jianying_version: Some("5.9.0".to_string()),
            schema_version: "360000".to_string(),
            content_hash: hash.to_string(),
        }
    }

    fn record(id: u64, previous: Option<String>, content: &str) -> FreezeRecord {
        FreezeRecord::seal(
            id,
            7,
            format!("fp-{content}"),
            stamp(&format!("hash-{content}")),
            128,
            clock(id, id),
            previous,
        )
        .expect("封记录")
    }

    fn chain_of(count: u64) -> Vec<FreezeRecord> {
        let mut records = Vec::new();
        let mut previous: Option<String> = None;
        for id in 1..=count {
            let next = record(id, previous.clone(), &format!("c{id}"));
            previous = Some(next.record_hash.clone());
            records.push(next);
        }
        records
    }

    fn log_from(records: &[FreezeRecord]) -> FreezeLog {
        let mut bytes = Vec::new();
        for record in records {
            bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
        }
        let mut log = FreezeLog::in_memory();
        log.load(&bytes).expect("装载");
        log
    }

    /// 一条记录：封完就能自证；改动任何一个字段都会立刻被指纹抓住。
    #[test]
    fn a_sealed_record_verifies_itself_and_any_edit_breaks_the_hash() {
        let sealed = record(1, None, "x");
        assert!(sealed.hash_is_valid());
        assert_eq!(sealed.record_hash.len(), 64, "sha256 十六进制");
        assert!(sealed.validate(1).is_ok());

        let mut edited = sealed.clone();
        edited.ops_included = 8;
        assert!(!edited.hash_is_valid(), "改了字段还想过指纹？");
        assert!(matches!(
            edited.validate(1),
            Err(FreezeError::RecordHashMismatch { .. })
        ));

        let mut edited = sealed.clone();
        edited.state_fingerprint = "别的指纹".to_string();
        assert!(!edited.hash_is_valid());

        let mut edited = sealed.clone();
        edited.stamp.content_hash = "deadbeef".to_string();
        assert!(!edited.hash_is_valid());

        let mut edited = sealed.clone();
        edited.clock = clock(99, 99);
        assert!(!edited.hash_is_valid(), "逻辑时钟也在指纹里");

        let mut edited = sealed.clone();
        edited.draft_bytes = 129;
        assert!(!edited.hash_is_valid());
    }

    /// 编码 / 解析往返：含中文、引号、反斜杠的字符串也不许把行搞坏。
    #[test]
    fn records_round_trip_through_one_line_each() {
        let nasty = FreezeRecord::seal(
            1,
            0,
            "含\"引号\"与\\反斜杠\\还有\n换行?",
            stamp("h"),
            1,
            clock(1, 1),
            None,
        )
        .expect("封记录");
        let line = FreezeLog::encode_record(&nasty).expect("编码");
        assert_eq!(line.last().copied(), Some(b'\n'), "一行以换行结束");
        assert_eq!(
            line.iter().filter(|byte| **byte == b'\n').count(),
            1,
            "行内不许有换行（否则一条记录会变成两行）"
        );
        let parsed =
            FreezeLog::parse_line(std::str::from_utf8(&line).expect("utf8"), 1).expect("解析");
        assert_eq!(parsed, nasty, "逐字段往返");
    }

    /// 链：编号递增、每条指向上一条；空日志也自洽。
    #[test]
    fn an_appended_chain_links_each_record_to_the_previous_one() {
        let mut log = FreezeLog::in_memory();
        assert!(log.is_empty());
        assert!(log.latest().is_none());
        log.verify().expect("空日志必须自洽");

        let mut previous: Option<String> = None;
        for id in 1..=3u64 {
            let appended = log
                .append(
                    10 * id,
                    format!("fp-{id}"),
                    stamp(&format!("hash-{id}")),
                    64,
                    clock(id, id),
                )
                .expect("追加");
            assert_eq!(appended.freeze_id, id);
            assert_eq!(appended.previous_hash, previous);
            previous = Some(appended.record_hash.clone());
        }
        assert_eq!(log.len(), 3);
        assert_eq!(log.latest().map(|r| r.freeze_id), Some(3));
        assert_eq!(
            log.get(2).map(|r| r.state_fingerprint.as_str()),
            Some("fp-2")
        );
        assert!(log.get(4).is_none());
        log.verify().expect("链必须自洽");
    }

    /// 篡改 / 删除 / 换序 / 跳号 / 版本不认识 ⇒ 全部显式失败（**不许尽力读**）。
    #[test]
    fn tampering_with_history_is_refused() {
        let records = chain_of(3);

        // ① 改一条记录的内容（不重封）= 指纹对不上。
        let mut tampered = records.clone();
        tampered[1].ops_included = 999;
        let mut bytes = Vec::new();
        for record in &tampered {
            bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
        }
        let err = FreezeLog::in_memory()
            .load(&bytes)
            .expect_err("改内容必须失败");
        assert!(
            matches!(err, FreezeError::RecordHashMismatch { index: 2, .. }),
            "{err:?}"
        );

        // ② 删掉中间一条 = 断链。
        let mut dropped = records.clone();
        dropped.remove(1);
        let mut bytes = Vec::new();
        for record in &dropped {
            bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
        }
        let err = FreezeLog::in_memory()
            .load(&bytes)
            .expect_err("删一条必须失败");
        assert!(
            matches!(
                err,
                FreezeError::BadSequence { .. } | FreezeError::BrokenChain { .. }
            ),
            "{err:?}"
        );

        // ③ 换序（第 2、3 条互换）= 断链。
        let mut swapped = records.clone();
        swapped.swap(1, 2);
        let mut bytes = Vec::new();
        for record in &swapped {
            bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
        }
        let err = FreezeLog::in_memory()
            .load(&bytes)
            .expect_err("换序必须失败");
        assert!(matches!(err, FreezeError::BadSequence { .. }), "{err:?}");

        // ④ 跳号（手工把第 2 条改成编号 5 并重封）= 编号不连续。
        let mut jumped = records.clone();
        jumped[1] = FreezeRecord::seal(
            5,
            jumped[1].ops_included,
            jumped[1].state_fingerprint.clone(),
            jumped[1].stamp.clone(),
            jumped[1].draft_bytes,
            jumped[1].clock.clone(),
            jumped[1].previous_hash.clone(),
        )
        .expect("重封");
        let mut bytes = Vec::new();
        for record in &jumped {
            bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
        }
        let err = FreezeLog::in_memory()
            .load(&bytes)
            .expect_err("跳号必须失败");
        assert!(matches!(err, FreezeError::BadSequence { .. }), "{err:?}");

        // ⑤ 格式版本不认识。
        let mut future = records.clone();
        future[0] =
            FreezeRecord::seal(1, 1, "x", stamp("h"), 1, clock(1, 1), None).expect("封记录");
        future[0].format_version = 99;
        future[0].record_hash = future[0].compute_hash().expect("重封");
        let mut bytes = Vec::new();
        for record in &future {
            bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
        }
        let err = FreezeLog::in_memory()
            .load(&bytes)
            .expect_err("版本必须挡住");
        assert!(
            matches!(err, FreezeError::UnsupportedFormat { found: 99, .. }),
            "{err:?}"
        );

        // ⑥ 中间夹一行坏数据 = 不是"半截尾巴"，是有人动了文件。
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&FreezeLog::encode_record(&records[0]).expect("编码"));
        bytes.extend_from_slice(b"{ this is not json }\n");
        bytes.extend_from_slice(&FreezeLog::encode_record(&records[1]).expect("编码"));
        let err = FreezeLog::in_memory()
            .load(&bytes)
            .expect_err("坏行必须失败");
        assert!(
            matches!(err, FreezeError::MalformedRecord { index: 2, .. }),
            "{err:?}"
        );
    }

    /// 末尾半截尾巴：**可见**、不算历史、不阻止读取，且下一次追加会把它截掉。
    #[test]
    fn a_torn_tail_is_visible_and_is_dropped_by_the_next_append() {
        let records = chain_of(2);
        let mut bytes = Vec::new();
        for record in &records {
            bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
        }
        let torn = br#"{"format_version":1,"freeze_id":3,"ops_incl"#;
        bytes.extend_from_slice(torn);

        let mut log = FreezeLog::in_memory();
        log.load(&bytes).expect("半截尾巴不该让读取失败");
        assert_eq!(log.len(), 2, "半截的那条不算历史");
        assert_eq!(
            log.torn_tail_bytes(),
            u64::try_from(torn.len()).unwrap_or(0),
            "半截尾巴必须可见"
        );
        log.verify().expect("两条有效记录仍然自洽");

        // 手工模拟"落盘 + 半截尾巴 + 再追加"：截掉尾巴之后文件里只剩完整行。
        let dir = std::env::temp_dir().join(format!(
            "draftlink-freeze-unit-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建目录");
        let path = dir.join("log.ndjson");
        std::fs::write(&path, &bytes).expect("写文件");
        let mut log = FreezeLog::open(&path).expect("打开");
        assert_eq!(
            log.torn_tail_bytes(),
            u64::try_from(torn.len()).unwrap_or(0)
        );
        let appended = log
            .append(30, "fp-3", stamp("hash-3"), 32, clock(3, 3))
            .expect("追加");
        assert_eq!(appended.freeze_id, 3);
        assert_eq!(log.torn_tail_bytes(), 0, "截掉之后不该再报告半截");
        // 逐行都能解析，且没有半截残留。
        let text = std::fs::read_to_string(&path).expect("读回");
        assert!(text.ends_with('\n'));
        for (position, line) in text.lines().enumerate() {
            FreezeLog::parse_line(line, position + 1).expect("每一行都必须是完整记录");
        }
        assert_eq!(text.lines().count(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **已知边界**：末尾截断查不出来（前缀本身也是合法链）—— 由 L2 属性当场暴露。
    ///
    /// 这条判据的作用不是"验实现"，而是把边界**写死**：它明确断言"截断会通过"，
    /// 于是将来若有人声称"链校验能发现截断"，这条判据会先红（而真正的解法是外部锚，见 G-79）。
    #[test]
    fn truncating_the_tail_is_undetectable_by_the_chain_alone() {
        let records = chain_of(3);
        let mut bytes = Vec::new();
        for record in &records[..2] {
            bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
        }
        let log = log_from(&records[..2]);
        assert_eq!(log.len(), 2, "前缀仍是一条合法链");
        log.verify().expect("前缀必须自洽");
        // 而**非末尾**删除一定红（同一个文件里删中间那条）。
        let mut bytes_missing_middle = Vec::new();
        bytes_missing_middle
            .extend_from_slice(&FreezeLog::encode_record(&records[0]).expect("编码"));
        bytes_missing_middle
            .extend_from_slice(&FreezeLog::encode_record(&records[2]).expect("编码"));
        let err = FreezeLog::in_memory()
            .load(&bytes_missing_middle)
            .expect_err("删中间那条必须红");
        assert!(matches!(err, FreezeError::BadSequence { .. }), "{err:?}");
        let _ = bytes;
    }

    /// 投影器的自报哈希与它自己的字节对不上 ⇒ 拒绝封记录（**自查**）。
    #[test]
    fn a_disagreeing_content_hash_is_refused() {
        let timeline = timeline_with_clip();
        let options = options();
        let projected = crate::projector::project(&timeline, &options).expect("投影");
        let (fingerprint, stamp_out, bytes) =
            freeze_inputs(&timeline, &projected).expect("冻结输入");
        assert_eq!(fingerprint, timeline.state_fingerprint());
        assert_eq!(
            bytes,
            u64::try_from(projected.to_bytes().expect("字节").len()).unwrap_or(0)
        );
        assert_eq!(stamp_out.content_hash, projected.stamp.content_hash);

        // 把自称的哈希改一个字符 ⇒ 必须失败。
        let mut lying = projected.clone();
        lying.stamp.content_hash = "0".repeat(64);
        let err = freeze_inputs(&timeline, &lying).expect_err("自称的哈希对不上必须报错");
        assert!(
            matches!(err, FreezeError::HashDisagreement { .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("不一致"), "{err}");
    }

    /// 复现判据：结构一动，三条核对里至少有一条要红。
    #[test]
    fn reproduction_catches_a_changed_structure() {
        let timeline = timeline_with_clip();
        let options = options();
        let projected = crate::projector::project(&timeline, &options).expect("投影");
        let record = freeze(1, 3, &timeline, &projected, clock(1, 1), None).expect("冻结");
        assert_eq!(record.ops_included, 3);
        assert!(record.draft_bytes > 0);

        verify_reproduction(&record, &timeline, &projected).expect("同一结构必须复现");

        // ① 结构变了（加一个片段）⇒ 结构指纹先红。
        let mut changed = timeline.clone();
        changed.clips.insert(
            "clip-extra".to_string(),
            clip("clip-extra", "track-video-1", 0, 500_000),
        );
        let err =
            verify_reproduction(&record, &changed, &projected).expect_err("结构变了必须报不匹配");
        assert!(
            matches!(err, FreezeMismatch::StateFingerprint { .. }),
            "{err:?}"
        );

        // ② 结构没变、但投影参数变了（草稿名 / schema 版本）⇒ 草稿哈希红。
        let mut other_options = options.clone();
        other_options.draft_name = "另一个名字".to_string();
        other_options.schema.content_version = "370000".to_string();
        let reprojected = crate::projector::project(&timeline, &other_options).expect("投影");
        assert_ne!(
            reprojected.stamp.content_hash, projected.stamp.content_hash,
            "夹具自检：投影参数变了，字节必须变（否则这条判据没有牙齿）"
        );
        let err = verify_reproduction(&record, &timeline, &reprojected)
            .expect_err("投影参数变了必须报不匹配");
        assert!(
            matches!(
                err,
                FreezeMismatch::DraftHash { .. } | FreezeMismatch::StampChanged { .. }
            ),
            "{err:?}"
        );

        // ③ 记录里的字节数被改小 ⇒ 草稿字节数红（哈希先红也接受：两条都是"对不上"）。
        let mut shrunk = record.clone();
        shrunk.draft_bytes = record.draft_bytes.saturating_sub(1);
        let err = verify_reproduction(&shrunk, &timeline, &projected)
            .expect_err("字节数对不上必须报不匹配");
        assert!(
            matches!(
                err,
                FreezeMismatch::DraftBytes { .. } | FreezeMismatch::DraftHash { .. }
            ),
            "{err:?}"
        );
    }

    /// 同输入两次冻结 ⇒ 记录指纹相同（**证明记录里没有墙钟/随机数**）。
    #[test]
    fn two_freezes_of_the_same_input_produce_the_same_record_hash() {
        let timeline = timeline_with_clip();
        let projected = crate::projector::project(&timeline, &options()).expect("投影");
        let first = freeze(1, 3, &timeline, &projected, clock(1, 1), None).expect("冻结");
        let second = freeze(1, 3, &timeline, &projected, clock(1, 1), None).expect("再冻结");
        assert_eq!(first.record_hash, second.record_hash);
        assert_eq!(first, second);
        // 换一个逻辑时钟 ⇒ 记录不同（时钟是被记录下来的事实）。
        let third = freeze(1, 3, &timeline, &projected, clock(2, 2), None).expect("冻结");
        assert_ne!(first.record_hash, third.record_hash);
    }

    fn timeline_with_clip() -> Timeline {
        let mut timeline = Timeline::empty(Project::empty("proj-freeze", "冻结用例"));
        timeline.tracks.insert(
            1,
            Track {
                track_id: "track-video-1".to_string(),
                kind: TrackKind::Sequence,
                index: 1,
                locked: false,
                owner_hint: None,
            },
        );
        timeline.clips.insert(
            "clip-1".to_string(),
            clip("clip-1", "track-video-1", 0, 1_000_000),
        );
        timeline
    }

    fn clip(id: &str, track: &str, in_us: i64, out_us: i64) -> Clip {
        Clip {
            clip_id: id.to_string(),
            track_id: track.to_string(),
            asset_id: "draftlink-asset-v1:sha256:aa:100".to_string(),
            source_in: Rational::micros(in_us),
            source_out: Rational::micros(out_us),
            anchor: Anchor::tail(),
            start: Rational::ZERO,
            order_clock: None,
            cut_clock: None,
            place_clock: None,
            properties: Vec::new(),
            tombstone: None,
        }
    }

    fn options() -> crate::projector::ProjectionOptions {
        let mut options = crate::projector::ProjectionOptions::new("冻结用例");
        options.force_unsupported_version = true;
        options.asset_materials.insert(
            "draftlink-asset-v1:sha256:aa:100".to_string(),
            crate::projector::AssetMaterialInfo {
                path: "D:/media/a.mp4".to_string(),
                width: Some(1920),
                height: Some(1080),
                has_audio: true,
            },
        );
        options
    }

    /// **L2 属性**：任意条数的链，随便怎么篡改都不许"静默通过"。
    mod chain_properties {
        use super::*;

        fn count() -> impl Strategy<Value = usize> {
            1usize..8
        }

        proptest! {
            /// ① 完好链：装载 + 校验必须通过，条数与编号都对。
            #[test]
            fn an_intact_chain_always_loads(len in count()) {
                let records = chain_of(u64::try_from(len).unwrap_or(1));
                let log = log_from(&records);
                prop_assert_eq!(log.len(), len);
                prop_assert!(log.verify().is_ok());
                for (position, record) in log.records().iter().enumerate() {
                    prop_assert_eq!(record.freeze_id, u64::try_from(position + 1).unwrap_or(0));
                    prop_assert!(record.hash_is_valid());
                }
            }

            /// ② 改动任意一条的**任意字段**（不重封）⇒ 装载必须失败。
            #[test]
            fn editing_any_field_of_any_record_is_refused(
                len in count(),
                victim in 0usize..8,
                field in 0u8..5,
                value in 1u64..1000,
            ) {
                prop_assume!(victim < len);
                let records = chain_of(u64::try_from(len).unwrap_or(1));
                let mut tampered = records.clone();
                if let Some(target) = tampered.get_mut(victim) {
                    match field {
                        // 用"相对当前值再加一点"来改：否则**恰好改成原值**就成了空操作，
                        // 而空操作当然应该装载成功（判据的输入必须真的有牙齿）。
                        0 => target.ops_included = target.ops_included.saturating_add(value),
                        1 => target.draft_bytes = target.draft_bytes.saturating_add(value),
                        2 => target.state_fingerprint = format!("改过-{value}"),
                        3 => target.stamp.content_hash = format!("{value:064x}"),
                        _ => {
                            target.clock = LogicalClock::new(
                                target.clock.lamport.saturating_add(value),
                                target.clock.actor.clone(),
                                target.clock.seq,
                            )
                        }
                    }
                }
                // 夹具自检：这一改必须真的改了东西（`record_hash` 是"存下来的"，
                // 改了别的字段之后它只是**过期**了 —— 这正是装载要查的东西）。
                prop_assert_ne!(tampered.get(victim), records.get(victim));
                let mut bytes = Vec::new();
                for record in &tampered {
                    bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
                }
                let mut log = FreezeLog::in_memory();
                let outcome = log.load(&bytes);
                prop_assert!(outcome.is_err(), "改过的记录不许装载成功");
            }

            /// ③ 删掉**非末尾**的任意一条 ⇒ 装载必须失败；换序任意两条也失败。
            ///
            /// **末尾截断是另一回事**：一条链的前缀本身也是一条合法的链，因此
            /// "把最后几条删掉"这件事**链校验查不出来**（它需要一个外部锚 —— 见 G-79）。
            /// 这条性质因此把两侧都写清楚：非末尾删除必须红，末尾截断**允许**通过。
            #[test]
            fn dropping_or_swapping_records_is_refused(len in 2usize..8, victim in 0usize..8) {
                prop_assume!(victim < len);
                let records = chain_of(u64::try_from(len).unwrap_or(1));

                // 非末尾删除 ⇒ 后面的记录编号与链都对不上 ⇒ 必须失败。
                if victim + 1 < len {
                    let mut dropped = records.clone();
                    dropped.remove(victim);
                    let mut bytes = Vec::new();
                    for record in &dropped {
                        bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
                    }
                    prop_assert!(FreezeLog::in_memory().load(&bytes).is_err());
                } else {
                    // 末尾截断 ⇒ 前缀仍是合法链（**已知边界**，登记 G-79）。
                    let mut truncated = records.clone();
                    truncated.pop();
                    let mut bytes = Vec::new();
                    for record in &truncated {
                        bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
                    }
                    let log = log_from(&truncated);
                    prop_assert_eq!(log.len(), len - 1);
                    prop_assert!(log.verify().is_ok());
                }

                if len >= 3 {
                    let other = (victim + 1) % len;
                    let mut swapped = records.clone();
                    swapped.swap(victim, other);
                    let mut bytes = Vec::new();
                    for record in &swapped {
                        bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
                    }
                    prop_assert!(FreezeLog::in_memory().load(&bytes).is_err());
                }
            }

            /// ④ 编码/解析往返：任意内容都必须原样回来，且一行只有一个换行。
            #[test]
            fn encoding_round_trips_for_any_text(
                fingerprint in ".{0,40}",
                ops in 0u64..1_000_000,
                bytes_len in 0u64..1_000_000,
                lamport in 0u64..1_000_000,
            ) {
                let record = FreezeRecord::seal(
                    1,
                    ops,
                    fingerprint.clone(),
                    stamp("hash"),
                    bytes_len,
                    LogicalClock::new(lamport, "actor-中文", 1),
                    None,
                )
                .expect("封记录");
                let line = FreezeLog::encode_record(&record).expect("编码");
                prop_assert_eq!(line.iter().filter(|byte| **byte == b'\n').count(), 1);
                let text = std::str::from_utf8(&line).expect("utf8");
                let parsed = FreezeLog::parse_line(text, 1).expect("解析");
                prop_assert_eq!(parsed, record);
            }
        }
    }
}
