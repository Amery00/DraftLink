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
//! - P12 播放计划 == **独立的暴力扫描口径**（任意时间线 × 任意时刻，含重叠）
//! - P13 逐帧扫过整条时间线：**会计等式**成立（层在哪几帧可见，逐帧数出来必须对上）
//! - P14 预取**不漏**：视野内将要开始的层一个都不能少（漏了就会卡一下）
//! - P15 两个副本（不同到达顺序）在同一时刻的播放计划**逐字段相同**（渲染侧没有第二种真相）

use draftlink_model::{
    envelope, skeleton_timeline, Anchor, Clip, DeleteClipOp, DeletePolicy, InsertClipOp,
    LogicalClock, MoveClipOp, Op, OpId, OpStatus, Operation, PlaybackIndex, Rational,
    SetPropertyOp, Timeline, TimelineStore, TrimClipOp, SKELETON_ROOM,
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
    /// 写入一条效果意图（CHG-2026-006）：id 与 kind 由整数决定，位置按 0.1 秒粒度
    SetIntent { id: u8, kind: u8, at_tenths: u8 },
    /// 删除一条效果意图（CHG-2026-006）
    RemoveIntent { id: u8 },
}

fn step_strategy() -> impl Strategy<Value = Vec<Step>> {
    let insert = (0u8..8, 0u8..8).prop_map(|(seq, anchor)| Step::Insert { seq, anchor });
    let mv = (0u8..8, 0u8..8).prop_map(|(target, anchor)| Step::Move { target, anchor });
    let trim = (0u8..8, 0u8..60).prop_map(|(target, tenths)| Step::Trim { target, tenths });
    let set_intent = (0u8..4, 0u8..4, 0u8..60).prop_map(|(id, kind, at_tenths)| Step::SetIntent {
        id,
        kind,
        at_tenths,
    });
    let remove_intent = (0u8..4).prop_map(|id| Step::RemoveIntent { id });
    prop::collection::vec(
        prop_oneof![insert, mv, trim, set_intent, remove_intent],
        1..12,
    )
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
            // 效果意图（CHG-2026-006）：写一条 / 删一条。
            // 它们进 P1/P2 的生成器之后，"任意到达顺序 → 同一指纹"与"重复投递无副作用"
            // 这两条核心属性就自动覆盖了新 op —— 这正是契约变更必须重跑**全量**属性的原因。
            // 注意：这里的绑定名**不能叫 `id`** —— 外层 `id` 是这一步的 `OpId`，
            // 遮蔽它会把 u8 传进 `envelope`（编译期就报错，但改名更清楚）。
            Step::SetIntent {
                id: intent,
                kind,
                at_tenths,
            } => {
                ops.push(envelope(
                    id,
                    SKELETON_ROOM,
                    "0.1.0",
                    Operation::SetEffectIntent(Box::new(draftlink_model::SetEffectIntentOp {
                        intent: draftlink_model::EffectIntent {
                            intent_id: format!("i{}", intent % 4),
                            // **开放集合**：这里刻意用两种以上的 kind（含不常见的），
                            // 因为"未知种类必须原样穿过"是这一次契约变更的核心纪律。
                            kind: match kind % 4 {
                                0 => "片头模板".to_string(),
                                1 => "卡点转场".to_string(),
                                2 => "贴纸跟随".to_string(),
                                _ => "某个未来的新种类".to_string(),
                            },
                            label: format!("第 {at_tenths} 个十分之一秒"),
                            at: us(i64::from(*at_tenths) * 100_000),
                            duration: if kind % 2 == 0 {
                                Rational::ZERO
                            } else {
                                us(500_000)
                            },
                            track_id: None,
                            last_write: None,
                        },
                    })),
                ));
            }
            Step::RemoveIntent { id: intent } => {
                ops.push(envelope(
                    id,
                    SKELETON_ROOM,
                    "0.1.0",
                    Operation::RemoveEffectIntent(draftlink_model::RemoveEffectIntentOp {
                        intent_id: format!("i{}", intent % 4),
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

/// 随机脚本 + **前面固定加一条插入**。
///
/// 为什么需要它：`timed_ops` 对"目标还不存在"的步骤会 `continue`（不产出 op），
/// 于是随机脚本有约 1/4 的概率**一条 op 都不产出**。旧写法用
/// `prop_assume!(!ops.is_empty())` 把这些输入丢掉 —— 而 proptest 的全局丢弃预算是
/// **固定 1024 次、不随例数增长**，于是 `PROPTEST_CASES=4096`（发布路径）必然
/// `Test aborted: Too many global rejects`（见 B-76）。
/// 加一条**插入**（kind 0 必然产出 op）之后，"脚本非空"是**构造**出来的：
/// 丢弃数为 0，而全部随机步骤一个都没少。
fn timed_ops_with_seed(steps: &[(u8, u8, u8)]) -> Vec<Op> {
    let mut all: Vec<(u8, u8, u8)> = vec![(0, 0, 0)];
    all.extend_from_slice(steps);
    timed_ops(&all)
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
        let ops = timed_ops_with_seed(&steps);
        // 非空由**构造**保证（见 `timed_ops_with_seed`），不再过滤输入：B-76。
        prop_assert!(!ops.is_empty(), "构造保证至少一条 op");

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
            // 取一个**还没被用过**的名字：先试生成器给的那个，撞名才往后挪一个位置。
            // 于是"前两个 actor 必然不同"是**构造**出来的（撞名时 `used` 里只有 1 个，
            // `NAMES` 有 3 个 ⇒ 挪一步必不同），不需要 `prop_assume!` 去过滤输入 ——
            // 过滤会吃掉 proptest **固定 1024 次、不随例数增长**的全局丢弃预算（见 B-76）。
            let mut slot = usize::from(*actor);
            let name_at = |index: usize| -> &'static str {
                NAMES.get(index % NAMES.len()).copied().unwrap_or("alice")
            };
            while used.contains(name_at(slot)) && used.len() < NAMES.len() {
                slot = slot.saturating_add(1);
            }
            let name = name_at(slot);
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
        // 至少两个不同的 actor 由**构造**保证（上面按下标错开取名）⇒ 这里不再过滤。
        prop_assert!(ops.len() >= 2, "构造保证至少两条并发删除");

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

        let older_lamport = newer_lamport - 1 - (gap % newer_lamport.saturating_sub(1).max(1));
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

    /// P12：播放计划 == **独立的暴力扫描口径**。
    ///
    /// # 这条性质的"独立"在哪
    ///
    /// 被测的是**索引**（按 `start` 排序 + 二分 + 前缀最大结束点 + 回走剪枝）：
    /// 它一旦把"什么时候可以停"算错，就会**静默漏层**。因此夹具另写一份
    /// **线性扫描**（按轨道、按 `sequences` 顺序累计/按 `start` 直接取，逐条判断半开区间），
    /// 并逐字段比较 `(轨道, 片段, 素材内时间)` —— 索引是"快"的那一份，扫描是"笨"的那一份，
    /// 两者必须说同一件事。
    #[test]
    fn p12_playback_plan_matches_a_brute_force_scan(
        steps in prop::collection::vec((0u8..4, 0u8..6, 0u8..12), 1..14),
        raw in prop::collection::vec((0u8..8, 0u8..6, 1u8..4), 0..8),
        probe in 0u16..40,
    ) {
        let ops = timed_ops_with_seed(&steps);
        // 非空由**构造**保证（见 `timed_ops_with_seed`），不再过滤输入：B-76。
        prop_assert!(!ops.is_empty(), "构造保证至少一条 op");
        let n = ops.len();
        let store = apply_in_order(&ops, &(0..n).collect::<Vec<usize>>());
        let index = PlaybackIndex::build(&store.timeline);

        // ① 脚本探针（250ms 的整数倍：落在脚本自己的边界档位上）。
        let at = us(i64::from(probe).saturating_mul(250_000));
        check_plan_agrees(&store.timeline, &index, at);
        // ② **主动喂边界**：把每个跨度自己的起点与终点也当探针。
        //
        // 这一步是证伪实验逼出来的（B-61）：在半开区间上把 `at < end` 写成 `at <= end`，
        // 原来的判据在门禁的 64 个用例下**全绿** —— 因为"某个跨度恰好结束在探针上、
        // 而更早的跨度还在继续"这个形状要等随机数碰上。判据不该靠运气：
        // **边界必须由判据自己喂进去**。
        for boundary in boundary_probes(&store.timeline) {
            check_plan_agrees(&store.timeline, &index, boundary);
        }

        // ③ **第二条输入路径：直接构造的重叠时间线**。
        //
        // 走 op 的路径产生不出重叠（`apply` 的重叠推后会把它们排开），因此上面那一段
        // 从未考过索引的"往回走剪枝"。而索引**不许**假设轨道内不重叠 —— 一旦有人
        // 直接构造（快照、导入、别的工具写出来的工程），静默漏层就是"播放少了一层"。
        let overlapped = overlapping_timeline(&raw);
        let index = PlaybackIndex::build(&overlapped);
        check_plan_agrees(&overlapped, &index, at);
        for boundary in boundary_probes(&overlapped) {
            check_plan_agrees(&overlapped, &index, boundary);
        }
    }

    /// P13：逐帧扫过整条时间线，**会计等式**必须成立。
    ///
    /// 等式两边独立算出来：左边是"每一帧有几个层"逐帧累加（走索引），
    /// 右边是"每个跨度在自己的区间内覆盖了几帧"逐跨度累加（直接由区间长度推）。
    /// 两边不相等就是**边界写错**（多一帧/少一帧），而那正是"播放看起来闪一下"的成因。
    #[test]
    fn p13_every_frame_of_a_sweep_is_accounted_for(
        steps in prop::collection::vec((0u8..4, 0u8..6, 0u8..12), 1..14),
    ) {
        let ops = timed_ops_with_seed(&steps);
        // 非空由**构造**保证（见 `timed_ops_with_seed`），不再过滤输入：B-76。
        prop_assert!(!ops.is_empty(), "构造保证至少一条 op");
        let n = ops.len();
        let store = apply_in_order(&ops, &(0..n).collect::<Vec<usize>>());
        let index = PlaybackIndex::build(&store.timeline);

        let rate = Rational::frames_per_second(30_000, 1001).unwrap_or(Rational::micros(33_367));
        let frame_duration = Rational::frame_duration(rate).unwrap_or(Rational::micros(1));
        let frames: i64 = 600; // 约 20 秒 @29.97fps，覆盖脚本能产生的范围
        let mut by_frames = 0usize;
        let mut previous: Option<draftlink_model::FramePlan> = None;
        let mut changed = 0usize;
        for frame in 0..frames {
            let at = frame_duration
                .checked_mul(Rational::micros(frame))
                .unwrap_or(Rational::ZERO);
            let plan = index.plan(at);
            prop_assert_eq!(&plan.layers, &index.plan(at).layers, "同一时刻必须同一计划");
            by_frames = by_frames.saturating_add(plan.len());
            if let Some(before) = previous.as_ref() {
                if !plan.delta_from(before).layer_set_unchanged {
                    changed = changed.saturating_add(1);
                }
            }
            previous = Some(plan);
        }

        // 右边：逐跨度数"它的半开区间覆盖了哪几帧"（完全由区间与帧长推出）。
        let mut by_spans = 0usize;
        for (_, clip_id, span_start, span_duration) in brute_force_spans(&store.timeline) {
            let Some(end) = span_start.checked_add(span_duration) else {
                continue;
            };
            for frame in 0..frames {
                let at = frame_duration
                    .checked_mul(Rational::micros(frame))
                    .unwrap_or(Rational::ZERO);
                if at >= span_start && at < end {
                    by_spans = by_spans.saturating_add(1);
                }
            }
            let _ = clip_id;
        }
        prop_assert_eq!(
            by_frames, by_spans,
            "逐帧累加与逐跨度累加必须相等（不等就是半开区间的边界算错）"
        );
        // 帧序列里"层集合变化"的次数不该超过"边界数"（起点 + 终点各算一次，按帧对齐放宽到 2×）。
        let boundary_upper = brute_force_spans(&store.timeline).len().saturating_mul(2);
        prop_assert!(
            changed <= boundary_upper,
            "层集合变化的帧数（{changed}）超过边界数的上界（{boundary_upper}）⇒ 出现了无谓的重画"
        );
    }

    /// P14：预取**不漏**（视野内将要开始的层一个都不能少）。
    ///
    /// "漏一个"的后果不是错误，而是**卡一下**：解码没有提前完成，那一帧来不及。
    /// 这类缺陷在短片段上永远看不出来，因此必须用属性把"任意视野"钉住。
    #[test]
    fn p14_prefetch_never_misses_a_layer_that_starts_within_the_horizon(
        steps in prop::collection::vec((0u8..4, 0u8..6, 0u8..12), 1..14),
        probe in 0u16..40,
        horizon_units in 0u8..12,
    ) {
        let ops = timed_ops_with_seed(&steps);
        // 非空由**构造**保证（见 `timed_ops_with_seed`），不再过滤输入：B-76。
        prop_assert!(!ops.is_empty(), "构造保证至少一条 op");
        let n = ops.len();
        let store = apply_in_order(&ops, &(0..n).collect::<Vec<usize>>());
        let index = PlaybackIndex::build(&store.timeline);

        let at = us(i64::from(probe).saturating_mul(250_000));
        let horizon = us(i64::from(horizon_units).saturating_mul(250_000));
        let until = at.checked_add(horizon);
        let plan = index.prefetch(at, horizon);

        // 期望值：把所有跨度扫一遍，取 `start ∈ (at, at + horizon]`。
        let mut expected: Vec<(String, String, Rational)> = Vec::new();
        for (track_id, clip_id, span_start, _duration) in brute_force_spans(&store.timeline) {
            if span_start > at {
                let within = match until {
                    Some(limit) => span_start <= limit,
                    None => true,
                };
                if within {
                    expected.push((track_id, clip_id, span_start));
                }
            }
        }
        expected.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.cmp(b)));
        let actual: Vec<(String, String, Rational)> = plan
            .items
            .iter()
            .map(|item| {
                (
                    item.id.track_id.clone(),
                    item.id.clip_id.clone(),
                    item.start,
                )
            })
            .collect();
        prop_assert_eq!(
            &actual,
            &expected,
            "at={} horizon={} 的预取清单与暴力扫描不一致",
            at.to_micros_floor(),
            horizon.to_micros_floor()
        );
        for item in &plan.items {
            prop_assert!(item.lead > Rational::ZERO, "预取项必须是**将来**才开始的层");
        }
    }

    /// P15：两个副本（不同到达顺序）在同一时刻的播放计划**逐字段相同**。
    ///
    /// 这条把"渲染"接回了收敛纪律：状态指纹相同还不够 —— 如果播放计划不同，
    /// 两个人看到的就是**不同的画面**（而这正是 B-52 那一类缺陷的用户可见形态）。
    #[test]
    fn p15_playback_plans_agree_across_arrival_orders(
        steps in prop::collection::vec((0u8..4, 0u8..6, 0u8..12), 1..14),
        probe in 0u16..40,
    ) {
        let ops = timed_ops_with_seed(&steps);
        // 非空由**构造**保证（见 `timed_ops_with_seed`），不再过滤输入：B-76。
        prop_assert!(!ops.is_empty(), "构造保证至少一条 op");
        let n = ops.len();
        let forward: Vec<usize> = (0..n).collect();
        let mut backward = forward.clone();
        backward.reverse();

        let a = PlaybackIndex::build(&apply_in_order(&ops, &forward).timeline);
        let b = PlaybackIndex::build(&apply_in_order(&ops, &backward).timeline);
        prop_assert_eq!(a.segment_count(), b.segment_count());
        prop_assert_eq!(a.end(), b.end(), "两端对『内容到哪结束』必须有同一答案");

        for step in 0..20i64 {
            let at = us(step.saturating_mul(i64::from(probe).saturating_add(1)).saturating_mul(200_000));
            let plan_a = a.plan(at);
            let plan_b = b.plan(at);
            prop_assert_eq!(
                &plan_a,
                &plan_b,
                "t={} 处两端计划不同 ⇒ 用户看到的画面不同",
                at.to_micros_floor()
            );
        }
    }
}

/// 直接构造一条**允许重叠**的时间型轨道（`(序号, 起点档, 时长档)`，档 = 250ms）。
///
/// 绕开 op 路径是刻意的：`apply` 的重叠推后不会让同一轨道上的片段重叠，因此
/// "重叠"这种输入只能从别处进来（快照 / 导入 / 别的工具写出来的工程）——
/// 而索引**不许**假设它不会发生。
fn overlapping_timeline(specs: &[(u8, u8, u8)]) -> Timeline {
    use draftlink_model::{Project, Track, TrackKind};
    let mut timeline = Timeline::empty(Project::empty("p-raw", "raw"));
    timeline.tracks.insert(
        0,
        Track {
            track_id: "t-raw".to_string(),
            kind: TrackKind::Timed,
            index: 0,
            locked: false,
            owner_hint: None,
        },
    );
    for (index, (_, start_units, duration_units)) in specs.iter().enumerate() {
        let clip_id = format!("r{index}");
        let start = us(i64::from(*start_units).saturating_mul(250_000));
        // 时长**恰好**是 250ms 的整数倍（不加零头）：这样跨度的**结束点会落在探针上**
        // （探针也是 250ms 的整数倍）——"恰好结束在探针那一刻"正是半开区间最容易写错、
        // 也最容易漏测的地方（B-61 就是被这条漏出来的）。
        let duration = us(i64::from(*duration_units).saturating_mul(250_000));
        let mut clip = clip(&clip_id, "t-raw", 0, 1_000_000, Anchor::tail());
        clip.source_in = us(100_000);
        clip.source_out = clip
            .source_in
            .checked_add(duration)
            .unwrap_or(clip.source_in);
        clip.start = start;
        timeline.clips.insert(clip_id, clip);
    }
    timeline
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        max_shrink_iters: 2000,
        ..ProptestConfig::default()
    })]

    /// P16：跟随策略**在容差内绝不纠正**，且**绝不信任迟到的旧观测**。
    ///
    /// 这两条是"共享看片不抖"的全部依据：
    /// ① 容差内的差异**故意不纠正**（纠正反而更抖）；
    /// ② presence 是搭车送达的 ⇒ 到达顺序 ≠ 产生顺序，一次乱序到达就能让跟随者往后跳。
    #[test]
    fn p16_follow_never_corrects_inside_tolerance_and_never_trusts_stale_frames(
        observations in prop::collection::vec((0u8..3, 0u64..4_000_000u64, 0u64..20u64), 1..30),
    ) {
        use draftlink_model::{
            ObserveOutcome, PlayheadAction, PlayheadObservation, SharedPlayhead,
        };
        let rate = Rational::frames_per_second(60, 1).unwrap_or(Rational::micros(16_667));
        let frame = draftlink_model::frame_duration(rate).unwrap_or(Rational::micros(1));
        let tolerance = frame
            .checked_mul(Rational::micros(SharedPlayhead::DEFAULT_TOLERANCE_FRAMES))
            .unwrap_or(Rational::ZERO);

        let mut follow = SharedPlayhead::new();
        follow.follow("bob");
        // 期望值**独立算一遍**：只有 bob 的、且逻辑时钟**严格递增**的那些观测才会被采纳。
        let mut expected_accepted = 0u64;
        let mut expected_stale = 0u64;
        let mut expected_foreign = 0u64;
        let mut running_lamport: Option<u64> = None;
        let mut latest_playhead = Rational::ZERO;
        for (actor_index, playhead, lamport) in &observations {
            let actor = match actor_index % 3 {
                0 => "bob",
                1 => "carol",
                _ => "alice",
            };
            let observation = PlayheadObservation {
                actor: actor.to_string(),
                playhead: us(i64::try_from(*playhead).unwrap_or(0)),
                at: LogicalClock::new(*lamport, "x", *lamport),
            };
            if actor != "bob" {
                expected_foreign += 1;
                prop_assert_eq!(follow.observe(observation), ObserveOutcome::NotFollowing);
                continue;
            }
            let accepted = running_lamport.is_none_or(|current| *lamport > current);
            let outcome = follow.observe(observation);
            if accepted {
                expected_accepted += 1;
                running_lamport = Some(*lamport);
                latest_playhead = us(i64::try_from(*playhead).unwrap_or(0));
                prop_assert_eq!(outcome, ObserveOutcome::Accepted);
            } else {
                expected_stale += 1;
                prop_assert_eq!(outcome, ObserveOutcome::RejectedStale, "迟到的旧观测必须被拒");
            }
        }
        let stats = follow.stats();
        prop_assert_eq!(stats.accepted, expected_accepted);
        prop_assert_eq!(stats.rejected_stale, expected_stale);
        prop_assert_eq!(
            stats.accepted + stats.rejected_stale + expected_foreign,
            observations.len() as u64,
            "每条观测都必须被归入三档之一"
        );
        // 最新位置必须就是"最后一条被采纳的观测"（一条都没采纳时没有最新位置）。
        if expected_accepted > 0 {
            prop_assert_eq!(follow.latest().map(|o| o.playhead), Some(latest_playhead));
        } else {
            prop_assert!(follow.latest().is_none(), "没有采纳过任何观测就不该有最新位置");
        }

        // 容差内（含边界）⇒ 一律 Hold，无论 local 落在哪一侧。
        if expected_accepted > 0 {
            for local in [
                latest_playhead.checked_sub(tolerance),
                Some(latest_playhead),
                latest_playhead.checked_add(tolerance),
            ]
            .into_iter()
            .flatten()
            {
                let action = follow.decide(local, rate);
                prop_assert!(
                    matches!(action, PlayheadAction::Hold { .. }),
                    "容差内绝不纠正：local={:?} action={action:?}",
                    local
                );
            }
        }
    }

    /// P17：**在途模糊带绝不纠正；超出上界最多纠正一次**（"共享看片不会一直跳"）。
    ///
    /// 这条判据的两种失败形态都是真的（见 B-65）：
    /// - "一超容差就跳" ⇒ 在 20fps 搭车通道下（在途 0~50 ms vs 容差 33 ms）**永久抖动**；
    /// - "先确认再跳" ⇒ 每来一条新观测就把确认清零 ⇒ **永远不纠正**（两人越看越远）。
    /// 正确口径：容差..200 ms 之间**故意不跳**（分不出在途与真漂移），超过 200 ms 立刻跳一次。
    #[test]
    fn p17_the_ambiguous_band_never_seeks_and_beyond_it_seeks_at_most_once(
        offset_frames in 0u32..40,
    ) {
        use draftlink_model::{PlayheadAction, PlayheadObservation, SharedPlayhead};
        let rate = Rational::frames_per_second(60, 1).unwrap_or(Rational::micros(16_667));
        let frame = draftlink_model::frame_duration(rate).unwrap_or(Rational::micros(1));
        let steps = 40i64;

        let mut follow = SharedPlayhead::new();
        follow.follow("bob");
        let offset = frame
            .checked_mul(Rational::micros(i64::from(offset_frames)))
            .unwrap_or(Rational::ZERO);
        let mut local = Rational::ZERO;
        let mut leader = offset;
        let mut seeks = 0u64;
        for step in 0..steps {
            // 两人都以 1 帧/步前进（谁也没暂停）。
            local = local.checked_add(frame).unwrap_or(local);
            leader = leader.checked_add(frame).unwrap_or(leader);
            let _ = follow.observe(PlayheadObservation {
                actor: "bob".to_string(),
                playhead: leader,
                at: LogicalClock::new(u64::try_from(step + 1).unwrap_or(1), "bob", 1),
            });
            if let PlayheadAction::Seek { to, .. } = follow.decide(local, rate) {
                seeks += 1;
                // 调用方执行跳转（跳到目标之后就与对方同步前进了）。
                local = to;
            }
        }
        let jump = frame
            .checked_mul(Rational::micros(SharedPlayhead::DEFAULT_JUMP_FRAMES))
            .unwrap_or(Rational::ZERO);
        if offset <= jump {
            prop_assert_eq!(
                seeks, 0,
                "在途模糊带 / 容差内**绝不纠正**（初始落后 {} 帧）",
                offset_frames
            );
        } else {
            prop_assert_eq!(
                seeks, 1,
                "超出上界只在第一次纠正一次（初始落后 {} 帧）",
                offset_frames
            );
        }
        // 纠正过之后必须在容差内；没纠正过的（模糊带）则保持原样（**故意不追**）。
        let latest = follow.latest().map(|o| o.playhead).unwrap_or(Rational::ZERO);
        let drift = latest.checked_sub(local).unwrap_or(Rational::ZERO);
        let magnitude = if drift < Rational::ZERO {
            Rational::ZERO.checked_sub(drift).unwrap_or(Rational::ZERO)
        } else {
            drift
        };
        let expected_max = if offset <= jump {
            offset
        } else {
            frame
                .checked_mul(Rational::micros(SharedPlayhead::DEFAULT_TOLERANCE_FRAMES))
                .unwrap_or(Rational::ZERO)
        };
        prop_assert!(
            magnitude <= expected_max,
            "跟完之后漂移 {:?} 必须 ≤ {:?}",
            magnitude,
            expected_max
        );
    }
}

