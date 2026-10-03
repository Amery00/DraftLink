//! 同步层错误类型。
//!
//! 纪律与 crdt 一致：未实现的能力一律返回 [`SyncError::NotImplemented`] 并注明计划阶段，
//! **禁止** `unimplemented!()` / `todo!()`；调用方必须能看见缺口（§1.2）。

use thiserror::Error;

/// 同步层错误。
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum SyncError {
    /// 能力尚未实现。
    #[error("尚未实现：{what}（计划阶段：{planned_stage}）")]
    NotImplemented {
        /// 未实现的能力。
        what: &'static str,
        /// 关闭该缺口的阶段。
        planned_stage: &'static str,
    },
    /// 未连接（断线期间不允许推送）。
    #[error("连接已断开：房间 {room_id}，op 暂存在本地待重连后合并")]
    NotConnected {
        /// 房间 id。
        room_id: String,
    },
    /// 后端错误（文本化，避免把后端的泛型错误类型泄露到本层）。
    #[error("同步后端错误：{message}")]
    Backend {
        /// 后端错误文本。
        message: String,
    },
    /// 传输错误（文本化）。
    #[error("传输错误：{message}")]
    Transport {
        /// 传输错误文本。
        message: String,
    },
    /// **入室被拒**：这次加入**没有成功**，理由是服务端给的（CHG-2026-007）。
    ///
    /// # 为什么不并进 [`Self::Backend`]
    ///
    /// "服务端出问题了"与"**你不在名单里 / 凭证不对**"是两种处置完全不同的失败：
    /// 后者是用户**能自己解决**的事（找主持人要口令、换一个有权限的 actor），
    /// 而且**重试没有意义**（凭证不会自己变对）。并进 `Backend` 会让调用方
    /// 只能按错误字符串分辨，也会让 UI 给出"网络异常，请重试"这种错误话术。
    ///
    /// 与 [`Self::PermissionRefused`] 的分工：那个是"**进来了**，但没有这个权限"；
    /// 这个是"**没进来**"。混为一谈会让"我进不去房间"与"我改不动这条轨道"
    /// 变成同一句话。
    #[error("入室被拒（身份凭证）：{reason}")]
    Unauthenticated {
        /// 服务端给的、面向用户的中文理由（**不含**口令与摘要）。
        reason: String,
    },
    /// **与对端交互超时**：本端在这条连接上设了时限，但对端在时限内没有完成这次交互。
    ///
    /// # 为什么不并进 [`Self::Transport`]
    ///
    /// "连接坏了"（对端关闭 / 帧不合法 / RST）与"**连接还在、对端就是不说话**"是
    /// 两种**处置不同**的失败：前者重连即可，后者意味着这个对端很可能已经死了
    /// （进程没了、线程卡住、或者链路被黑洞）。塞进 `Transport` 会让调用方只能按
    /// 错误**字符串**去分辨，那正是本仓禁止的静默降级（§1.2）。
    ///
    /// # 它绝不表示"空闲连接超时"
    ///
    /// 本仓只在"**我方刚发出请求、对端明确欠一个应答**"的那段等待上设时限；
    /// 服务端等"下一个请求"是**合法空闲**，永远不设读时限。因此收到这个错误
    /// 意味着"对端失联"，不是"我不该闲着" —— 见 [`crate::net`] 的模块文档。
    #[error(
        "与对端交互超时：{what}，时限 {timeout_ms} ms\
         （对端在时限内没有完成这次交互；这条连接已不可信，必须重连）"
    )]
    Timeout {
        /// 当时在等什么（中文，例如「等待响应帧 JoinRoomResponse」）。
        what: String,
        /// 本端在这条连接上设的时限（**整数毫秒** —— 浮点在本仓是 deny 的）。
        timeout_ms: u64,
    },
    /// 共享后端正被借用（`RefCell` 冲突），调用方重试即可。
    ///
    /// 用返回值而不是 panic —— 协同内核里 panic 是 D0 风险（§5.2）。
    #[error("同步后端正忙（重入借用），请重试")]
    BackendBusy,
    /// 房间不匹配：op 的 `room_id` 与当前房间不一致。
    #[error("房间不匹配：期望 {expected}，实际 {actual}")]
    RoomMismatch {
        /// 期望的房间。
        expected: String,
        /// 实际收到的房间。
        actual: String,
    },
    /// 权限拒绝（WS2-05 的五角色矩阵）：**必须带可操作的理由**。
    ///
    /// 它与 [`Self::Backend`] 分开是刻意的：前者是"你**不允许**这么做"（换个人来做就行），
    /// 后者是"这里出问题了"。把权限拒绝塞进后端错误会让前端给不出正确的话术
    /// （"没有权限，请联系主持人" vs "出错了，请重试"）。
    #[error("权限拒绝：{reason}")]
    PermissionRefused {
        /// 面向用户的中文理由（来自 `governance::adjudicate`）。
        reason: String,
    },
}

impl SyncError {
    /// 构造「未实现」。
    #[must_use]
    pub const fn not_implemented(what: &'static str, planned_stage: &'static str) -> Self {
        Self::NotImplemented {
            what,
            planned_stage,
        }
    }

    /// 由任意 `Debug` 错误构造传输错误。
    #[must_use]
    pub fn transport(error: impl core::fmt::Debug) -> Self {
        Self::Transport {
            message: format!("{error:?}"),
        }
    }

    /// 由任意 `Debug` 错误构造后端错误。
    #[must_use]
    pub fn backend(error: impl core::fmt::Debug) -> Self {
        Self::Backend {
            message: format!("{error:?}"),
        }
    }

    /// 构造「与对端交互超时」（见 [`Self::Timeout`] 的说明）。
    ///
    /// 时限一律换成**整数毫秒**再入错误：`Duration` 本身没有 `Display`，
    /// 而"用浮点秒数"在本仓是 deny 的（`clippy::float_arithmetic`）。
    #[must_use]
    pub fn timeout(what: impl Into<String>, timeout: core::time::Duration) -> Self {
        Self::Timeout {
            what: what.into(),
            timeout_ms: millis_of(timeout),
        }
    }
}

/// `Duration` → 毫秒（**整数运算**）。
///
/// `as_millis` 返回 `u128`；超过 `u64` 的时限在现实中不可能出现，但也**不能 panic**
/// （`unwrap`/`expect`/`panic` 都被 workspace lint 拒绝），所以饱和到 `u64::MAX`。
fn millis_of(timeout: core::time::Duration) -> u64 {
    u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)
}

/// 同步层结果别名。
pub type SyncResult<T> = core::result::Result<T, SyncError>;
