//! **交付外部锚**：把"别处还有一份"从一句承诺变成一份可以交出去、可以在对方那边核对的产物（G-79 剩余那一半）。
//!
//! # 为什么必须有这一层（G-79 自己写明的边界）
//!
//! [`crate::chain`] 的外部锚解决的是链校验**看不见**的两件事：**末尾截断**与**整链重写**。
//! 但它成立的前提是"锚在**别处**还有一份" —— 而在此之前，锚只写在工程旁边：
//! 一个有本机写权限的人可以把冻结点日志与锚日志**一起**重做成自洽的一套，链与锚都会说"没问题"。
//! 换句话说：**没送出去的锚等于没锚**，而它看起来像做了保护（这正是本仓最想消灭的那类形态）。
//!
//! 本模块提供三个动作，合起来才叫"送出去":
//! 1. [`deliver_anchors`]：把本机的锚日志**逐字节**复制成一份交付件（带自己的 sha256 与一句可粘贴的交付说明）；
//! 2. [`verify_delivered_anchors`]：**只用对方手里那一份**校验我们的冻结点日志 ——
//!    本机的锚日志不参与（参与了就等于自己在给自己作证）；
//! 3. [`delivery_note`]：把"交出去的是什么、怎么核"写成一段人话，供交付记录使用。
//!
//! # 诚实边界（写在这里，免得被读成"已经证明对方收到了"）
//!
//! - 本模块**不知道**那份文件有没有真的到达对方手里、对方有没有核过。它做的只是"产生一份正确的交付件 + 记下它的身份"。
//! - 交付件**不是签名**：它防的是"本机改写者改完自己的链还想混过去"，**不防**"能同时改两边的人"。要防后者需要签名与密钥管理（G-12 / G-79 的签名方向）。
//! - 交付件的身份是 **sha256 + 锚链自洽**：对方可以独立核这两件事，不需要信任我们。
//!
//! 追踪条目：G-79（剩余那一半）、WS4-01/WS4-04、G-12（签名，仍未做）。

use std::io;
use std::path::{Path, PathBuf};

use crate::chain::{sha256_hex, AnchorLog, ChainedLog, ChainedRecord, ExternalAnchor, LogError};

/// 交付件的后缀（人可读、且能被 `AnchorLog::open` 原样读回来 —— 交付件就是锚日志本身）。
pub const DELIVERY_EXTENSION: &str = "ndjson";

/// 交付件文件名里带多少位锚指纹（够区分、又不至于长到没法念）。
const FINGERPRINT_PREFIX: usize = 16;

/// 一份已经**交出去**的锚：文件在哪、身份是什么、能不能被对方独立核。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveredAnchors {
    /// 交付件的落盘路径（对方该拿到的那一份）。
    pub path: PathBuf,
    /// 交付件的 sha256（十六进制小写）—— 念给对方 / 写进交付记录的就是它。
    pub sha256: String,
    /// 交付件里有几条锚。
    pub anchor_count: usize,
    /// 最新一条锚的指纹（它锚的是冻结点日志的最新一条）。
    pub latest_anchor_hash: String,
    /// 最新一条锚锚住的**日志内编号**（"这份交付件说的第 N 条"）。
    pub anchored_record_id: u64,
    /// 交付件的字节数。
    pub bytes: usize,
}

/// 对方那一边校验的结果（**只报告对方那份锚能证明的事**）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveredVerification {
    /// 用了几条锚。
    pub anchors: usize,
    /// 最新一条锚锚住的日志内编号。
    pub anchored_record_id: u64,
    /// 交付件的 sha256（若调用方同时给了期望值，用于比对）。
    pub delivered_sha256: String,
}