/// 暴力扫描口径（P12/P13/P14 的**独立**期望值来源）。///
/// 刻意**不调用**被测的索引：位置按"时间型取 `clip.start`、序列型按 `sequences` 顺序累计"
/// 现算一遍（这正是 `derive_track` 的规则，但它在这里是**另一份**实现 —— 判据与实现不能共用
/// 同一个函数，否则就是拿实现证明实现）。
fn brute_force_spans(timeline: &Timeline) -> Vec<(String, String, Rational, Rational)> {
    let mut out: Vec<(String, String, Rational, Rational)> = Vec::new();
    for track in timeline.tracks.values() {
        let ordered: Vec<&Clip> = match track.kind {
            draftlink_model::TrackKind::Sequence => timeline
                .sequences
                .get(&track.track_id)
                .map(|ids| ids.iter().filter_map(|id| timeline.clips.get(id)).collect())
                .unwrap_or_default(),
            draftlink_model::TrackKind::Timed => {
                let mut clips: Vec<&Clip> = timeline
                    .clips
                    .values()
                    .filter(|clip| clip.track_id == track.track_id)
                    .collect();
                clips.sort_by(|a, b| {
                    a.start
                        .cmp(&b.start)
                        .then_with(|| a.clip_id.cmp(&b.clip_id))
                });
                clips
            }
        };
        let mut cursor = Rational::ZERO;
        for clip in ordered {
            if clip.is_deleted() {
                continue;
            }
            let duration = clip.duration().unwrap_or(Rational::ZERO);
            if duration.is_non_positive() {
                continue;
            }
            let start = match track.kind {
                draftlink_model::TrackKind::Sequence => cursor,
                draftlink_model::TrackKind::Timed => clip.start,
            };
            out.push((
                track.track_id.clone(),
                clip.clip_id.clone(),
                start,
                duration,
            ));
            let next = start.checked_add(duration).unwrap_or(cursor);
            cursor = match track.kind {
                draftlink_model::TrackKind::Sequence => next,
                draftlink_model::TrackKind::Timed => cursor.max(next),
            };
        }
    }
    out
}

