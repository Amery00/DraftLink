//! 时间线状态 + 派生引擎 + 约束修复器。
//!
//! 三条不可妥协的性质（违反其一，协同结论全部失效）：
//! 1. **apply 必须幂等**：同一 opId 重复投递只生效一次（WS2-02）。
//! 2. **收敛与到达顺序无关**：同一 op 集合，任意到达顺序 → 相同状态（VS-01 / L2）。
//! 3. **修复必须可见**：任何对用户意图的改动都要产出 `RepairNotice`，绝不静默（§1.2）。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::operations::Op;
use crate::time::{LogicalClock, OpId, OpKey, Rational};
use crate::types::{
    logical_ticks_from_millis, Anchor, AnnotatedAnchor, Clip, DeletePolicy, DerivedSpan,
    ResolutionVia, Track, TrackKind,
};

/// 锚点目标的可用性（[`Timeline::resolve_anchor`] 的内部判定结果）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnchorUsability {
    /// 存活。
    Alive,
    /// 墓碑，但回收窗口（逻辑 tick 上界）仍开着。
    Recyclable,
    /// 不存在 / `Eager` 墓碑 / 窗口已关。
    Unusable,
}

/// 工程（模型版本决定存量工程能否打开，手册 §6.1）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// 工程 id。
    pub project_id: String,
    /// 工程名。
    pub name: String,
    /// 模型版本。
    pub model_version: String,
    /// 帧率。一个工程一个帧率，代理与投影统一（§4、§8-11）。
    pub frame_rate: Rational,
    /// 分辨率宽。
    pub resolution_width: u32,
    /// 分辨率高。
    pub resolution_height: u32,
    /// 色彩空间，如 `bt709`。
    pub color_space: String,
}

impl Project {
    /// 空工程（纵切骨架的起点：一个空时间线）。
    #[must_use]
    pub fn empty(project_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            project_id: project_id.into(),
            name: name.into(),
            model_version: env!("CARGO_PKG_VERSION").to_string(),
            // 29.97：故意选非整数帧率当默认值，逼着实现不许用浮点。
            // 必须走 frames_per_second 而不是裸的 30000/1001 —— 后者没折算微秒基准，
            // 会让"一帧多长"和"第几帧"差 100 万倍（见 Rational 的单位纪律）。
            frame_rate: Rational::frames_per_second(30_000, 1001)
                .unwrap_or_else(|| Rational::micros(33_367)),
            resolution_width: 1920,
            resolution_height: 1080,
            color_space: "bt709".to_string(),
        }
    }

    /// 一帧的时长。修复规则要用，必须精确。
    #[must_use]
    pub fn frame_duration(&self) -> Rational {
        Rational::frame_duration(self.frame_rate).unwrap_or(Rational::micros(1))
    }
}

/// 时间线：轨道顺序 + 片段表。
///
/// 内部用 `BTreeMap` / `BTreeSet` 而不是 `HashMap`：迭代顺序必须**确定**，
/// 否则"状态哈希相同"这件事就变成运气，L2 收敛测试会变成随机失败（§4.2 第 4 条）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    /// 工程设置。
    pub project: Project,
    /// 轨道，按 index 有序。
    pub tracks: BTreeMap<u32, Track>,
    /// 片段表。
    pub clips: BTreeMap<String, Clip>,
    /// 序列型轨道的顺序真相：track_id -> 有序 clip_id 列表。
    pub sequences: BTreeMap<String, Vec<String>>,
    /// **时间型轨道上"用户把片段放在哪"**：clip_id -> 位置意图（B-52）。
    ///
    /// # 为什么必须与 `Clip::start` 分开存
    ///
    /// `Clip::start` 是**派生结果**：重叠推后（`overlap_push_back`）会改写它，
    /// 而推后是**单调**的。如果把它同时当作"用户意图"，一次推后会永久污染意图，
    /// 于是终态取决于"推后发生过几次、按什么顺序发生"—— 实测症状就是 B-52：
    /// 同一 op 集合，网络到达顺序与审计顺序落到了**两份都合法、但不相同**的布局。
    ///
    /// 拆开之后有两条性质：
    /// 1. **意图是真相、位置是派生**（与 `sequences` 同一条纪律：可派生的东西不许当真相）；
    /// 2. 布局是 `(意图, 时长, clip_id)` 的**纯函数** —— 因此与到达顺序无关。
    ///
    /// 写入时机只有两处（都在 `apply.rs`）：插入到时间型轨道（取载荷的 `start`）、
    /// 移动到时间型轨道（取 `to_start`）。两者都走 LWW（`place_clock`），因此
    /// 同一组 op 必然收敛到同一份意图。
    ///
    /// **缺失即退化**：快照 / `.dlproj` / 早期数据里的片段没有意图记录，此时把
    /// `Clip::start` 当作意图读（对载入的数据来说，它就是唯一的意图表达）。
    /// 注意**不回填**这张表 —— 回填会把"读到的那一刻的位置"写成意图，
    /// 而那一刻的位置正是随到达顺序变化的派生结果。
    #[serde(default)]
    pub placement_intents: BTreeMap<String, Rational>,
    /// **效果意图**（WS4-03 / CHG-2026-006）：`intent_id` → 意图。
    ///
    /// 它是**结构的一部分**（因此在指纹里、也要进快照）："这里需要一个卡点转场"
    /// 是剪辑师的编辑内容，不是某一端的本地标注 —— 丢掉它，效果师就不知道要做什么。
    ///
    /// 用 `BTreeMap`（有序）而不是 `HashMap`：指纹必须稳定（两端对同一组 op 必须得到
    /// 同一个指纹），而 map 的迭代顺序是收敛判定的前提。
    #[serde(default)]
    pub effect_intents: BTreeMap<String, crate::types::EffectIntent>,
    /// **已删除的效果意图的"删除时钟"**（墓碑，CHG-2026-006）。
    ///
    /// # 为什么必须有它（这是 L2 属性当场判出来的，不是设计时想到的）
    ///
    /// 第一版实现把"删除一条还不存在的意图"当成**暂缓**（`Rejected`）。属性测试 P1
    /// 立刻给出反例：同一组 op（`Set i0` + `Remove i0`）在正序与交错序下
    /// **收敛到不同状态**（一个有一条意图、一个没有）—— 因为"暂缓后何时重放"
    /// 取决于到达顺序。也就是说：**"删一条别人还没写的意图"这件事必须留下痕迹**，
    /// 否则它就是一个顺序相关的操作。
    ///
    /// 正确语义是 LWW 元素集合：删除带自己的时钟，写与删按**时钟全序**决胜。
    /// 于是墓碑**必须参与状态指纹** —— "被删过"与"从没存在过"在将来遇到一条
    /// 更旧的写入时**结果不同**（前者挡住，后者放行）。
    ///
    /// 值 = 删除那一次的时钟（同一条 id 取最大者）。
    #[serde(default)]
    pub effect_intent_tombstones: BTreeMap<String, LogicalClock>,
    /// **批注**（WS5-04 / CHG-2026-008）：`comment_id` → 批注。
    ///
    /// 它同样是**协同状态的一部分**（因此在指纹里、也进 `.dlproj`）：丢掉一条批注，
    /// 别人就永远看不到那条意见。但它与效果意图有一处**刻意的不同**：
    /// **不参与投影** —— 投影器不读这一列，批注永远不会出现在交付出去的剪映草稿里。
    /// 那条边界有判据盯着（见 `crates/jianying` 的"批注不进交付物"判据）。
    #[serde(default)]
    pub comments: BTreeMap<String, crate::types::Comment>,
    /// **已删除批注的"删除时钟"**（墓碑，CHG-2026-008）。
    ///
    /// 理由与 [`Timeline::effect_intent_tombstones`] 逐字相同：删除也是写入，
    /// 与写入按逻辑时钟全序决胜；没有墓碑时"删一条还没写到的批注"会变成顺序相关的操作
    /// （同一条 `Set` + `Remove` 在正序/交错序下收敛到不同状态）。
    #[serde(default)]
    pub comment_tombstones: BTreeMap<String, LogicalClock>,
    /// 派生引擎版本，每次结构变化自增。
    pub derivation_revision: u64,
    /// 本副本当前**观测到的最大 lamport**。
    ///
    /// # 为什么它必须在模型里，而不是驱动层的一个计数器
    ///
    /// 回收窗口的关闭判据是"逻辑时钟上界"：观测到的最大 lamport 超过
    /// `删除 op 的 lamport + 窗口毫秒数`（协议常量 1 tick / ms）即窗口关闭
    /// （见 `tests/timeline-scenarios/README.md` §2.1）。
    /// 也就是说，**回收区什么时候失效，是模型语义的一部分**，不是某个驱动的实现细节。
    /// 放在模型里，服务端 / SimClient / 桌面端就共享同一套判据。
    ///
    /// **更新时间**：只在 [`crate::TimelineStore::apply`] 里随 op 到达推进，
    /// 绝不由 wall clock 或派生过程驱动。**被拒绝的 op 也会推进它** —— 因为"见过"
    /// 与"生效"是两件事：窗口按前者关闭。
    ///
    /// **不参与状态指纹**：它是单调记账，不是时间线状态（见 [`Timeline::state_fingerprint`]）。
    ///
    /// ⚠️ **已知缺口（B1）**：窗口"从开到关"这件事目前**不会**产出 `RepairNotice`
    /// —— 因为那一刻没有任何 op 到达，而没有 op 就没有可归属的可见化载体。
    /// 阶段 0 的处置：`resolve_anchor` 的 `via`（`recycle` / `fallback_boundary`）
    /// 是**可查询**的，用例驱动与 UI 读它；真正把"窗口关闭"变成一条实时通知
    /// 需要窗口到期事件的载体，属 B1（登记在 `docs/process/known-gaps.md` 的 G-29 补充项）。
    pub observed_lamport: u64,
}

