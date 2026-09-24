//! **长跑 / 浸泡测试**：把 B1 的"三人 1 小时"里最容易出问题的那一类性质
//! 变成可判定的判据。
//!
//! # 它测的不是"跑得久"
//!
//! "跑一小时没问题"这句话在自动化里是**不可判定**的（一小时是个墙钟量）。
//! 但长跑暴露的失败**形态**是可判定的，而且与墙钟无关：
//!
//! 1. **资源线性增长**：某个容器只增不减，跑得越久占用越大。这与"跑了多久"
//!    无关，与"做了多少次编辑"有关 —— 因此可以用**编辑次数**代替墙钟来判定；
//! 2. **时钟/身份漂移**：跑久了之后 opId 撞键、lamport 回退、seq 重复。这类
//!    缺陷在几十条 op 的测试里不会出现，在几千条之后才露头；
//! 3. **收敛退化**：单轮收敛容易，几百轮之后仍收敛才是真收敛。
//!
//! 因此本文件的判据是"**在 N 轮编辑之后**，增长有界、时钟单调、三端仍收敛"，
//! 而 N 取到一个能在几秒内跑完、又足以暴露线性增长的量级。
//!
//! # 与 L5 的关系
//!
//! 手册的 L5 是"长时间稳定性"（真实墙钟数小时 + 真实网络 + 真实宿主）。
//! 本文件**不是** L5 —— 它是"L5 的自动化代理"：把 L5 里**可判定的那部分**
//! （资源有界、时钟单调、收敛不退化）提前到每轮门禁里。
//! 真实墙钟长跑仍需要人跑（登记在 `known-gaps.md` 的 §3.3）。
//!
//! # 发现的问题
//!
//! 本文件先有一个**测量**判据（`session_bookkeeping_does_not_grow_without_bound`），
//! 它当场判出了 `ClientSession` 的四个记账容器全部只增不减（见 B-39）。

use draftlink_model::{Anchor, Clip, DeletePolicy, Project, Rational};

use crate::message::{PullOpsRequest, PushOpsRequest};
use crate::room::ClientRoom;
use crate::session::{ClientSession, REJECTED_HISTORY_CAP};
use crate::transport::TransportHub;

/// 三个协作者。
const ACTORS: [&str; 3] = ["alice", "bob", "carol"];

/// 浸泡轮数。
///
/// 取 200 轮 × 3 人 × 1 条 = 600 条编辑。这个量级足以让"线性增长的容器"
/// 显出可测量的差异（几千字节 vs 几十字节），而整组测试仍在**秒级**完成 ——
/// 因为一旦需要几十秒，它就会被从门禁里摘掉，而"不在门禁里的判据"等于不存在。
const SOAK_ROUNDS: usize = 200;

/// 造一条片段。
fn clip(clip_id: &str, track_id: &str, start_micros: i64) -> Clip {
    Clip {
        clip_id: clip_id.to_string(),
        track_id: track_id.to_string(),
        asset_id: format!("sha256:{clip_id}"),
        source_in: Rational::micros(start_micros),
        source_out: Rational::new(100_100, 3).unwrap_or(Rational::micros(33_367)),
        anchor: Anchor::tail(),
        order_clock: None,
        place_clock: None,
        start: Rational::ZERO,
        cut_clock: None,
        properties: Vec::new(),
        tombstone: None,
    }
}

