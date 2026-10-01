//! **按字节走的传输**：在真实传输外面套一层 proto 编解码。
//!
//! # 它存在的理由（这是本项目最需要补的一条验证）
//!
//! `InMemoryTransport` 直接把**结构体**交给对端，因此它验证的是"语义对不对"，
//! **没有**验证"这些结构体能不能变成字节、再从字节变回来，并且语义仍然一样"。
//! 而协同系统真正部署起来跑的是后者：两端之间只有字节。
//!
//! 线格式层面出错的典型形态不是崩溃，而是**静默的字段丢失**：
//! 空串被当成 `Some("")`、`derived` 被当状态写进去、未知枚举被取默认值。
//! 这些都不会让测试红，只会让用户看到的位置悄悄变了。
//!
//! 所以 [`WireLink`] 的价值在于：**同一批协同语义测试可以原样再跑一遍**，
//! 只是这次消息真的经过了 `prost` 的编码与解码。任何"只在内存里成立"的假设
//! 都会在第二遍里露出来。
//!
//! # 它不做什么
//!
//! - **不做 HTTP / gRPC**：那是"把字节送到另一台机器"的问题，
//!   与"字节长什么样"是两个独立的问题。本类型只负责后者，
//!   并且把前者留给 [`Transport`] 的实现者（见 `known-gaps.md` 的 G-39）。
//! - **不做重试 / 超时**：那是会话层与链路层的事。
//! - **不改语义**：它只是"编码 → 交给内层 → 解码"，内层（含故障注入）完全不变。
//!
//! # 两个入口，一份实现
//!
//! 编解码必须在**唯一一处**，否则又会造出一条会漂移的线格式实现（G-51 的教训）。
//! 但"把请求交给谁"有两种所有权形态：
//!
//! - `Transport for WireLink<T>`：内层传输**内嵌**在 `WireLink` 里（单客户端测试）；
//! - [`WireLink::with_endpoint`]：端点由**调用点**提供（三端共享一个房间时，
//!   后端必须由调用点临时借入，见 `transport::FaultyLink` 的说明）。
//!
//! 两者共用 [`Codec`] 上的同一份实现。

use draftlink_proto::prost::Message as _;

use crate::error::{SyncError, SyncResult};
use crate::message::{
    JoinRoomRequest, JoinRoomResponse, PresenceUpdateRequest, PresenceUpdateResponse,
    PullOpsRequest, PullOpsResponse, PushOpsRequest, PushOpsResponse,
};
use crate::transport::Transport;
use crate::wire;

/// 编解码的**状态与实现**（唯一一份）。
///
/// 从 `WireLink` 里拆出来是为了让两种入口都能借用它：
/// `join_with(&mut self.codec, &mut self.inner, ..)` 依赖借用检查器的**字段级**拆分，
/// 而方法调用（`self.join_with(..)`）会可变借走整个 `self`，无法与 `&mut self.inner` 共存。
#[derive(Debug, Default)]
pub struct Codec {
    bytes_sent: u64,
    bytes_received: u64,
    codec_failures: u64,
}

