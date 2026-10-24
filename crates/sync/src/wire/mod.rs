//! **线格式适配层**：`draftlink-model`（语义形态）⇄ `draftlink-proto::v1`（wire 形态）。
//!
//! # 为什么这一层必须存在，而且必须是唯一的一层
//!
//! `crates/proto` 的文档已经把道理写好了：两边有同名类型（`Rational` / `Anchor` /
//! `Clip` / `Op` …）但**不是同一批类型**。语义形态里 `Anchor.clip_id` 是
//! `Option<String>`（proto3 没有可空字符串，wire 上是空串）；语义形态里
//! `Clip` **没有** `derived`（派生是算出来的，不进状态），而 wire 上有这个载体字段。
//!
//! 因此必须有显式转换。而"必须有"的反面同样重要：**只能有一处**。
//! 如果每个调用点各写一遍字段搬运，那么"空串还是 None""derived 要不要填"
//! 这类判断就会在十几处各答一次，且答案会漂移 —— 症状是**两端对同一个 op
//! 理解不同**，属 D0 级（§5.2）。所以本模块把转换收成一个函数对，其余代码只准调用它。
//!
//! # 为什么用 `prost` 而不是自己拼字节
//!
//! `draftlink_proto::v1` 的每个类型都已 `derive(::prost::Message)`，
//! 线格式编解码由 `prost` 生成。自己再实现一份 protobuf 编码就是**第二个真相源**，
//! 而且 protobuf 的 varint/zigzag/字段序细节极难靠"看起来对"验收。
//! 因此这里只做**类型搬运**，字节交给 `prost`。见 [`encode_op`] / [`decode_op`]。
//!
//! # 未知枚举值的处置：报错，不取默认
//!
//! proto3 的枚举字段在 wire 上就是一个 `i32`。prost 会把它原样读进来（不认识的
//! 值也照样是 `i32`）。此时**绝不能** `unwrap_or_default()` —— 把未知的
//! `TrackKind` 当成 `Sequence`（默认值）会让一条时间型轨道上的片段被按"顺序为真相"
//! 定序，**用户看到的位置整个变了，而且没有任何提示**。
//! 所以未知值一律返回错误（[`SyncError::Backend`]），由调用方决定是丢弃还是提示。
//!
//! 反向（语义 → wire）不存在未知值问题：语义枚举是封闭的。

use draftlink_model::{
    Anchor, Clip, DeletePolicy, LogicalClock, Op, OpId, Operation, Project, PropertyOverride,
    Rational, RepairNotice, Tombstone, Track, TrackKind,
};
use draftlink_proto::prost::Message as _;
use draftlink_proto::v1;
use serde_json::Value as JsonValue;

use crate::error::{SyncError, SyncResult};

// ---------------------------------------------------------------------------
// 标量 / 小类型
// ---------------------------------------------------------------------------

/// `Rational` → wire。字段同名同单位（微秒基准的有理数，ADR-0006）。
///
/// 注意：`num`/`den` 在 wire 上是 **int64**，模型里是 `i64` —— 两边都是整数，
/// 不存在浮点通路（`clippy::float_arithmetic` 在两端都是 deny）。
#[must_use]
pub fn rational_to_wire(value: Rational) -> v1::Rational {
    v1::Rational {
        num: value.num(),
        den: value.den(),
    }
}

/// wire → `Rational`。
///
/// `den = 0` 或 `den < 0` 在模型里非法（`Rational` 是不变量类型），
/// 因此这里**必须**校验：wire 上的字节可能来自任何一个（甚至敌意的）对端。
pub fn rational_from_wire(value: &v1::Rational) -> SyncResult<Rational> {
    Rational::new(value.num, value.den).ok_or_else(|| SyncError::Backend {
        message: format!(
            "wire 上的有理数非法：{}/{}（分母必须 > 0，且不可约分后溢出）",
            value.num, value.den
        ),
    })
}

/// `LogicalClock` → wire。
#[must_use]
pub fn clock_to_wire(clock: &LogicalClock) -> v1::LogicalClock {
    v1::LogicalClock {
        lamport: clock.lamport,
        actor: clock.actor.clone(),
        seq: clock.seq,
    }
}

/// wire → `LogicalClock`。
///
/// `actor` 为空串在模型里是非法身份（actor 是设备级 id，空串无法区分两端），
/// 而 proto3 无法表达"缺失"，空串就是缺省值 —— 因此这里把它当成错误，
/// 而不是接受一个"匿名 actor"（那会让两条不同的 op 在幂等层互相顶掉）。
pub fn clock_from_wire(value: &v1::LogicalClock) -> SyncResult<LogicalClock> {
    if value.actor.is_empty() {
        return Err(SyncError::Backend {
            message: "wire 上的逻辑时钟缺 actor（actor 是设备级身份，空串无法区分两端）"
                .to_string(),
        });
    }
    Ok(LogicalClock::new(value.lamport, &value.actor, value.seq))
}

/// `OpId` → wire。
#[must_use]
pub fn op_id_to_wire(id: &OpId) -> v1::OpId {
    v1::OpId {
        clock: Some(clock_to_wire(&id.clock)),
    }
}

/// wire → `OpId`。
pub fn op_id_from_wire(value: &v1::OpId) -> SyncResult<OpId> {
    let clock = value.clock.as_ref().ok_or_else(|| SyncError::Backend {
        message: "wire 上的 OpId 缺 clock（op 的身份不可缺省）".to_string(),
    })?;
    Ok(OpId::new(clock_from_wire(clock)?))
}

// ---------------------------------------------------------------------------
// 枚举：未知值必须响亮失败
// ---------------------------------------------------------------------------

/// `TrackKind` → wire 枚举的 `i32`。
#[must_use]
pub fn track_kind_to_wire(kind: TrackKind) -> i32 {
    match kind {
        TrackKind::Sequence => v1::TrackKind::Sequence as i32,
        TrackKind::Timed => v1::TrackKind::Timed as i32,
    }
}

/// wire → `TrackKind`。未知值报错（理由见模块文档）。
pub fn track_kind_from_wire(raw: i32) -> SyncResult<TrackKind> {
    match v1::TrackKind::try_from(raw) {
        Ok(v1::TrackKind::Sequence) => Ok(TrackKind::Sequence),
        Ok(v1::TrackKind::Timed) => Ok(TrackKind::Timed),
        Ok(v1::TrackKind::Unspecified) | Err(_) => Err(SyncError::Backend {
            message: format!(
                "wire 上的 TrackKind 未知或未指定：{raw}。\
                 不能取默认值 —— 把时间型轨道当成序列型会让片段位置整个改变且无提示"
            ),
        }),
    }
}

/// `DeletePolicy` → wire 枚举的 `i32`。
#[must_use]
pub fn delete_policy_to_wire(policy: DeletePolicy) -> i32 {
    match policy {
        DeletePolicy::Eager => v1::DeletePolicy::Eager as i32,
        DeletePolicy::Recycle => v1::DeletePolicy::Recycle as i32,
    }
}

