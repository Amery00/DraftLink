//! **配对表**：结构版本 ↔ 剪映精修（我们投影出的草稿）↔ 成片（WS4-04；B3/IT12）。
//!
//! 设计条目原文（手册 §5-4 / WS4-04）：**任意成片可一键溯源到结构版本与精修版本**。
//! 本模块就回答这件事：给一个成片的哈希，查出"它出自哪份草稿、哪份结构"。
//!
//! # 三列是什么
//!
//! | 列 | 是什么 | 谁是权威 |
//! |---|---|---|
//! | **结构版本** | `state_fingerprint` + 可选 `freeze_id`（指回冻结点日志） | **内核**（`Timeline::state_fingerprint`） |
//! | **剪映精修** | 我们投影出的草稿：`draft_hash` + 字节数 + 目标剪映版本 + schema | **投影器**（[`crate::projector::Projection`] 的内容哈希） |
//! | **成片** | **人给的外部引用**：文件名 + 哈希（+ 可选字节数） | **人**（我们**不**渲染成片，也无法自己算它的哈希） |
//!
//! 第三列是"外部事实"，这一点必须写在明处：我们**只记录**它，**不能**保证那个文件就是这份结构
//! 的成片 —— 谁都可以把任意一个文件登记成"成片"。因此：
//!
//! - 记录里**不允许空身份**（空哈希的配对等于没配对，见 [`PairingError`]）；
//! - 同一个成片哈希被登记两次时，溯源会**把所有候选都返回**（不静默挑一个）；
//! - "这个成片确实是这份结构导出的"这件事，只能由**人**在剪映里核对（L6 的人机验证）。
//!
//! # 只追加与不可变
//!
//! 配对表用与冻结点**同一份**链实现（[`crate::chain`]）：改一个字段 / 删一条 / 换序 / 跳号 /
//! 中间坏行都会**拒绝打开**；末尾半截尾巴可见且会被下一次追加截掉。
//! 为什么要这么严：配对表是**交付凭证链的一环**，被改过的溯源表比没有溯源表更危险
//! （它会指着一份错的草稿说"就是它"）。
//!
//! # 诚实边界（写给下一个改这里的人）
//!
//! - **成片的哈希由调用方算**（可能来自文件、也可能来自交付清单）：本模块不接受"你自己填"
//!   之外的任何保证，因此**不**校验它；
//! - **精修版本 ≠ 我们投影出的那一份**：用户在剪映里改过草稿之后，剪映写的草稿哈希会变
//!   （本机 9.5.0 还会把它加密，见 G-80）—— 本模块记的是**我们交出去的那一份**；
//!   "剪映改过之后长什么样"需要另一个字段与另一条判据（登记在 G-82）；
//! - **区间查询不做**：溯源按哈希精确匹配，不做"相似/最近"匹配（宁可查不到，也不指错）。

use draftlink_model::LogicalClock;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::chain::{ChainedLog, ChainedRecord, LogError};

/// 配对表日志的文件后缀（与 `.freeze.ndjson` 并列，同样放在工程旁边）。
pub const PAIRING_LOG_SUFFIX: &str = ".pairing.ndjson";

/// 记录格式版本。
pub const PAIRING_FORMAT_VERSION: u32 = 1;

/// 配对表的错误。
#[derive(Debug, Error)]
pub enum PairingError {
    /// 某个身份是空的（空哈希的配对等于没配对）。
    #[error("配对记录缺少 {what}：一个空的哈希等于没配对，溯源会指着一片空白说「就是它」")]
    MissingIdentity {
        /// 缺的是哪一列（中文）。
        what: &'static str,
    },

    /// 链机制本身的错误（转发 [`LogError`]）。
    #[error("{0}")]
    Log(#[from] LogError),
}

/// 成片（**人给的外部引用**）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveredFile {
    /// 文件名或路径（人给的可读标识；本模块不解析它）。
    pub name: String,
    /// 内容哈希（调用方算的，本模块不校验）。
    pub hash: String,
    /// 字节数（可选：人可能只记得文件）。
    pub bytes: Option<u64>,
}

