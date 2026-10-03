//! `net` 的测试：**真的过 socket**。
//!
//! # 这组测试与 `wire_link` 的区别（这正是它存在的理由）
//!
//! `wire_link` 证明"结构体 ⇄ 字节"无损，但那些字节始终在**同一个进程**里
//! 被结构体替代传递 —— 严格说，**没有一次测试真的把字节从一个 socket
//! 送到另一个 socket**。本文件的测试两者都做：
//!
//! - 服务端跑在**另一个线程**上，绑定一个真实端口（`127.0.0.1:0` 让内核分配）；
//! - 客户端通过 `TcpTransport` 真的连上去、发帧、收帧；
//! - 断言仍然是协同语义（op 被接受、能拉回来、两/三端收敛）。
//!
//! # 帧格式本身也要单独测
//!
//! 帧是**无边界**的（边界完全由长度前缀决定），因此解析层的失败模式
//! 不是"报错"而是"错位" —— 错位之后会解出看似合法、实际错位的东西。
//! 所以长度上限、标签未知、连接中途断开都要有判据。

// 本模块按**字节偏移**读帧结构（那是帧格式的形状），无法避免下标。
// 越界在这里正是我们想要的失败：那说明帧写错了。放行范围仅限本测试模块。
#![allow(clippy::indexing_slicing)]

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use draftlink_model::{Anchor, Clip, DeletePolicy, Project, Rational};

use crate::error::SyncError;
use crate::message::{Cursor, JoinRoomRequest, PullOpsRequest, PushOpsRequest};
use crate::net::{
    read_frame, serve, serve_connection, write_frame, MessageTag, TcpTransport,
    DEFAULT_RESPONSE_TIMEOUT, MAX_FRAME_BYTES,
};

use crate::room::ClientRoom;
use crate::session::{ClientSession, PresencePublish};
use crate::transport::Transport;

/// 造一个光标（presence 用例用；时间量同样取"除不尽的一帧"的邻居）。
fn net_cursor(actor: &str, playhead_micros: i64) -> Cursor {
    Cursor {
        actor: actor.to_string(),
        focus_track_kind: None,
        focus_track_id: Some("track-video-1".to_string()),
        playhead: Rational::micros(playhead_micros),
        at: None,
    }
}

/// 造一条片段（时间量用除不尽的一帧，任何浮点化都会露出来）。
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

/// 起一个真实服务端（另一线程 + 真实端口），返回监听地址。
///
/// 房间先用骨架的引导 op 建轨：空工程里插入会因为"目标轨道不存在"被暂缓。
fn start_server() -> std::net::SocketAddr {
    start_server_full(
        crate::governance::RolePolicy::default(),
        crate::credentials::CredentialStore::open(),
    )
}

/// 同上，但带一份**角色台账**（权限判据用：观众在真 socket 上必须被权威拒绝）。
fn start_server_with_policy(policy: crate::governance::RolePolicy) -> std::net::SocketAddr {
    start_server_full(policy, crate::credentials::CredentialStore::open())
}

/// 同上，但带一份**凭证台账**（CHG-2026-007 的判据用）。
fn start_server_with_credentials(
    credentials: crate::credentials::CredentialStore,
) -> std::net::SocketAddr {
    start_server_full(crate::governance::RolePolicy::default(), credentials)
}

/// 起一个真实服务端（另一线程 + 真实端口 + 指定的权威侧台账），返回监听地址。
fn start_server_full(
    policy: crate::governance::RolePolicy,
    credentials: crate::credentials::CredentialStore,
) -> std::net::SocketAddr {
    let project = Project::empty("proj-net", "网络测试");
    let mut room = ClientRoom::new("room-net", project)
        .with_role_policy(policy)
        .with_credentials(credentials);
    let bootstrap = draftlink_model::skeleton_timeline("bootstrap");
    for op in crate::confirmed_ops_of(&bootstrap, "room-net") {
        let _ = room.push(&PushOpsRequest {
            room_id: "room-net".to_string(),
            actor: "bootstrap".to_string(),
            ops: vec![op],
        });
    }

    let listener =
        TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("绑定失败：{e}"));
    serve(listener, room).unwrap_or_else(|e| unreachable!("启动服务端失败：{e}"))
}

fn join_request(actor: &str) -> JoinRoomRequest {
    JoinRoomRequest {
        room_id: "room-net".to_string(),
        actor: actor.to_string(),
        client_version: "0.1.0".to_string(),
        protocol_version: draftlink_proto::PROTOCOL_VERSION.trim().to_string(),
        have: Vec::new(),
        credential: String::new(),
    }
}

/// 一条已加入房间的 TCP 连接 + 对应的会话。
///
/// 把"加入 → 把补回的 op 应用进会话"收成一处：三端测试里这段逻辑要用三次，
/// 散着写迟早会有一处漏掉（而漏掉的后果是"客户端在空工程上编辑"）。
fn connected_client(
    addr: std::net::SocketAddr,
    actor: &str,
) -> (TcpTransport, ClientSession, usize) {
    let mut transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    let project = Project::empty("proj-net", "网络测试");
    let mut session = ClientSession::new("room-net", actor, project);
    // 走 `join_via` 而不是裸 `transport.join`：它是**唯一**会记录
    // `supports_presence` 能力位的入口（CHG-2026-002）。绕过它写测试，
    // 就等于绕过了"新客户端不会对旧服务端发标签 4"这条保护。
    let backfilled = session
        .join_via(&mut transport)
        .unwrap_or_else(|e| unreachable!("{actor} 加入失败：{e}"));
    assert!(
        session.presence_supported(),
        "{actor}：网络服务端必须自报支持 presence —— 能力位没过去的话，\
         客户端会以为不该发光标（功能静默失效）"
    );
    (transport, session, backfilled)
}

// ---------------------------------------------------------------------------
// 1) 主判据：跨进程真实协同
// ---------------------------------------------------------------------------

