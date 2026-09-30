//! 代理生成**执行器** + 内容寻址缓存 + 重链索引（设计条目 **WS3-02 / WS3-06**，B2/IT8）。
//!
//! # 为什么它与 `proxy_plan` 分开
//!
//! `proxy_plan` 只**算计划**：纯函数、可 diff、可跨机器复用（它连本机路径都不进指纹）。
//! 本模块只**执行**：找 ffmpeg、跑它、把产物落到内容寻址的缓存路径、并记下"哪个素材用哪份代理"。
//!
//! 分开的理由不是洁癖：计划可以在**没有 ffmpeg 的机器**上评审与断言（判据不吃环境），
//! 而执行必须有工具。混在一起会让"计划对不对"的判据退化成"这台机器有没有 ffmpeg"。
//!
//! # 三条纪律
//!
//! 1. **缓存是内容寻址的**（WS3-01/02）：命中即跳过；重跑不产生第二份产物。
//!    落盘走"**先写 `.partial` 再改名**" —— 半截文件永远不会出现在缓存路径上，
//!    否则"文件存在"就不再等于"产物完整"，而缓存命中会把坏产物一路带下去。
//! 2. **降级必须可见**（§1.2）：没有 ffmpeg ⇒ [`MediaError::FfmpegUnavailable`]；
//!    ffmpeg 说成功却没产出 ⇒ [`MediaError::ProxyOutputMissing`]。**绝不静默跳过**。
//! 3. **重链索引确定性**：按 `asset_id` 排序、原子写、可往返 —— 它是"哪个素材用哪份代理"
//!    的唯一记录；没有它，"代理生成了"与"播放器用得上"是两件事。
//!
//! # 本模块**不**做的事（写清楚，避免看起来已经具备）
//!
//! - 不做**素材变更重链**（源文件换了 ⇒ 旧代理失效）：阶段 0 的 `asset_id` 是内容哈希，
//!   源文件变了就是另一份素材，因此重链在 B2 是"按 id 查表"，不是"跟踪文件变化"；
//! - 不做**并发去重**（同一缓存根上多个进程同时转同一个 job）：当前假设单写者。
//!   真要并发，正确做法是加锁 + 复用 `.partial` 的原子改名，而不是让两边各写一份。

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::MediaError;
use crate::proxy_plan::{ProxyJob, ProxyPlan};

/// 指定 ffmpeg 可执行文件的环境变量（与 `DRAFTLINK_FFPROBE` 同一个模式）。
pub const FFMPEG_ENV: &str = "DRAFTLINK_FFMPEG";

/// 默认的 ffmpeg 可执行文件名（交给 PATH 解析）。
pub const DEFAULT_FFMPEG: &str = "ffmpeg";

/// 重链索引的文件名（放在**代理缓存根**下）。
pub const PROXY_INDEX_FILE: &str = "proxy_index.json";

/// 转码中间件的后缀：**半截文件不许出现在缓存路径上**。
const PARTIAL_SUFFIX: &str = ".partial";

/// 决定用哪个 ffmpeg：`DRAFTLINK_FFMPEG` 优先，否则 PATH 里的 `ffmpeg`。
#[must_use]
pub fn ffmpeg_binary() -> OsString {
    match std::env::var_os(FFMPEG_ENV) {
        Some(value) if !value.is_empty() => value,
        _ => OsString::from(DEFAULT_FFMPEG),
    }
}

/// 一份**已经落盘的**代理产物。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyArtifact {
    /// 素材 id（内容寻址身份）。
    pub asset_id: String,
    /// 相对**代理缓存根**的产物路径（跨机器可移植，因此不存绝对路径）。
    pub relative_path: String,
    /// 生成它的任务指纹（计划侧的内容寻址键）。
    pub fingerprint: String,
    /// 产物字节数（>0；0 一律按失败处理）。
    pub bytes: u64,
    /// 是否**命中缓存**（`true` = 这次没有真的调 ffmpeg）。
    pub from_cache: bool,
}

/// 重链索引里的一条：素材 → 代理。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyIndexEntry {
    /// 相对代理缓存根的产物路径。
    pub relative_path: String,
    /// 任务指纹。
    pub fingerprint: String,
    /// 产物字节数。
    pub bytes: u64,
}