/// wire → `DeletePolicy`。未知值报错。
///
/// 这一条尤其不能取默认：默认是 `Unspecified`，而错误地当成 `Eager`
/// 会让"回收窗口内仍可被锚定"的片段提前退出定序 ⇒ **并发插入丢失**（D0）。
pub fn delete_policy_from_wire(raw: i32) -> SyncResult<DeletePolicy> {
    match v1::DeletePolicy::try_from(raw) {
        Ok(v1::DeletePolicy::Eager) => Ok(DeletePolicy::Eager),
        Ok(v1::DeletePolicy::Recycle) => Ok(DeletePolicy::Recycle),
        Ok(v1::DeletePolicy::Unspecified) | Err(_) => Err(SyncError::Backend {
            message: format!(
                "wire 上的 DeletePolicy 未知或未指定：{raw}。\
                 猜成 Eager 会让回收区片段提前退出定序，并发插入因此丢失"
            ),
        }),
    }
}

// ---------------------------------------------------------------------------
// 锚点：空串 ⇄ None（K-02 规范）
// ---------------------------------------------------------------------------

/// `Anchor` → wire。`None` → 空串（proto3 没有可空字符串）。
#[must_use]
pub fn anchor_to_wire(anchor: &Anchor) -> v1::Anchor {
    v1::Anchor {
        clip_id: anchor.clip_id.clone().unwrap_or_default(),
        before: anchor.before,
        fallback_anchor: anchor.fallback_anchor.clone().unwrap_or_default(),
    }
}

/// wire → `Anchor`。空串 → `None`（K-02 规范：空串表"轨道端点"）。
///
/// 这个方向**不做校验**：空串是合法语义（头/尾），不是错误。
/// 语义由 `before` 决定（`before = true` = 轨道头部），与 K-02 的三种表示一致。
#[must_use]
pub fn anchor_from_wire(value: &v1::Anchor) -> Anchor {
    Anchor {
        clip_id: none_if_empty(&value.clip_id),
        before: value.before,
        fallback_anchor: none_if_empty(&value.fallback_anchor),
    }
}

/// 空串 → `None`，否则 `Some`。
///
/// proto3 的可空字符串约定集中在**这一个函数**里：散落的 `if s.is_empty()`
/// 迟早会有一处漏掉，而漏掉的后果是"锚定到 `""` 这个不存在的片段"
/// （顺序表里少一个片段，且看不出为什么）。
fn none_if_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

// ---------------------------------------------------------------------------
// 轨道 / 属性 / 片段
// ---------------------------------------------------------------------------

/// `Track` → wire。
#[must_use]
pub fn track_to_wire(track: &Track) -> v1::Track {
    v1::Track {
        track_id: track.track_id.clone(),
        kind: track_kind_to_wire(track.kind),
        index: track.index,
        locked: track.locked,
        owner_hint: track.owner_hint.clone().unwrap_or_default(),
    }
}

/// wire → `Track`。
pub fn track_from_wire(value: &v1::Track) -> SyncResult<Track> {
    Ok(Track {
        track_id: value.track_id.clone(),
        kind: track_kind_from_wire(value.kind)?,
        index: value.index,
        locked: value.locked,
        owner_hint: none_if_empty(&value.owner_hint),
    })
}

/// `PropertyOverride` → wire。属性值序列化成 JSON 文本（wire 上是 `string`）。
///
/// 序列化失败在 `serde_json::Value` 上不会发生（它是已解析的 JSON），
/// 但本函数**不**用 `unwrap`：deny 级禁 panic。失败时退化成 `null` 文本 ——
/// 而 `null` 是一个**合法且显眼**的 JSON 值，不会伪装成"某个正常的属性值"。
#[must_use]
pub fn property_to_wire(prop: &PropertyOverride) -> v1::PropertyOverrides {
    v1::PropertyOverrides {
        key: prop.key.clone(),
        value_json: serde_json::to_string(&prop.value).unwrap_or_else(|_| "null".to_string()),
        last_write: Some(clock_to_wire(&prop.last_write)),
    }
}

/// wire → `PropertyOverride`。
///
/// `value_json` 解析失败**必须报错**：静默当成 `null` 会让"属性值"从一个真实值
/// 变成空值，而 LWW 已经把这个空值当成"最后写入"传播出去了。
pub fn property_from_wire(value: &v1::PropertyOverrides) -> SyncResult<PropertyOverride> {
    let parsed: JsonValue =
        serde_json::from_str(&value.value_json).map_err(|e| SyncError::Backend {
            message: format!("wire 上的属性值不是合法 JSON（key = {}）：{e}", value.key),
        })?;
    let clock = value
        .last_write
        .as_ref()
        .ok_or_else(|| SyncError::Backend {
            message: format!(
                "wire 上的属性覆盖缺 last_write（key = {}）；LWW 没有决胜依据",
                value.key
            ),
        })?;
    Ok(PropertyOverride {
        key: value.key.clone(),
        value: parsed,
        last_write: clock_from_wire(clock)?,
    })
}

/// `Clip` → wire。
///
/// # 三个只存在于语义形态的字段怎么办（这是本模块最需要解释的地方）
///
/// 1. **`derived`**：wire 上有这个字段（传输载体），语义形态里**没有**
///    （派生是算出来的，不进状态 —— ADR-0003）。因此这里写 `None`：
///    它由投影/UI 侧按需求值填充，**不由状态转换填**。若在这里填上派生值，
///    就等于把"缓存"写进了状态，而缓存进状态正是 ADR-0003 否决的事。
/// 2. **`order_clock` / `place_clock` / `cut_clock`**：它们是模型内部状态
///    （既不在 proto 里，也不该在：wire 上只传"意图"，不传"决胜依据的缓存"）。
///    因此编码时丢弃。**这不是丢数据**：这三个时钟都能由 op 流重新算出来
///    （它们只在 `apply_*` 时写入），而 op 流本身是完整传输的。
/// 3. **`tombstone`**：wire 上只有 `deleted_by`。墓碑的其余部分
///    （`deleted_at` / `recycle_window_ms` / `policy`）由**删除 op** 重建 ——
///    删除了就被重建成正确的墓碑。因此这里只填 `deleted_by`。
#[must_use]
pub fn clip_to_wire(clip: &Clip) -> v1::Clip {
    v1::Clip {
        clip_id: clip.clip_id.clone(),
        track_id: clip.track_id.clone(),
        asset_id: clip.asset_id.clone(),
        source_in: Some(rational_to_wire(clip.source_in)),
        source_out: Some(rational_to_wire(clip.source_out)),
        // `duration` 是派生量（`source_out - source_in`），不落库、不传输。
        duration: None,
        anchor: Some(anchor_to_wire(&clip.anchor)),
        // `derived` 同上：传输载体，由投影/UI 侧填，不由状态转换填。
        derived: None,
        properties: clip.properties.iter().map(property_to_wire).collect(),
        deleted_by: clip
            .tombstone
            .as_ref()
            .map(|t| t.deleted_by.clone())
            .unwrap_or_default(),
    }
}

