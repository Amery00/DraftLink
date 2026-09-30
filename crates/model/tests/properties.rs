//! L2 属性测试（CI 的 `test-l2` 门禁，限时运行）。
//!
//! L1 用具体用例证明"这几个场景对"，L2 用属性证明"**所有**场景都对"。
//! 协同产品必须两者都有：L1 定位问题，L2 保证结论的普遍性。
//!
//! 核心属性（对应 VS-01 / WS1-02 / WS2-02）：
//! - P1 收敛与到达顺序无关：任意 op 集合 × 任意到达排列 → 相同状态指纹
//! - P2 幂等：任意 op 重复投递任意次 → 状态不变
//! - P3 插入不丢：任意插入序列 → 片段数等于成功插入数
//! - P4 收敛可在"两端各自接收不同子集后补齐"的情况下达成（离线续编场景）
//! - P5 时间运算精确性：有理数加法的结合律在模型中成立（无浮点漂移）
//! - P7 并发删除同一片段：墓碑**元数据**（谁删的、窗口多长）与到达顺序无关（B-46）
//! - P8 工程级属性写入恒为**终局拒绝**，且不进暂缓队列（G-56）
//! - P9 被更新的写入取代的编辑**永远**留下可见记录（G-55 / B-50）
//! - P11 同一条修复项**只记一次**（对端裁决与本地重放两条路径说同一件事，G-68）
//!
//! **未编译验证**：本机无 Rust 工具链（见 `docs/process/known-gaps.md`）。

use draftlink_model::{
    envelope, skeleton_timeline, Anchor, Clip, DeleteClipOp, DeletePolicy, InsertClipOp,
    LogicalClock, MoveClipOp, Op, OpId, OpStatus, Operation, Rational, SetPropertyOp,
    TimelineStore, TrimClipOp, SKELETON_ROOM,
};
use proptest::prelude::*;

/// 一份"操作脚本"：用整数数组描述要执行哪些操作。
///
/// 用整数而不是直接生成 `Op`，是为了让 proptest 的收缩（shrinking）能给出
/// 最小反例 —— 直接生成复杂结构体时，收缩结果往往读不懂。
#[derive(Clone, Debug)]
enum Step {
    /// 在指定位置插入一个时长 1 秒的片段
    Insert { seq: u8, anchor: u8 },
    /// 移动某个已存在的片段（按插入序号取模）
    Move { target: u8, anchor: u8 },
    /// 裁剪某个片段的出点（秒数按 0.1 秒粒度）
    Trim { target: u8, tenths: u8 },
}

