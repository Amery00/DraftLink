//! op 应用与约束修复器。
//!
//! 这一层是"协同语义"真正落地的地方，所以它的每一条规则都必须满足：
//! **任意到达顺序 → 相同结果**。任何依赖 wall clock、依赖 HashMap 迭代顺序、
//! 依赖"谁是先到的"的写法都是 bug（即便它在单机测试里看起来对）。

use std::collections::{BTreeMap, BTreeSet};

use crate::operations::{
    DeleteClipOp, InsertClipOp, MoveClipOp, Op, Operation, RemoveCommentOp, RemoveEffectIntentOp,
    SetCommentOp, SetEffectIntentOp, SetPropertyOp, SetTrackOp, TrimClipOp, UndoOp,
};
use crate::time::{LogicalClock, OpId, Rational};
use crate::timeline::{OpStatus, RepairNotice, Timeline};
use crate::types::{
    Anchor, AnnotatedAnchor, Clip, DeletePolicy, PropertyOverride, ResolutionVia, Tombstone, Track,
    TrackKind,
};

/// 某个 actor 自己的操作栈（用于按人独立撤销，WS1-05）。
///
/// 撤销只允许回滚**本人**的操作，所以栈按 actor 分开存；这是"每人 50 次撤销、
/// 他人成果零损失"这条判据的结构性保证，而不是靠调用方自觉。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActorStack {
    /// 本人已生效、且未被撤销的操作，按 (lamport, seq) 升序。
    pub applied: Vec<OpId>,
    /// 已撤销、可重做的操作。
    pub undone: Vec<OpId>,
}

/// 操作历史：`OpId -> Op`，外加按人的撤销/重做栈。
///
/// **为什么必须有它**：撤销的语义是"应用逆操作"，而不是"回到某个快照"。
/// 快照回滚在多人场景下等于把别人的改动一起吞掉 —— 那是 D0 级数据事故。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    /// 全部已生效 op。
    pub ops: BTreeMap<OpId, Op>,
    /// 按 actor 的撤销栈。
    pub stacks: BTreeMap<String, ActorStack>,
}

impl History {
    /// 空历史。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn record(&mut self, op: &Op) {
        let actor = op.actor().to_string();
        let stack = self.stacks.entry(actor).or_default();
        stack.applied.push(op.id.clone());
        stack.undone.clear();
        self.ops.insert(op.id.clone(), op.clone());
    }

    /// 取某 actor 最近一条尚未被撤销的操作。
    #[must_use]
    pub fn latest_live_op(&self, actor: &str) -> Option<&Op> {
        let stack = self.stacks.get(actor)?;
        let id = stack.applied.last()?;
        self.ops.get(id)
    }

    fn mark_undone(&mut self, actor: &str, count: usize) -> Vec<OpId> {
        let Some(stack) = self.stacks.get_mut(actor) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for _ in 0..count {
            if let Some(id) = stack.applied.pop() {
                stack.undone.push(id.clone());
                out.push(id);
            } else {
                break;
            }
        }
        out
    }

    fn mark_redone(&mut self, actor: &str, count: usize) -> Vec<OpId> {
        let Some(stack) = self.stacks.get_mut(actor) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for _ in 0..count {
            if let Some(id) = stack.undone.pop() {
                stack.applied.push(id.clone());
                out.push(id);
            } else {
                break;
            }
        }
        out
    }
}

/// 应用一个 op 到时间线，并把所有修复记录写进 `repairs`。
///
/// 返回 `OpStatus::Rejected` 时，时间线必须**保持原样**（要么全生效，要么不变），
/// 否则重放会因"部分生效"而产生不可复现的状态。
pub fn apply_operation(
    timeline: &mut Timeline,
    op: &Op,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    let status = match &op.kind {
        Operation::MoveClip(o) => apply_move(timeline, op, o.as_ref(), repairs),
        Operation::InsertClip(o) => apply_insert(timeline, op, o.as_ref(), repairs),
        Operation::TrimClip(o) => apply_trim(timeline, op, o, repairs),
        Operation::DeleteClip(o) => apply_delete(timeline, op, o, repairs),
        Operation::SetProperty(o) => apply_set_property(timeline, op, o, repairs),
        Operation::SetTrack(o) => apply_set_track(timeline, op, o, repairs),
        Operation::SetEffectIntent(o) => apply_set_effect_intent(timeline, op, o.as_ref(), repairs),
        Operation::RemoveEffectIntent(o) => apply_remove_effect_intent(timeline, op, o, repairs),
        Operation::SetComment(o) => apply_set_comment(timeline, op, o.as_ref(), repairs),
        Operation::RemoveComment(o) => apply_remove_comment(timeline, op, o, repairs),
        Operation::Undo(_) => OpStatus::Rejected,
    };
    // **布局重算必须发生在每一次生效之后**（B-52）。
    //
    // 为什么是"在这里、对全部时间型轨道"，而不是"在改动了某轨的那条 op 里、只修那一轨"：
    // 布局的输入是**该轨上全部活片段的意图与时长**，任何一条 op 都可能改动其中任意一个
    // （插入/移动改意图、裁剪改时长、删除改活集合）。旧实现在三条路径里各调一次推后，
    // 于是"最后一次重算发生在哪条 op 上、当时看到的中间状态是什么"被固化进了 `start` ——
    // 而 `start` 是单调推后的，没有 op 再来触发就永远错下去。实测形态正是 B-52：
    // 同一 op 集合、不同到达顺序 ⇒ 两份都合法但不相同的布局。
    //
    // 这条调用点是**唯一**的：单一入口 + 全局重算 ⇒ 不存在"漏掉的触发点"。
    if status == OpStatus::Applied {
        pack_all_timed(timeline, op, repairs);
    }
    status
}

/// 与 [`apply_operation`] 相同，但同时维护 [`History`]（撤销/重做需要它）。
///
/// 纵切骨架与 SimClient 都应该走这个入口，避免出现"有的地方记历史、有的地方不记"
/// 的裂缝 —— 那会让撤销在离线重连后行为不一致。
pub fn apply_with_history(
    timeline: &mut Timeline,
    history: &mut History,
    op: &Op,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    if let Operation::Undo(undo) = &op.kind {
        return apply_undo(timeline, history, op, undo, repairs);
    }
    let status = apply_operation(timeline, op, repairs);
    if status == OpStatus::Applied {
        history.record(op);
    }
    status
}

// ---------------------------------------------------------------------------
// 单条 op 的应用
// ---------------------------------------------------------------------------

/// **被更新的写入取代**的可见记录（§1.2 / G-55 / B-50）。
///
/// # 为什么必须有它（这里有一条容易划错的线）
///
/// 同一字段的并发写入里，**败者的意图没有实现**（位置 / 时长 / 值最终都是别人的），
/// 但服务端**会**把它回复成"已接受" —— 否则客户端永远清不空待确认队列（B-44）。
/// 两者相加，用户看到的就是"我这次编辑被确认了，但画面上什么都没变"，
/// 而 §1.2 要求的是一句明确的"它被更新的写入覆盖了"。
///
/// # 它与"重复投递"**不是**一回事（旧实现正是把两者混成了一个静默默认）
///
/// 同一条 op 重投**根本走不到这里**：`TimelineStore::apply` 在进门处就用 `seen`
/// 把它判掉，并返回**空的** `Duplicate`（重复投递确实不该产生噪音）。
/// 因此"进了 `apply_*` 却判 `Duplicate`"必然意味着**另一条更新的写入**已经满足了
/// 同一件事 —— 那不是噪音，是一个被取代的编辑，必须可见。
///
/// 反过来说：**删除**的败者不需要这条记录 —— 它的意图（"把它删掉"）已经实现了，
/// 片段确实被删了。判据是"用户的意图是否达成"，不是"这条 op 是否生效"。
fn superseded_notice(
    op: &Op,
    rule: &str,
    target: &str,
    wanted: String,
    existing_clock: &LogicalClock,
) -> RepairNotice {
    RepairNotice::with_diff(
        op.id.clone(),
        rule,
        format!(
            "{target} 的这次编辑未生效：已有一条**更新的**写入（lamport={}）先把它定成了别的样子。\
             这次编辑没有丢，只是被更新的那次覆盖了 —— 要改回你想要的，请再编辑一次",
            existing_clock.lamport
        ),
        wanted,
        format!("现状由 lamport={} 的那次写入决定", existing_clock.lamport),
    )
}

