//! 传输抽象与内存实现（WS2-02 的基础设施）。
//!
//! # 为什么传输层要能"注入"乱序 / 重复 / 延迟 / 断线
//!
//! L3 时序回放与 L5 长跑要回答的问题是"**在坏网络下会不会丢用户剪辑**"。
//! 如果传输层只有"正常投递"，那些问题只能在真实网络里偶发出现 —— 而偶发正是
//! 最贵的失败形态（无法复现 ⇒ 无法定位）。
//!
//! 所以这里的内存实现**刻意**提供四种注入能力，并且**全部确定性**：
//!
//! | 注入 | API | 它守的场景 |
//! |---|---|---|
//! | 乱序 | [`InMemoryTransport::set_arrival_order`] | S0-01 / S0-04（每端到达顺序不同） |
//! | 重复 | [`InMemoryTransport::set_duplicate_delivery`] | S0-05（同一 opId 投多次） |
//! | 断线 | [`InMemoryTransport::set_connected`] | S0-06（断网 30 分钟后重连合并） |
//! | 延迟 | [`InMemoryTransport::set_latency_steps`] | 延迟到达与交错 |
//!
//! **"延迟"用逻辑步数，不用毫秒**：真实 sleep 会让门禁变慢且不确定，而我们要验证的
//! 语义是"到达顺序与时机不影响收敛"，那用"再走 N 步才投递"表达得**更精确**
//! （WS2-01：顺序只由逻辑时钟判定，不许读 wall clock）。
//!
//! # 为什么 trait 是同步的（没有 async）
//!
//! 阶段 0/B0 没有引入 tokio runtime 的必要：所有调用点（SimClient、L3 驱动、桌面端外壳）
//! 都在单线程确定性回放里跑。**同步 trait 让"确定性"成为默认**，而不是靠 runtime 调度
//! 碰巧一致。真实网络端点（gRPC/axum）在 B1 接入时，包装一层即可 —— trait 的语义
//! （四端口径、`NotConnected` 语义）不会变。

use std::collections::BTreeMap;

use draftlink_model::Op;

use crate::error::{SyncError, SyncResult};
use crate::message::{
    JoinRoomRequest, JoinRoomResponse, PresenceUpdateRequest, PresenceUpdateResponse,
    PullOpsRequest, PullOpsResponse, PushOpsRequest, PushOpsResponse,
};

/// 传输层：把四类消息送到对端，并取回响应。
///
/// 实现者必须保证：**错误一律显式返回**（`Err`），绝不静默丢弃 ——
/// 静默丢弃的 op 在协同系统里等价于丢用户剪辑（§5.2 P0）。
pub trait Transport {
    /// 加入房间。
    fn join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse>;

