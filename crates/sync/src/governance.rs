//! **权限与治理**（WS2-05；B4/IT14）。
//!
//! 设计条目原文（交互设计 §7「权限与治理」）给出了一张**五角色能力矩阵**：
//!
//! | 角色 | 结构编辑 | 属性编辑 | 批注 | **效果意图标注** | 冻结/投影 | 演示模式 |
//! |---|---|---|---|---|---|---|
//! | 主持人（主剪/导演） | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ 可开启 |
//! | 剪辑师 | ✅ | ✅ | ✅ | ✅ | ⛔ | — |
//! | 助理（挑素材/打点） | **限定轨道** | **限定属性** | ✅ | ✅（**限定轨道**） | ⛔ | — |
//! | 效果师（相位 2） | ⛔ | ⛔ | ✅ | **✅（G-89：这就是他的产出）** | ⛔ | — |
//! | 观众（客户/制片） | ⛔ | ⛔ | ✅ | ⛔（意图会进交付物，不是纯批注） | ⛔ | — |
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
//! # 六列里每列的载体（**写清哪一列走到哪**）
//!
//! | 列 | 载体 / 执行点 |
//! |---|---|
//! | 结构编辑 / 属性编辑 | op 通路（`ClientSession::queue` 是唯一入队漏斗；权威侧 `ClientRoom::push` 同一份裁决） |
//! | **批注** | **op 通路（CHG-2026-008，协议 0.7.0）**：`SetComment` / `RemoveComment` ⇒ `Capability::Comment`；**批注不进交付物**（投影器不读它），所以五角色全开（含观众） |
//! | **效果意图标注** | op 通路（CHG-2026-006），`Capability::AnnotateEffectIntent`（G-89 单列一列） |
//! | 冻结/投影 | **不是 op**：本地外壳动作，执行点在外壳导出漏斗（`Access::adjudicate_capability` 是必填参数） |
//! | 演示模式 | **不是 op**：全局状态，`Presentation` 只由主持人开启，开完全员只读（含主持人） |
//!
//! **前端已经接上第一块**（第 87 轮）：批注面板 + 外壳三条命令（`build_set_comment_op` /
//! `build_remove_comment_op` / `comments`）已经能用，观众也能过闸门（有判据）。
//! 仍未接的是**演示模式横幅 / 段落徽章 / 只读态**（它们需要"界面知道当前角色"这条通路）
//! 与协作者栏/待办的其余部分 —— 登记在 `known-gaps.md` 的 **G-86**。

use std::collections::{BTreeMap, BTreeSet};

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
    ///
    /// # 「效果意图标注」为什么单列一列（G-89，第 84 轮）
    ///
    /// 效果意图**是效果师的产出**（矩阵里"批注"那一列就是给他和观众的），但它会被投影成
    /// **占位片段**、进入交付物 ⇒ 它不是纯批注。在此之前它走 `EditStructure` 的兜底，
    /// 于是效果师**标不了自己的产出**（要让剪辑师代标）；而给"批注"补一个 op 载体是契约变更。
    /// 因此单列一列能力：**效果师 + 剪辑师 + 主持人**可以标注（观众不行 —— 他会因此
    /// 改变交付物），助理**按轨道范围**（`EditScope`）标注。
    #[must_use]
    pub const fn may(self, capability: Capability) -> bool {
        match (self, capability) {
            // 主持人：全开，且能开启演示模式。
            (Self::Host, _) => true,
            // 剪辑师：结构 + 属性 + 批注 + 效果意图标注；不能冻结/投影，也不能开演示模式。
            (
                Self::Editor,
                Capability::EditStructure
                | Capability::EditProperties
                | Capability::Comment
                | Capability::AnnotateEffectIntent,
            ) => true,
            (Self::Editor, _) => false,
            // 助理：**限定**结构/属性（范围由 [`EditScope`] 给）+ 批注 + 效果意图标注
            // （意图的 `track_hint` 落在范围之外时由范围裁决挡住 —— 见 `EditScope`）。
            (
                Self::Assistant,
                Capability::EditStructure
                | Capability::EditProperties
                | Capability::Comment
                | Capability::AnnotateEffectIntent,
            ) => true,
            (Self::Assistant, _) => false,
            // 效果师：批注 + **标注效果意图**（这就是这一列存在的理由）。
            (Self::EffectsArtist, Capability::Comment | Capability::AnnotateEffectIntent) => true,
            (Self::EffectsArtist, _) => false,
            // 观众：**只能批注** —— 效果意图会被投影进交付物，因此不在他的权限里。
            (Self::Viewer, Capability::Comment) => true,
            (Self::Viewer, _) => false,
        }
    }
}

/// 能力（矩阵的列）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Capability {
    /// 结构编辑（插入/移动/裁剪/删除/轨道）。
    EditStructure,
    /// 属性编辑（音量/速度/不透明度……）。
    EditProperties,
    /// 批注。
    Comment,
    /// **标注效果意图**（G-89：效果师的产出；会被投影成占位片段 ⇒ 不是纯批注）。
    AnnotateEffectIntent,
    /// 冻结与投影（交付）。
    FreezeAndProject,
    /// 开启演示模式。
    OpenPresentation,
}

impl Capability {
    /// 全部六列（矩阵判据逐项遍历用）。
    pub const ALL: [Self; 6] = [
        Self::EditStructure,
        Self::EditProperties,
        Self::Comment,
        Self::AnnotateEffectIntent,
        Self::FreezeAndProject,
        Self::OpenPresentation,
    ];

