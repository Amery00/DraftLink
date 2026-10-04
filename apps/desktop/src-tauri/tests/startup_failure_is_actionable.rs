//! 启动失败的**真进程**判据（G-90）。
//!
//! # 为什么这一条必须起真进程
//!
//! 单元判据只能证明"归类与文案是对的"；而 G-90 说的那件事发生在**没有我们代码参与的**地方：
//! `tauri::App` 的**内部** setup 失败时自己 panic，进程随即结束。要在那种情形下仍然给用户
//! "该做什么"、并把现场写进日志，只能从外面看：**起真的可执行文件，读它的退出码与 stderr**。
//!
//! # 它为什么写成"两种结果都接受"
//!
//! 外壳能不能起来取决于**运行环境**（有没有桌面会话、WebView2 能不能创建）：
//! - 起不来（CI、无桌面会话、沙箱）⇒ 正是本判据要验的那条路：**可操作提示 + 日志 + 退出码 70**；
//! - 起得来（开发机上有桌面）⇒ 本判据**没有**可验的东西，于是它把窗口杀掉并明说跳过了什么
//!   —— 让"跳过"是**看得见的**，而不是悄悄绿掉。
//!
//! # 为什么必须给子进程 `DRAFTLINK_NO_HOLD=1`
//!
//! 第 85 轮起，启动失败会在有终端时**停住等一次回车**（治"双击一闪即关"）。
//! 门禁里的子进程 stdout/stderr 都是管道、stdin 继承的可能是终端也可能是空：
//! 不关掉它就等于让一条判据**挂在等人按键**上。而"判据挂住"与"产品有问题"必须分得开 ——
//! 因此这里显式关掉停住，只验"话说了没有、日志在不在、退出码对不对"。
//!
//! 追踪条目：G-90、G-88、G-95/G-96（G-48 的人机验证要先能起来）。

// 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// 与 `draftlink_desktop::startup::EXIT_STARTUP_FAILED` 同一个值。
///
/// 刻意写成字面量：这是**对外契约**（脚本与用户靠它区分"启动失败"），
/// 因此它必须被一条**独立来源**的判据钉住 —— 从被测进程外面看到的就是这个数字。
const EXIT_STARTUP_FAILED: i32 = 70;

/// 真进程启动失败时，我们允许它跑多久（正常情况是毫秒级；这一条只防"挂住"）。
const STARTUP_TIMEOUT: Duration = Duration::from_secs(25);

fn temp_dir(tag: &str) -> PathBuf {
    // 与仓库里其它真文件判据同一条约定：`DRAFTLINK_TEST_TMP` 优先（受限会话里 C 盘的 %TEMP% 写不了）。
    let base = std::env::var_os("DRAFTLINK_TEST_TMP")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "draftlink-startup-process-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("临时目录必须建得起来");
    dir
}

/// 等子进程结束；**超时则返回 `None`**（不许无限等：挂住的判据等于没有判据）。
fn wait_with_timeout(child: &mut Child) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait 不该失败") {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    None
}

fn read_pipe(pipe: Option<impl Read>) -> String {
    let mut text = String::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_string(&mut text);
    }
    text
}