    /// 推送 op。
    fn push_ops(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse>;

    /// 拉取缺失的 op。
    fn pull_ops(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse>;

    /// 发布一次 presence 并取回**别人**的最新位置（CHG-2026-002）。
    ///
    /// # 为什么默认实现是**报错**而不是"返回空"
    ///
    /// 返回空会把两件完全不同的事混成一件：「对端不支持 presence」与
    /// 「房间里现在没有别人的光标」。前者是**能力缺失**，必须让调用方看得见
    /// （否则表现是"协同看起来正常，但永远看不到别人的光标"，而没有任何线索）；
    /// 后者是正常状态，每次都可能发生。
    ///
    /// 因此凡是不支持这条通道的传输实现，都会**显式报错**，由调用方决定
    /// 是降级并提示，还是当作缺陷。真正支持的实现（`TcpTransport`、`WireLink`、
    /// 进程内的 `InMemoryTransport`）覆盖它。
    fn presence(&mut self, _request: PresenceUpdateRequest) -> SyncResult<PresenceUpdateResponse> {
        Err(SyncError::Transport {
            message: "本传输未实现 presence 通道（CHG-2026-002；登记为 G-59）".to_string(),
        })
    }
}

/// 投递记录：一次 `push_ops` 里每条 op 的处置（诊断与断言用）。
///
/// 只有 `PartialEq`：`Op` 内含 `serde_json::Value`（属性值），不实现 `Eq`
/// （见 SEMANTIC-ALIGNMENT.md 的 C12）。
#[derive(Clone, Debug, PartialEq)]
pub struct Delivered {
    /// 本次真正送达对端的 op。
    pub delivered: Vec<Op>,
    /// 因断线而**暂存**在传输层、尚未送达的 op（重连后按原顺序补投）。
    pub held: Vec<Op>,
}

/// 内存传输：确定性、可注入故障。
///
/// 它**不做**语义修复、不做去重、不判收敛 —— 那些是 `draftlink_model` 与
/// [`crate::room::ClientRoom`] 的职责。本类型只负责"消息怎么到达"，这样任何语义问题
/// 都能被定位到正确的层。
///
/// # 无后端时也会如实回答"没送到"
///
/// `backend = None` 表示"这条链路还没接到任何房间"。此时 `push_ops` **不报错**，
/// 而是如实回一个空 `accepted` —— 与会话侧的语义一致（"没送到" ≠ "被拒绝"）。
/// 这让"尚未加入房间"这种中间态有了正确的表达：op 留在待确认队列里等重连，
/// 而不是被当成失败。
pub struct InMemoryTransport {
    /// 连接状态。
    connected: bool,
    /// 断线期间暂存的 op（重连后按入队顺序补投）。
    held: Vec<Op>,
    /// 延迟：还剩多少步才允许投递（0 = 立刻）。
    latency_steps: u32,
    /// 延迟：每一步扣减后剩下的待投递 op。
    in_flight: Vec<(u32, Op)>,
    /// 重复投递次数（1 = 不重复）。
    duplicate_delivery: u32,
    /// 到达顺序重排：`None` = 保持调用顺序；`Some(order)` = 按下标顺序重排。
    ///
    /// 语义：`order` 是"调用方传入的第 i 条 op 应该第几个到达"的置换，
    /// **对每一次 `push_ops` 独立生效**（`[1, 0]` 表示每次推送的前两条交换到达顺序）。
    /// 置换未覆盖的 op 按原下标追加 —— 顺序注入不该变成丢包注入，那是两种故障。
    arrival_order: Option<Vec<usize>>,
    /// 已投递 op 的计数（诊断）。
    pub delivered_count: u64,
    /// 因断线被暂存的 op 的计数（诊断）。
    pub held_count: u64,
    /// 对端（`None` = 未接入任何房间）。
    backend: Option<Box<dyn Backend>>,
}

// `Clone` / `Debug` 手写而不是 derive：
// - `Box<dyn Backend>` 既不 `Clone` 也不 `Debug`；
// - 语义上"克隆一条链路"是指**克隆故障注入配置**（断线状态、延迟、置换、暂存），
//   **不是**克隆对端 —— 对端是有状态的服务端，克隆它等于制造两个真相源。
//   所以 `clone()` 刻意丢掉 backend，并把这个取舍写在这里，而不是靠 derive 的巧合。
impl Clone for InMemoryTransport {
    fn clone(&self) -> Self {
        Self {
            connected: self.connected,
            held: self.held.clone(),
            latency_steps: self.latency_steps,
            in_flight: self.in_flight.clone(),
            duplicate_delivery: self.duplicate_delivery,
            arrival_order: self.arrival_order.clone(),
            delivered_count: self.delivered_count,
            held_count: self.held_count,
            backend: None,
        }
    }
}

impl core::fmt::Debug for InMemoryTransport {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("InMemoryTransport")
            .field("connected", &self.connected)
            .field("held", &self.held.len())
            .field("latency_steps", &self.latency_steps)
            .field("in_flight", &self.in_flight.len())
            .field("duplicate_delivery", &self.duplicate_delivery)
            .field("arrival_order", &self.arrival_order)
            .field("delivered_count", &self.delivered_count)
            .field("held_count", &self.held_count)
            .field("has_backend", &self.backend.is_some())
            .finish()
    }
}

impl Default for InMemoryTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryTransport {
    /// 新建（已连接、无故障注入、**未接入任何房间**）。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            connected: true,
            held: Vec::new(),
            latency_steps: 0,
            in_flight: Vec::new(),
            duplicate_delivery: 1,
            arrival_order: None,
            delivered_count: 0,
            held_count: 0,
            backend: None,
        }
    }

    /// 接到一个后端（房间）。
    #[must_use]
    pub fn connected_to(backend: impl Backend + 'static) -> Self {
        Self {
            backend: Some(Box::new(backend)),
            ..Self::new()
        }
    }

    /// 设置连接状态。
    ///
    /// 断开时 `push_ops` **不报错**，而是把 op 放进暂存队列并返回
    /// `PushOpsResponse { accepted: [], repairs: [] }` —— 调用方据此知道
    /// "这条还没被服务端确认"，从而保持它在待确认意图里（乐观意图的基础）。
    ///
    /// 为什么不是返回 `Err(NotConnected)`：调用方（UI）需要区别"被拒绝了"与
    /// "还没送到"。前者要提示用户，后者只需要继续等。用返回值而不是错误表达，
    /// 才不会让上层把"暂时没送到"当成失败。
    pub fn set_connected(&mut self, connected: bool) {
        if connected && !self.connected {
            // 重连：把暂存的 op 立刻放出（按入队顺序，保证因果顺序不乱）。
            let held = std::mem::take(&mut self.held);
            self.in_flight.extend(held.into_iter().map(|op| (0, op)));
        }
        self.connected = connected;
    }

    /// 是否已连接。
    #[must_use]
    pub const fn is_connected(&self) -> bool {
        self.connected
    }

    /// 设置重复投递次数（`n` ⇒ 每条 op 到达 `n` 次；`n = 0` 视为 1）。
    pub fn set_duplicate_delivery(&mut self, times: u32) {
        self.duplicate_delivery = times.max(1);
    }

    /// 设置延迟步数（每条 op 要过 `steps` 次 [`Self::advance`] 才投递）。
    pub const fn set_latency_steps(&mut self, steps: u32) {
        self.latency_steps = steps;
    }

    /// 把一批 op 放回暂存队列（补投失败时用）。
    ///
    /// # 为什么必须有这个方法（这是一个真实数据丢失缺陷的修法）
    ///
    /// [`TransportHub::advance`] 会先把 op 从链路队列里 `advance()` **取走**，
    /// 再投给后端。若那次投递失败（例如房间不匹配），op 已经不在队列里了 ——
    /// 不还回去就是**永久丢失**，而调用点往往只看到"补投了 0 条"。
    ///
    /// 还回 `held` 而不是 `in_flight`：`in_flight` 是"延迟 N 步后投递"的语义，
    /// 还回去会被下一次 `advance` 立刻再投一次；`held` 是"因为链路不可用而暂存"，
    /// 与"投递失败，等下次重试"的语义一致（重连时 `set_connected(true)` 会把
    /// `held` 放回 `in_flight`）。
    pub fn hold_back(&mut self, ops: &[Op]) {
        for op in ops {
            self.held.push(op.clone());
        }
        self.held_count = self
            .held_count
            .saturating_add(u64::try_from(ops.len()).unwrap_or(u64::MAX));
    }

    /// 设置到达顺序置换（见字段说明）。
    pub fn set_arrival_order(&mut self, order: Option<Vec<usize>>) {
        self.arrival_order = order;
    }

    /// 推进一步（递减延迟计数）。返回本步真正投递出去的 op。
    ///
    /// 调用方（回放驱动 / SimClient）在每个"逻辑步"调用一次即可得到确定性时序。
    pub fn advance(&mut self) -> Vec<Op> {
        let mut out = Vec::new();
        let mut still = Vec::new();
        for (remaining, op) in std::mem::take(&mut self.in_flight) {
            if remaining == 0 {
                out.push(op);
            } else {
                still.push((remaining - 1, op));
            }
        }
        self.in_flight = still;
        out
    }

    /// 排空全部延迟中的 op（测试与"重连后立刻合并"用）。
    pub fn flush(&mut self) -> Vec<Op> {
        let mut out = Vec::new();
        while !self.in_flight.is_empty() {
            out.extend(self.advance());
        }
        out
    }

    /// 当前暂存（断线中）的 op 数。
    #[must_use]
    pub fn held_count(&self) -> usize {
        self.held.len()
    }

    /// 当前延迟在途的 op 数。
    #[must_use]
    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    /// 把一批 op 排序成"到达顺序"。
    fn order_of(&self, ops: &[Op]) -> Vec<Op> {
        let Some(order) = &self.arrival_order else {
            return ops.to_vec();
        };
        let mut indexed: Vec<(usize, Op)> = order
            .iter()
            .filter_map(|target| ops.get(*target).map(|op| (*target, op.clone())))
            .collect();
        // 置换未覆盖的 op 按原下标追加，保证**一条都不丢** ——
        // 顺序注入不该变成"丢包注入"，那是两种完全不同的故障。
        let covered: std::collections::BTreeSet<usize> = order.iter().copied().collect();
        for (index, op) in ops.iter().enumerate() {
            if !covered.contains(&index) {
                indexed.push((index, op.clone()));
            }
        }
        indexed.sort_by_key(|(index, _)| *index);
        indexed.into_iter().map(|(_, op)| op).collect()
    }
}

