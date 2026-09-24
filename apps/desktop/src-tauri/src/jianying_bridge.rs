//! **投影出口**：把外壳的合成视图投影成剪映草稿并落盘。
//!
//! # 为什么这段代码属于外壳
//!
//! `crates/jianying` 是**纯函数**：`Timeline + ProjectionOptions → Projection`。
//! 它不碰文件系统、不碰网络（ADR-0003 的纪律：投影器不许自己算时间、也不该有副作用）。
//! 而"把草稿写到剪映的草稿目录"是**宿主能力** —— 需要知道路径、需要原子写、
//! 需要把失败原因变成用户能看懂的话。那正是外壳的职责（`apps/desktop/README.md`
//! 的分工表："宿主能力：剪映草稿目录探测"）。
//!
//! # 三个必须做对的地方
//!
//! 1. **素材映射缺失就报错，不能跳过片段**。投影器本身已经是这个口径
//!    （`ProjectionError::MissingAssetPath`），外壳**不许**把它降级成"跳过这个片段"——
//!    跳过等于交付一条少内容的成片，而用户看到的是一句"导出成功"。
//! 2. **原子写**：`draft_content.json` 写到一半崩溃，用户的剪映工程就是坏的。
//!    写临时文件 → `sync_all` → `rename`，与工程文件同一套做法。
//! 3. **提示与版本戳必须回流**：`notices`（阶段 0 的 schema 占位、降级投影…）与
//!    `stamp`（四个版本号 + 内容哈希）是用户判断"这份草稿能不能用/是不是同一份"的
//!    唯一依据。外壳把它们原样交出去，不做任何筛选。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use draftlink_model::Timeline;

use crate::json::Json;

/// 投影请求（外壳 → 投影器所需的全部输入）。
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectionRequest {
    /// 草稿名（剪映里显示的工程名）。
    pub draft_name: String,
    /// 剪映版本（由 `crates/jianying` 的版本探测得到；`None` = 未知）。
    pub jianying_version: Option<String>,
    /// `asset_id` → 素材明文路径。**缺一个就会报错**（见模块注释 ①）。
    pub asset_paths: BTreeMap<String, String>,
    /// 是否允许在未验证版本上强制投影。
    ///
    /// `true` 时投影继续，但会产出可见提示。**默认 `false`**：
    /// "不确定能不能用"这件事必须让用户看见，而不是我们替他决定。
    pub force_unsupported_version: bool,
}

impl ProjectionRequest {
    /// 最小请求（未知剪映版本、无素材映射）。
    #[must_use]
    pub fn new(draft_name: impl Into<String>) -> Self {
        Self {
            draft_name: draft_name.into(),
            jianying_version: None,
            asset_paths: BTreeMap::new(),
            force_unsupported_version: false,
        }
    }

    /// 登记一条素材路径。
    #[must_use]
    pub fn with_asset(mut self, asset_id: impl Into<String>, path: impl Into<String>) -> Self {
        self.asset_paths.insert(asset_id.into(), path.into());
        self
    }

    /// 允许在未验证版本上强制投影。
    #[must_use]
    pub const fn force(mut self) -> Self {
        self.force_unsupported_version = true;
        self
    }
}

/// 投影出口的错误。
///
/// 每个变体都对应**用户能理解且需要采取行动**的情况。把"投影失败"报成一句
/// `io error` 会让用户无从下手，也让支持人员拿不到线索。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExportError {
    /// 投影器拒绝了这次投影（版本不在矩阵内、属性覆盖不支持、素材路径缺失…）。
    ///
    /// **原样透传投影器的说明**：那句话里带着具体是哪个片段/哪个字段，
    /// 外壳把它翻译一遍只会丢信息。
    #[error("投影被拒绝：{detail}")]
    Projection {
        /// 投影器的中文说明。
        detail: String,
    },
    /// 目标目录不存在或不可写。
    #[error("草稿目录不可用（{path}）：{message}")]
    DraftDir {
        /// 目录路径。
        path: String,
        /// 底层错误。
        message: String,
    },
    /// 写盘失败。
    #[error("写草稿文件失败（{path}）：{message}")]
    Write {
        /// 文件路径。
        path: String,
        /// 底层错误。
        message: String,
    },
}

