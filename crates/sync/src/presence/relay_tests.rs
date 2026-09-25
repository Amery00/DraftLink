//! `PresenceRelay` 的 L1 判据（CHG-2026-002）：**扇出语义、只取最后一条、幂等、
//! 有界与可见淘汰、以及"不含自己"**。
//!
//! # 这组判据守的是什么
//!
//! 服务端扇出表是 presence 从"进程内能跑"变成"跨进程能用"时新增的唯一状态。
//! 它一旦错，表现全是**界面层**的现象（别人光标不动、多了个自己的影子、
//! 某个人的光标从此消失），因此必须在数据结构这一层钉死：
//!
//! 1. **只回别人的**：回传请求者自己的位置会让界面上多一个跟着自己动的影子，
//!    而且它掩盖了"服务端把谁当成谁"这种更严重的混乱；
//! 2. **重复返回最新帧是合法的**（没有水位线），因此判据要证明"同一输入重复调用
//!    得到同样的结果"，而不是"每次都必须有新东西";
//! 3. **必须有界**：actor 是客户端自报的（本阶段无认证），没有上界就是
//!    "连接即内存增长"的入口；淘汰还必须**确定**且**可见**。

// 本模块按**位置**读扇出结果（"第几条"就是契约里的顺序语义），因此无法避免下标；
// 越界在这里正是我们想要的失败（说明顺序错了）。放行范围仅限本测试模块 ——
// 与 `net/tests.rs` 同一策略。
#![allow(clippy::indexing_slicing)]

use draftlink_model::Rational;

use crate::message::{Cursor, PresenceFrame};
use crate::presence::{PresenceRelay, MAX_RELAY_ACTORS};

/// 造一帧（与 `presence/tests.rs` 的 `cursor` 同风格，但这里要说清"哪一帧"）。
fn frame(actor: &str, playhead_micros: i64, at_ms: u64) -> PresenceFrame {
    PresenceFrame {
        room_id: "room-1".to_string(),
        cursor: Cursor {
            actor: actor.to_string(),
            focus_track_kind: None,
            focus_track_id: None,
            playhead: Rational::micros(playhead_micros),
            at: None,
        },
        sent_at_unix_ms: at_ms,
    }
}

/// **一次发布取回的是别人的最新位置，且绝不含自己。**
#[test]
fn relay_fans_out_everyone_else_and_never_the_sender() {
    let mut relay = PresenceRelay::new();

    // alice 先发：房间里还没有别人 ⇒ 回空。
    let seen = relay.update("alice", &[frame("alice", 1_000, 0)]);
    assert!(seen.is_empty(), "第一个发布者不该收到任何人的光标");

    // bob 发：他应当看到 alice，**且看不到自己**。
    let seen = relay.update("bob", &[frame("bob", 2_000, 10)]);
    assert_eq!(seen.len(), 1, "bob 应当恰好看到 1 个人的光标（alice）");
    assert_eq!(seen[0].cursor.actor, "alice");
    assert!(
        seen.iter().all(|f| f.cursor.actor != "bob"),
        "**回传自己**会让界面上多一个跟着自己动的影子"
    );

    // alice 再发：她应当看到 bob。
    let seen = relay.update("alice", &[frame("alice", 1_500, 20)]);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].cursor.actor, "bob");

    // 三个人的时候，扇出顺序按 actor 升序（确定性 —— 否则判据会时红时绿）。
    let _ = relay.update("carol", &[frame("carol", 3_000, 30)]);
    let seen = relay.update("alice", &[frame("alice", 1_600, 40)]);
    let actors: Vec<&str> = seen.iter().map(|f| f.cursor.actor.as_str()).collect();
    assert_eq!(actors, vec!["bob", "carol"], "扇出必须按 actor 升序");
}