/// 传输层的"回环"目标：由 [`crate::room::ClientRoom`] 实现。
///
/// 把 `SyncService` 的四端口径从传输层里**解耦**出来：传输只负责"消息到达"，
/// 语义在 room 里。这样测试可以单独替换任一侧。
pub trait Backend {
    /// 处理加入房间。
    fn handle_join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse>;

    /// 处理推送。
    fn handle_push(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse>;

    /// 处理拉取。
    fn handle_pull(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse>;

    /// 处理一次 presence 发布并返回**别人**的最新位置（CHG-2026-002）。
    ///
    /// 默认实现**报错**：后端不实现这条通道时，调用方必须看得见
    /// （理由同 [`Transport::presence`] 的注释：把"不支持"与"没有别人的光标"
    /// 混为一谈会让协同看起来正常而光标永远不动）。
    fn handle_presence(
        &mut self,
        _request: PresenceUpdateRequest,
    ) -> SyncResult<PresenceUpdateResponse> {
        Err(SyncError::Backend {
            message: "本后端未实现 presence 通道（CHG-2026-002）".to_string(),
        })
    }

    /// 后端所属的房间 id。
    ///
    /// # 它为什么必须存在（这是一个真实数据丢失缺陷的修法）
    ///
    /// [`TransportHub::advance`] 要把链路里暂存/延迟的 op 补投给后端，因此它得
    /// **构造**一个 `PushOpsRequest`。早先那里把 `room_id` 写成了 `String::new()` ——
    /// 于是后端一看 `"" != "room-1"` 就返回 `RoomMismatch`，而那批 op **已经被
    /// 从链路队列里取走了**，于是补投的 op 在两侧都不存在：链路说"已放出"，
    /// 服务端说"房间不匹配"，**改动就此永久消失**（P0）。
    ///
    /// 症状还很隐蔽：`advance` 返回的是 `SyncResult<usize>`，调用点若只取数量
    /// （`unwrap_or(0)`）就完全看不到那个错误。
    ///
    /// 让后端**自报**房间 id 是唯一不会漂移的做法：调用点无法"填错"，
    /// 也不需要把房间 id 复制一份到 hub 里（那是第二处真相）。
    /// 默认返回 `None` = "本后端没有房间概念"，此时 `advance` 会**报错而不是猜**。
    fn room_id(&self) -> Option<String> {
        None
    }

    /// **这个 actor 是否受身份凭证保护**（CHG-2026-007）。
    ///
    /// # 它为什么在 `Backend` 上，而不是在 `net.rs` 里查表
    ///
    /// 凭证台账是**权威侧的**东西（安装在房间/目录上，默认空），而网络层（`net.rs`）
    /// 不该自己去分辨"哪个后端把凭证放在哪"。让它**自报**这一位，网络层就只做一件事：
    /// **受保护的 actor 必须在这条连接上入过室**（见 `net::serve_connection` 的
    /// `admitted`）。默认实现返回 `false` = 本后端不要求凭证 ⇒ 所有既有后端与判据
    /// 的行为逐字不变（这是"接上凭证不改变既有行为"的落点）。
    ///
    /// # 为什么这一条是安全要害
    ///
    /// 协议里 `push` / `pull` **各自带 `actor`**，客户端**不需要先 join**。
    /// 如果只在 `handle_join` 里检查凭证，那么跳过 join 直接推 op 就能冒充任何 actor ——
    /// 那道门就是"看起来在工作的保护"。
    fn requires_credential(&self, _actor: &str) -> bool {
        false
    }
}

impl<T: Backend> Transport for T {
    fn join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        self.handle_join(request)
    }

    fn push_ops(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        self.handle_push(request)
    }

    fn pull_ops(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        self.handle_pull(request)
    }

    fn presence(&mut self, request: PresenceUpdateRequest) -> SyncResult<PresenceUpdateResponse> {
        self.handle_presence(request)
    }
}

impl Transport for InMemoryTransport {
    fn join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        // 借出 backend 之前先把 `self` 的可变借用结束掉：`join_with(self, backend, ..)`
        // 需要同时可变借 `self` 与 `backend`，而 `self.backend` 是 `self` 的一部分。
        // 用 `take()` 把所有权临时拿出来是最直白的解法（也是唯一的）。
        let mut owned = self.backend.take();
        let result = match owned.as_deref_mut() {
            Some(backend) => self.join_with(backend, request),
            None => self.join_with(&mut NoBackend, request),
        };
        self.backend = owned;
        result
    }