/// wire → `Clip`。
///
/// `source_in` / `source_out` / `anchor` 在 wire 上是 `Option`（proto3 message 语义），
/// 缺任何一个都是**契约违背**，必须报错：用默认值（`0/1` 的时长、或轨道头部锚点）
/// 会让片段悄悄变成"一段零时长的、被放到最前面的东西"。
///
/// `tombstone` 的其余字段由删除 op 重建，因此这里只写一个"最小墓碑"：
/// `deleted_by` 有值即表示已删除，`deleted_at` 用一个确定性的零时钟占位。
/// 调用方（`TimelineStore::apply`）会用删除 op 的真实时钟覆写它。
pub fn clip_from_wire(value: &v1::Clip) -> SyncResult<Clip> {
    let source_in = value
        .source_in
        .as_ref()
        .ok_or_else(|| missing("Clip.source_in", &value.clip_id))?;
    let source_out = value
        .source_out
        .as_ref()
        .ok_or_else(|| missing("Clip.source_out", &value.clip_id))?;
    let anchor = value
        .anchor
        .as_ref()
        .ok_or_else(|| missing("Clip.anchor", &value.clip_id))?;

    Ok(Clip {
        clip_id: value.clip_id.clone(),
        track_id: value.track_id.clone(),
        asset_id: value.asset_id.clone(),
        source_in: rational_from_wire(source_in)?,
        source_out: rational_from_wire(source_out)?,
        anchor: anchor_from_wire(anchor),
        order_clock: None,
        place_clock: None,
        start: Rational::ZERO,
        cut_clock: None,
        properties: value
            .properties
            .iter()
            .map(property_from_wire)
            .collect::<SyncResult<Vec<_>>>()?,
        tombstone: none_if_empty(&value.deleted_by).map(|deleted_by| Tombstone {
            deleted_by,
            // 占位时钟：由删除 op 覆写（见文档）。
            deleted_at: LogicalClock::new(0, "__wire_placeholder__", 0),
            recycle_window_ms: 0,
            // 占位策略同样由删除 op 覆写。
            policy: DeletePolicy::Eager,
        }),
    })
}

fn missing(field: &str, clip_id: &str) -> SyncError {
    SyncError::Backend {
        message: format!("wire 上的 {field} 缺失（clip_id = {clip_id}）：契约要求必填"),
    }
}

// ---------------------------------------------------------------------------
// RepairNotice：K-07 的字段名以 proto 为准
// ---------------------------------------------------------------------------

/// `RepairNotice` → wire。字段名以 **proto** 为准（`before_json` / `after_json`）。
///
/// K-07 记录的偏差是：内核字段叫 `before`/`after`，proto 叫 `before_json`/`after_json`。
/// 契约的唯一定义处是 `proto/`，因此**转换层按 proto 命名**，
/// 内核字段名是否改名不影响线格式正确性（改名是 K-07 单独要处理的事）。
#[must_use]
pub fn repair_to_wire(notice: &RepairNotice) -> v1::RepairNotice {
    v1::RepairNotice {
        op_id: Some(op_id_to_wire(&notice.op_id)),
        rule: notice.rule.clone(),
        message: notice.message.clone(),
        before_json: notice.before.clone(),
        after_json: notice.after.clone(),
    }
}

/// wire → `RepairNotice`。
pub fn repair_from_wire(value: &v1::RepairNotice) -> SyncResult<RepairNotice> {
    let op_id = value.op_id.as_ref().ok_or_else(|| SyncError::Backend {
        message: format!("wire 上的 RepairNotice 缺 op_id（rule = {}）", value.rule),
    })?;
    Ok(RepairNotice {
        op_id: op_id_from_wire(op_id)?,
        rule: value.rule.clone(),
        message: value.message.clone(),
        before: value.before_json.clone(),
        after: value.after_json.clone(),
    })
}

// ---------------------------------------------------------------------------
// Project（JoinRoomResponse.snapshot 的载荷）
// ---------------------------------------------------------------------------

/// `Project` → wire。`tracks` / `clips` 由调用方另外填（它们属于 `Timeline`，
/// 不属于 `Project`），见 [`snapshot_to_wire`]。
#[must_use]
pub fn project_to_wire(project: &Project) -> v1::Project {
    v1::Project {
        project_id: project.project_id.clone(),
        name: project.name.clone(),
        model_version: project.model_version.clone(),
        frame_rate: Some(rational_to_wire(project.frame_rate)),
        resolution_width: project.resolution_width,
        resolution_height: project.resolution_height,
        color_space: project.color_space.clone(),
        tracks: Vec::new(),
        clips: Vec::new(),
        effect_intents: Vec::new(),
    }
}

/// wire → `Project`。
pub fn project_from_wire(value: &v1::Project) -> SyncResult<Project> {
    let frame_rate = value
        .frame_rate
        .as_ref()
        .ok_or_else(|| SyncError::Backend {
            message: "wire 上的 Project 缺 frame_rate（一帧多长算不出来，修复器无法工作）"
                .to_string(),
        })?;
    Ok(Project {
        project_id: value.project_id.clone(),
        name: value.name.clone(),
        model_version: value.model_version.clone(),
        frame_rate: rational_from_wire(frame_rate)?,
        resolution_width: value.resolution_width,
        resolution_height: value.resolution_height,
        color_space: value.color_space.clone(),
    })
}

/// 把一个 `Timeline` 的 `Project` + 轨道 + 片段 + **效果意图**打包成 wire 快照。
///
/// `tracks` / `clips` / `effect_intents` **按 id 排序后**写入：proto 的 `repeated` 是有序的，
/// 而两端的 `BTreeMap` 迭代序本来相同，因此排序在这里是"把不变量写死"，
/// 让 `encode(join_response)` 的字节**逐字节可复现**（L2 收敛与取证包都依赖这一点）。
///
/// **为什么签名里必须有 `effect_intents`**（CHG-2026-006）：它是结构的一部分，
/// 少了这一列，后加入房间的客户端就会**看不到**别人标注过的效果意图 ——
/// 而那正是"两个人在同一条时间线上看法不同"的入口。把参数做成必需的，
/// 编译器就会替我们盯住每一个快照出口（而不是靠谁记得填）。
#[must_use]
pub fn snapshot_to_wire(
    project: &Project,
    tracks: &[Track],
    clips: &[Clip],
    effect_intents: &[draftlink_model::EffectIntent],
) -> v1::Project {
    let mut out = project_to_wire(project);
    let mut tracks: Vec<&Track> = tracks.iter().collect();
    tracks.sort_by(|a, b| a.track_id.cmp(&b.track_id));
    let mut clips: Vec<&Clip> = clips.iter().collect();
    clips.sort_by(|a, b| a.clip_id.cmp(&b.clip_id));
    let mut intents: Vec<&draftlink_model::EffectIntent> = effect_intents.iter().collect();
    intents.sort_by(|a, b| a.intent_id.cmp(&b.intent_id));
    out.tracks = tracks.into_iter().map(track_to_wire).collect();
    out.clips = clips.into_iter().map(clip_to_wire).collect();
    out.effect_intents = intents.into_iter().map(effect_intent_to_wire).collect();
    out
}

