//! 生成**占位应用图标**（真实的图标文件，不是空文件）：`icon.ico` / `icon.png` / `icon.icns`。
//!
//! # 为什么要有这个工具，而不是随手塞一个假文件
//!
//! `tauri` 在构建期就要读图标：Windows 侧 `tauri-build` 生成资源文件需要 `icons/icon.ico`；
//! 而**非 Windows** 侧 `tauri::generate_context!()` 这个 proc macro 会去读 `icons/icon.png`
//! —— 少了它，Linux 与 macOS 的构建**在编译期**就炸：
//!
//! ```text
//! error: proc macro panicked
//!   --> apps/desktop/src-tauri/src/main.rs:56:14
//!    = help: message: failed to open icon .../icons/icon.png: No such file or directory (os error 2)
//! ```
//!
//! 这个缺口**只在真实 CI 上露出来**（本机是 Windows，Windows 那条路只要 `.ico`），
//! 而且它长得像"依赖没装好"，实际是"仓库里少一个文件"。放一个 0 字节的图标更糟：
//! 那等于把问题从"缺文件"变成"文件坏了"，报错信息更难读。
//!
//! 所以这里**真的生成合法文件**：ICO（BMP 编码）、PNG（RGBA，无压缩的 zlib 流）、
//! ICNS（容器里装那张 PNG）。三者都由本文件**手写字节**产生 —— 本生成器要能用
//! `rustc` 一条命令独立编译（见下），因此不能依赖任何 crate，也不能调用本仓代码。
//!
//! # 这是**占位**，不是品牌资产
//!
//! 真实的品牌图标属于设计交付物，会在发布前替换（登记在 `docs/process/known-gaps.md` 的 G-49）。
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
//! #
//! #    ⚠️ `--edition 2021` 不能省：不带它 rustc 按 2015 编译，`u16::try_from`
//! #    之类根本不存在（这条命令此前就写成不带 edition 的样子，**从未真的跑过** ——
//! #    与 G-62 同一类：文档里的命令必须被执行过一次才算数）。
//! rustc --edition 2021 -O -o target\gen-icons.exe apps\desktop\src-tauri\src\bin\gen_icons.rs
//! .\target\gen-icons.exe apps\desktop\src-tauri\icons
//!
//! # ② 也可以让它自己找位置（在 cargo 上下文中运行时）
//! cargo run -p draftlink-desktop --bin gen-icons
//! ```
//!
//! 幂等：**逐文件**判断，已存在的不覆盖（避免把替换过的真图标又踩掉）。

// 本生成器按**字节偏移**写三种文件格式（ICO 的目录与 BMP 头、PNG 的块结构、
// ICNS 的长度字段），因此无法避免下标与切片；越界在这里正是我们想要的失败
// （说明字节算术写错了）。放行范围仅限本文件 —— 与 `crates/proto/build.rs` 的
// 同类放行一个道理：它是构建期工具，不在产品运行路径上。
#![allow(clippy::indexing_slicing)]

use std::path::{Path, PathBuf};

/// ICO 里包含的尺寸（宽 = 高）。
///
/// **只用 32×32 一张**：多尺寸看似更专业，但 `tauri-build` 会把这个 .ico 交给
/// Windows 的 `RC.EXE` 编译成资源文件，而多尺寸 + AND 掩码的组合在某些 RC 版本上
/// 会直接报 `Failed("RC.EXE failed to compile specified resource file")` ——
/// 报错里没有任何细节，只能靠二分定位（实测：单尺寸通过，四尺寸失败）。
/// 32×32 是 Windows 资源文件最常用、兼容性最好的一档，占位图足够。
const SIZES: [u32; 1] = [32];