fn apply_move(
    timeline: &mut Timeline,
    op: &Op,
    mv: &MoveClipOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    if !timeline.clips.contains_key(&mv.clip_id) {
        return OpStatus::Rejected;
    }
    let Some(kind) = track_kind(timeline, &mv.to_track_id) else {
        return OpStatus::Rejected;
    };

    // 位置/锚点走 **LWW**：只有比现有写入更新的移动才能生效。
    //
    // 为什么必须有它：一条移动可能因为"目标片段还没到"而被暂缓，稍后才排空重放；
    // 若不做 LWW 判定，这条**迟到的旧移动**会覆盖掉更新的移动。
    // 实测症状：正序收敛到 `c0.anchor = Some("c1")`，逆序收敛到 `None`（真正的状态分歧）。
    // 顺序与 `apply_trim` 一致：先判存在性（否则暂缓），再判 LWW（否则是败者，丢弃）。
    let existing_place = timeline
        .clips
        .get(&mv.clip_id)
        .and_then(|c| c.place_clock.clone());
    if let Some(existing) = &existing_place {
        if op.id.clock <= *existing {
            // 败者：片段此刻在**别人给的位置**上，因此本端的意图没有实现 ⇒ 必须可见。
            let wanted = format!(
                "本端想要：轨道 {}，锚点 {}（before={}），起点 {:?}",
                mv.to_track_id,
                mv.to_anchor
                    .clip_id
                    .clone()
                    .unwrap_or_else(|| "轨道端点".to_string()),
                mv.to_anchor.before,
                mv.to_start
            );
            repairs.push(superseded_notice(
                op,
                "move_lww_superseded",
                &format!("片段 {}", mv.clip_id),
                wanted,
                existing,
            ));
            return OpStatus::Duplicate;
        }
    }
    // 先记下旧值（既用于判断"到底动没动"，也用于修复项的 before 文案）
    let (before_track, before_anchor, before_start, before_place) = timeline
        .clips
        .get(&mv.clip_id)
        .map(|c| {
            (
                c.track_id.clone(),
                c.anchor.clone(),
                c.start,
                c.place_clock.clone(),
            )
        })
        .unwrap_or_else(|| (String::new(), Anchor::tail(), Rational::ZERO, None));

    // 自锚点归一化：在改写处**直接返回**"是否发生了归一化"这个事实。
    //
    // 不要事后用 `stored_anchor != mv.to_anchor` 去推断：当用户就是锚到"自己之前"
    // 而 before=true 时，归一化结果 `Anchor::head()` 与输入**恰好相等**，
    // 事后判据会得出"没归一化"的错误结论，于是这次状态变化没有任何可见记录
    // （P6 属性抓到过这个）。事实要在发生的那一刻记下来，而不是事后反推。
    let mut anchor_normalized = false;
    if let Some(clip) = timeline.clips.get_mut(&mv.clip_id) {
        clip.track_id.clone_from(&mv.to_track_id);
        // 把片段锚到"它自己之前/之后"是没有意义的输入（"我排在我前面"不是顺序，
        // 是数据错误）。若不归一化，这个自锚点会被存进状态并参与收敛比较 ——
        // 实测中它导致一端是 `Some("c0")`、另一端是 `None`，即真正的状态分歧。
        clip.anchor = if mv.to_anchor.clip_id.as_deref() == Some(mv.clip_id.as_str()) {
            anchor_normalized = true;
            if mv.to_anchor.before {
                Anchor::head()
            } else {
                Anchor::tail()
            }
        } else {
            mv.to_anchor.clone()
        };
        clip.start = mv.to_start;
        // 记下这次写入的时钟：后续移动的 LWW 判定以它为基准。
        clip.place_clock = Some(op.id.clock.clone());
    }
    if kind == TrackKind::Timed {
        // **位置意图**（B-52）：时间型轨道上"用户把它放在哪"由 `to_start` 表达。
        // 它必须和派生出的 `Clip::start` 分开存 —— 后者会被重叠推后改写，
        // 把推后写进意图就等于把"到达顺序"写进状态。
        timeline
            .placement_intents
            .insert(mv.clip_id.clone(), mv.to_start);
    }

    // 顺序表是**由锚点推导的缓存**（见 `reconcile_sequences`），所以这里只需在
    // 片段归属轨道变化后重建；不要在移动时手工插入某个位置 ——
    // 手工插入就是"把到达顺序写进状态"，那是并发插入发散的根因。
    reconcile_sequences(timeline, repairs, op);

    // 时间型轨道的**布局**不在改这里做：`apply_operation` 在本次 op 生效之后
    // 会对**所有**时间型轨道重算一次（见那里的说明）。只修"本次被碰到的轨道"
    // 正是 B-52 的成因之一。

    // 正常移动（锚点/位置真的变了）也必须留下可见记录。
    // P6 属性要求"任何状态变化都可被观测"：缺了它，片段会悄悄换位置而没有记录，
    // 事后无法回答"这个片段为什么在这"。注意只在真正改动时才报，避免提示噪音。
    //
    // 判据用**改动前快照**（before_*）与归一化事实，不要拿当前值去比 op 的意图值 ——
    // 后者在正常路径上恒等，会让判据永远为 false 从而静默生效（trim 那边踩过同一个坑）。
    //
    // 注意 `place_clock` 也是状态的一部分：即便锚点与位置都没变（例如"把已在头部的
    // 片段再移到头部"），记下这次写入时钟本身就是一次状态变化 —— 它会影响后续
    // 移动的 LWW 判定。漏掉它就会出现"指纹变了但没有 RepairNotice"（P6 抓到过）。
    let clip_moved = timeline
        .clips
        .get(&mv.clip_id)
        .map(|c| {
            c.track_id != before_track
                || c.anchor != before_anchor
                || c.start != before_start
                || c.place_clock != before_place
        })
        .unwrap_or(false);
    if (clip_moved || anchor_normalized) && repairs.is_empty() {
        repairs.push(RepairNotice::with_diff(
            op.id.clone(),
            if anchor_normalized {
                "anchor_self_reference_normalized"
            } else {
                "move_applied"
            },
            if anchor_normalized {
                format!(
                    "片段 {} 的锚点指向它自己（无意义），已归一化为轨道端点；顺序未按原意改变",
                    mv.clip_id
                )
            } else {
                format!("片段 {} 已移动（用户意图被原样采用）", mv.clip_id)
            },
            format!("track={before_track} anchor={before_anchor:?} start={before_start:?}"),
            timeline
                .clips
                .get(&mv.clip_id)
                .map(|c| {
                    format!(
                        "track={} anchor={:?} start={:?}",
                        c.track_id, c.anchor, c.start
                    )
                })
                .unwrap_or_default(),
        ));
    }

    timeline.bump_revision();
    OpStatus::Applied
}

fn apply_insert(
    timeline: &mut Timeline,
    op: &Op,
    ins: &InsertClipOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    let Some(kind) = track_kind(timeline, &ins.clip.track_id) else {
        return OpStatus::Rejected;
    };
    if timeline.clips.contains_key(&ins.clip.clip_id) {
        // 同 id 片段已存在 = 该 op 已被处理过（去重层的兜底）。
        return OpStatus::Duplicate;
    }

    let mut clip = ins.clip.clone();
    clip.anchor = ins.anchor.clone();
    // 定序身份 = 本片段 OpId 的时钟，**只在这里写一次**，之后任何移动都不改它。
    // 为什么不让调用方在载荷里自带：那会变成"外部可伪造的排序权重"，
    // 而排序身份必须由"谁在什么时候插入了它"唯一决定（见 `Clip::order_clock`）。
    clip.order_clock = Some(op.id.clock.clone());
    let clip_id = clip.clip_id.clone();
    if kind == TrackKind::Timed {
        // **位置意图**（B-52）：插入载荷里的 `start` 就是"用户把它放在哪"。
        // 布局本身由 `apply_operation` 在生效后统一重算，这里只记意图。
        timeline
            .placement_intents
            .insert(clip_id.clone(), clip.start);
    }
    timeline.clips.insert(clip_id.clone(), clip);

    // 无论哪种轨道，顺序表都按锚点重建（它是缓存，不是状态真相）。
    let mut order_repairs = Vec::new();
    reconcile_sequences(timeline, &mut order_repairs, op);
    repairs.extend(order_repairs);

    timeline.bump_revision();
    OpStatus::Applied
}

fn apply_trim(
    timeline: &mut Timeline,
    op: &Op,
    trim: &TrimClipOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    let frame = timeline.project.frame_duration();

    // ⚠️ 顺序很重要：**先判存在性，再判 LWW**。
    //
    // 反过来的话，一条"目标片段还没到达"的裁剪会走进 LWW 分支：此时没有
    // `cut_clock` 可比，判定结果与"这条 op 是迟到的旧写入"无法区分，于是它被
    // 当成 Duplicate 永久丢弃 —— 收敛就此失败（实测：P6 报"状态变了却没有修复项"，
    // 根因正是某条裁剪悄悄消失了）。
    //
    // 正确顺序：目标不存在 ⇒ 暂缓（可重试）；目标存在 ⇒ 再按 LWW 决胜。
    if !timeline.clips.contains_key(&trim.clip_id) {
        return OpStatus::Rejected;
    }

    // 切点走 **LWW**：只有"比现有写入更新的"裁剪才能生效，否则说明这条 op
    // 是迟到的旧写入（并发裁剪的败者），必须丢弃 —— 这正是 LWW 的定义。
    //
    // 少了这一步，并行裁剪会变成"最后到达者赢"，两端因到达顺序不同而收敛到
    // 不同时长（实测差异恰好是一帧）。
    let existing_clock = timeline
        .clips
        .get(&trim.clip_id)
        .and_then(|c| c.cut_clock.clone());
    if let Some(existing) = &existing_clock {
        if op.id.clock <= *existing {
            // 败者：切点是**别人写的那一份**，本端的意图（这个时长）没有实现 ⇒ 必须可见。
            let wanted = format!(
                "本端想要：入点 {:?}，出点 {:?}（ripple={}）",
                trim.new_source_in, trim.new_source_out, trim.ripple
            );
            repairs.push(superseded_notice(
                op,
                "trim_lww_superseded",
                &format!("片段 {}", trim.clip_id),
                wanted,
                existing,
            ));
            return OpStatus::Duplicate;
        }
    }

    // 在改写之前捕获旧切点。
    //
    // ⚠️ 这里必须"先存后改"：先前版本的判据是拿改完后的 `c.source_out` 去比
    // `trim.new_source_out` —— 而那个值已经被改成新值了，判据恒为 false，
    // 于是正常裁剪**静默生效**（P6 抓到的正是这个）。比较的基准必须是改动前的状态。
    let (prev_in, prev_out) = timeline
        .clips
        .get(&trim.clip_id)
        .map(|c| (c.source_in, c.source_out))
        .unwrap_or((Rational::ZERO, Rational::ZERO));

    // 先取出需要的信息，再释放对 clips 的可变借用：
    // 下面要调用会读整条时间线的修复函数，借用必须已经结束。
    {
        let Some(clip) = timeline.clips.get_mut(&trim.clip_id) else {
            return OpStatus::Rejected;
        };

        let mut new_in = trim.new_source_in;
        let mut new_out = trim.new_source_out;

        // 修复规则 1：零/负时长 → 1 帧（§1.2）。先修 out，再修 in，保证确定性。
        // 用 `is_none_or` 而不是 `map_or(true, ...)`：语义相同，但前者是 clippy 推荐写法
        // （`None` 分支不可能是 `false` 时，`map_or` 的默认值容易读成"另一种情况"）。
        if new_out
            .checked_sub(new_in)
            .is_none_or(Rational::is_non_positive)
        {
            let clamped = new_in.checked_add(frame);
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: "zero_duration_to_one_frame".to_string(),
                message: format!(
                    "裁剪后时长不足一帧，已夹取为 1 帧（{:?} → {:?}）",
                    trim.new_source_out, clamped
                ),
                before: format!("in={:?} out={:?}", new_in, new_out),
                after: format!("in={:?} out={:?}", new_in, clamped),
            });
            new_out = clamped.unwrap_or(new_in);
        }

        // 修复规则 2：入点不得为负（素材从 0 开始）。
        if new_in < Rational::ZERO {
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: "source_in_negative_clamped".to_string(),
                message: "入点早于素材起点，已夹取到 0".to_string(),
                before: format!("{new_in:?}"),
                after: format!("{:?}", Rational::ZERO),
            });
            new_in = Rational::ZERO;
        }

        // 修复规则 3：出点不得早于入点（上面已保证），且保留至少一帧。
        if let Some(d) = new_out.checked_sub(new_in) {
            if d.is_non_positive() || d < frame {
                let clamped = new_in.checked_add(frame);
                repairs.push(RepairNotice {
                    op_id: op.id.clone(),
                    rule: "min_one_frame_enforced".to_string(),
                    message: "裁剪结果短于一帧，已恢复为 1 帧".to_string(),
                    before: format!("dur={d:?}"),
                    after: format!("in={new_in:?} out={clamped:?}"),
                });
                new_out = clamped.unwrap_or(new_in);
            }
        }

        clip.source_in = new_in;
        clip.source_out = new_out;
        // 记下这次写入的时钟：它是后续 LWW 判定的基准。
        clip.cut_clock = Some(op.id.clock.clone());
    };

    // 正常裁剪（没有触发任何夹取规则）也必须留下可见记录。
    //
    // 为什么"正常生效"也要报：P6 属性要求**任何状态变化都可被观测**。缺了这条，
    // 时间线会悄悄变长/变短而没有任何记录，事后审计与"为什么这版草稿和上次不同"
    // 就无法回答。注意不要与上面三条夹取规则重复：只有真正改动了切点时才报。
    {
        let now = timeline
            .clips
            .get(&trim.clip_id)
            .map(|c| (c.source_in, c.source_out));
        let changed = matches!(now, Some((i, o)) if i != prev_in || o != prev_out);
        if changed && repairs.is_empty() {
            repairs.push(RepairNotice::with_diff(
                op.id.clone(),
                "trim_applied",
                format!(
                    "片段 {} 的切点已更新（用户意图被原样采用，未触发夹取）",
                    trim.clip_id
                ),
                format!("in={prev_in:?} out={prev_out:?}"),
                now.map(|(i, o)| format!("in={i:?} out={o:?}"))
                    .unwrap_or_default(),
            ));
        }
    }

    // 波纹裁剪在**时间型**轨道上的"顺移"由 `apply_operation` 在本次 op 生效之后的
    // **全局布局重算**完成（B-52：不在单条 op 里做轨道局部推后 —— 那样推后历史会被
    // 固化进 `start`，终态就取决于推后按什么顺序发生）。序列型轨道上顺序本身决定
    // 后续片段的派生位置，本来就不需要改别人的字段。
    timeline.bump_revision();
    OpStatus::Applied
}