impl Codec {
    /// 新建（计数归零）。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes_sent: 0,
            bytes_received: 0,
            codec_failures: 0,
        }
    }

    /// 累计发送字节数。
    #[must_use]
    pub const fn bytes_sent(&self) -> u64 {
        self.bytes_sent
    }

    /// 累计接收字节数。
    #[must_use]
    pub const fn bytes_received(&self) -> u64 {
        self.bytes_received
    }

    /// 编解码失败次数（> 0 表示线格式层面出了问题，必须调查）。
    #[must_use]
    pub const fn codec_failures(&self) -> u64 {
        self.codec_failures
    }

    fn sent(&mut self, bytes: &[u8]) {
        self.bytes_sent = self
            .bytes_sent
            .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
    }

    fn received(&mut self, bytes: usize) {
        self.bytes_received = self
            .bytes_received
            .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
    }

    fn fail(&mut self) {
        self.codec_failures = self.codec_failures.saturating_add(1);
    }

    /// 解码，失败时计入 `codec_failures` 并转成可见的传输错误。
    fn decode<M: draftlink_proto::prost::Message + Default>(
        &mut self,
        bytes: &[u8],
    ) -> SyncResult<M> {
        match wire::decode::<M>(bytes) {
            Ok(value) => Ok(value),
            Err(e) => {
                self.fail();
                Err(SyncError::Transport {
                    message: format!("线格式解码失败：{e}"),
                })
            }
        }
    }

    /// 用一个外部端点执行一次 join。
    pub fn join_with<E: Endpoint + ?Sized>(
        &mut self,
        endpoint: &mut E,
        request: JoinRoomRequest,
    ) -> SyncResult<JoinRoomResponse> {
        let bytes = wire::join_request_to_wire(&request).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode::<draftlink_proto::v1::JoinRoomRequest>(&bytes)?;
        let request = wire::join_request_from_wire(&decoded).inspect_err(|_| self.fail())?;

        let response = endpoint.send_join(request)?;

        // ⚠️ **阶段限制（诚实记录）**：本阶段的 `JoinRoomResponse.snapshot` 只带
        // `Project` 元数据（`crate::message::JoinRoomResponse` 的字段就是 `Project`），
        // 因此这里编出的快照里轨道与片段为空。这不是本类型丢的 —— 是**还没有**
        // 把时间线导出接进响应（登记在 `knowledge` 的 G-39 残留项）。
        //
        // 全量状态由 `recent_ops` 承载（新客户端按 op 流重建），因此功能上不缺口；
        // 但"snapshot 里没有时间线"这件事必须写下来，免得有人以为它是全量快照。
        let snapshot = wire::snapshot_to_wire(&response.snapshot, &[], &[], &[]);
        let bytes = wire::join_response_to_wire(&response, snapshot).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode::<draftlink_proto::v1::JoinRoomResponse>(&bytes)?;
        self.received(bytes.len());
        let (response, _tracks, _clips, _intents) =
            wire::join_response_from_wire(&decoded).inspect_err(|_| self.fail())?;
        Ok(response)
    }

    /// 用一个外部端点执行一次 push。
    pub fn push_with<E: Endpoint + ?Sized>(
        &mut self,
        endpoint: &mut E,
        request: PushOpsRequest,
    ) -> SyncResult<PushOpsResponse> {
        let bytes = wire::push_request_to_wire(&request).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode::<draftlink_proto::v1::PushOpsRequest>(&bytes)?;
        let request = wire::push_request_from_wire(&decoded).inspect_err(|_| self.fail())?;

        let response = endpoint.send_push(request)?;

        let bytes = wire::push_response_to_wire(&response).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode::<draftlink_proto::v1::PushOpsResponse>(&bytes)?;
        self.received(bytes.len());
        wire::push_response_from_wire(&decoded).inspect_err(|_| self.fail())
    }

    /// 用一个外部端点执行一次 pull。
    pub fn pull_with<E: Endpoint + ?Sized>(
        &mut self,
        endpoint: &mut E,
        request: PullOpsRequest,
    ) -> SyncResult<PullOpsResponse> {
        let bytes = wire::pull_request_to_wire(&request).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode::<draftlink_proto::v1::PullOpsRequest>(&bytes)?;
        let request = wire::pull_request_from_wire(&decoded).inspect_err(|_| self.fail())?;

        let response = endpoint.send_pull(request)?;

        let bytes = wire::pull_response_to_wire(&response).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode::<draftlink_proto::v1::PullOpsResponse>(&bytes)?;
        self.received(bytes.len());
        wire::pull_response_from_wire(&decoded).inspect_err(|_| self.fail())
    }

    /// 用一个外部端点执行一次 presence 发布（CHG-2026-002）。
    ///
    /// # 它为什么**必须**走字节，而不能"优化"成进程内直传
    ///
    /// 这条通道的全部风险都在**线格式**上：`Cursor` 里有一个 `Rational` 播放头
    /// （非整数帧率下 `100100/3` 微秒），还有可选的观测时钟与可选的轨道 id。
    /// 只在进程内传结构体的话，"过字节之后还一样吗"这个问题根本没有被问过 ——
    /// 而它恰恰是 presence 唯一可能出错的地方。因此这里与另外三对消息**同一待遇**：
    /// 编码 → 解码 → 再交给端点，任何一步失败都计入 `codec_failures`。
    pub fn presence_with<E: Endpoint + ?Sized>(
        &mut self,
        endpoint: &mut E,
        request: PresenceUpdateRequest,
    ) -> SyncResult<PresenceUpdateResponse> {
        let bytes = wire::presence_request_to_wire(&request).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode::<draftlink_proto::v1::PresenceUpdateRequest>(&bytes)?;
        let request = wire::presence_request_from_wire(&decoded).inspect_err(|_| self.fail())?;

        let response = endpoint.send_presence(request)?;

        let bytes = wire::presence_response_to_wire(&response).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode::<draftlink_proto::v1::PresenceUpdateResponse>(&bytes)?;
        self.received(bytes.len());
        wire::presence_response_from_wire(&decoded).inspect_err(|_| self.fail())
    }
}