/// 一次 wire 快照解码的结果：工程元数据 + 轨道 + 片段 + **效果意图**（CHG-2026-006）。
///
/// 做成别名而不是裸元组：四个元素里有两个同类型的 `Vec`，裸元组在调用点看不出谁是谁，
/// 而"把意图漏在快照外"正是这次契约变更要防的事（后加入的客户端会看不到它们）。
pub type TimelineSnapshot = (
    Project,
    Vec<Track>,
    Vec<Clip>,
    Vec<draftlink_model::EffectIntent>,
);

/// wire 快照 → [`TimelineSnapshot`]。
pub fn snapshot_from_wire(value: &v1::Project) -> SyncResult<TimelineSnapshot> {
    let project = project_from_wire(value)?;
    let tracks = value
        .tracks
        .iter()
        .map(track_from_wire)
        .collect::<SyncResult<Vec<_>>>()?;
    let clips = value
        .clips
        .iter()
        .map(clip_from_wire)
        .collect::<SyncResult<Vec<_>>>()?;
    let intents = value
        .effect_intents
        .iter()
        .map(effect_intent_from_wire)
        .collect::<SyncResult<Vec<_>>>()?;
    Ok((project, tracks, clips, intents))
}

// ---------------------------------------------------------------------------
// 操作本体与 Op 信封
// ---------------------------------------------------------------------------

/// `Operation` → wire 的 `oneof kind`。
///
/// `Box` 在两侧都保留（语义侧的 `Operation` 为了省枚举体积而装箱，
/// wire 侧的 `oneof` 本身是间接的），因此这里是**逐变体搬运**，没有省略。
#[must_use]
pub fn operation_to_wire(operation: &Operation) -> v1::op::Kind {
    use v1::op::Kind;
    match operation {
        Operation::MoveClip(payload) => Kind::MoveClip(v1::MoveClipOp {
            clip_id: payload.clip_id.clone(),
            to_track_id: payload.to_track_id.clone(),
            to_anchor: Some(anchor_to_wire(&payload.to_anchor)),
            to_start: Some(rational_to_wire(payload.to_start)),
            keep_linkage: payload.keep_linkage,
        }),
        Operation::InsertClip(payload) => Kind::InsertClip(v1::InsertClipOp {
            clip: Some(clip_to_wire(&payload.clip)),
            anchor: Some(anchor_to_wire(&payload.anchor)),
            on_anchor_deleted: delete_policy_to_wire(payload.on_anchor_deleted),
        }),
        Operation::TrimClip(payload) => Kind::TrimClip(v1::TrimClipOp {
            clip_id: payload.clip_id.clone(),
            new_source_in: Some(rational_to_wire(payload.new_source_in)),
            new_source_out: Some(rational_to_wire(payload.new_source_out)),
            ripple: payload.ripple,
        }),
        Operation::DeleteClip(payload) => Kind::DeleteClip(v1::DeleteClipOp {
            clip_id: payload.clip_id.clone(),
            policy: delete_policy_to_wire(payload.policy),
            recycle_window_ms: payload.recycle_window_ms,
        }),
        Operation::SetProperty(payload) => Kind::SetProperty(v1::SetPropertyOp {
            target_id: payload.target_id.clone(),
            key: payload.key.clone(),
            value_json: serde_json::to_string(&payload.value)
                .unwrap_or_else(|_| "null".to_string()),
        }),
        Operation::SetTrack(payload) => Kind::SetTrack(v1::SetTrackOp {
            track: Some(track_to_wire(&payload.track)),
        }),
        Operation::Undo(payload) => Kind::Undo(v1::UndoOp {
            actor: payload.actor.clone(),
            undone_op_ids: payload.undone_op_ids.iter().map(op_id_to_wire).collect(),
            redo: payload.redo,
        }),
        // 效果意图（CHG-2026-006）。
        Operation::SetEffectIntent(payload) => Kind::SetEffectIntent(v1::SetEffectIntentOp {
            intent: Some(effect_intent_to_wire(&payload.intent)),
        }),
        Operation::RemoveEffectIntent(payload) => {
            Kind::RemoveEffectIntent(v1::RemoveEffectIntentOp {
                intent_id: payload.intent_id.clone(),
            })
        }
        // 批注（CHG-2026-008）。
        Operation::SetComment(payload) => Kind::SetComment(v1::SetCommentOp {
            comment: Some(comment_to_wire(&payload.comment)),
        }),
        Operation::RemoveComment(payload) => Kind::RemoveComment(v1::RemoveCommentOp {
            comment_id: payload.comment_id.clone(),
        }),
    }
}

/// 批注 → wire（CHG-2026-008）。
#[must_use]
pub fn comment_to_wire(comment: &draftlink_model::Comment) -> v1::Comment {
    v1::Comment {
        comment_id: comment.comment_id.clone(),
        text: comment.text.clone(),
        at: Some(rational_to_wire(comment.at)),
        duration: Some(rational_to_wire(comment.duration)),
        clip_id: comment.clip_id.clone().unwrap_or_default(),
        resolved: comment.resolved,
        last_write: comment.last_write.as_ref().map(clock_to_wire),
    }
}

/// wire → 批注（CHG-2026-008）。
///
/// 缺 `at` / `duration` 必须报错：批注的"位置/跨度"没有依据时，宁可拒绝一条帧，
/// 也不许**猜**一个位置（那会让一条意见挂到用户没说过的地方）。
pub fn comment_from_wire(value: &v1::Comment) -> SyncResult<draftlink_model::Comment> {
    let at = value.at.as_ref().ok_or_else(|| SyncError::Backend {
        message: format!("Comment {} 缺少 at（位置没有依据）", value.comment_id),
    })?;
    let duration = value.duration.as_ref().ok_or_else(|| SyncError::Backend {
        message: format!("Comment {} 缺少 duration（跨度没有依据）", value.comment_id),
    })?;
    Ok(draftlink_model::Comment {
        comment_id: value.comment_id.clone(),
        text: value.text.clone(),
        at: rational_from_wire(at)?,
        duration: rational_from_wire(duration)?,
        clip_id: Some(value.clip_id.clone()).filter(|id| !id.is_empty()),
        resolved: value.resolved,
        last_write: value.last_write.as_ref().map(clock_from_wire).transpose()?,
    })
}

