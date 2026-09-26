//! **到达顺序压力的最小复现场**（B-52）。
//!
//! # 这个文件为什么存在
//!
//! L5 的小时长跑在第 5 段判出：**回收重载之后，一个全新副本从盘上审计流重建出的状态
//! 与在职者不同**（`networked_long_run.rs:706`）。把两份指纹逐行 diff 得到的形状是：
//! 观察者少 338 行、共同片段的 **`start` 值不同**（例 `clip-alice-1001`：`273000000/1`
//! vs `145000000/1`）、墓碑记名也不同。
//!
//! 而"在职者"与"观察者"的唯一区别是**应用顺序**：在职者按**网络到达顺序**逐条吃 op，
//! 观察者按**审计流顺序**一次性重放。因此这条缺口的本质是：
//!
//! > **同一 op 集合，不同到达顺序 ⇒ 不同终态**（"收敛"这条前提在规模上不成立）。
//!
//! 而这个文件把它**从"跑 32 分钟才可能撞上"变成"跑几十毫秒必然能判"** —— 判据必须在
//! 门禁里能跑，否则它只会被当成偶发。
//!
//! # 判据设计
//!
//! 用一个**确定性**生成器造一条长编辑流（插入 / 移到同一时间型轨道并给显式 `start` /
//! 裁剪 / 删除），然后以两种顺序喂给两个副本：
//!
//! - 副本 A：**生成顺序**（= 服务端审计顺序）；
//! - 副本 B：**分批反转**（每 9 条一批，批内倒序）—— 模拟"网络到达顺序 ≠ 审计顺序"，
//!   且保持"同一 actor 内部不倒序"（因果不许颠倒，那是另一个更强的约束）。
//!
//! 断言两份指纹**逐字节相同**。不等即复现。

use draftlink_model::{
    envelope, skeleton_timeline, Anchor, Clip, DeleteClipOp, DeletePolicy, InsertClipOp,
    LogicalClock, MoveClipOp, Op, OpId, Operation, Rational, TimelineStore, TrimClipOp,
};

/// 确定性伪随机（SplitMix64 的简化版：这里只要可复现，不要统计性质）。
struct Rng(u64);

impl Rng {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            0
        } else {
            self.next() % bound
        }
    }
}

const ACTORS: [&str; 3] = ["alice", "bob", "carol"];

fn clip(id: &str, track: &str, out_us: i64) -> Clip {
    Clip {
        clip_id: id.to_string(),
        track_id: track.to_string(),
        asset_id: format!("draftlink-asset-v1:sha256:{id}"),
        source_in: Rational::ZERO,
        source_out: Rational::micros(out_us),
        anchor: Anchor::tail(),
        order_clock: None,
        cut_clock: None,
        place_clock: None,
        start: Rational::ZERO,
        properties: Vec::new(),
        tombstone: None,
    }
}

/// 造一条长编辑流（**确定性**：同 seed 同序列）。
///
/// 关键成分：时间型轨道上的**重叠**（插入/移动都会触发推后修复 —— 那正是两份指纹里
/// `start` 不同的地方），以及删除（墓碑记名不同 —— B-45 那一族的决胜）。
fn edit_stream(seed: u64, steps: u64) -> Vec<Op> {
    let mut rng = Rng::new(seed);
    let mut ops: Vec<Op> = Vec::new();
    let mut live: Vec<String> = Vec::new();
    let mut lamport = 0_u64;

    for step in 0..steps {
        lamport = lamport.saturating_add(1);
        let actor = ACTORS
            .get(usize::try_from(rng.below(3)).unwrap_or(0))
            .copied()
            .unwrap_or("alice");
        let clock = LogicalClock::new(lamport, actor, lamport);
        let choice = rng.below(100);
        let kind = if live.is_empty() || choice < 35 {
            let id = format!("c{step}");
            live.push(id.clone());
            // 时间型轨道（`track-audio-1`）+ 2 秒出点 ⇒ 与既有片段重叠是常态。
            Operation::InsertClip(Box::new(InsertClipOp {
                clip: clip(&id, "track-audio-1", 2_000_000),
                anchor: Anchor::tail(),
                on_anchor_deleted: DeletePolicy::Recycle,
            }))
        } else if choice < 70 {
            let index =
                usize::try_from(rng.below(u64::try_from(live.len()).unwrap_or(1))).unwrap_or(0);
            let id = live.get(index).cloned().unwrap_or_default();
            Operation::MoveClip(Box::new(MoveClipOp {
                clip_id: id,
                to_track_id: "track-audio-1".to_string(),
                to_anchor: Anchor::tail(),
                // 显式 `start`：与别的片段重叠 ⇒ 推后修复真的会发生。
                to_start: Rational::micros(
                    i64::try_from(rng.below(12))
                        .unwrap_or(0)
                        .saturating_mul(1_000_000),
                ),
                keep_linkage: true,
            }))
        } else if choice < 90 {
            let index =
                usize::try_from(rng.below(u64::try_from(live.len()).unwrap_or(1))).unwrap_or(0);
            let id = live.get(index).cloned().unwrap_or_default();
            Operation::TrimClip(TrimClipOp {
                clip_id: id,
                new_source_in: Rational::ZERO,
                new_source_out: Rational::micros(1_500_000),
                ripple: false,
            })
        } else {
            let index =
                usize::try_from(rng.below(u64::try_from(live.len()).unwrap_or(1))).unwrap_or(0);
            let id = live.get(index).cloned().unwrap_or_default();
            live.retain(|candidate| candidate != &id);
            Operation::DeleteClip(DeleteClipOp {
                clip_id: id,
                policy: DeletePolicy::Recycle,
                recycle_window_ms: 5_000,
            })
        };
        ops.push(envelope(OpId::new(clock), "room-reorder", "0.1.0", kind));
    }
    ops
}