    fn push_ops(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        let mut owned = self.backend.take();
        let result = match owned.as_deref_mut() {
            Some(backend) => self.push_with(backend, request),
            None => self.push_with(&mut NoBackend, request),
        };
        self.backend = owned;
        result
    }

    fn pull_ops(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        let mut owned = self.backend.take();
        let result = match owned.as_deref_mut() {
            Some(backend) => self.pull_with(backend, request),
            None => self.pull_with(&mut NoBackend, request),
        };
        self.backend = owned;
        result
    }

    fn presence(&mut self, request: PresenceUpdateRequest) -> SyncResult<PresenceUpdateResponse> {
        let mut owned = self.backend.take();
        let result = match owned.as_deref_mut() {
            Some(backend) => self.presence_with(backend, request),
            None => self.presence_with(&mut NoBackend, request),
        };
        self.backend = owned;
        result
    }
}

impl InMemoryTransport {
    /// 连接状态下把请求交给一个后端 —— **链路语义的唯一实现**。
    ///
    /// `Transport for InMemoryTransport`（自带后端）与 `FaultyLink`（后端外置）
    /// 都走这里，因此不会出现"两个各自演化的乱序注入"。
    pub fn join_with<B: Backend + ?Sized>(
        &mut self,
        backend: &mut B,
        request: JoinRoomRequest,
    ) -> SyncResult<JoinRoomResponse> {
        if !self.connected {
            // 断线时加入房间当然失败 —— 这是真正的错误，不是"暂存"。
            return Err(SyncError::NotConnected {
                room_id: request.room_id,
            });
        }
        backend.handle_join(request)
    }

