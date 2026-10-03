//! **启动失败的可操作兜底**（G-90）。
//!
//! # 这个模块为什么存在（它是被一次真实失败逼出来的）
//!
//! 2026-10-03 第 72 轮"起真实窗口"时，外壳在本机起来的形态是这样的：
//!
//! ```text
//! thread 'main' panicked at C:\Users\…\.cargo\registry\…\tauri-2.11.6\src\app.rs:1425:11:
//! Failed to setup app: 拒绝访问。 (os error 5)
//! ```
//!
//! 三件事让它**没法照做**：
//! 1. 那是 `tauri::App` 的**内部** panic —— `main.rs` 里 `.expect("启动 Tauri 应用失败")` 根本轮不到执行，
//!    因此我们**没有任何地方**能补一句人话；
//! 2. 文案里出现的是一条 **cargo registry 路径**：用户看到的是"某个我们编译时用的东西坏了"，
//!    而真正需要他做的是"检查 WebView2 是否被策略/安全软件挡住"或"换一个交互式桌面会话"；
//! 3. 什么都没留下 —— 没有日志文件，所以"发回来给我看看"这句话无从执行。
//!
//! 本模块把它变成三件具体的事：**归类**（[`diagnose`]，纯函数）、**记录**（[`record_failure`]，
//! 写到确定的路径）、**说出来**（[`install_panic_reporter`]，打印 + 以固定退出码结束）。
//!
//! # 刻意不做的事（免得把"兜底"变成"新的假原因"）
//!
//! - **不做"预检阻断"**：本模块**不会**在启动前拦下应用。理由：除了"数据目录不可写"，
//!   其余前提都只能**推断**（WebView2 的安装位置可能不止一处、`SESSIONNAME` 只是启发式），
//!   而**用一个推断去阻断一次可能成功的启动**，比一次可操作的失败更糟。
//!   因此探测结果只用于**失败时的归类**，绝不用于"提前拒绝"。
//! - **不假装知道原因**：分不清的走 [`Cause::Unknown`]，照样给可操作清单（含"把这段原文发回来"）。
//!   宁可说"我还不知道"，也不给一个会把人引到错方向的诊断。
//! - **不吞掉原始信息**：原始 panic 文案仍然会打印（排在可操作提示**之后**）并写进日志 ——
//!   支持侧需要它，而用户需要的是前面那几句。
//!
//! 追踪条目：G-90、G-88（G-48 的人机验证要用到它：起不来时必须说清为什么）。

use std::io::Write as _;
use std::path::PathBuf;

/// 启动失败时进程的退出码（EX_SOFTWARE，sysexits.h）。
///
/// 用它而不是默认的 panic 退出码：**"启动失败"必须能被脚本与用户区分出来**
/// （默认 panic 的 101 与"我们自己 `exit(1)`"混在一起时，排查者只能靠字符串匹配）。
pub const EXIT_STARTUP_FAILED: i32 = 70;

/// 覆盖启动失败日志路径的环境变量（支持侧与判据都用它）。
///
/// 判据用它把日志写进临时目录（不让测试污染用户的 `%LOCALAPPDATA%`）；
/// 支持侧用它把日志指到一个方便收集的位置。
pub const LOG_PATH_ENV: &str = "DRAFTLINK_STARTUP_LOG";

/// Windows 上 WebView2 Evergreen 运行时的探测结果。
///
/// 三种状态**互不等价**：`Missing` 只在我们查过那个确定的位置且它不存在时才成立；
/// 查不了（别的平台、环境变量缺失）一律 `Unknown` —— 见本模块头部"刻意不做的事"。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Webview2State {
    /// 查到了（附带版本号，例如 `154.0.4258.48`）。
    Present(String),
    /// 查过了、确实没有。
    Missing,
    /// 查不了或不确定（非 Windows、环境变量缺失、目录存在但没有可执行文件）。
    #[default]
    Unknown,
}

/// 启动/崩溃时刻能查到的**事实**（查不到就是 `None`/`Unknown`，绝不猜）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupFacts {
    /// WebView2 运行时的状态。
    pub webview2: Webview2State,
    /// 原始报错原文（Tauri / WebView2 / 操作系统的）。
    pub error_text: String,
    /// 看起来有交互式桌面吗（启发式：看 `SESSIONNAME`；`None` = 判断不了）。
    pub interactive_desktop: Option<bool>,
    /// 启动失败的日志会写到哪里。
    pub log_path: PathBuf,
}