impl Timeline {
    /// 空时间线。
    #[must_use]
    pub fn empty(project: Project) -> Self {
        Self {
            project,
            tracks: BTreeMap::new(),
            clips: BTreeMap::new(),
            sequences: BTreeMap::new(),
            placement_intents: BTreeMap::new(),
            effect_intents: BTreeMap::new(),
            effect_intent_tombstones: BTreeMap::new(),
            comments: BTreeMap::new(),
            comment_tombstones: BTreeMap::new(),
            derivation_revision: 0,
            observed_lamport: 0,
        }
    }

    /// 片段在**时间型轨道**上的位置意图（用户最后一次把它放在哪）。
    ///
    /// 缺失时退化为当前 `start`：那是快照 / 早期数据 / 尚未记录意图的片段唯一
    /// 表达出来的意图。**只读**，不做回填（见 [`Timeline::placement_intents`]）。
    #[must_use]
    pub fn placement_intent(&self, clip: &Clip) -> Rational {
        self.placement_intents
            .get(&clip.clip_id)
            .copied()
            .unwrap_or(clip.start)
    }

    /// 某轨道上**未删除**的片段，**按其语义真相排序**：
    /// - 序列型：按 `sequences` 里的顺序（顺序为真相）；
    /// - 时间型：按 `start`，平局用 clip_id 决胜（位置为真相，且必须确定）。
    #[must_use]
    pub fn ordered_clips(&self, track_id: &str, kind: TrackKind) -> Vec<&Clip> {
        match kind {
            TrackKind::Sequence => self
                .sequences
                .get(track_id)
                .map(|ids| {
                    ids.iter()
                        .filter_map(|id| self.clips.get(id))
                        .filter(|c| !c.is_deleted())
                        .collect()
                })
                .unwrap_or_default(),
            TrackKind::Timed => {
                let mut v: Vec<&Clip> = self
                    .clips
                    .values()
                    .filter(|c| c.track_id == track_id && !c.is_deleted())
                    .collect();
                v.sort_by(|a, b| {
                    a.start
                        .cmp(&b.start)
                        .then_with(|| a.clip_id.cmp(&b.clip_id))
                });
                v
            }
        }
    }

    /// 解析一个片段的锚点：返回目标、偏向与**解析路径**。
    ///
    /// 这是锚点解析规则的**唯一实现**（定序、用例驱动、UI 布局都读它，不各写一遍）。
    /// 规则逐条对应 `tests/timeline-scenarios/README.md` §2.1：
    ///
    /// 1. `clip_id` 为空 → 轨道头（`before == true`）/ 轨道尾，via `boundary`；
    /// 2. 目标存活 → 就用它，via `anchor`；
    /// 3. 目标是 **回收窗口内**的墓碑 → 仍然可以用（回收区的定义），via `recycle`；
    /// 4. 否则回溯 `fallback_anchor`：可用则 via `fallback`（**沿用原偏向**）；
    ///    不可用则落到轨道端点，via `fallback_boundary`。
    ///
    /// **窗口关闭的判据**是逻辑时钟上界，不是 wall clock：
    /// `observed_lamport <= 删除 lamport + 窗口 tick 数` 即窗口仍开。
    ///
    /// `members` 是"同一轨道上参与定序的片段集合"。传进来而不是在函数里现算，
    /// 是为了让调用方（定序器）与断言方（驱动）对"成员"的定义**必然一致** ——
    /// 两处各算一次集合，迟早会出现"解析得到目标但目标不在成员里"的鬼状态。
    #[must_use]
    pub fn resolve_anchor(
        &self,
        requested: &Anchor,
        self_id: Option<&str>,
        members: &BTreeSet<String>,
    ) -> AnnotatedAnchor {
        let observed = self.observed_lamport;

        // 第 1 条：原锚点没有具体目标 → 直接落到轨道端点，不走 fallback。
        let Some(first) = requested.clip_id.clone() else {
            return AnnotatedAnchor {
                target: None,
                before: requested.before,
                via: ResolutionVia::Boundary,
                requested: requested.clone(),
            };
        };

        // 自锚点（锚到自己）不是语义，是数据错误：当作"解析不到"，走 fallback/端点。
        let mut cursor = requested.clone();
        if self_id == Some(first.as_str()) {
            cursor.clip_id = None;
        }
        let mut via_fallback = false;
        // 回溯链上限 = "记录数 + 1"：防环，不是性能考虑。
        let max_hops = self.clips.len().saturating_add(1).max(1);

        for hop in 0..=max_hops {
            let Some(target) = cursor.clip_id.clone() else {
                break;
            };
            if members.contains(target.as_str()) {
                match self.anchor_usability(&target, observed) {
                    AnchorUsability::Alive => {
                        return AnnotatedAnchor {
                            target: Some(target),
                            before: cursor.before,
                            via: if via_fallback {
                                ResolutionVia::Fallback
                            } else {
                                ResolutionVia::Anchor
                            },
                            requested: requested.clone(),
                        };
                    }
                    AnchorUsability::Recyclable => {
                        // 回收窗口内仍占据顺序槽位 —— 并发插入因此找得到锚点。
                        return AnnotatedAnchor {
                            target: Some(target),
                            before: cursor.before,
                            via: if via_fallback {
                                ResolutionVia::Fallback
                            } else {
                                ResolutionVia::Recycle
                            },
                            requested: requested.clone(),
                        };
                    }
                    AnchorUsability::Unusable => {}
                }
            }
            // 第 4 条：回溯 `fallback_anchor`（沿用原偏向）。
            let fallback = cursor.fallback_anchor.clone();
            if hop == max_hops {
                break;
            }
            match fallback {
                Some(fb) if Some(fb.as_str()) != self_id => {
                    via_fallback = true;
                    cursor.clip_id = Some(fb);
                    cursor.fallback_anchor = None;
                }
                _ => {
                    cursor.clip_id = None;
                }
            }
        }

        // 解析不到任何具体目标：落到轨道端点。若原先有目标，说明是**降级**，必须可见。
        AnnotatedAnchor {
            target: None,
            before: requested.before,
            via: if requested.clip_id.is_some() {
                ResolutionVia::FallbackBoundary
            } else {
                ResolutionVia::Boundary
            },
            requested: requested.clone(),
        }
    }