fn replay_in_order(ops: &[Op]) -> TimelineStore {
    let mut store = skeleton_timeline("alice");
    for op in ops {
        let _ = store.apply(op);
    }
    store
}

/// 分批反转地重放（每 `batch` 条一批，批内倒序）。
fn replay_batched(ops: &[Op], batch: usize) -> TimelineStore {
    let mut store = skeleton_timeline("alice");
    let mut start = 0_usize;
    while start < ops.len() {
        let end = start.saturating_add(batch).min(ops.len());
        for op in ops.get(start..end).unwrap_or(&[]).iter().rev() {
            let _ = store.apply(op);
        }
        start = end;
    }
    store
}

/// **同一 op 集合在不同到达顺序下必须同终态**（B-52 的最小复现场）。
///
/// 若这条判据红了，它就是 B-52 的可判定形态 —— 修内核，而不是"再跑一次长跑看看"。
///
/// # 它已经不是"被跳过的判据"，而是门禁判据（第 39 轮摘掉了 `#[ignore]`）
///
/// 修法是"意图与位置分开 + 布局是全局纯函数"（见 `apply.rs` 的 `pack_timed_track` /
/// `pack_all_timed`）。摘掉 `#[ignore]` 之前实测过：按旧实现它**必红**（0.9 秒内
/// 打出 207 行 `start` 差异），按新实现它**必绿**。这个 `#[ignore]` 的历史写在这里
/// 是为了留下一条纪律："判据不许为了让门禁变绿而削弱，但也不许把主干留红 ——
/// 已知红的判据要么挂在 `#[ignore]` 并登记缺口、要么当场修掉。"
#[test]
fn a_long_edit_stream_converges_under_reordering() {
    // 三个种子 × 两种批大小：单点通过可能只是运气，属性要在一族流上成立。
    for seed in [0x5EED_1234_u64, 0x0000_0001, 0x00C0_FFEE] {
        for batch in [9_usize, 3] {
            let ops = edit_stream(seed, 600);
            assert!(ops.len() >= 600, "生成器应当造出足够长的流");
            converge_for(ops, seed, batch);
        }
    }
}

fn converge_for(ops: Vec<Op>, seed: u64, batch: usize) {
    let ordered = replay_in_order(&ops);
    let ordered_again = replay_in_order(&ops);
    assert_eq!(
        ordered.state_fingerprint(),
        ordered_again.state_fingerprint(),
        "同一条流重放两次必须逐字节相同（否则生成器或内核本身就不确定）"
    );

    let batched = replay_batched(&ops, batch);
    let expected = ordered.state_fingerprint();
    let actual = batched.state_fingerprint();
    if expected != actual {
        // **把差异打出来**：这条判据的价值全在"能指出差在哪"（否则修的人还要自己造工具）。
        // 指纹按片段 id 排序（`BTreeMap`），因此按下标对齐比较是有意义的。
        let a: Vec<&str> = expected.lines().collect();
        let b: Vec<&str> = actual.lines().collect();
        eprintln!(
            "[B-52] seed={seed:#x} batch={batch}：顺序版 {} 行 / 分批版 {} 行",
            a.len(),
            b.len()
        );
        let mut shown = 0_usize;
        for index in 0..a.len().max(b.len()) {
            let left = a.get(index).copied().unwrap_or("<缺行>");
            let right = b.get(index).copied().unwrap_or("<缺行>");
            if left != right {
                eprintln!("[B-52] 行 {index}\n   顺序: {left}\n   分批: {right}");
                shown = shown.saturating_add(1);
                if shown >= 6 {
                    break;
                }
            }
        }
    }
    assert_eq!(
        actual, expected,
        "同一 op 集合以不同到达顺序应用后必须同终态（这正是 B-52：在职者按网络到达顺序、\
         观察者按审计顺序重放，结果落到了不同状态）"
    );
}
