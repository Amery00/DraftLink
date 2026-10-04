//! **交付物写入器接缝的结构性判据**（G-87；B4 第 69 轮）。
//!
//! # 这一层补的是什么
//!
//! `crates/jianying` 里四类交付物的生产能力（草稿投影 / 冻结点 / 配对 / 锚）是**公开**的，
//! 而且**不依赖 `draftlink-sync`**（投影器不该被网络与权限类型污染，这是刻意的分层）
//! ⇒ 它**拿不到 `Access`，也就无法自己收口**。因此"只有主持人能导出"这句话，
//! 在本 crate 里靠两件东西成立：
//!
//! 1. **类型**（`jianying_bridge.rs` 的 [`DeliveryPermit`]）：本 crate 的其它模块
//!    构造不出它 ⇒ 调不动那些要求它的写函数（编译错误）；
//! 2. **本文件这条判据**（读源码文本）：**只有 `jianying_bridge.rs` 可以提到那些公开 API**
//!    —— 它挡的是第 1 条挡不住的那一半：同一文件内绕过闸门直接调 jianying 的原始 API，
//!    以及在别的模块里新写一处交付物写入。
//!
//! # 它为什么是**文本**判据，而不是类型判据（以及它的边界）
//!
//! 因为让类型来管这件事需要 `crates/jianying` 认识 `Access`/`Capability` —— 那会**打穿分层**
//! （投影器被权限类型污染），代价比收益大。本仓已有同类先例：IPC 命令清单那条判据
//! （B-75）也是文本判据，理由是同一个。
//!
//! 边界写清楚：**它读的是源码文本，不是类型系统** ⇒ 对"等价的另一种写法"不鲁棒
//! （例如把调用藏在宏里、或先 `use` 再短名调用）。缓解有两条：
//! ① 匹配的是**调用点的形状**（含 `::` 或 `.` 的完整写法），而不是裸名字；
//! ② 判据里带**自检**（`the_checker_notices_a_new_writer_call_site`）—— 一个"永远通过"的
//!    检查比没有检查更糟（B-75 的教训）。

use std::path::{Path, PathBuf};

/// **交付物写入的调用形状**（在壳里出现即视为"绕过了闸门"）。
///
/// 为什么用"调用形状"而不是裸函数名：
/// - `draftlink_jianying::project(` —— 投影（产出草稿内容）；
/// - `.to_bytes()` —— 把投影渲染成将要落盘的字节；
/// - `FreezeLog::open(` / `PairingLog::open(` / `FreezeAnchorLog::open(` —— 打开那三份只追加日志
///   （在桥里它既能读也能写：迁移清单要**读**日志，而读也应当只发生在桥里 ——
///   日志路径的推导是桥的职责）；
/// - `.publish_anchor(` / `.append_pairing(` —— 往日志里写；
/// - `write_atomically(` —— 本 crate 里**唯一**的落盘原语；
/// - `deliver_anchors(` —— **交付件**的写出（第 75 轮补：它是"另存到别处"那一步，
///   同样是一份交付物 ⇒ 同样只许从桥里出去；写这道的时候它已经在桥里了，
///   加进来是为了**下一个人**不能从别处再开一个口子）。
const WRITE_CALL_SITES: [&str; 9] = [
    "draftlink_jianying::project(",
    ".to_bytes()",
    "FreezeLog::open(",
    "PairingLog::open(",
    "FreezeAnchorLog::open(",
    ".publish_anchor(",
    ".append_pairing(",
    "write_atomically(",
    "deliver_anchors(",
];

/// 允许提到那些 API 的文件（**只有桥，外加本判据自己的文件**）。`r`n///`r`n/// # 为什么本判据自己的文件也在名单里（这条豁免安全，而且有判据守着）`r`n///`r`n/// 它必须**以数据形式**列出那些调用形状（`WRITE_CALL_SITES`），自检里还要喂几行构造出来的`r`n/// 源码 —— 这两件事都会命中"含有那串文本"。安全性来自两件事：`r`n/// ① 它是 `#[cfg(test)]` 模块（**不编进任何产物**，`lib.rs` 里有判据守着这一点）；`r`n/// ② 它除了断言之外什么都不做（没有可执行的写入路径）。
///
/// 为什么不给第二个文件开口子：任何新的交付物写入都应当先经过 `authorize`
/// 并落在桥里；真需要第二个文件时，正确做法是把它加进这里**并在评审里说明为什么** ——
/// 而那时这条判据会先红一次，逼出那次说明（这正是它存在的意义）。
const ALLOWED_FILES: [&str; 2] = ["jianying_bridge.rs", "delivery_seam_tests.rs"];