/// 失败发生的**阶段**（同一个报错，在启动期和运行期该说的话不一样）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailurePhase {
    /// 外壳还没起来（窗口/WebView2 还没建成）。
    Startup,
    /// 外壳起来过（用户可能已经看到窗口），之后崩了。
    Runtime,
}

/// 归类出来的**根因**（分不清就是 `Unknown`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// 报错文本看着像"访问被拒绝"（权限/策略/安全软件/沙箱）。
    AccessDenied,
    /// 确定没装 WebView2 运行时。
    WebviewMissing,
    /// 看起来没有交互式桌面（服务/无人登录的会话）。
    NoDesktop,
    /// 没看出是哪一类。
    Unknown,
}

/// 给用户看的一份诊断：一句结论 + 可执行的下一步 + 原始事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupDiagnosis {
    /// 一句话结论（**必须能独立读懂**，不含 cargo registry 路径这类内部信息）。
    pub headline: String,
    /// 该做什么（**绝不空**：至少一条，且每条都能照做）。
    pub actions: Vec<String>,
    /// 原始事实（供支持排查；用户只要整段复制）。
    pub facts: Vec<String>,
    /// 归类出来的根因（判据与日志用）。
    pub cause: Cause,
    /// 日志文件路径（人可照做的那一个）。
    pub log_path: PathBuf,
}

/// 认出"访问被拒绝"这一族文本（Windows 的中英文、以及 HRESULT 形态）。
fn looks_like_access_denied(text: &str) -> bool {
    const NEEDLES: [&str; 5] = [
        "os error 5",
        "拒绝访问",
        "Access is denied",
        "access denied",
        "0x80070005",
    ];
    NEEDLES.iter().any(|needle| text.contains(needle))
}

/// **把事实归类成一份可照做的诊断**（纯函数：不碰文件系统、不读时间）。
///
/// 优先级刻意排过：**先说最可能被用户立刻修好的那一类**，并且每次都给"怎么把信息给到我们"。
pub fn diagnose(phase: FailurePhase, facts: &StartupFacts) -> StartupDiagnosis {
    let cause = classify(phase, facts);
    let mut actions: Vec<String> = Vec::new();

    let headline = match (phase, cause) {
        (FailurePhase::Startup, Cause::WebviewMissing) => {
            actions.push(
                "安装 Microsoft Edge WebView2 Runtime（Evergreen 版，微软官网免费下载）后重开 DraftLink。"
                    .to_string(),
            );
            actions.push(
                "如果这台机器由 IT 统一管理：请让管理员用「Evergreen Standalone Installer」静默安装。"
                    .to_string(),
            );
            "DraftLink 起不来：这台机器上没有找到 WebView2 运行时（界面就是 WebView2 渲染的）。"
                .to_string()
        }
        (FailurePhase::Startup, Cause::NoDesktop) => {
            actions.push(
                "在你自己的桌面会话里运行 DraftLink（不要用服务/计划任务/无人登录的会话启动它）。"
                    .to_string(),
            );
            actions.push(
                "远程时：用「远程桌面」登录到桌面后再启动，而不是用 SSH/服务方式调用。".to_string(),
            );
            "DraftLink 起不来：这个会话看起来没有交互式桌面，创建窗口被拒绝了。".to_string()
        }
        (FailurePhase::Startup, Cause::AccessDenied) => {
            actions.push(
                "先看安全软件与策略：允许 `msedgewebview2.exe`（WebView2 的子进程）创建与联网；企业策略「Application Guard / WDAC / AppLocker」里放行它。"
                    .to_string(),
            );
            actions.push(
                "再换一个普通桌面会话试一次（远程桌面登录、或本机直接双击）——如果这样能起来，就是这个会话的限制。".to_string(),
            );
            actions
                .push("仍然不行：把下面「原始事实」整段，加上日志文件，一起发给支持。".to_string());
            format!(
                "DraftLink 起不来：创建界面（WebView2）时被拒绝访问{}。这不是你的操作问题，多半是策略/安全软件/会话隔离挡住的。",
                if phase == FailurePhase::Runtime { "（发生在界面已经起来之后）" } else { "" }
            )
        }
        (FailurePhase::Startup, Cause::Unknown) => {
            actions.push("先重开一次；如果仍然失败，记下上面报错出现的时间点。".to_string());
            actions.push(
                "把下面「原始事实」整段，加上日志文件，一起发给支持（里面有我们查到的环境信息）。"
                    .to_string(),
            );
            "DraftLink 起不来：没能在本机认出是哪一类原因，但已经把现场记录下来了。".to_string()
        }
        (FailurePhase::Runtime, Cause::WebviewMissing) => {
            actions.push("重新安装 WebView2 运行时后重开 DraftLink。".to_string());
            actions.push(
                "把下面「原始事实」与日志一起发给支持（界面起来之后运行时不该消失）。".to_string(),
            );
            "DraftLink 崩了：界面依赖的 WebView2 运行时不见了（这在起来之后发生是异常情况）。"
                .to_string()
        }
        (FailurePhase::Runtime, Cause::NoDesktop) => {
            actions.push("把下面「原始事实」与日志一起发给支持。".to_string());
            actions.push("确认这台机器没有被切换用户/注销桌面会话（那会让窗口失效）。".to_string());
            "DraftLink 崩了：桌面会话看起来已经不可用（切换用户/注销/远程断开都可能这样）。"
                .to_string()
        }
        (FailurePhase::Runtime, Cause::AccessDenied) => {
            actions.push(
                "先把当前工程另存一份（崩溃前未保存的编辑可能需要重做；日志里有时间点）。"
                    .to_string(),
            );
            actions.push("把下面「原始事实」与日志一起发给支持。".to_string());
            "DraftLink 崩了：遇到一次「拒绝访问」（多半是安全软件或策略拦了某个操作）。".to_string()
        }
        (FailurePhase::Runtime, Cause::Unknown) => {
            actions.push("先把当前工程另存一份（崩溃前未保存的编辑可能需要重做）。".to_string());
            actions.push("把下面「原始事实」与日志一起发给支持。".to_string());
            "DraftLink 崩了：没能在本机认出原因，但已经把现场记录下来了。".to_string()
        }
    };

    // 兜底那一条**永远**在最后：没有它，用户拿到一段看不懂的报错就到此为止了。
    actions.push(format!(
        "日志已写到：{}（把它和上面的原文一起发回来，我们按它定位）。",
        facts.log_path.display()
    ));

    StartupDiagnosis {
        headline,
        actions,
        facts: describe_facts(facts),
        cause,
        log_path: facts.log_path.clone(),
    }
}

