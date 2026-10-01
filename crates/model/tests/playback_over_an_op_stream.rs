//! **播放计划随真实编辑流变化**（WS3-03 的"时序"层）。
//!
//! L1 用直接构造的时间线钉住规则（半开区间、层序、源时间映射），L2 用属性证明"任意情形"，
//! 这一层补的是**第三种来源**：时间线由**真实 op 流**（`TimelineStore::apply`，含重叠推后与
//! 约束修复）演化而来，每一步之后都按**独立推导的期望值**检查某一时刻的计划。
//!
//! 为什么这一层不能省：`derive_track` 的结果在"插入 / 移动 / 裁剪 / 删除"之后会**改写**
//! （重叠推后、序列累计、墓碑退出），而"播放看到的东西"必须跟着改写走。直接构造的时间线
//! 永远停在初始形状，**碰不到**这些演化。
//!
//! 期望值全部由脚本**手推**（不是从实现倒填）—— 每一条断言旁边的注释就是推导过程。

use draftlink_model::{
    envelope, Anchor, Clip, DeleteClipOp, DeletePolicy, InsertClipOp, LogicalClock, MoveClipOp, Op,
    OpId, Operation, PlaybackIndex, Project, Rational, SetTrackOp, TimelineStore, Track, TrackKind,
    TrimClipOp, SKELETON_ROOM,
};

fn us(micros: i64) -> Rational {
    Rational::micros(micros)
}

fn op_id(lamport: u64) -> OpId {
    OpId::new(LogicalClock::new(lamport, "alice", lamport))
}

fn clip_on(track_id: &str, clip_id: &str, start: Rational, in_us: i64, out_us: i64) -> Clip {
    let length_ms = (out_us - in_us) / 1000;
    Clip {
        clip_id: clip_id.to_string(),
        track_id: track_id.to_string(),
        asset_id: format!("draftlink-asset-v1:sha256:{clip_id}:{length_ms}"),
        source_in: us(in_us),
        source_out: us(out_us),
        anchor: Anchor::tail(),
        order_clock: None,
        place_clock: None,
        start,
        cut_clock: None,
        properties: Vec::new(),
        tombstone: None,
    }
}

fn set_track(lamport: u64, track_id: &str, kind: TrackKind, index: u32) -> Op {
    envelope(
        op_id(lamport),
        SKELETON_ROOM,
        "0.1.0",
        Operation::SetTrack(SetTrackOp {
            track: Track {
                track_id: track_id.to_string(),
                kind,
                index,
                locked: false,
                owner_hint: None,
            },
        }),
    )
}

fn insert(lamport: u64, clip: Clip) -> Op {
    envelope(
        op_id(lamport),
        SKELETON_ROOM,
        "0.1.0",
        Operation::InsertClip(Box::new(InsertClipOp {
            clip,
            anchor: Anchor::tail(),
            on_anchor_deleted: DeletePolicy::Recycle,
        })),
    )
}

fn plan_ids(index: &PlaybackIndex, at: Rational) -> Vec<String> {
    index
        .plan(at)
        .layers
        .iter()
        .map(|layer| layer.id.clip_id.clone())
        .collect()
}

fn plan_times(index: &PlaybackIndex, at: Rational) -> Vec<Rational> {
    index
        .plan(at)
        .layers
        .iter()
        .map(|layer| layer.source_time)
        .collect()
}

/// 一套新库（时间型轨道 `t1` 已就位）。
fn fresh() -> TimelineStore {
    let mut store = TimelineStore::new(Project::empty("p-playback", "播放时序"), "alice");
    let _ = store.apply(&set_track(1, "t1", TrackKind::Timed, 0));
    store
}

