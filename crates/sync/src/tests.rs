//! `draftlink-sync` 的 L1 单元测试（Rust 单元测试随 crate 走，无需 dev-dependencies）。
//!
//! 这一组测试守的是**协同语义**，不是"函数返回值对不对"：
//!
//! 1. 断线期间的 op **不许丢**（"没送到" ≠ "被拒绝"）；
//! 2. 重连后离线改动 100% 合并（WS2-02 的判据）；
//! 3. 重复投递幂等（同一 opId 只生效一次）；
//! 4. 乱序到达不影响收敛；
//! 5. 审计流可逐字节回放（§5.3 取证包的基础）；
//! 6. 乐观意图：合成视图 = 已确认 + 未确认（UI 幽灵态）。
//!
//! 每一条都对应手册里的一个判据编号，失败时能直接说清"违反了哪条规矩"。

use draftlink_model::{
    Anchor, Clip, DeletePolicy, LogicalClock, OpId, Project, Rational, Track, TrackKind,
};

use crate::message::{
    Cursor, JoinRoomRequest, PresenceFrame, PresenceUpdateRequest, PullOpsRequest, PushOpsRequest,
};
use crate::room::{ClientRoom, Role};
use crate::session::ClientSession;
use crate::transport::{Backend, FaultyLink, InMemoryTransport, Transport};

fn project() -> Project {
    Project::empty("proj-sync-test", "sync 单元测试")
}

fn clip(id: &str, track: &str, in_us: i64, out_us: i64) -> Clip {
    Clip {
        clip_id: id.to_string(),
        track_id: track.to_string(),
        asset_id: format!("draftlink-asset-v1:sha256:{id}"),
        source_in: Rational::micros(in_us),
        source_out: Rational::micros(out_us),
        anchor: Anchor::tail(),
        order_clock: None,
        start: Rational::ZERO,
        cut_clock: None,
        place_clock: None,
        properties: Vec::new(),
        tombstone: None,
    }
}

/// 建一条视频轨道（用例的起点）。
fn video_track() -> Track {
    Track {
        track_id: "v1".to_string(),
        kind: TrackKind::Sequence,
        index: 0,
        locked: false,
        owner_hint: None,
    }
}

/// 建一条**时间型**轨道（位置为真相 ⇒ 重叠会触发"推后"修复）。
///
/// 与 `video_track()` 的区别是判据的来源：序列型轨道的真相是**顺序**，而
/// `overlap_push_back` / `overlap_released` 这一族修复只在时间型轨道上产生。
fn timed_track() -> Track {
    Track {
        track_id: "t1".to_string(),
        kind: TrackKind::Timed,
        index: 0,
        locked: false,
        owner_hint: None,
    }
}

/// 造一个"已加入房间并建好轨道"的会话 + 房间。
fn session_and_room(actor: &str) -> (ClientSession, ClientRoom) {
    let mut room = ClientRoom::new("room-1", project());
    // 建轨：走 op（不绕过"op 是唯一修改入口"）。
    let mut seed = ClientSession::new("room-1", actor, project());
    let op = ok(seed.set_track(video_track()));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: actor.to_string(),
        ops: vec![op.clone()],
    });
    let mut session = ClientSession::new("room-1", actor, project());
    let _ = session.apply_remote(&op);
    (session, room)
}

fn join(actor: &str) -> JoinRoomRequest {
    JoinRoomRequest {
        room_id: "room-1".to_string(),
        actor: actor.to_string(),
        client_version: "test".to_string(),
        protocol_version: "0.1.0".to_string(),
        have: Vec::new(),
        credential: String::new(),
    }
}

// ---------------------------------------------------------------------------
// 传输层：故障注入本身要可靠（不然它守不住任何东西）
// ---------------------------------------------------------------------------

/// **时钟是只读的，而且切点数得对**（冻结点 WS4-01 依赖这两件事）。
///
/// 冻结点要把"这份交付发生在哪个逻辑时刻、切了多少条 op"写进记录：
/// ① `clock()` 只读 —— 连读两次必须相同，且它**不推进**任何计数器（否则"记一笔"
/// 本身就会改变世界，可复现性立刻不成立）；② `composed_op_count()` 数的是**合成视图**，
/// 因为导出交给用户看的正是"已确认 + 未确认意图"。
#[test]
fn the_logical_clock_is_read_only_and_the_delivery_cut_counts_the_composed_stream() {
    let (mut session, _room) = session_and_room("alice");
    let before = session.clock();
    assert_eq!(session.clock(), before, "读时钟不许改时钟");
    assert_eq!(session.composed_op_count(), 1, "种子里有一条建轨 op");

    // 本地编辑：立刻进合成视图（切点 +1），而**已确认**状态没变。
    let _ = ok(session.insert_clip(
        clip("c-local", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    assert_eq!(
        session.composed_op_count(),
        2,
        "合成视图 = 已确认 + 未确认意图 ⇒ 切点必须把未确认的那条也算上"
    );
    let after = session.clock();
    assert!(
        after.lamport > before.lamport,
        "写过一条 op 之后时钟必须前进（{before:?} → {after:?}）"
    );
    assert_eq!(after.actor, before.actor, "时钟的 actor 是本端");
    assert_eq!(session.clock(), after, "读两次也不许推进");
}

#[test]
fn local_edit_never_collides_with_an_already_confirmed_op() {
    // 这条守的是一个**真实缺陷**（B0 抓到的 B-21）：
    // 会话可能在收到任何远端 op 之前就构造好了，于是本地时钟从 (1, seq 1) 起，
    // 而作者自己的第一条 op 也可能是 (1, seq 1) —— 两者撞键，本地编辑会被
    // 幂等层判 `Duplicate` **静默丢弃**（用户看到"操作了没反应"）。
    //
    // 复现方式正是缺陷现场：先确认一条 (lamport 1, actor alice, seq 1)，
    // 再让会话创建本地编辑。
    let (mut session, mut room) = session_and_room("alice");
    let confirmed = ok(session.insert_clip(
        clip("c-confirmed", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![confirmed.clone()],
    });
    let _ = session.apply_remote(&confirmed);

    // 冲突键已被占用，本地编辑必须自动跳到下一个键，**而不是**被吞掉。
    let local = session.try_local(draftlink_model::Operation::InsertClip(Box::new(
        draftlink_model::InsertClipOp {
            clip: clip("c-local", "v1", 0, 1_000_000),
            anchor: Anchor::tail(),
            on_anchor_deleted: DeletePolicy::Recycle,
        },
    )));
    let local = local.unwrap_or_else(|| unreachable!("本地编辑必须被创建，不该撞键用尽"));
    assert_ne!(
        local.key(),
        confirmed.key(),
        "本地编辑的 opId 不得与已确认的 op 撞键（撞了就会被静默丢弃）"
    );
    assert!(
        session.compose().timeline.clips.contains_key("c-local"),
        "本地编辑必须出现在合成视图里（用户可见），实际不存在说明它被幂等层吞了"
    );
    assert_eq!(session.stats().pending, 1);
}

#[test]
fn disconnected_push_is_held_not_lost_and_not_an_error() {
    // "没送到" ≠ "被拒绝"：断线时 push 必须返回 Ok（空 accepted），并把 op 暂存。
    let mut link = FaultyLink::new(ClientRoom::new("room-1", project()));
    link.transport.set_connected(false);
    let session_op = clip("c1", "v1", 0, 1000);
    let op = draftlink_model::envelope(
        OpId::new(LogicalClock::new(1, "alice", 1)),
        "room-1",
        "0.1.0",
        draftlink_model::Operation::InsertClip(Box::new(draftlink_model::InsertClipOp {
            clip: session_op,
            anchor: Anchor::tail(),
            on_anchor_deleted: DeletePolicy::Recycle,
        })),
    );
    let response = link.push_ops(PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![op.clone()],
    });
    assert!(response.is_ok(), "断线推送不该是错误，而是暂存");
    let response = response.unwrap_or_else(|_| unreachable!("上面已断言 Ok"));
    assert!(response.accepted.is_empty(), "断线期间不该被接受");
    assert_eq!(link.transport.held_count(), 1, "op 必须被暂存");

    // 房间此刻还没见过它 —— 这是"没送到"的证明。
    assert_eq!(link.backend.audit_len(), 0);
}

#[test]
fn reconnect_releases_held_ops_in_order() {
    let mut link = FaultyLink::new(ClientRoom::new("room-1", project()));
    // 先建轨（在线）。
    let mut seed = ClientSession::new("room-1", "alice", project());
    let track_op = ok(seed.set_track(video_track()));
    let _ = link.push_ops(PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![track_op],
    });
    assert_eq!(link.backend.audit_len(), 1);

    // 断线，制造两条插入。
    link.transport.set_connected(false);
    let mut ops = Vec::new();
    for (i, id) in ["c1", "c2"].iter().enumerate() {
        let clock = LogicalClock::new(
            u64::try_from(i).unwrap_or(0) + 10,
            "alice",
            u64::try_from(i).unwrap_or(0) + 1,
        );
        ops.push(draftlink_model::envelope(
            OpId::new(clock),
            "room-1",
            "0.1.0",
            draftlink_model::Operation::InsertClip(Box::new(draftlink_model::InsertClipOp {
                clip: clip(id, "v1", 0, 1000),
                anchor: Anchor::tail(),
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        ));
    }
    let _ = link.push_ops(PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: ops.clone(),
    });
    assert_eq!(link.transport.held_count(), 2);

    // 重连：held 立刻放出，但**仍需一次 push 才会到达服务端**
    //（`set_connected` 把它们移到在途队列，`advance` 才投递）。
    link.transport.set_connected(true);
    assert_eq!(link.transport.held_count(), 0);
    let ready = link.transport.flush();
    assert_eq!(ready.len(), 2, "重连后两条 op 都必须被放出");
    assert_eq!(ready.first().map(|o| o.actor()), Some("alice"));
    // 顺序必须保持（c1 在 c2 之前）—— 乱序是**注入**出来的，不能是重连的副作用。
    assert_eq!(
        ready.first().and_then(|o| match &o.kind {
            draftlink_model::Operation::InsertClip(i) => Some(i.clip.clip_id.clone()),
            _ => None,
        }),
        Some("c1".to_string())
    );
}

#[test]
fn duplicate_delivery_injection_repeats_the_same_op_id() {
    let mut link = FaultyLink::new(ClientRoom::new("room-1", project()));
    let mut seed = ClientSession::new("room-1", "alice", project());
    let track_op = ok(seed.set_track(video_track()));
    let _ = link.push_ops(PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![track_op.clone()],
    });
    link.transport.set_duplicate_delivery(3);
    // 同一条 op 投 3 次：审计流有 3 条，但**只有一条**是 Applied。
    let _ = link.push_ops(PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![track_op],
    });
    assert_eq!(
        link.backend.audit_len(),
        4,
        "每次投递都进审计（含幂等命中）"
    );
    let applied = link
        .backend
        .audit()
        .iter()
        .filter(|e| e.status == draftlink_model::OpStatus::Applied)
        .count();
    assert_eq!(applied, 1, "同一 opId 只允许生效一次");
}

#[test]
fn arrival_order_injection_never_drops_an_op() {
    let mut link = FaultyLink::new(ClientRoom::new("room-1", project()));
    link.transport.set_arrival_order(Some(vec![2, 1, 0]));
    let mut seed = ClientSession::new("room-1", "alice", project());
    let track_op = ok(seed.set_track(video_track()));
    let _ = link.push_ops(PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![track_op.clone()],
    });
    // 三条插入 + 一个"未覆盖下标"（置换只覆盖 0..3，第 4 条按原序追加）。
    let mut ops = vec![track_op];
    for i in 0..3u64 {
        ops.push(draftlink_model::envelope(
            OpId::new(LogicalClock::new(i + 1, "bob", i + 1)),
            "room-1",
            "0.1.0",
            draftlink_model::Operation::InsertClip(Box::new(draftlink_model::InsertClipOp {
                clip: clip(&format!("c{i}"), "v1", 0, 1000),
                anchor: Anchor::tail(),
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        ));
    }
    let before = link.backend.audit_len();
    let _ = link.push_ops(PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "bob".to_string(),
        ops,
    });
    assert_eq!(
        link.backend.audit_len() - before,
        4,
        "顺序注入不得丢掉任何一条 op（丢包是另一种故障，不该被顺带引入）"
    );
}

// ---------------------------------------------------------------------------
// 房间：权威状态、可回放审计、成员
// ---------------------------------------------------------------------------

#[test]
fn room_records_every_push_in_audit_and_replays_to_the_same_state() {
    let mut room = ClientRoom::new("room-1", project());
    let mut session = ClientSession::new("room-1", "alice", project());
    let track_op = ok(session.set_track(video_track()));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![track_op],
    });
    for (i, id) in ["c1", "c2", "c3"].iter().enumerate() {
        let op = ok(session.insert_clip(
            clip(id, "v1", 0, 1_000_000),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ));
        let _ = room.push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![op],
        });
        let _ = i;
    }

    assert_eq!(room.audit_len(), 4);
    assert_eq!(
        room.replay(None),
        room.store.state_fingerprint(),
        "审计流必须能逐字节回放出当前状态（§5.3 取证包的基础）"
    );
    assert_eq!(
        room.replayable_prefix(),
        Some(room.audit_len()),
        "完整审计流必须可回放"
    );
}