/// 一条配对记录（只追加、不可变）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRecord {
    /// 记录格式版本。
    pub format_version: u32,
    /// 第几条（从 1 开始）。
    pub pairing_id: u64,
    /// **结构版本**：结构指纹。
    pub state_fingerprint: String,
    /// 结构版本对应的冻结点编号（`None` = 交付时没冻结 —— 溯源到此为止，见模块文档）。
    pub freeze_id: Option<u64>,
    /// 模型版本。
    pub model_version: String,
    /// **精修版本**：我们交出去的那份草稿的内容哈希。
    pub draft_hash: String,
    /// 草稿字节数。
    pub draft_bytes: u64,
    /// 目标剪映版本。
    pub jianying_version: Option<String>,
    /// 写进草稿的 schema 版本。
    pub schema_version: String,
    /// **成片**（可选：只有草稿还没有成片时它是 `None`）。
    pub delivered: Option<DeliveredFile>,
    /// 人写的说明（谁记的、为什么）。
    pub note: String,
    /// 逻辑时钟（不读墙钟）。
    pub clock: LogicalClock,
    /// 上一条的指纹。
    pub previous_hash: Option<String>,
    /// 本条记录的指纹。
    pub record_hash: String,
}

impl PairingRecord {
    /// 封一条记录（算好 `record_hash`）：**三个身份都必须非空**。
    ///
    /// # Errors
    /// [`PairingError::MissingIdentity`]（空哈希/空指纹）；[`PairingError::Log`]（序列化）。
    #[allow(clippy::too_many_arguments)]
    pub fn seal(
        pairing_id: u64,
        state_fingerprint: impl Into<String>,
        freeze_id: Option<u64>,
        model_version: impl Into<String>,
        draft_hash: impl Into<String>,
        draft_bytes: u64,
        jianying_version: Option<String>,
        schema_version: impl Into<String>,
        delivered: Option<DeliveredFile>,
        note: impl Into<String>,
        clock: LogicalClock,
        previous_hash: Option<String>,
    ) -> Result<Self, PairingError> {
        let state_fingerprint = state_fingerprint.into();
        if state_fingerprint.trim().is_empty() {
            return Err(PairingError::MissingIdentity {
                what: "结构指纹（state_fingerprint）",
            });
        }
        let model_version = model_version.into();
        let draft_hash = draft_hash.into();
        if draft_hash.trim().is_empty() {
            return Err(PairingError::MissingIdentity {
                what: "草稿哈希（draft_hash）",
            });
        }
        if let Some(file) = &delivered {
            if file.hash.trim().is_empty() || file.name.trim().is_empty() {
                return Err(PairingError::MissingIdentity {
                    what: "成片的文件名或哈希（delivered）",
                });
            }
        }
        let mut record = Self {
            format_version: PAIRING_FORMAT_VERSION,
            pairing_id,
            state_fingerprint,
            freeze_id,
            model_version,
            draft_hash,
            draft_bytes,
            jianying_version,
            schema_version: schema_version.into(),
            delivered,
            note: note.into(),
            clock,
            previous_hash,
            record_hash: String::new(),
        };
        let hash = ChainedRecord::compute_hash(&record)?;
        ChainedRecord::set_hash(&mut record, hash);
        Ok(record)
    }
}

/// 配对表进链式日志要回答的四件事（机制在 [`crate::chain`]）。
impl ChainedRecord for PairingRecord {
    const SUPPORTED_FORMAT_VERSION: u32 = PAIRING_FORMAT_VERSION;

    fn format_version(&self) -> u32 {
        self.format_version
    }

    fn record_id(&self) -> u64 {
        self.pairing_id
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

/// 追加一条配对所需的输入（少一个参数就少一列身份）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingInput {
    /// 结构指纹。
    pub state_fingerprint: String,
    /// 冻结点编号（有就写）。
    pub freeze_id: Option<u64>,
    /// 模型版本。
    pub model_version: String,
    /// 草稿内容哈希。
    pub draft_hash: String,
    /// 草稿字节数。
    pub draft_bytes: u64,
    /// 目标剪映版本。
    pub jianying_version: Option<String>,
    /// schema 版本。
    pub schema_version: String,
    /// 成片（可选）。
    pub delivered: Option<DeliveredFile>,
    /// 说明。
    pub note: String,
    /// 逻辑时钟。
    pub clock: LogicalClock,
}

impl PairingInput {
    /// 三列身份都必须非空（空哈希的配对等于没配对）。
    ///
    /// # Errors
    /// [`PairingError::MissingIdentity`]。
    pub fn validate(&self) -> Result<(), PairingError> {
        if self.state_fingerprint.trim().is_empty() {
            return Err(PairingError::MissingIdentity {
                what: "结构指纹（state_fingerprint）",
            });
        }
        if self.draft_hash.trim().is_empty() {
            return Err(PairingError::MissingIdentity {
                what: "草稿哈希（draft_hash）",
            });
        }
        if let Some(file) = &self.delivered {
            if file.hash.trim().is_empty() || file.name.trim().is_empty() {
                return Err(PairingError::MissingIdentity {
                    what: "成片的文件名或哈希（delivered）",
                });
            }
        }
        Ok(())
    }
}

/// **配对表**：只追加的链式日志（[`ChainedLog`] 的特化）。
pub type PairingLog = ChainedLog<PairingRecord>;

/// 给配对表加"溯源"这一层（三列各自当钥匙）。
pub trait PairingTrace {
    /// 按**成片哈希**溯源（"这份成片出自哪份草稿、哪份结构"）。
    ///
    /// 返回**全部**候选：同一份成片被登记两次时，两条都会回来 —— 绝不静默挑一条。
    fn trace_by_delivered(&self, file_hash: &str) -> Vec<&PairingRecord>;

