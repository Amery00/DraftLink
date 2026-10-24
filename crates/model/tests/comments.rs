//! **批注的 L1 判据**（CHG-2026-008 / WS5-04 的载体）。
//!
//! 批注与效果意图共用同一套"LWW 元素集合"语义（写/删按逻辑时钟全序决胜、删除留墓碑），
//! 但它们有一条**刻意的区别**：批注**不进交付物**。因此这一组判据除了钉住收敛语义，
//! 还钉住"批注绝不动到结构" —— 结构由别的判据负责，批注不许有副作用。
//!
//! 属性测试（`properties.rs` 的 P1/P2/P4/P6/P11）保证"任意顺序都对"；
//! 这里用具体用例把语义钉死（含第一版效果意图实现被属性测试否掉的那条：
//! **"删一条别人还没写的批注"必须留下与顺序无关的痕迹**）。

// 判据代码允许 unwrap/expect/panic：它们失败的方式就是"测试红"。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use draftlink_model::{
    envelope, skeleton_timeline, Comment, LogicalClock, Op, OpId, OpStatus, Operation, Rational,
    RemoveCommentOp, SetCommentOp, TimelineStore, SKELETON_ROOM,
};

fn comment(id: &str, text: &str, at_us: i64, duration_us: i64) -> Comment {
    Comment {
        comment_id: id.to_string(),
        text: text.to_string(),
        at: Rational::micros(at_us),
        duration: Rational::micros(duration_us),
        clip_id: None,
        resolved: false,
        last_write: None,
    }
}

fn set_op(store: &mut TimelineStore, comment: Comment) -> Op {
    envelope(
        store.next_op_id(),
        SKELETON_ROOM,
        "0.1.0",
        Operation::SetComment(Box::new(SetCommentOp { comment })),
    )
}

/// 显式给时钟的 op（收敛判据必须能构造"哪条更新"）。
fn op_at(lamport: u64, actor: &str, seq: u64, kind: Operation) -> Op {
    envelope(
        OpId::new(LogicalClock::new(lamport, actor, seq)),
        SKELETON_ROOM,
        "0.1.0",
        kind,
    )
}

fn set_at(lamport: u64, seq: u64, id: &str, text: &str) -> Op {
    op_at(
        lamport,
        "alice",
        seq,
        Operation::SetComment(Box::new(SetCommentOp {
            comment: comment(id, text, 1_000_000, 0),
        })),
    )
}

fn remove_at(lamport: u64, seq: u64, id: &str) -> Op {
    op_at(
        lamport,
        "bob",
        seq,
        Operation::RemoveComment(RemoveCommentOp {
            comment_id: id.to_string(),
        }),
    )
}

/// 写入一条批注：进状态、进指纹、留一条可见的账。
#[test]
fn writing_a_comment_lands_in_the_state_and_the_fingerprint() {
    let mut store = skeleton_timeline("alice");
    let before = store.state_fingerprint();
    let mut c = comment("c1", "这里要不要加一个转场？", 1_000_000, 0);
    c.clip_id = Some("clip-does-not-exist".to_string());
    c.resolved = false;
    let op = set_op(&mut store, c);
    let outcome = store.apply(&op);
    assert_eq!(outcome.status, OpStatus::Applied);
    assert!(!outcome.repairs.is_empty(), "写入必须留一条可见记录（P6）");
    let stored = store.timeline.comments.get("c1").expect("批注必须进状态");
    assert_eq!(stored.text, "这里要不要加一个转场？");
    assert!(stored.is_moment(), "跨度 0 = 一个时刻的批注");
    assert_eq!(stored.end().map(Rational::to_micros_floor), Some(1_000_000));
    assert_eq!(
        stored.author(),
        Some("alice"),
        "作者 = 最后写入时钟的 actor"
    );
    // 挂靠的片段**不存在**也允许：批注与片段是两条独立集合，并发时"批注先到"很正常。
    assert_eq!(stored.clip_id.as_deref(), Some("clip-does-not-exist"));
    assert!(
        store.state_fingerprint().contains("A|c1|"),
        "批注必须进指纹（否则两端结构不同却判收敛）"
    );
    assert_ne!(before, store.state_fingerprint());

    // 重复投递同一条 op：幂等（状态不变）。
    let again = store.apply(&op);
    assert_eq!(again.status, OpStatus::Duplicate);
    assert_eq!(store.timeline.comments.len(), 1);
}

/// 空正文是**终局拒绝**，而且不留下任何状态（含指纹）。
#[test]
fn an_empty_text_is_refused_and_never_creates_a_comment() {
    let mut store = skeleton_timeline("alice");
    let before = store.state_fingerprint();
    let op = set_op(&mut store, comment("c1", "   ", 0, 0));
    let outcome = store.apply(&op);
    assert_eq!(outcome.status, OpStatus::Refused);
    assert!(
        !outcome.repairs.is_empty(),
        "拒绝必须给出可操作理由（不许静默）"
    );
    assert!(store.timeline.comments.is_empty(), "空正文不许写出批注");
    assert_eq!(before, store.state_fingerprint(), "被拒绝的 op 不许改状态");
}

