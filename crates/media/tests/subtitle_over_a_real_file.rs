//! **真文件判据**：字幕闭环的前半段（WS4-06；B3/IT13）。
//!
//! 阶段判据原文（研发计划 WS4-06）：**"210 句三人并发校订，认领无冲突、往返保真"**。
//! 这个文件把三件事放在**同一份真文件**上判：
//!
//! 1. **往返保真**：把 210 句写成真 `.srt`（CRLF + BOM，现实里的样子）→ 从盘上读回来
//!    → 序列化 → 再读回来，五项逐项相同（SP6 的"零错行零丢句"）；
//! 2. **分派覆盖完整**：三人轮转分派，每句**恰好**一个负责人、三人各 70 句；
//! 3. **认领无冲突**：三个人**并发**（不同到达顺序）用 LWW 属性认领同一批句子 ⇒
//!    两个副本收敛到同一份"谁认领了哪句"，且每句只有一个赢家。
//!
//! 第 3 条走的是**模型现成的属性通道**（`SetPropertyOp` + LWW），因此
//! WS4-06 的前半段**不需要契约变更** —— 这也是把它放在这一轮做的前提。

// 判据代码允许 panic/unwrap：它们失败的方式就是"测试红"。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use draftlink_media::subtitle::{
    cue_clip_id, dispatch, parse_srt, round_trip_is_lossless, to_srt, DispatchMode, SrtDocument,
    SUBTITLE_OWNER_KEY,
};
use draftlink_model::{
    envelope, skeleton_timeline, LogicalClock, Op, Operation, SetPropertyOp, SKELETON_ROOM,
};

fn temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "draftlink-subtitle-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 一份"像剪映导出的"SRT：210 句、CRLF、带 BOM、每句两行文本。
fn realistic_srt(cue_count: u64) -> String {
    let mut text = String::from("\u{feff}");
    for index in 0..cue_count {
        let start_ms = 1_000 + i64::try_from(index).unwrap_or(0) * 2_000;
        let end_ms = start_ms + 1_800;
        text.push_str(&format!(
            "{}\r\n{} --> {}\r\n第 {} 句：这是一句需要校对的台词\r\n（第二行）\r\n\r\n",
            index + 1,
            format_time(start_ms),
            format_time(end_ms),
            index + 1
        ));
    }
    text
}

fn format_time(ms: i64) -> String {
    let (hours, minutes, seconds, millis) = (
        ms / 3_600_000,
        ms % 3_600_000 / 60_000,
        ms % 60_000 / 1_000,
        ms % 1_000,
    );
    format!("{hours:02}:{minutes:02}:{seconds:02},{millis:03}")
}