/// **重链索引**：`asset_id → 代理产物`。按 `asset_id` 排序（`BTreeMap`），因此序列化是确定的。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyIndex {
    entries: BTreeMap<String, ProxyIndexEntry>,
}

impl ProxyIndex {
    /// 空索引。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 查一个素材的代理。
    #[must_use]
    pub fn get(&self, asset_id: &str) -> Option<&ProxyIndexEntry> {
        self.entries.get(asset_id)
    }

    /// 素材数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 全部条目（按 `asset_id` 升序）。
    pub fn iter(&self) -> impl Iterator<Item = (&String, &ProxyIndexEntry)> {
        self.entries.iter()
    }

    /// 记下一条产物（重复写入同一个 `asset_id` 是**覆盖**：代理是它的当前版本）。
    pub fn insert_artifact(&mut self, artifact: &ProxyArtifact) {
        self.entries.insert(
            artifact.asset_id.clone(),
            ProxyIndexEntry {
                relative_path: artifact.relative_path.clone(),
                fingerprint: artifact.fingerprint.clone(),
                bytes: artifact.bytes,
            },
        );
    }

    /// 序列化成确定性的 JSON 文本（缩进固定、键有序 ⇒ 同样的索引必然同样的字节）。
    ///
    /// # Errors
    /// [`MediaError::Serialization`]：序列化失败（理论上不会发生）。
    pub fn to_text(&self) -> Result<String, MediaError> {
        let mut text =
            serde_json::to_string_pretty(self).map_err(|err| MediaError::Serialization {
                detail: format!("重链索引序列化失败：{err}"),
            })?;
        text.push('\n');
        Ok(text)
    }

    /// 从 JSON 文本读回。
    ///
    /// # Errors
    /// [`MediaError::Serialization`]：文本不是合法索引 —— **不猜测、不返回空索引**
    /// （那会让"索引坏了"伪装成"还没有代理"）。
    pub fn from_text(text: &str) -> Result<Self, MediaError> {
        serde_json::from_str(text).map_err(|err| MediaError::Serialization {
            detail: format!("重链索引解析失败：{err}"),
        })
    }
}

/// 一次 `run_plan` 的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyRunOutcome {
    /// 逐素材的产物（按 `asset_id` 升序）。
    pub artifacts: Vec<ProxyArtifact>,
    /// 更新后的重链索引。
    pub index: ProxyIndex,
    /// 命中缓存的数量。
    pub reused: usize,
    /// 真的跑了 ffmpeg 的数量。
    pub generated: usize,
}

/// 代理执行器：绑定一个**代理缓存根**与一个 ffmpeg 可执行文件。
#[derive(Clone, Debug)]
pub struct ProxyRunner {
    cache_root: PathBuf,
    ffmpeg: PathBuf,
}

impl ProxyRunner {
    /// 用默认 ffmpeg（`DRAFTLINK_FFMPEG` → PATH）。
    #[must_use]
    pub fn new(cache_root: impl Into<PathBuf>) -> Self {
        Self::with_ffmpeg(cache_root, PathBuf::from(ffmpeg_binary()))
    }

    /// 指定 ffmpeg 可执行文件（判据用它注入一个不存在的路径来验"降级可见"）。
    #[must_use]
    pub fn with_ffmpeg(cache_root: impl Into<PathBuf>, ffmpeg: impl Into<PathBuf>) -> Self {
        Self {
            cache_root: cache_root.into(),
            ffmpeg: ffmpeg.into(),
        }
    }

    /// 代理缓存根。
    #[must_use]
    pub fn cache_root(&self) -> &Path {
        &self.cache_root
    }

    /// 实际使用的 ffmpeg 可执行文件。
    #[must_use]
    pub fn ffmpeg(&self) -> &Path {
        &self.ffmpeg
    }

    /// 某个任务的产物路径。
    #[must_use]
    pub fn output_path(&self, job: &ProxyJob) -> PathBuf {
        self.cache_root.join(&job.output_relative_path)
    }

