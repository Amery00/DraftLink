//! 信令消息：proto/draftlink/op.proto 里 `SyncService` 的请求 / 响应镜像。
//!
//! # ⚠️ 这些是**本地镜像**，不是 wire 类型（2026-01 补充，这里踩过一个坑）
//!
//! 本文件曾只靠下面那张"字段编号照抄 proto"的表来主张"与 proto 一致"。
//! 那是不够的：**当时根本不存在线格式编码** —— 没有任何 `.encode()` 调用，
//! 于是 proto 是名义上的唯一真相源，而实际跑到的地方是这份手写镜像，
//! 两边可以各自漂移且没有任何机制能发现（见 `known-gaps.md` 的 G-51）。
//!
//! 现在有了 **`crate::wire`**：语义形态 ⇄ `draftlink_proto::v1` 的**唯一**适配层，
//! 以及 **`crate::wire_link::WireLink`**：在 `Transport` 外套真实 proto 编解码。
//! 因此本文件的定位明确为"**进程内的本地镜像**"：
//!
//! - 它可以用 Rust 的表达力（`Vec<OpKey>` 而不是 `repeated LogicalClock`、
//!   非 `Option` 的 `snapshot`），因为这些便利**只存在于进程内**；
//! - 一切跨边界的地方**必须**走 `crate::wire`，不许直接 `serde` 这些类型当 wire 格式；
//! - 下表的字段编号仍然有用（它解释了 `wire` 的映射为什么长那样），
//!   但**契约一致性的判据是 `wire` 的测试**，不是这张表。
//!
//! proto 映射（字段编号照抄）：
//!
//! | 本地类型 | proto | 字段编号 |
//! |---|---|---|
//! | [`JoinRoomRequest`] | `JoinRoomRequest` | `room_id=1`、`actor=2`、`client_version=3`、`protocol_version=4`、`have=5` |
//! | [`JoinRoomResponse`] | `JoinRoomResponse` | `room_id=1`、`protocol_version=2`、`snapshot=3`、`recent_ops=4` |
//! | [`PushOpsRequest`] | `PushOpsRequest` | `room_id=1`、`actor=2`、`ops=3` |
//! | [`PushOpsResponse`] | `PushOpsResponse` | `accepted=1`、`repairs=2` |
//! | [`PullOpsRequest`] | `PullOpsRequest` | `room_id=1`、`actor=2`、`have=3` |
//! | [`PullOpsResponse`] | `PullOpsResponse` | `ops=1`、`server_clock=2` |
//! | [`PresenceFrame`] | `PresenceFrame` | `room_id=1`、`cursor=2`、`sent_at_unix_ms=3` |
//! | [`Cursor`] | `Cursor` | `actor=1`、`focus_track_kind=2`、`focus_track_id=3`、`playhead=4`、`at=5` |
//!
//! 载荷类型（`Op` / `Project` / `RepairNotice` / `LogicalClock` / `Rational` / `TrackKind`）
//! 全部来自 `draftlink_model` —— **本 crate 不重新定义任何内核类型**（§1.1）。
//!
//! **presence 语义**：proto3 的 message 字段在 prost 里是 `Option<T>`，所以语义上可选的
//! `focus_track_kind` / `focus_track_id` / `at` 在这里也是 `Option`；
//! `JoinRoomResponse.snapshot` 阶段 0 恒有值（纵切骨架先全量），故用非 `Option`，
//! 适配层负责把 prost 的 `None` 变成显式错误而不是静默当成空工程。

use draftlink_model::{LogicalClock, Op, OpId, OpKey, Project, Rational, RepairNotice, TrackKind};
use serde::{Deserialize, Serialize};

