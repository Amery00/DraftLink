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
//! # "别处"这两个字必须被判定，否则它只是一句话（B4 第 75 轮补）
//!
//! [`deliver_anchors`] 的第二个参数是**用户选的目标目录**。到这里，"送出去"就只剩下一个
//! 会被做错的地方：**目标其实就是原来那个目录**（用户随手点了一个、或者调用方默认成了工程目录）。
//! 那样的"另存一份"在任何判据上都看不出来 —— 文件确实多了一个、sha256 也确实对得上 ——
//! 但改写者能把它和原件**一起**改掉，保护等于零，而它**看起来像做了保护**。
//!
//! 因此本模块把"落在哪儿"变成一个类型（[`Placement`]）并**拒绝**落在本机锚日志旁边的那种
//! （[`DeliveryError::NotElsewhere`]）：不是提醒，是**不产生**。剩下两态的差别也**必须说出来**
//! （[`Placement::protection`]）：同一个卷上的另一个目录防得住误删与损坏、**防不住**能改本机的人。
//! 这句措辞是本模块唯一的措辞（交付说明与界面都取它），因为"这份保护能挡住谁"正是这件事的全部内容。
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

/// 交付件落在**哪儿**（相对本机锚日志）—— 决定"这份保护算不算数"。
///
/// 三态不是分类癖：它们对应三种**不同**的防护强度，而把后两种说成一样会让用户
/// 以为"另存了一份"就等于挡住了本机改写者（那正是 G-79 要消灭的形态）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// 另一个卷（另一块盘 / U 盘 / 网络共享）—— 能改本机的人不必然能改到这里。
    ///
    /// ⚠️ 判定靠**路径前缀**（Windows 的卷；UNC 共享名也算）。Unix 上路径语法不带卷信息
    /// （挂载点看不出来）⇒ 那边判不出这一态，只会落到 [`Placement::AnotherDirectory`]
    /// ——**宁可说小，不说大**（把"同卷"说成"跨卷"会让用户以为安全）。
    AnotherVolume,
    /// 同一个卷上的另一个目录 —— 防得住误删、误改与磁盘损坏，**防不住**能改这台机器的人。
    AnotherDirectory,
    /// 就是本机锚日志所在的那个目录 —— **这份保护等于零**（[`deliver_anchors`] 直接拒绝）。
    AlongsideLocal,
}

impl Placement {
    /// 给 JSON / 判据用的稳定键（**不随文案变**）。
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::AnotherVolume => "another_volume",
            Self::AnotherDirectory => "another_directory",
            Self::AlongsideLocal => "alongside_local",
        }
    }

    /// **这份副本防得住什么、防不住什么**（本模块唯一的措辞）。
    ///
    /// 交付说明与界面都取这一句：两份措辞迟早会漂移，而漂移的表现是
    /// "文档说防不住、界面说已保护" —— 用户只会相信界面。
    #[must_use]
    pub fn protection(self) -> &'static str {
        match self {
            Self::AnotherVolume => {
                "另一块盘/移动介质上的副本：能改这台机器的人不必然能改到它 —— 这是目前唯一挡得住「本机改写者」的形态。"
            }
            Self::AnotherDirectory => {
                "同一个卷上的另一个目录：防得住误删、误改与磁盘损坏，**防不住能改这台机器的人**（他能把这个目录一起改掉）—— 要挡那一类，请另存到另一块盘 / U 盘 / 共享盘。"
            }
            Self::AlongsideLocal => {
                "就在本机锚日志旁边：这样的副本等于没有副本（改写者能把它一起改掉），因此这一份**不许产生**。"
            }
        }
    }
}

/// 交付动作的错误。
///
/// 为什么不在 [`LogError`] 上加一个变体：那里管的是**链式日志自身**的自洽
/// （指纹 / 编号 / 截断），而"这份副本落在哪儿"是**交付这一层**的语义 ——
/// 混进去会让"链不可信"与"目标目录选错了"变成同一类错误，调用方就没法分开处置。
#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    /// 链式日志层面的失败（读不到 / 本机锚日志自己不自洽 / 写不出去）。
    #[error(transparent)]
    Log(#[from] LogError),

    /// 交付件被要求落在本机锚日志**旁边** —— 那样的"另存一份"等于没送出去。
    #[error(
        "交付件不许落在本机锚日志旁边：本机锚日志是 {local}，你选的目标目录是 {dest}。\
         同一个目录里的副本会被改写者连同原件一起改掉，「另存一份到别处」在同一个目录里不成立 ——\
         请换一个目录、或（更强）另一块盘 / U 盘 / 共享盘"
    )]
    NotElsewhere {
        /// 本机锚日志的路径。
        local: PathBuf,
        /// 用户选的目标目录。
        dest: PathBuf,
    },
}