/// **一条 op 真的过了 socket**：推上去被接受，再拉回来逐字段相同。
///
/// # 这条测试为什么必须存在
///
/// 它是"跨机器可用"的最小证据。在此之前，所有"过线格式"的结论都建立在
/// 同一进程内的字节缓冲上 —— 那种测试无法发现"帧头字节序写反""flush 忘了"
/// "长度前缀与实际载荷不一致"这类问题，因为对端就是自己。
#[test]
fn an_op_travels_over_a_real_socket_and_comes_back() {
    let addr = start_server();
    let (mut transport, mut session, backfilled) = connected_client(addr, "alice");
    assert!(
        backfilled > 0,
        "加入时必须补回建轨 op（否则客户端会在一个没有轨道的工程上编辑）"
    );

    let op = session
        .insert_clip(clip("clip-net"), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("插入失败：{e}"));

    let accepted = transport
        .push_ops(PushOpsRequest {
            room_id: "room-net".to_string(),
            actor: "alice".to_string(),
            ops: vec![op.clone()],
        })
        .unwrap_or_else(|e| unreachable!("推送失败：{e}"));
    assert_eq!(
        accepted.accepted,
        vec![op.id.clone()],
        "op 必须被服务端接受（过 socket 之后仍然如此）"
    );

    // 再拉回来：必须逐字段相同（含那个除不尽的时间量）。
    let pulled = transport
        .pull_ops(PullOpsRequest {
            room_id: "room-net".to_string(),
            actor: "alice".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("拉取失败：{e}"));
    let restored = pulled
        .ops
        .iter()
        .find(|candidate| candidate.id == op.id)
        .unwrap_or_else(|| unreachable!("拉回来的 op 里必须有刚推上去的那条"));
    assert_eq!(restored, &op, "过一遍真实 socket 之后 op 必须逐字段不变");

    // 帧计数证明字节真的在 socket 上走了。
    assert!(transport.frames_sent() >= 3, "至少 join + push + pull 三帧");
    assert_eq!(transport.frames_received(), transport.frames_sent());
}

/// **凭证不对是可读的拒绝，不是"连接坏了"**（CHG-2026-007）。
///
/// # 这条判据要证明的四件事
///
/// 1. 拒绝**经线格式**原样到达（理由里点名 actor 与下一步该做什么）——
///    这正是"用响应字段而不是关连接"的全部意义：关连接在客户端看来与断网一样；
/// 2. 被拒之后**同一条连接还能用**（服务端把话说完就继续服务，没有把连接扔掉）；
/// 3. 拿**别人的摘要**冒充也不行（摘要绑 actor）；
/// 4. **没入室就不能读**：受保护的 actor 直接 pull 会被断开（而不是拿到一份空历史）。
#[test]
fn a_wrong_credential_is_refused_over_a_real_socket_and_the_connection_stays_usable() {
    let mut store = crate::credentials::CredentialStore::open();
    store
        .assign("alice", "s3cret")
        .unwrap_or_else(|e| unreachable!("{e}"));
    let addr = start_server_with_credentials(store);

    let mut transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut session =
        ClientSession::new("room-net", "alice", Project::empty("proj-net", "网络测试"));

    // ① 不带凭证：得到带理由的 Unauthenticated（不是挂死、也不是"连接被重置"）。
    let refused = session.join_via(&mut transport);
    let reason = match refused {
        Err(crate::error::SyncError::Unauthenticated { reason }) => reason,
        other => unreachable!("必须得到可读的入室拒绝，实际 {other:?}"),
    };
    assert!(reason.contains("alice"), "{reason}");

    // ③ 拿别人的摘要冒充：同样被拒。
    let mut impostor =
        ClientSession::new("room-net", "alice", Project::empty("proj-net", "网络测试"));
    impostor.set_credential_digest(crate::credentials::credential_digest("bob", "s3cret"));
    assert!(
        impostor.join_via(&mut transport).is_err(),
        "一份为别人算的摘要不许通过（摘要必须绑 actor）"
    );

    // ② 同一条连接还能用：带上正确口令立刻加入成功。
    session.set_credential_secret("s3cret");
    let backfilled = session
        .join_via(&mut transport)
        .unwrap_or_else(|e| unreachable!("凭证正确必须能加入：{e}"));
    assert!(backfilled > 0, "加入时要补回骨架 op");
    assert!(session.presence_supported(), "正常加入时能力位照常置位");

    // ④ **冒充者**（另一条连接，自称已入室的 alice）：推 op 得到**可见的拒绝**，
    //    而不是"服务端里已经有 alice 的成员记录"就放行 —— 身份是连接级的。
    let mut impostor_link = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut impostor_session =
        ClientSession::new("room-net", "alice", Project::empty("proj-net", "网络测试"));
    let _op = impostor_session
        .insert_clip(clip("clip-impostor"), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        impostor_session.stats().pending,
        1,
        "`insert_clip` 走 `local`，它自己就会入队（本地身份是剪辑师 ⇒ 本地放行）"
    );
    let accepted = impostor_session
        .flush_to(&mut impostor_link)
        .unwrap_or_else(|e| unreachable!("冒充者的推送不该让连接崩掉：{e}"));
    assert_eq!(accepted, 0, "冒充者的 op 一条都不许被接受");
    assert_eq!(impostor_session.stats().pending, 0, "必须当场结清意图");
    let reason = impostor_session
        .rejected
        .first()
        .map(|(_, notice)| notice.message.clone())
        .unwrap_or_else(|| unreachable!("拒绝必须是可见的：没有明细"));
    assert!(
        reason.contains("入室"),
        "理由必须说清「这条连接没有入室」：{reason}"
    );

    // ⑤ 没入室也不能读：受保护的 actor 直接 pull 会被断开（而不是拿到一份空历史）。
    let mut stranger = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    let pulled = stranger.pull_ops(PullOpsRequest {
        room_id: "room-net".to_string(),
        actor: "alice".to_string(),
        have: Vec::new(),
    });
    assert!(
        pulled.is_err(),
        "没入室的受保护 actor 不许读到 op 流（宁可断开，也不能给一份看起来正常的空历史）"
    );
}

/// **观众在真 socket 上被权威拒绝**：拒绝带理由、且权威侧一个字节都不变。
///
/// # 为什么这一层不能省（它和 L1 的差别是"边界"）
///
/// L1 里"房间拒绝观众"是同一个进程内的函数调用；而真实部署里这条判决要过
/// **真实 TCP + 帧编码**才能回到发起端。判据逐条检查三件事：
/// ① 权威侧拒绝（不是客户端自己档的 —— 客户端这边以为自己是剪辑师）；
/// ② 拒绝的**理由**经线格式原样回到发起端（点名角色与能力）；
/// ③ 权威状态不变：同一台服务端上另一个编辑照常生效，而被拒的那条谁也拉不到。
#[test]
fn a_viewer_is_refused_by_the_authority_over_a_real_socket() {
    let policy = crate::governance::RolePolicy::default().assign(
        "viewer-a",
        crate::governance::Grant::parse_spec("viewer")
            .unwrap_or_else(|e| unreachable!("配置串必须合法：{e}")),
    );
    let addr = start_server_with_policy(policy);
    let (mut viewer, mut viewer_session, _) = connected_client(addr, "viewer-a");
    let (mut editor, mut editor_session, _) = connected_client(addr, "editor-b");

    // 观众：本地放行（他以为自己是剪辑师），权威侧必须拒绝。
    //
    // 注意 `insert_clip` 走的是 `local` —— **它自己就会入队**（见 `ClientSession::local`），
    // 再调一次 `queue` 会把同一条 op 放进队列两次，于是服务端会回两条 accepted
    // （第二条是幂等命中）——那会让"计数"看起来对不上，掩盖真正的断言。
    let refused = viewer_session
        .insert_clip(clip("clip-viewer"), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("插入失败：{e}"));
    assert_eq!(
        viewer_session.stats().pending,
        1,
        "本地漏斗应当放行 —— 否则这条判据测的是本地闸门，不是权威侧"
    );
    assert_eq!(
        viewer_session
            .flush_to(&mut viewer)
            .unwrap_or_else(|e| unreachable!("推送不该失败：{e}")),
        0,
        "观众的插入不许被权威侧接受"
    );
    assert_eq!(viewer_session.stats().pending, 0, "终局拒绝必须当场结清");
    let reason = viewer_session
        .rejected
        .first()
        .map(|(_, notice)| notice.message.clone())
        .unwrap_or_else(|| unreachable!("拒绝必须留下可见明细"));
    assert!(
        reason.contains("观众") && reason.contains("结构编辑"),
        "权威侧的理由必须过 socket 原样到达：{reason}"
    );

    // 编辑照常（拒绝不是"服务端坏了"）。
    let allowed = editor_session
        .insert_clip(clip("clip-editor"), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("插入失败：{e}"));
    assert_eq!(
        editor_session
            .flush_to(&mut editor)
            .unwrap_or_else(|e| unreachable!("推送不该失败：{e}")),
        1,
        "编辑必须照常被接受"
    );

    // 观众拉得到编辑的 op（只读没被破坏），但拉不到自己被拒的那条。
    let pulled = viewer
        .pull_ops(PullOpsRequest {
            room_id: "room-net".to_string(),
            actor: "viewer-a".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("观众要能拉：{e}"));
    assert!(
        pulled
            .ops
            .iter()
            .any(|candidate| candidate.id == allowed.id),
        "编辑的改动必须能到达观众"
    );
    assert!(
        !pulled
            .ops
            .iter()
            .any(|candidate| candidate.id == refused.id),
        "被拒的 op 不许随补发回来（否则会变成每轮重发同一条永不生效的 op）"
    );
}

/// **两个客户端连同一个服务端**：alice 推的 op，bob 在**另一条连接**上拉到。
///
/// 这是"跨进程协同"的真正判据：两条独立的 TCP 连接、两份独立的进程内状态，
/// 靠服务端这一份权威副本交换改动。
#[test]
fn two_clients_over_separate_connections_share_one_room() {
    let addr = start_server();
    let (mut alice, mut alice_session, _) = connected_client(addr, "alice");
    let (mut bob, _bob_session, _) = connected_client(addr, "bob");

    let op = alice_session
        .insert_clip(clip("clip-alice"), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let _ = alice.push_ops(PushOpsRequest {
        room_id: "room-net".to_string(),
        actor: "alice".to_string(),
        ops: vec![op.clone()],
    });

    let pulled = bob
        .pull_ops(PullOpsRequest {
            room_id: "room-net".to_string(),
            actor: "bob".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("bob 拉取失败：{e}"));
    assert!(
        pulled.ops.iter().any(|candidate| candidate.id == op.id),
        "bob 必须能在自己的连接上拉到 alice 的 op —— \
         拉不到说明两条连接没有共享同一个房间"
    );

    assert!(alice.frames_received() > 0 && bob.frames_received() > 0);
}

/// **真实 socket 上"超过一页"的补发必须能补齐**（CHG-2026-001）。
///
/// # 为什么必须在真 socket 上再验一遍
///
/// 进程内的分页判据（`tests::backfill_is_paged_and_says_so`）验的是"服务端切页 +
/// `has_more` 如实"；`wire/tests.rs` 验的是"标志过字节不变"。**两者都绿而链路仍可能断**：
/// 真正跑起来的路径是"客户端循环 → 每次请求过 TCP → 服务端重新切页"，而
/// `TcpTransport` 是**一问一答**的（每条连接一次请求一次响应）。分页把这个模式变成了
/// **同一连接上的多次往返**，这正是最容易出事的地方（B-37/B-38 都是连接生命周期问题）。
///
/// 夹具把上界设成 **3** 条，这样十来条 op 就能造出多页 —— 判据既快又真的过了 socket。
#[test]
fn a_backfill_larger_than_one_page_completes_over_tcp() {
    const PAGE: usize = 3;
    let project = Project::empty("proj-net", "网络测试");
    let mut room = ClientRoom::with_backfill_limit("room-net", project, PAGE);
    // 建轨用骨架的引导 op（轨道 id 是 `track-video-1` / `track-audio-1`），
    // 而 `clip()` 造的片段挂在 `track-video-1` 上 —— **必须对齐**，否则插入会因为
    // "目标轨道不存在"被暂缓，于是 audit 里只有建轨那两条是 Applied，
    // 判据会以"分页坏了"的形态失败（失败的是夹具，不是实现）。
    let mut seeds: Vec<draftlink_model::Op> = Vec::new();
    let bootstrap = draftlink_model::skeleton_timeline("bootstrap");
    seeds.extend(crate::confirmed_ops_of(&bootstrap, "room-net"));
    let mut seed = ClientSession::new("room-net", "seeder", Project::empty("proj-net", "网络测试"));
    for index in 0..8 {
        seeds.push(
            seed.insert_clip(
                clip(&format!("clip-{index}")),
                Anchor::tail(),
                DeletePolicy::Recycle,
            )
            .unwrap_or_else(|e| unreachable!("插入失败：{e}")),
        );
    }
    for op in &seeds {
        let _ = room.push(&PushOpsRequest {
            room_id: "room-net".to_string(),
            actor: "seeder".to_string(),
            ops: vec![op.clone()],
        });
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("{e}"));
    let addr = serve(listener, room).unwrap_or_else(|e| unreachable!("{e}"));

    // 新客户端：加入只拿第一页，剩下的靠**循环 pull** 补齐（都在同一条连接上）。
    let mut transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut session = ClientSession::new(
        "room-net",
        "latecomer",
        Project::empty("proj-net", "网络测试"),
    );
    let joined = transport
        .join(join_request("latecomer"))
        .unwrap_or_else(|e| unreachable!("加入失败：{e}"));
    assert_eq!(
        joined.recent_ops.len(),
        PAGE,
        "加入只该拿一页（上界 {PAGE}）"
    );
    assert!(
        joined.has_more,
        "还有 {} 条没发 ⇒ has_more 必须为真",
        seeds.len().saturating_sub(PAGE)
    );
    for op in &joined.recent_ops {
        let _ = session.apply_remote(op);
    }

    let rest = session
        .pull_missing(&mut transport)
        .unwrap_or_else(|e| unreachable!("循环补齐失败：{e}"));
    assert_eq!(
        rest,
        seeds.len().saturating_sub(PAGE),
        "循环 pull 必须把剩下的 {} 条全部补齐（真实 socket 上的多次往返）",
        seeds.len().saturating_sub(PAGE)
    );
    assert_eq!(session.confirmed_ops("room-net").len(), seeds.len());
    for index in 0..8 {
        assert!(
            session
                .compose()
                .timeline
                .clips
                .contains_key(&format!("clip-{index}")),
            "分页补齐之后仍然看不到 clip-{index}"
        );
    }
    // 真的过了 socket（而不是走了某条进程内近路）。
    assert!(
        transport.frames_sent() >= 3,
        "分页必然要多次往返（join + 至少两轮 pull），实际只发了 {} 帧",
        transport.frames_sent()
    );
}

/// **`join_via` 自己就把多页补完**（**B-53**）—— 调用方**不该**替它循环。
///
/// 上一条判据里，"翻页"是**夹具**做的（先 `join` 拿一页，再手工 `pull_missing`）。
/// 那正是 B-53 得以活下来的原因：**夹具替被测代码做完了它该做的事**，
/// 于是生产路径 `join_via` 里的"忽略 `has_more`"没有任何判据能发现 ——
/// 直到小时级 L5 跑到第 4 段（8321 条 op > 一页 8192）才以一个 1.3 MB 的 panic 露出来。
///
/// 这一条因此刻意**只调用一次 `join_via`**，并由它自己完成所有往返；
/// 断言落在"与权威状态逐字节相同"上（权威指纹在 `serve` 之前取，此后不再有写入）。
#[test]
fn a_join_over_tcp_completes_every_page_without_the_caller_looping() {
    const PAGE: usize = 3;
    let project = Project::empty("proj-net", "网络测试");
    let mut room = ClientRoom::with_backfill_limit("room-net", project.clone(), PAGE);
    let mut seeds: Vec<draftlink_model::Op> = Vec::new();
    let bootstrap = draftlink_model::skeleton_timeline("bootstrap");
    seeds.extend(crate::confirmed_ops_of(&bootstrap, "room-net"));
    let mut seed = ClientSession::new("room-net", "seeder", project.clone());
    for index in 0..8 {
        seeds.push(
            seed.insert_clip(
                clip(&format!("clip-{index}")),
                Anchor::tail(),
                DeletePolicy::Recycle,
            )
            .unwrap_or_else(|e| unreachable!("插入失败：{e}")),
        );
    }
    for op in &seeds {
        let _ = room.push(&PushOpsRequest {
            room_id: "room-net".to_string(),
            actor: "seeder".to_string(),
            ops: vec![op.clone()],
        });
    }
    let authoritative = room.store.state_fingerprint();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("{e}"));
    let addr = serve(listener, room).unwrap_or_else(|e| unreachable!("{e}"));

    let mut transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    let mut latecomer = ClientSession::new("room-net", "latecomer", project);
    let backfilled = latecomer
        .join_via(&mut transport)
        .unwrap_or_else(|e| unreachable!("加入失败：{e}"));
    assert_eq!(
        backfilled,
        seeds.len(),
        "加入必须补齐全部 {} 条（页大小 {PAGE}）—— 只拿第一页会静默少半份历史",
        seeds.len()
    );
    assert_eq!(
        latecomer.confirmed_fingerprint(),
        authoritative,
        "加入之后全新副本必须与服务端权威状态**逐字节**相同（B-53）"
    );
    assert!(
        transport.frames_sent() >= 3,
        "多页补发必然要多次往返，实际只发了 {} 帧",
        transport.frames_sent()
    );
}

/// **端到端的三端协同**：三个 `TcpTransport` 连同一个服务端，并发插入后全部收敛。
///
/// 这条把 `wire_link::cluster` 的三端判据搬到**真实 socket** 上：
/// 那边证明了"共享一个后端 + 过字节"的语义，这边补上"字节真的经 TCP 往返"。
///
/// 三条断言仍逐词对应 B1 判据：**收敛**（指纹相同）、**零丢失**（都看得到
/// 彼此的片段）、**零阻塞**（pending 归零）。
#[test]
fn three_clients_over_tcp_converge() {
    const ACTORS: [&str; 3] = ["alice", "bob", "carol"];
    let addr = start_server();

    // 三条独立连接 + 三个会话。
    let mut clients: Vec<(&str, TcpTransport, ClientSession)> = ACTORS
        .iter()
        .map(|actor| {
            let (transport, session, backfilled) = connected_client(addr, actor);
            assert!(backfilled > 0, "{actor} 必须补回建轨 op");
            (*actor, transport, session)
        })
        .collect();

    // 三人**并发**插入（互相不知情）。
    let mut ops = Vec::new();
    for (index, (actor, _transport, session)) in clients.iter_mut().enumerate() {
        let op = session
            .insert_clip(
                clip(&format!("clip-{actor}")),
                Anchor::tail(),
                DeletePolicy::Recycle,
            )
            .unwrap_or_else(|e| unreachable!("{actor} 插入失败：{e}"));
        ops.push((*actor, op, i64::try_from(index).unwrap_or(0)));
    }

    // 三批编辑按**乱序**到达服务端（carol → alice → bob）。
    for target in ["carol", "alice", "bob"] {
        let (actor, transport, session) = clients
            .iter_mut()
            .find(|(candidate, _, _)| *candidate == target)
            .unwrap_or_else(|| unreachable!("没有 {target}"));
        let pending = session.pending_ops();
        assert_eq!(pending.len(), 1, "{actor} 应当恰有一条待确认编辑");
        let response = transport
            .push_ops(PushOpsRequest {
                room_id: "room-net".to_string(),
                actor: actor.to_string(),
                ops: pending,
            })
            .unwrap_or_else(|e| unreachable!("{actor} 推送失败：{e}"));
        assert_eq!(response.accepted.len(), 1, "{actor} 的编辑应当被接受");
        session.acknowledge(&response.accepted);
    }

    // 三端各拉一次。
    for (actor, transport, session) in clients.iter_mut() {
        let have = session.have();
        let pulled = transport
            .pull_ops(PullOpsRequest {
                room_id: "room-net".to_string(),
                actor: actor.to_string(),
                have,
            })
            .unwrap_or_else(|e| unreachable!("{actor} 拉取失败：{e}"));
        for op in &pulled.ops {
            let _ = session.apply_remote(op);
        }
    }

    // --- 断言 1：收敛 ---
    let fingerprints: Vec<(&str, String)> = clients
        .iter()
        .map(|(actor, _, session)| (*actor, session.confirmed_fingerprint()))
        .collect();
    let first = fingerprints
        .first()
        .map(|(_, fingerprint)| fingerprint.clone())
        .unwrap_or_default();
    for (actor, fingerprint) in &fingerprints {
        assert_eq!(
            fingerprint, &first,
            "{actor} 的指纹与其他人不同 —— 三端过 TCP 之后没有收敛（VS-02）"
        );
    }

    // --- 断言 2：零丢失（三端都看得到彼此的片段）---
    for (actor, _, session) in &clients {
        let timeline = session.compose();
        for (other, _, _) in &ops {
            let clip_id = format!("clip-{other}");
            assert!(
                timeline.timeline.clips.contains_key(&clip_id),
                "{actor} 看不到「{clip_id}」—— 过 TCP 之后丢改动（P0）"
            );
        }
    }

    // --- 断言 3：零阻塞 ---
    for (actor, _, session) in &clients {
        assert_eq!(
            session.stats().pending,
            0,
            "{actor} 还有未确认意图 —— 用户会看到「改了没生效」"
        );
        assert_eq!(session.stats().rejected, 0, "{actor} 有被拒绝的意图");
    }

    // 三条连接都真的收发过帧。
    for (actor, transport, _) in &clients {
        assert!(
            transport.frames_sent() > 0 && transport.frames_received() > 0,
            "{actor} 的连接没有收发过帧 —— 这组测试没有真的过 socket"
        );
    }
}

// ---------------------------------------------------------------------------
// 2) 帧格式本身：解析层的失败模式是"错位"，不是"报错"
// ---------------------------------------------------------------------------

/// 帧往返：写出去读回来必须一致，且**标签与载荷都要对**。
#[test]
fn frame_round_trips_through_a_byte_buffer() {
    let mut buffer: Vec<u8> = Vec::new();
    write_frame(&mut buffer, MessageTag::Push, b"hello").unwrap_or_else(|e| unreachable!("{e}"));
    write_frame(&mut buffer, MessageTag::Pull, b"world").unwrap_or_else(|e| unreachable!("{e}"));

    // 帧头是 tag(1) + 大端长度(4)。
    assert_eq!(buffer[0], MessageTag::Push.as_byte());
    assert_eq!(&buffer[1..5], &5u32.to_be_bytes(), "长度必须是大端 u32");

    let mut cursor = std::io::Cursor::new(buffer);
    let (tag, payload) = read_frame(&mut cursor).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(tag, MessageTag::Push);
    assert_eq!(payload, b"hello");
    let (tag, payload) = read_frame(&mut cursor).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(tag, MessageTag::Pull);
    assert_eq!(payload, b"world");
}

/// **长度前缀超过上限必须被拒绝**（不设上限 = 一个坏前缀就能让对端 OOM）。
#[test]
fn oversized_frame_is_refused_before_allocating() {
    let mut header = Vec::new();
    header.push(MessageTag::Push.as_byte());
    header.extend_from_slice(&u32::MAX.to_be_bytes());
    let mut cursor = std::io::Cursor::new(header);

    assert!(
        read_frame(&mut cursor).is_err(),
        "声明 {} 字节的帧必须被拒绝（上限 {MAX_FRAME_BYTES}）",
        u32::MAX
    );

    // 发送侧同样要挡（让坏数据出不去，比出去再被拒更早失败）。
    let huge = vec![0u8; (MAX_FRAME_BYTES as usize) + 1];
    let mut sink = Vec::new();
    assert!(write_frame(&mut sink, MessageTag::Push, &huge).is_err());
}

/// **不认识的标签必须报错**，绝不默认成某个类型。
///
/// 默认会让对端按错误的 proto 类型解码一个载荷 —— 得到的要么是错误，
/// 要么是**看似合法的错东西**（proto3 对未知字段是宽容的）。
#[test]
fn unknown_tag_is_refused_not_defaulted() {
    // ⚠️ 这里**刻意不再包含 4**：标签 4 自 CHG-2026-002（协议 0.3.0）起是
    // `Presence`，不再是"未知标签"。这一行改动的意义正好说明为什么"标签是协议"——
    // 同一个字节在不同协议版本里含义不同，所以任何两端的互操作都必须靠**能力协商**
    // （`JoinRoomResponse.supports_presence`），而不是靠"我以为对方不认识它"。
    for raw in [0u8, 5, 200, 255] {
        let mut header = Vec::new();
        header.push(raw);
        header.extend_from_slice(&0u32.to_be_bytes());
        let mut cursor = std::io::Cursor::new(header);
        assert!(
            read_frame(&mut cursor).is_err(),
            "未知标签 {raw} 必须报错，不能默认成某个消息类型"
        );
    }
}

/// **连接中途断开**必须报错，不能把半条消息当成完整消息。
#[test]
fn truncated_frame_is_refused() {
    // 声明 100 字节，实际只给 10 字节。
    let mut bytes = Vec::new();
    bytes.push(MessageTag::Join.as_byte());
    bytes.extend_from_slice(&100u32.to_be_bytes());
    bytes.extend_from_slice(&[0u8; 10]);

    let mut cursor = std::io::Cursor::new(bytes);
    assert!(
        read_frame(&mut cursor).is_err(),
        "载荷不足时必须报错 —— 把半条消息当完整的会解出垃圾或错 op"
    );

    // 连帧头都不全。
    let mut cursor = std::io::Cursor::new(vec![MessageTag::Join.as_byte(), 0, 0]);
    assert!(read_frame(&mut cursor).is_err(), "帧头不全也必须报错");
}

/// **响应标签与请求不符必须报错**：那说明帧错位了，继续解码只会得到垃圾。
#[test]
fn mismatched_response_tag_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("{e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| unreachable!("{e}"));

    // 一个"坏服务端"：收到请求后回一个**标签不对**的帧。
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = read_frame(&mut stream);
            let _ = write_frame(&mut stream, MessageTag::Pull, b"");
        }
    });

    let mut transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        transport.join(join_request("alice")).is_err(),
        "响应标签不符必须报错 —— 按期望类型解码错位的帧会得到垃圾"
    );
}

