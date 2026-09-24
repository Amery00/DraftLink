//! 剪映版本探测与支持矩阵（设计条目 **WS4-07**，判据见 **VS-05** 版本回归矩阵）。
//!
//! 目标（手册 §5.5 剪映版本回归流程）：**探测版本与草稿 schema → 跑投影打开矩阵 → 更新支持矩阵
//! （支持/降级/只读守护）**。本模块负责第一、四步的最小实现。
//!
//! 两条硬纪律：
//! 1. **探测失败不是错误**：草稿目录里没有版本文件（草稿还没生成、被清理、或用户指错目录）时，
//!    返回「未知版本」，**不报错、不 panic**。UI 需要的是"我不知道"，不是"我崩了"。
//! 2. **不假装支持**：只有矩阵白名单里的版本才算「支持」。探测不到版本一律按「未知」处理
//!    （不得默认当成支持），未支持版本**降级为提示**而不是崩溃。
//!
//! 阶段 0 的不确定性（已知缺口）：不同剪映版本存放版本的字段名不一致，
//! 所以这里对 `version` / `new_version` / `draft_version` / `draft_new_version` 逐个尝试，
//! 并把**实际命中的来源**写进 [`DraftVersionInfo::notes`]，便于 VS-05 用真草稿校正字段名。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::schema::{DraftContentHeader, DraftMetaInfoHeader, PlatformHeader};

/// 草稿内容文件名。
pub const DRAFT_CONTENT_FILE: &str = "draft_content.json";

/// 草稿元信息文件名。
pub const DRAFT_META_FILE: &str = "draft_meta_info.json";

/// 探测的完整程度。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DetectionQuality {
    /// 应用版本与 schema 版本都拿到了。
    Complete,
    /// 拿到了一部分（例如只有 schema 版本或只有草稿名）。
    Partial,
    /// 什么都没拿到 —— 必须按「未知版本」处理。
    Unknown,
}

/// 版本支持判定结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VersionSupport {
    /// 在支持矩阵白名单内：可以正常投影。
    Supported,
    /// 降级支持：可以投影但必须提示用户（只读预览 / 只能结构判断）。
    Degraded,
    /// 明确不在白名单内：拒绝写入，只做只读守护（提示用户，不崩溃）。
    Unsupported,
    /// 探测不到版本：**不得假定支持**，按只读守护 + 提示处理。
    Unknown,
}

/// 一次草稿版本探测的结果。
///
/// 这是**取证友好的结构**（VS-06）：读到了哪些文件、命中了哪个字段、有什么异常，
/// 全部记录下来，方便现场复现"为什么这台机器说版本未知"。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftVersionInfo {
    /// 被探测的草稿目录。
    pub draft_dir: PathBuf,
    /// 草稿 id（若探测到）。
    pub draft_id: Option<String>,
    /// 草稿名（若探测到）。
    pub draft_name: Option<String>,
    /// **决定兼容性的应用版本**（优先取 `last_modified_platform.app_version`）。
    pub app_version: Option<String>,
    /// `draft_content.json` 的 schema 版本（剪映用它决定能否打开）。
    pub content_schema_version: Option<String>,
    /// `draft_content.json` 的 `new_version`。
    pub new_version: Option<String>,
    /// `draft_meta_info.json` 里的版本字段（字段名随剪映版本变化）。
    pub meta_schema_version: Option<String>,
    /// 探测完整程度。
    pub quality: DetectionQuality,
    /// 中文可读的说明（缺什么、命中哪个字段、哪里解析失败）。
    pub notes: Vec<String>,
    /// 实际成功读取的文件（取证）。
    pub source_files: Vec<String>,
}

impl DraftVersionInfo {
    /// 构造一个「未知版本」结果（不报错：这是探测的正常结局之一）。
    #[must_use]
    pub fn unknown(draft_dir: &Path, reason: impl Into<String>) -> Self {
        Self {
            draft_dir: draft_dir.to_path_buf(),
            draft_id: None,
            draft_name: None,
            app_version: None,
            content_schema_version: None,
            new_version: None,
            meta_schema_version: None,
            quality: DetectionQuality::Unknown,
            notes: vec![reason.into()],
            source_files: Vec::new(),
        }
    }

