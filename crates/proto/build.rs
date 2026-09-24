//! proto 生成物构建脚本。
//!
//! 手册 §1.2 的纪律：**生成物入仓，并在 CI 校验"生成物与定义一致"**，
//! 目的是防止有人手改生成物 —— 那会让协议在没走变更单的情况下悄悄漂移
//! （§10 硬规矩 1：协同语义一旦悄悄漂移，产生的是数据错乱，不是普通 bug）。
//!
//! 因此默认行为是：**什么都不做**，直接用仓里的 `proto/gen/*.rs`。
//! 只有显式开启 `codegen` feature 时才重新生成：
//!
//! ```text
//! cargo build -p draftlink-proto --features codegen
//! ```
//!
//! **阶段 0 状态**：`proto/gen/` 目前是空的（未生成）。见
//! `docs/process/known-gaps.md`。生成物落地前，下游 crate **不要**依赖本 crate，
//! 否则会因缺少模块而编译失败。

// 构建脚本的特殊性，就地放行两类 lint：
// - `panic`：**构建脚本表达失败的唯一方式就是 panic**（等价于返回非零退出码），
//   它不在产品运行路径上，因此"内核禁止 panic"那条数据安全纪律不适用于它。
// - `expect_used` / `unwrap_used` 同理（env 变量缺失属于构建环境问题，不是运行期风险）。
// 注意这是**文件级**放行，不放宽全局策略（根 Cargo.toml 里那几项仍是 deny）。
#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let proto_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.join("proto"))
        .unwrap_or_else(|| PathBuf::from("proto"));
    let out_dir = manifest_dir.join("gen");

    // 让 cargo 在 proto 定义变化时重跑本脚本（即使不开启 codegen，也要能被"生成物一致性"发现）
    println!("cargo:rerun-if-changed={}", proto_root.display());
    println!("cargo:rerun-if-changed=build.rs");

    // 生成前先把输出目录建出来。
    //
    // 这一步不能省：protoc 的 `--descriptor_set_out` **不会**自动创建父目录，
    // 目录不存在时它只报一句 `No such file or directory`（指向那个还不存在的
    // 目标文件），很容易被误读成"proto 文件有问题"。
    if std::env::var("CARGO_FEATURE_CODEGEN").is_ok() {
        if let Err(err) = std::fs::create_dir_all(&out_dir) {
            panic!("无法创建生成物目录 {}：{err}", out_dir.display());
        }
    }

    if std::env::var("CARGO_FEATURE_CODEGEN").is_err() {
        // 默认路径：使用仓内生成物。若生成物还没生成，这里给出**明确提示**而不是静默通过。
        if !out_dir.join("draftlink.v1.rs").exists() {
            println!(
                "cargo:warning=draftlink-proto 的生成物尚未生成（{} 不存在）。\
                 请运行 scripts/gen-proto.ps1 后重新构建。详见 docs/process/known-gaps.md",
                out_dir.display()
            );
        }
        return;
    }

    let protos = [
        proto_root.join("draftlink/timeline.proto"),
        proto_root.join("draftlink/op.proto"),
    ];
    for p in &protos {
        println!("cargo:rerun-if-changed={}", p.display());
    }

    // protoc 的查找顺序（**不依赖 PATH**）：
    //   1. 显式环境变量 `PROTOC`（CI 与 scripts/gen-proto.ps1 用它做版本固定）；
    //   2. 本机常见的包管理器安装位置（winget 装完只改注册表里的 PATH，当前进程
    //      不一定继承到 —— 实测中就因此报过 `os error 3 系统找不到指定的路径`）；
    //   3. 交给 prost-build 自己按 PATH 找。
    //
    // 为什么把候选路径列出来而不是"要求用户把 protoc 加进 PATH"：
    // 构建脚本失败时的信息量极低（只有 os error 3），"为什么找不到 protoc"
    // 会白耗每个人半小时。把已知位置列出来，失败信息才有指向性。
    let mut searched: Vec<String> = Vec::new();
    if std::env::var_os("PROTOC").is_none() {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let base = PathBuf::from(&local).join("Microsoft/WinGet/Packages");
            searched.push(base.display().to_string());
            if let Ok(entries) = std::fs::read_dir(&base) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.contains("Protobuf") || name.contains("protobuf") {
                        let candidate = entry.path().join("bin/protoc.exe");
                        searched.push(candidate.display().to_string());
                        candidates.push(candidate);
                    }
                }
            }
        }
        for raw in [
            "C:/Program Files/protobuf/bin/protoc.exe",
            "C:/protoc/bin/protoc.exe",
        ] {
            let candidate = PathBuf::from(raw);
            searched.push(candidate.display().to_string());
            candidates.push(candidate);
        }
        for candidate in candidates {
            if candidate.is_file() {
                std::env::set_var("PROTOC", &candidate);
                println!(
                    "cargo:warning=protoc 取自候选路径（不是 PATH）：{}",
                    candidate.display()
                );
                break;
            }
        }
    }

    // 版本校验：与 versions.lock.toml 不一致时必须**失败**，而不是带着不同版本生成 ——
    // 不同 protoc 版本的描述符细节不同，会让"生成物与定义一致"的校验变成看运气。
    match std::env::var_os("PROTOC") {
        Some(protoc) => match std::process::Command::new(&protoc)
            .arg("--version")
            .output()
        {
            Ok(output) => {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                println!("cargo:warning=使用 {text}（{}）", protoc.to_string_lossy());
                if !text.ends_with("29.6") {
                    panic!(
                        "protoc 版本不符：{text}（versions.lock.toml 锁定 29.6）。\
                         请运行 scripts/pin-toolchain.ps1，或把 PROTOC 指向锁定版本。"
                    );
                }
            }
            Err(err) => panic!(
                "无法执行 protoc（{}）：{err}。已搜索的位置：{searched:#?}",
                protoc.to_string_lossy()
            ),
        },
        None => panic!(
            "找不到 protoc。已搜索的位置：{searched:#?}。\
             请运行 scripts/pin-toolchain.ps1，或设置 PROTOC 环境变量指向锁定版本 29.6。"
        ),
    }

    // ---------------------------------------------------------------------
    // 生成方式：两步走，**不让 protoc 的输出经过管道**
    // ---------------------------------------------------------------------
    //
    // 为什么不用 `tonic_build::configure().compile_protos(...)` / `prost_build` 的
    // 默认路径：那层封装会以管道方式与 protoc 交互，在受限环境（沙箱/受限令牌）里
    // 这条路会以 `os error 3`（找不到路径）失败，而**错误信息完全不指向真正原因**。
    //
    // 改成两步：
    //   1. 直接调 protoc，只要它把 `FileDescriptorSet` 写到文件（已验证可用，
    //      见 `protoc --descriptor_set_out`）；
    //   2. 让 prost-build 用 `skip_protoc_run()` 读那个文件，在**本进程内**生成 Rust 代码
    //      （prost-build 的 code_generator 是纯 Rust 实现）。
    //
    // 这样整条链路只需要"能起一个进程"和"能读写文件"，不依赖管道。
    let descriptor_path = out_dir.join("draftlink.desc");

    let mut descriptor_cmd = std::process::Command::new(
        std::env::var_os("PROTOC").unwrap_or_else(|| std::ffi::OsString::from("protoc")),
    );
    descriptor_cmd
        .arg(format!("--proto_path={}", proto_root.display()))
        .arg(format!(
            "--descriptor_set_out={}",
            descriptor_path.display()
        ))
        .arg("--include_imports");
    for proto in &protos {
        descriptor_cmd.arg(proto);
    }

    match descriptor_cmd.output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => panic!(
            "protoc 生成描述符集失败（退出码 {:?}）\nstdout: {}\nstderr: {}\n\
             请确认 protoc 版本与 versions.lock.toml 一致（29.6），并检查 proto/draftlink/*.proto。",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(err) => panic!("无法执行 protoc：{err}。已搜索的位置：{searched:#?}"),
    }

    // 第二步：进程内生成（不碰管道）。
    // `skip_protoc_run()` 要求同时给出 `file_descriptor_set_path` —— 那正是
    // "别自己跑 protoc，读这个文件" 的契约（漏给会报
    // `file_descriptor_set_path is required with skip_protoc_run`）。
    let mut config = prost_build::Config::new();
    config
        .out_dir(&out_dir)
        .file_descriptor_set_path(&descriptor_path)
        .skip_protoc_run();
    if let Err(err) = config.compile_protos(&[&descriptor_path], std::slice::from_ref(&proto_root))
    {
        panic!("prost 代码生成失败：{err}");
    }

    // tonic（服务端/客户端 stub）在阶段 0 尚未使用（SyncService 还没有真实实现），
    // 因此这里不生成。等 B1 接真传输时再打开，届时需要同时引入 tonic-build 的
    // 生成路径 —— 那也是"契约变更 + 新依赖"的组合，应走一次评审。
}
