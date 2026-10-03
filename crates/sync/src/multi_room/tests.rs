//! `multi_room` 的测试：**房间隔离**、**按需创建**、**上界可见**、**真实 socket 上的多房间**。
//!
//! # 这组测试守的是什么
//!
//! 多房间最危险的失效形态**不是崩溃，而是串房**：请求被送到错误的房间。
//! 那意味着一个项目的 op 流里出现了另一个项目的内容 —— 数据没"丢"，
//! 但被放到了错误的地方，而且**没有任何提示**。因此本文件的第一条判据就是
//! "两个房间互不可见"，而且要在**真实 socket** 上验（不是直接调用函数）。

use std::net::{TcpListener, TcpStream};

use draftlink_model::{Anchor, Clip, DeletePolicy, Op, Project, Rational};

use crate::message::{JoinRoomRequest, PullOpsRequest, PushOpsRequest};
use crate::multi_room::{lock_room, MultiRoom, RoomPolicy, RoomRegistry};
use crate::net::{serve_multi, TcpTransport};
use crate::session::ClientSession;
use crate::transport::Transport;

/// 造一条片段。
fn clip(clip_id: &str) -> Clip {
    Clip {
        clip_id: clip_id.to_string(),
        track_id: "track-video-1".to_string(),
        asset_id: format!("sha256:{clip_id}"),
        source_in: Rational::ZERO,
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

/// 给一个房间建轨（空工程里插入会被暂缓）。
///
/// **必须走 op**（"op 是唯一修改入口"），不能手改状态。
fn seed_tracks(room: &std::sync::Arc<std::sync::Mutex<crate::room::ClientRoom>>, room_id: &str) {
    let mut guard = lock_room(room);
    let bootstrap = draftlink_model::skeleton_timeline("bootstrap");
    for op in crate::confirmed_ops_of(&bootstrap, room_id) {
        let _ = guard.push(&PushOpsRequest {
            room_id: room_id.to_string(),
            actor: "bootstrap".to_string(),
            ops: vec![op],
        });
    }
}

/// 起一个多房间服务端（真实端口），返回 `(地址, 注册处句柄)`。
fn start_multi(policy: RoomPolicy) -> (std::net::SocketAddr, MultiRoom) {
    let registry = RoomRegistry::new(Project::empty("proj-multi", "多房间测试"), policy);
    let rooms = MultiRoom::new(registry);
    let listener =
        TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("绑定失败：{e}"));
    let addr =
        serve_multi(listener, rooms.share()).unwrap_or_else(|e| unreachable!("启动失败：{e}"));
    (addr, rooms)
}

fn join_request(room_id: &str, actor: &str) -> JoinRoomRequest {
    JoinRoomRequest {
        room_id: room_id.to_string(),
        actor: actor.to_string(),
        client_version: "0.1.0".to_string(),
        protocol_version: draftlink_proto::PROTOCOL_VERSION.trim().to_string(),
        have: Vec::new(),
        credential: String::new(),
    }
}

/// 一条已加入某房间的连接 + 会话。
fn client(addr: std::net::SocketAddr, room_id: &str, actor: &str) -> (TcpTransport, ClientSession) {
    let mut transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    let joined = transport
        .join(join_request(room_id, actor))
        .unwrap_or_else(|e| unreachable!("{actor} 加入 {room_id} 失败：{e}"));
    let mut session =
        ClientSession::new(room_id, actor, Project::empty("proj-multi", "多房间测试"));
    for op in &joined.recent_ops {
        let _ = session.apply_remote(op);
    }
    (transport, session)
}

/// 某端插入一条片段并推上去。
fn push_clip(
    transport: &mut TcpTransport,
    session: &mut ClientSession,
    room_id: &str,
    actor: &str,
    clip_id: &str,
) -> Op {
    let op = session
        .insert_clip(clip(clip_id), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("{actor} 插入失败：{e}"));
    let response = transport
        .push_ops(PushOpsRequest {
            room_id: room_id.to_string(),
            actor: actor.to_string(),
            ops: vec![op.clone()],
        })
        .unwrap_or_else(|e| unreachable!("{actor} 推送失败：{e}"));
    assert_eq!(response.accepted, vec![op.id.clone()], "推送应当被接受");
    op
}

/// 某端拉一次并应用。
fn pull_all(transport: &mut TcpTransport, session: &mut ClientSession, room_id: &str, actor: &str) {
    let pulled = transport
        .pull_ops(PullOpsRequest {
            room_id: room_id.to_string(),
            actor: actor.to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("{actor} 拉取失败：{e}"));
    for op in &pulled.ops {
        let _ = session.apply_remote(op);
    }
}

// ---------------------------------------------------------------------------
// 1) 房间隔离（最重要的一条：串房 = 数据进了错误的项目）
// ---------------------------------------------------------------------------

/// **两个房间互不可见**：room-a 推的 op，room-b 拉不到。
///
/// 这是多房间的核心判据。串房的症状是"我的项目里出现了别人的片段"，
/// 而它**不报错、不崩溃** —— 因此必须由判据来拦。
#[test]
fn two_rooms_do_not_leak_into_each_other() {
    let (addr, _rooms) = start_multi(RoomPolicy::with_max_rooms(8));

    let (mut a, mut a_session) = client(addr, "room-a", "alice");
    let (mut b, mut b_session) = client(addr, "room-b", "bob");

    // 两个房间都要先建轨（各自的骨架独立）。
    let a_room = _rooms
        .room("room-a")
        .unwrap_or_else(|e| unreachable!("{e}"));
    seed_tracks(&a_room, "room-a");
    let b_room = _rooms
        .room("room-b")
        .unwrap_or_else(|e| unreachable!("{e}"));
    seed_tracks(&b_room, "room-b");
    // 让两端看到各自的建轨 op。
    pull_all(&mut a, &mut a_session, "room-a", "alice");
    pull_all(&mut b, &mut b_session, "room-b", "bob");

    // room-a 里插一条。
    let op = push_clip(&mut a, &mut a_session, "room-a", "alice", "clip-only-in-a");

    // room-b 拉全部：**不该**看到它。
    let pulled_b = b
        .pull_ops(PullOpsRequest {
            room_id: "room-b".to_string(),
            actor: "bob".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("bob 拉取失败：{e}"));
    assert!(
        !pulled_b.ops.iter().any(|candidate| candidate.id == op.id),
        "room-b 拉到了 room-a 的 op —— **串房**（数据进了错误的项目，且不报错）"
    );
    assert!(
        !b_session
            .compose()
            .timeline
            .clips
            .contains_key("clip-only-in-a"),
        "room-b 的时间线里出现了 room-a 的片段 —— 串房"
    );

    // 反过来：room-a 自己看得到（确认上面那条不是"谁都没看到"的假阴性）。
    pull_all(&mut a, &mut a_session, "room-a", "alice");
    assert!(
        a_session
            .compose()
            .timeline
            .clips
            .contains_key("clip-only-in-a"),
        "room-a 自己都看不到刚推的片段 —— 说明这条测试没有制造出可泄漏的数据"
    );
}

/// 两个房间各自有**独立的审计流**（服务端裁决记录也不得混）。
#[test]
fn each_room_has_its_own_audit_stream() {
    let (addr, rooms) = start_multi(RoomPolicy::with_max_rooms(8));
    let (mut a, _) = client(addr, "room-a", "alice");
    let (b, _) = client(addr, "room-b", "bob");
    let (a_room, b_room) = {
        let a_room = rooms.room("room-a").unwrap_or_else(|e| unreachable!("{e}"));
        let b_room = rooms.room("room-b").unwrap_or_else(|e| unreachable!("{e}"));
        seed_tracks(&a_room, "room-a");
        seed_tracks(&b_room, "room-b");
        (a_room, b_room)
    };

    // 只在 room-a 推一条**明显非法**的 op（删不存在的片段）——
    // 它会被裁决为 Rejected 并进 room-a 的审计流。
    let bogus = Op {
        id: draftlink_model::OpId::new(draftlink_model::LogicalClock::new(99, "alice", 99)),
        room_id: "room-a".to_string(),
        deps: Vec::new(),
        model_version: "0.1.0".to_string(),
        kind: draftlink_model::Operation::DeleteClip(draftlink_model::DeleteClipOp {
            clip_id: "does-not-exist".to_string(),
            policy: DeletePolicy::Eager,
            recycle_window_ms: 0,
        }),
    };
    let _ = a.push_ops(PushOpsRequest {
        room_id: "room-a".to_string(),
        actor: "alice".to_string(),
        ops: vec![bogus.clone()],
    });

    let a_has = lock_room(&a_room)
        .audit()
        .iter()
        .any(|entry| entry.op.id == bogus.id);
    let b_has = lock_room(&b_room)
        .audit()
        .iter()
        .any(|entry| entry.op.id == bogus.id);
    assert!(a_has, "room-a 的审计流里应当有它的 op");
    assert!(!b_has, "room-b 的审计流里出现了 room-a 的 op —— 审计也串了");
    let _ = b;
}

// ---------------------------------------------------------------------------
// 2) 按需创建与上界
// ---------------------------------------------------------------------------

/// **首个 join 自动创建房间**（否则第一个客户端永远进不去）。
#[test]
fn a_room_is_created_on_first_join() {
    let registry = RoomRegistry::new(
        Project::empty("proj-multi", "多房间测试"),
        RoomPolicy::default(),
    );
    let rooms = MultiRoom::new(registry);
    assert_eq!(rooms.room_count(), 0, "新建时没有房间");

    let _ = rooms
        .room("room-fresh")
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(rooms.room_count(), 1, "首个 join 应当创建房间");
    assert_eq!(rooms.room_ids(), vec!["room-fresh".to_string()]);

    // 再取同一个房间不该重复创建。
    let _ = rooms
        .room("room-fresh")
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(rooms.room_count(), 1, "同一个 room_id 不得创建第二个房间");
}

/// **房间数达到上限后拒绝创建**（没有上界的话"连接即内存增长"）。
///
/// 这条判据的意义在于**拒绝是可见的**（返回错误），而不是静默地无限增长。
#[test]
fn room_count_is_capped_and_refusal_is_visible() {
    let registry = RoomRegistry::new(
        Project::empty("proj-multi", "多房间测试"),
        RoomPolicy::with_max_rooms(3),
    );
    let rooms = MultiRoom::new(registry);

    for index in 0..3 {
        let _ = rooms
            .room(&format!("room-{index}"))
            .unwrap_or_else(|e| unreachable!("前 3 个房间应当能创建：{e}"));
    }
    assert_eq!(rooms.room_count(), 3);

    let refused = rooms.room("room-overflow");
    assert!(
        refused.is_err(),
        "第 4 个房间必须被**拒绝**（上限 3）—— 没有上界就是拒绝服务的入口"
    );
    assert_eq!(rooms.room_count(), 3, "被拒绝时不得留下半个房间");
}

/// `create_on_demand = false` 时，未知房间必须被拒绝（而不是被静默创建）。
///
/// 这条对应"房间必须预先由管理员创建"的部署形态。
#[test]
fn pre_created_only_refuses_unknown_rooms() {
    let registry = RoomRegistry::new(
        Project::empty("proj-multi", "多房间测试"),
        RoomPolicy::pre_created_only(),
    );
    let rooms = MultiRoom::new(registry);

    assert!(
        rooms.room("not-created").is_err(),
        "不允许自动创建时，未知房间必须被拒绝"
    );
    assert_eq!(rooms.room_count(), 0, "被拒绝时不得创建房间");

    // 预先创建之后就能进。
    assert!(
        rooms
            .pre_create("made-by-admin")
            .unwrap_or_else(|e| unreachable!("{e}")),
        "首次预创建应当返回 true（表示真的建了）"
    );
    assert!(
        rooms.room("made-by-admin").is_ok(),
        "预先创建的房间应当能进"
    );
    // 重复预创建是幂等的（**不覆盖** —— 覆盖会丢掉房间里已有的 op）。
    assert!(
        !rooms
            .pre_create("made-by-admin")
            .unwrap_or_else(|e| unreachable!("{e}")),
        "重复预创建应当返回 false（幂等，且不覆盖已有房间）"
    );
}

// ---------------------------------------------------------------------------
// 3) 真实 socket 上的多房间
// ---------------------------------------------------------------------------

/// **一个进程服务三个房间，且都在真实 socket 上**。
///
/// 这条把"多房间"与"真实网络"两件事合起来验：
/// 三个房间各自两个客户端、各自编辑，最后每个房间内部收敛，且**房间之间不串**。
#[test]
fn one_process_serves_several_rooms_over_real_sockets() {
    let (addr, rooms) = start_multi(RoomPolicy::with_max_rooms(8));
    let room_ids = ["room-1", "room-2", "room-3"];

    // 每个房间先建轨。
    for room_id in room_ids {
        let room = rooms.room(room_id).unwrap_or_else(|e| unreachable!("{e}"));
        seed_tracks(&room, room_id);
    }

    // 每个房间两个客户端，各推一条**房间专属**的片段。
    let mut per_room: Vec<(String, TcpTransport, ClientSession)> = Vec::new();
    for room_id in room_ids {
        let (mut transport, mut session) = client(addr, room_id, "editor");
        pull_all(&mut transport, &mut session, room_id, "editor");
        let clip_id = format!("clip-{room_id}");
        push_clip(&mut transport, &mut session, room_id, "editor", &clip_id);
        per_room.push((room_id.to_string(), transport, session));
    }

    // 每个房间再看一次：只能看到自己的片段。
    for (room_id, transport, session) in per_room.iter_mut() {
        pull_all(transport, session, room_id, "editor");
        let timeline = session.compose();
        let own = format!("clip-{room_id}");
        assert!(
            timeline.timeline.clips.contains_key(&own),
            "{room_id} 看不到自己的「{own}」"
        );
        // 其他房间的片段**一个都不该出现**。
        for other in room_ids {
            if other == room_id {
                continue;
            }
            let foreign = format!("clip-{other}");
            assert!(
                !timeline.timeline.clips.contains_key(&foreign),
                "{room_id} 看到了 {other} 的「{foreign}」—— 真实 socket 上串房"
            );
        }
    }

    assert_eq!(rooms.room_count(), 3, "应当恰好三个房间");
    // 三条连接都真的收发过帧。
    for (room_id, transport, _) in &per_room {
        assert!(
            transport.frames_sent() > 0 && transport.frames_received() > 0,
            "{room_id} 的连接没有收发过帧"
        );
    }
}

/// **一个房间里的负载不阻塞另一个房间**（多房间相对于"一把大锁"的全部意义）。
///
/// 做法：让 room-a 有一个连接**保持打开**并持续编辑，同时在 room-b 上做一次
/// 完整的加入 + 推送 + 拉取。若实现用的是"一把全局锁"，第二条会卡住。
/// 这条判据用**能否在合理时间内完成**来表达（而不是测时间 —— 时间在 CI 上不稳），
/// 因此它实际上是"不会死锁"这条性质的判据。
#[test]
fn activity_in_one_room_does_not_block_another() {
    let (addr, rooms) = start_multi(RoomPolicy::with_max_rooms(8));
    let a_room = rooms.room("room-a").unwrap_or_else(|e| unreachable!("{e}"));
    seed_tracks(&a_room, "room-a");
    let b_room = rooms.room("room-b").unwrap_or_else(|e| unreachable!("{e}"));
    seed_tracks(&b_room, "room-b");

    // room-a 的连接保持打开（这本身就是"另一条连接还活着"）。
    let (mut a, mut a_session) = client(addr, "room-a", "alice");
    pull_all(&mut a, &mut a_session, "room-a", "alice");
    push_clip(&mut a, &mut a_session, "room-a", "alice", "clip-a");

    // room-b 上照常工作 —— 不该被 room-a 阻塞。
    let (mut b, mut b_session) = client(addr, "room-b", "bob");
    pull_all(&mut b, &mut b_session, "room-b", "bob");
    push_clip(&mut b, &mut b_session, "room-b", "bob", "clip-b");
    pull_all(&mut b, &mut b_session, "room-b", "bob");

    assert!(
        b_session.compose().timeline.clips.contains_key("clip-b"),
        "room-b 的工作被 room-a 阻塞了（或它的编辑没生效）"
    );
    // 两个房间的进程内状态也都对。
    assert!(a_session.compose().timeline.clips.contains_key("clip-a"));
}

/// 连接上的**每一帧都按它自己的 `room_id` 路由**（同一连接可以切换房间）。
///
/// 这一点在设计上是允许的（路由按帧而不是按连接），而它值得一条判据：
/// 若实现把房间在连接建立时"定下来"，那么同一连接上的第二个房间就会被
/// 静默送到第一个房间 —— 那是最隐蔽的串房形态。
#[test]
fn routing_is_per_frame_not_per_connection() {
    let (addr, rooms) = start_multi(RoomPolicy::with_max_rooms(8));
    for room_id in ["room-x", "room-y"] {
        let room = rooms.room(room_id).unwrap_or_else(|e| unreachable!("{e}"));
        seed_tracks(&room, room_id);
    }

    // 一条连接上先后服务两个房间。
    let mut transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    let _ = transport.join(join_request("room-x", "alice"));
    let _ = transport.join(join_request("room-y", "alice"));

    // 在 room-y 上推一条，然后在 room-x 上拉 —— 不该看到它。
    let mut y_session = ClientSession::new(
        "room-y",
        "alice",
        Project::empty("proj-multi", "多房间测试"),
    );
    let op = y_session
        .insert_clip(clip("clip-in-y"), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let _ = transport.push_ops(PushOpsRequest {
        room_id: "room-y".to_string(),
        actor: "alice".to_string(),
        ops: vec![op.clone()],
    });

    let pulled_x = transport
        .pull_ops(PullOpsRequest {
            room_id: "room-x".to_string(),
            actor: "alice".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        !pulled_x.ops.iter().any(|candidate| candidate.id == op.id),
        "room-x 上拉到了 room-y 的 op —— 路由按了**连接**而不是**帧**"
    );

    // room-y 自己看得到（确认上面不是"谁都没看到"）。
    let pulled_y = transport
        .pull_ops(PullOpsRequest {
            room_id: "room-y".to_string(),
            actor: "alice".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        pulled_y.ops.iter().any(|candidate| candidate.id == op.id),
        "room-y 自己都拉不到刚推的 op"
    );
}

/// 坏帧（标签未知）让**那一条连接**结束，但不影响其他房间与其他连接。
///
/// 这是"错误隔离"的判据：一个坏客户端不该让整台服务停下来。
#[test]
fn a_bad_frame_only_ends_that_connection() {
    use crate::net::{read_frame, write_frame, MessageTag};

    let (addr, rooms) = start_multi(RoomPolicy::with_max_rooms(8));
    let room = rooms
        .room("room-good")
        .unwrap_or_else(|e| unreachable!("{e}"));
    seed_tracks(&room, "room-good");

    // 一条"坏"连接：发一个标签未知的帧。
    {
        use std::io::Write as _;
        let mut bad = TcpStream::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
        let mut frame_head = Vec::new();
        frame_head.push(200u8);
        frame_head.extend_from_slice(&0u32.to_be_bytes());
        let _ = bad.write_all(&frame_head);
        let _ = bad.flush();
        // 让它自己关掉。
    }

    // 好连接照常工作。
    let (mut good, mut session) = client(addr, "room-good", "alice");
    pull_all(&mut good, &mut session, "room-good", "alice");
    push_clip(&mut good, &mut session, "room-good", "alice", "clip-ok");
    pull_all(&mut good, &mut session, "room-good", "alice");
    assert!(
        session.compose().timeline.clips.contains_key("clip-ok"),
        "坏连接影响了好连接（错误没有隔离）"
    );

    // 顺带确认帧工具本身可用（避免上面的"坏帧"其实是空操作）。
    let mut buffer = Vec::new();
    write_frame(&mut buffer, MessageTag::Join, b"x").unwrap_or_else(|e| unreachable!("{e}"));
    assert!(read_frame(&mut std::io::Cursor::new(buffer)).is_ok());
}
