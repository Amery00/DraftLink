//! 生成**占位应用图标**（真实的 `.ico` 文件，不是空文件）。
//!
//! # 为什么要有这个工具，而不是随手塞一个假文件
//!
//! `tauri-build` 在 Windows 上**必须**要有 `icons/icon.ico` 才能生成资源文件
//! （`tauri.conf.json` 的 `bundle.icon` 引用了它）。而"放一个 0 字节的 icon.ico"
//! 会让构建报出更难理解的错 —— 那等于把问题从"缺文件"变成"文件坏了"。
//!
//! 所以这里**真的生成一个合法的 ICO**：4 个尺寸（16/32/48/64）的 BMP 编码图像。
//! 内容是纯色占位（深色底 + 一个浅色方块，便于在任务栏上认出来），
//! 但**格式完全合法**，Windows 与 `tauri-build` 都能正常读。
//!
//! # 这是**占位**，不是品牌资产
//!
//! 真实的品牌图标属于设计交付物，会在发布前替换（登记在 `docs/process/known-gaps.md`）。
//! 明确写下来的理由：一个"看起来能用"的图标很容易被当成最终资产留在仓库里，
//! 而"用户看到的是占位图"这类问题只在发布时才被发现。
//!
//! # 用法
//!
//! ```powershell
//! # ① 推荐：独立编译运行（**不经过 cargo**）
//! #    为什么不能 `cargo run --bin gen-icons`：本包的 build.rs 会运行
//! #    `tauri_build::build()`，而它在 Windows 上**必须要** icons/icon.ico ——
//! #    于是"生成图标"这个动作会被"图标不存在"挡住，形成死锁。
//! #    独立编译绕开了这条依赖（本文件没有外部依赖，rustc 一条命令就够）。
//! rustc -O -o target\gen-icons.exe apps\desktop\src-tauri\src\bin\gen_icons.rs
//! .\target\gen-icons.exe apps\desktop\src-tauri\icons
//!
//! # ② 也可以让它自己找位置（在 cargo 上下文中运行时）
//! cargo run -p draftlink-desktop --bin gen-icons
//! ```
//!
//! 幂等：已存在时不覆盖（避免把替换过的真图标又踩掉）。

use std::path::{Path, PathBuf};

/// ICO 里包含的尺寸（宽 = 高）。
///
/// **只用 32×32 一张**：多尺寸看似更专业，但 `tauri-build` 会把这个 .ico 交给
/// Windows 的 `RC.EXE` 编译成资源文件，而多尺寸 + AND 掩码的组合在某些 RC 版本上
/// 会直接报 `Failed("RC.EXE failed to compile specified resource file")` ——
/// 报错里没有任何细节，只能靠二分定位（实测：单尺寸通过，四尺寸失败）。
/// 32×32 是 Windows 资源文件最常用、兼容性最好的一档，占位图足够。
const SIZES: [u32; 1] = [32];

fn main() {
    // 输出目录：命令行参数优先，其次 `CARGO_MANIFEST_DIR/icons`。
    //
    // 为什么要支持命令行参数：本包的 build.rs 会运行 `tauri_build::build()`，
    // 而它要求图标**已经存在** —— 所以"用 cargo 跑这个生成器"在首次生成时
    // 是死锁的。作为独立编译的二进制运行时（`rustc` 直接编译），
    // 得让调用方显式给出目录。
    let icons_dir = match std::env::args().nth(1) {
        Some(arg) => PathBuf::from(arg),
        None => {
            let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
                .unwrap_or_else(|_| "apps/desktop/src-tauri".to_string());
            Path::new(&manifest_dir).join("icons")
        }
    };
    let target = icons_dir.join("icon.ico");

    if target.exists() {
        println!("已存在 {}，跳过（不覆盖真图标）", target.display());
        return;
    }
    if let Err(err) = std::fs::create_dir_all(&icons_dir) {
        eprintln!("创建目录失败（{}）：{err}", icons_dir.display());
        std::process::exit(1);
    }
    match write_ico(&target) {
        Ok(bytes) => println!("已生成 {}（{bytes} 字节）", target.display()),
        Err(err) => {
            eprintln!("生成图标失败：{err}");
            std::process::exit(1);
        }
    }
}