/// 时间型轨道：插入 → **重叠推后** → 播放计划必须跟着派生落点走。
#[test]
fn a_timed_track_follows_the_repair_that_pushes_clips_back() {
    let mut store = fresh();
    // ① 插 a：[0, 1s)。期望：t=0.5s 只有 a，源时间 0.5s。
    let _ = store.apply(&insert(2, clip_on("t1", "a", us(0), 0, 1_000_000)));
    let index = PlaybackIndex::build(&store.timeline);
    assert_eq!(plan_ids(&index, us(500_000)), vec!["a"]);
    assert_eq!(plan_times(&index, us(500_000)), vec![us(500_000)]);

    // ② 插 b，意图也是 0 ⇒ 修复把它推后到 a 的结束点（1s）。
    //    期望：t=1.2s 只有 b，**源时间是 0.2s**（b 在时间线上的落点是 1s）。
    let outcome = store.apply(&insert(3, clip_on("t1", "b", us(0), 0, 1_000_000)));
    assert!(
        outcome
            .repairs
            .iter()
            .any(|notice| notice.rule == "overlap_push_back"),
        "夹具自检：这一步必须真的触发重叠推后，否则本判据什么都没验"
    );
    let index = PlaybackIndex::build(&store.timeline);
    assert_eq!(
        plan_ids(&index, us(500_000)),
        vec!["a"],
        "0.5s 处仍然只有 a（b 被推后了）"
    );
    assert_eq!(plan_ids(&index, us(1_200_000)), vec!["b"]);
    assert_eq!(
        plan_times(&index, us(1_200_000)),
        vec![us(200_000)],
        "b 的源时间 = 播放头 - **派生落点**（1s），不是意图（0）"
    );
    assert_eq!(index.end(), Some(us(2_000_000)));

    // ③ 移动 b 到 2.5s：它后面没有东西挡着 ⇒ 落点就是 2.5s。
    //    期望：t=2.0s 起**没有层**（中间空了一段），t=2.6s 是 b、源时间 0.1s。
    let _ = store.apply(&envelope(
        op_id(4),
        SKELETON_ROOM,
        "0.1.0",
        Operation::MoveClip(Box::new(MoveClipOp {
            clip_id: "b".to_string(),
            to_track_id: "t1".to_string(),
            to_anchor: Anchor::tail(),
            to_start: us(2_500_000),
            keep_linkage: true,
        })),
    ));
    let index = PlaybackIndex::build(&store.timeline);
    assert_eq!(
        plan_ids(&index, us(900_000)),
        vec!["a"],
        "a 仍然只在 [0, 1s)"
    );
    assert!(
        index.plan(us(1_500_000)).is_empty(),
        "a 已在 1s 结束、b 被移到 2.5s ⇒ 1.5s 处是空的"
    );
    assert!(
        index.plan(us(2_000_000)).is_empty(),
        "a 结束、b 还没开始 ⇒ 中间必须真的是空的（不许把空隙填上）"
    );
    assert_eq!(plan_ids(&index, us(2_600_000)), vec!["b"]);
    assert_eq!(plan_times(&index, us(2_600_000)), vec![us(100_000)]);

    // ④ 裁剪 b 到 0.5s 长（保留素材后 0.5s：入点 0.5s、出点 1s）。
    //    期望：b 覆盖 [2.5s, 3.0s)，t=2.9s 的源时间是 0.9s。
    let _ = store.apply(&envelope(
        op_id(5),
        SKELETON_ROOM,
        "0.1.0",
        Operation::TrimClip(TrimClipOp {
            clip_id: "b".to_string(),
            new_source_in: us(500_000),
            new_source_out: us(1_000_000),
            ripple: false,
        }),
    ));
    let index = PlaybackIndex::build(&store.timeline);
    assert_eq!(plan_ids(&index, us(2_900_000)), vec!["b"]);
    assert_eq!(plan_times(&index, us(2_900_000)), vec![us(900_000)]);
    assert!(
        index.plan(us(3_000_000)).is_empty(),
        "裁剪之后 b 在 3.0s 结束 ⇒ 那一刻没有层"
    );

    // ⑤ 删除 a：它立刻从计划里消失，而 b **不动**（时间型轨道上删除不搬别人）。
    let _ = store.apply(&envelope(
        op_id(6),
        SKELETON_ROOM,
        "0.1.0",
        Operation::DeleteClip(DeleteClipOp {
            clip_id: "a".to_string(),
            policy: DeletePolicy::Recycle,
            recycle_window_ms: 5_000,
        }),
    ));
    let index = PlaybackIndex::build(&store.timeline);
    assert!(
        index.plan(us(500_000)).is_empty(),
        "被删的片段不许再出现在任何一帧里"
    );
    assert_eq!(
        plan_ids(&index, us(2_600_000)),
        vec!["b"],
        "删除 a 不改变 b 的落点（时间型轨道的删除不波纹）"
    );
    assert_eq!(index.segment_count(), 1);
}