/// 服务端：对端正常关闭时返回 `Ok(已处理帧数)`，而不是把它当错误。
#[test]
fn server_treats_peer_close_as_normal_end() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("{e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| unreachable!("{e}"));

    let project = Project::empty("proj-net", "网络测试");
    let handle = std::thread::spawn(move || {
        let mut room = ClientRoom::new("room-net", project);
        let (mut stream, _) = listener.accept().unwrap_or_else(|e| unreachable!("{e}"));
        serve_connection(&mut stream, &mut room)
    });

    // 客户端连上、发一个 join、收到响应、然后**直接关闭**（不打招呼）。
    {
        let mut transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
        let _ = transport.join(join_request("alice"));
    }

    let served = handle
        .join()
        .unwrap_or_else(|_| unreachable!("服务线程 panic"))
        .unwrap_or_else(|e| unreachable!("对端正常关闭不该报错：{e}"));
    assert_eq!(served, 1, "应当恰好处理一个请求");
}

/// 服务端遇到坏帧**终止连接**（不"跳过这一帧继续"）。
///
/// 理由：帧是无边界的，长度前缀一旦不可信，后面所有字节的边界都不可信；
/// "跳过"只会在流里越滑越远。这条测试把那个选择钉住。
#[test]
fn server_terminates_on_a_bad_frame_instead_of_resyncing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("{e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| unreachable!("{e}"));

    let project = Project::empty("proj-net", "网络测试");
    let handle = std::thread::spawn(move || {
        let mut room = ClientRoom::new("room-net", project);
        let (mut stream, _) = listener.accept().unwrap_or_else(|e| unreachable!("{e}"));
        serve_connection(&mut stream, &mut room)
    });

    // 客户端发一个**标签未知**的帧，然后关闭。
    {
        let mut stream = TcpStream::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
        let mut bad = Vec::new();
        bad.push(99u8);
        bad.extend_from_slice(&0u32.to_be_bytes());
        let _ = stream.write_all(&bad);
        let _ = stream.flush();
    }

    let result = handle
        .join()
        .unwrap_or_else(|_| unreachable!("服务线程 panic"));
    assert!(
        result.is_err(),
        "坏帧必须让服务端报错终止 —— 不能跳过它继续（帧无边界，跳过只会错位）"
    );
}