/// 写一个合法的 ICO（BMP 编码，无 PNG 压缩 —— 兼容性最好）。
fn write_ico(path: &Path) -> Result<usize, String> {
    // 先为每个尺寸生成一张 BGRA 位图。
    let images: Vec<(u32, Vec<u8>)> = SIZES.iter().map(|&s| (s, render_bgra(s))).collect();

    let count = u16::try_from(images.len()).map_err(|_| "尺寸过多".to_string())?;
    let mut out: Vec<u8> = Vec::new();

    // --- ICONDIR（6 字节） ---
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved，恒为 0
    out.extend_from_slice(&1u16.to_le_bytes()); // type = 1（ICO）
    out.extend_from_slice(&count.to_le_bytes());

    // --- ICONDIRENTRY × n（每个 16 字节）---
    // 图像数据起点 = 6 + 16n。
    let mut offset = 6u32 + 16 * u32::from(count);
    for (size, pixels) in &images {
        let header = bmp_header(*size, pixels.len());
        let bytes =
            u32::try_from(header.len() + pixels.len()).map_err(|_| "图像过大".to_string())?;
        // 宽高在 ICO 目录里是 u8（256 记作 0）。
        let dim = u8::try_from(*size).unwrap_or(0);
        out.push(dim); // width
        out.push(dim); // height
        out.push(0); // 调色板颜色数（真彩为 0）
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // color planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&bytes.to_le_bytes()); // 图像数据大小
        out.extend_from_slice(&offset.to_le_bytes()); // 数据偏移
        offset = offset.saturating_add(bytes);
    }

    // --- 图像数据：BITMAPINFOHEADER + BGRA 像素 + AND 掩码 ---
    for (size, pixels) in &images {
        out.extend_from_slice(&bmp_header(*size, pixels.len()));
        out.extend_from_slice(pixels);
        // AND 掩码：每个像素 1 bit，按 4 字节对齐。全 0 = 完全不透明
        // （32 位 BGRA 的 alpha 通道已经表达了透明度，掩码留 0 即可）。
        let row_bytes = size.div_ceil(32) * 4;
        out.extend(std::iter::repeat_n(0u8, (row_bytes * size) as usize));
    }

    std::fs::write(path, &out).map_err(|e| e.to_string())?;
    Ok(out.len())
}

/// BITMAPINFOHEADER（40 字节）。高度是**两倍**真实高度（XOR + AND 两张图）。
fn bmp_header(size: u32, _pixel_bytes: usize) -> Vec<u8> {
    let mut header = Vec::with_capacity(40);
    header.extend_from_slice(&40u32.to_le_bytes()); // biSize
    header.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    header.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight（含 AND 掩码）
    header.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    header.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    header.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    header.extend_from_slice(&0u32.to_le_bytes()); // biSizeImage
    header.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    header.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    header.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    header.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    header
}

/// 画一张 BGRA 图（**自下而上**存储，这是 BMP 的约定）。
///
/// 图案：深色底 + 居中浅色方块 —— 只为"能在任务栏上认出来"，
/// 不是设计稿。真图标由设计交付物替换（见文件头说明）。
fn render_bgra(size: u32) -> Vec<u8> {
    // 深靛蓝底 + 近白方块（对比明显，缩小到 16px 也看得见）。
    const BG: [u8; 3] = [0x2B, 0x1E, 0x4A];
    const FG: [u8; 3] = [0xE8, 0xE4, 0xF5];
    let margin = (size / 4).max(1);
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in (0..size).rev() {
        for x in 0..size {
            let inside = x >= margin && x < size - margin && y >= margin && y < size - margin;
            let [r, g, b] = if inside { FG } else { BG };
            pixels.extend_from_slice(&[b, g, r, 0xFF]); // BGRA
        }
    }
    pixels
}
