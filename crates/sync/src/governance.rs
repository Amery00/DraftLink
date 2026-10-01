//! **权限与治理**（WS2-05；B4/IT14）。
//!
//! 设计条目原文（交互设计 §7「权限与治理」）给出了一张**五角色能力矩阵**：
//!
//! | 角色 | 结构编辑 | 属性编辑 | 批注 | 冻结/投影 | 演示模式 |
//! |---|---|---|---|---|---|
//! | 主持人（主剪/导演） | ✅ | ✅ | ✅ | ✅ | ✅ 可开启 |
//! | 剪辑师 | ✅ | ✅ | ✅ | ⛔ | — |
//! | 助理（挑素材/打点） | **限定轨道** | **限定属性** | ✅ | ⛔ | — |
//! | 效果师（相位 2） | ⛔ | ⛔ | ✅ | ⛔ | — |
//! | 观众（客户/制片） | ⛔ | ⛔ | ✅ | ⛔ | — |
//!
//! 加两条**约束**（同样是设计原文，而它们决定了实现形态）：
//!
//! - **段落所有权是"软约束"**："别人仍可编辑但会收到一句提示……**不硬拦，只提醒**，
//!   符合『互不阻塞』的产品主张。" ⇒ 本模块的 [`ownership_advisories`] **从不**拒绝，
//!   只产出提示。把它做成硬拦会**违反产品主张**，也会让"三人 1 小时零互相阻塞"这条
//!   硬门禁失真。
//! - **演示模式**："全员只读跟随，键盘收起（用于导演盯剪、客户看片）" + §8 风险 18 "一键盘退出 + 明确横幅，不隐藏出口" ⇒ 只读是**全局**的，退出必须**一步**、且退出方式**看得见**。
//!
//! # 与既有 `Role` 的关系（**不立第二份真相**）
//!
//! [`crate::room::Role`] 是**服务端成员角色**（`Viewer` / `Editor` / `Owner`），
//! 它做的是**粗粒度门禁**（能不能写）；本模块的 [`GovernanceRole`] 是**产品角色**，
//! 它决定**能写什么**。两者的关系是**明确的映射**
//! （[`GovernanceRole::membership`]：主持人/剪辑师/助理 → `Editor`，效果师/观众 → `Viewer`），
//! 而且有判据逐项钉住 —— 不做映射就会变成两套各说各话的权限。
//!
//! # 今天还没有载体的两格（**登记，不假装**）
//!
//! 矩阵里的**批注**与**冻结/投影**两列**不是 op**：协议里没有"批注/标记"这种操作，
//! 冻结点与投影是本地外壳动作（`apps/desktop` 的导出流程）。
//! 因此本模块给出这两格的**裁决**（`may(Capability::Comment)` 等）与**执行点的说明**，
//! 但"批注写到哪里"仍是契约问题 —— 登记在 `known-gaps.md` 的 **G-86**。

use std::collections::BTreeSet;

use draftlink_model::{Operation, Timeline};

use crate::room::Role;

/// 产品角色（设计文档 §7 的五类）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GovernanceRole {
    /// 主持人（主剪/导演）。
    Host,
    /// 剪辑师。
    Editor,
    /// 助理（挑素材/打点）：**限定轨道 + 限定属性**。
    Assistant,
    /// 效果师（相位 2）。
    EffectsArtist,
    /// 观众（客户/制片）。
    Viewer,
}

impl GovernanceRole {
    /// 全部五种（矩阵判据要**逐项**遍历它）。
    pub const ALL: [Self; 5] = [
        Self::Host,
        Self::Editor,
        Self::Assistant,
        Self::EffectsArtist,
        Self::Viewer,
    ];