/// **一次请求里给多个位置 ⇒ 只取最后一条**（中间那些已经过时了）。
#[test]
fn relay_keeps_only_the_last_frame_of_a_request() {
    let mut relay = PresenceRelay::new();
    let _ = relay.update(
        "alice",
        &[
            frame("alice", 1_000, 0),
            frame("alice", 2_000, 10),
            frame("alice", 3_000, 20),
        ],
    );
    let latest = relay
        .latest_frame("alice")
        .unwrap_or_else(|| unreachable!("alice 必须登记在案"));
    assert_eq!(
        latest.cursor.playhead,
        Rational::micros(3_000),
        "只取最后一条：中间的位置已经过时，留着它们只会在下一次派发时把旧光标发出去"
    );
    assert_eq!(relay.len(), 1, "同一个 actor 只占一个位置");
}

/// **重复调用得到同样的结果**（契约允许重复返回同一条最新帧）。
#[test]
fn relay_is_idempotent_so_repeat_delivery_is_legal() {
    let mut relay = PresenceRelay::new();
    let _ = relay.update("alice", &[frame("alice", 1_000, 0)]);

    let first = relay.update("bob", &[frame("bob", 2_000, 10)]);
    let second = relay.update("bob", &[frame("bob", 2_000, 10)]);
    assert_eq!(
        first, second,
        "同一条最新帧重复返回是**合法且常见**的（服务端不设水位线）—— \
         消费者必须按 actor 取最新，而不是把它当事件流"
    );
    assert_eq!(relay.len(), 2, "重复发布不该让表变大");
}

/// **空 `frames` = 只收不发**（只读观察者不必伪造一个光标）。
#[test]
fn relay_allows_polling_without_publishing() {
    let mut relay = PresenceRelay::new();
    let _ = relay.update("alice", &[frame("alice", 1_000, 0)]);

    let seen = relay.update("observer", &[]);
    assert_eq!(seen.len(), 1, "观察者应当收到 alice 的光标");
    assert_eq!(seen[0].cursor.actor, "alice");
    assert!(
        relay.latest_frame("observer").is_none(),
        "只收不发的请求**不得**在表里留下一个空位置 —— 否则表会被只会看的人撑大"
    );
    assert_eq!(relay.len(), 1);
}

/// **表满时淘汰"最久没更新"的那个，且淘汰可见。**
///
/// 这一条同时钉住两件事：**有界**（否则 actor 自报 ⇒ 内存无界增长）
/// 与**确定**（按本表自增序号，不依赖任何时钟 —— 客户端墙钟不可比）。
#[test]
fn relay_evicts_the_least_recently_updated_and_says_so() {
    let mut relay = PresenceRelay::new();
    for i in 0..MAX_RELAY_ACTORS {
        let actor = format!("actor-{i:03}");
        let _ = relay.update(&actor, &[frame(&actor, i as i64, i as u64)]);
    }
    assert_eq!(relay.len(), MAX_RELAY_ACTORS, "刚好装满");
    assert_eq!(relay.evicted_count(), 0, "还没满就不该淘汰任何人");

    // 再进来一个新的 ⇒ 必须挤掉 `actor-000`（它最久没被更新）。
    let newcomer = "z-newcomer".to_string();
    let _ = relay.update(&newcomer, &[frame(&newcomer, 9_999, 9_999)]);

    assert_eq!(
        relay.len(),
        MAX_RELAY_ACTORS,
        "表必须有上界：actor 是客户端自报的，没有上界就是内存增长入口"
    );
    assert_eq!(relay.evicted_count(), 1, "淘汰必须**可见**（不静默）");
    assert!(
        relay.latest_frame("actor-000").is_none(),
        "淘汰的必须是**最久没更新**的那个（actor-000）"
    );
    assert!(relay.latest_frame("actor-001").is_some(), "只淘汰一个");
    assert!(relay.latest_frame(&newcomer).is_some(), "新来的必须在表里");

    // 把演员顺序反过来，淘汰的仍然应当是"最久没更新"的那一个 ——
    // 这条排除"其实是按字典序淘汰"的假象（两种规则在第一个断言里恰好一致）。
    let mut relay = PresenceRelay::new();
    for i in (0..MAX_RELAY_ACTORS).rev() {
        let actor = format!("actor-{i:03}");
        let _ = relay.update(&actor, &[frame(&actor, i as i64, i as u64)]);
    }
    // 此刻 `actor-000` 是**最后**被更新的（因为倒着插入）⇒ 它不该被淘汰。
    let _ = relay.update("z-newcomer", &[frame("z-newcomer", 9_999, 9_999)]);
    assert!(
        relay.latest_frame("actor-000").is_some(),
        "淘汰规则是「最久没更新」，不是「名字最小」"
    );
    assert!(
        relay.latest_frame("actor-063").is_none(),
        "最先被更新的 actor-063 才是该走的那个"
    );
}

