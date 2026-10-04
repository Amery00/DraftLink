//! 外壳入口（B0：Tauri 窗口 + IPC 管道已接线）。
//!
//! # 启动时做的四件事
//!
//! 1. **建状态**：一个 [`ShellState`]（会话 = 已确认状态 + 未确认意图）；
//! 2. **挂 IPC 命令面**：由 [`draftlink_desktop::draftlink_ipc_handler`] 生成 ——
//!    命令清单只出现一处，少注册一条会在编译期暴露；
//! 3. **启动空闲自动保存定时器**：判定用纯函数 `decide_auto_save`，
//!    因此"什么时候会触发"是可测的，不用盯着定时器看；
//! 4. **报告恢复状态**：若上次没有干净退出，前端需要**显式询问用户**
//!    是否恢复（自动恢复会把用户特意放弃的编辑又塞回来）。
//!
//! # 语义核心一行没改
//!
//! `ShellState` / `ShellCluster` / `export_draft` 在接线前后**完全相同** ——
//! 这正是"外壳不含语义"这条纪律的直接好处：接线只动管道，不动逻辑。
//! 也因此，`cargo test -p draftlink-desktop` 的那 47 条判据在接线后仍然有效。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// 进程入口允许 `expect`（workspace 默认 deny）：
//
// 这里是**唯一**可以"启动失败就结束进程"的地方 —— 窗口起不来，应用就没有任何可用
// 形态，继续下去只会得到一个没有界面的僵尸进程。而且 `expect` 的消息正是用户需要
// 看到的那句"为什么没起来"。
//
// 范围仅限本文件：命令实现（`ipc.rs`）与语义核心仍然禁止 panic —— 那些路径在
// 用户编辑过程中被执行，一次 panic 就是一次未保存的工程丢失（§5.2 D0 风险）。
#![allow(clippy::expect_used)]

use std::sync::Mutex;
use std::time::{Duration, Instant};

use draftlink_desktop::{decide_auto_save, AutoSaveDecision, AutoSavePolicy, ShellState};
use tauri::{Emitter, Manager};

/// 空闲自动保存的轮询间隔。
///
/// 比阈值短得多是刻意的：轮询只做一次**纯函数判定**（纳秒级），
/// 真正写盘的频率由策略里的 `min_interval` 决定。轮询间隔不代表写盘频率。
const AUTO_SAVE_TICK: Duration = Duration::from_secs(5);

fn main() {
    // ⓞ **客户机环境自检**（第 81 轮）：只打报告、不起窗口、不占端口。
    //    它必须排在装兜底之前：自检**不是**失败报告，也不需要那个 panic hook
    //    （而且交付现场常常在"还没决定什么时候让人开始用"的时候跑它）。
    if std::env::args().any(|arg| arg == "--self-check") {
        match draftlink_desktop::client_check::run() {
            Ok(()) => std::process::exit(0),
            Err(code) => std::process::exit(code),
        }
    }

    // ① **先装兜底**（G-90）：从这里开始，任何 panic 都会先给出"该做什么"、把现场写进日志、
    //    并以固定退出码结束。它必须排在 `tauri::Builder` 之前 —— 因为 Tauri 的**内部** setup
    //    失败时是它自己 panic（`tauri/src/app.rs`），我们没有任何别的地方能补一句人话。
    draftlink_desktop::startup::install_panic_reporter();

    let result = tauri::Builder::default()
        .setup(|app| {
            // ② 状态。用 `Mutex` 而不是 `RwLock`：编辑本来就是写，
            //    而读命令拿到的是克隆后的一致视图（见 `ipc.rs` 的并发模型说明）。
            app.manage(Mutex::new(ShellState::new("local-actor")));

            // ③ 空闲自动保存：一个后台线程，只做判定 + 触发。
            let handle = app.handle().clone();
            std::thread::spawn(move || auto_save_loop(handle));

            // ④ 标记"外壳起来了"：此后再崩，措辞该是"崩了、先另存一份"，而不是"起不来"。
            draftlink_desktop::startup::mark_shell_started();
            Ok(())
        })
        .invoke_handler(draftlink_desktop::draftlink_ipc_handler!())
        .run(tauri::generate_context!());

    // ⑤ `run` 以 `Err` 收场（而不是 panic）时也不能只留给用户一个 `expect` 的默认文案：
    //    同一条路 —— 归类、写日志、给可操作提示、固定退出码。
    if let Err(error) = result {
        let (text, _recorded) = draftlink_desktop::startup::report_failure(
            draftlink_desktop::startup::FailurePhase::Startup,
            &error.to_string(),
        );
        eprint!("{text}");
        std::process::exit(draftlink_desktop::startup::EXIT_STARTUP_FAILED);
    }
}

