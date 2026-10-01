//! **1000 片段的每帧预算**（WS3-03 的出口判据"1000 片段稳定 60fps"的可判定形态）。
//!
//! 判据分两半，**刻意分开**：
//!
//! 1. **确定性的一半**（进门禁）：每帧检查的候选跨度数、以及"层集合变化的帧数必须恰好等于
//!    边界数"。计数与会计等式是确定的 —— 它们不会因为机器忙就变红；
//! 2. **墙钟的一半**（`#[ignore]`，由人或定时任务跑）：真的量一遍每帧规划耗时。
//!    把它放进每次合并的门禁等于引入一条会随机变红的判据（B-46 的教训），
//!    而不量它又等于把"60fps"当成口号 —— 因此它在这里，但**要显式请它跑**。
//!
//! **诚实边界**：这里量的是**计划**（`PlaybackIndex::plan`），不是解码与上屏。
//! 60fps 的另外半边（真实解码、合成、GPU 上屏）不在本文件的覆盖面上，
//! 登记为 `docs/process/known-gaps.md` 的 G-76。

use draftlink_model::{
    envelope, Anchor, Clip, DeletePolicy, InsertClipOp, LogicalClock, Op, OpId, Operation,
    PlaybackIndex, Project, Rational, SetTrackOp, Timeline, TimelineStore, Track, TrackKind,
    SKELETON_ROOM,
};

/// 1000 个片段、每个 1 秒、紧邻排列（共 1000 秒）。
const CLIPS: i64 = 1000;
const HZ: i64 = 60;
/// 播放 **1000 秒**（60fps ⇒ 60000 帧）：足以扫过**全部 999 个边界**，
/// 因此"层集合变化的次数"可以拿边界数当期望值（见判据）。
const FRAMES: i64 = HZ * CLIPS;

fn us(micros: i64) -> Rational {
    Rational::micros(micros)
}

fn rate() -> Rational {
    Rational::frames_per_second(HZ, 1).unwrap_or(Rational::micros(16_667))
}

/// 直接构造（**绕开 op 路径**）：这里要的是"1000 个片段的时间线"这个形状，
/// 而不是"1000 条 op 的修复过程"（后者由下面的 `#[ignore]` 判据用真实路径跑）。
fn thousand_clip_timeline() -> Timeline {
    let mut timeline = Timeline::empty(Project::empty("p-1000", "1000 片段"));
    timeline.tracks.insert(
        0,
        Track {
            track_id: "t1".to_string(),
            kind: TrackKind::Timed,
            index: 0,
            locked: false,
            owner_hint: None,
        },
    );
    for index in 0..CLIPS {
        let clip_id = format!("c{index}");
        let start = us(index * 1_000_000);
        let clip = Clip {
            clip_id: clip_id.clone(),
            track_id: "t1".to_string(),
            asset_id: format!("draftlink-asset-v1:sha256:{index}:1000"),
            source_in: us(200_000),
            source_out: us(1_200_000),
            anchor: Anchor::tail(),
            order_clock: None,
            place_clock: None,
            start,
            cut_clock: None,
            properties: Vec::new(),
            tombstone: None,
        };
        timeline.clips.insert(clip_id, clip);
    }
    timeline
}