/// 光标：Presence 广播的载荷（WS2-03）。
///
/// proto 映射：`draftlink.v1.Cursor`。
///
/// Presence **不落库、不参与收敛**，丢帧不影响正确性。`at` 是逻辑时钟，
/// 用来判断「这个光标位置是不是已经过期」，**不是** wall clock。
///
/// # 待裁决：类型归属
///
/// `Cursor` 在 `proto/draftlink/timeline.proto` 里，语义上属于工程模型，
/// 因此**应由 `draftlink_model` 定义并导出**。目前 model 未导出它，
/// 所以暂寄放在 sync 并在此显式标注 —— 一旦 model 提供，**本定义必须删除**
/// （否则又是一个同名双定义，违反 §1.1）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    /// 操作者。
    pub actor: String,
    /// 聚焦轨道的类型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_track_kind: Option<TrackKind>,
    /// 聚焦轨道 id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_track_id: Option<String>,
    /// 播放头位置。
    pub playhead: Rational,
    /// 逻辑时钟。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<LogicalClock>,
}

/// 加入房间请求。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JoinRoomRequest {
    /// 房间 id。
    pub room_id: String,
    /// 操作者。
    pub actor: String,
    /// 客户端版本。
    #[serde(default)]
    pub client_version: String,
    /// 协议版本。
    #[serde(default)]
    pub protocol_version: String,
    /// 客户端已有的 op 键，服务端据此只补发缺失部分。
    ///
    /// # ⚠️ 为什么是 `(actor, seq)` 集合，而不是"每个 actor 的最大时钟"
    ///
    /// 一个非常自然的错误做法是：只报"我已经见过 alice 的 seq=2"，让服务端补发
    /// `seq > 2` 的部分。这在**乱序到达**下会漏发：客户端可能见过 alice 的 seq=3
    /// 而从未见过 seq=2（内核会把后者暂缓），此时"最大时钟"是 3，服务端便
    /// 认为 seq=1..3 都已送达 —— **seq=2 永久丢失**。
    ///
    /// 这正是内核 `DedupSet` 用显式集合而非 `max(seq)` 的同一个理由（见 `dedup.rs`）。
    /// 补发集合是"漏了什么"的问题，就必须用集合回答。
    ///
    /// wire 上是 `repeated LogicalClock`（每条只用到 `actor` 与 `seq` 两个字段，
    /// `lamport` 冗余但无害）；本类型用 [`draftlink_model::OpKey`] 表达同一语义，
    /// 避免在本地出现第二个"幂等键"定义。
    #[serde(default)]
    pub have: Vec<OpKey>,
    /// **身份凭证摘要**（CHG-2026-007 / 协议 0.6.0）。
    ///
    /// 取值见 [`crate::credentials::credential_digest`]：
    /// `hex(sha256("draftlink-v1:" + actor + ":" + 口令))`。
    /// **线上传摘要而不是口令本身**；缺省（空串）= 不带凭证，
    /// 服务端只在该 actor 配了口令（或显式 `--require-credentials`）时才因此拒绝。
    ///
    /// 它**不加密链路**：明文链路上的摘要可被重放 ⇒ 需要 TLS（G-52 的剩余部分）。
    #[serde(default)]
    pub credential: String,
}