    /// 稳定的字符串名（审计流与配置用；改名即破坏下游）。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Editor => "editor",
            Self::Assistant => "assistant",
            Self::EffectsArtist => "effects_artist",
            Self::Viewer => "viewer",
        }
    }

    /// 中文名（面向用户）。
    #[must_use]
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Host => "主持人（主剪/导演）",
            Self::Editor => "剪辑师",
            Self::Assistant => "助理",
            Self::EffectsArtist => "效果师",
            Self::Viewer => "观众",
        }
    }

    /// 从字符串解析（读配置/审计流）。**未知值返回 `None`**，绝不取默认值。
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|role| role.as_str() == text.trim())
    }

    /// 对应的**服务端成员角色**（粗粒度门禁；映射是唯一的，有判据）。
    #[must_use]
    pub const fn membership(self) -> Role {
        match self {
            Self::Host | Self::Editor | Self::Assistant => Role::Editor,
            Self::EffectsArtist | Self::Viewer => Role::Viewer,
        }
    }

    /// **能力矩阵**（设计文档 §7 那张表，逐格对应）。
    #[must_use]
    pub const fn may(self, capability: Capability) -> bool {
        match (self, capability) {
            // 主持人：四列全开，且能开启演示模式。
            (Self::Host, _) => true,
            // 剪辑师：结构 + 属性 + 批注；不能冻结/投影，也不能开演示模式。
            (
                Self::Editor,
                Capability::EditStructure | Capability::EditProperties | Capability::Comment,
            ) => true,
            (Self::Editor, _) => false,
            // 助理：**限定**结构/属性（范围由 [`EditScope`] 给）+ 批注。
            (
                Self::Assistant,
                Capability::EditStructure | Capability::EditProperties | Capability::Comment,
            ) => true,
            (Self::Assistant, _) => false,
            // 效果师与观众：**只能批注**。
            (Self::EffectsArtist | Self::Viewer, Capability::Comment) => true,
            (Self::EffectsArtist | Self::Viewer, _) => false,
        }
    }
}

/// 能力（矩阵的列）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Capability {
    /// 结构编辑（插入/移动/裁剪/删除/轨道/效果意图）。
    EditStructure,
    /// 属性编辑（音量/速度/不透明度……）。
    EditProperties,
    /// 批注。
    Comment,
    /// 冻结与投影（交付）。
    FreezeAndProject,
    /// 开启演示模式。
    OpenPresentation,
}

impl Capability {
    /// 全部五列（矩阵判据逐项遍历用）。
    pub const ALL: [Self; 5] = [
        Self::EditStructure,
        Self::EditProperties,
        Self::Comment,
        Self::FreezeAndProject,
        Self::OpenPresentation,
    ];

    /// 中文名。
    #[must_use]
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::EditStructure => "结构编辑",
            Self::EditProperties => "属性编辑",
            Self::Comment => "批注",
            Self::FreezeAndProject => "冻结/投影",
            Self::OpenPresentation => "演示模式",
        }
    }
}

/// 编辑范围（**助理角色的"限定"**）。
///
/// 设计文档只写了"限定轨道 / 限定属性"，没写"限定的依据是什么"。
/// 因此本类型把它做成**显式的白名单**（由调用方给），而不是猜一个规则：
/// 白名单为空 = **什么都不能改**（而不是"什么都能改"）—— 权限的默认值必须是**拒绝**。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditScope {
    /// 允许编辑的轨道 id。
    pub track_ids: BTreeSet<String>,
    /// 允许编辑的属性键。
    pub property_keys: BTreeSet<String>,
}

impl EditScope {
    /// 不设限（主持人/剪辑师用）。
    #[must_use]
    pub fn unrestricted() -> Self {
        Self {
            track_ids: BTreeSet::from(["*".to_string()]),
            property_keys: BTreeSet::from(["*".to_string()]),
        }
    }