#[test]
fn room_join_backfills_only_what_the_client_lacks() {
    let mut room = ClientRoom::new("room-1", project());
    let mut alice = ClientSession::new("room-1", "alice", project());
    let track_op = ok(alice.set_track(video_track()));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![track_op.clone()],
    });
    let c1 = ok(alice.insert_clip(
        clip("c1", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![c1.clone()],
    });

    // 一个"已经见过 track_op 与 c1"的客户端加入：不该再收到它们（只补发缺失）。
    let mut have_session = ClientSession::new("room-1", "bob", project());
    let _ = have_session.apply_remote(&track_op);
    let _ = have_session.apply_remote(&c1);
    let response = room
        .join(&have_session.join_request())
        .unwrap_or_else(|e| unreachable!("加入必须成功：{e}"));
    assert!(
        response.recent_ops.is_empty(),
        "已见过的 op 不该被重复补发（重连只补缺失），实际 {:?}",
        response.recent_ops.len()
    );

    // 一个全新的客户端加入：应该收到全部两条。
    let fresh = ClientSession::new("room-1", "carol", project());
    let response = room
        .join(&fresh.join_request())
        .unwrap_or_else(|e| unreachable!("加入必须成功：{e}"));
    assert_eq!(response.recent_ops.len(), 2);
}

// ---------------------------------------------------------------------------
// 补发分页（CHG-2026-001 / 协议 0.2.0）
// ---------------------------------------------------------------------------

/// **补发按条数上界切页，并用 `has_more` 说清"这只是第一页"**（CHG-2026-001）。
///
/// # 这条判据守的是什么
///
/// 协议 0.2.0 之前 `recent_ops` / `ops` 的语义是"**全部**缺失 op"，装进一个帧；
/// 实测约 132,364 条 = 16,777,278 字节 > `MAX_FRAME_BYTES`（16 MiB），
/// 那一刻客户端**一条也拿不到**（"重连之后项目空了"）。
///
/// 修法是加上界 + 显式的截断标志。于是有两条**协议不变量**必须由判据钉住：
///
/// 1. 一页**不超过**房间的上界；
/// 2. `has_more` 必须**如实**反映"还有没有"（少了它，客户端分不出
///    "补发完了"与"被截断了"，只能静默丢掉半份历史）；
/// 3. 每页至少推进一条 —— 否则客户端会反复取到同一页（下面用循环补齐来验）。
///
/// 夹具把上界设成 **4**：这样 11 条 op 就能造出三页，判据在毫秒级验证机制，
/// 而不必真的造 8192 条（那会让判据变慢，而"太慢所以被摘掉"是判据最常见的死法）。
#[test]
fn backfill_is_paged_and_says_so() {
    const PAGE: usize = 4;
    let mut room = ClientRoom::with_backfill_limit("room-1", project(), PAGE);
    assert_eq!(
        room.backfill_limit(),
        PAGE,
        "上界必须可查询（判据与运维都要用）"
    );

    // 造 11 条 op（1 条建轨 + 10 条插入）⇒ 3 页。
    let mut alice = ClientSession::new("room-1", "alice", project());
    let seeds: Vec<draftlink_model::Op> = std::iter::once(ok(alice.set_track(video_track())))
        .chain((0..10).map(|index| {
            ok(alice.insert_clip(
                clip(&format!("c{index}"), "v1", 0, 1_000_000),
                Anchor::tail(),
                DeletePolicy::Recycle,
            ))
        }))
        .collect();
    for op in &seeds {
        let _ = room.push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![op.clone()],
        });
    }

    // 全新的客户端：第一页恰好 PAGE 条，且**如实**说还有更多。
    let mut bob = ClientSession::new("room-1", "bob", project());
    let first = room
        .join(&bob.join_request())
        .unwrap_or_else(|e| unreachable!("加入必须成功：{e}"));
    assert_eq!(
        first.recent_ops.len(),
        PAGE,
        "一页不得超过房间的上界 {PAGE}"
    );
    assert!(first.has_more, "还有 7 条没发 ⇒ has_more 必须为真");

    // 手工翻页直到最后：每页 ≤ PAGE，且最后一页 has_more 必须为假。
    for op in &first.recent_ops {
        let _ = bob.apply_remote(op);
    }
    let mut pages = 1usize;
    loop {
        let response = room
            .pull(&crate::message::PullOpsRequest {
                room_id: "room-1".to_string(),
                actor: "bob".to_string(),
                have: bob.have(),
            })
            .unwrap_or_else(|e| unreachable!("拉取必须成功：{e}"));
        assert!(
            response.ops.len() <= PAGE,
            "第 {pages} 页给出了 {} 条，超过上界 {PAGE}",
            response.ops.len()
        );
        if response.ops.is_empty() {
            assert!(
                !response.has_more,
                "服务端说还有更多、却一条都没给出 —— 每页至少推进一条是协议不变量"
            );
            break;
        }
        for op in &response.ops {
            let _ = bob.apply_remote(op);
        }
        pages = pages.saturating_add(1);
        if !response.has_more {
            break;
        }
        assert!(pages < 100, "翻页没有收敛（每页都该至少推进一条）");
    }
    assert_eq!(
        bob.confirmed_ops("room-1").len(),
        seeds.len(),
        "翻完所有页之后必须拿到**全部** {} 条 op",
        seeds.len()
    );
    assert!(
        pages >= 3,
        "11 条 op、上界 {PAGE} ⇒ 至少要 3 页，实际 {pages} 页"
    );
}

/// **客户端必须自己循环补齐，而不是拿一页就停**（CHG-2026-001 的消费者义务）。
///
/// 这条与上一条的分工：上一条验**服务端**切页与 `has_more` 如实；这一条验
/// **客户端**真的会循环 —— 否则"分页"就从"安全上界"退化成"静默丢半份历史"。
#[test]
fn client_loops_until_the_backfill_is_complete() {
    const PAGE: usize = 3;
    let mut room = ClientRoom::with_backfill_limit("room-1", project(), PAGE);
    let mut alice = ClientSession::new("room-1", "alice", project());
    let seeds: Vec<draftlink_model::Op> = std::iter::once(ok(alice.set_track(video_track())))
        .chain((0..7).map(|index| {
            ok(alice.insert_clip(
                clip(&format!("c{index}"), "v1", 0, 1_000_000),
                Anchor::tail(),
                DeletePolicy::Recycle,
            ))
        }))
        .collect();
    for op in &seeds {
        let _ = room.push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![op.clone()],
        });
    }

    // 用一条**直连房间**的传输（不经过 wire）：本判据只关心"循环补齐"这件事，
    // 线格式另有 `wire` / `net` 两组判据（少一层能让判据聚焦，也更快）。
    let mut link = DirectLink { room: &mut room };
    let mut bob = ClientSession::new("room-1", "bob", project());
    let backfilled = bob
        .pull_missing(&mut link)
        .unwrap_or_else(|e| unreachable!("拉取必须成功：{e}"));
    assert_eq!(
        backfilled,
        seeds.len(),
        "客户端必须循环到补齐全部 { } 条（一次只拿一页的话会是 {PAGE} 条）",
        seeds.len()
    );
    assert_eq!(bob.confirmed_ops("room-1").len(), seeds.len());
    // 与**另一个**独立补齐的客户端对比，而不是与 alice：alice 是本端作者，
    // 她的 op 先进 `pending`（乐观意图），只有收到服务端回声才会进"已确认状态" ——
    // 拿她当基准会把"乐观意图与已确认状态本来就是两件事"误判成分歧（夹具错误）。
    let mut carol = ClientSession::new("room-1", "carol", project());
    let carol_backfilled = carol
        .pull_missing(&mut DirectLink { room: &mut room })
        .unwrap_or_else(|e| unreachable!("carol 拉取必须成功：{e}"));
    assert_eq!(carol_backfilled, seeds.len());
    assert_eq!(
        carol.confirmed_fingerprint(),
        bob.confirmed_fingerprint(),
        "两个各自分页补齐的客户端必须收敛到同一状态（分页不得引入顺序依赖）"
    );
}

/// **`join_via` 必须自己把分页补完**（**B-53**：它是小时级 L5 判红的真实根因）。
///
/// 上一条验的是 `pull_missing`；这一条验的是**加入**那条路径 —— 而它此前是坏的：
/// `join_via` 只应用第一页（`recent_ops`）就返回，`has_more` 被忽略，而 `pull_missing`
/// 有完整循环。同一条契约义务（CHG-2026-001：「只要 `has_more` 为真就必须继续请求」）
/// 只在一条路径上履行 —— 于是 op 越过一页（默认 8192）之后，**一个全新副本永远重建不出
/// 权威状态**，而失败形态是"少了一截，没有任何错误"。
///
/// 判据断言两件事：**补发条数 = 全部 op 数**，以及**重建指纹 = 权威指纹**。
/// 后者才是真正要守的东西：条数对了也可能因为顺序或去重而状态不同。
#[test]
fn join_completes_the_backfill_instead_of_stopping_at_the_first_page() {
    const PAGE: usize = 3;
    let mut room = ClientRoom::with_backfill_limit("room-1", project(), PAGE);
    let mut alice = ClientSession::new("room-1", "alice", project());
    let seeds: Vec<draftlink_model::Op> = std::iter::once(ok(alice.set_track(video_track())))
        .chain((0..7).map(|index| {
            ok(alice.insert_clip(
                clip(&format!("c{index}"), "v1", 0, 1_000_000),
                Anchor::tail(),
                DeletePolicy::Recycle,
            ))
        }))
        .collect();
    for op in &seeds {
        let _ = room.push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![op.clone()],
        });
    }
    let authoritative = room.store.state_fingerprint();

    let mut bob = ClientSession::new("room-1", "bob", project());
    let backfilled = bob
        .join_via(&mut DirectLink { room: &mut room })
        .unwrap_or_else(|e| unreachable!("加入必须成功：{e}"));
    assert_eq!(
        backfilled,
        seeds.len(),
        "加入必须补齐全部 {} 条（只拿第一页会是 {PAGE} 条）—— 调用方不该替内核循环",
        seeds.len()
    );
    assert_eq!(bob.confirmed_ops("room-1").len(), seeds.len());
    assert_eq!(
        bob.confirmed_fingerprint(),
        authoritative,
        "全新副本从服务端重建出的状态必须与权威状态**逐字节**相同（B-53 守的就是这一条）"
    );
}

