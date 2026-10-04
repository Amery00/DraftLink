//! **客户机环境自检**（`draftlink-desktop --self-check`；第 81 轮）。
//!
//! # 它补的是交付流程里"最靠前、也最容易漏"的一步
//!
//! 私有化交付的环境评估（[`docs/process/private-delivery.md`] §2）问五件事：
//! 剪映装了没、草稿目录可写吗、WebView2 在不在、ffmpeg 找不找得到、凭证配没配。
//! 在此之前，这五件事**全靠人看**；而"客户机上少一样东西"恰恰是交付现场最常见的失败 ——
//! 而且它的表现往往是**很久以后**才出现（投影时才知道版本未知、导出时才知道目录只读）。
//!
//! 与服务端那一份（`--self-check`，第 78 轮）**同一条纪律**：不起窗口、不占端口、
//! 不写任何状态；报告=屏幕与日志同一份文本；每条结论都带**该怎么办**；错误用**可区分的退出码**。
//!
//! # 两条刻意的取舍
//!
//! 1. **它是纯函数 + 一次探测**：[`findings`] 只读 [`ClientFacts`]（判据可以喂一份构造的事实），
//!    [`collect_facts`] 是唯一碰系统的地方 —— 否则"某个结论对不对"就只能靠真机上碰运气。
//! 2. **凭证只看"设没设"，绝不看内容**：`DRAFTLINK_ACTOR_SECRET` 的值**一个字都不进报告**
//!    （那段文本会进工单与截图）；判据专门钉住了这一点。

use std::path::{Path, PathBuf};

use draftlink_jianying::{SupportMatrix, VersionSupport};

use crate::startup::{self, Webview2State};

/// 自检发现了**必须改**的问题（与"启动失败"的 70 分开：自检根本没试过启动）。
pub const EXIT_CLIENT_SELF_CHECK_FAILED: i32 = 71;

/// 自检结论的严重度（与服务端那份同一套两档）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// **必须改**：这份环境按下去就是个错的（退出码非 0）。
    Error,
    /// **要人确认**：不是必然错，但有一个具体后果要人点头。
    Warning,
}

/// 一条自检结论：事实 + **该怎么办**（拒绝必须可操作）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// 严重度。
    pub severity: Severity,
    /// 事实（这台机器上到底看到了什么）。
    pub what: String,
    /// 该怎么做。
    pub action: String,
}

impl Finding {
    fn error(what: impl Into<String>, action: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            what: what.into(),
            action: action.into(),
        }
    }

    fn warning(what: impl Into<String>, action: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            what: what.into(),
            action: action.into(),
        }
    }
}

/// 一台客户机上与交付有关的**全部事实**（查不到就是 `None`，不等同于"没有"）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientFacts {
    /// WebView2 运行时的状态（复用启动失败兜底那一套探测）。
    pub webview2: Webview2State,
    /// 看起来有交互式桌面吗（启发式；`None` = 判断不了）。
    pub interactive_desktop: Option<bool>,
    /// 剪映应用版本（探测不到就是 `None` ⇒ 投影会按"版本未知"处理）。
    pub jianying_version: Option<String>,
    /// 剪映草稿根。
    pub drafts_root: Option<PathBuf>,
    /// 草稿根能不能写（`None` = 没有草稿根，无从判断）。
    pub drafts_root_writable: Option<bool>,
    /// 找到的 ffmpeg（`DRAFTLINK_FFMPEG` 或 PATH）。
    pub ffmpeg: Option<PathBuf>,
    /// 找到的 ffprobe（`DRAFTLINK_FFPROBE` 或 PATH）。
    pub ffprobe: Option<PathBuf>,
    /// 有没有设 `DRAFTLINK_ACTOR_SECRET`（**只看设没设**）。
    pub credential_configured: bool,
}

impl ClientFacts {
    /// 剪映的支持级别判定（**与投影器同一个实现**：`SupportMatrix::stage0()`）。
    #[must_use]
    pub fn version_support(&self) -> VersionSupport {
        SupportMatrix::stage0().classify(self.jianying_version.as_deref())
    }

