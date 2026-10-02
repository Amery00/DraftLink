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
}

/// 同步层结果别名。
pub type SyncResult<T> = core::result::Result<T, SyncError>;
