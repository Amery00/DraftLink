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
//! 也挡不住"整条链重写"（有写权限的人可以重做一遍）。
//!
//! # 外部锚（G-79 的那一半）
//!
//! 补上上面那两个洞的办法只有一个：把"第 N 条的指纹是什么"**发布到日志之外**
//! （[`ExternalAnchor`]）—— 交付清单、对方手里的副本、签名。之后
//! [`ChainedLog::verify_against`] 拿**别处拿到的**锚集合来对：
//!
//! | 现场 | 链校验 | 锚校验 |
//! |---|---|---|
//! | 改了一条记录的内容 | 红（指纹） | 红 |
//! | 删掉末尾 N 条 | **绿**（前缀是合法链） | **红**（锚说第 N 条存在过） |
//! | 从头重写整条链 | **绿**（自洽） | **红**（第 N 条的指纹变了） |
//!
//! **锚本身也是只追加链式日志**（[`AnchorLog`]）：删掉一个锚同样是"有人动了文件"，
//! 因此它享受同一套机制，而不是"一个谁都能改的 JSON 数组"。
//!
//! ⚠️ **锚只有在真的离开这台机器之后才算数**：如果日志和锚躺在同一个目录里、
//! 用同一个账号就能改，那么能截断日志的人同样能截断锚 —— 那时它只是"多了一份副本"。
//! 这个边界写在 `known-gaps.md` 的 **G-79** 与模块文档里，不靠读者自己想到。

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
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

    /// **外部锚**说第 N 条已经发布过，而这份日志里没有这一条 ⇒ **末尾被截断**。
    #[error(
        "外部锚（发布目标：{published_to}）显示第 {anchored_id} 条已经发布过，而日志里只有 {present} 条 —— **末尾被截断**（链校验看不见这件事：前缀本身就是一条合法链）"
    )]
    TruncatedTail {
        /// 锚声明的记录编号。
        anchored_id: u64,
        /// 日志里实际有多少条。
        present: u64,
        /// 锚的发布目标（人可读）。
        published_to: String,
    },

    /// 锚里的指纹与日志里同编号记录的指纹不同 ⇒ 历史被重写。
    #[error(
        "第 {record_id} 条的指纹与外部锚不一致：锚里是 {expected}，日志里是 {found} —— 历史被重写（链自洽也没用，锚在日志之外）"
    )]
    AnchorMismatch {
        /// 被锚的记录编号。
        record_id: u64,
        /// 锚里的指纹。
        expected: String,
        /// 日志里的指纹。
        found: String,
    },

    /// 空日志没有可锚的东西。
    #[error("日志是空的：没有任何记录可以发布成外部锚")]
    NothingToAnchor,

    /// 锚必须写清"发布到哪儿"。
    #[error("外部锚必须写清发布目标：空的 published_to 等于没有发布（那样它挡不住本机改写者）")]
    EmptyAnchorTarget,

    /// 锚自己不自洽。
    #[error("外部锚自身不合法：{detail}")]
    MalformedAnchor {
        /// 哪里不合法。
        detail: String,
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

/// 外部锚日志的格式版本。
pub const ANCHOR_FORMAT_VERSION: u32 = 1;

/// **外部锚**：把"日志里第 `record_id` 条的指纹是 `record_hash`"发布到日志之外。
///
/// 它是一份**声明**，不是一份证明：谁发布的、发布到哪儿由 `published_to` 如实记着，
/// 本模块**不解释也不校验**那个目标存在（"对方手里有没有这份副本"不是本模块能回答的）。
/// 锚的价值全部来自"它在别处还有一份" —— 见模块文档的诚实边界。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalAnchor {
    /// 格式版本。
    pub format_version: u32,
    /// 锚自己的编号（1-based，只增）。
    pub anchor_id: u64,
    /// 锚链：上一条锚的指纹（第一条为 `None`）。
    pub previous_hash: Option<String>,
    /// 锚自己的指纹（**除它以外全部字段**的 sha256，含被锚的指纹与发布目标）。
    pub anchor_hash: String,
    /// 被锚记录的编号（**日志内**的编号，从 1 开始）。
    ///
    /// 名字带 `anchored_` 前缀是刻意的：本结构自己的编号由 [`ChainedRecord::record_id`]
    /// 给出（它是**锚日志里**的编号）。两个编号都叫 `record_id` 会让调用方读错，
    /// 而 `clippy::misnamed_getters` 也会（正确地）把这件事指出来。
    pub anchored_record_id: u64,
    /// 被锚记录的指纹。
    pub anchored_record_hash: String,
    /// 这次发布的目标（人可读，例如交付清单 / 那份草稿；本模块不解释它）。
    pub published_to: String,
}

