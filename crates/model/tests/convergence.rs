//! 时间线内核集成测试（**L1 单元 + L2 属性的最小集**）。
//!
//! 这些测试存在的意义不是"证明代码能跑"，而是把四条协同判据钉死：
//! 1. 幂等：同一 op 重复投递只生效一次（WS2-02）
//! 2. 收敛与到达顺序无关（VS-01 / L2）
//! 3. 并发插入锚点保持：锚点被删也不丢插入（WS1-03）
//! 4. 修复必须可见：夹取/推后都产出 RepairNotice（§1.2）
//!
//! 测试函数名用 ASCII 而非中文：CI 以 `-D warnings` 跑 clippy，
//! 而非 ASCII 标识符会触发 `uncommon_codepoints` 一类 lint，让"门禁噪音"淹没真问题。
//!
//! **未编译验证**：本机无 Rust 工具链（见 `docs/process/known-gaps.md`）。

use draftlink_model::{
    apply_with_history, envelope, repair_overlaps, resolve_track_anchors, skeleton_timeline,
    Anchor, Clip, DeleteClipOp, DeletePolicy, History, InsertClipOp, Intent, IntentState,
    LogicalClock, MoveClipOp, Op, OpId, OpStatus, Operation, Project, Rational, RepairNotice,
    ResolutionVia, SetPropertyOp, Timeline, TrackKind, TrimClipOp, UndoOp, SKELETON_ROOM,
};

fn rat(num: i64, den: i64) -> Rational {
    Rational::new(num, den).unwrap_or(Rational::ZERO)
}

fn us(v: i64) -> Rational {
    Rational::micros(v)
}

fn clip(id: &str, track: &str, in_us: i64, out_us: i64, anchor: Anchor) -> Clip {
    Clip {
        clip_id: id.to_string(),
        track_id: track.to_string(),
        asset_id: format!("sha256:{id}"),
        source_in: us(in_us),
        source_out: us(out_us),
        anchor,
        start: Rational::ZERO,
        order_clock: None,
        cut_clock: None,
        place_clock: None,
        properties: Vec::new(),
        tombstone: None,
    }
}

fn op(id: OpId, kind: Operation) -> Op {
    envelope(id, SKELETON_ROOM, "0.1.0", kind)
}

fn cid(lamport: u64, actor: &str, seq: u64) -> OpId {
    OpId::new(LogicalClock::new(lamport, actor, seq))
}

fn insert(clip: Clip, anchor: Anchor, policy: DeletePolicy) -> Operation {
    Operation::InsertClip(Box::new(InsertClipOp {
        clip,
        anchor,
        on_anchor_deleted: policy,
    }))
}

#[test]
fn skeleton_exposes_both_track_kinds() {
    let store = skeleton_timeline("alice");
    let kinds: Vec<TrackKind> = store.timeline.tracks.values().map(|t| t.kind).collect();
    assert!(kinds.contains(&TrackKind::Sequence), "必须有序列型轨道");
    assert!(kinds.contains(&TrackKind::Timed), "必须有时间型轨道");
}

#[test]
fn sequence_positions_are_derived_from_order() {
    let mut store = skeleton_timeline("alice");
    let ops = [
        op(
            store.next_op_id(),
            insert(
                clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
                Anchor::tail(),
                DeletePolicy::Recycle,
            ),
        ),
        op(
            store.next_op_id(),
            insert(
                clip("c2", "track-video-1", 0, 2_000_000, Anchor::tail()),
                Anchor::tail(),
                DeletePolicy::Recycle,
            ),
        ),
        op(
            store.next_op_id(),
            insert(
                clip("c3", "track-video-1", 0, 500_000, Anchor::tail()),
                Anchor::tail(),
                DeletePolicy::Recycle,
            ),
        ),
    ];
    for o in &ops {
        assert_eq!(store.apply(o).status, OpStatus::Applied);
    }

    let derived = store.timeline.derive_track("track-video-1");
    let starts: Vec<Rational> = derived.iter().map(|(_, d)| d.start).collect();
    assert_eq!(starts, vec![us(0), us(1_000_000), us(3_000_000)]);
    let order: Vec<&str> = derived.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(order, vec!["c1", "c2", "c3"], "顺序是真相，位置是结果");
}

#[test]
fn timed_positions_are_the_truth_and_sort_deterministically() {
    let mut store = skeleton_timeline("alice");
    let mut a = clip("a", "track-audio-1", 0, 1_000_000, Anchor::tail());
    a.start = us(2_000_000);
    let mut b = clip("b", "track-audio-1", 0, 1_000_000, Anchor::tail());
    b.start = us(500_000);
    for c in [a, b] {
        let o = op(
            store.next_op_id(),
            insert(c, Anchor::tail(), DeletePolicy::Eager),
        );
        assert_eq!(store.apply(&o).status, OpStatus::Applied);
    }
    let derived = store.timeline.derive_track("track-audio-1");
    let order: Vec<&str> = derived.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(order, vec!["b", "a"], "时间型按 start 排序");
    assert_eq!(derived.first().map(|(_, d)| d.start), Some(us(500_000)));
}

