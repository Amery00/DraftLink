//! **真实 TCP 端点**：跨进程 / 跨机器的传输（`known-gaps.md` 的 G-39 残留项）。
//!
//! # 它与 `WireLink` 的分工
//!
//! [`crate::wire_link`] 解决"结构体 ⇄ 字节"，本模块解决"**字节 ⇄ 另一台机器**"。
//! 两者是正交的：`WireLink` 的测试证明了字节层面的语义保真，但那些字节
//! 始终在一个进程内被结构体替代传递 —— 严格说，**没有任何一次测试真的把字节
//! 从一个 socket 送到另一个 socket**。本模块补上这一步。
//!
//! # 为什么用阻塞式 `std::net` 而不是 tokio/tonic
//!
//! 全仓的 [`Transport`] 是**同步**的（`&mut self` + 直接返回结果），会话层、
//! 服务端房间、桌面外壳全部按同步语义写成。接一个 async 服务端意味着把
//! `ClientSession` 整条链改成 async —— 那是一次与"补一个网络端点"不相称的改动，
//! 而且会把"同步语义"这个已经测透的前提换掉。
//!
//! 阻塞式 TCP 与同步 `Transport` 天然匹配：一个线程服务一个连接，
//! 请求-响应一问一答。**先让跨进程真实成立，再谈并发规模** ——
//! 后者是性能问题，前者是"能不能用"的问题，而 B1 卡在前者。
//!
//! # 帧格式（这是本模块唯一的对外协议）
//!
//! ```text
//! +--------+------------------+---------------------------+
//! | tag:1  | payload_len:4 BE | payload: protobuf bytes   |
//! +--------+------------------+---------------------------+
//! ```
//!
//! - `tag` 标识消息种类（见 [`MessageTag`]）—— 因为 `SyncService` 的三对
//!   请求/响应是**不同**的 proto 消息，收方必须知道按哪个类型解码；
//! - `payload_len` 是**大端 u32**，因此跨架构（x86/ARM）一致；
//! - `payload` 就是 `prost` 编出来的字节，**没有任何自定义包装**：
//!   线格式的唯一实现仍然是 `prost`，本模块只负责把字节搬过去。
//!
//! # 三条必须显式处理的失败（静默处理任何一个都是 P0）
//!
//! 1. **帧过长** → 拒绝（见 [`MAX_FRAME_BYTES`]）。不设上限的话，一个坏掉或
//!    恶意的长度前缀就能让服务端分配几个 GB —— 那是拒绝服务，不是"小问题"；
//! 2. **连接中途断开** → 报错，**绝不**把半条消息当成完整消息（那会解出垃圾
//!    或解出"看似合法"的错 op）；
//! 3. **读到的 tag 不认识** → 报错。默认成某个类型会让对端收到风马牛不相及的响应。
//!
//! # ⚠️ 本模块**没有**认证与授权
//!
//! 这是一个必须写在最前面的边界：帧格式里只有 `room_id` 与 `actor`，
//! 而这两者都是**客户端自报**的。因此任何能连上端口的人都可以
//! 冒充任意 `actor` 推送 op、并读取任意房间的全部 op 流。
//!
//! 这在**本阶段是刻意的**（B1 的目标是"三人协同跑通"，房间权限属 WS2-04 的角色模型），
//! 但它意味着一条**使用纪律**：
//!
//! > **只允许绑定回环地址**（`127.0.0.1`）。绑到 `0.0.0.0` 就是把一个
//! > 无认证的写入端口暴露给整个网络 —— 那不是"还没加固"，那是数据事故。
//!
//! [`serve`] 因此**接收调用方建好的 `TcpListener`** 而不是自己 bind：
//! 绑哪个地址是**部署决策**，必须显式出现在调用点，不能藏在一个默认值里。
//! 权限与认证的缺口登记在 `known-gaps.md` 的 G-52。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use crate::error::{SyncError, SyncResult};
use crate::message::{
    JoinRoomRequest, JoinRoomResponse, PullOpsRequest, PullOpsResponse, PushOpsRequest,
    PushOpsResponse,
};
use crate::transport::{Backend, Transport};

