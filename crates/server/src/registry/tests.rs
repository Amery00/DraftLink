//! `registry` 的测试：**房间能被放掉，且放掉之后状态不变**。
//!
//! # 这组测试守的是什么
//!
//! "回收内存"这件事有一个**不可逆的错误形态**：放掉之后**重建出不同的状态**。
//! 那等于静默丢用户剪辑（P0），而且症状只在"某个房间刚好被回收过"时出现 ——
//! 最糟的那类偶发。
//!
//! 因此本文件的核心判据不是"回收发生了"，而是：
//!
//! > **回收前后，同一房间的权威指纹逐字节相同。**
//!
//! 与之配套的还有两条同样重要的：
//! - **正在使用的房间不得被回收**（凭"没有连接在用 + 空闲够久"两个条件）；
//! - **room_id 不参与路径构造**（它是客户端自报的任意字符串，
//!   拿它拼路径就是路径穿越）。

use std::path::PathBuf;

use draftlink_model::{Anchor, Clip, DeletePolicy, Project, Rational};
use draftlink_sync::message::{JoinRoomRequest, PullOpsRequest, PushOpsRequest};
use draftlink_sync::net::TcpTransport;
use draftlink_sync::session::ClientSession;
use draftlink_sync::transport::Transport;

use crate::registry::{serve_directory, EvictionPolicy, RoomDirectory};

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-registry-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn project() -> Project {
    Project::empty("proj-registry", "持久化目录测试")
}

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

fn join_request(room_id: &str, actor: &str) -> JoinRoomRequest {
    JoinRoomRequest {
        room_id: room_id.to_string(),
        actor: actor.to_string(),
        client_version: "0.1.0".to_string(),
        protocol_version: draftlink_sync::PROTOCOL_VERSION.trim().to_string(),
        have: Vec::new(),
        credential: String::new(),
    }
}

fn connect(
    addr: std::net::SocketAddr,
    room_id: &str,
    actor: &str,
) -> (TcpTransport, ClientSession) {
    let mut transport = TcpTransport::connect(addr).unwrap_or_else(|e| unreachable!("{e}"));
    let joined = transport
        .join(join_request(room_id, actor))
        .unwrap_or_else(|e| unreachable!("{actor} 加入 {room_id} 失败：{e}"));
    let mut session = ClientSession::new(room_id, actor, project());
    for op in &joined.recent_ops {
        let _ = session.apply_remote(op);
    }
    (transport, session)
}

/// 通过**网络**把骨架的建轨 op 推上去（幂等）。
fn seed_tracks(
    transport: &mut TcpTransport,
    session: &mut ClientSession,
    room_id: &str,
    actor: &str,
) {
    pull(transport, session, room_id, actor);
    if session
        .confirmed_ops(room_id)
        .iter()
        .any(|op| op.kind_name() == "set_track")
    {
        return;
    }
    let bootstrap = draftlink_model::skeleton_timeline("bootstrap");
    let ops = draftlink_sync::confirmed_ops_of(&bootstrap, room_id);
    let response = transport
        .push_ops(PushOpsRequest {
            room_id: room_id.to_string(),
            actor: actor.to_string(),
            ops,
        })
        .unwrap_or_else(|e| unreachable!("建轨推送失败：{e}"));
    assert!(!response.accepted.is_empty(), "建轨 op 必须被接受");
    pull(transport, session, room_id, actor);
}

fn pull(transport: &mut TcpTransport, session: &mut ClientSession, room_id: &str, actor: &str) {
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

fn push_clip(
    transport: &mut TcpTransport,
    session: &mut ClientSession,
    room_id: &str,
    actor: &str,
    clip_id: &str,
) {
    let _ = session
        .insert_clip(clip(clip_id), Anchor::tail(), DeletePolicy::Recycle)
        .unwrap_or_else(|e| unreachable!("{actor} 插入失败：{e}"));
    let pending = session.pending_ops();
    let response = transport
        .push_ops(PushOpsRequest {
            room_id: room_id.to_string(),
            actor: actor.to_string(),
            ops: pending,
        })
        .unwrap_or_else(|e| unreachable!("{actor} 推送失败：{e}"));
    assert_eq!(response.accepted.len(), 1, "编辑应当被接受");
    session.acknowledge(&response.accepted);
}

/// 起一个持久化目录服务端。
fn start(
    dir: &PathBuf,
    eviction: EvictionPolicy,
) -> (std::net::SocketAddr, std::sync::Arc<RoomDirectory>) {
    let directory = RoomDirectory::open(dir, project(), 128, eviction)
        .unwrap_or_else(|e| unreachable!("打开目录失败：{e}"));
    let directory = std::sync::Arc::new(directory);
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| unreachable!("{e}"));
    let addr = serve_directory(listener, std::sync::Arc::clone(&directory))
        .unwrap_or_else(|e| unreachable!("启动失败：{e}"));
    (addr, directory)
}