/// 服务端读到的载荷字节数必须与声明一致（多读/少读都会让后续帧错位）。
#[test]
fn frame_length_prefix_matches_payload_exactly() {
    let mut buffer: Vec<u8> = Vec::new();
    let payload = vec![0xAB_u8; 1000];
    write_frame(&mut buffer, MessageTag::Push, &payload).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(buffer.len(), 5 + 1000, "帧总长必须是 帧头(5) + 载荷(1000)");
    assert_eq!(
        u32::from_be_bytes([buffer[1], buffer[2], buffer[3], buffer[4]]),
        1000
    );
    // 紧跟其后再写一帧，读两次必须各自完整（证明没有多读/少读）。
    write_frame(&mut buffer, MessageTag::Pull, b"x").unwrap_or_else(|e| unreachable!("{e}"));
    let mut cursor = std::io::Cursor::new(buffer);
    let (_, first) = read_frame(&mut cursor).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(first, payload);
    let (tag, second) = read_frame(&mut cursor).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(tag, MessageTag::Pull);
    assert_eq!(second, b"x");
}

/// 让 `Read` trait 的导入有个使用点（`read_frame` 内部用 `read_exact`，
/// 而测试里为了显式读取也需要它）。
#[test]
fn read_exact_is_available_for_frame_level_tests() {
    let mut source: &[u8] = b"abc";
    let mut out = [0u8; 3];
    assert!(source.read_exact(&mut out).is_ok());
    assert_eq!(&out, b"abc");
}

