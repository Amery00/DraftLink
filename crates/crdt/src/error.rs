//! 协同内核错误类型。
//!
//! 纪律（根 `Cargo.toml` 已 `deny` `unwrap_used` / `expect_used` / `panic` /
//! `todo` / `unimplemented`）：
//!
//! - 未实现的能力一律返回 [`CrdtError::NotImplemented`] 并注明计划关闭阶段，
//!   **绝不用** `unimplemented!()` / `todo!()` 糊过去；
//! - 未实现必须能被调用方看见，不能静默 —— 这与 §1.2「修复可见化」是同一条原则。
//!
//! 可追溯条目：§1.2、§5.2（D0）、根 `Cargo.toml` lint 注释。

use thiserror::Error;

/// 协同内核错误。
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CrdtError {
    /// 能力尚未实现。
    ///
    /// 这是**显式**的未实现信号：调用方必须能看见它，而不是收到一个看起来正常的空结果。
    #[error("尚未实现：{what}（计划阶段：{planned_stage}）")]
    NotImplemented {
        /// 未实现的能力（中文描述）。
        what: &'static str,
        /// 关闭该缺口的阶段，如 `"B1"`。
        planned_stage: &'static str,
    },
    /// 状态摘要（规范化 JSON）序列化失败。
    ///
    /// 只可能由程序缺陷触发；返回值而不是 panic —— 协同内核里 panic 是 D0 风险（§5.2）。
    #[error("状态摘要序列化失败：{message}")]
    DigestSerialization {
        /// 底层错误文本。
        message: String,
    },
}

impl CrdtError {
    /// 构造一个「未实现」错误。
    #[must_use]
    pub const fn not_implemented(what: &'static str, planned_stage: &'static str) -> Self {
        Self::NotImplemented {
            what,
            planned_stage,
        }
    }
}

/// 协同内核结果别名。
pub type CrdtResult<T> = core::result::Result<T, CrdtError>;
