//! **服务端持久化**：权威 op 流落盘 + 重启后按审计重放。
//!
//! # 为什么服务端持久化是 §5.3 取证链路的**必需**一环
//!
//! 手册 §5.3 的链路是「现场导出取证包 → 支持人员**本地回放复现** → 定位 → 转成用例」。
//! 如果只有客户端记了 op，服务端重启就丢失权威审计，那么：
//!
//! - 客户端的取证包只能复现**客户端看到的东西**，复现不了**服务端裁决过的顺序**；
//! - 而"服务端裁决的顺序"恰恰是判定"谁的操作被 LWW 丢掉了"的唯一依据。
//!
//! 所以持久化的对象不是"最终时间线状态"，而是**权威 op 流本身**。这与客户端侧
//! 工程文件的取舍完全一致（见 `apps/desktop/src-tauri/src/project_file.rs`）：
//! **op 流是唯一真相源，状态是它的函数**。
//!
//! # 三条纪律
//!
//! 1. **落盘格式与客户端共用**（[`draftlink_sync::op_json`]）：服务端写的客户端必须
//!    读得出，否则"把服务端审计拿到本地回放"这件事就不成立；
//! 2. **写入即追加、不重写整个文件**：追加是 O(1) 且天然保留了历史顺序；
//!    重写会在"写到一半崩溃"时丢掉整段历史；
//! 3. **读不到就报错，不静默降级为空**：把"文件读不出来"当成"房间是空的"，
//!    等于用一次 I/O 故障抹掉整段权威历史。

use std::path::{Path, PathBuf};

use draftlink_model::{Op, Project};
use draftlink_sync::op_json;
use draftlink_sync::{
    Backend, ClientRoom, JoinRoomRequest, JoinRoomResponse, PresenceUpdateRequest,
    PresenceUpdateResponse, PullOpsRequest, PullOpsResponse, PushOpsRequest, PushOpsResponse,
    SyncError, SyncResult,
};

use crate::error::{ServerError, ServerResult};

/// 审计流文件名。
pub const OPS_FILE: &str = "ops.ndjson";

/// 房间元数据文件名。
pub const META_FILE: &str = "room.json";

/// 存储抽象：**服务端只需要"按序追加"与"按序读回"两种能力**。
///
/// 刻意不做 `update` / `delete`：审计流是 append-only 的。
/// 提供更新能力只会诱使某处去"修正"一条历史记录 —— 而那会让审计失去作为证据的价值。
pub trait Storage {
    /// 读回全部 op（按写入顺序）。
    fn load_ops(&self) -> ServerResult<Vec<Op>>;

    /// 追加 op（必须保持顺序）。
    fn append_ops(&self, ops: &[Op]) -> ServerResult<usize>;

    /// 已落盘的 op 数（诊断与"重启后是否一致"的判据）。
    fn op_count(&self) -> ServerResult<usize>;

    /// 人类可读的位置描述（日志与报错用）。
    fn describe(&self) -> String;

    /// 读房间元数据（房间 id + 工程设置）。默认**没有**元数据。
    ///
    /// 为什么放在 trait 里而不是留在 `FileStorage` 上：`PersistentRoom` 需要它来
    /// 还原房间身份，而它要能对任意后端工作。默认返回 `None` 让"内存后端没有
    /// 元数据概念"这件事有正确的表达（而不是逼内存实现写一个假方法）。
    fn load_meta(&self) -> ServerResult<Option<(String, Project)>> {
        Ok(None)
    }

    /// 写房间元数据。默认什么都不做（见上）。
    fn save_meta(&self, _room_id: &str, _project: &Project) -> ServerResult<()> {
        Ok(())
    }

    /// 已持久化的字节数（诊断用；内存后端返回 0）。
    fn bytes_on_disk(&self) -> ServerResult<u64> {
        Ok(0)
    }
}

/// 文件存储：一个目录，里面是 `ops.ndjson` 与 `room.json`。
#[derive(Clone, Debug)]
pub struct FileStorage {
    dir: PathBuf,
}

