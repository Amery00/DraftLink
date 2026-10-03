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
//! # 四条必须显式处理的失败（静默处理任何一个都是 P0）
//!
//! 1. **帧过长** → 拒绝（见 [`MAX_FRAME_BYTES`]）。不设上限的话，一个坏掉或
//!    恶意的长度前缀就能让服务端分配几个 GB —— 那是拒绝服务，不是"小问题"；
//! 2. **连接中途断开** → 报错，**绝不**把半条消息当成完整消息（那会解出垃圾
//!    或解出"看似合法"的错 op）；
//! 3. **读到的 tag 不认识** → 报错。默认成某个类型会让对端收到风马牛不相及的响应；
//! 4. **对端不回答** → 在**有时限的那段等待**上报错（见下节）。不设时限的表现是
//!    "永久挂住"：在测试里只能被外层超时杀掉（症状是"卡住"而不是"失败"，
//!    诊断信息极差），在用户那里是"程序死了"。两者都比一条明确的错误贵得多。
//!
//! # 超时：只在「对端欠我们一个应答」的那段等待上设限
//!
//! 协议是**严格一问一答**的：一帧请求、一帧响应。因此"等"分两种，**必须分开**：
//!
//! - **欠一个应答（设时限）**：客户端刚把请求帧写出去，对端就欠它一帧响应。
//!   这段等待里对端不说话只有两种解释 —— 它死了，或者它坏了。两者都该报错。
//!   服务端**写**回响应时同理：写只在"有帧要送出去"时发生，写不动就是卡住。
//! - **合法空闲（不设时限）**：服务端等"下一个请求"。一个没在编辑的用户可以几分钟
//!   不发一帧，一个只看不动的观众可能一直不发。**空闲不是错误**。
//!
//! 本模块的处置因此是**分位置**的，不是"给整条连接设一个时限"：
//!
//! | 位置 | 设时限吗 | 为什么 |
//! |---|---|---|
//! | 客户端读响应（[`TcpTransport`]） | **设**（[`DEFAULT_RESPONSE_TIMEOUT`]，可调） | 对端明确欠一个应答 |
//! | 客户端写请求 | **设**（同一个值） | 有帧要送出去，写不动就是卡住 |
//! | 服务端写响应（[`handle_one_frame`]） | **设**（[`SERVER_WRITE_TIMEOUT`]） | 同上：写只发生在有帧要送时 |
//! | 服务端读"下一个请求" | **绝不设** | 空闲合法；设了就会把健康用户踢掉 |
//!
//! ⚠️ **天真修法（对这整条连接一律 `set_read_timeout`）是错的**：它会把服务端
//! "等下一个请求"那段合法空闲判成超时，于是"用户去倒了杯水回来"变成连接被掐断 ——
//! 那是**把一种正常状态变成了错误**，比原来的"卡住"更难查，因为它会持续产生噪声。
//!
//! ## 时限是**每次系统调用**的，不是一个整帧的截止时间
//!
//! `set_read_timeout` / `set_write_timeout` 落到 `SO_RCVTIMEO` / `SO_SNDTIMEO`，
//! 它约束的是**每一次** `read`/`write`。**本机制挡不住的**（诚实边界）：
//!
//! - 对端**一个字节一个字节地喂**：每一字节都在时限内到达，于是一帧可以无限久
//!   （slowloris）。要挡住它必须给"整帧"算一个**绝对截止时间**，那是下一步；
//! - **半开连接**：对端掉电时我方的**读**会一直等到时限（这正是本机制要的），
//!   而**写**可能要等内核把重传耗尽，只有真正写出字节、或设了写时限才会发现；
//! - **没有 TLS**：这里只有字节，没有认证/加密（见下节），超时不改变这一点；
//! - **超时之后这条连接不可再用**：超时可能落在**帧的中途**（读到一半的帧头/载荷，
//!   或写出去一半的帧），而帧是**无边界**的 ⇒ 再用它就是把错位字节当成新帧的开头。
//!   [`TcpTransport`] 因此把超时过的连接标记为**已放弃**，后续请求立刻返回可见错误，
//!   **不**静默重试 —— "看似合法的错东西"正是本模块从第一行起就在防的形态。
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
use std::time::Duration;

use crate::error::{SyncError, SyncResult};
use crate::message::{
    JoinRoomRequest, JoinRoomResponse, PresenceUpdateRequest, PresenceUpdateResponse,
    PullOpsRequest, PullOpsResponse, PushOpsRequest, PushOpsResponse,
};
use crate::transport::{Backend, Transport};

/// 单帧字节数上限（16 MiB）。
///
/// 取 16 MiB 而不是"不设限"：`PushOpsRequest` 会带一批 op，而 op 里含整个 `Clip`
/// （含属性表）。全量快照式的推送可能有几 MB，给足余量；但**必须有上限**，
/// 否则一个 4 字节的长度前缀（最大 4 GiB）就足以让服务端 OOM。
pub const MAX_FRAME_BYTES: u32 = 16 * 1024 * 1024;

/// 客户端等待**一次应答**的默认时限（30 秒）。
///
/// # 为什么是 30 秒
///
/// - **远大于一次正常往返**：本模块的传输是回环（见模块文档的绑定纪律），
///   一帧即使顶到 [`MAX_FRAME_BYTES`] 也是毫秒级；30 秒是三个数量级的余量，
///   所以"慢但健康的服务端"不会被误杀；
/// - **又远小于"人以为程序死了"的耐心**：真正的失联应当在几十秒内变成一条
///   看得见的错误，而不是一个永远转不完的等待。
///
/// # 它为什么不会杀掉空闲连接
///
/// 读时限只作用在"请求已经发出、对端欠一个响应"的那一次读上（见模块文档的表）：
/// 空闲时客户端**根本不读**，所以时限无从生效。一个几分钟不动的用户不会被踢掉。
///
/// 调用方可用 [`TcpTransport::set_response_timeout`] 调整（判据用几十毫秒的极小值）。
pub const DEFAULT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