/// PNG / ICNS 用的边长。
///
/// 取 128：`generate_context!()` 只要一张**合法**的 PNG，而打包（deb/app）也接受这一档；
/// 再大就会让"占位图"在仓库里占掉可观的体积 —— 本生成器只会写**无压缩**的 zlib 流
/// （见文件头：不能依赖任何 crate），因此文件大小 ≈ 边长² × 4 字节。
const PNG_SIZE: u32 = 128;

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

    if let Err(err) = std::fs::create_dir_all(&icons_dir) {
        eprintln!("创建目录失败（{}）：{err}", icons_dir.display());
        std::process::exit(1);
    }

    let mut failures = 0usize;

    // ① ICO（Windows 资源文件）
    let ico = icons_dir.join("icon.ico");
    if ico.exists() {
        println!("已存在 {}，跳过（不覆盖真图标）", ico.display());
    } else {
        match write_ico(&ico) {
            Ok(bytes) => println!("已生成 {}（{bytes} 字节）", ico.display()),
            Err(err) => {
                eprintln!("生成 ICO 失败：{err}");
                failures += 1;
            }
        }
    }

    // ② PNG（非 Windows 的 generate_context! 必需；打包也用它）
    let png = icons_dir.join("icon.png");
    let png_bytes = match render_png(PNG_SIZE) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("生成 PNG 数据失败：{err}");
            failures += 1;
            Vec::new()
        }
    };
    if png_bytes.is_empty() {
        // 上面已经报过错。这里不提前 return：ICO 可能已经生成成功，
        // 而且最后要按 failures 决定退出码。
        eprintln!("跳过 PNG 与 ICNS：PNG 数据不可用");
        failures += 1;
    } else {
        if png.exists() {
            println!("已存在 {}，跳过（不覆盖真图标）", png.display());
        } else {
            match std::fs::write(&png, &png_bytes) {
                Ok(()) => println!("已生成 {}（{} 字节）", png.display(), png_bytes.len()),
                Err(err) => {
                    eprintln!("写 PNG 失败：{err}");
                    failures += 1;
                }
            }
        }

        // ③ ICNS（macOS 打包用；容器里装的就是上面那张 PNG）
        let icns = icons_dir.join("icon.icns");
        if icns.exists() {
            println!("已存在 {}，跳过（不覆盖真图标）", icns.display());
        } else {
            let container = wrap_icns(&png_bytes);
            match std::fs::write(&icns, &container) {
                Ok(()) => println!("已生成 {}（{} 字节）", icns.display(), container.len()),
                Err(err) => {
                    eprintln!("写 ICNS 失败：{err}");
                    failures += 1;
                }
            }
        }
    }

    if failures > 0 {
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// ICO
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// PNG（手写：签名 + IHDR + IDAT(zlib/stored) + IEND）
// ---------------------------------------------------------------------------

/// 生成一张 `size × size` 的 RGBA PNG。
///
/// # 为什么 IDAT 用**无压缩**的 zlib 流（stored block）
///
/// 因为本生成器必须能独立编译（文件头已说明：不依赖任何 crate），而 deflate 压缩
/// 需要一个压缩器。zlib 允许 stored（BTYPE=00）块，于是"写 PNG"退化成
/// "写长度 + 原样字节"，正确性完全由字节算术保证 —— 代价只是文件大一些。
fn render_png(size: u32) -> Result<Vec<u8>, String> {
    // 原始扫描线：每行 1 字节滤波器（0 = None）+ size 个 RGBA 像素。
    let row = size as usize * 4;
    let mut raw: Vec<u8> = Vec::with_capacity((row + 1) * size as usize);
    for y in 0..size {
        raw.push(0); // filter type 0
        for x in 0..size {
            raw.extend_from_slice(&pixel_rgba(size, x, y));
        }
    }

    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    // IHDR
    let mut ihdr: Vec<u8> = Vec::with_capacity(13);
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type 6 = RGBA
    ihdr.push(0); // compression = deflate
    ihdr.push(0); // filter method = adaptive
    ihdr.push(0); // interlace = none
    push_chunk(&mut out, b"IHDR", &ihdr);

    // IDAT：zlib 头 + stored 块 + Adler-32
    let mut z: Vec<u8> = vec![0x78, 0x01];
    let mut idx = 0usize;
    while idx < raw.len() {
        let take = core::cmp::min(65_535, raw.len() - idx);
        let last = idx + take >= raw.len();
        z.push(if last { 0x01 } else { 0x00 }); // BFINAL | BTYPE=00
        let len = u16::try_from(take).map_err(|_| "块长溢出".to_string())?;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes()); // NLEN = ~LEN
        z.extend_from_slice(&raw[idx..idx + take]);
        idx += take;
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_chunk(&mut out, b"IDAT", &z);

    push_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

/// 一个像素的 RGBA（与 ICO 的图案一致：深靛蓝底 + 居中浅色方块）。
fn pixel_rgba(size: u32, x: u32, y: u32) -> [u8; 4] {
    const BG: [u8; 3] = [0x2B, 0x1E, 0x4A];
    const FG: [u8; 3] = [0xE8, 0xE4, 0xF5];
    let margin = (size / 4).max(1);
    let inside = x >= margin && x < size - margin && y >= margin && y < size - margin;
    let [r, g, b] = if inside { FG } else { BG };
    [r, g, b, 0xFF]
}

/// 写一个 PNG 块：长度(4, BE) + 类型(4) + 数据 + CRC32(类型+数据)(4, BE)。
fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

/// CRC-32（IEEE 802.3，PNG 用的就是它）。
///
/// 与 `evidence_bundle/zip.rs` 里那份是同一个算法的第二份实现 —— 这是**刻意的重复**：
/// 本生成器要能脱离 crate 独立编译（见文件头），因此不能 `use` 那份。
/// 正确性由外部权威向量钉住（本仓的 zip 测试用 `"123456789" → 0xCBF43926`）。
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

/// Adler-32（zlib 流尾部的校验和）。
fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

// ---------------------------------------------------------------------------
// ICNS（macOS 打包用：容器 + 一条 PNG 记录）
// ---------------------------------------------------------------------------

/// 把一张 PNG 包成 ICNS 容器。
///
/// # 格式（就这么多，不需要更多）
///
/// ```text
/// 'icns' | 总长度(4, BE) | 记录…        （总长度包含 magic 与这个长度字段本身）
/// 记录：类型(4) | 记录长度(4, BE，含这 8 字节头) | 数据
/// ```
///
/// 这里用类型 `ic09`（512×512 的 PNG 表示）。**为什么只放一条**：现代 macOS 从
/// 这条记录就能缩放出需要的所有尺寸；多放几条只是体积更大，而占位图不值得。
///
/// ⚠️ **诚实边界**：本函数只保证**结构合法**（magic、长度自洽、记录长度为头部+数据）。
/// 它没有在真实 macOS 上打过包 —— 那个结论属于发布链路（B4），登记在 G-49。
fn wrap_icns(png: &[u8]) -> Vec<u8> {
    let record_len = 8 + png.len() as u32;
    let total = 8 + record_len;
    let mut out: Vec<u8> = Vec::with_capacity(total as usize);
    out.extend_from_slice(b"icns");
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(b"ic09");
    out.extend_from_slice(&record_len.to_be_bytes());
    out.extend_from_slice(png);
    out
}

/// 画一张 BGRA 图（**自下而上**存储，这是 BMP 的约定）。
///
/// 图案：深色底 + 居中浅色方块 —— 只为"能在任务栏上认出来"，
/// 不是设计稿。真图标由设计交付物替换（见文件头说明）。
fn render_bgra(size: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in (0..size).rev() {
        for x in 0..size {
            let [r, g, b, a] = pixel_rgba(size, x, y);
            pixels.extend_from_slice(&[b, g, r, a]); // BGRA
        }
    }
    pixels
}