/// 逐字段比较"索引算出来的计划"与"暴力扫描算出来的期望值"。
///
/// 抽成一个函数是为了让**同一份比较**能跑在多种探针上：脚本探针、主动喂进去的边界探针。
fn check_plan_agrees(timeline: &Timeline, index: &PlaybackIndex, at: Rational) {
    let actual: Vec<(String, String, Rational)> = index
        .plan(at)
        .layers
        .iter()
        .map(|layer| {
            (
                layer.id.track_id.clone(),
                layer.id.clip_id.clone(),
                layer.source_time,
            )
        })
        .collect();
    let expected = brute_force_layers(timeline, at);
    assert_eq!(
        actual,
        expected,
        "t={} 处索引与暴力扫描不一致（回走剪枝的停止条件、或半开区间的边界写错了？）",
        at.to_micros_floor()
    );
}

/// **边界探针**：把每个跨度自己的起点与终点都当探针。
///
/// 半开区间 `[start, end)` 的两种错法（把 `end` 算进去、或把 `start` 排出去）都只在
/// **恰好落在端点**时才显形。靠随机探针碰上它，等于让判据的强度取决于运气（B-61）。
fn boundary_probes(timeline: &Timeline) -> Vec<Rational> {
    let mut out: Vec<Rational> = Vec::new();
    for (_, _, start, duration) in brute_force_spans(timeline) {
        out.push(start);
        if let Some(end) = start.checked_add(duration) {
            out.push(end);
        }
        // 端点两侧各一微秒：既查"端点本身"，也查"紧邻端点"。
        if let Some(before) = start.checked_sub(Rational::micros(1)) {
            out.push(before);
        }
        if let Some(end) = start.checked_add(duration) {
            if let Some(after) = end.checked_add(Rational::micros(1)) {
                out.push(after);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 某一时刻的层清单（暴力口径）：`(轨道, 片段, 素材内时间)`，顺序与层序一致。
fn brute_force_layers(timeline: &Timeline, at: Rational) -> Vec<(String, String, Rational)> {
    let mut out = Vec::new();
    for (track_id, clip_id, start, duration) in brute_force_spans(timeline) {
        let Some(end) = start.checked_add(duration) else {
            continue;
        };
        if at < start || at >= end {
            continue;
        }
        let source_in = timeline
            .clips
            .get(&clip_id)
            .map(|clip| clip.source_in)
            .unwrap_or(Rational::ZERO);
        let source_time = at
            .checked_sub(start)
            .and_then(|offset| source_in.checked_add(offset))
            .unwrap_or(source_in);
        out.push((track_id, clip_id, source_time));
    }
    out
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