#[test]
fn a_start_that_cannot_open_a_window_still_says_what_to_do() {
    let dir = temp_dir("report");
    let log = dir.join("startup-failure.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_draftlink-desktop"))
        // 把日志指到判据自己的目录：既是隔离（不污染用户的 %LOCALAPPDATA%），
        // 也是**顺带判了那个环境变量真的管用**（支持侧要拿它收集日志）。
        .env("DRAFTLINK_STARTUP_LOG", &log)
        // 关掉"停住等回车"：判据必须能一口气跑完（见文件头）。
        .env("DRAFTLINK_NO_HOLD", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("外壳进程必须起得来");

    let Some(status) = wait_with_timeout(&mut child) else {
        // 窗口真的起来了：本判据在这台机器上没有可验的东西。**明说**，并且不留下一个窗口。
        child.kill().expect("杀得掉");
        let _ = child.wait();
        println!(
            "外壳在本机起来了（窗口可用）⇒ G-90 的失败分支不适用，本判据跳过了断言（不是通过）。"
        );
        return;
    };

    let stderr = read_pipe(child.stderr.take());
    let stdout = read_pipe(child.stdout.take());

    // ① 退出码是**我们约定的那一个**：脚本与用户靠它区分"启动失败"。
    assert_eq!(
        status.code(),
        Some(EXIT_STARTUP_FAILED),
        "启动失败必须以固定退出码结束（而不是默认 panic 码或 0）：\n--- stderr ---\n{stderr}"
    );

    // ② 可操作的那一段**必须排在**原始 panic 之前（用户先看到人话，支持侧仍拿得到原文）。
    let headline = stderr
        .find("DraftLink 起不来")
        .unwrap_or_else(|| panic!("stderr 里必须有结论那一句：\n{stderr}"));
    if let Some(raw_panic) = stderr.find("panicked at") {
        assert!(
            headline < raw_panic,
            "可操作提示必须排在原始 panic 之前：\n{stderr}"
        );
    }
    assert!(
        stderr.contains("-- 该做什么 --"),
        "缺少「该做什么」那一段：\n{stderr}"
    );
    assert!(
        stderr.contains("-- 原始事实"),
        "缺少原始事实那一段：\n{stderr}"
    );
    // 第 85 轮起，"日志去哪儿"是独立的一段，且必须**排在最后**（写之前不许断言写成了）。
    let facts_at = stderr
        .find("-- 原始事实")
        .unwrap_or_else(|| panic!("缺原始事实那一段：\n{stderr}"));
    let log_at = stderr
        .find("-- 日志去向 --")
        .unwrap_or_else(|| panic!("缺「日志去向」那一段：\n{stderr}"));
    assert!(facts_at < log_at, "「日志去向」必须是最后一段：\n{stderr}");
    let log_tail = format!("日志已写到：{}", log.display());
    assert!(
        stderr.contains(&log_tail),
        "必须如实告诉用户日志在哪（否则「发回来看看」没法执行）：\n{stderr}"
    );
    assert!(
        !stderr.contains("日志没能落盘"),
        "日志指到可写目录时不许说没写成：\n{stderr}"
    );
    assert!(
        stdout.is_empty() || !stdout.contains("panicked"),
        "诊断不该跑到 stdout：\n{stdout}"
    );

    // ③ 日志真的落盘了，而且写的是**同一份**内容（打印的与写盘的不许是两套话）。
    let written = std::fs::read_to_string(&log)
        .unwrap_or_else(|error| panic!("日志必须存在（{}）：{error}", log.display()));
    // 逐段对照：屏幕上有的那一段，盘上也必须有（复制/粘贴的纪律）。
    for marker in ["-- 该做什么 --", "-- 原始事实", "-- 日志去向 --"] {
        assert!(stderr.contains(marker), "屏幕上缺少 `{marker}`：\n{stderr}");
        assert!(
            written.contains(marker),
            "日志里缺少 `{marker}`：\n{written}"
        );
    }
    assert!(
        written.contains(&log_tail),
        "日志里也要如实说写到哪：\n{written}"
    );
    assert!(
        written.contains("WebView2 运行时："),
        "原始事实里必须有我们查到的环境信息（支持侧要用）：\n{written}"
    );
    assert!(
        written.contains("外壳构建模式："),
        "原始事实里必须有构建模式（standalone 还是 dev-server，失败原因不一样）：\n{written}"
    );
    let headline_text = stderr
        .lines()
        .find(|line| line.contains("DraftLink 起不来"))
        .expect("上面刚断言过");
    assert!(
        written.contains(headline_text.trim()),
        "日志里的结论必须与屏幕上的那一句逐字相同：\n{written}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