/// 服务端**写一帧响应**时的时限（30 秒，**每一次系统调用**独立计时）。
///
/// # 为什么服务端可以设写时限、却绝不能设读时限
///
/// 写只发生在"这一帧必须送出去"时（有请求才有响应），所以它**永远不是空闲状态**；
/// 而对端此时可能已经不读了（进程死了、卡住了、链路被黑洞），
/// 不设限的表现是这个连接线程被卡住分钟级（要等内核把重传耗尽才报错）。
/// 读则是"等下一个请求"，那是合法空闲，设了就会踢掉健康用户 —— 两者的区别
/// 恰恰是"有没有帧欠着对端"，与模块文档里的分类一致。
///
/// `SO_SNDTIMEO` 是**每次 `write`** 的时限，因此"慢但一直在读"的对端不会被误杀
/// （每次写都有进度即可）；只有"彻底不读了"才会撞上它。
pub const SERVER_WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// IO 错误里"本端设的时限到了"的两种 `ErrorKind`（平台不同，两者都要认）。
///
/// Windows 报 `TimedOut`（"信号灯超时期限已过"），Unix 常报 `WouldBlock`。
/// **只能按 kind 判断**：按错误字符串判断会在换平台/换语言时静默失效。
fn is_deadline_exceeded(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// 一次底层 IO 失败的分类：**"本端时限到了"与"链路真的坏了"必须分开**
///（两者处置不同：前者说明对端失联，后者说明连接坏了）。
enum IoFailure {
    /// 本端在这条流上设的时限到了。
    DeadlineExceeded,
    /// 其他 IO 失败（原文必须保留：平台差异大，"对端关闭"与"载荷不足"都靠它分辨）。
    Detail(String),
}

fn classify_io(error: std::io::Error) -> IoFailure {
    if is_deadline_exceeded(&error) {
        return IoFailure::DeadlineExceeded;
    }
    IoFailure::Detail(error.to_string())
}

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
    /// `PresenceUpdateRequest` → `PresenceUpdateResponse`（CHG-2026-002，协议 0.3.0）。
    ///
    /// # 为什么新增标签是"兼容"而不是"破坏"
    ///
    /// 取值 4 是**新增**的，1/2/3 的字节含义一个没动。旧客户端只会发 1/2/3，
    /// 新服务端因此**永远不会**从旧客户端收到 4 —— 这一侧不存在兼容问题。
    ///
    /// 反过来（新客户端 + 旧服务端）才是真问题：旧服务端读到 4 会报
    /// "不认识的帧标签"并**终止连接**（那是对的处置：帧无边界，跳过一帧只会在
    /// 流里越滑越远）。所以客户端**必须先看 `JoinRoomResponse.supports_presence`**，
    /// 只有服务端自报支持时才发这一帧。防这条事故的是那个能力位，不是版本号字符串。
    Presence = 4,
}

impl MessageTag {
    /// 从字节还原（不认识的值报错，不猜）。
    fn from_byte(raw: u8) -> SyncResult<Self> {
        match raw {
            1 => Ok(Self::Join),
            2 => Ok(Self::Push),
            3 => Ok(Self::Pull),
            4 => Ok(Self::Presence),
            other => Err(SyncError::Transport {
                message: format!(
                    "不认识的帧标签 {other}（本端只实现 1=Join / 2=Push / 3=Pull / 4=Presence）。\
                     默认成某一个类型会让对端收到风马牛不相及的响应"
                ),
            }),
        }
    }

    const fn as_byte(self) -> u8 {
        self as u8
    }

    /// 该请求对应的**响应**名（与 `proto` 里的消息名一致）。**只用于报错文案**：
    /// "在等什么"必须写清楚，否则调用方只看到"超时了"而不知道是哪一步。
    const fn response_name(self) -> &'static str {
        match self {
            Self::Join => "JoinRoomResponse",
            Self::Push => "PushOpsResponse",
            Self::Pull => "PullOpsResponse",
            Self::Presence => "PresenceUpdateResponse",
        }
    }

    /// 该请求**自己**的名字（只用于报错文案，与 [`Self::response_name`] 同理）。
    const fn request_name(self) -> &'static str {
        match self {
            Self::Join => "JoinRoomRequest",
            Self::Push => "PushOpsRequest",
            Self::Pull => "PullOpsRequest",
            Self::Presence => "PresenceUpdateRequest",
        }
    }
}

/// 一帧**写入**的底层失败分类（与 [`FrameReadFailure`] 同一理由）。
enum FrameWriteFailure {
    /// 本端在这条流上设的写时限到了。
    DeadlineExceeded,
    /// 其他 IO 失败。
    Io { detail: String },
    /// 帧本身不可信（载荷超过 u32 / 超过 [`MAX_FRAME_BYTES`]）—— 与 IO 无关。
    Protocol(SyncError),
}

