//! **三人协同**的验收测试（手册 §8：B1 = 三人 1 小时零阻塞零丢失）。
//!
//! # 为什么单独一个文件
//!
//! B1 的判据是"**三人**并发编辑同一条片子，既不互相阻塞、也不丢任何改动"。
//! 在此之前项目里所有协同判据都是**两端**的（`crates/model` 的三副本测试只覆盖定序，
//! 不含会话、传输、确认与待确认队列）。两端到三端不是"多一个"：
//!
//! - **三端才有"两个并发 + 一个旁观"** 的结构。只有三端时才会出现
//!   "A 与 B 同时改、C 两边都收到但顺序不同"这种真正难收敛的情形；
//! - 幂等键 `(actor, seq)` 在两端下即使错了一半也可能碰巧通过（只有两个 actor，
//!   混淆 `actor` 与"第几个到达"常常得到同样结果）；
//! - `have` 集合的缺口检测在两端下几乎不会暴露 —— 三端才容易造出
//!   "见过 seq=1 与 seq=3、没见过 seq=2"这种洞。
//!
//! # ⚠️ 一条踩过的坑：`connected_to(room.clone())` 不是"共享一个服务端"
//!
//! 本文件第一版给三个客户端各建了一条 `InMemoryTransport::connected_to(room.clone())`。
//! 看起来是"三条链路接同一个房间"，实际是**三个各自独立的服务端副本** ——
//! 于是三端各自把编辑推给自己的副本，谁也不会看到别人。
//! 每一端的单机行为都完全正确，而症状表现为"三端永不收敛"，
//! 极容易被误判成收敛缺陷（见 `known-gaps.md` 的 B-35）。
//!
//! 正确形态：**后端只有一份**（在 `TransportHub` 里），每个 actor 一条独立链路
//! （各自可注入故障），所有消息都经 `Codec` 编解码。
//! 于是"三端共享一个服务端"是**类型上的事实**，而不是靠约定。
//! 另配一条夹具自检（跨端可见性），因为"看起来共享"与"真的共享"只差一次 `clone()`。
//!
//! 三条主断言分别对应 B1 判据的三个词：
//! **收敛**（指纹相同）、**零丢失**（三端 op 数相同且都看得到片段）、
//! **零阻塞**（pending 归零）。

use draftlink_model::{Anchor, Clip, DeletePolicy, Op, Project, Rational};

use crate::error::SyncResult;
use crate::message::{PullOpsRequest, PushOpsRequest};
use crate::room::ClientRoom;
use crate::session::ClientSession;
use crate::transport::TransportHub;
use crate::wire_link::{Codec, HubEndpoint};

/// 三个协作者的 actor id（设备级 id，不是人类显示名）。
const ACTORS: [&str; 3] = ["alice", "bob", "carol"];

/// 房间 id。
const ROOM: &str = "room-b1";

/// 造一条片段。时间量刻意用**除不尽**的一帧（100100/3 微秒，29.97fps），
/// 因此任何浮点化或整数化都会在比对时露出来。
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

/// **一份共享后端 + 三个会话 + 一个编解码器**：三端协同的测试夹具。
///
/// # 这个夹具要防的是什么
///
/// 最危险的错误写法是给每个客户端一条"看起来一样"的独立链路：
/// `InMemoryTransport::connected_to(room.clone())`。那不是共享服务端，
/// 而是三个独立副本 —— 每一端的单机行为都完全正确，唯一症状是"三端永不收敛"，
/// 而那个症状可以有一百种解释，排查成本极高（B-35）。
///
/// 因此本夹具：
/// 1. 后端**只有一份**，放在 `TransportHub` 里（类型上无法出现第二份）；
/// 2. 所有请求都经 `WireCodec` → [`HubEndpoint`] → `hub.backend`，
///    因此"真的过线格式"是结构上成立的，不靠每个测试自觉；
/// 3. 配一条**跨端可见性**自检（alice 推的东西 bob 能拉到）——
///    "看起来共享"与"真的共享"只差一次 `clone()`，这条断言是那张安全网。
struct Cluster {
    hub: TransportHub<ClientRoom>,
    clients: Vec<(&'static str, ClientSession)>,
    codec: Codec,
}

impl Cluster {
    /// actor 名 → 下标（找不到就报错，不默默用 0 —— 那会让测试测错对象）。
    fn actor_index(actor: &str) -> usize {
        ACTORS
            .iter()
            .position(|candidate| *candidate == actor)
            .unwrap_or_else(|| unreachable!("没有这个 actor：{actor}"))
    }

