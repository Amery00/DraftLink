//! **网络 + 持久化**的端到端判据（`known-gaps.md` 的 G-53 与 G-39 的最后一环）。
//!
//! # 为什么必须有这个文件（它补的是一条断掉的链路）
//!
//! 这两件东西早先各自都是绿的：
//!
//! - `PersistentRoom`（`crates/server/src/storage.rs`）—— 推送即落盘，有 7 条测试；
//! - `draftlink_sync::net::serve` —— 真实 TCP 端点，有 12 条测试。
//!
//! 但**它们之间没有接上**：`PersistentRoom` 没实现 `Backend`，于是网络层只能服务
//! 一个裸的 `ClientRoom`，而 `ClientRoom::push` **不落盘**。
//! 后果很具体：**走网络进来的 op 一条都不会被持久化**。
//!
//! 这个缺陷的特点是：**两个零件各自的测试全绿，而缺陷确实存在**。
//! 唯一能发现它的是"从网络推一条 → 重启服务端 → 再问服务端有什么"这条判据 ——
//! 也就是本文件。
//!
//! # 判据的分工
//!
//! - 本文件：**链路是通的**（网络进来的 op 落了盘、重启之后还在）；
//! - `storage.rs` 的内部测试：**落盘的形状是对的**（append-only、坏行报错、指纹一致）；
//! - `net.rs` 的测试：**字节真的过了 socket**。
//!
//! 三者缺一不可：少了本文件，"各自都对、合起来不通"就无人发现。

use std::net::TcpListener;
use std::path::PathBuf;

use draftlink_model::{Anchor, Clip, DeletePolicy, Project, Rational};
use draftlink_server::storage::{FileStorage, PersistentRoom, Storage};
use draftlink_sync::message::{JoinRoomRequest, PullOpsRequest, PushOpsRequest};
use draftlink_sync::net::{serve, TcpTransport};
use draftlink_sync::session::ClientSession;
use draftlink_sync::transport::Transport;

/// 独立的临时目录（按测试名 + 进程 + 线程区分，避免并行测试互相踩）。
fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-net-persist-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

const ROOM: &str = "room-persist";

fn project() -> Project {
    Project::empty("proj-persist", "网络持久化测试")
}

/// 造一条片段（时间量用除不尽的一帧）。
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

fn join_request(actor: &str) -> JoinRoomRequest {
    JoinRoomRequest {
        room_id: ROOM.to_string(),
        actor: actor.to_string(),
        client_version: "0.1.0".to_string(),
        protocol_version: draftlink_sync::PROTOCOL_VERSION.trim().to_string(),
        have: Vec::new(),
        credential: String::new(),
    }
}

/// 起一个**落在真实磁盘上**的服务端，返回地址。
fn start_persistent_server(dir: &PathBuf) -> std::net::SocketAddr {
    let storage = FileStorage::open(dir).unwrap_or_else(|e| unreachable!("打开存储失败：{e}"));
    let room = PersistentRoom::load(storage, project(), ROOM)
        .unwrap_or_else(|e| unreachable!("加载房间失败：{e}"));
    let listener =
        TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("绑定失败：{e}"));
    serve(listener, room).unwrap_or_else(|e| unreachable!("启动失败：{e}"))
}

/// 连上去、加入、把补回的 op 应用进会话。
fn connect(addr: std::net::SocketAddr, actor: &str) -> (TcpTransport, ClientSession) {
    let mut transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    let joined = transport
        .join(join_request(actor))
        .unwrap_or_else(|e| unreachable!("{actor} 加入失败：{e}"));
    let mut session = ClientSession::new(ROOM, actor, project());
    for op in &joined.recent_ops {
        let _ = session.apply_remote(op);
    }
    (transport, session)
}