impl FrameWriteFailure {
    /// 没有"本端时限"信息时的可见错误：**超时与"写不出去"文案不同**，
    /// 绝不把超时伪装成别的东西。
    fn into_transport_error(self, tag: MessageTag, len: usize) -> SyncError {
        match self {
            Self::DeadlineExceeded => SyncError::Transport {
                message: format!(
                    "写帧超时：本端在这条流上设了写时限，时限内没能把 tag={tag:?} 的 {len} 字节写完。\
                     这条连接的帧边界已经不可信（可能只写出去一半），必须重连"
                ),
            },
            Self::Io { detail } => SyncError::Transport {
                message: format!("写帧失败（tag={tag:?}, {len} 字节）：{detail}"),
            },
            Self::Protocol(error) => error,
        }
    }
}

/// 三段写 + flush。**帧格式只有这一处写实现**（读侧是 [`read_frame_classified`]）。
fn write_frame_bytes<W: Write>(
    writer: &mut W,
    tag: MessageTag,
    len: u32,
    payload: &[u8],
) -> std::io::Result<()> {
    writer
        .write_all(&[tag.as_byte()])
        .and_then(|()| writer.write_all(&len.to_be_bytes()))
        .and_then(|()| writer.write_all(payload))
        // 立刻 flush：一问一答的协议里"没 flush"表现为对端永远在等，
        // 而症状是"卡住"不是"报错" —— 那是最难查的一类。
        .and_then(|()| writer.flush())
}

/// 把一帧写出去（不带"本端时限"信息，见 [`write_frame_within`]）。
///
/// 长度超限**在发送侧就报错**：让坏数据出不去，比让它出去再在对端被拒更早失败。
pub fn write_frame<W: Write>(writer: &mut W, tag: MessageTag, payload: &[u8]) -> SyncResult<()> {
    let len = payload.len();
    write_frame_classified(writer, tag, payload)
        .map_err(|failure| failure.into_transport_error(tag, len))
}

/// 与 [`write_frame`] 相同，但**知道本端在这条流上设了多久的写时限**。
///
/// # 它**不**设时限
///
/// 时限是设在**流**上的（`TcpStream::set_write_timeout`）；`io::Error` 里没有那个值，
/// 写入层也无从知道 —— 所以 `timeout` 参数只用于**构造错误**："本端为这条流设了多久"。
/// 传 `None` 表示调用方（自己知道）没有设时限，此时超时错误退化成
/// [`write_frame`] 的传输错误（文案仍然明确写出"超时"，不会伪装成别的失败）。
fn write_frame_within<W: Write>(
    writer: &mut W,
    tag: MessageTag,
    payload: &[u8],
    timeout: Option<Duration>,
) -> SyncResult<()> {
    let len = payload.len();
    match write_frame_classified(writer, tag, payload) {
        Ok(()) => Ok(()),
        Err(FrameWriteFailure::DeadlineExceeded) => Err(match timeout {
            Some(limit) => SyncError::timeout(
                format!("发送 {} 帧（{len} 字节）", tag.request_name()),
                limit,
            ),
            None => FrameWriteFailure::DeadlineExceeded.into_transport_error(tag, len),
        }),
        Err(other) => Err(other.into_transport_error(tag, len)),
    }
}

fn write_frame_classified<W: Write>(
    writer: &mut W,
    tag: MessageTag,
    payload: &[u8],
) -> Result<(), FrameWriteFailure> {
    let len = u32::try_from(payload.len()).map_err(|_| {
        FrameWriteFailure::Protocol(SyncError::Transport {
            message: format!("待发送的帧过大（{} 字节，超过 u32）", payload.len()),
        })
    })?;
    if len > MAX_FRAME_BYTES {
        return Err(FrameWriteFailure::Protocol(SyncError::Transport {
            message: format!("待发送的帧 {len} 字节，超过上限 {MAX_FRAME_BYTES}"),
        }));
    }
    if let Err(error) = write_frame_bytes(writer, tag, len, payload) {
        return Err(match classify_io(error) {
            IoFailure::DeadlineExceeded => FrameWriteFailure::DeadlineExceeded,
            IoFailure::Detail(detail) => FrameWriteFailure::Io { detail },
        });
    }
    Ok(())
}

/// 一帧**读取**的底层失败分类。
///
/// # 为什么要有这一层
///
/// `io::ErrorKind::WouldBlock` / `TimedOut` 的含义是"**本端设的时限到了**"，
/// 不是"连接坏了"：前者说明**对端失联**，后者说明链路出了问题，两者的处置不同
/// （见 [`SyncError::Timeout`]）。但"时限是多少"**不在** `io::Error` 里 ——
/// 它是本端设在流上的参数，而读取层又是泛型的（测试用 `Cursor`，那里没有时限概念）。
/// 所以这里只做**分类**，"值"由真正设过时限的调用方补（见 [`read_response_within`]）。
enum FrameReadFailure {
    /// 本端在这条流上设的读时限到了。
    DeadlineExceeded,
    /// 帧头读失败（对端关闭在 `io` 里表现为 `UnexpectedEof`）。
    Header { detail: String },
    /// 载荷读失败（`expected` = 对端声明的字节数，用于文案）。
    Payload { expected: u32, detail: String },
    /// 帧本身不可信（标签未知 / 长度超限）—— 与 IO 无关。
    Protocol(SyncError),
}

impl From<SyncError> for FrameReadFailure {
    fn from(error: SyncError) -> Self {
        Self::Protocol(error)
    }
}