    /// 该片段此刻能否作为锚点目标（见 [`Self::resolve_anchor`] 的第 2/3 条）。
    fn anchor_usability(&self, clip_id: &str, observed_lamport: u64) -> AnchorUsability {
        match self.clips.get(clip_id) {
            None => AnchorUsability::Unusable,
            Some(clip) => match &clip.tombstone {
                None => AnchorUsability::Alive,
                Some(t) => {
                    if t.policy == DeletePolicy::Recycle
                        && observed_lamport
                            <= t.deleted_at
                                .lamport
                                .saturating_add(logical_ticks_from_millis(t.recycle_window_ms))
                    {
                        AnchorUsability::Recyclable
                    } else {
                        AnchorUsability::Unusable
                    }
                }
            },
        }
    }

    /// 派生：算出某轨道上每个片段的位置（§1.1 派生引擎）。
    ///
    /// 序列型轨道：位置 = 前序片段时长之和（**顺序是真相，位置是结果**）。
    /// 时间型轨道：位置 = `clip.start`（**位置是真相，顺序是结果**）。
    #[must_use]
    pub fn derive_track(&self, track_id: &str) -> Vec<(String, DerivedSpan)> {
        let Some(track) = self.tracks.values().find(|t| t.track_id == track_id) else {
            return Vec::new();
        };
        let clips = self.ordered_clips(track_id, track.kind);
        let mut cursor = Rational::ZERO;
        let mut out = Vec::with_capacity(clips.len());
        for clip in clips {
            let duration = clip.duration().unwrap_or(Rational::ZERO);
            let start = match track.kind {
                TrackKind::Sequence => cursor,
                TrackKind::Timed => clip.start,
            };
            out.push((
                clip.clip_id.clone(),
                DerivedSpan {
                    start,
                    duration,
                    revision: self.derivation_revision,
                },
            ));
            let next = start.checked_add(duration).unwrap_or(cursor);
            cursor = match track.kind {
                TrackKind::Sequence => next,
                TrackKind::Timed => cursor.max(next),
            };
        }
        out
    }

    /// 全时间线的派生快照。用于两端比对"看起来是否一致"。
    #[must_use]
    pub fn derive_all(&self) -> BTreeMap<String, BTreeMap<String, DerivedSpan>> {
        let mut out = BTreeMap::new();
        for track in self.tracks.values() {
            let derived: BTreeMap<String, DerivedSpan> =
                self.derive_track(&track.track_id).into_iter().collect();
            out.insert(track.track_id.clone(), derived);
        }
        out
    }

    /// 收敛判定的可比摘要。
    ///
    /// **只包含状态真相，不包含派生结果** —— 派生结果由真相确定，把它算进摘要
    /// 只会让"其实已收敛"的两端被判为不同。
    #[must_use]
    pub fn state_fingerprint(&self) -> String {
        let mut s = String::new();
        // 注意 `observed_lamport` **不在指纹里**，这不是遗漏而是判定：
        // 它是"副本见过什么"的单调记账，不是"时间线是什么"的状态。把记账算进指纹会让
        // "同一条被拒绝的 op 是否到达过"改变收敛判定 —— 而拒绝的 op 恰恰**不允许**改变状态。
        // 回收窗口的开合会影响**将来的定序**，所以窗口规则必须随 op 到达而更新；
        // 但两个已收敛的副本对同一组 op 必然观测到同一个最大值，因此"窗口不一致"这种
        // 真实分歧必然伴随**可锚定集合**的不同，而那已经在 `C|`/`S|` 记录里体现。
        for (idx, track) in &self.tracks {
            s.push_str(&format!(
                "T|{idx}|{}|{:?}|{}|{}\n",
                track.track_id,
                track.kind,
                track.locked,
                track.owner_hint.as_deref().unwrap_or("")
            ));
        }
        for (id, clip) in &self.clips {
            let deleted = clip
                .tombstone
                .as_ref()
                .map(|t| t.deleted_by.as_str())
                .unwrap_or("");
            s.push_str(&format!(
                "C|{id}|{}|{}|{:?}|{:?}|{:?}|{:?}|deleted:{deleted}\n",
                clip.track_id,
                clip.asset_id,
                clip.source_in,
                clip.source_out,
                clip.anchor,
                clip.start
            ));
            // 定序身份时钟（`order_clock`）参与指纹：它是"并发插入同一锚点时谁在前"
            // 的决胜依据，因此是顺序真相的一部分，不是装饰。
            s.push_str(&format!(
                "O|{id}|{}\n",
                clip.order_clock
                    .as_ref()
                    .map(|c| format!("{}.{}.{}", c.lamport, c.actor, c.seq))
                    .unwrap_or_default()
            ));
            // **位置意图**（B-52）也参与指纹：它才是时间型轨道上"位置"的真相，
            // 而 `C|` 里的 `start` 只是它的派生结果。只比派生结果的话，
            // "两端意图不同、但此刻派生结果碰巧相同"会被误判成收敛 ——
            // 下一次编辑就会把分歧暴露出来（那正是 B-52 的形态）。
            if let Some(intent) = self.placement_intents.get(id) {
                s.push_str(&format!("I|{id}|{intent:?}\n"));
            }
            for p in &clip.properties {
                // 指纹里包含 "seq"：只写 lamport+actor 是不够的 —— (lamport, actor) 相同
                // 但 seq 不同的两次写入是不同的写入，漏掉 seq 会让"两端其实不同"被判成
                // 收敛（那正是 §5.2 里"静默覆盖用户剪辑"最隐蔽的形态）。
                s.push_str(&format!(
                    "P|{id}|{}|{}|{}.{}.{}\n",
                    p.key, p.value, p.last_write.lamport, p.last_write.actor, p.last_write.seq
                ));
            }
        }
        for (track_id, ids) in &self.sequences {
            s.push_str(&format!("S|{track_id}|{}\n", ids.join(",")));
        }
        // **效果意图也在指纹里**（CHG-2026-006）：它是编辑内容，不是某一端的本地标注。
        // 不含它就会出现"两端结构不同却判为收敛"——而下一个导出的人会少看到一条要做的效果。
        // `kind`/`label` 都进指纹：改写别人的意图也必须被看见（LWW 只会让**最后一次**写入生效，
        // 但"最后写入的是哪一份"本身必须参与收敛判定）。
        for (intent_id, intent) in &self.effect_intents {
            s.push_str(&format!(
                "E|{intent_id}|{}|{}|{:?}|{:?}|{}|{}\n",
                intent.kind,
                intent.label,
                intent.at,
                intent.duration,
                intent.track_id.as_deref().unwrap_or(""),
                // **写入时钟也在指纹里**：它决定"将来哪一次写入会赢"，
                // 而"谁赢了"是状态的一部分（与 `P|` 行里带 `last_write` 同一个理由）。
                intent
                    .last_write
                    .as_ref()
                    .map(|c| format!("{}.{}.{}", c.lamport, c.actor, c.seq))
                    .unwrap_or_default()
            ));
        }
        // 墓碑也在指纹里：见 `effect_intent_tombstones` 的文档（"删过"与"没存在过"不同）。
        for (intent_id, removed_at) in &self.effect_intent_tombstones {
            s.push_str(&format!(
                "X|{intent_id}|{}.{}.{}\n",
                removed_at.lamport, removed_at.actor, removed_at.seq
            ));
        }
        // **批注也在指纹里**（CHG-2026-008）：它同样是协同状态 —— 两端"批注不同"
        // 却判为收敛，会让下一次导出/评审少看到一条意见。正文、位置、挂靠与待办态
        // 全部进指纹：任何一项被改写都必须被看见。
        for (comment_id, comment) in &self.comments {
            s.push_str(&format!(
                "A|{comment_id}|{}|{}|{:?}|{:?}|{}|{}\n",
                comment.text,
                if comment.resolved { "resolved" } else { "open" },
                comment.at,
                comment.duration,
                comment.clip_id.as_deref().unwrap_or(""),
                comment
                    .last_write
                    .as_ref()
                    .map(|c| format!("{}.{}.{}", c.lamport, c.actor, c.seq))
                    .unwrap_or_default()
            ));
        }
        // 批注墓碑同样进指纹（"删过"与"没存在过"在遇到更旧写入时结果不同）。
        for (comment_id, removed_at) in &self.comment_tombstones {
            s.push_str(&format!(
                "AX|{comment_id}|{}.{}.{}\n",
                removed_at.lamport, removed_at.actor, removed_at.seq
            ));
        }
        s
    }