/// 把本机的锚日志**复制成一份交付件**。
///
/// 三条刻意的取舍：
/// - **逐字节复制**，不重新序列化：交付件就是锚日志本身 ⇒ 对方可以用**同一个**解析器读它，
///   而且"我交出去的就是我本机那一份"这件事可以逐字节核对（重新序列化会让这句话变成"应该一样"）。
/// - **空锚日志拒绝交付**：一份空的交付件**看起来**像做了保护，实际什么都没锚 —— 与
///   [`ExternalAnchor::check_well_formed`] 拒绝空 `published_to` 是同一条理由。
/// - **文件名带锚指纹**：同一个锚日志交付两次得到同一个名字与同一份字节（幂等），
///   而不同的锚一定落到不同的名字上（不会悄悄覆盖掉上一次的交付件）。
///
/// # Errors
/// - [`LogError::NothingToAnchor`]：锚日志是空的（**不许交付一份假的保护**）；
/// - [`LogError::Io`]：读本机锚日志 / 写交付件失败；
/// - 以及锚日志自身的校验错误（本机的锚链不自洽就别往外送）。
pub fn deliver_anchors(local_path: &Path, dest_dir: &Path) -> Result<DeliveredAnchors, LogError> {
    // 先读字节再解析：`ChainedLog::open` 对**不存在的文件**返回空日志（那是"新建"的语义），
    // 而"交付一份不存在的锚日志"必须是一次失败，不能变成"交付了 0 条锚"。
    let bytes = std::fs::read(local_path).map_err(|source| LogError::Io {
        path: local_path.to_path_buf(),
        source,
    })?;
    let anchors = AnchorLog::open(local_path)?;
    anchors.verify()?;
    if anchors.records().is_empty() {
        return Err(LogError::NothingToAnchor);
    }
    let latest = anchors.records().last().ok_or(LogError::NothingToAnchor)?;
    let prefix: String = latest
        .anchor_hash
        .chars()
        .take(FINGERPRINT_PREFIX)
        .collect();
    let file_name = format!("draftlink-anchors-{prefix}.{DELIVERY_EXTENSION}");
    let path = dest_dir.join(&file_name);
    let sha256 = sha256_hex(&bytes);

    std::fs::create_dir_all(dest_dir).map_err(|source| LogError::Io {
        path: dest_dir.to_path_buf(),
        source,
    })?;
    // 先写临时文件再改名：绝不让对方拿到一份"写了一半"的交付件（半截尾巴在链校验里是**能**看出来的，
    // 但那要等对方核的时候才发现 —— 不如我们这边就不产生它）。
    let temporary = dest_dir.join(format!(".{file_name}.part"));
    std::fs::write(&temporary, &bytes).map_err(|source| LogError::Io {
        path: temporary.clone(),
        source,
    })?;
    if path.exists() {
        // 同名 ⇒ 同一个锚指纹 ⇒ 内容本该逐字节相同。相同就幂等返回；不同只可能是有人改过交付件，
        // 这时**换成正确的那一份**并把旧字节丢弃（交付的目的是给出正确的产物）。
        let existing = std::fs::read(&path).map_err(|source| LogError::Io {
            path: path.clone(),
            source,
        })?;
        if existing == bytes {
            let _ = std::fs::remove_file(&temporary);
            return Ok(DeliveredAnchors {
                path,
                sha256,
                anchor_count: anchors.records().len(),
                latest_anchor_hash: latest.anchor_hash.clone(),
                anchored_record_id: latest.anchored_record_id,
                bytes: bytes.len(),
            });
        }
    }
    if path.exists() {
        std::fs::remove_file(&path).map_err(|source| LogError::Io {
            path: path.clone(),
            source,
        })?;
    }
    std::fs::rename(&temporary, &path).map_err(|source| LogError::Io {
        path: path.clone(),
        source,
    })?;

    Ok(DeliveredAnchors {
        path,
        sha256,
        anchor_count: anchors.records().len(),
        latest_anchor_hash: latest.anchor_hash.clone(),
        anchored_record_id: latest.anchored_record_id,
        bytes: bytes.len(),
    })
}