impl FrameReadFailure {
    /// 没有"本端时限"信息时的可见错误：超时与"连接坏了"至少**文案不同**，
    /// **绝不**把超时伪装成"对端关闭"（伪装了就等于把"对端失联"藏起来，
    /// 而服务端恰恰是按 `读帧头失败` 这个片段把"对端关闭"当正常结束的）。
    fn into_transport_error(self) -> SyncError {
        match self {
            Self::DeadlineExceeded => SyncError::Transport {
                message: "读一帧超时：本端在这条流上设了读时限，时限内没有读到一帧。\
                          这**不是**「对端关闭」—— 两者处置不同（前者是对端失联），\
                          不要把超时混进关闭分支"
                    .to_string(),
            },
            Self::Header { detail } => SyncError::Transport {
                message: format!("读帧头失败（连接可能已断开）：{detail}"),
            },
            Self::Payload { expected, detail } => SyncError::Transport {
                message: format!(
                    "读帧载荷失败（期望 {expected} 字节，连接可能在中途断开）：{detail}"
                ),
            },
            Self::Protocol(error) => error,
        }
    }
}

/// 读一帧：返回 `(tag, payload)`。
///
/// 四条失败一律显式返回（见模块文档）：帧过长、中途断开、标签不认识、**读超时**。
pub fn read_frame<R: Read>(reader: &mut R) -> SyncResult<(MessageTag, Vec<u8>)> {
    read_frame_classified(reader).map_err(FrameReadFailure::into_transport_error)
}

/// 读**一帧欠我们的响应**，并把"本端设的读时限到了"报成 [`SyncError::Timeout`]。
///
/// # 它**不**设时限
///
/// 时限是设在**流**上的（`TcpStream::set_read_timeout`，在 [`TcpTransport`] 里）；
/// `io::Error` 里没有那个值，读取层也无从知道 —— 所以 `timeout` 参数只用于
/// **构造错误**："本端为这条流设了多久"。传 `None` 表示调用方没有设时限，
/// 此时超时错误退化成 [`read_frame`] 的传输错误（文案仍然明确写出"超时"）。
fn read_response_within<R: Read>(
    reader: &mut R,
    expected: MessageTag,
    timeout: Option<Duration>,
) -> SyncResult<(MessageTag, Vec<u8>)> {
    match read_frame_classified(reader) {
        Ok(frame) => Ok(frame),
        Err(FrameReadFailure::DeadlineExceeded) => Err(match timeout {
            Some(limit) => {
                SyncError::timeout(format!("等待响应帧 {}", expected.response_name()), limit)
            }
            None => FrameReadFailure::DeadlineExceeded.into_transport_error(),
        }),
        Err(other) => Err(other.into_transport_error()),
    }
}

fn read_frame_classified<R: Read>(
    reader: &mut R,
) -> Result<(MessageTag, Vec<u8>), FrameReadFailure> {
    let mut header = [0u8; 5];
    // `read_exact` 在 EOF 时报 `UnexpectedEof`，这正是"连接断开"的信号 ——
    // 不能把它当成"读到空帧"。
    if let Err(error) = reader.read_exact(&mut header) {
        return Err(match classify_io(error) {
            IoFailure::DeadlineExceeded => FrameReadFailure::DeadlineExceeded,
            IoFailure::Detail(detail) => FrameReadFailure::Header { detail },
        });
    }

    let tag = MessageTag::from_byte(header[0])?;
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    if len > MAX_FRAME_BYTES {
        return Err(FrameReadFailure::Protocol(SyncError::Transport {
            message: format!("对端声明的帧长度 {len} 超过上限 {MAX_FRAME_BYTES}，拒绝读取"),
        }));
    }

    let mut payload = vec![0u8; len as usize];
    if let Err(error) = reader.read_exact(&mut payload) {
        return Err(match classify_io(error) {
            IoFailure::DeadlineExceeded => FrameReadFailure::DeadlineExceeded,
            IoFailure::Detail(detail) => FrameReadFailure::Payload {
                expected: len,
                detail,
            },
        });
    }
    Ok((tag, payload))
}

/// 从一帧请求里取出 `room_id`（**不解码整个请求**，只解出路由需要的那一个字段）。
///
/// # 为什么值得单独一个函数
///
/// 三对请求**本来就带 `room_id`**（它从阶段 0 起就在契约里），而早先的实现
/// 拿到了它却**忽略** —— 整条连接默认就是那一个房间。多房间调度的第一件事
/// 就是把它用起来；而这个"用起来"的动作必须**只有一处**，
/// 否则迟早会有一个分支忘了取、于是请求被送到错误的房间（那是最难查的一类
/// 缺陷：数据没丢，只是**进了别人的项目**）。
///
/// 返回 `None` 表示这一帧没有房间概念 —— 调用方必须显式处理，
/// **不能**退回"默认房间"（那等于把"路由失败"伪装成"路由到 0 号房间"）。
pub fn frame_room_id(tag: MessageTag, payload: &[u8]) -> SyncResult<Option<String>> {
    match tag {
        MessageTag::Join => {
            let decoded: draftlink_proto::v1::JoinRoomRequest = crate::wire::decode(payload)
                .map_err(|e| SyncError::Transport {
                    message: format!("JoinRoomRequest 解码失败：{e}"),
                })?;
            Ok(Some(crate::wire::join_request_from_wire(&decoded)?.room_id))
        }
        MessageTag::Push => {
            let decoded: draftlink_proto::v1::PushOpsRequest = crate::wire::decode(payload)
                .map_err(|e| SyncError::Transport {
                    message: format!("PushOpsRequest 解码失败：{e}"),
                })?;
            Ok(Some(crate::wire::push_request_from_wire(&decoded)?.room_id))
        }
        MessageTag::Pull => {
            let decoded: draftlink_proto::v1::PullOpsRequest = crate::wire::decode(payload)
                .map_err(|e| SyncError::Transport {
                    message: format!("PullOpsRequest 解码失败：{e}"),
                })?;
            Ok(Some(crate::wire::pull_request_from_wire(&decoded)?.room_id))
        }
        MessageTag::Presence => {
            let decoded: draftlink_proto::v1::PresenceUpdateRequest = crate::wire::decode(payload)
                .map_err(|e| SyncError::Transport {
                    message: format!("PresenceUpdateRequest 解码失败：{e}"),
                })?;
            Ok(Some(
                crate::wire::presence_request_from_wire(&decoded)?.room_id,
            ))
        }
    }
}

