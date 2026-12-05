//! **启动失败的可操作兜底**（G-90 / G-95 / G-96）。
//!
//! # 这个模块为什么存在（它是被两次真实失败逼出来的）
//!
//! ## 第一次（2026-10-03 第 72 轮）：报错里没有人话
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
//! ## 第二次（2026-10-04 第 85 轮）：连"人话"都送不出去
//!
//! 把外壳放在**被限制成"只能写某个目录之内"**的位置运行时（本机实测）：
//! WebView2 建不出 `%LOCALAPPDATA%\internal.draftlink.desktop` ⇒
//! `CreateCoreWebView2EnvironmentWithOptions` 返回`拒绝访问` ⇒ Tauri panic（`os error 5`）
//! ⇒ 退出码 70。**而兜底自己想写日志时被同一类拒绝挡住 ⇒ 用户手上没有任何现场，控制台一闪即关。**
//! 用户的抱怨正是"双击闪退、看不到原因"。
//!
//! 于是本模块多了三件事：
//!
//! 1. **日志有第二条路**：[`log_candidates`] 依次尝试 `%LOCALAPPDATA%` → **exe 同级** → `%TEMP%` → 当前目录
//!    （exe 同级那一条正好救本次那个场景：外壳还写得回自己所在的位置）；
//!    [`record_failure`] 如实返回 [`LogOutcome`]，[`render`] 的最后一段**必须是日志去向**。
//! 2. **控制台停住**：先把话说在屏幕上，再 [`hold_console_open`] 等一次回车 ——
//!    "一闪即关"变成"停住等人按键"（`DRAFTLINK_NO_HOLD=1` 可关掉，门禁用它避免挂住）。
//! 3. **把"数据目录能不能写"从推断升级成实测**：[`StartupFacts::webview_data_dir_writable`]
//!    由 `crate::webview_data_dir` 的写探针给出（建目录 → 写探针文件 → 删掉），
//!    归类才敢点名 `DRAFTLINK_WEBVIEW_DATA_DIR`；**没测就写"没测"**，不许当成事实。
//!
//! 本模块把它变成四件具体的事：**探测**（[`probe`]）、**归类**（[`diagnose`]，纯函数）、
//! **记录**（[`record_failure`]，依次尝试 [`log_candidates`]）、**说出来**（[`install_panic_reporter`]，
//! 打印 + 停住 + 以固定退出码结束）。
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
//! - **不谎报日志去向**：日志写不出去就直说"没能落盘"，并请用户把整段复制/截图发回来。
//!   在写之前就断言"日志已写到"正是上一版"把猜测当事实"的毛病。
//!
//! 追踪条目：G-90、G-95、G-96（G-88：G-48 的人机验证要用到它 —— 起不来时必须说清为什么）。

use std::io::{IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

/// 启动失败时进程的退出码（EX_SOFTWARE，sysexits.h）。
///
/// 用它而不是默认的 panic 退出码：**"启动失败"必须能被脚本与用户区分出来**
/// （默认 panic 的 101 与"我们自己 `exit(1)`"混在一起时，排查者只能靠字符串匹配）。
pub const EXIT_STARTUP_FAILED: i32 = 70;

/// 覆盖启动失败日志路径的环境变量（支持侧与判据都用它）。
///
/// 判据用它把日志写进临时目录（不让测试污染用户的 `%LOCALAPPDATA%`）；
/// 支持侧用它把日志指到一个方便收集的位置。
///
/// **设了它就只写它**（见 [`log_candidates`]）：显式覆盖是契约，兜底不许偷偷换地方。
pub const LOG_PATH_ENV: &str = "DRAFTLINK_STARTUP_LOG";

/// 关掉"启动失败后停住等回车"的环境变量（**非空**即关）。
///
/// 门禁里的真进程判据必须设它：否则一个没有 stdin 的子进程会挂住等人按键，
/// 而"判据挂住"与"产品有问题"必须分得开。
pub const NO_HOLD_ENV: &str = "DRAFTLINK_NO_HOLD";

/// 这次构建出来的是**哪一种外壳**（判据会断言它，也是"原始事实"里的一行）。
///
/// - `standalone`：`generate_context!` 把 `packages/ui/dist` **内嵌**进二进制（双击即用的生产形态）；
/// - 否则：加载 `devUrl`（开发形态，必须有前端 dev server 在跑）。
///
/// 这两种形态的失败原因**不一样**（一个看内嵌资源，一个看 dev server 起没起），
/// 因此它必须是**编译期**就知道的事实，而不是运行期猜的。
pub const BUILD_MODE: &str = if cfg!(feature = "standalone") {
    "standalone（内嵌前端）"
} else {
    "dev-server（加载 devUrl）"
};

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
///
/// 后半段三个字段是第 85 轮加的：它们是**实测或登记**出来的（见 [`probe`]），
/// 不是推断 —— `None` 一律读作"没测"，而不是"没问题"。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupFacts {
    /// WebView2 运行时的状态。
    pub webview2: Webview2State,
    /// 原始报错原文（Tauri / WebView2 / 操作系统的）。
    pub error_text: String,
    /// 看起来有交互式桌面吗（启发式：看 `SESSIONNAME`；`None` = 判断不了）。
    pub interactive_desktop: Option<bool>,
    /// 启动失败的日志主路径（[`default_log_path`]；支持侧可用 `DRAFTLINK_STARTUP_LOG` 覆盖）。
    pub log_path: PathBuf,
    /// **登记**下来的界面数据目录（WebView2 的 user data folder）。
    ///
    /// 由 `main.rs` 在装兜底之前用 `crate::webview_data_dir::remember_resolved` 登记；
    /// `None` = 这次运行没登记过 = **没测**（不是"没这个目录"）。
    pub webview_data_dir: Option<PathBuf>,
    /// 上面那个目录**实测**能不能写（写探针的结论；`None` = 没测）。
    pub webview_data_dir_writable: Option<bool>,
    /// 日志主路径的**父目录实测**能不能写（写探针的结论；`None` = 没测）。
    pub log_dir_writable: Option<bool>,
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
    /// **实测**界面数据目录写不进去，且创建界面时被拒绝访问（G-95/G-96）。
    WebviewDataDirNotWritable,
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
    /// 日志**主**路径（人可照做的那一个；真正写到哪一个由 [`LogOutcome`] 说）。
    pub log_path: PathBuf,
}

/// 这次失败**日志到底有没有落盘、落在哪**（[`record_failure`] 的结论）。
///
/// 刻意不让调用方拿到 `io::Result`：`Err` 只说"最后那次失败了"，
/// 说不清"一共试过哪些位置"，而后者正是用户要发回来的现场之一。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogOutcome {
    /// 写成了（带**实际**写入的路径）。
    Written(PathBuf),
    /// 一个位置都没写成：带上试过的全部候选与最后一次的 io 错误。
    NotWritten {
        /// 依次试过的候选（顺序与 [`log_candidates`] 一致）。
        tried: Vec<PathBuf>,
        /// 最后一次的 io 错误文本（给支持侧看的原始原因）。
        reason: String,
    },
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

/// "能不能写"的**实测**三态措辞（判据与原始事实共用，免得两处各写一遍）。
fn writability_text(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "实测可写",
        Some(false) => "实测写不进去",
        None => "没测",
    }
}