/// 某端插入一条片段并推上去，返回被接受的 op 数。
fn push_clip(
    transport: &mut TcpTransport,
    session: &mut ClientSession,
    actor: &str,
    clip_id: &str,
) -> usize {
    let _ = session
        .insert_clip(clip(clip_id), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("{actor} 插入失败：{e}"));
    let pending = session.pending_ops();
    let response = transport
        .push_ops(PushOpsRequest {
            room_id: ROOM.to_string(),
            actor: actor.to_string(),
            ops: pending,
        })
        .unwrap_or_else(|e| unreachable!("{actor} 推送失败：{e}"));
    session.acknowledge(&response.accepted);
    response.accepted.len()
}

/// 某端把服务端的全部 op 拉回来并应用。
fn pull_everything(transport: &mut TcpTransport, session: &mut ClientSession, actor: &str) {
    let pulled = transport
        .pull_ops(PullOpsRequest {
            room_id: ROOM.to_string(),
            actor: actor.to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("{actor} 拉取失败：{e}"));
    for op in &pulled.ops {
        let _ = session.apply_remote(op);
    }
}

/// 通过**网络**把骨架的建轨 op 推上去（因此它也会落盘）。
///
/// # 为什么建轨也必须走网络
///
/// 空工程里插入片段会被内核判 `op_deferred_missing_target` 而**暂缓**
/// （正确行为）。因此夹具必须先建轨 —— 而这里刻意**走真实链路**而不是直接调
/// `PersistentRoom::push`：
///
/// 1. 走链路就没有"测试专用旁路"（与生产同一条路径）；
/// 2. 建轨 op 本身也验证了"网络进来的 op 会落盘"；
/// 3. 重启之后这些 op 必须还在 —— 否则重启后的服务端又变成空工程，
///    后面的插入会再次被暂缓，而症状会**伪装成"持久化坏了"**。
///
/// 幂等：已经建过轨（拉回来的 op 里有 `set_track`）时直接返回。
fn seed_tracks_over_network(
    transport: &mut TcpTransport,
    session: &mut ClientSession,
    actor: &str,
) {
    pull_everything(transport, session, actor);
    let already = session
        .confirmed_ops(ROOM)
        .iter()
        .any(|op| op.kind_name() == "set_track");
    if already {
        return;
    }

    let bootstrap = draftlink_model::skeleton_timeline("bootstrap");
    let ops = draftlink_sync::confirmed_ops_of(&bootstrap, ROOM);
    assert!(!ops.is_empty(), "骨架必须带建轨 op");
    let response = transport
        .push_ops(PushOpsRequest {
            room_id: ROOM.to_string(),
            actor: actor.to_string(),
            ops,
        })
        .unwrap_or_else(|e| unreachable!("建轨推送失败：{e}"));
    assert!(!response.accepted.is_empty(), "建轨 op 必须被接受");
    pull_everything(transport, session, actor);
}

/// 连上去、加入、建轨、并把补回的 op 应用进会话。
fn connect_seeded(addr: std::net::SocketAddr, actor: &str) -> (TcpTransport, ClientSession) {
    let (mut transport, mut session) = connect(addr, actor);
    seed_tracks_over_network(&mut transport, &mut session, actor);
    (transport, session)
}

// ---------------------------------------------------------------------------
// 1) 主判据：网络进来的 op 必须落盘，并且重启之后还在
// ---------------------------------------------------------------------------

/// **从网络推一条 op → 重启服务端 → 它还在。**
///
/// # 这条判据在测什么（以及为什么别的测试都测不到）
///
/// `PersistentRoom` 自己的测试**直接调用** `push`，因此它验证的是"落盘逻辑对"；
/// `net::serve` 的测试用一个裸 `ClientRoom`，因此它验证的是"字节真的过了 socket"。
/// 两者都绿，而"网络进来的 op 会不会落盘"这个问题**从来没有人问过**。
///
/// 本判据问它：走真实 TCP 推一条、**关掉服务端**、用同一个目录重新起一个、
/// 再看权威状态里有没有那条 op。
#[test]
fn an_op_pushed_over_the_network_survives_a_server_restart() {
    let dir = temp_dir("restart");

    // --- 第一个"进程"：起服务端、连上去、推一条 ---
    {
        let addr = start_persistent_server(&dir);
        let (mut transport, mut session) = connect_seeded(addr, "alice");
        assert_eq!(
            push_clip(&mut transport, &mut session, "alice", "clip-survives"),
            1,
            "op 应当被接受"
        );
        // 连接与 transport 在这里离开作用域（服务端线程仍然活着，但监听器
        // 与它的后端在这个 block 结束后不再被引用）。
    }

    // --- 第二个"进程"：同一个目录、全新服务端 ---
    let addr2 = start_persistent_server(&dir);
    let (mut transport2, mut session2) = connect_seeded(addr2, "bob");
    pull_everything(&mut transport2, &mut session2, "bob");

    assert!(
        session2
            .compose()
            .timeline
            .clips
            .contains_key("clip-survives"),
        "重启之后看不到通过网络推上去的 op —— 说明走网络的 op **没有落盘**。\
         这正是『两个零件各自都对、合起来不通』的形态"
    );
}

/// 三端通过网络各推一条 → 重启 → 三端仍能收敛到同一状态。
///
/// 把上一条从"一条 op"扩到"三人协同的完整一轮"，并额外验证**重启后的指纹与
/// 重启前一致** —— 那是"权威状态被完整重建"的直接判据。
#[test]
fn three_clients_over_the_network_converge_after_a_restart() {
    let dir = temp_dir("three-way");
    let actors = ["alice", "bob", "carol"];

    let fingerprint_before = {
        let addr = start_persistent_server(&dir);
        let mut clients: Vec<(TcpTransport, ClientSession)> = actors
            .iter()
            .map(|actor| connect_seeded(addr, actor))
            .collect();

        for (index, (transport, session)) in clients.iter_mut().enumerate() {
            let actor = actors.get(index).copied().unwrap_or("alice");
            assert_eq!(
                push_clip(transport, session, actor, &format!("clip-{actor}")),
                1,
                "{actor} 的编辑应当被接受"
            );
        }
        // 三端互相拉一次。
        for (index, (transport, session)) in clients.iter_mut().enumerate() {
            let actor = actors.get(index).copied().unwrap_or("alice");
            pull_everything(transport, session, actor);
        }
        // 重启前的指纹（取第一端）。
        clients
            .first()
            .map(|(_, session)| session.confirmed_fingerprint())
            .unwrap_or_default()
    };

    // 重启之后的第一端指纹必须与重启前相同。
    let addr2 = start_persistent_server(&dir);
    let (mut transport, mut session) = connect_seeded(addr2, "alice");
    pull_everything(&mut transport, &mut session, "alice");

    assert_eq!(
        session.confirmed_fingerprint(),
        fingerprint_before,
        "重启之后的权威状态指纹与重启前不同 —— 持久化漏了一部分，\
         或者重建的顺序与原来不一致"
    );
    // 三个片段都在。
    for actor in actors {
        assert!(
            session
                .compose()
                .timeline
                .clips
                .contains_key(&format!("clip-{actor}")),
            "重启之后看不到 {actor} 的片段"
        );
    }
}

// ---------------------------------------------------------------------------
// 2) 落盘的**时机**：只有被接受的 op 才进审计流
// ---------------------------------------------------------------------------

/// **被拒绝的 op 不得落盘**（否则审计流里会出现一堆"从未生效"的记录）。
///
/// `PersistentRoom::push` 只把 `accepted` 里的 op 落盘 —— 这条判据把那个
/// 过滤行为钉住，因为"多落盘几条"看起来无害，实际会让取证时的审计流
/// 与真实历史不符。
#[test]
fn rejected_ops_are_not_persisted() {
    let dir = temp_dir("rejected");

    let addr = start_persistent_server(&dir);
    let (mut transport, mut session) = connect_seeded(addr, "alice");

    // 先正常插一条（建立基线）。
    assert_eq!(
        push_clip(&mut transport, &mut session, "alice", "clip-legit"),
        1
    );

    // 再推一条**明显非法**的：删一个不存在的片段。
    let bogus = draftlink_model::Op {
        id: draftlink_model::OpId::new(draftlink_model::LogicalClock::new(500, "alice", 500)),
        room_id: ROOM.to_string(),
        deps: Vec::new(),
        model_version: "0.1.0".to_string(),
        kind: draftlink_model::Operation::DeleteClip(draftlink_model::DeleteClipOp {
            clip_id: "never-existed".to_string(),
            policy: DeletePolicy::Eager,
            recycle_window_ms: 0,
        }),
    };
    let response = transport
        .push_ops(PushOpsRequest {
            room_id: ROOM.to_string(),
            actor: "alice".to_string(),
            ops: vec![bogus.clone()],
        })
        .unwrap_or_else(|e| unreachable!("推送失败：{e}"));
    assert!(
        response.accepted.is_empty(),
        "删一个不存在的片段必须**不被接受**，否则这条测试没测到拒绝路径"
    );

    // 重新打开存储：里面只该有那条合法的 op。
    let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    let persisted = storage.load_ops().unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        !persisted.iter().any(|op| op.id == bogus.id),
        "被拒绝的 op 被落盘了 —— 审计流里会出现从未生效的记录"
    );
    assert!(
        persisted.iter().any(|op| op.id.clock.actor == "alice"),
        "合法 op 必须在盘上"
    );
}