    /// 是否探测到了可用于判定兼容性的版本。
    #[must_use]
    pub const fn is_known(&self) -> bool {
        self.app_version.is_some() || self.content_schema_version.is_some()
    }

    /// 面向用户的中文版本描述。
    #[must_use]
    pub fn display_version(&self) -> String {
        match (&self.app_version, &self.content_schema_version) {
            (Some(app), Some(schema)) => format!("剪映 {app}（草稿 schema {schema}）"),
            (Some(app), None) => format!("剪映 {app}（草稿 schema 未知）"),
            (None, Some(schema)) => format!("剪映版本未知（草稿 schema {schema}）"),
            (None, None) => "剪映版本未知".to_string(),
        }
    }
}

/// 支持矩阵（WS4-07）。**白名单制**：不在名单内的一律不算支持。
///
/// 真实矩阵由 VS-05 的版本回归流程维护（每个支持版本 + 每个候选新版本一份投影打开报告），
/// 本结构只是它的代码形态。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupportMatrix {
    /// 前缀白名单：命中即「支持」。
    pub supported_prefixes: Vec<String>,
    /// 前缀名单：命中即「降级支持」（需要提示）。
    pub degraded_prefixes: Vec<String>,
}

impl SupportMatrix {
    /// 阶段 0 的最小矩阵。
    ///
    /// **刻意留得极窄**：只有一档人工验证过的版本算支持，其它前缀（含未来版本）一律
    /// `Unsupported`/`Degraded`。理由：把没验证过的版本写成"支持"，等于把打不开草稿的
    /// 风险转嫁给剪辑师（WS4-07 判据是"未支持版本降级为提示而非崩溃"，不是"多写几个版本号"）。
    #[must_use]
    pub fn stage0() -> Self {
        Self {
            supported_prefixes: vec!["5.9".to_string()],
            degraded_prefixes: vec!["5.".to_string()],
        }
    }

    /// 判定某个应用版本的支持级别。`None`（探测不到）→ [`VersionSupport::Unknown`]。
    #[must_use]
    pub fn classify(&self, app_version: Option<&str>) -> VersionSupport {
        let Some(version) = app_version.map(str::trim).filter(|v| !v.is_empty()) else {
            return VersionSupport::Unknown;
        };
        if self
            .supported_prefixes
            .iter()
            .any(|prefix| version.starts_with(prefix.as_str()))
        {
            return VersionSupport::Supported;
        }
        if self
            .degraded_prefixes
            .iter()
            .any(|prefix| version.starts_with(prefix.as_str()))
        {
            return VersionSupport::Degraded;
        }
        VersionSupport::Unsupported
    }
}

impl Default for SupportMatrix {
    fn default() -> Self {
        Self::stage0()
    }
}

/// 用阶段 0 矩阵判定探测结果的支持级别。
#[must_use]
pub fn classify_support(info: &DraftVersionInfo) -> VersionSupport {
    classify_support_with(info, &SupportMatrix::stage0())
}

/// 用给定矩阵判定探测结果的支持级别。
#[must_use]
pub fn classify_support_with(info: &DraftVersionInfo, matrix: &SupportMatrix) -> VersionSupport {
    matrix.classify(info.app_version.as_deref())
}

/// 给 UI 的中文处置建议（降级必须可见，且要告诉用户"接下来会怎样"）。
#[must_use]
pub fn support_hint(support: VersionSupport) -> &'static str {
    match support {
        VersionSupport::Supported => "该剪映版本在支持矩阵内，可以正常投影。",
        VersionSupport::Degraded => {
            "该剪映版本为降级支持：可以投影，但请按只读预览使用，并核对时间码与素材路径。"
        }
        VersionSupport::Unsupported => {
            "该剪映版本不在支持矩阵内：不写入草稿（只读守护），请先用投影打开矩阵验证后再开放。"
        }
        VersionSupport::Unknown => {
            "无法确定剪映版本：按只读守护处理，请确认草稿目录是否正确，或先用剪映打开一次该草稿。"
        }
    }
}

