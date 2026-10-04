//! **WebView2 的 user data folder 放哪里、能不能写**（G-95/G-96）。
//!
//! # 为什么需要"可配置"
//!
//! 外壳把界面交给 WebView2 渲染，而 WebView2 必须有一个可写的数据目录。
//! 默认位置是 Tauri 的 `app_local_data_dir()`，也就是
//! `%LOCALAPPDATA%\<identifier>`（本机是 `C:\Users\<用户>\AppData\Local\internal.draftlink.desktop`）。
//!
//! 2026-10-04 第 85 轮的实测（不是推测）：
//!
//! - 把外壳可执行文件放在**工作区之内**运行时，它被限制成"只能写工作区之内"；
//!   于是 WebView2 建不出上面那个数据目录 ⇒ `CreateCoreWebView2EnvironmentWithOptions`
//!   返回 `拒绝访问` ⇒ Tauri 在 `tauri/src/app.rs:1425` panic（`os error 5`）⇒ 控制台一闪即关；
//! - **把同一个 exe 复制到工作区之外，同一个构建就能起窗口**。
//!
//! 客户机上"profile 目录被策略锁死 / 只读漫游配置"是同一类场景。**把数据目录变成可配置的**，
//! 就能让受限制的部署把界面数据放到它确实写得进去的地方 —— 而不是只能报错。
//!
//! 环境变量：`DRAFTLINK_WEBVIEW_DATA_DIR`（**非空**才生效）。
//! 它只改"界面数据放哪"，不改任何语义（时间线、投影、权限都不受影响）。
//!
//! # 为什么要把"解析结果"登记下来
//!
//! 失败诊断（[`crate::startup`]）要在**没有 `App` 句柄**的时刻回答"数据目录是哪个、能不能写"。
//! 因此 [`resolve`] 在 `main.rs` 里算一次，用 [`remember_resolved`] 登记；诊断只读它。
//! 这样"诊断里说的路径"与"真正用的路径"**必然是同一个**（不是两份各算一遍）。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 覆盖数据目录的环境变量（支持侧与判据都用它）。
pub const DATA_DIR_ENV: &str = "DRAFTLINK_WEBVIEW_DATA_DIR";

/// `main.rs` 登记下来的"这次运行实际会用的数据目录"。
static RESOLVED: OnceLock<PathBuf> = OnceLock::new();

/// 按 Tauri 的同一条规则推默认位置：`%LOCALAPPDATA%\<identifier>`。
///
/// **只在 Windows 上有意义**（WebView2 是 Windows 的东西）：别的平台返回 `None`，
/// 于是诊断会写"没测"而不是给一个编出来的路径。
#[must_use]
pub fn default_for_identifier(identifier: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|value| !value.is_empty())
            .map(|value| PathBuf::from(value).join(identifier))
    }
    #[cfg(not(windows))]
    {
        let _ = identifier;
        None
    }
}

/// 环境变量给的显式覆盖（空串视为没设）。
#[must_use]
pub fn override_from_env() -> Option<PathBuf> {
    std::env::var_os(DATA_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// 这次运行实际会用的数据目录：**环境变量优先**，否则 Tauri 的默认规则。
#[must_use]
pub fn resolve(identifier: &str) -> Option<PathBuf> {
    override_from_env().or_else(|| default_for_identifier(identifier))
}

/// 登记"这次运行实际会用的数据目录"（由 `main.rs` 在装兜底之前调用一次）。
///
/// 重复调用是**无害的**（`OnceLock` 只认第一次）：诊断读到的一定是启动时那一个。
pub fn remember_resolved(dir: Option<PathBuf>) {
    if let Some(dir) = dir {
        let _ = RESOLVED.set(dir);
    }
}

/// 登记过的数据目录（诊断用；没登记过 = `None` = "没测"）。
#[must_use]
pub fn resolved_for_probe() -> Option<PathBuf> {
    RESOLVED.get().cloned()
}

/// **实测**这个目录能不能写：建目录 → 写一个探针文件 → 删掉它。
///
/// 刻意不用"能不能读元数据"之类的推断：本模块存在的理由就是上次那条"用推断当事实"的教训。
/// 探针文件名带进程号，避免并发测试互相删掉对方的文件。
#[must_use]
pub fn probe_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!("draftlink-write-probe-{}.tmp", std::process::id()));
    match std::fs::write(&probe, b"probe") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// 判据用的临时目录：**必须**跟着 `DRAFTLINK_TEST_TMP` 走。
    ///
    /// 理由与 `startup.rs` 的 `temp_log` 同一条：本机受限会话里子进程写不了 C 盘的 `%TEMP%`，
    /// 而"测试红了"与"环境不让写"必须分得开。
    fn temp_dir(tag: &str) -> PathBuf {
        let base = std::env::var_os("DRAFTLINK_TEST_TMP")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("draftlink-wvd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_env_override_is_honoured_and_empty_means_unset() {
        let previous = std::env::var_os(DATA_DIR_ENV);
        std::env::set_var(DATA_DIR_ENV, "D:\\tmp\\wvd");
        assert_eq!(override_from_env(), Some(PathBuf::from("D:\\tmp\\wvd")));
        assert_eq!(resolve("ignored"), Some(PathBuf::from("D:\\tmp\\wvd")));
        std::env::set_var(DATA_DIR_ENV, "");
        assert_eq!(override_from_env(), None, "空串必须当作没设");
        match previous {
            Some(value) => std::env::set_var(DATA_DIR_ENV, value),
            None => std::env::remove_var(DATA_DIR_ENV),
        }
    }

    #[test]
    fn a_write_probe_answers_yes_for_a_directory_it_can_create() {
        let dir = temp_dir("yes");
        assert!(probe_writable(&dir), "空目录必须能被建出来并写入探针");
        assert!(dir.is_dir(), "探针失败也不许把目录删掉（那是别人的现场）");
        let rest: Vec<_> = std::fs::read_dir(&dir)
            .expect("刚建的目录必须读得回来")
            .flatten()
            .collect();
        assert!(rest.is_empty(), "探针文件必须自己清理干净：{rest:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_probe_answers_no_when_the_path_is_a_file() {
        // "目录的位置上坐着一个文件" ⇒ 建目录必然失败 ⇒ 必须答"不能写"（而不是猜"大概能"）。
        let dir = temp_dir("no");
        std::fs::create_dir_all(&dir).expect("先建出父目录");
        let occupied = dir.join("occupied");
        std::fs::write(&occupied, b"x").expect("写一个占位文件");
        assert!(!probe_writable(&occupied.join("child")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_for_identifier_never_invents_a_path_on_other_platforms() {
        // 非 Windows 上不猜（WebView2 只存在于 Windows）：给了路径就等于编事实。
        #[cfg(windows)]
        {
            let path = default_for_identifier("internal.draftlink.desktop");
            assert!(path.is_some(), "Windows 上必须推得出来");
            assert!(path.unwrap().ends_with("internal.draftlink.desktop"));
        }
        #[cfg(not(windows))]
        assert_eq!(default_for_identifier("internal.draftlink.desktop"), None);
    }
}