/// 空闲自动保存循环。
///
/// # 它为什么这么"笨"
///
/// 它只做三件事：等待、判定、触发。**全部智能都在纯函数里**
/// （`draftlink_desktop::decide_auto_save`），因此"什么时候会自动保存"可以被穷举测试。
/// 把 `Instant::now()` 藏进判定逻辑里会让它不可测，而这是一个"平时不触发、
/// 出问题时才重要"的机制 —— 靠人盯着看是最不可靠的验证方式。
fn auto_save_loop(app: tauri::AppHandle) {
    let policy = AutoSavePolicy::default();
    let mut last_edit = Instant::now();
    let mut last_save: Option<Instant> = None;
    let mut last_seen_pending: usize = 0;
    let mut dirty = false;

    loop {
        std::thread::sleep(AUTO_SAVE_TICK);
        let Some(state) = app.try_state::<Mutex<ShellState>>() else {
            // 状态还没建立（或已销毁）：下一轮再试，不 panic。
            continue;
        };
        let Ok(shell) = state.lock() else {
            // 状态被污染（上一个持有者 panic）：**不**继续写盘，
            // 因为那时写出去的可能是半途状态。改为报告并停手。
            let _ = app.emit("auto_save_failed", "外壳状态已被污染，自动保存已停止");
            return;
        };

        let status = shell.sync_status();
        // "有改动"的判据：待确认数变化。用**计数变化**而不是时间戳 ——
        // 时间戳会让"保存过但没改动"也被当成 dirty，
        // 于是自动保存退化成定时写盘（白费 IO，还让 SSD 无谓磨损）。
        if status.pending != last_seen_pending {
            last_edit = Instant::now();
            last_seen_pending = status.pending;
            dirty = true;
        }

        let facts =
            shell.auto_save_facts(last_edit.elapsed(), last_save.map(|t| t.elapsed()), dirty);
        drop(shell);

        match decide_auto_save(policy, facts) {
            AutoSaveDecision::Save => {
                let Some(state) = app.try_state::<Mutex<ShellState>>() else {
                    continue;
                };
                let Ok(mut shell) = state.lock() else {
                    let _ = app.emit("auto_save_failed", "外壳状态已被污染，自动保存已停止");
                    return;
                };
                match shell.auto_save_now() {
                    Ok((bytes, truncated)) => {
                        last_save = Some(Instant::now());
                        dirty = false;
                        let _ = app.emit(
                            "auto_saved",
                            format!("自动保存完成：{bytes} 字节，截断恢复日志 {truncated} 条"),
                        );
                    }
                    Err(err) => {
                        // 自动保存失败**必须可见**：静默失败会让用户以为"已经存了"。
                        let _ = app.emit("auto_save_failed", err.to_string());
                    }
                }
            }
            AutoSaveDecision::Skip(reason) => {
                // 跳过是**常态**（用户还在编辑就跳过），因此不打事件 ——
                // 那会变成噪音，而噪音会让用户对真正的提示失去敏感。
                // 但理由本身可在 `should_auto_save` 命令里查到，便于排查。
                let _ = reason;
            }
        }
    }
}
