//! **真文件判据**：冻结日志（WS4-01 的出口判据：只追加、不可变、字节级可复现）。
//!
//! 单元判据验的是链与指纹的规则；这里验的是**一份真的躺在盘上的日志**：
//!
//! 1. **重开后逐字段相同**，而且再次追加之后**旧字节是新文件的前缀**（append-only 是
//!    字节级的事实，不是一句注释）；
//! 2. **崩溃留下的半截尾巴**：可见、不算历史、下一次追加先把它截掉；
//! 3. **被改写的历史必须拒绝打开**（改一个字段 / 删中间一条）—— 冻结点是交付凭证，
//!    静默接受被改写的历史比拒绝服务更糟；
//! 4. **记录能证明交付的是哪一份字节**：把草稿写盘、再冻结，然后从盘上读回来算哈希，
//!    必须与记录里写的**逐字节一致**；而结构一变，复现核对必须红。

// 判据代码允许 unwrap/expect/panic：它们失败的方式就是"测试红"。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::PathBuf;

use draftlink_jianying::{
    freeze, project, sha256_hex, verify_reproduction, AssetMaterialInfo, ChainedRecord,
    FreezeAnchorLog, FreezeError, FreezeLog, FreezeMismatch, FreezeRecord, ProjectionOptions,
};
use draftlink_model::{Anchor, Clip, LogicalClock, Project, Rational, Timeline, Track, TrackKind};