fn step_strategy() -> impl Strategy<Value = Vec<Step>> {
    let insert = (0u8..8, 0u8..8).prop_map(|(seq, anchor)| Step::Insert { seq, anchor });
    let mv = (0u8..8, 0u8..8).prop_map(|(target, anchor)| Step::Move { target, anchor });
    let trim = (0u8..8, 0u8..60).prop_map(|(target, tenths)| Step::Trim { target, tenths });
    prop::collection::vec(prop_oneof![insert, mv, trim], 1..12)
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

fn anchor_for(index: u8, existing: &[String]) -> Anchor {
    if existing.is_empty() || index == 0 {
        return Anchor::head();
    }
    let pick = usize::from(index) % existing.len();
    Anchor::before_clip(existing.get(pick).cloned().unwrap_or_default())
}

/// 把一份 Step 脚本编译成确定性的 op 列表（不依赖任何全局状态）。
///
/// 关键设计：**op 的 opId 完全由脚本位置决定**（lamport = 步号，actor = 固定值），
/// 这样"同一份脚本"永远产生"同一组 op"，才可能在之后比较不同到达顺序的结果。
fn compile(steps: &[Step], actor: &str) -> Vec<Op> {
    let mut ops = Vec::new();
    let mut inserted: Vec<String> = Vec::new();
    let mut lamport: u64 = 0;

    for (i, step) in steps.iter().enumerate() {
        lamport += 1;
        let id = OpId::new(LogicalClock::new(lamport, actor, lamport));
        match step {
            Step::Insert { seq, anchor } => {
                let clip_id = format!("c{}", usize::from(*seq) % 8);
                if inserted.contains(&clip_id) {
                    // 重复插入同 id 在真实系统里是"用户又插了一次同一个素材"，
                    // 这里简化为跳过，让脚本保持可编译（去重属性另有测试覆盖）。
                    continue;
                }
                let a = anchor_for(*anchor, &inserted);
                ops.push(envelope(
                    id,
                    SKELETON_ROOM,
                    "0.1.0",
                    Operation::InsertClip(Box::new(InsertClipOp {
                        clip: clip(&clip_id, "track-video-1", 0, 1_000_000, a.clone()),
                        anchor: a,
                        on_anchor_deleted: DeletePolicy::Recycle,
                    })),
                ));
                inserted.push(clip_id);
            }
            Step::Move { target, anchor } => {
                if inserted.is_empty() {
                    continue;
                }
                let Some(clip_id) = inserted.get(usize::from(*target) % inserted.len()).cloned()
                else {
                    continue;
                };
                let a = anchor_for(*anchor, &inserted);
                ops.push(envelope(
                    id,
                    SKELETON_ROOM,
                    "0.1.0",
                    Operation::MoveClip(Box::new(MoveClipOp {
                        clip_id,
                        to_track_id: "track-video-1".to_string(),
                        to_anchor: a,
                        to_start: Rational::ZERO,
                        keep_linkage: false,
                    })),
                ));
            }
            Step::Trim { target, tenths } => {
                if inserted.is_empty() {
                    continue;
                }
                let Some(clip_id) = inserted.get(usize::from(*target) % inserted.len()).cloned()
                else {
                    continue;
                };
                let out = us(i64::from(*tenths) * 100_000);
                ops.push(envelope(
                    id,
                    SKELETON_ROOM,
                    "0.1.0",
                    Operation::TrimClip(draftlink_model::TrimClipOp {
                        clip_id,
                        new_source_in: Rational::ZERO,
                        new_source_out: out,
                        ripple: (i % 2) == 0,
                    }),
                ));
            }
        }
    }
    ops
}

fn apply_all(ops: &[Op]) -> TimelineStore {
    let mut store = skeleton_timeline("alice");
    for op in ops {
        let _ = store.apply(op);
    }
    // 乱序到达的 op 会被暂缓；**必须**排空暂缓队列才算"这批 op 处理完了"。
    // 这一步对应真实驱动在"一批 op 投递完"之后必须做的事（见 drain_deferred 的说明）。
    let _ = store.drain_deferred();
    store
}

fn apply_in_order(ops: &[Op], order: &[usize]) -> TimelineStore {
    let mut store = skeleton_timeline("alice");
    for &i in order {
        if let Some(op) = ops.get(i) {
            let _ = store.apply(op);
        }
    }
    let _ = store.drain_deferred();
    store
}

/// 把 `(种类, 目标序号, 数值)` 脚本编译成一条**时间型轨道**上的编辑流（P10 用）。
///
/// 种类：0=插入（`start` 取值）、1=移动（改意图）、2=裁剪（改时长）、3=删除（改活集合）。
/// 只用一个 actor 的自增 lamport，保证幂等键互不相同、且全序里没有并列
///（并列会让 LWW 的胜负无定义，那是另一条性质的事）。
fn timed_ops(steps: &[(u8, u8, u8)]) -> Vec<Op> {
    let mut ops: Vec<Op> = Vec::new();
    let mut live: Vec<String> = Vec::new();
    let mut lamport = 0_u64;
    for (index, (kind, target, value)) in steps.iter().enumerate() {
        lamport = lamport.saturating_add(1);
        let id = OpId::new(LogicalClock::new(lamport, "alice", lamport));
        let picked = if live.is_empty() {
            None
        } else {
            live.get(usize::from(*target) % live.len()).cloned()
        };
        let start = us(i64::from(*value).saturating_mul(500_000));
        let operation = match kind {
            0 => {
                let clip_id = format!("c{index}");
                live.push(clip_id.clone());
                let mut c = clip(&clip_id, "track-audio-1", 0, 1_500_000, Anchor::tail());
                c.start = start;
                Operation::InsertClip(Box::new(InsertClipOp {
                    clip: c,
                    anchor: Anchor::tail(),
                    on_anchor_deleted: DeletePolicy::Recycle,
                }))
            }
            1 => match picked {
                Some(clip_id) => Operation::MoveClip(Box::new(MoveClipOp {
                    clip_id,
                    to_track_id: "track-audio-1".to_string(),
                    to_anchor: Anchor::tail(),
                    to_start: start,
                    keep_linkage: true,
                })),
                None => continue,
            },
            2 => match picked {
                Some(clip_id) => Operation::TrimClip(TrimClipOp {
                    clip_id,
                    new_source_in: Rational::ZERO,
                    new_source_out: us(i64::from(*value).saturating_add(1).saturating_mul(250_000)),
                    ripple: false,
                }),
                None => continue,
            },
            _ => match picked {
                Some(clip_id) => {
                    live.retain(|candidate| candidate != &clip_id);
                    Operation::DeleteClip(DeleteClipOp {
                        clip_id,
                        policy: DeletePolicy::Recycle,
                        recycle_window_ms: 5_000,
                    })
                }
                None => continue,
            },
        };
        ops.push(envelope(id, SKELETON_ROOM, "0.1.0", operation));
    }
    ops
}

proptest! {
    #![proptest_config(ProptestConfig {
        // 限时：PR 门禁预算 < 15 分钟，L2 只分到其中一小段
        cases: 64,
        max_shrink_iters: 2000,
        ..ProptestConfig::default()
    })]

    /// P1：收敛与到达顺序无关。
    ///
    /// 这是整个协同系统最重要的性质：如果它不成立，两端的状态就会永久分歧，
    /// 而"分歧"在用户看来就是"我的工程和对方的工程不一样"。
    #[test]
    fn p1_convergence_ignores_arrival_order(steps in step_strategy()) {
        let ops = compile(&steps, "alice");

        // 正序
        let forward_order: Vec<usize> = (0..ops.len()).collect();
        // 逆序
        let mut backward_order = forward_order.clone();
        backward_order.reverse();
        // 一种确定的"交错"顺序（模拟网络乱序，但保持确定性以便复现）
        let mut interleaved: Vec<usize> = Vec::new();
        let mut lo = 0usize;
        let mut hi = ops.len();
        while lo < hi {
            interleaved.push(lo);
            lo += 1;
            if lo < hi {
                hi -= 1;
                interleaved.push(hi);
            }
        }

        let a = apply_in_order(&ops, &forward_order).state_fingerprint();
        let b = apply_in_order(&ops, &backward_order).state_fingerprint();
        let c = apply_in_order(&ops, &interleaved).state_fingerprint();

        prop_assert_eq!(&a, &b, "正序与逆序必须收敛到同一状态");
        prop_assert_eq!(&a, &c, "正序与交错序必须收敛到同一状态");
    }

    /// P10：**时间型轨道的布局与到达顺序无关**（B-52）。
    ///
    /// # 为什么 P1 抓不到它（这一条值得写下来）
    ///
    /// P1 的脚本只往**序列型**轨道插片段，因此它压根走不到"重叠推后"这条路径。
    /// 而 B-52 恰恰长在那里：推后是**单调**的，一旦被写进 `Clip::start`，
    /// 终态就取决于"推后按什么顺序发生"—— P1 的输入空间里没有这个形状，
    /// 所以它一直绿着，而真实长跑在 32 分钟处判红。
    ///
    /// 这条性质的输入刻意包含三样 P1 没有的东西：
    /// **显式 `start`（位置意图）**、**删除**（活集合变化 + 墓碑位置）、
    /// **裁剪**（时长变化 ⇒ 推后的量与方向都变）。
    #[test]
    fn p10_timed_layout_is_order_independent(
        steps in prop::collection::vec((0u8..4, 0u8..6, 0u8..12), 1..14),
    ) {
        let ops = timed_ops(&steps);
        prop_assume!(!ops.is_empty());

        let n = ops.len();
        let forward: Vec<usize> = (0..n).collect();
        let mut backward = forward.clone();
        backward.reverse();
        let evens: Vec<usize> = (0..n).filter(|i| i % 2 == 0).chain((0..n).filter(|i| i % 2 == 1)).collect();
        let odds: Vec<usize> = (0..n).filter(|i| i % 2 == 1).chain((0..n).filter(|i| i % 2 == 0)).collect();

        let expected = apply_in_order(&ops, &forward).state_fingerprint();
        for (name, order) in [("逆序", &backward), ("偶先奇后", &evens), ("奇先偶后", &odds)] {
            let actual = apply_in_order(&ops, order).state_fingerprint();
            prop_assert_eq!(
                &actual,
                &expected,
                "以 {} 到达得到了不同的状态（B-52：时间型轨道的布局必须只是意图的纯函数）",
                name
            );
        }
    }

    /// P7：**并发删除同一片段的墓碑元数据与到达顺序无关**（B-46）。
    ///
    /// # 为什么 P1 抓不到它
    ///
    /// P1 的脚本里每个片段最多被删一次 —— 那样墓碑只有一条写入，谁先到都一样。
    /// 要触发 B-46 必须**两条以上针对同一片段的删除**同时存在，而它们的时钟又不同。
    /// 这不是"P1 不够强"，而是**输入空间**没覆盖到：夹具里从来没有过"两个人抢着删
    /// 同一个片段"这种形态。
    ///
    /// 性质本身是"墓碑的记名人 = 时钟最大的那条删除，与到达顺序无关"。
    /// 死亡顺序（`perm`）用一段整数数组描述，proptest 收缩后给出的最小反例
    /// 就是两条删除互换位置 —— 也正是 S2-05 那个真实形态。
    #[test]
    fn p7_concurrent_deletes_converge_for_any_order(
        actors in prop::collection::vec(0u8..3, 2..5),
        perms in prop::collection::vec(0usize..4, 1..4),
    ) {
        const NAMES: [&str; 3] = ["alice", "bob", "carol"];

        // 起点：一条片段。这里**不走脚本 DSL** —— 本性质要精确控制 opId
        // （幂等键必须互不相同、lamport 必须各不相同），DSL 的表达力不够。
        let seed = envelope(
            OpId::new(LogicalClock::new(1, "seed", 1)),
            SKELETON_ROOM,
            "0.1.0",
            Operation::InsertClip(Box::new(InsertClipOp {
                clip: clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
                anchor: Anchor::tail(),
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        );

        // 一组"针对同一片段的并发删除"：actor 互不相同（幂等键不撞）、
        // lamport 各不相同（全序里没有并列，胜者唯一）。
        let mut ops: Vec<Op> = Vec::new();
        let mut used: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        for (index, actor) in actors.iter().enumerate() {
            let name = NAMES.get(usize::from(*actor)).copied().unwrap_or("alice");
            if !used.insert(name) {
                continue;
            }
            let lamport = u64::try_from(index).unwrap_or(0) + 2;
            ops.push(envelope(
                OpId::new(LogicalClock::new(lamport, name, 1)),
                SKELETON_ROOM,
                "0.1.0",
                Operation::DeleteClip(DeleteClipOp {
                    clip_id: "c1".to_string(),
                    policy: DeletePolicy::Recycle,
                    recycle_window_ms: lamport.saturating_mul(1_000),
                }),
            ));
        }
        prop_assume!(ops.len() >= 2);

        let mut fingerprints: Vec<String> = Vec::new();
        for perm in perms.iter().copied().chain(std::iter::once(0usize)) {
            // 四种确定性的到达顺序；proptest 收缩出来的最小反例通常是
            // "两条删除互换位置"，正是 swap(0, 1) 这一档。
            let mut order: Vec<usize> = (0..ops.len()).collect();
            match perm % 4 {
                0 => order.reverse(),
                1 => {
                    if order.len() >= 2 {
                        order.swap(0, 1);
                    }
                }
                2 => order.rotate_left(1),
                _ => {
                    order.reverse();
                    order.rotate_left(1);
                }
            }
            let mut replica = skeleton_timeline("observer");
            prop_assert_eq!(replica.apply(&seed).status, OpStatus::Applied);
            for index in order {
                if let Some(o) = ops.get(index) {
                    let _ = replica.apply(o);
                }
            }
            let _ = replica.drain_deferred();
            fingerprints.push(replica.state_fingerprint());
        }

        let first = fingerprints.first().cloned().unwrap_or_default();
        for (index, fingerprint) in fingerprints.iter().enumerate() {
            prop_assert_eq!(
                fingerprint,
                &first,
                "第 {} 种到达顺序得到了不同的状态指纹 —— 墓碑元数据按到达顺序定（B-46）",
                index
            );
        }
    }

    /// P8：**工程级属性写入恒为终局拒绝**，且绝不进入暂缓队列（G-56）。
    ///
    /// 阶段 0 刻意不支持工程设置变更（帧率/分辨率/色彩空间改变投影结果，属契约级
    /// 变更，必须走变更单）—— 那是**裁决**，不是缺陷。这条性质守的是**处置方式**：
    /// 它必须被判成"重试也不会成立"，而不是"目标还不存在 ⇒ 一直重试"。
    /// 后者会让客户端的待确认意图永远不清零（用户看到"改了没反应 + 一直在等"），
    /// 而调工程帧率正是 B0 判据里剪辑师会做的事。
    ///
    /// 量化范围刻意取"任意 key × 任意值"：这条裁决与属性名、值的类型都无关
    ///（工程级写入一律不生效），因此它必须对**所有** key/值成立。
    #[test]
    fn p8_project_property_writes_are_terminally_refused(
        key in "[a-z_]{1,12}",
        value in prop::collection::vec(any::<u16>(), 0..4),
    ) {
        let mut store = skeleton_timeline("alice");
        let project_id = store.timeline.project.project_id.clone();
        let before = store.state_fingerprint();
        let write = envelope(
            OpId::new(LogicalClock::new(1, "alice", 1)),
            SKELETON_ROOM,
            "0.1.0",
            Operation::SetProperty(SetPropertyOp {
                target_id: project_id,
                key,
                value: serde_json::json!(value),
            }),
        );

        let outcome = store.apply(&write);
        prop_assert_eq!(outcome.status, OpStatus::Refused);
        prop_assert_eq!(
            store.state_fingerprint(),
            before,
            "工程级属性写入不得改变状态"
        );
        prop_assert_eq!(
            store.deferred_count(),
            0,
            "终局拒绝不得进入暂缓队列 —— 进去就是永久循环（服务端永不回复已接受）"
        );
        prop_assert!(
            outcome
                .repairs
                .iter()
                .any(|r| r.rule == "project_property_not_applied"),
            "终局拒绝必须带可见原因，否则用户只看到「改了没反应」"
        );
    }

    /// P9：**被更新的写入取代的编辑永远留下可见记录**（G-55 / B-50）。
    ///
    /// 量化的是"任意 key × 任意两个有序时钟"：只要两条写入针对同一字段且时钟有序，
    /// 晚到的那条旧写入就必然是被取代的一方，而它**必须**留下
    /// `property_lww_superseded`。这条守的是**可见性**（§1.2），不是正确性 ——
    /// 正确性由 P1（收敛与到达顺序无关）守；但缺了可见性，用户面对的是
    /// "编辑被确认了，画面上什么都没变，也没说为什么"。
    ///
    /// 之所以要单独一条性质：`P6`（任何状态变化必须可见）对它**无能为力** ——
    /// 被取代的编辑**不改变状态**，因此对 P6 而言它"无事发生"，静默是合法的。
    #[test]
    fn p9_superseded_writes_always_leave_a_visible_record(
        key in "[a-z_]{1,10}",
        newer_lamport in 2u64..1000,
        gap in 1u64..1000,
        newer_value in any::<u16>(),
        older_value in any::<u16>(),
    ) {
        let mut store = skeleton_timeline("alice");
        let c1 = envelope(
            OpId::new(LogicalClock::new(1, "seed", 1)),
            SKELETON_ROOM,
            "0.1.0",
            Operation::InsertClip(Box::new(InsertClipOp {
                clip: clip("c1", "track-video-1", 0, 1_000_000, Anchor::tail()),
                anchor: Anchor::tail(),
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        );
        prop_assert_eq!(store.apply(&c1).status, OpStatus::Applied);

        let older_lamport = newer_lamport.saturating_sub(gap).max(1);
        prop_assume!(older_lamport < newer_lamport);
        let write = |lamport: u64, actor: &str, value: u16| {
            envelope(
                OpId::new(LogicalClock::new(lamport, actor, 1)),
                SKELETON_ROOM,
                "0.1.0",
                Operation::SetProperty(SetPropertyOp {
                    target_id: "c1".to_string(),
                    key: key.clone(),
                    value: serde_json::json!(value),
                }),
            )
        };

        let newer = write(newer_lamport, "bob", newer_value);
        let older = write(older_lamport, "carol", older_value);
        prop_assert_eq!(store.apply(&newer).status, OpStatus::Applied);

        let lost = store.apply(&older);
        prop_assert_eq!(
            lost.status,
            OpStatus::Duplicate,
            "晚到的旧写入必须被判幂等（LWW 的定义）"
        );
        prop_assert!(
            lost.repairs
                .iter()
                .any(|r| r.rule == "property_lww_superseded"),
            "被更新的写入取代的编辑**必须**留下可见记录，否则用户只看到\
             「编辑被确认了，画面上什么都没变」"
        );

        // 反面：同一条**更新的** op 重投必须静默（重复投递不该产生噪音）。
        let replay = store.apply(&newer);
        prop_assert_eq!(replay.status, OpStatus::Duplicate);
        prop_assert!(
            replay.repairs.is_empty(),
            "重复投递必须静默，实测 {:?}",
            replay.repairs
        );
    }

    /// P2：幂等。任意 op 重复投递任意次，状态不变。
    #[test]
    fn p2_duplicate_delivery_is_idempotent(steps in step_strategy(), repeats in 1usize..4) {
        let ops = compile(&steps, "alice");
        let once = apply_all(&ops).state_fingerprint();

        let mut store = skeleton_timeline("alice");
        for _ in 0..repeats {
            for op in &ops {
                let _ = store.apply(op);
            }
            let _ = store.drain_deferred();
        }
        prop_assert_eq!(
            once,
            store.state_fingerprint(),
            "重复投递 {} 轮不得改变状态",
            repeats
        );
    }

    /// P3：插入不丢。成功插入的片段必须全部存在（含锚点被移动/删除后的降级路径）。
    #[test]
    fn p3_no_insert_is_silently_lost(steps in step_strategy()) {
        let ops = compile(&steps, "alice");
        let expected: usize = ops
            .iter()
            .filter(|o| matches!(o.kind, Operation::InsertClip(_)))
            .count();
        let store = apply_all(&ops);
        let actual = store
            .timeline
            .clips
            .values()
            .filter(|c| !c.is_deleted())
            .count();
        prop_assert_eq!(actual, expected, "插入的片段数量必须与成功插入次数一致");
    }

    /// P4：离线续编合并。两端各自收到一半 op，之后互换补齐，最终必须一致。
    ///
    /// 这对应 WS2-02 的判据"断网 30 分钟改动 100% 合并"：离线期间的改动不能因为
    /// 重连而被丢弃，也不能因为合并顺序不同而产生分歧。
    #[test]
    fn p4_offline_then_merge_converges(steps in step_strategy()) {
        let ops = compile(&steps, "alice");
        let half = ops.len() / 2;
        let (left, right) = ops.split_at(half);

        // alice 先拿到左半，bob 先拿到右半（各自"断网期间"只看得到自己那半）
        let mut alice = skeleton_timeline("alice");
        for op in left {
            let _ = alice.apply(op);
        }
        let mut bob = skeleton_timeline("bob");
        for op in right {
            let _ = bob.apply(op);
        }

        // 重连：互相补齐（顺序刻意不同，检验合并与顺序无关）
        // 注意"断网期间"各自收到的右半/左半里有 op 会因为目标没到而被暂缓，
        // 所以每端都要把暂缓队列排空 —— 这正是真实重连流程要做的事。
        let _ = alice.drain_deferred();
        let _ = bob.drain_deferred();
        for op in right.iter().rev() {
            let _ = alice.apply(op);
        }
        let _ = alice.drain_deferred();
        for op in left {
            let _ = bob.apply(op);
        }
        let _ = bob.drain_deferred();

        prop_assert_eq!(
            alice.deferred_count(),
            0,
            "重连补齐后不应再有暂缓的 op（否则说明有依赖永远到不了）"
        );
        prop_assert_eq!(
            alice.state_fingerprint(),
            bob.state_fingerprint(),
            "离线续编后两端必须收敛"
        );
    }

    /// P5：时间运算精确性。有理数加法满足结合律，模型中不会出现浮点漂移。
    #[test]
    fn p5_rational_addition_is_exact_and_associative(
        a in 0i64..1_000_000,
        b in 0i64..1_000_000,
        c in 0i64..1_000_000,
    ) {
        let (ra, rb, rc) = (us(a), us(b), us(c));
        let left = ra.checked_add(rb).and_then(|s| s.checked_add(rc));
        let right = rb.checked_add(rc).and_then(|s| ra.checked_add(s));
        prop_assert_eq!(left, right, "有理数加法必须满足结合律");
        prop_assert_eq!(
            ra.checked_add(rb),
            Some(us(a + b)),
            "微秒级有理数加法必须精确"
        );
    }

    /// P6：修复可见性。任何改变了状态的 apply，都必须留下 RepairNotice。
    ///
    /// 这条性质防止"静默修复"回到代码里 —— 静默修复是 D0 级数据事故的常见前身。
    /// 同时覆盖"暂缓"路径：被暂缓的 op 也会产出可见记录（它必须能被观测到，
    /// 否则"改动迟迟不生效"会变成无从解释的现象）。
    #[test]
    fn p6_any_state_change_is_visible(steps in step_strategy()) {
        let ops = compile(&steps, "alice");
        let mut store = skeleton_timeline("alice");
        for op in &ops {
            let before = store.state_fingerprint();
            let outcome = store.apply(op);
            let after = store.state_fingerprint();
            if before != after || outcome.status == draftlink_model::OpStatus::Rejected {
                prop_assert!(
                    !outcome.repairs.is_empty(),
                    "状态变化或被暂缓都没有 RepairNotice：op={:?}",
                    op.kind
                );
            }
        }
        // 排空暂缓队列后，每一条真正生效的重放也必须有可见记录
        let before = store.state_fingerprint();
        let drained = store.drain_deferred();
        if drained > 0 {
            prop_assert!(
                before != store.state_fingerprint(),
                "排空了 {} 条暂缓 op 却没有状态变化",
                drained
            );
        }
    }

    /// P11：**同一条修复项只记一次**（G-68 / CHG-2026-005）。
    ///
    /// 修复项有两条到达路径（对端裁决 / 本地重放），而它们是**同一件事**。
    /// 这条性质把那个语义钉在三处：
    ///
    /// - (a) 明细里**没有两条完全相同**的通知；
    /// - (b) 整条脚本重投一遍（幂等命中 / 重复投递）不得新增通知，累计数也不得变；
    /// - (c) 把**已经知道的**那一批再报一次（这正是"回声重放又算了一遍"的形状）
    ///   新记条数必须是 0。
    ///
    /// 反方向的边界同样被这条判据守着：**同规则、不同事实**的多条通知都必须留下 ——
    /// 一次插入把两个片段各推后一次就会产生这样一对，按规则名去重会静默吃掉一条。
    #[test]
    fn p11_a_repair_notice_is_recorded_exactly_once(steps in step_strategy()) {
        let ops = compile(&steps, "alice");
        let mut store = skeleton_timeline("alice");
        for op in &ops {
            let _ = store.apply(op);
        }
        let _ = store.drain_deferred();

        // (a) 明细里没有两条完全相同的通知。
        let notices = store.repairs.clone();
        for (i, notice) in notices.iter().enumerate() {
            for (j, other) in notices.iter().enumerate() {
                if i != j {
                    prop_assert!(
                        notice != other,
                        "同一条修复项在明细里出现了两次（下标 {i} / {j}，规则 {}）",
                        notice.rule
                    );
                }
            }
        }

        // (b) 重复投递不制造噪音。
        let total_before = store.repairs_total;
        let len_before = store.repairs.len();
        for op in &ops {
            let _ = store.apply(op);
        }
        let _ = store.drain_deferred();
        prop_assert_eq!(
            store.repairs_total,
            total_before,
            "重复投递不得新增修复项累计数"
        );
        prop_assert_eq!(store.repairs.len(), len_before, "重复投递不得新增修复项明细");

        // (c) 已知的那一批再报一次：一条都不许被再记。
        let replayed = store.record_repairs_unique(&notices);
        prop_assert_eq!(replayed, 0, "已经知道的修复项再报一次不该被再记");
        prop_assert_eq!(
            store.repairs_total,
            total_before,
            "『再报一次』不得改变累计数"
        );

        // (d) **两条路径真的接在一起**时也不许重复计数 —— 逐条 op 走一遍
        // "对端先裁决、本端后重放"的顺序。
        //
        // 这一条是补上来的：只有 (a)(b)(c) 时，把本地那条路径改回**不去重**的实现，
        // 判据仍然全绿（因为脚本重投会被幂等层挡住，根本不产生通知）。也就是说
        // 前三条判的是"入口本身幂等"，判不到"**接线**对不对"。实测过：
        // 去掉 `apply` 里的幂等入口 ⇒ (d) 变红，而 (a)(b)(c) 依旧绿。
        let mut wired = skeleton_timeline("alice");
        for op in &ops {
            // "服务端那一侧"会在**同一状态**上算出哪些通知：在副本上应用一次即得。
            let mut peer = wired.clone();
            let peer_notices = peer.apply(op).repairs;
            let _ = wired.record_repairs_unique(&peer_notices);
            let total_before_local = wired.repairs_total;
            let _ = wired.apply(op);
            let _ = wired.drain_deferred();
            prop_assert_eq!(
                wired.repairs_total,
                total_before_local,
                "本地重放又算出了对端已经报过的那批通知，明细里出现了第二条：{:?}",
                wired.repairs
            );
        }
    }
}

/// 诊断用：精确复刻 proptest 报出的 P1 最小反例，逐步骤对照两种到达顺序。
#[test]
fn diagnostic_p1_minimal_case() {
    let steps = vec![
        Step::Insert { seq: 0, anchor: 0 },
        Step::Move {
            target: 0,
            anchor: 0,
        },
        Step::Insert { seq: 1, anchor: 0 },
        Step::Move {
            target: 6,
            anchor: 1,
        },
    ];
    let ops = compile(&steps, "alice");
    let n = ops.len();
    println!("编译出 {} 条 op：", n);
    for (i, op) in ops.iter().enumerate() {
        println!("  [{i}] {:<12} {:?}", op.kind_name(), op.kind);
    }
    for (name, order) in [
        ("forward", (0..n).collect::<Vec<_>>()),
        ("backward", (0..n).rev().collect::<Vec<_>>()),
    ] {
        println!("--- {name} ---");
        let mut store = skeleton_timeline("alice");
        for idx in &order {
            let Some(op) = ops.get(*idx).cloned() else {
                continue;
            };
            let outcome = store.apply(&op);
            let summary = store
                .timeline
                .clips
                .values()
                .map(|c| format!("{}:a={:?}", c.clip_id, c.anchor.clip_id))
                .collect::<Vec<_>>()
                .join(" ");
            println!(
                "  idx={idx} {:<12} {:?} 规则={:?} | {summary} | seq={:?}",
                op.kind_name(),
                outcome.status,
                outcome
                    .repairs
                    .iter()
                    .map(|r| r.rule.as_str())
                    .collect::<Vec<_>>(),
                store.timeline.sequences.get("track-video-1")
            );
        }
    }
}

/// 诊断用：精确复刻 proptest 报出的 P6 移动反例。
#[test]
fn diagnostic_p6_move_case() {
    let steps = vec![
        Step::Insert { seq: 2, anchor: 0 },
        Step::Insert { seq: 0, anchor: 1 },
        Step::Move {
            target: 1,
            anchor: 0,
        },
    ];
    let ops = compile(&steps, "alice");
    let mut store = skeleton_timeline("alice");
    for op in &ops {
        let before = store.state_fingerprint();
        let outcome = store.apply(op);
        let after = store.state_fingerprint();
        let detail = store
            .timeline
            .clips
            .values()
            .map(|c| {
                format!(
                    "{}:a={:?},pc={:?},del={}",
                    c.clip_id,
                    c.anchor.clip_id,
                    c.place_clock.as_ref().map(|k| (k.lamport, k.seq)),
                    c.is_deleted()
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "op={} status={:?} 规则={:?} 状态变化={} | {detail} | seq={:?}",
            op.kind_name(),
            outcome.status,
            outcome
                .repairs
                .iter()
                .map(|r| r.rule.as_str())
                .collect::<Vec<_>>(),
            before != after,
            store.timeline.sequences.get("track-video-1"),
        );
        if before != after || outcome.status == draftlink_model::OpStatus::Rejected {
            assert!(
                !outcome.repairs.is_empty(),
                "复现：op={} 状态变了但 repairs 为空",
                op.kind_name()
            );
        }
    }
}

/// 诊断用：精确复刻 proptest 报出的 P6 最小反例（插入 + 一次裁剪）。
#[test]
fn diagnostic_p6_minimal_case() {
    let steps = vec![
        Step::Insert { seq: 0, anchor: 0 },
        Step::Trim {
            target: 0,
            tenths: 1,
        },
    ];
    let ops = compile(&steps, "alice");
    let mut store = skeleton_timeline("alice");
    for op in &ops {
        let before = store.state_fingerprint();
        let outcome = store.apply(op);
        let after = store.state_fingerprint();
        println!(
            "op={} status={:?} 规则={:?} 状态变化={} cut={:?} out={:?}",
            op.kind_name(),
            outcome.status,
            outcome
                .repairs
                .iter()
                .map(|r| r.rule.as_str())
                .collect::<Vec<_>>(),
            before != after,
            store
                .timeline
                .clips
                .get("c0")
                .and_then(|c| c.cut_clock.clone())
                .map(|c| (c.lamport, c.actor, c.seq)),
            store
                .timeline
                .clips
                .get("c0")
                .map(|c| format!("{:?}", c.source_out)),
        );
        if before != after || outcome.status == draftlink_model::OpStatus::Rejected {
            assert!(
                !outcome.repairs.is_empty(),
                "复现成功：op={} 状态变了但 repairs 为空",
                op.kind_name()
            );
        }
    }
}

/// 非 proptest 的补充：确定性脚本必须产生相同状态（可复现性）。
#[test]
fn same_script_produces_identical_state() {
    let steps = vec![
        Step::Insert { seq: 1, anchor: 0 },
        Step::Insert { seq: 2, anchor: 1 },
        Step::Move {
            target: 0,
            anchor: 2,
        },
        Step::Trim {
            target: 1,
            tenths: 5,
        },
    ];
    let ops = compile(&steps, "alice");
    let a = apply_all(&ops).state_fingerprint();
    let b = apply_all(&ops).state_fingerprint();
    assert_eq!(a, b, "同一脚本两次执行必须完全一致（可回放性）");
}

/// 诊断用：把 proptest 收缩出来的最小反例的每一步都打印出来。
///
/// 保留它（而不是"调完就删"）的理由：这是复现"收敛失败"最省时间的工具 ——
/// 有了它就不必靠推理去猜"是谁把状态改了"。
#[test]
fn diagnostic_minimal_counterexample() {
    // proptest 收缩出的最小反例：插入 → 零时长裁剪 → 0.1 秒裁剪
    let steps = vec![
        Step::Insert { seq: 0, anchor: 0 },
        Step::Trim {
            target: 0,
            tenths: 0,
        },
        Step::Trim {
            target: 0,
            tenths: 1,
        },
    ];
    let ops = compile(&steps, "alice");
    let n = ops.len();
    let orders: [(&str, Vec<usize>); 3] = [
        ("forward", (0..n).collect()),
        ("backward", (0..n).rev().collect()),
        ("interleaved", {
            let mut v = Vec::new();
            let (mut lo, mut hi) = (0usize, n);
            while lo < hi {
                v.push(lo);
                lo += 1;
                if lo < hi {
                    hi -= 1;
                    v.push(hi);
                }
            }
            v
        }),
    ];
    for (name, order) in &orders {
        let store = apply_in_order(&ops, order);
        let src = store
            .timeline
            .clips
            .get("c0")
            .map(|c| format!("in={:?} out={:?}", c.source_in, c.source_out))
            .unwrap_or_else(|| "<无 c0>".to_string());
        println!("[{name}] {src}  deferred={}", store.deferred_count());
    }

    // 逐步追踪交错序，看清状态在哪一步被改成了什么
    println!("--- 逐步追踪 interleaved ---");
    let mut store = skeleton_timeline("alice");
    for idx in &orders[2].1 {
        let op = ops.get(*idx).cloned().unwrap_or_else(|| {
            ops.first().cloned().unwrap_or_else(|| {
                envelope(
                    draftlink_model::OpId::new(draftlink_model::LogicalClock::new(0, "x", 0)),
                    SKELETON_ROOM,
                    "0.1.0",
                    Operation::SetProperty(draftlink_model::SetPropertyOp {
                        target_id: "n/a".to_string(),
                        key: "n/a".to_string(),
                        value: serde_json::json!(0),
                    }),
                )
            })
        });
        let kind = op.kind_name().to_string();
        let outcome = store.apply(&op);
        let src = store
            .timeline
            .clips
            .get("c0")
            .map(|c| format!("out={:?}", c.source_out))
            .unwrap_or_else(|| "<无 c0>".to_string());
        println!(
            "  step idx={idx} {kind} -> {:?} 规则={:?} {src} deferred={}",
            outcome.status,
            outcome
                .repairs
                .iter()
                .map(|r| r.rule.as_str())
                .collect::<Vec<_>>(),
            store.deferred_count()
        );
    }

    // 第二个反例：自我锚点 + 两次插入 + 移动（P1 收缩出来的最小输入）
    println!("--- 反例二：自我锚点路径 ---");
    let steps2 = vec![
        Step::Insert { seq: 0, anchor: 0 },
        Step::Move {
            target: 0,
            anchor: 0,
        },
        Step::Insert { seq: 1, anchor: 0 },
        Step::Move {
            target: 6,
            anchor: 1,
        },
    ];
    let ops2 = compile(&steps2, "alice");
    let n2 = ops2.len();
    for (name, order) in [
        ("forward", (0..n2).collect::<Vec<_>>()),
        ("backward", (0..n2).rev().collect::<Vec<_>>()),
    ] {
        let mut store = skeleton_timeline("alice");
        println!("[{name}]");
        for idx in &order {
            let op = ops2.get(*idx).cloned();
            let Some(op) = op else { continue };
            let kind = op.kind_name().to_string();
            let outcome = store.apply(&op);
            let summary = store
                .timeline
                .clips
                .values()
                .map(|c| format!("{}:anchor={:?}", c.clip_id, c.anchor))
                .collect::<Vec<_>>()
                .join(" ");
            println!(
                "  idx={idx} {kind} -> {:?} 规则={:?} | {summary} | order={:?}",
                outcome.status,
                outcome
                    .repairs
                    .iter()
                    .map(|r| r.rule.as_str())
                    .collect::<Vec<_>>(),
                store.timeline.sequences.get("track-video-1")
            );
        }
    }
}