/// **一条连接上已入室的 actor**（CHG-2026-007）。
///
/// # 为什么身份属于**连接**，而不是"房间里的成员表"
///
/// 早先的形态是"检查 `join` 的凭证 + 房间里的成员表里有没有这个 actor"。那有一个
/// 反例：**合法用户 alice 一旦入室，`members` 里就有了 alice** ——
/// 于是另一个连接上的人只要自称 alice，就能推 op、能读整条 op 流（他连凭证都不需要）。
/// 那只守住了"alice 从没进过这个房间"这一种情形，等于没守。
///
/// 现在：一条连接在**它的 Join 帧**上通过检查之后才被记为"alice 的入室"，
/// 此后该连接上所有"受保护的 actor"的帧都必须与它一致。身份因此是
/// **连接级**的事实，冒充者拿不到别人的连接。
///
/// 它**不是**传输层加密：链路上的摘要仍可被重放（G-52 的剩余部分）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionAdmission {
    /// 这条连接已经以哪个 actor 入室（`None` = 还没入室）。
    actor: Option<String>,
}

impl ConnectionAdmission {
    /// 还没入室的连接。
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// 已经以谁入室。
    #[must_use]
    pub fn actor(&self) -> Option<&str> {
        self.actor.as_deref()
    }

    /// 记下"这条连接是 alice"。
    fn admit(&mut self, actor: &str) {
        self.actor = Some(actor.to_string());
    }

    /// 撤掉入室身份（**被拒的加入会撤掉它**：你刚刚请求成为别人，而那没有成功）。
    fn clear(&mut self) {
        self.actor = None;
    }

    /// 这条连接是否是 `actor` 本人。
    #[must_use]
    pub fn is(&self, actor: &str) -> bool {
        self.actor.as_deref() == Some(actor)
    }
}

/// 受保护的 actor 没在这条连接上入室时的**可操作理由**（唯一一处，避免两处话术漂移）。
#[must_use]
pub fn not_admitted_reason(actor: &str) -> String {
    format!(
        "actor `{actor}` 受身份凭证保护：这条连接没有以它入室 —— \
         请先发 Join 并带上凭证（同一连接上的后续帧才算数；重连后要重新加入）"
    )
}