/// **P（分页补齐）：任意（op 条数 × 页大小）下，全新副本 join 之后都与权威状态逐字节相同。**
///
/// # 为什么必须用属性测试，而不是再加几个例子
///
/// B-53 的形状是"**op 数越过页大小**时才暴露"（默认页 8192，实测在 8321 条时判红）。
/// 固定的例子只能在**某一个**页大小上验证它 —— 而这条性质的取值域里，
/// "op 数 ≤ 页大小"与"op 数 > 页大小"是**两类不同的执行路径**。
/// 属性测试把边界两侧一起覆盖，并且以后**任何**页大小策略改动都会被它夹住。
#[cfg(test)]
mod paging_properties {
    use super::{clip, ok, project, video_track, DirectLink};
    use crate::message::PushOpsRequest;
    use crate::room::ClientRoom;
    use crate::session::ClientSession;
    use draftlink_model::{Anchor, DeletePolicy};
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_join_always_reaches_the_authoritative_state_for_any_page_size(
            extra_ops in 1usize..12,
            page in 1usize..5,
        ) {
            let mut room = ClientRoom::with_backfill_limit("room-1", project(), page);
            let mut author = ClientSession::new("room-1", "author", project());
            let mut seeds = vec![ok(author.set_track(video_track()))];
            for index in 0..extra_ops {
                seeds.push(ok(author.insert_clip(
                    clip(&format!("c{index}"), "v1", 0, 1_000_000),
                    Anchor::tail(),
                    DeletePolicy::Recycle,
                )));
            }
            for op in &seeds {
                let _ = room.push(&PushOpsRequest {
                    room_id: "room-1".to_string(),
                    actor: "author".to_string(),
                    ops: vec![op.clone()],
                });
            }
            let authoritative = room.store.state_fingerprint();

            let mut latecomer = ClientSession::new("room-1", "latecomer", project());
            let backfilled = latecomer
                .join_via(&mut DirectLink { room: &mut room })
                .unwrap_or_else(|e| unreachable!("加入必须成功：{e}"));
            prop_assert_eq!(
                backfilled,
                seeds.len(),
                "页大小 {} 下必须补齐全部 {} 条",
                page,
                seeds.len()
            );
            prop_assert_eq!(
                latecomer.confirmed_fingerprint(),
                authoritative,
                "页大小 {} 下全新副本必须与权威状态逐字节相同",
                page
            );
        }
    }
}

/// 直接读一个房间的 `Transport`（只实现本判据要用的 `pull_ops`）。
struct DirectLink<'a> {
    room: &'a mut ClientRoom,
}

impl crate::transport::Transport for DirectLink<'_> {
    fn join(
        &mut self,
        request: crate::message::JoinRoomRequest,
    ) -> crate::error::SyncResult<crate::message::JoinRoomResponse> {
        self.room.join(&request)
    }

    fn push_ops(
        &mut self,
        _request: crate::message::PushOpsRequest,
    ) -> crate::error::SyncResult<crate::message::PushOpsResponse> {
        unreachable!("本判据只用到 pull_ops")
    }

    fn pull_ops(
        &mut self,
        request: crate::message::PullOpsRequest,
    ) -> crate::error::SyncResult<crate::message::PullOpsResponse> {
        self.room.pull(&request)
    }
}

#[test]
fn room_membership_records_role_and_write_decision_in_audit() {
    let mut room = ClientRoom::new("room-1", project());
    let _ = room.join(&join("alice"));
    let mut session = ClientSession::new("room-1", "alice", project());
    let op = ok(session.set_track(video_track()));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![op],
    });
    let entry = room.audit().first().cloned();
    let entry = entry.unwrap_or_else(|| unreachable!("审计流必须有这条记录"));
    assert_eq!(entry.pushed_by, "alice");
    assert_eq!(entry.role, Role::default());
    assert!(
        entry.write_allowed,
        "默认角色（Editor）应当允许写入；权限矩阵在 B1/WS2-05 落地前不拦截，但必须留痕"
    );
    assert!(room.members().contains_key("alice"));
}

#[test]
fn room_rejects_ops_from_another_room() {
    // 房间隔离：把别的房间的 op 推过来必须被显式拒绝（不是静默接受）。
    let mut room = ClientRoom::new("room-1", project());
    let mut session = ClientSession::new("room-2", "alice", project());
    let op = ok(session.set_track(video_track()));
    let result = room.push(&PushOpsRequest {
        room_id: "room-2".to_string(),
        actor: "alice".to_string(),
        ops: vec![op],
    });
    assert!(
        matches!(result, Err(crate::error::SyncError::RoomMismatch { .. })),
        "跨房间推送必须报 RoomMismatch，实际 {result:?}"
    );
    assert_eq!(room.audit_len(), 0, "被拒绝的推送不得进审计流");
}

// ---------------------------------------------------------------------------
// 权威侧的权限门禁（第 67 轮；G-86①）
//
// 这一组守的是"**矩阵在权威侧真的算数**"：被拒的 op 一个字节都不许落到权威状态上，
// 拒绝必须可见（带可操作理由），而既有行为（默认台账 = 所有人剪辑师）不许变。
// ---------------------------------------------------------------------------

/// 一个已建好轨道（v1）的房间，并按配置串给 `actor` 授权。
fn room_with_grant(actor: &str, spec: &str) -> ClientRoom {
    let grant = crate::governance::Grant::parse_spec(spec)
        .unwrap_or_else(|e| unreachable!("配置串必须合法（{spec}）：{e}"));
    let mut room = ClientRoom::new("room-1", project())
        .with_role_policy(crate::governance::RolePolicy::default().assign(actor, grant));
    // 建轨走 op（不绕过"op 是唯一修改入口"）。
    let mut seed = ClientSession::new("room-1", "seed", project());
    let op = ok(seed.set_track(video_track()));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "seed".to_string(),
        ops: vec![op],
    });
    room
}

/// **权威侧会拒绝**：观众的推送既没生效、也没留下幂等痕迹，而拒绝本身看得见。
#[test]
fn the_authority_refuses_a_viewers_push_and_changes_nothing() {
    let mut room = room_with_grant("alice", "viewer");
    let fingerprint_before = room.store.state_fingerprint();
    let mut session = ClientSession::new("room-1", "alice", project());
    let op = ok(session.set_track(Track {
        track_id: "v2".to_string(),
        kind: TrackKind::Sequence,
        index: 1,
        locked: false,
        owner_hint: None,
    }));

    let outcome = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![op.clone()],
        })
        .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));

    assert!(
        outcome.response.accepted.is_empty(),
        "观众的结构编辑不许被接受"
    );
    assert_eq!(
        outcome.response.refused,
        vec![op.id.clone()],
        "被拒的 op 必须被点名（否则发起端的意图永久挂在待确认队列里）"
    );
    let notice = outcome
        .response
        .repairs
        .first()
        .cloned()
        .unwrap_or_else(|| unreachable!("拒绝必须带一条可见说明"));
    assert_eq!(notice.rule, "permission_refused");
    assert!(
        notice.message.contains("观众") && notice.message.contains("结构编辑"),
        "理由必须点名角色与能力，并告诉他可以做什么：{}",
        notice.message
    );
    assert!(notice.message.contains("批注"), "{}", notice.message);

    // ① 状态逐字节不变（"拒绝了但改了一半"是最坏的拒绝）。
    assert_eq!(
        room.store.state_fingerprint(),
        fingerprint_before,
        "被拒的 op 不许改权威状态"
    );
    // ② 不进幂等记账：否则"被拒过"会被当成"服务端见过"，
    //    而将来同一条 op（角色修正后）会被判 `Duplicate` 而**永远无法生效**。
    assert!(!room.applied_keys().contains(&op.key()));
    assert!(
        !room.store.seen.contains(&op.key()),
        "被拒的 op 不许进 `seen` —— 它没有被裁决过，只是没有被允许"
    );
    // ③ 也不许随补发回来（补发只取生效过的 op）。
    let pulled = room
        .pull(&PullOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("观众读得到：{e}"));
    assert!(
        pulled.ops.iter().all(|candidate| candidate.id != op.id),
        "补发不许包含被拒的 op（否则会变成每轮重发同一条永远不生效的 op 的永动机）"
    );
    // ④ 审计流里一条记录，写清"谁、什么角色、被拒了"。
    let entry = room
        .audit()
        .last()
        .cloned()
        .unwrap_or_else(|| unreachable!("被拒的推送同样要留痕"));
    assert_eq!(entry.pushed_by, "alice");
    assert_eq!(entry.status, draftlink_model::OpStatus::Refused);
    assert_eq!(entry.role, Role::Viewer);
    assert!(!entry.write_allowed, "这一列必须反映真实裁决");
    assert_eq!(entry.repairs.len(), 1);
}

/// 同一条 op 在"允许它的房间"里照样生效 —— 拒绝是**政策的属性**，不是 op 被弄坏了。
#[test]
fn a_refused_op_is_not_poisoned_and_a_second_push_is_refused_again() {
    let mut session = ClientSession::new("room-1", "alice", project());
    let op = ok(session.set_track(Track {
        track_id: "v2".to_string(),
        kind: TrackKind::Sequence,
        index: 1,
        locked: false,
        owner_hint: None,
    }));

    let mut viewer_room = room_with_grant("alice", "viewer");
    for round in 0..2 {
        let outcome = viewer_room
            .push(&PushOpsRequest {
                room_id: "room-1".to_string(),
                actor: "alice".to_string(),
                ops: vec![op.clone()],
            })
            .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
        assert_eq!(
            outcome.response.refused,
            vec![op.id.clone()],
            "第 {} 次推送也必须判『权限拒绝』，而不是判成幂等重复",
            round + 1
        );
        assert!(
            viewer_room.audit().len() > round,
            "每一次被拒都要留痕（不能因为拒绝而静默）"
        );
    }

    // 同一个 op 交给"默认台账"的房间：它是合法的编辑，必须生效。
    let mut editor_room = ClientRoom::new("room-1", project());
    let mut seed = ClientSession::new("room-1", "seed", project());
    let bootstrap = ok(seed.set_track(video_track()));
    let _ = editor_room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "seed".to_string(),
        ops: vec![bootstrap],
    });
    let outcome = editor_room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![op.clone()],
        })
        .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
    assert_eq!(
        outcome.response.accepted,
        vec![op.id.clone()],
        "默认台账（剪辑师）下同一条 op 必须生效 —— 拒绝不是把 op 弄坏了"
    );
    assert!(outcome.response.refused.is_empty());
}

