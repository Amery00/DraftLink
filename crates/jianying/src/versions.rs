//! **四个版本号**的唯一定义（手册 §6.1）。
//!
//! # 为什么这件事值得单独一个模块
//!
//! 手册 §6.1 要求四个版本号**分开管理**：产品 / 协议 / 模型 / 投影。
//! 它们各自回答不同的问题，而且**任何一处缺失都会让现场问题无法复现**：
//!
//! | 版本号 | 回答的问题 | 缺失的后果 |
//! |---|---|---|
//! | 产品 | 是哪个客户端构建？ | 不知道该复现哪个安装包 |
//! | 协议 | op 的 wire 形态是哪一版？ | 回放时 op 可能被解错 |
//! | 模型 | 这份存量工程还能打开吗？ | 打开后字段含义变了而没人知道 |
//! | 投影 | 投影产物是哪一版规则生成的？ | 剪映里的结果对不上 |
//!
//! 阶段 0 的交付自检曾经把它们**只用文字**写在文档与 CI 脚本里，代码里没有任何
//! 一处能同时取到四个 —— 于是"取证包要带四个版本号"（§5.3）就只能靠调用方自己拼，
//! 而"自己拼"迟早会漏一个。本模块的唯一职责就是**让漏不掉**。
//!
//! # 真相源与读取方式
//!
//! 真相源是仓库根的 `versions.lock.toml` 的 `[protocol]` 节（它开头就写明自己是
//! "唯一版本真相源"，改它属契约级变更）。这里**在运行期读它**，而不是 `include_str!`
//! 编译期嵌死：
//!
//! - 编译期嵌入会在"改了 `versions.lock.toml` 但没重新编译"时给出**过期但看起来正常**
//!   的版本号 —— 那正好是取证包最怕的失败形态（静默的错信息）；
//! - 运行期读取永远反映当前真相源，且读不到时**显式报错**，不猜、不用默认值。
//!
//! 路径通过 `CARGO_MANIFEST_DIR` 向上找到仓库根（`crates/jianying` → 上两级），
//! 与 `crates/server/tests` 里的做法一致。

use std::path::PathBuf;

/// 四个版本号（手册 §6.1）。取证包与投影时间戳都用它。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FourVersions {
    /// 产品版本（由构建注入；本地开发时为 `CARGO_PKG_VERSION`）。
    pub product: String,
    /// 协议版本（`versions.lock.toml` 的 `protocol_version`，与 `proto/draftlink/VERSION` 一致）。
    pub protocol: String,
    /// 模型版本（决定存量工程能否打开）。
    pub model: String,
    /// 投影版本（决定投影产物是否可复现）。
    pub projection: String,
}

impl FourVersions {
    /// 四个版本号是否齐全（非空）。
    ///
    /// 取证包在导出前**必须**过这一关：缺一个就不该产出"看起来完整"的包。
    #[must_use]
    pub fn is_complete(&self) -> bool {
        !self.product.is_empty()
            && !self.protocol.is_empty()
            && !self.model.is_empty()
            && !self.projection.is_empty()
    }

    /// 供展示/日志的一行文本。
    #[must_use]
    pub fn one_line(&self) -> String {
        format!(
            "product={} protocol={} model={} projection={}",
            self.product, self.protocol, self.model, self.projection
        )
    }
}

/// 读取四个版本号时的错误。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FourVersionsError {
    /// 找不到 `versions.lock.toml`。
    #[error("找不到版本真相源 {path}：四个版本号必须从 versions.lock.toml 读取，不允许猜默认值")]
    LockFileMissing {
        /// 期望的绝对路径。
        path: String,
    },
    /// 文件读不了（权限/编码）。
    #[error("读取 {path} 失败：{message}")]
    LockFileUnreadable {
        /// 路径。
        path: String,
        /// 底层错误文本。
        message: String,
    },
    /// `[protocol]` 节里缺某个键。
    #[error("versions.lock.toml 的 [protocol] 节缺少 {key}（四个版本号必须齐全，§6.1）")]
    MissingKey {
        /// 缺失的键名。
        key: &'static str,
    },
}

/// 仓库根目录（`crates/jianying` 的上两级）。
fn repo_root() -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path
}

/// 从 `versions.lock.toml` 的 `[protocol]` 节里取一个键的值。
///
/// 刻意**不引 TOML 解析依赖**：只需要读四个键，为此拉一棵依赖树不划算，
/// 而手写解析只要约束住"只认 `[protocol]` 节内的 `key = \"value\"`"就够了。
/// 找不到键时返回 `Err`（**不给默认值**）。
fn protocol_value(text: &str, key: &'static str) -> Result<String, FourVersionsError> {
    let mut in_protocol = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_protocol = line == "[protocol]";
            continue;
        }
        if !in_protocol || line.starts_with('#') {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once('=') else {
            continue;
        };
        if lhs.trim() != key {
            continue;
        }
        let value = rhs.trim().trim_matches('"');
        if value.is_empty() {
            return Err(FourVersionsError::MissingKey { key });
        }
        return Ok(value.to_string());
    }
    Err(FourVersionsError::MissingKey { key })
}