    /// 推送：断线暂存 / 延迟入队 / 重复投递 / 乱序重排都在这里。
    pub fn push_with<B: Backend + ?Sized>(
        &mut self,
        backend: &mut B,
        request: PushOpsRequest,
    ) -> SyncResult<PushOpsResponse> {
        let room_id = request.room_id.clone();
        let actor = request.actor.clone();
        if !self.connected {
            // 断线：暂存，**不报错**（"没送到" ≠ "被拒绝"，见 `set_connected`）。
            self.held_count = self
                .held_count
                .saturating_add(u64::try_from(request.ops.len()).unwrap_or(u64::MAX));
            self.held.extend(request.ops.iter().cloned());
            return Ok(PushOpsResponse {
                accepted: Vec::new(),
                refused: Vec::new(),
                repairs: Vec::new(),
            });
        }

        let ordered = self.order_of(&request.ops);
        // 延迟：先入在途队列，本步不投递。
        if self.latency_steps > 0 {
            let steps = self.latency_steps;
            self.in_flight
                .extend(ordered.into_iter().map(|op| (steps, op)));
            return Ok(PushOpsResponse {
                accepted: Vec::new(),
                refused: Vec::new(),
                repairs: Vec::new(),
            });
        }

        // 重复投递：按注入次数把 op 排成 `n` 份（**同一 opId**，用于验证幂等）。
        let mut batch = Vec::new();
        for op in ordered {
            for _ in 0..self.duplicate_delivery {
                batch.push(op.clone());
            }
        }
        self.delivered_count = self
            .delivered_count
            .saturating_add(u64::try_from(batch.len()).unwrap_or(u64::MAX));

        backend.handle_push(PushOpsRequest {
            room_id,
            actor,
            ops: batch,
        })
    }