    /// 结构变化后推进派生版本。派生引擎版本会让"两端推导出的位置不同"这件事
    /// 变成可诊断的（而不是看起来像随机的数据错乱）。
    pub fn bump_revision(&mut self) {
        self.derivation_revision = self.derivation_revision.saturating_add(1);
    }
}

/// 修复项。**每一项都必须能被 UI 显示出来**（§1.2 修复可见化）。
///
/// 为什么 `rule` 是 `String` 而不是 `&'static str`：
/// `RepairNotice` 必须能**反序列化**（它要跨进程/跨网络送到 UI 与审计流），
/// 而 serde 无法把借用的 `&'static str` 从任意输入里反序列化出来
/// （需要 `'de: 'static`，不成立）。用 `&'static str` 的唯一好处是省一次分配，
/// 但代价是"这个类型根本不能 Deserialize" —— 那是拿架构换几字节，不划算。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairNotice {
    /// 触发修复的 op。
    pub op_id: OpId,
    /// 规则名，如 `zero_duration_to_one_frame`。
    ///
    /// 规则名是**契约**：UI 文案、审计检索、断言都依赖它，因此规则名一旦发布
    /// 不允许改名（改名等同于破坏下游）。新增规则是安全的。
    pub rule: String,
    /// 面向用户的中文说明。
    pub message: String,
    /// 修复前。
    pub before: String,
    /// 修复后。
    pub after: String,
}

impl RepairNotice {
    /// 构造。
    #[must_use]
    pub fn new(op_id: OpId, rule: &str, message: impl Into<String>) -> Self {
        Self {
            op_id,
            rule: rule.to_string(),
            message: message.into(),
            before: String::new(),
            after: String::new(),
        }
    }

    /// 带 before/after 的构造（修复可见化的完整形态）。
    #[must_use]
    pub fn with_diff(
        op_id: OpId,
        rule: &str,
        message: impl Into<String>,
        before: impl Into<String>,
        after: impl Into<String>,
    ) -> Self {
        Self {
            op_id,
            rule: rule.to_string(),
            message: message.into(),
            before: before.into(),
            after: after.into(),
        }
    }
}

/// 暂缓通知的**唯一构造处**（规则名是契约，只能定义一次）。
///
/// # 规则名为什么和"暂缓那一刻"的通知分开
///
/// 同一条 op 会有两种可观测状态，它们的**诊断含义不同**，混用一个规则名会让
/// 事后排查分不清"刚开始等"和"一直在等"：
///
/// - `op_deferred_missing_target`：该 op 是**本次** apply 被暂缓的（第一次等待）；
/// - `op_pending_missing_target`：重放一轮之后**仍然**在暂缓队列里（一直在等）。
///
/// 后者的价值在最坏情况下才显现：如果这条 op 依赖的插入**永远不会到达**
/// （发送方崩溃、op 被丢弃），旧实现会让它**无声无息地消失** ——
/// 既不在 `seen` 里、也不产出任何记录，只是永远躺在 `deferred` 里。
/// 那正是"改动迟迟不生效且无从解释"，是 §5.2 意义上最贵的形态。
///
/// 之所以要"重新产出"而不是"暂缓时记一次就够"：`RepairNotice` 是挂在 **op** 上的
/// （每条 op 对应一条记录），而"还在等"是一个**每轮都可能成立**的事实；
/// 只有每次都记，`repairs` 里才会有这条 op 仍然悬而未决的痕迹。
fn deferred_notice(op: &Op) -> RepairNotice {
    RepairNotice::with_diff(
        op.id.clone(),
        "op_deferred_missing_target",
        "该操作的目标此刻还不存在（很可能是它依赖的插入还没到达），已暂缓而不是丢弃；依赖补上后会重放",
        op.kind_name().to_string(),
        "deferred",
    )
}

/// 重放一轮后仍在等待的通知（见 [`deferred_notice`] 的说明）。
fn still_pending_notice(op: &Op) -> RepairNotice {
    RepairNotice::with_diff(
        op.id.clone(),
        "op_pending_missing_target",
        "该操作依赖的目标至今仍未到达，它仍被保留在暂缓队列里（不会被丢弃，但也还没生效）",
        op.kind_name().to_string(),
        "pending",
    )
}

