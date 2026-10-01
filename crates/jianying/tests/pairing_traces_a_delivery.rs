//! **真文件判据**：配对表把"结构 → 草稿 → 成片"串起来（WS4-04 的出口判据）。
//!
//! 单元判据验的是三把钥匙与链机制；这里验的是**交付链闭合**：
//!
//! ```text
//! 结构（内核） ──冻结──▶ 冻结点记录（结构指纹 + 草稿哈希）
//!      │
//!      └──投影──▶ draft_content.json（真文件，哈希对得上）
//!                        │
//!                        └──人交付/剪映渲染──▶ 成片（外部文件）
//!                                                  │
//! 给成片哈希 ──配对表──▶ 找回草稿哈希与结构指纹 ──▶ 复现核对通过
//! ```
//!
//! 这条链闭合之后，"任意成片可一键溯源到结构版本与精修版本"就不是一句承诺，
//! 而是一条**可以机械核对的路径**。

// 判据代码允许 panic/unwrap：它们失败的方式就是"测试红"。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::PathBuf;

use draftlink_jianying::{
    project, sha256_hex, verify_reproduction, AssetMaterialInfo, ChainedLog, DeliveredFile,
    DraftSchemaProfile, FreezeLog, PairingError, PairingInput, PairingLog, PairingTrace,
    ProjectionOptions,
};
use draftlink_model::{Anchor, Clip, LogicalClock, Project, Rational, Timeline, Track, TrackKind};

const ASSET: &str = "draftlink-asset-v1:sha256:aa:100";

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-pairing-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn timeline_with_clip() -> Timeline {
    let mut timeline = Timeline::empty(Project::empty("proj-pairing", "配对表用例"));
    timeline.tracks.insert(
        1,
        Track {
            track_id: "track-video-1".to_string(),
            kind: TrackKind::Sequence,
            index: 1,
            locked: false,
            owner_hint: None,
        },
    );
    timeline.clips.insert(
        "clip-1".to_string(),
        Clip {
            clip_id: "clip-1".to_string(),
            track_id: "track-video-1".to_string(),
            asset_id: ASSET.to_string(),
            source_in: Rational::micros(0),
            source_out: Rational::micros(1_000_000),
            anchor: Anchor::tail(),
            start: Rational::ZERO,
            order_clock: None,
            cut_clock: None,
            place_clock: None,
            properties: Vec::new(),
            tombstone: None,
        },
    );
    timeline
}

fn options() -> ProjectionOptions {
    let mut options = ProjectionOptions::new("配对表用例");
    options.force_unsupported_version = true;
    options.schema = DraftSchemaProfile::stage0_placeholder();
    options.asset_materials.insert(
        ASSET.to_string(),
        AssetMaterialInfo {
            path: "D:/media/a.mp4".to_string(),
            width: Some(1920),
            height: Some(1080),
            has_audio: true,
        },
    );
    options
}

fn clock(lamport: u64) -> LogicalClock {
    LogicalClock::new(lamport, "alice", lamport)
}