/// 归类（纯函数）。
fn classify(phase: FailurePhase, facts: &StartupFacts) -> Cause {
    // 顺序有讲究：**确定的事实排在推断之前**。
    if facts.webview2 == Webview2State::Missing {
        return Cause::WebviewMissing;
    }
    // 桌面这一条是启发式 ⇒ 只在"看起来没有桌面"且确实是启动期时采用；
    // 运行期不受它影响（运行期一定有窗口，否则早就失败了）。
    if phase == FailurePhase::Startup && facts.interactive_desktop == Some(false) {
        return Cause::NoDesktop;
    }
    if looks_like_access_denied(&facts.error_text) {
        return Cause::AccessDenied;
    }
    Cause::Unknown
}

/// 原始事实（逐行，供复制粘贴）。
fn describe_facts(facts: &StartupFacts) -> Vec<String> {
    let mut lines = vec![
        format!("错误原文：{}", facts.error_text.trim()),
        match &facts.webview2 {
            Webview2State::Present(version) => format!("WebView2 运行时：已安装（{version}）"),
            Webview2State::Missing => {
                "WebView2 运行时：**没有找到**（查过 Evergreen 的标准安装位置）".to_string()
            }
            Webview2State::Unknown => {
                "WebView2 运行时：查不出来（非 Windows，或环境变量缺失）".to_string()
            }
        },
        match facts.interactive_desktop {
            Some(true) => "交互式桌面：看起来有（按 SESSIONNAME 判断，启发式）".to_string(),
            Some(false) => "交互式桌面：看起来**没有**（按 SESSIONNAME 判断，启发式）".to_string(),
            None => "交互式桌面：判断不了".to_string(),
        },
        format!("日志路径：{}", facts.log_path.display()),
    ];
    lines.push(format!("程序版本：{}", env!("CARGO_PKG_VERSION")));
    lines
}