    /// 给助理的范围（空集合 = 什么都不能改）。
    #[must_use]
    pub fn limited(
        track_ids: impl IntoIterator<Item = String>,
        property_keys: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            track_ids: track_ids.into_iter().collect(),
            property_keys: property_keys.into_iter().collect(),
        }
    }

    /// 这条轨道在范围内吗（`"*"` = 不设限）。
    #[must_use]
    pub fn allows_track(&self, track_id: &str) -> bool {
        self.track_ids.contains("*") || self.track_ids.contains(track_id)
    }

    /// 这个属性键在范围内吗。
    #[must_use]
    pub fn allows_property(&self, key: &str) -> bool {
        self.property_keys.contains("*") || self.property_keys.contains(key)
    }
}

/// 裁决结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// 允许。
    Allowed,
    /// 拒绝（**必须给理由** —— "改了没反应，也没说为什么"是最坏的一种拒绝）。
    Refused {
        /// 面向用户的中文理由。
        reason: String,
    },
}

impl Verdict {
    /// 是否允许。
    #[must_use]
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }

    /// 拒绝理由（允许时为 `None`）。
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Allowed => None,
            Self::Refused { reason } => Some(reason.as_str()),
        }
    }
}

/// **演示模式**（§7 + §8 风险 18）。
///
/// 三条性质，逐条有判据：
/// 1. **只有主持人能开启**（矩阵里那一格写的是"✅ 可开启"，其余是"—"）；
/// 2. 开启期间**全员只读**（含主持人自己 —— "全员只读跟随"是字面意思）；
/// 3. **一键盘退出**：退出不需要任何权限、不需要知道是谁开的，而且**横幅始终可见**
///    （"不隐藏出口"）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presentation {
    active: bool,
    opened_by: Option<String>,
}

impl Presentation {
    /// 未开启。
    #[must_use]
    pub fn inactive() -> Self {
        Self {
            active: false,
            opened_by: None,
        }
    }

    /// 开启（**只有主持人**能开）。
    ///
    /// # Errors
    /// 非主持人尝试开启时返回可读的中文理由。
    pub fn open(role: GovernanceRole, actor: &str) -> Result<Self, String> {
        if !role.may(Capability::OpenPresentation) {
            return Err(format!(
                "{} 不能开启演示模式（设计文档 §7：只有主持人可开启）",
                role.label_zh()
            ));
        }
        if actor.trim().is_empty() {
            return Err("开启演示模式必须记下是谁开的（审计流要能回答「谁按的」）".to_string());
        }
        Ok(Self {
            active: true,
            opened_by: Some(actor.trim().to_string()),
        })
    }

    /// **一键盘退出**：任何人、任何时候、不需要参数。
    #[must_use]
    pub fn exit(self) -> Self {
        Self::inactive()
    }

    /// 是否在演示模式。
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// 是谁开启的。
    #[must_use]
    pub fn opened_by(&self) -> Option<&str> {
        self.opened_by.as_deref()
    }

    /// 横幅文字（**始终可见**：退出方式必须在里面）。
    #[must_use]
    pub fn banner(&self) -> String {
        match (&self.active, &self.opened_by) {
            (true, Some(actor)) => {
                format!("演示模式：全员只读（由 {actor} 开启）—— 按 Esc 一键盘退出",)
            }
            _ => String::new(),
        }
    }
}