/// **助理的"限定"在权威侧同样算数**（矩阵里那一格是"限定轨道 / 限定属性"）。
#[test]
fn an_assistant_can_only_touch_its_own_track_at_the_authority() {
    let mut room = room_with_grant("alice", "assistant:v1;volume");
    let mut session = ClientSession::new("room-1", "alice", project());

    // ① 范围外的轨道：拒绝，且理由点出是哪条轨道。
    let stray = ok(session.insert_clip(
        clip("c9", "v9", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let outcome = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![stray.clone()],
        })
        .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
    assert_eq!(outcome.response.refused, vec![stray.id.clone()]);
    let reason = outcome
        .response
        .repairs
        .first()
        .map(|notice| notice.message.clone())
        .unwrap_or_default();
    assert!(
        reason.contains("v9") && reason.contains("轨道范围"),
        "理由要点出被拒的轨道：{reason}"
    );

    // ② 范围内的轨道 + 范围内的属性：放行。
    let inside = ok(session.insert_clip(
        clip("c1", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let outcome = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![inside.clone()],
        })
        .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
    assert_eq!(outcome.response.accepted, vec![inside.id.clone()]);

    // ③ 属性键不在范围里：拒绝（范围的两半各自算数）。
    let wrong_key = ok(session.set_property("c1", "opacity", serde_json::json!(1)));
    let outcome = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![wrong_key.clone()],
        })
        .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
    assert_eq!(outcome.response.refused, vec![wrong_key.id.clone()]);
    let reason = outcome
        .response
        .repairs
        .first()
        .map(|notice| notice.message.clone())
        .unwrap_or_default();
    assert!(reason.contains("opacity"), "{reason}");

    // ④ 范围内的属性键：放行。
    let right_key = ok(session.set_property("c1", "volume", serde_json::json!(1)));
    let outcome = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![right_key.clone()],
        })
        .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
    assert_eq!(outcome.response.accepted, vec![right_key.id.clone()]);
}

/// 审计流的 `role` 列**不再恒为 editor**（它是台账的投影）。
#[test]
fn the_membership_role_column_follows_the_policy_not_a_hardcoded_default() {
    let mut room = room_with_grant("alice", "viewer");
    let _ = room.join(&join("alice"));
    let _ = room.join(&join("bob"));
    let alice = room
        .members()
        .get("alice")
        .cloned()
        .unwrap_or_else(|| unreachable!("加入了就有成员记录"));
    let bob = room
        .members()
        .get("bob")
        .cloned()
        .unwrap_or_else(|| unreachable!("加入了就有成员记录"));
    assert_eq!(alice.role, Role::Viewer, "观众必须被记成 viewer");
    assert_eq!(bob.role, Role::Editor, "名单外的人拿默认授权（不变）");
    assert_eq!(room.grant_of("alice").role(), crate::GovernanceRole::Viewer);
}

/// **跨端不一致时的可见化**：客户端以为自己能改（本地放行），权威侧拒绝它 ——
/// 用户必须看到**权威侧给的那条理由**，而不是一句客户端编的通用文案。
#[test]
fn the_authoritys_refusal_reason_reaches_the_user_verbatim() {
    // 客户端：默认身份 = 剪辑师 ⇒ 本地漏斗放行（这正是"跨端不一致"的形态：
    // 服务端的台账里这个人已经是观众了，而客户端还不知道）。
    let room = room_with_grant("alice", "viewer");
    let mut session = ClientSession::new("room-1", "alice", project());
    let mut link = InMemoryTransport::connected_to(room.clone());

    let op = ok(session.set_track(Track {
        track_id: "v2".to_string(),
        kind: TrackKind::Sequence,
        index: 1,
        locked: false,
        owner_hint: None,
    }));
    let queued = session.queue(op.clone());
    assert!(
        queued.is_enqueued(),
        "本地身份是剪辑师 ⇒ 本地漏斗不该拦（否则这条判据测的是本地闸门）：{queued:?}"
    );

    let accepted = session
        .flush_to(&mut link)
        .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
    assert_eq!(accepted, 0, "权威侧拒绝了，就不许算作已接受");
    assert_eq!(session.stats().pending, 0, "终局拒绝必须当场结清意图");
    assert_eq!(session.stats().rejected, 1, "拒绝必须进明细");
    let notice = session
        .rejected
        .first()
        .map(|(_, notice)| notice.clone())
        .unwrap_or_else(|| unreachable!("必须有拒绝明细"));
    // ① 终局拒绝的框架话必须还在（用户要知道"重试没用"）。
    assert!(
        notice.message.contains("重试也不会变"),
        "终局拒绝必须说清重试无意义：{}",
        notice.message
    );
    // ② 权威侧的**具体理由**必须原样带上（点名角色与能力）——
    //    早先这里被一句"工程级设置写入属契约级变更"盖掉了：那是误导。
    assert!(
        notice.message.contains("观众") && notice.message.contains("结构编辑"),
        "权威侧的理由必须到达用户：{}",
        notice.message
    );
    // ③ 同一条说明也在"推送那一刻可见"的修复通道里（G-68 的那条通道）。
    assert!(
        session
            .confirmed
            .repairs
            .iter()
            .any(|notice| notice.rule == "permission_refused"),
        "修复通道里必须有这条拒绝（当场可见）"
    );
}

/// **L2 属性**：房间的行为**恰好等于**它自己的台账裁决 ——
/// 放行 ⇔ 被接受；拒绝 ⇔ 状态指纹逐字节不变 + 恰好一条 `permission_refused`。
mod authority_room_properties {
    use super::*;
    use crate::governance::{GovernanceRole, Grant, RolePolicy};
    use proptest::prelude::*;

    fn any_op(session: &mut ClientSession, index: usize) -> draftlink_model::Op {
        let built = match index {
            0 => session.set_track(Track {
                track_id: "v2".to_string(),
                kind: TrackKind::Sequence,
                index: 1,
                locked: false,
                owner_hint: None,
            }),
            1 => session.insert_clip(
                clip("c2", "v1", 0, 1_000_000),
                Anchor::tail(),
                DeletePolicy::Recycle,
            ),
            _ => session.set_property("c1", "opacity", serde_json::json!(1)),
        };
        ok(built)
    }