/// 等**服务端**真的察觉到某条连接已关闭（`open` 计数归还为 0）。
///
/// # 为什么每条"关掉连接 → 断言可回收"的判据都必须先调用它
///
/// `drop(socket)` 只表示**客户端**不再用了；服务端的连接线程要读到 EOF 才会经 RAII
/// 归还 `open`。少了这一步，判据测的是"服务端线程什么时候被调度" —— 那是 flaky 的
/// （实测：`eviction_respects_the_idle_step_threshold` 偶发失败，门禁随机变红，
/// 而"随机变红的门禁"会直接导致"先合并再说"）。
///
/// 超时即判失败：那说明连接关闭没被察觉，或计数没归还（B-43 的形态）—— 两种都是缺陷，
/// 不是"再等等就好了"。
fn wait_until_connection_released(directory: &RoomDirectory, room_id: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if directory.open_count(room_id) == Some(0) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    unreachable!(
        "{room_id} 的 `open` 计数在 10 秒内没有归还 —— 连接关闭没有被服务端察觉，\
         或计数没有归还（两者都会让「回收悄悄失效」）"
    );
}

// ---------------------------------------------------------------------------
// 1) 主判据：回收前后状态逐字节相同
// ---------------------------------------------------------------------------

/// **回收一个房间，再让它按需重载 —— 权威指纹必须逐字节相同。**
///
/// # 这条判据为什么是"回收功能"的全部意义所在
///
/// 回收本身（从 `BTreeMap` 里删一个键）是平凡的；**难的是删了之后还能等价地重建**。
/// 若重建出来的状态不同（少一条 op、顺序不同、被暂缓的 op 没排空），
/// 那就是静默丢用户剪辑 —— 而且只在"某个房间刚好被回收过"时出现。
///
/// 因此这里断言的是**指纹**，不是"能重新打开"。
#[test]
fn evicting_a_room_then_reloading_it_preserves_the_state_exactly() {
    let dir = temp_dir("evict-reload");
    // 先不回收，把状态建立起来。
    let (addr, directory) = start(&dir, EvictionPolicy::never());

    let (mut transport, mut session) = connect(addr, "room-keep", "alice");
    seed_tracks(&mut transport, &mut session, "room-keep", "alice");
    push_clip(&mut transport, &mut session, "room-keep", "alice", "clip-a");
    push_clip(&mut transport, &mut session, "room-keep", "alice", "clip-b");
    pull(&mut transport, &mut session, "room-keep", "alice");
    let fingerprint_before = session.confirmed_fingerprint();
    drop(transport);
    // 先等**服务端**察觉到连接已关闭，再断言回收。
    wait_until_connection_released(&directory, "room-keep");

    assert_eq!(directory.loaded_count(), 1, "房间应当在内存里");

    // 强制回收（这个房间已经没有连接在用了 —— transport 已 drop）。
    let evicted = directory.evict_idle_now();
    assert_eq!(evicted, 1, "空闲房间应当被放掉");
    assert_eq!(directory.loaded_count(), 0, "放掉之后不该还在内存里");
    assert_eq!(
        directory.known_count(),
        1,
        "放掉**不等于忘记**：它仍然在盘上、仍然在索引里"
    );

    // 再次访问：按需从盘上重载。
    let (mut transport2, mut session2) = connect(addr, "room-keep", "alice");
    pull(&mut transport2, &mut session2, "room-keep", "alice");
    assert_eq!(directory.loaded_count(), 1, "再次访问应当重载房间");
    assert_eq!(
        session2.confirmed_fingerprint(),
        fingerprint_before,
        "回收重载之后的权威指纹与回收前不同 —— **静默丢改动**（P0）"
    );
    assert!(session2.compose().timeline.clips.contains_key("clip-a"));
    assert!(session2.compose().timeline.clips.contains_key("clip-b"));
}

