//! **真实剪映环境的探测**（WS4-07 / `known-gaps.md` 的 **G-47**，B3/IT11）。
//!
//! 上一轮的投影出口要调用方**自己给草稿目录**；而"剪映装在哪、草稿放在哪、装的是哪个版本"
//! 这三件事本来是可以问出来的。本模块就做这件事 —— 而且**每一处格式都是量出来的**，
//! 不是按直觉写的（本机实测：剪映 9.5.0，用户数据目录
//! `%LOCALAPPDATA%\JianyingPro\User Data`）。
//!
//! # 实测到的三处格式（都写进了判据）
//!
//! | 位置 | 内容 | 坑 |
//! |---|---|---|
//! | `Config/globalSetting` | `[General]` 段里 `currentCustomDraftPath=D:\\jianying\\JianyingPro Drafts` | **反斜杠是双写的**（文件里真的是两个）⇒ 必须反转义，否则得到的路径**不存在**（有判据：解析出来的路径必须真的在盘上） |
//! | `Config/updateInfo` | `9.5.0_lastTimeShow=…` | 版本号藏在**键名**里（键名以 `_lastTimeShow` 结尾）—— 这是配置产物里的**推断**，不是权威值 |
//! | `Projects/com.lveditor.draft/root_meta_info.json` | 明文 JSON，`all_draft_store[]` 里每个草稿带 `draft_id` / `draft_name` / `draft_fold_path` / `draft_json_file` / `tm_duration` | 这是**唯一**可靠的"有哪些草稿"的明文来源（见下） |
//!
//! # 一条必须写明的现实（本机实测，2026 年的剪映 9.5.0）
//!
//! **`draft_content.json` 与 `draft_meta_info.json` 是加密的**（内容是 base64 形态的密文，
//! 不是 JSON）⇒ [`crate::version::detect_draft_version`] 读不出 schema 版本。
//! 因此本模块提供 [`classify_draft_content`]，把"读不出"分成两种**后果完全不同**的情形：
//!
//! - [`DraftContentKind::PlainJson`]：明文 JSON，schema 可读、投影可自证；
//! - [`DraftContentKind::Opaque`]：**加密/不透明** —— 我们不能读、也不能假装读过；
//!   这时**本机装的是哪个版本**（[`JianyingEnv::app_version`]）就成了唯一可用的判据来源，
//!   于是"按只读守护并要求人工确认"是一条**有依据的**决定，而不是一句"未知"。
//!
//! # 诚实边界（写给下一个改这里的人）
//!
//! - **只认 Windows 的布局**（`%LOCALAPPDATA%\JianyingPro\User Data`）；macOS 的布局不同，
//!   本模块**显式返回 `None`** 而不是猜一个路径（[`detect_env`] 的文档里写明）；
//! - **版本是配置里的推断**：`shortcutConfictVersion` / `<版号>_lastTimeShow` 都可能随剪映
//!   改版而消失 ⇒ 读不出就是 `None`（**不猜**），并把用到的来源记进 [`JianyingEnv::notes`]；
//! - **本模块只读**：一行都不写剪映的目录（那是它的地盘，见 `jianying_bridge` 的布局纪律）。

use std::path::{Path, PathBuf};

/// 剪映在 `%LOCALAPPDATA%` 下的目录名。
pub const JIANYING_LOCAL_DIR: &str = "JianyingPro";

/// 用户数据目录（相对剪映目录）。
pub const USER_DATA_DIR: &str = "User Data";

/// 全局设置文件（相对用户数据目录；**反斜杠在文件里是双写的**）。
pub const GLOBAL_SETTING_FILE: &str = "Config/globalSetting";

/// 更新信息文件（版本号藏在键名里）。
pub const UPDATE_INFO_FILE: &str = "Config/updateInfo";

/// 草稿索引（明文 JSON，`all_draft_store[]`）。
pub const DRAFT_INDEX_FILE: &str = "Projects/com.lveditor.draft/root_meta_info.json";

