//! **共享播放的"时序"判据**（WS3-05：播放头广播、±2 帧容差）。
//!
//! L1 钉住三档边界，L2 用属性证明"任意落后量都不抖"，这一层补的是**真实会话的形状**：
//! presence 以 **20 fps 搭车**送达（`CHG-2026-002`），因此我拿到的是对方**最多 50 ms 之前**的位置；
//! 中间还有乱序到达（一条迟到的观测）与一次**对方主动回跳**（拖动进度条）。
//!
//! # 模型（判据的期望值就是从这个模型手推出来的）
//!
//! 设对方的真实播放头为 `L(t)`、我的真实播放头为 `F(t)`，在途延迟 `d = 3 帧 = 50 ms`
//!（20 fps presence 的最坏情况）。我在 `t` 时刻收到的报送值是 `L(t - d)`，因此**观测到的漂移**是
//! `L(t-d) - F(t)`：
//!
//! | 情形 | 观测漂移 | 期望动作 |
//! |---|---|---|
//! | 我完全同步（`F = L`） | `-d` = 3 帧 | **不纠正**（在途模糊带；补上去反而更抖） |
//! | 我跳到了报送位置上（`F = L - d`） | `0` | **不纠正**（理想带） |
//! | 对方回跳 1 秒 | ≈ 950 ms | **跳一次** |
//!
//! 也就是说：**"不追到 0"是取舍而不是缺陷** —— 只有拿得到"对方此刻在哪"（而不是 50 ms 之前）
//! 才谈得上把误差压到 2 帧以内，而那需要调速追赶或更频繁的通道（都没做，见 G-74 ③）。

use draftlink_model::{
    frame_duration, LogicalClock, ObserveOutcome, PlayheadAction, PlayheadObservation, Rational,
    SeekReason, SharedPlayhead,
};

fn rate() -> Rational {
    Rational::frames_per_second(60, 1).unwrap_or(Rational::micros(16_667))
}

fn frame() -> Rational {
    frame_duration(rate()).unwrap_or(Rational::micros(1))
}

/// `n` 帧的时长（精确有理数：一帧是 1e6/60 微秒，不是整数）。
fn frames(count: i64) -> Rational {
    frame()
        .checked_mul(Rational::micros(count))
        .unwrap_or(Rational::ZERO)
}

fn us(micros: i64) -> Rational {
    Rational::micros(micros)
}

fn observation(playhead: Rational, lamport: u64) -> PlayheadObservation {
    PlayheadObservation {
        actor: "alice".to_string(),
        playhead,
        at: LogicalClock::new(lamport, "alice", lamport),
    }
}