fn apply_delete(
    timeline: &mut Timeline,
    op: &Op,
    del: &DeleteClipOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    if !timeline.clips.contains_key(&del.clip_id) {
        return OpStatus::Rejected;
    }
    let Some(clip) = timeline.clips.get_mut(&del.clip_id) else {
        return OpStatus::Rejected;
    };
    let candidate = Tombstone {
        deleted_by: op.actor().to_string(),
        deleted_at: op.id.clock.clone(),
        recycle_window_ms: match del.policy {
            DeletePolicy::Eager => 0,
            DeletePolicy::Recycle => del.recycle_window_ms,
        },
        // 策略显式记录（不要靠 recycle_window_ms 反推意图，见 types.rs 的说明）。
        policy: del.policy,
    };

    // 墓碑是**单调的**（没有"撤销删除"这个 op：一旦删了就是删了），
    // 但它的**元数据**（谁删的、什么时候删的、回收窗口多长）必须走 **LWW**
    // —— 与 `place_clock` / `cut_clock` / 属性写入同一个惯用法。
    //
    // # 这里曾经是"先到者赢"，那是一个真实的收敛缺陷（B-46）
    //
    // 旧实现是 `Some(_) => return Duplicate`：**谁的删除先到，谁的名字就写进墓碑**。
    // 两端并发删除同一片段时，实测一端得到 `deleted:alice`、另一端得到
    // `deleted:bob` —— 而 `deleted_by` 在状态指纹里（见 `Timeline::state_fingerprint`
    // 的 `deleted:` 字段），于是**状态按到达顺序发散**。
    //
    // 后果不止是显示：`deleted_at` 的逻辑时钟是**回收窗口**的开合基准
    //（`resolve_anchor` 用 `deleted lamport + recycle_window_ms`），而它在指纹之外，
    // 所以两端可能对"窗口还开着吗"给出不同答案 ⇒ **派生位置分歧**（S0-07 / S1-06
    // 守的正是这条语义）。按 LWW 定一个确定性的胜者同时解决这两件事。
    let replaced = match clip.tombstone.clone() {
        Some(existing) => {
            if op.id.clock <= existing.deleted_at {
                // 幂等命中，或是败给一条更新的删除：不改状态，也不制造修复噪音。
                return OpStatus::Duplicate;
            }
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: "delete_tombstone_lww_overwrite".to_string(),
                message: format!(
                    "片段 {} 已被 {} 删除，本次删除的时钟更新，墓碑改由本次写入记名",
                    del.clip_id, existing.deleted_by
                ),
                before: format!("deleted_by={}", existing.deleted_by),
                after: format!("deleted_by={}", op.actor()),
            });
            true
        }
        None => false,
    };
    clip.tombstone = Some(candidate);

    repairs.push(RepairNotice {
        op_id: op.id.clone(),
        rule: "delete_tombstoned".to_string(),
        message: match del.policy {
            DeletePolicy::Eager => "片段已删除".to_string(),
            DeletePolicy::Recycle => format!(
                "片段已移入回收区（{} 毫秒内协作者的插入仍可找回）",
                del.recycle_window_ms
            ),
        },
        before: if replaced {
            format!("clip={}（已被他人删除）", del.clip_id)
        } else {
            format!("clip={}", del.clip_id)
        },
        after: "deleted".to_string(),
    });

    // 顺序表是锚点的纯函数（见 `reconcile_sequences`），删除改变了成员集合与锚点可达性，
    // 因此必须重建。这里不手工删条目 —— 手工维护就是"把到达顺序写进状态"的老问题。
    reconcile_sequences(timeline, repairs, op);

    timeline.bump_revision();
    OpStatus::Applied
}

fn apply_set_property(
    timeline: &mut Timeline,
    op: &Op,
    set: &SetPropertyOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    // 先把 project_id 取出来：后面要可变借用 clips，不能再同时读 timeline.project。
    let project_id = timeline.project.project_id.clone();
    let Some(clip) = timeline.clips.get_mut(&set.target_id) else {
        // 工程级属性（target_id == project_id）：阶段 0 **不改工程设置**（那属于契约级变更，
        // 必须走变更单，§3），但也不能静默吞掉 —— 否则用户改了帧率却什么都没发生，
        // 他会以为已经改好了。所以落一条明确的"未生效"记录。
        return if set.target_id == project_id {
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: "project_property_not_applied".to_string(),
                message: format!(
                    "工程级属性 {} 未生效：工程设置（帧率/分辨率/色彩空间）的变更属于契约级变更，需走变更单",
                    set.key
                ),
                before: String::new(),
                after: set.value.to_string(),
            });
            // **终局拒绝**（`Refused`）而不是暂缓：阶段 0 刻意不支持工程级属性变更，
            // 这不是"目标还没到"—— 重试一万次结果一样。按暂缓处理会让这条意图
            // 永远停在待确认队列里（G-56），而"改工程帧率"正是剪辑师会做的事。
            OpStatus::Refused
        } else {
            // 目标片段确实可能稍后到达（乱序到达的常态）⇒ 暂缓并重试。
            OpStatus::Rejected
        };
    };

    // 属性 LWW：按逻辑时钟全序决胜。写入时钟 ≥ 现值时钟才生效，
    // 否则说明这条 op 是"迟到的旧写入"，必须被丢弃 —— 这正是 LWW 的定义。
    let write = &op.id.clock;
    match clip.properties.iter_mut().find(|p| p.key == set.key) {
        Some(existing) => {
            if write > &existing.last_write {
                repairs.push(RepairNotice {
                    op_id: op.id.clone(),
                    rule: "property_lww_overwrite".to_string(),
                    message: format!("属性 {} 被更新的写入覆盖", set.key),
                    before: format!("{}", existing.value),
                    after: format!("{}", set.value),
                });
                existing.value = set.value.clone();
                existing.last_write = write.clone();
                timeline.bump_revision();
                OpStatus::Applied
            } else {
                // 败者：属性的当前值是**别人写的那一份**，本端想写的值没有生效 ⇒ 必须可见。
                // （同一条 op 重投走不到这里 —— 它在 `apply` 进门处就被 `seen` 判掉了。）
                repairs.push(superseded_notice(
                    op,
                    "property_lww_superseded",
                    &format!("属性 {}", set.key),
                    format!("本端想要写入：{}", set.value),
                    &existing.last_write,
                ));
                OpStatus::Duplicate
            }
        }
        None => {
            clip.properties.push(PropertyOverride {
                key: set.key.clone(),
                value: set.value.clone(),
                last_write: write.clone(),
            });
            clip.properties.sort_by(|a, b| a.key.cmp(&b.key));
            timeline.bump_revision();
            OpStatus::Applied
        }
    }
}