// ---------------------------------------------------------------------------
// Presence：光标真的过了一条 socket（CHG-2026-002 / G-59 的出口判据）
// ---------------------------------------------------------------------------

/// **帧标签 4 是协议的一部分，不能漂。**
///
/// 这一条看起来"只是断一个常量"，但它守的是**跨版本互操作**：
/// 标签写进字节流，任何一次"顺手重排枚举"都会让新旧两端对同一批字节
/// 给出不同的解释，而症状是"服务端收到风马牛不相及的请求"。
#[test]
fn presence_tag_is_four_and_unknown_tags_are_still_refused() {
    assert_eq!(
        MessageTag::Presence.as_byte(),
        4,
        "标签 4 已经写进协议（CHG-2026-002）：它是字节流的一部分，不能重排"
    );
    // 已有的三个标签一个都不能动。
    assert_eq!(MessageTag::Join.as_byte(), 1);
    assert_eq!(MessageTag::Push.as_byte(), 2);
    assert_eq!(MessageTag::Pull.as_byte(), 3);

    // 不认识的标签仍然必须**报错**，而不是猜一个类型。
    let mut unknown = Vec::new();
    unknown.push(5_u8);
    unknown.extend_from_slice(&0_u32.to_be_bytes());
    let mut cursor = std::io::Cursor::new(unknown);
    assert!(
        read_frame(&mut cursor).is_err(),
        "未知标签必须报错（默认成某个类型会让对端收到看似合法的错东西）"
    );
}

/// **一个光标真的过了一条 socket，被另一个客户端看到。**
///
/// # 这条判据为什么是 G-59 的出口
///
/// 在此之前，presence 的全部判据都在**进程内**：通道有预算、载荷能往返，
/// 但"光标有没有可能到达另一个人"从未被验证过 —— 缺的正是网络帧标签。
/// 这条测试把三件事一次串起来：能力位（`join_via` 里断言）、标签 4 的真实往返、
/// 以及**扇出语义**（bob 看得到 alice，alice 看不到自己）。
#[test]
fn a_cursor_reaches_the_other_client_over_a_real_socket() {
    let addr = start_server();
    let (mut alice_link, mut alice, _) = connected_client(addr, "alice");
    let (mut bob_link, mut bob, _) = connected_client(addr, "bob");

    // ① alice 发布：此时 bob 还没发布过，因此 alice 谁的都看不到。
    let outcome = alice
        .publish_presence(net_cursor("alice", 1_000_000), 1_000, &mut alice_link)
        .unwrap_or_else(|e| unreachable!("alice 发布失败：{e}"));
    assert_eq!(
        outcome,
        PresencePublish::Sent { others: 0 },
        "房间里还没有别人发布过 ⇒ 带回 0 条"
    );

    // ② bob 发布自己的（这就是一次普通往返）：应答里必须带上 alice 的光标。
    let outcome = bob
        .publish_presence(net_cursor("bob", 2_000_000), 1_050, &mut bob_link)
        .unwrap_or_else(|e| unreachable!("bob 发布失败：{e}"));
    assert_eq!(
        outcome,
        PresencePublish::Sent { others: 1 },
        "bob 应当恰好收到 1 条别人的光标（alice 的）"
    );

    let seen = bob.visible_cursors();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].cursor.actor, "alice", "bob 看到的是 alice 的光标");
    assert_eq!(
        seen[0].cursor.playhead,
        Rational::micros(1_000_000),
        "播放头必须**精确**过字节（不精确就说明有人在中途做了浮点换算）"
    );
    assert_eq!(
        seen[0].cursor.focus_track_id.as_deref(),
        Some("track-video-1"),
        "聚焦轨道必须一起过去 —— 少了它，光标会出现在错误的时间线上"
    );

    // ③ 自己的光标**绝不**出现在"别人的光标"里。
    assert!(
        bob.visible_cursors()
            .iter()
            .all(|f| f.cursor.actor != "bob"),
        "扇出不得包含自己：那会在界面上多一个跟着自己动的影子"
    );
    assert!(
        alice.visible_cursors().is_empty(),
        "alice 还没再请求过 ⇒ 她的视图里不该凭空出现 bob"
    );

    // ④ 再走一轮：这次 alice 看到了 bob，且**两边各看各的**（不是共享一份状态）。
    let _ = alice
        .publish_presence(net_cursor("alice", 1_100_000), 1_100, &mut alice_link)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let seen = alice.visible_cursors();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].cursor.actor, "bob");
}