    /// 中文名。
    #[must_use]
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::EditStructure => "结构编辑",
            Self::AnnotateEffectIntent => "效果意图标注",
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
        // G-89（第 84 轮）：效果意图**不是**结构编辑 —— 它是效果师的产出，
        // 单列一列能力（否则它会掉进下面的兜底，效果师就标不了自己的产出）。
        Operation::SetEffectIntent(_) | Operation::RemoveEffectIntent(_) => {
            Capability::AnnotateEffectIntent
        }
        // CHG-2026-008：批注终于有了载体 —— 矩阵里"批注"那一列从"只有裁决、没有 op"
        // 变成**真的能落**的一条通路。它归 `Capability::Comment`（五角色全开，含观众），
        // 而且**不进交付物**（投影器不读批注）⇒ 它才是真正的"纯批注"。
        Operation::SetComment(_) | Operation::RemoveComment(_) => Capability::Comment,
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
        // 批注不绑定轨道：矩阵里"批注"那一列对助理也**没有**轨道范围限制
        // （范围只管"改结构/改属性"）。返回 `None` = 裁决不因"查不到轨道"而拒绝。
        Operation::SetComment(_) | Operation::RemoveComment(_) => None,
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

/// **一个 actor 的访问身份**：角色 + 编辑范围 + 演示模式状态。
///
/// 它是"把裁决接到通路上"所需的**全部输入**（会话/服务端各自持有它）。
/// `Default` = **剪辑师 + 不受限 + 演示模式关**：这是"打开就能剪"的默认体验
/// （与既有 `Role::Editor` 的默认值同源），因此**接上裁决不会改变既有行为** ——
/// 只有显式降级为效果师/观众/助理或开启演示模式时才会被拦。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    /// 产品角色。
    pub role: GovernanceRole,
    /// 编辑范围（只有助理用得上）。
    pub scope: EditScope,
    /// 演示模式状态。
    pub presentation: Presentation,
}

impl Default for Access {
    fn default() -> Self {
        Self {
            role: GovernanceRole::Editor,
            scope: EditScope::unrestricted(),
            presentation: Presentation::inactive(),
        }
    }
}

impl Access {
    /// 给定角色（演示模式关）。
    ///
    /// # 助理是**失败关闭**的例外（第 67 轮由"两个执行点同判"的判据当场抓出）
    ///
    /// 早先这个构造函数对**任何**角色都给不受限范围 —— 于是
    /// `Access::for_role(GovernanceRole::Assistant)` 造出来的助理**可以改任何轨道**，
    /// 而"限定"恰恰是助理这个角色的定义。这不是"少写一个参数"：它是**越权**，
    /// 而且形态极隐蔽（读代码的人看到 `for_role` 会以为"按角色配好了"）。
    /// 现在它与权威侧的 [`Grant::for_role`] 同一条规则：**代码里的默认值一律失败关闭**，
    /// 助理的范围必须用 [`Access::assistant`] 显式给。
    #[must_use]
    pub fn for_role(role: GovernanceRole) -> Self {
        let scope = if role == GovernanceRole::Assistant {
            // 空白名单 = 什么都不能改（与 `EditScope` 的默认语义一致）。
            EditScope::default()
        } else {
            EditScope::unrestricted()
        };
        Self {
            role,
            scope,
            presentation: Presentation::inactive(),
        }
    }

    /// 助理的访问身份（白名单范围）。
    #[must_use]
    pub fn assistant(
        track_ids: impl IntoIterator<Item = String>,
        property_keys: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            role: GovernanceRole::Assistant,
            scope: EditScope::limited(track_ids, property_keys),
            presentation: Presentation::inactive(),
        }
    }

    /// 裁决一个 op（转发到 [`adjudicate`]）。
    #[must_use]
    pub fn adjudicate(&self, timeline: &Timeline, op: &Operation) -> Verdict {
        adjudicate(timeline, self.role, &self.scope, &self.presentation, op)
    }

    /// 裁决一个**不是 op 的动作**（能力级，例如导出/投影）。
    ///
    /// 为什么必须单独有一个入口：矩阵里有**一列不是 op** —— **冻结/投影**是外壳的导出命令
    /// （它不改时间线，因此没有 op 载荷；硬造一条假 op 就会让"矩阵"和"真实动作"变成两回事）。
    /// 在调用点各写一遍 `if role != Host` 同样不行：那是**第二份**权限真相，
    /// 而 G-86 的原始形态正是"矩阵写好了、没人按它裁"。
    ///
    /// 语义两条：
    /// 1. **演示模式是全局只读**（含本地交付动作）：演示模式下连主持人也不许导出 ——
    ///    理由是"看片时误导出一份会被当成交付"。裁决里**点名出口**（一键盘退出），
    ///    因此"被拦住但出不去"不会发生（那是 §8 风险 18 的形态）；
    /// 2. **角色矩阵**：矩阵里 `冻结/投影` 只有主持人有（`GovernanceRole::may`）。
    #[must_use]
    pub fn adjudicate_capability(&self, capability: Capability) -> Verdict {
        if self.presentation.is_active() {
            return Verdict::Refused {
                reason: format!(
                    "演示模式正在运行（全局只读，含「{}」）：先退出演示模式（Esc）再做这件事",
                    capability.label_zh()
                ),
            };
        }
        if !self.role.may(capability) {
            return Verdict::Refused {
                reason: format!(
                    "{} 没有「{}」权限（设计文档 §7 的五角色矩阵）—— 请联系主持人代做",
                    self.role.label_zh(),
                    capability.label_zh()
                ),
            };
        }
        Verdict::Allowed
    }
}

/// **权威侧发给某个 actor 的授权**：产品角色 + 编辑范围。
///
/// # 它为什么与 [`Access`] 是两个类型（而不是"把演示模式也算进授权"）
///
/// [`Access`] 是**会话身份**："此刻这个人在这个会话里能做什么"，其中
/// **演示模式是会话状态**（谁在什么时候开、什么时候退），**不是一种授权**。
/// 把它塞进权威侧的授权表会立刻产生一个荒谬结论：**"某人被永久设为演示中"** ——
/// 那不是只读，那是把一个人钉死。因此权威侧只持有"角色 + 范围"，裁决时
/// **显式**用一份未开启的演示模式（见 [`Grant::adjudicate`]），
/// 而这一点写在类型上，不靠调用方自觉。
///
/// # 为什么角色必须是权威侧的东西（而不是客户端自报）
///
/// 客户端自报的角色等于**没有角色**：谁都能说自己是主持人。真正的身份凭证属
/// **G-52**（传输层认证，B4 私有化交付前落地）；在那之前，权威侧的台账来自
/// **部署配置**（服务端启动参数）—— 这是一个"可信度不高、但方向正确"的中间形态：
/// **客户端无法给自己提权**。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    /// 产品角色。
    role: GovernanceRole,
    /// 编辑范围（只有助理用得上）。
    scope: EditScope,
}

