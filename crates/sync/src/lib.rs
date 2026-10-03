//! DraftLink 协同传输层（`draftlink-sync`）。
//!
//! ## 职责边界（重要）
//!
//! sync **只管 op 的收发 / 去重 / 顺序对齐**：
//!
//! - 房间与成员（`room_id`、actor、加入/离开）—— 见 [`room`]；
//! - 传输抽象 [`Transport`] 与内存实现（可注入乱序、重复投递、
//!   逻辑延迟、断线重连）—— 这是 L3 时序回放与 L5 长跑的基础设施；
//! - 幂等去重（[`DedupSet`]，同一 `(actor, seq)` 只生效一次）；
//! - 离线续编与重连合并（WS2-02「断网 30 分钟改动 100% 合并」）；
//! - 乐观本地意图与「已确认状态 + 未确认意图」的合成查询（UI 幽灵态的基础）；
//! - `PresenceFrame` 广播通道（20fps 预算，可丢帧且不影响正确性）—— 见 [`presence`]。
//!   **已知剩余**：presence **帧的载荷**已能过线格式（[`wire`]），但"它走哪条网络帧"
//!   还需要一个新的帧标签 ⇒ 属协议变更，单独登记为 `known-gaps.md` 的 G-59。
//!
//! sync **不做**派生与合法性修复 —— 那是 `crates/model` 的职责；
//! 修复回执走 `draftlink_model::RepairNotice` 原样透传。
//!
//! ## 三个易错点的书面记录（都是实测踩过的）
//!
//! 1. **"没送到" ≠ "被拒绝"**：断线时 `push_ops` 返回空 `accepted`（不是错误），
//!    于是 op 留在待确认队列；服务端明确拒绝才进 `rejected`。三态分开记，
//!    见 [`session`] 的模块注释。
//! 2. **确认必须应用到已确认状态**：只把 op 从 pending 摘掉会让"确认后画面回退"。
//! 3. **延迟用逻辑步数、不用真实 sleep**：真实等待会让门禁变慢且不确定，
//!    而我们要验证的语义（到达时机不影响收敛）用逻辑步表达得更精确（WS2-01）。
//!
//! ## 权限与治理（WS2-05 / B4-IT14）
//!
//! [`governance`] 把设计文档 §7 的**五角色能力矩阵**落成代码，并明确两件事：
//! 段落所有权是**软约束**（[`governance::ownership_advisories`] **从不**拒绝，
//! 只提醒 —— "不硬拦，只提醒"是产品主张）；[`governance::Presentation`] 的演示模式
//! 是**全局只读**且**一键盘退出**。
//! **它与 [`room::Role`] 的关系是明确映射**（产品角色 → 成员角色），不立第二份真相。
//! ✅ **裁决已接进三条通路**：① **op 通路（客户端）** —— [`session::ClientSession::queue`] 是**唯一的入队漏斗**
//! （`local` / `try_local` / 驱动都走它），因此不存在绕过权限的旁路；拒绝会**可见**地记进
//! `rejected`（`rule = "permission_refused"`）并让调用方拿到 `SyncError::PermissionRefused`
//! （带可操作理由）；② **矩阵里不是 op 的那一列** ——
//! [`governance::Access::adjudicate_capability`] 按矩阵裁决「冻结/投影」（只有主持人能做），
//! 执行点是外壳的导出漏斗，而 `Access` 在那里是**必填参数**（调用方必须说出"谁在导"，
//! 忘了就编译不过；被拒时**盘上不会多一个字节**）；③ **op 通路（权威侧）** ——
//! [`room::ClientRoom::push`] 逐条走 [`governance::Grant::adjudicate`]（**同一份矩阵**），
//! 台账 [`governance::RolePolicy`] 由**部署配置**给出（客户端无法给自己提权）；
//! 被拒的 op **一次都不碰内核**，拒绝带理由回到发起端的拒绝明细里。
//! ⚠️ **仍未做**：**批注没有载体**（协议里没有这种操作）、**UI**（演示模式横幅 / 段落徽章 / 只读态）
//! —— 两者登记在 `known-gaps.md` 的 G-86；而**链路加密**（明文链路上的凭证摘要可被重放）
//! 与**凭证轮换/分发**属 **G-52** 的剩余部分。
//!
//! ✅ **身份凭证与"入室前置"**（CHG-2026-007 / 协议 0.6.0）：[`credentials::CredentialStore`]
//! 按 actor 存**口令摘要**（线上只传摘要，服务端从不打印），配了口令的 actor
//! **必须带着凭证入室**；而身份是**连接级**的（[`net::ConnectionAdmission`]）——
//! 受保护的 actor 的推/拉/光标帧必须来自以它入室的那条连接，因此"跳过入室直接推"
//! 与"在另一条连接上冒充已入室的人"都不成立。默认（没配口令）行为**逐字不变**。
//!
//! ## 与 `draftlink-crdt` 的关系（裁决 C1 的落地）
//!
//! 顺序 CRDT / LWW 写入集 / 回收窗口**归 `draftlink_model`**（它们是模型语义）。
//! 本 crate 只消费它们；`VersionVector` 之类"传输层需要的时钟工具"仍在
//! `draftlink-crdt`，由本 crate re-export。若最终确认那部分只服务本 crate，
//! 正确做法是并入本 crate（需 ADR，见 known-gaps 的 G-34）。

pub mod credentials;
pub mod dedup;
pub mod error;
pub mod governance;
pub mod json;
pub mod message;
pub mod multi_room;
pub mod net;
pub mod op_json;
pub mod presence;
pub mod room;
pub mod session;
#[cfg(test)]
mod soak;
pub mod transport;
pub mod wire;
pub mod wire_link;

#[cfg(test)]
mod tests;

pub use credentials::{credential_digest, CredentialStore};
pub use dedup::DedupSet;
pub use error::{SyncError, SyncResult};
pub use governance::{
    adjudicate, affected_track, ownership_advisories, Capability, EditScope, GovernanceRole, Grant,
    Presentation, RolePolicy, Verdict,
};
pub use message::{
    Cursor, JoinRoomRequest, JoinRoomResponse, PresenceFrame, PresenceUpdateRequest,
    PresenceUpdateResponse, PullOpsRequest, PullOpsResponse, PushOpsRequest, PushOpsResponse,
};
pub use multi_room::{MultiRoom, RoomPolicy, RoomRegistry};
pub use presence::{PresenceBudget, PresenceChannel, PresenceRelay, PublishOutcome};
pub use room::{backend_error, AuditEntry, ClientRoom, Member, PushOutcome, Role, SERVER_ACTOR};
pub use session::{
    confirmed_ops_of, ClientSession, Origin, PendingIntent, PresencePublish, RemoteOutcome,
    SessionStats,
};
pub use transport::{Backend, Delivered, FaultyLink, InMemoryTransport, Transport, TransportHub};
pub use wire_link::WireLink;

// 传输层需要的时钟工具（唯一定义处在 `draftlink-crdt`，本 crate 不重新实现）。
pub use draftlink_crdt::{compare_clock, join, observe, tick_local, VersionVector};

/// 协议版本（`draftlink-proto` 是唯一真相源）。
pub use draftlink_proto::PROTOCOL_VERSION;