    /// 三个客户端共用一个后端：先建轨，再让三端加入。
    fn new() -> Self {
        let project = Project::empty("proj-b1", "三人协同");
        let mut room = ClientRoom::new(ROOM, project.clone());

        // 1) 用骨架的引导 op 建轨（走真实 op 通路，不手改状态）。
        //    必须先做：空工程里 insert 会因为"目标轨道不存在"被**暂缓**。
        let bootstrap = draftlink_model::skeleton_timeline("bootstrap");
        for op in crate::confirmed_ops_of(&bootstrap, ROOM) {
            let _ = room.push(&PushOpsRequest {
                room_id: ROOM.to_string(),
                actor: "bootstrap".to_string(),
                ops: vec![op],
            });
        }

        // 2) 三端各自建会话；**后端只有一份**（在 hub 里）。
        let hub = TransportHub::new(room);
        let clients: Vec<(&'static str, ClientSession)> = ACTORS
            .iter()
            .map(|actor| (*actor, ClientSession::new(ROOM, *actor, project.clone())))
            .collect();

        let mut cluster = Self {
            hub,
            clients,
            codec: Codec::new(),
        };
        for actor in ACTORS {
            let backfilled = cluster
                .join(actor)
                .unwrap_or_else(|e| unreachable!("{actor} 加入失败：{e}"));
            assert!(
                backfilled > 0,
                "{actor} 必须从服务端补回建轨 op（否则它会在一个没有轨道的工程上编辑）"
            );
        }
        cluster
    }

    /// 会话的只读引用。
    fn session(&self, actor: &str) -> &ClientSession {
        let index = Self::actor_index(actor);
        self.clients
            .get(index)
            .map(|(_, session)| session)
            .unwrap_or_else(|| unreachable!("没有这个 actor：{actor}"))
    }

    /// 会话的可变引用。
    fn session_mut(&mut self, actor: &str) -> &mut ClientSession {
        let index = Self::actor_index(actor);
        self.clients
            .get_mut(index)
            .map(|(_, session)| session)
            .unwrap_or_else(|| unreachable!("没有这个 actor：{actor}"))
    }

    /// 共享后端的只读引用（诊断用）。
    const fn room(&self) -> &ClientRoom {
        &self.hub.backend
    }

    /// 某端加入房间，返回服务端补回的 op 数。
    ///
    /// 走的是本夹具的编解码通路（不是 `ClientSession::join_via`），
    /// 因此加入本身也在验证线格式。
    fn join(&mut self, actor: &str) -> SyncResult<usize> {
        let request = self.session(actor).join_request();
        let response = self.codec.join_with(
            &mut HubEndpoint::new(&mut self.hub, actor.to_string()),
            request,
        )?;
        // 补回的 op 逐条确认进已确认状态（与 `join_via` 同一语义）。
        for op in &response.recent_ops {
            let _ = self.session_mut(actor).apply_remote(op);
        }
        Ok(response.recent_ops.len())
    }

    /// 某端做一次本地编辑并保持待确认（不立刻推送）。
    fn local_insert(
        &mut self,
        actor: &str,
        clip_id: &str,
        track_id: &str,
        start_micros: i64,
    ) -> Op {
        self.session_mut(actor)
            .insert_clip(
                clip(clip_id, track_id, start_micros),
                Anchor::tail(),
                DeletePolicy::Recycle,
            )
            .unwrap_or_else(|e| unreachable!("{actor} 插入失败：{e}"))
    }

    /// 推送某端的待确认队列，返回被服务端接受的数量。
    fn flush(&mut self, actor: &str) -> usize {
        let ops = self.session(actor).pending_ops();
        if ops.is_empty() {
            return 0;
        }
        let request = PushOpsRequest {
            room_id: ROOM.to_string(),
            actor: actor.to_string(),
            ops,
        };
        let response = self
            .codec
            .push_with(
                &mut HubEndpoint::new(&mut self.hub, actor.to_string()),
                request,
            )
            .unwrap_or_else(|e| unreachable!("{actor} 推送失败：{e}"));
        let accepted = response.accepted.len();
        self.session_mut(actor).acknowledge(&response.accepted);
        accepted
    }

    /// 让某端拉一次缺失的 op，返回补回（并已应用）的数量。
    fn pull(&mut self, actor: &str) -> usize {
        let have = self.session(actor).have();
        let request = PullOpsRequest {
            room_id: ROOM.to_string(),
            actor: actor.to_string(),
            have,
        };
        let response = self
            .codec
            .pull_with(
                &mut HubEndpoint::new(&mut self.hub, actor.to_string()),
                request,
            )
            .unwrap_or_else(|e| unreachable!("{actor} 拉取失败：{e}"));
        let session = self.session_mut(actor);
        let mut applied = 0usize;
        for op in &response.ops {
            let _ = session.apply_remote(op);
            applied = applied.saturating_add(1);
        }
        applied
    }

    /// 某端重连：放出暂存 + 加入 + 补发 + 再拉，返回 `(补回, 补发, 再补)`。
    fn reconnect(&mut self, actor: &str) -> (usize, usize, usize) {
        // 先让链路把暂存的 op 投给共享后端（这就是"重连后补投"）。
        let _released = self.release_held(actor);
        let back = self.join(actor).unwrap_or(0);
        let pushed = self.flush(actor);
        let again = self.pull(actor);
        (back, pushed, again)
    }

    /// 断/连某端。
    fn set_connected(&mut self, actor: &str, connected: bool) {
        self.hub.set_connected(actor, connected);
    }

    /// 让某端把链路里暂存（断线 hold 或延迟入队）的 op 放出来，并**投给共享后端**。
    ///
    /// `TransportHub::advance` 正是为这件事存在的：它把就绪的 op 取出，
    /// 交给该端链路自己的后端 —— 而那个后端就是共享的那一份。
    fn release_held(&mut self, actor: &str) -> usize {
        self.hub.advance(actor).unwrap_or(0)
    }

    /// 三端各自的已确认 op 数。
    fn confirmed_counts(&self) -> Vec<usize> {
        self.clients
            .iter()
            .map(|(_, session)| session.confirmed_ops(ROOM).len())
            .collect()
    }

    /// 断言三端收敛（已确认指纹相同）。
    fn assert_converged(&self, context: &str) {
        let fingerprints: Vec<(&str, String)> = self
            .clients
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
                "{context}：{actor} 的已确认指纹与其他人不同 —— 三端没有收敛（VS-02）"
            );
        }
    }