/// 负位置 / 负时长 ⇒ 夹到 0，并且两条修复都**可见**。
#[test]
fn negative_position_and_duration_are_repaired_visibly() {
    let mut store = skeleton_timeline("alice");
    let op = set_op(&mut store, comment("c1", "回头调一下这段的节奏", -5, -3));
    let outcome = store.apply(&op);
    assert_eq!(outcome.status, OpStatus::Applied);
    let stored = store.timeline.comments.get("c1").expect("批注必须进状态");
    assert_eq!(stored.at, Rational::ZERO);
    assert_eq!(stored.duration, Rational::ZERO);
    let rules: Vec<&str> = outcome
        .repairs
        .iter()
        .map(|notice| notice.rule.as_str())
        .collect();
    assert!(rules.contains(&"comment_negative_at"), "负位置必须可见");
    assert!(
        rules.contains(&"comment_negative_duration"),
        "负时长必须可见"
    );
}

/// **LWW**：更新的写入赢，输的那次**必须可见**（不能"改了没反应"）。
#[test]
fn the_newer_write_wins_and_the_loser_is_visible() {
    let mut store = skeleton_timeline("alice");
    let first = set_at(5, 0, "c1", "第一版意见");
    let _ = store.apply(&first);
    let second = set_at(6, 1, "c1", "第二版意见");
    let winner = store.apply(&second);
    assert_eq!(winner.status, OpStatus::Applied);
    assert_eq!(
        store.timeline.comments.get("c1").map(|c| c.text.clone()),
        Some("第二版意见".to_string())
    );

    // 迟到的一条**更旧**的写入：必须被挡住，而且**可见**。
    let stale = set_at(4, 2, "c1", "旧的写法");
    let loser = store.apply(&stale);
    assert_eq!(loser.status, OpStatus::Duplicate, "旧写入不许覆盖新写入");
    assert!(
        !loser.repairs.is_empty(),
        "被更新的写入挡下来这件事必须可见"
    );
    assert_eq!(
        store.timeline.comments.get("c1").map(|c| c.text.clone()),
        Some("第二版意见".to_string())
    );
}

/// 删除之后，**更旧的写入不许让它复活**（墓碑承重）。
#[test]
fn a_stale_write_cannot_resurrect_a_removed_comment() {
    let mut store = skeleton_timeline("alice");
    let _ = store.apply(&set_at(5, 0, "c1", "会被删掉的意见"));
    let removed = store.apply(&remove_at(6, 1, "c1"));
    assert_eq!(removed.status, OpStatus::Applied);
    assert!(store.timeline.comments.is_empty());
    assert!(
        store.timeline.comment_tombstones.contains_key("c1"),
        "删除必须留下墓碑"
    );

    let stale = store.apply(&set_at(4, 2, "c1", "迟到的旧意见"));
    assert_eq!(
        stale.status,
        OpStatus::Duplicate,
        "墓碑必须挡住更旧的写入，否则用户看到的是「我删掉的又回来了」"
    );
    assert!(store.timeline.comments.is_empty());
}

/// **收敛与到达顺序无关**：同一组 op 的两种到达顺序 → 同一个状态指纹。
#[test]
fn set_and_remove_converge_regardless_of_arrival_order() {
    // ① 删除更新：两种顺序都必须收敛到"没有批注 + 墓碑在"。
    let mut forward = skeleton_timeline("alice");
    let _ = forward.apply(&set_at(5, 0, "c1", "删掉它"));
    let _ = forward.apply(&remove_at(6, 1, "c1"));

    let mut backward = skeleton_timeline("alice");
    let _ = backward.apply(&remove_at(6, 1, "c1"));
    let _ = backward.apply(&set_at(5, 0, "c1", "删掉它"));
    assert_eq!(
        forward.state_fingerprint(),
        backward.state_fingerprint(),
        "写/删的到达顺序不许改变终态"
    );

    // ② 写入更新（删除更旧）：两种顺序都必须收敛到"批注在 + 墓碑为空"。
    let mut forward = skeleton_timeline("alice");
    let _ = forward.apply(&remove_at(6, 0, "c1"));
    let _ = forward.apply(&set_at(7, 1, "c1", "又需要这条批注了"));

    let mut backward = skeleton_timeline("alice");
    let _ = backward.apply(&set_at(7, 1, "c1", "又需要这条批注了"));
    let _ = backward.apply(&remove_at(6, 0, "c1"));
    assert_eq!(
        forward.state_fingerprint(),
        backward.state_fingerprint(),
        "更晚的写入支配删除 ⇒ 两条路径都必须清掉墓碑"
    );
    assert_eq!(
        forward.timeline.comments.get("c1").map(|c| c.text.clone()),
        Some("又需要这条批注了".to_string())
    );
    assert!(forward.timeline.comment_tombstones.is_empty());
}

/// **批注绝不动到结构**：把指纹里 `A|` / `AX|` 那些行去掉之后，加批注前后必须逐字相同。
///
/// 这条判据是"批注不进交付物"的模型侧那一半（投影侧那一半在 `crates/jianying`）：
/// 如果哪天有人为了让批注显示在时间线上而顺手改了片段/轨道，这里会先红。
#[test]
fn a_comment_never_touches_the_clip_layout() {
    let mut store = skeleton_timeline("alice");
    let before = store.state_fingerprint();
    let op = set_op(
        &mut store,
        comment("c1", "这段留白太长", 2_000_000, 500_000),
    );
    let _ = store.apply(&op);
    let after = store.state_fingerprint();

    let structural = |fingerprint: &str| -> String {
        fingerprint
            .lines()
            .filter(|line| !line.starts_with("A|") && !line.starts_with("AX|"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(
        structural(&before),
        structural(&after),
        "批注不许改动轨道/片段/定序/位置意图 —— 它只是备注"
    );
}
