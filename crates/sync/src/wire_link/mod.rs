//! **按字节走的传输**：在 [`Transport`] 外面套一层真实的 proto 编解码。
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
//!   于是"字节边界没有引入语义差异"这件事可以被单独验证。

use draftlink_proto::prost::Message as _;

use crate::error::{SyncError, SyncResult};
use crate::message::{
    JoinRoomRequest, JoinRoomResponse, PullOpsRequest, PullOpsResponse, PushOpsRequest,
    PushOpsResponse,
};
use crate::transport::Transport;
use crate::wire;

/// 在任意 [`Transport`] 之上加一层 proto 编解码。
///
/// # 为什么用泛型而不是 `Box<dyn Transport>`
///
/// 泛型让 `WireLink<InMemoryTransport>` 的内层故障注入配置（延迟步数、到达序置换、
/// 重复投递次数、连接状态）**依然可以访问** —— 测试需要在包了线格式之后
/// 继续注入那些故障。用 `dyn` 会把它们藏在 trait 对象后面，测试就得再包一层。
pub struct WireLink<T> {
    inner: T,
    /// 本链路累计编解码的字节数（诊断用：它顺带证明字节真的产生了）。
    bytes_sent: u64,
    bytes_received: u64,
    /// 编码/解码失败次数。**必须可见**：静默吞掉一次解码失败
    /// 就等于静默丢了一条 op。
    codec_failures: u64,
}

impl<T: core::fmt::Debug> core::fmt::Debug for WireLink<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("WireLink")
            .field("inner", &self.inner)
            .field("bytes_sent", &self.bytes_sent)
            .field("bytes_received", &self.bytes_received)
            .field("codec_failures", &self.codec_failures)
            .finish()
    }
}

impl<T: Default> Default for WireLink<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> WireLink<T> {
    /// 包一条链路。
    pub const fn new(inner: T) -> Self {
        Self {
            inner,
            bytes_sent: 0,
            bytes_received: 0,
            codec_failures: 0,
        }
    }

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

    /// 发送计数。
    fn sent(&mut self, bytes: &[u8]) {
        self.bytes_sent = self
            .bytes_sent
            .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
    }

    /// 接收计数。
    fn received(&mut self, bytes: usize) {
        self.bytes_received = self
            .bytes_received
            .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
    }
}

/// 把"解码失败"记成一个可见的传输错误，并计入 `codec_failures`。
///
/// 单独抽出来是为了让**每一个** decode 走同一条错误路径：
/// 如果某处漏了计数，"字节有问题"就可能在诊断里看不见。
fn codec_error(message: String) -> SyncError {
    SyncError::Transport {
        message: format!("线格式解码失败：{message}"),
    }
}