/// 一处违规：哪个文件、第几行、命中了哪条调用形状。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// 文件名（不含目录）。
    pub file: String,
    /// 行号（从 1 开始）。
    pub line: usize,
    /// 命中的调用形状。
    pub api: String,
}

impl Violation {
    /// 给失败信息用的一行描述。
    #[must_use]
    pub fn describe(&self) -> String {
        format!("{}:{} 调用了 {}", self.file, self.line, self.api)
    }
}

/// 一行是不是注释（注释里提到那些 API 是**好事**：解释它们为什么只该在桥里用）。
fn is_comment(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("//")
}

/// **判据本体**（纯函数，便于自检）：扫描 `(文件名, 源码)` 列表，返回违规。
///
/// 参数是数据而不是路径：这样自检可以直接喂一份构造出来的源码，
/// 而不必在磁盘上真的造一个文件（"检查器永远不会红"是这类判据最大的风险）。
#[must_use]
pub fn find_write_sites_outside_the_bridge(files: &[(String, String)]) -> Vec<Violation> {
    let mut violations = Vec::new();
    for (name, source) in files {
        if ALLOWED_FILES.contains(&name.as_str()) {
            continue;
        }
        for (index, line) in source.lines().enumerate() {
            if is_comment(line) {
                continue;
            }
            for api in WRITE_CALL_SITES {
                if line.contains(api) {
                    violations.push(Violation {
                        file: name.clone(),
                        line: index.saturating_add(1),
                        api: api.to_string(),
                    });
                }
            }
        }
    }
    violations
}

/// 壳自己的源码（`src/` 下所有 `.rs`，含子目录）。
fn shell_sources() -> Vec<(String, String)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_sources(&root, &mut files);
    files
}