impl FileStorage {
    /// 在 `dir` 下建立（或打开）文件存储。
    ///
    /// 目录不存在时创建；已存在则原样使用（这就是"重启后加载"的入口）。
    pub fn open(dir: impl AsRef<Path>) -> ServerResult<Self> {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir).map_err(|e| ServerError::Audit {
            message: format!("无法创建存储目录 {}：{e}", dir.display()),
        })?;
        Ok(Self { dir })
    }

    /// 存储目录。
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 审计流文件路径。
    #[must_use]
    pub fn ops_path(&self) -> PathBuf {
        self.dir.join(OPS_FILE)
    }

    /// 元数据文件路径。
    #[must_use]
    pub fn meta_path(&self) -> PathBuf {
        self.dir.join(META_FILE)
    }

    /// 写房间元数据（[`Storage::save_meta`] 的具体实现）。
    fn save_meta_impl(&self, room_id: &str, project: &Project) -> ServerResult<()> {
        let value = draftlink_sync::json::Json::object(vec![
            (
                "schema_version",
                draftlink_sync::json::Json::Int(i64::from(META_SCHEMA_VERSION)),
            ),
            ("room_id", draftlink_sync::json::Json::str(room_id)),
            (
                "project_id",
                draftlink_sync::json::Json::str(project.project_id.clone()),
            ),
            (
                "name",
                draftlink_sync::json::Json::str(project.name.clone()),
            ),
            (
                "model_version",
                draftlink_sync::json::Json::str(project.model_version.clone()),
            ),
            ("frame_rate", op_json::rational_json(project.frame_rate)),
            (
                "resolution_width",
                draftlink_sync::json::Json::Int(i64::from(project.resolution_width)),
            ),
            (
                "resolution_height",
                draftlink_sync::json::Json::Int(i64::from(project.resolution_height)),
            ),
            (
                "color_space",
                draftlink_sync::json::Json::str(project.color_space.clone()),
            ),
        ]);
        let text = draftlink_sync::json::to_string_pretty(&value);
        let tmp = self.dir.join("room.json.tmp");
        std::fs::write(&tmp, text.as_bytes()).map_err(|e| ServerError::Audit {
            message: format!("写元数据临时文件失败（{}）：{e}", tmp.display()),
        })?;
        std::fs::rename(&tmp, self.meta_path()).map_err(|e| ServerError::Audit {
            message: format!("元数据原子替换失败（{e}）；临时文件留在 {}", tmp.display()),
        })
    }

    /// 读房间元数据。文件不存在返回 `None`（首次启动）。
    fn load_meta_impl(&self) -> ServerResult<Option<(String, Project)>> {
        let path = self.meta_path();
        if !path.exists() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&path).map_err(|e| ServerError::Audit {
            message: format!("读元数据失败（{}）：{e}", path.display()),
        })?;
        let value = draftlink_sync::json::parse(&text).map_err(|e| ServerError::Audit {
            message: format!("元数据不是合法 JSON：{e}"),
        })?;
        let get_str = |key: &str| -> ServerResult<String> {
            value
                .get(key)
                .and_then(draftlink_sync::json::Json::as_str)
                .map(str::to_string)
                .ok_or_else(|| ServerError::Audit {
                    message: format!("元数据缺少字符串字段 `{key}`"),
                })
        };
        let get_u32 = |key: &str| -> ServerResult<u32> {
            value
                .get(key)
                .and_then(draftlink_sync::json::Json::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| ServerError::Audit {
                    message: format!("元数据缺少非负整数字段 `{key}`"),
                })
        };
        let room_id = get_str("room_id")?;
        let frame_rate_json = value.get("frame_rate").ok_or_else(|| ServerError::Audit {
            message: "元数据缺少 frame_rate".to_string(),
        })?;
        let num = frame_rate_json
            .get("num")
            .and_then(draftlink_sync::json::Json::as_i64)
            .ok_or_else(|| ServerError::Audit {
                message: "元数据 frame_rate.num 必须是整数".to_string(),
            })?;
        let den = frame_rate_json
            .get("den")
            .and_then(draftlink_sync::json::Json::as_i64)
            .ok_or_else(|| ServerError::Audit {
                message: "元数据 frame_rate.den 必须是整数".to_string(),
            })?;
        let frame_rate =
            draftlink_model::Rational::new(num, den).ok_or_else(|| ServerError::Audit {
                message: format!("元数据 frame_rate 分母必须为正（{num}/{den}）"),
            })?;
        let project = Project {
            project_id: get_str("project_id")?,
            name: get_str("name")?,
            model_version: get_str("model_version")?,
            frame_rate,
            resolution_width: get_u32("resolution_width")?,
            resolution_height: get_u32("resolution_height")?,
            color_space: get_str("color_space")?,
        };
        Ok(Some((room_id, project)))
    }
}