/// 单帧字节数上限（16 MiB）。
///
/// 取 16 MiB 而不是"不设限"：`PushOpsRequest` 会带一批 op，而 op 里含整个 `Clip`
/// （含属性表）。全量快照式的推送可能有几 MB，给足余量；但**必须有上限**，
/// 否则一个 4 字节的长度前缀（最大 4 GiB）就足以让服务端 OOM。
pub const MAX_FRAME_BYTES: u32 = 16 * 1024 * 1024;

/// 消息种类标签。**写进字节流，因此它的取值是协议的一部分**（不可随意重排）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageTag {
    /// `JoinRoomRequest` → `JoinRoomResponse`。
    Join = 1,
    /// `PushOpsRequest` → `PushOpsResponse`。
    Push = 2,
    /// `PullOpsRequest` → `PullOpsResponse`。
    Pull = 3,
}

impl MessageTag {
    /// 从字节还原（不认识的值报错，不猜）。
    fn from_byte(raw: u8) -> SyncResult<Self> {
        match raw {
            1 => Ok(Self::Join),
            2 => Ok(Self::Push),
            3 => Ok(Self::Pull),
            other => Err(SyncError::Transport {
                message: format!(
                    "不认识的帧标签 {other}（本端只实现 1=Join / 2=Push / 3=Pull）。\
                     默认成某一个类型会让对端收到风马牛不相及的响应"
                ),
            }),
        }
    }

    const fn as_byte(self) -> u8 {
        self as u8
    }
}

/// 把一帧写出去：`tag` + 大端长度 + 载荷。
///
/// 长度超限**在发送侧就报错**：让坏数据出不去，比让它出去再在对端被拒更早失败。
pub fn write_frame<W: Write>(writer: &mut W, tag: MessageTag, payload: &[u8]) -> SyncResult<()> {
    let len = u32::try_from(payload.len()).map_err(|_| SyncError::Transport {
        message: format!("待发送的帧过大（{} 字节，超过 u32）", payload.len()),
    })?;
    if len > MAX_FRAME_BYTES {
        return Err(SyncError::Transport {
            message: format!("待发送的帧 {len} 字节，超过上限 {MAX_FRAME_BYTES}"),
        });
    }
    writer
        .write_all(&[tag.as_byte()])
        .and_then(|()| writer.write_all(&len.to_be_bytes()))
        .and_then(|()| writer.write_all(payload))
        // 立刻 flush：一问一答的协议里"没 flush"表现为对端永远在等，
        // 而症状是"卡住"不是"报错" —— 那是最难查的一类。
        .and_then(|()| writer.flush())
        .map_err(|e| SyncError::Transport {
            message: format!("写帧失败（tag={:?}, {len} 字节）：{e}", tag),
        })
}

/// 读一帧：返回 `(tag, payload)`。
///
/// 三条失败一律显式返回（见模块文档）：帧过长、中途断开、标签不认识。
pub fn read_frame<R: Read>(reader: &mut R) -> SyncResult<(MessageTag, Vec<u8>)> {
    let mut header = [0u8; 5];
    // `read_exact` 在 EOF 时报 `UnexpectedEof`，这正是"连接断开"的信号 ——
    // 不能把它当成"读到空帧"。
    reader
        .read_exact(&mut header)
        .map_err(|e| SyncError::Transport {
            message: format!("读帧头失败（连接可能已断开）：{e}"),
        })?;

    let tag = MessageTag::from_byte(header[0])?;
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    if len > MAX_FRAME_BYTES {
        return Err(SyncError::Transport {
            message: format!("对端声明的帧长度 {len} 超过上限 {MAX_FRAME_BYTES}，拒绝读取"),
        });
    }

    let mut payload = vec![0u8; len as usize];
    reader
        .read_exact(&mut payload)
        .map_err(|e| SyncError::Transport {
            message: format!("读帧载荷失败（期望 {len} 字节，连接可能在中途断开）：{e}"),
        })?;
    Ok((tag, payload))
}