/// 默认草稿根（没有自定义路径时剪映自己用的位置）。
pub const DEFAULT_DRAFT_ROOT: &str = "Projects/com.lveditor.draft";

/// 草稿内容文件名（与 `crate::version::DRAFT_CONTENT_FILE` 同一个约定）。
pub const CONTENT_FILE: &str = "draft_content.json";

/// 草稿目录是从哪来的（**看得见**：命中不同来源意味着不同的可信度）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftRootSource {
    /// 用户在剪映里配置的自定义草稿位置（`currentCustomDraftPath`）。
    Configured,
    /// 草稿索引里的 `root_path` / `draft_root_path`。
    DraftIndex,
    /// 默认位置（`Projects/com.lveditor.draft`）。
    Default,
}

/// 探测到的草稿根。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftRoot {
    /// 目录路径（**保证存在**；不存在的候选不会被选中）。
    pub path: PathBuf,
    /// 这个路径是从哪来的。
    pub source: DraftRootSource,
    /// 配置里写了、但**目录不在**的路径（`None` = 没这回事）。
    ///
    /// 单独留着它是为了能对用户说清"你配置的草稿目录不在了，我退回了默认位置" ——
    /// 静默退回会让用户以为"我的草稿被删了"。
    pub configured_missing: Option<PathBuf>,
}

/// 草稿内容的可读性 —— **它决定"能不能自证"**，因此必须分类而不是笼统地"未知"。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftContentKind {
    /// 明文 JSON（首字节是 `{`）：schema 可读。
    PlainJson,
    /// 不透明（加密/二进制）：我们读不出 schema，**不能假装读过**。
    Opaque,
    /// 文件不存在。
    Missing,
}

/// 草稿索引里的一条草稿。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftEntry {
    /// 草稿 id（剪映的 UUID）。
    pub draft_id: String,
    /// 草稿名（用户看到的）。
    pub name: String,
    /// 草稿目录（索引里给的绝对路径）。
    pub fold_path: Option<PathBuf>,
    /// `draft_content.json` 的路径。
    pub json_file: Option<PathBuf>,
    /// 时长（微秒，索引给的 `tm_duration`）。
    pub duration_us: Option<u64>,
}

/// 一次环境探测的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JianyingEnv {
    /// 用户数据目录。
    pub user_data: PathBuf,
    /// 本机剪映版本（**从配置推断**；读不出就是 `None`）。
    pub app_version: Option<String>,
    /// 草稿根（没有可用目录时为 `None`）。
    pub drafts_root: Option<DraftRoot>,
    /// 草稿索引里的草稿（按索引顺序）。
    pub drafts: Vec<DraftEntry>,
    /// 用到了哪些来源、哪些读不出来（**可见**）。
    pub notes: Vec<String>,
}

impl JianyingEnv {
    /// 草稿数。
    #[must_use]
    pub fn draft_count(&self) -> usize {
        self.drafts.len()
    }

    /// 一句话摘要（UI 与日志用）。
    #[must_use]
    pub fn summary(&self) -> String {
        let version = self.app_version.as_deref().unwrap_or("版本未知");
        let root = self
            .drafts_root
            .as_ref()
            .map(|root| root.path.display().to_string())
            .unwrap_or_else(|| "草稿目录未知".to_string());
        format!(
            "剪映 {version} · 草稿目录 {root} · {} 个草稿",
            self.draft_count()
        )
    }
}

/// 用户数据目录（纯函数：`<local_app_data>/JianyingPro/User Data`）。
#[must_use]
pub fn user_data_under(local_app_data: &Path) -> PathBuf {
    local_app_data.join(JIANYING_LOCAL_DIR).join(USER_DATA_DIR)
}

/// 探测本机剪映环境（`%LOCALAPPDATA%`）。
///
/// **找不到用户数据目录就返回 `None`**（没有装 / 装在别处 / 不是 Windows）——
/// 不猜路径、不返回一个空壳结构。
#[must_use]
pub fn detect_env() -> Option<JianyingEnv> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    if local.is_empty() {
        return None;
    }
    detect_env_in(Path::new(&local))
}