/// **共享播放：对端报的播放头真的过 socket，而且真的驱动跟随策略**（WS3-05）。
///
/// 前一条判据证明"光标能到达另一个人"；这一条补上**它到达之后会发生什么**：
/// 收到的播放头必须原样喂给 `SharedPlayhead`，并且三档判定要在真实链路的数据上成立
///（容差内不纠正 / 超出上界立刻跳 / 迟到的旧观测被拒）。
#[test]
fn a_remote_playhead_over_a_socket_drives_the_follow_policy() {
    use draftlink_model::{ObserveOutcome, PlayheadAction, PlayheadObservation, SharedPlayhead};

    let addr = start_server();
    let (mut alice_link, mut alice, _) = connected_client(addr, "alice");
    let (mut bob_link, mut bob, _) = connected_client(addr, "bob");

    // alice 把她 1.2 秒处的播放头发出去。
    let _ = alice
        .publish_presence(net_cursor("alice", 1_200_000), 1_000, &mut alice_link)
        .unwrap_or_else(|e| unreachable!("alice 发布失败：{e}"));
    // bob 发布一次（哪怕只报"我在 0 处"），应答里就带回 alice 的播放头。
    let _ = bob
        .publish_presence(net_cursor("bob", 0), 1_050, &mut bob_link)
        .unwrap_or_else(|e| unreachable!("bob 发布失败：{e}"));

    let seen = bob.visible_cursors();
    let cursor = seen
        .iter()
        .find(|frame| frame.cursor.actor == "alice")
        .map(|frame| frame.cursor.clone())
        .unwrap_or_else(|| unreachable!("bob 必须看到 alice 的播放头"));
    assert_eq!(
        cursor.playhead,
        Rational::micros(1_200_000),
        "播放头必须**精确**过 socket（不精确说明中途做了浮点换算）"
    );

    // 把过线后的播放头原样喂给跟随策略：我在 0 处 ⇒ 大幅落后 ⇒ 立刻跳到它的精确位置。
    let mut follow = SharedPlayhead::new();
    assert!(follow.follow("alice"));
    let observation = PlayheadObservation {
        actor: cursor.actor.clone(),
        playhead: cursor.playhead,
        // `Cursor.at` 在线格式里是 `Option`（缺省表示"没说"）：缺省时用一个显式的
        // 合成时钟（判据只关心"位置"与"新旧"，而这里就是要验它被原样喂进策略）。
        at: cursor
            .at
            .clone()
            .unwrap_or_else(|| draftlink_model::LogicalClock::new(1, "alice", 1)),
    };
    assert_eq!(
        follow.observe(observation.clone()),
        ObserveOutcome::Accepted
    );
    let action = follow.decide(
        Rational::ZERO,
        Rational::frames_per_second(60, 1).unwrap_or(Rational::micros(16_667)),
    );
    let PlayheadAction::Seek { to, .. } = action else {
        unreachable!("落后 1.2 秒必须立刻跟：{action:?}")
    };
    assert_eq!(
        to,
        Rational::micros(1_200_000),
        "跟随目标必须就是过线来的那个值"
    );
    // 迟到的同一条（或更旧的）观测：必须被拒 —— 否则一次乱序到达就能让跟随者倒退。
    assert_eq!(
        follow.observe(observation),
        ObserveOutcome::RejectedStale,
        "同一条观测重放也算旧（`<=`）"
    );
}

/// **发一百帧光标，时间线分毫未动**（presence 与 op 通路的边界，过真实 socket）。///
/// 进程内已经有一条同口径的判据；这里再走一遍**网络**，因为"过网络"引入了一个
/// 新的可能：服务端把 presence 请求误当成 op 的入口（例如路由对了、但后端调错方法）。
/// 那种缺陷在进程内测试里看不出来，而它的后果是**用光标就能改别人的工程**。
#[test]
fn a_hundred_cursors_over_the_network_do_not_touch_the_timeline() {
    let addr = start_server();
    let (mut link, mut session, _) = connected_client(addr, "alice");

    let before_fingerprint = session.confirmed.state_fingerprint();
    let before_pending = session.pending.len();
    let before_acked = session.acked_count;

    for tick in 0..100_u64 {
        let outcome = session
            .publish_presence(
                net_cursor("alice", 1_000 + tick as i64),
                // 每 tick **20ms**：明显快于 20fps 预算（50ms），因此必然有帧被丢掉。
                // 取 60ms 会让每一帧都被允许（60 > 50），那样这条判据就测不到节流。
                tick * 20,
                &mut link,
            )
            .unwrap_or_else(|e| unreachable!("第 {tick} 帧失败：{e}"));
        assert!(
            matches!(
                outcome,
                PresencePublish::Sent { .. } | PresencePublish::Throttled { .. }
            ),
            "第 {tick} 帧的结果只可能是「发出」或「被预算节流」，不能是别的"
        );
    }

    assert_eq!(
        session.pending.len(),
        before_pending,
        "光标绝不能进入待确认队列 —— 它不是 op"
    );
    assert_eq!(
        session.confirmed.state_fingerprint(),
        before_fingerprint,
        "一百帧光标之后状态指纹必须逐字节不变（presence 不参与收敛）"
    );
    assert_eq!(
        session.acked_count, before_acked,
        "光标绝不能推进「已确认意图」的计数 —— 那个计数只属于真正生效的编辑"
    );
    // 预算确实生效了：100 帧、每帧 60ms ⇒ 允许的帧数有上界（20fps ⇒ 50ms）。
    assert!(
        session.presence_published_count() < 100,
        "20fps 预算下不可能 100 次全部发出（实测发出 {}）",
        session.presence_published_count()
    );
    assert!(
        session.presence_published_count() > 0,
        "但也不能一帧都不发（否则是「过度节流」这个方向的缺陷）"
    );
    assert_eq!(
        session.presence_published_count() + session.presence_dropped_count(),
        100,
        "「发出 + 丢弃 = 调用次数」这条会计等式必须恒成立"
    );
}

// ---------------------------------------------------------------------------
// 3) 终局拒绝必须过 socket 回传到发起端（CHG-2026-003 / B-51）
// ---------------------------------------------------------------------------

