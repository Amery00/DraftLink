//! **效果意图的 L1 判据**（CHG-2026-006 / WS4-03）。
//!
//! 属性测试（`crates/model/tests/properties.rs` 的 P1/P2/P4/P6/P11）保证"任意顺序都对"；
//! 这里用具体用例把**语义**钉死 —— 特别是第一版实现被属性测试否掉的那条：
//! **"删一条别人还没写的意图"必须留下与顺序无关的痕迹**。
//!
//! 这一组判据的存在理由：效果意图是**给人看的内容**（效果师照做不迷路），
//! 它丢了或者复活了，用户看到的就是"我标过的效果不见了"或"我删掉的又回来了"。

// 判据代码允许 unwrap/expect/panic：它们失败的方式就是"测试红"。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use draftlink_model::{
    envelope, skeleton_timeline, EffectIntent, Op, OpStatus, Operation, Rational,
    RemoveEffectIntentOp, SetEffectIntentOp, TimelineStore, SKELETON_ROOM,
};

fn intent(id: &str, kind: &str, at_us: i64, duration_us: i64) -> EffectIntent {
    EffectIntent {
        intent_id: id.to_string(),
        kind: kind.to_string(),
        label: "效果师看这里".to_string(),
        at: Rational::micros(at_us),
        duration: Rational::micros(duration_us),
        track_id: None,
        last_write: None,
    }
}

fn set_op(store: &mut TimelineStore, intent: EffectIntent) -> Op {
    envelope(
        store.next_op_id(),
        SKELETON_ROOM,
        "0.1.0",
        Operation::SetEffectIntent(Box::new(SetEffectIntentOp { intent })),
    )
}

fn remove_op(store: &mut TimelineStore, intent_id: &str) -> Op {
    envelope(
        store.next_op_id(),
        SKELETON_ROOM,
        "0.1.0",
        Operation::RemoveEffectIntent(RemoveEffectIntentOp {
            intent_id: intent_id.to_string(),
        }),
    )
}

/// 写入一条意图：进状态、进指纹、留一条可见的账。
#[test]
fn writing_an_intent_lands_in_the_state_and_the_fingerprint() {
    let mut store = skeleton_timeline("alice");
    let before = store.state_fingerprint();
    let op = set_op(&mut store, intent("i1", "卡点转场", 1_000_000, 0));
    let outcome = store.apply(&op);
    assert_eq!(outcome.status, OpStatus::Applied);
    assert!(!outcome.repairs.is_empty(), "写入必须留一条可见记录（P6）");
    let stored = store
        .timeline
        .effect_intents
        .get("i1")
        .expect("意图必须进状态");
    assert_eq!(stored.kind, "卡点转场");
    assert!(stored.is_moment(), "跨度 0 = 一个时刻");
    assert_eq!(stored.end().map(Rational::to_micros_floor), Some(1_000_000));
    assert!(
        store.state_fingerprint().contains("E|i1|卡点转场"),
        "意图必须进指纹（否则两端结构不同却判收敛）"
    );
    assert_ne!(before, store.state_fingerprint());

    // 重复投递同一条 op：幂等（状态不变）。
    let again = store.apply(&op);
    assert_eq!(again.status, OpStatus::Duplicate);
    assert_eq!(store.timeline.effect_intents.len(), 1);
}

/// **LWW**：更新的写入赢，输的那次**必须可见**（不能"改了没反应"）。
#[test]
fn the_newer_write_wins_and_the_loser_is_visible() {
    let mut store = skeleton_timeline("alice");
    let op_a = set_op(&mut store, intent("i1", "片头模板", 0, 1_000_000));
    let _ = store.apply(&op_a);
    // 后写（更大时钟）：赢。
    let op_b = set_op(&mut store, intent("i1", "卡点转场", 500_000, 0));
    let winner = store.apply(&op_b);
    assert_eq!(winner.status, OpStatus::Applied);
    assert_eq!(
        store
            .timeline
            .effect_intents
            .get("i1")
            .map(|i| i.kind.clone()),
        Some("卡点转场".to_string())
    );

    // 迟到的一条**更旧**的写入（时钟比已生效的小）：必须被挡住，而且**可见**。
    let stale_clock = draftlink_model::LogicalClock::new(0, "bob", 1);
    let stale = envelope(
        draftlink_model::OpId::new(stale_clock),
        SKELETON_ROOM,
        "0.1.0",
        Operation::SetEffectIntent(Box::new(SetEffectIntentOp {
            intent: intent("i1", "旧的写法", 0, 2_000_000),
        })),
    );
    let loser = store.apply(&stale);
    assert_eq!(loser.status, OpStatus::Duplicate, "旧写入不许覆盖新写入");
    assert!(
        !loser.repairs.is_empty(),
        "被更新的写入挡下来这件事必须可见（G-55 那一族）"
    );
    assert_eq!(
        store
            .timeline
            .effect_intents
            .get("i1")
            .map(|i| i.kind.clone()),
        Some("卡点转场".to_string()),
        "状态必须还是赢的那一份"
    );
}