/// **多房间场景**：只回收空闲的那个，正在用的那个不受影响。
#[test]
fn only_idle_rooms_are_evicted() {
    let dir = temp_dir("idle-only");
    let (addr, directory) = start(&dir, EvictionPolicy::never());

    // room-busy 保持一条连接开着（因此 open > 0）。
    let (mut busy_transport, mut busy_session) = connect(addr, "room-busy", "alice");
    seed_tracks(&mut busy_transport, &mut busy_session, "room-busy", "alice");
    push_clip(
        &mut busy_transport,
        &mut busy_session,
        "room-busy",
        "alice",
        "clip-busy",
    );
    // ⚠️ `push_clip` 走的是 `transport.push_ops`，它**不会**自动把服务端的
    // 权威状态写回 `busy_session`（会话侧的"已确认状态"靠 `apply_remote` 更新）。
    // 少这一次 `pull` 的话会话里根本还没有 `clip-busy`，下面那句
    // "快照必须包含片段" 会失败 —— 失败的是夹具，不是实现。
    pull(&mut busy_transport, &mut busy_session, "room-busy", "alice");

    // room-idle 用完就断开。
    {
        let (mut idle_transport, mut idle_session) = connect(addr, "room-idle", "bob");
        seed_tracks(&mut idle_transport, &mut idle_session, "room-idle", "bob");
        push_clip(
            &mut idle_transport,
            &mut idle_session,
            "room-idle",
            "bob",
            "clip-idle",
        );
    }
    // room-idle 的连接已 drop，但要等**服务端**察觉到才能断言它可回收。
    wait_until_connection_released(&directory, "room-idle");

    assert_eq!(directory.loaded_count(), 2, "两个房间都应当在内存里");

    // 先记下 busy 端**当前**的指纹（此刻它已经看到了建轨 + 自己的片段）。
    // ⚠️ 快照必须在这里取：早先把它放在上面（`push_clip` 之后、但 `busy_session`
    // 还没拉过建轨 op 时）会拿到一个**只含骨架、不含片段**的指纹，
    // 于是后面那句"指纹不变"必然失败 —— 失败的是快照的时机，不是实现。
    let before = busy_session.confirmed_fingerprint();
    assert!(
        busy_session
            .compose()
            .timeline
            .clips
            .contains_key("clip-busy"),
        "快照必须包含 busy 端自己的片段，否则这条判据测不到东西"
    );

    // 强制回收。**预期只放掉一个**（另一个有连接在用）。
    let evicted = directory.evict_idle_now();
    assert_eq!(
        evicted, 1,
        "只该放掉空闲的那个房间；正在被使用的房间不得被放掉（它有连接在用）"
    );
    assert_eq!(directory.loaded_count(), 1);
    assert_eq!(
        directory.known_count(),
        2,
        "两个房间都仍然在索引里（放掉不改'有哪些房间'）"
    );

    // busy 房间**没有**被放掉：再拉一次它的状态必须完全不变。
    pull(&mut busy_transport, &mut busy_session, "room-busy", "alice");
    assert_eq!(
        busy_session.confirmed_fingerprint(),
        before,
        "被保留的房间不该发生任何状态变化"
    );
    assert!(busy_session
        .compose()
        .timeline
        .clips
        .contains_key("clip-busy"));
}

/// **空闲回收按逻辑步推进**（不是墙钟），因此判据是确定的。
///
/// 这条顺便把"刚用过的房间不会立刻被放掉"钉住 —— 否则
/// "两次请求之间发生一次重载"会白白付出 O(审计流) 的代价。
#[test]
fn eviction_respects_the_idle_step_threshold() {
    let dir = temp_dir("idle-steps");
    // 阈值 3 步。
    let (addr, directory) = start(
        &dir,
        EvictionPolicy {
            idle_steps: 3,
            enabled: true,
        },
    );

    let (mut transport, mut session) = connect(addr, "room-thresh", "alice");
    seed_tracks(&mut transport, &mut session, "room-thresh", "alice");
    drop(transport);
    // 步数是**服务端**在请求路径上推进的：必须等它察觉到连接已关闭，
    // 否则"第 3 步放掉"会因为 `open` 还没归零而随机不成立（这条判据曾经就 flaky）。
    wait_until_connection_released(&directory, "room-thresh");
    assert_eq!(directory.loaded_count(), 1);

    // 阈值是 3 步：前两步不该放掉。
    for expected_step in 1..=2u64 {
        directory.tick();
        assert_eq!(
            directory.loaded_count(),
            1,
            "第 {expected_step} 步就放掉了（阈值 3）—— 刚用过的房间不该被立刻放掉"
        );
    }
    // 第 3 步：够久了，可以放。
    directory.tick();
    assert_eq!(
        directory.loaded_count(),
        0,
        "第 3 步（达到阈值）应当放掉空闲房间"
    );
    assert_eq!(directory.evicted_count(), 1, "回收计数必须可见");
}