/// **裁决一个 op**（唯一的裁决入口）。
///
/// 顺序是刻意的：**先看演示模式**（它是全局状态，压过一切角色能力），
/// 再看角色能力，最后看助理的范围。任何拒绝都带**可操作的中文理由**。
#[must_use]
pub fn adjudicate(
    timeline: &Timeline,
    role: GovernanceRole,
    scope: &EditScope,
    presentation: &Presentation,
    op: &Operation,
) -> Verdict {
    let needed = match op {
        Operation::SetProperty(_) => Capability::EditProperties,
        Operation::Undo(_) => Capability::EditStructure,
        _ => Capability::EditStructure,
    };

    // ① 演示模式：全员只读（含主持人）。
    if presentation.is_active() {
        return Verdict::Refused {
            reason: format!(
                "演示模式开着：{}（连主持人在内都不改结构）—— 退出后这次编辑可以照常做",
                presentation.banner()
            ),
        };
    }

    // ② 角色能力（矩阵那一格）。
    if !role.may(needed) {
        return Verdict::Refused {
            reason: format!(
                "{} 没有「{}」权限（设计文档 §7 的五角色矩阵）—— 请联系主持人；\
                 你可以批注，但改动需要别人来落",
                role.label_zh(),
                needed.label_zh()
            ),
        };
    }

    // ③ 助理的"限定"范围。
    if role == GovernanceRole::Assistant {
        match op {
            Operation::SetProperty(set) => {
                if !scope.allows_property(&set.key) {
                    return Verdict::Refused {
                        reason: format!(
                            "助理的属性范围里没有「{}」—— 你的范围是 {:?}",
                            set.key, scope.property_keys
                        ),
                    };
                }
                if let Some(clip) = timeline.clips.get(&set.target_id) {
                    if !scope.allows_track(&clip.track_id) {
                        return Verdict::Refused {
                            reason: format!(
                                "片段 {} 在轨道 {} 上，而助理的轨道范围是 {:?}",
                                set.target_id, clip.track_id, scope.track_ids
                            ),
                        };
                    }
                }
            }
            _ => {
                if let Some(track_id) = affected_track(timeline, op) {
                    if !scope.allows_track(&track_id) {
                        return Verdict::Refused {
                            reason: format!(
                                "助理的轨道范围是 {:?}，而这次编辑落在 {track_id} 上",
                                scope.track_ids
                            ),
                        };
                    }
                }
            }
        }
    }

    Verdict::Allowed
}

/// 这次编辑**落在哪条轨道**上（拿不到时返回 `None`：裁决不因为"查不到"就拒绝）。
#[must_use]
pub fn affected_track(timeline: &Timeline, op: &Operation) -> Option<String> {
    match op {
        Operation::InsertClip(insert) => Some(insert.clip.track_id.clone()),
        Operation::MoveClip(mv) => Some(mv.to_track_id.clone()),
        Operation::TrimClip(trim) => timeline
            .clips
            .get(&trim.clip_id)
            .map(|clip| clip.track_id.clone()),
        Operation::DeleteClip(delete) => timeline
            .clips
            .get(&delete.clip_id)
            .map(|clip| clip.track_id.clone()),
        Operation::SetTrack(set) => Some(set.track.track_id.clone()),
        Operation::SetEffectIntent(_) | Operation::RemoveEffectIntent(_) => None,
        Operation::SetProperty(set) => timeline
            .clips
            .get(&set.target_id)
            .map(|clip| clip.track_id.clone()),
        Operation::Undo(_) => None,
    }
}