/// 诊断里要写出来的数据目录（拿不到就明说"没登记"，绝不编一个路径）。
fn data_dir_shown(facts: &StartupFacts) -> String {
    match &facts.webview_data_dir {
        Some(dir) => dir.display().to_string(),
        None => "（这次运行没有登记数据目录）".to_string(),
    }
}

/// **把事实归类成一份可照做的诊断**（纯函数：不碰文件系统、不读时间）。
///
/// 优先级刻意排过：**先说最可能被用户立刻修好的那一类**，并且每次都给"怎么把信息给到我们"。
///
/// 日志去向**不在这里**：[`diagnose`] 只负责"结论 + 该做什么 + 原始事实"，
/// 最后那一段由 [`render`] 按 [`LogOutcome`] 补上（写之前不许断言写成了）。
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
        (FailurePhase::Startup, Cause::WebviewDataDirNotWritable) => {
            actions.push(format!(
                "界面数据目录现在是 {}，实测写不进去：把这一条数据目录换到一个确定写得进去的地方——设置环境变量 DRAFTLINK_WEBVIEW_DATA_DIR 指向它，然后重开 DraftLink。",
                data_dir_shown(facts)
            ));
            // **一条可证伪的动作**（评审意见，2026-10-04）：我们**量到**的是"这个目录写不进去"，
            // 那是这台机器的**环境事实**，**不等于**"这次失败就是它造成的"。给用户一个能自己判的办法。
            actions.push(
                "换完再试一次，看报错有没有变化：变了或不再出现 ⇒ 就是它；一字不差 ⇒ 原因在别处，请把下面「原始事实」整段发回支持。"
                    .to_string(),
            );
            actions.push(
                "如果这台机器由 IT 统一管理：请管理员给这个目录放行（或把数据目录改到用户自己的可写目录）。"
                    .to_string(),
            );
            actions
                .push("仍然不行：把下面「原始事实」整段（加上日志，如果有）发回支持。".to_string());
            // 结论只说**量到的那件事**，并把"事实"与"因果"分开：只有报错文本真的那样说，
            // 才补一句"这次就是它挡住的"。第 85 轮实测过：同一条链条也会以 `os error 183` 出现
            // （那时**不许**写"被拒绝访问"）。
            if looks_like_access_denied(&facts.error_text) {
                "DraftLink 起不来：界面要用的数据目录建不出来（本机实测写不进去），创建界面时被拒绝访问，多半就是它挡住的。"
                    .to_string()
            } else {
                "DraftLink 起不来：界面要用的数据目录建不出来（本机实测写不进去）—— 但这次报错的原文与它无关，原因可能在别处（见「原始事实」）。"
                    .to_string()
            }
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
            "DraftLink 起不来：没能在本机认出是哪一类原因，但已经把查到的环境信息列在下面了。"
                .to_string()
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
        (FailurePhase::Runtime, Cause::WebviewDataDirNotWritable) => {
            actions.push(
                "先把当前工程另存一份（崩溃前未保存的编辑可能需要重做；日志里有时间点）。"
                    .to_string(),
            );
            actions.push("把下面「原始事实」与日志一起发给支持。".to_string());
            "DraftLink 崩了：界面数据目录在中途写不进去了（磁盘满/权限被改/目录被别的程序锁住都可能）。"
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
            "DraftLink 崩了：没能在本机认出原因，但已经把查到的环境信息列在下面了。".to_string()
        }
    };

    StartupDiagnosis {
        headline,
        actions,
        facts: describe_facts(facts),
        cause,
        log_path: facts.log_path.clone(),
    }
}

/// 归类（纯函数）。
///
/// 顺序有讲究：**实测的事实排在启发式之前，启发式排在文本匹配之前**。
/// 因此"数据目录实测不可写"（实测）压过"看起来没有桌面"（启发式），
/// 而"看着像拒绝访问"（文本）排在最后 —— 它只是措辞的依据，不是证据。
fn classify(phase: FailurePhase, facts: &StartupFacts) -> Cause {
    // ① 确定没装运行时 ⇒ 先修这个（其它都白搭）。
    if facts.webview2 == Webview2State::Missing {
        return Cause::WebviewMissing;
    }
    // ② **实测**：启动期、数据目录确实写不进去 ⇒ 就是它。**不看报错文本**。
    //
    //    第 85 轮的端到端实验（F2）把这条改宽了：把数据目录指到一个不可能建出来的位置时，
    //    报错是 `os error 183`（"当文件已存在时，无法创建该文件"），**不是**"拒绝访问"，
    //    于是"实测写不进去"这条**确定的事实**被文本匹配挡住，结论退回
    //    "没能认出是哪一类 + 先重开一次" —— 同一份报告里自相矛盾。
    //    纪律本来就是"确定的事实排在推断之前"：**写不进去是量出来的**，文本只是措辞依据。
    //    只在启动期采用：运行期的崩溃有别的可能（而那两种情况该说的话不同）。
    if phase == FailurePhase::Startup && facts.webview_data_dir_writable == Some(false) {
        return Cause::WebviewDataDirNotWritable;
    }
    // ③ 桌面这一条是启发式 ⇒ 只在"看起来没有桌面"且确实是启动期时采用；
    //    运行期不受它影响（运行期一定有窗口，否则早就失败了）。
    if phase == FailurePhase::Startup && facts.interactive_desktop == Some(false) {
        return Cause::NoDesktop;
    }
    // ④ 文本匹配（最弱的一条：只说明"像"，不说明"是"）。
    if looks_like_access_denied(&facts.error_text) {
        return Cause::AccessDenied;
    }
    // ⑤ 分不清就是分不清。
    Cause::Unknown
}

/// 原始事实（逐行，供复制粘贴）。
///
/// 每一行都要能一眼看出**是实测还是没测** —— 这是第 85 轮的核心教训：
/// 把没测的东西写成事实，比不知道更糟。
fn describe_facts(facts: &StartupFacts) -> Vec<String> {
    let data_dir = match &facts.webview_data_dir {
        Some(dir) => format!(
            "WebView2 数据目录：{}（{}）",
            dir.display(),
            writability_text(facts.webview_data_dir_writable)
        ),
        None => "WebView2 数据目录：没测（这次运行没有登记数据目录）".to_string(),
    };
    let log_dir = match facts
        .log_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        Some(dir) => format!(
            "日志主路径所在目录：{}（{}）",
            dir.display(),
            writability_text(facts.log_dir_writable)
        ),
        None => "日志主路径所在目录：没测".to_string(),
    };
    vec![
        format!("错误原文：{}", facts.error_text.trim()),
        match &facts.webview2 {
            Webview2State::Present(version) => format!("WebView2 运行时：已安装（{version}）"),
            Webview2State::Missing => {
                "WebView2 运行时：**没有找到**（查过 Evergreen 的标准安装位置）".to_string()
            }
            Webview2State::Unknown => {
                // 三种原因都要写出来（评审补的第三种）：目录存在但里面没有可执行文件，
                // 与"非 Windows""环境变量缺失"一样查不出确定结论 —— 不许说得比知道的更多。
                "WebView2 运行时：查不出来（非 Windows / 环境变量缺失 / 目录里没有可执行文件）"
                    .to_string()
            }
        },
        match facts.interactive_desktop {
            Some(true) => "交互式桌面：看起来有（按 SESSIONNAME 判断，启发式）".to_string(),
            Some(false) => "交互式桌面：看起来**没有**（按 SESSIONNAME 判断，启发式）".to_string(),
            None => "交互式桌面：判断不了".to_string(),
        },
        data_dir,
        log_dir,
        format!("外壳构建模式：{BUILD_MODE}"),
        format!("日志路径：{}", facts.log_path.display()),
        format!("程序版本：{}", env!("CARGO_PKG_VERSION")),
    ]
}