/// 效果意图 → wire（CHG-2026-006）。
///
/// `kind` 原样搬运**不做任何校验或映射**：它是开放集合，未知种类必须原样穿过
/// （见 `EffectIntent` 的文档与变更单 §2.2）。
#[must_use]
pub fn effect_intent_to_wire(intent: &draftlink_model::EffectIntent) -> v1::EffectIntent {
    v1::EffectIntent {
        intent_id: intent.intent_id.clone(),
        kind: intent.kind.clone(),
        label: intent.label.clone(),
        at: Some(rational_to_wire(intent.at)),
        duration: Some(rational_to_wire(intent.duration)),
        track_id: intent.track_id.clone().unwrap_or_default(),
        last_write: intent.last_write.as_ref().map(clock_to_wire),
    }
}

/// wire → 效果意图（CHG-2026-006）。
///
/// 空 `track_id` ⇄ `None`：与 K-02 的空串约定**逐字对齐**（空串与缺失在这里是同一件事，
/// 因为 proto3 的 `string` 无法区分二者 —— 把这条写下来，免得下一处又各解各的）。
pub fn effect_intent_from_wire(
    value: &v1::EffectIntent,
) -> SyncResult<draftlink_model::EffectIntent> {
    let at = value.at.as_ref().ok_or_else(|| SyncError::Backend {
        message: format!("EffectIntent {} 缺少 at（位置没有依据）", value.intent_id),
    })?;
    let duration = value.duration.as_ref().ok_or_else(|| SyncError::Backend {
        message: format!(
            "EffectIntent {} 缺少 duration（跨度没有依据）",
            value.intent_id
        ),
    })?;
    Ok(draftlink_model::EffectIntent {
        intent_id: value.intent_id.clone(),
        kind: value.kind.clone(),
        label: value.label.clone(),
        at: rational_from_wire(at)?,
        duration: rational_from_wire(duration)?,
        track_id: Some(value.track_id.clone()).filter(|id| !id.is_empty()),
        last_write: value.last_write.as_ref().map(clock_from_wire).transpose()?,
    })
}

/// wire 的 `oneof kind` → `Operation`。
///
/// `None`（oneof 未设置）必须报错：一个没有本体的 op 无法应用，
/// 而"静默当成某种默认操作"会凭空产生一条用户没做过的编辑。
pub fn operation_from_wire(kind: Option<&v1::op::Kind>) -> SyncResult<Operation> {
    use draftlink_model::{
        DeleteClipOp, InsertClipOp, MoveClipOp, SetPropertyOp, SetTrackOp, TrimClipOp, UndoOp,
    };
    use v1::op::Kind;

    let kind = kind.ok_or_else(|| SyncError::Backend {
        message: "wire 上的 Op 没有 kind（oneof 未设置）：没有本体的 op 无法应用".to_string(),
    })?;

    Ok(match kind {
        Kind::MoveClip(payload) => {
            let anchor = payload
                .to_anchor
                .as_ref()
                .ok_or_else(|| SyncError::Backend {
                    message: "MoveClipOp.to_anchor 缺失（序列型定序没有依据）".to_string(),
                })?;
            let start = payload
                .to_start
                .as_ref()
                .ok_or_else(|| SyncError::Backend {
                    message: "MoveClipOp.to_start 缺失（时间型落点没有依据）".to_string(),
                })?;
            Operation::MoveClip(Box::new(MoveClipOp {
                clip_id: payload.clip_id.clone(),
                to_track_id: payload.to_track_id.clone(),
                to_anchor: anchor_from_wire(anchor),
                to_start: rational_from_wire(start)?,
                keep_linkage: payload.keep_linkage,
            }))
        }
        Kind::InsertClip(payload) => {
            let clip = payload.clip.as_ref().ok_or_else(|| SyncError::Backend {
                message: "InsertClipOp.clip 缺失（没有要插入的片段）".to_string(),
            })?;
            let anchor = payload.anchor.as_ref().ok_or_else(|| SyncError::Backend {
                message: "InsertClipOp.anchor 缺失（插入没有位置）".to_string(),
            })?;
            Operation::InsertClip(Box::new(InsertClipOp {
                clip: clip_from_wire(clip)?,
                // 以 `ins.anchor` 为准（与 `apply_insert` 的语义一致，避免两处真相）。
                anchor: anchor_from_wire(anchor),
                on_anchor_deleted: delete_policy_from_wire(payload.on_anchor_deleted)?,
            }))
        }
        Kind::TrimClip(payload) => {
            let new_in = payload
                .new_source_in
                .as_ref()
                .ok_or_else(|| SyncError::Backend {
                    message: "TrimClipOp.new_source_in 缺失".to_string(),
                })?;
            let new_out = payload
                .new_source_out
                .as_ref()
                .ok_or_else(|| SyncError::Backend {
                    message: "TrimClipOp.new_source_out 缺失".to_string(),
                })?;
            Operation::TrimClip(TrimClipOp {
                clip_id: payload.clip_id.clone(),
                new_source_in: rational_from_wire(new_in)?,
                new_source_out: rational_from_wire(new_out)?,
                ripple: payload.ripple,
            })
        }
        Kind::DeleteClip(payload) => Operation::DeleteClip(DeleteClipOp {
            clip_id: payload.clip_id.clone(),
            policy: delete_policy_from_wire(payload.policy)?,
            recycle_window_ms: payload.recycle_window_ms,
        }),
        Kind::SetProperty(payload) => {
            let value: JsonValue =
                serde_json::from_str(&payload.value_json).map_err(|e| SyncError::Backend {
                    message: format!(
                        "SetPropertyOp.value_json 不是合法 JSON（key = {}）：{e}",
                        payload.key
                    ),
                })?;
            Operation::SetProperty(SetPropertyOp {
                target_id: payload.target_id.clone(),
                key: payload.key.clone(),
                value,
            })
        }
        Kind::SetTrack(payload) => {
            let track = payload.track.as_ref().ok_or_else(|| SyncError::Backend {
                message: "SetTrackOp.track 缺失".to_string(),
            })?;
            Operation::SetTrack(SetTrackOp {
                track: track_from_wire(track)?,
            })
        }
        // 效果意图（CHG-2026-006）：`kind` 是开放集合 ⇒ **原样穿过**，
        // 这里**没有**"认不出就报错"的分支（那会让旧端拒绝一条合法意图）。
        Kind::SetEffectIntent(payload) => {
            let intent = payload.intent.as_ref().ok_or_else(|| SyncError::Backend {
                message: "SetEffectIntentOp.intent 缺失（没有要写入的意图）".to_string(),
            })?;
            Operation::SetEffectIntent(Box::new(draftlink_model::SetEffectIntentOp {
                intent: effect_intent_from_wire(intent)?,
            }))
        }
        Kind::RemoveEffectIntent(payload) => {
            Operation::RemoveEffectIntent(draftlink_model::RemoveEffectIntentOp {
                intent_id: payload.intent_id.clone(),
            })
        }
        // 批注（CHG-2026-008）：与效果意图同形状 —— 载荷缺字段时**报错**，不猜。
        Kind::SetComment(payload) => {
            let comment = payload.comment.as_ref().ok_or_else(|| SyncError::Backend {
                message: "SetCommentOp.comment 缺失（没有要写入的批注）".to_string(),
            })?;
            Operation::SetComment(Box::new(draftlink_model::SetCommentOp {
                comment: comment_from_wire(comment)?,
            }))
        }
        Kind::RemoveComment(payload) => {
            Operation::RemoveComment(draftlink_model::RemoveCommentOp {
                comment_id: payload.comment_id.clone(),
            })
        }
        Kind::Undo(payload) => Operation::Undo(UndoOp {
            actor: payload.actor.clone(),
            undone_op_ids: payload
                .undone_op_ids
                .iter()
                .map(op_id_from_wire)
                .collect::<SyncResult<Vec<_>>>()?,
            redo: payload.redo,
        }),
    })
}