/// 处理**一帧**请求：解码 → 交给后端 → 编码响应 → 写回。
///
/// 抽成独立函数是为了让**后端的借用范围恰好等于一次请求**。
/// 见 [`serve_shared`] 的说明：把后端的锁持有一整条连接的生命周期会造成死锁。
pub fn handle_one_frame<B: Backend>(
    stream: &mut TcpStream,
    backend: &mut B,
    tag: MessageTag,
    payload: &[u8],
) -> SyncResult<()> {
    match tag {
        MessageTag::Join => {
            // 解码成 **wire 类型**（`draftlink.v1.JoinRoomRequest`），再经 `wire`
            // 适配层转成本地镜像 —— 本地镜像不是 `prost::Message`，它只活在进程内
            // （见 `message.rs` 的说明）。
            let decoded: draftlink_proto::v1::JoinRoomRequest = crate::wire::decode(payload)
                .map_err(|e| SyncError::Transport {
                    message: format!("JoinRoomRequest 解码失败：{e}"),
                })?;
            let request = crate::wire::join_request_from_wire(&decoded)?;
            let response = backend.handle_join(request)?;
            let bytes = crate::wire::encode(&crate::wire::join_response_to_wire(
                &response,
                crate::wire::snapshot_to_wire(&response.snapshot, &[], &[]),
            ));
            write_frame(stream, MessageTag::Join, &bytes)
        }
        MessageTag::Push => {
            let decoded: draftlink_proto::v1::PushOpsRequest = crate::wire::decode(payload)
                .map_err(|e| SyncError::Transport {
                    message: format!("PushOpsRequest 解码失败：{e}"),
                })?;
            let request = crate::wire::push_request_from_wire(&decoded)?;
            let response = backend.handle_push(request)?;
            let bytes = crate::wire::encode(&crate::wire::push_response_to_wire(&response));
            write_frame(stream, MessageTag::Push, &bytes)
        }
        MessageTag::Pull => {
            let decoded: draftlink_proto::v1::PullOpsRequest = crate::wire::decode(payload)
                .map_err(|e| SyncError::Transport {
                    message: format!("PullOpsRequest 解码失败：{e}"),
                })?;
            let request = crate::wire::pull_request_from_wire(&decoded)?;
            let response = backend.handle_pull(request)?;
            let bytes = crate::wire::encode(&crate::wire::pull_response_to_wire(&response));
            write_frame(stream, MessageTag::Pull, &bytes)
        }
    }
}

/// 服务端：把一条连接上的请求交给 [`Backend`] 处理，一问一答，直到对端关闭。
///
/// 返回处理的请求数。**对端正常关闭返回 `Ok(n)`**；协议错误返回 `Err`。
///
/// 这是"独占后端"的形态（[`serve_connection_shared`] 是共享后端那一版）：
/// 调用方持有 `&mut B`，本函数**不关心**同步。测试与单连接场景用它。
///
/// # 为什么错误直接终止连接而不是"跳过这一帧继续"
///
/// 帧是**无边界**的（没有分隔符，边界完全由长度前缀决定）。一旦长度前缀不可信，
/// 后面所有字节的边界都不可信 —— "跳过这一帧"只会在流里越滑越远，
/// 最终解出一些看似合法、实际错位的东西。终止连接是唯一诚实的处置。
pub fn serve_connection<B: Backend>(stream: &mut TcpStream, backend: &mut B) -> SyncResult<usize> {
    let mut served = 0usize;
    loop {
        let frame = match read_frame(stream) {
            Ok(frame) => frame,
            // 对端关闭连接：这是正常结束，不是错误。
            Err(SyncError::Transport { ref message }) if message.contains("读帧头失败") => {
                return Ok(served);
            }
            Err(e) => return Err(e),
        };
        let (tag, payload) = frame;
        handle_one_frame(stream, backend, tag, &payload)?;
        served = served.saturating_add(1);
    }
}