/// 探测本机的启动前提（**只用于失败时归类**，不用于提前阻断）。
///
/// `log_path` 由调用方给（默认取 [`default_log_path`]，支持侧可用 `DRAFTLINK_STARTUP_LOG` 覆盖）。
///
/// 三个新字段的来源是**实测/登记**，不是推断：
/// - 数据目录路径来自 `crate::webview_data_dir::resolved_for_probe()`（`main.rs` 登记的那一个）；
/// - 两个"能不能写"来自 `probe_writable` 的写探针；没登记/取不出父目录就是 `None`（= 没测）。
pub fn probe(log_path: PathBuf, error_text: &str) -> StartupFacts {
    let webview_data_dir = crate::webview_data_dir::resolved_for_probe();
    let webview_data_dir_writable = webview_data_dir
        .as_deref()
        .map(crate::webview_data_dir::probe_writable);
    let log_dir_writable = log_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(crate::webview_data_dir::probe_writable);
    StartupFacts {
        webview2: probe_webview2(),
        error_text: error_text.to_string(),
        interactive_desktop: probe_interactive_desktop(),
        log_path,
        webview_data_dir,
        webview_data_dir_writable,
        log_dir_writable,
    }
}

/// 默认日志路径：Windows 用 `%LOCALAPPDATA%\DraftLink\logs`，其它平台用 `$XDG_STATE_HOME`/`$HOME`，
/// 都拿不到就落到临时目录（**永远给得出一个路径**，因为"日志在哪"本身就是要告诉用户的信息）。
///
/// 设了 [`LOG_PATH_ENV`] 就直接是它（**单元素**，见 [`log_candidates`]）。
#[must_use]
pub fn default_log_path() -> PathBuf {
    let override_path = std::env::var_os(LOG_PATH_ENV).filter(|value| !value.is_empty());
    if let Some(path) = override_path {
        return PathBuf::from(path);
    }
    let base = data_root().unwrap_or_else(std::env::temp_dir);
    base.join("logs").join("startup-failure.log")
}

/// 启动失败日志的**候选位置**（按尝试顺序）。
///
/// 这是第 85 轮的正解：**一条路被挡住不能等于没有现场**。
///
/// - 设了 [`LOG_PATH_ENV`] ⇒ **只有它一个**（显式覆盖是契约：支持侧靠它收集日志，
///   偷偷换地方会让"为什么这个文件不在我说的位置上"变成一个假缺陷）；
/// - 否则依次是：① `%LOCALAPPDATA%\DraftLink\logs\startup-failure.log`（现状不变）；
///   ② **exe 同级** `draftlink-startup-failure.log`（**这一条正好救本次那个场景**：
///   被限制在"只能写某个目录之内"时，外壳往往还写得回自己所在的位置）；
///   ③ `%TEMP%\draftlink-startup-failure.log`；④ 当前目录 `draftlink-startup-failure.log`。
///
/// 取不到 exe 路径就跳过 ②（不猜、不造假路径）。
#[must_use]
pub fn log_candidates() -> Vec<PathBuf> {
    if let Some(explicit) = std::env::var_os(LOG_PATH_ENV).filter(|value| !value.is_empty()) {
        return vec![PathBuf::from(explicit)];
    }
    let mut candidates = vec![default_log_path()];
    if let Some(dir) = exe_dir() {
        let beside_exe = dir.join("draftlink-startup-failure.log");
        if !candidates.contains(&beside_exe) {
            candidates.push(beside_exe);
        }
    }
    let temp = std::env::temp_dir().join("draftlink-startup-failure.log");
    if !candidates.contains(&temp) {
        candidates.push(temp);
    }
    let cwd = PathBuf::from("draftlink-startup-failure.log");
    if !candidates.contains(&cwd) {
        candidates.push(cwd);
    }
    candidates
}

/// 当前可执行文件所在目录（取不到就 `None` —— 那就跳过"exe 同级"这条候选）。
fn exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.parent().map(Path::to_path_buf)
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

/// 把一次失败**记录下来**：按 [`log_candidates`] 依次尝试，返回**如实**的结果。
///
/// 只吃 [`StartupDiagnosis`]：诊断里已经带着结论、该做什么与原始事实 ——
/// 再传一份 `facts` 就等于同一个东西有两份来源（少一个参数，少一条能漂移的路）。
///
/// "日志写不下来"**不会**掩盖原始问题：调用方照样把诊断打印出来
/// （这时 [`render`] 的最后一段会说"没能落盘"，并请用户把整段复制/截图发回来）。
pub fn record_failure(diagnosis: &StartupDiagnosis) -> LogOutcome {
    record_failure_with(&log_candidates(), diagnosis)
}

/// 按**给定**候选逐个尝试写日志（把"逐个接手"这件事单拎出来，好让判据能喂一份
/// "第一个注定写不成、第二个可写"的列表 —— 只判候选**列表成员**是不够的，
/// 评审指出：那样"回退根本不生效"也能绿）。
fn record_failure_with(candidates: &[PathBuf], diagnosis: &StartupDiagnosis) -> LogOutcome {
    let mut tried: Vec<PathBuf> = Vec::with_capacity(candidates.len());
    let mut last_reason = "没有可尝试的日志位置".to_string();
    for path in candidates {
        tried.push(path.clone());
        match write_log(path, diagnosis) {
            Ok(()) => return LogOutcome::Written(path.clone()),
            // 不在这里打日志：这个函数正是**没有日志可用**时跑的那条路。
            Err(error) => last_reason = error.to_string(),
        }
    }
    LogOutcome::NotWritten {
        tried,
        reason: last_reason,
    }
}

/// 往**一个确定的位置**写日志（失败就把 io 错误交给调用方换下一个候选）。
fn write_log(path: &Path, diagnosis: &StartupDiagnosis) -> std::io::Result<()> {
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
    // 走到这里 = 这个位置**真的打开了**（文件已建/已打开）⇒ 最后一段可以说实话。
    // **屏幕上说的与盘上写的必须是同一份**：正文一律走 [`render`]。
    // （第一版这里自己拼了一遍，于是日志里有 `-- 该做什么 --` 而屏幕上没有 ——
    //   被 `tests/startup_failure_is_actionable.rs` 当场判出。两处各拼一遍就是两份真相。）
    write!(
        file,
        "{}",
        render(diagnosis, &LogOutcome::Written(path.to_path_buf()))
    )?;
    writeln!(file)?;
    file.flush()?;
    Ok(())
}

/// 诊断文本（**打印与写日志共用同一份**：两处各写一遍就是第二份真相）。
///
/// 结构固定为四段：结论 → 该做什么 → 原始事实 → **日志去向**。
/// 最后一段必须**如实**：[`LogOutcome::Written`] 才说"日志已写到"，
/// [`LogOutcome::NotWritten`] 就说"没能落盘"并请用户把整段复制/截图发回来 ——
/// 绝不在写之前断言写成了（那正是"把猜测当事实"）。
#[must_use]
pub fn render(diagnosis: &StartupDiagnosis, log: &LogOutcome) -> String {
    let mut text = String::new();
    text.push_str("\n================ DraftLink 起不来（诊断如下）================\n");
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
    text.push_str("-- 日志去向 --\n");
    match log {
        LogOutcome::Written(path) => {
            text.push_str("  ");
            text.push_str(&format!(
                "日志已写到：{}（把它和上面的原文一起发回来，我们按它定位）。",
                path.display()
            ));
            text.push('\n');
        }
        LogOutcome::NotWritten { tried, reason } => {
            let tried_text = tried
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("；");
            text.push_str("  ");
            text.push_str(&format!(
                "**日志没能落盘**（原因：{reason}；试过：{tried_text}）—— 请把上面这一整段直接复制/截图发回来，这次没有日志文件可发。"
            ));
            text.push('\n');
        }
    }
    text.push_str("=========================================================\n");
    text
}

