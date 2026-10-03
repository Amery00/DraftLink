//! DraftLink 协同服务端（`draftlink-server`）。
//!
//! ## 已实现的范围
//!
//! - **房间与成员**：`ClientRoom`（在 `draftlink-sync`）持有权威副本、成员表与审计流；
//! - **三端口径**：`join` / `push` / `pull` 与 `proto/draftlink/op.proto` 的
//!   `SyncService` 一一对应（`crates/sync` 的 `Backend` trait 是本地形态）；
//! - **"只补发缺失"**：`join`/`pull` 的 `have` 是 `(actor, seq)` 的**显式集合**
//!   —— 用"最大时钟"会在乱序到达下永久漏发（见 `JoinRequest::have` 的说明与 B-23）；
//! - **可回放审计流**：append-only 的 `AuditEntry`，`replay(up_to)` 能重放出任意历史
//!   前缀的状态指纹，`replayable_prefix()` 是"审计是否完整"的自检（§5.3 取证包的基础）；
//! - **持久化**（[`storage`]）：`FileStorage` 把权威 op 流 append-only 落盘
//!   （`ops.ndjson`），房间元数据原子写（`room.json`），启动时按审计**重放**重建权威状态。
//!   `PersistentRoom::push` 让"应用了 op"与"记录了 op"成为**同一个动作** ——
//!   "记得落盘"是一个会被遗忘的义务，而遗忘的后果是权威历史缺一段（取证时才会发现）。
//! - **权限（WS2-05）**：权威侧持有**角色台账**（[`draftlink_sync::RolePolicy`]：actor →
//!   产品角色 + 编辑范围），每次推送**逐条**按设计文档 §7 的五角色矩阵裁决；被拒的 op
//!   **一次都不碰内核**（不应用、不进幂等记账），拒绝**可见**（进 `repairs` 与 `refused`，
//!   并在审计流里记 `Refused` + `write_allowed: false`）。台账来自**部署配置**
//!   （`--role actor=角色` / `--role-default 角色`），刻意不可运行期变更 ——
//!   运行期能改的授权会在重启后悄悄回到配置值（fail-open）。**身份仍是客户端自报的
//!   actor**（G-52），因此它挡的是"客户端给自己提权"，不是"冒充别人"。
//!
//! ## 为什么"持久化权威 op 流"是取证链路的必需一环
//!
//! 手册 §5.3 的链路是「现场导出 → 本地回放复现 → 定位 → 转成用例」。
//! 只有客户端记了 op 的话，服务端一重启，"服务端裁决过的顺序"就没了 ——
//! 而那恰恰是判定"谁的操作被 LWW 丢掉了"的唯一依据。
//! 所以落盘的对象是 **op 流本身**，不是最终状态：状态是 op 流的函数。
//!
//! ## 仍未做（登记在 docs/process/known-gaps.md）
//!
//! - **真实网络端点**（axum/tonic，G-39）：`crates/sync` 的 `Transport` 目前是同步 trait，
//!   进程内链路已可跑；跨进程在 B1 接入。`crates/proto` 的生成物**已经落地**，
//!   所以现在写 gRPC server 不再是"无法编译的代码"；
//! - **多房间调度**（G-28）：当前一个 `PersistentRoom` 对应一个房间目录；
//! - **角色能力矩阵的实际拦截**（WS2-05）：见上。
//!
//! ## 本 crate 的 `tests/` 说明
//!
//! `tests/timeline_scenarios.rs` 与 `tests/l3/` 是 **L3 时序回放驱动**（20 组 JSON 用例）。
//! 它放在本 crate 只是因为它需要同时依赖 `draftlink-model` 与 `draftlink-sync`
//! （放 sync 里会造成 sync ↔ server 的 dev-dependency 环）。驱动自己扮演"服务端 = 接受
//! 全部 op 的权威副本"，用的是内核 + sync 的 `ClientSession`，**不是**本 crate 的
//! `PersistentRoom` —— 这是刻意的：驱动要验的是**协议语义**，不是某个实现的内部结构。

pub mod error;
pub mod registry;
pub mod storage;

pub use error::{ServerError, ServerResult};
pub use registry::{EvictionPolicy, LoadedRoom, RoomDirectory};
pub use storage::{FileStorage, PersistentRoom, Storage, META_FILE, META_SCHEMA_VERSION, OPS_FILE};

// 服务端的核心实现住在 `draftlink-sync` 里（`room` 模块）：房间、成员、审计、
// 三端口径都只依赖"op + 内核"，放在 sync 里可以让客户端与服务端**共用同一份
// 消息类型与同一套 `Backend` trait**，避免两端各写一遍协议（手册 §1.1）。
//
// 本 crate 保留为**部署单元**：将来接入 axum/tonic 时，网络端点、配置、存储与
// 运行时（tokio）落在这里，而语义仍然复用 sync 的 `ClientRoom`。
pub use draftlink_sync::{
    backend_error, AuditEntry, Backend, ClientRoom, Member, PushOutcome, Role, SERVER_ACTOR,
};