/// `EvictionPolicy::never()` 时**永不回收**（对应"全部常驻"的部署）。
#[test]
fn eviction_can_be_disabled() {
    let dir = temp_dir("never");
    let (addr, directory) = start(&dir, EvictionPolicy::never());

    let (mut transport, mut session) = connect(addr, "room-pinned", "alice");
    seed_tracks(&mut transport, &mut session, "room-pinned", "alice");
    drop(transport);

    for _ in 0..100 {
        directory.tick();
    }
    assert_eq!(
        directory.loaded_count(),
        1,
        "关掉回收之后房间必须常驻（部署形态：宁可占内存也不接受重载）"
    );
    assert_eq!(directory.evicted_count(), 0, "关掉时不该有任何回收");
}

// ---------------------------------------------------------------------------
// 2) 重启：盘上是真相
// ---------------------------------------------------------------------------

/// **整个目录重开**（模拟服务端进程重启）：房间索引与内容都从盘上恢复。
#[test]
fn reopening_the_directory_restores_rooms_from_disk() {
    let dir = temp_dir("reopen");

    let fingerprint_before = {
        let (addr, directory) = start(&dir, EvictionPolicy::never());
        let (mut transport, mut session) = connect(addr, "room-persist", "alice");
        seed_tracks(&mut transport, &mut session, "room-persist", "alice");
        push_clip(
            &mut transport,
            &mut session,
            "room-persist",
            "alice",
            "clip-persist",
        );
        pull(&mut transport, &mut session, "room-persist", "alice");
        assert_eq!(directory.known_count(), 1);
        session.confirmed_fingerprint()
    };

    // 全新目录对象（新进程）：它应当**扫描**出那个房间。
    let (addr2, directory2) = start(&dir, EvictionPolicy::never());
    assert_eq!(
        directory2.known_count(),
        1,
        "重开目录时必须从盘上的元数据扫描出已有房间"
    );
    assert_eq!(directory2.room_ids(), vec!["room-persist".to_string()]);
    assert_eq!(
        directory2.loaded_count(),
        0,
        "扫描只建索引，**不**预加载内容（否则启动成本与房间数成正比）"
    );

    let (mut transport2, mut session2) = connect(addr2, "room-persist", "alice");
    pull(&mut transport2, &mut session2, "room-persist", "alice");
    assert_eq!(
        session2.confirmed_fingerprint(),
        fingerprint_before,
        "重开目录之后的指纹与之前不同 —— 盘上的历史不完整"
    );
}

// ---------------------------------------------------------------------------
// 3) 路径安全：room_id 不参与路径构造
// ---------------------------------------------------------------------------