/// 递归收集 `.rs`（深度很小，手写递归比引依赖划算）。
fn collect_sources(dir: &Path, out: &mut Vec<(String, String)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_sources(&path, out);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Ok(text) = std::fs::read_to_string(&path) {
            out.push((name.to_string(), text));
        }
    }
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// **只有桥可以提到交付物写入 API。**
    #[test]
    fn only_the_gated_bridge_mentions_the_delivery_writers() {
        let files = shell_sources();
        // 自检：读到的源码必须"看起来像这个 crate"（否则"零违规"可能只是没读到文件）。
        assert!(
            files.len() >= 5,
            "只读到 {} 个源文件 —— 扫描本身失效了（零违规在这种情形下毫无意义）",
            files.len()
        );
        assert!(
            files.iter().any(|(name, _)| name == "jianying_bridge.rs"),
            "扫描结果里必须有桥文件本身（否则 ALLOWED_FILES 是空转）"
        );
        // 自检：桥里**确实**提到了这些 API —— 否则这条判据的"零违规"是假的
        //（把闸门删掉之后，写入器可能连提都不提了）。
        let bridge = files
            .iter()
            .find(|(name, _)| name == "jianying_bridge.rs")
            .map(|(_, text)| text.clone())
            .unwrap_or_default();
        for api in WRITE_CALL_SITES {
            assert!(
                bridge.contains(api),
                "桥里没有出现 `{api}` —— 要么实现换了写法（请同步调用形状清单），\
                 要么交付能力被删掉了；两种情况都不该由一条永远通过的判据兜着"
            );
        }

        let violations = find_write_sites_outside_the_bridge(&files);
        assert!(
            violations.is_empty(),
            "交付物写入只允许出现在 {:?} 里（经 `authorize` 拿 `DeliveryPermit`），\
             但在别处发现了这些调用：{}",
            ALLOWED_FILES,
            violations
                .iter()
                .map(Violation::describe)
                .collect::<Vec<_>>()
                .join("；")
        );
    }

    /// **判据自检**：一个"永远通过"的检查比没有检查更糟（B-75 的教训）。
    ///
    /// 喂一份构造出来的源码（在别的模块里调用了写入 API），检查器必须报出来 ——
    /// 而且必须**只**报那一处（不许把桥自己的调用也算进去）。
    #[test]
    fn the_checker_notices_a_new_writer_call_site() {
        let synthetic = vec![
            (
                "jianying_bridge.rs".to_string(),
                "let p = draftlink_jianying::project(t, &o);\nwrite_atomically(&permit, &path, &b);"
                    .to_string(),
            ),
            (
                "some_other_module.rs".to_string(),
                "// 这里顺手也写一份草稿\nlet p = draftlink_jianying::project(t, &o);".to_string(),
            ),
        ];
        let violations = find_write_sites_outside_the_bridge(&synthetic);
        assert_eq!(
            violations.len(),
            1,
            "必须恰好报出别的模块那一处（注释行不算、桥不算）：{violations:?}"
        );
        assert_eq!(
            violations.first().map(|v| v.file.clone()),
            Some("some_other_module.rs".to_string())
        );
        assert_eq!(violations.first().map(|v| v.line), Some(2));
        assert_eq!(
            violations.first().map(|v| v.api.clone()),
            Some("draftlink_jianying::project(".to_string())
        );

        // 反向：只有桥的那份源码必须零违规（否则这条自检会把正常情形也判成违规）。
        let only_bridge = vec![(
            "jianying_bridge.rs".to_string(),
            "let p = draftlink_jianying::project(t, &o);".to_string(),
        )];
        assert!(find_write_sites_outside_the_bridge(&only_bridge).is_empty());
    }

    /// **许可类型只有闸门能造**：同一文件里 `DeliveryPermit {` 只出现一次（在 `authorize` 里）。
    ///
    /// 这一条是"类型挡同 crate 其它模块"的**文本侧补强**：它守的是本文件内部
    /// （字段私有挡不住同一模块的代码）—— 若有人图省事在别处直接构造一个许可，
    /// 判据会红，而不是让那道闸门悄悄多出一个入口。
    #[test]
    fn the_permit_is_constructed_only_by_the_gate() {
        let bridge = shell_sources()
            .into_iter()
            .find(|(name, _)| name == "jianying_bridge.rs")
            .map(|(_, text)| text)
            .unwrap_or_default();
        // 只数**构造表达式**：跳过注释行（文档在解释这条性质），也跳过**类型定义**那一行
        // （`pub struct DeliveryPermit {` 是定义，不是构造）。
        let constructions = bridge
            .lines()
            .filter(|line| !is_comment(line))
            .filter(|line| !line.contains("struct DeliveryPermit"))
            .filter(|line| line.contains("DeliveryPermit {"))
            .count();
        assert_eq!(
            constructions, 1,
            "`DeliveryPermit {{` 只允许在 `authorize` 里出现一次（实际 {constructions} 次）——\
             多出来的每一处都是绕过闸门的入口"
        );
        assert!(
            bridge.contains("fn authorize("),
            "闸门函数必须还在（它是许可的唯一来源）"
        );
    }

    /// **豁免只对 `#[cfg(test)]` 模块成立**：本判据自己的文件在 `ALLOWED_FILES` 里，
    /// 而那条例外的前提是"它**不编进任何产物**"。
    ///
    /// 少了这一条，豁免就可能被"顺手"挪到一个会发布出去的模块上 ——
    /// 而那等于给交付物写入开了一个不被任何判据看着的后门。
    #[test]
    fn the_exempted_checker_file_is_registered_as_test_only() {
        let lib = shell_sources()
            .into_iter()
            .find(|(name, _)| name == "lib.rs")
            .map(|(_, text)| text)
            .unwrap_or_default();
        let lines: Vec<&str> = lib.lines().collect();
        let index = lines
            .iter()
            .position(|line| line.trim() == "mod delivery_seam_tests;")
            .unwrap_or_else(|| unreachable!("lib.rs 里必须有 `mod delivery_seam_tests;`"));
        // 往上找第一条非空行：它必须是 `#[cfg(test)]`。
        let attribute = lines
            .iter()
            .take(index)
            .rev()
            .map(|line| line.trim())
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        assert_eq!(
            attribute, "#[cfg(test)]",
            "`delivery_seam_tests` 必须是 `#[cfg(test)]` 模块（它的豁免只在那种情形下安全）"
        );
    }
}
