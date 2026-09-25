//! `presence` 的 L1 判据：**预算（20fps）、合并、按人独立、以及"不碰 op 通路"**。
//!
//! # 这组判据守的是什么
//!
//! presence 允许丢帧，所以"丢了"本身不是缺陷。真正要守的是三件事：
//!
//! 1. **降帧而不是丢状态**：被预算丢掉的只是"过时的位置"，**最新**位置必须留下，
//!    并在下一次允许广播时带出去（否则用户的光标会永久停在旧位置）；
//! 2. **预算是按人独立的**：别人加入不该让我的光标变卡（一个参与者不该被别人的
//!    数量影响）；
//! 3. **presence 绝不碰 op 通路**：它对会话、房间、审计流必须**零影响** ——
//!    这是 WS2-03 里"presence 不影响正确性"的可判定形态。
//!
//! 时钟是**注入**的（`now_ms` 是参数），因此整组判据是确定的、不需要 sleep。

use draftlink_model::{Rational, TrackKind};

use crate::message::Cursor;
use crate::presence::{PresenceBudget, PresenceChannel, PublishOutcome};

/// 造一个光标。
fn cursor(actor: &str, playhead_micros: i64) -> Cursor {
    Cursor {
        actor: actor.to_string(),
        focus_track_kind: Some(TrackKind::Sequence),
        focus_track_id: Some("track-video-1".to_string()),
        playhead: Rational::micros(playhead_micros),
        at: None,
    }
}

/// **20fps 预算的判定是纯函数，且边界取闭区间。**
#[test]
fn budget_is_a_pure_function_with_an_inclusive_boundary() {
    let twenty = PresenceBudget::fps(20);
    assert_eq!(twenty.min_interval_ms, 50, "20fps ⇒ 每 50ms 一帧");
    assert!(
        twenty.allows(None),
        "**第一次必须允许**：否则用户的光标要等一个预算周期才出现"
    );
    assert!(!twenty.allows(Some(0)));
    assert!(!twenty.allows(Some(49)), "49ms < 50ms ⇒ 还不该发");
    assert!(
        twenty.allows(Some(50)),
        "50ms 正好是 20fps 的一帧 ⇒ 必须允许（边界闭区间）"
    );
    assert!(twenty.allows(Some(1_000)));

    // 取整方向：宁可略快也不要略慢（略慢会让快动作下的光标明显拖尾）。
    assert_eq!(PresenceBudget::fps(30).min_interval_ms, 33);
    assert!(
        PresenceBudget::fps(30).min_interval_ms < 1000 / 30 + 1,
        "30fps 的间隔不得因为取整而变大"
    );
    // 0 与非法值都不能变成"永久禁用"（那会让光标彻底不动）。
    assert_eq!(PresenceBudget::fps(0).min_interval_ms, 1_000);
    assert!(PresenceBudget::unlimited().allows(Some(0)));
    // 默认值就是 20fps（WS2-03 的预算）。
    assert_eq!(PresenceBudget::default(), twenty);
}

/// **预算内丢弃，但保留最新位置** —— 降帧，不是丢状态。
#[test]
fn dropped_frames_still_update_the_newest_position() {
    let mut channel = PresenceChannel::new(PresenceBudget::fps(20));

    // t=0：第一次，必须发出去。
    let first = channel.publish(cursor("alice", 1_000), "room-1", 0);
    assert!(first.was_sent());
    assert_eq!(channel.published_count(), 1);

    // t=10 / t=30：都在 50ms 预算内 ⇒ 丢弃（**这不是错误**）。
    for (now, playhead) in [(10u64, 2_000i64), (30, 3_000)] {
        let outcome = channel.publish(cursor("alice", playhead), "room-1", now);
        assert!(
            !outcome.was_sent(),
            "t={now} 距上次广播不足 50ms ⇒ 必须被预算拦下"
        );
        assert!(outcome.dropped_after_ms().is_some());
    }
    assert_eq!(channel.dropped_count(), 2, "丢弃必须**可见**（§1.2）");

    // 但位置不能丢：最新位置是 t=30 那一次报的 3000。
    let latest = channel
        .latest_frame("alice")
        .unwrap_or_else(|| unreachable!("alice 必须在频道里"));
    assert_eq!(
        latest.cursor.playhead,
        Rational::micros(3_000),
        "被丢掉的帧只该丢「广播」这个动作，不该丢「位置」这个事实"
    );

    // t=50：预算到了，发出去 —— 而且带的是**最新**位置（合并，不是排队补发）。
    let resumed = channel.publish(cursor("alice", 4_000), "room-1", 50);
    let PublishOutcome::Sent(frame) = resumed else {
        unreachable!("t=50 距上次广播正好 50ms ⇒ 必须允许")
    };
    assert_eq!(frame.cursor.playhead, Rational::micros(4_000));
    assert_eq!(channel.published_count(), 2);
    assert_eq!(
        channel.dropped_count(),
        2,
        "丢弃计数是累计事实，不因恢复广播而清零"
    );
}