/// **效果意图：写入 / 更新**（CHG-2026-006）。
///
/// 三条规则，都与既有语义对齐而不是另立一套：
/// 1. **空的 `intent_id` 或 `kind` ⇒ 终局拒绝**（`Refused`）：一条没有种类的意图
///    没法给效果师看，而"替它猜一个种类"就是**凭空造出用户没写过的编辑** —— 那比拒绝糟得多；
/// 2. **负位置 / 负时长 ⇒ 修复**（夹到 0）并产出可见通知：负时长是非法输入，
///    夹成"点状意图"是**最小忠实修复**（用户的意思是"这里需要一个效果"）；
/// 3. **LWW**：与属性覆盖同一条规则（`last_write` 全序决胜）。败者不是"没发生"，
///    而是**被更新的一次覆盖**了 ⇒ 必须可见（`superseded_notice`）。
fn apply_set_effect_intent(
    timeline: &mut Timeline,
    op: &Op,
    set: &SetEffectIntentOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    let mut intent = set.intent.clone();
    let intent_id = intent.intent_id.trim().to_string();
    if intent_id.is_empty() {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "effect_intent_without_id".to_string(),
            message: "效果意图没有 id，无法写入：一条没有身份的意图没法被删除或更新".to_string(),
            before: String::new(),
            after: intent.kind.clone(),
        });
        return OpStatus::Refused;
    }
    if intent.kind.trim().is_empty() {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "effect_intent_without_kind".to_string(),
            message: format!(
                "效果意图 {intent_id} 没有种类（kind）：给不了效果师任何可执行的说明，因此不写入 —— \
                 这里**不会**替它猜一个种类"
            ),
            before: String::new(),
            after: intent.label.clone(),
        });
        return OpStatus::Refused;
    }
    intent.intent_id = intent_id.clone();
    // 负值夹到 0（可见）。
    if intent.at.num() < 0 {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "effect_intent_negative_at".to_string(),
            message: format!(
                "效果意图 {intent_id} 的位置是负的（{}），已夹到 0：时间线没有负时间",
                intent.at.num()
            ),
            before: format!("{}", intent.at.num()),
            after: "0".to_string(),
        });
        intent.at = Rational::ZERO;
    }
    if intent.duration.num() < 0 {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "effect_intent_negative_duration".to_string(),
            message: format!(
                "效果意图 {intent_id} 的时长是负的（{}），已夹成 0（= 一个时刻的意图）",
                intent.duration.num()
            ),
            before: format!("{}", intent.duration.num()),
            after: "0".to_string(),
        });
        intent.duration = Rational::ZERO;
    }

    match timeline.effect_intents.get(&intent_id) {
        Some(existing) => {
            let write = op.id.clock.clone();
            let existing_clock = existing.last_write.clone().unwrap_or_else(|| write.clone());
            // **墓碑先判**：删除也是一次写入，同样按时钟全序决胜。
            if let Some(removed_at) = timeline.effect_intent_tombstones.get(&intent_id) {
                if *removed_at >= write {
                    repairs.push(superseded_notice(
                        op,
                        "effect_intent_removed_after_write",
                        &format!("效果意图 {intent_id}"),
                        format!("{:?}", intent),
                        removed_at,
                    ));
                    return OpStatus::Duplicate;
                }
                // 新的写入支配了那次删除 ⇒ 墓碑可以丢掉（活着的那条已经更新）。
                timeline.effect_intent_tombstones.remove(&intent_id);
            }
            if write > existing_clock {
                repairs.push(RepairNotice {
                    op_id: op.id.clone(),
                    rule: "effect_intent_lww_overwrite".to_string(),
                    message: format!(
                        "效果意图 {intent_id} 被更新的写入覆盖（{} → {}）",
                        existing.kind, intent.kind
                    ),
                    before: format!("{existing:?}"),
                    after: format!("{intent:?}"),
                });
                intent.last_write = Some(write);
                timeline.effect_intents.insert(intent_id, intent);
                timeline.bump_revision();
                OpStatus::Applied
            } else {
                // 败者：当前那条是**别人写的那一份**，本端想写的没生效 ⇒ 必须可见。
                repairs.push(superseded_notice(
                    op,
                    "effect_intent_superseded",
                    &format!("效果意图 {intent_id}"),
                    format!("{:?}", intent),
                    &existing_clock,
                ));
                OpStatus::Duplicate
            }
        }
        None => {
            // 目标不存在：可能"从没写过"，也可能"写过又被删了"。墓碑按同一规则决胜。
            if let Some(removed_at) = timeline.effect_intent_tombstones.get(&intent_id) {
                if *removed_at >= op.id.clock {
                    repairs.push(superseded_notice(
                        op,
                        "effect_intent_removed_after_write",
                        &format!("效果意图 {intent_id}"),
                        format!("{:?}", intent),
                        removed_at,
                    ));
                    return OpStatus::Duplicate;
                }
                // **新的写入支配了那次删除 ⇒ 墓碑必须一起清掉**。
                // 不清就会出现"活的意图 + 过期的墓碑"这种状态，而它的指纹取决于
                // "写入与删除谁先到" —— L2 属性 P1/P4 当场给了这个反例。
                timeline.effect_intent_tombstones.remove(&intent_id);
            }
            intent.last_write = Some(op.id.clock.clone());
            // P6（任何状态变化都必须可见）：写入也留一条账 —— 效果意图是给**下游的人**
            // 看的（效果师照做），它进出的每一步都该有人能查到。
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: "effect_intent_written".to_string(),
                message: format!(
                    "效果意图 {intent_id}（{}）已记下：位置 {} 微秒、跨度 {} 微秒{}",
                    intent.kind,
                    intent.at.to_micros_floor(),
                    intent.duration.to_micros_floor(),
                    if intent.label.is_empty() {
                        String::new()
                    } else {
                        format!("，说明「{}」", intent.label)
                    }
                ),
                before: String::new(),
                after: format!("{intent:?}"),
            });
            timeline.effect_intents.insert(intent_id, intent);
            timeline.bump_revision();
            OpStatus::Applied
        }
    }
}

/// **效果意图：删除**（CHG-2026-006）。
///
/// 语义是 **LWW 元素集合**：删除带自己的时钟，与写入按全序决胜，并留下墓碑。
///
/// 为什么**不是**"删不存在 ⇒ 暂缓"（第一版就是这么写的，被 L2 属性当场否掉）：
/// 那会让"谁先到"决定最终状态（暂缓后何时重放取决于到达顺序）—— P1 给出了
/// 同一组 op 在正序/交错序下**指纹不同**的反例。删除一条还没写到的意图是
/// **完全正常**的并发形态（B 先删、A 的写入随后到达），它必须有一个与顺序无关的答案。
///
/// 因此：删除**永远会生效**（写进墓碑），除非目标上有一条**更新的写入**。
fn apply_remove_effect_intent(
    timeline: &mut Timeline,
    op: &Op,
    remove: &RemoveEffectIntentOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    let intent_id = remove.intent_id.trim().to_string();
    if intent_id.is_empty() {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "remove_effect_intent_without_id".to_string(),
            message: "删除效果意图时没给 id：这条 op 什么也删不掉".to_string(),
            before: String::new(),
            after: String::new(),
        });
        return OpStatus::Refused;
    }
    let clock = op.id.clock.clone();
    // 有一条更新的写入 ⇒ 这次删除不生效（可见）。
    if let Some(existing) = timeline.effect_intents.get(&intent_id) {
        let existing_clock = existing.last_write.clone().unwrap_or_else(|| clock.clone());
        if existing_clock > clock {
            repairs.push(superseded_notice(
                op,
                "effect_intent_removal_superseded",
                &format!("效果意图 {intent_id}"),
                "删除".to_string(),
                &existing_clock,
            ));
            return OpStatus::Duplicate;
        }
    }
    // 已经有更新的删除 ⇒ 状态不变，但**必须可见**（P6：变化或被暂缓之外，
    // 还有一类"什么都没发生"，它同样要有记录，否则用户以为删掉了新的东西）。
    if let Some(removed_at) = timeline.effect_intent_tombstones.get(&intent_id) {
        if *removed_at >= clock {
            repairs.push(superseded_notice(
                op,
                "effect_intent_removal_already_newer",
                &format!("效果意图 {intent_id}"),
                "删除".to_string(),
                removed_at,
            ));
            return OpStatus::Duplicate;
        }
    }
    let removed = timeline.effect_intents.remove(&intent_id);
    timeline
        .effect_intent_tombstones
        .insert(intent_id.clone(), clock);
    repairs.push(RepairNotice {
        op_id: op.id.clone(),
        rule: "effect_intent_removed".to_string(),
        message: match &removed {
            Some(intent) => format!("效果意图 {intent_id}（{}）已删除", intent.kind),
            None => format!(
                "效果意图 {intent_id} 的删除已记下（这条意图此刻还没写到 —— \
                 并发的写入会按逻辑时钟与它决胜，后到的旧写入不会让它复活）"
            ),
        },
        before: removed
            .as_ref()
            .map(|intent| format!("{intent:?}"))
            .unwrap_or_default(),
        after: String::new(),
    });
    timeline.bump_revision();
    OpStatus::Applied
}

/// **批注：写入 / 更新**（CHG-2026-008）。
///
/// 规则与效果意图**逐条对齐**（不另立一套）：空 id / 空正文 ⇒ 终局拒绝；
/// 负位置 / 负时长 ⇒ 夹到 0 且**可见**；写与删按 `last_write` 逻辑时钟全序决胜。
///
/// # 与效果意图的唯一区别在投影侧
///
/// 批注**不进交付物**：投影器不读 `Timeline::comments`，因此这里**不做任何
/// "交付相关"的判断** —— 批注就是一条协同状态。（"真的没进草稿"由 `crates/jianying`
/// 的逐字节判据盯着，而不是靠这条注释。）
fn apply_set_comment(
    timeline: &mut Timeline,
    op: &Op,
    set: &SetCommentOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    let mut comment = set.comment.clone();
    let comment_id = comment.comment_id.trim().to_string();
    if comment_id.is_empty() {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "comment_without_id".to_string(),
            message: "批注没有 id，无法写入：一条没有身份的批注没法被更新或删除".to_string(),
            before: String::new(),
            after: comment.text.clone(),
        });
        return OpStatus::Refused;
    }
    if comment.text.trim().is_empty() {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "comment_without_text".to_string(),
            message: format!(
                "批注 {comment_id} 的正文是空的：一条没有内容的批注不是批注 —— \
                 请写一句要留给别人的话（这里**不会**替它编一句）"
            ),
            before: String::new(),
            after: String::new(),
        });
        return OpStatus::Refused;
    }
    comment.comment_id = comment_id.clone();
    // 负值夹到 0（可见）。与效果意图同一条"最小忠实修复"：时间线没有负时间。
    if comment.at.num() < 0 {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "comment_negative_at".to_string(),
            message: format!(
                "批注 {comment_id} 的位置是负的（{}），已夹到 0：时间线没有负时间",
                comment.at.num()
            ),
            before: format!("{}", comment.at.num()),
            after: "0".to_string(),
        });
        comment.at = Rational::ZERO;
    }
    if comment.duration.num() < 0 {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "comment_negative_duration".to_string(),
            message: format!(
                "批注 {comment_id} 的时长是负的（{}），已夹成 0（= 一个时刻的批注）",
                comment.duration.num()
            ),
            before: format!("{}", comment.duration.num()),
            after: "0".to_string(),
        });
        comment.duration = Rational::ZERO;
    }

    match timeline.comments.get(&comment_id) {
        Some(existing) => {
            let write = op.id.clock.clone();
            let existing_clock = existing.last_write.clone().unwrap_or_else(|| write.clone());
            // **墓碑先判**：删除也是一次写入，同样按时钟全序决胜。
            if let Some(removed_at) = timeline.comment_tombstones.get(&comment_id) {
                if *removed_at >= write {
                    repairs.push(superseded_notice(
                        op,
                        "comment_removed_after_write",
                        &format!("批注 {comment_id}"),
                        format!("{comment:?}"),
                        removed_at,
                    ));
                    return OpStatus::Duplicate;
                }
                // 新的写入支配了那次删除 ⇒ 墓碑可以丢掉（活着的那条已经更新）。
                timeline.comment_tombstones.remove(&comment_id);
            }
            if write > existing_clock {
                repairs.push(RepairNotice {
                    op_id: op.id.clone(),
                    rule: "comment_lww_overwrite".to_string(),
                    message: format!(
                        "批注 {comment_id} 被更新的写入覆盖（「{}」→「{}」）",
                        existing.text, comment.text
                    ),
                    before: format!("{existing:?}"),
                    after: format!("{comment:?}"),
                });
                comment.last_write = Some(write);
                timeline.comments.insert(comment_id, comment);
                timeline.bump_revision();
                OpStatus::Applied
            } else {
                repairs.push(superseded_notice(
                    op,
                    "comment_superseded",
                    &format!("批注 {comment_id}"),
                    format!("{comment:?}"),
                    &existing_clock,
                ));
                OpStatus::Duplicate
            }
        }
        None => {
            // 目标不存在：可能"从没写过"，也可能"写过又被删了"。墓碑按同一规则决胜。
            if let Some(removed_at) = timeline.comment_tombstones.get(&comment_id) {
                if *removed_at >= op.id.clock {
                    repairs.push(superseded_notice(
                        op,
                        "comment_removed_after_write",
                        &format!("批注 {comment_id}"),
                        format!("{comment:?}"),
                        removed_at,
                    ));
                    return OpStatus::Duplicate;
                }
                // **新的写入支配了那次删除 ⇒ 墓碑必须一起清掉**（否则出现
                // "活着的批注 + 过期的墓碑"，其指纹取决于写入与删除谁先到）。
                timeline.comment_tombstones.remove(&comment_id);
            }
            comment.last_write = Some(op.id.clock.clone());
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: "comment_written".to_string(),
                message: format!(
                    "批注 {comment_id} 已记下：位置 {} 微秒{}，正文「{}」{}",
                    comment.at.to_micros_floor(),
                    if comment.clip_id.is_some() {
                        "（挂在片段上）"
                    } else {
                        "（只针对时间点）"
                    },
                    comment.text,
                    if comment.resolved {
                        "（已处理）"
                    } else {
                        ""
                    }
                ),
                before: String::new(),
                after: format!("{comment:?}"),
            });
            timeline.comments.insert(comment_id, comment);
            timeline.bump_revision();
            OpStatus::Applied
        }
    }
}

