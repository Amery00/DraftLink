//! 模型的公共数据类型（**唯一定义处**）。
//!
//! 为什么单独一个模块：`Clip` / `DerivedSpan` / `Track` 这些类型既出现在 op 载荷里，
//! 也出现在时间线状态里。如果它们被定义两遍（一份给 op、一份给状态），就一定会有
//! "转换时丢字段"的 bug —— 那是协同产品最贵的一类缺陷。所以这里定义一次，两边共用。

use serde::{Deserialize, Serialize};

use crate::time::{LogicalClock, Rational};

/// 顺序语义的真相所在：并发插入锚点（意图保持三件套之一）。
///
/// 序列型轨道上片段"排第几"由锚点决定，而不是由某个位置数字决定 —— 这样
/// 两人同时在同一处插入时不需要"抢位置"，只产生一个确定的相对顺序。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    /// 锚向哪个片段；`None` 表示「轨道头部 / 轨道尾部」。
    pub clip_id: Option<String>,
    /// `true` = 插在锚点之前。
    pub before: bool,
    /// 锚点片段被并发删除时回溯到的锚（保证插入不丢，WS1-03）。
    pub fallback_anchor: Option<String>,
}

impl Anchor {
    /// 轨道头部。
    #[must_use]
    pub const fn head() -> Self {
        Self {
            clip_id: None,
            before: true,
            fallback_anchor: None,
        }
    }

    /// 轨道尾部。
    #[must_use]
    pub const fn tail() -> Self {
        Self {
            clip_id: None,
            before: false,
            fallback_anchor: None,
        }
    }

    /// 锚定到某个片段之前。
    #[must_use]
    pub fn before_clip(clip_id: impl Into<String>) -> Self {
        Self {
            clip_id: Some(clip_id.into()),
            before: true,
            fallback_anchor: None,
        }
    }

    /// 锚定到某个片段之后。
    #[must_use]
    pub fn after_clip(clip_id: impl Into<String>) -> Self {
        Self {
            clip_id: Some(clip_id.into()),
            before: false,
            fallback_anchor: None,
        }
    }
}

/// 锚点解析的路径（可见化的依据）。
///
/// 取值与 `tests/timeline-scenarios/README.md` §1.5 的 `resolved.<clip_id>.via`
/// **逐个对齐** —— 这是驱动、UI 与审计三方共用的词表，改名即破坏下游。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionVia {
    /// 原锚点指向的片段存活。
    Anchor,
    /// 原锚点指向的片段是**回收窗口内**的墓碑（回收区的定义）。
    Recycle,
    /// 原锚点不可用，回溯到了非空的 `fallback_anchor`。
    Fallback,
    /// 回溯后落到轨道端点（`fallback_anchor` 为空或不可用）。
    FallbackBoundary,
    /// 原锚点的 `clip_id` 为空，直接落到轨道端点。
    Boundary,
}

impl ResolutionVia {
    /// 稳定的字符串名（`via` 断言与审计日志用）。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anchor => "anchor",
            Self::Recycle => "recycle",
            Self::Fallback => "fallback",
            Self::FallbackBoundary => "fallback_boundary",
            Self::Boundary => "boundary",
        }
    }
}

/// 锚点**解析结果**：解析到哪个目标、偏向哪边、以及是怎么解析到的。
///
/// # 为什么解析要成为内核里的一个具名函数
///
/// "锚点解析"在项目里有三个消费方：定序（`apply::recompute_track_order`）、
/// 用例驱动（`resolved.*` 断言）、前端布局。若三处各写一遍解析规则，它们一定会在
/// 某次改动后开始不一致 —— 而"顺序算错"正是协同产品最贵的一类缺陷。
/// 所以规则的**唯一实现**放在内核，消费方只读结果（§1.1 类型/规则唯一定义处）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnotatedAnchor {
    /// 解析到的目标：`None` = 轨道端点（头/尾由 [`Self::before`] 决定）。
    pub target: Option<String>,
    /// 目标偏向：`true` = 落在目标之前。
    pub before: bool,
    /// 解析路径。
    pub via: ResolutionVia,
    /// 原锚点的原文（诊断与修复文案用）。
    pub requested: Anchor,
}

impl AnnotatedAnchor {
    /// 是否落在了轨道头部。
    #[must_use]
    pub const fn is_head(&self) -> bool {
        self.target.is_none() && self.before
    }

    /// 是否落在了轨道尾部。
    #[must_use]
    pub const fn is_tail(&self) -> bool {
        self.target.is_none() && !self.before
    }

    /// 解析目标的展示名（`__head__` / `__tail__` / `<clip_id>`）。
    ///
    /// 与用例的 `resolved.<clip_id>.target` 断言取值一致。
    #[must_use]
    pub fn target_name(&self) -> &str {
        match &self.target {
            Some(id) => id.as_str(),
            None if self.before => "__head__",
            None => "__tail__",
        }
    }
}