/// 处理**一帧**请求：解码 → 交给后端 → 编码响应 → 写回。
///
/// 抽成独立函数是为了让**后端的借用范围恰好等于一次请求**。
/// 见 [`serve_connection_shared`] 的说明：把后端的锁持有一整条连接的生命周期
/// 会造成死锁。
///
/// # 这里是"单房间"形态
///
/// `backend` 由调用方给定，因此"这一帧该去哪"由调用方决定。多房间形态见
/// [`serve_connection_multi`]：它先按帧里的 `room_id`（[`frame_room_id`]）
/// 找到房间，再把那个房间作为 `backend` 传进来 —— 也就是说
/// **本函数完全不需要知道多房间的存在**。
///
/// # `admission` 是**一条连接**的状态
///
/// 调用方（accept 循环）为每条连接持有一份 [`ConnectionAdmission`]，
/// 在本函数里被读写：Join 成功 ⇒ 记为入室；Join 被拒 ⇒ 撤掉；
/// 受保护的 actor 的推/拉/光标帧 ⇒ 必须与它一致（见该类型的说明）。
pub fn handle_one_frame<B: Backend>(
    stream: &mut TcpStream,
    backend: &mut B,
    admission: &mut ConnectionAdmission,
    tag: MessageTag,
    payload: &[u8],
) -> SyncResult<()> {
    // 服务端的**写**时限设在这里，而不是各条 accept 循环里：写只发生在"这一帧响应
    // 必须送出去"时，**永远不是空闲状态**（见模块文档的表）。放在这里还有个实际好处：
    // 所有服务端形态（本模块的 `serve`/`serve_multi`，以及 `draftlink-server` 自己的
    // 目录循环）都经过本函数，于是没有哪一条路径需要"记得单独设一次"。
    //
    // 设不上就**当场报错**：静默继续意味着"对端不读时这个线程会被卡住分钟级"，
    // 而那正是本模块要消灭的失败模式。（`set_nodelay` 的 `let _ =` 可以忽略，
    // 因为它只影响延迟；这一个影响"会不会挂死"，性质不同。）
    stream
        .set_write_timeout(Some(SERVER_WRITE_TIMEOUT))
        .map_err(|e| SyncError::Transport {
            message: format!(
                "设写超时失败（{SERVER_WRITE_TIMEOUT:?}）：{e}；\
                 不设时限 ⇒ 对端不读时本端会长时间卡在写帧上"
            ),
        })?;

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
            let actor = request.actor.clone();
            let response = backend.handle_join(request)?;
            // CHG-2026-007：入室成功 ⇒ 这条连接从此是 `actor`；
            // 被拒 ⇒ **撤掉**（你刚请求成为别人而没成功，那条旧身份不该继续有效）。
            if response.refused_reason.trim().is_empty() {
                admission.admit(&actor);
            } else {
                admission.clear();
            }
            let bytes = crate::wire::encode(&crate::wire::join_response_to_wire(
                &response,
                crate::wire::snapshot_to_wire(&response.snapshot, &[], &[], &[]),
            ));
            write_frame_within(stream, MessageTag::Join, &bytes, Some(SERVER_WRITE_TIMEOUT))
        }
        MessageTag::Push => {
            let decoded: draftlink_proto::v1::PushOpsRequest = crate::wire::decode(payload)
                .map_err(|e| SyncError::Transport {
                    message: format!("PushOpsRequest 解码失败：{e}"),
                })?;
            let request = crate::wire::push_request_from_wire(&decoded)?;
            // 受保护的 actor 必须**在这条连接上**入过室（CHG-2026-007）。
            //
            // 拒绝方式是**可见的**：回一条"全部 refused + 带理由的 repairs"，
            // 而不是关连接 —— 发起端的意图因此能当场结清并看到原因
            // （关连接会表现成"网络断了，改了没反应"，那是本仓反复付代价的形态）。
            if backend.requires_credential(&request.actor) && !admission.is(&request.actor) {
                let verdict = crate::governance::Verdict::Refused {
                    reason: not_admitted_reason(&request.actor),
                };
                let response = PushOpsResponse {
                    accepted: Vec::new(),
                    refused: request.ops.iter().map(|op| op.id.clone()).collect(),
                    repairs: request
                        .ops
                        .iter()
                        .map(|op| crate::governance::refusal_notice(op.id.clone(), &verdict))
                        .collect(),
                };
                let bytes = crate::wire::encode(&crate::wire::push_response_to_wire(&response));
                return write_frame_within(
                    stream,
                    MessageTag::Push,
                    &bytes,
                    Some(SERVER_WRITE_TIMEOUT),
                );
            }
            let response = backend.handle_push(request)?;
            let bytes = crate::wire::encode(&crate::wire::push_response_to_wire(&response));
            write_frame_within(stream, MessageTag::Push, &bytes, Some(SERVER_WRITE_TIMEOUT))
        }
        MessageTag::Pull => {
            let decoded: draftlink_proto::v1::PullOpsRequest = crate::wire::decode(payload)
                .map_err(|e| SyncError::Transport {
                    message: format!("PullOpsRequest 解码失败：{e}"),
                })?;
            let request = crate::wire::pull_request_from_wire(&decoded)?;
            // 读同样要入室。这里**只能**报错（`PullOpsResponse` 没有"被拒理由"那一列，
            // 回空数据会被读成"服务端没有更多 op"—— 那正是最贵的那个形态），
            // 代价是这条连接被终止。这条路径**只**会发生在客户端没按协议先入室时。
            if backend.requires_credential(&request.actor) && !admission.is(&request.actor) {
                return Err(SyncError::Unauthenticated {
                    reason: not_admitted_reason(&request.actor),
                });
            }
            let response = backend.handle_pull(request)?;
            let bytes = crate::wire::encode(&crate::wire::pull_response_to_wire(&response));
            write_frame_within(stream, MessageTag::Pull, &bytes, Some(SERVER_WRITE_TIMEOUT))
        }
        MessageTag::Presence => {
            let decoded: draftlink_proto::v1::PresenceUpdateRequest = crate::wire::decode(payload)
                .map_err(|e| SyncError::Transport {
                    message: format!("PresenceUpdateRequest 解码失败：{e}"),
                })?;
            let request = crate::wire::presence_request_from_wire(&decoded)?;
            // 未入室的受保护 actor：**什么都不回**（CHG-2026-007）。
            //
            // presence 是易失观测数据，不影响权威状态；这里刻意**不**报错，
            // 因为报错会关掉整条连接（把"你还没入室"升级成"网络断了"）。
            // 代价是这一次静默 —— 判据因此必须钉住"回的是**空**的"这一种结果。
            if backend.requires_credential(&request.actor) && !admission.is(&request.actor) {
                let empty = PresenceUpdateResponse { frames: Vec::new() };
                let bytes = crate::wire::encode(&crate::wire::presence_response_to_wire(&empty));
                return write_frame_within(
                    stream,
                    MessageTag::Presence,
                    &bytes,
                    Some(SERVER_WRITE_TIMEOUT),
                );
            }
            let response = backend.handle_presence(request)?;
            let bytes = crate::wire::encode(&crate::wire::presence_response_to_wire(&response));
            write_frame_within(
                stream,
                MessageTag::Presence,
                &bytes,
                Some(SERVER_WRITE_TIMEOUT),
            )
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
    // 这条连接的入室身份（CHG-2026-007）：**一条连接一份**，随连接结束而消失。
    let mut admission = ConnectionAdmission::none();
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
        handle_one_frame(stream, backend, &mut admission, tag, &payload)?;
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
    // 这条连接的入室身份（CHG-2026-007）：**一条连接一份**。
    let mut admission = ConnectionAdmission::none();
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
            handle_one_frame(stream, &mut *backend, &mut admission, tag, &payload)?;
        }

        served = served.saturating_add(1);
    }
}

