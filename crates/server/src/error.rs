//! 服务端错误类型。
//!
//! 纪律：未实现的能力一律返回 [`ServerError::NotImplemented`] 并注明计划阶段
//! （持久化属 B1，权限矩阵属 WS2-05）。**禁止** `unimplemented!()` / `todo!()`。

use thiserror::Error;

/// 服务端错误。
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ServerError {
    /// 能力尚未实现。
    #[error("尚未实现：{what}（计划阶段：{planned_stage}）")]
    NotImplemented {
        /// 未实现的能力。
        what: &'static str,
        /// 关闭该缺口的阶段。
        planned_stage: &'static str,
    },
    /// 房间不存在。
    #[error("房间不存在：{room_id}")]
    RoomNotFound {
        /// 房间 id。
        room_id: String,
    },
    /// 同步层错误（因为 `SyncBackend::Error` 会被文本化，这里只留文本）。
    #[error("同步层错误：{message}")]
    Sync {
        /// 错误文本。
        message: String,
    },
    /// 审计流写入失败。
    #[error("审计流错误：{message}")]
    Audit {
        /// 错误文本。
        message: String,
    },
}

impl ServerError {
    /// 构造「未实现」。
    #[must_use]
    pub const fn not_implemented(what: &'static str, planned_stage: &'static str) -> Self {
        Self::NotImplemented {
            what,
            planned_stage,
        }
    }
}

impl From<draftlink_sync::SyncError> for ServerError {
    fn from(error: draftlink_sync::SyncError) -> Self {
        use draftlink_sync::SyncError;

        match error {
            SyncError::NotImplemented {
                what,
                planned_stage,
            } => Self::NotImplemented {
                what,
                planned_stage,
            },
            other => Self::Sync {
                message: other.to_string(),
            },
        }
    }
}

/// 服务端结果别名。
pub type ServerResult<T> = core::result::Result<T, ServerError>;
