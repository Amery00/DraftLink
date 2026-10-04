//! **用户点一下能不能把锚另存一份到别处**（G-79 的外壳入口；B4 第 75 轮）。
//!
//! # 这一层补的是哪一段
//!
//! `crates/jianying` 的交付（第 74 轮）证明的是**机制**：一份逐字节的副本 + 只用对方那份校验。
//! 缺的是**用户能不能真的做这件事** —— 在那之前，"把锚送出去"只有写代码的人会做。
//!
//! 本文件的判据全部走**外壳的入口**（[`deliver_anchor_copy`]），用的是真的工程文件、
//! 真的草稿目录、真的冻结点日志与真的锚日志 —— 因为这一层要判的正是
//! **"从工程文件推出锚日志在哪"** 这段推导（推错就会把别的文件交出去），
//! 而那是纯函数判据看不见的。
//!
//! # 判什么、不判什么（诚实边界）
//!
//! - **判**：交付件与本机那一份逐字节相同；**对方手里那一份不需要我们的机器**（把本机锚日志
//!   删掉之后它照样能核）；交付之后本机又导出过 ⇒ 那段**没被覆盖**的范围被报出来（而不是
//!   被读成"全部核过"）；以及五条拒绝路径（同目录 / 没给目录 / 没工程 / 没锚 / 没有权限），
//!   每条都**不许在盘上留下东西**。
//! - **不判**：真实窗口里的点击与像素（那要真窗口，属 G-48 的人机验证）；
//!   "能同时改两边的人"（那要签名，属 G-12）。
//!
//! 追踪条目：G-79、WS4-01 / WS4-04、G-12（签名，仍未做）。

// 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use draftlink_desktop::jianying_bridge::{
    anchor_log_path_for, deliver_anchor_copy, export_draft_and_freeze, freeze_log_path_for,
    freeze_request_for, ProjectionRequest,
};
use draftlink_desktop::ShellState;
use draftlink_jianying::{verify_delivered_anchors, FreezeLog, Placement, ProjectionStamp};
use draftlink_sync::governance::{Access, GovernanceRole};

/// 一个独立的临时根（与其它判据不共享目录 —— 共享会让"删掉本机那一份"影响别的判据）。
fn temp_root(tag: &str) -> PathBuf {
    let base = std::env::var_os("DRAFTLINK_TEST_TMP")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "draftlink-anchor-entry-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn host() -> Access {
    Access::for_role(GovernanceRole::Host)
}

/// 投影戳（冻结点日志要求五个版本号齐全；判据不关心它们的取值）。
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

fn clock(lamport: u64, seq: u64) -> draftlink_model::LogicalClock {
    draftlink_model::LogicalClock::new(lamport, "alice", seq)
}

/// 把一份工程**导出一次**（于是工程旁边多一份草稿 + 冻结点日志 + 锚日志）。
///
/// 走的是 `export_draft_and_freeze` 这条**真实**的导出路径：锚不是判据自己造出来的，
/// 而是"用户导出过一次"的产物 —— 否则"点一下另存"这件事的起点就是假的。
fn export_once(project_path: &Path, draft_dir: &Path) -> (PathBuf, PathBuf) {
    std::fs::create_dir_all(draft_dir).unwrap();
    let shell = ShellState::new_attached("alice", project_path);
    let store = shell.store();
    // 工程文件也写出来：真实流程是"先保存工程，再导出"。
    let file =
        draftlink_desktop::project_file::project_file_of(&store, draftlink_model::SKELETON_ROOM);
    let ops_included = u64::try_from(file.ops.len()).unwrap_or(0);
    draftlink_desktop::project_file::save(project_path, &file).unwrap();

    let freeze = freeze_request_for(Some(project_path), ops_included, store.clock());
    // `.force()`：本判据判的是**交付**，不是"这台机器的剪映版本受不受支持"
    // （本机的 9.5.0 是 Opaque 的，见 G-80）。版本矩阵有自己的判据，不在这里重复。
    let request = ProjectionRequest::new("锚交付判据的草稿").force();
    let outcome = export_draft_and_freeze(
        &store.timeline,
        draft_dir,
        &request,
        freeze.as_ref(),
        &host(),
    )
    .unwrap_or_else(|error| panic!("导出必须成功：{error}"));
    // 夹具自检：这一次导出必须真的发布了锚（否则后面的"另存"没有对象）。
    let anchor = outcome
        .freeze
        .as_ref()
        .and_then(|recorded| recorded.anchor.as_ref())
        .unwrap_or_else(|| panic!("导出必须发布锚：{outcome:?}"));
    assert_eq!(anchor.record_id, 1, "第一次导出的锚锚的是第 1 条冻结点");
    (
        freeze_log_path_for(project_path),
        anchor_log_path_for(&freeze_log_path_for(project_path)),
    )
}