/// **只用对方手里的那一份锚**校验我们的日志（本机的锚日志不参与）。
///
/// 这是"送出去"的意义所在：一个有本机写权限的人可以把日志与锚**一起**重做，
/// 但只要对方手里有旧的那一份，重做就会被当场看穿（[`LogError::AnchorMismatch`] /
/// [`LogError::TruncatedTail`]）。
///
/// # Errors
/// - [`LogError::Io`]：交付件不存在（**这一条是刻意的**：`ChainedLog::open` 对不存在的文件返回空日志，
///   而空锚集合会让 [`ChainedLog::verify_against`] **通过** —— 那等于"没带证据也算证明"，绝不能接受）；
/// - [`LogError::NothingToAnchor`]：交付件存在但是空的（同上，空保护不算保护）；
/// - 交付件自身链校验的错误（对方拿到的那份在传输中被改过）；
/// - 以及 [`ChainedLog::verify_against`] 的全部错误（`AnchorMismatch` / `TruncatedTail` …）。
pub fn verify_delivered_anchors<T: ChainedRecord>(
    chain: &ChainedLog<T>,
    delivered_path: &Path,
) -> Result<DeliveredVerification, LogError> {
    if !delivered_path.is_file() {
        return Err(LogError::Io {
            path: delivered_path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::NotFound,
                "对方手里的那份锚不存在 —— 空锚集合等于没有保护，不许当成通过",
            ),
        });
    }
    let anchors = AnchorLog::open(delivered_path)?;
    anchors.verify()?;
    // 空锚集合是**必须显式挡住**的一种"看起来在保护"：`verify_against(&[])` 会通过。
    // （末尾那句 `last().ok_or(NothingToAnchor)` 也会挡住它 —— 证伪实验里拿掉这一行仍然绿，
    //   因为那道关被两处守着；但这里留着是**主**关：它把"空保护不算保护"写在读代码的人眼前。）
    if anchors.records().is_empty() {
        return Err(LogError::NothingToAnchor);
    }
    chain.verify_against(anchors.records())?;
    let bytes = std::fs::read(delivered_path).map_err(|source| LogError::Io {
        path: delivered_path.to_path_buf(),
        source,
    })?;
    let latest = anchors.records().last().ok_or(LogError::NothingToAnchor)?;
    Ok(DeliveredVerification {
        anchors: anchors.records().len(),
        anchored_record_id: latest.anchored_record_id,
        delivered_sha256: sha256_hex(&bytes),
    })
}

/// 交付说明（一段可以**直接粘贴进交付记录**的话）。
///
/// 它刻意只写我们能证明的事：文件的身份（sha256）、锚了几条、锚的是日志的第几条、对方该怎么核。
/// **不写**"已送达""对方已核验"这类我们根本不知道的话 —— 那正是"看起来在工作的保护"的另一种形态。
#[must_use]
pub fn delivery_note(delivered: &DeliveredAnchors) -> String {
    format!(
        "DraftLink 外部锚交付\n\
         文件：{}（{} 字节）\n\
         文件 sha256：{}\n\
         锚条数：{}（最新一条锚住冻结点日志的第 {} 条，锚指纹 {}）\n\
         对方怎么核：用同一个 DraftLink 打开冻结点日志，再用这一份锚校验 \
         （verify_delivered_anchors）——它查的是链校验看不见的两件事：末尾截断与整链重写。\n\
         注意：这份文件证明的是「日志自那时起没被改过」，它**不是**签名；能同时改两边的人不在它的防护范围内。\n",
        delivered.path.display(),
        delivered.bytes,
        delivered.sha256,
        delivered.anchor_count,
        delivered.anchored_record_id,
        delivered.latest_anchor_hash,
    )
}

/// 交付件的期望身份（供对方核对"我拿到的是不是你说的那一份"）。
#[must_use]
pub fn matches_expected(delivered: &DeliveredAnchors, expected_sha256: &str) -> bool {
    delivered
        .sha256
        .eq_ignore_ascii_case(expected_sha256.trim())
}