/// **服务端终局拒绝一条 op 时，发起端的意图必须当场归零**（真实 socket）。
///
/// # 这条判据守的是"零阻塞在网络路径上成立"
///
/// 终局拒绝（`OpStatus::Refused`）**不进 `accepted`**，也**不会随补发回来**
/// （补发只取服务端生效过的 op —— 否则会变成每轮重发同一条永远不生效的 op 的永动机）。
/// 因此在协议加上 `refused` 这一列之前，一条被终局拒绝的 op 会让发起端的待确认队列
/// **永久挂着**：界面上表现为"改了没反应，也没说为什么"。
///
/// 本判据走的是**真实链路**：客户端推 → 服务端裁决 → 响应过 socket 回来 → 会话结清意图。
/// 触发条件是内核里既有的终局拒绝规则（工程级属性写入属契约级，见 G-56）。
#[test]
fn a_terminally_refused_op_settles_the_intent_over_a_real_socket() {
    let addr = start_server();
    let (mut transport, mut session, _) = connected_client(addr, "alice");

    // 工程级属性写入 ⇒ 服务端按 G-56 判 `Refused`（终局拒绝，重试也不会成立）。
    let op = draftlink_model::envelope(
        draftlink_model::OpId::new(draftlink_model::LogicalClock::new(70, "alice", 70)),
        "room-net",
        "0.1.0",
        draftlink_model::Operation::SetProperty(draftlink_model::SetPropertyOp {
            target_id: "proj-net".to_string(),
            key: "frame_rate".to_string(),
            value: serde_json::json!({ "num": 30, "den": 1 }),
        }),
    );
    session.queue(op);
    assert_eq!(session.stats().pending, 1, "本地先乐观入队");

    let accepted = session
        .flush_to(&mut transport)
        .unwrap_or_else(|e| unreachable!("推送失败：{e}"));
    assert_eq!(accepted, 0, "终局拒绝的 op 不算已接受");
    assert_eq!(
        session.stats().pending,
        0,
        "过真实 socket 之后意图必须归零 —— 这就是『零阻塞』在网络路径上的含义"
    );
    assert_eq!(
        session.stats().rejected,
        1,
        "被终局拒绝的意图必须进拒绝明细，且带可见原因"
    );
    assert_eq!(
        session.rejected.first().map(|(_, n)| n.rule.as_str()),
        Some("server_refused_op")
    );
}

/// **暂缓（`Rejected`）走真实链路时仍然留在待确认队列**（与上一条构成一对）。
///
/// 把"暂缓"误当成"终局拒绝"会在"目标稍后到达"的场合把用户的编辑**静默丢掉**，
/// 比挂着更糟。因此两条必须在同一层（真实 socket）上分别判定。
#[test]
fn a_deferred_op_stays_pending_over_a_real_socket() {
    let addr = start_server();
    let (mut transport, mut session, _) = connected_client(addr, "alice");

    // 目标片段尚不存在 ⇒ 服务端暂缓，等依赖到达。
    let op = draftlink_model::envelope(
        draftlink_model::OpId::new(draftlink_model::LogicalClock::new(71, "alice", 71)),
        "room-net",
        "0.1.0",
        draftlink_model::Operation::TrimClip(draftlink_model::TrimClipOp {
            clip_id: "not-yet".to_string(),
            new_source_in: Rational::micros(0),
            new_source_out: Rational::micros(1_000),
            ripple: false,
        }),
    );
    session.queue(op);

    let accepted = session
        .flush_to(&mut transport)
        .unwrap_or_else(|e| unreachable!("推送失败：{e}"));
    assert_eq!(accepted, 0, "暂缓的 op 不算已接受");
    assert_eq!(
        session.stats().pending,
        1,
        "暂缓的 op 必须留在待确认队列：它还在等依赖，重推才可能推进"
    );
    assert_eq!(session.stats().rejected, 0, "暂缓不是拒绝，不该进拒绝明细");
}

// ---------------------------------------------------------------------------
// 4) 对端不回答：必须是**可见的错误**，不能是永久挂住（本次修复的出口判据）
// ---------------------------------------------------------------------------

/// 起一个"**接了连接但永不说话**"的对端，返回 `(地址, 放行句柄, 线程句柄)`。
///
/// # 它模拟的是什么（这决定了判据的成色）
///
/// "服务端线程死了 / 进程卡住 / 链路被黑洞"在客户端看到的样子：
///
/// 1. 三次握手由**内核**完成（连接进了 backlog）⇒ `connect` 成功；
/// 2. 请求帧写**得出去**（小帧进内核发送缓冲，对端不读也不影响）⇒ 写不报错；
/// 3. 然后**一个字节都回不来** ⇒ 修复前客户端会永久阻塞在 `read_exact` 上。
///
/// 测试放行之前连接一直被握着（既不回帧、也不关闭）：这正好把"对端失联"与
/// "对端关闭"两种情形分开 —— 后者本来是能自己报出来的。
fn silent_peer() -> (
    std::net::SocketAddr,
    mpsc::Sender<()>,
    std::thread::JoinHandle<()>,
) {
    let listener =
        TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("绑定失败：{e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| unreachable!("拿不到地址：{e}"));
    let (release, held) = mpsc::channel::<()>();
    let peer = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            // 握着连接直到测试放行（**不回任何帧**）。`recv_timeout` 是有界的：
            // 即使测试提前 panic（发送端被 Drop）这个线程也会退出，不留悬挂线程。
            let _ = held.recv_timeout(Duration::from_secs(10));
            drop(stream);
        }
    });
    (addr, release, peer)
}

/// **对端接了连接却不说话 ⇒ 必须拿到类型化的超时错误，而且必须很快返回**。
///
/// # 这条判据守的是什么
///
/// 修复前这里的行为是**永久阻塞**：测试只能被外层超时杀掉（症状是"卡住"而不是
/// "失败"，诊断信息极差），用户那边是"程序死了"。因此这条判据有两个断言轴：
///
/// - **快**（时限量级，远小于 2 秒的上界）—— 没有它，"最终报错"也可能要等几分钟；
/// - **类型化**（[`SyncError::Timeout`]，且文案说清"在等哪一帧 / 时限多少"）——
///   没有它，调用方拿到的是一个笼统的传输错误，分不清"对端死了"与"连接坏了"，
///   而两者的处置不同（重连 vs 重连）。把超时伪装成"对端关闭"尤其危险：
///   服务端恰恰是按"读帧头失败"这个片段把"对端关闭"当正常结束的。
#[test]
fn a_peer_that_never_answers_is_reported_as_a_timeout_not_a_hang() {
    /// 极小、但不必"贴近零"：判据比的是**量级**（几十毫秒 vs 上界 2 秒）。
    const LIMIT: Duration = Duration::from_millis(50);
    /// 时间上界：远大于时限（给 CI 的调度噪声留足余量），又远小于"永久"。
    /// 时限没真正生效时这里必然失败 —— 这正是它的职责。
    const BOUND: Duration = Duration::from_secs(2);

    let (addr, release, peer) = silent_peer();
    let mut transport =
        TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("连接失败：{e}"));
    transport
        .set_response_timeout(Some(LIMIT))
        .unwrap_or_else(|e| unreachable!("设时限失败：{e}"));

    let started = Instant::now();
    let outcome = transport.join(join_request("alice"));
    let elapsed = started.elapsed();
    // 先把对端放掉再断言：断言失败（panic）也不会留一个握 10 秒连接的线程。
    let _ = release.send(());
    peer.join()
        .unwrap_or_else(|_| unreachable!("对端线程 panic"));

    let error = match outcome {
        Ok(_) => unreachable!("对端一个字节都没回，客户端却拿到了响应"),
        Err(error) => error,
    };
    assert!(
        elapsed < BOUND,
        "对端不说话时必须在时限量级返回（实测 {elapsed:?}，上界 {BOUND:?}）—— \
         这里一旦挂住，症状就是「卡死」而不是「失败」：整条测试只能被外层超时杀掉"
    );
    assert!(
        matches!(error, SyncError::Timeout { .. }),
        "必须是**类型化**的超时错误（不是「连接已断开」，也不是别的传输错误）：{error:?}"
    );
    let text = error.to_string();
    assert!(
        text.contains("50"),
        "超时错误必须说清**时限值**（否则读的人不知道等了多久）：{text}"
    );
    assert!(
        text.contains("JoinRoomResponse"),
        "超时错误必须说清**在等什么**（哪一帧）：{text}"
    );
    assert!(
        !text.contains("读帧头失败"),
        "超时**绝不能**伪装成「对端关闭」（服务端按那个片段把关闭当正常结束）：{text}"
    );
}

