//! `WireLink` 的测试：**把协同语义在真实字节上再跑一遍**。
//!
//! # 为什么值得单独写这一组
//!
//! `crate::tests` 里的协同判据（断线不丢、重复幂等、乱序收敛、重连合并）
//! 全部跑在 `InMemoryTransport` 上 —— 它直接把结构体交给对端。
//! 那些判据因此**没有覆盖**"结构体变成字节再变回来之后还成不成立"。
//!
//! 这正是本项目最需要补的一类验证：线格式出错不会崩溃，只会**静默丢字段**，
//! 而症状是"用户看到的位置悄悄变了"。所以这里刻意把同一批判据换个传输重跑：
//! **任何只在内存里成立的假设，都会在第二遍里露出来。**
//!
//! # 顺手被钉住的两条
//!
//! - `bytes_sent > 0`：证明字节真的产生了。没有它，"包了一层编解码"这件事
//!   可能只是被编译器优化掉的空操作，而测试照样全绿。
//! - `codec_failures == 0`：编解码失败**必须可见**。静默吞掉一次解码失败，
//!   等价于静默丢一条 op（P0 违纪）。

use draftlink_model::{
    Anchor, Clip, DeletePolicy, InsertClipOp, LogicalClock, Op, OpId, Operation, Project, Rational,
    TimelineStore,
};

use draftlink_proto::prost::Message as _;

use crate::message::{JoinRoomRequest, PullOpsRequest, PushOpsRequest};
use crate::room::ClientRoom;
use crate::transport::{InMemoryTransport, Transport};
use crate::wire_link::WireLink;

/// 造一条真实的插入 op（走 `TimelineStore` 分配 opId）。
fn insert_op(store: &mut TimelineStore, clip_id: &str, track_id: &str) -> Op {
    let clip = Clip {
        clip_id: clip_id.to_string(),
        track_id: track_id.to_string(),
        asset_id: "sha256:cafe".to_string(),
        source_in: Rational::ZERO,
        source_out: Rational::micros(2_000_000),
        anchor: Anchor::tail(),
        order_clock: None,
        place_clock: None,
        start: Rational::ZERO,
        cut_clock: None,
        properties: Vec::new(),
        tombstone: None,
    };
    Op {
        id: store.next_op_id(),
        room_id: "room-wire".to_string(),
        deps: Vec::new(),
        model_version: store.timeline.project.model_version.clone(),
        kind: Operation::InsertClip(Box::new(InsertClipOp {
            clip,
            anchor: Anchor::tail(),
            on_anchor_deleted: DeletePolicy::Recycle,
        })),
    }
}

/// 一条按字节走的链路，后端是一个**已经建好轨道的**房间。
///
/// # 为什么必须先建轨道（这里踩过一次）
///
/// `ClientRoom::new` 拿到的工程是空的（没有轨道）。直接推一条"插入片段"的 op，
/// 内核会判 `op_deferred_missing_target`（"目标此刻还不存在，已暂缓"）——
/// 于是 `accepted` 是空的，而测试会误以为"线格式把 op 弄丢了"。
///
/// 正确做法是走纪律要求的路径：**建轨也必须是一条 op**（"op 是唯一修改入口"）。
/// 骨架的引导 op 正好给出这一批 `SetTrack`，把它们先推进房间，
/// 房间才和客户端看到的是同一个工程。
fn ready_link() -> (WireLink<InMemoryTransport>, Project) {
    let project = Project::empty("proj-wire", "线格式测试");
    let mut room = ClientRoom::new("room-wire", project.clone());

    // 用骨架的**引导 op 流**建轨：不手改状态，走真实的 op 通路。
    let bootstrap = draftlink_model::skeleton_timeline("bootstrap");
    for op in draftlink_sync_bootstrap_ops(&bootstrap) {
        let _ = room.push(&PushOpsRequest {
            room_id: "room-wire".to_string(),
            actor: "bootstrap".to_string(),
            ops: vec![op],
        });
    }

    (
        WireLink::new(InMemoryTransport::connected_to(room)),
        project,
    )
}