/// 多房间的连接处理：**每帧按 `room_id` 路由到对应房间**。
///
/// # 与 [`serve_connection_shared`] 的关系
///
/// 两者都是"读帧（不持锁）→ 拿锁处理一帧 → 放锁 → 写帧（不持锁）"，
/// 区别只在**拿哪把锁**：
///
/// - `serve_connection_shared`：进程里只有一个房间，拿那一个；
/// - 本函数：先用 [`frame_room_id`] 解出房间 id，再拿**那个房间**的锁。
///
/// 因此**不同房间之间的请求不互相阻塞** —— 这正是多房间相对于"一把大锁"
/// 的全部意义。一个房间里的三人协同不该被另一个房间的重放卡住。
///
/// # 锁的层次（与 B-38 同一课）
///
/// 注册处的锁只在 [`crate::multi_room::MultiRoom::room`] 内部短暂持有
/// （解析出房间就放），**绝不在持有注册处锁的时候去等房间锁**。
/// 否则"两个连接各自持有一个房间锁、又都想要注册处锁"就会互相等 ——
/// 那是 B-38 那类死锁在多房间下的新形态。
pub fn serve_connection_multi(
    stream: &mut TcpStream,
    rooms: &crate::multi_room::MultiRoom,
) -> SyncResult<usize> {
    let mut served = 0usize;
    // 这条连接的入室身份（CHG-2026-007）：**一条连接一份**。
    let mut admission = ConnectionAdmission::none();
    loop {
        // 1) 读帧：不持任何锁。
        let frame = match read_frame(stream) {
            Ok(frame) => frame,
            Err(SyncError::Transport { ref message }) if message.contains("读帧头失败") => {
                return Ok(served);
            }
            Err(e) => return Err(e),
        };
        let (tag, payload) = frame;

        // 2) 路由：按帧里的 room_id 找到（或创建）房间。
        //    `None` 表示这一帧没有房间概念 —— **报错而不是退回默认房间**
        //    （退回默认房间等于把请求送进别人的项目）。
        let room_id = frame_room_id(tag, &payload)?.ok_or_else(|| SyncError::Backend {
            message: format!("{tag:?} 帧没有 room_id，无法路由 —— 不退回默认房间"),
        })?;
        let room = rooms.room(&room_id)?;

        // 3) 拿**那个房间**的锁、处理这一帧、立刻放掉。
        {
            let mut backend = crate::multi_room::lock_room(&room);
            handle_one_frame(stream, &mut *backend, &mut admission, tag, &payload)?;
        }

        served = served.saturating_add(1);
    }
}

/// 监听一个 TCP 端口，**用一个进程服务多个房间**。
///
/// 每条连接一个线程；每个请求按它自带的 `room_id` 路由到对应房间，
/// 且只锁那个房间。房间的创建与上限由 [`crate::multi_room::RoomPolicy`] 决定。
///
/// # 为什么这条路上没有契约变更
///
/// `room_id` **本来就在**三对请求/响应里（阶段 0 起就在契约里）。
/// 因此"按房间分表"不需要改 `.proto`、不需要变更单 ——
/// 它只是把契约里已有的字段用起来。缺口从来不在契约，在实现。
///
/// # 仍然没有鉴权
///
/// `room_id` 与 `actor` 都由客户端自报（见模块文档与 G-52）。
/// 纪律不变：**只允许绑定回环地址**。多房间让"谁能进哪个房间"这个问题
/// 变得更尖锐（一个房间的 op 流里可能有另一个项目的素材引用），
/// 因此 G-52 的优先级随本函数一起上升。
pub fn serve_multi(
    listener: TcpListener,
    rooms: crate::multi_room::MultiRoom,
) -> SyncResult<std::net::SocketAddr> {
    let addr = listener.local_addr().map_err(|e| SyncError::Transport {
        message: format!("拿不到监听地址：{e}"),
    })?;

    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            match incoming {
                Ok(mut stream) => {
                    let _ = stream.set_nodelay(true);
                    let rooms = rooms.share();
                    std::thread::spawn(move || {
                        let _ = serve_connection_multi(&mut stream, &rooms);
                    });
                }
                Err(_) => break,
            }
        }
    });
    Ok(addr)
}