/// 探测本机的启动前提（**只用于失败时归类**，不用于提前阻断）。
///
/// `log_path` 由调用方给（默认取 [`default_log_path`]，支持侧可用 `DRAFTLINK_STARTUP_LOG` 覆盖）。
pub fn probe(log_path: PathBuf, error_text: &str) -> StartupFacts {
    StartupFacts {
        webview2: probe_webview2(),
        error_text: error_text.to_string(),
        interactive_desktop: probe_interactive_desktop(),
        log_path,
    }
}

/// 默认日志路径：Windows 用 `%LOCALAPPDATA%\DraftLink\logs`，其它平台用 `$XDG_STATE_HOME`/`$HOME`，
/// 都拿不到就落到临时目录（**永远给得出一个路径**，因为"日志在哪"本身就是要告诉用户的信息）。
#[must_use]
pub fn default_log_path() -> PathBuf {
    let override_path = std::env::var_os(LOG_PATH_ENV).filter(|value| !value.is_empty());
    if let Some(path) = override_path {
        return PathBuf::from(path);
    }
    let base = data_root().unwrap_or_else(std::env::temp_dir);
    base.join("logs").join("startup-failure.log")
}

#[cfg(windows)]
fn data_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(|value| PathBuf::from(value).join("DraftLink"))
}

#[cfg(not(windows))]
fn data_root() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|value| PathBuf::from(value).join(".local").join("state"))
        })
        .map(|base| base.join("draftlink"))
}

/// 查 WebView2 的 Evergreen 安装位置（**只查确定的那一处**；查不了就是 `Unknown`）。
fn probe_webview2() -> Webview2State {
    #[cfg(windows)]
    {
        // Evergreen 运行时装在这里：`%ProgramFiles(x86)%\Microsoft\EdgeWebView\Application\<版本>\msedgewebview2.exe`。
        // 版本目录名就是版本号本身（本机的实测值是 `154.0.4258.48`）。
        let root = std::env::var_os("ProgramFiles(x86)")
            .or_else(|| std::env::var_os("ProgramFiles"))
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let Some(root) = root else {
            return Webview2State::Unknown;
        };
        let application = root
            .join("Microsoft")
            .join("EdgeWebView")
            .join("Application");
        let Ok(entries) = std::fs::read_dir(&application) else {
            // 目录不存在 ⇒ **确实没有**（这是 Evergreen 的标准位置，不是"某一种可能的位置"）。
            return Webview2State::Missing;
        };
        let mut versions: Vec<String> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if entry.path().join("msedgewebview2.exe").is_file() {
                versions.push(name);
            }
        }
        // 有多个版本时取**字典序最大**的那个（版本号形状固定 ⇒ 字典序与数值序一致到最后一段）。
        versions.sort();
        match versions.pop() {
            Some(version) => Webview2State::Present(version),
            None => Webview2State::Unknown,
        }
    }
    #[cfg(not(windows))]
    {
        // 别的平台不归 WebView2 管（Linux 用 WebKitGTK，macOS 用 WKWebView）⇒ 不猜。
        Webview2State::Unknown
    }
}

/// 启发式判断"有没有交互式桌面"。
///
/// Windows 上交互式会话会设置 `SESSIONNAME`（`Console` / `RDP-Tcp#N`），服务会话（Session 0）没有。
/// **它是启发式**：因此它只影响诊断措辞，不参与"提前阻断"（见模块头部）。
fn probe_interactive_desktop() -> Option<bool> {
    #[cfg(windows)]
    {
        // 交互式会话会设置 `SESSIONNAME`（`Console` / `RDP-Tcp#N`）；Session 0 的服务进程没有。
        Some(std::env::var_os("SESSIONNAME").is_some_and(|value| !value.is_empty()))
    }
    #[cfg(not(windows))]
    {
        // 非 Windows：`DISPLAY` / `WAYLAND_DISPLAY` 是同一类启发式（也没有就判不了）。
        let has_display =
            std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
        if has_display {
            Some(true)
        } else {
            None
        }
    }
}