impl Grant {
    /// 给定角色 + **不受限**范围。
    ///
    /// **助理是例外**：它的"限定"就是它的定义，因此这里给它的是**空范围**
    /// （空 = 什么都不能改，见 [`EditScope`]）。也就是：代码里的默认值一律
    /// **失败关闭**，而配置字符串里写错必须**报错**（见 [`Grant::parse_spec`]）——
    /// 两条通道的要求不同，是因为它们的读者不同：前者是写代码的人，
    /// 后者是部署的人。
    #[must_use]
    pub fn for_role(role: GovernanceRole) -> Self {
        let scope = if role == GovernanceRole::Assistant {
            EditScope::default()
        } else {
            EditScope::unrestricted()
        };
        Self { role, scope }
    }

    /// 助理的授权（**显式**范围）。
    #[must_use]
    pub fn assistant(
        track_ids: impl IntoIterator<Item = String>,
        property_keys: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            role: GovernanceRole::Assistant,
            scope: EditScope::limited(track_ids, property_keys),
        }
    }

    /// 角色。
    #[must_use]
    pub const fn role(&self) -> GovernanceRole {
        self.role
    }

    /// 范围。
    #[must_use]
    pub fn scope(&self) -> &EditScope {
        &self.scope
    }

    /// 裁决一条 op（**权威侧口径**：演示模式按未开启处理，理由见类型文档）。
    ///
    /// 转发到同一个 [`adjudicate`]：**矩阵只有一份**，客户端漏斗与权威侧入口
    /// 用的是同一条规则 —— 两边各写一遍 `if role == ...` 正是 G-86 的原始形态。
    #[must_use]
    pub fn adjudicate(&self, timeline: &Timeline, op: &Operation) -> Verdict {
        adjudicate(
            timeline,
            self.role,
            &self.scope,
            &Presentation::inactive(),
            op,
        )
    }

    /// 从**部署配置**解析一个授权：
    ///
    /// - `host` / `editor` / `viewer` / `effects_artist`（不带范围）；
    /// - `assistant:<轨道 id,轨道 id>[;<属性键,属性键>]`（助理必须显式给范围）。
    ///
    /// # Errors
    /// 未知角色名、助理没给范围、非助理却给了范围 —— 都返回**可读的中文理由**。
    /// 配置错误必须响亮：一个静默降级（例如把 `assistant` 当成"什么都不能改"）
    /// 在部署现场表现为"助理改不动任何东西"，而没人知道是配置写错了。
    pub fn parse_spec(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let (role_text, scope_text) = match text.split_once(':') {
            Some((role, scope)) => (role.trim(), Some(scope)),
            None => (text, None),
        };
        let role = GovernanceRole::parse(role_text).ok_or_else(|| {
            let known: Vec<&str> = GovernanceRole::ALL.iter().map(|r| r.as_str()).collect();
            format!("不认识的角色 `{role_text}`（可用：{}）", known.join(" / "))
        })?;
        match (role, scope_text) {
            (GovernanceRole::Assistant, None) => Err(
                "助理必须显式给出范围（例如 assistant:track-audio-1;volume）—— \
                 空范围等于什么都不能改，那几乎不可能是本意"
                    .to_string(),
            ),
            (GovernanceRole::Assistant, Some(spec)) => {
                let (tracks, keys) = spec.split_once(';').map_or((spec, ""), |(t, k)| (t, k));
                let tracks = comma_list(tracks);
                let keys = comma_list(keys);
                if tracks.is_empty() && keys.is_empty() {
                    return Err("助理的范围是空的（例如 assistant:track-audio-1;volume）—— \
                         那等于什么都不能改"
                        .to_string());
                }
                Ok(Self::assistant(tracks, keys))
            }
            (_, Some(_)) => Err(format!(
                "{} 不接受范围（范围只对助理有意义）",
                role.label_zh()
            )),
            (_, None) => Ok(Self::for_role(role)),
        }
    }
}

/// 逗号分隔的清单（空项丢掉；全空返回空向量）。
fn comma_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// **权威侧的角色台账**：actor → [`Grant`]，外加一份**默认授权**。
///
/// # 为什么默认授权是"剪辑师"
///
/// 与 [`Access::default`] / [`crate::room::Role::default`] 同源：既有行为
///（"打开就能剪"）**不许**因为引入权限而改变 —— 否则几百条判据、20 组时序用例
/// 与 L5 长跑会一起变红，而那不是"权限变严格"，那是把默认值改坏了。
/// 要收紧部署就显式配（`--role-default viewer` + 例外名单），
/// 而"收紧"这件事必须**在部署命令行上看得见**。
///
/// # 为什么它是**不可变**的（builder 而不是 `set_role`）
///
/// 运行期可改的授权有一个很具体的危险形态：**改了 → 重启 → 回到配置值**，
/// 也就是"降级在重启后自己失效"（fail-open）。今天的做法是：
/// 授权只来自部署配置，改授权 = 改配置 + 重启（**重启不丢，因为配置不是状态**）。
/// 运行期授权变更需要契约（谁有权改、改动如何审计），登记在 G-52 / G-86。
///
/// # 它是白名单式的例外表
///
/// **没登记的 actor 拿默认授权**（今天 = 剪辑师）。因此"只允许名单里的人编辑"
/// 要把默认值改成 `viewer`；只列几个观众、默认仍是剪辑师，那是"给这几个人降级"。
/// 两种意图都合法，区别必须在配置里写出来 —— 而不是由读代码的人猜。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RolePolicy {
    /// 未登记 actor 的授权。
    default_grant: Grant,
    /// 例外名单（按 actor 有序）。
    grants: BTreeMap<String, Grant>,
}

impl RolePolicy {
    /// 所有人同一个角色（**默认** = 剪辑师）。
    #[must_use]
    pub fn everyone(role: GovernanceRole) -> Self {
        Self {
            default_grant: Grant::for_role(role),
            grants: BTreeMap::new(),
        }
    }

    /// 换掉默认授权（builder：**授权不可运行期变更**，见类型文档）。
    #[must_use]
    pub fn with_default(mut self, grant: Grant) -> Self {
        self.default_grant = grant;
        self
    }

    /// 给某个 actor 一个授权（builder）。actor 为空串是调用方错误：
    /// 空 actor 永远匹配不到任何参与者，配置入口（CLI）会在解析处拒绝它。
    #[must_use]
    pub fn assign(mut self, actor: impl Into<String>, grant: Grant) -> Self {
        self.grants.insert(actor.into().trim().to_string(), grant);
        self
    }