/// 一份交付件相对本机锚日志落在哪儿（纯函数：只读路径文本，不碰盘）。
///
/// `local_anchor_log` 是**文件**路径（取其所在目录），`dest_dir` 是**目录**路径
/// （它的父目录与它无关 —— 这是两者唯一的区别，写在这里免得调用方传反）。
#[must_use]
pub fn classify_placement(local_anchor_log: &Path, dest_dir: &Path) -> Placement {
    let local_dir = local_anchor_log.parent().unwrap_or_else(|| Path::new("."));
    if same_directory(local_dir, dest_dir) {
        return Placement::AlongsideLocal;
    }
    match (volume_key(local_dir), volume_key(dest_dir)) {
        (Some(left), Some(right)) if left != right => Placement::AnotherVolume,
        _ => Placement::AnotherDirectory,
    }
}

/// 两个目录路径指的是不是同一个目录（按**词法规范化后**的绝对路径比对；Windows 上大小写不敏感）。
fn same_directory(left: &Path, right: &Path) -> bool {
    normalise(left) == normalise(right)
}

/// 绝对化 + **词法规范化**（解析掉 `.` 与 `..`）+ 去掉尾部分隔符（Windows 上再统一小写）。
///
/// # 为什么不能只靠 `std::path::absolute`（**B-83：第一次真实 CI 当场判出来的**）
///
/// 两端的行为**不一致**：Windows 上 `absolute` 借 `GetFullPathNameW` 顺手把 `..` 规范化掉了，
/// 而 Unix 上它只把相对路径拼到 CWD 上、**原样保留 `..`**。于是"同一个目录换个写法"
/// 在 Windows 上判成同目录、在 Linux 上判成**不同目录** —— 而后者恰好是**安全方向错的那一边**：
/// "另存到别处"的副本会被误判成"已经离开原地"，于是本机与锚日志放在同一目录的交付
/// 会被放行（`NotElsewhere` 不触发）。
///
/// 这条缺陷在本机 Windows 上**永远看不见**（本地全绿、CI 红），只有真的在 Linux 上跑一次
/// 才会暴露 —— 它是"停摆期只能本地验证"的代价的**直接证据**。修法：词法规范化写在自己手里，
/// 两个平台走同一条规则（`. ` 丢掉、`..` 回退一层、根之上的 `..` 还是根）。
fn normalise(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut folded = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                // 回退一层；已经在根上（绝对路径）时 `..` 还是根（POSIX 语义）；
                // 相对路径回退不了才真的保留 `..`（那时它表示"上一级"，不能被吃掉）。
                if !folded.pop() && !folded.is_absolute() {
                    folded.push("..");
                }
            }
            other => folded.push(other.as_os_str()),
        }
    }
    let text = folded.to_string_lossy().to_string();
    let trimmed = text.trim_end_matches(['/', '\\']);
    let text = if trimmed.is_empty() {
        text
    } else {
        trimmed.to_string()
    };
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

/// 路径在哪个卷上（判不出来就是 `None` —— 那时按"同卷"处理）。
#[cfg(windows)]
fn volume_key(path: &Path) -> Option<String> {
    match path.components().next()? {
        std::path::Component::Prefix(prefix) => {
            Some(prefix.as_os_str().to_string_lossy().to_ascii_lowercase())
        }
        _ => None,
    }
}

/// 见 [`Placement::AnotherVolume`]：Unix 的挂载点无法从路径字符串看出来。
#[cfg(not(windows))]
fn volume_key(_path: &Path) -> Option<String> {
    None
}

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
    /// 交付件落在哪儿（相对本机锚日志）——**它决定了这份拷贝的防护强度**，
    /// 因此它是交付件身份的一部分，不只是"顺带记一下"。
    pub placement: Placement,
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
    /// 日志里**超出这份锚覆盖范围**的条数（0 = 全覆盖）。
    ///
    /// 为什么必须有这一列：`verify_against` 是**单向**的 —— 它逐条检查锚提到的记录，
    /// 而"日志比锚新"（交付之后本机又导出过几次）是**正常的时间推进**，不是失败。
    /// 但如果不把这件事实报出来，对方会把"核过了"读成"全部记录都在保护范围内" ——
    /// 而实际上最后那几条冻结点**没有任何外部声明**。**报出来，但不判失败**。
    pub uncovered_records: u64,
}