/// 把「毫秒」换算成「逻辑 tick 数」。
///
/// 回收窗口按**逻辑 tick** 关闭，**绝不读 wall clock**（WS2-01，见
/// [`crate::Tombstone::recycle_window_ms`]）。协议常量是 **1 tick / ms**，
/// 因此这个函数目前是恒等映射 —— 但把它显式写成一个函数，是为了让"单位换算"
/// 这件事只有一处，将来若要改成别的比例，不会漏掉某个调用点。
#[must_use]
pub const fn logical_ticks_from_millis(ms: u64) -> u64 {
    ms
}

/// 删除策略（意图保持三件套之二：删除优先 + 回收区）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeletePolicy {
    /// 直接删除。
    Eager,
    /// 进回收区：窗口内并发插入仍锚定得到它，之后才物理回收。
    Recycle,
}

/// 轨道类型语义（§1.1 双轨道语义）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackKind {
    /// 序列型：**顺序为真相**，位置由派生引擎计算（视频主轨、字幕轨）。
    Sequence,
    /// 时间型：**位置为真相**，顺序由位置派生（音频、贴纸、效果轨）。
    Timed,
}

/// 属性值。属性走 LWW，值类型由 key 的契约定义；这里用 JSON 承载。
pub type PropertyValue = serde_json::Value;

/// 属性覆盖项。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropertyOverride {
    /// 属性键。
    pub key: String,
    /// 属性值。
    pub value: PropertyValue,
    /// 最后一次写入的时钟，LWW 决胜依据。
    pub last_write: LogicalClock,
}

/// 轨道。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// 轨道 id。
    pub track_id: String,
    /// 轨道类型。
    pub kind: TrackKind,
    /// 层序。
    pub index: u32,
    /// 是否锁定。**注意：这是"段落所有权提醒"，不是互斥锁**（WS2-04）。
    pub locked: bool,
    /// 段落归属提示：某人负责不代表别人不能改。
    pub owner_hint: Option<String>,
}

/// 删除标记（墓碑）。
///
/// 删除优先：删除不会被并发插入"复活"，但回收窗口内仍可被锚定 ——
/// 这是"并发插入不丢"和"删除说了算"能同时成立的唯一办法。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    /// 删除者。
    pub deleted_by: String,
    /// 删除时钟。
    pub deleted_at: LogicalClock,
    /// 回收区保留窗口（毫秒）。
    pub recycle_window_ms: u64,
    /// 删除策略。
    ///
    /// **为什么墓碑要记住策略**：`DeletePolicy` 决定两类**语义不同**的行为 ——
    /// - `Eager`：片段立刻退出定序（它不再占据顺序槽位）；
    /// - `Recycle`：窗口内仍占据槽位、仍是可解析的锚点目标。
    ///
    /// 只看 `recycle_window_ms > 0` 也能"猜到"策略，但那是**用数据反推意图**：
    /// 一旦将来出现"窗口设为 0 的 recycle"或"带窗口的 eager"，判断就会静默出错。
    /// 语义决定要显式记录，不要靠字段组合去推断。
    ///
    /// 注：`Tombstone` 是模型内部状态，不在 proto wire 契约里（wire 上只传
    /// `DeleteClipOp.policy`），因此加这个字段**不需要**走契约变更流。
    pub policy: DeletePolicy,
}