/// op 的处置结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpStatus {
    /// 生效。
    Applied,
    /// 因幂等被跳过（重复投递，或"想做的是已经做过的事"）。拒绝也必须可见。
    Duplicate,
    /// **目标此刻不存在**（很可能它依赖的插入还没到达）：暂缓，并且**会重试**。
    ///
    /// 这一类是**可能被解决**的 —— 因此它进暂缓队列、每批投递之后重放；
    /// 被暂缓那一刻 `seen` 会被撤回（否则重放一进门就判幂等，永远推不动）。
    Rejected,
    /// **重试也不会成立**的拒绝（终局）：例如"替别人撤销"（静态地不合法）、
    /// 工程级属性写入（阶段 0 刻意不生效，需走变更单）。
    ///
    /// # 为什么要与 `Rejected` 分开（G-56：混在一起会让意图永远不清零）
    ///
    /// 旧实现把所有"没生效"都当成"目标还不存在 ⇒ 可重试"，于是终局拒绝的 op 会被
    /// **永久重试**：它待在暂缓队列里、服务端永远不回复"已接受"、客户端的待确认意图
    /// **永远不清零** —— 用户看到的是"改了没反应，而且一直在等"。
    /// 而"改工程帧率/分辨率"正是 B0 判据里剪辑师会做的事，所以他一定会撞上。
    ///
    /// 两者的区别是**判据性的**，不是措辞：`Rejected` 的 op 会随时间被解决，
    /// `Refused` 的 op **不会**。因此 `Refused` 必须：
    ///
    /// - **不**进暂缓队列（进去就是永久循环）；
    /// - **也**撤回 `seen`（与 `Rejected` 一样）—— 见下面 `apply` 里的说明：
    ///   保留它会让重投直接命中幂等、返回**空的** `Duplicate`，而服务端对 `seen`
    ///   里的键是回复"已接受"的 ⇒ 一条从未生效的 op 被报成成功；
    /// - 带着原因回到调用方 —— 让它把意图移出待确认队列并记下可见原因
    ///   （`ClientSession::refuse_intent`），而不是无限重试。
    Refused,
}

impl OpStatus {
    /// 是否"会随时间被解决"（应当进暂缓队列并重放）。
    #[must_use]
    pub const fn is_deferrable(self) -> bool {
        matches!(self, Self::Rejected)
    }

    /// 是否"重试也不会成立"（终局拒绝）。
    #[must_use]
    pub const fn is_terminal_refusal(self) -> bool {
        matches!(self, Self::Refused)
    }

    /// 是否算作"服务端已确认的世界里的一员"（`Refused` **不算**：它没有生效）。
    #[must_use]
    pub const fn is_confirmed(self) -> bool {
        matches!(self, Self::Applied | Self::Duplicate)
    }
}

/// apply 的结果。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplyOutcome {
    /// 处置。
    pub status: OpStatus,
    /// 修复项。
    pub repairs: Vec<RepairNotice>,
}

impl ApplyOutcome {
    /// 幂等命中：什么都没发生，也没有修复项。
    ///
    /// 提供这个构造器而不是让调用方手拼结构体，是因为"重复投递必须零副作用"
    /// 这条不变量值得有一个有名字的入口 —— 将来若加了别的记账字段，
    /// 只需要改这里一处都不会漏。
    #[must_use]
    pub fn duplicate() -> Self {
        Self {
            status: OpStatus::Duplicate,
            repairs: Vec::new(),
        }
    }

    /// 是否真的改变了状态。
    #[must_use]
    pub fn changed(&self) -> bool {
        self.status == OpStatus::Applied
    }
}

/// 模型错误。**所有变体都表示"这个 op 不能按原样生效"**，不是 panic 的理由。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    /// 目标片段不存在。
    #[error("片段不存在：{0}")]
    UnknownClip(String),
    /// 轨道不存在。
    #[error("轨道不存在：{0}")]
    UnknownTrack(String),
    /// 时长非法（零或负）。
    #[error("时长非法：{0:?}")]
    InvalidDuration(Rational),
    /// 时间量构造失败（分母非正）。
    #[error("时间量非法：{num}/{den}")]
    InvalidRational {
        /// 分子。
        num: i64,
        /// 分母。
        den: i64,
    },
    /// 锚点无法解析（含 fallback 也找不到）。
    #[error("锚点无法解析：{0:?}")]
    UnresolvableAnchor(Anchor),
    /// 非法操作（如把片段移到自身锚点后）。
    #[error("非法操作：{0}")]
    Illegal(String),
}

/// 持久修复记录明细的上界（条）。
///
/// # 为什么明细必须有界（G-70）
///
/// `repairs` **只增不减**，而修复项的产生不是"每条 op 一次"：一次序列轨重排会为
/// **每一个**锚点不可用的片段各报一条（`anchor_fallback_applied`），而重排每次 apply
/// 都会发生 —— 实测三进程浸泡 10 分钟后单客户端 **842,768** 条（其中 70% 是这一条规则），
/// 而服务端同期只裁决了 5,940 条 op。无界的后果有两层：**内存**（每条通知带四个字符串）
/// 与**可见性**（"修复必须可见"的通道里 99% 是重复，真正那几条读不出来）。
///
/// 与 `ClientSession::rejected` 是同一条设计：**累计事实**用计数器
/// （[`TimelineStore::repairs_total`]），**明细**有界。
pub const REPAIRS_HISTORY_CAP: usize = 4096;

/// 纵切骨架用的同步文档：时间线 + 幂等去重表 + 修复记录。
///
/// `seen` 与 `repairs` 是**收敛状态的一部分**：如果两端对"哪些 op 已被处理"
/// 的认知不同，重连后的去重结果就会不同，那是静默丢改动的经典成因。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimelineStore {
    /// 时间线状态。
    pub timeline: Timeline,
    /// 已处理过的 op 去重键。
    pub seen: BTreeSet<OpKey>,
    /// 已产生的修复项（用于 UI 回显与审计）。
    ///
    /// **有界**（最多 [`REPAIRS_HISTORY_CAP`] 条，见那里的说明）；累计次数看
    /// [`Self::repairs_total`]。注意它**不参与状态指纹**（指纹只覆盖时间线真相），
    /// 因此裁剪它不会影响收敛判定 —— 但**参与 L3 的 `repair.<rule>` 计数**，
    /// 所以裁剪只保留**最近**的：小场景（L3）远达不到上界，计数不受影响。
    pub repairs: Vec<RepairNotice>,
    /// 已产生的修复项**累计条数**（不受 [`Self::repairs`] 裁剪影响）。
    pub repairs_total: u64,
    /// **本地**时钟：只在本端生成 op 时前进（`(actor, seq)` 必须只属于本端）。
    ///
    /// ⚠️ 不要在这里记录"见过的远端时钟" —— 那会让指纹依赖到达顺序：
    /// 同一组 op 以不同顺序到达时，`clock` 会走到不同的值，而 `clock` 进了
    /// `PartialEq`/序列化，于是两端"看起来不同"。这个 bug 在
    /// `convergence_is_independent_of_arrival_order` 里被实测抓到过。
    pub clock: LogicalClock,
    /// 见过的远端时钟（按 actor 取最大），用于让本地新 op 因果地排在已知 op 之后。
    ///
    /// 与 `clock` 分开的理由见上：**本地时钟参与状态，观测时钟不参与状态**。
    pub observed: BTreeMap<String, LogicalClock>,
    /// 暂缓队列：因"目标还不存在"而暂时不能应用的 op（键为幂等键，天然去重）。
    ///
    /// 为什么它必须在**模型里**而不是驱动里：乱序到达是常态（离线续编、重连补发、
    /// 多路广播），而"暂缓后重放"是**语义**（保证最终收敛），不是某个驱动的实现细节。
    /// 放在模型里，服务端、SimClient、桌面端就都免费获得同一套收敛保证。
    pub deferred: BTreeMap<OpKey, Op>,
    /// **已经报过"这条 op 被暂缓"**的键（只用于给通知去重，不进状态指纹）。
    ///
    /// # 为什么要它（这里有一条只增不减的容器）
    ///
    /// `drain_deferred` 会在**每次有 op 生效之后**被调用一次（见 [`TimelineStore::apply`]），
    /// 而"某条 op 仍然在等"在那之后每一轮都成立。不去重的话，`repairs` 会以
    /// **`生效过的 op 数 × 卡住的 op 数`** 的速度增长 —— 与 B-39（`ClientSession`
    /// 的四个记账容器只增不减）同一族的问题，只是载体换成了修复记录。
    ///
    /// 而通知的价值是"留下**持久痕迹**"（§1.2）：一次就够。至于"这条 op 现在还在等"
    /// 这个**当下事实**，已经由它存在于 `deferred` 里表达了。
    #[serde(default)]
    pub(crate) defer_reported: BTreeSet<OpKey>,
    /// **已经报过"这条 op 至今仍在等"**的键（与 `defer_reported` 分工见上）。
    #[serde(default)]
    pub(crate) stall_reported: BTreeSet<OpKey>,
    /// **已经公告过"锚点回退"的片段 id**（G-70 的噪声那一半）。
    ///
    /// 为什么键是片段 id 而不是 op 键：触发这件事的是**重排**，而重排由**别的** op 引起 ——
    /// 同一片段的锚点不可用会被每一次重排重新发现。要公告的是"这个片段回退了"这个**事实**，
    /// 因此按事实的主体（片段）去重。
    #[serde(default)]
    pub(crate) fallback_reported: BTreeSet<String>,
    /// 操作历史（撤销/重做栈）。不进状态指纹，因为它是"怎么走到这里"的记录，
    /// 不是"现在是什么"的状态。
    #[serde(skip)]
    pub history: crate::apply::History,
}