/// 传输的方向：拿到请求后"交给谁"。
///
/// # 为什么需要这个间接层
///
/// 三端共享一个房间时，链路的故障注入器与后端**必须在调用点临时结合**
/// （房间只有一份，不能被克隆成三份 —— 见 [`FaultyLink::with_backend`] 的说明）。
/// 而 `WireLink` 只关心"编解码 + 交给谁"，不该关心后端的所有权。
/// 把"交给谁"抽成一个泛型参数，两种所有权形态就能复用**同一份编解码实现**：
///
/// - [`InMemoryTransport`]：后端内嵌在链路里（单客户端测试）；
/// - [`FaultyLink<ClientRoom>`]：后端由调用点临时借入（三端共享一个房间）。
///
/// 复制一份编解码去适配第二种形态会立刻违反"线格式只有一处实现" ——
/// 那正是 G-51 关掉的那个漂移通道。
trait Endpoint {
    fn send_join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse>;
    fn send_push(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse>;
    fn send_pull(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse>;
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
}

impl<T: Endpoint> Transport for WireLink<T> {
    fn join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        // 委托给**唯一**的那份实现（`join_with`，见下方 `impl<T> WireLink<T>`）。
        // 不在这里再写一遍编解码：两份实现会各自漂移，而线格式漂移的后果是
        // 「两端对同一个 op 理解不同」（D0 级），不是崩溃。
        //
        // 直接写 `&mut self.inner` 而不是 `self.inner_mut()` 是刻意的：借用检查器会做
        // **字段级**拆分（`&mut self.link/bytes/..` 与 `&mut self.inner` 是不同字段），
        // 而 `inner_mut()` 这类访问器会可变借走整个 `self`，于是无法同时借。
        self.join_with(&mut self.inner, request)
    }

    fn push_ops(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        self.push_with(&mut self.inner, request)
    }

    fn pull_ops(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        self.pull_with(&mut self.inner, request)
    }
}

/// 按字节走一次请求：编码 → 交给「端点」→ 解码。
///
/// 这是 [`WireLink`] 之外的第二种入口：**端点由调用点提供**，
/// 因此后端的所有权留在调用点（三端共享同一个房间时这是必需的）。
///
/// 与 `Transport for WireLink<T>` 的区别只有"谁提供端点"；
/// 编解码逻辑**共用同一个函数**（[`WireLink`] 的实现只是把 `&mut self.inner` 递进来），
/// 所以不会出现两份会各自漂移的线格式实现。
impl<T> WireLink<T> {
    /// 用一个外部端点执行一次 join（编解码走同一条路径）。
    pub fn join_with<E: Endpoint>(
        &mut self,
        endpoint: &mut E,
        request: JoinRoomRequest,
    ) -> SyncResult<JoinRoomResponse> {
        let bytes = wire::join_request_to_wire(&request).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode_or_count::<draftlink_proto::v1::JoinRoomRequest>(&bytes)?;
        let request = wire::join_request_from_wire(&decoded).inspect_err(|_| self.fail())?;

        let response = endpoint.send_join(request)?;

        let snapshot = wire::snapshot_to_wire(&response.snapshot, &[], &[]);
        let bytes = wire::join_response_to_wire(&response, snapshot).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode_or_count::<draftlink_proto::v1::JoinRoomResponse>(&bytes)?;
        self.received(bytes.len());
        let (response, _tracks, _clips) =
            wire::join_response_from_wire(&decoded).inspect_err(|_| self.fail())?;
        Ok(response)
    }

    /// 用一个外部端点执行一次 push。
    pub fn push_with<E: Endpoint>(
        &mut self,
        endpoint: &mut E,
        request: PushOpsRequest,
    ) -> SyncResult<PushOpsResponse> {
        let bytes = wire::push_request_to_wire(&request).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode_or_count::<draftlink_proto::v1::PushOpsRequest>(&bytes)?;
        let request = wire::push_request_from_wire(&decoded).inspect_err(|_| self.fail())?;

        let response = endpoint.send_push(request)?;

        let bytes = wire::push_response_to_wire(&response).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode_or_count::<draftlink_proto::v1::PushOpsResponse>(&bytes)?;
        self.received(bytes.len());
        wire::push_response_from_wire(&decoded).inspect_err(|_| self.fail())
    }

    /// 用一个外部端点执行一次 pull。
    pub fn pull_with<E: Endpoint>(
        &mut self,
        endpoint: &mut E,
        request: PullOpsRequest,
    ) -> SyncResult<PullOpsResponse> {
        let bytes = wire::pull_request_to_wire(&request).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode_or_count::<draftlink_proto::v1::PullOpsRequest>(&bytes)?;
        let request = wire::pull_request_from_wire(&decoded).inspect_err(|_| self.fail())?;

        let response = endpoint.send_pull(request)?;

        let bytes = wire::pull_response_to_wire(&response).encode_to_vec();
        self.sent(&bytes);
        let decoded = self.decode_or_count::<draftlink_proto::v1::PullOpsResponse>(&bytes)?;
        self.received(bytes.len());
        wire::pull_response_from_wire(&decoded).inspect_err(|_| self.fail())
    }

    /// 解码，失败时计入 `codec_failures` 并转成可见的传输错误。
    fn decode_or_count<M: draftlink_proto::prost::Message + Default>(
        &mut self,
        bytes: &[u8],
    ) -> SyncResult<M> {
        match wire::decode::<M>(bytes) {
            Ok(value) => Ok(value),
            Err(e) => {
                self.fail();
                Err(codec_error(e.to_string()))
            }
        }
    }

    /// 记一次编解码失败。
    fn fail(&mut self) {
        self.codec_failures = self.codec_failures.saturating_add(1);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod three_clients;