/// `Op` → wire。
///
/// `deps` **照传**：它是因果提示，`docs/process/evidence-pack.md` §4 也明确
/// `deps` 不参与顺序判定、但必须能回放。先前 `op_json` 刻意不序列化它
/// （JSON 落盘格式的取舍），wire 上则**必须**保留 —— 跨端传输与本地落盘
/// 是两种不同用途，不要用同一条取舍覆盖。
#[must_use]
pub fn op_to_wire(op: &Op) -> v1::Op {
    v1::Op {
        id: Some(op_id_to_wire(&op.id)),
        room_id: op.room_id.clone(),
        deps: op.deps.iter().map(op_id_to_wire).collect(),
        model_version: op.model_version.clone(),
        kind: Some(operation_to_wire(&op.kind)),
    }
}

/// wire → `Op`。
pub fn op_from_wire(value: &v1::Op) -> SyncResult<Op> {
    let id = value.id.as_ref().ok_or_else(|| SyncError::Backend {
        message: "wire 上的 Op 缺 id（幂等去重没有键）".to_string(),
    })?;
    Ok(Op {
        id: op_id_from_wire(id)?,
        room_id: value.room_id.clone(),
        deps: value
            .deps
            .iter()
            .map(op_id_from_wire)
            .collect::<SyncResult<Vec<_>>>()?,
        model_version: value.model_version.clone(),
        kind: operation_from_wire(value.kind.as_ref())?,
    })
}

// ---------------------------------------------------------------------------
// 字节层：编解码（唯一实现是 prost 生成的那份）
// ---------------------------------------------------------------------------

/// 把一条 op 编成 wire 字节。
#[must_use]
pub fn encode_op(op: &Op) -> Vec<u8> {
    op_to_wire(op).encode_to_vec()
}

/// 从 wire 字节解出一条 op。
pub fn decode_op(bytes: &[u8]) -> SyncResult<Op> {
    let wire = v1::Op::decode(bytes).map_err(|e| SyncError::Transport {
        message: format!("op 字节无法按 proto 解析（{} 字节）：{e}", bytes.len()),
    })?;
    op_from_wire(&wire)
}

/// 把一条消息编成 wire 字节。
///
/// 泛型收在 `prost::Message` 上，于是**所有**消息类型共用一条编码路径；
/// 调用方不必为每种消息各写一个 `encode_*`。
#[must_use]
pub fn encode<M: draftlink_proto::prost::Message>(message: &M) -> Vec<u8> {
    message.encode_to_vec()
}

/// 把 wire 字节解成消息。
pub fn decode<M: draftlink_proto::prost::Message + Default>(bytes: &[u8]) -> SyncResult<M> {
    M::decode(bytes).map_err(|e| SyncError::Transport {
        message: format!("字节无法按 proto 解析（{} 字节）：{e}", bytes.len()),
    })
}

// ---------------------------------------------------------------------------
// 信令消息：本地镜像 ⇄ wire
// ---------------------------------------------------------------------------

/// 本地 `JoinRoomRequest` → wire。
///
/// `have` 的映射值得注意：本地用 `OpKey`（`(actor, seq)`，幂等键的显式集合），
/// wire 上是 `repeated LogicalClock`。映射时 `lamport` 填 **0**：
/// wire 上这个字段是冗余的（服务端只用 `(actor, seq)` 判"漏了什么"），
/// 而**编造一个假的 lamport** 会让将来某个"顺手读 lamport"的实现得到一个错的值。
/// 写 0 是明确表示"这里没有信息"，而不是伪装成有。
#[must_use]
pub fn join_request_to_wire(request: &crate::message::JoinRoomRequest) -> v1::JoinRoomRequest {
    v1::JoinRoomRequest {
        room_id: request.room_id.clone(),
        actor: request.actor.clone(),
        client_version: request.client_version.clone(),
        protocol_version: request.protocol_version.clone(),
        have: request
            .have
            .iter()
            .map(|key| v1::LogicalClock {
                lamport: 0,
                actor: key.actor.clone(),
                seq: key.seq,
            })
            .collect(),
        // CHG-2026-007：凭证摘要逐字节过去（**不做任何推断** ——
        // 服务端拿它去比对一个摘要，少一个字符就是"凭证不对"）。
        credential: request.credential.clone(),
    }
}

/// wire → 本地 `JoinRoomRequest`。
pub fn join_request_from_wire(
    value: &v1::JoinRoomRequest,
) -> SyncResult<crate::message::JoinRoomRequest> {
    Ok(crate::message::JoinRoomRequest {
        room_id: value.room_id.clone(),
        actor: value.actor.clone(),
        client_version: value.client_version.clone(),
        protocol_version: value.protocol_version.clone(),
        have: have_from_wire(&value.have, "JoinRoomRequest")?,
        // 旧客户端不带这个字段 ⇒ prost 给缺省空串 ⇒ 等价于"不带凭证"（向后兼容）。
        credential: value.credential.clone(),
    })
}

/// `repeated LogicalClock` → `Vec<OpKey>`（去重键的显式集合）。
fn have_from_wire(
    clocks: &[v1::LogicalClock],
    context: &str,
) -> SyncResult<Vec<draftlink_model::OpKey>> {
    clocks
        .iter()
        .map(|clock| {
            // actor 空串在这里同样是非法身份（去重键的一半）。
            if clock.actor.is_empty() {
                return Err(SyncError::Backend {
                    message: format!("{context}.have 里有空的 actor（去重键不完整）"),
                });
            }
            Ok(draftlink_model::OpKey {
                actor: clock.actor.clone(),
                seq: clock.seq,
            })
        })
        .collect()
}

/// `Vec<OpKey>` → wire 的 `repeated LogicalClock`（`lamport` 填 0，理由见
/// [`join_request_to_wire`]）。
fn have_to_wire(keys: &[draftlink_model::OpKey]) -> Vec<v1::LogicalClock> {
    keys.iter()
        .map(|key| v1::LogicalClock {
            lamport: 0,
            actor: key.actor.clone(),
            seq: key.seq,
        })
        .collect()
}