    /// 断言三端零阻塞（无待确认、无被拒）。
    fn assert_no_blocking(&self, context: &str) {
        for (actor, session) in &self.clients {
            assert_eq!(
                session.stats().pending,
                0,
                "{context}：{actor} 还有未确认意图 —— 用户会看到「改了没生效」（阻塞）"
            );
            assert_eq!(
                session.stats().rejected,
                0,
                "{context}：{actor} 有被拒绝的意图 —— 必须可见并处理，不能当成成功"
            );
        }
    }

    /// 断言三端都能看到给定片段。
    fn assert_sees(&self, expected: &[&str], context: &str) {
        for (actor, session) in &self.clients {
            let timeline = session.compose();
            for clip_id in expected {
                assert!(
                    timeline.timeline.clips.contains_key(*clip_id),
                    "{context}：{actor} 看不到「{clip_id}」—— 改动丢了（P0）"
                );
            }
        }
    }

    /// 断言真的过了线格式且没有编解码失败。
    fn assert_wire_was_used(&self) {
        assert!(
            self.codec.bytes_sent() > 0 && self.codec.bytes_received() > 0,
            "编解码器没有产生字节 —— 这组测试没有真的过线格式"
        );
        assert_eq!(
            self.codec.codec_failures(),
            0,
            "出现过编解码失败 —— 那等价于静默丢 op，必须调查"
        );
    }

    /// 跑一轮"三端各自本地编辑 → 按给定顺序推送 → 三端各拉一次"。
    fn round(&mut self, clip_prefix: &str, track_id: &str, order: [&str; 3]) {
        for (index, actor) in ACTORS.iter().enumerate() {
            self.local_insert(
                actor,
                &format!("{clip_prefix}-{actor}"),
                track_id,
                i64::try_from(index).unwrap_or(0) * 1_000_000,
            );
        }
        for actor in order {
            let _ = self.flush(actor);
        }
        for actor in ACTORS {
            let _ = self.pull(actor);
        }
    }
}