impl TimelineStore {
    /// 新建。
    #[must_use]
    pub fn new(project: Project, actor: impl Into<String>) -> Self {
        Self {
            timeline: Timeline::empty(project),
            seen: BTreeSet::new(),
            repairs: Vec::new(),
            repairs_total: 0,
            clock: LogicalClock::new(0, actor, 0),
            observed: BTreeMap::new(),
            deferred: BTreeMap::new(),
            defer_reported: BTreeSet::new(),
            stall_reported: BTreeSet::new(),
            fallback_reported: BTreeSet::new(),
            history: crate::apply::History::new(),
        }
    }

    /// 生成本地下一个 opId。
    ///
    /// lamport 取 `max(本地已用, 本端自己见过的最大)` 之后自增。
    ///
    /// # ⚠️ 只用"本人见过的最大"，不要用全房间最大（这里踩过坑）
    ///
    /// 曾经写成"取 `observed` 里所有 actor 的最大 lamport"。后果不是崩溃，而是
    /// **LWW 判反**：alice 生成 op 时 lamport 被 bob 的观测值抬高，于是 alice 的
    /// op 无端变大，bob 稍后写入的、语义上更晚的 op 反而被判成"迟到的旧写入"丢弃。
    ///
    /// 规则应该只依赖**本端自己的因果历史**：本地 lamport 单调反映"我做过/见过什么"，
    /// 不必也不该被别的参与者的进度推着走（他们的进度会作为 op 到达时被观察到，
    /// 那时若确实存在因果关系，本端生成新 op 时自然会取到更大值）。
    pub fn next_op_id(&mut self) -> OpId {
        let actor = self.clock.actor.clone();
        let own_observed = self.observed.get(&actor).map(|c| c.lamport).unwrap_or(0);
        self.clock.lamport = self.clock.lamport.max(own_observed).saturating_add(1);
        self.clock.seq = self.clock.seq.saturating_add(1);
        OpId::new(self.clock.clone())
    }

    /// **当前逻辑时钟**（只读，不推进）。
    ///
    /// 为什么需要它：有些调用点要"在某个时刻记一笔当时的状态"，而**时钟是被记下来的事实**
    /// 之一 —— 例如冻结点（WS4-01）要把"这份交付发生在哪个逻辑时刻"写进记录。
    /// 让调用方自己去拼一个时钟（`LogicalClock::new(...)` 猜一个 lamport）是违规的：
    /// 手册 §3 的纪律是**op 是唯一能修改模型的入口**，时钟由内核持有，
    /// 外壳与投影侧只该**读**它。本方法因此不推进任何计数器（有判据）。
    #[must_use]
    pub fn clock(&self) -> LogicalClock {
        self.clock.clone()
    }