/// **批注：删除**（CHG-2026-008）。
///
/// 语义与效果意图的删除**逐条相同**：LWW 元素集合 + 墓碑。
/// 删除**永远会生效**（写进墓碑），除非目标上有一条**更新的写入**。
fn apply_remove_comment(
    timeline: &mut Timeline,
    op: &Op,
    remove: &RemoveCommentOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    let comment_id = remove.comment_id.trim().to_string();
    if comment_id.is_empty() {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "remove_comment_without_id".to_string(),
            message: "删除批注时没给 id：这条 op 什么也删不掉".to_string(),
            before: String::new(),
            after: String::new(),
        });
        return OpStatus::Refused;
    }
    let clock = op.id.clock.clone();
    // 有一条更新的写入 ⇒ 这次删除不生效（可见）。
    if let Some(existing) = timeline.comments.get(&comment_id) {
        let existing_clock = existing.last_write.clone().unwrap_or_else(|| clock.clone());
        if existing_clock > clock {
            repairs.push(superseded_notice(
                op,
                "comment_removal_superseded",
                &format!("批注 {comment_id}"),
                "删除".to_string(),
                &existing_clock,
            ));
            return OpStatus::Duplicate;
        }
    }
    // 已经有更新的删除 ⇒ 状态不变，但**必须可见**。
    if let Some(removed_at) = timeline.comment_tombstones.get(&comment_id) {
        if *removed_at >= clock {
            repairs.push(superseded_notice(
                op,
                "comment_removal_already_newer",
                &format!("批注 {comment_id}"),
                "删除".to_string(),
                removed_at,
            ));
            return OpStatus::Duplicate;
        }
    }
    let removed = timeline.comments.remove(&comment_id);
    timeline
        .comment_tombstones
        .insert(comment_id.clone(), clock);
    repairs.push(RepairNotice {
        op_id: op.id.clone(),
        rule: "comment_removed".to_string(),
        message: match &removed {
            Some(comment) => format!("批注 {comment_id}（「{}」）已删除", comment.text),
            None => format!(
                "批注 {comment_id} 的删除已记下（这条批注此刻还没写到 —— \
                 并发的写入会按逻辑时钟与它决胜，后到的旧写入不会让它复活）"
            ),
        },
        before: removed
            .as_ref()
            .map(|comment| format!("{comment:?}"))
            .unwrap_or_default(),
        after: String::new(),
    });
    timeline.bump_revision();
    OpStatus::Applied
}

fn apply_set_track(
    timeline: &mut Timeline,
    op: &Op,
    set: &SetTrackOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    // 不需要 mut：整条轨道是整体替换进 tracks 的，没有逐字段改写。
    let track = set.track.clone();
    // 轨道 id 与 index 的一致性由 op 载荷保证；这里只做类型变更的可见化。
    if let Some(old) = timeline.tracks.get(&track.index) {
        if old.track_id != track.track_id {
            // 同一层序换了轨道 = 结构性变更，必须可见。
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: "track_index_replaced".to_string(),
                message: format!(
                    "层序 {} 上的轨道由 {} 替换为 {}",
                    track.index, old.track_id, track.track_id
                ),
                before: old.track_id.clone(),
                after: track.track_id.clone(),
            });
        }
        if old.kind != track.kind {
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: "track_kind_changed".to_string(),
                message: format!(
                    "轨道 {} 的语义由 {:?} 改为 {:?}（顺序真相 vs 位置真相的切换，影响存量工程）",
                    track.track_id, old.kind, track.kind
                ),
                before: format!("{:?}", old.kind),
                after: format!("{:?}", track.kind),
            });
        }
    }
    if track.locked {
        // 明确：locked 不是互斥锁，只是所有权提醒（WS2-04）。
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "track_lock_is_hint_only".to_string(),
            message: format!(
                "轨道 {} 标记为「{} 负责」：这是提醒，不会阻止任何人编辑",
                track.track_id,
                track
                    .owner_hint
                    .clone()
                    .unwrap_or_else(|| "未指定".to_string())
            ),
            before: String::new(),
            after: "hint".to_string(),
        });
    }
    // 新建轨道本身也是一次状态变化，必须可见（否则"轨道哪来的"无法追溯）。
    if !timeline.tracks.contains_key(&track.index) {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "track_created".to_string(),
            message: format!(
                "新建轨道 {}（层序 {}，语义 {:?}）",
                track.track_id, track.index, track.kind
            ),
            before: String::new(),
            after: track.track_id.clone(),
        });
    }
    timeline.tracks.insert(track.index, track);
    timeline.bump_revision();
    OpStatus::Applied
}

fn apply_undo(
    timeline: &mut Timeline,
    history: &mut History,
    op: &Op,
    undo: &UndoOp,
    repairs: &mut Vec<RepairNotice>,
) -> OpStatus {
    let actor = op.actor().to_string();
    if undo.actor != actor {
        // 按人独立：不能替别人撤销。
        //
        // 这是**终局拒绝**（`Refused`）而不是暂缓：`undo.actor != actor` 是这条 op
        // 自身的静态性质，重试一万次也不会变。若按暂缓处理，它会永远待在暂缓队列里
        //（服务端永不回复已接受），客户端的意图**永远不清零** —— 见 G-56。
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "undo_actor_mismatch".to_string(),
            message: "撤销只能作用于本人的操作，已忽略".to_string(),
            before: undo.actor.clone(),
            after: actor,
        });
        return OpStatus::Refused;
    }
    let count = undo.undone_op_ids.len().max(1);
    let targets: Vec<OpId> = if undo.undone_op_ids.is_empty() {
        history
            .latest_live_op(&undo.actor)
            .map(|o| vec![o.id.clone()])
            .unwrap_or_default()
    } else {
        undo.undone_op_ids.clone()
    };
    if targets.is_empty() {
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "undo_nothing_to_undo".to_string(),
            message: "没有可撤销的操作".to_string(),
            before: String::new(),
            after: String::new(),
        });
        return OpStatus::Rejected;
    }

    // 逆操作栈：从最近一条开始逐条反向应用。
    let mut applied_any = false;
    // "目标 op 还没到我这儿"—— 这是**可重试**的（乱序到达的常态），与下面那种
    // "目标到了但撤不动"必须分开记，否则两类会被同一个 `Rejected` 淹没。
    let mut missing_target = false;
    for target in &targets {
        let Some(original) = history.ops.get(target).cloned() else {
            missing_target = true;
            continue;
        };
        let inverse = invert(&original);
        let Some(inverse) = inverse else {
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: "undo_not_invertible".to_string(),
                message: format!("操作 {:?} 无法构建逆操作，未撤销", target.clock),
                before: format!("{:?}", original.kind),
                after: String::new(),
            });
            continue;
        };
        // 逆操作以**撤销者本人**的身份与新的 opId 应用，因此在 CRDT 层它是一条新 op，
        // 不会把别人的并发改动一起吞掉。
        let inverse_op = Op {
            id: op.id.clone(),
            room_id: op.room_id.clone(),
            deps: vec![target.clone()],
            model_version: op.model_version.clone(),
            kind: inverse,
        };
        let status = apply_operation(timeline, &inverse_op, repairs);
        if status == OpStatus::Applied {
            applied_any = true;
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: "undo_inverse_applied".to_string(),
                message: format!("已按逆操作撤销 {:?}", target.clock),
                before: String::new(),
                after: String::new(),
            });
        }
    }

    if applied_any {
        if undo.redo {
            let _ = history.mark_redone(&undo.actor, count);
        } else {
            let _ = history.mark_undone(&undo.actor, count);
        }
        timeline.bump_revision();
        OpStatus::Applied
    } else if missing_target {
        // 目标 op 还没到（乱序到达的常态）⇒ **暂缓**：它到了之后重试就成立。
        OpStatus::Rejected
    } else {
        // 目标**到了**，但一条都撤不动（阶段 0 只有 `InsertClip` 有逆操作，见 [`invert`]）。
        // 这是 op 载荷的**静态性质**：重试一万次结果一样。按暂缓处理的话，这条意图会
        // **永远**停在待确认队列里（"按了撤销，按钮一直转圈"）—— 与 G-56 / B-51 同一族。
        // 界面拿到的仍是一条可见原因（上面已经 push 了 `undo_not_invertible`）。
        OpStatus::Refused
    }
}