    /// 用户可见的三态名（与 `docs/process/support-matrix.md` §1 一致）。
    #[must_use]
    pub fn version_support_label(&self) -> &'static str {
        match self.version_support() {
            VersionSupport::Supported => "支持",
            VersionSupport::Degraded => "降级",
            VersionSupport::Unsupported | VersionSupport::Unknown => "只读守护",
        }
    }
}

/// **自检判据**（纯函数：只读事实，不碰系统）。
///
/// 六项检查，覆盖交付手册 §2 的那五问 + 一条"这台机器属于支持矩阵的哪一态"。
#[must_use]
pub fn findings(facts: &ClientFacts) -> Vec<Finding> {
    let mut found = Vec::new();

    // ① WebView2：缺了外壳**根本起不来**（这是错误，不是警告）。
    if facts.webview2 == Webview2State::Missing {
        found.push(Finding::error(
            "这台机器上没有 WebView2 运行时：DraftLink 外壳起不来",
            "装 WebView2 Evergreen Runtime（微软官网免费分发），或换一台装过的机器",
        ));
    }

    // ② 剪映与版本判定：与投影器**同一个** SupportMatrix，因此这里的结论就是投影时的结论。
    match &facts.jianying_version {
        None => found.push(Finding::warning(
            "探测不到剪映（没有版本、也没有草稿根）",
            "确认剪映已安装并**至少打开过一次**（草稿索引要存在）；否则投影会按「版本未知」处理 ⇒ 只读守护",
        )),
        Some(version) => match facts.version_support() {
            VersionSupport::Supported => {}
            VersionSupport::Degraded => found.push(Finding::warning(
                format!("剪映 {version} 属于「降级」：可以投影，但必须提示用户（这一版没有逐版本验证过）"),
                "确认这份交付是否允许降级投影；不同意就换成矩阵内「支持」的版本",
            )),
            VersionSupport::Unsupported | VersionSupport::Unknown => found.push(Finding::warning(
                format!(
                    "剪映 {version} 属于「只读守护」：投影会被拒绝（除非显式强投并接受只读预览）"
                ),
                "换用支持矩阵内「支持」的那一版；或按 support-matrix.md §4 跑一次版本回归，把这一版写进矩阵",
            )),
        },
    }

    // ③ 草稿根：**先分"不存在"与"写不进去"** —— 两者都让导出失败，但该做的事完全不同
    //    （前者是"先打开一次剪映"，后者是"改权限/换目录"）。把它们说成同一句话，
    //    现场就会照着错的建议做。本机实测过这一点：沙箱里子进程写不进工作区之外的目录，
    //    而目录本身是存在的 ⇒ 报告必须说清是哪一种。
    match (&facts.drafts_root, facts.drafts_root_writable) {
        (Some(path), _) if !path.is_dir() => found.push(Finding::warning(
            format!("剪映草稿目录不存在：{}", path.display()),
            "先打开一次剪映让它建出草稿目录（或把剪映的草稿位置指到别处）；导出时要写进剪映真正会读的那个目录",
        )),
        (Some(path), Some(false)) => found.push(Finding::error(
            format!("剪映草稿目录写不进去：{}", path.display()),
            "改权限或换草稿目录（草稿要写到剪映真正会读的那个目录里）；写不进去时导出一定会失败",
        )),
        (None, _) => found.push(Finding::warning(
            "拿不到剪映草稿目录",
            "先打开一次剪映让它建出草稿目录；导出时也可以手工指定目录",
        )),
        _ => {}
    }

    // ④ ffmpeg/ffprobe：缺了不会崩，但波形/缩略图/代理会**显式降级**（不是静默）。
    for (tool, path, env) in [
        ("ffmpeg", &facts.ffmpeg, "DRAFTLINK_FFMPEG"),
        ("ffprobe", &facts.ffprobe, "DRAFTLINK_FFPROBE"),
    ] {
        if path.is_none() {
            found.push(Finding::warning(
                format!("找不到 {tool}（PATH 与 {env} 都没有）"),
                format!("装上 {tool} 或把路径写进 {env}；缺它时波形/缩略图/代理会显式降级，不会静默出错"),
            ));
        }
    }

    // ⑤ 凭证：**只看设没设**（值一个字都不看、也不打印）。
    if !facts.credential_configured {
        found.push(Finding::warning(
            "没有设置 DRAFTLINK_ACTOR_SECRET（身份凭证口令）",
            "多人协同（服务端配了 --actor-secret）时必须设置，否则入室会被拒；单机使用可以不设",
        ));
    }

    found
}

