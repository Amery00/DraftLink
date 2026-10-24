//! **批注绝不进交付物**（CHG-2026-008 的投影侧判据）。
//!
//! 批注是矩阵里唯一对**观众**也开放的能力（`Capability::Comment`），理由不是"观众也是人"，
//! 而是"批注不会改变客户看到的片子"。这句话必须是一条**判据**，而不是一句注释：
//!
//! 1. 同一时间线加不加批注，投影结果必须**逐字节相同**（连时间戳/哈希都不许变）；
//! 2. 草稿正文里**不许出现**批注正文（防止"顺手把备注也写进草稿"这类改动）；
//! 3. **批注确实进了模型状态**（指纹变了）—— 否则第 1 条会变成"因为什么都没加所以相同"
//!    的空判据。这一条是判据自己的"非空洞证明"。

// 判据代码允许 unwrap/expect/panic：它们失败的方式就是"测试红"。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use draftlink_jianying::{project, AssetMaterialInfo, ProjectionOptions};
use draftlink_model::{
    Anchor, Clip, Comment, LogicalClock, Project, Rational, Timeline, Track, TrackKind,
};

const ASSET: &str = "draftlink-asset-v1:sha256:bb:200";

fn timeline_with_clip() -> Timeline {
    let mut timeline = Timeline::empty(Project::empty("proj-comment", "批注用例"));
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
    let mut options = ProjectionOptions::new("批注用例");
    options.force_unsupported_version = true;
    options.asset_materials.insert(
        ASSET.to_string(),
        AssetMaterialInfo {
            path: "D:/media/b.mp4".to_string(),
            width: Some(1920),
            height: Some(1080),
            has_audio: true,
        },
    );
    options
}

fn comment(id: &str, text: &str, at_us: i64) -> Comment {
    Comment {
        comment_id: id.to_string(),
        text: text.to_string(),
        at: Rational::micros(at_us),
        duration: Rational::ZERO,
        clip_id: Some("clip-1".to_string()),
        resolved: false,
        last_write: Some(LogicalClock::new(3, "carol", 1)),
    }
}

/// 加批注前后，草稿**逐字节相同**；批注正文绝不出现；而指纹确实变了（判据非空洞）。
#[test]
fn comments_change_the_state_but_never_the_delivered_draft() {
    let mut timeline = timeline_with_clip();
    let before_fingerprint = timeline.state_fingerprint();
    let without = project(&timeline, &options()).expect("投影（无批注）");
    let bytes_without = without.to_bytes().expect("字节（无批注）");

    // 两条批注（含一条"会让人忍不住想写进草稿"的正文）+ 一条已删除的墓碑。
    timeline.comments.insert(
        "c-1".to_string(),
        comment(
            "c-1",
            "这里留白太长，建议剪掉 0.3 秒（内部意见，勿外传）",
            500_000,
        ),
    );
    timeline.comments.insert(
        "c-2".to_string(),
        comment("c-2", "片头模板待定：卡点转场 or 贴纸跟随", 1_000_000),
    );
    timeline
        .comment_tombstones
        .insert("c-0".to_string(), LogicalClock::new(4, "carol", 2));

    // 判据的非空洞证明：批注确实进了状态（指纹变了）。
    assert_ne!(
        before_fingerprint,
        timeline.state_fingerprint(),
        "批注必须进模型状态 —— 否则下面那条「投影相同」就成了空判据"
    );

    let with = project(&timeline, &options()).expect("投影（有批注）");
    let bytes_with = with.to_bytes().expect("字节（有批注）");
    assert_eq!(
        bytes_without, bytes_with,
        "批注**不进交付物**：加不加批注，草稿必须逐字节相同"
    );

    // 正文一个字都不许出现在草稿里（防"顺手把备注也写进草稿"）。
    let text = String::from_utf8_lossy(&bytes_with);
    for fragment in ["勿外传", "待定", "内部意见"] {
        assert!(
            !text.contains(fragment),
            "批注正文片段「{fragment}」出现在了草稿里：批注不是交付内容"
        );
    }
    // 交付戳（哈希/版本）也不该因为批注而变 —— 逐字节相同已经蕴含，这里显式说清口径。
    assert_eq!(without.stamp.content_hash, with.stamp.content_hash);
}