    /// 跑一个任务：命中缓存就**不调 ffmpeg**，否则转码后原子改名落进缓存。
    ///
    /// # Errors
    /// - [`MediaError::FfmpegUnavailable`]：找不到 ffmpeg（或没有执行权限）——
    ///   **可安全上报给用户**，但绝不能当成"没有代理也能用"；
    /// - [`MediaError::FfmpegFailed`]：ffmpeg 非零退出（stderr 截断带回）；
    /// - [`MediaError::ProxyOutputMissing`]：ffmpeg 说成功却没产出可用文件；
    /// - [`MediaError::Io`]：建目录/改名失败。
    pub fn run(&self, job: &ProxyJob, input: &Path) -> Result<ProxyArtifact, MediaError> {
        let output = self.output_path(job);
        // ① 缓存命中：**产物已在最终路径上**就意味着它是完整的（半截文件只会出现在 `.partial`）。
        if let Some(bytes) = complete_file_len(&output) {
            return Ok(ProxyArtifact {
                asset_id: job.asset_id.clone(),
                relative_path: job.output_relative_path.clone(),
                fingerprint: job.fingerprint.clone(),
                bytes,
                from_cache: true,
            });
        }
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent).map_err(|source| MediaError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }

        let partial = partial_path(&output);
        let _ = std::fs::remove_file(&partial);
        let argv = job.ffmpeg_argv(&self.ffmpeg, input, &partial);
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| MediaError::FfmpegUnavailable {
                hint: "任务没有给出任何 ffmpeg 参数".to_string(),
                env: FFMPEG_ENV,
            })?;
        let result = Command::new(program).args(args).output();
        match result {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let _ = std::fs::remove_file(&partial);
                return Err(MediaError::FfmpegFailed {
                    code: out.status.code().unwrap_or(-1),
                    stderr: truncate(&String::from_utf8_lossy(&out.stderr)),
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(MediaError::FfmpegUnavailable {
                    hint: format!(
                        "PATH 与 {FFMPEG_ENV} 里都没有找到 `{}`",
                        self.ffmpeg.display()
                    ),
                    env: FFMPEG_ENV,
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(MediaError::FfmpegUnavailable {
                    hint: format!("`{}` 存在但没有执行权限", self.ffmpeg.display()),
                    env: FFMPEG_ENV,
                });
            }
            Err(source) => {
                return Err(MediaError::Io {
                    path: self.ffmpeg.clone(),
                    source,
                });
            }
        }

        let bytes = complete_file_len(&partial).ok_or_else(|| MediaError::ProxyOutputMissing {
            path: partial.clone(),
        })?;
        // ② 原子改名：只有完整文件才会出现在缓存路径上。
        std::fs::rename(&partial, &output).map_err(|source| MediaError::Io {
            path: output.clone(),
            source,
        })?;
        Ok(ProxyArtifact {
            asset_id: job.asset_id.clone(),
            relative_path: job.output_relative_path.clone(),
            fingerprint: job.fingerprint.clone(),
            bytes,
            from_cache: false,
        })
    }

    /// 跑一整份计划。`inputs` 是 `asset_id → 本地素材路径`（计划里不含本机路径，见 WS3-02）。
    ///
    /// 返回的索引**包含本次全部产物**：调用方把它落盘（[`Self::save_index`]）之后，
    /// "哪个素材用哪份代理"才有唯一记录。
    ///
    /// # Errors
    /// - [`MediaError::ProxyInputMissing`]：计划里的素材没有本地路径；
    /// - 其余同 [`Self::run`]。
    pub fn run_plan(
        &self,
        plan: &ProxyPlan,
        inputs: &BTreeMap<String, PathBuf>,
    ) -> Result<ProxyRunOutcome, MediaError> {
        let mut artifacts = Vec::with_capacity(plan.jobs.len());
        let mut index = ProxyIndex::new();
        let mut reused = 0usize;
        let mut generated = 0usize;
        for job in &plan.jobs {
            let input = inputs
                .get(&job.asset_id)
                .ok_or_else(|| MediaError::ProxyInputMissing {
                    asset_id: job.asset_id.clone(),
                })?;
            let artifact = self.run(job, input)?;
            if artifact.from_cache {
                reused = reused.saturating_add(1);
            } else {
                generated = generated.saturating_add(1);
            }
            index.insert_artifact(&artifact);
            artifacts.push(artifact);
        }
        Ok(ProxyRunOutcome {
            artifacts,
            index,
            reused,
            generated,
        })
    }

    /// 读重链索引；文件不存在返回**空索引**（"还没有代理"是正常状态，不是错误）。
    ///
    /// # Errors
    /// [`MediaError::Serialization`]：文件存在但不是合法索引；[`MediaError::Io`]：读失败。
    pub fn load_index(&self) -> Result<ProxyIndex, MediaError> {
        let path = self.cache_root.join(PROXY_INDEX_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => ProxyIndex::from_text(&text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(ProxyIndex::new()),
            Err(source) => Err(MediaError::Io { path, source }),
        }
    }

    /// 原子写重链索引（先写 `.partial` 再改名：读者永远看不到半截索引）。
    ///
    /// # Errors
    /// [`MediaError::Serialization`] / [`MediaError::Io`]。
    pub fn save_index(&self, index: &ProxyIndex) -> Result<(), MediaError> {
        let text = index.to_text()?;
        std::fs::create_dir_all(&self.cache_root).map_err(|source| MediaError::Io {
            path: self.cache_root.clone(),
            source,
        })?;
        let path = self.cache_root.join(PROXY_INDEX_FILE);
        let partial = partial_path(&path);
        std::fs::write(&partial, text).map_err(|source| MediaError::Io {
            path: partial.clone(),
            source,
        })?;
        std::fs::rename(&partial, &path).map_err(|source| MediaError::Io { path, source })
    }
}

/// 文件**完整**时的字节数：不存在、不是文件、或长度为 0 都返回 `None`。
///
/// 长度为 0 不算完整：一份 0 字节的"代理"只会让下游拿到坏产物，而"文件存在"会让缓存
/// 一直命中它 —— 那正是 [`MediaError::ProxyOutputMissing`] 想拦住的那类静默错误。
fn complete_file_len(path: &Path) -> Option<u64> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    Some(meta.len())
}

/// 中间件路径（与最终路径同目录，因此改名是同一文件系统内的原子操作）。
///
/// **后缀插在最后那个扩展名之前**（`proxy.mp4` → `proxy.partial.mp4`），不追加到末尾：
/// ffmpeg 靠扩展名推断输出格式，`proxy.mp4.partial` 会让它报
/// "Unable to find a suitable output format" —— 那样中间件的名字就改变了转码的行为。
fn partial_path(output: &Path) -> PathBuf {
    let stem = output
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "proxy".to_string());
    match output.extension() {
        Some(ext) => {
            let mut name = stem;
            name.push_str(PARTIAL_SUFFIX);
            name.push('.');
            name.push_str(&ext.to_string_lossy());
            output.with_file_name(name)
        }
        None => {
            let mut name = stem;
            name.push_str(PARTIAL_SUFFIX);
            output.with_file_name(name)
        }
    }
}