    /// 应用一个 op。
    ///
    /// 这是**唯一**能修改模型的入口。实现必须满足：
    /// - 幂等（`seen` 命中直接返回 `Duplicate`，无副作用）；
    /// - 确定性（不依赖 wall clock、不依赖 HashMap 迭代顺序）；
    /// - 修复可见（所有夹取/推后都产出 `RepairNotice`）。
    pub fn apply(&mut self, op: &Op) -> ApplyOutcome {
        let key = op.key();
        if self.seen.contains(&key) {
            // 幂等：重复投递无副作用，也不产生修复噪音。
            return ApplyOutcome {
                status: OpStatus::Duplicate,
                repairs: Vec::new(),
            };
        }
        // 记录"见过"的时钟（按 actor 取最大），但**不动** `self.clock`：
        // 本地时钟只属于本端，让远端 op 推进它就会让状态依赖到达顺序。
        let entry = self
            .observed
            .entry(op.actor().to_string())
            .or_insert_with(|| op.id.clock.clone());
        if op.id.clock > *entry {
            *entry = op.id.clock.clone();
        }
        // 观测到的最大 lamport 单独记一份：回收窗口的关闭判据要的是"本副本观测到的
        // 最大 lamport"，而不是"某个 actor 的最大值"。它参与状态指纹，因此**必须**由
        // op 的到达推进（而不是由本地生成 op 推进）——两个副本对同一组 op 必然观测到
        // 同一个最大值，所以它不会制造假分歧。
        self.timeline.observed_lamport = self.timeline.observed_lamport.max(op.id.clock.lamport);
        // 去重记录先落下：这样"同一条 op 在一次重放里投两次"仍然只被处理一次。
        self.seen.insert(key.clone());

        let mut repairs = Vec::new();
        let status = crate::apply::apply_with_history(
            &mut self.timeline,
            &mut self.history,
            op,
            &mut repairs,
        );
        // **"锚点回退"按片段去重**（G-70 的噪声那一半）：一次序列轨重排会为**每一个**
        // 锚点不可用的片段各报一条，而重排**每次 apply 都发生** —— 不去重的话同一条公告
        // 会被反复喊（实测 60 秒三进程浸泡 64,677 条，占全部修复项的 70%，而服务端同期
        // 只裁决了不到两千条 op）。与 `stall_reported` / `defer_reported` 同一条纪律：
        // **同一件事报一次就够**；键用公告里**机器可读的**片段 id（不是文案）。
        repairs = self.filter_new_fallback_notices(repairs);

        // ⚠️ 被拒绝 ≠ 被丢弃，而"被拒绝"还分**两类**（这里是最容易做错的一步）。
        //
        // **`Rejected`＝目标还不存在**（阶段 0 的绝大多数情形）——
        // 例如 SetProperty 在 InsertClip 之前到达、MoveClip 在目标片段之前到达。
        // 这是乱序到达的正常现象，不是非法操作。如果把拒绝当成终态记进 `seen`，
        // 这条 op 就**永久丢失**了：两端会因"谁先收到插入"而收敛到不同状态
        // （实测中 forward/backward 指纹不同，差异就是一条缺掉 P| 记录）。
        // 正确做法：把 `seen` 撤回，让它变成"可重试"；驱动层会在依赖补上后重放它。
        // 因为 `apply` 幂等，重放一条已经生效的 op 不会产生副作用。
        //
        // **`Refused`＝重试也不会成立**（G-56）—— 例如"替别人撤销"、工程级属性写入。
        // 这一类**不**进暂缓队列（进去就是永久循环：永不生效、服务端永不回复已接受、
        // 客户端的待确认意图永不清零），也**不**撤回 `seen`（服务端已经就它作出终局
        // 裁决，重投不该重复裁决）。原因由各 `apply_*` 函数作为修复项带回调用方。
        if status.is_deferrable() {
            self.seen.remove(&key);
            let first_time = !self.deferred.contains_key(&key);
            self.deferred.insert(key, op.clone());
            // 去重（见 `defer_reported` 的字段说明）：`repairs` 是一条只增不减的容器，
            // 而"这条 op 被暂缓了"这件事报一次就够 —— 反复重推不该让它线性增长。
            if first_time && self.defer_reported.insert(op.key()) {
                repairs.push(deferred_notice(op));
            }
        } else if status.is_terminal_refusal() {
            // **终局拒绝也要撤回 `seen`**（这里判过一次，值得记下来）。
            //
            // 直觉上"已经终局裁决了，重投直接判幂等即可"，但那会踩一个更糟的坑：
            // `seen` 命中会在**返回之前**就返回 `Duplicate`（且 `repairs` 为空），
            // 而 `ClientRoom::push` 对 `seen` 里的键是**回复"已接受"**的
            //（那条规则是为"重传已生效的 op"设计的）。于是**一条从未生效的 op
            // 会被报成成功**：客户端据此清掉待确认意图、`acked` 加一，而它上面
            // 什么都没发生 —— 正是 §1.2「静默失败」要禁止的形态。
            //
            // 撤回 `seen` 保证"**重投 ⇒ 重新裁决 ⇒ 同样的处置与同样的原因**"：
            // 判定本身是静态的（"替别人撤销"、"工程级属性写入"都不会因为重试而改变），
            // 因此重新裁决是确定性的；而它**不进** `deferred`，所以不会变成永久循环。
            self.seen.remove(&key);
        }

        // 本次 apply **自己**产生的通知条数（排空暂缓队列产生的那批不算，见末尾）。
        let own_repairs = repairs.len();

        // 本次 apply 可能让之前暂缓的 op 变得可应用（典型：插入到达后，早先被暂缓的
        // 属性写入/裁剪/移动终于有目标了）。那些重放同样改变了状态，**必须把它们
        // 的修复项一起返回**，否则调用方会看到"状态变了但 outcome.repairs 是空的"——
        // 这正是 P6 属性（任何状态变化都必须可观测）要禁止的形态。
        // 不变量：**被暂缓或被终局拒绝**的操作必须有可观测的记录（否则"改动迟迟不生效"
        // 与"改了被拒绝"都会变成无从解释的现象）。`Applied` 的可见性由各 `apply_*`
        // 函数自己保证（P6 属性测试守），`Duplicate` 则**应当**静默 —— 重复投递不该产生噪音。
        //
        // ⚠️ 措辞是"**本次或此前**留下过痕迹"，而不是"本次必须带一条"：
        // 通知按 op 去重（见 `defer_reported`），因此重新入队/重放时本次可以不带。
        // 判据要的是"这件事永远不会悄无声息"，而不是"每一轮都喊一次" ——
        // 后者会把 `repairs` 变成只增不减的容器。至于"这条 op **现在**还在等"，
        // 由它在 `deferred` 里的存在表达。
        debug_assert!(
            status == OpStatus::Applied
                || status == OpStatus::Duplicate
                || !repairs.is_empty()
                || self.defer_reported.contains(&op.key())
                || self.stall_reported.contains(&op.key()),
            "不变量被破坏：{status:?} 既没有本次的修复项，也没有任何历史痕迹"
        );
        if status == OpStatus::Applied {
            let drained_before = self.repairs.len();
            let _ = self.drain_deferred();
            // 把**排空产生的**那批也放进返回值：调用方（UI / 审计 / 取证包）要看到
            // "这一次投递连带修好了什么"，而不只是"这一条 op 自己做了什么"。
            repairs.extend(self.repairs.iter().skip(drained_before).cloned());
        }

        // 追加进**持久记录**的只有"本次 apply 自己产生的"那批。
        //
        // 排空暂缓队列产生的通知**已经**由 `drain_deferred` 逐个写进 `self.repairs`
        //（它内部对每条重放的 op 调 `apply`，那一次会把该 op 的通知落进持久记录），
        // 这里再 copy 一遍会让**每一条被重放或被判定停滞的通知在持久记录里出现两次**
        // —— 而持久记录正是 L3 的 `repair.<rule>` 计数与取证包 `ops` 之外那份审计的
        // 唯一来源（实测：30 次 apply 制造 30 次排空，`op_pending_missing_target`
        // 在记录里出现的次数会是它真实发生次数的两倍）。
        let own: Vec<RepairNotice> = repairs.iter().take(own_repairs).cloned().collect();
        // 走**幂等**入口：这条 op 的修复项可能已经由"推送响应"那条路径记过了（G-68）——
        // 两条路径说的是同一件事，只许在明细里留下一条。
        let _ = self.record_repairs_unique(&own);
        ApplyOutcome { status, repairs }
    }

    /// **"锚点回退"公告按片段去重**（G-70 的噪声那一半）。
    ///
    /// 一次序列轨重排会为**每一个**锚点不可用的片段各报一条 `anchor_fallback_applied`，
    /// 而重排**每次 apply 都发生** ⇒ 不去重时同一条公告被反复喊：实测 60 秒三进程浸泡
    /// 64,677 条（占全部修复项的 70%），而服务端同期只裁决了不到两千条 op。
    /// "修复必须可见"要求的是**第一次**可见，不是每一次重排都喊一遍 ——
    /// 后者会让真正的提示淹没在噪音里（这正是 G-70 的另一半）。
    ///
    /// 键是公告的 `before` 字段（片段 id，机器可读），不是文案：
    /// 文案改一个字就静默失效的去重，比不去重更糟（它看起来还在工作）。
    fn filter_new_fallback_notices(&mut self, notices: Vec<RepairNotice>) -> Vec<RepairNotice> {
        notices
            .into_iter()
            .filter(|notice| {
                if notice.rule != "anchor_fallback_applied" {
                    return true;
                }
                self.fallback_reported.insert(notice.before.clone())
            })
            .collect()
    }