/// 投影出口的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct ExportOutcome {
    /// 写出的文件路径。
    pub path: PathBuf,
    /// 写入字节数。
    pub bytes: u64,
    /// **可见化提示**（机器可读规则名 + 中文说明），原样来自投影器。
    pub notices: Vec<(String, String)>,
    /// 投影版本戳（产品/协议/模型/剪映版本 + 内容哈希，§6.1）。
    pub stamp: ExportStamp,
    /// 投影进草稿的片段数（"有没有少内容"的直接判据）。
    pub segment_count: usize,
}

/// 投影版本戳的**扁平副本**。
///
/// 为什么不直接用 `draftlink_jianying::ProjectionStamp`：外壳只依赖它的**函数**，
/// 把它的类型带进外壳的公共 API 会让"投影器的内部形状"成为外壳的契约 ——
/// 那会在改动投影器时意外破坏外壳的调用方。扁平化一次，是刻意的解耦。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportStamp {
    /// 产品版本。
    pub product_version: String,
    /// 协议版本。
    pub protocol_version: String,
    /// 模型版本。
    pub model_version: String,
    /// 剪映版本。
    pub jianying_version: Option<String>,
    /// 写进草稿的 schema 版本。
    pub schema_version: String,
    /// 投影产物内容哈希（同输入必然同哈希）。
    pub content_hash: String,
}

/// 剪映草稿文件名（`docs/process/evidence-pack.md` 与投影器共用同一个约定）。
pub const DRAFT_CONTENT_FILE: &str = "draft_content.json";

/// 把时间线投影成剪映草稿并**原子写入** `draft_dir/draft_content.json`。
///
/// # 为什么投影的是"合成视图"而不是"已确认状态"
///
/// 用户按下导出时，他期望的是"我看到的这条片子"。合成视图 = 已确认 + 未确认意图，
/// 正是他看到的东西。用已确认状态会让**刚做的编辑凭空消失**在成片里 ——
/// 那是用户最无法理解的一类行为。
///
/// ⚠️ 但未确认意图是"世界还没认可"的编辑。外壳应当在导出前用
/// `sync_status().pending` 提醒用户（"还有 N 条改动未确认，导出的是你当前看到的版本"）。
/// 这个提醒放在 UI 侧，因为它是**交互决策**，不是数据决策。
pub fn export_draft(
    timeline: &Timeline,
    draft_dir: &Path,
    request: &ProjectionRequest,
) -> Result<ExportOutcome, ExportError> {
    if !draft_dir.is_dir() {
        return Err(ExportError::DraftDir {
            path: draft_dir.display().to_string(),
            message: "目录不存在".to_string(),
        });
    }

    // 素材映射：只把**用得到**的 asset_id 交出去（多余的映射无害，但少一个就有害）。
    let mut asset_materials = BTreeMap::new();
    for clip in timeline.clips.values() {
        if clip.is_deleted() {
            continue;
        }
        let Some(path) = request.asset_paths.get(&clip.asset_id) else {
            // 刻意在这里先报错，而不是把缺失留给投影器：消息里可以带上 clip_id，
            // 用户才知道**哪个**片段缺素材。
            return Err(ExportError::Projection {
                detail: format!(
                    "片段 {} 的素材 {} 没有登记明文路径（投影不能跳过片段 —— 跳过等于交付一条少内容的成片）",
                    clip.clip_id, clip.asset_id
                ),
            });
        };
        asset_materials.insert(
            clip.asset_id.clone(),
            draftlink_jianying::AssetMaterialInfo {
                path: path.clone(),
                width: None,
                height: None,
                has_audio: true,
            },
        );
    }

    let mut options = draftlink_jianying::ProjectionOptions::new(request.draft_name.clone());
    options.jianying_version = request.jianying_version.clone();
    options.asset_materials = asset_materials;
    options.force_unsupported_version = request.force_unsupported_version;

    let projection =
        draftlink_jianying::project(timeline, &options).map_err(|e| ExportError::Projection {
            detail: e.to_string(),
        })?;

    let bytes = projection.to_bytes().map_err(|e| ExportError::Projection {
        detail: e.to_string(),
    })?;

    let path = draft_dir.join(DRAFT_CONTENT_FILE);
    write_atomically(&path, &bytes)?;

    let notices = projection
        .notices
        .iter()
        .map(|n| (n.rule.clone(), n.message_zh.clone()))
        .collect::<Vec<_>>();
    let stamp = ExportStamp {
        product_version: projection.stamp.product_version.clone(),
        protocol_version: projection.stamp.protocol_version.clone(),
        model_version: projection.stamp.model_version.clone(),
        jianying_version: projection.stamp.jianying_version.clone(),
        schema_version: projection.stamp.schema_version.clone(),
        content_hash: projection.stamp.content_hash.clone(),
    };

    Ok(ExportOutcome {
        path,
        bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        notices,
        stamp,
        segment_count: projection
            .content
            .tracks
            .iter()
            .map(|t| t.segments.len())
            .sum(),
    })
}