/// **预算是按 actor 独立的**：别人加入不该让我变慢。
#[test]
fn the_budget_is_per_actor_not_shared() {
    let mut channel = PresenceChannel::new(PresenceBudget::fps(20));
    // 同一时刻三个人各自的第一帧：都必须发出去（共用预算的话只有第一个能发）。
    for actor in ["alice", "bob", "carol"] {
        assert!(
            channel.publish(cursor(actor, 0), "room-1", 0).was_sent(),
            "{actor} 的第一帧必须能发出去 —— 预算是按人算的"
        );
    }
    assert_eq!(channel.published_count(), 3);
    assert_eq!(channel.dropped_count(), 0);
    assert_eq!(
        channel.subscribers(),
        vec!["alice".to_string(), "bob".to_string(), "carol".to_string()]
    );

    // 各自的第二次（同一时刻）都被各自的历史拦下 —— 证明三条历史是分开的。
    for actor in ["alice", "bob", "carol"] {
        assert!(!channel.publish(cursor(actor, 1), "room-1", 10).was_sent());
    }
    assert_eq!(channel.dropped_count(), 3);
}

/// **presence 绝不碰 op 通路**：发一百帧光标，会话与房间**分毫未动**。
///
/// 这条是 WS2-03"presence 不影响正确性"的可判定形态。它的强度来自**结构**：
/// `PresenceChannel` 不持有任何 `TimelineStore` / 房间 / 审计流的引用，
/// 因此"没碰"不是靠实现自觉，而是没有路径可走 —— 这条判据是那个结构的对外证据。
#[test]
fn presence_never_touches_the_op_path() {
    use crate::message::PushOpsRequest;
    use crate::room::ClientRoom;
    use crate::session::ClientSession;

    let mut room = ClientRoom::new("room-1", draftlink_model::Project::empty("p", "presence"));
    let mut alice = ClientSession::new(
        "room-1",
        "alice",
        draftlink_model::Project::empty("p", "presence"),
    );
    // 先做一次**真实编辑**，让会话与房间都有内容可比。
    let insert = alice
        .insert_clip(
            draftlink_model::Clip {
                clip_id: "c1".to_string(),
                track_id: "track-video-1".to_string(),
                asset_id: "sha256:c1".to_string(),
                source_in: Rational::ZERO,
                source_out: Rational::micros(1_000_000),
                anchor: draftlink_model::Anchor::tail(),
                order_clock: None,
                place_clock: None,
                start: Rational::ZERO,
                cut_clock: None,
                properties: Vec::new(),
                tombstone: None,
            },
            draftlink_model::Anchor::tail(),
            draftlink_model::DeletePolicy::Recycle,
        )
        .unwrap_or_else(|e| unreachable!("插入失败：{e}"));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![insert],
    });

    let audit_before = room.audit_len();
    let pending_before = alice.stats().pending;
    let have_before = alice.have();
    let fingerprint_before = alice.confirmed_fingerprint();

    // 一百帧光标（含被预算丢弃的）。
    let mut channel = PresenceChannel::new(PresenceBudget::fps(20));
    for tick in 0..100u64 {
        let _ = channel.publish(
            cursor("alice", i64::try_from(tick).unwrap_or(0) * 1_000),
            "room-1",
            tick,
        );
        let _ = channel.publish(cursor("bob", 0), "room-1", tick);
    }
    assert!(channel.published_count() > 0);
    assert!(
        channel.dropped_count() > 0,
        "一百帧挤在一百毫秒里 ⇒ 必然有帧被预算丢弃（否则这条判据没测到预算）"
    );

    assert_eq!(
        room.audit_len(),
        audit_before,
        "presence 帧不得进审计流 —— 审计流是**权威 op 历史**（§5.3 取证链路）"
    );
    assert_eq!(
        alice.stats().pending,
        pending_before,
        "presence 不得进待确认队列（它不是意图）"
    );
    assert_eq!(alice.have(), have_before, "presence 不得进已确认状态");
    assert_eq!(
        alice.confirmed_fingerprint(),
        fingerprint_before,
        "presence 不得改变状态指纹 —— 它不参与收敛判定"
    );
}