/// 一个"能把请求送出去"的端点。
///
/// # 为什么需要这层间接
///
/// 三端共享一个房间时，链路的故障注入器与后端必须在调用点临时结合
/// （房间只有一份，不能被克隆成三份 —— 见 `transport::FaultyLink`）。
/// 而 [`Codec`] 只关心"编解码 + 交给谁"，不该关心后端的所有权。
///
/// 把"交给谁"抽成 trait，两种所有权形态就能复用**同一份编解码实现**：
/// 复制一份去适配第二种形态会立刻违反"线格式只有一处实现"。
pub trait Endpoint {
    /// 送出加入房间请求。
    fn send_join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse>;
    /// 送出推送请求。
    fn send_push(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse>;
    /// 送出拉取请求。
    fn send_pull(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse>;
    /// 送出 presence 发布请求（CHG-2026-002）。
    fn send_presence(
        &mut self,
        request: PresenceUpdateRequest,
    ) -> SyncResult<PresenceUpdateResponse>;
}

impl<T: Transport> Endpoint for T {
    fn send_join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        self.join(request)
    }

    fn send_push(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        self.push_ops(request)
    }

    fn send_pull(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        self.pull_ops(request)
    }

    fn send_presence(
        &mut self,
        request: PresenceUpdateRequest,
    ) -> SyncResult<PresenceUpdateResponse> {
        self.presence(request)
    }
}

/// 在任意传输之上加一层 proto 编解码。
///
/// # 为什么用泛型而不是 `Box<dyn Transport>`
///
/// 泛型让 `WireLink<InMemoryTransport>` 的内层故障注入配置（延迟步数、到达序置换、
/// 重复投递次数、连接状态）**依然可以访问** —— 测试需要在包了线格式之后
/// 继续注入那些故障。用 `dyn` 会把它们藏在 trait 对象后面，测试就得再包一层。
#[derive(Debug, Default)]
pub struct WireLink<T> {
    /// 内层传输。**公开**是为了让"共享一个后端"的形态能由调用点临时结合
    /// （见 [`Codec::push_with`] 的 `Endpoint` 说明）。
    pub inner: T,
    /// 编解码状态与实现（唯一一份）。
    pub codec: Codec,
}

impl<T: core::fmt::Debug> WireLink<T> {
    /// 包一条链路。
    pub const fn new(inner: T) -> Self {
        Self {
            inner,
            codec: Codec::new(),
        }
    }
}

impl<T> WireLink<T> {
    /// 取回内层链路（测试要在包了线格式之后继续注入故障）。
    pub const fn inner_mut(&mut self) -> &mut T {
        &mut self.inner
    }

    /// 只读内层。
    pub const fn inner(&self) -> &T {
        &self.inner
    }

    /// 累计发送字节数。
    #[must_use]
    pub const fn bytes_sent(&self) -> u64 {
        self.codec.bytes_sent()
    }

    /// 累计接收字节数。
    #[must_use]
    pub const fn bytes_received(&self) -> u64 {
        self.codec.bytes_received()
    }

    /// 编解码失败次数（> 0 表示线格式层面出了问题，必须调查）。
    #[must_use]
    pub const fn codec_failures(&self) -> u64 {
        self.codec.codec_failures()
    }
}

impl<T: Transport> Transport for WireLink<T> {
    fn join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        // 依赖借用检查器的**字段级**拆分：`&mut self.codec` 与 `&mut self.inner`
        // 是不同字段，可以同时可变借用。写成 `self.join_with(..)` 会借走整个 `self`，
        // 因此这里刻意展开成两个字段。
        self.codec.join_with(&mut self.inner, request)
    }

    fn push_ops(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        self.codec.push_with(&mut self.inner, request)
    }

    fn pull_ops(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        self.codec.pull_with(&mut self.inner, request)
    }

    fn presence(&mut self, request: PresenceUpdateRequest) -> SyncResult<PresenceUpdateResponse> {
        self.codec.presence_with(&mut self.inner, request)
    }
}

#[cfg(test)]
mod cluster;

#[cfg(test)]
mod tests;