/// 探测草稿目录里的剪映版本 / schema 版本。
///
/// 设计条目：WS4-07。**永不 `Result`**：文件缺失、文件损坏都只是"探测到的信息少一些"，
/// 全部记进 [`DraftVersionInfo::notes`]，让调用方决定怎么提示用户。
#[must_use]
pub fn detect_draft_version(draft_dir: &Path) -> DraftVersionInfo {
    let content_path = draft_dir.join(DRAFT_CONTENT_FILE);
    let meta_path = draft_dir.join(DRAFT_META_FILE);

    let mut notes: Vec<String> = Vec::new();
    let mut source_files: Vec<String> = Vec::new();

    let content = match read_content_header(&content_path) {
        Ok(header) => {
            source_files.push(DRAFT_CONTENT_FILE.to_string());
            Some(header)
        }
        Err(reason) => {
            notes.push(format!("{DRAFT_CONTENT_FILE}：{reason}"));
            None
        }
    };
    let meta = match read_meta_header(&meta_path) {
        Ok(header) => {
            source_files.push(DRAFT_META_FILE.to_string());
            Some(header)
        }
        Err(reason) => {
            notes.push(format!("{DRAFT_META_FILE}：{reason}"));
            None
        }
    };

    let content = content.unwrap_or_default();
    let meta = meta.unwrap_or_default();

    // 应用版本：最后修改的平台信息最能代表"当前 schema 由哪个版本写出"。
    let app_version = content
        .last_modified_platform
        .as_ref()
        .and_then(platform_app_version)
        .or_else(|| content.platform.as_ref().and_then(platform_app_version));
    if app_version.is_some() {
        notes.push("应用版本取自 draft_content.json 的平台信息".to_string());
    }

    let content_schema_version = content.version.as_ref().and_then(value_to_text);
    let meta_schema_version = meta
        .draft_version
        .as_ref()
        .and_then(value_to_text)
        .or_else(|| meta.draft_new_version.clone());
    if meta_schema_version.is_some() {
        notes.push(
            "版本来自 draft_meta_info.json（字段名随剪映版本变化，需 VS-05 校正）".to_string(),
        );
    }

    let draft_id = meta.draft_id.clone().or_else(|| content.id.clone());
    let draft_name = meta.draft_name.clone().or_else(|| content.name.clone());

    let quality = match (
        app_version.is_some() || content_schema_version.is_some(),
        draft_id.is_some() || draft_name.is_some() || meta_schema_version.is_some(),
    ) {
        (true, true) => DetectionQuality::Complete,
        (true, false) => DetectionQuality::Partial,
        (false, true) => DetectionQuality::Partial,
        (false, false) => DetectionQuality::Unknown,
    };

    if quality == DetectionQuality::Unknown && notes.is_empty() {
        notes.push("草稿目录里没有可读的版本信息".to_string());
    }

    DraftVersionInfo {
        draft_dir: draft_dir.to_path_buf(),
        draft_id,
        draft_name,
        app_version,
        content_schema_version,
        new_version: content.new_version.clone(),
        meta_schema_version,
        quality,
        notes,
        source_files,
    }
}

/// 读 `draft_content.json` 的宽容头。
///
/// # Errors
/// 返回中文可读的原因字符串（文件不存在 / 解析失败），**不是** panic 理由。
pub fn read_content_header(path: &Path) -> Result<DraftContentHeader, String> {
    let file =
        std::fs::File::open(path).map_err(|err| format!("无法打开（{:?}）：{err}", err.kind()))?;
    serde_json::from_reader::<_, DraftContentHeader>(std::io::BufReader::new(file))
        .map_err(|err| format!("不是可解析的剪映草稿 JSON：{err}"))
}