/// **删除留下墓碑**：它必须进状态与指纹，否则"删过"与"没存在过"将来结果不同。
#[test]
fn removing_an_intent_leaves_a_tombstone_in_the_fingerprint() {
    let mut store = skeleton_timeline("alice");
    let op_set = set_op(&mut store, intent("i1", "贴纸跟随", 0, 0));
    let _ = store.apply(&op_set);
    let op_remove = remove_op(&mut store, "i1");
    let outcome = store.apply(&op_remove);
    assert_eq!(outcome.status, OpStatus::Applied);
    assert!(store.timeline.effect_intents.is_empty(), "活的意图没了");
    assert_eq!(
        store.timeline.effect_intent_tombstones.len(),
        1,
        "删除必须留下墓碑"
    );
    assert!(
        store.state_fingerprint().contains("X|i1|"),
        "墓碑必须在指纹里：{}",
        store.state_fingerprint()
    );
    // 删除本身也留可见记录。
    assert!(!outcome.repairs.is_empty());
}

/// **"删一条还没写的意图"不许暂缓**（第一版就是暂缓，被 P1 否掉）：
/// 它必须立即生效并留下墓碑 —— 于是"同一条 id 上谁赢"只由**时钟**决定，与到达顺序无关。
#[test]
fn removing_an_unwritten_intent_is_effective_not_deferred() {
    // 只有一条删除（目标从没写过）：必须生效、留墓碑、**不进暂缓队列**。
    let mut store = skeleton_timeline("alice");
    let remove = remove_op(&mut store, "i9"); // 时钟 (1, alice, 1)
    let outcome = store.apply(&remove);
    assert_eq!(
        outcome.status,
        OpStatus::Applied,
        "删一条还没写的意图必须立即生效（暂缓会让终态取决于到达顺序）"
    );
    assert!(store.timeline.effect_intents.is_empty());
    assert_eq!(
        store.timeline.effect_intent_tombstones.len(),
        1,
        "删除必须留下墓碑（否则更旧的写入会把它复活）"
    );
    assert!(!outcome.repairs.is_empty(), "删除也要留可见记录（P6）");

    // 随后一条**更晚**的写入：支配那次删除 ⇒ 意图活着，而且墓碑必须被清掉
    // （留着就会出现"活的意图 + 过期的墓碑"，而它的指纹取决于谁先到）。
    let write = set_op(&mut store, intent("i9", "卡点转场", 0, 0)); // 时钟 (2, alice, 2)
    let outcome = store.apply(&write);
    assert_eq!(outcome.status, OpStatus::Applied);
    assert!(store.timeline.effect_intents.contains_key("i9"));
    assert!(
        store.timeline.effect_intent_tombstones.is_empty(),
        "被更晚的写入支配之后，墓碑必须清掉"
    );

    // 对照：一条**更晚**的删除 ⇒ 意图没了 + 墓碑在。
    let mut other = skeleton_timeline("alice");
    let write = set_op(&mut other, intent("i9", "卡点转场", 0, 0));
    let _ = other.apply(&write);
    let remove = remove_op(&mut other, "i9");
    let _ = other.apply(&remove);
    assert!(other.timeline.effect_intents.is_empty());
    assert_eq!(other.timeline.effect_intent_tombstones.len(), 1);
}

