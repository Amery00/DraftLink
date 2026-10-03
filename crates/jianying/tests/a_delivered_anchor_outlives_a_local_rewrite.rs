//! **交付出去的锚能挡住本机改写者**——这是"送出去"这件事的全部意义（G-79 剩余那一半）。
//!
//! # 这条判据判的是一个**因果**，不是一句口号
//!
//! G-79 的模块文档写明了链校验对两件事是瞎的：**末尾截断**与**整链重写**；要靠外部锚。
//! 但锚若只躺在工程旁边，那么**有本机写权限的人可以把日志与锚一起重做**，两套都会自洽。
//! 本文件把这件事摆成三步（真文件、真字节）：
//!
//! 1. 先生成一份冻结点日志 + 一条锚，并把锚**交付**到另一个目录（"对方手里那一份"）；
//! 2. 然后扮演本机改写者：把冻结点日志**整份重做**（自洽的一条新链），
//!    并把本机的锚日志也重做成锚新链 —— 于是**本机自己怎么核都是绿的**（这一步刻意断言，不许跳过）；
//! 3. 用**对方手里那一份**核 ⇒ 当场查出（`AnchorMismatch` / `TruncatedTail`）。
//!
//! 第 2 步那句"本机自己怎么核都是绿的"是本文件最值钱的一句：它把"为什么必须送出去"
//! 变成了一条**会红的判据**，而不是文档里的一句劝告。
//!
//! 追踪条目：G-79、WS4-01、G-12（签名仍未做 —— 能同时改两边的人不在防护范围内）。

// 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use draftlink_jianying::{
    deliver_anchors, delivery_note, verify_delivered_anchors, AnchorLog, FreezeLog, LogError,
};
use draftlink_model::LogicalClock;

fn temp_root(tag: &str) -> PathBuf {
    // 与仓库里其它真文件判据同一条约定：`DRAFTLINK_TEST_TMP` 优先
    // （受限会话里子进程写不了 C 盘的 %TEMP%，"红了"与"环境不让写"必须分得开）。
    let base = std::env::var_os("DRAFTLINK_TEST_TMP")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "draftlink-anchor-delivery-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn stamp(hash: &str) -> draftlink_jianying::projector::ProjectionStamp {
    draftlink_jianying::projector::ProjectionStamp {
        product_version: "0.1.0".to_string(),
        protocol_version: "draftlink.v1".to_string(),
        model_version: "0.1.0".to_string(),
        jianying_version: Some("5.9.0".to_string()),
        schema_version: "360000".to_string(),
        content_hash: hash.to_string(),
    }
}

fn clock(lamport: u64, seq: u64) -> LogicalClock {
    LogicalClock::new(lamport, "alice", seq)
}

/// 在 `path` 上重建一条冻结点日志（`fingerprints` 逐条给），返回它。
fn rebuild_freeze_log(path: &Path, fingerprints: &[&str]) -> FreezeLog {
    let _ = std::fs::remove_file(path);
    let mut log = FreezeLog::open(path).unwrap();
    for (index, fingerprint) in fingerprints.iter().enumerate() {
        let lamport = u64::try_from(index).unwrap() + 1;
        log.append(
            lamport * 2,
            *fingerprint,
            stamp(&format!("hash-{lamport}")),
            64,
            clock(lamport, lamport),
        )
        .unwrap();
    }
    log
}