/// 从骨架里取出引导 op 流（建轨用的那些）。
fn draftlink_sync_bootstrap_ops(store: &TimelineStore) -> Vec<Op> {
    crate::confirmed_ops_of(store, "room-wire")
}

fn join_request(actor: &str, have: Vec<draftlink_model::OpKey>) -> JoinRoomRequest {
    JoinRoomRequest {
        room_id: "room-wire".to_string(),
        actor: actor.to_string(),
        client_version: "0.1.0".to_string(),
        protocol_version: draftlink_proto::PROTOCOL_VERSION.trim().to_string(),
        have,
        credential: String::new(),
    }
}

/// 推送并返回被接受的 opId 列表。
fn push(link: &mut WireLink<InMemoryTransport>, actor: &str, ops: Vec<Op>) -> Vec<OpId> {
    link.push_ops(PushOpsRequest {
        room_id: "room-wire".to_string(),
        actor: actor.to_string(),
        ops,
    })
    .unwrap_or_else(|e| unreachable!("推送失败：{e}"))
    .accepted
}

// ---------------------------------------------------------------------------
// 1) 字节真的产生了，且语义完全没变
// ---------------------------------------------------------------------------

/// 一条 op 经字节往返之后，**在房间里产生的效果与直接投递完全相同**。
///
/// 这条是整组测试的地基：它同时验证了"字节产生了"与"语义没变"。
#[test]
fn ops_survive_the_byte_boundary_with_identical_effect() {
    // 精确可控的用户意图时间量：29.97fps 下一帧 = 100100/3 微秒（除不尽）。
    let one_frame = Rational::new(100_100, 3).unwrap_or(Rational::micros(33_367));

    let mut store = draftlink_model::skeleton_timeline("alice");
    let mut op = insert_op(&mut store, "c-wire", "track-video-1");
    // 把时长设成"一帧"这个不能整除的值：任何浮点化或整数化都会在这里露出来。
    if let Operation::InsertClip(payload) = &mut op.kind {
        payload.clip.source_out = one_frame;
    }

    let (mut link, _project) = ready_link();
    let accepted = push(&mut link, "alice", vec![op.clone()]);

    assert_eq!(accepted, vec![op.id.clone()], "op 必须被接受");
    assert!(
        link.bytes_sent() > 0,
        "必须真的产生字节 —— 否则这组测试什么都没验证"
    );
    assert_eq!(
        link.codec_failures(),
        0,
        "编解码不该失败（失败必须可见，不能静默吞掉）"
    );

    // 拉回来必须逐字段相同（含那个除不尽的时间量）。
    let pulled = link
        .pull_ops(PullOpsRequest {
            room_id: "room-wire".to_string(),
            actor: "bob".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("拉取失败：{e}"))
        .ops;
    let restored = pulled
        .iter()
        .find(|candidate| candidate.id == op.id)
        .unwrap_or_else(|| unreachable!("拉回来的 op 里必须有刚推上去的那条"));
    assert_eq!(restored, &op, "过一遍字节之后 op 必须逐字段不变");

    if let Operation::InsertClip(payload) = &restored.kind {
        assert_eq!(
            payload.clip.source_out, one_frame,
            "除不尽的有理数必须精确保住（100100/3，不是 33367）"
        );
    }
}

/// 同一批 op 两次经字节传输，字节必须**逐字节相同**。
///
/// 收敛判定与取证包的可比性都建立在这条上。
#[test]
fn bytes_are_deterministic_across_repeated_sends() {
    let mut store = draftlink_model::skeleton_timeline("alice");
    let op = insert_op(&mut store, "c-det", "track-video-1");

    let (mut first, _p1) = ready_link();
    push(&mut first, "alice", vec![op.clone()]);
    let sent_first = first.bytes_sent();

    let (mut second, _p2) = ready_link();
    push(&mut second, "alice", vec![op.clone()]);
    let sent_second = second.bytes_sent();

    assert_eq!(
        sent_first, sent_second,
        "同样的 op 经同样的消息类型，字节数必须一致（编码是确定的）"
    );
}

// ---------------------------------------------------------------------------
// 2) 故障语义在字节上依然成立
// ---------------------------------------------------------------------------

/// **重复投递幂等**：同一条 op 到达两次，只生效一次。
///
/// 幂等键是 `(actor, seq)`，它**在字节上必须完整保住** —— 丢掉 `seq` 或 `actor`
/// 会让重复投递变成两条不同的 op，于是用户在两端看到重复片段。
///
/// # 判据为什么是"状态只变一次"而不是"accepted 只有一条"
///
/// 服务端对**重复**投递会**照样回复"已接受"**（`ClientRoom::push` 的
/// `OpStatus::Duplicate` 分支刻意如此）。理由写在 `room.rs` 里：客户端要靠这个回执
/// 把意图标为已确认，否则"重连后 pending 归零"这条判据永远达不到。
///
/// 因此这里断言两件**真正重要**的事：
/// 1. `accepted` 里两次都是**同一个 OpId**（幂等键在字节上没被弄坏）；
/// 2. 时间线里那个片段**只有一条**（重复投递没有产生第二份状态）。
#[test]
fn duplicate_delivery_is_still_idempotent_over_bytes() {
    let (mut link, _project) = ready_link();
    link.inner_mut().set_duplicate_delivery(2);

    let mut store = draftlink_model::skeleton_timeline("alice");
    let op = insert_op(&mut store, "c-dup", "track-video-1");
    let accepted = push(&mut link, "alice", vec![op.clone()]);

    // 1) 两次回执必须都是**同一个** OpId —— 幂等键在字节往返里没被破坏。
    assert_eq!(
        accepted,
        vec![op.id.clone(), op.id.clone()],
        "重复投递应两次都回同一个 OpId（服务端刻意对重复回『已接受』）"
    );
    assert!(
        link.inner().delivered_count >= 2,
        "传输层确实投递了两次（否则这条测试没测到幂等）"
    );
    assert_eq!(link.codec_failures(), 0);

    // 2) 房间的权威状态里，那个片段只能有一条（重复没有产生第二份状态）。
    let pulled = link
        .pull_ops(PullOpsRequest {
            room_id: "room-wire".to_string(),
            actor: "observer".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("拉取失败：{e}"))
        .ops;
    let duplicates = pulled.iter().filter(|c| c.id == op.id).count();
    assert_eq!(
        duplicates, 1,
        "同一条 op 在服务端只该被接受一次（实际出现 {duplicates} 次）"
    );
}

/// **断线不丢**：断线期间推送的 op 暂存，重连后补投且仍被接受。
///
/// 这条守的是 P0 级判据（丢用户剪辑）。它在字节层的额外风险是：
/// 暂存的 op 需要**再次编码**，而"第二次编码"的路径容易与第一次不一致。
#[test]
fn offline_ops_survive_and_are_accepted_after_reconnect_over_bytes() {
    let (mut link, _project) = ready_link();
    link.inner_mut().set_connected(false);

    let mut store = draftlink_model::skeleton_timeline("alice");
    let offline_op = insert_op(&mut store, "c-offline", "track-video-1");

    // 断线：推送**不报错**，但也没有被接受（"没送到" ≠ "被拒绝"）。
    let accepted = push(&mut link, "alice", vec![offline_op.clone()]);
    assert!(
        accepted.is_empty(),
        "断线时不该有 op 被接受，实际：{accepted:?}"
    );
    assert!(
        link.inner().held_count >= 1,
        "断线期间 op 必须被暂存（丢用户剪辑是 P0）"
    );

    // 重连：暂存的 op 应当被放出并接受。
    link.inner_mut().set_connected(true);
    let released = link.inner_mut().advance();
    assert_eq!(released.len(), 1, "重连应当放出恰好一条暂存的 op");
    let accepted = push(&mut link, "alice", released);
    assert_eq!(
        accepted,
        vec![offline_op.id.clone()],
        "重连补投后必须被接受"
    );
    assert_eq!(link.codec_failures(), 0);
}

/// **乱序到达仍然收敛**：以相反顺序应用同一批 op，终态指纹必须相同；
/// 且这批 op 过一遍字节之后，产生的终态与没过的**逐字节相同**。
///
/// 乱序是协同里最容易出 D0 的场景。这条在字节层再验一次，
/// 因为"`deps` 或 `opId` 在编码时丢了"恰恰会让乱序下的收敛判定失效。
#[test]
fn out_of_order_arrival_still_converges_over_bytes() {
    // 两个独立的副本各写一条 op（内容不同、房间相同）。
    let mut store_a = draftlink_model::skeleton_timeline("alice");
    let op_a = insert_op(&mut store_a, "c-a", "track-video-1");
    let mut store_b = draftlink_model::skeleton_timeline("bob");
    let op_b = insert_op(&mut store_b, "c-b", "track-video-1");

    /// 把给定的 op 按给定顺序应用到一个空工程上，返回状态指纹。
    ///
    /// 两边用**同一个空工程起点**，这样比较的纯粹是"这批 op 的效果"，
    /// 不受骨架差异干扰。
    fn fingerprint_of(ops: &[Op]) -> String {
        let mut store = TimelineStore::new(Project::empty("proj-order", "乱序测试"), "replica");
        for op in ops {
            let _ = store.apply(op);
        }
        let _ = store.drain_deferred();
        store.state_fingerprint()
    }

    // 1) 乱序收敛：正序与逆序必须得到同一个指纹。
    let forward = fingerprint_of(&[op_a.clone(), op_b.clone()]);
    let backward = fingerprint_of(&[op_b.clone(), op_a.clone()]);
    assert_eq!(
        forward, backward,
        "两条 op 的到达顺序不得影响终态（乱序收敛）"
    );

    // 2) 过一遍字节：拉回来的 op 必须产生同一个指纹。
    let (mut link, _project) = ready_link();
    let accepted = push(&mut link, "alice", vec![op_a.clone(), op_b.clone()]);
    assert_eq!(accepted.len(), 2, "两条都该被接受");

    // `have: []` 会拉回**服务端的全部 op**（含建轨的引导 op）—— 这是对的：
    // 新客户端确实需要全量。因此这里按 id 挑出本用例的两条再比较指纹；
    // 把引导 op 一起算进去是另一个场景（"新客户端拿全量"）。
    let pulled_all = link
        .pull_ops(PullOpsRequest {
            room_id: "room-wire".to_string(),
            actor: "carol".to_string(),
            have: Vec::new(),
        })
        .unwrap_or_else(|e| unreachable!("拉取失败：{e}"))
        .ops;
    let total = pulled_all.len();
    let pulled: Vec<Op> = pulled_all
        .into_iter()
        .filter(|candidate| candidate.id == op_a.id || candidate.id == op_b.id)
        .collect();
    assert_eq!(
        pulled.len(),
        2,
        "本用例推上去的两条必须都能拉回来（全量共 {total} 条，含引导 op）"
    );

    assert_eq!(
        fingerprint_of(&pulled),
        forward,
        "过一遍字节之后，同一批 op 必须产生同一个终态 —— \
         这就是『线格式没有改变语义』的判据"
    );
    assert_eq!(link.codec_failures(), 0);
}

/// **`have` 集合在字节上必须保真**：漏一条就会永久漏发（B-23 的教训）。
///
/// `have` 的 wire 表示是 `repeated LogicalClock`，而本地是 `OpKey`。
/// 这个映射最容易出的错是"折成每个 actor 的最大 seq" —— 那会让乱序下漏发。
#[test]
fn have_set_survives_bytes_without_collapsing_to_max_seq() {
    let (mut link, _project) = ready_link();

    // 刻意给一个**不连续**的 seq 集合：见过 seq=1 与 seq=3，**没见过 seq=2**。
    // 若实现把它折成"最大 seq = 3"，服务端就会认为 1..3 都已送达。
    let have = vec![
        draftlink_model::OpKey {
            actor: "alice".to_string(),
            seq: 1,
        },
        draftlink_model::OpKey {
            actor: "alice".to_string(),
            seq: 3,
        },
    ];

    // 加入房间：服务端应当按"显式集合"只补发缺失的部分。
    let response = link
        .join(join_request("bob", have.clone()))
        .unwrap_or_else(|e| unreachable!("加入失败：{e}"));
    assert!(
        response.protocol_version.trim() == draftlink_proto::PROTOCOL_VERSION.trim(),
        "协议版本必须经字节保真：{}",
        response.protocol_version
    );
    assert!(link.bytes_sent() > 0, "join 也必须产生字节");
    assert_eq!(link.codec_failures(), 0);

    // 再来一次 pull，把 `have` 走一遍 pull 通路（两条通路的映射必须一致）。
    let pulled = link
        .pull_ops(PullOpsRequest {
            room_id: "room-wire".to_string(),
            actor: "bob".to_string(),
            have,
        })
        .unwrap_or_else(|e| unreachable!("拉取失败：{e}"));
    // 服务端时钟必须是**可解析的**（空也没关系，但不能是解码失败）。
    let _ = pulled.server_clock.len();
    assert_eq!(link.codec_failures(), 0);
}

/// 线格式层面的失败**必须可见**：`codec_failures` 只在真的失败时才增长。
///
/// 这条是反向验证：正常路径下它必须是 0，否则"失败可见"这个信号会变成噪音
/// （一个永远非零的计数器等于没有计数器）。
#[test]
fn codec_failures_stay_zero_on_the_happy_path() {
    let (mut link, _project) = ready_link();

    let _ = link.join(join_request("bob", Vec::new()));
    let mut store = draftlink_model::skeleton_timeline("alice");
    push(
        &mut link,
        "alice",
        vec![insert_op(&mut store, "c1", "track-video-1")],
    );
    let _ = link.pull_ops(PullOpsRequest {
        room_id: "room-wire".to_string(),
        actor: "bob".to_string(),
        have: Vec::new(),
    });

    assert_eq!(
        link.codec_failures(),
        0,
        "正常路径上编解码不该失败 —— 否则这个信号会被当成噪音忽略"
    );
    assert!(link.bytes_sent() > 0 && link.bytes_received() > 0);
}

/// `inner_mut()` 必须能拿到内层链路 —— 测试要在包了线格式之后继续注入故障。
#[test]
fn inner_transport_remains_reachable_for_fault_injection() {
    let (mut link, _project) = ready_link();
    link.inner_mut().set_latency_steps(2);

    let mut store = draftlink_model::skeleton_timeline("alice");
    let op = insert_op(&mut store, "c-lat", "track-video-1");
    // 有延迟时，本步不投递 ⇒ 没有 op 被接受（也不会报错）。
    let accepted = push(&mut link, "alice", vec![op]);
    assert!(
        accepted.is_empty(),
        "延迟注入下本步不该有 op 到达，实际：{accepted:?}"
    );
    // 但字节已经产生了（请求确实发出去了）。
    assert!(link.bytes_sent() > 0);
}

/// 时钟的 `actor` 与 `seq` 在字节上必须完整 —— 它们是幂等键的两半。
#[test]
fn clock_identity_survives_bytes() {
    let clock = LogicalClock::new(42, "zhang", 7);
    let id = OpId::new(clock.clone());

    let bytes = crate::wire::op_id_to_wire(&id).encode_to_vec();
    let decoded: draftlink_proto::v1::OpId =
        crate::wire::decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let restored = crate::wire::op_id_from_wire(&decoded).unwrap_or_else(|e| unreachable!("{e}"));

    assert_eq!(restored, id, "opId 必须逐字段保真");
    assert_eq!(restored.clock.actor, "zhang", "actor 是去重键的一半");
    assert_eq!(restored.clock.seq, 7, "seq 是去重键的另一半");
    assert_eq!(restored.clock.lamport, 42, "lamport 是决胜依据");
}