    proptest! {
        #[test]
        fn the_room_does_exactly_what_its_policy_says(
            role_index in 0usize..5,
            op_index in 0usize..3,
        ) {
            let role = GovernanceRole::ALL
                .get(role_index)
                .copied()
                .unwrap_or(GovernanceRole::Viewer);
            // 范围给宽一点，好让"放行"这一侧真的出现过（否则属性退化成恒拒绝）。
            let grant = if role == GovernanceRole::Assistant {
                Grant::assistant(["v1".to_string()], ["opacity".to_string()])
            } else {
                Grant::for_role(role)
            };
            let mut room = ClientRoom::new("room-1", project())
                .with_role_policy(RolePolicy::default().assign("alice", grant.clone()));
            // 夹具：v1 轨道 + c1 片段（否则 insert/属性两条 op 会因"目标不存在"被暂缓，
            // 而那与权限无关 —— 判据会测错东西）。
            let mut seed = ClientSession::new("room-1", "seed", project());
            for op in [
                ok(seed.set_track(video_track())),
                ok(seed.insert_clip(
                    clip("c1", "v1", 0, 1_000_000),
                    Anchor::tail(),
                    DeletePolicy::Recycle,
                )),
            ] {
                let _ = room.push(&PushOpsRequest {
                    room_id: "room-1".to_string(),
                    actor: "seed".to_string(),
                    ops: vec![op],
                });
            }
            let before = room.store.state_fingerprint();

            let mut session = ClientSession::new("room-1", "alice", project());
            let op = any_op(&mut session, op_index);
            let expected = grant.adjudicate(&room.store.timeline, &op.kind).is_allowed();
            let outcome = room
                .push(&PushOpsRequest {
                    room_id: "room-1".to_string(),
                    actor: "alice".to_string(),
                    ops: vec![op.clone()],
                })
                .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
            let accepted = outcome.response.accepted.contains(&op.id);
            prop_assert_eq!(accepted, expected);
            prop_assert_eq!(
                outcome.response.refused.contains(&op.id),
                !expected
            );
            let refusals = outcome
                .response
                .repairs
                .iter()
                .filter(|notice| notice.rule == "permission_refused")
                .count();
            prop_assert_eq!(refusals, usize::from(!expected));
            if expected {
                prop_assert_ne!(room.store.state_fingerprint(), before);
            } else {
                prop_assert_eq!(room.store.state_fingerprint(), before);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 身份凭证与"入室前置"（CHG-2026-007；G-52 的身份那一半）
//
// 这一组守的是"**身份先于权限**"：没有凭证就进不来、进不来就推不动也读不到，
// 而"没配凭证"的部署行为**逐字不变**（否则全仓判据会一起红——那不是安全变严，
// 是把默认值改坏）。
// ---------------------------------------------------------------------------

/// 一个房间：`actor` 配了口令，其余人不配（默认还是"白名单式保护"）。
fn room_with_credential(actor: &str, secret: &str) -> ClientRoom {
    let mut store = crate::credentials::CredentialStore::open();
    store
        .assign(actor, secret)
        .unwrap_or_else(|e| unreachable!("配置必须合法：{e}"));
    ClientRoom::new("room-1", project()).with_credentials(store)
}

/// 用**口令**加入（走"口令 → 摘要"的唯一那条公式）。
fn join_with_secret(actor: &str, secret: &str) -> JoinRoomRequest {
    let mut request = join(actor);
    request.credential = if secret.is_empty() {
        String::new()
    } else {
        crate::credentials::credential_digest(actor, secret)
    };
    request
}

/// **入室检查在登记成员之前**：被拒的加入不留下任何痕迹（尤其不留成员项）。
#[test]
fn a_join_without_the_configured_credential_is_refused_and_registers_nothing() {
    let mut room = room_with_credential("alice", "s3cret");

    for (label, request) in [
        ("不带凭证", join_with_secret("alice", "")),
        ("凭证不对", join_with_secret("alice", "wrong")),
        (
            "拿别人的摘要冒充",
            JoinRoomRequest {
                credential: crate::credentials::credential_digest("bob", "s3cret"),
                ..join("alice")
            },
        ),
    ] {
        let response = room
            .join(&request)
            .unwrap_or_else(|e| unreachable!("被拒不是传输错误：{e}"));
        assert!(
            !response.refused_reason.trim().is_empty(),
            "{label}：必须带上可操作的理由，而不是一句空响应"
        );
        assert!(
            response.refused_reason.contains("alice"),
            "{label}：理由要点名是哪个 actor：{}",
            response.refused_reason
        );
        assert!(
            response.recent_ops.is_empty() && !response.has_more,
            "{label}：被拒就不许带回任何 op（更不许带回半份历史）"
        );
        assert!(
            !response.supports_presence,
            "{label}：被拒时能力位必须为假（不许「半进门」）"
        );
        assert!(
            room.members().is_empty(),
            "{label}：被拒的加入**不许留下成员项** —— 那会变成一个「有角色、没凭证」的成员，\
             接着按角色放行推送"
        );
        assert_eq!(room.audit_len(), 0, "{label}：被拒的加入不进审计流");
    }

    // 带着正确凭证：放行，并且这时才有成员记录。
    let response = room
        .join(&join_with_secret("alice", "s3cret"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        response.refused_reason.is_empty(),
        "凭证正确必须放行：{}",
        response.refused_reason
    );
    assert!(room.members().contains_key("alice"));
    assert!(response.supports_presence, "放行时能力位照常置位");

    // 没配口令的 actor 不受影响（白名单式保护：默认行为不变）。
    assert!(
        room.join(&join("bob"))
            .unwrap_or_else(|e| unreachable!("{e}"))
            .refused_reason
            .is_empty(),
        "没配凭证的 actor 必须照常入室（否则既有判据、时序用例与长跑会一起红）"
    );
}

/// **围墙不能有洞**：受保护的 actor 没入室就推不动、也读不到。
///
/// # 为什么这条比"入室被拒"更重要
///
/// 协议里 `push` / `pull` **各自带 `actor`**，服务端并不要求先 join。
/// 因此只在 `join` 里检查凭证 = 只守住一扇门，而墙上有洞：跳过 join 直接推 op，
/// 甚至冒充一个配了口令的 actor。那样这一整条链就是**看起来在工作的保护**。
#[test]
fn an_impostor_who_never_joined_cannot_push_or_read_as_a_protected_actor() {
    let mut room = room_with_credential("alice", "s3cret");
    let mut session = ClientSession::new("room-1", "alice", project());
    let op = ok(session.set_track(video_track()));
    let before = room.store.state_fingerprint();

    // ① 没入室就推：全部被拒，理由说清"要先加入房间"，且一个字节都不许生效。
    let outcome = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![op.clone()],
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        outcome.response.accepted.is_empty() && outcome.response.refused == vec![op.id.clone()],
        "没入室的推送必须被拒：{:?}",
        outcome.response
    );
    assert!(
        outcome.response.repairs.iter().any(
            |notice| notice.rule == "permission_refused" && notice.message.contains("加入房间")
        ),
        "拒绝理由必须告诉用户下一步做什么：{:?}",
        outcome.response.repairs
    );
    assert_eq!(
        room.store.state_fingerprint(),
        before,
        "没入室的推送不许改权威状态"
    );
    assert!(
        !room.store.seen.contains(&op.key()),
        "它没有被裁决过（连幂等记账都不许留）"
    );

    // ② 没入室就读：**拒绝并且断开**（回一份空历史会被读成"服务端没有更多 op"）。
    let pulled = room.pull(&PullOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        have: Vec::new(),
    });
    assert!(
        matches!(pulled, Err(crate::error::SyncError::Unauthenticated { .. })),
        "没入室不许读到任何 op：{pulled:?}"
    );

    // ③ 入室之后：同一条 op 立刻能生效，读也正常（拒绝不是把 actor 弄坏了）。
    let _ = room
        .join(&join_with_secret("alice", "s3cret"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let outcome = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![op.clone()],
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(outcome.response.accepted, vec![op.id.clone()]);
    let pulled = room
        .pull(&PullOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("入室之后必须读得到：{e}"));
    assert_eq!(pulled.ops.len(), 1);

    // ④ 没配凭证的 actor 保持今天的行为（"直接推也能生效"是既有判据的基础）。
    let mut bob = ClientSession::new("room-1", "bob", project());
    let bob_op = ok(bob.set_track(Track {
        track_id: "v9".to_string(),
        kind: TrackKind::Sequence,
        index: 9,
        locked: false,
        owner_hint: None,
    }));
    let outcome = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "bob".to_string(),
            ops: vec![bob_op.clone()],
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        outcome.response.accepted,
        vec![bob_op.id.clone()],
        "没配凭证的 actor 不许被这条新规则拦住（默认行为不变）"
    );
}

/// 未入室的受保护 actor：**一个别人的光标都拿不到，自己的也不广播出去**。
///
/// presence 这一条刻意"静默"（不报错、不回理由），因此判据必须把"静默"限定成
/// **"什么都没有"**这一种结果 —— 否则静默就等于"悄悄降级"。
#[test]
fn the_presence_of_a_protected_actor_is_neither_relayed_nor_visible_before_admission() {
    let mut room = room_with_credential("alice", "s3cret");
    let _ = room
        .join(&join_with_secret("alice", "s3cret"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let cursor = |actor: &str| Cursor {
        actor: actor.to_string(),
        focus_track_kind: None,
        focus_track_id: None,
        playhead: Rational::micros(1_000),
        at: None,
    };
    // alice（已入室）先广播一次：她自己看不到别人，但她的光标进了扇出表。
    let response = room.presence_update(&PresenceUpdateRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        frames: vec![PresenceFrame {
            room_id: "room-1".to_string(),
            cursor: cursor("alice"),
            sent_at_unix_ms: 1,
        }],
    });
    assert!(response.frames.is_empty());
    assert_eq!(room.presence_len(), 1);

    // carol 没配凭证（不受保护）——她能看到 alice 的光标：这条路径不受影响。
    let response = room.presence_update(&PresenceUpdateRequest {
        room_id: "room-1".to_string(),
        actor: "carol".to_string(),
        frames: Vec::new(),
    });
    assert_eq!(response.frames.len(), 1, "不受保护的 actor 照旧看得到光标");

    // 另一个**受保护但没入室**的 actor：什么都拿不到，而且她的光标也没进去。
    let mut store = crate::credentials::CredentialStore::open();
    store.assign("alice", "s3cret").unwrap_or_default();
    store.assign("dave", "d4ve").unwrap_or_default();
    let mut room = ClientRoom::new("room-1", project()).with_credentials(store);
    let _ = room
        .join(&join_with_secret("alice", "s3cret"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let _ = room.presence_update(&PresenceUpdateRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        frames: vec![PresenceFrame {
            room_id: "room-1".to_string(),
            cursor: cursor("alice"),
            sent_at_unix_ms: 1,
        }],
    });
    let response = room.presence_update(&PresenceUpdateRequest {
        room_id: "room-1".to_string(),
        actor: "dave".to_string(),
        frames: vec![PresenceFrame {
            room_id: "room-1".to_string(),
            cursor: cursor("dave"),
            sent_at_unix_ms: 2,
        }],
    });
    assert!(
        response.frames.is_empty(),
        "没入室的受保护 actor 不许看到任何人的光标（静默只能是「什么都没有」）"
    );
    assert!(
        !room
            .presence_update(&PresenceUpdateRequest {
                room_id: "room-1".to_string(),
                actor: "alice".to_string(),
                frames: Vec::new(),
            })
            .frames
            .iter()
            .any(|frame| frame.cursor.actor == "dave"),
        "没入室的人的光标也不许广播给别人（否则她的位置就成了「可信数据」）"
    );
}

/// **口令不进会话对象**：`ClientSession` 只留摘要（它会被打印、被比较、进失败信息）。
#[test]
fn the_session_keeps_only_the_digest_never_the_secret() {
    let mut session = ClientSession::new("room-1", "alice", project());
    assert!(session.credential_digest().is_empty(), "默认不带凭证");
    session.set_credential_secret("s3cret");
    assert_eq!(
        session.credential_digest(),
        crate::credentials::credential_digest("alice", "s3cret")
    );
    let described = format!("{session:?}");
    assert!(
        !described.contains("s3cret"),
        "会话的 Debug 输出里不许出现口令（它会被打进日志与失败信息）"
    );
    // 加入请求里带的是摘要。
    assert_eq!(
        session.join_request().credential,
        crate::credentials::credential_digest("alice", "s3cret")
    );
    // 空口令 = 不带凭证（不是"一个空口令的摘要"）。
    session.set_credential_secret("   ");
    assert!(session.credential_digest().is_empty());
    assert!(session.join_request().credential.is_empty());
}

/// **被拒的加入在客户端侧是一条可操作的错误，而且什么都没改**（不许"半进门"）。
#[test]
fn join_via_surfaces_a_refusal_as_an_actionable_error_without_changing_anything() {
    let room = room_with_credential("alice", "s3cret");
    let mut link = InMemoryTransport::connected_to(room.clone());
    let mut session = ClientSession::new("room-1", "alice", project());
    let before_fingerprint = session.confirmed_fingerprint();
    let before_seen = session.have().len();

    let refused = session.join_via(&mut link);
    let reason = match refused {
        Err(crate::error::SyncError::Unauthenticated { reason }) => reason,
        other => unreachable!("没带凭证必须得到 Unauthenticated（而不是 {other:?}）"),
    };
    assert!(reason.contains("alice"), "{reason}");
    assert!(
        !session.presence_supported(),
        "被拒之后能力位不许被置上（那就是「半进门」）"
    );
    assert_eq!(session.confirmed_fingerprint(), before_fingerprint);
    assert_eq!(session.have().len(), before_seen);

    // 带上正确口令：同一条会话、同一条连接，立刻加入成功。
    session.set_credential_secret("s3cret");
    assert!(session.join_via(&mut link).is_ok(), "凭证正确必须能加入");
    assert!(session.presence_supported());
}

// ---------------------------------------------------------------------------
// 会话：乐观意图 / 离线续编 / 重连合并
// ---------------------------------------------------------------------------

#[test]
fn local_edit_is_visible_immediately_but_stays_pending() {
    // 乐观意图：合成视图立刻可见，已确认状态不变，pending 计数为 1。
    let (mut session, _room) = session_and_room("alice");
    let _ = session.insert_clip(
        clip("c1", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    );
    assert_eq!(session.stats().pending, 1, "本地编辑必须进待确认队列");
    assert_eq!(session.stats().acked, 0);
    assert!(
        session.compose().timeline.clips.contains_key("c1"),
        "合成视图必须立刻包含这条编辑（否则用户会看到卡顿）"
    );
    assert!(
        !session.confirmed.timeline.clips.contains_key("c1"),
        "已确认状态在服务端确认前不该包含它"
    );
}

#[test]
fn server_echo_moves_intent_from_pending_to_acked_and_keeps_the_state() {
    let (mut session, mut room) = session_and_room("alice");
    let op = ok(session.insert_clip(
        clip("c1", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![op.clone()],
    });
    let outcome = session.apply_remote(&op);
    // 注意：`status` 是**已确认内核**的视角 —— 乐观编辑已经本地生效过，
    // 所以服务端回声在那一侧会看到 `Duplicate`（幂等命中），这是正确行为。
    // 会话层面的语义看 `confirmed`：这条意图是否已被服务端接受。
    assert!(
        outcome.confirmed,
        "服务端回声必须把这条意图标为已确认（status={:?}）",
        outcome.status
    );
    assert_eq!(session.stats().pending, 0, "确认后待确认数必须归零");
    assert_eq!(session.stats().acked, 1);
    assert!(
        session.confirmed.timeline.clips.contains_key("c1"),
        "确认必须应用到已确认状态 —— 只从 pending 摘掉会造成『确认后画面回退』"
    );
    assert_eq!(
        session.confirmed_fingerprint(),
        room.store.state_fingerprint(),
        "客户端已确认状态必须与服务端逐字节一致"
    );
}

#[test]
fn rejected_op_is_visible_not_silently_dropped() {
    // 服务端明确拒绝（目标不存在）：必须进 rejected 并带可见说明，绝不静默吞掉。
    let (mut session, _room) = session_and_room("alice");
    let mut clock = LogicalClock::new(50, "alice", 50);
    clock.seq = 50;
    let op = draftlink_model::envelope(
        OpId::new(clock),
        "room-1",
        "0.1.0",
        // 目标片段不存在 → 内核会暂缓/拒绝。
        draftlink_model::Operation::TrimClip(draftlink_model::TrimClipOp {
            clip_id: "does-not-exist".to_string(),
            new_source_in: Rational::micros(0),
            new_source_out: Rational::micros(1000),
            ripple: false,
        }),
    );
    session.queue(op.clone());
    assert_eq!(session.stats().pending, 1);
    let outcome = session.apply_remote(&op);
    assert_eq!(
        outcome.status,
        draftlink_model::OpStatus::Rejected,
        "目标不存在的裁剪必须被拒绝"
    );
    assert_eq!(
        session.stats().pending,
        0,
        "被拒绝的 op 不该永远挂在 pending"
    );
    assert_eq!(session.stats().rejected, 1);
    let notice = session.rejected.first().map(|(_, n)| n.rule.clone());
    assert!(
        notice.is_some(),
        "被拒绝的意图必须带一条可见说明（§1.2 修复可见化）"
    );
}

#[test]
fn a_terminally_refused_op_is_reported_and_settles_the_intent() {
    // **B-51 / CHG-2026-003**：服务端**终局拒绝**的 op 必须在推送响应里被点名 ——
    // 它既不进 `accepted`，也**不会**随补发回来（补发只取服务端生效过的 op，
    // 否则会变成"每轮都收到同一条永远不生效的 op"的永动机）。少了这条通道，
    // 发起端的意图就永久挂在待确认队列里：界面上是"改了没反应，也没说为什么"。
    let (mut session, room) = session_and_room("alice");
    let mut link = InMemoryTransport::connected_to(room);

    // 工程级属性写入：内核按 G-56 判 `Refused`（终局拒绝，重试也不会成立）。
    let target = project().project_id.clone();
    let op = draftlink_model::envelope(
        OpId::new(LogicalClock::new(60, "alice", 60)),
        "room-1",
        "0.1.0",
        draftlink_model::Operation::SetProperty(draftlink_model::SetPropertyOp {
            target_id: target,
            key: "frame_rate".to_string(),
            value: serde_json::json!({ "num": 30, "den": 1 }),
        }),
    );
    session.queue(op.clone());
    assert_eq!(session.stats().pending, 1, "本地编辑先乐观入队");

    let accepted = session
        .flush_to(&mut link)
        .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
    assert_eq!(accepted, 0, "终局拒绝的 op 不该被算作『已接受』");
    assert_eq!(
        session.stats().pending,
        0,
        "终局拒绝必须**当场结清**意图 —— 否则零阻塞（B1 硬判据）在真实客户端路径上不成立"
    );
    assert_eq!(
        session.stats().rejected,
        1,
        "被终局拒绝的意图必须进拒绝明细（修复必须可见）"
    );
    let rule = session
        .rejected
        .first()
        .map(|(_, notice)| notice.rule.clone());
    assert_eq!(
        rule.as_deref(),
        Some("server_refused_op"),
        "可见原因必须点名『服务端终局拒绝』，而不是含混的『被拒绝』"
    );
    assert!(
        session
            .rejected
            .first()
            .is_some_and(|(_, notice)| notice.message.contains("重试也不会变")),
        "说明里必须写清『重试无意义』—— 否则用户会一直重试"
    );
}

#[test]
fn a_deferred_op_stays_pending_and_is_not_reported_as_refused() {
    // **暂缓（`Rejected`）不是终局拒绝**：它还在等依赖，客户端应当保留意图并重推。
    // 这一条与上一条构成一对：把两者混为一谈，就会在"目标稍后到达"的场合
    // 把用户的编辑**静默丢掉**（比挂着更糟）。
    let (mut session, room) = session_and_room("alice");
    let mut link = InMemoryTransport::connected_to(room);

    let op = draftlink_model::envelope(
        OpId::new(LogicalClock::new(61, "alice", 61)),
        "room-1",
        "0.1.0",
        // 目标片段**尚不存在**：内核暂缓它，等目标到达（依赖可能稍后才来）。
        draftlink_model::Operation::TrimClip(draftlink_model::TrimClipOp {
            clip_id: "not-yet".to_string(),
            new_source_in: Rational::micros(0),
            new_source_out: Rational::micros(1_000),
            ripple: false,
        }),
    );
    session.queue(op.clone());

    let accepted = session
        .flush_to(&mut link)
        .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
    assert_eq!(accepted, 0, "暂缓的 op 不算已接受");
    assert_eq!(
        session.stats().pending,
        1,
        "暂缓的 op 必须**留在待确认队列**（它还在等依赖，重推才可能推进）"
    );
    assert_eq!(
        session.stats().rejected,
        0,
        "暂缓不是拒绝：不该进拒绝明细（否则用户会以为要重做）"
    );
}

#[test]
fn a_server_side_repair_is_visible_at_push_time_and_never_counted_twice() {
    // **G-68 / CHG-2026-005**：推送响应里的 `repairs` 是服务端对"我刚推上去的那条 op"
    // 的裁决。它必须在**推送那一刻**进入可见通道（UI 读的正是 `confirmed.repairs`），
    // 而不是等到拉回回声、由本地重放"顺便"算出来。
    //
    // 两者的区别就是用户看到的东西：修复**晚到一轮**时，发起端会先经历一段
    // "我的编辑没了、也没有任何解释"。而"最终看得见"这条弱判据**当天就成立** ——
    // 所以这条判据必须落在**时刻**上，不能落在"最后有没有"。
    //
    // 现场是一条真实的分歧：时间型轨道上已经有一条别人的片段（alice **已经知道它**，
    // 不是夹具造出来的信息差），alice 在**同一时刻**再插一条 ⇒ 服务端必须把其中一条
    // 推后，并把这条修复随推送响应带回。
    let mut room = ClientRoom::new("room-1", project());
    let mut seed = ClientSession::new("room-1", "bob", project());
    let track_op = ok(seed.set_track(timed_track()));
    let bob_clip = ok(seed.insert_clip(
        clip("b1", "t1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    for op in [track_op.clone(), bob_clip.clone()] {
        let _ = room.push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "bob".to_string(),
            ops: vec![op],
        });
    }

    let mut session = ClientSession::new("room-1", "alice", project());
    let _ = session.apply_remote(&track_op);
    let _ = session.apply_remote(&bob_clip);
    let total_before = session.confirmed.repairs_total;

    let mine = ok(session.insert_clip(
        clip("a1", "t1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let mut link = FaultyLink::new(room);
    let accepted = session
        .flush_to(&mut link)
        .unwrap_or_else(|e| unreachable!("推送不该失败：{e}"));
    assert_eq!(accepted, 1, "alice 那条插入必须被服务端接受");

    let at_push_time = session.confirmed.repairs.len();
    assert!(
        session.confirmed.repairs_total > total_before,
        "服务端裁决出的修复项必须在推送那一刻落地（G-68），实际明细 = {:?}",
        session.confirmed.repairs
    );
    // 判据落在**那一条**上，而不是"总条数 +N"：服务端对同一条 op 可以合法地报多条
    // （实测这条插入报了 `sequence_order_changed` 与 `overlap_push_back`），
    // 把增量写死成常数会把判据变成"规则的条数不许变"—— 那不是这条要守的东西。
    let notice = session
        .confirmed
        .repairs
        .iter()
        .find(|notice| notice.op_id == mine.id && notice.rule == "overlap_push_back")
        .unwrap_or_else(|| {
            unreachable!(
                "服务端把 b1 推后这件事必须**当场可见**，实际明细 = {:?}",
                session.confirmed.repairs
            )
        });
    assert!(
        notice.message.contains("b1"),
        "修复项必须点名被推后的片段，实际：{}",
        notice.message
    );
    assert_eq!(session.stats().pending, 0, "被接受的意图必须离开待确认队列");
    let total_after_push = session.confirmed.repairs_total;

    // 拉回声：本地重放**同一条** op 会算出**一模一样**的通知。
    // 两条路径说的是同一件事，因此明细里只许留下一条、累计数只许加一次 ——
    // 否则"当场可见"就变成了"同一件事在提示条里出现两次"。
    let pulled = session
        .pull_missing(&mut link)
        .unwrap_or_else(|e| unreachable!("补拉不该失败：{e}"));
    assert!(
        pulled >= 1,
        "自己的回声也算『缺』（已确认状态的唯一入口是服务端回声，见 B-24）"
    );
    assert_eq!(
        session.confirmed.repairs.len(),
        at_push_time,
        "回声重放不得让同一条修复在明细里出现两次，实际明细 = {:?}",
        session.confirmed.repairs
    );
    assert_eq!(
        session.confirmed.repairs_total, total_after_push,
        "`repairs_total` 也不得把同一条修复计两次"
    );

    // 终态：服务端裁决出的布局（a1 在 0、b1 被推到 1s）必须逐字段落到客户端。
    assert_eq!(
        session.confirmed.timeline.clips.get("b1").map(|c| c.start),
        Some(Rational::micros(1_000_000)),
        "被推后的片段必须停在服务端裁决的位置"
    );
    assert_eq!(
        session.confirmed.timeline.clips.get("a1").map(|c| c.start),
        Some(Rational::ZERO),
        "发起端自己的片段停在自己的意图位置"
    );
    assert_eq!(
        session.confirmed_fingerprint(),
        link.backend.store.state_fingerprint(),
        "推送 + 补拉之后，客户端已确认状态必须与服务端逐字节一致（零丢失的强判据）"
    );
}

#[test]
fn offline_edits_are_all_merged_after_reconnect() {
    // WS2-02 的判据：断网期间的改动 100% 合并。
    let (mut session, mut room) = session_and_room("alice");
    let mut link = FaultyLink::new(room.clone());

    // 先在线建两条，让"已确认"里有点东西。
    let base = ok(session.insert_clip(
        clip("c0", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let _ = link.push_ops(PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![base.clone()],
    });
    let _ = session.apply_remote(&base);

    // 断网：**两端都要断** —— 会话知道"我离线了"（决定 op 的来源标记），
    // 链路知道"消息送不出去"（决定暂存）。只断一边就测不到真实的离线语义。
    session.set_connected(false);
    link.transport.set_connected(false);

    let mut offline = Vec::new();
    for i in 0..20u64 {
        let op = ok(session.set_property(
            "c0",
            format!("take-{}", i + 1),
            serde_json::Value::String(format!("take-{}", i + 1)),
        ));
        offline.push(op);
    }
    assert_eq!(
        session.stats().offline_ops_created,
        20,
        "离线期创建的 op 必须被记为 offline（判据 offline_ops_created）"
    );
    assert_eq!(session.stats().pending, 20);

    // 断网期间"推送"：链路暂存、不报错、pending 不变。
    let pushed = session
        .flush_to(&mut link)
        .unwrap_or_else(|e| unreachable!("断线推送不该失败：{e}"));
    assert_eq!(pushed, 0, "断线期间不该有任何 op 被接受");
    assert_eq!(
        session.stats().pending,
        20,
        "断线期间的 op 必须留在待确认队列（『没送到』≠『被拒绝』）"
    );
    assert_eq!(link.transport.held_count(), 20);

    // 重连：**两边都恢复**，放行暂存 + 重新加入 + 补发 + 再拉一次。
    session.set_connected(true);
    link.transport.set_connected(true);
    let released = link.transport.flush();
    assert_eq!(released.len(), 20);
    let response = link
        .backend
        .handle_push(PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: released,
        })
        .unwrap_or_else(|e| unreachable!("重连补发必须成功：{e}"));
    assert_eq!(response.accepted.len(), 20, "20 条离线改动必须全部被接受");
    session.acknowledge(&response.accepted);
    // 补发的 op 也要进"已确认状态"，否则客户端会一直看不到它们。
    for op in &offline {
        let _ = session.apply_remote(op);
    }

    assert_eq!(session.stats().pending, 0, "重连后不该有 pending 残留");
    assert_eq!(
        session.stats().offline_ops_merged,
        20,
        "离线改动必须 100% 合并"
    );
    assert_eq!(
        session
            .confirmed
            .timeline
            .clips
            .get("c0")
            .and_then(|c| c.properties.iter().find(|p| p.key == "take-20"))
            .map(|p| p.value.clone()),
        Some(serde_json::Value::String("take-20".to_string())),
        "最后一次离线写必须生效（LWW）"
    );
    assert_eq!(
        session.confirmed_fingerprint(),
        link.backend.store.state_fingerprint(),
        "重连合并后客户端已确认状态必须与服务端逐字节一致（零丢失的强判据）"
    );

    room = link.backend;
    let _ = room;
}

#[test]
fn two_replicas_converge_under_injected_reordering() {
    // 乱序 + 重复投递下，两个副本的**已确认状态**必须逐字节一致。
    let mut room = ClientRoom::new("room-1", project());
    let mut alice = ClientSession::new("room-1", "alice", project());
    let mut bob = ClientSession::new("room-1", "bob", project());

    let track_op = ok(alice.set_track(video_track()));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![track_op.clone()],
    });

    // alice 插 c1 锚尾；bob 插 c2 锚尾（并发）。
    let a1 = ok(alice.insert_clip(
        clip("c1", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let b1 = ok(bob.insert_clip(
        clip("c2", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![a1.clone()],
    });
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "bob".to_string(),
        ops: vec![b1.clone()],
    });

    // alice 以 [track, a1, b1] 到达；bob 以 [b1, track, a1] 到达（乱序）。
    let _ = alice.apply_remote(&track_op);
    let _ = alice.apply_remote(&a1);
    let _ = alice.apply_remote(&b1);
    let _ = bob.apply_remote(&b1);
    let _ = bob.apply_remote(&track_op);
    let _ = bob.apply_remote(&a1);

    assert_eq!(
        alice.confirmed_fingerprint(),
        bob.confirmed_fingerprint(),
        "乱序到达下两端必须收敛"
    );
    assert_eq!(
        alice.confirmed_fingerprint(),
        room.store.state_fingerprint(),
        "客户端已确认状态必须与服务端一致"
    );
    assert_eq!(alice.stats().pending, 0);
    assert_eq!(bob.stats().pending, 0);
}

#[test]
fn pull_returns_only_missing_ops_and_confirms_them() {
    let mut room = ClientRoom::new("room-1", project());
    let mut alice = ClientSession::new("room-1", "alice", project());
    let track_op = ok(alice.set_track(video_track()));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![track_op.clone()],
    });
    let c1 = ok(alice.insert_clip(
        clip("c1", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let _ = room.push(&PushOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        ops: vec![c1.clone()],
    });

    let mut bob = ClientSession::new("room-1", "bob", project());
    let _ = bob.apply_remote(&track_op);
    let response = room
        .pull(&PullOpsRequest {
            room_id: "room-1".to_string(),
            actor: "bob".to_string(),
            have: bob.have(),
        })
        .unwrap_or_else(|e| unreachable!("拉取必须成功：{e}"));
    assert_eq!(response.ops.len(), 1, "只该补回缺失的那一条");
    for op in &response.ops {
        let _ = bob.apply_remote(op);
    }
    assert_eq!(
        bob.confirmed_fingerprint(),
        room.store.state_fingerprint(),
        "补回之后必须与服务端一致"
    );
}

#[test]
fn in_memory_transport_latency_is_step_based_and_deterministic() {
    // 延迟用逻辑步数表达：同一份输入跑两次，投递时机逐字节相同。
    let build = || {
        let mut link = FaultyLink::new(ClientRoom::new("room-1", project()));
        link.transport.set_latency_steps(2);
        let mut seed = ClientSession::new("room-1", "alice", project());
        let track_op = ok(seed.set_track(video_track()));
        let _ = link.push_ops(PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![track_op],
        });
        link
    };
    let mut a = build();
    let mut b = build();
    assert_eq!(a.transport.in_flight_count(), 1);
    assert!(a.transport.advance().is_empty(), "延迟 2 步：第 1 步不投递");
    assert!(a.transport.advance().is_empty(), "延迟 2 步：第 2 步不投递");
    assert_eq!(a.transport.advance().len(), 1, "第 3 步才投递");
    // 同一脚本两次结果一致（确定性）。
    let _ = b.transport.advance();
    let _ = b.transport.advance();
    assert_eq!(b.transport.advance().len(), 1);
}

#[test]
fn dedup_set_never_drops_a_legitimate_op_out_of_order() {
    // 这条守的是"用 max(seq) 去重"那个经典错误：seq=3 先到不能导致 seq=2 被误判为重复。
    let mut dedup = crate::dedup::DedupSet::new();
    let three = draftlink_model::OpKey {
        actor: "alice".to_string(),
        seq: 3,
    };
    let two = draftlink_model::OpKey {
        actor: "alice".to_string(),
        seq: 2,
    };
    assert!(dedup.insert(&three), "第一次见到 seq=3");
    assert!(
        dedup.insert(&two),
        "seq=2 后到仍是**首次见到**，必须被接受（用 max(seq) 判定会在这里丢 op）"
    );
    assert!(!dedup.insert(&three), "重复投递 seq=3");
}

// ---------------------------------------------------------------------------
// 零阻塞：**同字段竞争**下的"已裁决"必须都算已接受（B-44）
// ---------------------------------------------------------------------------

/// **"想做的是已经做过的事"也必须回复已接受**（B-44）。
///
/// # 这条判据守的是什么
///
/// `OpStatus::Duplicate` 有**两个**来源，而服务端必须对两者一视同仁：
///
/// 1. 同一条 op 重复投递（幂等命中）；
/// 2. 这条 op 想做的是**已经做过的事** —— 重复删除同一个片段、
///    在同一字段的 LWW 竞争里败给一条更新的写入。它的键**从未进过
///    `applied`**（状态本来就是它想要的样子，没有任何字段被改写）。
///
/// 第一版只判 `applied`，于是第 2 类既不生效、也不被回复成已接受 ——
/// 客户端于是把它**永远**留在待确认队列里。界面上表现为"我这次编辑一直没被确认"，
/// 而"没被确认"与"还没送到"是两件事（§1.2 修复必须可见的反面）。
/// 直接后果：**B1 的"零阻塞"判据在真实并发下不成立。**
///
/// # 为什么既有判据抓不到它（这一点比缺陷本身更值得记）
///
/// 已经有的那条"三类并发编辑"判据（`mixed_edit_kinds_still_converge...`）
/// 让三端对同一片段做**不同类**的编辑（裁剪 / 移动 / 删除）。那三类各有独立的
/// 决胜时钟（`cut_clock` / `place_clock` / 墓碑），谁也压不过谁 ——
/// 三条**全部 `Applied`**。于是"零阻塞"这条断言从来没有在真正的竞争下被检查过：
/// 它检查的是"三个人各干各的"，而不是"三个人抢同一个字段"。
#[test]
fn a_new_op_whose_effect_was_already_done_is_still_accepted() {
    let (mut alice, mut room) = session_and_room("alice");

    // 起点：alice 插入一条片段并推上去（作为后续争抢的目标）。
    let insert = ok(alice.insert_clip(
        clip("c1", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    let seeded = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![insert.clone()],
        })
        .unwrap_or_else(|e| unreachable!("插入推送失败：{e}"));
    assert_eq!(
        seeded.response.accepted,
        vec![insert.id.clone()],
        "起点插入必须生效"
    );

    // bob 与 carol **并发**删除同一个片段：两条不同的 op，效果完全相同。
    let mut bob = ClientSession::new("room-1", "bob", project());
    let mut carol = ClientSession::new("room-1", "carol", project());
    for session in [&mut bob, &mut carol] {
        let _ = session.apply_remote(&insert);
    }
    let bob_delete = ok(bob.delete_clip("c1", DeletePolicy::Eager, 0));
    let carol_delete = ok(carol.delete_clip("c1", DeletePolicy::Eager, 0));
    assert_ne!(
        bob_delete.id, carol_delete.id,
        "两条删除必须是**不同的** op（否则测的是幂等重复投递，不是同字段竞争）"
    );

    // bob 先到：它是第一个删除，必须生效。
    let first = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "bob".to_string(),
            ops: vec![bob_delete.clone()],
        })
        .unwrap_or_else(|e| unreachable!("bob 推送失败：{e}"));
    assert_eq!(
        first.response.accepted,
        vec![bob_delete.id.clone()],
        "第一条删除必须生效"
    );
    bob.acknowledge(&first.response.accepted);
    assert_eq!(bob.stats().pending, 0, "bob 的删除应当已确认");

    // carol 后到：效果是"已经删过了" —— **仍然必须被回复成已接受**。
    let second = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "carol".to_string(),
            ops: vec![carol_delete.clone()],
        })
        .unwrap_or_else(|e| unreachable!("carol 推送失败：{e}"));
    assert_eq!(
        second.response.accepted,
        vec![carol_delete.id.clone()],
        "「想做的是已经做过的事」没有被回复成已接受 —— carol 的待确认队列永远清不空，\
         于是「零阻塞」在真实并发下不成立"
    );
    carol.acknowledge(&second.response.accepted);
    assert_eq!(
        carol.stats().pending,
        0,
        "服务端裁决过、审计流里也有它，客户端却仍然把它算作未确认"
    );

    // 幂等重复投递（同一个 opId 再投一次）也必须仍然被接受。
    let again = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "carol".to_string(),
            ops: vec![carol_delete.clone()],
        })
        .unwrap_or_else(|e| unreachable!("carol 重复推送失败：{e}"));
    assert_eq!(
        again.response.accepted,
        vec![carol_delete.id.clone()],
        "重复投递必须仍然回复已接受（否则重连后 pending 归零这条判据达不到）"
    );

    // 但"目标还不存在"（被暂缓）的那一类**不能**被回复成已接受：
    // 它要留在客户端待确认队列里等依赖到达。否则改动会被静默丢弃。
    let mut dave = ClientSession::new("room-1", "dave", project());
    let orphan = ok(dave.set_property(
        "never-inserted",
        "opacity",
        serde_json::json!({ "v": "0.5" }),
    ));
    let deferred = room
        .push(&PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "dave".to_string(),
            ops: vec![orphan.clone()],
        })
        .unwrap_or_else(|e| unreachable!("dave 推送失败：{e}"));
    assert!(
        deferred.response.accepted.is_empty(),
        "目标不存在的 op 被回复成已接受了 —— 它还没生效，客户端不该把它摘掉（暂缓 ≠ 送达）"
    );
}

// ---------------------------------------------------------------------------
// 拒绝记账：唯一一条路径（`refuse_intent`，B-40 的同一条纪律）
// ---------------------------------------------------------------------------

/// **一条意图被拒绝：移出待确认队列 + 记下可见原因，两步一次做完**。
///
/// # 这条判据守的是什么
///
/// 线格式的推送响应只有 `{ accepted, repairs }` —— 客户端能直接知道"哪些被接受"，
/// 而"哪些被拒绝"只能从**没出现在 `accepted` 里、却带回了修复项**推出来。
/// 于是"拒绝"在客户端侧必然是两步。早先这两步散在调用点（外壳自己
/// `pending.retain(..)` 再 `remember_rejection(..)`），而**散开的记账迟早会漏一半**
/// —— B-40 就是这么来的：外壳直接 `rejected.push(..)`，绕过累计计数，
/// `sync_status().rejected` 恒为 0 而明细里有记录。
///
/// 这条判据把"两步必须一起发生"钉死：**只做其中一步**（只摘队列、或只记原因）
/// 都会被它判出来。
#[test]
fn refusing_an_intent_removes_it_from_pending_and_records_the_reason_in_one_step() {
    let (mut alice, _room) = session_and_room("alice");

    // 造一条待确认意图（在线编辑 → 进 pending）。
    let op = ok(alice.insert_clip(
        clip("c-refused", "v1", 0, 1_000_000),
        Anchor::tail(),
        DeletePolicy::Recycle,
    ));
    assert_eq!(alice.stats().pending, 1, "编排：它应当在待确认队列里");
    assert_eq!(alice.stats().rejected, 0);

    let removed = alice.refuse_intent(&op, rejection_notice(&op));
    assert!(removed, "它本来就在待确认队列里，应当报告摘掉了");
    assert_eq!(
        alice.stats().pending,
        0,
        "被拒绝的意图**必须**离开待确认队列 —— 否则它会永远显示成「改了没生效」（阻塞）"
    );
    assert_eq!(
        alice.stats().rejected,
        1,
        "被拒绝的意图必须计入累计拒绝数 —— 少了它，界面上就只剩明细而没有总数（B-40）"
    );
    assert_eq!(
        alice.rejected.first().map(|(_, n)| n.rule.as_str()),
        Some("undo_actor_mismatch"),
        "明细里必须留下**内核给的那条**原因，而不是调用点自己编的一句话"
    );

    // 幂等：再拒一次同一条，不该凭空多出一条待确认意图要摘。
    let again = alice.refuse_intent(&op, rejection_notice(&op));
    assert!(!again, "同一条已经不在队列里，第二次应当报告「没摘到」");
    assert_eq!(alice.stats().pending, 0, "重复拒绝不得改变待确认数");
    assert_eq!(
        alice.stats().rejected,
        2,
        "但累计拒绝数仍然递增 —— 服务端确实又裁决了一次（口径是「被拒了几次」）"
    );
}

/// 内核会给出的那条拒绝原因（规则名不变，因为它已经登记进 `README` §1.7）。
fn rejection_notice(op: &draftlink_model::Op) -> draftlink_model::RepairNotice {
    draftlink_model::RepairNotice::with_diff(
        op.id.clone(),
        "undo_actor_mismatch",
        "撤销只能作用于本人的操作，已忽略",
        op.kind_name().to_string(),
        "rejected",
    )
}

/// 解开会话编辑的 `SyncResult`：测试里失败就该立刻炸，且要带上原因。
fn ok(op: crate::error::SyncResult<draftlink_model::Op>) -> draftlink_model::Op {
    op.unwrap_or_else(|e| unreachable!("会话编辑不该失败：{e}"))
}

// ---------------------------------------------------------------------------
// Presence 过真实后端（CHG-2026-002）：**扇出有界、且绝不碰权威状态**
// ---------------------------------------------------------------------------

/// 造一个光标。
fn presence_cursor(actor: &str, playhead_micros: i64) -> crate::message::Cursor {
    crate::message::Cursor {
        actor: actor.to_string(),
        focus_track_kind: None,
        focus_track_id: Some("track-video-1".to_string()),
        playhead: draftlink_model::Rational::micros(playhead_micros),
        at: None,
    }
}

/// **两个会话共享一个房间时，光标真的互相可见；而房间的权威状态分毫未动。**
///
/// # 这条判据的两半各守一件事
///
/// - **可见**：扇出真的走通了（不是"通道自己跟自己说话"）。夹具自检也很重要：
///   先证明 alice 的编辑 bob 能看到 —— 否则"共享一个房间"可能只是看起来共享
///   （B-35 的教训：`clone()` 出来的两个房间各自演化，测试却全绿）；
/// - **未动**：`audit_len` 与状态指纹逐字节不变。presence 与 op 通路的边界
///   不能靠"我们没写那行代码"来保证 —— 它必须是**判据**，因为这条边界一旦破了，
///   后果是"用光标就能改别人的工程"。
#[test]
fn cursors_are_visible_across_sessions_without_touching_the_authoritative_state() {
    let (_seed, room) = session_and_room("alice");
    let room = std::rc::Rc::new(std::cell::RefCell::new(room));

    // 两个会话接同一个房间（**同一份**后端，不是两份克隆）。
    let mut alice = ClientSession::new("room-1", "alice", project());
    let mut bob = ClientSession::new("room-1", "bob", project());

    // 夹具自检：alice 的一次编辑，bob 必须能看到（先通过这一条，后面的
    // "光标可见"才有意义）。
    let op = ok(alice.set_track(video_track()));
    let response = room
        .borrow_mut()
        .handle_push(PushOpsRequest {
            room_id: "room-1".to_string(),
            actor: "alice".to_string(),
            ops: vec![op.clone()],
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(response.accepted.len(), 1, "夹具自检：编辑必须被接受");

    let mut alice_link = InMemoryTransport::connected_to(SharedRoom(std::rc::Rc::clone(&room)));
    let mut bob_link = InMemoryTransport::connected_to(SharedRoom(std::rc::Rc::clone(&room)));
    assert!(
        alice.join_via(&mut alice_link).is_ok(),
        "alice 必须能加入房间"
    );
    assert!(
        alice.presence_supported(),
        "进程内后端同样必须自报支持 presence（能力位与真实服务端同源）"
    );
    assert!(bob.join_via(&mut bob_link).is_ok());

    let audit_before = room.borrow().audit_len();
    let fingerprint_before = room.borrow().store.state_fingerprint();

    // alice 发一次光标。
    let outcome = alice
        .publish_presence(presence_cursor("alice", 500_000), 1_000, &mut alice_link)
        .unwrap_or_else(|e| unreachable!("alice 发布失败：{e}"));
    assert_eq!(outcome, crate::session::PresencePublish::Sent { others: 0 });

    // bob 发布一次（他会带回 alice 的光标）。
    let outcome = bob
        .publish_presence(presence_cursor("bob", 900_000), 1_000, &mut bob_link)
        .unwrap_or_else(|e| unreachable!("bob 发布失败：{e}"));
    assert_eq!(
        outcome,
        crate::session::PresencePublish::Sent { others: 1 },
        "bob 必须看到 alice 的光标（这正是 G-59 要修的那件事）"
    );
    let seen = bob.visible_cursors();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen.first().map(|f| f.cursor.actor.as_str()), Some("alice"));
    assert_eq!(
        seen.first().map(|f| f.cursor.playhead),
        Some(draftlink_model::Rational::micros(500_000))
    );
    assert!(
        alice.visible_cursors().is_empty(),
        "alice 还没请求过 ⇒ 她的视图里不该凭空出现 bob"
    );

    // **权威状态分毫未动**：审计流长度与状态指纹逐字节相同。
    assert_eq!(
        room.borrow().audit_len(),
        audit_before,
        "光标绝不能进审计流 —— 审计流只记权威变更（§5.3）"
    );
    assert_eq!(
        room.borrow().store.state_fingerprint(),
        fingerprint_before,
        "光标绝不能改变权威状态指纹（presence 不参与收敛）"
    );

    // 离开会清掉扇出表里的位置（防幽灵光标）。
    assert!(room.borrow_mut().presence_leave("alice"));
    assert_eq!(room.borrow().presence_len(), 1, "只剩 bob");
}

/// 把一个 `Rc<RefCell<ClientRoom>>` 当成 `Backend`：让两个会话**真的**共享一份房间。
///
/// 直接用 `room.clone()` 会得到两份各自演化的副本，而那种夹具会**静默地**
/// 让所有跨端判据失去意义（B-35 就是这么来的）。
struct SharedRoom(std::rc::Rc<std::cell::RefCell<ClientRoom>>);

impl Backend for SharedRoom {
    fn handle_join(
        &mut self,
        request: JoinRoomRequest,
    ) -> crate::error::SyncResult<crate::message::JoinRoomResponse> {
        self.0.borrow_mut().handle_join(request)
    }

    fn handle_push(
        &mut self,
        request: PushOpsRequest,
    ) -> crate::error::SyncResult<crate::message::PushOpsResponse> {
        self.0.borrow_mut().handle_push(request)
    }

    fn handle_pull(
        &mut self,
        request: PullOpsRequest,
    ) -> crate::error::SyncResult<crate::message::PullOpsResponse> {
        self.0.borrow_mut().handle_pull(request)
    }

    fn handle_presence(
        &mut self,
        request: crate::message::PresenceUpdateRequest,
    ) -> crate::error::SyncResult<crate::message::PresenceUpdateResponse> {
        self.0.borrow_mut().handle_presence(request)
    }

    fn room_id(&self) -> Option<String> {
        Some(self.0.borrow().room_id.clone())
    }
}

/// **服务端没自报支持时，一个字节都不发**（CHG-2026-002 的兼容性判据）。
///
/// 这条守的是**最难查的一种事故**：新客户端对旧服务端发标签 4 ⇒ 旧服务端判
/// "不认识的帧"并**终止连接** ⇒ 用户看到"我连不上了"，而没有任何线索指向"光标"。
///
/// 判据的做法：用一条**记录调用**的传输，断言 `presence()` **从未被调用**。
/// 只断言返回值是 `Unsupported` 是不够的 —— 那不能排除"先发了一帧、再报不支持"。
#[test]
fn publishing_presence_to_a_server_that_never_advertised_it_sends_nothing() {
    #[derive(Default)]
    struct CountingTransport {
        presence_calls: usize,
        other_calls: usize,
    }
    impl Transport for CountingTransport {
        fn join(
            &mut self,
            _request: JoinRoomRequest,
        ) -> crate::error::SyncResult<crate::message::JoinRoomResponse> {
            self.other_calls += 1;
            Err(crate::error::SyncError::NotConnected {
                room_id: "room-1".to_string(),
            })
        }
        fn push_ops(
            &mut self,
            _request: PushOpsRequest,
        ) -> crate::error::SyncResult<crate::message::PushOpsResponse> {
            self.other_calls += 1;
            Err(crate::error::SyncError::NotConnected {
                room_id: "room-1".to_string(),
            })
        }
        fn pull_ops(
            &mut self,
            _request: PullOpsRequest,
        ) -> crate::error::SyncResult<crate::message::PullOpsResponse> {
            self.other_calls += 1;
            Err(crate::error::SyncError::NotConnected {
                room_id: "room-1".to_string(),
            })
        }
        fn presence(
            &mut self,
            _request: crate::message::PresenceUpdateRequest,
        ) -> crate::error::SyncResult<crate::message::PresenceUpdateResponse> {
            self.presence_calls += 1;
            Err(crate::error::SyncError::Transport {
                message: "不该被调用".to_string(),
            })
        }
    }

    // 从未 join 过的会话：能力位的缺省值是 `false`（刻意的方向 ——
    // 猜错的代价不对称，见 `ClientSession::presence_supported` 的注释）。
    let mut session = ClientSession::new("room-1", "alice", project());
    assert!(!session.presence_supported());

    let mut transport = CountingTransport::default();
    let outcome = session
        .publish_presence(presence_cursor("alice", 1_000), 0, &mut transport)
        .unwrap_or_else(|e| unreachable!("不支持不该是错误：{e}"));
    assert_eq!(
        outcome,
        crate::session::PresencePublish::Unsupported,
        "必须如实回报「服务端不支持」，而不是假装发成功"
    );
    assert_eq!(
        transport.presence_calls, 0,
        "**一个字节都不许发**：对旧服务端发标签 4 会让它终止连接"
    );
    assert_eq!(transport.other_calls, 0, "也不该顺手发别的");
    assert_eq!(
        session.presence_published_count(),
        0,
        "没发出去就不该记成「已广播」—— 计数是给人看的事实"
    );
}