impl ExternalAnchor {
    /// 锚自己是否自洽（编号 ≥ 1、指纹非空、发布目标非空）。
    ///
    /// 为什么空目标要拒绝：一个"发布到 `""`"的锚**看起来**像防篡改措施，
    /// 实际什么都没发布 —— 而它会在校验里**通过**（因为日志确实没被改）。
    /// 这种"看起来在工作的保护"比没有保护更糟，所以它必须是显式错误。
    ///
    /// # Errors
    /// [`LogError::MalformedAnchor`]。
    pub fn check_well_formed(&self) -> Result<(), LogError> {
        let bad = |detail: &str| {
            Err(LogError::MalformedAnchor {
                detail: detail.to_string(),
            })
        };
        if self.anchor_id == 0 {
            return bad("锚编号为 0（锚从 1 开始）");
        }
        if self.anchored_record_id == 0 {
            return bad("被锚的记录编号为 0（日志编号从 1 开始）");
        }
        if self.anchored_record_hash.trim().is_empty() {
            return bad("被锚记录的指纹是空的");
        }
        if self.published_to.trim().is_empty() {
            return bad("发布目标是空的（空的 published_to 等于没有发布）");
        }
        Ok(())
    }
}

impl ChainedRecord for ExternalAnchor {
    const SUPPORTED_FORMAT_VERSION: u32 = ANCHOR_FORMAT_VERSION;

    fn format_version(&self) -> u32 {
        self.format_version
    }

    fn record_id(&self) -> u64 {
        self.anchor_id
    }

    fn previous_hash(&self) -> Option<&str> {
        self.previous_hash.as_deref()
    }

    fn stored_hash(&self) -> &str {
        &self.anchor_hash
    }

    fn with_hash_cleared(&self) -> Self {
        let mut bare = self.clone();
        bare.anchor_hash = String::new();
        bare
    }

    fn set_hash(&mut self, hash: String) {
        self.anchor_hash = hash;
    }
}

/// 外部锚日志（**它自己**也是只追加链式日志）。
///
/// 为什么不让锚住在一个普通 JSON 数组里：那样"删掉最后一个锚"是**静默**的
/// —— 而删掉锚正是"让截断重新变得不可见"的那一步。锚日志因此享受同一套机制。
pub type AnchorLog = ChainedLog<ExternalAnchor>;