/// 自检报告（**屏幕与日志同一份文本**；B-81 的教训）。
#[must_use]
pub fn render(facts: &ClientFacts, found: &[Finding]) -> String {
    let errors = found
        .iter()
        .filter(|finding| finding.severity == Severity::Error)
        .count();
    let warnings = found.len().saturating_sub(errors);
    let mut text = String::new();
    text.push_str("DraftLink 客户机环境自检（--self-check）\n");
    text.push_str(&format!(
        "{}\n",
        if errors == 0 {
            format!("自检结论：通过（{warnings} 条要人确认）")
        } else {
            format!(
                "自检结论：**这台机器还不满足交付条件**（{errors} 个错误、{warnings} 条要人确认）"
            )
        }
    ));
    text.push_str("\n-- 这台机器上看到了什么 --\n");
    text.push_str(&format!(
        "WebView2 运行时：{}\n",
        match &facts.webview2 {
            Webview2State::Present(version) => format!("已安装（{version}）"),
            Webview2State::Missing => "**没有**".to_string(),
            Webview2State::Unknown => "判断不了".to_string(),
        }
    ));
    text.push_str(&format!(
        "交互式桌面：{}\n",
        match facts.interactive_desktop {
            Some(true) => "看起来有（启发式）",
            Some(false) => "看起来没有",
            None => "判断不了",
        }
    ));
    text.push_str(&format!(
        "剪映：{}（支持级别：{}）\n",
        facts.jianying_version.as_deref().unwrap_or("探测不到"),
        facts.version_support_label()
    ));
    text.push_str(&format!(
        "剪映草稿目录：{}{}\n",
        facts
            .drafts_root
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "探测不到".to_string()),
        match facts.drafts_root_writable {
            Some(true) => "（可写）",
            Some(false) => "（**写不进去**）",
            None => "",
        }
    ));
    text.push_str(&format!(
        "ffmpeg：{}\nffprobe：{}\n",
        facts
            .ffmpeg
            .as_ref()
            .map_or("找不到".to_string(), |p| p.display().to_string()),
        facts
            .ffprobe
            .as_ref()
            .map_or("找不到".to_string(), |p| p.display().to_string())
    ));
    // 凭证**只报设没设**：值一个字都不进报告（那段文本会进工单与截图）。
    text.push_str(&format!(
        "身份凭证：{}\n",
        if facts.credential_configured {
            "已设置 DRAFTLINK_ACTOR_SECRET（值不打印）"
        } else {
            "未设置"
        }
    ));
    text.push_str("\n-- 该做什么 --\n");
    if found.is_empty() {
        text.push_str("没有发现问题：这台机器可以交付。\n");
    } else {
        for (index, finding) in found.iter().enumerate() {
            let label = match finding.severity {
                Severity::Error => "错误",
                Severity::Warning => "要人确认",
            };
            text.push_str(&format!(
                "{}. 【{label}】{}\n   → {}\n",
                index.saturating_add(1),
                finding.what,
                finding.action
            ));
        }
    }
    text
}

/// **唯一碰系统的地方**：把一台机器的事实收齐（收不到就是 `None`，绝不猜）。
#[must_use]
pub fn collect_facts() -> ClientFacts {
    // 复用启动失败兜底那一套探测：WebView2 状态与"有没有交互式桌面"是同两个事实
    // （`error_text` 传空 —— 自检不是失败报告，不需要"原始报错"）。
    let startup_facts = startup::probe(PathBuf::new(), "");
    let env = crate::jianying_bridge::probe_env();
    let (jianying_version, drafts_root) = match &env {
        Some(env) => (
            env.app_version.clone(),
            env.drafts_root.as_ref().map(|root| root.path.clone()),
        ),
        None => (None, None),
    };
    let drafts_root_writable = drafts_root.as_deref().map(probe_writable);
    ClientFacts {
        webview2: startup_facts.webview2,
        interactive_desktop: startup_facts.interactive_desktop,
        jianying_version,
        drafts_root,
        drafts_root_writable,
        ffmpeg: find_tool("ffmpeg", "DRAFTLINK_FFMPEG"),
        ffprobe: find_tool("ffprobe", "DRAFTLINK_FFPROBE"),
        credential_configured: std::env::var_os("DRAFTLINK_ACTOR_SECRET")
            .is_some_and(|v| !v.is_empty()),
    }
}