/// 构造逆操作。
///
/// **注意**：撤销不是"恢复快照"。快照回滚会连带吞掉别人的并发改动，属于 D0 级数据事故。
///
/// **阶段 0 的能力边界（明确登记，不假装支持）**：
/// - `InsertClip` 的逆 = 进回收区的删除：这是安全方向（删错可找回），B1 再做可逆的精确逆。
/// - `MoveClip` / `TrimClip` / `DeleteClip` / `SetProperty` / `SetTrack` 的逆**需要 op 载荷里
///   保存 before 值**，而阶段 0 的 op 载荷没有这些字段（proto 也一样）。加字段属于契约变更，
///   必须走 `docs/contracts/` 变更单 + 三方评审（§3、§10 硬规矩 1）。
///   所以这里一律返回 `None`，让 UI 得到"该操作暂不可撤销"的**可见**结果，
///   而不是做一个会丢数据的假撤销。
fn invert(op: &Op) -> Option<Operation> {
    match &op.kind {
        Operation::InsertClip(ins) => Some(Operation::DeleteClip(DeleteClipOp {
            clip_id: ins.clip.clip_id.clone(),
            // 插入的逆 = 删除，且必须进回收区：并发插入可能已经锚定到它。
            policy: DeletePolicy::Recycle,
            recycle_window_ms: 30_000,
        })),
        Operation::MoveClip(_)
        | Operation::TrimClip(_)
        | Operation::DeleteClip(_)
        | Operation::SetProperty(_)
        | Operation::SetTrack(_)
        | Operation::SetEffectIntent(_)
        | Operation::RemoveEffectIntent(_)
        | Operation::SetComment(_)
        | Operation::RemoveComment(_)
        | Operation::Undo(_) => None,
    }
}

// ---------------------------------------------------------------------------
// 顺序与重叠修复
// ---------------------------------------------------------------------------

fn track_kind(timeline: &Timeline, track_id: &str) -> Option<TrackKind> {
    timeline
        .tracks
        .values()
        .find(|t| t.track_id == track_id)
        .map(|t| t.kind)
}