    /// 拉取：断线报错（拉取没有"暂存"的语义 —— 客户端可以直接重试）。
    pub fn pull_with<B: Backend + ?Sized>(
        &mut self,
        backend: &mut B,
        request: PullOpsRequest,
    ) -> SyncResult<PullOpsResponse> {
        if !self.connected {
            return Err(SyncError::NotConnected {
                room_id: request.room_id,
            });
        }
        backend.handle_pull(request)
    }

    /// Presence：断线**报错**，而不是"暂存起来等重连"。
    ///
    /// # 为什么这里与 `push_with` 的处置相反（这是刻意的）
    ///
    /// `push_ops` 断线要暂存：那是**用户的改动**，丢了就是丢剪辑（P0）。
    /// presence 断线必须直接丢弃：那是一个**已经过时的光标位置**，
    /// 排队等重连只会让对端在重连瞬间看到一串越来越旧的光标
    /// （"追着光标跑"）—— 与客户端预算"合并而非排队"是同一个理由。
    /// 而且重连后客户端本来就会按预算发新位置，旧的根本不需要补。
    ///
    /// 报错（而不是返回空响应）是为了让调用方能如实告诉用户"光标没在共享"，
    /// 而不是让界面看起来一切正常。
    pub fn presence_with<B: Backend + ?Sized>(
        &mut self,
        backend: &mut B,
        request: PresenceUpdateRequest,
    ) -> SyncResult<PresenceUpdateResponse> {
        if !self.connected {
            return Err(SyncError::NotConnected {
                room_id: request.room_id,
            });
        }
        backend.handle_presence(request)
    }
}

/// "没有对端"的占位后端：**只用来让签名统一**，不会真的处理请求
/// （`InMemoryTransport` 在 `backend = None` 时本来就该如实回答"没送到"）。
#[derive(Clone, Copy, Debug)]
struct NoBackend;

impl Backend for NoBackend {
    fn handle_join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        // 未接入房间：如实报错，而不是假装成功并给一个空快照 ——
        // 空快照会被客户端当成"世界是空的"，那比报错危险得多。
        Err(SyncError::NotConnected {
            room_id: request.room_id,
        })
    }

    fn handle_push(&mut self, _request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        // 已连接但没有对端：如实回"没送到"（op 留在待确认队列里等重连）。
        Ok(PushOpsResponse {
            accepted: Vec::new(),
            refused: Vec::new(),
            repairs: Vec::new(),
        })
    }

    fn handle_pull(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        Err(SyncError::NotConnected {
            room_id: request.room_id,
        })
    }
}