/// **同一条 id 的两种到达顺序必须得到同一个指纹**（把 P1 的最小反例固化成 L1）。
#[test]
fn two_arrival_orders_of_set_and_remove_agree() {
    let build = |remove_first: bool| -> TimelineStore {
        let mut store = skeleton_timeline("alice");
        // 固定时钟：写 = (2, alice, 2)，删 = (1, alice, 1) —— 与到达顺序无关。
        let write = envelope(
            draftlink_model::OpId::new(draftlink_model::LogicalClock::new(2, "alice", 2)),
            SKELETON_ROOM,
            "0.1.0",
            Operation::SetEffectIntent(Box::new(SetEffectIntentOp {
                intent: intent("i1", "卡点转场", 0, 0),
            })),
        );
        let remove = envelope(
            draftlink_model::OpId::new(draftlink_model::LogicalClock::new(1, "alice", 1)),
            SKELETON_ROOM,
            "0.1.0",
            Operation::RemoveEffectIntent(RemoveEffectIntentOp {
                intent_id: "i1".to_string(),
            }),
        );
        let ops = if remove_first {
            vec![remove, write]
        } else {
            vec![write, remove]
        };
        for op in &ops {
            let _ = store.apply(op);
        }
        let _ = store.drain_deferred();
        store
    };
    let first = build(true);
    let second = build(false);
    assert_eq!(
        first.state_fingerprint(),
        second.state_fingerprint(),
        "同一组 op 的两种到达顺序必须收敛（写更晚 ⇒ 意图活着，且墓碑被清掉）"
    );
    assert!(first.timeline.effect_intents.contains_key("i1"));
    assert!(first.timeline.effect_intent_tombstones.is_empty());
}

/// 空的 id / 空的种类都是**终局拒绝**：不许替用户猜一个种类。
#[test]
fn empty_identity_or_kind_is_refused_not_guessed() {
    let mut store = skeleton_timeline("alice");
    let before = store.state_fingerprint();

    let no_id = set_op(&mut store, intent("   ", "卡点转场", 0, 0));
    let outcome = store.apply(&no_id);
    assert_eq!(outcome.status, OpStatus::Refused, "没有 id 的意图写不进去");
    assert!(!outcome.repairs.is_empty());

    let no_kind = set_op(&mut store, intent("i1", "  ", 0, 0));
    let outcome = store.apply(&no_kind);
    assert_eq!(outcome.status, OpStatus::Refused, "没有种类的意图写不进去");
    assert!(
        outcome
            .repairs
            .iter()
            .any(|notice| notice.message.contains("替它猜一个种类")),
        "拒绝理由必须说清「不猜种类」：{:?}",
        outcome.repairs
    );

    let no_id_remove = remove_op(&mut store, "");
    assert_eq!(store.apply(&no_id_remove).status, OpStatus::Refused);
    assert_eq!(before, store.state_fingerprint(), "被拒的 op 不许改变状态");
}

/// 负位置 / 负时长：**夹到 0 并可见**（不是拒绝，也不是静默）。
#[test]
fn negative_time_is_clamped_with_a_visible_notice() {
    let mut store = skeleton_timeline("alice");
    let mut bad = intent("i1", "卡点转场", 0, 0);
    bad.at = Rational::micros(-5_000);
    bad.duration = Rational::micros(-1_000);
    let op = set_op(&mut store, bad);
    let outcome = store.apply(&op);
    assert_eq!(outcome.status, OpStatus::Applied);
    let stored = store.timeline.effect_intents.get("i1").expect("进状态");
    assert_eq!(stored.at.to_micros_floor(), 0);
    assert_eq!(stored.duration.to_micros_floor(), 0);
    assert!(
        outcome
            .repairs
            .iter()
            .filter(|notice| notice.message.contains("负"))
            .count()
            >= 2,
        "两次夹取都要有可见记录：{:?}",
        outcome.repairs
    );
}

/// 未知种类**原样保留**：这一条是本次契约变更的核心纪律（开放集合）。
#[test]
fn an_unknown_kind_is_kept_verbatim() {
    let mut store = skeleton_timeline("alice");
    let op = set_op(&mut store, intent("i1", "某个 2088 年才有的新效果", 0, 0));
    let outcome = store.apply(&op);
    assert_eq!(outcome.status, OpStatus::Applied);
    assert_eq!(
        store
            .timeline
            .effect_intents
            .get("i1")
            .map(|i| i.kind.clone()),
        Some("某个 2088 年才有的新效果".to_string()),
        "未知种类必须原样保存（不许报错、不许改写、不许取默认值）"
    );
}