/// 读 `draft_meta_info.json` 的宽容头。
///
/// # Errors
/// 同 [`read_content_header`]。
pub fn read_meta_header(path: &Path) -> Result<DraftMetaInfoHeader, String> {
    let file =
        std::fs::File::open(path).map_err(|err| format!("无法打开（{:?}）：{err}", err.kind()))?;
    serde_json::from_reader::<_, DraftMetaInfoHeader>(std::io::BufReader::new(file))
        .map_err(|err| format!("不是可解析的剪映草稿 JSON：{err}"))
}

fn platform_app_version(platform: &PlatformHeader) -> Option<String> {
    platform
        .app_version
        .clone()
        .filter(|version| !version.trim().is_empty())
}

/// 剪映的版本字段有时是数字、有时是字符串，统一转文本；其它形态返回 `None`。
fn value_to_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.trim().is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("draftlink-jianying-{tag}-{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        dir
    }

    #[test]
    fn missing_draft_dir_is_unknown_not_error() {
        let dir = std::env::temp_dir().join("draftlink-jianying-does-not-exist-xyz");
        let info = detect_draft_version(&dir);
        assert_eq!(info.quality, DetectionQuality::Unknown);
        assert!(!info.is_known());
        assert!(!info.notes.is_empty(), "未知必须给出可读原因");
        assert_eq!(
            classify_support(&info),
            VersionSupport::Unknown,
            "探测不到版本时不得假定支持"
        );
    }

    #[test]
    fn reads_real_files_and_reports_version() {
        let dir = temp_dir("version");
        let content = r#"{
          "version": 360000,
          "new_version": "11.0.0",
          "id": "draft-uuid-1",
          "name": "我的片子",
          "fps": 29.970030,
          "last_modified_platform": { "app_version": "5.9.0", "os": "windows" },
          "materials": { "videos": [] },
          "tracks": []
        }"#;
        let meta = r#"{
          "draft_id": "draft-uuid-1",
          "draft_name": "我的片子",
          "draft_version": "5.9.0"
        }"#;
        assert!(std::fs::write(dir.join(DRAFT_CONTENT_FILE), content).is_ok());
        assert!(std::fs::write(dir.join(DRAFT_META_FILE), meta).is_ok());

        let info = detect_draft_version(&dir);
        assert_eq!(info.app_version.as_deref(), Some("5.9.0"));
        assert_eq!(info.content_schema_version.as_deref(), Some("360000"));
        assert_eq!(info.new_version.as_deref(), Some("11.0.0"));
        assert_eq!(info.draft_name.as_deref(), Some("我的片子"));
        assert_eq!(info.quality, DetectionQuality::Complete);
        assert_eq!(info.source_files.len(), 2);
        assert_eq!(classify_support(&info), VersionSupport::Supported);
        assert!(info.display_version().contains("5.9.0"));

        let _ = std::fs::remove_file(dir.join(DRAFT_CONTENT_FILE));
        let _ = std::fs::remove_file(dir.join(DRAFT_META_FILE));
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn corrupt_draft_file_degrades_to_unknown_with_note() {
        let dir = temp_dir("corrupt");
        assert!(std::fs::write(dir.join(DRAFT_CONTENT_FILE), b"{ not json").is_ok());
        let info = detect_draft_version(&dir);
        assert_eq!(info.quality, DetectionQuality::Unknown);
        assert!(
            info.notes
                .iter()
                .any(|note| note.contains(DRAFT_CONTENT_FILE)),
            "解析失败必须留下可读说明：{:?}",
            info.notes
        );
        let _ = std::fs::remove_file(dir.join(DRAFT_CONTENT_FILE));
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn support_matrix_is_whitelist_based() {
        let matrix = SupportMatrix::stage0();
        assert_eq!(matrix.classify(Some("5.9.0")), VersionSupport::Supported);
        assert_eq!(matrix.classify(Some("5.8.2")), VersionSupport::Degraded);
        assert_eq!(
            matrix.classify(Some("6.0.0")),
            VersionSupport::Unsupported,
            "未验证的版本不得被当成支持"
        );
        assert_eq!(matrix.classify(None), VersionSupport::Unknown);
        assert_eq!(matrix.classify(Some("  ")), VersionSupport::Unknown);
    }
}