/// 在给定的 `%LOCALAPPDATA%` 下探测（判据直接喂合成目录树，不依赖本机）。
#[must_use]
pub fn detect_env_in(local_app_data: &Path) -> Option<JianyingEnv> {
    let user_data = user_data_under(local_app_data);
    if !user_data.is_dir() {
        return None;
    }
    let mut notes = Vec::new();
    let app_version = match read_app_version(&user_data) {
        Some((version, source)) => {
            notes.push(format!("本机剪映版本从 {source} 推断：{version}"));
            Some(version)
        }
        None => {
            notes.push("读不出本机剪映版本（配置里的版本键都没有）".to_string());
            None
        }
    };
    let drafts_root = read_draft_root(&user_data);
    if let Some(root) = &drafts_root {
        if let Some(missing) = &root.configured_missing {
            notes.push(format!(
                "配置里的草稿目录不存在（{}），已退回 {}",
                missing.display(),
                root.path.display()
            ));
        }
    } else {
        notes.push("没有可用的草稿目录".to_string());
    }
    let drafts = read_draft_index(&user_data);
    if !drafts.is_empty() {
        notes.push(format!("草稿索引里有 {} 个草稿", drafts.len()));
    }
    Some(JianyingEnv {
        user_data,
        app_version,
        drafts_root,
        drafts,
        notes,
    })
}

/// 从配置里读本机剪映版本（**推断**，因此把来源一起返回）。
///
/// 顺序（先权威后凑合）：① `globalSetting` 的 `shortcutConfictVersion`；
/// ② `updateInfo` 里形如 `<版号>_lastTimeShow` 的键名。
#[must_use]
pub fn read_app_version(user_data: &Path) -> Option<(String, &'static str)> {
    if let Ok(text) = std::fs::read_to_string(user_data.join(GLOBAL_SETTING_FILE)) {
        if let Some(value) = read_ini_value(&text, "General", "shortcutConfictVersion") {
            if looks_like_version(&value) {
                return Some((value, "Config/globalSetting"));
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string(user_data.join(UPDATE_INFO_FILE)) {
        if let Some(version) = version_from_key_suffix(&text, "_lastTimeShow") {
            return Some((version, "Config/updateInfo"));
        }
    }
    None
}

/// 形如 `9.5.0` 的版本号（数字点分，至少两段）。
#[must_use]
pub fn looks_like_version(text: &str) -> bool {
    let parts: Vec<&str> = text.trim().split('.').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

/// 从"键名带后缀"的 ini 里抽版本号（`9.5.0_lastTimeShow=…` ⇒ `9.5.0`）。
#[must_use]
pub fn version_from_key_suffix(text: &str, suffix: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, _value)) = line.split_once('=') else {
            continue;
        };
        let Some(prefix) = key.trim().strip_suffix(suffix) else {
            continue;
        };
        if looks_like_version(prefix) {
            return Some(prefix.trim().to_string());
        }
    }
    None
}

/// 从 ini 文本里读一个键（只认段名匹配的那一段；值去掉首尾空白与成对引号）。
///
/// **反斜杠按实测约定反转义**：文件里写的是 `\\`，真实路径是 `\`（见模块文档）。
///
/// 值会**去掉首尾空白**（ini 的常规约定）。这条约定有一个已知的边界：路径段
/// **以空格结尾**时会被改掉 —— Windows 自己也不允许可靠地创建这种目录（尾随空格会被
/// 系统吃掉），所以这里不特殊处理，但写在文档里而不是留白。
#[must_use]
pub fn read_ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut current = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current = line
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .to_string();
            continue;
        }
        if current != section {
            continue;
        }
        let Some((found_key, value)) = line.split_once('=') else {
            continue;
        };
        if found_key.trim() != key {
            continue;
        }
        let value = value.trim().trim_matches('"');
        if value.is_empty() {
            return None;
        }
        return Some(unescape_ini_path(value));
    }
    None
}

