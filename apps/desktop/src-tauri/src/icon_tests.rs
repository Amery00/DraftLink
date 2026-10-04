//! **图标资产的判据**（G-65 的机械化）。
//!
//! # 为什么需要这一组判据
//!
//! 第一次能跑到构建阶段的真实 CI 里，ubuntu 与 macOS **同时**红在一句话上：
//!
//! ```text
//! error: proc macro panicked
//!   --> apps/desktop/src-tauri/src/main.rs:56:14
//!    = help: message: failed to open icon .../icons/icon.png: No such file or directory (os error 2)
//! ```
//!
//! 也就是说：`tauri::generate_context!()` 在**非 Windows** 目标上要读 `icons/icon.png`，
//! 而仓库里从来没有这个文件 —— 本机是 Windows，而 Windows 那条路只需要 `.ico`，
//! 所以这个缺口在本机**不可能**被发现。它长得像"依赖没装好"，实际是"仓库里少一个文件"。
//!
//! 更值得记的是**为什么它会漏**：`tauri.conf.json` 的 `bundle.icon` 里写的是
//! `["icons/icon.ico", "icons/icon.icns"]` —— **根本没有 icon.png**，所以
//! "照着配置逐个检查文件在不在"这种做法也抓不到它。真正的判据必须把两件事分开写：
//!
//! 1. **配置声明的东西必须在**（`bundle.icon` 逐条检查，含结构合法性）；
//! 2. **构建期真正要读的东西必须在**（`icons/icon.png` —— 它的需求**不在配置里**，
//!    而是 `tauri` 在非 Windows 上生成 context 时按约定去找的）。
//!
//! 只写第 1 条会漏掉本次这个缺陷；只写第 2 条会在有人删掉 `.ico` / `.icns` 时漏掉。
//!
//! # 为什么校验"结构"而不只是"存在"
//!
//! 因为这两者的失败形态完全不同：文件缺失会报"找不到"，而**文件坏了**（0 字节、
//! 被截断、magic 写错）报出来的东西更难读 —— `tauri-build` 会说
//! `RC.EXE failed to compile specified resource file`，一句指向实现细节的错，
//! 与"图标坏了"这个根因差着好几层。**畸形输入必须在最近的地方被拦下**。

// 本模块按**字节偏移**读三种文件格式的头（PNG 的 IHDR / ICO 的目录 / ICNS 的长度字段），
// 因此无法避免下标与切片；越界在这里正是我们想要的失败（说明文件真的坏了）。
// 放行范围仅限本测试模块 —— 与 `net/tests.rs`、`presence/relay_tests.rs` 同一策略。
#![allow(clippy::indexing_slicing)]

use std::path::{Path, PathBuf};

/// 本 crate 的根目录（`apps/desktop/src-tauri`）。
fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// `tauri.conf.json` 里 `bundle.icon` 声明的图标（相对本 crate 的路径）。
///
/// 用真的 JSON 解析而不是字符串搜索：后者会把注释、别的键里出现的路径也算进来，
/// 于是"判据通过了，但检查的不是那件事"。
fn declared_icons() -> Vec<String> {
    let conf = crate_dir().join("tauri.conf.json");
    let text = std::fs::read_to_string(&conf)
        .unwrap_or_else(|e| unreachable!("读不到 {}：{e}", conf.display()));
    let parsed: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| unreachable!("{} 不是合法 JSON：{e}", conf.display()));
    parsed["bundle"]["icon"]
        .as_array()
        .unwrap_or_else(|| unreachable!("tauri.conf.json 的 bundle.icon 不是数组"))
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| unreachable!("读不到 {}：{e}", path.display()))
}

/// PNG：8 字节签名 + 第一个块必须是 IHDR，且宽高 ≥ 32。
///
/// 判据只走到"结构 + 尺寸"这一层：再往深就是解码整张图，而我们的目的是拦住
/// "缺文件/坏文件"，不是重写一个 PNG 解码器。
fn assert_valid_png(bytes: &[u8], label: &str) {
    assert!(
        bytes.len() > 8 + 25,
        "{label} 太小，不可能是合法 PNG（{} 字节）",
        bytes.len()
    );
    assert_eq!(
        &bytes[0..8],
        &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
        "{label} 的 PNG 签名不对"
    );
    assert_eq!(&bytes[12..16], b"IHDR", "{label} 的第一个块必须是 IHDR");
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    assert!(
        width >= 32 && height >= 32,
        "{label} 的尺寸 {width}×{height} 太小：tauri 生成的 context 要用的图标不能小于 32×32"
    );
}