// ---------------------------------------------------------------------------
// 夹具自身的正确性：先证明"三端真的共享一个服务端"
// ---------------------------------------------------------------------------

/// **夹具自检**：某端推上去的 op 必须能被**另一个端**拉回来。
///
/// # 为什么这条断言是必需的
///
/// "看起来共享一个服务端"与"真的共享"只差一次 `room.clone()` 或一条独立链路。
/// 用错时每一端的单机行为都完全正确，症状只有"三端永不收敛"——
/// 而那个症状可以有一百种解释。
///
/// **真正的判据是跨端可见性**：alice 推上去的东西，bob 必须能拉到。
/// 这比"后端审计条数增加了"更强：三条链路各连独立副本时，
/// 每个副本自己的审计**也会**增加（第一版就是这样，所以只看条数会漏）。
#[test]
fn an_op_pushed_by_one_client_is_visible_to_another() {
    let mut cluster = Cluster::new();

    cluster.local_insert("alice", "clip-shared", "track-video-1", 0);
    assert_eq!(cluster.flush("alice"), 1, "alice 的编辑应当被接受");

    // 关键：让**另一个端**去拉。它必须能看到 alice 的片段。
    let pulled = cluster.pull("bob");
    assert!(
        pulled >= 1,
        "bob 必须能拉到 alice 刚推上去的 op（实际补回 {pulled} 条）—— \
         拉不到就说明三端各自连着一个独立的服务端副本（B-35）"
    );
    // 断言要落在**拉了的那一端**上：alice 是本地乐观应用的，它当然看得到自己的编辑；
    // 有信息量的是 bob 通过一次真实的拉取看到了**别人**的编辑。
    let bob_view = cluster.session("bob").compose();
    assert!(
        bob_view.timeline.clips.contains_key("clip-shared"),
        "bob 拉过一次之后必须看到 alice 的片段（这才是跨端可见性）"
    );
    assert!(
        cluster
            .room()
            .audit()
            .iter()
            .any(|entry| entry.op.id.clock.actor == "alice"),
        "共享后端的审计里必须有 alice 的 op"
    );
}

/// 三条链路看到的**起始状态**必须一致（都补回了同样的建轨 op）。
#[test]
fn all_three_clients_start_from_the_same_backfilled_state() {
    let cluster = Cluster::new();
    cluster.assert_converged("加入之后");
    for (actor, session) in &cluster.clients {
        let timeline = session.compose();
        assert_eq!(
            timeline.timeline.tracks.len(),
            2,
            "{actor} 应当补回两条轨道（骨架的序列轨 + 时间轨）"
        );
    }
}

// ---------------------------------------------------------------------------
// 主判据：三人并发编辑后三端收敛、零丢失、零阻塞
// ---------------------------------------------------------------------------

/// **B1 主判据**：三人各自并发插入片段（乱序到达服务端），最终收敛、无丢失、无阻塞。
#[test]
fn three_concurrent_editors_converge_without_loss_or_blocking() {
    let mut cluster = Cluster::new();

    // 三批编辑按**乱序**到达服务端（carol → alice → bob）。
    cluster.round("clip", "track-video-1", ["carol", "alice", "bob"]);

    // --- 断言 1：收敛 ---
    cluster.assert_converged("三人并发插入之后");

    // --- 断言 2：零丢失 ---
    cluster.assert_sees(
        &["clip-alice", "clip-bob", "clip-carol"],
        "三人并发插入之后",
    );
    let counts = cluster.confirmed_counts();
    let first = counts.first().copied().unwrap_or(0);
    for (index, count) in counts.iter().enumerate() {
        assert_eq!(
            *count, first,
            "第 {index} 端手上有 {count} 条，第一端有 {first} 条 —— 有人少收了 op（P0）"
        );
    }
    assert!(
        first >= 3,
        "三端至少应当各有建轨 op + 三条插入 op，实际 {first}"
    );

    // --- 断言 3：零阻塞 ---
    cluster.assert_no_blocking("三人并发插入之后");
    cluster.assert_wire_was_used();
}

