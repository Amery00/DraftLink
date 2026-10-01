//! **真环境判据**：在这台机器上探测真实的剪映安装（WS4-07 / G-47）。
//!
//! 前面那些判据用的是**合成目录树**（CI 上照样跑）；这里判的是**真实事实**：
//! 本机装的剪映是哪个版本、草稿目录在哪、现有草稿的内容**能不能读**。
//!
//! # 为什么值得单列一个文件
//!
//! 这条判据把"我们的假设"与"用户的机器"对上：解析出来的草稿路径**必须真的存在**
//! （如果反斜杠的转义约定猜错了，路径就不存在 ⇒ 判据当场红），而
//! [`DraftContentKind`] 的分类会如实报出**加密草稿**这件现实 ——
//! 那是"投影能不能自证"的分水岭（本机实测：剪映 9.5.0 的草稿内容是加密的）。
//!
//! # 没有剪映时
//!
//! `SKIP:` + 一行说明并返回 —— 一份**可见的缺跑记录**，不是"通过"（本机有装时它才真跑）。

// 判据代码允许 unwrap/expect/panic：它们失败的方式就是"测试红"。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use draftlink_jianying::{
    classify_draft_content, detect_env, draft_dirs_in, DraftContentKind, DraftRootSource,
};

/// 本机探测：三处来源、路径必须存在、分类必须自洽。
#[test]
fn the_real_install_is_probed_and_every_claimed_path_exists() {
    let Some(env) = detect_env() else {
        println!(
            "SKIP：本机没有剪映的用户数据目录（%LOCALAPPDATA%\\JianyingPro\\User Data）—— 判据「真实剪映环境探测」本次**未执行**"
        );
        return;
    };
    println!("实况：{}", env.summary());
    for note in &env.notes {
        println!("实况（来源）：{note}");
    }
    assert!(env.user_data.is_dir(), "用户数据目录必须存在");

    // ① 版本：从配置推断出来的必须是"像版本号"的字符串（不是随便一个值）。
    if let Some(version) = &env.app_version {
        assert!(
            draftlink_jianying::looks_like_version(version),
            "推断出来的版本必须像版本号，实际：{version}"
        );
    }

    // ② 草稿目录：**必须真的存在**（转义约定猜错的话这里就会红）。
    if let Some(root) = &env.drafts_root {
        println!(
            "实况：草稿目录 {}（来源 {:?}）",
            root.path.display(),
            root.source
        );
        assert!(
            root.path.is_dir(),
            "探测出的草稿目录必须真的存在：{}",
            root.path.display()
        );
        if let Some(missing) = &root.configured_missing {
            println!("实况：配置里失效的草稿目录 {}", missing.display());
            assert_eq!(
                root.source,
                DraftRootSource::Default,
                "配置失效且索引也失效时才会退到默认位置"
            );
        }
        // ③ 目录扫描与索引**互相对照**：索引说有 N 个草稿，目录里应该能找到它们的文件夹。
        let dirs = draft_dirs_in(&root.path);
        println!(
            "实况：草稿目录下有 {} 个含 {} 的子目录",
            dirs.len(),
            draftlink_jianying::CONTENT_FILE
        );
        for dir in dirs.iter().take(3) {
            let kind = classify_draft_content(dir);
            println!(
                "实况：{} ⇒ {kind:?}",
                dir.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()
            );
        }
        if let Some(first) = dirs.first() {
            let kind = classify_draft_content(first);
            assert_ne!(
                kind,
                DraftContentKind::Missing,
                "刚刚扫到它含 draft_content.json，分类不该是 Missing"
            );
            // 这条**不是**断言加密与否（那是环境的现实，可能随剪映版本变），
            // 而是把"能不能读"如实打出来：读不出来就必须按只读守护处理。
            match kind {
                DraftContentKind::PlainJson => {
                    println!("实况：这份草稿的内容是**明文 JSON** ⇒ schema 可读、投影可自证");
                }
                DraftContentKind::Opaque => {
                    println!(
                        "实况：这份草稿的内容**不是明文 JSON**（加密/不透明）⇒ 我们读不出 schema 版本，投影必须按只读守护处理（登记在 G-47 / G-80）"
                    );
                }
                DraftContentKind::Missing => {}
            }
        }
        // 索引里的草稿路径（若给了）必须落在探测出的草稿根下 —— 两处来源互相印证。
        for draft in env.drafts.iter().take(5) {
            if let Some(fold) = &draft.fold_path {
                let parent = fold.parent().unwrap_or(fold);
                assert!(
                    parent == root.path || fold.starts_with(&root.path) || !fold.is_absolute(),
                    "索引里的草稿 {} 不在探测出的草稿根下（{} vs {}）",
                    fold.display(),
                    root.path.display(),
                    parent.display()
                );
            }
        }
    } else {
        println!("实况：这台机器上探测不到可用的草稿目录（可能还没用过剪映）");
    }
}