/// ICO：`00 00 01 00`（reserved=0, type=1=ICO）+ 至少一条目录项。
fn assert_valid_ico(bytes: &[u8], label: &str) {
    assert!(bytes.len() > 6, "{label} 太小，不可能是合法 ICO");
    assert_eq!(
        &bytes[0..4],
        &[0x00, 0x00, 0x01, 0x00],
        "{label} 的 ICO 头不对"
    );
    let count = u16::from_le_bytes([bytes[4], bytes[5]]);
    assert!(count >= 1, "{label} 的 ICO 里一条图像记录都没有");
}

/// ICNS：`icns` + 总长度（含 magic 与长度字段本身）+ 至少一条记录，且长度自洽。
///
/// **长度自洽**是这里最要紧的一条：ICNS 的读法就是"按声明长度分配/切分"，
/// 声明与实际不一致时，有的解析器会读到文件尾之外、有的会静默截断。
fn assert_valid_icns(bytes: &[u8], label: &str) {
    assert!(bytes.len() > 16, "{label} 太小，不可能是合法 ICNS");
    assert_eq!(&bytes[0..4], b"icns", "{label} 的 ICNS magic 不对");
    let declared = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    assert_eq!(
        declared as usize,
        bytes.len(),
        "{label} 声明的总长度 {declared} 与实际 {} 不一致",
        bytes.len()
    );
    let record_len = u32::from_be_bytes([bytes[8 + 4], bytes[9 + 4], bytes[10 + 4], bytes[11 + 4]]);
    assert!(
        record_len as usize + 8 == bytes.len(),
        "{label} 的第一条记录长度 {record_len} 与文件剩余长度对不上"
    );
}

/// **配置声明了哪些图标，就必须有哪些，而且必须结构合法。**
#[test]
fn every_icon_declared_in_tauri_conf_exists_and_is_structurally_valid() {
    let icons = declared_icons();
    assert!(
        !icons.is_empty(),
        "tauri.conf.json 的 bundle.icon 是空的 —— 打包时会没有图标"
    );
    for rel in &icons {
        let path = crate_dir().join(rel);
        assert!(
            path.is_file(),
            "tauri.conf.json 声明了 {rel}，但仓库里没有这个文件。\
             注意：图标是**入仓资产**（不是构建产物），所以它必须在 git 里。"
        );
        let bytes = read(&path);
        assert!(!bytes.is_empty(), "{rel} 是 0 字节 —— 空文件比缺文件更难查");
        if rel.ends_with(".png") {
            assert_valid_png(&bytes, rel);
        } else if rel.ends_with(".ico") {
            assert_valid_ico(&bytes, rel);
        } else if rel.ends_with(".icns") {
            assert_valid_icns(&bytes, rel);
        }
    }
}

/// **`icons/icon.png` 必须在**（哪怕 `tauri.conf.json` 没提它）。
///
/// 这是本次真实 CI 的那个缺陷：`tauri::generate_context!()` 在非 Windows 目标上
/// 按约定读 `icons/icon.png`，而配置里**只写了 `.ico` 与 `.icns`** ——
/// 所以"照着配置检查"永远发现不了它，必须在判据里**显式点名**。
#[test]
fn the_png_that_tauri_context_needs_on_non_windows_is_present() {
    let png = crate_dir().join("icons/icon.png");
    assert!(
        png.is_file(),
        "缺少 {}：`tauri::generate_context!()` 在非 Windows 目标上会读它，\
         而 tauri.conf.json 的 bundle.icon **不会**提到它（这正是它被漏掉的原因）。\
         生成方式：rustc --edition 2021 -O -o target/gen-icons.exe \
         apps/desktop/src-tauri/src/bin/gen_icons.rs && ./target/gen-icons.exe \
         apps/desktop/src-tauri/icons",
        png.display()
    );
    assert_valid_png(&read(&png), "icons/icon.png");
}