    /// 记录修复项，**同一件事只记一次**（G-68）：累计计数 + 有界明细（G-70）。
    ///
    /// # 为什么需要一条与 `record_repairs` 分开的入口
    ///
    /// 修复项有**两条**到达路径，而它们说的是同一件事：
    ///
    /// 1. **对端裁决**：推送响应里的 `repairs`（服务端对它刚收到的那条 op 的裁决）；
    /// 2. **本地重放**：拉回同一条 op 的回声时，本端内核**重放**它、算出**同一批**修复项。
    ///
    /// 两条路径都必须看得见（前者是"当场可见"，后者是"最终可见"），但不去重的话，
    /// 同一个修复会在提示条里出现两次、`repairs_total` 也会把它计两次 —— 那是
    /// B-39 / G-70 那一族"只增不减的容器"的亲戚（计数与明细同时失真）。
    ///
    /// 判据是**整条通知相等**（op id + 规则名 + 文案 + before/after），**不是**
    /// `(op_id, rule)`：一条 op 合法地产生**多条同规则**的修复项（一次插入把三个片段
    /// 各推后一次 ⇒ 三条 `overlap_push_back`，`before` 各是那个片段的位置），
    /// 按 `(op_id, rule)` 去重会把其中两条**静默吃掉** —— 那比重复更糟。
    ///
    /// 这条幂等与既有的"重复投递应当静默"是同一条纪律：**同一件事报一次就够**。
    ///
    /// # 已知边界（写清楚，不假装没有）
    ///
    /// 去重是**对着当前保留窗口**（[`REPAIRS_HISTORY_CAP`] 条）做的。若同一条通知在
    /// "服务端裁决落地"与"回声重放"之间被裁掉（需要那期间产生 4096 条以上修复项），
    /// 迟到的重复会被再记一次。影响限于 `repairs_total` 与提示条明细，
    /// **不涉及任何收敛判定**（`repairs` 不参与状态指纹）。
    ///
    /// 返回**新记下的条数**（重复的不计）：`0` 表示这批修复项本端已经知道。
    #[must_use]
    pub fn record_repairs_unique(&mut self, notices: &[RepairNotice]) -> usize {
        if notices.is_empty() {
            return 0;
        }
        // 批内也要去重：同一批里出现两条相同的通知同样是"同一件事说两次"。
        let mut fresh: Vec<RepairNotice> = Vec::new();
        for notice in notices {
            if self.repairs.contains(notice) || fresh.contains(notice) {
                continue;
            }
            fresh.push(notice.clone());
        }
        let recorded = fresh.len();
        self.record_repairs(&fresh);
        recorded
    }

    /// 记录修复项：**累计计数 + 有界明细**（G-70）。
    ///
    /// **原样追加，不去重** —— 去重是 [`Self::record_repairs_unique`] 的职责：
    /// 那个入口回答"这件事本端是不是已经知道了"，这个函数只负责"记下来、并裁剪明细"。
    /// 两者分开是为了让"明细里没有两条完全相同的通知"这条不变量有**唯一**的守卫。
    ///
    /// 只保留**最近** [`REPAIRS_HISTORY_CAP`] 条：UI 要回答的是"刚刚发生了什么"，
    /// 而"一共发生过多少次"由 [`Self::repairs_total`] 回答（不受裁剪影响）。
    /// 裁剪**不**影响状态指纹（指纹只覆盖时间线真相），也不影响小场景里的
    /// `repair.<rule>` 计数（L3 的规模远达不到上界）。
    fn record_repairs(&mut self, notices: &[RepairNotice]) {
        if notices.is_empty() {
            return;
        }
        self.repairs_total = self
            .repairs_total
            .saturating_add(u64::try_from(notices.len()).unwrap_or(u64::MAX));
        self.repairs.extend(notices.iter().cloned());
        if self.repairs.len() > REPAIRS_HISTORY_CAP {
            let excess = self.repairs.len().saturating_sub(REPAIRS_HISTORY_CAP);
            self.repairs.drain(0..excess);
        }
    }

    /// 重放暂缓队列，直到没有可推进的 op 为止。
    ///
    /// **驱动层应当在"一批 op 全部投递完"之后调用它一次**（SimClient、服务端房间、
    /// 桌面端的重连合并都应该如此）。返回真正被推进的 op 数量，便于测试与观测断言。
    ///
    /// 为什么需要它：乱序到达时，op 可能先于它依赖的目标出现（典型的"属性写入先于
    /// 插入"）。暂存这些 op 并在依赖补上后重放，是保证**最终收敛**的关键一步；
    /// 少了它，两端会因"谁先收到插入"而收敛到不同状态 —— 也就是静默丢改动。
    ///
    /// 轮数上限是防御性的：正常情况下一两轮就能推进完（每轮至少推进一条，
    /// 否则立即退出），设上限只为防止将来引入的成环依赖把这里变成死循环。
    pub fn drain_deferred(&mut self) -> usize {
        let mut drained = 0usize;
        for _round in 0..64 {
            if self.deferred.is_empty() {
                break;
            }
            let pending: Vec<(OpKey, Op)> = self
                .deferred
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let mut progressed = false;
            for (key, op) in pending {
                // 先摘出来再投递：`apply` 若再次拒绝会把它重新放回队列。
                self.deferred.remove(&key);
                // 还要把幂等记录撤掉，否则 apply 一进门就被判 Duplicate ——
                // 那正是"暂缓队列永远推不动"的隐蔽死法（曾在此处踩过一次）。
                self.seen.remove(&key);
                if self.apply(&op).status == OpStatus::Applied {
                    drained += 1;
                    progressed = true;
                }
            }
            if !progressed {
                // 一轮下来一条都推不动 ⇒ 这些 op **仍然**在等。
                //
                // 这里必须留下可观测记录：否则"依赖永远不会到达"（发送方崩溃、
                // op 被丢弃）的 op 会无声无息地消失 —— 既不在 `seen` 里、也没有
                // 任何记录，只是永远躺在 `deferred` 里。那正是"改动迟迟不生效且
                // 无从解释"，也是 §1.2 修复可见化要禁止的形态。
                //
                // 只在**停滞**时记（而不是每轮都记）：正常的一两轮推进不该产生噪音，
                // 否则用户会对真正的提示失去敏感。
                //
                // 并按 op 去重（见 `stall_reported` 的字段说明）：`drain_deferred` 会在
                // 每次有 op 生效之后被调用一次，而"仍在等待"在那之后每一轮都成立 ——
                // 不去重的话 `repairs` 会以"生效数 × 卡住数"的速度增长。
                let stuck: Vec<Op> = self.deferred.values().cloned().collect();
                for op in stuck {
                    if self.stall_reported.insert(op.key()) {
                        self.record_repairs(&[still_pending_notice(&op)]);
                    }
                }
                break;
            }
        }
        drained
    }

    /// 当前暂缓的 op 数量（诊断用）。
    #[must_use]
    pub fn deferred_count(&self) -> usize {
        self.deferred.len()
    }

    /// 状态摘要（收敛判定用）。
    #[must_use]
    pub fn state_fingerprint(&self) -> String {
        self.timeline.state_fingerprint()
    }
}

// 说明：这里**不再**保留测试构造助手模块。
// 它原本提供 `rat` / `clip_on_sequence` / `op` 三个构造器，但集成测试
// （`tests/convergence.rs`、`tests/properties.rs`）各有自己的构造器，
// 于是它成了"编译得过但没人用"的死代码 —— 而 `cargo check` 的 dead_code
// 警告正是用来暴露这种东西的。删掉比留着更诚实：
// 一份"看起来能用"的助手会诱使后来的人在测试里 import 它，
// 而那些构造器与集成测试里的同名构造器语义并不同（例如默认 anchor）。