/// 本地 `JoinRoomResponse` → wire。
///
/// `snapshot` 需要调用方传入**已填好轨道与片段**的 wire `Project`
/// （用 [`snapshot_to_wire`] 造）：本模块的 `JoinRoomResponse.snapshot` 只承载
/// 工程的元数据，轨道与片段属于 `Timeline`。要求显式传入而不是内部重建，
/// 是为了让"快照里到底放了哪些轨道"这个问题在调用点可见。
#[must_use]
pub fn join_response_to_wire(
    response: &crate::message::JoinRoomResponse,
    snapshot: v1::Project,
) -> v1::JoinRoomResponse {
    v1::JoinRoomResponse {
        room_id: response.room_id.clone(),
        protocol_version: response.protocol_version.clone(),
        snapshot: Some(snapshot),
        recent_ops: response.recent_ops.iter().map(op_to_wire).collect(),
        // CHG-2026-001：截断标志必须**逐字节**过去 —— 少了它，客户端会把
        // "这只是第一页"当成"补发完了"，静默丢掉半份历史。
        has_more: response.has_more,
        // CHG-2026-002：能力位同理必须逐字节过去。丢了它的后果**不对称**：
        // 服务端明明支持，客户端却以为不支持（只是少了个功能）；
        // 反过来若凭空置 true（旧服务端 + 新客户端），客户端就会发标签 4，
        // 而旧服务端会**终止连接** —— 那是"连不上"，不是"光标不显示"。
        // 因此这里只做搬运，**不做任何推断**。
        supports_presence: response.supports_presence,
        // CHG-2026-007：入室被拒的理由必须**逐字节**过去。
        // 丢了它的后果是客户端把"没有凭证"看成"加入成功但工程是空的" ——
        // 那比"进不去"更糟：用户会以为自己的工程没了。
        refused_reason: response.refused_reason.clone(),
    }
}

/// 一次 join 响应解码的结果：本地响应 + 快照的轨道、片段与**效果意图**。
pub type JoinSnapshot = (
    crate::message::JoinRoomResponse,
    Vec<Track>,
    Vec<Clip>,
    Vec<draftlink_model::EffectIntent>,
);

/// wire → 本地 [`JoinSnapshot`]。
///
/// # 被拒的加入（CHG-2026-007）**不走快照**
///
/// 入室被拒时服务端不带快照（`refused_reason` 非空、`snapshot` 缺省）。此时**不能**
/// 用"快照缺失"去报错：那条错误会把"你没有凭证"说成"服务端响应不完整"，
/// 用户拿到的诊断与真实原因无关。因此这里先看理由：非空 ⇒ 直接返回一个**占位**响应
/// （空工程、空轨道/片段/意图），调用方（`ClientSession::join_via`）必须先看
/// `refused_reason` 并**拒绝建立会话**。
pub fn join_response_from_wire(value: &v1::JoinRoomResponse) -> SyncResult<JoinSnapshot> {
    if !value.refused_reason.trim().is_empty() {
        return Ok((
            crate::message::JoinRoomResponse {
                room_id: value.room_id.clone(),
                protocol_version: value.protocol_version.clone(),
                // 占位：调用方看到非空 `refused_reason` 就必须停下，
                // **不许**把这个空工程当成房间状态（不然"被拒"会表现为"工程是空的"）。
                snapshot: Project::empty(value.room_id.clone(), "（入室被拒，无快照）"),
                recent_ops: Vec::new(),
                has_more: false,
                supports_presence: false,
                refused_reason: value.refused_reason.clone(),
            },
            Vec::new(),
            Vec::new(),
            Vec::new(),
        ));
    }
    let snapshot = value.snapshot.as_ref().ok_or_else(|| SyncError::Backend {
        message: "JoinRoomResponse.snapshot 缺失：新客户端拿不到起始状态".to_string(),
    })?;
    let (project, tracks, clips, effect_intents) = snapshot_from_wire(snapshot)?;
    Ok((
        crate::message::JoinRoomResponse {
            room_id: value.room_id.clone(),
            protocol_version: value.protocol_version.clone(),
            snapshot: project,
            recent_ops: value
                .recent_ops
                .iter()
                .map(op_from_wire)
                .collect::<SyncResult<Vec<_>>>()?,
            has_more: value.has_more,
            // 旧服务端不带这个字段 ⇒ prost 给缺省 `false` ⇒ 客户端不发布 presence。
            // **这正是兼容性论证的落点**：不需要比较版本号字符串。
            supports_presence: value.supports_presence,
            // 走到这里说明理由为空（非空的那条在上面已经返回）。
            refused_reason: String::new(),
        },
        tracks,
        clips,
        effect_intents,
    ))
}

/// 本地 `PushOpsRequest` → wire。
#[must_use]
pub fn push_request_to_wire(request: &crate::message::PushOpsRequest) -> v1::PushOpsRequest {
    v1::PushOpsRequest {
        room_id: request.room_id.clone(),
        actor: request.actor.clone(),
        ops: request.ops.iter().map(op_to_wire).collect(),
    }
}

/// wire → 本地 `PushOpsRequest`。
pub fn push_request_from_wire(
    value: &v1::PushOpsRequest,
) -> SyncResult<crate::message::PushOpsRequest> {
    Ok(crate::message::PushOpsRequest {
        room_id: value.room_id.clone(),
        actor: value.actor.clone(),
        ops: value
            .ops
            .iter()
            .map(op_from_wire)
            .collect::<SyncResult<Vec<_>>>()?,
    })
}

/// 本地 `PushOpsResponse` → wire。
#[must_use]
pub fn push_response_to_wire(response: &crate::message::PushOpsResponse) -> v1::PushOpsResponse {
    v1::PushOpsResponse {
        accepted: response.accepted.iter().map(op_id_to_wire).collect(),
        refused: response.refused.iter().map(op_id_to_wire).collect(),
        repairs: response.repairs.iter().map(repair_to_wire).collect(),
    }
}

/// wire → 本地 `PushOpsResponse`。
pub fn push_response_from_wire(
    value: &v1::PushOpsResponse,
) -> SyncResult<crate::message::PushOpsResponse> {
    Ok(crate::message::PushOpsResponse {
        accepted: value
            .accepted
            .iter()
            .map(op_id_from_wire)
            .collect::<SyncResult<Vec<_>>>()?,
        // 缺字段（旧服务端）⇒ 空列表：语义是"没告诉我"，而不是"没有被拒绝"。
        // 两种情况的降级相同（意图继续挂着），因此**不引入能力位**（见 CHG-2026-003 §5）。
        refused: value
            .refused
            .iter()
            .map(op_id_from_wire)
            .collect::<SyncResult<Vec<_>>>()?,
        repairs: value
            .repairs
            .iter()
            .map(repair_from_wire)
            .collect::<SyncResult<Vec<_>>>()?,
    })
}

/// 本地 `PullOpsRequest` → wire。
#[must_use]
pub fn pull_request_to_wire(request: &crate::message::PullOpsRequest) -> v1::PullOpsRequest {
    v1::PullOpsRequest {
        room_id: request.room_id.clone(),
        actor: request.actor.clone(),
        have: have_to_wire(&request.have),
    }
}