/// 截断 stderr（与 `probe.rs` 同一个上限：取证要能读，日志不能炸）。
fn truncate(text: &str) -> String {
    const LIMIT: usize = 2000;
    let trimmed = text.trim();
    if trimmed.len() <= LIMIT {
        return trimmed.to_string();
    }
    let mut cut = LIMIT;
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut = cut.saturating_sub(1);
    }
    format!(
        "{}…（已截断 {} 字节）",
        &trimmed[..cut],
        trimmed.len() - cut
    )
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::probe::probe;
    use crate::proxy_plan::{plan_proxy, AssetVideoSpec, ProjectVideoSpec, ProxyDecision};

    /// 一个由测试自己**现场生成**的极小素材（不依赖网络、不依赖预置文件）。
    ///
    /// 返回 `None` 表示这台机器没有可用的 ffmpeg —— 调用方必须**显式**报告"因缺工具未跑"，
    /// 而不是静默通过（G-10 / G-73 同一条纪律）。
    fn make_asset(ffmpeg: &Path, dir: &Path) -> Option<PathBuf> {
        let out = dir.join("asset-320x240-30fps.mp4");
        let status = Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x240:rate=30:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-colorspace",
                "bt709",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&out)
            .output()
            .ok()?;
        if !status.status.success() {
            println!(
                "SKIP：现场生成测试素材失败（ffmpeg 退出码 {:?}）：{}",
                status.status.code(),
                String::from_utf8_lossy(&status.stderr)
            );
            return None;
        }
        Some(out)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "draftlink-media-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// 一个与素材规格一致的工程设置（用 ffprobe 的读数构造 ⇒ 不会因为色彩空间标签差异而误判）。
    fn project_spec_of(asset: &Path) -> Option<ProjectVideoSpec> {
        let probed = probe(asset).ok()?;
        let video = probed.video.as_ref()?;
        let frame_rate = video.frame_rate?;
        let width = video.width?;
        let height = video.height?;
        let color_space = probed.effective_color_space().unwrap_or("bt709");
        ProjectVideoSpec::new(frame_rate, width, height, color_space).ok()
    }

    /// **主判据**：一个任务被真的跑进内容寻址缓存，重跑**命中缓存**且不产生第二份产物。
    #[test]
    fn a_proxy_job_is_written_into_a_content_addressed_cache_and_then_reused() {
        let dir = temp_dir("proxy-run");
        let ffmpeg = PathBuf::from(ffmpeg_binary());
        let Some(asset) = make_asset(&ffmpeg, &dir) else {
            println!(
                "SKIP：本机没有可用的 ffmpeg（{} / PATH）—— 代理执行器的真转码判据本次**未执行**。\
                 这不是通过，只是一条可见的缺跑记录。",
                FFMPEG_ENV
            );
            return;
        };
        let Some(spec) = project_spec_of(&asset) else {
            println!("SKIP：ffprobe 不可用，无法构造与素材一致的工程设置");
            return;
        };
        let cache = dir.join("cache");
        let runner = ProxyRunner::new(&cache);
        let assets = [AssetVideoSpec::from_probe(
            "asset-1",
            &probe(&asset).unwrap(),
        )];
        let decision = plan_proxy(&spec, &assets, &Default::default()).unwrap();
        let ProxyDecision::Planned(plan) = decision else {
            panic!(
                "素材与工程设置一致时必须给出计划，实际 {:?}",
                decision.mismatches()
            );
        };
        assert_eq!(plan.jobs.len(), 1);
        let job = &plan.jobs[0];

        let first = runner.run(job, &asset).unwrap();
        assert!(!first.from_cache, "第一次必须真的转码");
        assert!(first.bytes > 0, "产物不许是 0 字节");
        assert!(cache.join(&first.relative_path).is_file());

        let second = runner.run(job, &asset).unwrap();
        assert!(second.from_cache, "第二次必须命中缓存（内容寻址）");
        assert_eq!(second.bytes, first.bytes, "命中缓存时字节数必须一致");
        assert_eq!(second.fingerprint, first.fingerprint);

        // 缓存根下**只有一份产物**（不许每次转码都留一份）。
        let produced: Vec<PathBuf> = walk_files(&cache)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "mp4"))
            .collect();
        assert_eq!(produced.len(), 1, "重跑不得产生第二份产物：{produced:?}");
        // 半截文件不许留在缓存里。
        assert!(
            walk_files(&cache)
                .iter()
                .all(|p| !p.to_string_lossy().ends_with(PARTIAL_SUFFIX)),
            "缓存里不许留下 .partial 中间件"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **降级必须可见**：ffmpeg 不在 ⇒ 显式错误（并且点名环境变量），不是"静默没有代理"。
    #[test]
    fn a_missing_ffmpeg_is_an_explicit_error_not_a_silent_skip() {
        let dir = temp_dir("proxy-missing-ffmpeg");
        let runner = ProxyRunner::with_ffmpeg(dir.join("cache"), dir.join("definitely-not-ffmpeg"));
        let job = ProxyJob {
            asset_id: "asset-x".to_string(),
            output_relative_path: "proxy/asset-x/proxy.mp4".to_string(),
            scale_filter: "null".to_string(),
            ffmpeg_options: vec![
                "-hide_banner".to_string(),
                "-nostdin".to_string(),
                "-y".to_string(),
            ],
            fingerprint: "deadbeef".to_string(),
        };
        let err = runner
            .run(&job, &dir.join("no-such-input.mp4"))
            .expect_err("缺 ffmpeg 必须显式失败");
        assert!(
            matches!(err, MediaError::FfmpegUnavailable { .. }),
            "{err:?}"
        );
        let text = err.to_string();
        assert!(text.contains(FFMPEG_ENV), "错误里必须点名环境变量：{text}");
        assert!(text.contains("未找到可用的 ffmpeg"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 重链索引：往返相等 + 字节确定性（同样的索引 ⇒ 同样的文本）。
    #[test]
    fn the_relink_index_round_trips_and_is_byte_deterministic() {
        let artifact = |id: &str, path: &str, bytes: u64| ProxyArtifact {
            asset_id: id.to_string(),
            relative_path: path.to_string(),
            fingerprint: format!("fp-{id}"),
            bytes,
            from_cache: false,
        };
        let mut index = ProxyIndex::new();
        // 刻意乱序插入：序列化必须与插入顺序无关。
        index.insert_artifact(&artifact("b", "proxy/b/proxy.mp4", 20));
        index.insert_artifact(&artifact("a", "proxy/a/proxy.mp4", 10));
        assert_eq!(index.len(), 2);
        assert_eq!(
            index.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"],
            "索引必须按 asset_id 升序"
        );

        let text = index.to_text().unwrap();
        let back = ProxyIndex::from_text(&text).unwrap();
        assert_eq!(back, index, "往返必须相等");
        assert_eq!(back.to_text().unwrap(), text, "序列化必须字节确定");

        let mut other = ProxyIndex::new();
        other.insert_artifact(&artifact("a", "proxy/a/proxy.mp4", 10));
        other.insert_artifact(&artifact("b", "proxy/b/proxy.mp4", 20));
        assert_eq!(other.to_text().unwrap(), text, "插入顺序不得影响字节");
        assert!(
            text.ends_with('\n'),
            "文本文件以换行结尾（与仓库其他落盘格式一致）"
        );
    }

    /// 坏索引**不许**被当成空索引（那会让"索引坏了"伪装成"还没有代理"）。
    #[test]
    fn a_corrupt_index_is_reported_not_treated_as_empty() {
        let err = ProxyIndex::from_text("{ not json").expect_err("坏索引必须报错");
        assert!(matches!(err, MediaError::Serialization { .. }), "{err:?}");
        assert!(err.to_string().contains("重链索引解析失败"), "{err}");
    }

    /// 端到端：计划 → 执行 → 落索引 → 产物真的符合工程规格（相位 / 分辨率 / 帧率）。
    #[test]
    fn a_full_plan_runs_end_to_end_and_the_proxy_matches_the_project_spec() {
        let dir = temp_dir("proxy-e2e");
        let ffmpeg = PathBuf::from(ffmpeg_binary());
        let Some(asset) = make_asset(&ffmpeg, &dir) else {
            println!(
                "SKIP：本机没有可用的 ffmpeg —— 端到端代理判据本次**未执行**（可见的缺跑记录）"
            );
            return;
        };
        let Ok(probed) = probe(&asset) else {
            println!("SKIP：ffprobe 不可用 —— 端到端代理判据本次**未执行**");
            return;
        };
        let Some(spec) = project_spec_of(&asset) else {
            println!("SKIP：无法从探测结果构造工程设置");
            return;
        };
        let assets = [AssetVideoSpec::from_probe("asset-e2e", &probed)];
        let ProxyDecision::Planned(plan) = plan_proxy(&spec, &assets, &Default::default()).unwrap()
        else {
            panic!("一致素材必须给出计划");
        };

        let cache = dir.join("cache");
        let runner = ProxyRunner::new(&cache);
        let mut inputs = BTreeMap::new();
        inputs.insert("asset-e2e".to_string(), asset.clone());
        let outcome = runner.run_plan(&plan, &inputs).unwrap();
        assert_eq!(outcome.artifacts.len(), 1);
        assert_eq!(outcome.generated, 1);
        assert_eq!(outcome.reused, 0);
        assert_eq!(outcome.index.len(), 1);

        runner.save_index(&outcome.index).unwrap();
        let loaded = runner.load_index().unwrap();
        assert_eq!(loaded, outcome.index, "索引必须能从盘上读回同一份");
        assert!(cache.join(PROXY_INDEX_FILE).is_file());

        // **产物真的可用**：用 ffprobe 读它，分辨率/帧率必须等于工程规格 ——
        // "文件存在"不等于"这份代理解释得对"。
        let artifact = &outcome.artifacts[0];
        let proxy = cache.join(&artifact.relative_path);
        let probed_proxy = probe(&proxy).expect("代理必须能被 ffprobe 读出规格");
        let video = probed_proxy.video.as_ref().expect("代理必须有视频流");
        assert_eq!(video.width, Some(spec.width), "代理分辨率必须等于工程设置");
        assert_eq!(video.height, Some(spec.height));
        assert_eq!(
            video.frame_rate,
            Some(spec.frame_rate),
            "代理帧率必须等于工程设置"
        );

        // 重跑整份计划：全部命中缓存（内容寻址的判据）。
        let again = runner.run_plan(&plan, &inputs).unwrap();
        assert_eq!(again.generated, 0, "重跑不得再转码");
        assert_eq!(again.reused, 1);
        assert_eq!(again.index, outcome.index);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn walk_files(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(current) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push(path);
                }
            }
        }
        out.sort();
        out
    }

    /// **L2 属性**：任意一组产物，索引往返都是恒等，且字节与插入顺序无关。
    ///
    /// 这条性质守的是"重链索引是可移植的确定性格式"：它与 ffmpeg 无关，因此**任何机器上都在跑**
    /// （真转码判据在缺 ffmpeg 的机器上只能记录缺跑，而这条不会）。
    mod index_properties {
        use super::{ProxyArtifact, ProxyIndex};
        use proptest::prelude::*;

        fn artifacts() -> impl Strategy<Value = Vec<(String, String, u64)>> {
            proptest::collection::vec(
                (
                    "[a-z0-9-]{1,12}".prop_map(String::from),
                    "[a-z0-9/._-]{1,24}".prop_map(String::from),
                    1u64..9_999,
                ),
                0..12,
            )
        }

        proptest! {
            #[test]
            fn an_index_round_trips_for_any_set_of_artifacts(items in artifacts()) {
                let mut forward = ProxyIndex::new();
                for (asset_id, path, bytes) in &items {
                    forward.insert_artifact(&artifact_of(asset_id, path, *bytes));
                }
                let text = forward.to_text().unwrap();
                let back = ProxyIndex::from_text(&text).unwrap();
                prop_assert_eq!(back.clone(), forward.clone(), "往返必须恒等");
                prop_assert_eq!(back.to_text().unwrap(), text.clone(), "序列化必须字节确定");

                // 条目数 = **去重后**的 asset_id 数（同一个 id 再写一次是覆盖，不是新增）。
                let unique: std::collections::BTreeMap<&String, u64> =
                    items.iter().map(|(id, _, bytes)| (id, *bytes)).collect();
                prop_assert_eq!(forward.len(), unique.len());
                prop_assert_eq!(
                    text.lines().filter(|l| l.contains("\"relative_path\"")).count(),
                    unique.len()
                );

                // **顺序无关**这条性质只在"键不重复"时成立（键是 LWW：同一个 id 再写一次是覆盖）。
                // 因此这里先把输入按最后一次写入折叠成一份**唯一的**条目集合，
                // 再分别按升序与降序插入 —— 两者必须字节相同。
                let mut ascending = ProxyIndex::new();
                for (asset_id, bytes) in &unique {
                    ascending.insert_artifact(&artifact_of(asset_id, "proxy/x.mp4", *bytes));
                }
                let mut descending = ProxyIndex::new();
                for (asset_id, bytes) in unique.iter().rev() {
                    descending.insert_artifact(&artifact_of(asset_id, "proxy/x.mp4", *bytes));
                }
                prop_assert_eq!(
                    ascending.to_text().unwrap(),
                    descending.to_text().unwrap(),
                    "键唯一时插入顺序不得影响字节"
                );
            }
        }

        fn artifact_of(asset_id: &str, path: &str, bytes: u64) -> ProxyArtifact {
            ProxyArtifact {
                asset_id: asset_id.to_string(),
                relative_path: path.to_string(),
                fingerprint: format!("fp-{asset_id}"),
                bytes,
                from_cache: false,
            }
        }
    }
}
