//! L3 · 「修复必须可见」在**真链路**上的**时刻**判据（G-68 / CHG-2026-005）。
//!
//! # 这一层为什么必须单独存在
//!
//! `draftlink-sync` 的 L1 判据
//! （`a_server_side_repair_is_visible_at_push_time_and_never_counted_twice`）
//! 已经用真实 `ClientRoom` + 真实 `ClientSession` 判过一遍，但它走的是**内存传输** ——
//! 结构体是直接递过去的。本文件走 **TCP + proto 编解码 ⇒ 修复项真的过了一次线**：
//! 「协议里有这个字段」（`PushOpsResponse.repairs = 2`）与「线格式真的把它带过去了」
//! 是两件事（G-51 的教训：名义上的真相源与实际跑到的地方可以各自漂移）。
//!
//! # 三条判据（各自独立可判）
//!
//! 1. **时刻**：服务端裁决出的修复项，在 `flush` 返回时**已经在发起端的可见通道里**
//!    —— 不需要任何一次 `pull`。"最终看得见"是当天就成立的弱判据，因此这条必须落在
//!    时刻上；
//! 2. **不重复**：随后拉回声时，本地重放会算出**一模一样**的一条 —— 明细里仍然只有
//!    一条、`repairs_total` 也只加过一次（两条路径说的是同一件事）；
//! 3. **对所有人都成立**：另一端的本地重放同样留下这条修复，且**第三个全新副本**
//!    从服务端重建出的状态与在职者逐字节一致（修复可见化不得以"某个副本看不到"为代价）。
//!
//! 相关：`docs/contracts/CHG-2026-005`、`docs/process/known-gaps.md` 的 G-68。

use std::net::TcpListener;
use std::path::PathBuf;

use draftlink_model::{Anchor, Clip, DeletePolicy, Project, Rational};
use draftlink_server::storage::{FileStorage, PersistentRoom};
use draftlink_sync::message::{JoinRoomRequest, PushOpsRequest};
use draftlink_sync::net::{serve, TcpTransport};
use draftlink_sync::session::ClientSession;
use draftlink_sync::transport::Transport;

/// 房间 id。
const ROOM: &str = "room-repair-visible";

/// 骨架里的**时间型**轨道（位置为真相 ⇒ 重叠会产生 `overlap_push_back`）。
const TIMED_TRACK: &str = "track-audio-1";

/// 独立的临时目录（按测试名 + 进程 + 线程区分，避免并行测试互相踩）。
///
/// 用系统临时目录而不是仓库内路径：CI 跑在 Linux 上，硬编码盘符会直接把门禁跑红。
/// 结束时**删掉**（规则：不留临时产物）。
fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-repair-wire-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn project() -> Project {
    Project::empty("proj-repair-visible", "推送时刻修复可见化")
}