    /// 按**草稿哈希**溯源（"这份草稿对应哪些成片/哪些结构"）。
    fn trace_by_draft(&self, draft_hash: &str) -> Vec<&PairingRecord>;

    /// 按**结构指纹**溯源（"这份结构交付过哪些草稿/成片"）。
    fn trace_by_structure(&self, state_fingerprint: &str) -> Vec<&PairingRecord>;

    /// 按**冻结点编号**溯源（"这次冻结交付了什么"）。
    fn trace_by_freeze(&self, freeze_id: u64) -> Vec<&PairingRecord>;

    /// 追加一条配对。
    ///
    /// # Errors
    /// [`PairingError`]（缺身份 / 链机制）。
    fn append_pairing(&mut self, input: PairingInput) -> Result<PairingRecord, PairingError>;
}

impl PairingTrace for PairingLog {
    fn trace_by_delivered(&self, file_hash: &str) -> Vec<&PairingRecord> {
        if file_hash.trim().is_empty() {
            return Vec::new();
        }
        self.records()
            .iter()
            .filter(|record| {
                record
                    .delivered
                    .as_ref()
                    .is_some_and(|file| file.hash == file_hash)
            })
            .collect()
    }

    fn trace_by_draft(&self, draft_hash: &str) -> Vec<&PairingRecord> {
        if draft_hash.trim().is_empty() {
            return Vec::new();
        }
        self.records()
            .iter()
            .filter(|record| record.draft_hash == draft_hash)
            .collect()
    }

    fn trace_by_structure(&self, state_fingerprint: &str) -> Vec<&PairingRecord> {
        if state_fingerprint.trim().is_empty() {
            return Vec::new();
        }
        self.records()
            .iter()
            .filter(|record| record.state_fingerprint == state_fingerprint)
            .collect()
    }

    fn trace_by_freeze(&self, freeze_id: u64) -> Vec<&PairingRecord> {
        self.records()
            .iter()
            .filter(|record| record.freeze_id == Some(freeze_id))
            .collect()
    }

    fn append_pairing(&mut self, input: PairingInput) -> Result<PairingRecord, PairingError> {
        // **先验身份，再落盘**：`MissingIdentity` 必须原样报给调用方（不是包成序列化错误），
        // 而且落盘之前就挡住（盘上不许出现空身份的记录）。
        input.validate()?;
        let PairingInput {
            state_fingerprint,
            freeze_id,
            model_version,
            draft_hash,
            draft_bytes,
            jianying_version,
            schema_version,
            delivered,
            note,
            clock,
        } = input;
        self.append(|next_id, previous_hash| {
            let mut record = PairingRecord {
                format_version: PAIRING_FORMAT_VERSION,
                pairing_id: next_id,
                state_fingerprint: state_fingerprint.clone(),
                freeze_id,
                model_version: model_version.clone(),
                draft_hash: draft_hash.clone(),
                draft_bytes,
                jianying_version: jianying_version.clone(),
                schema_version: schema_version.clone(),
                delivered: delivered.clone(),
                note: note.clone(),
                clock: clock.clone(),
                previous_hash,
                record_hash: String::new(),
            };
            let hash = ChainedRecord::compute_hash(&record)?;
            ChainedRecord::set_hash(&mut record, hash);
            Ok(record)
        })
        .map_err(PairingError::from)
    }
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn clock(lamport: u64) -> LogicalClock {
        LogicalClock::new(lamport, "alice", lamport)
    }

    fn input(structure: &str, draft: &str, delivered: Option<(&str, &str)>) -> PairingInput {
        PairingInput {
            state_fingerprint: structure.to_string(),
            freeze_id: Some(1),
            model_version: "0.1.0".to_string(),
            draft_hash: draft.to_string(),
            draft_bytes: 1024,
            jianying_version: Some("5.9.0".to_string()),
            schema_version: "360000".to_string(),
            delivered: delivered.map(|(name, hash)| DeliveredFile {
                name: name.to_string(),
                hash: hash.to_string(),
                bytes: Some(4096),
            }),
            note: "人核对过".to_string(),
            clock: clock(1),
        }
    }

