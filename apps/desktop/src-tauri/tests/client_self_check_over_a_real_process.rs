//! **客户机环境自检的"真进程"判据**（第 81 轮）。
//!
//! # 为什么必须在真进程上判
//!
//! 自检的价值全在"**它在客户机上真的跑得起来、而且真的不依赖窗口**"：
//! 单元判据只能证明"给一份事实，结论对不对"；而 `--self-check` 这条路要么在
//! `tauri::Builder` **之前**退出（那才是自检），要么就会去建窗口（那就不是自检了 ——
//! 交付现场常常是在"还没决定什么时候让人开始用"的时候跑它）。
//! 因此这一条判据看的是**真可执行文件**：退出码、stdout，以及"它到底退没退"。
//!
//! # 两条它专门钉住的事
//!
//! 1. **凭证的值一个字都不许进报告**：判据注入一个**唯一的**取值，再断言它不出现在输出里
//!    （那段文本会进工单与截图，这是最容易被不小心夹带出去的东西）；
//! 2. **它不许挂住**：自检跑完就退；超时 = 红（"挂住的判据等于没有判据"）。
//!
//! 追踪条目：交付手册 `docs/process/private-delivery.md` §2（环境评估五问）、G-90（同一族兜底）。

// 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// 与 `client_check::EXIT_CLIENT_SELF_CHECK_FAILED` 同一个值。
///
/// 刻意写成字面量：这是**对外契约**（脚本与交付流程靠它区分"这台机器还不满足交付条件"），
/// 因此它必须被一条**独立来源**的判据钉住 —— 外面看到的就是这个数字。
const EXIT_CLIENT_SELF_CHECK_FAILED: i32 = 71;

/// 自检该多快跑完（正常是秒级；这里只防"挂住"）。
const SELF_CHECK_TIMEOUT: Duration = Duration::from_secs(25);

/// 判据注入的凭证取值：**唯一**，因此"它没出现在输出里"是可以断言的。
const CREDENTIAL_SENTINEL: &str = "client-self-check-sentinel-9f1c7";

fn wait_with_timeout(child: &mut Child) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + SELF_CHECK_TIMEOUT;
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
fn the_client_self_check_reports_without_opening_a_window() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_draftlink-desktop"))
        .arg("--self-check")
        .env("DRAFTLINK_ACTOR_SECRET", CREDENTIAL_SENTINEL)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("外壳进程必须起得来");

    let Some(status) = wait_with_timeout(&mut child) else {
        // 没退出 ⇒ 它去建窗口了（或者卡住了）—— 两种都不叫"自检"。
        child.kill().expect("杀得掉");
        let _ = child.wait();
        panic!("`--self-check` 必须**立刻退出**（它不该起窗口，也不该挂住）");
    };
    let stdout = read_pipe(child.stdout.take());
    let stderr = read_pipe(child.stderr.take());

    // ① 报告：两节 + 结论行（屏幕与日志同一份文本，这一条与服务端那一份同形）。
    assert!(
        stdout.contains("DraftLink 客户机环境自检"),
        "报告标题必须有：stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("-- 这台机器上看到了什么 --") && stdout.contains("-- 该做什么 --"),
        "两节必须都在：{stdout}"
    );
    assert!(stdout.contains("自检结论："), "结论行必须有：{stdout}");

    // ② **凭证的值一个字都不许出现**（注入的是唯一取值，因此这条断言是可判的）。
    assert!(
        !stdout.contains(CREDENTIAL_SENTINEL) && !stderr.contains(CREDENTIAL_SENTINEL),
        "自检报告里不许出现凭证口令：stdout={stdout} stderr={stderr}"
    );

    // ③ 退出码只有两种，而且与报告自洽。
    let code = status.code().unwrap_or(-1);
    assert!(
        code == 0 || code == EXIT_CLIENT_SELF_CHECK_FAILED,
        "自检退出码只能是 0 或 {EXIT_CLIENT_SELF_CHECK_FAILED}（实际 {code}）：stdout={stdout} stderr={stderr}"
    );
    if code == EXIT_CLIENT_SELF_CHECK_FAILED {
        assert!(
            stdout.contains("还不满足交付条件"),
            "退出码非 0 时报告必须说清「这台机器还不满足交付条件」：{stdout}"
        );
        assert!(
            stderr.contains("必须改"),
            "错误也要在 stderr 上留一句人能读到的话：{stderr}"
        );
    } else {
        assert!(
            !stdout.contains("还不满足交付条件"),
            "退出码 0 时不许出现「不满足」的结论：{stdout}"
        );
    }

    // ④ 它必须把"这台机器的剪映属于哪一态"说出来（与支持矩阵同一套三态词汇）。
    assert!(
        stdout.contains("支持级别："),
        "报告必须给出剪映的支持级别（三态之一）：{stdout}"
    );
    assert!(
        stdout.contains("支持") || stdout.contains("降级") || stdout.contains("只读守护"),
        "三态词汇必须在报告里：{stdout}"
    );
}
