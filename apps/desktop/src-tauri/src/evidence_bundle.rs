//! 取证包（evidence pack）的**容器与目录树**构造（手册 §5.3 / 规范 `docs/process/evidence-pack.md`）。
//!
//! # 这一层为什么必须存在
//!
//! 规范要求的不是一个 JSON 文件，而是一个**目录树 + zip**：
//!
//! ```text
//! evidence-<级别>-<产品版本>-<YYYYMMDD-HHMM>-<报告人>.zip
//! ├── manifest.json                 # 四版本号 + 环境 + 文件清单 + 哈希
//! ├── SHA256SUMS                    # 包内每个文件的 sha256
//! ├── versions/versions.json
//! ├── events/{ops.ndjson,clock.json,replay.md}
//! ├── project/project.snapshot.json
//! ├── convergence/convergence-report.json
//! ├── projection/projection-record.json
//! ├── logs/
//! └── media/assets.sha256
//! ```
//!
//! 「接收方先校验哈希再解压使用」这条纪律只有在**每个文件独立可哈希**时才成立 ——
//! 一个揉成单文件的大 JSON 无法满足它（你没法单独校验里面某一节）。
//!
//! # 与 `EvidencePack`（会话视图）的分工
//!
//! `crate::EvidencePack` 是"一个会话此刻长什么样"的**结构化视图**（给 UI / 测试用）。
//! 本模块把它**落成规范要求的字节**（给支持人员用）。
//! 两者不是重复：前者是数据，后者是交付物。数据变结构要动测试，交付格式变形状要动这里。
//!
//! # zip 为什么自己写
//!
//! 依赖树越短越可复现（与 `crates/sync/json.rs` 同一条理由）。这里需要的是
//! zip 的一个**极小子集**：STORE（不压缩）+ 固定时间戳（保证同内容 → 同字节）。
//! 不能自证正确的部分（CRC-32、SHA-256）都有**外部权威测试向量**钉住，
//! 见 `zip.rs` 与 `sha256.rs` 的 `#[cfg(test)]`。

pub mod bundle;
pub mod provenance;
pub mod zip;

#[cfg(test)]
mod tests;

pub use bundle::{
    assets_sha256, build_bundle, civil_from_unix_ms, clock_json, convergence_report, logs_readme,
    ops_ndjson, package_id, projection_record, replay_markdown, versions_json, BuiltBundle,
    BundleInput,
};
pub use provenance::{Provenance, ProvenanceLog, Source};
pub use zip::{crc32, sha256sums_text, write_zip, ZipEntry};

/// 取证包 schema 版本（与 `crate::EVIDENCE_PACK_SCHEMA_VERSION` 同步递增）。
pub const BUNDLE_SCHEMA_VERSION: u32 = 1;