/// 把本机的锚日志**复制成一份交付件**。
///
/// 四条刻意的取舍：
/// - **逐字节复制**，不重新序列化：交付件就是锚日志本身 ⇒ 对方可以用**同一个**解析器读它，
///   而且"我交出去的就是我本机那一份"这件事可以逐字节核对（重新序列化会让这句话变成"应该一样"）。
/// - **落地必须在别处**：[`Placement::AlongsideLocal`] 直接拒绝（见 [`DeliveryError::NotElsewhere`]）——
///   落在本机锚日志旁边的副本会被改写者一起改掉，而它**看起来**像做了保护。
/// - **空锚日志拒绝交付**：一份空的交付件**看起来**像做了保护，实际什么都没锚 —— 与
///   [`ExternalAnchor::check_well_formed`] 拒绝空 `published_to` 是同一条理由。
/// - **文件名带锚指纹**：同一个锚日志交付两次得到同一个名字与同一份字节（幂等），
///   而不同的锚一定落到不同的名字上（不会悄悄覆盖掉上一次的交付件）。
///
/// # Errors
/// - [`DeliveryError::NotElsewhere`]：目标目录就是本机锚日志所在的目录；
/// - [`LogError::NothingToAnchor`]：锚日志是空的（**不许交付一份假的保护**）；
/// - [`LogError::Io`]：读本机锚日志 / 写交付件失败；
/// - 以及锚日志自身的校验错误（本机的锚链不自洽就别往外送）。
pub fn deliver_anchors(
    local_path: &Path,
    dest_dir: &Path,
) -> Result<DeliveredAnchors, DeliveryError> {
    let placement = classify_placement(local_path, dest_dir);
    if placement == Placement::AlongsideLocal {
        return Err(DeliveryError::NotElsewhere {
            local: local_path.to_path_buf(),
            dest: dest_dir.to_path_buf(),
        });
    }

    // 先读字节再解析：`ChainedLog::open` 对**不存在的文件**返回空日志（那是"新建"的语义），
    // 而"交付一份不存在的锚日志"必须是一次失败，不能变成"交付了 0 条锚"。
    let bytes = std::fs::read(local_path).map_err(|source| LogError::Io {
        path: local_path.to_path_buf(),
        source,
    })?;
    let anchors = AnchorLog::open(local_path)?;
    anchors.verify()?;
    if anchors.records().is_empty() {
        return Err(DeliveryError::Log(LogError::NothingToAnchor));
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
                placement,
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
        placement,
    })
}