/// 造一条**时间型轨道**上的片段。
///
/// `start` 是这条插入的**意图位置**（时间型轨道的真相是位置，不是顺序）——
/// 两条意图相同的片段必然产生一次推后修复，这正是本判据要的现场。
fn clip_at(clip_id: &str, start_us: i64) -> Clip {
    Clip {
        clip_id: clip_id.to_string(),
        track_id: TIMED_TRACK.to_string(),
        asset_id: format!("draftlink-asset-v1:sha256:{clip_id}"),
        source_in: Rational::ZERO,
        source_out: Rational::micros(1_000_000),
        anchor: Anchor::tail(),
        order_clock: None,
        place_clock: None,
        start: Rational::micros(start_us),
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

/// 起一个**落在真实磁盘上**的服务端（真实 TCP 端点），返回地址。
fn start_server(dir: &PathBuf) -> std::net::SocketAddr {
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

/// 连上去、加入，并确保骨架的建轨 op 已经在服务端上（走真实链路，不旁路）。
fn connect_seeded(addr: std::net::SocketAddr, actor: &str) -> (TcpTransport, ClientSession) {
    let (mut transport, mut session) = connect(addr, actor);
    let already = session
        .confirmed_ops(ROOM)
        .iter()
        .any(|op| op.kind_name() == "set_track");
    if !already {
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
        let pulled = transport
            .pull_ops(draftlink_sync::message::PullOpsRequest {
                room_id: ROOM.to_string(),
                actor: actor.to_string(),
                have: Vec::new(),
            })
            .unwrap_or_else(|e| unreachable!("建轨后补拉失败：{e}"));
        for op in &pulled.ops {
            let _ = session.apply_remote(op);
        }
    }
    (transport, session)
}

/// 某个片段在某副本上的**起点**（时间型轨道的派生结果）。
fn start_of(session: &ClientSession, clip_id: &str) -> Option<Rational> {
    session
        .confirmed
        .timeline
        .clips
        .get(clip_id)
        .map(|c| c.start)
}

/// 该副本上某条 op 的某条修复规则出现了几次（**明细**口径）。
fn notice_count(session: &ClientSession, op_id: &draftlink_model::OpId, rule: &str) -> usize {
    session
        .confirmed
        .repairs
        .iter()
        .filter(|notice| &notice.op_id == op_id && notice.rule == rule)
        .count()
}

#[test]
fn a_server_side_repair_is_visible_at_push_time_over_the_wire() {
    let dir = temp_dir("push-time");
    let addr = start_server(&dir);

    // bob 建轨（走真实链路）→ 在时间型轨道的 0 位置放一条片段。
    let (mut bob_link, mut bob) = connect_seeded(addr, "bob");
    let _ = bob
        .insert_clip(clip_at("b1", 0), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("bob 插入失败：{e}"));
    let accepted = bob
        .flush_to(&mut bob_link)
        .unwrap_or_else(|e| unreachable!("bob 推送失败：{e}"));
    assert_eq!(accepted, 1, "bob 那条插入必须被服务端接受");

    // alice **在 b1 之后**加入：她通过 join 的回溯拿到 b1 —— 因此随后的修复
    // **不是**信息差造成的（这一条排除了"她不知道 b1"这个更平庸的解释）。
    let (mut alice_link, mut alice) = connect(addr, "alice");
    assert!(
        alice.confirmed.timeline.clips.contains_key("b1"),
        "alice 加入时必须拿到已有片段（否则后面的修复只是信息差）"
    );
    let total_before = alice.confirmed.repairs_total;

    // alice 在**同一位置**插入：两条意图相同的片段 ⇒ 服务端必须把其中一条推后。
    let mine = alice
        .insert_clip(clip_at("a1", 0), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("alice 插入失败：{e}"));
    let accepted = alice
        .flush_to(&mut alice_link)
        .unwrap_or_else(|e| unreachable!("alice 推送失败：{e}"));
    assert_eq!(accepted, 1, "alice 那条插入必须被服务端接受");

    // ---- 判据 1：**时刻**（推送那一刻就可见，不需要 pull）--------------------
    let at_push_time = alice.confirmed.repairs.len();
    assert!(
        alice.confirmed.repairs_total > total_before,
        "推送响应里的修复项必须在推送那一刻落地（G-68），实际明细 = {:?}",
        alice.confirmed.repairs
    );
    assert_eq!(
        notice_count(&alice, &mine.id, "overlap_push_back"),
        1,
        "服务端把 b1 推后这件事必须**过线**到达发起端：{:?}",
        alice.confirmed.repairs
    );
    assert_eq!(alice.stats().pending, 0, "被接受的意图必须离开待确认队列");

    // ---- 判据 2：拉回声后**不重复** -----------------------------------------
    let pulled = alice
        .pull_missing(&mut alice_link)
        .unwrap_or_else(|e| unreachable!("alice 补拉失败：{e}"));
    assert!(
        pulled >= 1,
        "自己的回声也算『缺』（已确认状态的唯一入口是服务端回声，见 B-24）"
    );
    assert_eq!(
        alice.confirmed.repairs.len(),
        at_push_time,
        "回声的本地重放算出了同一条修复，明细里不得出现第二条：{:?}",
        alice.confirmed.repairs
    );
    assert_eq!(
        notice_count(&alice, &mine.id, "overlap_push_back"),
        1,
        "同一条修复项只许记一次（两条路径说同一件事）"
    );
    assert_eq!(
        start_of(&alice, "a1"),
        Some(Rational::ZERO),
        "发起端自己的片段停在自己的意图位置"
    );
    assert_eq!(
        start_of(&alice, "b1"),
        Some(Rational::micros(1_000_000)),
        "被推后的片段必须停在服务端裁决出的位置"
    );

    // ---- 判据 3：另一端与全新副本 -------------------------------------------
    let _ = bob
        .pull_missing(&mut bob_link)
        .unwrap_or_else(|e| unreachable!("bob 补拉失败：{e}"));
    assert_eq!(
        notice_count(&bob, &mine.id, "overlap_push_back"),
        1,
        "另一端重放同一条 op 时也必须留下这条修复（不得只在发起端可见）：{:?}",
        bob.confirmed.repairs
    );
    assert_eq!(
        start_of(&bob, "b1"),
        Some(Rational::micros(1_000_000)),
        "bob 那条片段被推后的事实必须能从服务端的 op 流重建出来"
    );

    // 第三个副本：**全新加入**，只靠服务端的 op 流重建。
    let (_carol_link, carol) = connect(addr, "carol");
    assert_eq!(
        carol.confirmed_fingerprint(),
        alice.confirmed_fingerprint(),
        "全新副本从服务端重建出的状态必须与发起端逐字节一致"
    );
    assert_eq!(
        bob.confirmed_fingerprint(),
        alice.confirmed_fingerprint(),
        "三端必须收敛（修复不得以破坏收敛为代价）"
    );

    println!(
        "推送时刻可见化实况：alice 明细 {} 条（推送那一刻 {} 条）· 规则分布 {:?} · 三端指纹一致 {}",
        alice.confirmed.repairs.len(),
        at_push_time,
        alice
            .confirmed
            .repairs
            .iter()
            .map(|notice| notice.rule.as_str())
            .collect::<Vec<_>>(),
        alice.confirmed_fingerprint()
    );

    let _ = std::fs::remove_dir_all(&dir);
}