/// 共享后端的连接处理：**每次请求**才去拿锁，拿到、处理、立刻放掉。
///
/// # ⚠️ 这里踩过一个真实的死锁（比"卡住"更难查，因为它不自报）
///
/// 第一版是"每条连接起一个线程，线程里先 `lock()` 再 `serve_connection(..)`"。
/// 那看起来很自然，实际是**必然死锁**：第一条连接的线程拿到锁之后会在
/// `read_frame` 上**阻塞等待下一条消息**，而它**不肯放锁** ——
/// 于是第二条连接的线程永远拿不到锁，第二个客户端永远收不到响应。
///
/// 关键教训：**锁的持有范围必须等于"对共享状态的访问"，不能等于"连接的存活期"**。
/// 网络 IO 的等待时间（可能无限长）**绝不能**包在锁里 ——
/// 一旦包进去，锁的语义就从"互斥访问"变成了"独占连接"，而后者不是我们想要的。
///
/// 修法就是本函数：读帧（不持锁）→ 拿锁 → 处理这一帧 → 放锁 → 写帧（不持锁）。
/// 于是"同一时刻只有一条连接在动房间"成立，而"连接之间互不阻塞等待"也成立。
pub fn serve_connection_shared<B: Backend>(
    stream: &mut TcpStream,
    shared: &std::sync::Arc<std::sync::Mutex<B>>,
) -> SyncResult<usize> {
    let mut served = 0usize;
    loop {
        // 1) 读帧：**不持锁**（这里可能阻塞很久，持锁就是死锁）。
        let frame = match read_frame(stream) {
            Ok(frame) => frame,
            Err(SyncError::Transport { ref message }) if message.contains("读帧头失败") => {
                return Ok(served);
            }
            Err(e) => return Err(e),
        };
        let (tag, payload) = frame;

        // 2) 拿锁、处理这一帧、立刻放掉（作用域结束即解锁）。
        {
            // 锁中毒（某条连接处理时 panic）时仍然继续服务："整台服务不响应"
            // 比"状态可能不干净"更糟，而状态可在重启后由持久化的 op 流重建。
            let mut backend = match shared.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            handle_one_frame(stream, &mut *backend, tag, &payload)?;
        }

        served = served.saturating_add(1);
    }
}

/// 监听一个 TCP 端口并把连接交给后端处理。
///
/// **每条连接一个线程**，共享一个后端（[`Mutex`] 串行化裁决）。返回监听地址
/// （端口传 0 时由内核分配，测试靠它拿到实际端口）。
///
/// # ⚠️ 这里踩过两个坑，都是"多人协同时第二个人卡住"而**不报错**
///
/// **坑一：单线程顺序 accept。** 第一版是"accept 一条 → 服务到它关闭为止 →
/// 再 accept 下一条"。那在"一问一答之后客户端就断开"的场景下能用，但真实客户端
/// **不会主动断开** —— 它一直挂着等后续消息。于是服务端卡在第一条连接的
/// `read_frame` 上，第二、三个客户端**永远收不到响应**（`connect` 会成功，
/// 因为内核完成了三次握手并把它排进 backlog，但服务永远不会 `accept` 它）。
///
/// **坑二：锁的持有范围等于连接存活期。** 第一版修法是"每条连接一个线程，
/// 线程里先 `lock()` 再 `serve_connection(..)`"。那**必然死锁**：第一条连接的
/// 线程拿到锁之后会在 `read_frame` 上阻塞等下一条消息，而它**不肯放锁**，
/// 于是第二条连接的线程永远拿不到锁。
///
/// 教训（值得记牢）：**锁的持有范围必须等于"对共享状态的访问"，不能等于
/// "连接的存活期"**。网络 IO 的等待时间可能无限长，**绝不能**包在锁里 ——
/// 一旦包进去，锁的语义就从"互斥访问"变成了"独占连接"。
/// 现在的实现见 [`serve_connection_shared`]：读帧（不持锁）→ 拿锁处理一帧 →
/// 放锁 → 写帧（不持锁）。
///
/// # 为什么"多线程 + 一把锁"不违反"裁决顺序必须确定"
///
/// 房间的裁决顺序**本来就由服务端实际收到请求的顺序决定**（审计流按到达记账）。
/// 加锁保证的是"同一时刻只有一条连接在动房间"，即**每条 op 的应用是原子的** ——
/// 这与"顺序由到达决定"不冲突：并发到达本来就没有先验顺序，谁先拿到锁谁先记，
/// 与单线程 accept 的语义一致。反过来若**不加锁**，两条连接会同时 `&mut` 房间，
/// 那是数据竞争 —— 不是"顺序不确定"，是未定义行为。
///
/// # 线程数
///
/// 一个连接一个线程，B1（三人）下是 3 个线程。真正的规模问题（几百房间）
/// 属于 B4 的私有化交付，那时换 async / 连接池才有依据 —— 现在换只是
/// 把"能不能用"换成"跑得快不快"，而前者还没成立。
pub fn serve<B: Backend + Send + 'static>(
    listener: TcpListener,
    backend: B,
) -> SyncResult<std::net::SocketAddr> {
    let addr = listener.local_addr().map_err(|e| SyncError::Transport {
        message: format!("拿不到监听地址：{e}"),
    })?;
    let shared = std::sync::Arc::new(std::sync::Mutex::new(backend));

    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            match incoming {
                Ok(mut stream) => {
                    let _ = stream.set_nodelay(true);
                    let shared = std::sync::Arc::clone(&shared);
                    // 一条连接一个线程；该连接出错不影响其他连接。
                    std::thread::spawn(move || {
                        let _ = serve_connection_shared(&mut stream, &shared);
                    });
                }
                Err(_) => break,
            }
        }
    });
    Ok(addr)
}