/// 走完"失败 → 探测 → 归类 → 记录 → 渲染"这条路的唯一实现。
///
/// 返回渲染好的文本与**如实的**日志结论 —— 调用方决定是否 `exit`。
/// 打印与写盘共用同一份 [`render`]：屏幕上说的与盘上写的必然是同一份话。
pub fn report_failure(phase: FailurePhase, error_text: &str) -> (String, LogOutcome) {
    let facts = probe(default_log_path(), error_text);
    let diagnosis = diagnose(phase, &facts);
    let log = record_failure(&diagnosis);
    let text = render(&diagnosis, &log);
    (text, log)
}

/// 装上 panic 兜底：**任何** panic 都会先给出可操作提示（原始 panic 仍照常打印）。
///
/// 三个刻意的选择：
/// - 退出码固定为 [`EXIT_STARTUP_FAILED`]：让"启动失败"可被脚本与用户区分；
/// - 优先判"启动期还是运行期"（用一个原子标记，由外壳在起来之后置位）——
///   同一个报错，在启动期说"起不来"，在运行期要说"先把工程另存一份"；
/// - 顺序是「可操作提示 → 原始 panic → **停住** → 退出」：双击时"一闪即关"会让用户
///   连看一眼都做不到，[`hold_console_open`] 就是为此而停（`DRAFTLINK_NO_HOLD=1` 可关）。
///   **交付形态没有控制台**（G-97）时，第一步由 [`print_and_open_report`] 换成"报告窗口"，
///   原始 panic 仍然照旧打印（有控制台时可见；没有时它只进日志 —— 用户需要的是前面那几句）。
pub fn install_panic_reporter() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let error_text = panic_text(info);
        let phase = if shell_started() {
            FailurePhase::Runtime
        } else {
            FailurePhase::Startup
        };
        let (text, recorded) = report_failure(phase, &error_text);
        // ① 先给用户能照做的那一段（没有控制台时它会另开一个报告窗口，G-97）。
        print_and_open_report(&text, &recorded);
        // ② 再保留原始 panic（支持侧需要它，而它排在后面就不会挡路）。
        previous(info);
        let _ = std::io::stderr().flush();
        // ③ **停住**：这一句就是"双击闪退看不到原因"的正解之一。
        hold_console_open();
        std::process::exit(EXIT_STARTUP_FAILED);
    }));
}

/// 启动失败后该不该**停住等一次回车**（纯函数，判据穷举它）。
///
/// - `no_hold` 非空 ⇒ `false`（门禁与自动化必须能一口气跑完，不许挂住等人按键）；
/// - 否则等于 `stdin_is_a_terminal`：**只有在真的有终端可读时**才停
///   （没有终端还去读 stdin，只会得到一个立刻 EOF 的空转，留不住任何东西）。
#[must_use]
pub fn should_hold_console(stdin_is_a_terminal: bool, no_hold: Option<&str>) -> bool {
    if no_hold.is_some_and(|value| !value.is_empty()) {
        return false;
    }
    stdin_is_a_terminal
}

/// `DRAFTLINK_NO_HOLD` 有没有被设置（空值**不算**设置：空字符串是"配错了"，不是"关掉"）。
fn no_hold_requested() -> Option<&'static str> {
    std::env::var_os(NO_HOLD_ENV)
        .filter(|value| !value.is_empty())
        .map(|_| "1")
}