/// ini 值的反转义：`\\` → `\`（**本机实测的约定**，单写的 `\` 原样保留）。
#[must_use]
pub fn unescape_ini_path(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                if next == '\\' {
                    out.push('\\');
                    continue;
                }
                out.push('\\');
                out.push(next);
                continue;
            }
            out.push('\\');
            continue;
        }
        out.push(ch);
    }
    out
}

/// 探测草稿根：**配置 → 索引 → 默认**，且只接受**真的存在**的目录。
#[must_use]
pub fn read_draft_root(user_data: &Path) -> Option<DraftRoot> {
    let mut configured_missing = None;
    if let Ok(text) = std::fs::read_to_string(user_data.join(GLOBAL_SETTING_FILE)) {
        if let Some(value) = read_ini_value(&text, "General", "currentCustomDraftPath") {
            let path = PathBuf::from(&value);
            if path.is_dir() {
                return Some(DraftRoot {
                    path,
                    source: DraftRootSource::Configured,
                    configured_missing: None,
                });
            }
            configured_missing = Some(path);
        }
    }
    for candidate in index_roots(user_data) {
        if candidate.is_dir() {
            return Some(DraftRoot {
                path: candidate,
                source: DraftRootSource::DraftIndex,
                configured_missing: configured_missing.clone(),
            });
        }
    }
    let fallback = user_data.join(DEFAULT_DRAFT_ROOT);
    if fallback.is_dir() {
        return Some(DraftRoot {
            path: fallback,
            source: DraftRootSource::Default,
            configured_missing,
        });
    }
    None
}

/// 从草稿索引里取 `root_path` / `draft_root_path`（去重、保序）。
fn index_roots(user_data: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let Some(value) = read_json(&user_data.join(DRAFT_INDEX_FILE)) else {
        return roots;
    };
    if let Some(root) = value
        .get("root_path")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
    {
        roots.push(root);
    }
    if let Some(store) = value
        .get("all_draft_store")
        .and_then(serde_json::Value::as_array)
    {
        for entry in store {
            for key in ["draft_root_path"] {
                if let Some(text) = entry.get(key).and_then(serde_json::Value::as_str) {
                    let path = PathBuf::from(text);
                    if !roots.contains(&path) {
                        roots.push(path);
                    }
                }
            }
        }
    }
    roots.retain(|path| !path.as_os_str().is_empty());
    roots
}

/// 读草稿索引（明文 JSON）里的草稿清单。读不出就返回空表（**不报错**：探测失败不是错误）。
#[must_use]
pub fn read_draft_index(user_data: &Path) -> Vec<DraftEntry> {
    let Some(value) = read_json(&user_data.join(DRAFT_INDEX_FILE)) else {
        return Vec::new();
    };
    let Some(store) = value
        .get("all_draft_store")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut drafts = Vec::new();
    for entry in store {
        let draft_id = json_text(entry, "draft_id");
        let name = json_text(entry, "draft_name");
        let fold_path = json_text(entry, "draft_fold_path").map(PathBuf::from);
        let json_file = json_text(entry, "draft_json_file").map(PathBuf::from);
        let duration_us = entry.get("tm_duration").and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_i64().and_then(|n| u64::try_from(n).ok()))
                .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        });
        // 一条记录至少要有一个能认出来的字段；否则它是空对象，不该被当成草稿。
        if draft_id.is_none() && name.is_none() && fold_path.is_none() {
            continue;
        }
        drafts.push(DraftEntry {
            draft_id: draft_id.unwrap_or_default(),
            name: name.unwrap_or_default(),
            fold_path,
            json_file,
            duration_us,
        });
    }
    drafts
}