/// 片段状态。
///
/// `derived` 刻意**不是字段**：派生位置是算出来的，不是状态的一部分。把它存成字段
/// 会让两端"看起来不同、其实相同"，那是协同产品最贵的 bug 类型。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    /// 片段 id。
    pub clip_id: String,
    /// 所在轨道。
    pub track_id: String,
    /// 内容寻址素材引用（asset_id = 内容哈希）。
    pub asset_id: String,
    /// 素材内入点。
    pub source_in: Rational,
    /// 素材内出点。
    pub source_out: Rational,
    /// 顺序语义的真相（序列型轨道）。
    pub anchor: Anchor,
    /// 该片段"进入定序"时的逻辑时钟：**本片段 OpId 的时钟**，一经写入不再改变。
    ///
    /// # 为什么定序需要一个不随锚点变化的身份时钟
    ///
    /// 顺序是锚点的纯函数（见 `apply::recompute_track_order`），但拓扑排序里
    /// "同时就绪"的片段必须有一个**确定且与到达顺序无关**的决胜依据。
    /// `tests/timeline-scenarios/README.md` §2.3 把这条定死为：
    /// **取 OpId 最小者先输出**（OpId 全序 = `(lamport, actor, seq)`）。
    ///
    /// 先前用 `clip_id` 字典序决胜。它同样是确定的，但**与用例规范不一致**：
    /// 用例里"就绪集按 OpId 最小先出"是用户可见的顺序语义（并发插入同一锚点时，
    /// 谁先写下的插入排在前面），按 `clip_id` 决胜会让顺序取决于 id 的字符串形状
    /// ——那是"用数据形状冒充语义"，用例 S0-02 的期望值便无法由内核推导出来。
    ///
    /// **为什么必须是"进入定序时的时钟"而不是 `place_clock`**：`place_clock` 会随
    /// 每一次移动而更新，用它决胜就会让"排序结果"依赖"谁最后移动过这个片段"，
    /// 于是同一个锚点状态在两端可能排出不同顺序（正是 §5.2 意义上的分歧温床）。
    /// 定序身份必须**只由插入决定**。
    ///
    /// 注：`Clip` 是模型内部状态，不在 proto wire 契约里，因此加这个字段
    /// **不需要**走契约变更流（与 `cut_clock` / `place_clock` / `Tombstone.policy` 同理）。
    pub order_clock: Option<LogicalClock>,
    /// 锚点（以及 `start`）最后一次被写入的逻辑时钟。
    ///
    /// **与 [`Self::cut_clock`] 是同一类问题的同一个解法**：并发的两次移动
    /// （或"一次移动被暂缓、后来才排空"的迟到应用）必须按 LWW 决胜，
    /// 否则迟到的旧移动会覆盖掉更新的移动。
    /// 实测症状：正序收敛到 `c0.anchor = Some("c1")`，逆序收敛到 `None` —— 真正的状态分歧。
    pub place_clock: Option<LogicalClock>,
    /// 时间型轨道的位置真相。
    pub start: Rational,
    /// 切点（`source_in`/`source_out`）最后一次被写入的逻辑时钟。
    ///
    /// # 为什么需要它（这是一个真实的收敛缺陷修出来的字段）
    ///
    /// 两个人（或同一个人的两条离线裁剪）**并发**裁剪同一片段时，若只按
    /// "最后到达者赢"，两端会因到达顺序不同而得到不同时长 —— 实测中表现为：
    /// 正序收敛到 `100000 µs`，交错序收敛到 `100100/3 µs`（差约 33 µs，正好一帧）。
    /// 用户看到的是"我的成片时长和协作者看到的不一样"。
    ///
    /// 正确语义是 **LWW**：切点字段有唯一的最后写入者（按 `LogicalClock` 全序决胜），
    /// 与到达顺序无关。这与属性覆盖用的是同一条规则（见 [`PropertyOverride::last_write`]）。
    ///
    /// 注：`Clip` 是模型内部状态，不在 proto wire 契约里，因此加这个字段不需要走契约变更流。
    pub cut_clock: Option<LogicalClock>,
    /// 属性覆盖，按 key 有序（有序 = 指纹稳定 = 收敛判定可靠）。
    pub properties: Vec<PropertyOverride>,
    /// 墓碑：非空 = 已删除。
    pub tombstone: Option<Tombstone>,
}

impl Clip {
    /// 时长 = `source_out - source_in`。派生量，不落库。
    ///
    /// 返回 `Option` 而不是"夹取后的值"：负时长只可能来自非法输入，
    /// 该由修复器处理并**可见地**报告，而不是在这里静默修好。
    #[must_use]
    pub fn duration(&self) -> Option<Rational> {
        self.source_out.checked_sub(self.source_in)
    }

    /// 是否已删除。
    #[must_use]
    pub const fn is_deleted(&self) -> bool {
        self.tombstone.is_some()
    }
}

/// 派生位置。**不落库、不参与收敛**，由派生引擎按顺序 + 时长推导（§1.1）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedSpan {
    /// 起点。
    pub start: Rational,
    /// 时长。
    pub duration: Rational,
    /// 派生引擎版本，用于诊断"为什么两端位置不同"。
    pub revision: u64,
}