/// **超时之后这条连接被放弃**：不许把可能错位的字节当成"下一帧的开头"。
///
/// # 为什么必须有这条
///
/// 超时可能落在**帧的中途**（读到一半的帧头/载荷，或只写出去一半的帧），而帧是
/// **无边界**的 ⇒ 再用这条连接就是把错位字节当成新帧的开头，解出"看似合法的错东西"。
/// 所以第二次请求必须**立刻**返回可见错误（并要求重连），而不是静默重试 ——
/// 静默重试在服务端会表现为"同一帧被当成两次请求"。
#[test]
fn a_timed_out_connection_is_abandoned_instead_of_reused() {
    const LIMIT: Duration = Duration::from_millis(50);

    let (addr, release, peer) = silent_peer();
    let mut transport =
        TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("连接失败：{e}"));
    transport
        .set_response_timeout(Some(LIMIT))
        .unwrap_or_else(|e| unreachable!("设时限失败：{e}"));

    let first = transport.join(join_request("alice"));
    match first {
        Ok(_) => unreachable!("对端不回话却拿到了响应"),
        Err(SyncError::Timeout { .. }) => {}
        Err(other) => unreachable!("第一次必须是超时错误：{other}"),
    }

    let sent_before = transport.frames_sent();
    let second = transport.join(join_request("alice"));
    match second {
        Ok(_) => unreachable!("被放弃的连接不该还能拿到响应"),
        Err(SyncError::Transport { ref message }) => {
            assert!(
                message.contains("放弃") && message.contains("重连"),
                "文案必须说清「这条连接已放弃、必须重连」（不能只是又一个模糊错误）：{message}"
            );
        }
        Err(other) => unreachable!("被放弃的连接应当报传输错误（连接不可再用）：{other}"),
    }
    assert_eq!(
        transport.frames_sent(),
        sent_before,
        "被放弃之后**不该再往这条连接上发帧**（帧边界已不可信）"
    );

    let _ = release.send(());
    peer.join()
        .unwrap_or_else(|_| unreachable!("对端线程 panic"));
}

/// **客户端的默认时限是有限的**（默认回退成"无限等待"就等于把这次修复撤掉）。
///
/// 这条挡的是"有人把默认值改回 `None`"：那种回归在别的判据里只会表现为
/// "某个测试挂了很久"——症状是卡住，不是失败，正是本次要找出来的形态。
#[test]
fn the_client_default_deadline_is_finite() {
    let addr = start_server();
    let transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("连接失败：{e}"));

    assert_eq!(
        transport.response_timeout(),
        Some(DEFAULT_RESPONSE_TIMEOUT),
        "客户端默认必须有时限（`None` = 老行为：对端死了就永久挂住）"
    );
    assert!(
        DEFAULT_RESPONSE_TIMEOUT > Duration::from_secs(1)
            && DEFAULT_RESPONSE_TIMEOUT < Duration::from_secs(300),
        "默认值要既不像「立刻超时」（会误杀慢但健康的对端）、也不像「等于没有」：\
         {DEFAULT_RESPONSE_TIMEOUT:?}"
    );
}

/// **`Some(Duration::ZERO)` 必须被显式拒绝**：它在两个平台上的含义根本不一致。
///
/// # 为什么这不是吹毛求疵
///
/// Unix 拒绝零时限（`InvalidInput`），而 **Windows 上 `SO_RCVTIMEO = 0` 的含义是
/// 「无限等待」** —— 也就是说，一个想写"立刻失败"的调用方在 Windows 上会**静默地**
/// 把本模块刚补上的保护关掉（正是"对端死了就永久挂住"）。所以必须与平台无关地挡掉它，
/// 并且**不**把内部记录改成那个没生效的值（否则错误文案会说谎）。
#[test]
fn a_zero_deadline_is_refused_instead_of_silently_disabling_the_limit() {
    let addr = start_server();
    let mut transport =
        TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("连接失败：{e}"));

    let outcome = transport.set_response_timeout(Some(Duration::ZERO));
    assert!(
        outcome.is_err(),
        "零时限必须被拒绝（Windows 会把它当成「无限等待」= 关掉了这道保护）"
    );
    assert_eq!(
        transport.response_timeout(),
        Some(DEFAULT_RESPONSE_TIMEOUT),
        "被拒绝之后内部记录必须仍是**上一个真正生效过的值**（不能假装设上了 0）"
    );

    // 一个坏参数不该把一条好连接弄坏：它照常能用。
    let joined = transport
        .join(join_request("alice"))
        .unwrap_or_else(|e| unreachable!("拒绝坏参数之后连接仍须可用：{e}"));
    assert!(
        joined.supports_presence,
        "这条连接必须还是那条与服务端正常对话的连接"
    );
}

/// **空闲不是错误**：闲得比时限久得多之后，这条连接必须照常可用。
///
/// # 这条判据守的是"天真修法"
///
/// 天真修法是"对整条连接一律 `set_read_timeout`"（包括**服务端等下一个请求**那段）。
/// 它把一种正常状态（用户去倒了杯水）变成错误：连接被掐断、下一次编辑失败。
/// 本判据把客户端时限设成很小，然后**闲 1 秒（4 倍）**，再走一次正常往返：
///
/// - 服务端若在**读**上设了期限（短于空闲窗口），它会在空闲期间把连接关掉
///   ⇒ 后面的推送以"连接已断开"失败；
/// - 客户端若把"空闲"也算进某个整连接截止时间/自弃状态，同样会在这里失败。
///
/// ⚠️ **诚实边界**：它只能抓住**短于空闲窗口**的服务端读时限（例如 500ms）。
/// 一个 30 秒的服务端读时限要 30 秒才能抓到，那条判据不该存在（慢且不确定）——
/// "服务端读不设时限"这条契约由代码本身保证：`serve_connection*` 从不调用
/// `set_read_timeout`（可 grep 验证）。
#[test]
fn an_idle_connection_is_still_usable_after_much_longer_than_the_timeout() {
    /// 客户端时限：极小（这正是"容易被误伤"的那一档）。
    const LIMIT: Duration = Duration::from_millis(250);
    /// 空闲时长：**显著大于**时限，否则"没被掐断"可能只是碰巧。
    const IDLE: Duration = Duration::from_millis(1_000);

    let addr = start_server();
    let (mut transport, mut session, backfilled) = connected_client(addr, "alice");
    assert!(backfilled > 0, "加入必须补回建轨 op");
    transport
        .set_response_timeout(Some(LIMIT))
        .unwrap_or_else(|e| unreachable!("设时限失败：{e}"));

    // 空闲：这段时间里既没有请求在途、也没有人在读 —— 时限无从生效。
    // （用户去倒水的真实形态。）
    std::thread::sleep(IDLE);

    let op = session
        .insert_clip(
            clip("clip-after-idle"),
            Anchor::tail(),
            DeletePolicy::Recycle,
        )
        .unwrap_or_else(|e| unreachable!("插入失败：{e}"));
    let accepted = transport
        .push_ops(PushOpsRequest {
            room_id: "room-net".to_string(),
            actor: "alice".to_string(),
            ops: vec![op.clone()],
        })
        .unwrap_or_else(|e| {
            unreachable!(
                "空闲 {IDLE:?}（时限 {LIMIT:?}）之后推送失败：{e} —— \
                 对**空闲连接**设读时限就会这样：把一种正常状态变成错误"
            )
        });
    assert_eq!(
        accepted.accepted,
        vec![op.id.clone()],
        "空闲之后的编辑必须照常生效（空闲不是错误）"
    );

    let pulled = transport
        .pull_ops(PullOpsRequest {
            room_id: "room-net".to_string(),
            actor: "alice".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("空闲之后拉取失败：{e}"));
    assert!(
        pulled.ops.iter().any(|candidate| candidate.id == op.id),
        "空闲之后的拉取必须能看到刚推上去的 op —— 连接是**活着**的"
    );
}