#[test]
fn duplicate_delivery_applies_once() {
    let mut store = skeleton_timeline("alice");
    let o = op(
        store.next_op_id(),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    assert_eq!(store.apply(&o).status, OpStatus::Applied);
    let after_first = store.state_fingerprint();

    for _ in 0..5 {
        assert_eq!(store.apply(&o).status, OpStatus::Duplicate);
    }
    assert_eq!(
        store.state_fingerprint(),
        after_first,
        "重复投递必须无副作用"
    );
}

#[test]
fn convergence_is_independent_of_arrival_order() {
    // 每个 actor 自己的 seq 必须唯一（幂等键就是 (actor, seq)）。
    // 注意不要两个都写 `alice.next_op_id()`：那样 seq 递增，但下面 o3 用的是
    // `bob.next_op_id()` = (bob,1)，而 `o1` 与 `o2` 若都用 lamport 1 也会撞键。
    // 这里显式给出时钟，避免测试自己制造"看起来两条 op、其实一条被去重"的假象。
    let o1 = op(
        cid(1, "alice", 1),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    let o2 = op(
        cid(2, "alice", 2),
        insert(
            clip(
                "c2",
                "track-video-1",
                0,
                2_000_000,
                Anchor::before_clip("c1"),
            ),
            Anchor::before_clip("c1"),
            DeletePolicy::Recycle,
        ),
    );
    let o3 = op(
        cid(3, "bob", 1),
        Operation::SetProperty(SetPropertyOp {
            target_id: "c1".to_string(),
            key: "opacity".to_string(),
            value: serde_json::json!(0.5),
        }),
    );

    // 模拟真实驱动的重放循环：一次投递后，把**被暂缓**的 op 再投一次
    // （被拒绝 ≠ 被丢弃；见 TimelineStore::apply 的说明与 op_deferred_missing_target）。
    fn apply_all_with_replay(store: &mut draftlink_model::TimelineStore, ops: &[&Op]) -> usize {
        let mut deferred: Vec<Op> = Vec::new();
        for op in ops {
            if store.apply(op).status == OpStatus::Rejected {
                deferred.push((*op).clone());
            }
        }
        let mut rounds = 0;
        while !deferred.is_empty() && rounds < 8 {
            let mut next = Vec::new();
            for op in &deferred {
                if store.apply(op).status == OpStatus::Rejected {
                    next.push(op.clone());
                }
            }
            if next.len() == deferred.len() {
                break; // 没有进展，避免死循环
            }
            deferred = next;
            rounds += 1;
        }
        rounds
    }

    let mut forward = skeleton_timeline("alice");
    apply_all_with_replay(&mut forward, &[&o1, &o2, &o3]);
    let mut backward = skeleton_timeline("alice");
    let rounds = apply_all_with_replay(&mut backward, &[&o3, &o2, &o1]);
    assert!(rounds > 0, "o3（属性写入）先到时应被暂缓并在此后重放成功");
    assert_eq!(
        forward.state_fingerprint(),
        backward.state_fingerprint(),
        "同一 op 集合（含乱序到达后重放）必须收敛到同一状态"
    );
}

#[test]
fn property_write_arriving_before_its_clip_is_deferred_not_lost() {
    // 乱序到达的经典形态：属性写入比它作用的片段先到。
    // 正确行为是"暂缓 + 依赖补上后重放"，而不是永久丢弃 ——
    // 后者会产生"一个客户端的调色生效了、另一个没生效"这种最难查的数据分歧。
    let prop = op(
        cid(1, "bob", 1),
        Operation::SetProperty(SetPropertyOp {
            target_id: "c1".to_string(),
            key: "opacity".to_string(),
            value: serde_json::json!(0.42),
        }),
    );
    let ins = op(
        cid(2, "alice", 1),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );

    let mut store = skeleton_timeline("alice");
    // 1) 属性先到：必须被暂缓（而 `seen` 要撤回，允许重试）
    let first = store.apply(&prop);
    assert_eq!(first.status, OpStatus::Rejected);
    assert!(
        first
            .repairs
            .iter()
            .any(|r| r.rule == "op_deferred_missing_target"),
        "暂缓必须可见"
    );
    assert!(
        !store.seen.contains(&prop.key()),
        "被暂缓的 op 不得留在去重表里，否则永远无法重试"
    );

    // 2) 片段到达：此时暂缓队列会被自动排空，属性写入**当场重放并生效**
    //    （这是模型内建的行为，驱动不必手写重试循环）
    assert_eq!(store.apply(&ins).status, OpStatus::Applied);
    assert_eq!(store.deferred_count(), 0, "插入到达后暂缓队列应被自动排空");

    // 3) 再显式投一次：已被处理过，因此是幂等的 Duplicate（不是丢，也不是重复生效）
    assert_eq!(store.apply(&prop).status, OpStatus::Duplicate);
    let v = store
        .timeline
        .clips
        .get("c1")
        .and_then(|c| c.properties.iter().find(|p| p.key == "opacity"))
        .map(|p| p.value.clone());
    assert_eq!(v, Some(serde_json::json!(0.42)), "暂缓后的重放必须真正生效");

    // 4) 幂等仍然成立：再投一次不产生变化
    let fp = store.state_fingerprint();
    assert_eq!(store.apply(&prop).status, OpStatus::Duplicate);
    assert_eq!(store.state_fingerprint(), fp);
}

#[test]
fn concurrent_insert_at_same_anchor_does_not_diverge() {
    // 这是阶段 0 自检抓到的一个**真实收敛缺陷**的回归测试。
    //
    // 第一版实现把片段"插到顺序表的某个下标"，于是顺序表是**到达顺序**的函数：
    //   alice 先收 cA 得 [cA, cB, c1]；bob 先收 cB 得 [cB, cA, c1] → 两端永久发散。
    //
    // 修法：顺序 = 锚点的纯函数（确定性拓扑排序，就绪集合内按 clip_id 决胜）。
    // 因此这条测试必须**两端顺序完全相同**，包括并发插入的相对次序。
    let ins_c1 = op(
        cid(1, "alice", 1),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    let ins_ca = op(
        cid(2, "alice", 2),
        insert(
            clip("cA", "track-video-1", 0, 500_000, Anchor::before_clip("c1")),
            Anchor::before_clip("c1"),
            DeletePolicy::Recycle,
        ),
    );
    let ins_cb = op(
        cid(2, "bob", 1),
        insert(
            clip("cB", "track-video-1", 0, 500_000, Anchor::before_clip("c1")),
            Anchor::before_clip("c1"),
            DeletePolicy::Recycle,
        ),
    );

    let mut forward = skeleton_timeline("alice");
    for o in [&ins_c1, &ins_ca, &ins_cb] {
        let _ = forward.apply(o);
    }
    let mut backward = skeleton_timeline("alice");
    for o in [&ins_c1, &ins_cb, &ins_ca] {
        let _ = backward.apply(o);
    }

    let order_f = forward.timeline.sequences.get("track-video-1").cloned();
    let order_b = backward.timeline.sequences.get("track-video-1").cloned();
    assert_eq!(
        order_f, order_b,
        "并发插入同一锚点必须得到同一个顺序（规则：就绪集合内按 clip_id 字典序）"
    );
    assert_eq!(
        forward.state_fingerprint(),
        backward.state_fingerprint(),
        "两端状态指纹必须相同"
    );
    assert_eq!(
        order_f,
        Some(vec!["cA".to_string(), "cB".to_string(), "c1".to_string()]),
        "cA / cB 都锚在 c1 之前，二者之间按 clip_id 决胜"
    );
}

#[test]
fn same_anchor_insert_order_is_stable_across_three_replicas() {
    // 三端、三种到达顺序，结果必须一致（对应 VS-02 的"三端收敛"判据）。
    let ops = [
        op(
            cid(1, "alice", 1),
            insert(
                clip("base", "track-video-1", 0, 1_000_000, Anchor::tail()),
                Anchor::tail(),
                DeletePolicy::Recycle,
            ),
        ),
        op(
            cid(2, "alice", 2),
            insert(
                clip(
                    "x",
                    "track-video-1",
                    0,
                    100_000,
                    Anchor::before_clip("base"),
                ),
                Anchor::before_clip("base"),
                DeletePolicy::Recycle,
            ),
        ),
        op(
            cid(2, "bob", 1),
            insert(
                clip(
                    "y",
                    "track-video-1",
                    0,
                    100_000,
                    Anchor::before_clip("base"),
                ),
                Anchor::before_clip("base"),
                DeletePolicy::Recycle,
            ),
        ),
        op(
            cid(2, "carol", 1),
            insert(
                clip(
                    "z",
                    "track-video-1",
                    0,
                    100_000,
                    Anchor::before_clip("base"),
                ),
                Anchor::before_clip("base"),
                DeletePolicy::Recycle,
            ),
        ),
    ];
    let orders = [[0usize, 1, 2, 3], [0, 3, 2, 1], [0, 2, 1, 3]];
    let mut fingerprints = Vec::new();
    for pattern in orders {
        let mut store = skeleton_timeline("alice");
        for i in pattern {
            if let Some(o) = ops.get(i) {
                let _ = store.apply(o);
            }
        }
        fingerprints.push(store.state_fingerprint());
        assert_eq!(
            store.timeline.sequences.get("track-video-1").cloned(),
            Some(vec![
                "x".to_string(),
                "y".to_string(),
                "z".to_string(),
                "base".to_string()
            ]),
            "三种到达顺序必须给出同一顺序"
        );
    }
    assert!(
        fingerprints.windows(2).all(|w| w.first() == w.get(1)),
        "三端指纹必须相同"
    );
}

#[test]
fn eager_delete_exits_ordering_recycle_keeps_slot() {
    // `Tombstone.policy` 存在的理由：两种删除策略必须在**行为**上不同。
    //
    // 构造刻意用"c1 锚到轨道**头部**、c2 锚在 c1 之后"：
    // - `Recycle`：c2 仍是定序成员（保留槽位），顺序里看得出来是 `[c1, c2]`；
    // - `Eager`：c2 退出定序，顺序里只剩 `[c1]`。
    //
    // （早先这里用 `Anchor::tail()` 当 c1 的锚点。那会让 c2 被分组的**闭包**吸进
    //  `at_head` 组，于是两种策略排出来一样 —— 那是测试构造的缺陷，不是策略没了区别：
    //  两个片段都锚在尾部时，"谁在前"本来就没有确定答案。）
    let build = |policy: DeletePolicy| {
        let mut store = skeleton_timeline("alice");
        for (id, anchor) in [("c1", Anchor::head()), ("c2", Anchor::after_clip("c1"))] {
            // 用 store 自己的时钟分配 opId：同一条 op 被重复 apply 会被幂等层拦掉，
            // 那样两个片段根本插不进去（这正是 W2-02 幂等性的副作用之一）。
            let op_id = store.next_op_id();
            let o = op(
                op_id,
                insert(
                    clip(id, "track-video-1", 0, 1_000_000, anchor.clone()),
                    anchor,
                    policy,
                ),
            );
            let _ = store.apply(&o);
        }
        let del = op(
            store.next_op_id(),
            Operation::DeleteClip(DeleteClipOp {
                clip_id: "c2".to_string(),
                policy,
                recycle_window_ms: if policy == DeletePolicy::Recycle {
                    60_000
                } else {
                    0
                },
            }),
        );
        let _ = store.apply(&del);
        store
    };

    let recycled = build(DeletePolicy::Recycle);
    let eager = build(DeletePolicy::Eager);
    assert_eq!(
        recycled.timeline.sequences.get("track-video-1").cloned(),
        Some(vec!["c1".to_string(), "c2".to_string()]),
        "Recycle 必须保留顺序槽位（回收区的定义）"
    );
    assert_eq!(
        eager.timeline.sequences.get("track-video-1").cloned(),
        Some(vec!["c1".to_string()]),
        "Eager 必须让片段退出定序"
    );
    assert_ne!(
        recycled.state_fingerprint(),
        eager.state_fingerprint(),
        "两种策略的状态必须可区分，否则 policy 字段毫无作用"
    );
}

#[test]
fn anchor_cycle_is_broken_deterministically_and_visibly() {
    // 锚点互指（成环）不能死循环，也不能静默：按 clip_id 顺序打破并产出可见修复。
    let mut store = skeleton_timeline("alice");
    let a = op(
        cid(1, "alice", 1),
        insert(
            clip("a", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    let _ = store.apply(&a);
    let b = op(
        cid(2, "alice", 2),
        insert(
            clip("b", "track-video-1", 0, 1_000_000, Anchor::after_clip("a")),
            Anchor::after_clip("a"),
            DeletePolicy::Recycle,
        ),
    );
    let _ = store.apply(&b);
    // 把 a 移到 b 之后 ⇒ a→b 与 b→a 同时存在，成环
    let mv = op(
        cid(3, "alice", 3),
        Operation::MoveClip(Box::new(MoveClipOp {
            clip_id: "a".to_string(),
            to_track_id: "track-video-1".to_string(),
            to_anchor: Anchor::after_clip("b"),
            to_start: Rational::ZERO,
            keep_linkage: false,
        })),
    );
    let outcome = store.apply(&mv);
    assert_eq!(outcome.status, OpStatus::Applied, "成环也要给出确定结果");
    assert!(
        outcome
            .repairs
            .iter()
            .any(|r| r.rule == "anchor_cycle_broken_by_clip_id"),
        "打破成环必须可见（绝不静默），实际修复项：{:?}",
        outcome
            .repairs
            .iter()
            .map(|r| r.rule.as_str())
            .collect::<Vec<_>>()
    );
    let order = store
        .timeline
        .sequences
        .get("track-video-1")
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        order.len(),
        2,
        "两个片段都必须留在顺序里（不得因成环丢片段）"
    );
}

#[test]
fn insert_survives_anchor_deletion() {
    let mut store = skeleton_timeline("alice");
    let ins_c1 = op(
        store.next_op_id(),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    let _ = store.apply(&ins_c1);

    // 并发：alice 用 **Recycle** 删除 c1；bob 把 c2 插在 c1 之前。
    // 回收区语义：窗口内 c1 仍是可锚定目标 ⇒ 插入**按原锚点就地保留**意图，不降级。
    let del = op(
        store.next_op_id(),
        Operation::DeleteClip(DeleteClipOp {
            clip_id: "c1".to_string(),
            policy: DeletePolicy::Recycle,
            recycle_window_ms: 30_000,
        }),
    );
    let anchor = Anchor::before_clip("c1");
    let ins_c2 = op(
        cid(99, "bob", 1),
        insert(
            clip("c2", "track-video-1", 0, 500_000, anchor.clone()),
            anchor,
            DeletePolicy::Recycle,
        ),
    );

    let _ = store.apply(&del);
    let outcome = store.apply(&ins_c2);
    assert_eq!(outcome.status, OpStatus::Applied, "插入不能被丢弃");
    assert!(
        store.timeline.clips.contains_key("c2"),
        "锚点被删后插入的片段必须存在（不得静默丢失）"
    );
    // 回收窗口内：锚点仍可解析，插入落在 c1 之前（顺序变化必须可见）
    assert!(
        outcome
            .repairs
            .iter()
            .any(|r| r.rule == "sequence_order_changed"),
        "回收区内的插入必须可见地改变顺序"
    );
    let order = store.timeline.sequences.get("track-video-1").cloned();
    assert_eq!(
        order,
        Some(vec!["c2".to_string(), "c1".to_string()]),
        "回收窗口内锚点仍有效：c2 应落在 c1 之前（用户意图被保住）"
    );
}

#[test]
fn eager_delete_makes_anchor_unresolvable_and_falls_back() {
    // 与上一条对照：Eager 删除 ⇒ 片段**退出定序**，锚定它的插入必须走 fallback，
    // 且降级过程必须可见。这条测试是 `Tombstone.policy` 存在的意义所在：
    // 如果 Eager 与 Recycle 行为相同，那个字段就是装饰。
    let mut store = skeleton_timeline("alice");
    for (id, anchor) in [
        ("c1", Anchor::tail()),
        ("c2", Anchor::after_clip("c1")),
        ("c3", Anchor::after_clip("c2")),
    ] {
        let o = op(
            store.next_op_id(),
            insert(
                clip(id, "track-video-1", 0, 1_000_000, anchor.clone()),
                anchor,
                DeletePolicy::Eager,
            ),
        );
        let _ = store.apply(&o);
    }

    let del = op(
        store.next_op_id(),
        Operation::DeleteClip(DeleteClipOp {
            clip_id: "c2".to_string(),
            policy: DeletePolicy::Eager,
            recycle_window_ms: 0,
        }),
    );
    let _ = store.apply(&del);

    // c2 退出定序后，锚定它的插入必须回退到 fallback（这里指向 c3）
    let mut anchor = Anchor::before_clip("c2");
    anchor.fallback_anchor = Some("c3".to_string());
    let ins = op(
        cid(120, "bob", 1),
        insert(
            clip("cNew", "track-video-1", 0, 250_000, anchor.clone()),
            anchor,
            DeletePolicy::Eager,
        ),
    );
    let outcome = store.apply(&ins);
    assert_eq!(outcome.status, OpStatus::Applied, "回退后插入仍必须成功");
    assert!(
        store.timeline.clips.contains_key("cNew"),
        "回退路径也绝不能丢插入"
    );
    let order = store
        .timeline
        .sequences
        .get("track-video-1")
        .cloned()
        .unwrap_or_default();
    assert!(
        !order.contains(&"c2".to_string()),
        "Eager 删除的片段必须退出定序，实际顺序：{order:?}"
    );
    let pos_new = order.iter().position(|id| id == "cNew");
    let pos_c3 = order.iter().position(|id| id == "c3");
    assert!(
        pos_new.is_some() && pos_c3.is_some() && pos_new < pos_c3,
        "cNew 应落在 fallback 目标 c3 之前，实际顺序：{order:?}"
    );
}

#[test]
fn zero_duration_trim_is_clamped_to_one_frame_and_visible() {
    let mut store = skeleton_timeline("alice");
    let frame = store.timeline.project.frame_duration();
    let o = op(
        store.next_op_id(),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    let _ = store.apply(&o);

    let trim = op(
        store.next_op_id(),
        Operation::TrimClip(TrimClipOp {
            clip_id: "c1".to_string(),
            new_source_in: us(200_000),
            new_source_out: us(200_000),
            ripple: false,
        }),
    );
    let outcome = store.apply(&trim);
    assert_eq!(outcome.status, OpStatus::Applied);
    let c = store.timeline.clips.get("c1");
    assert!(c.is_some(), "c1 必须还在");
    if let Some(c) = c {
        assert_eq!(c.duration(), Some(frame), "零时长必须被夹取为恰好一帧");
    }
    assert!(
        outcome
            .repairs
            .iter()
            .any(|r| r.rule == "zero_duration_to_one_frame"),
        "夹取必须产出可见修复项"
    );
}

#[test]
fn timed_overlap_is_pushed_back_deterministically() {
    // 时间型轨道上插入重叠片段：apply 当时就必须完成修复（不能等下一次体检），
    // 否则"插入后状态合法"这条不变量在每个 apply 上都不成立。
    let mut store = skeleton_timeline("alice");
    let mut a = clip("a", "track-audio-1", 0, 1_000_000, Anchor::tail());
    a.start = us(0);
    let mut b = clip("b", "track-audio-1", 0, 1_000_000, Anchor::tail());
    b.start = us(500_000);

    let mut repairs = Vec::new();
    for c in [a, b] {
        let o = op(
            store.next_op_id(),
            insert(c, Anchor::tail(), DeletePolicy::Eager),
        );
        repairs.extend(store.apply(&o).repairs);
    }
    assert!(
        repairs.iter().any(|r| r.rule == "overlap_push_back"),
        "插入造成的重叠必须当场修复并可见"
    );
    assert!(
        repairs
            .iter()
            .filter(|r| r.rule == "overlap_push_back")
            .all(|r| !r.after.is_empty()),
        "修复项必须带修复后位置（用于 UI 文案与审计）"
    );

    let derived = store.timeline.derive_track("track-audio-1");
    let mut cursor = Rational::ZERO;
    for (c, span) in &derived {
        assert!(
            span.start >= cursor,
            "片段 {c} 起点 {:?} 早于前一段结束 {:?}",
            span.start,
            cursor
        );
        cursor = span.start.checked_add(span.duration).unwrap_or(cursor);
    }

    // 再跑一次全量体检：已经合法的时间线不应再产生修复项（幂等）。
    let second = repair_overlaps(&mut store.timeline, &cid(500, "system", 1));
    assert!(second.is_empty(), "已合法的时间线再次体检不应产生修复噪音");
}

#[test]
fn a_peer_reported_repair_is_recorded_once_and_recognized_afterwards() {
    // **G-68 / CHG-2026-005**：修复项有两条到达路径（对端裁决 / 本地重放），
    // 而它们说的是同一件事 —— 这个入口因此必须是**幂等**的。
    let mut store = skeleton_timeline("alice");
    let base = store.repairs_total;
    let len_before = store.repairs.len();
    let notice = RepairNotice::with_diff(
        cid(7, "bob", 3),
        "overlap_push_back",
        "片段 b 被推后",
        "Some(0/1)",
        "1000000/1",
    );
    // 同一批里说两次，也必须只记一条。
    assert_eq!(
        store.record_repairs_unique(&[notice.clone(), notice.clone()]),
        1,
        "同一批里的重复只许记一条"
    );
    assert_eq!(store.repairs.len(), len_before + 1);
    assert_eq!(store.repairs_total, base + 1, "累计数只许加一次");
    assert_eq!(
        store.record_repairs_unique(std::slice::from_ref(&notice)),
        0,
        "已经知道的修复项不该再记一次"
    );
    assert_eq!(store.repairs_total, base + 1, "累计数不得重复计");

    // 反向的边界：**同规则、不同事实**的两条必须都留下 ——
    // 一次插入把两个片段各推后一次就会产生这样一对。
    // 去重键是**整条通知**（op id + 规则名 + 文案 + before/after），不是规则名：
    // 按规则名去重会在这里静默吃掉一条，那比重复更糟。
    let sibling = RepairNotice::with_diff(
        cid(7, "bob", 3),
        "overlap_push_back",
        "片段 c 被推后",
        "Some(0/1)",
        "2000000/1",
    );
    assert_eq!(
        store.record_repairs_unique(&[sibling]),
        1,
        "同规则但不同事实的两条修复项都必须可见"
    );
    assert_eq!(store.repairs.len(), len_before + 2);
    assert_eq!(store.repairs_total, base + 2);
}

#[test]
fn the_two_repair_paths_do_not_double_count_the_same_event() {
    // "对端先报、本地重放又算一遍"能不能被认出来，前提是**两条路径产出的通知逐字节相同**。
    // 这条判据同时钉住两件事：那个前提成立，以及内核确实按它去重。
    let mut store = skeleton_timeline("alice");
    let mut a = clip("a", "track-audio-1", 0, 1_000_000, Anchor::tail());
    a.start = us(0);
    let a_op = op(
        cid(8, "alice", 1),
        insert(a, Anchor::tail(), DeletePolicy::Eager),
    );
    assert_eq!(store.apply(&a_op).status, OpStatus::Applied);

    // "服务端那一侧"会在**同一状态**上算出哪些通知：在副本上应用一次即得。
    let b_op = op(
        cid(9, "bob", 1),
        insert(
            clip("b", "track-audio-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Eager,
        ),
    );
    let mut peer_side = store.clone();
    let peer_notices = peer_side.apply(&b_op).repairs;
    assert!(
        peer_notices.iter().any(|r| r.rule == "overlap_push_back"),
        "时间型轨道上的重叠插入必须报 overlap_push_back（否则这条判据没在判事）"
    );

    // 对端裁决那一批**先**落地（推送响应的形状），此时本地还没有应用过 b。
    let recorded = store.record_repairs_unique(&peer_notices);
    assert_eq!(recorded, peer_notices.len(), "对端那一批必须全部落地");
    let total_after_peer = store.repairs_total;

    // 随后本地重放 b（拉回回声）：会算出**一模一样**的一批 ⇒ 一条都不许再记。
    let local = store.apply(&b_op);
    for notice in &peer_notices {
        assert!(
            local.repairs.iter().any(|r| r == notice),
            "本地重放必须算出与对端**逐字节相同**的通知（{}），否则去重判据形同虚设",
            notice.rule
        );
        assert_eq!(
            store.repairs.iter().filter(|r| *r == notice).count(),
            1,
            "同一条修复项在明细里只许出现一次（规则 {}）",
            notice.rule
        );
    }
    assert_eq!(
        store.repairs_total, total_after_peer,
        "累计数不得把同一条修复计两次"
    );
}

#[test]
fn timed_insert_overlap_converges_regardless_of_order() {
    // 先插 a 再插 b、与先插 b 再插 a，必须收敛到同一布局。
    // 这是"插入时立即修复"能否接受的关键前提。
    let mk = |x: i64, id: &str| {
        let mut c = clip(id, "track-audio-1", 0, 1_000_000, Anchor::tail());
        c.start = us(x);
        c
    };
    let ins_a = |l: u64| {
        op(
            cid(l, "alice", l),
            insert(mk(0, "a"), Anchor::tail(), DeletePolicy::Eager),
        )
    };
    let ins_b = |l: u64| {
        op(
            cid(l, "alice", l),
            insert(mk(500_000, "b"), Anchor::tail(), DeletePolicy::Eager),
        )
    };

    let mut a_first = skeleton_timeline("alice");
    let _ = a_first.apply(&ins_a(1));
    let _ = a_first.apply(&ins_b(2));

    let mut b_first = skeleton_timeline("alice");
    let _ = b_first.apply(&ins_b(1));
    let _ = b_first.apply(&ins_a(2));

    assert_eq!(
        a_first.timeline.derive_track("track-audio-1"),
        b_first.timeline.derive_track("track-audio-1"),
        "插入顺序不同也必须收敛到同一布局"
    );
    assert_eq!(
        a_first.timeline.derive_track("track-audio-1"),
        b_first.timeline.derive_track("track-audio-1"),
        "派生结果必须只依赖顺序表排序，而不依赖插入先后"
    );
}

/// 时间线状态指纹在"时间型重叠"场景下也必须与到达顺序无关。
#[test]
fn timed_overlap_state_fingerprint_is_order_independent() {
    let o1 = op(
        cid(1, "alice", 1),
        insert(
            {
                let mut c = clip("a", "track-audio-1", 0, 1_000_000, Anchor::tail());
                c.start = us(0);
                c
            },
            Anchor::tail(),
            DeletePolicy::Eager,
        ),
    );
    let o2 = op(
        cid(2, "bob", 1),
        insert(
            {
                let mut c = clip("b", "track-audio-1", 0, 1_000_000, Anchor::tail());
                c.start = us(700_000);
                c
            },
            Anchor::tail(),
            DeletePolicy::Eager,
        ),
    );
    let mut forward = skeleton_timeline("alice");
    let _ = forward.apply(&o1);
    let _ = forward.apply(&o2);
    let mut backward = skeleton_timeline("alice");
    let _ = backward.apply(&o2);
    let _ = backward.apply(&o1);
    assert_eq!(
        forward.state_fingerprint(),
        backward.state_fingerprint(),
        "重叠修复必须收敛，否则用户会看到两端的音频位置不同"
    );
}

#[test]
fn properties_are_lww_and_late_writes_are_dropped() {
    let mut store = skeleton_timeline("alice");
    let ins = op(
        store.next_op_id(),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    let _ = store.apply(&ins);

    // 幂等键是 (actor, seq)：`ins` 已经用掉 alice 的 seq=1，
    // 所以"更新"的写入必须用 seq=2，否则会被去重层拦掉（那不是 LWW 的判定）。
    let newer = op(
        cid(10, "alice", 2),
        Operation::SetProperty(SetPropertyOp {
            target_id: "c1".to_string(),
            key: "opacity".to_string(),
            value: serde_json::json!(0.9),
        }),
    );
    let older = op(
        cid(3, "bob", 1),
        Operation::SetProperty(SetPropertyOp {
            target_id: "c1".to_string(),
            key: "opacity".to_string(),
            value: serde_json::json!(0.1),
        }),
    );
    assert_eq!(store.apply(&newer).status, OpStatus::Applied);
    assert_eq!(store.apply(&older).status, OpStatus::Duplicate);
    let v = store
        .timeline
        .clips
        .get("c1")
        .and_then(|c| c.properties.iter().find(|p| p.key == "opacity"))
        .map(|p| p.value.clone());
    assert_eq!(v, Some(serde_json::json!(0.9)), "LWW 必须保留更新的写入");
}

#[test]
fn undo_cannot_touch_other_actors_work() {
    let mut timeline = Timeline::empty(Project::empty("p", "t"));
    let mut history = History::new();
    let mut repairs = Vec::new();

    let ins = op(
        cid(1, "alice", 1),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    // bob 想撤销 alice 的操作：必须被拒绝（WS1-05 他人成果零损失）
    let evil = op(
        cid(2, "bob", 1),
        Operation::Undo(UndoOp {
            actor: "alice".to_string(),
            undone_op_ids: vec![ins.id.clone()],
            redo: false,
        }),
    );
    let s = apply_with_history(&mut timeline, &mut history, &evil, &mut repairs);
    assert_eq!(s, OpStatus::Refused, "不能替别人撤销");
    assert!(
        repairs.iter().any(|r| r.rule == "undo_actor_mismatch"),
        "拒绝理由必须可见"
    );
}

#[test]
fn an_undo_whose_target_cannot_be_inverted_is_refused_not_deferred() {
    // **B-51 暴露的第二个同类实例**（做 G-69 时判出）：撤销一条**阶段 0 没有逆操作**的
    // op（例如移动）时，内核此前返回 `Rejected`（暂缓）—— 但"这条 op 能不能求逆"是
    // 载荷的**静态性质**，重试一万次也一样。按暂缓处理 ⇒ 意图永远挂在待确认队列里
    // （用户看到"按了撤销，一直转圈"），与 G-56 / B-51 同一族。
    //
    // 判据要同时钉住两件事：状态是**终局拒绝**，以及**原因可见**。
    let store = skeleton_timeline("alice");
    // 取骨架的两条轨道（不然插入会因为"轨道不存在"被暂缓，而本判据要的是"真的生效过"）。
    let mut timeline = store.timeline;
    let mut history = store.history;
    let mut repairs = Vec::new();

    let ins = op(
        cid(1, "alice", 1),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    let s = apply_with_history(&mut timeline, &mut history, &ins, &mut repairs);
    assert_eq!(s, OpStatus::Applied);

    let mv = op(
        cid(2, "alice", 2),
        Operation::MoveClip(Box::new(MoveClipOp {
            clip_id: "c1".to_string(),
            to_track_id: "track-video-1".to_string(),
            to_anchor: Anchor::tail(),
            to_start: Rational::micros(500_000),
            keep_linkage: true,
        })),
    );
    let s = apply_with_history(&mut timeline, &mut history, &mv, &mut repairs);
    assert_eq!(s, OpStatus::Applied);

    let undo = op(
        cid(3, "alice", 3),
        Operation::Undo(UndoOp {
            actor: "alice".to_string(),
            undone_op_ids: vec![mv.id.clone()],
            redo: false,
        }),
    );
    let s = apply_with_history(&mut timeline, &mut history, &undo, &mut repairs);
    assert_eq!(
        s,
        OpStatus::Refused,
        "撤不动是静态性质 ⇒ 必须是终局拒绝（暂缓会让意图永远挂着）"
    );
    assert!(
        repairs.iter().any(|r| r.rule == "undo_not_invertible"),
        "拒绝理由必须可见（用户要知道『这条操作阶段 0 撤不了』）"
    );
}

#[test]
fn an_undo_targeting_an_op_that_has_not_arrived_is_still_deferred() {
    // 与上一条构成一对：**目标还没到**是可以重试的（乱序到达的常态），
    // 因此它必须仍然是 `Rejected`（暂缓）—— 把它也判成终局拒绝，
    // 会让"依赖稍后到达"的撤销**永久失效**。
    let store = skeleton_timeline("alice");
    let mut timeline = store.timeline;
    let mut history = store.history;
    let mut repairs = Vec::new();

    let undo = op(
        cid(1, "alice", 1),
        Operation::Undo(UndoOp {
            actor: "alice".to_string(),
            // 这条 op 从未出现在 history 里（可能稍后到达）。
            undone_op_ids: vec![cid(9, "alice", 9)],
            redo: false,
        }),
    );
    let s = apply_with_history(&mut timeline, &mut history, &undo, &mut repairs);
    assert_eq!(
        s,
        OpStatus::Rejected,
        "目标还没到 ⇒ 暂缓（重试可能成立），不是终局拒绝"
    );
}

#[test]
fn repair_history_is_bounded_while_the_cumulative_count_keeps_growing() {
    // **G-70**：修复项**明细**必须有界（内存），而"一共发生过多少次"必须**不丢**（可见性）。
    //
    // 生产路径上的成因：一次序列轨重排会为**每一个**锚点不可用的片段各报一条
    // （`anchor_fallback_applied`），而重排每次 apply 都发生 —— 三进程浸泡 10 分钟实测
    // 单客户端 842,768 条，其中 70% 是这一条规则。这里用**工程级属性写入**
    // （每次都产生一条 `project_property_not_applied`，且代价 O(1)）制造同一类重复：
    // 判的是**容器上界**这条性质本身，不需要把重排的 O(n²) 代价搬进单元测试。
    let mut store = skeleton_timeline("alice");
    let project_id = store.timeline.project.project_id.clone();
    let steps = draftlink_model::REPAIRS_HISTORY_CAP.saturating_add(64);
    for step in 0..steps {
        let set = op(
            store.next_op_id(),
            Operation::SetProperty(SetPropertyOp {
                target_id: project_id.clone(),
                key: "frame_rate".to_string(),
                value: serde_json::json!({ "step": step }),
            }),
        );
        let outcome = store.apply(&set);
        assert_eq!(
            outcome.status,
            OpStatus::Refused,
            "工程级属性写入是终局拒绝（G-56），且每次都带一条可见原因"
        );
    }

    assert!(
        store.repairs_total
            >= u64::try_from(draftlink_model::REPAIRS_HISTORY_CAP).unwrap_or(u64::MAX),
        "累计计数必须覆盖全部发生过的修复（实测 {}）",
        store.repairs_total
    );
    assert_eq!(
        store.repairs.len(),
        draftlink_model::REPAIRS_HISTORY_CAP,
        "明细必须稳定在上界（裁剪保留最近的），而不是随运行时长无界增长"
    );
    assert!(
        store.repairs.len() < usize::try_from(store.repairs_total).unwrap_or(usize::MAX),
        "上界生效之后，明细长度必须小于累计计数（否则说明根本没有裁剪）"
    );
}

#[test]
fn an_anchor_fallback_is_announced_once_per_clip_not_once_per_reorder() {
    // **G-70 的噪声那一半**：一次序列轨重排会为**每一个**锚点不可用的片段各报一条
    // `anchor_fallback_applied`，而重排**每次 apply 都发生** —— 于是"同一片段的回退"
    // 会被反复喊。实测（三进程浸泡 60 秒）：64,677 条，占全部修复项的 **70%**，
    // 而服务端同期只裁决了不到两千条 op。
    //
    // 判据：N 次插入（每次插入都带一个坏锚点、都会触发一次重排）之后，公告条数必须
    // **等于片段数**（每个片段一次）。不去重时它是 N(N+1)/2（每次重排把此前所有坏锚点
    // 再喊一遍）—— 8 次插入会得到 36 条而不是 8 条，本判据当场能分辨。
    let mut store = skeleton_timeline("alice");
    let victim = op(
        store.next_op_id(),
        insert(
            clip("victim", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    let _ = store.apply(&victim);
    // **硬删除**（`Eager`）⇒ 锚点变成 Unusable，后续插到它前面的片段都会触发回退。
    let killer = op(
        store.next_op_id(),
        Operation::DeleteClip(draftlink_model::DeleteClipOp {
            clip_id: "victim".to_string(),
            policy: DeletePolicy::Eager,
            recycle_window_ms: 5_000,
        }),
    );
    let _ = store.apply(&killer);

    const N: usize = 8;
    for step in 0..N {
        let anchor = Anchor::before_clip("victim".to_string());
        let ins = op(
            store.next_op_id(),
            insert(
                clip(
                    &format!("c{step}"),
                    "track-video-1",
                    0,
                    1_000,
                    anchor.clone(),
                ),
                anchor,
                DeletePolicy::Recycle,
            ),
        );
        let _ = store.apply(&ins);
    }

    let fallbacks: Vec<&draftlink_model::RepairNotice> = store
        .repairs
        .iter()
        .filter(|notice| notice.rule == "anchor_fallback_applied")
        .collect();
    assert_eq!(
        fallbacks.len(),
        N,
        "同一片段的回退只该公告一次（不去重时这里是 N(N+1)/2 = {}）",
        N * (N + 1) / 2
    );
    assert!(
        fallbacks
            .iter()
            .all(|notice| notice.before.starts_with('c')),
        "公告的 `before` 必须是**机器可读的片段 id**（去重键），不是给人看的文案"
    );
}

#[test]
fn local_intent_is_separate_from_confirmed_state() {
    let mut store = skeleton_timeline("alice");
    let ins = op(
        store.next_op_id(),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    let _ = store.apply(&ins);
    let mv = op(
        store.next_op_id(),
        Operation::MoveClip(Box::new(MoveClipOp {
            clip_id: "c1".to_string(),
            to_track_id: "track-video-1".to_string(),
            to_anchor: Anchor::tail(),
            to_start: Rational::ZERO,
            keep_linkage: true,
        })),
    );
    let intent = Intent {
        op: mv,
        created_at_unix_ms: 1_700_000_000_000,
        state: IntentState::Pending,
    };
    assert_eq!(intent.state, IntentState::Pending);
    // created_at 只做展示排序，绝不参与顺序判定 —— 顺序由逻辑时钟决定。
    assert!(intent.op.id.clock.lamport > 0);
}

#[test]
fn fingerprint_ignores_derived_results() {
    let mut a = skeleton_timeline("alice");
    let mut b = skeleton_timeline("alice");
    let o = op(
        a.next_op_id(),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    let _ = a.apply(&o);
    let _ = b.apply(&o);
    let f1 = a.state_fingerprint();
    let _ = b.timeline.derive_all();
    assert_eq!(f1, b.state_fingerprint(), "派生不能改变状态指纹");
}

#[test]
fn illegal_op_is_rejected_without_side_effects() {
    let mut store = skeleton_timeline("alice");
    let before = store.state_fingerprint();
    let bad = op(
        cid(9, "alice", 9),
        Operation::TrimClip(TrimClipOp {
            clip_id: "missing-clip".to_string(),
            new_source_in: us(0),
            new_source_out: us(1000),
            ripple: false,
        }),
    );
    assert_eq!(store.apply(&bad).status, OpStatus::Rejected);
    assert_eq!(
        store.state_fingerprint(),
        before,
        "被拒绝的 op 不得留下痕迹"
    );
}

#[test]
fn non_integer_frame_rate_keeps_exact_time() {
    // 29.97fps：一帧 = 1e6 ÷ (30000/1001) = 100100/3 ≈ 33366.67 微秒（除不尽），
    // 10 帧 = 1001000/3 ≈ 333666.67 微秒。全程精确有理数，不允许出现浮点误差。
    let store = skeleton_timeline("alice");
    let frame = store.timeline.project.frame_duration();
    assert_eq!(frame, rat(100_100, 3), "一帧必须是精确有理数微秒");
    let ten = frame.checked_mul(Rational::micros(10));
    assert_eq!(
        ten,
        Some(rat(1_001_000, 3)),
        "10 帧的时长必须是精确值（1001000/3 微秒）"
    );
    // 交叉验证量纲：一帧 × 帧率 必须精确等于 1 秒
    assert_eq!(
        frame.checked_mul(store.timeline.project.frame_rate),
        Some(Rational::secs(1)),
        "一帧 × 帧率 必须回到 1 秒"
    );
}

#[test]
fn idempotency_key_is_actor_and_seq() {
    let o = op(
        cid(5, "alice", 3),
        insert(
            clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
            Anchor::tail(),
            DeletePolicy::Recycle,
        ),
    );
    assert_eq!(o.key().actor, "alice");
    assert_eq!(o.key().seq, 3);
    assert_eq!(o.actor(), "alice");
}

#[test]
fn project_frame_duration_is_exact_for_2997() {
    let p = Project::empty("p", "t");
    assert_eq!(
        p.frame_rate,
        Rational::new(30_000, 1001).unwrap_or(rat(1, 1))
    );
    assert_eq!(p.frame_duration(), rat(1_000_000 * 1001, 30_000));
}

// ---------------------------------------------------------------------------
// 定序身份（Clip::order_clock）：并发插入同一锚点时"谁先写下谁在前"
// ---------------------------------------------------------------------------

/// 在 `track-video-1` 上插一个片段，锚点 / 时钟显式给出。
fn insert_at(id: &str, in_us: i64, out_us: i64, anchor: Anchor, clock: OpId) -> Op {
    op(
        clock,
        insert(
            clip(id, "track-video-1", in_us, out_us, anchor.clone()),
            anchor,
            DeletePolicy::Recycle,
        ),
    )
}

fn order_of(store: &draftlink_model::TimelineStore, track: &str) -> Vec<String> {
    store
        .timeline
        .sequences
        .get(track)
        .cloned()
        .unwrap_or_default()
}

#[test]
fn concurrent_insert_order_follows_opid_not_clip_id() {
    // 两个片段在同一锚点（轨道尾部）并发插入。
    // 用例规范（tests/timeline-scenarios/README.md §2.3）定死：同时就绪者取 OpId 最小先出。
    // 故意让"OpId 小的 id 字典序更大"（a2 < z1 按 OpId，但 "z1" < "a2" 按字典序），
    // 这样若实现仍按 clip_id 决胜，本条断言必然失败 —— 它守的是规范，不是巧合。
    let ops = [
        insert_at("z1", 0, 1_000_000, Anchor::tail(), cid(1, "alice", 1)),
        insert_at("a2", 0, 1_000_000, Anchor::tail(), cid(2, "bob", 1)),
    ];

    for order in [[0_usize, 1].as_slice(), [1, 0].as_slice()] {
        let mut store = skeleton_timeline("observer");
        for i in order {
            let o = ops.get(*i).unwrap_or(&ops[0]);
            assert_eq!(store.apply(o).status, OpStatus::Applied);
        }
        assert_eq!(
            order_of(&store, "track-video-1"),
            vec!["z1".to_string(), "a2".to_string()],
            "并发插入的先后必须由 OpId 决定（(1,alice,1) < (2,bob,1)），与到达顺序无关"
        );
    }
}

#[test]
fn concurrent_insert_order_is_replica_independent_for_three_orders() {
    // 三个片段锚在同一点，三种到达顺序 → 同一个顺序（VS-01 的最小形态）。
    let ops = [
        insert_at("c3", 0, 1_000_000, Anchor::tail(), cid(3, "carol", 1)),
        insert_at("c1", 0, 1_000_000, Anchor::tail(), cid(1, "alice", 1)),
        insert_at("c2", 0, 1_000_000, Anchor::tail(), cid(2, "bob", 1)),
    ];
    let mut fingerprints = Vec::new();
    for order in [
        [0_usize, 1, 2].as_slice(),
        [2, 1, 0].as_slice(),
        [1, 0, 2].as_slice(),
    ] {
        let mut store = skeleton_timeline("observer");
        for i in order {
            let o = ops.get(*i).unwrap_or(&ops[0]);
            assert_eq!(store.apply(o).status, OpStatus::Applied);
        }
        assert_eq!(
            order_of(&store, "track-video-1"),
            vec!["c1".to_string(), "c2".to_string(), "c3".to_string()]
        );
        fingerprints.push(store.state_fingerprint());
    }
    assert_eq!(
        fingerprints.first(),
        fingerprints.get(1),
        "同一组 op 的三种到达顺序必须收敛到同一状态指纹"
    );
    assert_eq!(fingerprints.get(1), fingerprints.get(2));
}

// ---------------------------------------------------------------------------
// 并发删除同一片段：墓碑元数据必须走 LWW（B-46）
// ---------------------------------------------------------------------------

/// **两人并发删除同一个片段时，墓碑的记名人不得取决于到达顺序**（B-46）。
///
/// # 这条判据守的是什么
///
/// 墓碑是**单调的**（没有"撤销删除"这个 op：删了就是删了），但它的**元数据**
/// ——谁删的（`deleted_by`）、什么时候删的（`deleted_at`）、窗口多长——必须由一组
/// **确定的**胜者决定。早先的实现是"先到者赢"（`Some(_) => Duplicate`），于是
/// 谁的删除先到，谁的名字就写进墓碑。
///
/// 后果有两层，第二层更危险：
///
/// 1. `deleted_by` **在状态指纹里**（见 `Timeline::state_fingerprint` 的 `deleted:`），
///    所以两端的状态按到达顺序发散 —— 这正是本判据直接断言的东西；
/// 2. `deleted_at` 的逻辑时钟是**回收窗口**的开合基准（`resolve_anchor` 用
///    `deleted lamport + recycle_window_ms`），而它在指纹**之外** —— 因此两端还可能
///    对"窗口还开着吗"给出不同答案，进而对"某个插入能不能找回被删的片段"给出
///    不同结论。那不是显示差异，是**派生位置分歧**。
///
/// 修法：按逻辑时钟全序（`(lamport, actor, seq)`）取最大者，与
/// `place_clock` / `cut_clock` / 属性写入同一个惯用法。本判据同时钉住
/// "胜者确实被覆盖"这件事是**可见的**（产出 `delete_tombstone_lww_overwrite`）。
#[test]
fn concurrent_deletes_of_the_same_clip_converge() {
    // 两条并发删除：时钟 (1,"alice",1) 与 (1,"bob",1)，按全序 bob 更大。
    let del = |actor: &str, lamport: u64, seq: u64, window_ms: u64| {
        op(
            cid(lamport, actor, seq),
            Operation::DeleteClip(DeleteClipOp {
                clip_id: "c1".to_string(),
                policy: DeletePolicy::Recycle,
                recycle_window_ms: window_ms,
            }),
        )
    };

    // 起点：一条片段。
    let seed = skeleton_timeline("observer");
    let c1 = insert_at("c1", 0, 1_000_000, Anchor::tail(), cid(1, "carol", 1));

    // 三种到达顺序：alice→bob、bob→alice，以及"先来一条更新的"。
    let forward = [del("alice", 1, 2, 1_000), del("bob", 1, 3, 30_000)];
    let backward = [del("bob", 1, 3, 30_000), del("alice", 1, 2, 1_000)];

    let mut fingerprints = Vec::new();
    let mut timelines = Vec::new();
    for order in [forward.as_slice(), backward.as_slice()] {
        let mut store = seed.clone();
        assert_eq!(store.apply(&c1).status, OpStatus::Applied);
        for o in order {
            // 两条删除都必须**被处理**：一条生效、另一条按 LWW 判幂等（旧写入被丢弃）。
            let status = store.apply(o).status;
            assert!(
                status == OpStatus::Applied || status == OpStatus::Duplicate,
                "并发删除只能有两种处置：生效或被 LWW 丢弃，实际是 {status:?}"
            );
        }
        fingerprints.push(store.state_fingerprint());
        timelines.push(store.timeline.clone());
    }

    assert_eq!(
        fingerprints.first(),
        fingerprints.get(1),
        "同一组删除 op 的两种到达顺序得到了不同状态指纹 —— 墓碑元数据按到达顺序定，\
         而 `deleted_by` 在指纹里（B-46）"
    );

    // 胜者是时钟更大的那一条（bob 的），**与到达顺序无关**。
    for timeline in &timelines {
        let clip = timeline
            .clips
            .get("c1")
            .unwrap_or_else(|| unreachable!("c1 必须还在片段表里（墓碑是软删除，条目不删）"));
        let tombstone = clip
            .tombstone
            .as_ref()
            .unwrap_or_else(|| unreachable!("c1 必须已被删除"));
        assert_eq!(
            tombstone.deleted_by, "bob",
            "墓碑的记名人不是时钟更大的那条删除 —— LWW 没有生效"
        );
        // 回收窗口也随胜者一起确定（它在指纹之外，所以必须单独断言）。
        assert_eq!(
            tombstone.recycle_window_ms, 30_000,
            "回收窗口跟着败者走 —— 两端会因此对「窗口还开着吗」给出不同答案"
        );
    }

    // "墓碑被更新的删除改名"必须**可见**（§1.2）：只算最终状态的话，
    // "静默改写"的实现会全部通过。
    let mut store = seed;
    assert_eq!(store.apply(&c1).status, OpStatus::Applied);
    assert_eq!(store.apply(&forward[0]).status, OpStatus::Applied);
    let overwrite = store.apply(&forward[1]);
    assert_eq!(overwrite.status, OpStatus::Applied);
    assert!(
        overwrite
            .repairs
            .iter()
            .any(|notice| notice.rule == "delete_tombstone_lww_overwrite"),
        "墓碑被更新的删除改名，却没有产出可见的修复项：{:?}",
        overwrite.repairs
    );
    assert!(
        overwrite
            .repairs
            .iter()
            .any(|notice| notice.rule == "delete_tombstoned"),
        "生效的删除必须留下 delete_tombstoned 记录"
    );
}

/// 同一条删除重复投递（幂等命中）**不得**产出"墓碑被改写"的记录。
///
/// 「同一条 op 再来一次」与「另一条更新的删除」是两件事：前者的正确处置是静默幂等
/// （重复投递不该制造噪音），后者才需要可见的改写记录。混在一起会让最需要安静的那条
/// 路径变成噪音源，而噪音会让用户对真正的提示失去敏感（§1.2 的同一条道理）。
#[test]
fn replayed_delete_is_idempotent_and_not_reported_as_an_overwrite() {
    let mut store = skeleton_timeline("observer");
    assert_eq!(
        store
            .apply(&insert_at(
                "c1",
                0,
                1_000_000,
                Anchor::tail(),
                cid(1, "carol", 1)
            ))
            .status,
        OpStatus::Applied
    );
    let del = op(
        cid(2, "alice", 1),
        Operation::DeleteClip(DeleteClipOp {
            clip_id: "c1".to_string(),
            policy: DeletePolicy::Eager,
            recycle_window_ms: 0,
        }),
    );
    assert_eq!(store.apply(&del).status, OpStatus::Applied);

    let replay = store.apply(&del);
    assert_eq!(
        replay.status,
        OpStatus::Duplicate,
        "同一条删除重投必须是幂等命中"
    );
    assert!(
        replay.repairs.is_empty(),
        "幂等命中不得产出修复噪音：{:?}",
        replay.repairs
    );
    assert_eq!(
        store
            .timeline
            .clips
            .get("c1")
            .and_then(|clip| clip.tombstone.as_ref())
            .map(|tombstone| tombstone.deleted_by.as_str()),
        Some("alice")
    );
}

// ---------------------------------------------------------------------------
// 终局拒绝 vs 暂缓：两者必须分开（G-56）
// ---------------------------------------------------------------------------

/// **工程级属性写入是终局拒绝：不进暂缓队列，也不会随重投无限重试**（G-56）。
///
/// # 这条判据守的是什么
///
/// 阶段 0 刻意不支持工程设置变更（帧率/分辨率/色彩空间改变投影结果，属契约级变更，
/// 必须走变更单）—— 那是**裁决**，不是缺陷。缺陷在**处置方式**上：
///
/// 旧实现把所有"没生效"都当成"目标还不存在 ⇒ 可重试"，于是这条 op 被放进暂缓队列
/// 无限重试：服务端永远不回复"已接受"，客户端的待确认意图**永远不清零**。用户看到的是
/// "我改了帧率，一直转圈，也没说为什么"—— 而调工程帧率正是 B0 判据里剪辑师会做的事。
///
/// 因此这条判据盯三件事：**状态是 `Refused`**（不是 `Rejected`）、**没进暂缓队列**、
/// **重投不会让 `deferred` 或 `repairs` 增长**（后者是一条只增不减的容器）。
#[test]
fn project_property_write_is_terminally_refused_not_deferred() {
    let mut store = skeleton_timeline("alice");
    let project_id = store.timeline.project.project_id.clone();
    let write = |lamport: u64, key: &str| {
        op(
            cid(lamport, "alice", lamport),
            Operation::SetProperty(SetPropertyOp {
                target_id: project_id.clone(),
                key: key.to_string(),
                value: serde_json::json!("30000/1001"),
            }),
        )
    };

    let op1 = write(9, "frame_rate");
    let outcome = store.apply(&op1);
    assert_eq!(
        outcome.status,
        OpStatus::Refused,
        "工程级属性写入是**终局**拒绝（重试也不会成立），不是暂缓"
    );
    assert_eq!(
        store.deferred_count(),
        0,
        "终局拒绝**不得**进暂缓队列 —— 进去就是永久循环（服务端永不回复已接受）"
    );
    assert!(
        outcome
            .repairs
            .iter()
            .any(|r| r.rule == "project_property_not_applied"),
        "终局拒绝必须带可见原因：{:?}",
        outcome.repairs
    );
    assert!(
        !store.seen.contains(&op1.key()),
        "终局拒绝也要撤回 `seen`：否则重投会命中幂等并返回**空的** Duplicate，\
         而服务端对 `seen` 里的键是回复「已接受」的 —— 一条从未生效的 op 会被报成成功"
    );
    assert!(
        outcome
            .repairs
            .iter()
            .all(|r| r.rule != "op_deferred_missing_target"),
        "它没有依赖任何目标，不该被报成「目标缺失而暂缓」"
    );

    // 重投 20 次：状态不变、暂缓队列恒空、`repairs` **不随重投增长**。
    //
    // **CHG-2026-005（G-68）改过这条的判据口径**，理由必须留在这里：原先断言的是
    // 明细容器每次重投各长一条（`repairs_after_first + 20`），依据是"每次重投各带一条
    // 拒绝原因（这是**响应载荷**，客户端每次都需要它）"。那句话说的是**载荷**，
    // 而断言落在了**容器**上 —— 这是两件事，混起来就把"同一件事说 20 遍"变成了
    // 被制度保护的行为。现在两条分开断言：
    //   - **载荷**：每次重投的 `outcome.repairs` 照旧带一条拒绝原因（下面逐轮断言）；
    //   - **容器**：明细里没有两条**完全相同**的通知（提示条要的是"第一次可见"，
    //     不是每一次都喊；同一条通知记两次也会让 `repairs_total` 失真）。
    let fingerprint = store.state_fingerprint();
    let repairs_after_first = store.repairs.len();
    for round in 0..20u64 {
        let again = write(9, "frame_rate");
        let outcome = store.apply(&again);
        assert_eq!(
            outcome.status,
            OpStatus::Refused,
            "第 {round} 次重投必须得到**同一个**终局裁决"
        );
        assert!(
            outcome
                .repairs
                .iter()
                .any(|r| r.rule == "project_property_not_applied"),
            "第 {round} 次重投的**载荷**必须照旧带一条拒绝原因（客户端每次都需要它）：{:?}",
            outcome.repairs
        );
    }
    assert_eq!(store.state_fingerprint(), fingerprint, "重投不得改变状态");
    assert_eq!(store.deferred_count(), 0, "重投不得往暂缓队列里塞东西");
    assert_eq!(
        store.repairs.len(),
        repairs_after_first,
        "同一件事在明细里只许记一次（CHG-2026-005）：重投 20 次的同一条拒绝原因\
         不该在提示条里出现 20 遍"
    );
    let deferred_notices = store
        .repairs
        .iter()
        .filter(|r| r.rule == "op_deferred_missing_target")
        .count();
    let stall_notices = store
        .repairs
        .iter()
        .filter(|r| r.rule == "op_pending_missing_target")
        .count();
    assert_eq!(
        (deferred_notices, stall_notices),
        (0, 0),
        "终局拒绝不是「在等」，因此暂缓与停滞两类通知都必须为 0"
    );
}

/// **暂缓类通知按 op 去重：反复重放不得让 `repairs` 线性增长**（只增不减的容器）。
///
/// `drain_deferred` 会在**每次有 op 生效之后**被调用一次，而"某条 op 依然在等"在那之后
/// 每一轮都成立。不去重的话，`repairs` 会以"生效数 × 卡住数"的速度增长 ——
/// 与 B-39（`ClientSession` 的四个记账容器只增不减）同一族的问题。
///
/// 去重不等于"以后不再可见"：这条 op **现在**还在等这件事，由它存在于 `deferred`
/// 里表达（`deferred_count()`），而"它被暂缓过/它一直在等"的**持久痕迹**已经留下了。
#[test]
fn repeated_drains_do_not_grow_the_repair_log() {
    let mut store = skeleton_timeline("alice");
    let orphan = op(
        cid(3, "bob", 1),
        Operation::TrimClip(TrimClipOp {
            clip_id: "从未存在的片段".to_string(),
            new_source_in: us(0),
            new_source_out: us(1000),
            ripple: false,
        }),
    );
    assert!(store.apply(&orphan).status.is_deferrable());

    // 反复"有 op 生效"（每次都会触发一次 drain）：用一批能生效的插入制造它。
    let mut applied = 0u64;
    for index in 0..30u64 {
        let ins = insert_at(
            &format!("c{index}"),
            0,
            1_000_000,
            Anchor::tail(),
            cid(100 + index, "bob", 100 + index),
        );
        assert_eq!(store.apply(&ins).status, OpStatus::Applied);
        applied += 1;
    }
    assert_eq!(applied, 30);

    let stall_notices = store
        .repairs
        .iter()
        .filter(|r| r.rule == "op_pending_missing_target")
        .count();
    assert_eq!(
        stall_notices, 1,
        "「一直在等」只该留下**一条**持久痕迹；实测 {stall_notices} 条 \
         （30 次生效 × 1 条卡住的 op ⇒ 不去重会变成 30 条）"
    );
    assert_eq!(
        store.deferred_count(),
        1,
        "去重不影响「它现在还在等」这个事实 —— 那由暂缓队列本身表达"
    );
    // 整条 `repairs` 的量级必须是"每条 op 有界"，而不是"每轮 +1"。
    assert!(
        store.repairs.len() < 100,
        "30 次 apply 之后 repairs 已经有 {} 条 —— 它在随轮次增长",
        store.repairs.len()
    );
}

// ---------------------------------------------------------------------------
// 被更新的写入取代的编辑必须可见（G-55 / B-50）
// ---------------------------------------------------------------------------

/// **"被更新的写入取代"必须留下可见记录；而"同一条 op 重投"必须静默**。
///
/// # 这条线为什么必须划清楚
///
/// 两者在**状态上**的结果完全一样（都没改状态），旧实现于是用同一个静默默认处理。
/// 但它们在**语义上**相反：
///
/// - **重投**（同一条 op 又来一次）：正确处置是静默幂等 —— 重复投递不该产生噪音，
///   否则用户会对真正的提示失去敏感（§1.2 的同一条道理）；
/// - **被取代**（另一条**更新的**写入已经满足了同一件事）：用户的意图**没有实现**
///   （位置/时长/值最终都是别人的），而服务端**会**把它回复成"已接受"
///   （否则客户端永远清不空待确认队列，见 B-44）⇒ 用户看到"我这次编辑被确认了，
///   但画面上什么都没变"。§1.2 要求一句明确的"它被更新的写入覆盖了"。
///
/// 这条判据把两者放在一起断言：**能区分它们**才算修好。三种 LWW 字段（属性/位置/切点）
/// 各来一遍 —— 少一种就等于少守一个字段。
#[test]
fn superseded_edits_are_visible_but_retransmissions_stay_silent() {
    let seed = skeleton_timeline("alice");
    let c1 = insert_at("c1", 0, 1_000_000, Anchor::tail(), cid(1, "seed", 1));

    /// 断言：`outcome` 是"被取代"，且带上了指定规则。
    fn assert_superseded(
        store: &draftlink_model::TimelineStore,
        outcome: &draftlink_model::ApplyOutcome,
        rule: &str,
        what: &str,
    ) {
        assert_eq!(
            outcome.status,
            OpStatus::Duplicate,
            "{what}：晚到的旧写入必须被判幂等（这是 LWW 的定义）"
        );
        assert!(
            outcome.repairs.iter().any(|r| r.rule == rule),
            "{what}：败者必须留下 `{rule}` 记录（实测 {:?}）—— 否则用户只看到\
             「编辑被确认了，但画面上什么都没变」",
            outcome
                .repairs
                .iter()
                .map(|r| r.rule.as_str())
                .collect::<Vec<_>>()
        );
        // 记录必须真的进持久审计，而不只是挂在这一次的返回值上。
        assert!(
            store.repairs.iter().any(|r| r.rule == rule),
            "{what}：`{rule}` 必须进持久审计（取证包与 UI 都读它）"
        );
    }

    // --- ① 属性 ---------------------------------------------------------
    let mut store = seed.clone();
    assert_eq!(store.apply(&c1).status, OpStatus::Applied);
    let newer_prop = op(
        cid(10, "bob", 1),
        Operation::SetProperty(SetPropertyOp {
            target_id: "c1".to_string(),
            key: "opacity".to_string(),
            value: serde_json::json!("30"),
        }),
    );
    let older_prop = op(
        cid(5, "carol", 1),
        Operation::SetProperty(SetPropertyOp {
            target_id: "c1".to_string(),
            key: "opacity".to_string(),
            value: serde_json::json!("70"),
        }),
    );
    assert_eq!(store.apply(&newer_prop).status, OpStatus::Applied);
    let lost = store.apply(&older_prop);
    assert_superseded(
        &store,
        &lost,
        "property_lww_superseded",
        "属性：迟到的旧写入",
    );
    // 同一条 **更新的** op 重投：静默幂等，**没有**任何修复项。
    let replay = store.apply(&newer_prop);
    assert_eq!(replay.status, OpStatus::Duplicate);
    assert!(
        replay.repairs.is_empty(),
        "重复投递必须静默（重复投递不该产生噪音）：{:?}",
        replay.repairs
    );

    // --- ② 位置（`place_clock`）------------------------------------------
    let mut store = seed.clone();
    assert_eq!(store.apply(&c1).status, OpStatus::Applied);
    let newer_move = op(
        cid(10, "bob", 1),
        Operation::MoveClip(Box::new(MoveClipOp {
            clip_id: "c1".to_string(),
            to_track_id: "track-video-1".to_string(),
            to_anchor: Anchor::head(),
            to_start: us(0),
            keep_linkage: true,
        })),
    );
    let older_move = op(
        cid(5, "carol", 1),
        Operation::MoveClip(Box::new(MoveClipOp {
            clip_id: "c1".to_string(),
            to_track_id: "track-video-1".to_string(),
            to_anchor: Anchor::before_clip("c1"),
            to_start: us(500_000),
            keep_linkage: true,
        })),
    );
    assert_eq!(store.apply(&newer_move).status, OpStatus::Applied);
    let lost = store.apply(&older_move);
    assert_superseded(&store, &lost, "move_lww_superseded", "位置：迟到的旧移动");
    let replay = store.apply(&newer_move);
    assert_eq!(replay.status, OpStatus::Duplicate);
    assert!(
        replay.repairs.is_empty(),
        "重复投递必须静默：{:?}",
        replay.repairs
    );

    // --- ③ 切点（`cut_clock`）--------------------------------------------
    let mut store = seed.clone();
    assert_eq!(store.apply(&c1).status, OpStatus::Applied);
    let newer_trim = op(
        cid(10, "bob", 1),
        Operation::TrimClip(TrimClipOp {
            clip_id: "c1".to_string(),
            new_source_in: us(0),
            new_source_out: us(1_000_000),
            ripple: false,
        }),
    );
    let older_trim = op(
        cid(5, "carol", 1),
        Operation::TrimClip(TrimClipOp {
            clip_id: "c1".to_string(),
            new_source_in: us(0),
            new_source_out: us(500_000),
            ripple: false,
        }),
    );
    assert_eq!(store.apply(&newer_trim).status, OpStatus::Applied);
    let lost = store.apply(&older_trim);
    assert_superseded(&store, &lost, "trim_lww_superseded", "切点：迟到的旧裁剪");
    let replay = store.apply(&newer_trim);
    assert_eq!(replay.status, OpStatus::Duplicate);
    assert!(
        replay.repairs.is_empty(),
        "重复投递必须静默：{:?}",
        replay.repairs
    );
}

/// **删除的败者不需要"被取代"记录**：它的意图（把片段删掉）已经实现了。
///
/// 这条是上一条的**反面**，用来钉住判定依据是"**用户的意图是否达成**"，
/// 而不是"这条 op 是否生效"。删了就是删了 —— 再加一条"你的删除被别人取代了"
/// 只会是噪音，而噪音会让用户对真正的提示失去敏感。
#[test]
fn losing_a_delete_race_needs_no_superseded_notice() {
    let mut store = skeleton_timeline("alice");
    let c1 = insert_at("c1", 0, 1_000_000, Anchor::tail(), cid(1, "seed", 1));
    assert_eq!(store.apply(&c1).status, OpStatus::Applied);

    let del = |lamport: u64, actor: &str| {
        op(
            cid(lamport, actor, 1),
            Operation::DeleteClip(DeleteClipOp {
                clip_id: "c1".to_string(),
                policy: DeletePolicy::Eager,
                recycle_window_ms: 0,
            }),
        )
    };
    assert_eq!(store.apply(&del(10, "bob")).status, OpStatus::Applied);
    let loser = store.apply(&del(5, "carol"));
    assert_eq!(loser.status, OpStatus::Duplicate);
    assert!(
        loser.repairs.iter().all(|r| !r.rule.contains("superseded")),
        "删除的败者不该被打上「被取代」—— 片段确实被删了，它的意图已达成：{:?}",
        loser
            .repairs
            .iter()
            .map(|r| r.rule.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        store
            .timeline
            .clips
            .get("c1")
            .is_some_and(|clip| clip.is_deleted()),
        "片段必须确实被删掉了（否则上面那句「意图已达成」是假的）"
    );
}

// ---------------------------------------------------------------------------
// 回收窗口：按逻辑 tick 关闭（不是 wall clock）
// ---------------------------------------------------------------------------

/// 造一条"原锚点已进回收区"的时间线：
/// - `c1`（锚点 = 轨道尾）先插入；
/// - `c1` 被 `Recycle` 删除，删除 op 的 lamport = `delete_lamport`，窗口 `window_ms`；
/// - `cC` 锚定 `c1` 之前，`fallback_anchor = None`，OpId 显式给出。
///
/// 返回 store 与"把 observed_lamport 推高到某个值"所需的填充 op。
fn recycle_setup(
    delete_lamport: u64,
    window_ms: u64,
    insert_lamport: u64,
) -> draftlink_model::TimelineStore {
    let mut store = skeleton_timeline("observer");
    let c1 = insert_at("c1", 0, 1_000_000, Anchor::tail(), cid(1, "alice", 1));
    assert_eq!(store.apply(&c1).status, OpStatus::Applied);

    let del = op(
        cid(delete_lamport, "alice", 2),
        Operation::DeleteClip(DeleteClipOp {
            clip_id: "c1".to_string(),
            policy: DeletePolicy::Recycle,
            recycle_window_ms: window_ms,
        }),
    );
    assert_eq!(store.apply(&del).status, OpStatus::Applied);

    let cc = insert_at(
        "cC",
        0,
        1_000_000,
        Anchor::before_clip("c1"),
        cid(insert_lamport, "bob", 1),
    );
    assert_eq!(store.apply(&cc).status, OpStatus::Applied);
    store
}

#[test]
fn recycle_window_still_open_keeps_anchor_resolvable() {
    // 删除 lamport = 2，窗口 1000ms = 1000 tick → 上界 1002。
    // 当前观测到的最大 lamport 只有 3 → 窗口仍开 → via = recycle。
    let store = recycle_setup(2, 1000, 3);
    let info = resolved_of(&store, "cC");
    assert_eq!(
        info.target.as_deref(),
        Some("c1"),
        "窗口内必须仍能锚定到回收区的墓碑"
    );
    assert_eq!(info.via, ResolutionVia::Recycle);
    assert_eq!(info.target_name(), "c1");
}

#[test]
fn recycle_window_closed_falls_back_and_is_visible() {
    // 删除 lamport = 2，窗口 1ms = 1 tick → 上界 3。
    // 插入 op 自身 lamport = 10 > 3 → 插入发生的那一刻窗口就是关的。
    //
    // 这里刻意让"窗口在插入时已关"，因为**插入时**是唯一有 op 可以承载可见化记录的
    // 时刻：`cC` 因此立刻走 fallback → 落到轨道端点，via = fallback_boundary，
    // 并产出 `anchor_fallback_applied`。窗口"从开到关"那一刻没有 op，所以它本身
    // 不产出修复项 —— 这个缺口登记在 known-gaps 的 G-29 补充项里，不在这里假装有。
    let store = recycle_setup(2, 1, 10);

    let info = resolved_of(&store, "cC");
    assert_eq!(info.target, None, "窗口关闭后原锚点不可用");
    assert!(info.is_head(), "before = true 时应落到轨道头部");
    assert_eq!(
        info.via,
        ResolutionVia::FallbackBoundary,
        "窗口关闭属于降级，必须与「从未有过锚点」区分开（可见化依据）"
    );

    // 降级必须产出可见修复项（§1.2 修复可见化，绝不静默）。
    let saw_fallback = store
        .repairs
        .iter()
        .any(|r| r.rule == "anchor_fallback_applied");
    assert!(
        saw_fallback,
        "锚点降级必须留下可见修复项，实际修复项：{:?}",
        store
            .repairs
            .iter()
            .map(|r| r.rule.clone())
            .collect::<Vec<_>>()
    );
}

#[test]
fn window_closure_after_the_fact_is_queryable_even_without_a_repair_notice() {
    // 与上一条互补：插入**在**窗口内（via = recycle），随后观测时钟被推高，
    // 窗口关闭 → 同一个锚点解析从 `recycle` 变为 `fallback_boundary`。
    //
    // 这条测试钉死两件事：
    // 1. 窗口判据读的是**当前的** observed_lamport，不是"插入时的快照"；
    // 2. 状态（`Clip.anchor`）**没有被偷偷改写** —— 变的只是解析结果。
    //    如果哪天有人为了"让 UI 看起来对"而在窗口关闭时去改锚点，这条会失败。
    let mut store = recycle_setup(2, 3, 3);
    let c3 = Anchor::before_clip("c1");
    assert_eq!(
        store.timeline.clips.get("cC").map(|c| c.anchor.clone()),
        Some(c3.clone()),
        "锚点必须原样保留（解析是只读的）"
    );

    let via_before = resolved_of(&store, "cC").via;
    assert_eq!(via_before, ResolutionVia::Recycle);

    // 把观测时钟推高到窗口上界之外（上界 = 2 + 3 = 5）。
    let probe = op(
        cid(9, "carol", 1),
        Operation::TrimClip(TrimClipOp {
            clip_id: "does-not-exist".to_string(),
            new_source_in: us(0),
            new_source_out: us(1),
            ripple: false,
        }),
    );
    assert_eq!(store.apply(&probe).status, OpStatus::Rejected);
    assert_eq!(store.timeline.observed_lamport, 9);

    let via_after = resolved_of(&store, "cC").via;
    assert_eq!(
        via_after,
        ResolutionVia::FallbackBoundary,
        "窗口关闭后解析路径必须改变（这是可查询的可见化）"
    );
    assert_eq!(
        store.timeline.clips.get("cC").map(|c| c.anchor.clone()),
        Some(c3),
        "解析路径变了，但锚点状态不许被改写"
    );
}

#[test]
fn recycle_window_boundary_is_inclusive() {
    // 边界值：observed_lamport == 上界时窗口**仍开**（`<=`，与 README §2.1 第 3 条一致）。
    // 删除 lamport = 2，窗口 3ms = 3 tick → 上界 5；把观测推到 5。
    let mut store = recycle_setup(2, 3, 3);
    let probe = op(
        cid(5, "carol", 1),
        Operation::TrimClip(TrimClipOp {
            clip_id: "does-not-exist".to_string(),
            new_source_in: us(0),
            new_source_out: us(1),
            ripple: false,
        }),
    );
    let _ = store.apply(&probe);
    assert_eq!(store.timeline.observed_lamport, 5);

    assert_eq!(
        resolved_of(&store, "cC").via,
        ResolutionVia::Recycle,
        "observed_lamport 恰等于上界时窗口仍开（闭区间上界）"
    );
}

/// 取某个片段的锚点解析结果；解析不到就直接失败（测试里断言失败比 `expect` 更明确地
/// 说明"哪一步的假设不成立"）。
fn resolved_of(
    store: &draftlink_model::TimelineStore,
    clip_id: &str,
) -> draftlink_model::AnnotatedAnchor {
    let all = resolve_track_anchors(&store.timeline, "track-video-1");
    match all.into_iter().find(|(id, _)| id == clip_id) {
        Some((_, info)) => info,
        None => unreachable!("片段 {clip_id} 必须参与定序与锚点解析"),
    }
}

#[test]
fn deferred_op_that_never_resolves_leaves_a_visible_trace() {
    // 最坏情况：某条 op 依赖的插入**永远不会到达**（发送方崩溃、op 被丢弃）。
    //
    // 旧实现会让它**无声无息地消失** —— 既不在 `seen` 里、也没有任何记录，
    // 只是永远躺在 `deferred` 里。用户看到的现像是"我改了但一直没生效，
    // 也没有任何提示"，属于 §5.2 意义上最贵的形态（无从解释的静默）。
    //
    // 修法：`drain_deferred` 一轮推不动时，为**仍在等待**的 op 产出
    // `op_pending_missing_target`。本测试钉住这条痕迹。
    let mut store = skeleton_timeline("alice");
    let orphan = op(
        cid(7, "bob", 4),
        Operation::TrimClip(TrimClipOp {
            clip_id: "从未存在的片段".to_string(),
            new_source_in: us(0),
            new_source_out: us(1000),
            ripple: false,
        }),
    );
    let outcome = store.apply(&orphan);
    assert_eq!(
        outcome.status,
        OpStatus::Rejected,
        "目标不存在 ⇒ 暂缓（不是终态拒绝，也不是丢弃）"
    );
    assert_eq!(
        store.deferred_count(),
        1,
        "被暂缓的 op 必须留在暂缓队列里等依赖"
    );
    assert_eq!(
        store
            .repairs
            .iter()
            .filter(|r| r.rule == "op_deferred_missing_target")
            .count(),
        1,
        "暂缓那一刻必须留下可观测记录"
    );

    // 让驱动"以为一批投递已经落定"：排空一轮。因为没有任何 op 能推进，
    // 这会进入停滞分支，并为仍在等待的 op 留下痕迹。
    let drained = store.drain_deferred();
    assert_eq!(drained, 0, "没有依赖到达 ⇒ 一条也推不动");
    assert_eq!(store.deferred_count(), 1, "推不动≠丢掉：它必须还在队列里");
    assert_eq!(
        store
            .repairs
            .iter()
            .filter(|r| r.rule == "op_pending_missing_target")
            .count(),
        1,
        "停滞必须留下『仍在等待』的可见痕迹，否则这条改动等于无声消失"
    );
}

// ---------------------------------------------------------------------------
// B-52：时间型轨道的布局 = 意图的纯函数
// ---------------------------------------------------------------------------

/// 造一个"a 占 [0,1s)，b 的意图是 0.5s 因此被推后到 1s"的时间线。
fn store_with_a_blocker_and_a_pushed_clip(actor: &str) -> draftlink_model::TimelineStore {
    let mut store = skeleton_timeline(actor);
    let mut a = clip("a", "track-audio-1", 0, 1_000_000, Anchor::tail());
    a.start = us(0);
    let mut b = clip("b", "track-audio-1", 0, 1_000_000, Anchor::tail());
    b.start = us(500_000);
    for c in [a, b] {
        let o = op(
            store.next_op_id(),
            insert(c, Anchor::tail(), DeletePolicy::Recycle),
        );
        let _ = store.apply(&o);
    }
    store
}

fn start_of(store: &draftlink_model::TimelineStore, id: &str) -> Rational {
    store
        .timeline
        .clips
        .get(id)
        .map(|c| c.start)
        .unwrap_or(Rational::ZERO)
}

#[test]
fn a_pushed_clip_returns_to_its_intent_when_the_blocker_is_gone() {
    // 旧实现里"被推后"是**单调且不可撤销**的：a 被删掉以后 b 会永远停在 1s。
    // 那正是 B-52 的成因（推后历史被固化进 `start`，终态取决于推后发生的顺序）。
    // 新语义：`start` 是意图的派生，挤开它的那一段消失后，它**回到意图位置**。
    let mut store = store_with_a_blocker_and_a_pushed_clip("alice");
    assert_eq!(start_of(&store, "b"), us(1_000_000), "b 先被 a 挤到 1s");
    assert_eq!(
        store.timeline.placement_intent(
            store
                .timeline
                .clips
                .get("b")
                .unwrap_or_else(|| unreachable!("b 一定存在"))
        ),
        us(500_000),
        "意图仍然是用户放的 0.5s（推后不许改写意图）"
    );

    let del = op(
        store.next_op_id(),
        Operation::DeleteClip(DeleteClipOp {
            clip_id: "a".to_string(),
            policy: DeletePolicy::Recycle,
            recycle_window_ms: 5_000,
        }),
    );
    let outcome = store.apply(&del);
    assert_eq!(outcome.status, OpStatus::Applied);
    assert_eq!(
        start_of(&store, "b"),
        us(500_000),
        "挡住它的 a 被删掉之后，b 必须回到它的意图位置（而不是永远停在旧推后位置）"
    );
    assert!(
        outcome.repairs.iter().any(|r| r.rule == "overlap_released"),
        "『往前回到意图位置』也是状态变化，必须可见；而且不能用『重叠推后』这个规则名 \
         （那会把用户读到的成因搞错）"
    );
}

#[test]
fn the_timed_layout_is_a_pure_function_of_intents_not_of_history() {
    // 同一组 op：一边直接按序应用，另一边**故意制造不同的中间布局**（先把 b 推到很后面，
    // 再把它移回原意图），最后必须落在同一布局上。这是"布局与历史无关"的最小判据。
    let mut straight = skeleton_timeline("alice");
    let mut detoured = skeleton_timeline("alice");

    let mut a = clip("a", "track-audio-1", 0, 1_000_000, Anchor::tail());
    a.start = us(0);
    let mut b = clip("b", "track-audio-1", 0, 1_000_000, Anchor::tail());
    b.start = us(500_000);
    for store in [&mut straight, &mut detoured] {
        for c in [a.clone(), b.clone()] {
            let o = op(
                store.next_op_id(),
                insert(c, Anchor::tail(), DeletePolicy::Recycle),
            );
            let _ = store.apply(&o);
        }
    }
    // 绕路：把 b 移到 30s，再移回 0.5s（两次移动，意图最终相同）。
    for to in [us(30_000_000), us(500_000)] {
        let o = op(
            detoured.next_op_id(),
            Operation::MoveClip(Box::new(MoveClipOp {
                clip_id: "b".to_string(),
                to_track_id: "track-audio-1".to_string(),
                to_anchor: Anchor::tail(),
                to_start: to,
                keep_linkage: true,
            })),
        );
        let _ = detoured.apply(&o);
    }
    // 直线那一边也要把 b 的意图写成同一个值（否则比的是两组不同的意图）。
    let o = op(
        straight.next_op_id(),
        Operation::MoveClip(Box::new(MoveClipOp {
            clip_id: "b".to_string(),
            to_track_id: "track-audio-1".to_string(),
            to_anchor: Anchor::tail(),
            to_start: us(500_000),
            keep_linkage: true,
        })),
    );
    let _ = straight.apply(&o);

    assert_eq!(
        start_of(&straight, "b"),
        start_of(&detoured, "b"),
        "中间绕了多远都不该影响终态：布局只由意图决定"
    );
    assert_eq!(
        straight.state_fingerprint(),
        detoured.state_fingerprint(),
        "两份副本的完整状态（含意图）必须逐字节相同"
    );
    // 已经规范化的状态再体检一次不应产生任何修复项（幂等）。
    assert!(
        repair_overlaps(&mut straight.timeline, &cid(9_000, "system", 1)).is_empty(),
        "布局已经是意图的纯函数 ⇒ 体检不应再改动任何东西"
    );
}

#[test]
fn a_tombstoned_clip_position_is_canonicalized_and_visible() {
    // 墓碑片段不参与布局，但 `Clip::start` 仍在状态指纹里。留着"删除那一刻的历史位置"
    // 就等于把到达顺序留在状态里 —— 实测：布局改为纯函数之后，B-52 复现场里**只剩**
    // 墓碑片段的 start 不同（50 行）。因此它必须被规范化到意图，且必须可见。
    let mut store = skeleton_timeline("alice");
    let mut a = clip("a", "track-audio-1", 0, 1_000_000, Anchor::tail());
    a.start = us(0);
    let mut b = clip("b", "track-audio-1", 0, 1_000_000, Anchor::tail());
    b.start = us(0);
    for c in [a, b] {
        let o = op(
            store.next_op_id(),
            insert(c, Anchor::tail(), DeletePolicy::Recycle),
        );
        let _ = store.apply(&o);
    }
    // a 与 b 的意图都是 0，因此 b 被推到 1s（推后是派生结果，意图仍是 0）。
    assert_eq!(start_of(&store, "b"), us(1_000_000));

    let del = op(
        store.next_op_id(),
        Operation::DeleteClip(DeleteClipOp {
            clip_id: "b".to_string(),
            policy: DeletePolicy::Recycle,
            recycle_window_ms: 5_000,
        }),
    );
    let outcome = store.apply(&del);
    assert_eq!(start_of(&store, "b"), us(0), "墓碑片段的位置 = 它的意图");
    assert!(
        outcome
            .repairs
            .iter()
            .any(|r| r.rule == "tombstone_position_canonicalized"),
        "墓碑片段位置被改写必须可见（P6：状态变了不能没有记录）"
    );
    // 再跑一次：已经规范化 ⇒ 不再产生噪音。
    let before = store.state_fingerprint();
    let again = repair_overlaps(&mut store.timeline, &cid(9_001, "system", 1));
    assert!(again.is_empty(), "规范化是幂等的，不该反复产生修复项");
    assert_eq!(store.state_fingerprint(), before, "幂等：状态也不该再变");
}

#[test]
fn the_state_fingerprint_carries_the_placement_intent() {
    // 两个副本可以**派生结果相同、意图不同**（例如 a 挡住 b：b 的意图是 0 还是 1s，
    // 派生出的 start 都可能落在 1s）。只比派生结果就会把这种分歧判成"已收敛"，
    // 而它会在下一次编辑时暴露出来 —— 正是 B-52 的形态。因此意图必须进指纹。
    let mk = |intent_us: i64| {
        let mut store = skeleton_timeline("alice");
        let mut a = clip("a", "track-audio-1", 0, 1_000_000, Anchor::tail());
        a.start = us(0);
        let mut b = clip("b", "track-audio-1", 0, 1_000_000, Anchor::tail());
        b.start = us(intent_us);
        for c in [a, b] {
            let o = op(
                store.next_op_id(),
                insert(c, Anchor::tail(), DeletePolicy::Recycle),
            );
            let _ = store.apply(&o);
        }
        store
    };
    let zero = mk(0);
    let one = mk(1_000_000);
    assert_eq!(
        start_of(&zero, "b"),
        start_of(&one, "b"),
        "两种意图派生出了同一个位置（这正是只看 start 会漏判的情形）"
    );
    assert_ne!(
        zero.state_fingerprint(),
        one.state_fingerprint(),
        "意图不同就是状态不同，指纹必须能判出来"
    );
    assert!(
        zero.state_fingerprint().contains("I|b|"),
        "指纹里必须有意图记录（I| 行）"
    );
}