/// 三端在**三种不同的到达顺序**下必须收敛到同一个结果（VS-02）。
///
/// 这条比上一条更强：上一条只跑了一个到达顺序。若收敛依赖于"谁先到"，
/// 那么换一个顺序就会得到不同终态 —— 而那正是 D0 级的分歧温床。
#[test]
fn three_arrival_orders_produce_the_same_converged_state() {
    /// 用给定到达顺序跑一遍三人并发插入，返回收敛后的指纹。
    fn run(order: [&str; 3]) -> String {
        let mut cluster = Cluster::new();
        cluster.round("clip", "track-video-1", order);
        cluster.assert_converged("同一到达顺序下");
        cluster
            .clients
            .first()
            .map(|(_, session)| session.confirmed_fingerprint())
            .unwrap_or_default()
    }

    let first = run(["alice", "bob", "carol"]);
    let second = run(["carol", "alice", "bob"]);
    let third = run(["bob", "carol", "alice"]);

    assert_eq!(
        first, second,
        "换一个到达顺序得到了不同的终态 —— 收敛依赖于到达顺序（VS-02 失败）"
    );
    assert_eq!(
        first, third,
        "换一个到达顺序得到了不同的终态 —— 收敛依赖于到达顺序（VS-02 失败）"
    );
}

/// **三端下的 `have` 缺口检测**：见过 seq=1 与 seq=3、没见过 seq=2 时，
/// 服务端必须补发 seq=2（而不是因为"最大 seq = 3"就跳过它）。
///
/// 这条守的是 B-23 的修法在三端下的形态。两端下这个洞几乎造不出来：
/// 只有两个 actor 时，"按 actor 分组取最大 seq"与"显式集合"很容易给出同样结果。
#[test]
fn have_gap_is_backfilled_for_the_missing_seq_in_three_way_sync() {
    let mut cluster = Cluster::new();

    // alice 连做两条编辑并推上去（seq = 1、2）。
    let _ = cluster.local_insert("alice", "clip-gap-1", "track-video-1", 0);
    let _ = cluster.local_insert("alice", "clip-gap-2", "track-video-1", 500_000);
    assert_eq!(cluster.flush("alice"), 2, "alice 的两条编辑都该被接受");

    // **伪装一个带洞的 `have`**：声称见过 seq=1 与 seq=3，但没见过 seq=2。
    // 这是乱序到达下的真实形态（内核会把 seq=2 暂缓，客户端确实"没见过"它）。
    let have_with_gap = vec![
        draftlink_model::OpKey {
            actor: "alice".to_string(),
            seq: 1,
        },
        draftlink_model::OpKey {
            actor: "alice".to_string(),
            seq: 3,
        },
    ];

    let response = cluster
        .codec
        .pull_with(
            &mut HubEndpoint::new(&mut cluster.hub, "bob".to_string()),
            PullOpsRequest {
                room_id: ROOM.to_string(),
                actor: "bob".to_string(),
                have: have_with_gap,
            },
        )
        .unwrap_or_else(|e| unreachable!("拉取失败：{e}"));

    let alice_seqs: Vec<u64> = response
        .ops
        .iter()
        .filter(|op| op.actor() == "alice")
        .map(|op| op.id.clock.seq)
        .collect();
    assert!(
        alice_seqs.contains(&2),
        "见过 seq=1 与 seq=3、没见过 seq=2 时，服务端**必须**补发 seq=2 —— \
         否则那条编辑永久丢失（B-23）。实际补发：{alice_seqs:?}"
    );
}

/// 三人协同过程中（含第二轮编辑），**任何一次推送/拉取都不得让编解码失败**。
#[test]
fn no_codec_failures_during_three_way_sync() {
    let mut cluster = Cluster::new();

    cluster.round("clip-codec", "track-video-1", ["bob", "carol", "alice"]);
    // 再来一轮（模拟"编辑 → 同步 → 再编辑"的节奏）。
    cluster.round("clip-round2", "track-audio-1", ["alice", "carol", "bob"]);

    cluster.assert_converged("两轮编辑之后");
    cluster.assert_no_blocking("两轮编辑之后");
    cluster.assert_wire_was_used();
    cluster.assert_sees(
        &[
            "clip-codec-alice",
            "clip-codec-bob",
            "clip-codec-carol",
            "clip-round2-alice",
            "clip-round2-bob",
            "clip-round2-carol",
        ],
        "两轮编辑之后",
    );
}

