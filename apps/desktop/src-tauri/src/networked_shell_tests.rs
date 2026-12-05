//! 外壳接**真实 socket** 的纵切判据（G-42 后半）。
//!
//! # 与 `ShellCluster`（本 crate 的内存骨架）的区别
//!
//! `ShellCluster` 把房间、链路、外壳捆在**一个进程**里，它的 `edit()` 用直接调用
//! 模拟"服务端接收 → 广播回声"。那足以验证语义，但它验证不到协同层最容易出事的两段：
//!
//! 1. **传输**：`ShellState::join_room` / `flush` / `pull` / `reconnect` 这四条
//!    **泛型于 `Transport`** 的方法，此前从来没有人真的用 TCP 驱动过 —— 内存骨架
//!    绕过了它们（它直接调 `room.push` 与 `apply_remote`）；
//! 2. **加入已有房间**：第二个人的外壳如果把自己那份骨架当成既有状态，再收到第一个人
//!    的骨架，同一个轨道 id 上就会留下两份不同 actor 的 `SetTrack`，谁生效取决于 LWW
//!    时钟 —— 两端指纹可能不同，而两边都觉得自己是对的。这条路径只有真的"先起一端、
//!    另一端再加入"才会暴露，因此本文件的第一条判据就是它。
//!
//! 服务端跑在同一进程的**另一个线程**上（`serve_directory`），但**字节真的过了 socket**：
//! 帧格式、分页补发、一问一答的往返顺序、连接生命周期全都是真的。
//! "另一个**进程**"那一半由 `crates/server/tests/server_process.rs` 守。

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;

use draftlink_model::{Anchor, Clip, DeletePolicy, InsertClipOp, Op, Operation, Project, Rational};
use draftlink_server::registry::serve_directory;
use draftlink_server::{EvictionPolicy, RoomDirectory};
use draftlink_sync::net::TcpTransport;
use draftlink_sync::{PushOpsRequest, Transport};

use crate::ShellState;

/// 外壳的会话房间号来自内核的骨架常量（`ShellState` 的会话只认这一个房间）。
const ROOM: &str = draftlink_model::SKELETON_ROOM;

// ---------------------------------------------------------------------------
// 夹具：真实服务端（另一线程）+ 真实 TCP 链路
// ---------------------------------------------------------------------------

/// 一个真的在监听、真的落盘的服务端 + 它的数据目录。
struct NetServer {
    dir: PathBuf,
    addr: SocketAddr,
}

impl NetServer {
    fn start(tag: &str) -> Self {
        let mut dir = std::env::temp_dir();
        dir.push(format!("draftlink-shell-net-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let directory = Arc::new(
            RoomDirectory::open(
                &dir,
                Project::empty("proj-skeleton", "纵切骨架"),
                4,
                EvictionPolicy::default(),
            )
            .unwrap_or_else(|e| unreachable!("打开房间目录失败：{e}")),
        );
        let listener =
            TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("绑定失败：{e}"));
        let addr = serve_directory(listener, directory)
            .unwrap_or_else(|e| unreachable!("启动服务端失败：{e}"));
        Self { dir, addr }
    }

    fn link(&self) -> TcpTransport {
        TcpTransport::connect(self.addr).unwrap_or_else(|e| unreachable!("连接失败：{e}"))
    }
}

impl Drop for NetServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 造一条片段（时间量用除不尽的一帧：任何浮点化都会露出来）。
fn clip(clip_id: &str, track_id: &str) -> Clip {
    Clip {
        clip_id: clip_id.to_string(),
        track_id: track_id.to_string(),
        asset_id: format!("sha256:{clip_id}"),
        source_in: Rational::ZERO,
        source_out: Rational::new(100_100, 3).unwrap_or_else(|| Rational::micros(33_367)),
        anchor: Anchor::tail(),
        order_clock: None,
        place_clock: None,
        start: Rational::ZERO,
        cut_clock: None,
        properties: Vec::new(),
        tombstone: None,
    }
}

/// **新建工程**的一端：本端产生骨架，并把骨架 op 流推给房间。
///
/// 骨架在会话里是"已确认"的（`ShellState::new` 把它 seed 进去），因此它**不在**
/// 待确认队列里 —— 推送必须走 [`Transport::push_ops`]，而不是 `flush`。
fn host(server: &NetServer, actor: &str) -> (TcpTransport, ShellState) {
    let mut link = server.link();
    let mut shell = ShellState::new(actor);
    let backfilled = shell
        .join_room(&mut link)
        .unwrap_or_else(|e| unreachable!("{actor} 加入失败：{e}"));
    assert_eq!(backfilled, 0, "全新房间不该有补发");

    let ops: Vec<Op> = shell.session().confirmed_ops(ROOM);
    assert!(!ops.is_empty(), "骨架 op 流不该为空");
    let response = link
        .push_ops(PushOpsRequest {
            room_id: ROOM.to_string(),
            actor: actor.to_string(),
            ops,
        })
        .unwrap_or_else(|e| unreachable!("推骨架失败：{e}"));
    assert!(
        !response.accepted.is_empty(),
        "骨架必须被房间接受（否则后续插入会因为没有轨道而暂缓）"
    );
    (link, shell)
}