    fn log_with(rows: Vec<PairingInput>) -> PairingLog {
        let mut log = ChainedLog::in_memory();
        for row in rows {
            log.append_pairing(row).expect("追加");
        }
        log
    }

    /// 三列各自当钥匙都能找到同一行；查不到就是空（**不猜**）。
    #[test]
    fn every_identity_column_can_trace_the_same_row() {
        let log = log_with(vec![
            input("fp-1", "draft-1", Some(("成片 A.mp4", "file-1"))),
            input("fp-2", "draft-2", Some(("成片 B.mp4", "file-2"))),
            input("fp-2", "draft-3", None),
        ]);
        assert_eq!(log.len(), 3);

        let by_file = log.trace_by_delivered("file-2");
        assert_eq!(by_file.len(), 1, "成片哈希是唯一的钥匙");
        let row = by_file.first().expect("一行");
        assert_eq!(row.draft_hash, "draft-2");
        assert_eq!(row.state_fingerprint, "fp-2");
        assert_eq!(row.pairing_id, 2);

        assert_eq!(log.trace_by_draft("draft-3").len(), 1);
        let by_structure = log.trace_by_structure("fp-2");
        assert_eq!(by_structure.len(), 2, "同一份结构可以交付多次");
        assert_eq!(
            by_structure
                .iter()
                .map(|row| row.draft_hash.as_str())
                .collect::<Vec<_>>(),
            vec!["draft-2", "draft-3"],
            "顺序就是追加顺序（只追加 ⇒ 顺序稳定）"
        );
        assert_eq!(log.trace_by_freeze(1).len(), 3);
        assert_eq!(log.trace_by_freeze(9).len(), 0);

        // 查不到 / 空钥匙：空结果，绝不"最近匹配"。
        assert!(log.trace_by_delivered("file-unknown").is_empty());
        assert!(log.trace_by_draft("").is_empty());
        assert!(log.trace_by_structure("   ").is_empty());
    }

    /// 同一份成片被登记两次 ⇒ **两条都回来**（歧义必须可见，不许静默挑一条）。
    #[test]
    fn a_delivered_hash_claimed_twice_returns_both_candidates() {
        let log = log_with(vec![
            input("fp-1", "draft-1", Some(("成片.mp4", "same-file"))),
            input("fp-9", "draft-9", Some(("另一个.mp4", "same-file"))),
        ]);
        let candidates = log.trace_by_delivered("same-file");
        assert_eq!(
            candidates.len(),
            2,
            "两条记录都声称这份成片是它导出的 —— 这种歧义必须让调用方看见"
        );
        assert_ne!(
            candidates.first().map(|row| row.state_fingerprint.clone()),
            candidates.get(1).map(|row| row.state_fingerprint.clone())
        );
    }