const ASSET: &str = "draftlink-asset-v1:sha256:aa:100";

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-freeze-file-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn timeline_with_clip(duration_us: i64) -> Timeline {
    let mut timeline = Timeline::empty(Project::empty("proj-freeze", "冻结用例"));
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
            source_out: Rational::micros(duration_us),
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
    let mut options = ProjectionOptions::new("冻结用例");
    options.force_unsupported_version = true;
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

/// 三条记录：重开后逐字段相同；再追加之后**旧字节是新文件的前缀**。
#[test]
fn a_real_log_reopens_unchanged_and_only_ever_grows() {
    let dir = temp_dir("grow");
    let path = dir.join("film.freeze.ndjson");
    let timeline = timeline_with_clip(1_000_000);
    let projected = project(&timeline, &options()).expect("投影");

    let mut log = FreezeLog::open(&path).expect("新建日志");
    assert!(log.is_empty());
    for round in 1..=3u64 {
        log.append(
            10 * round,
            timeline.state_fingerprint(),
            projected.stamp.clone(),
            u64::try_from(projected.to_bytes().expect("字节").len()).unwrap_or(0),
            clock(round),
        )
        .expect("追加");
    }
    let before = std::fs::read(&path).expect("读盘");
    let reopened = FreezeLog::open(&path).expect("重开");
    assert_eq!(
        reopened.records(),
        log.records(),
        "重开之后逐字段必须相同（顺序、编号、指纹、链）"
    );
    assert_eq!(reopened.len(), 3);
    assert_eq!(reopened.torn_tail_bytes(), 0);
    reopened.verify().expect("链必须自洽");
    assert_eq!(reopened.latest().map(|record| record.freeze_id), Some(3));

    // 再追加一条：旧字节必须是新文件的前缀（append-only 的**字节级**证据）。
    let mut log = FreezeLog::open(&path).expect("再打开");
    log.append(
        40,
        timeline.state_fingerprint(),
        projected.stamp.clone(),
        1,
        clock(4),
    )
    .expect("追加");
    let after = std::fs::read(&path).expect("再读盘");
    assert!(
        after.starts_with(&before),
        "追加只能往后写：旧字节必须逐字节保留为前缀"
    );
    assert!(after.len() > before.len());
    assert!(after.ends_with(b"\n"), "文件以换行结束");
    assert_eq!(
        std::fs::read_to_string(&path)
            .expect("读文本")
            .lines()
            .count(),
        4
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 崩溃留下的半截尾巴：可见、不算历史、下一次追加先把它截掉。
#[test]
fn a_crashed_half_line_is_visible_and_gets_dropped_by_the_next_append() {
    let dir = temp_dir("torn");
    let path = dir.join("film.freeze.ndjson");
    let timeline = timeline_with_clip(1_000_000);
    let projected = project(&timeline, &options()).expect("投影");
    let draft_bytes = u64::try_from(projected.to_bytes().expect("字节").len()).unwrap_or(0);

    let mut log = FreezeLog::open(&path).expect("新建");
    log.append(
        10,
        timeline.state_fingerprint(),
        projected.stamp.clone(),
        draft_bytes,
        clock(1),
    )
    .expect("第一条");
    let good = std::fs::read(&path).expect("读盘");

    // 手工追加半行（模拟"写到一半崩了"）。
    let torn = br#"{"format_version":1,"freeze_id":2,"ops_incl"#;
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("打开追加");
        file.write_all(torn).expect("写半行");
        file.sync_data().expect("落盘");
    }
    let with_torn = std::fs::read(&path).expect("读盘");

    let mut log = FreezeLog::open(&path).expect("半截尾巴不该让打开失败");
    assert_eq!(log.len(), 1, "半截那条不算历史");
    assert_eq!(
        log.torn_tail_bytes(),
        u64::try_from(torn.len()).unwrap_or(0),
        "半截尾巴必须可见"
    );
    log.verify().expect("有效记录仍然自洽");
    assert_eq!(
        std::fs::read(&path).expect("读盘"),
        with_torn,
        "打开是只读的：不许顺手改写文件"
    );

    // 下一次追加：先截掉尾巴，再把新记录写上去。
    let appended = log
        .append(
            20,
            timeline.state_fingerprint(),
            projected.stamp.clone(),
            draft_bytes,
            clock(2),
        )
        .expect("追加");
    assert_eq!(appended.freeze_id, 2, "编号接着有效记录走");
    assert_eq!(log.torn_tail_bytes(), 0);
    let healed = std::fs::read(&path).expect("读盘");
    assert!(
        healed.starts_with(&good),
        "有效前缀一个字都不许动（只从半截尾巴那里截）"
    );
    let text = String::from_utf8(healed).expect("utf8");
    for (position, line) in text.lines().enumerate() {
        FreezeLog::parse_line(line, position + 1).expect("每一行都必须是完整记录");
    }
    assert_eq!(text.lines().count(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// **改写历史 ⇒ 拒绝打开**（改字段 / 删中间一条）。
#[test]
fn rewritten_history_is_refused_when_opening() {
    let dir = temp_dir("refuse");
    let path = dir.join("film.freeze.ndjson");
    let timeline = timeline_with_clip(1_000_000);
    let projected = project(&timeline, &options()).expect("投影");
    let mut log = FreezeLog::open(&path).expect("新建");
    for round in 1..=3u64 {
        log.append(
            10 * round,
            timeline.state_fingerprint(),
            projected.stamp.clone(),
            7,
            clock(round),
        )
        .expect("追加");
    }
    let lines: Vec<String> = std::fs::read_to_string(&path)
        .expect("读")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 3);

    // ① 改第 2 行的 ops_included（不重封）⇒ 指纹对不上。
    let tampered = lines[1].replace("\"ops_included\":20", "\"ops_included\":999");
    assert_ne!(tampered, lines[1], "夹具自检：这一改必须真的改了字节");
    let mut rewritten = lines.clone();
    rewritten[1] = tampered;
    std::fs::write(&path, format!("{}\n", rewritten.join("\n"))).expect("写回");
    let err = FreezeLog::open(&path).expect_err("改过的历史必须拒绝");
    assert!(
        matches!(err, FreezeError::RecordHashMismatch { index: 2, .. }),
        "{err:?}"
    );
    println!("实况：改一个字段 → {err}");

    // ② 删掉中间一条 ⇒ 编号与链都对不上。
    let mut dropped = lines.clone();
    dropped.remove(1);
    std::fs::write(&path, format!("{}\n", dropped.join("\n"))).expect("写回");
    let err = FreezeLog::open(&path).expect_err("删中间一条必须拒绝");
    assert!(
        matches!(
            err,
            FreezeError::BadSequence { .. } | FreezeError::BrokenChain { .. }
        ),
        "{err:?}"
    );
    println!("实况：删中间一条 → {err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// **记录能证明交付的是哪一份字节**：写盘的草稿字节与记录里的哈希/字节数逐项相同；
/// 结构一变，复现核对必须红。
#[test]
fn the_record_proves_exactly_which_draft_bytes_were_delivered() {
    let dir = temp_dir("deliver");
    let path = dir.join("film.freeze.ndjson");
    let draft_path = dir.join("draft_content.json");
    let timeline = timeline_with_clip(1_000_000);
    let projected = project(&timeline, &options()).expect("投影");
    let bytes = projected.to_bytes().expect("草稿字节");
    std::fs::write(&draft_path, &bytes).expect("写草稿（模拟「交付出去的那一份」）");

    // 冻结：`freeze` 会重算哈希并核对投影器自称的那个哈希。
    let record = freeze(1, 12, &timeline, &projected, clock(1), None).expect("冻结");
    let mut log = FreezeLog::open(&path).expect("新建");
    let stored = log
        .append(
            12,
            timeline.state_fingerprint(),
            projected.stamp.clone(),
            record.draft_bytes,
            clock(1),
        )
        .expect("落盘");
    assert_eq!(stored.record_hash, record.record_hash, "落盘前后同一条记录");

    // 从盘上读回草稿，逐字节核对（**这才叫"记录证明交付物"**）。
    let delivered = std::fs::read(&draft_path).expect("读草稿");
    assert_eq!(
        sha256_hex(&delivered),
        stored.stamp.content_hash,
        "盘上那份草稿的哈希必须等于记录里的哈希"
    );
    assert_eq!(
        u64::try_from(delivered.len()).unwrap_or(0),
        stored.draft_bytes,
        "字节数也必须一致"
    );

    // 复现核对：同一结构 + 同一投影 ⇒ 必须一致。
    verify_reproduction(&stored, &timeline, &projected).expect("同一结构必须复现");

    // 结构变了（时长从 1 秒改成 2 秒）⇒ 必须红（否则这条判据没有牙齿）。
    let changed = timeline_with_clip(2_000_000);
    let err = verify_reproduction(&stored, &changed, &projected).expect_err("结构变了必须红");
    assert!(
        matches!(err, FreezeMismatch::StateFingerprint { .. }),
        "{err:?}"
    );
    println!("实况：结构一变 → {err}");

    // 重开日志之后，那条记录里的哈希仍然与盘上的草稿对得上（**溯源链闭合**）。
    let reopened = FreezeLog::open(&path).expect("重开");
    let record = reopened.latest().expect("一条记录");
    assert_eq!(
        sha256_hex(&std::fs::read(&draft_path).expect("读草稿")),
        record.stamp.content_hash
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// **外部锚让"末尾截断"与"整链重写"在真文件上现形**（G-79）。
///
/// 这条判据要同时钉住**两件事**，缺一条它就没有价值：
/// ① 链校验对这两种改写是**瞎的**（前缀是合法链 / 重写后的链自洽）；
/// ② 从盘上拿回来的锚**看得见**它们。
#[test]
fn an_anchor_beside_a_real_log_catches_what_the_chain_cannot() {
    let dir = temp_dir("anchor");
    let path = dir.join("film.freeze.ndjson");
    let anchor_path = dir.join("film.freeze.anchors.ndjson");
    let timeline = timeline_with_clip(1_000_000);
    let projected = project(&timeline, &options()).expect("投影");

    let mut log = FreezeLog::open(&path).expect("新建");
    // **每写一条就发布一个锚** —— 导出流程就是这么做的（一次导出一对），
    // 而且这也是唯一能覆盖全部历史的方式：`publish_anchor` 锚的是**最新一条**，
    // 事后再补发只会把同一条锚三遍（见 B-73）。
    let mut anchors = FreezeAnchorLog::open(&anchor_path).expect("新建锚日志");
    for round in 1..=3u64 {
        log.append(
            10 * round,
            timeline.state_fingerprint(),
            projected.stamp.clone(),
            7,
            clock(round),
        )
        .expect("追加");
        let published = log
            .publish_anchor(
                &mut anchors,
                format!("交付清单第 {round} 次（{anchor_path:?}）"),
            )
            .expect("发布锚");
        assert_eq!(published.anchored_record_id, round, "锚的是刚写下的那一条");
    }
    anchors.verify().expect("锚日志自己也是自洽的链");
    let lines: Vec<String> = std::fs::read_to_string(&path)
        .expect("读")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 3);

    // 锚**从盘上重新打开**（判据里这就是"从别处拿到的那一份"）。
    let anchors_from_disk = FreezeAnchorLog::open(&anchor_path).expect("重开锚日志");
    assert_eq!(anchors_from_disk.len(), 3);

    // ① 原样：两关都过（锚不许把好日志判红）。
    FreezeLog::open(&path)
        .expect("重开")
        .verify_against(anchors_from_disk.records())
        .expect("原样必须两关都过");

    // ② 末尾截断：只留第 1 条。链看不见；锚里**第 2 条**起就没有对应记录了
    //    （锚按顺序逐条对 ⇒ 先报第 2 个锚）。
    std::fs::write(&path, format!("{}\n", lines[..1].join("\n"))).expect("截断");
    let truncated = FreezeLog::open(&path).expect("前缀是合法链");
    truncated
        .verify()
        .expect("链校验对截断是瞎的（这条边界被刻意钉住，不是漏了）");
    let err = truncated
        .verify_against(anchors_from_disk.records())
        .expect_err("锚必须发现截断");
    assert!(
        matches!(
            err,
            FreezeError::TruncatedTail {
                anchored_id: 2,
                present: 1,
                ..
            }
        ),
        "{err:?}"
    );
    println!("实况：截掉末尾两条 ⇒ 链绿，锚报 → {err}");

    // ③ 整链重写：改第 1 条的内容，并把三条**全部重新封好**（因此链自洽）。
    //    锚按顺序对 ⇒ 先报第 1 个锚（它锚的就是被改的那一条）。
    let mut rewritten: Vec<FreezeRecord> = lines
        .iter()
        .enumerate()
        .map(|(position, line)| FreezeLog::parse_line(line, position + 1).expect("解析"))
        .collect();
    rewritten[0].ops_included = 999;
    let mut previous: Option<String> = None;
    for record in rewritten.iter_mut() {
        record.previous_hash = previous.clone();
        let hash = ChainedRecord::compute_hash(record).expect("重算指纹");
        ChainedRecord::set_hash(record, hash);
        previous = Some(record.stored_hash().to_string());
    }
    let mut bytes = Vec::new();
    for record in &rewritten {
        bytes.extend_from_slice(&FreezeLog::encode_record(record).expect("编码"));
    }
    std::fs::write(&path, &bytes).expect("写回重写后的历史");
    let rewritten_log = FreezeLog::open(&path).expect("重写后的链自洽");
    rewritten_log.verify().expect("链校验对整链重写也是瞎的");
    let err = rewritten_log
        .verify_against(anchors_from_disk.records())
        .expect_err("锚必须发现重写");
    assert!(
        matches!(err, FreezeError::AnchorMismatch { record_id: 1, .. }),
        "{err:?}"
    );
    println!("实况：整链重写（改第 1 条并重封三条）⇒ 链绿，锚报 → {err}");

    // ④ 边界另一侧：**没有锚**时，被截断的日志照样"通过" —— 防篡改声明来自锚，不来自链。
    let no_anchors: [draftlink_jianying::ExternalAnchor; 0] = [];
    FreezeLog::open(&path)
        .expect("重开")
        .verify_against(&no_anchors)
        .expect("没有锚就没有防篡改声明");
    let _ = std::fs::remove_dir_all(&dir);
}