/// 判断某个草稿目录的 `draft_content.json` 是明文还是**不透明**（加密）。
///
/// **这条分类是"能不能自证"的分水岭**：加密草稿读不出 schema，投影的"打开成功率"
/// 就无法自证 ⇒ 调用方必须按只读守护处理（见模块文档）。
#[must_use]
pub fn classify_draft_content(draft_dir: &Path) -> DraftContentKind {
    let path = draft_dir.join(CONTENT_FILE);
    let Ok(bytes) = std::fs::read(&path) else {
        return DraftContentKind::Missing;
    };
    // 跳过 UTF-8 BOM 与前置空白后，明文 JSON 必须从 `{` 或 `[` 开始。
    let mut index = 0usize;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        index = 3;
    }
    while let Some(byte) = bytes.get(index) {
        if byte.is_ascii_whitespace() {
            index = index.saturating_add(1);
        } else {
            break;
        }
    }
    match bytes.get(index) {
        Some(b'{') | Some(b'[') => DraftContentKind::PlainJson,
        Some(_) => DraftContentKind::Opaque,
        None => DraftContentKind::Missing,
    }
}

/// 草稿根下**看起来是草稿**的子目录（含 `draft_content.json`），按名字排序。
#[must_use]
pub fn draft_dirs_in(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.join(CONTENT_FILE).is_file())
        .collect();
    dirs.sort();
    dirs
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn json_text(value: &serde_json::Value, key: &str) -> Option<String> {
    let text = value.get(key)?.as_str()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "draftlink-env-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// 造一棵假的"用户数据目录"（`Config/...`、`Projects/...`）。
    fn fake_user_data(root: &Path, global_setting: &str, index: &str) -> PathBuf {
        let user_data = root.join(JIANYING_LOCAL_DIR).join(USER_DATA_DIR);
        std::fs::create_dir_all(user_data.join("Config")).expect("建 Config");
        std::fs::create_dir_all(user_data.join("Projects/com.lveditor.draft"))
            .expect("建 Projects");
        std::fs::write(user_data.join(GLOBAL_SETTING_FILE), global_setting)
            .expect("写 globalSetting");
        std::fs::write(user_data.join(DRAFT_INDEX_FILE), index).expect("写 root_meta_info");
        user_data
    }

    /// ini 解析：段必须匹配、值去引号、**反斜杠按实测约定反转义**、空值算没有。
    #[test]
    fn ini_values_are_unescaped_and_scoped_to_their_section() {
        let text = "[General]\ncurrentCustomDraftPath=D:\\\\jianying\\\\JianyingPro Drafts\nempty=\nquoted=\"C:\\\\x\"\n[Other]\ncurrentCustomDraftPath=wrong\n";
        assert_eq!(
            read_ini_value(text, "General", "currentCustomDraftPath").as_deref(),
            Some("D:\\jianying\\JianyingPro Drafts"),
            "反斜杠在文件里是双写的 ⇒ 必须反转义成单写"
        );
        assert_eq!(
            read_ini_value(text, "General", "empty"),
            None,
            "空值等于没有"
        );
        assert_eq!(
            read_ini_value(text, "General", "quoted").as_deref(),
            Some("C:\\x"),
            "成对引号要去掉"
        );
        assert_eq!(
            read_ini_value(text, "Other", "currentCustomDraftPath").as_deref(),
            Some("wrong"),
            "同名键在不同段里互不影响"
        );
        assert_eq!(
            read_ini_value(text, "Missing", "currentCustomDraftPath"),
            None
        );
        // 单写的反斜杠原样保留（我们只反转义实测到的约定）。
        assert_eq!(unescape_ini_path("a\\b"), "a\\b");
        assert_eq!(unescape_ini_path("a\\\\b"), "a\\b");
        assert_eq!(unescape_ini_path("tail\\"), "tail\\");
    }

    /// **已知边界（显式断言，而不是假装没有）**：路径段以空格结尾时会被去空白改掉。
    ///
    /// Windows 自己也不允许可靠地创建这种目录（尾随空格会被系统吃掉），因此这里不特殊处理；
    /// 但把边界写成判据，将来谁想"支持尾随空格"就必须先改这条。
    #[test]
    fn trimming_is_a_known_boundary_for_trailing_spaces() {
        let text = "[General]\ncurrentCustomDraftPath=C:\\\\a b \\\\c \n";
        assert_eq!(
            read_ini_value(text, "General", "currentCustomDraftPath").as_deref(),
            Some("C:\\a b \\c"),
            "首尾空白会被去掉（段内部与段之间的空格保留）"
        );
    }

    /// 版本号：从键名后缀取，且必须长得像版本号。
    #[test]
    fn the_app_version_comes_from_measured_config_shapes() {
        let update = "[General]\n9.5.0_lastTimeShow=@DateTime(x)\njoinBeta=true\n";
        assert_eq!(
            version_from_key_suffix(update, "_lastTimeShow").as_deref(),
            Some("9.5.0")
        );
        assert_eq!(
            version_from_key_suffix("[General]\nfoo=1\n", "_lastTimeShow"),
            None
        );
        assert!(looks_like_version("9.5.0"));
        assert!(looks_like_version("5.9"));
        assert!(!looks_like_version("beta"));
        assert!(!looks_like_version("9."));
        assert!(!looks_like_version(""));
        assert!(!looks_like_version("9.5.x"));

        let dir = temp_dir("version");
        let user_data = fake_user_data(
            &dir,
            "[General]\nshortcutConfictVersion=9.5.0\n",
            r#"{"all_draft_store":[],"root_path":""}"#,
        );
        let (version, source) = read_app_version(&user_data).expect("版本");
        assert_eq!(version, "9.5.0");
        assert_eq!(source, "Config/globalSetting");
        // 去掉 globalSetting 的版本键 ⇒ 退到 updateInfo 的键名形状。
        std::fs::write(user_data.join(GLOBAL_SETTING_FILE), "[General]\nfoo=1\n").expect("改写");
        std::fs::write(user_data.join(UPDATE_INFO_FILE), update).expect("写 updateInfo");
        let (version, source) = read_app_version(&user_data).expect("退路");
        assert_eq!(version, "9.5.0");
        assert_eq!(source, "Config/updateInfo");
        // 两处都没有 ⇒ None（**不猜**）。
        std::fs::write(user_data.join(UPDATE_INFO_FILE), "[General]\nfoo=1\n").expect("改写");
        assert_eq!(read_app_version(&user_data), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 草稿根：配置优先、**只接受存在的目录**、配置失效时退回并把失效路径留住。
    #[test]
    fn the_draft_root_prefers_the_configured_path_and_only_accepts_existing_dirs() {
        let dir = temp_dir("root");
        let configured = dir.join("custom drafts");
        std::fs::create_dir_all(&configured).expect("建自定义草稿目录");
        let configured_escaped = configured.display().to_string().replace('\\', "\\\\");
        let index = r#"{"all_draft_store":[],"root_path":"","draft_ids":0}"#;
        let user_data = fake_user_data(
            &dir,
            &format!("[General]\ncurrentCustomDraftPath={configured_escaped}\n"),
            index,
        );
        let root = read_draft_root(&user_data).expect("配置的目录存在时必须选它");
        assert_eq!(root.source, DraftRootSource::Configured);
        assert_eq!(root.path, configured);
        assert_eq!(root.configured_missing, None);

        // 配置写了一个**不存在**的目录 ⇒ 退回索引里的 root_path，并把失效路径留住。
        let indexed = dir.join("indexed drafts");
        std::fs::create_dir_all(&indexed).expect("建索引草稿目录");
        let indexed_text = indexed.display().to_string();
        let index = format!(
            r#"{{"all_draft_store":[],"root_path":"{}"}}"#,
            indexed_text.replace('\\', "/")
        );
        let user_data = fake_user_data(
            &dir,
            "[General]\ncurrentCustomDraftPath=D:\\\\gone\\\\nowhere\n",
            &index,
        );
        let root = read_draft_root(&user_data).expect("索引里的路径存在时用它");
        assert_eq!(root.source, DraftRootSource::DraftIndex);
        assert_eq!(root.path, indexed);
        assert_eq!(
            root.configured_missing.as_deref(),
            Some(Path::new("D:\\gone\\nowhere")),
            "配置失效这件事必须可见（否则用户会以为草稿被删了）"
        );

        // 索引也失效 ⇒ 退回默认目录。
        let user_data = fake_user_data(
            &dir,
            "[General]\ncurrentCustomDraftPath=D:\\\\gone\\\\nowhere\n",
            r#"{"all_draft_store":[],"root_path":"D:/also/gone"}"#,
        );
        let root = read_draft_root(&user_data).expect("默认目录存在");
        assert_eq!(root.source, DraftRootSource::Default);
        assert_eq!(root.path, user_data.join(DEFAULT_DRAFT_ROOT));

        // 三个都没有 ⇒ None（**不猜**）。
        std::fs::remove_dir_all(user_data.join(DEFAULT_DRAFT_ROOT)).expect("删默认目录");
        assert_eq!(read_draft_root(&user_data), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 草稿索引：字段缺失/空串都不算数；空对象不算草稿。
    #[test]
    fn the_draft_index_reports_what_is_really_there() {
        let dir = temp_dir("index");
        let index = r#"{
            "all_draft_store": [
                {"draft_id":"A-1","draft_name":"片子 1","draft_fold_path":"D:/d/1","draft_json_file":"D:/d/1/draft_content.json","tm_duration":195500000},
                {"draft_id":"A-2","draft_name":"","draft_fold_path":"","tm_duration":"42"},
                {"draft_id":"","draft_name":"","tm_duration":1},
                {"draft_id":"A-3","draft_name":"片子 3","tm_duration":-5}
            ],
            "root_path": "D:/d"
        }"#;
        let user_data = fake_user_data(&dir, "[General]\n", index);
        let drafts = read_draft_index(&user_data);
        assert_eq!(drafts.len(), 3, "空对象不算草稿；字段空串按缺失处理");
        let first = drafts.first().expect("第一条");
        assert_eq!(first.draft_id, "A-1");
        assert_eq!(first.name, "片子 1");
        assert_eq!(first.duration_us, Some(195_500_000));
        assert_eq!(drafts.get(1).map(|d| d.name.as_str()), Some(""));
        assert_eq!(
            drafts.get(1).and_then(|d| d.duration_us),
            Some(42),
            "字符串数字也认"
        );
        assert_eq!(
            drafts.get(2).and_then(|d| d.duration_us),
            None,
            "负数不算时长"
        );
        // 文件不存在 ⇒ 空表（探测失败不是错误）。
        let empty = read_draft_index(Path::new("D:/definitely/not/here"));
        assert!(empty.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 草稿内容分类：明文 / 加密 / 缺失 —— **这条分类就是"能不能自证"的分水岭**。
    #[test]
    fn draft_content_is_classified_as_plain_opaque_or_missing() {
        let dir = temp_dir("content");
        let plain = dir.join("plain");
        std::fs::create_dir_all(&plain).expect("建目录");
        std::fs::write(plain.join(CONTENT_FILE), br#"{"version":360000}"#).expect("写明文");
        assert_eq!(classify_draft_content(&plain), DraftContentKind::PlainJson);

        // BOM + 前置空白也算明文。
        let bom = dir.join("bom");
        std::fs::create_dir_all(&bom).expect("建目录");
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"\n  {\"a\":1}");
        std::fs::write(bom.join(CONTENT_FILE), &bytes).expect("写 BOM");
        assert_eq!(classify_draft_content(&bom), DraftContentKind::PlainJson);

        // 加密/不透明（本机 9.5.0 的真实形状：base64 密文，不是 JSON）。
        let opaque = dir.join("opaque");
        std::fs::create_dir_all(&opaque).expect("建目录");
        std::fs::write(
            opaque.join(CONTENT_FILE),
            "159ieZj7148XXizAMIRY9jJbiFFvX6hGhb9a07al1d444Xd",
        )
        .expect("写密文");
        assert_eq!(classify_draft_content(&opaque), DraftContentKind::Opaque);

        // 空文件与缺失。
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).expect("建目录");
        std::fs::write(empty.join(CONTENT_FILE), b"   ").expect("写空白");
        assert_eq!(classify_draft_content(&empty), DraftContentKind::Missing);
        assert_eq!(
            classify_draft_content(&dir.join("nope")),
            DraftContentKind::Missing
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 一次完整探测：把三处来源拼起来，摘要里三个事实都在。
    #[test]
    fn a_full_probe_reports_version_root_and_drafts() {
        let dir = temp_dir("full");
        let root = dir.join("drafts");
        std::fs::create_dir_all(root.join("片子 1")).expect("建草稿目录");
        std::fs::write(root.join("片子 1").join(CONTENT_FILE), br#"{"version":1}"#)
            .expect("写草稿内容");
        std::fs::create_dir_all(root.join("不是草稿")).expect("建非草稿目录");
        let escaped = root.display().to_string().replace('\\', "\\\\");
        let index = format!(
            r#"{{"all_draft_store":[{{"draft_id":"A-1","draft_name":"片子 1","draft_fold_path":"{}"}}],"root_path":"{}"}}"#,
            root.display().to_string().replace('\\', "/"),
            root.display().to_string().replace('\\', "/")
        );
        let user_data = fake_user_data(
            &dir,
            &format!("[General]\ncurrentCustomDraftPath={escaped}\nshortcutConfictVersion=9.5.0\n"),
            &index,
        );
        let env = detect_env_in(&dir).expect("探测成功");
        assert_eq!(env.user_data, user_data);
        assert_eq!(env.app_version.as_deref(), Some("9.5.0"));
        assert_eq!(
            env.drafts_root.as_ref().map(|r| r.path.clone()),
            Some(root.clone())
        );
        assert_eq!(env.draft_count(), 1);
        assert!(env.summary().contains("9.5.0"), "{}", env.summary());
        assert!(env.summary().contains("1 个草稿"), "{}", env.summary());
        // 目录扫描只看**真的有 draft_content.json** 的子目录。
        let dirs = draft_dirs_in(&root);
        assert_eq!(dirs.len(), 1, "非草稿目录不算");
        assert_eq!(
            dirs.first()
                .map(|p| p.file_name().map(|n| n.to_string_lossy().to_string())),
            Some(Some("片子 1".to_string()))
        );
        assert_eq!(
            classify_draft_content(&root.join("片子 1")),
            DraftContentKind::PlainJson
        );

        // 没有剪映目录 ⇒ None（不返回空壳）。
        assert!(detect_env_in(&dir.join("no-jianying")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **L2 属性**：任意"看起来像路径"的 ini 值，反转义必须是"写进去再读出来"的逆运算
    /// （因此解析出来的路径与用户配置的那个**逐字符相同**）。
    mod escape_properties {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn escaping_round_trips_for_any_windows_path(
                drive in "[A-Z]",
                // 段的**首尾**不许是空格：ini 值会去首尾空白（见 `read_ini_value` 的文档）。
                segments in proptest::collection::vec(
                    "[A-Za-z0-9\u{4e00}-\u{9fff}][A-Za-z0-9 _\u{4e00}-\u{9fff}]{0,10}",
                    1..4,
                ),
                trailing_slash in any::<bool>(),
            ) {
                let mut path = format!("{drive}:");
                for segment in &segments {
                    path.push('\\');
                    path.push_str(segment);
                }
                if trailing_slash {
                    path.push('\\');
                }
                // 契约：值会去**首尾空白**，因此只保证"不含首尾空白的路径"逐字符往返。
                // 边界本身在 L1 里被显式断言（`trimming_is_a_known_boundary_for_trailing_spaces`）。
                prop_assume!(path.trim() == path);
                // 写进 ini 时双写反斜杠；读出来必须与原始路径逐字符相同。
                let escaped = path.replace('\\', "\\\\");
                let text = format!("[General]\ncurrentCustomDraftPath={escaped}\n");
                let read_back = read_ini_value(&text, "General", "currentCustomDraftPath");
                prop_assert_eq!(read_back.as_deref(), Some(path.as_str()));
            }
        }
    }
}