/// 把 [`InMemoryTransport`] 的故障注入与一个 [`Backend`] 组合起来，得到
/// "会坏的网络 + 真的服务端"。
///
/// # 实现方式：**委托**，不是复制
///
/// 链路语义（何时暂存、何时延迟、按什么顺序投递、投几次）**只有一份实现**，
/// 就在 [`InMemoryTransport::push_with`] 里；本类型只做一件事：把 `backend`
/// 递进去，并把诊断计数同步出来。
///
/// 早先这里把那套语义**抄了一遍**。抄写在那时看着无害，但它意味着"乱序注入"
/// 有两个需要同步维护的实现 —— 而两者一旦漂移，"门禁测过的"就不再是"产品跑的"。
/// 这是同一个"两处真相"问题在测试基建里的形态，所以改成委托。
#[derive(Debug)]
pub struct FaultyLink<B: Backend> {
    /// 故障注入器（不内嵌 backend：每次调用时把 `backend` 借进去）。
    pub transport: InMemoryTransport,
    /// 对端。
    pub backend: B,
    /// 已投递 op 的计数（诊断）。
    pub delivered_count: u64,
    /// 因断线被暂存的 op 的计数（诊断）。
    pub held_count: u64,
}

impl<B: Backend> FaultyLink<B> {
    /// 新建。
    #[must_use]
    pub fn new(backend: B) -> Self {
        Self {
            transport: InMemoryTransport::new(),
            backend,
            delivered_count: 0,
            held_count: 0,
        }
    }

    /// **临时取出后端**，交给一段代码使用，再原样放回。
    ///
    /// # 它为什么存在
    ///
    /// `InMemoryTransport::connected_to(backend)` 按**值**收下一个后端（`Box<dyn Backend>`），
    /// 因此"共享同一个房间"只能靠**克隆**——而克隆出来的房间是**各自独立的**服务端！
    /// 三端各自往自己的副本推送，谁也不会看到别人 —— 症状是"三端永不收敛"，
    /// 但每一端的单机行为都是对的，非常容易误判成收敛缺陷。
    ///
    /// 正确形态与 [`TransportHub`] 一致：**房间只有一份**，链路的故障注入器与
    /// 后端**在调用点临时结合**。本方法把那个结合动作做成一个安全的收口，
    /// 供 `WireLink` 之类的装饰器使用，避免每个调用点自己 `take`/放回时漏掉一条路径。
    ///
    /// # 为什么不做成 `Transport` 实现的内部细节
    ///
    /// 因为"谁拥有后端"是**生命周期问题**，不是传输语义问题。
    /// 把它藏进某个实现里会让"三端共享一个房间"这件事在类型上不可见 ——
    /// 而那正是本方法要让它显形的东西。
    pub fn with_backend<R>(&mut self, action: impl FnOnce(&mut B) -> R) -> R {
        action(&mut self.backend)
    }
}

impl<B: Backend> Transport for FaultyLink<B> {
    fn join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        self.transport.join_with(&mut self.backend, request)
    }

    fn push_ops(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        let response = self.transport.push_with(&mut self.backend, request)?;
        // 诊断计数从链路同步过来（**真实来源只有一处**）。
        self.delivered_count = self.transport.delivered_count;
        self.held_count = self.transport.held_count;
        Ok(response)
    }

    fn pull_ops(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        self.transport.pull_with(&mut self.backend, request)
    }
}

/// 一个"按房间分表"的内存传输注册处：让多客户端共享一个后端。
///
/// 用法（L5 三客户端长跑 / L3 驱动）：
///
/// ```text
/// let mut hub = TransportHub::new(room);
/// hub.set_connected("alice", false);              // alice 断网
/// hub.set_arrival_order("bob", Some(vec![1, 0])); // bob 收到的顺序被打乱
/// ```
///
/// 它只做**链路**（每端独立故障），语义仍然全在 [`Backend`] 里。
///
/// # 为什么每条链路是 [`FaultyLink`] 而不是裸的 `InMemoryTransport`
///
/// 因为故障注入必须与"谁来消费投递出来的 op"绑在一起才有意义。把两者分开成
/// "链路表 + 一个共享 backend"，就意味着 `advance` 得自己拼一次 `handle_push` ——
/// 那是**第二份投递语义**，而它会与 `FaultyLink` 的实现悄悄漂移。
/// 现在每条链路自带 backend 借用能力，`advance` 只是"取出就绪的 op 交给链路自己投"。
#[derive(Debug)]
pub struct TransportHub<B: Backend> {
    /// 共享后端（世界真相）。
    pub backend: B,
    /// 每个 actor 的独立链路。
    pub links: BTreeMap<String, InMemoryTransport>,
}