/// **效果意图**（WS4-03 / CHG-2026-006）：结构里"这里需要一个效果"的说明。
///
/// 它是**说明**，不是效果的实现：投影时变成剪映草稿里**带标记的占位片段 + 片段名说明**，
/// 效果师照做不迷路（设计文档 §5-3）。
///
/// # 为什么 `kind` 是 `String` 而不是枚举（刻意的，与 `TrackKind` 相反）
///
/// 效果意图的种类是**开放集合** —— 剪辑师会不断发明新的（"片头模板"/"卡点转场"/"贴纸跟随"…）。
/// 而"未知枚举值 ⇒ 报错、绝不取默认值"那条纪律（K-06 那一族）在这里会**拒绝一条完全合法的
/// 意图**：旧客户端遇到新种类时，两个人在同一条时间线上一个看得到、一个看不到 ——
/// 那正是协同产品最贵的分歧。因此契约规定：**`kind` 原样保存、原样显示**；
/// 投影遇到不认识的 kind，照原话写成占位说明（而不是猜它的语义）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectIntent {
    /// 意图 id（客户端生成，全局唯一）。
    pub intent_id: String,
    /// 种类（**开放集合**，原样保留）。
    pub kind: String,
    /// 人写的一句话（给效果师看，允许为空）。
    pub label: String,
    /// 位置（时间线坐标）。
    pub at: Rational,
    /// 跨度；`ZERO` = 一个"时刻"（点状意图，如"这里来一个转场"）。
    pub duration: Rational,
    /// 可选：希望落在哪条轨（空 = 由效果师定）。
    pub track_id: Option<String>,
    /// 最后一次写入的时钟（LWW 决胜依据，与属性覆盖同一条规则）。
    pub last_write: Option<LogicalClock>,
}

impl EffectIntent {
    /// 结束点（`at + duration`）；溢出或非法时长时返回 `None`。
    #[must_use]
    pub fn end(&self) -> Option<Rational> {
        self.at.checked_add(self.duration)
    }

    /// 是不是"一个时刻"（跨度为零）。
    #[must_use]
    pub fn is_moment(&self) -> bool {
        self.duration == Rational::ZERO
    }

    /// 时长是不是合法的（非负）。
    #[must_use]
    pub fn has_valid_span(&self) -> bool {
        self.duration.num() >= 0 && self.at.num() >= 0
    }
}

/// **批注**（CHG-2026-008 / WS5-04 的载体）：人对时间线上某处说的一句话。
///
/// # 与 [`EffectIntent`] 的区别：批注**不进交付物**
///
/// 效果意图会被投影成占位片段（它是给效果师的**工作说明**，进草稿）；
/// 批注只存在于协同状态与 `.dlproj` 里 —— 投影器**不读**这一列，
/// 因此它不可能变成剪映草稿里的内容。这条区别有判据盯着（同一时间线加不加批注，
/// 投影结果**逐字节相同**），不是一句注释。
///
/// # 为什么没有 `author` 字段
///
/// 作者由 `last_write.actor` 表达：每一次写入与更新都带逻辑时钟，而时钟里就有 actor。
/// 再加一个 `author` 字段就是**两处真相** —— 两者一旦漂移，界面上就会出现
/// "这句话是最新的，但署名是旧作者"这种无从解释的状态。
///
/// # 为什么 `text` 不在这里定长度上限
///
/// 上限属于**部署策略**（服务端帧大小、界面排版），不属于模型语义 —— 在这里拍一个数字，
/// 换一个部署就得改协议。超大载荷由服务端的帧上限挡住并**显式报错**；内核这边只拒绝
/// **空正文**（一条没有内容的批注不是批注）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    /// 批注 id（客户端生成，全局唯一）。
    pub comment_id: String,
    /// 正文（**空正文非法**：内核终局拒绝，不创建一条空批注）。
    pub text: String,
    /// 位置（时间线坐标）。
    pub at: Rational,
    /// 跨度；`ZERO` = 一个"时刻"的批注。
    pub duration: Rational,
    /// 可选：挂在哪条片段上（空 = 只针对时间点）。
    ///
    /// **不校验片段是否存在**：批注与片段是两条独立的 LWW 元素集合，并发时
    /// "批注先到、片段后到"是完全正常的形态；反过来，为一条**还没到达**的片段
    /// 拒绝批注会让结果取决于到达顺序 —— 那正是协同语义最忌的形状。
    pub clip_id: Option<String>,
    /// 待办态：`true` = 已处理。与正文走同一套 LWW（一次写入要么全生效，要么不生效）。
    pub resolved: bool,
    /// 最后一次写入的时钟（LWW 决胜依据，与属性覆盖同一条规则）。
    pub last_write: Option<LogicalClock>,
}

impl Comment {
    /// 结束点（`at + duration`）；溢出或非法时长时返回 `None`。
    #[must_use]
    pub fn end(&self) -> Option<Rational> {
        self.at.checked_add(self.duration)
    }

    /// 是不是"一个时刻"（跨度为零）。
    #[must_use]
    pub fn is_moment(&self) -> bool {
        self.duration == Rational::ZERO
    }

    /// 时间量是不是合法的（非负）。
    #[must_use]
    pub fn has_valid_span(&self) -> bool {
        self.duration.num() >= 0 && self.at.num() >= 0
    }

    /// 最后一次写入的 actor（= 作者；见类型文档"为什么没有 author 字段"）。
    #[must_use]
    pub fn author(&self) -> Option<&str> {
        self.last_write.as_ref().map(|clock| clock.actor.as_str())
    }
}