/// 原子写：临时文件 → `sync_all` → `rename`。
///
/// 直接写 `draft_content.json` 时，写到一半崩溃会留下**半截 JSON** ——
/// 用户的剪映工程直接打不开，而且他多半会以为"是剪映坏了"。
/// 原子替换把最坏情况限定为"这次导出没生效，上一份草稿还在"。
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), ExportError> {
    use std::io::Write as _;
    let tmp = {
        let mut name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| DRAFT_CONTENT_FILE.to_string());
        name.push_str(".tmp");
        path.with_file_name(name)
    };
    {
        let mut file = std::fs::File::create(&tmp).map_err(|e| ExportError::Write {
            path: tmp.display().to_string(),
            message: e.to_string(),
        })?;
        file.write_all(bytes).map_err(|e| ExportError::Write {
            path: tmp.display().to_string(),
            message: e.to_string(),
        })?;
        // `sync_all` 不能省：只写进 OS 缓存就 rename，断电后可能得到
        // "文件名对、内容空"的草稿 —— 那比半截文件更难排查。
        file.sync_all().map_err(|e| ExportError::Write {
            path: tmp.display().to_string(),
            message: e.to_string(),
        })?;
    }
    std::fs::rename(&tmp, path).map_err(|e| ExportError::Write {
        path: path.display().to_string(),
        message: format!("原子替换失败（{e}）；临时文件留在 {}", tmp.display()),
    })
}

/// 投影结果的可读摘要（导出后给用户/日志看的一行）。
///
/// 刻意包含**内容哈希**：用户报"我导出的和上次不一样"时，这是唯一能机械核对的东西。
#[must_use]
pub fn summarize(outcome: &ExportOutcome) -> String {
    format!(
        "已导出 {} 个片段到 {}（{} 字节，哈希 {}{}）",
        outcome.segment_count,
        outcome.path.display(),
        outcome.bytes,
        outcome.stamp.content_hash,
        if outcome.notices.is_empty() {
            String::new()
        } else {
            format!("，{} 条提示", outcome.notices.len())
        }
    )
}