/// **交付链闭合**：给成片哈希，能找回草稿与结构，而且复现核对通过。
#[test]
fn a_delivered_file_traces_back_to_the_structure_and_the_draft_bytes() {
    let dir = temp_dir("trace");
    let freeze_path = dir.join("film.dlproj.freeze.ndjson");
    let pairing_path = dir.join("film.dlproj.pairing.ndjson");
    let draft_path = dir.join("draft_content.json");
    let delivered_path = dir.join("成片 最终版.mp4");

    // ① 冻结：结构 + 我们交出去的草稿。
    let timeline = timeline_with_clip();
    let projected = project(&timeline, &options()).expect("投影");
    let draft_bytes = projected.to_bytes().expect("草稿字节");
    std::fs::write(&draft_path, &draft_bytes).expect("写草稿文件（模拟交出去的那一份）");
    let draft_hash_on_disk = sha256_hex(&draft_bytes);
    assert_eq!(
        draft_hash_on_disk, projected.stamp.content_hash,
        "夹具自检：盘上草稿的哈希必须等于投影器的内容哈希"
    );

    let mut freeze_log = FreezeLog::open(&freeze_path).expect("建冻结点日志");
    let frozen = freeze_log
        .append(
            12,
            timeline.state_fingerprint(),
            projected.stamp.clone(),
            u64::try_from(draft_bytes.len()).unwrap_or(0),
            clock(1),
        )
        .expect("记冻结点");

    // ② 成片：**人给的外部文件**（这里用另一份字节模拟"剪映渲染出来的片子"）。
    std::fs::write(&delivered_path, vec![7u8; 4096]).expect("写成片文件");
    let delivered_hash = sha256_hex(&std::fs::read(&delivered_path).expect("读成片"));

    // ③ 配对：把三列连起来。
    let mut pairing = PairingLog::open(&pairing_path).expect("建配对表");
    let row = pairing
        .append_pairing(PairingInput {
            state_fingerprint: timeline.state_fingerprint(),
            freeze_id: Some(frozen.freeze_id),
            model_version: timeline.project.model_version.clone(),
            draft_hash: draft_hash_on_disk.clone(),
            draft_bytes: u64::try_from(draft_bytes.len()).unwrap_or(0),
            jianying_version: projected.stamp.jianying_version.clone(),
            schema_version: projected.stamp.schema_version.clone(),
            delivered: Some(DeliveredFile {
                name: delivered_path.display().to_string(),
                hash: delivered_hash.clone(),
                bytes: Some(4096),
            }),
            note: "成片由剪映导出，人核对过".to_string(),
            clock: clock(2),
        })
        .expect("记配对");
    assert_eq!(row.pairing_id, 1);
    assert_eq!(row.freeze_id, Some(frozen.freeze_id));

    // ④ 重开（模拟"半年后用成片来溯源"）：三把钥匙都能查。
    let reopened = PairingLog::open(&pairing_path).expect("重开配对表");
    reopened.verify().expect("链必须自洽");
    let found = reopened.trace_by_delivered(&delivered_hash);
    assert_eq!(found.len(), 1, "成片哈希必须唯一命中一行");
    let row = found.first().expect("一行");
    assert_eq!(
        row.state_fingerprint,
        timeline.state_fingerprint(),
        "溯源出来的结构指纹必须与冻结时一致"
    );
    assert_eq!(row.draft_hash, draft_hash_on_disk);
    assert_eq!(reopened.trace_by_draft(&row.draft_hash).len(), 1);
    assert_eq!(reopened.trace_by_structure(&row.state_fingerprint).len(), 1);
    assert_eq!(reopened.trace_by_freeze(frozen.freeze_id).len(), 1);

    // ⑤ **闭合**：用溯源出来的三列去核对 —— 盘上的草稿、冻结点记录、重放的结构。
    let freeze_reopened = FreezeLog::open(&freeze_path).expect("重开冻结点日志");
    let record = freeze_reopened
        .get(row.freeze_id.unwrap_or(0))
        .expect("配对里指的冻结点必须在日志里");
    assert_eq!(record.state_fingerprint, row.state_fingerprint);
    assert_eq!(record.stamp.content_hash, row.draft_hash);
    let on_disk = std::fs::read(&draft_path).expect("读草稿");
    assert_eq!(
        sha256_hex(&on_disk),
        row.draft_hash,
        "配对表里的草稿哈希必须与盘上那份草稿**逐字节**对得上"
    );
    verify_reproduction(record, &timeline, &projected).expect("同一结构必须复现");

    // ⑥ 查不到的成片 ⇒ 空结果（宁可查不到，也不指错）。
    assert!(reopened.trace_by_delivered("不存在的哈希").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 链机制的三大关在**真文件**上同样成立（改一行 ⇒ 拒绝打开）。
#[test]
fn rewriting_a_line_on_disk_is_refused() {
    let dir = temp_dir("tamper");
    let pairing_path = dir.join("film.dlproj.pairing.ndjson");
    let mut pairing = PairingLog::open(&pairing_path).expect("建表");
    pairing
        .append_pairing(PairingInput {
            state_fingerprint: "fp-1".to_string(),
            freeze_id: Some(1),
            model_version: "0.1.0".to_string(),
            draft_hash: "draft-1".to_string(),
            draft_bytes: 10,
            jianying_version: None,
            schema_version: "1".to_string(),
            delivered: Some(DeliveredFile {
                name: "A.mp4".to_string(),
                hash: "file-1".to_string(),
                bytes: None,
            }),
            note: String::new(),
            clock: clock(1),
        })
        .expect("追加");

    // 打开（只读）不改文件；改过之后必须拒绝打开。
    let text = std::fs::read_to_string(&pairing_path).expect("读文件");
    assert!(text.ends_with('\n'), "每行一条、以换行结尾");
    let tampered = text.replace("file-1", "file-别的");
    assert_ne!(tampered, text, "夹具自检：这一改必须真的改了字节");
    std::fs::write(&pairing_path, tampered).expect("写回");
    let err = PairingLog::open(&pairing_path).expect_err("改过的配对表必须拒绝打开");
    println!("实况：改一行 → {err}");
    assert!(err.to_string().contains("指纹"), "{err}");

    // 空身份在真文件上也不许落盘（拒绝之后文件保持空）。
    let fresh = dir.join("fresh.pairing.ndjson");
    let mut fresh_log = PairingLog::open(&fresh).expect("新建");
    let err = fresh_log
        .append_pairing(PairingInput {
            state_fingerprint: "fp-1".to_string(),
            freeze_id: None,
            model_version: "0.1.0".to_string(),
            draft_hash: String::new(),
            draft_bytes: 0,
            jianying_version: None,
            schema_version: "1".to_string(),
            delivered: None,
            note: String::new(),
            clock: clock(1),
        })
        .expect_err("空草稿哈希必须拒绝");
    assert!(
        matches!(err, PairingError::MissingIdentity { .. }),
        "{err:?}"
    );
    assert!(!fresh.exists(), "被拒绝的配对不该创建文件");
    // 链机制的另一个细节：空日志（文件不存在）打开是合法的。
    assert!(
        ChainedLog::<draftlink_jianying::PairingRecord>::open(&fresh)
            .expect("空表")
            .is_empty()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