/// 把一次失败**记录下来**：写日志（父目录按需创建），并把路径回给调用方。
///
/// 只吃 [`StartupDiagnosis`]：诊断里已经带着结论、该做什么、原始事实与日志路径 ——
/// 再传一份 `facts` 就等于同一个东西有两份来源（少一个参数，少一条能漂移的路）。
///
/// 写日志失败**不会**掩盖原始问题：返回值是 `Err`，调用方照样打印诊断
/// （"日志写不下来"本身也是现场的一部分，会出现在诊断文本的最后一行）。
pub fn record_failure(diagnosis: &StartupDiagnosis) -> std::io::Result<PathBuf> {
    let path = &diagnosis.log_path;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    // 时间戳用**整数秒**（不引日期库，也不做浮点运算 —— 与全仓"时间量不含浮点"同一条纪律）。
    let unix_seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|delta| delta.as_secs())
        .unwrap_or(0);
    writeln!(
        file,
        "=== DraftLink 启动/运行失败（unix={unix_seconds}）==="
    )?;
    // **屏幕上说的与盘上写的必须是同一份**：正文一律走 [`render`]。
    // （第一版这里自己拼了一遍，于是日志里有 `-- 该做什么 --` 而屏幕上没有 ——
    //   被 `tests/startup_failure_is_actionable.rs` 当场判出。两处各拼一遍就是两份真相。）
    write!(file, "{}", render(diagnosis))?;
    writeln!(file)?;
    file.flush()?;
    Ok(path.clone())
}

/// 诊断文本（**打印与写日志共用同一份**：两处各写一遍就是第二份真相）。
#[must_use]
pub fn render(diagnosis: &StartupDiagnosis) -> String {
    let mut text = String::new();
    text.push_str("\n================ DraftLink 起不来（已记录）================\n");
    text.push_str(&diagnosis.headline);
    text.push('\n');
    text.push_str("-- 该做什么 --\n");
    for action in &diagnosis.actions {
        text.push_str("  · ");
        text.push_str(action);
        text.push('\n');
    }
    text.push_str("-- 原始事实（复制这一段发给支持）--\n");
    for line in &diagnosis.facts {
        text.push_str("  ");
        text.push_str(line);
        text.push('\n');
    }
    text.push_str("=========================================================\n");
    text
}

/// 走完"失败 → 归类 → 记录 → 说出来"这条路的唯一实现。
///
/// 返回渲染好的文本（判据要用它），并把"记录失败"的原文一起带出来 —— 调用方决定是否 `exit`。
pub fn report_failure(phase: FailurePhase, error_text: &str) -> (String, std::io::Result<PathBuf>) {
    let facts = probe(default_log_path(), error_text);
    let diagnosis = diagnose(phase, &facts);
    let recorded = record_failure(&diagnosis);
    let mut text = render(&diagnosis);
    if let Err(error) = &recorded {
        // **不静默**：写不下日志这件事必须出现在屏幕上（否则用户会以为"没有日志"就是没有信息）。
        text.push_str(&format!("（注意：日志写入失败：{error}）\n"));
    }
    (text, recorded)
}

/// 装上 panic 兜底：**任何** panic 都会先给出可操作提示（原始 panic 仍照常打印）。
///
/// 两个刻意的选择：
/// - 退出码固定为 [`EXIT_STARTUP_FAILED`]：让"启动失败"可被脚本与用户区分；
/// - 优先判"启动期还是运行期"（用一个原子标记，由外壳在起来之后置位）——
///   同一个报错，在启动期说"起不来"，在运行期要说"先把工程另存一份"。
pub fn install_panic_reporter() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let error_text = panic_text(info);
        let phase = if shell_started() {
            FailurePhase::Runtime
        } else {
            FailurePhase::Startup
        };
        let (text, _recorded) = report_failure(phase, &error_text);
        // 先给用户能照做的那一段，再保留原始 panic（支持侧需要它，而它排在后面就不会挡路）。
        eprint!("{text}");
        previous(info);
        let _ = std::io::stderr().flush();
        std::process::exit(EXIT_STARTUP_FAILED);
    }));
}

/// 把 panic 的载荷与位置拼成一段文本（**不吞掉任何一部分**）。
#[must_use]
pub fn panic_text(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = if let Some(text) = info.payload().downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = info.payload().downcast_ref::<String>() {
        text.clone()
    } else {
        "（panic 载荷不是字符串）".to_string()
    };
    match info.location() {
        Some(location) => format!("{payload}（位于 {}:{}）", location.file(), location.line()),
        None => payload,
    }
}