/// **三端抢同一个字段：败者不得永远卡在"未确认"**（B-44 的三端形态）。
///
/// # 与上面那条"三类并发编辑"的分工（这正是它抓不到 B-44 的原因）
///
/// `mixed_edit_kinds_still_converge_across_three_clients` 让三端对同一片段做
/// **不同类**的编辑（裁剪 / 移动 / 删除）。那三类各有独立的决胜时钟
/// （`cut_clock` / `place_clock` / 墓碑），谁也压不过谁 —— 三条**全部 `Applied`**。
/// 因此那条判据里的 `assert_no_blocking` 实际上只检查了"三个人各干各的"。
///
/// 本判据让三端做**同一类**编辑（都删除同一个片段）。第一条生效，后两条的
/// 效果是"已经做过的事"（`OpStatus::Duplicate`）。第一版服务端只把"曾经生效过"
/// 的键回复成已接受，于是后两条既不生效也不被确认 —— 两个人永远停在待确认状态。
#[test]
fn concurrent_same_field_edits_do_not_leave_anyone_blocked() {
    let mut cluster = Cluster::new();

    // 起点：一个三端都看得到的片段。
    let _ = cluster.local_insert("alice", "clip-shared", "track-video-1", 0);
    assert_eq!(cluster.flush("alice"), 1, "起点插入必须生效");
    for actor in ACTORS {
        let _ = cluster.pull(actor);
    }
    cluster.assert_sees(&["clip-shared"], "插入同步之后");

    // 三端**并发**删除同一个片段（三条不同的 op，效果相同）。
    for actor in ACTORS {
        let _ = cluster
            .session_mut(actor)
            .delete_clip("clip-shared", DeletePolicy::Eager, 0);
    }
    for actor in ["carol", "bob", "alice"] {
        assert_eq!(
            cluster.flush(actor),
            1,
            "{actor} 的删除没有被回复成已接受 —— 它会**永远**停在待确认队列里\
             （界面上表现为「我这次编辑一直没被确认」，而零阻塞正是 B1 的判据之一）"
        );
    }
    for actor in ACTORS {
        let _ = cluster.pull(actor);
    }

    cluster.assert_converged("三端并发删除同一片段之后");
    cluster.assert_no_blocking("三端并发删除同一片段之后");
    cluster.assert_wire_was_used();
}

/// 三人协同的**编辑类型不只插入**：移动 / 裁剪 / 删除也要能收敛。
///
/// 只测插入会漏掉一大类风险：`MoveClipOp` / `TrimClipOp` / `DeleteClipOp`
/// 的载荷形状各不相同（锚点、两个时间量、删除策略），
/// 而线格式的字段映射是**逐变体**写的 —— 只测一个变体等于只测了三分之一。
#[test]
fn mixed_edit_kinds_still_converge_across_three_clients() {
    let mut cluster = Cluster::new();

    // alice 插入一个片段（作为后续编辑的目标），先让它同步到三端。
    let _ = cluster.local_insert("alice", "clip-target", "track-video-1", 0);
    let _ = cluster.flush("alice");
    for actor in ACTORS {
        let _ = cluster.pull(actor);
    }
    cluster.assert_sees(&["clip-target"], "插入同步之后");

    // bob 裁剪它、carol 移动它、alice 并发删掉它 —— 三端对**同一个片段**
    // 做三类不同的编辑（这是最难裁决的形态）。
    let _ = cluster
        .session_mut("bob")
        .trim_clip(draftlink_model::TrimClipOp {
            clip_id: "clip-target".to_string(),
            new_source_in: Rational::micros(100_000),
            new_source_out: Rational::new(200_200, 3).unwrap_or(Rational::micros(66_734)),
            ripple: false,
        });
    let _ = cluster
        .session_mut("carol")
        .move_clip(draftlink_model::MoveClipOp {
            clip_id: "clip-target".to_string(),
            to_track_id: "track-video-1".to_string(),
            to_anchor: Anchor::head(),
            to_start: Rational::ZERO,
            keep_linkage: true,
        });
    let _ = cluster
        .session_mut("alice")
        .delete_clip("clip-target", DeletePolicy::Recycle, 30_000);

    // 三批编辑乱序到达。
    for actor in ["carol", "bob", "alice"] {
        let _ = cluster.flush(actor);
    }
    for actor in ACTORS {
        let _ = cluster.pull(actor);
    }

    // 三端必须收敛（本测试**不预设**内核最终裁决是"删掉了"还是"移动到头部"——
    // 只要求**三端对同一个裁决达成一致**）。
    cluster.assert_converged("三类并发编辑之后");
    cluster.assert_no_blocking("三类并发编辑之后");
    cluster.assert_wire_was_used();
}