/// **一段真实的共享看片会话**：稳定跟随时不抖；对方回跳时跟一次；迟到的观测不许让我倒退。
#[test]
fn a_shared_viewing_session_follows_a_jump_without_jittering() {
    let mut follow = SharedPlayhead::new();
    assert!(follow.follow("alice"));
    // 在途延迟：20 fps presence 的最坏情况（一个周期）。
    let transit = frames(3);

    let mut lamport = 0u64;
    let mut seeks = 0u64;
    let mut seek_targets: Vec<Rational> = Vec::new();
    let mut local = Rational::ZERO; // 我的**真实**播放头
    let mut leader = Rational::ZERO; // 对方的**真实**播放头

    // ---------- 阶段 A：双方都在播、而且**完全同步**（我落后只是"信息旧"，不是"我慢"）----------
    //
    // 期望：**一次都不跳**。观测到的漂移恒为 -3 帧（在途模糊带）。
    for _tick in 0..20i64 {
        lamport += 1;
        leader = leader.checked_add(us(50_000)).unwrap_or(leader);
        local = local.checked_add(us(50_000)).unwrap_or(local); // 同一段时间，我也前进 50 ms
        let reported = leader.checked_sub(transit).unwrap_or(Rational::ZERO);
        assert_eq!(
            follow.observe(observation(reported, lamport)),
            ObserveOutcome::Accepted
        );
        if let PlayheadAction::Seek { to, .. } = follow.decide(local, rate()) {
            seeks += 1;
            seek_targets.push(to);
        }
    }
    assert_eq!(
        seeks, 0,
        "稳定跟随时**一次都不许跳**（观测漂移只有 -3 帧，落在在途模糊带）—— 跳了就是用户看到的抖动"
    );
    let stats = follow.stats();
    assert_eq!(stats.holds_ambiguous_band, 20, "{stats:?}");

    // ---------- 阶段 B：一条**迟到**的观测到达（300 ms 前的旧位置）----------
    //
    // 期望：被**拒绝**（逻辑时钟更小），我的最新位置不变，也**不会**因此往后跳。
    let before = follow.latest().map(|o| o.playhead);
    let outcome = follow.observe(observation(us(100_000), lamport));
    assert_eq!(
        outcome,
        ObserveOutcome::RejectedStale,
        "搭车通道必然乱序：迟到的旧位置必须被拒"
    );
    assert_eq!(
        follow.latest().map(|o| o.playhead),
        before,
        "旧观测不许改变最新位置"
    );
    assert_eq!(follow.stats().rejected_stale, 1);

    // ---------- 阶段 C：对方**回跳**（拖动进度条到 0.2 s）----------
    //
    // 期望：观测漂移 ≈ -950 ms ⇒ 立刻跳一次，目标是对方报的那个位置。
    lamport += 1;
    leader = us(200_000);
    let reported = leader.checked_sub(transit).unwrap_or(Rational::ZERO);
    assert_eq!(
        follow.observe(observation(reported, lamport)),
        ObserveOutcome::Accepted
    );
    let action = follow.decide(us(1_100_000), rate());
    let PlayheadAction::Seek { to, reason, .. } = action else {
        unreachable!("对方回跳必须跟：{action:?}")
    };
    assert_eq!(reason, SeekReason::Jump, "这种量级只可能是对方跳了");
    assert_eq!(to, reported);
    local = reported;
    seeks += 1;
    seek_targets.push(to);

    // ---------- 阶段 D：跟上去之后继续播放 ----------
    //
    // 期望：跳到报送位置之后，观测漂移回到 0（理想带）⇒ **不再跳**。
    for _tick in 0..20i64 {
        lamport += 1;
        leader = leader.checked_add(us(50_000)).unwrap_or(leader);
        local = local.checked_add(us(50_000)).unwrap_or(local);
        let reported = leader.checked_sub(transit).unwrap_or(Rational::ZERO);
        assert_eq!(
            follow.observe(observation(reported, lamport)),
            ObserveOutcome::Accepted
        );
        if let PlayheadAction::Seek { to, .. } = follow.decide(local, rate()) {
            seeks += 1;
            seek_targets.push(to);
        }
    }
    assert_eq!(
        seeks, 1,
        "整场会话只该跳一次（对方回跳那次）：实际跳到 {seek_targets:?}"
    );

    // 最终观测漂移必须落在容差内（阶段 D 里我从"落后 50 ms"变成"完全对齐报送值"）。
    let latest = follow
        .latest()
        .map(|o| o.playhead)
        .unwrap_or(Rational::ZERO);
    let drift = latest.checked_sub(local).unwrap_or(Rational::ZERO);
    let magnitude = if drift < Rational::ZERO {
        Rational::ZERO.checked_sub(drift).unwrap_or(Rational::ZERO)
    } else {
        drift
    };
    let tolerance = frames(SharedPlayhead::DEFAULT_TOLERANCE_FRAMES);
    assert!(
        magnitude <= tolerance,
        "最终漂移 {:?} 必须在容差 {:?} 内（跳过一次之后就该对齐）",
        magnitude,
        tolerance
    );
    let stats = follow.stats();
    println!(
        "实况：一条 40 帧的会话 · 采纳 {} · 拒绝迟到 {} · 不纠正（理想 {} / 在途 {} / 陈旧 {}）· 跳 {}",
        stats.accepted,
        stats.rejected_stale,
        stats.holds_in_tolerance,
        stats.holds_ambiguous_band,
        stats.holds_stale_signal,
        stats.seeks
    );
    // 会计等式：每次决策要么 Seek，要么是 Hold 的三档之一。
    assert_eq!(
        stats.holds,
        stats.holds_in_tolerance + stats.holds_ambiguous_band + stats.holds_stale_signal
    );
    assert_eq!(stats.seeks, 1);
}

/// **对方暂停**（位置连续多次不推进）时的行为 —— **这条判据记录的是当前的边界**，不是理想行为。
///
/// 策略只能看到"位置"，看不到"在播/暂停"（协议里没有这个位）。因此对方暂停时，
/// 我继续前进 ⇒ 漂移反向增大 ⇒ 超过 200 ms 后我会**跳回去**（周期性）。
/// 这是**已知取舍**：正确解法是契约带上 `playing` 位、或在 UI 层把跟随做成显式模式
///（"跟随暂停"），两条都**没做**（登记 G-74 ③）。判据把它**量出来**，而不是假装不存在。
#[test]
fn a_paused_leader_pulls_the_follower_back_periodically_and_that_is_a_recorded_boundary() {
    let mut follow = SharedPlayhead::new();
    assert!(follow.follow("alice"));
    // 对方停在 1 秒处，但仍在按 20fps 报位置（位置不变、逻辑时钟在涨）。
    let paused_at = us(1_000_000);
    let mut local = paused_at;
    let mut pulls = 0u64;
    let mut lamport = 0u64;
    // 1 秒的暂停：20 条观测，每条之间我前进 3 帧（50 ms）。
    for _tick in 0..20u64 {
        lamport += 1;
        assert_eq!(
            follow.observe(observation(paused_at, lamport)),
            ObserveOutcome::Accepted
        );
        for _ in 0..3 {
            local = local.checked_add(frame()).unwrap_or(local);
            if let PlayheadAction::Seek { to, .. } = follow.decide(local, rate()) {
                pulls += 1;
                local = to; // 跳回对方停住的位置
            }
        }
    }
    println!("实况：对方暂停 1 秒 → 我被拉回 {pulls} 次");
    assert!(
        pulls >= 1,
        "对方暂停 + 我继续播 ⇒ 一定会越过 200 ms 并被拉回（这就是要登记的边界）"
    );
    assert!(
        pulls <= 6,
        "但也不该是每帧都在跳（跳回后要重新播放一会儿才会再次超界）：实测 {pulls}"
    );
}