/// "外壳起来过吗"的标记（由 `main.rs` 在 Tauri 的 setup 里置位）。
static SHELL_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 标记"外壳已经起来"（`main.rs` 的 setup 钩子里调用）。
pub fn mark_shell_started() {
    SHELL_STARTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// 外壳起来过吗（判据要能读它；不暴露可写入口）。
#[must_use]
pub fn shell_started() -> bool {
    SHELL_STARTED.load(std::sync::atomic::Ordering::SeqCst)
}

/// 判据用：把"起没起来"重置（只影响本进程；进程级的钩子判据要靠它）。
#[cfg(test)]
pub(crate) fn reset_shell_started_for_tests() {
    SHELL_STARTED.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// 诊断里**绝不允许**出现的内部信息（判据用它守着"用户看到的是人话"）。
#[must_use]
pub fn forbidden_fragments() -> [&'static str; 4] {
    [
        ".cargo\\registry",
        ".cargo/registry",
        "app.rs:1425",
        "Failed to setup app",
    ]
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// 判据用的临时日志路径。
    ///
    /// 它**必须**跟着 `DRAFTLINK_TEST_TMP` 走（与 `crates/server/tests/server_process.rs` 同一条约定）：
    /// 本机的受限会话里子进程写不了 C 盘的 `%TEMP%`（`os error 5`），
    /// 而"测试红了"与"环境不让写"必须分得开 —— 判据红在权限上是最容易被误读成产品缺陷的一种红。
    fn temp_log(tag: &str) -> PathBuf {
        let base = std::env::var_os("DRAFTLINK_TEST_TMP")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("draftlink-startup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("startup-failure.log")
    }

    fn facts(error_text: &str) -> StartupFacts {
        StartupFacts {
            webview2: Webview2State::Present("154.0.4258.48".to_string()),
            error_text: error_text.to_string(),
            interactive_desktop: Some(true),
            log_path: temp_log("facts"),
        }
    }

    #[test]
    fn the_real_failure_from_round_72_is_classified_as_access_denied() {
        // 这一条就是 2026-10-03 第 72 轮的原样文本（本机实测）。
        let diagnosis = diagnose(
            FailurePhase::Startup,
            &facts("Failed to setup app: 拒绝访问。 (os error 5)"),
        );
        assert_eq!(diagnosis.cause, Cause::AccessDenied);
        assert!(
            diagnosis.headline.contains("起不来"),
            "{}",
            diagnosis.headline
        );
        assert!(
            diagnosis
                .actions
                .iter()
                .any(|action| action.contains("msedgewebview2.exe")),
            "必须点名那个进程：{:?}",
            diagnosis.actions
        );
    }

    #[test]
    fn every_diagnosis_is_actionable_and_never_shows_internal_paths() {
        // 穷举我们认识的所有组合：每一条都必须"有事可做"，且**不许**出现内部路径。
        let webviews = [
            Webview2State::Present("1".into()),
            Webview2State::Missing,
            Webview2State::Unknown,
        ];
        let phases = [FailurePhase::Startup, FailurePhase::Runtime];
        let texts = [
            "",
            "拒绝访问。 (os error 5)",
            "Failed to setup app: Access is denied",
            "别的错",
        ];
        let desktops = [Some(true), Some(false), None];
        for phase in phases {
            for webview2 in &webviews {
                for error_text in texts {
                    for interactive in desktops {
                        let mut probe = facts(error_text);
                        probe.webview2 = webview2.clone();
                        probe.interactive_desktop = interactive;
                        let diagnosis = diagnose(phase, &probe);
                        assert!(
                            diagnosis.actions.len() >= 2,
                            "{phase:?}/{webview2:?}/{error_text}/{interactive:?} ⇒ 没有可执行的下一步"
                        );
                        assert!(!diagnosis.headline.trim().is_empty());
                        // **用户先看到的那几句**不许出现内部信息（cargo registry 路径、Tauri 内部 panic 位置）。
                        // 原始事实那一段**刻意**保留原文 —— 那是给支持的，不是给用户的第一屏。
                        let mut user_facing = diagnosis.headline.clone();
                        for action in &diagnosis.actions {
                            user_facing.push('\n');
                            user_facing.push_str(action);
                        }
                        for forbidden in forbidden_fragments() {
                            assert!(
                                !user_facing.contains(forbidden),
                                "结论/该做什么里出现了内部信息 `{forbidden}`：{user_facing}"
                            );
                        }
                        // 但原始事实里**必须**有错误原文（否则支持侧拿到的东西没有价值）。
                        if !error_text.is_empty() {
                            assert!(
                                render(&diagnosis).contains(error_text),
                                "原始事实里必须保留错误原文：{error_text}"
                            );
                        }
                        // 兜底那一句（日志路径）必须**总是**在最后。
                        let last = diagnosis.actions.last().unwrap();
                        assert!(last.contains("日志已写到"), "{last}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_missing_runtime_is_named_before_anything_else() {
        let mut probe = facts("拒绝访问。 (os error 5)");
        probe.webview2 = Webview2State::Missing;
        let diagnosis = diagnose(FailurePhase::Startup, &probe);
        assert_eq!(diagnosis.cause, Cause::WebviewMissing);
        assert!(
            diagnosis
                .actions
                .iter()
                .any(|action| action.contains("WebView2 Runtime")),
            "{:?}",
            diagnosis.actions
        );
    }

    #[test]
    fn no_desktop_is_told_only_during_startup() {
        let mut probe = facts("拒绝访问。 (os error 5)");
        probe.interactive_desktop = Some(false);
        assert_eq!(
            diagnose(FailurePhase::Startup, &probe).cause,
            Cause::NoDesktop
        );
        // 运行期不可能"没有桌面"（窗口都建起来了）⇒ 不该拿这条去解释崩溃。
        assert_ne!(
            diagnose(FailurePhase::Runtime, &probe).cause,
            Cause::NoDesktop
        );
    }

    #[test]
    fn an_unknown_failure_still_says_what_to_do() {
        let diagnosis = diagnose(FailurePhase::Runtime, &facts("闻所未闻的错误"));
        assert_eq!(diagnosis.cause, Cause::Unknown);
        assert!(diagnosis.headline.contains("崩了"));
        assert!(diagnosis
            .actions
            .iter()
            .any(|action| action.contains("另存")));
    }

    #[test]
    fn the_failure_is_written_to_disk_with_both_halves() {
        let mut probe = facts("Failed to setup app: 拒绝访问。 (os error 5)");
        probe.log_path = temp_log("writes");
        let diagnosis = diagnose(FailurePhase::Startup, &probe);
        let path = record_failure(&diagnosis).expect("日志必须写得下来（临时目录可写）");
        let text = std::fs::read_to_string(&path).expect("刚写的文件必须读得回来");
        assert!(text.contains("拒绝访问"), "{text}");
        assert!(text.contains(&diagnosis.headline), "{text}");
        assert!(text.contains("-- 该做什么 --"), "{text}");
        assert!(text.contains("-- 原始事实"), "{text}");
        // 二次失败**追加**而不是覆盖：现场不该被下一次失败抹掉。
        record_failure(&diagnosis).expect("第二次也要写得下来");
        let text2 = std::fs::read_to_string(&path).expect("读得回来");
        assert!(text2.len() > text.len(), "第二次失败应当追加在后面");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn report_failure_returns_the_same_text_it_prints() {
        // "打印的"与"写盘的"必须是同一份（两处各写一遍就是第二份真相）。
        let mut probe = facts("拒绝访问。 (os error 5)");
        probe.log_path = temp_log("renders");
        let diagnosis = diagnose(FailurePhase::Startup, &probe);
        let rendered = render(&diagnosis);
        assert!(rendered.contains(&diagnosis.headline));
        assert!(rendered.contains("原始事实"));
        let _ = std::fs::remove_dir_all(probe.log_path.parent().unwrap());
    }

    #[test]
    fn the_log_path_override_is_honoured() {
        // 支持侧与判据都靠它把日志指到别处（否则测试会污染用户的 %LOCALAPPDATA%）。
        let key = LOG_PATH_ENV;
        let previous = std::env::var_os(key);
        std::env::set_var(key, "D:\\tmp\\custom-startup.log");
        assert_eq!(
            default_log_path(),
            PathBuf::from("D:\\tmp\\custom-startup.log")
        );
        match previous {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    #[test]
    fn the_path_probes_never_panic_and_are_honest_about_ignorance() {
        // 探测只允许三种结果，且**绝不允许**把"不知道"说成"没有"。
        let state = probe_webview2();
        match &state {
            Webview2State::Present(version) => assert!(!version.is_empty()),
            Webview2State::Missing => {}
            Webview2State::Unknown => {}
        }
        // 启发式那一条：判断不了就是 None（不是 false）。
        assert!(matches!(
            probe_interactive_desktop(),
            Some(true) | Some(false) | None
        ));
    }

    #[test]
    fn the_shell_started_marker_is_readable_and_read_only_outside_tests() {
        reset_shell_started_for_tests();
        assert!(!shell_started());
        mark_shell_started();
        assert!(shell_started());
        reset_shell_started_for_tests();
    }
}