/// 占位图标是**同一套图案**（三种格式互相同源，不是各画一张）。
///
/// 这条守的是"生成器仍然是它们唯一的来源"：如果有人手改其中一张，
/// 三种格式的图案就会分叉，而发布换真图标时很容易只换掉其中一两个。
#[test]
fn the_three_placeholder_icons_share_the_same_visual() {
    const BG_RGB: [u8; 3] = [0x2B, 0x1E, 0x4A]; // 深靛蓝底
    const FG_RGB: [u8; 3] = [0xE8, 0xE4, 0xF5]; // 近白方块

    // ⚠️ 两种格式的**通道顺序不同**：ICO 里是 BGRA（BMP 约定），PNG 里是 RGBA。
    // 用同一根"针"去两种文件里找，会得到一条永远失败的判据 —— 而它失败的原因
    // 与被检验的东西无关（又一个"失败的是判据"）。
    let bgra = |c: [u8; 3]| [c[2], c[1], c[0], 0xFF];
    let rgba = |c: [u8; 3]| [c[0], c[1], c[2], 0xFF];

    let dir = crate_dir().join("icons");
    let ico = read(&dir.join("icon.ico"));
    let png = read(&dir.join("icon.png"));

    // PNG 的 IDAT 是无压缩的 stored 流（生成器不依赖任何 crate），因此可以直接
    // 在字节里找到与 ICO 相同的像素 —— 这是最强的"同源"证据。
    for rgb in [BG_RGB, FG_RGB] {
        let want_ico = bgra(rgb);
        let want_png = rgba(rgb);
        assert!(
            ico.windows(4).any(|w| w == want_ico),
            "ICO 里找不到颜色 {want_ico:?} —— 占位图案变了？"
        );
        assert!(
            png.windows(4).any(|w| w == want_png),
            "PNG 里找不到颜色 {want_png:?} —— 两种格式的占位图案已经分叉"
        );
    }
}

/// **窗口必须由我们自己建**（第 85 轮新增，守 G-96 的接线）。
///
/// `main.rs` 的 `setup` 里用 `WebviewWindowBuilder::from_config(...)` 自己建窗口，唯一目的是
/// 把 WebView2 的 user data folder 显式交给 `webview_data_dir` 解析出来的那一个（否则受限制的
/// 机器上建不出默认目录，外壳会以"窗口一闪就关"收场）。
///
/// 这件事成立的前提是配置里的窗口写着 `"create": false` —— 否则 **Tauri 会先按配置建一个**
/// （`tauri/src/app.rs` 的 `setup` 先跑 `filter(|w| w.create)`），我们再建同一个 label 就会以
/// `a webview with label ... already exists` 失败，而失败形态**正是**这次要消灭的"窗口闪一下就没"。
///
/// 评审指出这条改动原本**没有任何判据**（把 `"create": false` 删掉，全仓不会红），故补在这里。
#[test]
fn every_configured_window_is_created_by_us_not_by_tauri() {
    let conf = crate_dir().join("tauri.conf.json");
    let text = std::fs::read_to_string(&conf)
        .unwrap_or_else(|e| unreachable!("读不到 {}：{e}", conf.display()));
    let parsed: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| unreachable!("{} 不是合法 JSON：{e}", conf.display()));
    let windows = parsed["app"]["windows"]
        .as_array()
        .unwrap_or_else(|| unreachable!("tauri.conf.json 的 app.windows 不是数组"));
    assert!(!windows.is_empty(), "至少要有一个窗口配置，否则外壳起不来");
    for (index, window) in windows.iter().enumerate() {
        assert_eq!(
            window["create"],
            serde_json::Value::Bool(false),
            "app.windows[{index}] 必须写 \"create\": false —— 窗口由 main.rs 自己建\
             （要把 WebView2 的数据目录交给 webview_data_dir 解析）；\
             让 Tauri 先建一个同名窗口，我们那次构建会以 label 已存在失败"
        );
    }
}