/// **内存与磁盘的 op 数一致**：推多少条（相对基线）、盘上就多多少条。
///
/// # 为什么用"增量"而不是绝对值
///
/// 夹具为了让插入不被暂缓，先通过网络推了骨架的**建轨 op**（2 条），
/// 而它们**也会落盘**（那正是我们要的行为）。因此绝对条数是
/// `建轨 + 5`，而**硬编码 5 会把正确的行为判成缺陷**（第一版就是这样）。
///
/// 增量口径同时更强：它断言的是"每条被接受的编辑都落盘了、且没有多余的落盘"。
#[test]
fn memory_and_disk_agree_on_the_op_count() {
    let dir = temp_dir("count-agree");
    let addr = start_persistent_server(&dir);
    let (mut transport, mut session) = connect_seeded(addr, "alice");

    // 基线：建轨 op 已经落盘。
    let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    let baseline = storage.op_count().unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        baseline > 0,
        "建轨 op 应当已经落盘（基线为 0 说明夹具没有真的通过网络建轨）"
    );

    const CLIPS: usize = 5;
    for index in 0..CLIPS {
        assert_eq!(
            push_clip(
                &mut transport,
                &mut session,
                "alice",
                &format!("clip-{index}")
            ),
            1,
            "第 {index} 条应当被接受"
        );
    }

    // 从盘上重新加载：增量必须恰好等于推上去的条数。
    let reopened = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    let persisted = reopened.load_ops().unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        persisted.len(),
        baseline + CLIPS,
        "基线 {baseline} 条 + {CLIPS} 条编辑，盘上却是 {} 条 —— 内存与磁盘不一致",
        persisted.len()
    );
}

// ---------------------------------------------------------------------------
// 3) join / pull 不改权威状态（因此不需要额外落盘）
// ---------------------------------------------------------------------------

/// **只 join / pull 不得往审计流里写任何东西**。
///
/// 这条守的是"权威状态的唯一变更入口是 op"（手册 §3）：
/// 如果 join 也落盘了点什么，那"服务端重启后重建出什么"就会取决于
/// **谁在什么时候连过**，而不是取决于**发生过哪些编辑** ——
/// 那是把非确定性引进了权威历史。
#[test]
fn join_and_pull_do_not_write_to_the_audit_stream() {
    let dir = temp_dir("read-only");
    let addr = start_persistent_server(&dir);

    // 只连、只拉，不推。
    for actor in ["alice", "bob", "carol"] {
        let (mut transport, mut session) = connect(addr, actor);
        pull_everything(&mut transport, &mut session, actor);
    }

    let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        storage.op_count().unwrap_or(usize::MAX),
        0,
        "只 join / pull 就产生了落盘的 op —— 权威历史被非编辑动作污染了"
    );
}