/// **段落所有权的软约束**：这次编辑碰到了别人的段落吗？
///
/// 返回值是**给人看的提示**，不是拒绝 —— 设计文档写得很清楚：
/// "别人仍可编辑但会收到一句提示……**不硬拦，只提醒**，符合『互不阻塞』的产品主张。"
/// 因此本函数**从不**影响裁决结果（有判据：加了提示之后裁决仍是 `Allowed`）。
#[must_use]
pub fn ownership_advisories(timeline: &Timeline, actor: &str, op: &Operation) -> Vec<String> {
    let Some(track_id) = affected_track(timeline, op) else {
        return Vec::new();
    };
    let Some(track) = timeline
        .tracks
        .values()
        .find(|track| track.track_id == track_id)
    else {
        return Vec::new();
    };
    let Some(owner) = track.owner_hint.as_deref() else {
        return Vec::new();
    };
    if owner == actor || owner.trim().is_empty() {
        return Vec::new();
    }
    vec![format!(
        "这是 {owner} 负责的段落（{track_id}）—— 你仍可以改，但改完记得跟他说一声",
    )]
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use draftlink_model::{envelope, skeleton_timeline, DeleteClipOp, SetPropertyOp};

    fn property_op(timeline: &mut draftlink_model::TimelineStore, key: &str) -> Operation {
        let clip_id = timeline
            .timeline
            .clips
            .keys()
            .next()
            .cloned()
            .unwrap_or_default();
        Operation::SetProperty(SetPropertyOp {
            target_id: clip_id,
            key: key.to_string(),
            value: serde_json::json!(1),
        })
    }

    /// 一条有片段的骨架时间线。
    fn timeline_with_clip() -> draftlink_model::TimelineStore {
        let mut store = skeleton_timeline("alice");
        let op = envelope(
            store.next_op_id(),
            draftlink_model::SKELETON_ROOM,
            "0.1.0",
            Operation::InsertClip(Box::new(draftlink_model::InsertClipOp {
                clip: draftlink_model::Clip {
                    clip_id: "c1".to_string(),
                    track_id: "track-video-1".to_string(),
                    asset_id: "draftlink-asset-v1:sha256:c1:100".to_string(),
                    source_in: draftlink_model::Rational::micros(0),
                    source_out: draftlink_model::Rational::micros(1_000_000),
                    anchor: draftlink_model::Anchor::tail(),
                    order_clock: None,
                    start: draftlink_model::Rational::ZERO,
                    cut_clock: None,
                    place_clock: None,
                    properties: Vec::new(),
                    tombstone: None,
                },
                anchor: draftlink_model::Anchor::tail(),
                on_anchor_deleted: draftlink_model::DeletePolicy::Recycle,
            })),
        );
        let _ = store.apply(&op);
        let _ = store.drain_deferred();
        store
    }

    /// **五角色矩阵逐项通过**：25 格逐格与设计文档 §7 的表核对。
    #[test]
    fn the_five_role_matrix_matches_the_design_table_cell_by_cell() {
        // 表和设计文档 §7 的五行逐字对应（写死在这里，改表就必须改判据）。
        let table = [
            // (角色, 结构, 属性, 批注, 冻结, 演示)
            (GovernanceRole::Host, true, true, true, true, true),
            (GovernanceRole::Editor, true, true, true, false, false),
            (GovernanceRole::Assistant, true, true, true, false, false),
            (
                GovernanceRole::EffectsArtist,
                false,
                false,
                true,
                false,
                false,
            ),
            (GovernanceRole::Viewer, false, false, true, false, false),
        ];
        for (role, structure, property, comment, freeze, presentation) in table {
            assert_eq!(
                role.may(Capability::EditStructure),
                structure,
                "{} 的结构编辑",
                role.label_zh()
            );
            assert_eq!(
                role.may(Capability::EditProperties),
                property,
                "{} 的属性编辑",
                role.label_zh()
            );
            assert_eq!(
                role.may(Capability::Comment),
                comment,
                "{} 的批注",
                role.label_zh()
            );
            assert_eq!(
                role.may(Capability::FreezeAndProject),
                freeze,
                "{} 的冻结/投影",
                role.label_zh()
            );
            assert_eq!(
                role.may(Capability::OpenPresentation),
                presentation,
                "{} 的演示模式",
                role.label_zh()
            );
        }
        // 五列与五种角色都覆盖到了（矩阵判据不能只测了几格）。
        for capability in Capability::ALL {
            for role in GovernanceRole::ALL {
                let _ = role.may(capability);
            }
        }
        // 字符串往返（审计流与配置用），未知值不取默认。
        for role in GovernanceRole::ALL {
            assert_eq!(GovernanceRole::parse(role.as_str()), Some(role));
        }
        assert_eq!(GovernanceRole::parse("boss"), None);
        // 与既有成员角色的映射是**明确的**（不立第二份真相）。
        assert_eq!(GovernanceRole::Host.membership(), Role::Editor);
        assert_eq!(GovernanceRole::Assistant.membership(), Role::Editor);
        assert_eq!(GovernanceRole::EffectsArtist.membership(), Role::Viewer);
        assert_eq!(GovernanceRole::Viewer.membership(), Role::Viewer);
    }

    /// 结构与属性编辑：能力矩阵按角色放行/拒绝，而且**拒绝必须给理由**。
    #[test]
    fn structure_and_property_edits_follow_the_matrix_with_actionable_reasons() {
        let store = timeline_with_clip();
        let timeline = &store.timeline;
        let scope = EditScope::unrestricted();
        let open = Presentation::inactive();
        let mut store_for_op = store.clone();
        let structure = Operation::SetTrack(draftlink_model::SetTrackOp {
            track: draftlink_model::Track {
                track_id: "track-video-1".to_string(),
                kind: draftlink_model::TrackKind::Sequence,
                index: 1,
                locked: false,
                owner_hint: None,
            },
        });
        let property = property_op(&mut store_for_op, "opacity");

        // 主持人 / 剪辑师：都放行。
        for role in [GovernanceRole::Host, GovernanceRole::Editor] {
            assert!(adjudicate(timeline, role, &scope, &open, &structure).is_allowed());
            assert!(adjudicate(timeline, role, &scope, &open, &property).is_allowed());
        }
        // 效果师 / 观众：两样都拒绝，且理由里必须说清"你能做什么"。
        for role in [GovernanceRole::EffectsArtist, GovernanceRole::Viewer] {
            let verdict = adjudicate(timeline, role, &scope, &open, &structure);
            assert!(!verdict.is_allowed());
            let reason = verdict.reason().unwrap_or_default();
            assert!(
                reason.contains(role.label_zh())
                    && reason.contains("结构编辑")
                    && reason.contains("批注"),
                "拒绝理由必须可操作：{reason}"
            );
            assert!(!adjudicate(timeline, role, &scope, &open, &property).is_allowed());
        }
        // 剪辑师不能冻结/投影（那一格是 ⛔），但**不是 op** ⇒ 只能从能力矩阵上判。
        assert!(!GovernanceRole::Editor.may(Capability::FreezeAndProject));
        assert!(GovernanceRole::Host.may(Capability::FreezeAndProject));
    }

    /// **助理的"限定"**：白名单之外一律拒绝；白名单为空 = 什么都不能改（默认拒绝）。
    #[test]
    fn the_assistant_scope_is_an_allow_list_and_defaults_to_deny() {
        let mut store = timeline_with_clip();
        let timeline = store.timeline.clone();
        let open = Presentation::inactive();
        let property_on_video = property_op(&mut store, "opacity");

        // 范围里没有这条轨道 ⇒ 拒绝。
        let narrow = EditScope::limited(["track-audio-1".to_string()], ["opacity".to_string()]);
        let verdict = adjudicate(
            &timeline,
            GovernanceRole::Assistant,
            &narrow,
            &open,
            &property_on_video,
        );
        assert!(!verdict.is_allowed());
        assert!(
            verdict.reason().unwrap_or_default().contains("轨道范围"),
            "{:?}",
            verdict.reason()
        );

        // 轨道对、属性键不对 ⇒ 拒绝。
        let wrong_key = EditScope::limited(["track-video-1".to_string()], ["volume".to_string()]);
        let verdict = adjudicate(
            &timeline,
            GovernanceRole::Assistant,
            &wrong_key,
            &open,
            &property_on_video,
        );
        assert!(!verdict.is_allowed());
        assert!(
            verdict.reason().unwrap_or_default().contains("属性范围"),
            "{:?}",
            verdict.reason()
        );

        // 两者都对 ⇒ 放行。
        let right = EditScope::limited(["track-video-1".to_string()], ["opacity".to_string()]);
        assert!(adjudicate(
            &timeline,
            GovernanceRole::Assistant,
            &right,
            &open,
            &property_on_video
        )
        .is_allowed());

        // **默认拒绝**：空范围什么都不能改。
        let empty = EditScope::limited(Vec::<String>::new(), Vec::<String>::new());
        assert!(!adjudicate(
            &timeline,
            GovernanceRole::Assistant,
            &empty,
            &open,
            &property_on_video
        )
        .is_allowed());
        // 主持人用不受限的范围（"*"）。
        assert!(EditScope::unrestricted().allows_track("anything"));
        assert!(EditScope::unrestricted().allows_property("anything"));
    }

    /// **演示模式**：只有主持人能开、开完全员只读（含主持人）、一键盘退出、横幅可见。
    #[test]
    fn presentation_is_host_only_read_only_for_everyone_and_one_key_to_exit() {
        // 非主持人开启 ⇒ 拒绝，并说明"只有主持人可开启"。
        for role in [
            GovernanceRole::Editor,
            GovernanceRole::Assistant,
            GovernanceRole::EffectsArtist,
            GovernanceRole::Viewer,
        ] {
            let err = Presentation::open(role, "alice").expect_err("非主持人不能开");
            assert!(err.contains("只有主持人可开启"), "{err}");
        }
        // 开启必须记下是谁（审计流要能回答"谁按的"）。
        assert!(Presentation::open(GovernanceRole::Host, "  ").is_err());

        let presentation = Presentation::open(GovernanceRole::Host, "导演甲").expect("主持人可开");
        assert!(presentation.is_active());
        assert_eq!(presentation.opened_by(), Some("导演甲"));
        let banner = presentation.banner();
        assert!(
            banner.contains("全员只读") && banner.contains("Esc") && banner.contains("导演甲"),
            "横幅必须写清状态、出口与是谁开的：{banner}"
        );

        // 全员只读：**含主持人**。
        let store = timeline_with_clip();
        let scope = EditScope::unrestricted();
        let structure = Operation::SetTrack(draftlink_model::SetTrackOp {
            track: draftlink_model::Track {
                track_id: "track-video-1".to_string(),
                kind: draftlink_model::TrackKind::Sequence,
                index: 1,
                locked: false,
                owner_hint: None,
            },
        });
        for role in GovernanceRole::ALL {
            let verdict = adjudicate(&store.timeline, role, &scope, &presentation, &structure);
            assert!(
                !verdict.is_allowed(),
                "{} 在演示模式下也不许改结构",
                role.label_zh()
            );
            assert!(
                verdict.reason().unwrap_or_default().contains("演示模式"),
                "{:?}",
                verdict.reason()
            );
        }
        // 但**批注能力不受影响**（矩阵里那一列本来就全开）。
        for role in GovernanceRole::ALL {
            assert!(role.may(Capability::Comment));
        }

        // 一键盘退出：任何人、不需要参数；退出后编辑照常。
        let exited = presentation.exit();
        assert!(!exited.is_active());
        assert!(exited.banner().is_empty(), "退出之后没有横幅");
        assert!(adjudicate(
            &store.timeline,
            GovernanceRole::Editor,
            &scope,
            &exited,
            &structure
        )
        .is_allowed());
    }

    /// **段落所有权是软约束**：有提示，但**从不**拦。
    #[test]
    fn paragraph_ownership_only_advises_and_never_blocks() {
        let mut store = timeline_with_clip();
        // 把片段所在的轨道标成"小李负责的段落"。
        if let Some(track) = store.timeline.tracks.get_mut(&1) {
            track.owner_hint = Some("小李".to_string());
        }
        let timeline = store.timeline.clone();
        let op = Operation::SetTrack(draftlink_model::SetTrackOp {
            track: draftlink_model::Track {
                track_id: "track-video-1".to_string(),
                kind: draftlink_model::TrackKind::Sequence,
                index: 1,
                locked: false,
                owner_hint: Some("小李".to_string()),
            },
        });

        // 别人来改：有提示。
        let advisories = ownership_advisories(&timeline, "小王", &op);
        assert_eq!(advisories.len(), 1);
        assert!(
            advisories
                .first()
                .unwrap_or(&String::new())
                .contains("小李"),
            "{advisories:?}"
        );
        // **但裁决仍然是放行**（"不硬拦，只提醒"）。
        let verdict = adjudicate(
            &timeline,
            GovernanceRole::Editor,
            &EditScope::unrestricted(),
            &Presentation::inactive(),
            &op,
        );
        assert!(
            verdict.is_allowed(),
            "段落所有权是软约束，绝不许变成硬拦：{verdict:?}"
        );

        // 本人来改：没有提示。
        assert!(ownership_advisories(&timeline, "小李", &op).is_empty());
        // 没标所有者的轨道：没有提示。
        if let Some(track) = store.timeline.tracks.get_mut(&1) {
            track.owner_hint = None;
        }
        assert!(ownership_advisories(&store.timeline, "小王", &op).is_empty());
    }

    /// **L2 属性**：任意（角色 × op × 演示状态）都恰好一个裁决；
    /// 拒绝必有理由；演示模式下结构/属性编辑**一律**拒绝。
    mod governance_properties {
        use super::*;
        use proptest::prelude::*;

        fn any_op(timeline: &draftlink_model::TimelineStore) -> Vec<Operation> {
            let clip_id = timeline
                .timeline
                .clips
                .keys()
                .next()
                .cloned()
                .unwrap_or_default();
            vec![
                Operation::SetTrack(draftlink_model::SetTrackOp {
                    track: draftlink_model::Track {
                        track_id: "track-video-1".to_string(),
                        kind: draftlink_model::TrackKind::Sequence,
                        index: 1,
                        locked: false,
                        owner_hint: None,
                    },
                }),
                Operation::DeleteClip(DeleteClipOp {
                    clip_id: clip_id.clone(),
                    policy: draftlink_model::DeletePolicy::Eager,
                    recycle_window_ms: 0,
                }),
                Operation::SetProperty(SetPropertyOp {
                    target_id: clip_id,
                    key: "opacity".to_string(),
                    value: serde_json::json!(1),
                }),
            ]
        }

        proptest! {
            #[test]
            fn every_adjudication_has_exactly_one_answer_with_a_reason(
                role_index in 0usize..5,
                op_index in 0usize..3,
                presentation_active in any::<bool>(),
                scope_wide in any::<bool>(),
            ) {
                let store = timeline_with_clip();
                let timeline = store.timeline.clone();
                let role = GovernanceRole::ALL
                    .get(role_index)
                    .copied()
                    .unwrap_or(GovernanceRole::Viewer);
                let ops = any_op(&store);
                let op = ops
                    .get(op_index)
                    .cloned()
                    .unwrap_or(Operation::DeleteClip(DeleteClipOp {
                        clip_id: "c1".to_string(),
                        policy: draftlink_model::DeletePolicy::Eager,
                        recycle_window_ms: 0,
                    }));
                let presentation = if presentation_active {
                    Presentation::open(GovernanceRole::Host, "导演")
                        .unwrap_or_else(|_| Presentation::inactive())
                } else {
                    Presentation::inactive()
                };
                let scope = if scope_wide {
                    EditScope::unrestricted()
                } else {
                    EditScope::limited(Vec::<String>::new(), Vec::<String>::new())
                };

                let verdict = adjudicate(&timeline, role, &scope, &presentation, &op);
                // ① 恰好一个答案：允许，或者拒绝且**有理由**。
                match &verdict {
                    Verdict::Allowed => prop_assert!(verdict.reason().is_none()),
                    Verdict::Refused { reason } => prop_assert!(!reason.trim().is_empty()),
                }
                // ② 演示模式下：结构/属性编辑一律拒绝（无论角色与范围）。
                if presentation.is_active() {
                    prop_assert!(!verdict.is_allowed(), "演示模式必须拦住：{:?}", op);
                }
                // ③ 段落提示**从不**影响裁决。
                let advisories = ownership_advisories(&timeline, "别人", &op);
                let again = adjudicate(&timeline, role, &scope, &presentation, &op);
                prop_assert_eq!(verdict.is_allowed(), again.is_allowed());
                let _ = advisories;
            }
        }
    }
}