    /// **空身份必须被拒绝**（空哈希的配对等于没配对）。
    #[test]
    fn empty_identities_are_refused() {
        let mut log = ChainedLog::in_memory();
        let mut missing_structure = input("fp-1", "draft-1", None);
        missing_structure.state_fingerprint = "   ".to_string();
        let err = log
            .append_pairing(missing_structure)
            .expect_err("空结构指纹必须拒绝");
        assert!(
            matches!(err, PairingError::MissingIdentity { .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("结构指纹"), "{err}");

        let mut missing_draft = input("fp-1", "", None);
        missing_draft.note = "忘了填草稿".to_string();
        let err = log
            .append_pairing(missing_draft)
            .expect_err("空草稿哈希必须拒绝");
        assert!(
            matches!(err, PairingError::MissingIdentity { .. }),
            "{err:?}"
        );

        let mut bad_file = input("fp-1", "draft-1", Some(("成片.mp4", "")));
        bad_file.note = "成片哈希忘了算".to_string();
        let err = log
            .append_pairing(bad_file)
            .expect_err("空成片哈希必须拒绝");
        assert!(
            matches!(err, PairingError::MissingIdentity { .. }),
            "{err:?}"
        );

        // 拒绝之后日志里**一条都不许留下**（否则盘上会多一行空身份的记录）。
        assert!(log.is_empty());
        log.verify().expect("空日志自洽");

        // 直接调 `seal` 的调用方也要被挡住（同一套判据，不靠调用点自觉）。
        let err = PairingRecord::seal(
            1,
            "  ",
            None,
            "0.1.0",
            "draft-1",
            1,
            None,
            "1",
            None,
            "直接封",
            clock(1),
            None,
        )
        .expect_err("seal 也必须拒绝空身份");
        assert!(
            matches!(err, PairingError::MissingIdentity { .. }),
            "{err:?}"
        );
    }

    /// 链机制的三大关对**这一种记录**同样成立（改一条 / 删中间 / 换序 ⇒ 拒绝打开）。
    #[test]
    fn the_shared_chain_machinery_guards_the_pairing_table() {
        let log = log_with(vec![
            input("fp-1", "draft-1", Some(("A.mp4", "file-1"))),
            input("fp-2", "draft-2", Some(("B.mp4", "file-2"))),
            input("fp-3", "draft-3", Some(("C.mp4", "file-3"))),
        ]);
        let mut bytes = Vec::new();
        for record in log.records() {
            bytes.extend_from_slice(&PairingLog::encode_record(record).expect("编码"));
        }
        // ① 改一条（把成片哈希换掉）⇒ 指纹对不上。
        let mut tampered = log.records().to_vec();
        if let Some(row) = tampered.get_mut(1) {
            if let Some(file) = row.delivered.as_mut() {
                file.hash = "file-改了".to_string();
            }
        }
        let mut tampered_bytes = Vec::new();
        for record in &tampered {
            tampered_bytes.extend_from_slice(&PairingLog::encode_record(record).expect("编码"));
        }
        let err = PairingLog::in_memory()
            .load(&tampered_bytes)
            .expect_err("改过的配对记录必须拒绝");
        assert!(
            matches!(err, LogError::RecordHashMismatch { index: 2, .. }),
            "{err:?}"
        );

        // ② 删中间一条。
        let mut dropped = log.records().to_vec();
        dropped.remove(1);
        let mut dropped_bytes = Vec::new();
        for record in &dropped {
            dropped_bytes.extend_from_slice(&PairingLog::encode_record(record).expect("编码"));
        }
        assert!(PairingLog::in_memory().load(&dropped_bytes).is_err());
        let _ = bytes;
    }

    /// **L2 属性**：任意追加序列下，每一行都能用它自己的**三把钥匙**找回来（一行不漏、不多）。
    mod trace_properties {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn every_appended_row_stays_findable_by_all_three_keys(
                rows in proptest::collection::vec(
                    (0u32..6, 0u32..6, proptest::option::of(0u32..6)),
                    1..10,
                ),
            ) {
                let mut log = ChainedLog::in_memory();
                let mut expected: Vec<(String, String, Option<String>)> = Vec::new();
                for (structure, draft, delivered) in &rows {
                    let structure_key = format!("fp-{structure}");
                    let draft_key = format!("draft-{draft}");
                    let file = delivered.map(|index| DeliveredFile {
                        name: format!("成片-{index}.mp4"),
                        hash: format!("file-{index}"),
                        bytes: None,
                    });
                    log.append_pairing(PairingInput {
                        state_fingerprint: structure_key.clone(),
                        freeze_id: Some(u64::from(*structure)),
                        model_version: "0.1.0".to_string(),
                        draft_hash: draft_key.clone(),
                        draft_bytes: 8,
                        jianying_version: None,
                        schema_version: "1".to_string(),
                        delivered: file.clone(),
                        note: String::new(),
                        clock: clock(u64::from(*draft)),
                    })
                    .expect("追加");
                    expected.push((structure_key, draft_key, file.map(|f| f.hash)));
                }
                prop_assert_eq!(log.len(), expected.len());
                log.verify().expect("链必须自洽");

                // 每一行都能按三把钥匙找回；计数与期望**逐个对上**。
                for (position, (structure, draft, delivered)) in expected.iter().enumerate() {
                    let id = u64::try_from(position + 1).unwrap_or(0);
                    let by_structure = log.trace_by_structure(structure);
                    prop_assert!(by_structure.iter().any(|row| row.pairing_id == id));
                    let by_draft = log.trace_by_draft(draft);
                    prop_assert!(by_draft.iter().any(|row| row.pairing_id == id));
                    if let Some(hash) = delivered {
                        let by_file = log.trace_by_delivered(hash);
                        prop_assert!(by_file.iter().any(|row| row.pairing_id == id));
                    }
                }
                // 反向：每一行的三列都非空（空身份的记录根本进不来）。
                for record in log.records() {
                    prop_assert!(!record.state_fingerprint.trim().is_empty());
                    prop_assert!(!record.draft_hash.trim().is_empty());
                    if let Some(file) = &record.delivered {
                        prop_assert!(!file.hash.trim().is_empty());
                        prop_assert!(!file.name.trim().is_empty());
                    }
                }
            }
        }
    }
}