/// **加入已有房间**的一端：本地不带骨架，初始状态全部来自补发。
///
/// `backfilled > 0` 这条断言守的是**来源**，不是"结果恰好一样"：骨架 op 用的是固定
/// 引导 actor 与固定时钟，因此**每端算出来的骨架键完全相同** —— 于是"自带骨架再加入"
/// 今天也能得到同一个状态。但那是巧合（骨架内容一变就失效），而"加入方的初始状态只能
/// 来自房间"是结构性的。谁把骨架塞回加入方，谁就会当场看到这条断言变红。
fn joiner(server: &NetServer, actor: &str) -> (TcpTransport, ShellState) {
    let mut link = server.link();
    let mut shell = ShellState::joining(actor);
    let backfilled = shell
        .join_room(&mut link)
        .unwrap_or_else(|e| unreachable!("{actor} 加入失败：{e}"));
    assert!(
        backfilled > 0,
        "{actor} 应当从房间补齐起始状态（本地不带骨架，因此起始状态不可能来自自己）"
    );
    (link, shell)
}

/// 造一条"插入片段"的 op 并**在本地合成视图上应用**（用户按下就看见）。
fn edit_insert(shell: &mut ShellState, clip_id: &str, track_id: &str) -> Op {
    let op = shell
        .build_local(Operation::InsertClip(Box::new(InsertClipOp {
            clip: clip(clip_id, track_id),
            anchor: Anchor::tail(),
            on_anchor_deleted: DeletePolicy::Recycle,
        })))
        .unwrap_or_else(|e| unreachable!("构造插入失败：{e}"));
    let _ = shell
        .apply_op(&op)
        .unwrap_or_else(|e| unreachable!("本地应用失败：{e}"));
    op
}

/// 一轮"推 + 拉"：外壳在真实链路上的一问一答。
fn sync(shell: &mut ShellState, link: &mut TcpTransport) -> (usize, usize) {
    let pushed = shell
        .flush(link)
        .unwrap_or_else(|e| unreachable!("推送失败：{e}"));
    let pulled = shell
        .pull(link)
        .unwrap_or_else(|e| unreachable!("拉取失败：{e}"));
    (pushed, pulled)
}