/// 确定性判据：60 秒 × 60fps 扫过 1000 片段，**每帧工作量与片段总数无关**，
/// 且**层集合变化的次数恰好等于边界数**（不多不少）。
#[test]
fn a_thousand_clip_sweep_stays_within_the_frame_budget() {
    let timeline = thousand_clip_timeline();
    let index = PlaybackIndex::build(&timeline);
    assert_eq!(index.segment_count(), CLIPS as usize);
    assert_eq!(index.end(), Some(us(CLIPS * 1_000_000)));
    let rate = rate();

    let mut worst = 0usize;
    let mut total = 0usize;
    let mut changes = 0usize;
    let mut previous: Option<draftlink_model::FramePlan> = None;
    for frame in 0..FRAMES {
        let plan = index
            .plan_at_frame(frame, rate)
            .unwrap_or_else(|| index.plan(us(frame * 1_000_000 / HZ)));
        assert_eq!(
            plan.len(),
            1,
            "第 {frame} 帧必须恰好一层（片段紧邻排列，1 秒一换）"
        );
        worst = worst.max(plan.examined);
        total = total.saturating_add(plan.examined);
        if let Some(before) = previous.as_ref() {
            let delta = plan.delta_from(before);
            if !delta.layer_set_unchanged {
                changes = changes.saturating_add(1);
                assert_eq!(delta.added.len(), 1, "换层时恰好进来一层");
                assert_eq!(delta.removed.len(), 1, "换层时恰好出去一层");
                assert_eq!(delta.kept, 0, "紧邻排列下没有重叠的层");
            }
        }
        previous = Some(plan);
    }

    // 边界数：1000 个片段 ⇒ 999 次"换层"（每次换层都恰好落在 1 秒的整数倍上，
    // 而 60fps 下 1 秒正好是 60 帧 ⇒ 每一帧都不会错过边界）。
    assert_eq!(
        changes,
        (CLIPS - 1) as usize,
        "层集合变化的帧数必须**恰好**等于边界数：多一次是多画了，少一次是漏了"
    );
    let average = total / usize::try_from(FRAMES).unwrap_or(1);
    println!(
        "实况：{CLIPS} 片段 · {FRAMES} 帧 · 每帧检查候选跨度 平均 {average} 最坏 {worst} · 换层 {changes} 次"
    );
    assert!(
        worst <= 64,
        "单帧检查的候选跨度必须是对数级（实测最坏 {worst}）—— 线性扫描会到 {CLIPS}"
    );
}

/// 同一批素材经**真实 op 路径**建起来（含每一轮的重叠推后与序列重算），
/// 再量一遍每帧规划耗时。
///
/// **默认不跑**：它是 L4 性能判据（墙钟）。请显式跑：
/// `cargo test -p draftlink-model --test playback_budget_1000_clips -- --ignored --nocapture`
#[test]
#[ignore = "L4 性能：墙钟判据默认不进门禁，由人或定时任务显式跑（--ignored）"]
fn the_hundredth_frame_budget_holds_on_an_op_built_timeline() {
    let started = std::time::Instant::now();
    let mut store = TimelineStore::new(Project::empty("p-ops", "op 路径"), "alice");
    let _ = store.apply(&envelope(
        OpId::new(LogicalClock::new(1, "alice", 1)),
        SKELETON_ROOM,
        "0.1.0",
        Operation::SetTrack(SetTrackOp {
            track: Track {
                track_id: "t1".to_string(),
                kind: TrackKind::Timed,
                index: 0,
                locked: false,
                owner_hint: None,
            },
        }),
    ));
    let mut ops: Vec<Op> = Vec::with_capacity(CLIPS as usize);
    for index in 0..CLIPS {
        let clip_id = format!("c{index}");
        let clip = Clip {
            clip_id: clip_id.clone(),
            track_id: "t1".to_string(),
            asset_id: format!("draftlink-asset-v1:sha256:{index}:1000"),
            source_in: us(0),
            source_out: us(1_000_000),
            anchor: Anchor::tail(),
            order_clock: None,
            place_clock: None,
            start: us(index * 1_000_000),
            cut_clock: None,
            properties: Vec::new(),
            tombstone: None,
        };
        ops.push(envelope(
            OpId::new(LogicalClock::new(
                index as u64 + 2,
                "alice",
                index as u64 + 2,
            )),
            SKELETON_ROOM,
            "0.1.0",
            Operation::InsertClip(Box::new(InsertClipOp {
                clip,
                anchor: Anchor::tail(),
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        ));
    }
    for op in &ops {
        let _ = store.apply(op);
    }
    let build_cost = started.elapsed();
    assert_eq!(store.timeline.clips.len(), CLIPS as usize);

    let index = PlaybackIndex::build(&store.timeline);
    let rate = rate();
    let started = std::time::Instant::now();
    let mut total_examined = 0usize;
    for frame in 0..FRAMES {
        if let Some(plan) = index.plan_at_frame(frame, rate) {
            total_examined = total_examined.saturating_add(plan.examined);
        }
    }
    let sweep = started.elapsed();
    let per_frame_ns = sweep.as_nanos() / u128::try_from(FRAMES).unwrap_or(1);
    println!(
        "实况（真实 op 路径 · debug 构建）：{CLIPS} 条 op 建库 {build_cost:?} · \
         {FRAMES} 帧规划共 {sweep:?}（每帧 {per_frame_ns} ns，预算 16 666 000 ns）· \
         累计检查候选跨度 {total_examined}"
    );
    assert!(
        per_frame_ns < 16_666_000,
        "每帧规划必须远在 16.6ms 预算之内（实测 {per_frame_ns} ns）"
    );
}
