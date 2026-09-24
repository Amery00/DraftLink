//! Tauri 构建脚本（已接线，G-41）。
//!
//! # 为什么需要它
//!
//! `tauri_build::build()` 做三件在编译期就必须完成的事：
//!
//! 1. 读 `tauri.conf.json` 并把它编译进二进制（窗口标题、尺寸、CSP…）；
//! 2. 生成 `capabilities/` 的权限清单 —— **没有它，前端调用任何命令都会被拒绝**，
//!    而这在编译期完全看不出来，只会在运行时表现为"点了没反应"；
//! 3. 为 `generate_context!()` 准备上下文。
//!
//! 所以它不是"可选的打包步骤"，而是 IPC 能不能工作的前提 —— 这也是为什么
//! 阶段 0 不能一边"没接 GUI"一边假装 IPC 是通的。
//!
//! # 构建期校验仍然保留
//!
//! 下面的文件存在性检查**没有**被 `tauri_build::build()` 取代：它给出的是
//! **中文**的具体提示（缺哪个文件、该看哪份文档），而 `tauri-build` 的报错是
//! 面向框架使用者的英文说明。两条信息不重复，都对排查有用。

use std::path::Path;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let conf = Path::new(&manifest_dir).join("tauri.conf.json");
    println!("cargo:rerun-if-changed=tauri.conf.json");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=capabilities");

    if !conf.exists() {
        println!(
            "cargo:warning=缺少 {}：窗口配置未就位，无法打包（见 apps/desktop/README.md）",
            conf.display()
        );
    }

    // 真正生成上下文与权限清单。
    tauri_build::build();
}