/// 监听一个 TCP 端口并把连接交给后端处理。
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
///
/// # 超时：这段等待为什么可以设限
///
/// 本结构把 [`Self::response_timeout`] 设在这条 socket 的**读与写**上：
///
/// - **读**只发生在"请求已经发出去、对端欠一个响应"时（[`Self::round_trip`] 里那一次），
///   空闲时**根本不读** ⇒ 一个几分钟不动的用户不会被踢掉；
/// - **写**只发生在"有帧要送出去"时，同理：空闲不是写。
///
/// 超时返回的是**类型化**的 [`SyncError::Timeout`]（带时限值），
/// 不是"连接已断开"，更不是一个永久阻塞 —— 见模块文档的诚实边界。
#[derive(Debug)]
pub struct TcpTransport {
    stream: TcpStream,
    /// 等待**一次应答**的时限（`None` = 显式无限等待，即"对端死了就永久挂住"的老行为）。
    response_timeout: Option<Duration>,
    /// 是否已经**因为一次超时**放弃这条连接。
    ///
    /// # 为什么必须记这个状态
    ///
    /// 超时可能落在**帧的中途**（读到一半的帧头/载荷，或只写出去一半的帧）。
    /// 帧是**无边界**的，所以这条流上剩下的字节**不能**再当成"下一帧的开头" ——
    /// 那会解出"看似合法的错东西"，正是本模块从第一行起就在防的形态。
    /// 因此超时之后本连接**不再可用**：后续请求立刻返回可见错误，**不静默重试**
    /// （静默重试在服务端会表现为"同一帧被当成两次请求"）。
    abandoned: bool,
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
        let mut transport = Self {
            stream,
            response_timeout: Some(DEFAULT_RESPONSE_TIMEOUT),
            abandoned: false,
            frames_sent: 0,
            frames_received: 0,
        };
        transport.apply_timeout()?;
        Ok(transport)
    }

    /// 把 [`Self::response_timeout`] 设到这条 socket 的**读与写**上。
    ///
    /// # 为什么设不上要报错（不能 `let _ =`）
    ///
    /// `set_nodelay` 失败只影响延迟，忽略它可以接受；而时限设不上意味着
    /// **"对端死了客户端会永久挂住"**（正是本模块要消灭的失败模式）——
    /// 静默忽略就是把一个 P0 藏起来。所以这里如实返回错误。
    fn apply_timeout(&mut self) -> SyncResult<()> {
        let timeout = self.response_timeout;
        self.stream
            .set_read_timeout(timeout)
            .map_err(|e| SyncError::Transport {
                message: format!(
                    "设读超时失败（{timeout:?}）：{e}；\
                     不设时限 ⇒ 对端失联时客户端会永久挂住（这是本模块要消灭的症状）"
                ),
            })?;
        self.stream
            .set_write_timeout(timeout)
            .map_err(|e| SyncError::Transport {
                message: format!(
                    "设写超时失败（{timeout:?}）：{e}；\
                     不设时限 ⇒ 对端不读时客户端会长时间卡在写帧上"
                ),
            })?;
        Ok(())
    }

    /// 设置"等待一次应答"的时限；`None` = **显式**无限等待（即回到老行为）。
    ///
    /// # 为什么要把它暴露出来
    ///
    /// - **判据**需要几十毫秒这样的极小值：否则"对端接了连接却不说话"这条判据
    ///   只能靠外层超时把测试进程杀掉 —— 而"卡住而不是失败"正是要消灭的症状；
    /// - **真实调用方**要按链路调整（本机回环 vs 跨机房）。
    ///
    /// ⚠️ 三件事：
    ///
    /// 1. `Some(Duration::ZERO)` **不是**"只试一次"，而是**拒绝**：Unix 会报
    ///    `InvalidInput`，而 Windows 上 `SO_RCVTIMEO=0` 的含义是"**无限等待**" ——
    ///    那正好是本模块要消灭的那个状态。所以这里显式挡掉它，各平台行为一致；
    /// 2. 设不上就**不假装设上了**：内部记录回退到上一个真正生效过的值
    ///    （否则"本端自称的时限"与"socket 上实际生效的时限"会不一致，
    ///    而那种不一致会让错误文案说谎）；
    /// 3. 它**不能复活**一条已经因为超时被放弃的连接（见字段 `abandoned` 的说明）——
    ///    那需要换一条新连接。
    pub fn set_response_timeout(&mut self, timeout: Option<Duration>) -> SyncResult<()> {
        if timeout == Some(Duration::ZERO) {
            return Err(SyncError::Transport {
                message: "时限不能是 0：`Some(Duration::ZERO)` 不是「只试一次」——\
                          Unix 会拒绝它，而 Windows 会把它当成「无限等待」（正是要消灭的状态）。\
                          想要「近乎立刻失败」请给几毫秒"
                    .to_string(),
            });
        }
        let previous = self.response_timeout;
        self.response_timeout = timeout;
        if let Err(error) = self.apply_timeout() {
            self.response_timeout = previous;
            return Err(error);
        }
        Ok(())
    }

    /// 当前的应答时限（`None` = 无限等待）。
    #[must_use]
    pub const fn response_timeout(&self) -> Option<Duration> {
        self.response_timeout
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

    /// 超时之后把连接标记为**已放弃**（见字段 `abandoned` 的说明）。
    ///
    /// 只对 [`SyncError::Timeout`] 生效：别的错误（RST、对端关闭）本身就说明
    /// 连接已经死了，再补一个标记不会更安全，也没必要改动既有行为。
    fn abandon_if_timed_out(&mut self, error: &SyncError) {
        if matches!(error, SyncError::Timeout { .. }) {
            self.abandoned = true;
        }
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
        // 一次超时之后这条连接的字节边界已经不可信（见 `abandoned` 的说明）：
        // 立刻返回可见错误，**不**把请求发出去、也不静默重试。
        if self.abandoned {
            return Err(SyncError::Transport {
                message: "这条连接已经因为一次超时被放弃：超时可能落在帧的中途，\
                          帧边界不再可信 —— 必须重连后重发（本模块不在这里静默重试）"
                    .to_string(),
            });
        }

        let timeout = self.response_timeout;
        let bytes = crate::wire::encode(request);
        if let Err(error) = write_frame_within(&mut self.stream, tag, &bytes, timeout) {
            self.abandon_if_timed_out(&error);
            return Err(error);
        }
        self.frames_sent = self.frames_sent.saturating_add(1);

        let (actual, payload) = match read_response_within(&mut self.stream, tag, timeout) {
            Ok(frame) => frame,
            Err(error) => {
                self.abandon_if_timed_out(&error);
                return Err(error);
            }
        };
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
            let (response, _tracks, _clips, _intents) =
                crate::wire::join_response_from_wire(&decoded)?;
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

    fn presence(&mut self, request: PresenceUpdateRequest) -> SyncResult<PresenceUpdateResponse> {
        let wire = crate::wire::presence_request_to_wire(&request);
        self.round_trip(MessageTag::Presence, &wire, |payload| {
            let decoded: draftlink_proto::v1::PresenceUpdateResponse =
                crate::wire::decode(payload)?;
            crate::wire::presence_response_from_wire(&decoded)
        })
    }
}

#[cfg(test)]
mod tests;