/// 三端指纹必须逐字节相同（收敛判定的客户端口径）。
fn assert_converged(shells: &[(&str, &ShellState)]) {
    let mut base: Option<(&str, String)> = None;
    for (actor, shell) in shells {
        let fingerprint = shell.state_fingerprint();
        match &base {
            None => base = Some((actor, fingerprint)),
            Some((first, expected)) => assert_eq!(
                &fingerprint, expected,
                "{actor} 与 {first} 的已确认状态指纹不同 —— 三端没有收敛"
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// 1) 加入已有房间：不许把本端的骨架当成既有状态
// ---------------------------------------------------------------------------

/// **先起一端、另外两端再加入**：三端从第一秒就必须是同一份状态，且加入方的
/// 起始状态**只能**来自房间。
///
/// 这条判据盯的是"加入方自带起始状态"这个坑，并把它拆成两件**可判定**的事：
///
/// ① 加入方**真的**从房间补齐（见 `joiner` 里的 `backfilled > 0`）——
///    守的是来源，不是"结果恰好一样"；
/// ② 三端的**已确认 op 条数**必须相同 —— 只有状态指纹相同是不够的：
///    条数不同意味着某一端手里有别人没有的历史，而那种分歧在"看起来一样"的
///    界面上**完全看不出来**（B-25 / B-35 是同一族：看起来对 ≠ 真的对）。
#[test]
fn a_joining_shell_takes_its_starting_state_from_the_room() {
    let server = NetServer::start("joining");
    let (alice_link, alice) = host(&server, "alice");
    let (_bob_link, bob) = joiner(&server, "bob");
    let (_carol_link, carol) = joiner(&server, "carol");

    assert_converged(&[("alice", &alice), ("bob", &bob), ("carol", &carol)]);
    assert_eq!(
        alice.session().confirmed_ops(ROOM).len(),
        bob.session().confirmed_ops(ROOM).len(),
        "三端的**已确认 op 条数**也必须相同（只有状态相同是不够的：\
         条数不同意味着某一端手里有别人没有的历史）"
    );
    assert!(
        alice_link.frames_sent() > 0 && alice_link.frames_received() > 0,
        "这条判据的意义在于**字节真的过了 socket**：帧计数为 0 就说明它退化成了进程内调用"
    );
}

// ---------------------------------------------------------------------------
// 2) 三端在真实 socket 上编辑并收敛
// ---------------------------------------------------------------------------

/// **三端各改一处、过真实 socket 一问一答之后收敛，且意图全部归零。**
#[test]
fn three_shells_converge_over_a_real_socket() {
    let server = NetServer::start("converge");
    let (mut alice_link, mut alice) = host(&server, "alice");
    let (mut bob_link, mut bob) = joiner(&server, "bob");
    let (mut carol_link, mut carol) = joiner(&server, "carol");

    edit_insert(&mut alice, "a1", "track-video-1");
    edit_insert(&mut bob, "b1", "track-video-1");
    edit_insert(&mut carol, "c1", "track-video-1");
    let (ap, _) = sync(&mut alice, &mut alice_link);
    let (bp, _) = sync(&mut bob, &mut bob_link);
    let (cp, _) = sync(&mut carol, &mut carol_link);
    assert_eq!((ap, bp, cp), (1, 1, 1), "每端都应当恰好推上去一条");

    for (shell, link) in [
        (&mut alice, &mut alice_link),
        (&mut bob, &mut bob_link),
        (&mut carol, &mut carol_link),
    ] {
        let _ = sync(shell, link);
        assert_eq!(shell.sync_status().pending, 0, "意图必须全部归零");
        assert_eq!(shell.sync_status().rejected, 0);
    }
    assert_converged(&[("alice", &alice), ("bob", &bob), ("carol", &carol)]);
    for (actor, shell) in [("alice", &alice), ("bob", &bob), ("carol", &carol)] {
        for clip_id in ["a1", "b1", "c1"] {
            assert!(
                shell.store().timeline.clips.contains_key(clip_id),
                "{actor} 看不到 {clip_id}（三端应当都看得到全部三条）"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 3) 重叠编辑：修复必须跨真实链路可见
// ---------------------------------------------------------------------------

/// **重叠插入产生的修复项必须两端都看得见**（手册 §1.2 修复可见化）。
///
/// 过网络时这条判据的价值更大：本端"自己看到的冲突"与"服务端裁决出的冲突"
/// 是两条不同的路径（前者来自本地合成视图，后者来自补发到达时的内核通知）。
#[test]
fn repairs_are_visible_on_both_sides_over_a_real_socket() {
    let server = NetServer::start("repairs");
    let (mut alice_link, mut alice) = host(&server, "alice");
    let (mut bob_link, mut bob) = joiner(&server, "bob");

    edit_insert(&mut alice, "a1", "track-audio-1");
    let _ = sync(&mut alice, &mut alice_link);
    // bob 也往同一条音频轨的尾部插（时间型轨道会推后其中一个）。
    edit_insert(&mut bob, "a2", "track-audio-1");
    let _ = sync(&mut bob, &mut bob_link);
    let _ = sync(&mut alice, &mut alice_link);

    assert!(
        !bob.repairs().is_empty(),
        "bob 必须看到修复项（本地合成视图上的重叠）"
    );
    assert!(
        !alice.repairs().is_empty(),
        "alice 必须看到同一条修复项（修复可见化要跨端一致）—— \
         否则用户看到的是『我的片段莫名其妙挪了位置』"
    );
    assert_converged(&[("alice", &alice), ("bob", &bob)]);
}

// ---------------------------------------------------------------------------
// 4) 断链：离线编辑不丢，重连合并
// ---------------------------------------------------------------------------

/// **链路真的断了（socket 被关掉）之后编辑仍然不丢，重连时与对端合并。**
#[test]
fn an_offline_edit_survives_a_real_disconnect_and_merges_on_reconnect() {
    let server = NetServer::start("offline");
    let (alice_link, mut alice) = host(&server, "alice");
    let (mut bob_link, mut bob) = joiner(&server, "bob");

    // 真的把链路关掉（drop 掉 socket），而不是设一个"已断开"的标志位。
    alice.set_connected(false);
    drop(alice_link);
    edit_insert(&mut alice, "a1", "track-video-1");
    assert!(
        alice.store().timeline.clips.contains_key("a1"),
        "离线编辑必须立刻在本地合成视图里可见（用户能继续干活）"
    );
    assert!(
        alice.sync_status().pending > 0,
        "离线编辑必须留在待确认队列里（不许当成已确认 —— B-24 的纪律）"
    );

    // 对端在 alice 离线期间也改一处。
    edit_insert(&mut bob, "b1", "track-video-1");
    let _ = sync(&mut bob, &mut bob_link);

    // alice 换一条新链路重连（原来的 socket 已经没了）。
    let mut fresh = server.link();
    let (backfilled, pushed, _again) = alice
        .reconnect(&mut fresh)
        .unwrap_or_else(|e| unreachable!("重连合并失败：{e}"));
    assert!(backfilled > 0, "重连必须补回对端在离线期间的那条编辑");
    assert_eq!(pushed, 1, "离线那条必须被补发并被服务端接受");
    assert_eq!(alice.sync_status().pending, 0, "补发之后意图必须归零");

    let _ = sync(&mut bob, &mut bob_link);
    assert_converged(&[("alice", &alice), ("bob", &bob)]);
    for (actor, shell) in [("alice", &alice), ("bob", &bob)] {
        assert!(
            shell.store().timeline.clips.contains_key("a1")
                && shell.store().timeline.clips.contains_key("b1"),
            "{actor} 必须同时看到离线那条与对端那条"
        );
    }
}

// ---------------------------------------------------------------------------
// 5) presence 过真实 socket 之后，协作者栏看得到别人的光标（G-86 的 ③ / 第 95 轮）
// ---------------------------------------------------------------------------

/// 造一帧光标（与 `crates/sync` 的网络判据同形：聚焦序列型主轨、播放头取整数微秒）。
fn presence_cursor(actor: &str, playhead_micros: i64) -> draftlink_sync::message::Cursor {
    draftlink_sync::message::Cursor {
        actor: actor.to_string(),
        focus_track_kind: Some(draftlink_model::TrackKind::Sequence),
        focus_track_id: Some("track-video-1".to_string()),
        playhead: Rational::micros(playhead_micros),
        at: None,
    }
}

/// **别人的光标真的过了 socket，然后真的出现在协作者栏里。**
///
/// 为什么必须过真 socket：presence 的失败模式是"界面显示一切正常、光标永远不动" ——
/// 那种缺陷在进程内调用里根本不会出现。这条判据把三段连起来：真服务端扇出 →
/// `ClientSession::visible_cursors` → `ShellState::collaborators`（界面读的那一份）。
///
/// 顺带钉住边界：presence 是**观测数据**，发一百帧也不许动权威状态指纹。
#[test]
fn a_peer_cursor_reaches_the_collaborator_view_over_a_real_socket() {
    use draftlink_sync::session::PresencePublish;

    let server = NetServer::start("presence");
    let (mut alice_link, mut alice) = host(&server, "alice");
    let (mut bob_link, mut bob) = joiner(&server, "bob");
    let fingerprint_before = alice.state_fingerprint();

    // bob 报一次自己的光标；此刻房间里还没有别人的位置。
    let published = bob
        .session_mut()
        .publish_presence(presence_cursor("bob", 900_000), 1_000, &mut bob_link)
        .unwrap_or_else(|e| unreachable!("发布光标失败：{e}"));
    assert_eq!(published, PresencePublish::Sent { others: 0 });

    // alice 的下一次请求把 bob 的帧带回来（presence 是**搭车送达**的：一问一答）。
    let polled = alice
        .session_mut()
        .publish_presence(presence_cursor("alice", 0), 2_000, &mut alice_link)
        .unwrap_or_else(|e| unreachable!("拉取光标失败：{e}"));
    assert_eq!(polled, PresencePublish::Sent { others: 1 });

    let view = alice.collaborators();
    assert_eq!(
        view.presence.channel,
        crate::PresenceChannel::Live,
        "真服务端自报支持 presence ⇒ 协作者栏必须说 live，而不是 not_joined"
    );
    assert!(view.presence.supported);
    assert_eq!(view.presence.cursors.len(), 1);
    let cursor = view
        .presence
        .cursors
        .first()
        .unwrap_or_else(|| unreachable!("恰好一条光标"));
    assert_eq!(cursor.actor, "bob");
    assert_eq!(cursor.playhead_micros, 900_000);
    assert_eq!(cursor.focus_track_kind, Some("sequence"));
    assert_eq!(cursor.focus_track_id.as_deref(), Some("track-video-1"));
    assert!(
        view.presence.published >= 1,
        "我方也发布过一帧（发布计数要能读到）"
    );

    // 断线：**入过室**但此刻不在线 ⇒ offline（不是 not_joined —— 两者对用户的含义不同：
    // 一个"去连上"，一个"等网络恢复"）。恢复后回到 live。
    alice.set_connected(false);
    assert_eq!(
        alice.collaborators().presence.channel,
        crate::PresenceChannel::Offline
    );
    alice.set_connected(true);
    assert_eq!(
        alice.collaborators().presence.channel,
        crate::PresenceChannel::Live
    );

    // 边界：presence 不参与收敛 —— 一百帧光标也不许让状态指纹动一个字节。
    assert_eq!(
        alice.state_fingerprint(),
        fingerprint_before,
        "光标绝不能改变状态指纹（presence 不参与收敛）"
    );
}