/// 元数据格式版本。**不兼容改动必须提升它**。
pub const META_SCHEMA_VERSION: u32 = 1;

impl Storage for FileStorage {
    fn load_ops(&self) -> ServerResult<Vec<Op>> {
        let path = self.ops_path();
        if !path.exists() {
            // 首次启动：不是错误，是真的还没有任何 op。
            return Ok(Vec::new());
        }
        let text = std::fs::read_to_string(&path).map_err(|e| ServerError::Audit {
            message: format!("读审计流失败（{}）：{e}", path.display()),
        })?;
        let mut ops = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let op = op_json::op_from_text(line).map_err(|e| ServerError::Audit {
                message: format!(
                    "审计流第 {} 行不是合法 op：{e}。\
                     拒绝跳过这一行 —— 跳过等于默默接受一份**有洞的权威历史**",
                    index + 1
                ),
            })?;
            ops.push(op);
        }
        Ok(ops)
    }

    fn append_ops(&self, ops: &[Op]) -> ServerResult<usize> {
        if ops.is_empty() {
            return Ok(0);
        }
        use std::io::Write as _;
        let path = self.ops_path();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| ServerError::Audit {
                message: format!("打开审计流失败（{}）：{e}", path.display()),
            })?;
        for op in ops {
            // 一行一条：`grep` 友好，且"崩溃只截断最后一行"是可判定的。
            let line = op_json::op_to_text(op).replace('\n', " ");
            file.write_all(line.as_bytes())
                .and_then(|()| file.write_all(b"\n"))
                .map_err(|e| ServerError::Audit {
                    message: format!("写审计流失败（{}）：{e}", path.display()),
                })?;
        }
        // 权威审计必须真的落盘：只写进 OS 缓存的话，进程被强杀时它就没了 ——
        // 而"服务端记录过什么"正是取证要回答的问题。
        file.sync_all().map_err(|e| ServerError::Audit {
            message: format!("审计流 sync 失败（{}）：{e}", path.display()),
        })?;
        Ok(ops.len())
    }

    fn op_count(&self) -> ServerResult<usize> {
        Ok(self.load_ops()?.len())
    }

    fn describe(&self) -> String {
        format!("文件存储（{}）", self.dir.display())
    }

    fn load_meta(&self) -> ServerResult<Option<(String, Project)>> {
        self.load_meta_impl()
    }

    fn save_meta(&self, room_id: &str, project: &Project) -> ServerResult<()> {
        self.save_meta_impl(room_id, project)
    }

    fn bytes_on_disk(&self) -> ServerResult<u64> {
        let mut total = 0u64;
        for path in [self.ops_path(), self.meta_path()] {
            if let Ok(meta) = std::fs::metadata(&path) {
                total = total.saturating_add(meta.len());
            }
        }
        Ok(total)
    }
}

/// 房间 + 存储：**推送即落盘**的门面。
///
/// # 为什么要在 `push` 上包一层，而不是让调用方自己记得存
///
/// "记得落盘"是一个会被遗忘的义务，而遗忘的后果是**权威历史缺一段**——
/// 取证时才会发现，而那时已经无法补救。把落盘放进 `push` 内部，
/// 让"应用了 op"与"记录了 op"成为同一个动作，就没有"忘"的余地。
pub struct PersistentRoom<S: Storage> {
    /// 权威副本。
    pub room: ClientRoom,
    /// 存储。
    pub storage: S,
}

// `Debug` 手写而不是 derive：`S: Storage` 不要求 `Debug`（后端可以是任意实现），
// 而 derive 会把该约束加到泛型参数上，逼所有后端实现 `Debug` ——
// 为了调试方便去限制产品代码的形状，不划算。
impl<S: Storage> core::fmt::Debug for PersistentRoom<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PersistentRoom")
            .field("room_id", &self.room.room_id)
            .field("audit_len", &self.room.audit_len())
            .field("storage", &self.storage.describe())
            .finish()
    }
}