/// 交付件里所有锚（判据与排查用：**只读**，不参与校验结论）。
///
/// # Errors
/// 同 [`AnchorLog::open`]（读不了 / 不可信）。
pub fn read_delivered_anchors(delivered_path: &Path) -> Result<Vec<ExternalAnchor>, LogError> {
    let anchors = AnchorLog::open(delivered_path)?;
    Ok(anchors.records().to_vec())
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::freeze::FreezeLog;

    fn temp_root(tag: &str) -> PathBuf {
        let base = std::env::var_os("DRAFTLINK_TEST_TMP")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("draftlink-delivery-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 投影戳（与 `freeze.rs` 的判据同形：交付校验与投影戳无关，但冻结点日志要求它齐全）。
    fn stamp(hash: &str) -> crate::projector::ProjectionStamp {
        crate::projector::ProjectionStamp {
            product_version: "0.1.0".to_string(),
            protocol_version: "draftlink.v1".to_string(),
            model_version: "0.1.0".to_string(),
            jianying_version: Some("5.9.0".to_string()),
            schema_version: "360000".to_string(),
            content_hash: hash.to_string(),
        }
    }

    fn clock(lamport: u64, seq: u64) -> draftlink_model::LogicalClock {
        draftlink_model::LogicalClock::new(lamport, "alice", seq)
    }

    /// 造一份有两条冻结点的日志 + 两条锚。
    fn anchored_log(root: &Path, target: &str) -> (PathBuf, FreezeLog) {
        let log_path = root.join("film.dlproj.freeze.ndjson");
        let mut log = FreezeLog::open(&log_path).unwrap();
        log.append(3, target, stamp("hash-a"), 64, clock(1, 1))
            .unwrap();
        log.append(5, target, stamp("hash-b"), 64, clock(2, 2))
            .unwrap();
        let anchor_path = root.join("film.dlproj.anchor.ndjson");
        let mut anchors = AnchorLog::open(&anchor_path).unwrap();
        log.publish_anchor(&mut anchors, "交付清单：第一版")
            .unwrap();
        log.publish_anchor(&mut anchors, "交付清单：第二版")
            .unwrap();
        (anchor_path, log)
    }

    #[test]
    fn delivering_copies_the_bytes_and_records_the_identity() {
        let root = temp_root("copies");
        let (anchor_path, _log) = anchored_log(&root, "结构指纹-甲");
        let out = root.join("对方目录");
        let delivered = deliver_anchors(&anchor_path, &out).unwrap();
        assert_eq!(delivered.anchor_count, 2);
        assert_eq!(
            delivered.anchored_record_id, 2,
            "最新一条锚的是第 2 条冻结点"
        );
        assert_eq!(delivered.bytes, std::fs::read(&anchor_path).unwrap().len());
        assert_eq!(
            std::fs::read(&delivered.path).unwrap(),
            std::fs::read(&anchor_path).unwrap(),
            "交付件必须与本机那一份逐字节相同"
        );
        assert!(delivered
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains(
                delivered
                    .latest_anchor_hash
                    .chars()
                    .take(FINGERPRINT_PREFIX)
                    .collect::<String>()
                    .as_str()
            ));
        // 交付两次是幂等的（同一个锚日志 ⇒ 同一个名字、同一份字节、同一个身份）。
        let again = deliver_anchors(&anchor_path, &out).unwrap();
        assert_eq!(again.path, delivered.path);
        assert_eq!(again.sha256, delivered.sha256);
        assert!(matches_expected(
            &delivered,
            &delivered.sha256.to_uppercase()
        ));
        assert!(!matches_expected(&delivered, "00"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_empty_anchor_log_is_refused_instead_of_delivered() {
        // "送一份空锚出去"看起来像做了保护，实际什么都没锚 ⇒ 必须显式拒绝。
        let root = temp_root("empty");
        let anchor_path = root.join("film.dlproj.anchor.ndjson");
        std::fs::write(&anchor_path, "").unwrap();
        let out = root.join("对方目录");
        assert!(matches!(
            deliver_anchors(&anchor_path, &out),
            Err(LogError::NothingToAnchor)
        ));
        // 而且**不许**在目标目录留下任何东西（"看起来交付过了"比没交付更糟）。
        assert!(!out.exists() || std::fs::read_dir(&out).unwrap().next().is_none());
        // 连文件都不存在时也不能变成"交付了 0 条"。
        assert!(matches!(
            deliver_anchors(&root.join("根本没有这个文件.ndjson"), &out),
            Err(LogError::Io { .. })
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_note_only_claims_what_we_can_prove() {
        let root = temp_root("note");
        let (anchor_path, _log) = anchored_log(&root, "结构指纹-乙");
        let delivered = deliver_anchors(&anchor_path, &root.join("out")).unwrap();
        let note = delivery_note(&delivered);
        assert!(note.contains(&delivered.sha256), "说明里必须有身份：{note}");
        assert!(note.contains("2"), "说明里必须有条数：{note}");
        // 我们**不知道**对方收到没有、核没核过 —— 这两句话一句都不许出现。
        for forbidden in ["已送达", "对方已核验", "已核验通过", "已确认收到"] {
            assert!(!note.contains(forbidden), "交付说明不能替对方说话：{note}");
        }
        assert!(note.contains("不是**签名**") || note.contains("不是"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_or_empty_counterpart_copy_never_counts_as_a_pass() {
        // 这是本模块最危险的一处坑：`ChainedLog::open` 对不存在的文件返回**空日志**，
        // 而空锚集合会让 `verify_against` 通过 ⇒ 必须由我们在这里挡住。
        let root = temp_root("missing");
        let (_anchor_path, log) = anchored_log(&root, "结构指纹-丙");
        let missing = root
            .join("对方目录")
            .join("draftlink-anchors-不存在.ndjson");
        assert!(matches!(
            verify_delivered_anchors(log.chain(), &missing),
            Err(LogError::Io { .. })
        ));
        let empty = root.join("空的.ndjson");
        std::fs::write(&empty, "").unwrap();
        assert!(matches!(
            verify_delivered_anchors(log.chain(), &empty),
            Err(LogError::NothingToAnchor)
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_counterpart_copy_that_was_edited_in_transit_is_refused() {
        let root = temp_root("edited");
        let (anchor_path, log) = anchored_log(&root, "结构指纹-丁");
        let delivered = deliver_anchors(&anchor_path, &root.join("out")).unwrap();
        // 传输中被改一个字符 ⇒ 交付件自身的链就自洽不了。
        let text = std::fs::read_to_string(&delivered.path).unwrap();
        let edited = text.replacen("第一版", "第一版（被改过）", 1);
        assert_ne!(edited, text, "夹具必须真的改到了东西");
        std::fs::write(&delivered.path, &edited).unwrap();
        assert!(verify_delivered_anchors(log.chain(), &delivered.path).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_counterpart_copy_of_another_log_is_refused() {
        // "送错副本"：锚本身自洽，但锚的是**另一条**日志 ⇒ 必须报 AnchorMismatch（而不是静默通过）。
        //
        // 夹具刻意让另一条日志**同样长**：`verify_against` 先判"锚提到的编号在不在"，
        // 再比指纹 —— 若另一条日志更短，先报的会是 `TruncatedTail`（也正确），
        // 那条消息会把这里要判的"指纹不符"**遮住**（第一版就是这样，红在错的变体上）。
        let root = temp_root("another");
        let (anchor_path, _log) = anchored_log(&root, "结构指纹-戊");
        let delivered = deliver_anchors(&anchor_path, &root.join("out")).unwrap();
        let other_path = root.join("别的工程.freeze.ndjson");
        let mut other = FreezeLog::open(&other_path).unwrap();
        other
            .append(9, "另一个结构指纹", stamp("hash-other-a"), 64, clock(9, 9))
            .unwrap();
        other
            .append(
                11,
                "另一个结构指纹",
                stamp("hash-other-b"),
                64,
                clock(10, 10),
            )
            .unwrap();
        let error = verify_delivered_anchors(other.chain(), &delivered.path).unwrap_err();
        assert!(
            matches!(error, LogError::AnchorMismatch { .. }),
            "应当是 AnchorMismatch，实际：{error:?}"
        );

        // 另一条日志**更短**时是另一条正确的拒绝理由（同样不许通过）：
        // 这条不是"顺便加一个用例"，而是把上面那句注释里的顺序**变成判据**。
        let short_path = root.join("更短的日志.freeze.ndjson");
        let mut short = FreezeLog::open(&short_path).unwrap();
        short
            .append(1, "只有一条", stamp("hash-short"), 64, clock(1, 1))
            .unwrap();
        let error = verify_delivered_anchors(short.chain(), &delivered.path).unwrap_err();
        assert!(
            matches!(error, LogError::TruncatedTail { .. }),
            "应当是 TruncatedTail，实际：{error:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_delivered_copy_reads_back_with_the_same_parser() {
        let root = temp_root("readback");
        let (anchor_path, _log) = anchored_log(&root, "结构指纹-己");
        let delivered = deliver_anchors(&anchor_path, &root.join("out")).unwrap();
        let anchors = read_delivered_anchors(&delivered.path).unwrap();
        assert_eq!(anchors.len(), delivered.anchor_count);
        assert_eq!(
            anchors.last().unwrap().anchor_hash,
            delivered.latest_anchor_hash
        );
        assert!(anchors
            .iter()
            .all(|anchor| anchor.check_well_formed().is_ok()));
        let _ = std::fs::remove_dir_all(&root);
    }
}