/// 读取四个版本号。
///
/// # 错误处理纪律
///
/// **不返回默认值、不返回 `Option`**：调用方（取证包导出、投影时间戳）必须显式处理
/// "版本号读不到"这件事。用默认值会让一个缺了版本号的取证包看起来是完整的 ——
/// 那正是 §5.3 要防的失败形态。
pub fn four_versions() -> Result<FourVersions, FourVersionsError> {
    let path = repo_root().join("versions.lock.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            FourVersionsError::LockFileMissing {
                path: path.display().to_string(),
            }
        } else {
            FourVersionsError::LockFileUnreadable {
                path: path.display().to_string(),
                message: e.to_string(),
            }
        }
    })?;
    Ok(FourVersions {
        product: product_version().to_string(),
        protocol: protocol_value(&text, "protocol_version")?,
        model: protocol_value(&text, "model_version")?,
        projection: protocol_value(&text, "projection_version")?,
    })
}

/// 产品版本（本 crate 的构建版本）。
#[must_use]
pub fn product_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// 协议版本（从真相源读；读不到时报错）。
///
/// 注意与 [`crate::PROTOCOL_VERSION`] 的区别：那个是 **proto package 名**
/// （`draftlink.v1`，用于 wire 形态标识），这里是**协议版本号**（`0.1.0`）。
/// 两者不是一回事，混用会让"wire 形态"与"协议版本"两个维度互相污染。
pub fn protocol_version() -> Result<String, FourVersionsError> {
    let path = repo_root().join("versions.lock.toml");
    let text =
        std::fs::read_to_string(&path).map_err(|e| FourVersionsError::LockFileUnreadable {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
    protocol_value(&text, "protocol_version")
}

/// 模型版本（从真相源读）。
pub fn model_version() -> Result<String, FourVersionsError> {
    let path = repo_root().join("versions.lock.toml");
    let text =
        std::fs::read_to_string(&path).map_err(|e| FourVersionsError::LockFileUnreadable {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
    protocol_value(&text, "model_version")
}

/// 投影版本（从真相源读）。
pub fn projection_version() -> Result<String, FourVersionsError> {
    let path = repo_root().join("versions.lock.toml");
    let text =
        std::fs::read_to_string(&path).map_err(|e| FourVersionsError::LockFileUnreadable {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
    protocol_value(&text, "projection_version")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_versions_are_all_present_and_distinct_dimensions() {
        // 四个版本号必须都能读到且非空 —— 这是取证包"缺一个就复现不了"的前置。
        let versions = four_versions();
        assert!(
            versions.is_ok(),
            "四个版本号必须能从 versions.lock.toml 读到：{versions:?}"
        );
        let versions = versions.unwrap_or(FourVersions {
            product: String::new(),
            protocol: String::new(),
            model: String::new(),
            projection: String::new(),
        });
        assert!(
            versions.is_complete(),
            "四个版本号不得为空：{}",
            versions.one_line()
        );
        // 协议与模型版本在阶段 0 恰好同值（都从 0.1.0 起步），这**不是**错误；
        // 但"投影版本"必须能与它们区分开，否则"投影规则变了吗"就无从回答。
        assert_ne!(
            versions.projection, versions.protocol,
            "投影版本与协议版本是两个维度，不该相同（阶段 0 的投影版本是 0.0.0）"
        );
    }

    #[test]
    fn missing_key_is_an_explicit_error_not_a_default() {
        // 缺键必须报错，绝不回落默认值 —— 默认值会让不完整的取证包看起来是完整的。
        let text = "[protocol]\nprotocol_version = \"0.1.0\"\n";
        let err = protocol_value(text, "model_version");
        assert_eq!(
            err,
            Err(FourVersionsError::MissingKey {
                key: "model_version"
            })
        );
    }

    #[test]
    fn only_the_protocol_section_is_read() {
        // 同名键出现在别的节里**不该**被读到：那会让"改错地方也能生效"，掩盖误编辑。
        let text =
            "[toolchain]\nprotocol_version = \"9.9.9\"\n[protocol]\nprotocol_version = \"0.1.0\"\n";
        assert_eq!(
            protocol_value(text, "protocol_version"),
            Ok("0.1.0".to_string())
        );
    }
}