/// **room_id 里的路径穿越字符不得影响磁盘布局。**
///
/// `room_id` 是客户端自报的任意字符串。若实现用 `base.join(room_id)` 建目录，
/// 那么 `room_id = "../../etc"` 就能把 op 流写到目录之外 —— 那是路径穿越。
///
/// 本实现的构造是反过来的：目录名是固定格式的序号（`room-000001`），
/// room_id 只记在 `room.json` 里。这条判据把那个设计钉住。
#[test]
fn room_id_never_participates_in_path_construction() {
    let dir = temp_dir("path-safety");
    let (addr, directory) = start(&dir, EvictionPolicy::never());

    // 几个"看起来像路径"的 room_id。
    let nasty = ["../../escape", "a/b/c", "..", "room-000001"];
    for (index, room_id) in nasty.iter().enumerate() {
        let actor = format!("actor-{index}");
        let (mut transport, mut session) = connect(addr, room_id, &actor);
        seed_tracks(&mut transport, &mut session, room_id, &actor);
        drop(transport);
    }
    assert_eq!(
        directory.known_count(),
        nasty.len(),
        "每个 room_id 各一个房间"
    );

    // 底座目录下**只应有** `room-NNNNNN` 形式的子目录，且都在底座之内。
    let mut seen = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| unreachable!("{e}")) {
        let entry = entry.unwrap_or_else(|e| unreachable!("{e}"));
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let name = entry.file_name().to_str().unwrap_or_default().to_string();
            assert!(
                name.starts_with("room-")
                    && name.len() == "room-000000".len()
                    && name["room-".len()..].chars().all(|c| c.is_ascii_digit()),
                "目录名「{name}」不是固定格式的序号 —— \
                 room_id 参与了路径构造（路径穿越风险）"
            );
            seen.push(name);
        }
    }
    assert_eq!(seen.len(), nasty.len(), "每个房间一个目录");

    // 底座之外的目录**不该**被创建。
    let escape_target = dir
        .parent()
        .map(|parent| parent.join("escape"))
        .unwrap_or_else(|| PathBuf::from("escape"));
    assert!(
        !escape_target.exists(),
        "在底座之外创建了目录 —— 路径穿越成功了"
    );
}

/// 同一个 `room_id` 的目录是**稳定的**（不因重启或重载而新建第二个目录）。
///
/// 若每次加载都分配一个新目录，那么"重启之后房间内容为空"就会发生 ——
/// 而症状是静默丢历史。
#[test]
fn a_room_keeps_one_directory_across_reloads() {
    let dir = temp_dir("stable-dir");
    let (addr, directory) = start(
        &dir,
        EvictionPolicy {
            idle_steps: 1,
            enabled: true,
        },
    );

    let (mut transport, mut session) = connect(addr, "room-stable", "alice");
    seed_tracks(&mut transport, &mut session, "room-stable", "alice");
    push_clip(
        &mut transport,
        &mut session,
        "room-stable",
        "alice",
        "clip-1",
    );
    pull(&mut transport, &mut session, "room-stable", "alice");
    let fingerprint = session.confirmed_fingerprint();
    drop(transport);
    wait_until_connection_released(&directory, "room-stable");

    // 反复"回收 → 重载"多次。
    for round in 0..5 {
        // 推进到阈值之后回收。
        for _ in 0..2 {
            directory.tick();
        }
        let (mut transport, mut session) = connect(addr, "room-stable", "alice");
        pull(&mut transport, &mut session, "room-stable", "alice");
        assert_eq!(
            session.confirmed_fingerprint(),
            fingerprint,
            "第 {round} 轮回收重载之后指纹变了"
        );
        assert!(
            session.compose().timeline.clips.contains_key("clip-1"),
            "第 {round} 轮回收重载之后丢了片段"
        );
        drop(transport);
        // 每一轮都要真的等到连接被服务端释放，否则"回收重载"可能压根没发生
        //（判据仍然会过，但测的东西弱了一层 —— 那正是"看起来对"与"真的对"的差别）。
        wait_until_connection_released(&directory, "room-stable");
    }

    // 目录数仍然只有一个。
    let dirs: Vec<String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| unreachable!("{e}"))
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        dirs.len(),
        1,
        "同一个 room_id 在多次回收重载之后产生了多个目录：{dirs:?} —— \
         历史会被分散到多个目录里"
    );
    assert!(directory.evicted_count() >= 4, "应当真的发生过多次回收");
}

// ---------------------------------------------------------------------------
// 4) 上限
// ---------------------------------------------------------------------------

/// **房间数上限仍然生效**（回收不是"不设上限"的替代品）。
#[test]
fn the_room_cap_still_applies() {
    let dir = temp_dir("cap");
    let directory = RoomDirectory::open(&dir, project(), 2, EvictionPolicy::never())
        .unwrap_or_else(|e| unreachable!("{e}"));

    let _ = directory.room("r1").unwrap_or_else(|e| unreachable!("{e}"));
    let _ = directory.room("r2").unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        directory.room("r3").is_err(),
        "达到上限之后必须**拒绝**（可见的拒绝，而不是静默增长）"
    );
    assert_eq!(directory.known_count(), 2, "被拒绝时不得留下半个房间");
}