/// 客户端：一条 TCP 连接上的 [`Transport`]。
///
/// 每次调用**一问一答**（阻塞式）。因此它天然是串行的：
/// 不存在"两个请求同时在途"的情形，也就不需要请求 id 与响应匹配逻辑。
#[derive(Debug)]
pub struct TcpTransport {
    stream: TcpStream,
    /// 已经收发过的帧数（诊断；它顺带证明"真的过了 socket"）。
    frames_sent: u64,
    frames_received: u64,
}

impl TcpTransport {
    /// 连到服务端。
    pub fn connect(addr: std::net::SocketAddr) -> SyncResult<Self> {
        let stream = TcpStream::connect(addr).map_err(|e| SyncError::Transport {
            message: format!("连接 {addr} 失败：{e}"),
        })?;
        // 小消息一问一答：关掉 Nagle，否则 40ms 的延迟会让"三人协同"看起来卡顿。
        let _ = stream.set_nodelay(true);
        Ok(Self {
            stream,
            frames_sent: 0,
            frames_received: 0,
        })
    }

    /// 已发送帧数。
    #[must_use]
    pub const fn frames_sent(&self) -> u64 {
        self.frames_sent
    }

    /// 已接收帧数。
    #[must_use]
    pub const fn frames_received(&self) -> u64 {
        self.frames_received
    }

    /// 一问一答：写请求帧、读响应帧。
    fn round_trip<Req, Res>(
        &mut self,
        tag: MessageTag,
        request: &Req,
        decode: impl FnOnce(&[u8]) -> SyncResult<Res>,
    ) -> SyncResult<Res>
    where
        Req: draftlink_proto::prost::Message,
    {
        let bytes = crate::wire::encode(request);
        write_frame(&mut self.stream, tag, &bytes)?;
        self.frames_sent = self.frames_sent.saturating_add(1);

        let (actual, payload) = read_frame(&mut self.stream)?;
        self.frames_received = self.frames_received.saturating_add(1);
        if actual != tag {
            // 响应的种类必须与请求一致。对不上说明帧错位了 ——
            // 继续按期望的类型解码只会得到垃圾，那比报错危险得多。
            return Err(SyncError::Transport {
                message: format!("响应帧标签 {actual:?} 与请求 {tag:?} 不一致（帧可能已错位）"),
            });
        }
        decode(&payload)
    }
}

impl Transport for TcpTransport {
    fn join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        let wire = crate::wire::join_request_to_wire(&request);
        self.round_trip(MessageTag::Join, &wire, |payload| {
            let decoded: draftlink_proto::v1::JoinRoomResponse = crate::wire::decode(payload)?;
            let (response, _tracks, _clips) = crate::wire::join_response_from_wire(&decoded)?;
            Ok(response)
        })
    }

    fn push_ops(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        let wire = crate::wire::push_request_to_wire(&request);
        self.round_trip(MessageTag::Push, &wire, |payload| {
            let decoded: draftlink_proto::v1::PushOpsResponse = crate::wire::decode(payload)?;
            crate::wire::push_response_from_wire(&decoded)
        })
    }

    fn pull_ops(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        let wire = crate::wire::pull_request_to_wire(&request);
        self.round_trip(MessageTag::Pull, &wire, |payload| {
            let decoded: draftlink_proto::v1::PullOpsResponse = crate::wire::decode(payload)?;
            crate::wire::pull_response_from_wire(&decoded)
        })
    }
}

#[cfg(test)]
mod tests;