impl<S: Storage> PersistentRoom<S> {
    /// 从存储**加载**一个房间：读元数据 + 重放审计流。
    ///
    /// `fallback_project` 仅在存储里没有任何元数据时使用（首次启动）。
    ///
    /// 加载 = 把审计流按顺序重放 —— 这与客户端打开工程文件是同一种做法，
    /// 因此"服务端权威状态"与"客户端已确认状态"必然对同一份 op 流给出同一个结果。
    pub fn load(
        storage: S,
        fallback_project: Project,
        fallback_room_id: &str,
    ) -> ServerResult<Self> {
        Self::load_with_authority(
            storage,
            fallback_project,
            fallback_room_id,
            draftlink_sync::RolePolicy::default(),
            draftlink_sync::CredentialStore::open(),
        )
    }

    /// 同 [`Self::load`]，但带上**权威侧的两份台账**（角色 + 凭证；CHG-2026-007）。
    ///
    /// # 重放为什么**不走权限裁决**（这一行是数据安全的要害）
    ///
    /// 盘上的 op 是**当年合法生效过**的。重放若也裁决，那么"收紧角色 + 重启"
    /// 会让权威副本**丢掉**那些编辑（客户端盘上有、服务端盘上也有，只有内存里少了），
    /// 也就是把"权限收紧"做成了数据丢失。因此重放走
    /// [`ClientRoom::replay_accepted`]：新推送才裁决。
    ///
    /// **凭证则完全不参与重放**：它不是 op 的属性，而是"谁有资格说话"这件事；
    /// 一段历史一旦被接受过，就与"当事人当时有没有凭证"无关了 ——
    /// 否则吊销一个凭证就会改写历史（同一个错误的另一种形态）。
    pub fn load_with_authority(
        storage: S,
        fallback_project: Project,
        fallback_room_id: &str,
        policy: draftlink_sync::RolePolicy,
        credentials: draftlink_sync::CredentialStore,
    ) -> ServerResult<Self> {
        let meta = storage.load_meta()?;
        let (room_id, project) = match meta {
            Some(pair) => pair,
            None => (fallback_room_id.to_string(), fallback_project),
        };
        let mut room = ClientRoom::new(room_id, project)
            .with_role_policy(policy)
            .with_credentials(credentials);
        for op in storage.load_ops()? {
            // **重放**（不是推送）：见上方说明。
            room.replay_accepted(&op);
        }
        // 加载时的暂缓队列也要排空：审计流里可能本来就存在"子操作先于父操作"
        // 的历史顺序（客户端乱序推送是允许的）。
        let _ = room.store.drain_deferred();
        Ok(Self { room, storage })
    }

    /// 房间 id。
    #[must_use]
    pub fn room_id(&self) -> &str {
        &self.room.room_id
    }

    /// 推送 op：**先应用、后落盘**。
    ///
    /// 顺序是刻意的：只有真正被接受的 op 才该进权威审计（被暂缓的 op 不产生状态，
    /// 记进审计只会让审计流里出现一堆"从未生效"的记录，反而模糊了真相）。
    ///
    /// 落盘失败**返回错误并让调用方决定**，但**不**回滚已应用的状态 ——
    /// 内存里的权威状态仍然正确，只是"持久化落后了"。把这一点显式报出来，
    /// 比默默继续（下次重启丢一段）或回滚（可能丢掉已广播的改动）都安全。
    pub fn push(&mut self, request: &PushOpsRequest) -> ServerResult<draftlink_sync::PushOutcome> {
        let outcome = self.room.push(request)?;
        let applied: Vec<Op> = request
            .ops
            .iter()
            .filter(|op| outcome.response.accepted.iter().any(|id| id == &op.id))
            .cloned()
            .collect();
        if !applied.is_empty() {
            self.storage.append_ops(&applied)?;
        }
        Ok(outcome)
    }

    /// 已持久化的 op 数（"内存与磁盘是否一致"的判据）。
    pub fn persisted_count(&self) -> ServerResult<usize> {
        self.storage.op_count()
    }
}