/// 目录能不能写：**真的写一个探针文件再删掉**（`is_dir()` 挡不住"目录在、但只读"）。
#[must_use]
pub fn probe_writable(dir: &Path) -> bool {
    let probe = dir.join(".draftlink-client-check-probe");
    match std::fs::write(&probe, b"draftlink client self check") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// 找一个外部工具：先看环境变量（显式配置优先），再看 PATH。
fn find_tool(name: &str, env: &str) -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os(env).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(configured);
        return if path.is_file() { Some(path) } else { None };
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for candidate in [dir.join(name), dir.join(format!("{name}.exe"))] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// `--self-check` 的执行体：打印报告；有错误就返回可区分的退出码。
///
/// # Errors
/// 有错误时返回 [`EXIT_CLIENT_SELF_CHECK_FAILED`]。
pub fn run() -> Result<(), i32> {
    let facts = collect_facts();
    let found = findings(&facts);
    print!("{}", render(&facts, &found));
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let errors = found
        .iter()
        .filter(|finding| finding.severity == Severity::Error)
        .count();
    if errors > 0 {
        eprintln!("draftlink-desktop: 自检发现 {errors} 个必须改的问题（详见上面的报告）");
        return Err(EXIT_CLIENT_SELF_CHECK_FAILED);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn healthy() -> ClientFacts {
        // 草稿目录必须是**真的存在**的目录：第 ③ 项检查区分"不存在"与"写不进去"，
        // 用一个不存在的路径当"健康"夹具，会让这条夹具自己制造一条警告（第一版就是这样）。
        let drafts =
            std::env::temp_dir().join(format!("draftlink-client-healthy-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&drafts);
        ClientFacts {
            webview2: Webview2State::Present("154.0.4258.48".to_string()),
            interactive_desktop: Some(true),
            jianying_version: Some("5.9.0".to_string()),
            drafts_root: Some(drafts),
            drafts_root_writable: Some(true),
            ffmpeg: Some(PathBuf::from("C:/ffmpeg/bin/ffmpeg.exe")),
            ffprobe: Some(PathBuf::from("C:/ffmpeg/bin/ffprobe.exe")),
            credential_configured: true,
        }
    }

    /// **一台合格的机器不许被自检挑毛病**（有假阳性的自检会被现场的人学会忽略）。
    #[test]
    fn a_healthy_machine_passes() {
        let facts = healthy();
        assert!(findings(&facts).is_empty(), "{:?}", findings(&facts));
        let text = render(&facts, &findings(&facts));
        assert!(text.contains("自检结论：通过"), "{text}");
        assert!(text.contains("没有发现问题"), "{text}");
        assert!(text.contains("支持级别：支持"), "{text}");
    }

    /// 缺 WebView2 是**错误**（外壳起不来），不是警告。
    #[test]
    fn a_missing_webview2_is_an_error() {
        let facts = ClientFacts {
            webview2: Webview2State::Missing,
            ..healthy()
        };
        let found = findings(&facts);
        assert_eq!(found.len(), 1, "{found:?}");
        let only = found.first().unwrap_or_else(|| panic!("上面刚断言过一条"));
        assert_eq!(only.severity, Severity::Error);
        assert!(only.what.contains("WebView2"), "{found:?}");
    }

    /// 版本判定**与投影器同一个实现**：换一个版本号，结论跟着变，而且是三态名字。
    #[test]
    fn the_version_verdict_uses_the_projection_matrix() {
        let degraded = ClientFacts {
            jianying_version: Some("5.1.0".to_string()),
            ..healthy()
        };
        assert_eq!(degraded.version_support(), VersionSupport::Degraded);
        assert_eq!(degraded.version_support_label(), "降级");

        let unsupported = ClientFacts {
            jianying_version: Some("9.5.0".to_string()),
            ..healthy()
        };
        assert_eq!(unsupported.version_support(), VersionSupport::Unsupported);
        assert_eq!(unsupported.version_support_label(), "只读守护");
        let text = render(&unsupported, &findings(&unsupported));
        assert!(text.contains("只读守护"), "{text}");

        let unknown = ClientFacts {
            jianying_version: None,
            ..healthy()
        };
        assert_eq!(unknown.version_support(), VersionSupport::Unknown);
        assert_eq!(
            unknown.version_support_label(),
            "只读守护",
            "「不知道」与「不支持」在行为上是同一件事（不许当成支持）"
        );
    }

    /// 草稿目录写不进去是**错误**（导出一定会失败），而且报告里点名那个目录。
    #[test]
    fn an_unwritable_draft_root_is_an_error_that_names_the_path() {
        let dir =
            std::env::temp_dir().join(format!("draftlink-client-drafts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let facts = ClientFacts {
            drafts_root: Some(dir.clone()),
            drafts_root_writable: Some(false),
            ..healthy()
        };
        let found = findings(&facts);
        assert_eq!(found.len(), 1, "{found:?}");
        let only = found.first().unwrap_or_else(|| panic!("上面刚断言过一条"));
        assert_eq!(only.severity, Severity::Error);
        let text = render(&facts, &found);
        assert!(text.contains("写不进去"), "{text}");
        assert!(text.contains(&dir.display().to_string()), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **"不存在"与"写不进去"必须被分开说**：两者都让导出失败，但该做的事完全不同 ——
    /// 说成同一句话，现场就会照着错的建议做（本机在沙箱里真的撞到过这一对）。
    #[test]
    fn a_missing_draft_root_is_not_reported_as_unwritable() {
        let missing = ClientFacts {
            drafts_root: Some(PathBuf::from("D:/根本没有这个草稿目录")),
            drafts_root_writable: Some(false),
            ..healthy()
        };
        let found = findings(&missing);
        assert_eq!(found.len(), 1, "{found:?}");
        let only = found.first().unwrap_or_else(|| panic!("上面刚断言过一条"));
        assert_eq!(
            only.severity,
            Severity::Warning,
            "不存在不是错误（它只是一个还没建出来的目录）：{found:?}"
        );
        assert!(only.what.contains("不存在"), "{found:?}");
        assert!(!only.what.contains("写不进去"), "{found:?}");
        assert!(only.action.contains("打开一次剪映"), "{found:?}");
    }

    /// 缺 ffmpeg / 没设凭证是警告，且各自说清"后果"与"怎么办"。
    #[test]
    fn missing_tools_and_credentials_are_warnings_with_actions() {
        let facts = ClientFacts {
            ffmpeg: None,
            ffprobe: None,
            credential_configured: false,
            ..healthy()
        };
        let found = findings(&facts);
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found.iter().all(|f| f.severity == Severity::Warning));
        let text = render(&facts, &found);
        assert!(text.contains("DRAFTLINK_FFMPEG"), "{text}");
        assert!(text.contains("DRAFTLINK_ACTOR_SECRET"), "{text}");
        assert!(text.contains("显式降级"), "{text}");
    }

    /// **凭证的值一个字都不许进报告**（那段文本会进工单与截图）。
    #[test]
    fn the_report_never_prints_the_credential_value() {
        let facts = healthy(); // credential_configured = true
        let text = render(&facts, &findings(&facts));
        assert!(text.contains("值不打印"), "{text}");
        // 报告里只有"已设置/未设置"，没有任何一处可以容纳口令。
        assert!(!text.contains("s3cret"), "{text}");
    }

    /// 探针**真的写盘、且用完就删**（`is_dir()` 挡不住"目录在、但只读"）。
    #[test]
    fn the_writability_probe_writes_and_cleans_up() {
        let dir =
            std::env::temp_dir().join(format!("draftlink-client-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(probe_writable(&dir));
        assert!(
            std::fs::read_dir(&dir)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false),
            "自检不许在草稿目录里留下探针文件"
        );
        // 拿一个**已存在的文件**当"目录"：写不进去（不依赖权限技巧，跨平台可判定）。
        let file = dir.join("这是个文件");
        std::fs::write(&file, b"x").unwrap();
        assert!(!probe_writable(&file));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