/// **210 句：真文件往返零丢句 + 三人分派覆盖完整。**
#[test]
fn two_hundred_and_ten_cues_round_trip_from_a_real_file_and_dispatch_to_three_people() {
    let dir = temp_dir("round-trip");
    let path = dir.join("剪映智能字幕.srt");
    std::fs::write(&path, realistic_srt(210)).expect("写 SRT");

    // ① 从盘上读回来。
    let raw = std::fs::read_to_string(&path).expect("读 SRT");
    let document = parse_srt(&raw).expect("210 句必须能读");
    assert_eq!(document.len(), 210, "一句都不能少（SP6：零丢句）");
    assert!(
        document.notes.is_empty(),
        "这份文件是规范的（除了 BOM/CRLF，而那是格式不是内容）⇒ 不该有容忍记录：{:?}",
        document.notes
    );
    assert!(document.is_non_overlapping(), "夹具本身不重叠");

    // ② 往返：序列化 → 再读回来，五项逐项相同。
    round_trip_is_lossless(&document).expect("往返必须零丢失");
    let again = parse_srt(&to_srt(&document)).expect("再读一次");
    assert_eq!(again.len(), 210);
    for (before, after) in document.cues.iter().zip(&again.cues) {
        assert_eq!(before.start, after.start, "起点必须逐微秒相同");
        assert_eq!(before.end, after.end, "终点必须逐微秒相同");
        assert_eq!(before.text, after.text, "多行文本必须逐字符相同");
    }
    // 写出去的那份文件也是合法的 SRT（可以被别的工具读）。
    let round_trip_path = dir.join("往返.srt");
    std::fs::write(&round_trip_path, to_srt(&document)).expect("写往返文件");
    let reparsed = parse_srt(&std::fs::read_to_string(&round_trip_path).expect("读")).expect("读");
    assert_eq!(reparsed.len(), 210);

    // ③ 三人轮转分派：每句恰好一个负责人、三人各 70 句、结果确定。
    let actors = ["小王".to_string(), "小李".to_string(), "小张".to_string()];
    let plan = dispatch(&document, &actors, DispatchMode::RoundRobin, None).expect("分派");
    assert!(plan.covers(&document), "每句恰好一个负责人");
    assert_eq!(plan.owners.len(), 210);
    assert_eq!(
        plan.per_actor.values().copied().collect::<Vec<_>>(),
        vec![70, 70, 70]
    );
    // 每句的片段 id 也必须确定（导入两次不会产生两批片段）。
    let ids: Vec<String> = document
        .cues
        .iter()
        .map(|cue| cue_clip_id("proj-subtitle", cue))
        .collect();
    let ids_again: Vec<String> = document
        .cues
        .iter()
        .map(|cue| cue_clip_id("proj-subtitle", cue))
        .collect();
    assert_eq!(ids, ids_again);
    assert_eq!(
        ids.iter().collect::<std::collections::BTreeSet<_>>().len(),
        210,
        "210 句必须得到 210 个不同的片段 id"
    );
    for id in ids.iter().take(3) {
        assert_eq!(
            id.len(),
            36,
            "片段 id 必须是 36 字符（B-12 就是 37 字符被剪映拒绝）"
        );
        assert_eq!(id.chars().filter(|c| *c == '-').count(), 4);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// **认领无冲突**：三个人并发认领同一批句子，两个副本收敛到同一份归属，
/// 且每句**只有一个**赢家。
#[test]
fn concurrent_claims_converge_to_one_owner_per_cue() {
    let document = SrtDocument {
        cues: (0..30_u64)
            .map(|index| {
                let start = 1_000 + i64::try_from(index).unwrap_or(0) * 2_000;
                draftlink_media::subtitle::SrtCue {
                    index: index + 1,
                    start: draftlink_model::Rational::micros(start * 1_000),
                    end: draftlink_model::Rational::micros((start + 1_800) * 1_000),
                    text: format!("第 {} 句", index + 1),
                }
            })
            .collect(),
        notes: Vec::new(),
    };
    // 三个人各自认领**全部**句子（最坏的并发形态：人人都在抢）。
    let claim = |actor: &str, lamport: u64, cue_index: usize| -> Op {
        let cue = document.cues.get(cue_index).expect("句子");
        envelope(
            draftlink_model::OpId::new(LogicalClock::new(lamport, actor, lamport)),
            SKELETON_ROOM,
            "0.1.0",
            Operation::SetProperty(SetPropertyOp {
                target_id: cue_clip_id("proj-subtitle", cue),
                key: SUBTITLE_OWNER_KEY.to_string(),
                value: serde_json::json!(actor),
            }),
        )
    };

    // 两个副本：同一批 op，**不同的到达顺序**（正序 / 逆序）。

    // **建轨 + 插句**：这批 op 两个副本共用（同一组 op、不同到达顺序）。
    let mut planner = skeleton_timeline("alice");
    let mut setup: Vec<Op> = Vec::new();
    setup.push(envelope(
        planner.next_op_id(),
        SKELETON_ROOM,
        "0.1.0",
        Operation::SetTrack(draftlink_model::SetTrackOp {
            track: draftlink_model::Track {
                track_id: "track-subtitle-1".to_string(),
                // 字幕是**时间型**轨道（绝对时间语义）。
                kind: draftlink_model::TrackKind::Timed,
                index: 3,
                locked: false,
                owner_hint: None,
            },
        }),
    ));
    for cue in &document.cues {
        let clip =
            draftlink_media::subtitle::subtitle_clip("proj-subtitle", "track-subtitle-1", cue);
        setup.push(envelope(
            planner.next_op_id(),
            SKELETON_ROOM,
            "0.1.0",
            Operation::InsertClip(Box::new(draftlink_model::InsertClipOp {
                clip,
                anchor: draftlink_model::Anchor::tail(),
                on_anchor_deleted: draftlink_model::DeletePolicy::Recycle,
            })),
        ));
    }
    let claims: Vec<Op> = ["小王", "小李", "小张"]
        .iter()
        .enumerate()
        .flat_map(|(position, actor)| {
            (0..document.len())
                .map(|cue_index| {
                    claim(
                        actor,
                        u64::try_from(position).unwrap_or(0) * 100
                            + u64::try_from(cue_index).unwrap_or(0)
                            + 1,
                        cue_index,
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let all_ops: Vec<Op> = setup.iter().chain(claims.iter()).cloned().collect();

    let mut forward = skeleton_timeline("alice");
    for op in &all_ops {
        let _ = forward.apply(op);
    }
    let _ = forward.drain_deferred();

    let mut backward = skeleton_timeline("alice");
    // 逆序到达（这是"不同的到达顺序"最直接的形态）。
    for op in all_ops.iter().rev() {
        let _ = backward.apply(op);
    }
    let _ = backward.drain_deferred();

    // ① 收敛：两个副本的指纹相同。
    assert_eq!(
        forward.state_fingerprint(),
        backward.state_fingerprint(),
        "同一组 op 的不同到达顺序必须收敛"
    );

    // ② 每句**只有一个**赢家，而且赢家是时钟最大的那个人。
    for cue in &document.cues {
        let clip_id = cue_clip_id("proj-subtitle", cue);
        let clip = forward.timeline.clips.get(&clip_id).expect("片段必须在");
        let owners: Vec<&draftlink_model::PropertyOverride> = clip
            .properties
            .iter()
            .filter(|property| property.key == SUBTITLE_OWNER_KEY)
            .collect();
        assert_eq!(
            owners.len(),
            1,
            "每句只有一个负责人（LWW 属性是单值，不是列表）：{:?}",
            clip.properties
        );
        let owner = owners.first().expect("一个负责人");
        assert!(
            ["小王", "小李", "小张"].contains(&owner.value.as_str().unwrap_or("")),
            "负责人必须是三个人之一：{:?}",
            owner.value
        );
        // 赢家应当是 lamport 最大的那次认领（夹具里 cue_index 最大的 actor）。
        let expected = (0..3)
            .max_by_key(|position| position * 100 + usize::try_from(cue.index).unwrap_or(0) + 1)
            .and_then(|position| ["小王", "小李", "小张"].get(position))
            .copied()
            .unwrap_or("");
        assert_eq!(
            owner.value.as_str(),
            Some(expected),
            "赢家必须按时钟全序（第 {} 句）",
            cue.index
        );
    }

    // ③ 分派本身也不允许"一句两个人"（结构上就不成立：owners 是 map）。
    let actors = ["小王".to_string(), "小李".to_string(), "小张".to_string()];
    let plan = dispatch(&document, &actors, DispatchMode::RoundRobin, None).expect("分派");
    assert!(plan.covers(&document));
    let unique: std::collections::BTreeSet<&String> = plan.owners.values().collect();
    assert!(unique.len() <= 3, "负责人只可能是那三个人");
}

/// **完整的回贴闭环（SP6 的降级路径）**：真 SRT → 导入 → 分派 → 三人校订（走真 op）
/// → 导出校订后的 SRT 与报告 → 从盘上重读 → 逐项对得上。
///
/// 这条判据证明"**今天就能用**"：不等 VS-05 校正文本素材形状，字幕闭环也能走完 ——
/// 只是最后一步靠**人**把导出的 SRT 贴回剪映（这正是研发计划 SP6 写明的降级路径）。
#[test]
fn the_manual_paste_loop_closes_on_real_files() {
    let dir = temp_dir("paste-loop");
    let imported_path = dir.join("导入.srt");
    std::fs::write(&imported_path, realistic_srt(30)).expect("写导入件");
    let document =
        parse_srt(&std::fs::read_to_string(&imported_path).expect("读")).expect("30 句必须能读");
    assert_eq!(document.len(), 30);

    // ① 分派给三个人。
    let actors = ["小王".to_string(), "小李".to_string(), "小张".to_string()];
    let plan = dispatch(&document, &actors, DispatchMode::RoundRobin, None).expect("分派");
    assert!(plan.covers(&document));

    // ② 用**真 op** 建时间线：建轨 + 插句 + 每人认领自己的句子 + 其中一人改两句文本。
    let mut store = skeleton_timeline("alice");
    let track_op = envelope(
        store.next_op_id(),
        SKELETON_ROOM,
        "0.1.0",
        Operation::SetTrack(draftlink_model::SetTrackOp {
            track: draftlink_model::Track {
                track_id: "track-subtitle-1".to_string(),
                kind: draftlink_model::TrackKind::Timed,
                index: 3,
                locked: false,
                owner_hint: None,
            },
        }),
    );
    let _ = store.apply(&track_op);
    let mut ops: Vec<Op> = vec![track_op];
    for cue in &document.cues {
        let clip =
            draftlink_media::subtitle::subtitle_clip("proj-subtitle", "track-subtitle-1", cue);
        let op = envelope(
            store.next_op_id(),
            SKELETON_ROOM,
            "0.1.0",
            Operation::InsertClip(Box::new(draftlink_model::InsertClipOp {
                clip,
                anchor: draftlink_model::Anchor::tail(),
                on_anchor_deleted: draftlink_model::DeletePolicy::Recycle,
            })),
        );
        let _ = store.apply(&op);
    }
    let _ = store.drain_deferred();

    // 认领：每句按分派结果写 subtitle.owner；再给第 1、5 句改文本（模拟校订）。
    let mut lamport = 100_u64;
    for cue in &document.cues {
        let clip_id = cue_clip_id("proj-subtitle", cue);
        let owner = plan
            .owners
            .get(&cue.cue_key())
            .cloned()
            .unwrap_or_else(|| "小王".to_string());
        lamport = lamport.saturating_add(1);
        let op = envelope(
            draftlink_model::OpId::new(LogicalClock::new(lamport, owner.as_str(), lamport)),
            SKELETON_ROOM,
            "0.1.0",
            Operation::SetProperty(SetPropertyOp {
                target_id: clip_id,
                key: draftlink_media::subtitle::SUBTITLE_OWNER_KEY.to_string(),
                value: serde_json::json!(owner),
            }),
        );
        ops.push(op.clone());
        let _ = store.apply(&op);
    }
    for position in [0_usize, 4] {
        let cue = document.cues.get(position).expect("句子");
        lamport = lamport.saturating_add(1);
        let op = envelope(
            draftlink_model::OpId::new(LogicalClock::new(lamport, "小王", lamport)),
            SKELETON_ROOM,
            "0.1.0",
            Operation::SetProperty(SetPropertyOp {
                target_id: cue_clip_id("proj-subtitle", cue),
                key: draftlink_media::subtitle::SUBTITLE_TEXT_KEY.to_string(),
                value: serde_json::json!(format!("校订后的第 {} 句", position + 1)),
            }),
        );
        ops.push(op.clone());
        let _ = store.apply(&op);
    }
    let _ = store.drain_deferred();

    // ③ 导出：校订后的 SRT + 报告。
    let clips: Vec<&draftlink_model::Clip> = store
        .timeline
        .clips
        .values()
        .filter(|clip| clip.track_id == "track-subtitle-1")
        .collect();
    assert_eq!(clips.len(), 30, "30 句都在时间线上");
    let exported = draftlink_media::subtitle::export_reviewed_srt(&clips);
    assert_eq!(exported.len(), 30);
    let export_path = dir.join("校订后.srt");
    std::fs::write(&export_path, to_srt(&exported)).expect("写导出件");

    let report = draftlink_media::subtitle::review_report(&document, &clips);
    assert_eq!(report.cues, 30);
    assert_eq!(report.changed, vec![1, 5], "改过的是第 1、5 句");
    assert!(report.unclaimed.is_empty(), "每句都认领了");
    assert!(report.empty_text.is_empty());
    assert!(report.removed.is_empty());
    let report_text = draftlink_media::subtitle::review_report_text(&report);
    assert!(report_text.contains("已改：2 句"), "{report_text}");
    // 三个人的句数加起来 = 30（分派确实落到了每个人头上）。
    let total: usize = report.per_actor.values().sum();
    assert_eq!(total, 30, "认领总数必须等于句数：{:?}", report.per_actor);

    // ④ 从盘上重读导出件：逐项对得上（这就是"人工回贴"要贴的东西）。
    let reparsed = parse_srt(&std::fs::read_to_string(&export_path).expect("读导出件"))
        .expect("导出件必须能被读回来");
    assert_eq!(reparsed.len(), 30, "导出件一句不少");
    assert_eq!(
        reparsed.cues.first().map(|cue| cue.text.clone()),
        Some("校订后的第 1 句".to_string()),
        "第 1 句是校订后的文本"
    );
    assert_eq!(
        reparsed.cues.get(4).map(|cue| cue.text.clone()),
        Some("校订后的第 5 句".to_string())
    );
    assert_eq!(
        reparsed.cues.get(1).map(|cue| cue.text.clone()),
        document.cues.get(1).map(|cue| cue.text.clone()),
        "没改过的句子保持原文"
    );
    // 时间轴也保真（导出件的时间来自**当前**的片段，而不是原文件）。
    for (before, after) in document.cues.iter().zip(&reparsed.cues) {
        assert_eq!(before.start, after.start, "起点必须一致");
        assert_eq!(before.end, after.end, "出点必须一致");
    }
    draftlink_media::subtitle::round_trip_is_lossless(&exported).expect("导出件往返零丢失");
    assert!(!ops.is_empty(), "夹具确实走了真 op");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 片段工厂的判据：确定性的 id、时间型位置、以及"字幕暂时不能投影"这条边界的**原因**。
#[test]
fn a_cue_becomes_a_deterministic_timed_clip_with_its_identity_in_properties() {
    let document = parse_srt("1\n00:00:02,000 --> 00:00:03,500\n台词\n").expect("读");
    let cue = document.cues.first().expect("一句");
    let clip = draftlink_media::subtitle::subtitle_clip("proj-subtitle", "track-subtitle-1", cue);
    assert_eq!(clip.clip_id, cue_clip_id("proj-subtitle", cue));
    assert_eq!(clip.track_id, "track-subtitle-1");
    assert_eq!(
        clip.start.to_micros_floor(),
        2_000_000,
        "字幕按**绝对时间**摆（时间型轨道的语义）"
    );
    let duration = clip
        .source_out
        .to_micros_floor()
        .saturating_sub(clip.source_in.to_micros_floor());
    assert_eq!(duration, 1_500_000, "片段时长 = 这句字幕的时长");
    assert!(
        clip.asset_id.contains("draftlink-subtitle-v1"),
        "字幕没有素材文件：身份由原句内容决定"
    );
    assert_eq!(clip.properties.len(), 2, "身份 + 文本两条属性");
    assert_eq!(
        clip.properties
            .first()
            .map(|property| property.key.as_str()),
        Some(draftlink_media::subtitle::SUBTITLE_CUE_KEY)
    );
}