impl<B: Backend> TransportHub<B> {
    /// 新建（还没有任何链路；客户端首次取用时自动建立）。
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            links: BTreeMap::new(),
        }
    }

    /// 取（或建立）某 actor 的链路。
    pub fn link_mut(&mut self, actor: &str) -> &mut InMemoryTransport {
        self.links.entry(actor.to_string()).or_default()
    }

    /// 设置某 actor 的连接状态。
    pub fn set_connected(&mut self, actor: &str, connected: bool) {
        self.link_mut(actor).set_connected(connected);
    }

    /// 设置某 actor 的到达顺序置换。
    pub fn set_arrival_order(&mut self, actor: &str, order: Option<Vec<usize>>) {
        self.link_mut(actor).set_arrival_order(order);
    }

    /// 设置某 actor 的重复投递次数。
    pub fn set_duplicate_delivery(&mut self, actor: &str, times: u32) {
        self.link_mut(actor).set_duplicate_delivery(times);
    }

    /// 设置某 actor 的延迟步数。
    pub fn set_latency_steps(&mut self, actor: &str, steps: u32) {
        self.link_mut(actor).set_latency_steps(steps);
    }

    /// 推进某 actor 的链路一步，并把投递出来的 op 交给共享后端。
    ///
    /// 返回本步后端接受/幂等的 op 数（诊断用）。
    pub fn advance(&mut self, actor: &str) -> SyncResult<usize> {
        // 房间 id 必须**由后端自报**：写死空串会让后端判 `RoomMismatch`，
        // 而那批 op 已经从链路队列里取走 ⇒ 两侧都不存在 ⇒ 永久丢失（P0）。
        // 详见 [`Backend::room_id`]。
        let room_id = self.backend.room_id().ok_or_else(|| SyncError::Backend {
            message: format!(
                "TransportHub::advance 无法补投：后端未声明房间 id（actor = {actor}）。\
                 不猜房间 id —— 填错会让补投的 op 被判 RoomMismatch 而永久丢失"
            ),
        })?;

        let mut owned = self.links.remove(actor);
        let mut link = owned.take().unwrap_or_default();
        let ready = if link.in_flight_count() > 0 || link.held_count() > 0 {
            link.advance()
        } else {
            Vec::new()
        };
        let result = if ready.is_empty() {
            Ok(0)
        } else {
            // 补投失败时把 op **放回队列**：它们已经离开了链路的队列，
            // 丢掉就等于静默丢失用户剪辑（P0）。放回之后调用方可以重试。
            match link.push_with(
                &mut self.backend,
                PushOpsRequest {
                    room_id,
                    actor: actor.to_string(),
                    ops: ready.clone(),
                },
            ) {
                Ok(response) => Ok(response.accepted.len()),
                Err(e) => {
                    link.hold_back(&ready);
                    Err(e)
                }
            }
        };
        self.links.insert(actor.to_string(), link);
        result
    }

    /// 排空某 actor 的延迟队列并投递（重连后立刻合并用）。
    pub fn flush(&mut self, actor: &str) -> SyncResult<usize> {
        let mut total = 0usize;
        for _ in 0..64 {
            let before = self.link_mut(actor).in_flight_count();
            let n = self.advance(actor)?;
            let after = self.link_mut(actor).in_flight_count();
            total = total.saturating_add(n);
            if n == 0 && after == before {
                break;
            }
        }
        Ok(total)
    }
}