/// wire → 本地 `PullOpsRequest`。
pub fn pull_request_from_wire(
    value: &v1::PullOpsRequest,
) -> SyncResult<crate::message::PullOpsRequest> {
    Ok(crate::message::PullOpsRequest {
        room_id: value.room_id.clone(),
        actor: value.actor.clone(),
        have: have_from_wire(&value.have, "PullOpsRequest")?,
    })
}

/// 本地 `PullOpsResponse` → wire。
#[must_use]
pub fn pull_response_to_wire(response: &crate::message::PullOpsResponse) -> v1::PullOpsResponse {
    v1::PullOpsResponse {
        ops: response.ops.iter().map(op_to_wire).collect(),
        server_clock: response.server_clock.iter().map(clock_to_wire).collect(),
        has_more: response.has_more,
    }
}

/// wire → 本地 `PullOpsResponse`。
pub fn pull_response_from_wire(
    value: &v1::PullOpsResponse,
) -> SyncResult<crate::message::PullOpsResponse> {
    Ok(crate::message::PullOpsResponse {
        ops: value
            .ops
            .iter()
            .map(op_from_wire)
            .collect::<SyncResult<Vec<_>>>()?,
        server_clock: value
            .server_clock
            .iter()
            .map(clock_from_wire)
            .collect::<SyncResult<Vec<_>>>()?,
        has_more: value.has_more,
    })
}

// ---------------------------------------------------------------------------
// Presence（WS2-03）：光标 / 视口广播
// ---------------------------------------------------------------------------
//
// 这组转换**早该有**而一直没有：`proto/draftlink/timeline.proto` 的 `Cursor` 与
// `op.proto` 的 `PresenceFrame` 从阶段 0 起就在契约里，但没有任何代码把它们
// 接到线格式上 —— 也就是"契约里有、实际到不了对端"（与 G-51 同一类形态）。
// 现在补齐**载荷**的转换；"presence 走哪条网络帧"仍缺一个帧标签（G-59）。

/// 本地 `Cursor` → wire。
///
/// **空串 ⇄ `None`** 沿用本仓的既有约定（K-02）：proto3 的字符串字段没有
/// "缺失"这个概念，用空串表达"没聚焦任何轨道"。反过来（[`cursor_from_wire`]）
/// 也把空串还原成 `None` —— 四个方向都要一致，否则"没聚焦"与"聚焦到空 id"
/// 会变成两个不同的状态，而它们本来就该是同一个。
#[must_use]
pub fn cursor_to_wire(cursor: &crate::message::Cursor) -> v1::Cursor {
    v1::Cursor {
        actor: cursor.actor.clone(),
        focus_track_kind: cursor.focus_track_kind.map_or(0, track_kind_to_wire),
        focus_track_id: cursor.focus_track_id.clone().unwrap_or_default(),
        playhead: Some(rational_to_wire(cursor.playhead)),
        at: cursor.at.as_ref().map(clock_to_wire),
    }
}

/// wire → 本地 `Cursor`。
pub fn cursor_from_wire(value: &v1::Cursor) -> SyncResult<crate::message::Cursor> {
    // 空 `actor` 会让 presence 无法归属（`latest` 按 actor 索引），必须报错而不是收下。
    if value.actor.is_empty() {
        return Err(SyncError::Backend {
            message: "Cursor.actor 为空：presence 帧无法归属到任何人".to_string(),
        });
    }
    let playhead = value.playhead.as_ref().ok_or_else(|| SyncError::Backend {
        message: "Cursor.playhead 缺失：光标位置是必填的".to_string(),
    })?;
    Ok(crate::message::Cursor {
        actor: value.actor.clone(),
        focus_track_kind: if value.focus_track_kind == 0 {
            None
        } else {
            Some(track_kind_from_wire(value.focus_track_kind)?)
        },
        focus_track_id: if value.focus_track_id.is_empty() {
            None
        } else {
            Some(value.focus_track_id.clone())
        },
        playhead: rational_from_wire(playhead)?,
        // `at` 是**可选的观测时钟**：缺失不是一个错误（presence 不参与顺序判定），
        // 因此这里不报错 —— 但也不能凭空造一个（那会让"没有时钟"与"时钟为零"混淆）。
        at: value.at.as_ref().map(clock_from_wire).transpose()?,
    })
}

/// 本地 `PresenceFrame` → wire。
#[must_use]
pub fn presence_frame_to_wire(frame: &crate::message::PresenceFrame) -> v1::PresenceFrame {
    v1::PresenceFrame {
        room_id: frame.room_id.clone(),
        cursor: Some(cursor_to_wire(&frame.cursor)),
        sent_at_unix_ms: frame.sent_at_unix_ms,
    }
}

/// wire → 本地 `PresenceFrame`。
pub fn presence_frame_from_wire(
    value: &v1::PresenceFrame,
) -> SyncResult<crate::message::PresenceFrame> {
    let cursor = value.cursor.as_ref().ok_or_else(|| SyncError::Backend {
        message: "PresenceFrame.cursor 缺失：没有光标就没有可广播的内容".to_string(),
    })?;
    Ok(crate::message::PresenceFrame {
        room_id: value.room_id.clone(),
        cursor: cursor_from_wire(cursor)?,
        sent_at_unix_ms: value.sent_at_unix_ms,
    })
}

/// 本地 `PresenceUpdateRequest` → wire（CHG-2026-002）。
#[must_use]
pub fn presence_request_to_wire(
    request: &crate::message::PresenceUpdateRequest,
) -> v1::PresenceUpdateRequest {
    v1::PresenceUpdateRequest {
        room_id: request.room_id.clone(),
        actor: request.actor.clone(),
        frames: request.frames.iter().map(presence_frame_to_wire).collect(),
    }
}

/// wire → 本地 `PresenceUpdateRequest`。
pub fn presence_request_from_wire(
    value: &v1::PresenceUpdateRequest,
) -> SyncResult<crate::message::PresenceUpdateRequest> {
    Ok(crate::message::PresenceUpdateRequest {
        room_id: value.room_id.clone(),
        actor: value.actor.clone(),
        frames: value
            .frames
            .iter()
            .map(presence_frame_from_wire)
            .collect::<SyncResult<Vec<_>>>()?,
    })
}

/// 本地 `PresenceUpdateResponse` → wire。
#[must_use]
pub fn presence_response_to_wire(
    response: &crate::message::PresenceUpdateResponse,
) -> v1::PresenceUpdateResponse {
    v1::PresenceUpdateResponse {
        frames: response.frames.iter().map(presence_frame_to_wire).collect(),
    }
}

/// wire → 本地 `PresenceUpdateResponse`。
pub fn presence_response_from_wire(
    value: &v1::PresenceUpdateResponse,
) -> SyncResult<crate::message::PresenceUpdateResponse> {
    Ok(crate::message::PresenceUpdateResponse {
        frames: value
            .frames
            .iter()
            .map(presence_frame_from_wire)
            .collect::<SyncResult<Vec<_>>>()?,
    })
}

#[cfg(test)]
mod tests;