/// 把失败的窗口**留住**：打印一句人话，等一次回车（忽略任何读取错误）。
///
/// 刻意不用系统弹窗：那需要 FFI/unsafe，而本仓 `unsafe_code = "forbid"`。
/// **交付形态（release）没有控制台**，这条在那边停不住任何东西 —— 那一半由
/// [`print_and_open_report`] 补上（G-97）。
pub fn hold_console_open() {
    if should_hold_console(std::io::stdin().is_terminal(), no_hold_requested()) {
        eprintln!("按回车键关闭这个窗口。");
        let _ = std::io::stderr().flush();
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

// ===========================================================================
// G-97：交付形态（release，没有控制台）也要**在屏幕上说得出话**
// ===========================================================================

/// 报告窗口开头那句说明（**先说这是什么**，再说内容）。
///
/// 它只出现在"给人看的那一份"里，不进日志：日志是给支持侧读的原始现场，
/// 多一段界面用语会让它变成第二份真相。
pub const REPORT_VIEW_BANNER: &str = "\
DraftLink 没能启动。下面是失败报告（其中最后一段会说明日志写到了哪里 —— 也可能说明没能落盘）。\n\
看完这一页可以关掉；如果要把问题报给我们，请把整个文件一起发回来。\n\
\n";

/// 交付形态失败时该不该**另开一个窗口**给用户看（纯函数，判据穷举四象限）。
///
/// 判据不是"是不是 release 构建"，而是**此刻有没有控制台可看** —— 这才是用户能不能看见的原因：
/// - `no_hold` 非空 ⇒ `false`：脚本 / 门禁 / 自动化**不许弹窗**（那会变成新的挂起源）；
/// - 否则 = `!stderr_is_a_terminal`：debug 在终端里跑时 `stderr` 是终端（有控制台，不用另开），
///   release 双击时 `stderr` 不是终端（**没有任何控制台**，必须另开）。
#[must_use]
pub fn should_open_report_view(stderr_is_a_terminal: bool, no_hold: Option<&str>) -> bool {
    if no_hold.is_some_and(|value| !value.is_empty()) {
        return false;
    }
    !stderr_is_a_terminal
}

/// "给人看的那一份"写到哪里（纯函数）。
///
/// 优先**日志的同级目录**（现场集中在一处，用户不用去两个地方找）；
/// 日志一个位置都没写成时退回系统临时目录（那时日志文件本身就不存在，能写哪儿算哪儿）。
#[must_use]
pub fn report_view_path(log: &LogOutcome, temp_dir: &Path) -> PathBuf {
    match log {
        LogOutcome::Written(log_path) => log_path.with_file_name("startup-failure-view.txt"),
        LogOutcome::NotWritten { .. } => temp_dir.join("draftlink-startup-failure-view.txt"),
    }
}

/// 写"给人看的那一份"：**BOM + 说明 + 原文**。
///
/// 刻意带 UTF-8 BOM：老版记事本对"无 BOM 的 UTF-8"会按系统 ANSI 解码，
/// 于是中文整页变乱码 —— 那等于又回到"屏幕上有字但读不懂"。Windows 记事本、
/// VS Code、浏览器都能正确识别带 BOM 的 UTF-8。
fn write_report_view(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut bytes: Vec<u8> = Vec::with_capacity(text.len() + 3 + REPORT_VIEW_BANNER.len());
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(REPORT_VIEW_BANNER.as_bytes());
    bytes.extend_from_slice(text.as_bytes());
    std::fs::write(path, bytes)
}

/// 打开这份报告用哪个程序（纯函数：判据只判"打开的是哪份文件"，不真的起进程）。
///
/// Windows 用 `notepad.exe`（Win10 起对 UTF-8 友好、永远存在、不联网）；
/// 其它平台用 `xdg-open`（交付目标只有 Windows，这一支是为了不在别的平台上编译不过）。
#[must_use]
pub fn report_viewer_command(path: &Path) -> (String, Vec<String>) {
    let file = path.display().to_string();
    #[cfg(windows)]
    {
        ("notepad.exe".to_string(), vec![file])
    }
    #[cfg(not(windows))]
    {
        ("xdg-open".to_string(), vec![file])
    }
}

/// **交付形态的可见性兜底**：打印 + （没有控制台且允许时）把报告写文件并用系统查看器打开。
///
/// 这是 G-97 的正解：release 构建 `windows_subsystem = "windows"` ⇒ `eprint!` 与
/// `hold_console_open` 都到不了用户眼前；而本仓 `unsafe_code = "forbid"` ⇒ 不能用
/// Win32 `MessageBoxW`。于是改成"**报告 → UTF-8 文件 → 记事本窗口**"：
/// 屏幕上一定出现一份读得懂的中文报告，且它和日志是同一段 [`render`] 文本。
///
/// 起不来查看器**不算失败**：日志已经落盘，用户仍能照最后一段"日志去向"去做；
/// 这里绝不因为"弹不出窗口"而改变退出码或撒谎说"已经显示了"。
pub fn print_and_open_report(text: &str, log: &LogOutcome) {
    // ① 有控制台（debug / 终端里跑）时，这句话就是用户看到的东西。
    eprint!("{text}");
    let _ = std::io::stderr().flush();
    // ② 没有控制台（release 双击）时，另开一个窗口把同一份报告摆到屏幕上。
    if !should_open_report_view(std::io::stderr().is_terminal(), no_hold_requested()) {
        return;
    }
    let path = report_view_path(log, &std::env::temp_dir());
    if write_report_view(&path, text).is_err() {
        // 写不出"给人看的那一份"时，退回旧行为：至少别把进程挂在这里。
        return;
    }
    let (program, args) = report_viewer_command(&path);
    // 起不来也不报错：`eprint!` 已经打过、日志已经写过，这条路只是"尽力让屏幕有东西"。
    let _ = std::process::Command::new(program).args(args).spawn();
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

    /// 环境变量是**进程级**的，而 `cargo test` 默认并行跑 —— 碰环境变量的判据必须排队，
    /// 否则"设了 `DRAFTLINK_STARTUP_LOG` 的判据"会与"没设的判据"互相把对方判红。
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        // 前一个持有者 panic 过也要继续：锁被毒化不等于这条判据该失败。
        ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 恢复一个环境变量到"之前的样子"。
    fn restore_env(key: &str, previous: Option<std::ffi::OsString>) {
        match previous {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    /// 判据用的临时目录。
    ///
    /// 它**必须**跟着 `DRAFTLINK_TEST_TMP` 走（与 `crates/server/tests/server_process.rs` 同一条约定）：
    /// 本机的受限会话里子进程写不了 C 盘的 `%TEMP%`（`os error 5`），
    /// 而"测试红了"与"环境不让写"必须分得开 —— 判据红在权限上是最容易被误读成产品缺陷的一种红。
    fn temp_dir(tag: &str) -> PathBuf {
        let base = std::env::var_os("DRAFTLINK_TEST_TMP")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("draftlink-startup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// 判据用的临时日志路径（主路径；真正写哪儿由候选与环境变量决定）。
    fn temp_log(tag: &str) -> PathBuf {
        temp_dir(tag).join("startup-failure.log")
    }

    /// 一份"本机看起来一切正常"的事实（新字段默认**实测可写**）。
    fn facts(error_text: &str) -> StartupFacts {
        StartupFacts {
            webview2: Webview2State::Present("154.0.4258.48".to_string()),
            error_text: error_text.to_string(),
            interactive_desktop: Some(true),
            log_path: temp_log("facts"),
            webview_data_dir: Some(temp_dir("facts-data")),
            webview_data_dir_writable: Some(true),
            log_dir_writable: Some(true),
        }
    }

    #[test]
    fn the_real_failure_from_round_72_is_classified_as_access_denied() {
        // 这一条就是 2026-10-03 第 72 轮的原样文本（本机实测）。
        // 数据目录**实测可写** ⇒ 不许把这次失败说成"数据目录建不出来"（这是顺序判据）。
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
    fn the_round_85_failure_names_the_webview_data_dir_and_how_to_move_it() {
        // 2026-10-04 实测：数据目录写不进去 + os error 5 ⇒ 必须点名这一类，
        // 而且第一条动作必须**告诉用户怎么改**（点名那个环境变量）。
        let mut probe = facts("Failed to setup app: 拒绝访问。 (os error 5)");
        probe.webview_data_dir = Some(PathBuf::from(r"D:\restricted\internal.draftlink.desktop"));
        probe.webview_data_dir_writable = Some(false);
        let diagnosis = diagnose(FailurePhase::Startup, &probe);
        assert_eq!(diagnosis.cause, Cause::WebviewDataDirNotWritable);
        assert!(
            diagnosis.headline.contains("数据目录建不出来"),
            "{}",
            diagnosis.headline
        );
        let first = diagnosis.actions.first().expect("第一条动作必须在");
        assert!(
            first.contains("DRAFTLINK_WEBVIEW_DATA_DIR"),
            "第一条动作必须点名怎么改：{first}"
        );
        assert!(
            first.contains(r"D:\restricted\internal.draftlink.desktop"),
            "第一条动作必须写出**现在是哪个目录**：{first}"
        );
        assert!(diagnosis.actions.len() >= 3, "{:?}", diagnosis.actions);
    }

    #[test]
    fn a_measured_data_dir_failure_is_named_even_when_the_text_says_something_else() {
        // 第 85 轮的端到端实验（F2）把这条**改宽**了：数据目录**实测**写不进去时，
        // 报错也可能不是"拒绝访问"（那次实测拿到的是 `os error 183`）。
        // 那时结论必须仍然点名数据目录（那是**量出来的事实**），但**不许**谎称"被拒绝访问"。
        let mut probe =
            facts("Failed to setup app: 当文件已存在时，无法创建该文件。 (os error 183)");
        probe.webview_data_dir = Some(PathBuf::from(r"D:\blocked\child"));
        probe.webview_data_dir_writable = Some(false);
        let diagnosis = diagnose(FailurePhase::Startup, &probe);
        assert_eq!(diagnosis.cause, Cause::WebviewDataDirNotWritable);
        assert!(
            diagnosis.headline.contains("实测写不进去"),
            "{}",
            diagnosis.headline
        );
        assert!(
            !diagnosis.headline.contains("被拒绝访问"),
            "报错原文不是拒绝访问时不许那样写：{}",
            diagnosis.headline
        );
        assert!(
            diagnosis.headline.contains("原始事实"),
            "要把用户引到原文：{}",
            diagnosis.headline
        );
    }

    #[test]
    fn an_unmeasured_data_dir_is_never_reported_as_a_measured_failure() {
        // **没测 ≠ 事实**：只有路径、没探过可写性时，不许归到"实测写不进去"那一类。
        let mut probe = facts("拒绝访问。 (os error 5)");
        probe.webview_data_dir = Some(PathBuf::from(r"D:\unknown\internal.draftlink.desktop"));
        probe.webview_data_dir_writable = None;
        let diagnosis = diagnose(FailurePhase::Startup, &probe);
        assert_ne!(
            diagnosis.cause,
            Cause::WebviewDataDirNotWritable,
            "没测就不许当成实测的结论"
        );
        assert_eq!(diagnosis.cause, Cause::AccessDenied);
        let text = render(&diagnosis, &LogOutcome::Written(PathBuf::from("probe.log")));
        assert!(text.contains("WebView2 数据目录："), "{text}");
        assert!(
            text.contains("（没测）"),
            "原始事实里必须写「没测」：{text}"
        );
    }

    #[test]
    fn the_data_dir_cause_is_not_silently_reachable_at_runtime() {
        // 诚实边界：按冻结的归类顺序，运行期的「拒绝访问」先归 `AccessDenied`——
        // 因此 `(Runtime, WebviewDataDirNotWritable)` 那一格**目前不可达**。
        // 这里把它钉下来，免得以后有人以为它被覆盖了（文案仍写全：match 必须覆盖两个阶段）。
        let mut probe = facts("拒绝访问。 (os error 5)");
        probe.webview_data_dir_writable = Some(false);
        assert_eq!(
            diagnose(FailurePhase::Runtime, &probe).cause,
            Cause::AccessDenied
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
        // 数据目录的**四态**：没登记 / 有路径但没测 / 实测可写 / 实测写不进去。
        let measured = PathBuf::from(r"D:\somewhere\internal.draftlink.desktop");
        let data_dirs = [
            (None, None),
            (Some(measured.clone()), None),
            (Some(measured), Some(true)),
            (
                Some(PathBuf::from(r"D:\restricted\internal.draftlink.desktop")),
                Some(false),
            ),
        ];
        // 日志主路径所在目录也是实测三态。
        let log_dirs = [None, Some(true), Some(false)];
        for phase in phases {
            for webview2 in &webviews {
                for error_text in texts {
                    for interactive in desktops {
                        for (data_dir, writable) in &data_dirs {
                            for log_dir in log_dirs {
                                let mut probe = facts(error_text);
                                probe.webview2 = webview2.clone();
                                probe.interactive_desktop = interactive;
                                probe.webview_data_dir = data_dir.clone();
                                probe.webview_data_dir_writable = *writable;
                                probe.log_dir_writable = log_dir;
                                let label =
                                    format!("{phase:?}/{webview2:?}/{error_text}/{interactive:?}/{writable:?}/{log_dir:?}");
                                let diagnosis = diagnose(phase, &probe);
                                assert!(
                                    diagnosis.actions.len() >= 2,
                                    "{label} ⇒ 没有可执行的下一步"
                                );
                                assert!(!diagnosis.headline.trim().is_empty(), "{label}");
                                assert!(
                                    diagnosis
                                        .actions
                                        .iter()
                                        .all(|action| !action.trim().is_empty()),
                                    "{label} ⇒ 有空动作：{:?}",
                                    diagnosis.actions
                                );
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
                                let rendered = render(
                                    &diagnosis,
                                    &LogOutcome::Written(PathBuf::from("probe.log")),
                                );
                                if !error_text.is_empty() {
                                    assert!(
                                        rendered.contains(error_text),
                                        "{label} ⇒ 原始事实里必须保留错误原文"
                                    );
                                }
                                // 最后一段必须是**日志去向**（不再是在写之前就断言"日志已写到"）。
                                let facts_at =
                                    rendered.find("-- 原始事实").expect("原始事实那一段必须在");
                                let log_at = rendered
                                    .find("-- 日志去向 --")
                                    .expect("日志去向必须是最后一段");
                                assert!(
                                    facts_at < log_at,
                                    "{label} ⇒ 日志去向必须排在原始事实之后：{rendered}"
                                );
                                let tail = rendered
                                    .split_once("-- 日志去向 --")
                                    .map(|(_, tail)| tail)
                                    .unwrap_or("");
                                assert!(tail.contains("日志已写到"), "{label}：{tail}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_missing_runtime_is_named_before_anything_else() {
        let mut probe = facts("拒绝访问。 (os error 5)");
        probe.webview2 = Webview2State::Missing;
        probe.webview_data_dir_writable = Some(false);
        let diagnosis = diagnose(FailurePhase::Startup, &probe);
        // 连"数据目录写不进去"都压不过"运行时根本没装"（那才是先要修的）。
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
    fn the_facts_lines_say_measured_or_not_measured() {
        let mut measured = facts("");
        measured.webview_data_dir = Some(PathBuf::from(r"D:\writable\data"));
        measured.webview_data_dir_writable = Some(true);
        measured.log_dir_writable = Some(false);
        let text = describe_facts(&measured).join("\n");
        assert!(
            text.contains(r"WebView2 数据目录：D:\writable\data（实测可写）"),
            "{text}"
        );
        assert!(
            text.contains("日志主路径所在目录：") && text.contains("（实测写不进去）"),
            "{text}"
        );
        assert!(text.contains("外壳构建模式："), "{text}");

        let mut unmeasured = facts("");
        unmeasured.webview_data_dir = None;
        unmeasured.webview_data_dir_writable = None;
        unmeasured.log_dir_writable = None;
        let text = describe_facts(&unmeasured).join("\n");
        assert!(text.contains("WebView2 数据目录：没测"), "{text}");
        assert!(text.contains("（没测）"), "{text}");
        assert!(!text.contains("实测可写"), "{text}");
    }

    #[test]
    fn the_build_mode_is_one_of_the_two_known_shapes() {
        // 构建模式是**编译期**事实：必须与 feature 一致，也必须出现在原始事实里。
        #[cfg(feature = "standalone")]
        assert_eq!(BUILD_MODE, "standalone（内嵌前端）");
        #[cfg(not(feature = "standalone"))]
        assert_eq!(BUILD_MODE, "dev-server（加载 devUrl）");
        let text = describe_facts(&facts("")).join("\n");
        assert!(
            text.contains(&format!("外壳构建模式：{BUILD_MODE}")),
            "{text}"
        );
    }

    #[test]
    fn the_fallback_actually_takes_over_when_the_first_candidate_cannot_be_written() {
        // 评审意见（2026-10-04）：只判"候选列表里有 exe 同级"**不够** —— 那样"回退根本不生效"
        // 也照样绿。这里直接喂一份 [注定写不成, 可写] 的候选，断言第二个真的接手。
        let occupied = temp_dir("fallback-blocked");
        std::fs::create_dir_all(&occupied).expect("先建父目录");
        let occupied_by_file = occupied.join("occupied");
        std::fs::write(&occupied_by_file, b"x").expect("放一个占位文件：它下面的路径永远建不出来");
        let blocked = occupied_by_file.join("startup-failure.log");
        let writable = temp_log("fallback-taken");
        let diagnosis = diagnose(FailurePhase::Startup, &facts("拒绝访问。 (os error 5)"));

        match record_failure_with(&[blocked.clone(), writable.clone()], &diagnosis) {
            LogOutcome::Written(path) => assert_eq!(path, writable, "必须由第二个候选接手"),
            LogOutcome::NotWritten { tried, reason } => {
                panic!("第二个候选是可写的，不该落到 NotWritten：tried={tried:?} reason={reason}")
            }
        }
        let text = std::fs::read_to_string(&writable).expect("刚写的日志必须读得回来");
        assert!(text.contains(&diagnosis.headline), "{text}");
        let _ = std::fs::remove_dir_all(writable.parent().unwrap());
        let _ = std::fs::remove_dir_all(&occupied);
    }

    #[test]
    fn the_explicit_log_path_is_the_only_candidate() {
        // 显式覆盖是**契约**：设了它就只写它，绝不偷偷换地方。
        let _guard = env_guard();
        let previous = std::env::var_os(LOG_PATH_ENV);
        std::env::set_var(LOG_PATH_ENV, "D:\\tmp\\only-this.log");
        let candidates = log_candidates();
        restore_env(LOG_PATH_ENV, previous);
        assert_eq!(candidates, vec![PathBuf::from("D:\\tmp\\only-this.log")]);
    }

    #[test]
    fn the_default_candidates_start_at_local_appdata_and_include_the_exe_sibling() {
        // 没设覆盖时：第一条仍是现状那条 %LOCALAPPDATA%，并且**必须**含 exe 同级那一条
        // （本次那个场景的正解：被限制在"只能写某个目录之内"时，外壳还写得回自己所在的位置）。
        let _guard = env_guard();
        let previous = std::env::var_os(LOG_PATH_ENV);
        std::env::remove_var(LOG_PATH_ENV);
        let candidates = log_candidates();
        let main = default_log_path();
        restore_env(LOG_PATH_ENV, previous);
        assert_eq!(
            candidates.first(),
            Some(&main),
            "第一条必须还是日志主路径：{candidates:?}"
        );
        let exe = std::env::current_exe().expect("判据进程自己的 exe 路径必须取得到");
        let beside_exe = exe
            .parent()
            .expect("exe 必须有父目录")
            .join("draftlink-startup-failure.log");
        assert!(
            candidates.contains(&beside_exe),
            "必须含 exe 同级那一条（{beside_exe:?}）：{candidates:?}"
        );
        assert!(
            candidates.len() >= 3,
            "至少要有 主路径/exe/临时目录 三条：{candidates:?}"
        );
    }

    #[test]
    fn the_log_path_override_is_honoured() {
        // 支持侧与判据都靠它把日志指到别处（否则测试会污染用户的 %LOCALAPPDATA%）。
        let _guard = env_guard();
        let key = LOG_PATH_ENV;
        let previous = std::env::var_os(key);
        std::env::set_var(key, "D:\\tmp\\custom-startup.log");
        let resolved = default_log_path();
        restore_env(key, previous);
        assert_eq!(resolved, PathBuf::from("D:\\tmp\\custom-startup.log"));
    }

    #[test]
    fn a_writable_log_is_reported_as_actually_written() {
        // 写成了 ⇒ 最后一段点名**实际**路径，且盘上的与屏幕上的逐字同一份。
        let _guard = env_guard();
        let log = temp_log("written");
        let previous = std::env::var_os(LOG_PATH_ENV);
        std::env::set_var(LOG_PATH_ENV, &log);
        let diagnosis = diagnose(FailurePhase::Startup, &facts("拒绝访问。 (os error 5)"));
        let outcome = record_failure(&diagnosis);
        restore_env(LOG_PATH_ENV, previous);
        assert_eq!(outcome, LogOutcome::Written(log.clone()));
        let text = render(&diagnosis, &outcome);
        assert!(
            text.contains(&format!("日志已写到：{}", log.display())),
            "{text}"
        );
        assert!(text.contains("-- 日志去向 --"), "{text}");
        let written = std::fs::read_to_string(&log).expect("日志必须落盘");
        assert!(written.contains("-- 该做什么 --"), "{written}");
        assert!(written.contains("-- 原始事实"), "{written}");
        assert!(
            written.contains(&text),
            "盘上的与屏幕上的必须是同一份话：\n--- 屏幕 ---\n{text}\n--- 盘上 ---\n{written}"
        );
        let _ = std::fs::remove_dir_all(log.parent().expect("有父目录"));
    }

    #[test]
    fn a_log_that_cannot_be_written_says_so_and_never_pretends() {
        // 一个位置都写不成 ⇒ `NotWritten`，而且**不许**出现"日志已写到"。
        let _guard = env_guard();
        let dir = temp_dir("unwritable");
        std::fs::create_dir_all(&dir).expect("临时目录必须建得起来");
        let occupied = dir.join("occupied");
        std::fs::write(&occupied, b"x").expect("写一个占位文件");
        let impossible = occupied.join("startup-failure.log");
        let previous = std::env::var_os(LOG_PATH_ENV);
        std::env::set_var(LOG_PATH_ENV, &impossible);
        let diagnosis = diagnose(FailurePhase::Startup, &facts("拒绝访问。 (os error 5)"));
        let outcome = record_failure(&diagnosis);
        restore_env(LOG_PATH_ENV, previous);
        match &outcome {
            LogOutcome::NotWritten { tried, reason } => {
                assert_eq!(
                    tried,
                    &vec![impossible.clone()],
                    "显式覆盖是契约：只许试它一个"
                );
                assert!(!reason.is_empty(), "原因不许空着");
            }
            LogOutcome::Written(path) => {
                panic!("这个位置不可能写得进去，却报了写到 {path:?}")
            }
        }
        let text = render(&diagnosis, &outcome);
        assert!(
            !text.contains("日志已写到"),
            "没写成就不许说「日志已写到」：\n{text}"
        );
        assert!(text.contains("日志没能落盘"), "{text}");
        assert!(text.contains("试过："), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_failure_is_written_to_disk_with_both_halves() {
        let _guard = env_guard();
        let log = temp_log("writes");
        let previous = std::env::var_os(LOG_PATH_ENV);
        std::env::set_var(LOG_PATH_ENV, &log);
        let diagnosis = diagnose(
            FailurePhase::Startup,
            &facts("Failed to setup app: 拒绝访问。 (os error 5)"),
        );
        let first = record_failure(&diagnosis);
        // 二次失败**追加**而不是覆盖：现场不该被下一次失败抹掉。
        let second = record_failure(&diagnosis);
        restore_env(LOG_PATH_ENV, previous);
        assert_eq!(first, LogOutcome::Written(log.clone()));
        assert_eq!(second, LogOutcome::Written(log.clone()));
        let text = std::fs::read_to_string(&log).expect("刚写的文件必须读得回来");
        assert!(text.contains("拒绝访问"), "{text}");
        assert!(text.contains(&diagnosis.headline), "{text}");
        assert!(text.contains("-- 该做什么 --"), "{text}");
        assert!(text.contains("-- 原始事实"), "{text}");
        assert!(text.contains("-- 日志去向 --"), "{text}");
        let first_len = render(&diagnosis, &first).len();
        assert!(
            text.len() >= first_len * 2,
            "两次失败应当各追加一份（不是覆盖）：{} < {}",
            text.len(),
            first_len * 2
        );
        let _ = std::fs::remove_dir_all(log.parent().expect("有父目录"));
    }

    #[test]
    fn report_failure_prints_and_writes_the_same_words() {
        // "打印的"与"写盘的"必须是同一份（两处各写一遍就是第二份真相）。
        let _guard = env_guard();
        let log = temp_log("report");
        let previous = std::env::var_os(LOG_PATH_ENV);
        std::env::set_var(LOG_PATH_ENV, &log);
        let (text, outcome) = report_failure(FailurePhase::Startup, "拒绝访问。 (os error 5)");
        restore_env(LOG_PATH_ENV, previous);
        assert_eq!(outcome, LogOutcome::Written(log.clone()));
        assert!(text.contains("-- 该做什么 --"), "{text}");
        assert!(text.contains("-- 原始事实"), "{text}");
        assert!(text.contains("-- 日志去向 --"), "{text}");
        assert!(
            text.contains(&format!("日志已写到：{}", log.display())),
            "{text}"
        );
        let written = std::fs::read_to_string(&log).expect("日志必须落盘");
        assert!(
            written.contains(&text),
            "屏幕上的与盘上的必须是同一份话：\n--- 屏幕 ---\n{text}\n--- 盘上 ---\n{written}"
        );
        let _ = std::fs::remove_dir_all(log.parent().expect("有父目录"));
    }

    #[test]
    fn the_probe_measures_instead_of_guessing() {
        // 数据目录这一格是**登记 + 实测**：登记一个确定可写的目录，probe 必须报"实测可写"。
        //
        // 注意 `remember_resolved` 是**进程级一次性**的（`OnceLock`）：它只影响本测试二进制，
        // 而其余判据都用显式构造的 `facts`，因此不会被它带偏。
        let dir = temp_dir("probe-measured");
        std::fs::create_dir_all(&dir).expect("临时目录必须建得起来");
        crate::webview_data_dir::remember_resolved(Some(dir.clone()));
        let probed = probe(temp_log("probe"), "拒绝访问。 (os error 5)");
        assert_eq!(probed.webview_data_dir.as_deref(), Some(dir.as_path()));
        assert_eq!(
            probed.webview_data_dir_writable,
            Some(true),
            "刚建出来的目录必须报实测可写"
        );
        assert_eq!(
            probed.log_dir_writable,
            Some(true),
            "日志主路径的父目录必须报实测可写"
        );
        // 没登记过才是"没测"（这里已经登记过 ⇒ 不许是 None）。
        assert!(
            crate::webview_data_dir::resolved_for_probe().is_some(),
            "登记过就必须读得回来"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_console_is_held_only_for_a_real_terminal_and_the_escape_hatch_wins() {
        // 四种组合（tty × no_hold）+ 空串（空串 = 没设）。
        assert!(!should_hold_console(false, None));
        assert!(should_hold_console(true, None));
        assert!(!should_hold_console(false, Some("1")));
        assert!(!should_hold_console(true, Some("1")));
        assert!(should_hold_console(true, Some("")), "空串必须当作没设");
        assert!(!should_hold_console(false, Some("")));
        assert_eq!(NO_HOLD_ENV, "DRAFTLINK_NO_HOLD");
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

    // -----------------------------------------------------------------
    // G-97：交付形态（release，没有控制台）也要在屏幕上说得出话
    // -----------------------------------------------------------------

    #[test]
    fn a_report_window_is_opened_only_when_there_is_no_console_to_see() {
        // 四象限穷举：判据是"此刻有没有控制台可看"，不是"是不是 release 构建"。
        // ① 终端里有控制台 ⇒ 不另开窗口（debug 下 `cargo run` 就是这一格）；
        assert!(!should_open_report_view(true, None));
        // ② 没有控制台 ⇒ 必须另开（release 双击就是这一格，G-97 的病根）；
        assert!(should_open_report_view(false, None));
        // ③④ `DRAFTLINK_NO_HOLD` 一设，两格都不许弹（脚本/门禁不许被窗口挂住）。
        assert!(!should_open_report_view(true, Some("1")));
        assert!(!should_open_report_view(false, Some("1")));
        // 空值不等于"关掉"（配错了不是关闭）。
        assert!(should_open_report_view(false, Some("")));
    }

    #[test]
    fn the_view_file_is_utf8_bom_banner_plus_the_very_same_report() {
        // "给人看的那一份"必须：① 带 BOM（老记事本才不会把中文显示成乱码）；
        // ② 有说明（先说这是什么）；③ 正文与 [`render`] 逐字节一致（不是第二份真相）。
        let dir = std::env::temp_dir().join(format!(
            "draftlink-startup-view-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|delta| delta.as_nanos())
                .unwrap_or(0)
        ));
        let path = dir.join("startup-failure-view.txt");
        let report = "\n===== 测试用报告 =====\n结论：起不来\n-- 日志去向 --\n  日志已写到：X\n";
        write_report_view(&path, report).expect("写报告文件应当成功");
        let bytes = std::fs::read(&path).expect("读回报告文件应当成功");
        assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]), "必须带 UTF-8 BOM");
        let text = String::from_utf8(bytes.get(3..).expect("BOM 之后必须还有内容").to_vec())
            .expect("BOM 之后必须是合法 UTF-8");
        assert!(text.starts_with(REPORT_VIEW_BANNER), "必须先有说明");
        assert!(text.ends_with(report), "正文必须与 render 的输出逐字节相同");
        // 说明里**不许**谎称"日志已写"（写没写成由报告最后一段说，它可能说"没落盘"）。
        assert!(REPORT_VIEW_BANNER.contains("最后一段"));
        assert!(!REPORT_VIEW_BANNER.contains("已经写进日志文件"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_view_file_lands_beside_the_log_but_falls_back_to_temp_without_one() {
        // ⚠️ B-84（CI 恢复后第一条红，2026-12-05）：这条判据最初把路径硬编码成
        // `C:\logs\...` —— 在 Windows 上绿，在 Linux 上 `Path::parent()` 把整串当成
        // **一个文件名**（反斜杠不是分隔符）⇒ `with_file_name` 只留下文件名，
        // 判据红在 `left: "startup-failure-view.txt" / right: "C:\\logs\\..."`。
        // 修法是让判据用**平台原生的**路径构造：被断言的语义（"落在日志同级"）与
        // 分隔符无关，硬编码一个平台的分隔符只是在测 `std::path` 的实现。
        let log_dir = std::env::temp_dir().join("draftlink-view-beside-log");
        let log = log_dir.join("startup-failure.log");
        let written =
            report_view_path(&LogOutcome::Written(log.clone()), Path::new("ignored-temp"));
        assert_eq!(written, log_dir.join("startup-failure-view.txt"));
        // 日志一个位置都没写成 ⇒ 退回系统临时目录（那时日志文件本身不存在）。
        let temp = std::env::temp_dir();
        let missing = report_view_path(
            &LogOutcome::NotWritten {
                tried: vec![log_dir],
                reason: "拒绝访问".to_string(),
            },
            &temp,
        );
        assert_eq!(missing, temp.join("draftlink-startup-failure-view.txt"));
    }

    #[test]
    fn the_viewer_is_asked_to_open_exactly_the_view_file() {
        let path = PathBuf::from("C:\\logs\\startup-failure-view.txt");
        let (program, args) = report_viewer_command(&path);
        assert!(!program.is_empty(), "必须有一个查看器程序");
        assert_eq!(args, vec![path.display().to_string()], "参数只能是这份文件");
        // Windows 交付形态：记事本，不联网、永远存在。
        #[cfg(windows)]
        assert_eq!(program, "notepad.exe");
    }

    #[test]
    fn writing_the_view_file_into_an_impossible_place_reports_an_error_instead_of_panicking() {
        // 父目录是一个**已存在的文件** ⇒ create_dir_all 必然失败；这条路径只许返回 Err。
        let dir = std::env::temp_dir().join(format!(
            "draftlink-startup-view-blocked-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|delta| delta.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("建测试目录");
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").expect("写占位文件");
        let path = blocker.join("startup-failure-view.txt");
        assert!(write_report_view(&path, "报告").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