/// 序列型轨道：**顺序是真相、位置是结果** —— 删除中间一段会让后面全部前移。
#[test]
fn a_sequence_track_shifts_everything_after_a_delete() {
    let mut store = TimelineStore::new(Project::empty("p-seq", "顺序"), "alice");
    let _ = store.apply(&set_track(1, "seq", TrackKind::Sequence, 0));
    for (lamport, clip_id) in [(2u64, "a"), (3, "b"), (4, "c")] {
        // 序列轨道的 `start` 全是 0：位置由顺序累计决定（这正是"读派生结果"的意义）。
        let _ = store.apply(&insert(
            lamport,
            clip_on("seq", clip_id, us(0), 0, 1_000_000),
        ));
        // 必须按顺序追加到 sequences 里（`InsertClip` 的锚点决定顺序）。
    }
    let index = PlaybackIndex::build(&store.timeline);
    // 顺序 = 插入顺序 ⇒ 位置 0 / 1s / 2s。
    assert_eq!(plan_ids(&index, us(500_000)), vec!["a"]);
    assert_eq!(plan_ids(&index, us(1_500_000)), vec!["b"]);
    assert_eq!(plan_ids(&index, us(2_500_000)), vec!["c"]);
    assert_eq!(index.end(), Some(us(3_000_000)));

    // 删掉中间的 b：c 必须**前移**到 [1s, 2s)（顺序是真相）。
    let _ = store.apply(&envelope(
        op_id(5),
        SKELETON_ROOM,
        "0.1.0",
        Operation::DeleteClip(DeleteClipOp {
            clip_id: "b".to_string(),
            policy: DeletePolicy::Recycle,
            recycle_window_ms: 5_000,
        }),
    ));
    let index = PlaybackIndex::build(&store.timeline);
    assert_eq!(
        plan_ids(&index, us(1_500_000)),
        vec!["c"],
        "删掉 b 之后 c 前移到第二个槽位（累计和变了）"
    );
    assert!(
        index.plan(us(2_500_000)).is_empty(),
        "总时长缩短到 2 秒 ⇒ 2.5s 处没有层"
    );
    assert_eq!(index.end(), Some(us(2_000_000)));
}

/// **两个副本（不同到达顺序）在每一帧看到的必须一样** —— 播放计划也要收敛。
///
/// 这条把"渲染"接回协同纪律：状态指纹相同只说明"数据一样"，计划相同才说明"画面一样"。
#[test]
fn two_replicas_see_the_same_frames_whatever_the_arrival_order() {
    let script = |store: &mut TimelineStore, order: &[usize]| {
        let mut ops: Vec<Op> = vec![set_track(1, "t1", TrackKind::Timed, 0)];
        // 三条插入 + 一次移动（意图互相重叠，修复会把它们排开）+ 一次裁剪。
        ops.push(insert(2, clip_on("t1", "a", us(0), 0, 1_000_000)));
        ops.push(insert(3, clip_on("t1", "b", us(0), 0, 2_000_000)));
        ops.push(insert(4, clip_on("t1", "c", us(400_000), 0, 500_000)));
        ops.push(envelope(
            op_id(5),
            SKELETON_ROOM,
            "0.1.0",
            Operation::MoveClip(Box::new(MoveClipOp {
                clip_id: "c".to_string(),
                to_track_id: "t1".to_string(),
                to_anchor: Anchor::tail(),
                to_start: us(1_200_000),
                keep_linkage: true,
            })),
        ));
        ops.push(envelope(
            op_id(6),
            SKELETON_ROOM,
            "0.1.0",
            Operation::TrimClip(TrimClipOp {
                clip_id: "b".to_string(),
                new_source_in: us(0),
                new_source_out: us(1_500_000),
                ripple: false,
            }),
        ));
        for &index in order {
            if let Some(op) = ops.get(index) {
                let _ = store.apply(op);
            }
        }
        let _ = store.drain_deferred();
    };

    let mut forward = TimelineStore::new(Project::empty("p-order", "顺序"), "alice");
    script(&mut forward, &(0..6).collect::<Vec<usize>>());
    let mut backward = TimelineStore::new(Project::empty("p-order", "顺序"), "alice");
    script(&mut backward, &(0..6).rev().collect::<Vec<usize>>());

    // 夹具自检：两条路径确实产出了**同一个状态**（否则下面比较的是两份不同的输入）。
    assert_eq!(
        forward.state_fingerprint(),
        backward.state_fingerprint(),
        "两种到达顺序必须收敛到同一份状态（否则本判据的前提不成立）"
    );

    let a = PlaybackIndex::build(&forward.timeline);
    let b = PlaybackIndex::build(&backward.timeline);
    assert_eq!(a.segment_count(), b.segment_count());
    assert_eq!(a.end(), b.end());
    // 逐帧比对：60 帧覆盖约 2 秒（29.97fps 下一帧 100100/3 微秒）。
    let rate = Rational::frames_per_second(30_000, 1001).unwrap_or(Rational::micros(33_367));
    for frame in 0..60i64 {
        let plan_a = a.plan_at_frame(frame, rate);
        let plan_b = b.plan_at_frame(frame, rate);
        assert_eq!(
            plan_a, plan_b,
            "第 {frame} 帧两端计划不同 ⇒ 两个协作者看到的画面不同"
        );
    }
}