    /// 未登记 actor 的授权。
    #[must_use]
    pub fn default_grant(&self) -> &Grant {
        &self.default_grant
    }

    /// 某个 actor 的授权（名单优先，未登记 ⇒ 默认）。
    #[must_use]
    pub fn grant_of(&self, actor: &str) -> &Grant {
        self.grants.get(actor).unwrap_or(&self.default_grant)
    }

    /// 例外名单的条数（诊断）。
    #[must_use]
    pub fn exception_count(&self) -> usize {
        self.grants.len()
    }

    /// 例外名单里的 actor（**排序**）。
    ///
    /// 为什么需要它（而不是只用 [`Self::describe`] 给人看）：部署前自检要把
    /// "**配了角色但没配凭证**"的 actor 逐个点出来 —— 那种配置下任何人自称这个名字
    /// 就继承他的角色（`--require-credentials` 没开时是**提权可被冒充**），
    /// 而这是"两份台账各说各话"的形态，靠人眼看两行自述是看不出来的。
    #[must_use]
    pub fn exception_actors(&self) -> Vec<&str> {
        self.grants.keys().map(String::as_str).collect()
    }

    /// 一段可直接打印的自我描述（**启动自述**用它：配置错了要当场看得见）。
    #[must_use]
    pub fn describe(&self) -> String {
        if self.grants.is_empty() {
            return format!("默认 {}（无例外）", self.default_grant.role().label_zh());
        }
        let exceptions: Vec<String> = self
            .grants
            .iter()
            .map(|(actor, grant)| format!("{actor}={}", describe_grant(grant)))
            .collect();
        format!(
            "默认 {}；例外 {} 个：{}",
            self.default_grant.role().label_zh(),
            self.grants.len(),
            exceptions.join("、")
        )
    }
}

impl Default for RolePolicy {
    /// **默认 = 所有人剪辑师**：接上权限裁决**不改变任何既有行为**，
    /// 只有显式配置了例外或收紧了默认值才会出现拒绝。
    fn default() -> Self {
        Self::everyone(GovernanceRole::Editor)
    }
}

/// 一个授权的可读描述（启动自述与配置回显用）。
fn describe_grant(grant: &Grant) -> String {
    let role = grant.role();
    if role != GovernanceRole::Assistant {
        return role.label_zh().to_string();
    }
    let scope = grant.scope();
    format!(
        "{}（轨道 {:?}，属性 {:?}）",
        role.label_zh(),
        scope.track_ids,
        scope.property_keys
    )
}