#[test]
fn a_local_rewrite_defeats_local_anchors_but_not_the_delivered_copy() {
    let root = temp_root("rewrite");
    let local_dir = root.join("本机");
    let counterparty_dir = root.join("对方");
    std::fs::create_dir_all(&local_dir).unwrap();

    // ── 第 1 步：本机的日志与锚，然后把锚交付出去 ──────────────────────────────
    let freeze_path = local_dir.join("film.dlproj.freeze.ndjson");
    let anchor_path = local_dir.join("film.dlproj.anchor.ndjson");
    let original = rebuild_freeze_log(&freeze_path, &["结构指纹-第一版"]);
    {
        let mut anchors = AnchorLog::open(&anchor_path).unwrap();
        original
            .publish_anchor(&mut anchors, "交付清单：第一版")
            .unwrap();
    }
    let delivered = deliver_anchors(&anchor_path, &counterparty_dir).unwrap();
    assert_eq!(delivered.anchor_count, 1);
    // 交出去的那一份存在，且与本机那一份逐字节相同。
    assert_eq!(
        std::fs::read(&delivered.path).unwrap(),
        std::fs::read(&anchor_path).unwrap()
    );
    // 交付说明里带着身份（对方靠它核对"我拿到的是不是你说的那一份"）。
    assert!(delivery_note(&delivered).contains(&delivered.sha256));

    // 交付前：本机用**本机锚**能自证（这是"锚在工作"的基线，不能跳过）。
    let before = FreezeLog::open(&freeze_path).unwrap();
    assert_eq!(
        before
            .verify_against(AnchorLog::open(&anchor_path).unwrap().records())
            .unwrap(),
        ()
    );

    // ── 第 2 步：本机改写者重做日志**与**锚（有本机写权限的人能做到） ──────────
    let rewritten = rebuild_freeze_log(&freeze_path, &["结构指纹-被改过的"]);
    let _ = std::fs::remove_file(&anchor_path);
    {
        let mut anchors = AnchorLog::open(&anchor_path).unwrap();
        rewritten
            .publish_anchor(&mut anchors, "交付清单：第一版")
            .unwrap();
    }

    // 本机自己核：链自洽、锚也自洽、而且**锚与链对得上** ⇒ 绿。
    // 这一句是本判据的价值所在：把它删掉，"送出去"就成了一句没有对照的口号。
    assert!(rewritten.verify().is_ok(), "重做后的链自身是自洽的");
    let local_anchors = AnchorLog::open(&anchor_path).unwrap();
    assert!(
        rewritten.verify_against(local_anchors.records()).is_ok(),
        "重做后的锚也锚得住重做后的链 ⇒ **只看本机是查不出来的**"
    );

    // ── 第 3 步：用**对方手里那一份**核 ⇒ 当场查出 ───────────────────────────
    let error = verify_delivered_anchors(rewritten.chain(), &delivered.path)
        .expect_err("对方那份锚必须把这次整链重写查出来");
    assert!(
        matches!(error, LogError::AnchorMismatch { .. }),
        "应当是 AnchorMismatch（同编号但指纹不同），实际：{error:?}"
    );

    // ── 反面：被改过的**对方副本**同样过不去（传输中被动手也能看出来） ────────
    let tampered = root.join("对方-被改过").join("copy.ndjson");
    std::fs::create_dir_all(tampered.parent().unwrap()).unwrap();
    let text = std::fs::read_to_string(&delivered.path).unwrap();
    std::fs::write(&tampered, text.replacen("第一版", "第一版（改）", 1)).unwrap();
    assert!(
        verify_delivered_anchors(rewritten.chain(), &tampered).is_err(),
        "被改过的副本不许当成通过"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn truncating_the_tail_is_caught_by_the_delivered_anchor_only() {
    // 第二种链校验看不见的篡改：**只删最后一条**（不重做任何锚）。
    let root = temp_root("truncate");
    let local_dir = root.join("本机");
    let counterparty_dir = root.join("对方");
    std::fs::create_dir_all(&local_dir).unwrap();

    let freeze_path = local_dir.join("film.dlproj.freeze.ndjson");
    let anchor_path = local_dir.join("film.dlproj.anchor.ndjson");
    let original = rebuild_freeze_log(&freeze_path, &["第一版", "第二版"]);
    {
        let mut anchors = AnchorLog::open(&anchor_path).unwrap();
        original
            .publish_anchor(&mut anchors, "交付清单：第二版")
            .unwrap();
    }
    let delivered = deliver_anchors(&anchor_path, &counterparty_dir).unwrap();

    // 删掉最后一条：剩下的前缀**本身就是一条合法的链**（这正是链校验的盲区）。
    rebuild_freeze_log(&freeze_path, &["第一版"]);
    let truncated = FreezeLog::open(&freeze_path).unwrap();
    assert!(truncated.verify().is_ok(), "截断后的前缀是一条合法的链");

    // 对方那份锚提到了第 2 条 ⇒ 查得出"少了"。
    let error = verify_delivered_anchors(truncated.chain(), &delivered.path)
        .expect_err("对方那份锚必须把末尾截断查出来");
    assert!(
        matches!(error, LogError::TruncatedTail { .. }),
        "应当是 TruncatedTail，实际：{error:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}