/// **让持久化房间成为网络端点可以直接使用的后端**。
///
/// # 这一步为什么是必需的（它补上了一条断掉的链路）
///
/// 早先两个零件都齐了：`PersistentRoom`（推送即落盘）与
/// `draftlink_sync::net::serve`（真实 TCP）。但它们之间**没有接上** ——
/// `PersistentRoom` 没实现 `Backend`，因此网络层只能服务一个 `ClientRoom`，
/// 而 `ClientRoom::push` **不落盘**。
///
/// 后果很具体：**走网络进来的 op 一条都不会被持久化**。服务端重启之后
/// 权威审计里缺的就是这些 op —— 而那正是 §5.3 取证链路要依赖的东西。
/// 这个缺陷不会让任何测试变红（两个零件各自的测试都是绿的），
/// 只有"从网络推一条、重启、再看"这条判据才能发现它。
///
/// # 为什么 `join` / `pull` 不需要额外落盘
///
/// 它们**不改权威状态**：`join` 只登记成员，`pull` 只读审计流。
/// 权威状态的唯一变更入口是 op（手册 §3），而 op 只从 `push` 进来。
impl<S: Storage> Backend for PersistentRoom<S> {
    fn handle_join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        self.room.join(&request).map_err(|e| SyncError::Backend {
            message: e.to_string(),
        })
    }

    fn handle_push(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        // 走 `PersistentRoom::push`（**先应用、后落盘**），而不是 `room.push`。
        // 这一行就是"网络进来的 op 会被持久化"的全部实现 ——
        // 写成 `self.room.push` 会让它静默退回不落盘的行为。
        self.push(&request)
            .map(|outcome| outcome.response)
            .map_err(|e| SyncError::Backend {
                message: e.to_string(),
            })
    }

    fn handle_pull(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        self.room.pull(&request).map_err(|e| SyncError::Backend {
            message: e.to_string(),
        })
    }

    /// Presence（CHG-2026-002）：**刻意不落盘**。
    ///
    /// 与 `join`/`pull` 同属"不改权威状态"，但它比那两者更彻底：
    /// presence 不是"没必要落盘"，而是**不应该落盘** ——
    /// 一份"谁在什么时候把光标停在哪"的永久记录既没有产品价值，又是隐私负担。
    /// 因此重启后扇出表为空是**正确行为**（没有人正在移动光标），
    /// 而不是"状态丢了"。判据见 `crates/server/tests/` 的 presence 用例。
    fn handle_presence(
        &mut self,
        request: PresenceUpdateRequest,
    ) -> SyncResult<PresenceUpdateResponse> {
        Ok(self.room.presence_update(&request))
    }

    fn room_id(&self) -> Option<String> {
        Some(self.room.room_id.clone())
    }

    /// 这个 actor 是否受身份凭证保护（CHG-2026-007）—— **转发给房间**。
    ///
    /// # 漏掉这一行的后果（由真进程判据当场抓出）
    ///
    /// `net::handle_one_frame` 靠这一位决定"受保护的 actor 必须在这条连接上入过室"。
    /// 而真实服务端走的是 `PersistentRoom`（不是裸 `ClientRoom`）：如果这里不转发，
    /// 那一层就**恒为 false** —— 网络层那道门等于**根本没关**，只剩房间级
    /// （按 `members` 判断）那一层；而合法用户一旦入室，`members` 里就有他，
    /// **另一个连接上自称他的人照样能推 op**。这正是本轮要消灭的形态：
    /// 一层看起来在工作的保护，把另一层的缺口遮住了。
    fn requires_credential(&self, actor: &str) -> bool {
        self.room.requires_credential(actor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use draftlink_model::{
        envelope, Anchor, DeletePolicy, InsertClipOp, LogicalClock, OpId, Operation, Rational,
    };

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "draftlink-storage-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn project() -> Project {
        Project::empty("proj-1", "持久化测试")
    }

    fn insert_op(seq: u64, clip_id: &str) -> Op {
        envelope(
            OpId::new(LogicalClock::new(seq, "alice", seq)),
            "room-1",
            "0.1.0",
            Operation::InsertClip(Box::new(InsertClipOp {
                clip: draftlink_model::Clip {
                    clip_id: clip_id.to_string(),
                    track_id: "track-video-1".to_string(),
                    asset_id: format!("asset:{clip_id}"),
                    source_in: Rational::micros(0),
                    source_out: Rational::micros(1_000_000),
                    anchor: Anchor::tail(),
                    order_clock: None,
                    start: Rational::ZERO,
                    cut_clock: None,
                    place_clock: None,
                    properties: Vec::new(),
                    tombstone: None,
                },
                anchor: Anchor::tail(),
                on_anchor_deleted: DeletePolicy::Recycle,
            })),
        )
    }

    fn seed_track_op() -> Op {
        envelope(
            OpId::new(LogicalClock::new(1, "__bootstrap__", 0)),
            "room-1",
            "0.1.0",
            Operation::SetTrack(draftlink_model::SetTrackOp {
                track: draftlink_model::Track {
                    track_id: "track-video-1".to_string(),
                    kind: draftlink_model::TrackKind::Sequence,
                    index: 1,
                    locked: false,
                    owner_hint: None,
                },
            }),
        )
    }

    #[test]
    fn ops_survive_a_server_restart() {
        // 这是本模块的核心判据：**服务端重启后，权威状态必须逐字节相同**。
        // 没有它，§5.3 的"本地回放复现"就复现不出服务端裁决过的顺序。
        let dir = temp_dir("restart");
        let fingerprint_before;
        let audit_len_before;
        {
            let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
            storage
                .save_meta("room-1", &project())
                .unwrap_or_else(|e| unreachable!("{e}"));
            let mut persisted = PersistentRoom {
                room: ClientRoom::new("room-1", project()),
                storage,
            };
            // 建轨 + 三个片段（走 push，因此每一步都会落盘）。
            for op in [
                seed_track_op(),
                insert_op(2, "c1"),
                insert_op(3, "c2"),
                insert_op(4, "c3"),
            ] {
                let _ = persisted
                    .push(&PushOpsRequest {
                        room_id: "room-1".to_string(),
                        actor: op.actor().to_string(),
                        ops: vec![op],
                    })
                    .unwrap_or_else(|e| unreachable!("{e}"));
            }
            fingerprint_before = persisted.room.store.state_fingerprint();
            audit_len_before = persisted.room.audit_len();
            assert_eq!(
                persisted.persisted_count().unwrap_or_default(),
                audit_len_before,
                "内存审计长度必须等于已落盘 op 数"
            );
        }

        // —— "服务端进程重启"：重新打开同一个目录。
        let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let meta = storage.load_meta().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(meta.is_some(), "元数据必须被持久化");
        let reloaded = PersistentRoom::load(storage, project(), "room-1")
            .unwrap_or_else(|e| unreachable!("加载必须成功：{e}"));
        assert_eq!(
            reloaded.room.store.state_fingerprint(),
            fingerprint_before,
            "重启后权威状态必须逐字节相同"
        );
        assert_eq!(
            reloaded.room.audit_len(),
            audit_len_before,
            "审计流长度也必须相同（否则取证时会缺记录）"
        );
        assert_eq!(
            reloaded.room.store.timeline.clips.len(),
            3,
            "三个片段都必须还在"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loaded_room_is_replayable_and_matches_its_own_audit() {
        // 加载出来的房间自己也要满足"审计可回放"这条不变量 ——
        // 否则"重启后的服务端"与"重启前导出的取证包"对不上。
        let dir = temp_dir("replayable");
        let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let mut persisted = PersistentRoom {
            room: ClientRoom::new("room-1", project()),
            storage,
        };
        for op in [seed_track_op(), insert_op(2, "c1"), insert_op(3, "c2")] {
            let _ = persisted
                .push(&PushOpsRequest {
                    room_id: "room-1".to_string(),
                    actor: op.actor().to_string(),
                    ops: vec![op],
                })
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        assert_eq!(
            persisted.room.replayable_prefix(),
            Some(persisted.room.audit_len()),
            "权威审计必须能完整回放"
        );

        let storage2 = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let reloaded = PersistentRoom::load(storage2, project(), "room-1")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            reloaded.room.replayable_prefix(),
            Some(reloaded.room.audit_len()),
            "重启后的房间同样要能完整回放自己的审计"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_accepted_ops_are_persisted() {
        // 被拒绝/暂缓的 op **不该**进权威审计：它们从未生效，
        // 记进去只会让审计流里出现"从未发生的事"，反而模糊真相。
        let dir = temp_dir("accepted-only");
        let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let mut persisted = PersistentRoom {
            room: ClientRoom::new("room-1", project()),
            storage,
        };
        // 一条目标不存在的删除：会被暂缓，不该落盘。
        let orphan = envelope(
            OpId::new(LogicalClock::new(5, "bob", 1)),
            "room-1",
            "0.1.0",
            Operation::DeleteClip(draftlink_model::DeleteClipOp {
                clip_id: "never-existed".to_string(),
                policy: DeletePolicy::Eager,
                recycle_window_ms: 0,
            }),
        );
        let outcome = persisted
            .push(&PushOpsRequest {
                room_id: "room-1".to_string(),
                actor: "bob".to_string(),
                ops: vec![orphan],
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            outcome.response.accepted.is_empty(),
            "目标不存在的删除不该被接受"
        );
        assert_eq!(
            persisted.persisted_count().unwrap_or_default(),
            0,
            "未被接受的 op 不该落盘"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_stream_is_append_only_and_line_oriented() {
        // 追加而非重写，且一行一条：这既保证"崩溃只截断最后一行"可判定，
        // 也让 `grep` 与人眼查看可用。
        let dir = temp_dir("append-only");
        let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        storage
            .append_ops(&[seed_track_op()])
            .unwrap_or_else(|e| unreachable!("{e}"));
        let after_first = std::fs::read_to_string(storage.ops_path()).unwrap_or_default();
        storage
            .append_ops(&[insert_op(2, "c1")])
            .unwrap_or_else(|e| unreachable!("{e}"));
        let after_second = std::fs::read_to_string(storage.ops_path()).unwrap_or_default();
        assert!(
            after_second.starts_with(&after_first),
            "第二次追加必须**保留**前一次的内容（append-only）"
        );
        assert_eq!(
            after_second
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count(),
            2,
            "两条 op 必须是两行"
        );
        assert_eq!(storage.op_count().unwrap_or_default(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_audit_line_is_reported_not_skipped() {
        // 跳过坏行 = 默默接受一份有洞的权威历史。必须报错。
        let dir = temp_dir("corrupt");
        let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        storage
            .append_ops(&[seed_track_op()])
            .unwrap_or_else(|e| unreachable!("{e}"));
        // 手动追加一行垃圾。
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(storage.ops_path())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = file.write_all(b"{\"this\": \"is not an op\"}\n");
        let err = storage.load_ops();
        assert!(err.is_err(), "坏行必须报错，不能跳过");
        let message = err.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(
            message.contains("第 2 行"),
            "报错要点名是第几行，实际：{message}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_round_trips_including_the_exact_frame_rate() {
        // 帧率必须精确往返：29.97 表达成 30000/1001，不能变成整数或浮点。
        let dir = temp_dir("meta");
        let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let mut project = project();
        project.frame_rate =
            Rational::frames_per_second(30_000, 1001).unwrap_or_else(|| Rational::micros(33_367));
        project.resolution_width = 3840;
        project.color_space = "bt2020".to_string();
        storage
            .save_meta("room-9", &project)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let loaded = storage.load_meta().unwrap_or_else(|e| unreachable!("{e}"));
        let (room_id, back) = loaded.unwrap_or_else(|| unreachable!("元数据必须存在"));
        assert_eq!(room_id, "room-9");
        assert_eq!(
            back.frame_rate,
            Rational::frames_per_second(30_000, 1001).unwrap_or(Rational::micros(1)),
            "非整数帧率必须精确往返（ADR-0006：禁浮点）"
        );
        assert_eq!(back.resolution_width, 3840);
        assert_eq!(back.color_space, "bt2020");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fresh_directory_loads_as_an_empty_room_not_an_error() {
        // 首次启动：没有文件是**正常**的，不是错误。但它也**不能**静默变成
        // "把已有房间当成空房间"——那只会发生在元数据存在而 op 读不出来时，
        // 而那种情况必须报错（见 `load_ops`）。
        let dir = temp_dir("fresh");
        let storage = FileStorage::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(storage.op_count().unwrap_or_default(), 0);
        assert!(
            storage
                .load_meta()
                .unwrap_or_else(|e| unreachable!("{e}"))
                .is_none(),
            "全新目录不该有元数据"
        );
        let room = PersistentRoom::load(storage, project(), "room-new")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(room.room_id(), "room-new");
        assert_eq!(room.room.audit_len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