/// **预算永远不可能被突破**（对所有间隔 × 所有时间戳都成立）。
///
/// 这是本模块最该有的那条性质："20fps 预算"若是可以被某些输入模式绕过的，
/// 那它在真实使用里就一定会被绕过（用户拖动播放头时的采样点分布是我们控制不了的）。
///
/// 判据用**穷举**而不是随机：间隔 1..=50ms × 200 个连续时间戳全部走一遍。
/// 它同时钉住一条会计等式：**每一帧要么发出、要么被记为丢弃**，两者之和必须等于
/// 调用次数 —— 少了这条，"没发出去也没记账"的帧会从计数里漏掉（而那意味着
/// 调用方以为发了、订阅者什么也没收到）。
#[test]
fn published_frames_never_exceed_the_budget() {
    for interval in 1u64..=50 {
        let mut channel = PresenceChannel::new(PresenceBudget {
            min_interval_ms: interval,
        });
        let ticks = 200u64;
        for now in 0..ticks {
            let _ = channel.publish(
                cursor("alice", i64::try_from(now).unwrap_or(0)),
                "room-1",
                now,
            );
        }
        let published = channel.published_count();
        let dropped = channel.dropped_count();
        assert_eq!(
            published.saturating_add(dropped),
            ticks,
            "间隔 {interval}：每一帧要么发出要么被记为丢弃，二者之和必须等于调用次数"
        );
        // 时间跨度是 ticks-1 毫秒；帧数最多 floor((ticks-1)/interval) + 1（第一帧无条件）。
        let ceiling = (ticks - 1) / interval + 1;
        assert!(
            published <= ceiling,
            "间隔 {interval}：200 个连续时间戳里发出去 {published} 帧，超过了上界 {ceiling} \
             —— 预算被绕过了"
        );
        // 反过来也要成立：只要时间跨度够，就**应当**发满（否则预算是"过度节流"，
        // 光标会明显迟滞 —— 那同样是缺陷，只是方向相反）。
        assert_eq!(
            published, ceiling,
            "间隔 {interval}：本应恰好发满 {ceiling} 帧（过度节流会让光标迟滞）"
        );
    }
}

/// **离开会移除光标，且重复离开是幂等的**。
#[test]
fn leaving_removes_the_cursor_and_is_idempotent() {
    let mut channel = PresenceChannel::new(PresenceBudget::unlimited());
    let _ = channel.publish(cursor("alice", 0), "room-1", 0);
    let _ = channel.publish(cursor("bob", 0), "room-1", 0);
    assert_eq!(channel.subscribers().len(), 2);

    assert!(channel.leave("alice"), "第一次离开应当真的移除了它");
    assert!(!channel.leave("alice"), "重复离开是幂等的");
    assert!(channel.latest_frame("alice").is_none());
    assert_eq!(channel.subscribers(), vec!["bob".to_string()]);

    // 离开之后再回来：应当被当作**第一次**（预算历史也清掉），否则新会话的第一个
    // 光标会被上一次会话的残留历史拦下 —— 用户会觉得"我回来了但光标不动"。
    assert!(
        channel
            .publish(cursor("alice", 5_000), "room-1", 1)
            .was_sent(),
        "重新加入后的第一帧必须能发出去"
    );
}