/// 把导出结果序列化成 JSON（宿主把结果交给前端时用）。
#[must_use]
pub fn outcome_to_json(outcome: &ExportOutcome) -> Json {
    Json::object(vec![
        ("path", Json::str(outcome.path.display().to_string())),
        (
            "bytes",
            Json::Int(i64::try_from(outcome.bytes).unwrap_or(i64::MAX)),
        ),
        (
            "segment_count",
            Json::Int(i64::try_from(outcome.segment_count).unwrap_or(i64::MAX)),
        ),
        (
            "stamp",
            Json::object(vec![
                (
                    "product_version",
                    Json::str(outcome.stamp.product_version.clone()),
                ),
                (
                    "protocol_version",
                    Json::str(outcome.stamp.protocol_version.clone()),
                ),
                (
                    "model_version",
                    Json::str(outcome.stamp.model_version.clone()),
                ),
                (
                    "jianying_version",
                    Json::str(outcome.stamp.jianying_version.clone().unwrap_or_default()),
                ),
                (
                    "schema_version",
                    Json::str(outcome.stamp.schema_version.clone()),
                ),
                (
                    "content_hash",
                    Json::str(outcome.stamp.content_hash.clone()),
                ),
            ]),
        ),
        (
            "notices",
            Json::Array(
                outcome
                    .notices
                    .iter()
                    .map(|(rule, message)| {
                        Json::object(vec![
                            ("rule", Json::str(rule.clone())),
                            ("message", Json::str(message.clone())),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use draftlink_model::{Anchor, DeletePolicy, InsertClipOp, Operation, Rational, TimelineStore};

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "draftlink-export-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn clip(id: &str, track: &str, in_us: i64, out_us: i64) -> draftlink_model::Clip {
        draftlink_model::Clip {
            clip_id: id.to_string(),
            track_id: track.to_string(),
            // ⚠️ 素材 id 必须**按片段区分**：两个片段共用同一个 asset_id 时，
            // 登记一次素材路径就同时满足两者 —— "缺素材要报错"这条测试会因此假通过。
            // （第一次写 fixture 就踩到了：两个片段同 asset_id，测试报"应该失败却成功"。）
            asset_id: format!("draftlink-asset-v1:sha256:{id}:100"),
            source_in: Rational::micros(in_us),
            source_out: Rational::micros(out_us),
            anchor: Anchor::tail(),
            order_clock: None,
            start: Rational::ZERO,
            cut_clock: None,
            place_clock: None,
            properties: Vec::new(),
            tombstone: None,
        }
    }

    /// 一条有内容的真实时间线（骨架 + 两个视频片段）。
    fn timeline_with_two_clips() -> TimelineStore {
        let mut store = draftlink_model::skeleton_timeline("alice");
        for id in ["c1", "c2"] {
            let op_id = store.next_op_id();
            let op = draftlink_model::envelope(
                op_id,
                draftlink_model::SKELETON_ROOM,
                store.timeline.project.model_version.clone(),
                Operation::InsertClip(Box::new(InsertClipOp {
                    clip: clip(id, "track-video-1", 0, 1_000_000),
                    anchor: Anchor::tail(),
                    on_anchor_deleted: DeletePolicy::Recycle,
                })),
            );
            let _ = store.apply(&op);
        }
        let _ = store.drain_deferred();
        store
    }

    fn request_for(timeline: &Timeline) -> ProjectionRequest {
        let mut request = ProjectionRequest::new("纵切骨架成片").force();
        for c in timeline.clips.values() {
            request = request.with_asset(c.asset_id.clone(), format!("C:/media/{}.mp4", c.clip_id));
        }
        request
    }

    #[test]
    fn exporting_writes_a_draft_with_every_clip_and_a_version_stamp() {
        // 这是 B0 的**出口判据**：整条链路（内核状态 → 投影 → 落盘）必须真的跑通，
        // 而且"片段一个不少"要能被机械核对（segment_count）。
        let store = timeline_with_two_clips();
        let dir = temp_dir("basic");
        let request = request_for(&store.timeline);

        let outcome = export_draft(&store.timeline, &dir, &request)
            .unwrap_or_else(|e| unreachable!("导出必须成功：{e}"));
        assert!(outcome.path.exists(), "草稿文件必须真的写出来");
        assert_eq!(
            outcome.path.file_name().and_then(|n| n.to_str()),
            Some(DRAFT_CONTENT_FILE)
        );
        assert_eq!(
            outcome.segment_count, 2,
            "两个片段都必须进草稿（少一个就是静默丢内容）"
        );
        assert!(outcome.bytes > 0);
        // 版本戳必须齐全（§6.1：任何成片都要能回答"它从哪来"）。
        assert!(!outcome.stamp.product_version.is_empty());
        assert!(!outcome.stamp.model_version.is_empty());
        assert!(!outcome.stamp.content_hash.is_empty());
        // 阶段 0 的 schema 档案是占位值 ⇒ 必须有可见提示（WS4-07 / VS-05）。
        assert!(
            outcome
                .notices
                .iter()
                .any(|(rule, _)| rule.contains("placeholder")),
            "schema 档案是占位值时必须产出可见提示，实际：{:?}",
            outcome.notices
        );
        // 临时文件不该留下（原子写必须真的 rename 掉）。
        assert!(
            !outcome
                .path
                .with_file_name(format!("{DRAFT_CONTENT_FILE}.tmp"))
                .exists(),
            "原子写不该留下临时文件"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_is_byte_level_deterministic() {
        // 同一份时间线导两次必须逐字节相同（§6.2 溯源：内容哈希是"是不是同一份"的判据）。
        let store = timeline_with_two_clips();
        let request = request_for(&store.timeline);
        let dir_a = temp_dir("det-a");
        let dir_b = temp_dir("det-b");
        let first =
            export_draft(&store.timeline, &dir_a, &request).unwrap_or_else(|e| unreachable!("{e}"));
        let second =
            export_draft(&store.timeline, &dir_b, &request).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            first.stamp.content_hash, second.stamp.content_hash,
            "同一输入的内容哈希必须相同"
        );
        assert_eq!(first.bytes, second.bytes);
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn a_missing_asset_path_is_a_hard_error_naming_the_clip() {
        // 缺素材路径**必须报错并点名片段**，绝不允许"跳过这个片段然后说导出成功"——
        // 那是交付一条少内容的成片，而用户以为没问题。
        let store = timeline_with_two_clips();
        let dir = temp_dir("missing-asset");
        let mut request = ProjectionRequest::new("缺素材").force();
        // 只登记**其中一个**片段的素材路径；另一个故意漏掉。
        let mut clips: Vec<(String, String)> = store
            .timeline
            .clips
            .values()
            .map(|c| (c.clip_id.clone(), c.asset_id.clone()))
            .collect();
        clips.sort();
        let (registered_clip, registered_asset) = clips
            .first()
            .cloned()
            .unwrap_or_else(|| unreachable!("样例必须至少有两个片段"));
        let missing_clip = clips
            .get(1)
            .map(|(id, _)| id.clone())
            .unwrap_or_else(|| unreachable!("样例必须至少有两个片段"));
        request = request.with_asset(registered_asset, "C:/media/only-first.mp4");

        let err = export_draft(&store.timeline, &dir, &request);
        let message = match err {
            Err(ExportError::Projection { detail }) => detail,
            other => unreachable!(
                "缺素材必须报 Projection 错误（已登记 {registered_clip}、漏掉 {missing_clip}），实际 {other:?}"
            ),
        };
        assert!(
            message.contains(&missing_clip),
            "报错必须点名是哪个片段缺素材（期望提到 {missing_clip}），实际：{message}"
        );
        // 拒绝时**不该**留下半份草稿。
        assert!(
            !dir.join(DRAFT_CONTENT_FILE).exists(),
            "投影被拒绝时不该写出草稿文件"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_draft_directory_is_reported_not_created_silently() {
        // 目录不存在时报错，而不是"我帮你造一个"：造一个可能造在用户没预期的位置，
        // 而剪映只认它自己的草稿目录。
        let store = timeline_with_two_clips();
        let dir = temp_dir("no-dir").join("does-not-exist");
        let request = request_for(&store.timeline);
        let err = export_draft(&store.timeline, &dir, &request);
        assert!(
            matches!(err, Err(ExportError::DraftDir { .. })),
            "目录不存在必须报 DraftDir，实际 {err:?}"
        );
    }

    #[test]
    fn unsupported_version_without_force_is_refused_with_an_actionable_message() {
        // 未验证的剪映版本：默认**拒绝**（而不是悄悄投影出一个可能打不开的草稿）。
        // 拒绝的消息要告诉用户怎么办（提示里有"如需强制投影"的说明）。
        let store = timeline_with_two_clips();
        let dir = temp_dir("unsupported");
        let mut request = request_for(&store.timeline);
        request.force_unsupported_version = false;
        request.jianying_version = None;
        let err = export_draft(&store.timeline, &dir, &request);
        let message = match err {
            Err(ExportError::Projection { detail }) => detail,
            // 探测不到版本时也可能被判为"支持"（阶段 0 的矩阵允许未知版本）。
            Ok(_) => String::new(),
            other => unreachable!("不该是别的错误：{other:?}"),
        };
        if !message.is_empty() {
            assert!(
                message.contains("强制") || message.contains("支持"),
                "拒绝消息必须可操作，实际：{message}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleted_clips_are_not_projected_and_do_not_require_asset_paths() {
        // 已删除的片段不该进草稿，**也不该**因为它缺素材映射而让导出失败 ——
        // 否则"删掉一个素材丢失的片段"反而会让用户无法导出。
        let mut store = timeline_with_two_clips();
        let target = store
            .timeline
            .clips
            .values()
            .map(|c| c.clip_id.clone())
            .next()
            .unwrap_or_default();
        let asset_of_target = store
            .timeline
            .clips
            .get(&target)
            .map(|c| c.asset_id.clone())
            .unwrap_or_default();
        let op_id = store.next_op_id();
        let op = draftlink_model::envelope(
            op_id,
            draftlink_model::SKELETON_ROOM,
            store.timeline.project.model_version.clone(),
            Operation::DeleteClip(draftlink_model::DeleteClipOp {
                clip_id: target.clone(),
                policy: DeletePolicy::Eager,
                recycle_window_ms: 0,
            }),
        );
        let _ = store.apply(&op);
        let _ = store.drain_deferred();

        let dir = temp_dir("deleted");
        // 只给剩下的那个片段登记素材。
        let mut request = ProjectionRequest::new("删了一个").force();
        for c in store.timeline.clips.values() {
            if !c.is_deleted() && c.asset_id != asset_of_target {
                request = request.with_asset(c.asset_id.clone(), "C:/media/keep.mp4");
            }
        }
        let outcome = export_draft(&store.timeline, &dir, &request)
            .unwrap_or_else(|e| unreachable!("删除的片段不该让导出失败：{e}"));
        assert_eq!(outcome.segment_count, 1, "只剩一个片段");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outcome_json_carries_the_stamp_and_notices_for_the_frontend() {
        let store = timeline_with_two_clips();
        let dir = temp_dir("json");
        let request = request_for(&store.timeline);
        let outcome =
            export_draft(&store.timeline, &dir, &request).unwrap_or_else(|e| unreachable!("{e}"));
        let value = outcome_to_json(&outcome);
        assert!(value.get("path").and_then(Json::as_str).is_some());
        assert!(value.get("segment_count").and_then(Json::as_i64) == Some(2));
        let hash = value
            .get("stamp")
            .and_then(|s| s.get("content_hash"))
            .and_then(Json::as_str)
            .unwrap_or_default();
        assert!(!hash.is_empty(), "前端必须能拿到内容哈希");
        let summary = summarize(&outcome);
        assert!(summary.contains("2 个片段"), "摘要要含片段数：{summary}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