/// **更新一个已存在的 actor 不触发淘汰**（表没变大，凭什么挤掉别人）。
#[test]
fn relay_updating_an_existing_actor_does_not_evict() {
    let mut relay = PresenceRelay::new();
    for i in 0..MAX_RELAY_ACTORS {
        let actor = format!("actor-{i:03}");
        let _ = relay.update(&actor, &[frame(&actor, i as i64, i as u64)]);
    }
    // 反复更新第一个人：它不再是"最久没更新"的那个，但表也不该变小。
    for tick in 0..5 {
        let _ = relay.update("actor-000", &[frame("actor-000", 42, tick)]);
    }
    assert_eq!(relay.len(), MAX_RELAY_ACTORS);
    assert_eq!(
        relay.evicted_count(),
        0,
        "更新已在表里的 actor 不该挤掉任何人 —— 否则活跃用户的更新会互相踩"
    );
    // 而且它现在**不是**最久没更新的（刚更新过）⇒ 下一个新人该挤掉 actor-001。
    let _ = relay.update("z-newcomer", &[frame("z-newcomer", 1, 1)]);
    assert!(relay.latest_frame("actor-000").is_some());
    assert!(
        relay.latest_frame("actor-001").is_none(),
        "刚更新过的人不该被淘汰"
    );
}

/// **离开会清掉光标，重复离开幂等**（防"幽灵光标"）。
#[test]
fn relay_leave_removes_the_cursor_and_is_idempotent() {
    let mut relay = PresenceRelay::new();
    let _ = relay.update("alice", &[frame("alice", 1_000, 0)]);
    let _ = relay.update("bob", &[frame("bob", 2_000, 0)]);
    assert_eq!(relay.len(), 2);

    assert!(relay.leave("alice"));
    assert!(!relay.leave("alice"), "重复离开是幂等的");
    assert!(
        relay.latest_frame("alice").is_none(),
        "离开却留着位置 = 幽灵光标（那个人已经走了，光标还停在原地）"
    );
    // 离开之后再回来：必须能重新登记（而且不再被认为是"最久没更新"的）。
    let _ = relay.update("alice", &[frame("alice", 3_000, 30)]);
    assert_eq!(
        relay.latest_frame("alice").map(|f| f.sent_at_unix_ms),
        Some(30)
    );
}

/// **`remember`（客户端侧视图）按帧内的 actor 登记，并共用同一个上界。**
#[test]
fn remember_uses_the_frame_actor_and_respects_the_same_cap() {
    let mut view = PresenceRelay::new();
    view.remember(frame("alice", 1_000, 0));
    view.remember(frame("alice", 2_000, 10));
    assert_eq!(view.len(), 1, "同一个 actor 只占一格（收到新的就覆盖）");
    assert_eq!(
        view.latest_frame("alice").map(|f| f.cursor.playhead),
        Some(Rational::micros(2_000)),
        "覆盖而不是追加：追加会让「别人的光标」随时间无界增长"
    );

    for i in 0..(MAX_RELAY_ACTORS + 5) {
        let actor = format!("seen-{i:03}");
        view.remember(frame(&actor, i as i64, i as u64));
    }
    assert_eq!(view.len(), MAX_RELAY_ACTORS, "客户端视图也不能无界");
    assert!(view.evicted_count() >= 5, "淘汰可见");
}