/// 加入房间响应。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JoinRoomResponse {
    /// 房间 id。
    pub room_id: String,
    /// 服务端协议版本。
    #[serde(default)]
    pub protocol_version: String,
    /// 全量快照（纵切骨架先全量，B1 再换增量）。
    pub snapshot: Project,
    /// 近期 op（断线期间漏掉的）。
    ///
    /// # ⚠️ **这不再一定是"全部"**（CHG-2026-001 / 协议 0.2.0）
    ///
    /// 它是"缺失的 op，**至多服务端策略允许的条数**"（按审计顺序取前 N 条）。
    /// 原因：一次性把 13 万条 op 装进一个帧会撞上 [`crate::net::MAX_FRAME_BYTES`]
    /// （实测约 132,364 条 = 16,777,278 字节 > 16 MiB），那时客户端**一条也拿不到**。
    ///
    /// **消费者义务**：只要 [`JoinRoomResponse::has_more`] 为真，就必须继续请求
    /// （并把自己已有的 op 键并入下一次的 `have`），直到它为假 ——
    /// 否则会**静默**拿到半份历史，而"重连之后项目看起来空了"正是 §5.2 最贵的形态。
    #[serde(default)]
    pub recent_ops: Vec<Op>,
    /// 还有更多缺失 op 没装进这次响应（CHG-2026-001，协议 0.2.0）。
    ///
    /// 消费者**必须**循环到它为假。缺省 `false` 是为了与协议 0.1.0 的服务端兼容：
    /// 旧服务端返回它认为的全部 op 且不带这个字段 ⇒ 新客户端循环一次即停，行为不变。
    #[serde(default)]
    pub has_more: bool,
    /// 服务端是否接受 presence 帧（CHG-2026-002 / 协议 0.3.0）。
    ///
    /// # 为什么需要这一位（它是本次变更里唯一"防事故"的字段）
    ///
    /// 帧标签是**协议**的一部分（写进字节流）。旧服务端读到不认识的标签 4 时的
    /// 正确处置是**终止连接**（帧无边界，跳过一帧只会在流里越滑越远）——
    /// 于是"新客户端对旧服务端发布光标"的后果不是"光标没显示"，
    /// 而是**整条协同连接被打断**：用户看到的是"我连不上了"。
    ///
    /// 所以客户端**必须先看这一位再发**。缺省 `false`：
    /// - 旧服务端不带这个字段 ⇒ 新客户端不发布 presence，只降级这一项功能；
    /// - 新服务端显式置 `true` ⇒ 才允许发标签 4。
    ///
    /// 这与 [`JoinRoomResponse::has_more`] 的兼容思路一致：**用缺省值表达"对端更老"**，
    /// 而不是靠版本号字符串比较（版本号是给人看的，判据必须是行为）。
    #[serde(default)]
    pub supports_presence: bool,
    /// **入室被拒的理由**（CHG-2026-007 / 协议 0.6.0）：非空 = 这次加入没有成功。
    ///
    /// 为什么用响应字段而不是"关掉连接"：本协议的帧是**一问一答**且没有错误帧，
    /// 关连接在客户端看来与"网络断了"完全一样 —— 而"没有凭证/凭证不对"是用户
    /// **能自己解决**的事，必须让他看见原因。
    ///
    /// 非空时其余字段一律为空/缺省，客户端**不得**据此建立会话（不许半进门）；
    /// 缺省（空串）= 成功，与旧服务端行为一致（向后兼容）。
    #[serde(default)]
    pub refused_reason: String,
}

/// 推送 op 请求。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PushOpsRequest {
    /// 房间 id。
    pub room_id: String,
    /// 操作者。
    pub actor: String,
    /// 待推送的 op。
    #[serde(default)]
    pub ops: Vec<Op>,
}

/// 推送 op 响应。
///
/// 派生 `Default` 是为了让 L3 场景驱动能"按 actor 聚合一个空响应再逐条 push 进去"
/// （G-72：结算走生产代码 `ClientSession::settle_push_response`，驱动不再自己拼口径）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PushOpsResponse {
    /// 被接受（含因幂等而跳过的）op 的 id。
    #[serde(default)]
    pub accepted: Vec<OpId>,
    /// **终局拒绝**（`OpStatus::Refused`）的 op id（CHG-2026-003，协议 0.4.0）。
    ///
    /// 与 `accepted` 的分工：`accepted` = 服务端裁决过且**成立**；
    /// `refused` = 裁决过且**永远不会成立**（重试无意义）；
    /// **两者都不在** = 暂缓（`Rejected`），还在等依赖，客户端应当保留意图并重推。
    ///
    /// 没有这一列时，被终局拒绝的意图在发起端**永久挂起**（界面上是"改了没反应，
    /// 也没说为什么"）—— 因为它既不进 `accepted`，也不会随补发回来。
    #[serde(default)]
    pub refused: Vec<OpId>,
    /// 被修复器改写过的 op 的可见化回执。
    #[serde(default)]
    pub repairs: Vec<RepairNotice>,
}