impl ChainedLog<ExternalAnchor> {
    /// 把 `source` 的**最新一条**发布成锚，并追加进本锚日志（只增）。
    ///
    /// 为什么锚"最新一条"而不是任意一条：调用点（导出流程）想说的是
    /// "我刚刚交付的那份东西对应日志里的第 N 条" —— 那永远是当时的最新一条。
    ///
    /// # Errors
    /// - [`LogError::NothingToAnchor`]：`source` 是空的（**不许凭空造锚**）；
    /// - [`LogError::EmptyAnchorTarget`]：发布目标为空；
    /// - [`LogError::Io`] / [`LogError::Serialize`]：落盘或序列化失败。
    pub fn publish<T: ChainedRecord>(
        &mut self,
        source: &ChainedLog<T>,
        published_to: impl Into<String>,
    ) -> Result<ExternalAnchor, LogError> {
        let published_to = published_to.into();
        if published_to.trim().is_empty() {
            return Err(LogError::EmptyAnchorTarget);
        }
        let latest = source.latest().ok_or(LogError::NothingToAnchor)?;
        let record_id = latest.record_id();
        let record_hash = latest.stored_hash().to_string();
        self.append(|next_id, previous_hash| {
            let mut anchor = ExternalAnchor {
                format_version: ANCHOR_FORMAT_VERSION,
                anchor_id: next_id,
                previous_hash,
                anchor_hash: String::new(),
                anchored_record_id: record_id,
                anchored_record_hash: record_hash.clone(),
                published_to: published_to.clone(),
            };
            // **写盘之前**封好指纹：盘上的每一个锚都必须能自证。
            let hash = anchor.compute_hash()?;
            anchor.set_hash(hash);
            Ok(anchor)
        })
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

    /// **用别处拿到的锚集合校验本日志**（G-79：这一关才查得出"末尾截断"与"整链重写"）。
    ///
    /// 顺序是刻意的：先跑 [`Self::verify`]（记录指纹 / 链 / 编号），再逐条对锚 ——
    /// 两关查的是**不同**的东西，且第二关无法替代第一关
    /// （一条被改过的记录配上"改过之后重新发布的锚"照样对得上，但它已经断链了）。
    /// 因此这个函数**不假设**调用方记得先跑 `verify`。
    ///
    /// 锚集合的**来源**是安全性的全部：[`ExternalAnchor`] 只有在"从别处拿到"时才有意义。
    /// 从同一个目录读回来也能跑（判据就这么做），但那只能证明"两份文件互相对得上"，
    /// 证明不了"没人改过它们"。
    ///
    /// # Errors
    /// - [`LogError::MalformedAnchor`]：锚自己不自洽；
    /// - [`LogError::TruncatedTail`]：锚提到了本日志里不存在的编号；
    /// - [`LogError::AnchorMismatch`]：同编号的指纹与锚不同；
    /// - 以及 [`Self::verify`] 的全部错误。
    pub fn verify_against(&self, anchors: &[ExternalAnchor]) -> Result<(), LogError> {
        self.verify()?;
        let present = u64::try_from(self.records.len()).unwrap_or(u64::MAX);
        for anchor in anchors {
            anchor.check_well_formed()?;
            let Some(record) = self.get(anchor.anchored_record_id) else {
                return Err(LogError::TruncatedTail {
                    anchored_id: anchor.anchored_record_id,
                    present,
                    published_to: anchor.published_to.clone(),
                });
            };
            if record.stored_hash() != anchor.anchored_record_hash {
                return Err(LogError::AnchorMismatch {
                    record_id: anchor.anchored_record_id,
                    expected: anchor.anchored_record_hash.clone(),
                    found: record.stored_hash().to_string(),
                });
            }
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

    fn bytes_of<T: ChainedRecord>(records: &[T]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for record in records {
            bytes.extend_from_slice(&ChainedLog::<T>::encode_record(record).expect("编码"));
        }
        bytes
    }

    /// 按给定载荷造一条链（载荷可控 ⇒ 判据能独立算出期望值）。
    fn chain_of(payloads: &[String]) -> Vec<Toy> {
        let mut records = Vec::new();
        let mut previous: Option<String> = None;
        for (position, payload) in payloads.iter().enumerate() {
            let id = u64::try_from(position + 1).unwrap_or(1);
            let next = Toy::seal(id, payload, previous.clone());
            previous = Some(next.record_hash.clone());
            records.push(next);
        }
        records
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

    // --- 外部锚（G-79 的那一半）--------------------------------------------

    /// **锚查得出末尾截断**（链校验查不出：前缀本身就是一条合法链）。
    #[test]
    fn an_anchor_detects_a_truncated_tail_the_chain_alone_cannot_see() {
        let good = chain(3);
        let mut log = ChainedLog::<Toy>::in_memory();
        log.load(&bytes_of(&good)).expect("装载");
        let mut anchors = AnchorLog::in_memory();
        let anchor = anchors.publish(&log, "交付清单-1").expect("发布");
        assert_eq!(anchor.anchored_record_id, 3, "锚的是**最新**一条");
        assert_eq!(
            anchor.anchored_record_hash, good[2].record_hash,
            "锚里的指纹原样取自记录"
        );
        let anchors_vec = anchors.records().to_vec();

        // 截掉末尾两条 ⇒ 只剩第 1 条。
        let mut truncated = ChainedLog::<Toy>::in_memory();
        truncated.load(&bytes_of(&good[..1])).expect("前缀是合法链");
        truncated
            .verify()
            .expect("链校验对截断是瞎的（这条边界被刻意钉住，不是漏了）");
        let err = truncated
            .verify_against(&anchors_vec)
            .expect_err("锚必须发现截断");
        assert!(
            matches!(
                err,
                LogError::TruncatedTail {
                    anchored_id: 3,
                    present: 1,
                    ..
                }
            ),
            "{err:?}"
        );

        // 边界另一侧：没有锚的时候，前缀照样"通过" —— 防篡改声明来自锚，不来自链。
        truncated
            .verify_against(&[])
            .expect("没有锚就没有防篡改声明");
    }

    /// **锚查得出整链重写**（重写后的链自洽，但锚在日志之外）。
    #[test]
    fn an_anchor_detects_a_whole_chain_rewrite() {
        let good = chain(3);
        let mut log = ChainedLog::<Toy>::in_memory();
        log.load(&bytes_of(&good)).expect("装载");
        let mut anchors = AnchorLog::in_memory();
        anchors.publish(&log, "对方副本").expect("发布");
        let anchors_vec = anchors.records().to_vec();
        log.verify_against(&anchors_vec).expect("原样必须通过");

        // 从头重做一遍历史：改第 1 条的载荷，并把整条链**重新封好**（因此链自洽）。
        let mut rewritten = good.clone();
        rewritten[0].payload = "改过".to_string();
        let mut previous: Option<String> = None;
        for (position, record) in rewritten.iter_mut().enumerate() {
            record.previous_hash = previous.clone();
            let hash = record.compute_hash().expect("重算指纹");
            record.set_hash(hash);
            previous = Some(record.stored_hash().to_string());
            assert_eq!(
                record.record_id,
                u64::try_from(position + 1).unwrap_or(1),
                "夹具自检：编号没动"
            );
        }
        let mut rewritten_log = ChainedLog::<Toy>::in_memory();
        rewritten_log
            .load(&bytes_of(&rewritten))
            .expect("重写后的链自洽");
        rewritten_log.verify().expect("链校验对整链重写也是瞎的");
        let err = rewritten_log
            .verify_against(&anchors_vec)
            .expect_err("锚必须发现重写");
        assert!(
            matches!(err, LogError::AnchorMismatch { record_id: 3, .. }),
            "{err:?}"
        );
        // 而"改过的那一条"自己的指纹确实变了 —— 期望值独立算一遍。
        assert_ne!(rewritten[0].record_hash, good[0].record_hash);
    }

    /// 锚自己不自洽时必须**报错**，而不是被静默跳过（"看起来在工作的保护"最危险）。
    #[test]
    fn a_malformed_anchor_is_refused_not_skipped() {
        let good = chain(2);
        let mut log = ChainedLog::<Toy>::in_memory();
        log.load(&bytes_of(&good)).expect("装载");
        let mut anchors = AnchorLog::in_memory();
        let anchor = anchors.publish(&log, "交付清单").expect("发布");

        let broken = |mutate: fn(&mut ExternalAnchor)| {
            let mut bad = anchor.clone();
            mutate(&mut bad);
            let err = log.verify_against(&[bad]).expect_err("不合法必须报错");
            assert!(matches!(err, LogError::MalformedAnchor { .. }), "{err:?}");
        };
        broken(|a| a.anchor_id = 0);
        broken(|a| a.anchored_record_id = 0);
        broken(|a| a.anchored_record_hash = "   ".to_string());
        broken(|a| a.published_to = String::new());
    }

    /// 锚日志自己也是**只追加链式日志**（删掉一个锚同样是"有人动了文件"）；
    /// 空日志不许造锚，空目标不许发布。
    #[test]
    fn the_anchor_log_is_itself_append_only_and_chained() {
        let first = chain(1);
        let mut log = ChainedLog::<Toy>::in_memory();
        log.load(&bytes_of(&first)).expect("装载");
        assert!(
            matches!(
                AnchorLog::in_memory().publish(&log, ""),
                Err(LogError::EmptyAnchorTarget)
            ),
            "空目标必须拒绝（否则它看起来像防篡改措施）"
        );
        assert!(
            matches!(
                AnchorLog::in_memory().publish(&ChainedLog::<Toy>::in_memory(), "清单"),
                Err(LogError::NothingToAnchor)
            ),
            "空日志没有可锚的东西"
        );

        let mut anchors = AnchorLog::in_memory();
        let a1 = anchors.publish(&log, "清单").expect("第一条");
        assert_eq!(a1.anchor_id, 1);
        assert_eq!(a1.previous_hash, None);
        let second = chain(2);
        let mut log2 = ChainedLog::<Toy>::in_memory();
        log2.load(&bytes_of(&second)).expect("装载");
        let a2 = anchors.publish(&log2, "清单").expect("第二条");
        assert_eq!(a2.anchor_id, 2);
        assert_eq!(a2.previous_hash.as_deref(), Some(a1.anchor_hash.as_str()));
        assert_eq!(a2.anchored_record_id, 2);
        anchors.verify().expect("锚链自洽");
        // 往返：字节 → 锚日志，逐条相同。
        let mut reloaded = AnchorLog::in_memory();
        reloaded.load(&bytes_of(anchors.records())).expect("装载锚");
        assert_eq!(reloaded.records(), anchors.records());
        // 改一个锚 ⇒ 拒绝打开（同一套三道关）。
        let mut tampered = anchors.records().to_vec();
        tampered[0].published_to = "别的地方".to_string();
        let err = AnchorLog::in_memory()
            .load(&bytes_of(&tampered))
            .expect_err("改锚必须失败");
        assert!(
            matches!(err, LogError::RecordHashMismatch { index: 1, .. }),
            "{err:?}"
        );
    }

    /// **L2 属性**：锚的**完整性**（没改动必须通过）与**必要性**（链查不出的两种改写，
    /// 锚必须查得出）—— 任意载荷、任意截断长度、任意被改的那一条。
    mod anchor_properties {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn anchors_catch_exactly_what_the_chain_alone_cannot(
                payloads in prop::collection::vec("[a-z]{1,6}", 2..6),
                mutation in 0usize..3,
                pick in 0usize..8,
            ) {
                let good = chain_of(&payloads);
                let count = good.len();
                let mut log = ChainedLog::<Toy>::in_memory();
                log.load(&bytes_of(&good)).expect("装载");
                let mut anchors = AnchorLog::in_memory();
                anchors.publish(&log, "交付清单").expect("发布");
                let anchors_vec = anchors.records().to_vec();

                match mutation {
                    // ① 原样 ⇒ 通过（锚不许把好日志判红）。
                    0 => {
                        log.verify_against(&anchors_vec).expect("原样必须通过");
                    }
                    // ② 末尾截断 1..=n-1 条 ⇒ 链绿、锚红。
                    1 => {
                        let cut = 1 + (pick % (count - 1));
                        let kept = count - cut;
                        let mut truncated = ChainedLog::<Toy>::in_memory();
                        truncated
                            .load(&bytes_of(&good[..kept]))
                            .expect("前缀是合法链");
                        truncated.verify().expect("链对截断是瞎的（这条边界是钉住的）");
                        let err = truncated
                            .verify_against(&anchors_vec)
                            .expect_err("锚必须红");
                        prop_assert!(
                            matches!(err, LogError::TruncatedTail { anchored_id, present, .. }
                                if anchored_id == u64::try_from(count).unwrap_or(0)
                                    && present == u64::try_from(kept).unwrap_or(0)),
                            "{err:?}"
                        );
                    }
                    // ③ 改任意一条并**把整条链重新封好** ⇒ 链绿、锚红。
                    _ => {
                        let victim = pick % count;
                        let mut rewritten = good.clone();
                        rewritten[victim].payload = format!("{}-改", rewritten[victim].payload);
                        let mut previous: Option<String> = None;
                        for record in rewritten.iter_mut() {
                            record.previous_hash = previous.clone();
                            let hash = record.compute_hash().expect("重算指纹");
                            record.set_hash(hash);
                            previous = Some(record.stored_hash().to_string());
                        }
                        let mut rewritten_log = ChainedLog::<Toy>::in_memory();
                        rewritten_log.load(&bytes_of(&rewritten)).expect("重写后自洽");
                        rewritten_log.verify().expect("链对整链重写也是瞎的");
                        let err = rewritten_log
                            .verify_against(&anchors_vec)
                            .expect_err("锚必须红");
                        prop_assert!(matches!(err, LogError::AnchorMismatch { .. }), "{err:?}");
                    }
                }
            }
        }
    }
}