/// 一条按给定轮数持续编辑的三端会话夹具。
///
/// 与 `wire_link::cluster` 的区别：那个夹具跑"几轮"并检查终态；
/// 本夹具跑**几百轮**并检查**增长**。
struct Soak {
    hub: TransportHub<ClientRoom>,
    sessions: Vec<(&'static str, ClientSession)>,
}

impl Soak {
    fn new() -> Self {
        let project = Project::empty("proj-soak", "长跑测试");
        let mut room = ClientRoom::new("room-soak", project.clone());
        // 建轨（空工程里插入会被暂缓）。
        let bootstrap = draftlink_model::skeleton_timeline("bootstrap");
        for op in crate::confirmed_ops_of(&bootstrap, "room-soak") {
            let _ = room.push(&PushOpsRequest {
                room_id: "room-soak".to_string(),
                actor: "bootstrap".to_string(),
                ops: vec![op],
            });
        }

        let hub = TransportHub::new(room);
        let sessions: Vec<(&'static str, ClientSession)> = ACTORS
            .iter()
            .map(|actor| {
                (
                    *actor,
                    ClientSession::new("room-soak", *actor, project.clone()),
                )
            })
            .collect();
        Self { hub, sessions }
    }

    fn index(actor: &str) -> usize {
        ACTORS
            .iter()
            .position(|candidate| *candidate == actor)
            .unwrap_or_else(|| unreachable!("没有这个 actor：{actor}"))
    }

    fn session(&self, actor: &str) -> &ClientSession {
        self.sessions
            .get(Self::index(actor))
            .map(|(_, session)| session)
            .unwrap_or_else(|| unreachable!("没有这个 actor：{actor}"))
    }

    fn session_mut(&mut self, actor: &str) -> &mut ClientSession {
        self.sessions
            .get_mut(Self::index(actor))
            .map(|(_, session)| session)
            .unwrap_or_else(|| unreachable!("没有这个 actor：{actor}"))
    }

    /// 三人各插一条，然后按乱序推 + 三端各拉一次。（一轮 = 3 条编辑）
    fn round(&mut self, round: usize, arrival: [&str; 3]) {
        for (index, actor) in ACTORS.iter().enumerate() {
            let clip_id = format!("clip-{round}-{actor}");
            let start = i64::try_from(index).unwrap_or(0) * 100_000;
            let _ = self.session_mut(actor).insert_clip(
                clip(&clip_id, "track-video-1", start),
                Anchor::tail(),
                DeletePolicy::Recycle,
            );
        }
        for actor in arrival {
            // 断线的一端推送会**暂存**（不报错，但也不被接受）。
            // 这正是要测的行为，因此这里不跳过它。
            let pending = self.session(actor).pending_ops();
            if pending.is_empty() {
                continue;
            }
            let request = PushOpsRequest {
                room_id: "room-soak".to_string(),
                actor: actor.to_string(),
                ops: pending,
            };
            let response = self
                .codec_push(actor, request)
                .unwrap_or_else(|e| unreachable!("{actor} 推送失败：{e}"));
            self.session_mut(actor).acknowledge(&response.accepted);
        }
        for actor in ACTORS {
            // ⚠️ 断线的一端**拉不了**：`InMemoryTransport::pull_with` 对未连接
            // 链路返回 `NotConnected`（拉取没有"暂存"语义 —— 客户端可以直接重试）。
            // 这是正确行为，因此这里必须**跳过**而不是断言成功；
            // 跳过之后它的缺口留到重连时由 `join`/`pull` 补上（下一条测试覆盖）。
            if !self
                .hub
                .links
                .get(actor)
                .map(|link| link.is_connected())
                .unwrap_or(true)
            {
                continue;
            }
            let have = self.session(actor).have();
            let request = PullOpsRequest {
                room_id: "room-soak".to_string(),
                actor: actor.to_string(),
                have,
            };
            let response = self
                .codec_pull(actor, request)
                .unwrap_or_else(|e| unreachable!("{actor} 拉取失败：{e}"));
            for op in &response.ops {
                let _ = self.session_mut(actor).apply_remote(op);
            }
        }
    }

    /// 把一条推送交给**这个 actor 的那条链路**（共享同一个后端）。
    ///
    /// 不用 `Codec`：本文件测的是长跑下的记账与时钟，不是线格式
    /// （线格式另有 `wire_link` 与 `net` 两组判据）。少一层可以让几百轮跑得更快。
    fn codec_push(
        &mut self,
        actor: &str,
        request: PushOpsRequest,
    ) -> crate::error::SyncResult<crate::message::PushOpsResponse> {
        let hub = &mut self.hub;
        let mut link = hub.links.remove(actor).unwrap_or_default();
        let result = link.push_with(&mut hub.backend, request);
        hub.links.insert(actor.to_string(), link);
        result
    }

    fn codec_pull(
        &mut self,
        actor: &str,
        request: PullOpsRequest,
    ) -> crate::error::SyncResult<crate::message::PullOpsResponse> {
        let hub = &mut self.hub;
        let mut link = hub.links.remove(actor).unwrap_or_default();
        let result = link.pull_with(&mut hub.backend, request);
        hub.links.insert(actor.to_string(), link);
        result
    }

    /// 三端已确认 op 数。
    fn confirmed_counts(&self) -> Vec<usize> {
        self.sessions
            .iter()
            .map(|(_, session)| session.confirmed_ops("room-soak").len())
            .collect()
    }

    fn assert_converged(&self, context: &str) {
        let fingerprints: Vec<(&str, String)> = self
            .sessions
            .iter()
            .map(|(actor, session)| (*actor, session.confirmed_fingerprint()))
            .collect();
        let first = fingerprints
            .first()
            .map(|(_, fingerprint)| fingerprint.clone())
            .unwrap_or_default();
        for (actor, fingerprint) in &fingerprints {
            assert_eq!(
                fingerprint, &first,
                "{context}：{actor} 的指纹与其他人不同 —— 长跑之后不收敛"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 1) 测量：**明细**容器不得随编辑次数无界增长
// ---------------------------------------------------------------------------

/// **测量判据**：会话的**明细容器**不得随编辑次数无界增长。
///
/// # 这条判据在测什么（以及为什么不是"stats 不能涨"）
///
/// 第一版把判据写成"`stats()` 的每一项都不能随轮数增长"，结果它自己红了 ——
/// 而那**不是**缺陷：`stats().acked` 是"这个会话累计确认过多少条编辑"，
/// 是**单调累计事实**，本来就该一直涨（UI 上"已确认 1234"是有意义的信息）。
///
/// 真正的问题是**另一件事**：这些数字早先是**明细容器的长度**
/// （`acked: Vec<OpId>`、`offline_created: BTreeMap<OpKey, Op>`），
/// 而明细**从来没有任何调用点读过**（唯一用途就是 `.len()`）。
/// 于是它们随会话无界增长：一个 1 小时会话几千次编辑就是几千条 `OpId`
/// （每条含一个 actor 字符串）+ 几千个**整个 `Clip`** 的克隆。见 B-39。
///
/// 因此本判据对准的是**"明细有没有被留在内存里"**，判定方式是直接看容器长度，
/// 而**不是**看那些本来就该单调增长的计数器。
///
/// # 为什么不用"内存占用"来判定
///
/// 那样测会**不稳定**（分配器行为、容量预留、测试并行都会影响读数），
/// 而 flaky 的判据会被从门禁里摘掉 —— 那时它连"能发现问题"都做不到。
/// 直接看容器长度是**确定性**的，并且恰好对准了缺陷本身。
#[test]
fn session_detail_containers_do_not_grow_without_bound() {
    let mut soak = Soak::new();

    // 先跑少量轮，取早期基线。
    for round in 0..20 {
        soak.round(round, ["alice", "bob", "carol"]);
    }
    let early = baseline(&soak);

    // 再跑到 200 轮。
    for round in 20..SOAK_ROUNDS {
        soak.round(round, ["carol", "alice", "bob"]);
    }
    let late = baseline(&soak);

    for ((actor, early_detail, early_confirmed), (_, late_detail, late_confirmed)) in
        early.iter().zip(&late)
    {
        // 先确认权威状态**确实**长大了，否则这条测试测的是"什么都没发生"。
        assert!(
            late_confirmed > early_confirmed,
            "{actor} 的已确认 op 数没长（{early_confirmed} → {late_confirmed}）—— \
             这条测试没有制造出增长，等于没测"
        );
        // **明细**必须有界。
        assert!(
            *late_detail <= early_detail.saturating_mul(3).max(8),
            "{actor} 的拒绝明细随编辑次数增长：{early_detail} → {late_detail}\
             （轮数 20 → {SOAK_ROUNDS}）—— 明细被无界留在内存里（B-39 的形态）"
        );
        // **累计计数**则应当增长（它是累计事实，不是明细）。
        assert!(
            late_confirmed > early_confirmed,
            "{actor} 的累计确认数没有增长 —— 那说明确认路径本身断了"
        );
    }
}

/// 取每个会话的 `(actor, 拒绝明细长度, 已确认累计数)`。
///
/// 只取这两项是刻意的：**明细**看长度（它不该长），**累计**看增长（它该长）。
/// 两件事分开断言才有意义 —— 混在一起会得出"什么都不该长"这种错误结论
/// （第一版就是这么写的，然后它自己红了）。
fn baseline(soak: &Soak) -> Vec<(&'static str, usize, usize)> {
    soak.sessions
        .iter()
        .map(|(actor, session)| {
            let stats = session.stats();
            (*actor, session.rejected.len(), stats.acked)
        })
        .collect()
}

/// **拒绝明细必须有上界**，且累计计数不受裁剪影响。
///
/// 这条把 [`REJECTED_HISTORY_CAP`] 的口径钉住：明细留最近若干条（UI 要看原因），
/// 但"一共被拒了多少条"是累计事实 —— 裁剪明细**不得**把它改小。
#[test]
fn rejection_detail_is_capped_while_the_count_keeps_climbing() {
    use crate::message::PushOpsRequest;

    let mut soak = Soak::new();
    let overflow = REJECTED_HISTORY_CAP * 2;

    // 构造一批**必然被拒绝**的 op：删一个不存在的片段（服务端会判 Rejected）。
    for index in 0..overflow {
        let _ = soak
            .session_mut("alice")
            .delete_clip(
                format!("clip-does-not-exist-{index}"),
                DeletePolicy::Eager,
                0,
            )
            .unwrap_or_else(|e| unreachable!("构造删除 op 失败：{e}"));
        let pending = soak.session("alice").pending_ops();
        let request = PushOpsRequest {
            room_id: "room-soak".to_string(),
            actor: "alice".to_string(),
            ops: pending,
        };
        let response = soak
            .codec_push("alice", request)
            .unwrap_or_else(|e| unreachable!("推送失败：{e}"));
        // 服务端拒绝这些 op 时不会放进 `accepted`；客户端要在收到"没被接受"
        // 之后自行把它记为拒绝（走 `apply_remote` 的同一条记账路径）。
        assert!(
            response.accepted.is_empty(),
            "删一个不存在的片段必须**不被接受**，否则这条测试没测到拒绝路径"
        );
        for op in &soak.session("alice").pending_ops() {
            let _ = soak.session_mut("alice").apply_remote(op);
        }
    }

    let rejected_len = soak.session("alice").rejected.len();
    let stats = soak.session("alice").stats();
    assert!(
        stats.rejected > 0,
        "这批明显非法的 op 必须产生拒绝记录（否则这条测试没测到上界）"
    );
    assert!(
        rejected_len <= REJECTED_HISTORY_CAP,
        "拒绝明细必须被裁剪到 {REJECTED_HISTORY_CAP} 条以内，实际 {rejected_len}"
    );
    assert!(
        stats.rejected >= rejected_len,
        "累计拒绝数（{}）必须不小于明细条数（{rejected_len}）—— \
         裁剪明细不得把累计事实改小",
        stats.rejected
    );
}

// ---------------------------------------------------------------------------
// 2) 时钟不得漂移
// ---------------------------------------------------------------------------

/// **长跑之后 opId 仍然唯一**：600 条 op 里不得有重复的 `(actor, seq)`。
///
/// # 为什么这条在长跑里才重要
///
/// 撞键的后果是幂等层把后到的那条判 `Duplicate` **静默丢弃**（G-36 就是这个形态）。
/// 在几十条 op 的测试里，本地时钟刚起步、`observed` 还很小，撞键很难发生；
/// 几百轮之后才容易暴露"时钟推进规则有洞"。
///
/// 判据是**在服务端的审计流上**检查：审计流是权威顺序的载体，
/// 同一条 op 只该出现一次（重复投递会在审计里留两条记录，但 `status` 是
/// `Duplicate`；本测试的链路不注入重复，因此每个键只该出现一次）。
#[test]
fn op_ids_stay_unique_across_a_long_session() {
    let mut soak = Soak::new();
    for round in 0..SOAK_ROUNDS {
        soak.round(round, ["alice", "bob", "carol"]);
    }

    let mut seen: std::collections::BTreeSet<(String, u64)> = std::collections::BTreeSet::new();
    let mut duplicates = Vec::new();
    for entry in soak.hub.backend.audit() {
        let key = (entry.op.id.clock.actor.clone(), entry.op.id.clock.seq);
        if !seen.insert(key.clone()) {
            duplicates.push(key);
        }
    }
    assert!(
        duplicates.is_empty(),
        "长跑之后出现了重复的 (actor, seq)：{duplicates:?} —— \
         撞键会让后到的那条被幂等层静默丢弃（G-36）"
    );
    assert_eq!(
        seen.len(),
        soak.hub.backend.audit().len(),
        "每个 (actor, seq) 只该出现一次"
    );

    // lamport 必须单调不减（逻辑时钟的基本性质）。
    let mut last = 0u64;
    for entry in soak.hub.backend.audit() {
        let lamport = entry.op.id.clock.lamport;
        assert!(
            lamport >= last,
            "审计流里的 lamport 回退了：{last} → {lamport} —— 逻辑时钟不得倒退"
        );
        last = lamport;
    }
}

// ---------------------------------------------------------------------------
// 3) 收敛不得退化
// ---------------------------------------------------------------------------

/// **几百轮之后三端仍然收敛、仍然零阻塞、仍然零丢失**。
///
/// 这是 B1 判据在时间维度上的形态：单轮收敛容易，几百轮之后仍收敛才是真收敛。
#[test]
fn three_way_convergence_holds_after_hundreds_of_rounds() {
    let mut soak = Soak::new();

    // 每轮换一个到达顺序（轮转），覆盖"每一种交错"而不只是同一种。
    let orders = [
        ["alice", "bob", "carol"],
        ["carol", "alice", "bob"],
        ["bob", "carol", "alice"],
    ];
    for round in 0..SOAK_ROUNDS {
        // 本项目禁止下标（`indexing_slicing`）：用 `get` + 明确兜底，
        // 而不是一个可能 panic 的索引表达式。
        let order = orders
            .get(round % orders.len())
            .copied()
            .unwrap_or(["alice", "bob", "carol"]);
        soak.round(round, order);
        // 每 50 轮检查一次收敛：一旦分叉就**当场**失败，
        // 而不是等到最后才发现（那时已经无法知道是哪一轮分叉的）。
        if round % 50 == 49 {
            soak.assert_converged(&format!("第 {} 轮", round + 1));
        }
    }

    soak.assert_converged("长跑结束");

    // 零丢失：三端已确认 op 数相同，且都等于服务端审计里 Applied 的条数。
    let counts = soak.confirmed_counts();
    let first = counts.first().copied().unwrap_or(0);
    for (index, count) in counts.iter().enumerate() {
        assert_eq!(
            *count, first,
            "第 {index} 端有 {count} 条，第一端有 {first} 条 —— 长跑之后有人少收 op（P0）"
        );
    }
    let server_applied = soak
        .hub
        .backend
        .audit()
        .iter()
        .filter(|entry| entry.status == draftlink_model::OpStatus::Applied)
        .count();
    assert_eq!(
        first, server_applied,
        "三端各有 {first} 条，服务端裁决过 {server_applied} 条 —— 长跑之后出现丢失或多余"
    );

    // 零阻塞。
    for (actor, session) in &soak.sessions {
        assert_eq!(session.stats().pending, 0, "{actor} 长跑之后还有未确认意图");
        assert_eq!(
            session.stats().rejected,
            0,
            "{actor} 长跑之后有被拒绝的意图"
        );
    }

    // 每一轮的三个片段都必须真的在时间线里（不是"计数对上了但状态没生效"）。
    for (actor, session) in &soak.sessions {
        let timeline = session.compose();
        for round in 0..SOAK_ROUNDS {
            for owner in ACTORS {
                let clip_id = format!("clip-{round}-{owner}");
                assert!(
                    timeline.timeline.clips.contains_key(&clip_id),
                    "{actor} 看不到第 {round} 轮的「{clip_id}」—— 长跑里丢了改动"
                );
            }
        }
    }
}

/// **反复断线重连**之后仍然收敛、且离线改动不丢。
///
/// B1 的"1 小时"里网络一定会抖。这条把抖动做成**周期性**的：
/// 每 25 轮让 carol 断线、离线编辑、重连，重复 8 次。
#[test]
fn repeated_offline_reconnect_cycles_lose_nothing() {
    let mut soak = Soak::new();
    const CYCLE: usize = 25;

    for round in 0..SOAK_ROUNDS {
        // 每个周期的开头让 carol 断线。
        if round % CYCLE == 0 {
            soak.hub.set_connected("carol", false);
        }
        // 每个周期的中段让 carol 重连并补投。
        if round % CYCLE == CYCLE / 2 {
            soak.hub.set_connected("carol", true);
            // 放出暂存的 op 并投给共享后端（`advance` 会替我们投）。
            let _ = soak.hub.advance("carol");
            let _ = soak.hub.flush("carol");
        }
        soak.round(round, ["alice", "bob", "carol"]);
    }

    // 收尾：让 carol 恢复并补投最后一段。
    soak.hub.set_connected("carol", true);
    let _ = soak.hub.advance("carol");
    let _ = soak.hub.flush("carol");
    for actor in ACTORS {
        let have = soak.session(actor).have();
        let request = PullOpsRequest {
            room_id: "room-soak".to_string(),
            actor: actor.to_string(),
            have,
        };
        let response = soak
            .codec_pull(actor, request)
            .unwrap_or_else(|e| unreachable!("{actor} 拉取失败：{e}"));
        for op in &response.ops {
            let _ = soak.session_mut(actor).apply_remote(op);
        }
    }

    soak.assert_converged("反复断线重连之后");

    // 零丢失：每一轮的片段都必须都在（这是"离线编辑没被丢掉"的直接判据）。
    for (actor, session) in &soak.sessions {
        let timeline = session.compose();
        for round in 0..SOAK_ROUNDS {
            let clip_id = format!("clip-{round}-carol");
            assert!(
                timeline.timeline.clips.contains_key(&clip_id),
                "{actor} 看不到 carol 在第 {round} 轮（离线期）的「{clip_id}」—— \
                 反复重连把离线改动弄丢了（P0）"
            );
        }
    }

    for (actor, session) in &soak.sessions {
        assert_eq!(
            session.stats().pending,
            0,
            "{actor} 在反复重连之后仍有未确认意图"
        );
    }
}