/// 三端在**断线重连**之后仍然收敛（B1 的"1 小时"里必然发生网络抖动）。
///
/// 这条把"零丢失"加到最难的场景上：一个客户端离线期间另外两人继续编辑，
/// 它重连后必须既补回别人的改动、又保住自己的离线编辑。
#[test]
fn offline_client_rejoins_three_way_session_without_loss() {
    let mut cluster = Cluster::new();

    // carol 断线；离线期间它继续本地编辑。
    cluster.set_connected("carol", false);
    let offline_op = cluster.local_insert("carol", "clip-carol-offline", "track-video-1", 0);
    // 断线时 op 必须**留在待确认队列**（"没送到" ≠ "被拒绝"）。
    assert_eq!(
        cluster.session("carol").stats().pending,
        1,
        "离线编辑必须先进入待确认队列 —— 否则后面『被 hold』根本无从谈起"
    );
    // 断线时推送**不报错**，但 op 不会被服务端接受，而是被链路暂存。
    assert_eq!(cluster.flush("carol"), 0, "断线时不该有 op 被服务端接受");
    // 而且它仍然留在待确认队列里（客户端据此知道"还没送到"）。
    assert_eq!(
        cluster.session("carol").stats().pending,
        1,
        "暂存之后 op 仍须待确认 —— 被摘掉就等于谎报『已确认』"
    );
    let _ = offline_op;

    // 同时 alice 与 bob 在线编辑。
    let _ = cluster.local_insert("alice", "clip-alice-online", "track-video-1", 100_000);
    let _ = cluster.local_insert("bob", "clip-bob-online", "track-video-1", 200_000);
    assert_eq!(cluster.flush("alice"), 1);
    assert_eq!(cluster.flush("bob"), 1);

    // carol 重连：放出暂存的 op，然后走"加入 + 补发 + 再拉"。
    cluster.set_connected("carol", true);
    let released = cluster.release_held("carol");
    assert!(
        released >= 1,
        "断线期间 carol 的编辑必须被链路暂存并在重连时放出（否则丢用户剪辑）"
    );
    let (back, _pushed, _again) = cluster.reconnect("carol");
    assert!(
        back >= 2,
        "重连应当补回 alice/bob 在 carol 离线期间做的改动，实际补回 {back}"
    );

    // 三方互相拉一次，确保都拿到全部。
    for actor in ACTORS {
        let _ = cluster.pull(actor);
    }

    cluster.assert_converged("断线重连之后");
    cluster.assert_no_blocking("断线重连之后");
    cluster.assert_sees(
        &["clip-carol-offline", "clip-alice-online", "clip-bob-online"],
        "断线重连之后",
    );
    cluster.assert_wire_was_used();
}

/// **重复投递**在三端场景下仍然只生效一次（幂等键 `(actor, seq)` 完整）。
#[test]
fn duplicate_delivery_stays_idempotent_in_three_way_sync() {
    let mut cluster = Cluster::new();

    // 让 alice 的链路把每条 op 投递两次。
    cluster.hub.set_duplicate_delivery("alice", 2);

    let op = cluster.local_insert("alice", "clip-dup", "track-video-1", 0);
    let _ = cluster.flush("alice");
    for actor in ACTORS {
        let _ = cluster.pull(actor);
    }

    // 三端都必须看得到该片段，且只看到一条（重复没有造出第二份状态）。
    cluster.assert_sees(&["clip-dup"], "重复投递之后");
    cluster.assert_converged("重复投递之后");
    for (actor, session) in &cluster.clients {
        let times = session
            .confirmed_ops(ROOM)
            .iter()
            .filter(|candidate| candidate.id == op.id)
            .count();
        assert_eq!(
            times, 1,
            "{actor} 的已确认 op 里这条出现了 {times} 次 —— 重复投递不该被应用两次"
        );
    }

    cluster.assert_wire_was_used();
}