/// [`TransportHub`] 本身**不是** [`Transport`]（它一次服务多个 actor，
/// 而 `Transport` 的签名里没有"我是谁"）。本实现补上这一层：
/// 用 [`HubEndpoint::sender`] 指定"这一端是谁"，三个方法就都能路由到
/// **同一个共享后端**（这才是"三端接同一个服务端"的正确形态 ——
/// 见 [`crate::transport::TransportHub`] 的设计说明）。
///
/// # ⚠️ 为什么必须走 `*_with` 而不是 `InMemoryTransport` 的 `Transport` 实现
///
/// `Transport for InMemoryTransport`（自带后端的形态）会**把请求直接交给自己的
/// 后端**，因此它**不检查连接状态** —— 那是那条形态的语义（后端就在链路里）。
///
/// 在 hub 这条形态下，链路只是故障注入器，**连接状态归它管**。若这里图省事调用
/// `self.inner.push_ops(..)`，就会绕过 `push_with` 的连接检查：
/// 断线的客户端照样把 op 直接投给后端，"断线期间的编辑被暂存"这件事
/// 在链路上根本不发生 —— 症状是"离线改动没被 hold"，而更糟的是
/// `set_connected(true)` 之后 `advance()` 无 op 可放，看起来像丢了。
/// 实测就是这样（见 `known-gaps.md` 的 B-36）。
///
/// 因此三个方法一律走 `*_with`：**连接检查、暂存、延迟、乱序、重复投递
/// 全部由 `InMemoryTransport` 那一份实现负责**，本类型只做路由。
impl<B: crate::transport::Backend> Endpoint for HubEndpoint<'_, B> {
    fn send_join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        let actor = self.sender.clone();
        let mut owned = self.hub.links.remove(&actor);
        let mut link = owned.take().unwrap_or_default();
        let result = link.join_with(&mut self.hub.backend, request);
        self.hub.links.insert(actor, link);
        result
    }

    fn send_push(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        let actor = self.sender.clone();
        let mut owned = self.hub.links.remove(&actor);
        let mut link = owned.take().unwrap_or_default();
        let result = link.push_with(&mut self.hub.backend, request);
        self.hub.links.insert(actor, link);
        result
    }

    fn send_pull(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        let actor = self.sender.clone();
        let mut owned = self.hub.links.remove(&actor);
        let mut link = owned.take().unwrap_or_default();
        let result = link.pull_with(&mut self.hub.backend, request);
        self.hub.links.insert(actor, link);
        result
    }

    /// Presence 也走 `*_with`：连接检查归链路管（断线必须**报错**而不是静默
    /// 交给后端，否则"离线时还在共享光标"会看起来一切正常）。
    fn send_presence(
        &mut self,
        request: PresenceUpdateRequest,
    ) -> SyncResult<PresenceUpdateResponse> {
        let actor = self.sender.clone();
        let mut owned = self.hub.links.remove(&actor);
        let mut link = owned.take().unwrap_or_default();
        let result = link.presence_with(&mut self.hub.backend, request);
        self.hub.links.insert(actor, link);
        result
    }
}

/// 把 [`crate::transport::TransportHub`] 当作"某 actor 的端点"来用。
///
/// 借入而不是拥有：`hub` 是所有 actor 共享的（含唯一的那份后端），
/// 因此它必须留在调用点，而不是被塞进某一条链路里。
pub struct HubEndpoint<'a, B: crate::transport::Backend> {
    /// 共享的 hub（唯一后端 + 每 actor 链路）。
    pub hub: &'a mut crate::transport::TransportHub<B>,
    /// 本端点代表哪个 actor（决定用哪条链路、以及谁被视为发送者）。
    pub sender: String,
}

impl<'a, B: crate::transport::Backend> HubEndpoint<'a, B> {
    /// 新建一个代表 `sender` 的端点。
    pub fn new(hub: &'a mut crate::transport::TransportHub<B>, sender: impl Into<String>) -> Self {
        Self {
            hub,
            sender: sender.into(),
        }
    }
}

impl<B: crate::transport::Backend> core::fmt::Debug for HubEndpoint<'_, B> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // 只打印"我代表谁"：hub 里的后端与链路是共享状态，
        // 打印它们会让一条 debug 输出变成一整棵状态树（而且没有诊断价值）。
        f.debug_struct("HubEndpoint")
            .field("sender", &self.sender)
            .finish_non_exhaustive()
    }
}