/// **只用对方手里的那一份锚**校验我们的日志（本机的锚日志不参与）。
///
/// 这是"送出去"的意义所在：一个有本机写权限的人可以把日志与锚**一起**重做，
/// 但只要对方手里有旧的那一份，重做就会被当场看穿（[`LogError::AnchorMismatch`] /
/// [`LogError::TruncatedTail`]）。
///
/// **"日志比锚新"不是失败**（那是正常的时间推进：交付之后本机又导出过），
/// 但它**必须被报出来**（[`DeliveredVerification::uncovered_records`]）——
/// 否则对方会把"核过了"读成"全部记录都在保护范围内"。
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
    // 覆盖范围：锚声明的最大编号之外，日志里还剩几条（见 `uncovered_records` 的文档）。
    let covered = anchors
        .records()
        .iter()
        .map(|anchor| anchor.anchored_record_id)
        .max()
        .unwrap_or(0);
    let present = u64::try_from(chain.records().len()).unwrap_or(u64::MAX);
    Ok(DeliveredVerification {
        anchors: anchors.records().len(),
        anchored_record_id: latest.anchored_record_id,
        delivered_sha256: sha256_hex(&bytes),
        uncovered_records: present.saturating_sub(covered),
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
         这份副本能挡住谁：{}\n\
         注意：这份文件证明的是「日志自那时起没被改过」，它**不是**签名；能同时改两边的人不在它的防护范围内。\n",
        delivered.path.display(),
        delivered.bytes,
        delivered.sha256,
        delivered.anchor_count,
        delivered.anchored_record_id,
        delivered.latest_anchor_hash,
        delivered.placement.protection(),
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
            Err(DeliveryError::Log(LogError::NothingToAnchor))
        ));
        // 而且**不许**在目标目录留下任何东西（"看起来交付过了"比没交付更糟）。
        assert!(!out.exists() || std::fs::read_dir(&out).unwrap().next().is_none());
        // 连文件都不存在时也不能变成"交付了 0 条"。
        assert!(matches!(
            deliver_anchors(&root.join("根本没有这个文件.ndjson"), &out),
            Err(DeliveryError::Log(LogError::Io { .. }))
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

    // --- "另存一份到别处"这句话的判据（B4 第 75 轮：G-79 的交付入口）------------

    /// **词法规范化**的判据（**B-83**：第一次真实 CI 当场判出来的跨平台缺陷）。
    ///
    /// 为什么单列一条：上面两条用例通过 `Path::join("..")` 间接覆盖了它，但那是
    /// "这些目录真的存在于盘上"的路径；这一条直接判**纯文本**层面（不碰盘），
    /// 四个别名在**任何平台**都必须落到同一个目录。
    ///
    /// 缺陷形态（记在这里免得重犯）：`std::path::absolute` 在 Windows 上借
    /// `GetFullPathNameW` 把 `..` 顺手规范化了，在 Unix 上**保留 `..`** ⇒
    /// 同一份代码在 Windows 判"同目录"、在 Linux 判"不同目录"，而后者会让
    /// "另存一份到别处"的防护**失效**（安全方向错的那一边）。
    #[test]
    fn parent_dir_components_are_normalised_on_every_platform() {
        let log = Path::new("工程").join("film.dlproj.freeze.anchors.ndjson");
        for alias in [
            Path::new("工程").join("."),
            Path::new("工程").join("备份").join(".."),
            Path::new("工程").join("..").join("工程"),
            Path::new("工程").join("a").join("..").join("b").join(".."),
        ] {
            assert_eq!(
                classify_placement(&log, &alias),
                Placement::AlongsideLocal,
                "`{}` 规范化之后就是工程目录本身（B-83：不能靠 std::path::absolute 的平台差异）",
                alias.display()
            );
        }
    }

    /// **落在本机锚日志旁边的那一份不许产生**（G-79 的外壳入口最容易被做错的一步）。
    ///
    /// 这条判据要同时证明三件事：① 同目录被拒；② 目标目录里**一个字节都没多**
    /// （"看起来交付过了"比没交付更糟）；③ 拒绝的理由**说出两条路径**（用户得知道该换到哪儿）。
    #[test]
    fn a_copy_that_lands_beside_the_original_is_refused() {
        let root = temp_root("beside");
        let (anchor_path, _log) = anchored_log(&root, "结构指纹-庚");
        let before: Vec<_> = std::fs::read_dir(&root).unwrap().collect();

        // ① 同一个目录（用户选的"目标"就是锚日志所在的那个目录）。
        let error = deliver_anchors(&anchor_path, &root).unwrap_err();
        let DeliveryError::NotElsewhere { local, dest } = &error else {
            panic!("同目录必须报 NotElsewhere，实际：{error:?}");
        };
        assert_eq!(local, &anchor_path, "拒绝理由必须点名本机锚日志");
        assert_eq!(dest, &root, "拒绝理由必须点名用户选的那个目录");
        let text = error.to_string();
        assert!(
            text.contains("另一块盘") || text.contains("U 盘"),
            "拒绝理由要说出该换到哪儿：{text}"
        );

        // ② 盘上**一个字节都没多**（连"写了一半再删掉"都不许留下痕迹）。
        let after: Vec<_> = std::fs::read_dir(&root).unwrap().collect();
        assert_eq!(
            before.len(),
            after.len(),
            "被拒的交付不许在盘上留下任何东西"
        );

        // ③ 同一个目录的**另一种写法**也必须是同一个结论（`out\..` 与 `root` 是同一个目录）。
        //    这一半是给"字符串相等式实现"准备的：那样写会漏掉它。
        let alias = root.join("out").join("..");
        assert!(
            matches!(
                deliver_anchors(&anchor_path, &alias),
                Err(DeliveryError::NotElsewhere { .. })
            ),
            "同一个目录换个写法仍然是同一个目录（{}）",
            alias.display()
        );

        // ④ 换一个（真的不同的）目录就通过 —— 否则上面那条判据可能只是因为"永远报错"。
        let delivered = deliver_anchors(&anchor_path, &root.join("out")).unwrap();
        assert_eq!(delivered.placement, Placement::AnotherDirectory);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// **落在哪儿决定这份保护算不算数**（三态各自的措辞必须都说得出口）。
    #[test]
    fn where_the_copy_lands_decides_what_it_protects() {
        let log = Path::new("工程").join("film.dlproj.freeze.anchors.ndjson");
        assert_eq!(
            classify_placement(&log, Path::new("工程")),
            Placement::AlongsideLocal
        );
        assert_eq!(
            classify_placement(&log, Path::new("工程").join("备份").join("..").as_path()),
            Placement::AlongsideLocal,
            "`备份\\..` 就是工程目录本身"
        );
        assert_eq!(
            classify_placement(&log, Path::new("别的目录")),
            Placement::AnotherDirectory
        );

        // 卷的比较只在 Windows 上判得出来（Unix 的路径语法不带卷信息）——
        // 那条路径**故意报弱的那一态**，见 `Placement::AnotherVolume` 的文档。
        #[cfg(windows)]
        assert_eq!(
            classify_placement(
                Path::new(r"D:\工程\film.dlproj.freeze.anchors.ndjson"),
                Path::new(r"E:\U盘")
            ),
            Placement::AnotherVolume
        );
        #[cfg(not(windows))]
        assert_eq!(
            classify_placement(
                Path::new("/work/film.anchors.ndjson"),
                Path::new("/mnt/usb")
            ),
            Placement::AnotherDirectory,
            "Unix 判不出挂载点 ⇒ 宁可说小（当作同卷），绝不说大"
        );

        // 三句话必须**互不相同**且都不为空：这是"措辞只有一处"这件事的漂移守卫
        // （若哪天三态共用一句话，用户就分不出"防得住"和"防不住"）。
        let protections = [
            Placement::AnotherVolume.protection(),
            Placement::AnotherDirectory.protection(),
            Placement::AlongsideLocal.protection(),
        ];
        for (index, text) in protections.iter().enumerate() {
            assert!(!text.trim().is_empty(), "第 {index} 态的措辞不能是空的");
            assert!(
                !protections
                    .iter()
                    .skip(index.saturating_add(1))
                    .any(|other| other == text),
                "三态的措辞必须互不相同（第 {index} 态与后面某态重复）"
            );
        }
        assert!(
            protections[1].contains("防不住"),
            "同卷那句必须说清防不住谁"
        );
        assert!(
            protections[0].contains("另一块盘"),
            "跨卷那句必须说清它强在哪"
        );
        // 键是给 JSON 用的，必须稳定且与文案无关（前端按它分支）。
        assert_eq!(Placement::AnotherVolume.key(), "another_volume");
        assert_eq!(Placement::AnotherDirectory.key(), "another_directory");
        assert_eq!(Placement::AlongsideLocal.key(), "alongside_local");
    }

    /// **交付之后日志又长长了：必须报出来，但不判失败。**
    ///
    /// 这是本模块里最容易被读错的一处：`verify_against` 是单向的 ——
    /// "日志比锚新"不是篡改，而是正常的时间推进。但如果只回一句"通过"，
    /// 对方会把"核过了"读成"全部记录都在保护范围内"，而最后那几条冻结点**没有任何外部声明**。
    #[test]
    fn a_log_that_grew_after_delivery_is_reported_not_failed() {
        let root = temp_root("coverage");
        let (anchor_path, mut log) = anchored_log(&root, "结构指纹-辛");
        let delivered = deliver_anchors(&anchor_path, &root.join("out")).unwrap();

        let covered = verify_delivered_anchors(log.chain(), &delivered.path).unwrap();
        assert_eq!(
            covered.uncovered_records, 0,
            "交付时那一条锚的是第 2 条，日志也只有 2 条 ⇒ 全覆盖"
        );
        assert_eq!(covered.anchored_record_id, 2);

        // 交付之后本机又导出一次（新的冻结点**没有**进那份交付件）。
        log.append(7, "结构指纹-辛", stamp("hash-c"), 128, clock(3, 3))
            .unwrap();
        let grown = verify_delivered_anchors(log.chain(), &delivered.path).unwrap();
        assert_eq!(
            grown.uncovered_records, 1,
            "第 3 条冻结点不在那份副本的保护范围内 —— 这件事必须被报出来"
        );
        assert_eq!(
            grown.anchored_record_id, 2,
            "覆盖范围没有变：那份副本锚住的仍然是第 2 条"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