/// 把拒绝变成**可见记录**（所有端用同一条规则：`rule` 固定、理由原样带上）。
///
/// 为什么统一在这里造：拒绝的理由必须**只有一份**（会话、服务端、审计流都用它），
/// 各端自己拼文案迟早会出现"客户端说没有权限、服务端说目标不存在"这种两套说法。
#[must_use]
pub fn refusal_notice(
    op_id: draftlink_model::OpId,
    verdict: &Verdict,
) -> draftlink_model::RepairNotice {
    draftlink_model::RepairNotice {
        op_id,
        rule: "permission_refused".to_string(),
        message: verdict
            .reason()
            .unwrap_or("没有权限（未给出理由 —— 这是缺陷，裁决必须带理由）")
            .to_string(),
        before: String::new(),
        after: String::new(),
    }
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

    /// **五角色矩阵逐项通过**：**六列** × 五角色逐格与设计文档 §7 的表核对。
    #[test]
    fn the_five_role_matrix_matches_the_design_table_cell_by_cell() {
        // 表和设计文档 §7 的五行逐字对应（写死在这里，改表就必须改判据）。
        // ⚠️ 第 5 列（效果意图标注）是 **G-89 的决策**（第 84 轮）：效果师**能**标自己的产出，
        //    观众**不能**（意图会被投影进交付物）。此前它掉在"结构编辑"的兜底里。
        let table = [
            // (角色, 结构, 属性, 批注, 效果意图标注, 冻结, 演示)
            (GovernanceRole::Host, true, true, true, true, true, true),
            (GovernanceRole::Editor, true, true, true, true, false, false),
            (
                GovernanceRole::Assistant,
                true,
                true,
                true,
                true,
                false,
                false,
            ),
            (
                GovernanceRole::EffectsArtist,
                false,
                false,
                true,
                true,
                false,
                false,
            ),
            (
                GovernanceRole::Viewer,
                false,
                false,
                true,
                false,
                false,
                false,
            ),
        ];
        for (role, structure, property, comment, effect_intent, freeze, presentation) in table {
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
                role.may(Capability::AnnotateEffectIntent),
                effect_intent,
                "{} 的效果意图标注（G-89 那一列）",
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

    // -----------------------------------------------------------------------
    // 接进通路（WS2-05 的执行点）：`ClientSession::queue` 是唯一的入队漏斗
    // -----------------------------------------------------------------------

    use crate::error::SyncError;
    use crate::session::{ClientSession, REJECTED_HISTORY_CAP};
    use draftlink_model::Project;

    fn session_with(access: Access) -> ClientSession {
        ClientSession::new("room-1", "alice", Project::empty("proj-1", "治理用例"))
            .with_access(access)
    }

    fn set_track_op() -> draftlink_model::Operation {
        draftlink_model::Operation::SetTrack(draftlink_model::SetTrackOp {
            track: draftlink_model::Track {
                track_id: "track-video-1".to_string(),
                kind: draftlink_model::TrackKind::Sequence,
                index: 1,
                locked: false,
                owner_hint: None,
            },
        })
    }

    /// **接上裁决不改变既有行为**（默认身份 = 剪辑师 + 不受限 + 演示模式关）。
    #[test]
    fn the_default_access_is_an_editor_and_changes_nothing() {
        let mut session = session_with(Access::default());
        assert_eq!(session.access().role, GovernanceRole::Editor);
        let op = set_track_op();
        let queued = session.local(op);
        assert!(queued.is_ok(), "默认身份下本地编辑必须照常成功");
        assert_eq!(session.pending.len(), 1, "入队成功");
        assert_eq!(session.permission_refusal_count(), 0);
    }

    /// **观众推结构编辑：被拦、不入队、理由可见**（这就是 G-86 之前缺失的执行点）。
    #[test]
    fn a_viewer_cannot_enqueue_a_structure_edit_and_the_refusal_is_visible() {
        let mut session = session_with(Access::for_role(GovernanceRole::Viewer));
        let op = set_track_op();
        let err = match session.local(op) {
            Ok(_) => unreachable!("观众不该能改结构"),
            Err(err) => err,
        };
        assert!(
            matches!(err, SyncError::PermissionRefused { .. }),
            "必须是权限拒绝（不是后端错误）：{err:?}"
        );
        assert!(err.to_string().contains("观众"), "理由要点名角色：{err}");
        assert!(session.pending.is_empty(), "被拒的 op **不许**进待确认队列");
        assert_eq!(session.permission_refusal_count(), 1);
        // 拒绝明细进了 `rejected`（与服务端拒绝共用一张表），规则名固定。
        let (rejected_op, notice) = session
            .rejected
            .first()
            .cloned()
            .unwrap_or_else(|| unreachable!("拒绝必须留下明细"));
        assert_eq!(rejected_op.kind_name(), "set_track");
        assert_eq!(notice.rule, "permission_refused");
        assert!(
            notice.message.contains("批注"),
            "理由要告诉他能做什么：{}",
            notice.message
        );

        // 换回剪辑师身份：同一条 op 立刻能入队（拒绝不是"把 op 弄坏了"）。
        session.set_access(Access::for_role(GovernanceRole::Editor));
        assert!(session.local(set_track_op()).is_ok());
        assert_eq!(session.pending.len(), 1);
    }

    /// **同一位观众可以批注**（CHG-2026-008 把矩阵里"批注"那一列真的接上了）。
    ///
    /// 这是"批注不进交付物 ⇒ 观众也能写"这条产品决策的**通路判据**：
    /// 不是矩阵里打了个勾，而是真的能过**唯一的入队漏斗**。
    #[test]
    fn a_viewer_can_enqueue_a_comment_through_the_same_funnel() {
        let mut session = session_with(Access::for_role(GovernanceRole::Viewer));
        let comment =
            draftlink_model::Operation::SetComment(Box::new(draftlink_model::SetCommentOp {
                comment: draftlink_model::Comment {
                    comment_id: "c-1".to_string(),
                    text: "客户：这里再留半秒".to_string(),
                    at: draftlink_model::Rational::ZERO,
                    duration: draftlink_model::Rational::ZERO,
                    clip_id: None,
                    resolved: false,
                    last_write: None,
                },
            }));
        session.local(comment).expect("观众应当能批注");
        assert_eq!(session.pending.len(), 1);
        assert_eq!(session.permission_refusal_count(), 0);
        // 同一条漏斗、同一位观众：结构编辑仍然被拦（"批注全开"不是"观众能写"）。
        assert!(session.local(set_track_op()).is_err());
    }

    /// `queue` 也走同一道闸门（**不许有绕过权限的旁路**）。
    #[test]
    fn the_queue_funnel_is_gated_too() {
        let mut session = session_with(Access::for_role(GovernanceRole::EffectsArtist));
        let op = envelope(session.next_op_id(), "room-1", "0.1.0", set_track_op());
        let queued = session.queue(op);
        assert!(!queued.is_enqueued(), "效果师也不能改结构");
        assert!(queued.reason().unwrap_or_default().contains("效果师"));
        assert!(session.pending.is_empty());

        // `try_local` 同样被拦（返回 None），而且拒绝**仍然可见**。
        let before = session.permission_refusal_count();
        assert!(session.try_local(set_track_op()).is_none());
        assert_eq!(
            session.permission_refusal_count(),
            before.saturating_add(1),
            "try_local 的拒绝也必须记下来（不许静默 None）"
        );
    }

    /// **演示模式接进通路**：连主持人都改不动；退出后立刻可用。
    #[test]
    fn presentation_blocks_everyone_at_the_session_entry_and_exit_restores_editing() {
        let presentation = Presentation::open(GovernanceRole::Host, "导演甲").expect("主持人可开");
        let mut session = session_with(Access {
            role: GovernanceRole::Host,
            scope: EditScope::unrestricted(),
            presentation: presentation.clone(),
        });
        let err = match session.local(set_track_op()) {
            Ok(_) => unreachable!("演示模式下不许改结构（含主持人）"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("演示模式"), "{err}");
        assert!(session.pending.is_empty());

        // 一键盘退出 ⇒ 编辑立刻恢复。
        session.set_access(Access {
            role: GovernanceRole::Host,
            scope: EditScope::unrestricted(),
            presentation: presentation.exit(),
        });
        assert!(session.local(set_track_op()).is_ok());
        assert_eq!(session.pending.len(), 1);
    }

    /// **助理范围接进通路**：范围外的轨道被拦，范围内的放行。
    #[test]
    fn the_assistant_scope_is_enforced_at_the_session_entry() {
        // 范围里只有 track-audio-1 ⇒ 落在 track-video-1 上（不存在也要按"查不到就不拦"？）
        // 这里先用一条**插入到 audio 轨**的 op 证明"范围内放行"，
        // 再用一条**插入到 video 轨**的 op 证明"范围外被拦"。
        let mut session = session_with(Access::assistant(
            ["track-audio-1".to_string()],
            ["opacity".to_string()],
        ));
        let insert_to = |track: &str| {
            draftlink_model::Operation::InsertClip(Box::new(draftlink_model::InsertClipOp {
                clip: draftlink_model::Clip {
                    clip_id: format!("c-{track}"),
                    track_id: track.to_string(),
                    asset_id: "draftlink-asset-v1:sha256:x:100".to_string(),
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
            }))
        };
        let allowed = session.local(insert_to("track-audio-1"));
        assert!(allowed.is_ok(), "范围内的轨道必须放行");
        let refused = match session.local(insert_to("track-video-1")) {
            Ok(_) => unreachable!("范围外的轨道必须被拦"),
            Err(err) => err,
        };
        assert!(
            refused.to_string().contains("tracks") || refused.to_string().contains("轨道范围"),
            "理由要说清范围：{refused}"
        );
        assert_eq!(session.pending.len(), 1, "只有范围内那条入队");
    }

    // -----------------------------------------------------------------------
    // 能力级裁决（矩阵里**不是 op** 的那一列：冻结/投影）
    // -----------------------------------------------------------------------

    /// **「冻结/投影」只有主持人能做**（矩阵这一列的逐格核对）。
    #[test]
    fn freeze_and_project_is_host_only() {
        for role in GovernanceRole::ALL {
            let verdict =
                Access::for_role(role).adjudicate_capability(Capability::FreezeAndProject);
            if role == GovernanceRole::Host {
                assert!(verdict.is_allowed(), "主持人必须能导出");
                continue;
            }
            assert!(!verdict.is_allowed(), "{} 不该能导出", role.label_zh());
            let reason = verdict.reason().unwrap_or_default();
            assert!(reason.contains(role.label_zh()), "理由要点名角色：{reason}");
            assert!(reason.contains("冻结/投影"), "理由要点名能力：{reason}");
            assert!(reason.contains("主持人"), "理由要告诉他能找谁：{reason}");
        }
        // 其余四列各自由自己的入口裁决，但"谁有这一列"**始终来自同一张表**：
        // 剪辑师能编辑与批注，而**开启演示模式不行**（矩阵里那一格只有主持人有 ✅ 可开启）。
        let editor = Access::for_role(GovernanceRole::Editor);
        for capability in [
            Capability::EditStructure,
            Capability::EditProperties,
            Capability::Comment,
        ] {
            assert!(
                editor.adjudicate_capability(capability).is_allowed(),
                "剪辑师的「{}」应当被允许",
                capability.label_zh()
            );
        }
        let open = editor.adjudicate_capability(Capability::OpenPresentation);
        assert!(
            !open.is_allowed(),
            "矩阵里「开启演示模式」只有主持人有 —— 剪辑师不许自己开"
        );
    }

    /// **演示模式连主持人的交付动作也拦**，而且理由里**点名出口**（一键盘退出）。
    #[test]
    fn presentation_blocks_the_hosts_delivery_actions_too() {
        let presentation = Presentation::open(GovernanceRole::Host, "导演甲").expect("主持人可开");
        let demo = Access {
            role: GovernanceRole::Host,
            scope: EditScope::unrestricted(),
            presentation: presentation.clone(),
        };
        let verdict = demo.adjudicate_capability(Capability::FreezeAndProject);
        assert!(!verdict.is_allowed(), "演示模式下连主持人也不许导出");
        let reason = verdict.reason().unwrap_or_default();
        assert!(reason.contains("演示模式"), "{reason}");
        assert!(reason.contains("Esc"), "理由必须说清怎么出去：{reason}");
        // **出口真的通**：退出之后同一次导出立刻允许（"被拦住但出不去"不会发生）。
        let exited = Access {
            presentation: presentation.exit(),
            ..demo
        };
        assert!(exited
            .adjudicate_capability(Capability::FreezeAndProject)
            .is_allowed());
    }

    /// **L2 属性**：任意（角色 × 演示状态 × 五种能力）都恰好一个裁决，
    /// 拒绝必有非空理由，且演示模式开着时**一律**拒绝。
    mod capability_properties {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn every_capability_gets_exactly_one_verdict(
                role_index in 0usize..5,
                capability_index in 0usize..5,
                presentation_active in any::<bool>(),
            ) {
                let role = GovernanceRole::ALL
                    .get(role_index)
                    .copied()
                    .unwrap_or(GovernanceRole::Viewer);
                let capability = Capability::ALL
                    .get(capability_index)
                    .copied()
                    .unwrap_or(Capability::Comment);
                let presentation = if presentation_active {
                    Presentation::open(GovernanceRole::Host, "导演")
                        .unwrap_or_else(|_| Presentation::inactive())
                } else {
                    Presentation::inactive()
                };
                let access = Access { role, scope: EditScope::unrestricted(), presentation };
                let verdict = access.adjudicate_capability(capability);

                match &verdict {
                    Verdict::Allowed => prop_assert!(verdict.reason().is_none()),
                    Verdict::Refused { reason } => prop_assert!(!reason.trim().is_empty()),
                }
                if presentation_active {
                    prop_assert!(!verdict.is_allowed(), "演示模式必须拦住：{:?}", capability);
                } else {
                    // 没有演示模式时，裁决**只**取决于矩阵那一格。
                    prop_assert_eq!(verdict.is_allowed(), role.may(capability));
                }
            }
        }
    }

    /// **L2 属性**：会话入口对任意（角色 × op × 演示状态）**要么入队、要么拒绝并留明细**，
    /// 绝不允许"既没入队也没记录"（那就是静默丢弃）。
    mod entry_properties {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn every_submission_is_either_enqueued_or_refused_with_a_record(
                role_index in 0usize..5,
                presentation_active in any::<bool>(),
                property_op in any::<bool>(),
            ) {
                let role = GovernanceRole::ALL
                    .get(role_index)
                    .copied()
                    .unwrap_or(GovernanceRole::Viewer);
                let presentation = if presentation_active {
                    Presentation::open(GovernanceRole::Host, "导演")
                        .unwrap_or_else(|_| Presentation::inactive())
                } else {
                    Presentation::inactive()
                };
                let mut session = session_with(Access {
                    role,
                    scope: EditScope::unrestricted(),
                    presentation,
                });
                let kind = if property_op {
                    draftlink_model::Operation::SetProperty(draftlink_model::SetPropertyOp {
                        target_id: "nobody".to_string(),
                        key: "opacity".to_string(),
                        value: serde_json::json!(1),
                    })
                } else {
                    set_track_op()
                };
                let op = envelope(session.next_op_id(), "room-1", "0.1.0", kind);
                let pending_before = session.pending.len();
                let refusals_before = session.permission_refusal_count();
                let rejected_before = session.rejected.len();

                let queued = session.queue(op);
                let pending_after = session.pending.len();
                let refusals_after = session.permission_refusal_count();

                if queued.is_enqueued() {
                    // 入队：pending 必须恰好 +1，且没有新增拒绝。
                    prop_assert_eq!(pending_after, pending_before + 1);
                    prop_assert_eq!(refusals_after, refusals_before);
                } else {
                    // 拒绝：pending 不变、恰好一条新拒绝、理由非空、明细里有记录。
                    prop_assert_eq!(pending_after, pending_before, "被拒的 op 不许入队");
                    prop_assert_eq!(refusals_after, refusals_before + 1);
                    prop_assert!(!queued.reason().unwrap_or_default().trim().is_empty());
                    prop_assert!(
                        session.rejected.len() > rejected_before || session.rejected.len() == REJECTED_HISTORY_CAP,
                        "拒绝必须留下明细"
                    );
                }
            }
        }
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

    // -----------------------------------------------------------------------
    // 权威侧台账（第 67 轮：G-86① —— 让"矩阵说不行"在权威侧真的算数）
    // -----------------------------------------------------------------------

    /// 配置字符串：合法取值都解析得出来，写错了一律**响亮报错**。
    #[test]
    fn grant_parsing_is_loud_about_config_mistakes() {
        for role in GovernanceRole::ALL {
            if role == GovernanceRole::Assistant {
                continue;
            }
            let grant = Grant::parse_spec(role.as_str())
                .unwrap_or_else(|e| panic!("{} 应当能解析：{e}", role.as_str()));
            assert_eq!(grant.role(), role);
            assert_eq!(grant.scope(), &EditScope::unrestricted());
        }
        // 助理**必须**给范围：不给就是配置错误（而不是静默变成"什么都不能改"）。
        let err = Grant::parse_spec("assistant").err().unwrap_or_default();
        assert!(err.contains("助理必须显式给出范围"), "{err}");
        let err = Grant::parse_spec("assistant:  ;  ")
            .err()
            .unwrap_or_default();
        assert!(err.contains("范围是空的"), "{err}");
        // 给了范围就真的带上（轨道 + 属性两半）。
        let grant = Grant::parse_spec("assistant: track-audio-1 , track-video-2 ; volume")
            .unwrap_or_else(|e| panic!("应当能解析：{e}"));
        assert_eq!(grant.role(), GovernanceRole::Assistant);
        assert!(grant.scope().allows_track("track-audio-1"));
        assert!(grant.scope().allows_track("track-video-2"));
        assert!(!grant.scope().allows_track("track-video-1"));
        assert!(grant.scope().allows_property("volume"));
        assert!(!grant.scope().allows_property("opacity"));
        // 非助理给范围：报错（范围只对助理有意义 —— 静默忽略会让配置骗人）。
        let err = Grant::parse_spec("editor:track-video-1")
            .err()
            .unwrap_or_default();
        assert!(err.contains("不接受范围"), "{err}");
        // 不认识的角色：报错并列出可用值。
        let err = Grant::parse_spec("boss").err().unwrap_or_default();
        assert!(
            err.contains("不认识的角色") && err.contains("viewer"),
            "{err}"
        );
    }

    /// 代码里的默认值**失败关闭**：助理没给范围 = 什么都不能改（不是"什么都能改"）。
    #[test]
    fn a_code_default_grant_for_an_assistant_is_fail_closed() {
        let store = timeline_with_clip();
        let grant = Grant::for_role(GovernanceRole::Assistant);
        let property = Operation::SetProperty(SetPropertyOp {
            target_id: "c1".to_string(),
            key: "opacity".to_string(),
            value: serde_json::json!(1),
        });
        let verdict = grant.adjudicate(&store.timeline, &property);
        assert!(!verdict.is_allowed(), "空范围必须什么都不许");
        assert!(
            verdict.reason().unwrap_or_default().contains("范围"),
            "理由要说清是范围问题：{:?}",
            verdict.reason()
        );
        // 而"不受限"的角色默认值照旧放行（既有行为不变）。
        assert!(Grant::for_role(GovernanceRole::Editor)
            .adjudicate(&store.timeline, &property)
            .is_allowed());
    }

    /// 权威侧入口与客户端漏斗**同判**（一份矩阵，两个执行点）。
    ///
    /// 这条判据守的是 G-86 的原始形态："矩阵写好了，两边各写一遍 `if role == …`" ——
    /// 那种写法迟早两边不一致，而"客户端说不行、权威侧说行"就是最坏的一种组合。
    #[test]
    fn the_authority_and_the_client_funnel_agree_on_every_role() {
        let store = timeline_with_clip();
        let mut store_for_property = store.clone();
        let property = property_op(&mut store_for_property, "opacity");
        let structure = Operation::SetTrack(draftlink_model::SetTrackOp {
            track: draftlink_model::Track {
                track_id: "track-video-1".to_string(),
                kind: draftlink_model::TrackKind::Sequence,
                index: 1,
                locked: false,
                owner_hint: None,
            },
        });
        let mut allowed_in_authority = 0usize;
        let mut refused_in_authority = 0usize;
        for role in GovernanceRole::ALL {
            let authority = Grant::for_role(role);
            let client = Access::for_role(role);
            for op in [&structure, &property] {
                let from_authority = authority.adjudicate(&store.timeline, op);
                let from_client = client.adjudicate(&store.timeline, op);
                assert_eq!(
                    from_authority.is_allowed(),
                    from_client.is_allowed(),
                    "{} 对 {:?} 的裁决必须两处一致",
                    role.label_zh(),
                    op
                );
                assert_eq!(from_authority.reason(), from_client.reason());
                if from_authority.is_allowed() {
                    allowed_in_authority += 1;
                } else {
                    refused_in_authority += 1;
                }
            }
        }
        // 夹具自检：这一轮输入里**两种答案都出现过** —— 否则"两边一致"毫无意义。
        assert!(
            allowed_in_authority > 0 && refused_in_authority > 0,
            "夹具必须同时造出放行与拒绝（放行 {allowed_in_authority} 次、拒绝 {refused_in_authority} 次）"
        );
    }

    /// 台账：默认值 + 例外名单；查询是**全函数**（任何 actor 都有授权）。
    #[test]
    fn the_role_policy_is_total_and_its_default_is_the_old_behaviour() {
        let default = RolePolicy::default();
        for actor in ["alice", "", "  ", "不存在的设备", "@server"] {
            assert_eq!(
                default.grant_of(actor).role(),
                GovernanceRole::Editor,
                "未登记 actor 必须拿默认授权（既有行为：打开就能剪）"
            );
        }
        assert_eq!(default.exception_count(), 0);
        assert!(default.describe().contains("默认 剪辑师"));

        let policy = RolePolicy::default()
            .assign(
                "alice",
                Grant::parse_spec("viewer").unwrap_or_else(|e| unreachable!("{e}")),
            )
            .assign(
                "bob",
                Grant::parse_spec("assistant:track-audio-1;volume")
                    .unwrap_or_else(|e| unreachable!("{e}")),
            )
            .with_default(Grant::for_role(GovernanceRole::Viewer));
        assert_eq!(policy.grant_of("alice").role(), GovernanceRole::Viewer);
        assert_eq!(policy.grant_of("bob").role(), GovernanceRole::Assistant);
        // 名单外的人拿到被**收紧**的默认值（"只允许名单里的人编辑"这种做法）。
        assert_eq!(policy.grant_of("carol").role(), GovernanceRole::Viewer);
        assert_eq!(policy.exception_count(), 2);
        let text = policy.describe();
        assert!(
            text.contains("alice=观众")
                && text.contains("bob=助理")
                && text.contains("track-audio-1"),
            "启动自述必须能看出配置长什么样：{text}"
        );
        // 名字两边带空白也要能查到（配置是手写的）。
        assert_eq!(policy.grant_of(" alice ").role(), GovernanceRole::Viewer);
    }

    /// **L2 属性**：任意（角色 × op × 范围）下，权威侧与客户端入口的裁决**逐项相同**，
    /// 且拒绝一定带非空理由 —— "一份矩阵、两个执行点"必须在整个输入空间上成立。
    mod authority_properties {
        use super::*;
        use proptest::prelude::*;

        /// 三种 op（结构 / 删除 / 属性）—— 覆盖矩阵里两列可被 op 表达的能力。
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
            fn the_two_enforcement_points_never_disagree(
                role_index in 0usize..5,
                op_index in 0usize..3,
                scope_wide in any::<bool>(),
            ) {
                let store = timeline_with_clip();
                let ops = any_op(&store);
                let op = match ops.get(op_index) {
                    Some(op) => op.clone(),
                    None => Operation::DeleteClip(DeleteClipOp {
                        clip_id: "c1".to_string(),
                        policy: draftlink_model::DeletePolicy::Eager,
                        recycle_window_ms: 0,
                    }),
                };
                let role = GovernanceRole::ALL
                    .get(role_index)
                    .copied()
                    .unwrap_or(GovernanceRole::Viewer);
                let scope = if scope_wide {
                    EditScope::unrestricted()
                } else {
                    EditScope::limited(["track-audio-1".to_string()], ["volume".to_string()])
                };
                let grant = if role == GovernanceRole::Assistant {
                    Grant::assistant(
                        scope.track_ids.iter().cloned(),
                        scope.property_keys.iter().cloned(),
                    )
                } else {
                    Grant::for_role(role)
                };
                let from_authority = grant.adjudicate(&store.timeline, &op);
                let from_client = Access {
                    role,
                    scope: scope.clone(),
                    presentation: Presentation::inactive(),
                }
                .adjudicate(&store.timeline, &op);
                prop_assert_eq!(from_authority.is_allowed(), from_client.is_allowed());
                prop_assert_eq!(from_authority.reason(), from_client.reason());
                if !from_authority.is_allowed() {
                    prop_assert!(!from_authority.reason().unwrap_or_default().trim().is_empty());
                }
            }
        }
    }

    /// **批注的权限：五角色全开，包括观众**（CHG-2026-008）。
    ///
    /// 矩阵里"批注"那一列为什么对观众也开：不是"观众也是人"，而是**批注不进交付物**
    /// （投影器不读它）—— 它不会改变客户看到的片子。对照判据：同一个观众发结构编辑
    /// 必须被拒，而且理由要告诉他"你能做什么"。
    #[test]
    fn every_role_may_annotate_including_the_viewer() {
        let store = timeline_with_clip();
        let open = Presentation::inactive();
        let scope = EditScope::unrestricted();
        let set_comment = Operation::SetComment(Box::new(draftlink_model::SetCommentOp {
            comment: draftlink_model::Comment {
                comment_id: "c-1".to_string(),
                text: "这里我想再留半秒".to_string(),
                at: draftlink_model::Rational::ZERO,
                duration: draftlink_model::Rational::ZERO,
                clip_id: None,
                resolved: false,
                last_write: None,
            },
        }));
        let remove_comment = Operation::RemoveComment(draftlink_model::RemoveCommentOp {
            comment_id: "c-1".to_string(),
        });
        for role in GovernanceRole::ALL {
            for op in [&set_comment, &remove_comment] {
                let verdict = adjudicate(&store.timeline, role, &scope, &open, op);
                assert!(
                    verdict.is_allowed(),
                    "{} 应当能批注（矩阵里批注那一列对五角色全开），却被拒：{:?}",
                    role.label_zh(),
                    verdict.reason()
                );
            }
        }

        // 对照：观众**不能**改结构 —— "批注全开"不等于"观众能干别的"。
        let structure = Operation::SetTrack(draftlink_model::SetTrackOp {
            track: draftlink_model::Track {
                track_id: "track-video-1".to_string(),
                kind: draftlink_model::TrackKind::Sequence,
                index: 1,
                locked: false,
                owner_hint: None,
            },
        });
        let refused = adjudicate(
            &store.timeline,
            GovernanceRole::Viewer,
            &scope,
            &open,
            &structure,
        );
        assert!(!refused.is_allowed());
        assert!(
            refused.reason().unwrap_or_default().contains("批注"),
            "拒绝理由要告诉观众「你能做什么」：{:?}",
            refused.reason()
        );

        // 批注不绑定轨道 ⇒ 助理的空范围也不挡它（范围只管结构/属性）。
        let assistant = EditScope::limited(Vec::<String>::new(), Vec::<String>::new());
        assert!(adjudicate(
            &store.timeline,
            GovernanceRole::Assistant,
            &assistant,
            &open,
            &set_comment
        )
        .is_allowed());

        // 演示模式：连批注也停 —— "全员只读"是全局的，不按 op 开例外。
        let presentation = Presentation::open(GovernanceRole::Host, "导演").expect("主持人可开");
        assert!(!adjudicate(
            &store.timeline,
            GovernanceRole::Host,
            &scope,
            &presentation,
            &set_comment
        )
        .is_allowed());
    }
}