/// **用户拿到的那一份**：与本机逐字节相同、落在别处、并且**不需要本机**就能核。
#[test]
fn the_copy_the_user_saved_stands_on_its_own() {
    let root = temp_root("stands");
    let project = root.join("film.dlproj");
    let (freeze_path, anchor_path) = export_once(&project, &root.join("draft"));
    let outside = root.join("U盘（模拟）");

    let delivery = deliver_anchor_copy(Some(&project), &outside, &host())
        .unwrap_or_else(|error| panic!("另存一份到别处必须成功：{error}"));

    // ① 交出去的就是本机那一份（逐字节），身份（sha256）是同一串。
    let local_bytes = std::fs::read(&anchor_path).unwrap();
    let delivered_bytes = std::fs::read(&delivery.delivered.path).unwrap();
    assert_eq!(
        delivered_bytes, local_bytes,
        "交付件必须与本机锚日志逐字节相同（重新序列化会让这句话变成「应该一样」）"
    );
    assert_eq!(delivery.delivered.bytes, local_bytes.len());
    assert_eq!(
        delivery.delivered.placement,
        Placement::AnotherDirectory,
        "判据里的「别处」是同一个卷上的另一个目录（跨卷只在 Windows 上判得出来）"
    );

    // ② 交付说明只许说我们能证明的事，而且必须把"这份副本挡得住谁"说出来。
    assert!(delivery.note.contains(&delivery.delivered.sha256));
    assert!(
        delivery
            .note
            .contains(delivery.delivered.placement.protection()),
        "交付说明里必须有那句「挡得住谁」（它是唯一一处措辞）：{}",
        delivery.note
    );

    // ③ 用**对方那一份**核我们的日志：通过，且覆盖范围是完整的。
    let log = FreezeLog::open(&freeze_path).unwrap();
    let verified = verify_delivered_anchors(log.chain(), &delivery.delivered.path).unwrap();
    assert_eq!(verified.anchored_record_id, 1);
    assert_eq!(verified.uncovered_records, 0);
    assert_eq!(
        verified.delivered_sha256, delivery.delivered.sha256,
        "核出来的身份必须就是交付说明里写的那一串"
    );

    // ④ **把本机那一份删掉**：对方照样核得动 —— 这正是"送出去"的意思。
    //    （如果校验偷偷回读本机锚日志，这一步会红。）
    std::fs::remove_file(&anchor_path).unwrap();
    assert!(
        !anchor_path.exists(),
        "夹具自检：本机锚日志必须真的被删掉了"
    );
    verify_delivered_anchors(log.chain(), &delivery.delivered.path)
        .expect("对方手里的那一份必须能独立核（本机的那份已经不在了）");

    // ⑤ 交付之后再导出一次：那段**没被覆盖**的范围必须被报出来，而不是被读成"全部核过"。
    let mut grown = FreezeLog::open(&freeze_path).unwrap();
    grown
        .append(9, "结构指纹-新", stamp("hash-new"), 128, clock(9, 9))
        .unwrap();
    let after = verify_delivered_anchors(grown.chain(), &delivery.delivered.path).unwrap();
    assert_eq!(
        after.uncovered_records, 1,
        "第 2 条冻结点不在那份副本的保护范围内 —— 这件事必须被报出来"
    );

    // ⑥ 交付件在路上被改过一个字符 ⇒ 拒绝（证明校验读的**是这一份**文件）。
    //    改的是记录自己的一个字段：它的指纹（除 `anchor_hash` 以外全部内容的 sha256）
    //    当场对不上 —— 交付件**自身**的链就自洽不了。
    let text = std::fs::read_to_string(&delivery.delivered.path).unwrap();
    let edited = text.replacen("\"anchor_id\":1", "\"anchor_id\":7", 1);
    assert_ne!(edited, text, "夹具自检：这一改必须真的改了东西");
    std::fs::write(&delivery.delivered.path, edited).unwrap();
    assert!(
        verify_delivered_anchors(grown.chain(), &delivery.delivered.path).is_err(),
        "被改过的交付件必须核不过"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// **五条拒绝路径**，每条都不许在盘上留下东西（"看起来交付过了"比没交付更糟）。
#[test]
fn every_refusal_says_what_to_do_and_leaves_nothing_behind() {
    let root = temp_root("refusals");
    let project = root.join("film.dlproj");
    let (freeze_path, _anchor_path) = export_once(&project, &root.join("draft"));
    let outside = root.join("U盘（模拟）");

    // ① 目标就是工程目录（也就是锚日志所在的那个目录）⇒ 拒绝，并说出该换到哪儿。
    let before: Vec<_> = std::fs::read_dir(&root).unwrap().collect();
    let error = deliver_anchor_copy(Some(&project), &root, &host())
        .err()
        .unwrap_or_else(|| panic!("落在锚日志旁边必须被拒"));
    assert!(
        error.contains("不许落在本机锚日志旁边"),
        "拒绝理由要说明白：{error}"
    );
    assert!(
        error.contains("另一块盘") || error.contains("U 盘"),
        "拒绝理由要说出该换到哪儿：{error}"
    );
    assert!(
        error.contains(&anchor_log_path_for(&freeze_path).display().to_string()),
        "拒绝理由要点名本机锚日志在哪儿：{error}"
    );
    let after: Vec<_> = std::fs::read_dir(&root).unwrap().collect();
    assert_eq!(before.len(), after.len(), "被拒的交付不许在盘上留下东西");

    // ② 目标目录没给（空串与全是空格是同一件事：前端清空输入框时会传空串）。
    for empty in ["", "   "] {
        let error = deliver_anchor_copy(Some(&project), Path::new(empty), &host())
            .err()
            .unwrap_or_else(|| panic!("空目标目录必须被拒（{empty:?}）"));
        assert!(error.contains("没有给目标目录"), "{error}");
    }

    // ③ 工程还没落盘 ⇒ 不猜路径（与 G-78 同一条纪律）。
    let error = deliver_anchor_copy(None, &outside, &host())
        .err()
        .unwrap_or_else(|| panic!("没有工程文件时不许猜一个位置出来"));
    assert!(error.contains("工程还没落盘"), "{error}");

    // ④ 没有权限（助手不是主持人）⇒ 拒绝，而且**盘上不多一个字节**。
    let outside_assistant = root.join("助手想存的目录");
    let error = deliver_anchor_copy(
        Some(&project),
        &outside_assistant,
        &Access::for_role(GovernanceRole::Assistant),
    )
    .err()
    .unwrap_or_else(|| panic!("助手不该能把交付物带出去"));
    assert!(error.contains("权限拒绝"), "理由必须说清是权限：{error}");
    assert!(
        !outside_assistant.exists(),
        "被权限挡下的交付连目录都不该建"
    );

    // ⑤ 工程存在但**从没导出过** ⇒ 还没有锚（不许交付一份空的"保护"）。
    let fresh = root.join("新工程.dlproj");
    let error = deliver_anchor_copy(Some(&fresh), &outside, &host())
        .err()
        .unwrap_or_else(|| panic!("没有锚时必须拒绝，而不是交付 0 条"));
    assert!(error.contains("还没有锚"), "{error}");
    assert!(
        !outside.exists() || std::fs::read_dir(&outside).unwrap().next().is_none(),
        "被拒的交付不许留下任何东西"
    );

    let _ = std::fs::remove_dir_all(&root);
}