/// 计算一条轨道上的确定性顺序（顺序表的唯一生成处）。
///
/// 定序规则见 `tests/timeline-scenarios/README.md` §2.2–§2.4，这里逐条对应：
/// 1. 成员 = 本轨道上存活 + `Recycle` 墓碑的片段（`Eager` 墓碑**退出定序**）；
/// 2. 逐个解析锚点（[`Timeline::resolve_anchor`]，唯一实现），建"before 在前"的边；
/// 3. 组内 Kahn 拓扑排序，**同时就绪者取 OpId 最小者先输出**（`Clip::order_clock` 决胜）；
/// 4. 成环时按同一全序打破，并产出可见修复。
///
/// 关于"组"：`at_head` / `middle` / `at_tail` 的分组与组优先级在**拓扑排序里是冗余的**
/// —— `before/after` 的边加上"端点不引边"已经蕴含了组间的大方向，显式分组只会多一份
/// 可能与边不一致的状态。因此这里只做一次全局 Kahn，结果与按组拼接等价，且少一处真相。
/// 计算一条轨道上的确定性顺序（顺序表的唯一生成处）。
///
/// 实现**逐条对应** `tests/timeline-scenarios/README.md` §2.1–§2.4：
///
/// 1. **成员**：本轨道上存活 + `Recycle` 墓碑的片段（`Eager` 墓碑退出定序）；
/// 2. **解析**：每个片段解析锚点（[`Timeline::resolve_anchor`]，唯一实现）；
/// 3. **分组**（§2.2）：`at_head` / `at_tail` 各自带**闭包**，其余进 `middle`；
/// 4. **组内定序**（§2.3）：Kahn，就绪集合取决胜键最小者（见 `sort_key`）；
///    成环按同一决胜键打破并产出可见修复；
/// 5. **拼接**（§2.4）：`at_head ++ middle ++ at_tail`，输出时过滤墓碑。
///
/// # 为什么必须分组，而不能只做一次全局拓扑排序
///
/// "锚到轨道端点"**不引边**（它只约束"在别人前面/后面"，不指定具体邻居）。
/// 于是"锚到头部的片段"与"某个没有前驱的片段"在全局 Kahn 里都是就绪节点，
/// 谁先被弹出就看决胜键 —— 但语义上前者**必须**排在后者之前。
/// 实测（用例 S0-08）：carol 把 `c3` 移到轨道头部，全局 Kahn 排出
/// `[c1, c2, c3]`，而规范要求 `[c3, c1, c2]`。分组正是为了把这个方向说清楚。
fn recompute_track_order(
    timeline: &Timeline,
    track_id: &str,
    op: &Op,
) -> (Vec<String>, Vec<RepairNotice>) {
    let mut repairs = Vec::new();

    // --- 1. 成员 -----------------------------------------------------------
    let members: Vec<String> = timeline
        .clips
        .values()
        .filter(|c| c.track_id == track_id)
        .filter(|c| match &c.tombstone {
            None => true,
            Some(t) => t.policy == DeletePolicy::Recycle,
        })
        .map(|c| c.clip_id.clone())
        .collect();
    if members.is_empty() {
        return (Vec::new(), repairs);
    }
    // 成员集合用 owned String 而不是 &str：下面循环里的 target 是临时 String，
    // 用 `set.contains(target.as_str())` 去查一个 `BTreeSet<&str>` 会因 Ord 的
    // 借用形式不匹配而编译失败。用 owned String 最直白，也没有额外成本
    // ——成员数量是"一条轨道上的片段数"，不是全局规模。
    let member_set: BTreeSet<String> = members.iter().cloned().collect();

    // --- 2. 定序决胜键 -----------------------------------------------------
    // `place_clock`（最后一次写入锚点/位置）优先，缺失时退回到 `order_clock`
    // （进入定序时的时钟 = 插入 op 的时钟）。
    //
    // 并发插入同一锚点时两者**相同**，所以 README §2.3 的"取 OpId 最小者先出"成立；
    // 移动之后只有 `place_clock` 更新 —— 用插入时钟决胜会让"被移到最前面"的片段
    // 排到最后（实测 S0-08 的原始症状）。
    let sort_key = |clip_id: &String| -> (Option<LogicalClock>, String) {
        let clock = timeline
            .clips
            .get(clip_id)
            .and_then(|c| c.place_clock.clone().or_else(|| c.order_clock.clone()));
        (clock, clip_id.clone())
    };

    // --- 3. 解析 + 分组 ----------------------------------------------------
    let mut at_head: BTreeSet<String> = BTreeSet::new();
    let mut at_tail: BTreeSet<String> = BTreeSet::new();
    let mut middle: BTreeSet<String> = BTreeSet::new();
    // 每个片段"解析到了谁、偏向哪边"。只对**解析到具体邻居**的片段有值。
    let mut resolved_edges: BTreeMap<String, (String, bool)> = BTreeMap::new();
    let mut fallback_events: Vec<(String, String, String)> = Vec::new();

    for clip_id in &members {
        let Some(clip) = timeline.clips.get(clip_id) else {
            continue;
        };
        let resolved = timeline.resolve_anchor(&clip.anchor, Some(clip_id.as_str()), &member_set);
        match resolved.target.clone() {
            Some(target) => {
                if resolved.via == ResolutionVia::Fallback {
                    // 降级必须可见：用户的原锚点失效了，得让他知道插入被挪到了哪里。
                    fallback_events.push((
                        clip_id.clone(),
                        target.clone(),
                        format!("{:?}", clip.anchor),
                    ));
                }
                resolved_edges.insert(clip_id.clone(), (target, resolved.before));
            }
            None => {
                if resolved.via == ResolutionVia::FallbackBoundary {
                    // fallback 链断裂，落回轨道端点 —— 插入没丢，但原锚点失效了，必须可见。
                    fallback_events.push((
                        clip_id.clone(),
                        resolved.target_name().to_string(),
                        "fallback 链断裂，回退到轨道端点（插入未丢失）".to_string(),
                    ));
                }
                if resolved.before {
                    at_head.insert(clip_id.clone());
                } else {
                    at_tail.insert(clip_id.clone());
                }
            }
        }
    }
    for clip_id in &members {
        if !at_head.contains(clip_id) && !at_tail.contains(clip_id) {
            middle.insert(clip_id.clone());
        }
    }

    // **闭包**（README §2.2）：把"跟着头部/尾部一起走"的片段吸进对应组。
    //
    // ⚠️ 这里的规则比 README §2.2 的原文**更强**，而且是**必需的**：
    // 原文只说"若某片段的 target 是 at_head 里的片段且 before == true，该片段也进 at_head"。
    // 但"锚在 X 之前"意味着**本片段要排在 X 前面**，所以 X 在头部时它必然也在头部；
    // 同理"锚在 X 之后"且 X 在尾部时本片段必然也在尾部。原文漏掉了这两个方向，
    // 实现若照抄，就会出现"片段被移到头部、它前面的片段却还留在 middle（排在它后面）"
    // 这种与用户意图相反的顺序 —— 实测（用例 S0-08）正是这个症状。
    //
    // 正确规则（两组的**成员谓词**，取不动点）：
    // - `at_head`：自身锚到轨道头部，**或**它锚在某个 `at_head` 片段之前；
    // - `at_tail`：自身锚到轨道尾部，**或**它锚在某个 `at_tail` 片段之后。
    //
    // 迭代是单调的（集合只增不减），所以必然收敛；上限是成员数。
    for _round in 0..members.len().saturating_add(1) {
        let mut changed = false;
        for (clip_id, (target, before)) in &resolved_edges {
            if *before && at_head.contains(target) && !at_head.contains(clip_id) {
                at_head.insert(clip_id.clone());
                changed = true;
            }
            if !*before && at_tail.contains(target) && !at_tail.contains(clip_id) {
                at_tail.insert(clip_id.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // 分组是划分：先头部、再尾部，剩下的进 middle。
    //
    // ⚠️ `middle` 必须在**闭包之后**才能算准：闭包会把成员从 middle 挪进 head/tail，
    // 若提前算一次又不删，同一个片段就会同时出现在两个组里，拼接后顺序里出现**重复条目**
    // （实测：`[cA, cB, c1, cA, cB]`）。所以这里重建而不是增量维护 —— 重建是 3 行，
    // 增量维护要记得每一处删除，而"记得"正是会漏的东西。
    middle.clear();
    for clip_id in &members {
        if at_head.contains(clip_id) || at_tail.contains(clip_id) {
            continue;
        }
        middle.insert(clip_id.clone());
    }

    // --- 4. 组内定序 + 拼接 ------------------------------------------------
    // 迭代顺序（at_head → middle → at_tail）就是组优先级。
    let mut order: Vec<String> = Vec::with_capacity(members.len());
    for group in [&at_head, &middle, &at_tail] {
        let (group_order, group_repairs) =
            order_within_group(timeline, group, &resolved_edges, &sort_key, track_id, op);
        repairs.extend(group_repairs);
        order.extend(group_order);
    }
    // 理论上三组恰好覆盖全部成员；防御性地补上漏网者（并按决胜键排序，保持确定）。
    if order.len() < members.len() {
        let placed: BTreeSet<&String> = order.iter().collect();
        let mut rest: Vec<String> = members
            .iter()
            .filter(|id| !placed.contains(id))
            .cloned()
            .collect();
        rest.sort_by_key(&sort_key);
        order.extend(rest);
    }

    // --- 5. 降级事件可见化 -------------------------------------------------
    for (clip_id, target, detail) in fallback_events {
        // 人看的细节进 `message`；`before` 放**机器可读的键**（片段 id）——
        // 消费方要按它去重（"同一片段的回退只公告一次"，见 G-70），
        // 而"按文案去重"是那种会在文案微调之后静默失效的做法。
        let message =
            format!("片段 {clip_id} 的锚点不可用，已回退到 {target}（插入未丢失）；{detail}");
        repairs.push(RepairNotice::with_diff(
            op.id.clone(),
            "anchor_fallback_applied",
            message,
            clip_id,
            format!("target={target}"),
        ));
    }

    (order, repairs)
}

/// 一组内部的确定性拓扑排序（README §2.3）。
///
/// 边的方向 = "before 在前"；**只有落在本组内的边才参与**（跨组方向由组优先级保证）。
/// 就绪集合取决胜键最小者；成环时按同一决胜键打破并产出可见修复。
fn order_within_group(
    timeline: &Timeline,
    group: &BTreeSet<String>,
    resolved_edges: &BTreeMap<String, (String, bool)>,
    sort_key: &impl Fn(&String) -> (Option<LogicalClock>, String),
    track_id: &str,
    op: &Op,
) -> (Vec<String>, Vec<RepairNotice>) {
    let mut repairs = Vec::new();
    if group.is_empty() {
        return (Vec::new(), repairs);
    }
    let _ = timeline;

    let mut in_degree: BTreeMap<String, usize> = group.iter().map(|id| (id.clone(), 0)).collect();
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for clip_id in group {
        let Some((target, before)) = resolved_edges.get(clip_id) else {
            continue;
        };
        if !group.contains(target) {
            continue;
        }
        let (from, to) = if *before {
            (clip_id.clone(), target.clone())
        } else {
            (target.clone(), clip_id.clone())
        };
        out.entry(from).or_default().push(to.clone());
        *in_degree.entry(to).or_insert(0) += 1;
    }

    let mut order: Vec<String> = Vec::with_capacity(group.len());
    let mut ready: BTreeSet<(Option<LogicalClock>, String)> = in_degree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(id, _)| sort_key(id))
        .collect();

    while let Some(key) = ready.iter().next().cloned() {
        ready.remove(&key);
        let id = key.1;
        order.push(id.clone());
        if let Some(targets) = out.get(&id) {
            for to in targets.clone() {
                if let Some(d) = in_degree.get_mut(&to) {
                    *d = d.saturating_sub(1);
                    if *d == 0 {
                        ready.insert(sort_key(&to));
                    }
                }
            }
        }
    }

    // 环处理（锚点互指）：按决胜键顺序打破，**绝不静默**。
    if order.len() < group.len() {
        let placed: BTreeSet<&String> = order.iter().collect();
        let mut unresolved: Vec<String> = group
            .iter()
            .filter(|id| !placed.contains(id))
            .cloned()
            .collect();
        unresolved.sort_by_key(sort_key);
        repairs.push(RepairNotice::with_diff(
            op.id.clone(),
            // 规则名是契约（UI 文案与断言依赖它），因此**不改名**即使实现细节变了。
            "anchor_cycle_broken_by_clip_id",
            format!(
                "轨道 {} 上的锚点互相指向（成环），已按片段放置时钟顺序打破；受影响的片段：{}",
                track_id,
                unresolved.join(",")
            ),
            "cycle",
            unresolved.join(","),
        ));
        order.extend(unresolved);
    }

    (order, repairs)
}

/// 按锚点重建**所有**轨道的顺序表。
///
/// 这是本文件最重要的一处设计决定，值得写清楚。
///
/// 第一版实现是在插入/移动时**把片段插到顺序表的某个下标**。它在单副本上完全正确，
/// 却有一个致命性质：**顺序表是"到达顺序"的函数，而不是"锚点状态"的函数**。
/// 于是：
///
/// ```text
/// 初始      顺序表 = [c1]
/// alice 插 cA 在 c1 之前  →  [cA, c1]
/// bob   插 cB 在 c1 之前  →  [cB, c1]
/// 合并后 alice 若先收 cB：[cB, cA, c1]；bob 若先收 cA：[cA, cB, c1]
/// ```
///
/// 两端**永久发散**，而且发散的只是"顺序"这一件事 —— 用户看到的是"我的片段位置
/// 和协作者不一样"，这正是协同产品最贵的一类缺陷（见 §5.2 对数据事故的定义）。
/// 更糟的是：它不会崩溃、不会报错，只会在某个时刻表现为"工程内容不一致"。
///
/// # 修法：顺序 = 锚点的纯函数
///
/// 每个片段的锚点本身就是状态（存在 `Clip.anchor` 里，参与 CRDT 收敛）。
/// 因此顺序**只能是锚点的纯函数**：
///
/// - 建立"相邻约束"图：锚定 `X` 之前 ⇒ 本片段 → `X`；锚定 `X` 之后 ⇒ `X` → 本片段；
///   锚点为轨道端点 ⇒ 不加边（它只约束"在别人前面/后面"，不引入具体邻居）。
/// - 对图做**确定性拓扑排序**：就绪集合内一律按**定序身份**（`Clip::order_clock`，
///   即插入时的 OpId）取最小者 —— 这保证并发插入同一锚点时，两端给出**同一个**
///   顺序，与到达顺序无关，而且"谁先写下谁在前"是可解释的。
/// - 发现环（锚点互相指）时按同一全序打破，并**产出可见修复**（绝不静默）。
///
/// 顺序表仍然存在，但它的定位从"状态"降级为**缓存**：它每次都由锚点重算，
/// 没有任何操作可以直接写它。
fn reconcile_sequences(timeline: &mut Timeline, repairs: &mut Vec<RepairNotice>, op: &Op) {
    let kinds: Vec<(String, TrackKind)> = timeline
        .tracks
        .values()
        .map(|t| (t.track_id.clone(), t.kind))
        .collect();

    let mut next: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (track_id, _kind) in kinds {
        let (order, order_repairs) = recompute_track_order(timeline, &track_id, op);
        repairs.extend(order_repairs);
        next.insert(track_id, order);
    }

    // 顺序真的变了就必须可见（P6 属性：状态变了不能没有 RepairNotice）。
    // 反过来，"把片段移到它本来就在的位置"不产生任何提示 ——
    // 噪声会让用户对真正的提示失去敏感。
    for (track_id, new_order) in &next {
        let old_order = timeline.sequences.get(track_id);
        if old_order != Some(new_order) {
            let before = old_order.cloned().unwrap_or_default().join(",");
            repairs.push(RepairNotice::with_diff(
                op.id.clone(),
                "sequence_order_changed",
                format!("轨道 {track_id} 的片段顺序已调整（位置随之派生）"),
                before,
                new_order.join(","),
            ));
        }
    }

    timeline.sequences = next;
}

/// 时间型轨道的**规范化布局**：位置是 `(意图, 时长, clip_id)` 的纯函数（B-52）。
///
/// 算法：把该轨的活片段按 `(位置意图, clip_id)` 升序扫一遍，每个片段落在
/// `max(意图, 上一个片段的结束点)`。三条性质都从这一条推出来：
///
/// - **不重叠**：`start >= cursor` 恒成立；
/// - **尊重用户意图**：不冲突时片段就停在用户放的地方（而不是"被推到最后"）；
/// - **与到达顺序无关**：输入只由 LWW 决定的意图与时长、以及活片段集合构成，
///   函数本身无状态 ⇒ 同一 op 集合必然得到同一布局。
///
/// # 与旧实现（`push_back_from`）的区别 —— 旧实现正是 B-52 的成因
///
/// 旧版按**当前** `start` 排序，且**只推后**（`start < limit ⇒ start = limit`）。
/// 于是"被推后过"这件事被写进了状态：它单调、且没有任何 op 能撤销它，终态因此
/// 取决于推后按什么顺序发生；两端各自停在"自己那个合法的固定点"上。
/// 新版每次都从**意图**重算，`start` 完全可重写 —— 顺移的成因消失后片段会
/// **回到意图位置**，并产出 `overlap_released` 可见记录（P6：状态变了必须可见）。
///
/// `pivot` 只用于修复项的文案（是谁的编辑触发了这次重算），不参与判定。
fn pack_timed_track(
    timeline: &mut Timeline,
    track_id: &str,
    pivot: &str,
    op: &Op,
    repairs: &mut Vec<RepairNotice>,
) {
    let Some(kind) = track_kind(timeline, track_id) else {
        return;
    };
    if kind != TrackKind::Timed {
        return;
    }
    let mut order: Vec<(Rational, String)> = timeline
        .clips
        .values()
        .filter(|c| c.track_id == track_id && !c.is_deleted())
        .map(|c| (timeline.placement_intent(c), c.clip_id.clone()))
        .collect();
    order.sort();
    let frame = timeline.project.frame_duration();

    let mut cursor: Option<Rational> = None;
    for (intent, clip_id) in order {
        // 先把这段需要的信息取完、释放对 clips 的借用，再写回与推入修复项。
        let duration = match timeline.clips.get(&clip_id).map(Clip::duration) {
            Some(Some(d)) if !d.is_non_positive() => d,
            _ => frame,
        };
        // `max(意图, 上一个结束点)`：cursor 比意图大 ⇒ 被前一段挤开（推后）；
        // 否则就落在意图上（可能是**往前**回到意图 —— 那说明挤开它的那段没了）。
        let target = match cursor {
            Some(limit) if limit > intent => limit,
            _ => intent,
        };
        let before = timeline.clips.get(&clip_id).map(|c| c.start);
        if before != Some(target) {
            if let Some(clip) = timeline.clips.get_mut(&clip_id) {
                clip.start = target;
            }
            // 两个方向都必须是**可见**的，但**不许**共用一个规则名：向前挪却说
            // "重叠推后"会把用户读到成因搞错（"我的片段为什么自己往前跑了"）。
            let pushed_back = before.is_some_and(|b| b < target);
            repairs.push(RepairNotice {
                op_id: op.id.clone(),
                rule: if pushed_back {
                    "overlap_push_back"
                } else {
                    "overlap_released"
                }
                .to_string(),
                message: if pushed_back {
                    format!(
                        "片段 {clip_id} 与前一片段重叠（含由 {pivot} 触发的顺移），已推后到 {target:?}"
                    )
                } else {
                    format!(
                        "片段 {clip_id} 前面不再有重叠（由 {pivot} 解除），已回到它的意图位置 {target:?}"
                    )
                },
                before: format!("{before:?}"),
                after: format!("{target:?}"),
            });
        }
        cursor = target.checked_add(duration);
    }

    // **墓碑片段也要规范化**（这一步是 B-52 复现场里剩下的最后 50 行差异）。
    //
    // 墓碑片段不参与布局（不占时间、不推别人），但 `Clip::start` 仍然写在状态指纹里。
    // 留着"删除那一刻的历史位置"就等于把到达顺序留在了状态里 —— 实测：布局改成
    // 意图驱动的纯函数之后，两份指纹**只剩**墓碑片段的 `start` 不同（活片段 155/155
    // 逐字段相同）。规范化到**意图**是确定性的（意图由 LWW 决定），而且信息量最大：
    // 回收窗口内它仍然表达"这个片段原本在哪"。
    //
    // 可见性：这一步真的改动状态时产出 `tombstone_position_canonicalized` ——
    // 不许有"状态变了却没有任何记录"的路径（P6）。
    let mut buried: Vec<String> = timeline
        .clips
        .values()
        .filter(|c| c.track_id == track_id && c.is_deleted())
        .map(|c| c.clip_id.clone())
        .collect();
    buried.sort();
    for clip_id in buried {
        let before = timeline.clips.get(&clip_id).map(|c| c.start);
        let intent = timeline
            .clips
            .get(&clip_id)
            .map(|c| timeline.placement_intent(c));
        let (Some(before), Some(intent)) = (before, intent) else {
            continue;
        };
        if before == intent {
            continue;
        }
        if let Some(clip) = timeline.clips.get_mut(&clip_id) {
            clip.start = intent;
        }
        repairs.push(RepairNotice {
            op_id: op.id.clone(),
            rule: "tombstone_position_canonicalized".to_string(),
            message: format!(
                "片段 {clip_id} 已删除、不再参与轨道布局，它的位置已规范化到 {intent:?}（它最后的意图位置）"
            ),
            before: format!("{before:?}"),
            after: format!("{intent:?}"),
        });
    }
}

/// 对**所有**时间型轨道重算一次布局。
///
/// 每次 op 生效之后都会跑（唯一调用点在 `apply_operation`）。**覆盖完整**是这条修复的
/// 关键：布局的输入是全部活片段的意图与时长，只重算"本次被碰到的轨道"会留下陈旧布局 ——
/// 那正是 B-52 的成因之一（最后一次重算发生在哪条 op 上被固化了）。
fn pack_all_timed(timeline: &mut Timeline, op: &Op, repairs: &mut Vec<RepairNotice>) {
    let timed: Vec<String> = timeline
        .tracks
        .values()
        .filter(|t| t.kind == TrackKind::Timed)
        .map(|t| t.track_id.clone())
        .collect();
    let pivot = op.id.clock.actor.clone();
    for track_id in timed {
        pack_timed_track(timeline, &track_id, &pivot, op, repairs);
    }
}

/// 对整条时间线跑一次重叠修复。日构建与长跑用它做"状态合法性体检"。
///
/// 它现在与"每次 op 生效后的布局重算"共用同一个函数（[`pack_timed_track`]），
/// 因此体检结果与在线布局**必然一致** —— 不会出现"体检说合法、在线却不合法"
/// 这种两套真相。返回的修复项表示"这次体检真的改动了什么"（已规范化的状态返回空）。
pub fn repair_overlaps(timeline: &mut Timeline, op_id: &OpId) -> Vec<RepairNotice> {
    let mut repairs = Vec::new();
    let synthetic = Op {
        id: op_id.clone(),
        room_id: String::new(),
        deps: Vec::new(),
        model_version: timeline.project.model_version.clone(),
        kind: Operation::SetTrack(SetTrackOp {
            track: Track {
                track_id: String::new(),
                kind: TrackKind::Timed,
                index: 0,
                locked: false,
                owner_hint: None,
            },
        }),
    };
    let timed: Vec<String> = timeline
        .tracks
        .values()
        .filter(|t| t.kind == TrackKind::Timed)
        .map(|t| t.track_id.clone())
        .collect();
    for track_id in timed {
        pack_timed_track(timeline, &track_id, "体检", &synthetic, &mut repairs);
    }
    repairs
}

/// 幂等与收敛自检：对同一组 op 以给定顺序重放，返回最终状态指纹。
///
/// 这是 L2/L3 门禁的最小工具：把同一组 op 用**不同顺序**喂进来，指纹必须相同。
#[must_use]
pub fn replay_fingerprint(project: crate::timeline::Project, ops: &[Op]) -> String {
    let mut store = crate::timeline::TimelineStore::new(project, "replayer");
    for op in ops {
        let _ = store.apply(op);
    }
    store.state_fingerprint()
}

/// 解析某轨道上全部片段的锚点（**只读**，不改状态）。
///
/// 这是"锚点解析"对外的唯一入口：场景驱动的 `resolved.*` 断言、UI 的布局诊断、
/// 审计的事后解释都走它，而不是各自重算一遍（§1.1 规则唯一定义处）。
/// 返回按 `clip_id` 有序的结果，保证输出确定。
#[must_use]
pub fn resolve_track_anchors(
    timeline: &Timeline,
    track_id: &str,
) -> Vec<(String, AnnotatedAnchor)> {
    let members: BTreeSet<String> = timeline
        .clips
        .values()
        .filter(|c| c.track_id == track_id)
        .filter(|c| match &c.tombstone {
            None => true,
            Some(t) => t.policy == DeletePolicy::Recycle,
        })
        .map(|c| c.clip_id.clone())
        .collect();

    members
        .iter()
        .filter_map(|clip_id| {
            let clip = timeline.clips.get(clip_id)?;
            Some((
                clip_id.clone(),
                timeline.resolve_anchor(&clip.anchor, Some(clip_id.as_str()), &members),
            ))
        })
        .collect()
}

/// 未被任何 op 引用、也没被删除的"孤儿"片段 id 集合（配合投影前体检用）。
#[must_use]
pub fn orphan_clips(timeline: &Timeline) -> BTreeSet<String> {
    let mut referenced: BTreeSet<String> = BTreeSet::new();
    for ids in timeline.sequences.values() {
        for id in ids {
            referenced.insert(id.clone());
        }
    }
    timeline
        .clips
        .keys()
        .filter(|id| !referenced.contains(*id))
        .cloned()
        .collect()
}

/// 构造一个最小的可收敛时间线（纵切骨架与测试共用）。
///
/// # 为什么初始化用固定的 `lamport = 1`
///
/// 骨架的两条建轨 op 是**每端都会独立生成**的引导操作，它们不该占用 lamport 空间。
/// 早先这里用 `store.next_op_id()`，于是骨架耗费了 lamport 1 与 2 —— 而测试自己
/// 构造的 op 也从 lamport 1 起，两个 opId 的 `(actor, seq)` 撞在一起，
/// 后半条被幂等层判成 `Duplicate` 静默丢掉。那是测试在骗自己：断言"插入成功"，
/// 其实压根没插进去。
///
/// 现在：引导 op 用 `(lamport=1, seq=0..1)`，seed 让后续 `next_op_id()` 从 lamport 1 之上
/// 继续；测试自造的 op 通常从 lamport 1 起，但它们的 `seq` 从 1 起，且**内容不同**，
/// 因此不会与引导 op 冲突。真正的纪律是：**引导操作必须与业务操作在时钟上可区分**。
#[must_use]
pub fn skeleton_timeline(actor: &str) -> crate::timeline::TimelineStore {
    use crate::operations::{Operation, SetTrackOp};

    let project = crate::timeline::Project::empty("proj-skeleton", "纵切骨架");
    let mut store = crate::timeline::TimelineStore::new(project, actor);
    let model_version = store.timeline.project.model_version.clone();

    let mut track = Track {
        track_id: "track-video-1".to_string(),
        kind: TrackKind::Sequence,
        index: 1,
        locked: false,
        owner_hint: None,
    };
    // 引导 op 走 `bootstrap_op`：不消耗本地时钟序列，避免与业务 op 的 seq 冲突。
    let op = bootstrap_op(
        &store,
        1,
        0,
        model_version.clone(),
        Operation::SetTrack(SetTrackOp {
            track: track.clone(),
        }),
    );
    let _ = store.apply(&op);

    track.track_id = "track-audio-1".to_string();
    track.kind = TrackKind::Timed;
    track.index = 2;
    let op = bootstrap_op(
        &store,
        1,
        1,
        model_version,
        Operation::SetTrack(SetTrackOp { track }),
    );
    let _ = store.apply(&op);
    store
}

/// 生成一条"引导 op"：带固定时钟与**固定的引导 actor**，不推进本地时钟序列。
///
/// 用途仅限"每端都需要的初始结构"（建轨、建默认工程）。业务 op 必须走
/// [`crate::TimelineStore::next_op_id`]，否则会破坏"本地 seq 单调且唯一"的语义。
///
/// 为什么 actor 也要固定成 [`BOOTSTRAP_ACTOR`]：引导 op 是"每端都会独立生成、
/// 内容相同"的操作，两端之间不会互相传输它们。若它们占用真实 actor 的 `(actor, seq)`
/// 空间，就会与业务 op 的幂等键冲突（实测中表现为业务 op 被判 `Duplicate` 静默丢弃）。
/// 幂等键的作用域必须是**真实参与者**，引导操作不属于任何参与者。
fn bootstrap_op(
    store: &crate::timeline::TimelineStore,
    lamport: u64,
    seq: u64,
    model_version: String,
    kind: Operation,
) -> Op {
    let _ = store; // 引导 op 不读 store，保留参数是为了调用点对称，便于将来加"引导阶段"标记
    Op {
        id: OpId::new(LogicalClock::new(lamport, BOOTSTRAP_ACTOR, seq)),
        room_id: SKELETON_ROOM.to_string(),
        deps: Vec::new(),
        model_version,
        kind,
    }
}

/// 引导操作的 actor 标识。见 [`bootstrap_op`] 的说明。
pub const BOOTSTRAP_ACTOR: &str = "__bootstrap__";

/// 逻辑时钟全序比较（供同步层与测试共用）。
#[must_use]
pub fn clock_total_order(a: &LogicalClock, b: &LogicalClock) -> std::cmp::Ordering {
    a.cmp(b)
}

/// 房间号常量：纵切骨架只有一个房间。
pub const SKELETON_ROOM: &str = "room-skeleton";