/// 拉取 op 请求。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PullOpsRequest {
    /// 房间 id。
    pub room_id: String,
    /// 操作者。
    pub actor: String,
    /// 客户端已有的 op 键（同 [`JoinRoomRequest::have`]：必须是集合，不能是最大时钟）。
    #[serde(default)]
    pub have: Vec<OpKey>,
}

/// 拉取 op 响应。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PullOpsResponse {
    /// 服务端补发的 op（按服务端日志顺序；客户端必须能处理任意顺序）。
    ///
    /// ⚠️ 与 [`JoinRoomResponse::recent_ops`] 同理：**至多服务端策略允许的条数**
    /// （CHG-2026-001）。消费者义务同样是"循环到 [`PullOpsResponse::has_more`] 为假"。
    #[serde(default)]
    pub ops: Vec<Op>,
    /// 服务端当前时钟（各 actor 的最大值）。
    #[serde(default)]
    pub server_clock: Vec<LogicalClock>,
    /// 还有更多缺失 op 没装进这次响应（CHG-2026-001，协议 0.2.0）。
    #[serde(default)]
    pub has_more: bool,
}

/// Presence 帧：光标广播（20fps 预算，WS2-03）。
///
/// **不落库、不参与收敛**：丢帧不影响正确性。
/// `sent_at_unix_ms` 是 wall clock，**只用于展示与过期判定**，绝不参与顺序判定（WS2-01）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceFrame {
    /// 房间 id。
    pub room_id: String,
    /// 光标。
    pub cursor: Cursor,
    /// 发送时刻（wall clock，展示用）。
    #[serde(default)]
    pub sent_at_unix_ms: u64,
}

/// Presence 发布请求（CHG-2026-002 / 协议 0.3.0）。
///
/// # 为什么是"搭车一问一答"，而不是单向推送
///
/// 本协议从阶段 0 起就是**严格一问一答**（一帧请求必有一帧响应）。
/// 单向帧会要求两端都引入"这一帧没有响应"的第二种形态 —— 那是架构级改动，
/// 而 presence 不值得用它来换：接收方**本来**就要按自己的 20fps 预算发帧，
/// 把"带走别人的最新位置"搭在这次往返上代价为零，且**没有常驻定时器与后台线程**。
///
/// 代价必须写进契约：presence 是**搭车**送达的 —— 收方的**下一次请求**才会
/// 带回别人的位置。因此"我不发但我一直在收"也是合法的（`frames` 为空 = 纯轮询），
/// 只读观察者不必伪造一个光标。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceUpdateRequest {
    /// 房间 id。
    pub room_id: String,
    /// 操作者。
    pub actor: String,
    /// 本人最新位置；**允许为空**（只收不发）。
    ///
    /// 非空时**只取最后一条**：同一次请求里给多个位置没有意义（中间那些已经过时）。
    #[serde(default)]
    pub frames: Vec<PresenceFrame>,
}

/// Presence 应答：房间里**其他** actor 各自的最新位置（**不含请求者自己**）。
///
/// # 消费者义务（这两条是契约，不是实现细节）
///
/// 1. **必须按 actor 取最新（LWW），不得当成事件流**：服务端**不设**每接收者的
///    水位线，因此同一条最新帧被重复返回是**合法且常见**的。按"事件"处理会看到
///    光标来回跳 —— 那是消费方式错，不是协议丢帧；
/// 2. 响应大小是 **O(参与者数)**，不是 O(帧数)：正因为没有水位线，服务端只持有
///    一张"actor → 最新帧"的表，它天然有界（对照：按帧排队会随时间无界增长）。
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PresenceUpdateResponse {
    /// 其他 actor 的最新位置（按 actor 升序，确定性）。
    #[serde(default)]
    pub frames: Vec<PresenceFrame>,
}
