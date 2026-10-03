//! **持久化房间目录**：一个服务端进程服务多个房间，且**房间可以从磁盘重建**。
//!
//! # 它补的是什么（G-53 的关闭条件）
//!
//! [`crate::storage::PersistentRoom`] 让"推送即落盘"成立，
//! `draftlink_sync::net::serve` 让"真实 TCP"成立，上一轮又把两者接上了
//! （见 B-41）。剩下的是：**内存里的房间能不能放掉**。
//!
//! 放掉才叫"服务多个房间"：一个跑一周的服务端会见过很多房间，而其中绝大多数
//! 早就没人在用。`max_rooms` 只是把增长**钉住**（到顶就拒绝新房间），
//! 并没有让它**可持续** —— 最后仍然要重启才能腾出房间。
//!
//! 而**放掉**有一个前提：**必须能重建**。重建的唯一来源是磁盘上的 op 流，
//! 而那条路刚刚才被证明是通的（B-41 的 `net_persistence` 判据：
//! "网络推一条 → 重启 → 指纹逐字节相同"）。因此本模块现在可以做，
//! 而且**必须**按那个前提来做：
//!
//! > **只有"推送已经落盘"的房间才能放掉。** 这不是一个可以权衡的取舍 ——
//! > 落盘由 `PersistentRoom::push` 保证（它在返回前写完），因此每次
//! > 请求处理**结束时**的状态都在盘上。
//!
//! # 房间 id → 目录的映射：**由盘上的元数据决定**
//!
//! 早先的想法是"用 room_id 当目录名"，但 `room_id` 是客户端自报的任意字符串，
//! 它可能含 `/`、`..`、Windows 保留名 —— 拿它拼路径是**路径穿越**。
//! 因此这里反过来：
//!
//! 1. 目录名是一个**固定格式的序号**（`room-000001` 这种），与 room_id 无关；
//! 2. room_id 记在 `room.json` 里；
//! 3. 启动时**扫描**目录、读元数据，建出 `room_id → 目录` 的索引。
//!
//! 于是"客户端自报的字符串"永远不参与路径构造，路径穿越没有入口。
//! 代价是一次目录扫描 —— 那是启动时的一次 O(房间数)，可以接受。
//!
//! # 锁的层次（沿用 B-38 的教训）
//!
//! 目录的锁只在"找到/创建房间句柄"时短暂持有，**绝不在持有它的时候去等房间锁**。
//! 每次请求的处理是：读帧（不持锁）→ 拿目录锁解析房间 → 放目录锁 →
//! 拿房间锁处理一帧 → 放房间锁。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use draftlink_model::Project;
use draftlink_sync::net::MessageTag;

use crate::error::{ServerError, ServerResult};
use crate::storage::{FileStorage, PersistentRoom, Storage};

/// 房间被放掉的判据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvictionPolicy {
    /// 空闲多少个"步"之后可以放掉。
    ///
    /// "步"由调用方在每次请求处理时推进（[`RoomDirectory::tick`]），
    /// 因此它是**逻辑步**而不是墙钟 —— 判据因此可确定地测试，
    /// 不用 sleep（与延迟注入用逻辑步是同一个理由）。
    pub idle_steps: u64,
    /// 是否允许放掉（关掉它用于"全部常驻"的部署）。
    pub enabled: bool,
}

impl Default for EvictionPolicy {
    fn default() -> Self {
        Self {
            // 32 步：够宽，不会在"同一批请求的处理间隙"里把房间放掉；
            // 够紧，长期运行能稳定回收。
            idle_steps: 32,
            enabled: true,
        }
    }
}

impl EvictionPolicy {
    /// 不放掉任何房间（全部常驻）。
    #[must_use]
    pub const fn never() -> Self {
        Self {
            idle_steps: u64::MAX,
            enabled: false,
        }
    }
}

/// 一个已加载（**常驻内存**）的房间。
pub struct LoadedRoom {
    /// 房间 + 其存储。
    pub room: PersistentRoom<FileStorage>,
    /// 最后一次**被请求使用**时的步号；新加载的房间等于**加载时的步号**。
    ///
    /// # "空闲"的度量是 `step - last_used_step`
    ///
    /// 语义：**这个房间已经被放在内存里、但没有被请求使用，过了多少步**。
    /// 加载时显然也"没人用过"，因此加载步号正是这个计时器的起点。
    ///
    /// ⚠️ 这里的 `now` 必须在**持有目录锁期间**取得（`let now = state.step;`
    /// 在 `if let Some(existing)` 之前），否则命中缓存的那条分支与新建分支
    /// 会用到两个不同的步号，判定随之漂移。
    pub last_used_step: u64,
    /// 当前有多少条连接"正在用"它（> 0 时**不得**放掉）。
    ///
    /// # 为什么这个计数是必需的
    ///
    /// 一条连接上的请求是"读帧 → 处理 → 写响应"三步，而两次请求之间连接
    /// **可能挂很久**。若只看"最后使用步"，一个正在被使用的房间会因为
    /// 两次请求之间的空闲而被放掉 —— 放掉本身安全（下一次请求会从盘上重建），
    /// 但那个"重建"会让**同一连接上的两次请求之间发生一次完整重载**，
    /// 白白付出 O(审计流) 的代价。更重要的是：`open` 计数让"房间正在被使用"
    /// 这件事**显式**，而不是靠推测。
    pub open: usize,
}

impl core::fmt::Debug for LoadedRoom {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LoadedRoom")
            .field("room_id", &self.room.room_id())
            .field("last_used_step", &self.last_used_step)
            .field("open", &self.open)
            .finish()
    }
}

/// 服务端持有的状态：房间索引 + 已加载的房间 + 被反悔的客户端 id。
#[derive(Debug)]
struct DirectoryState {
    /// `room_id → 目录`（由盘上元数据建立；新房间按需分配目录名）。
    index: BTreeMap<String, PathBuf>,
    /// 已加载（常驻）的房间。
    loaded: BTreeMap<String, Arc<Mutex<LoadedRoom>>>,
    /// 下一个可用的目录序号。
    next_slot: u64,
    /// 逻辑步。
    step: u64,
    /// 被放掉的房间数（**必须可见**：它是"回收真的发生了"的判据）。
    evicted: u64,
}

/// 持久化房间目录。
#[derive(Debug)]
pub struct RoomDirectory {
    base: PathBuf,
    /// 新房间的工程模板。
    template: Project,
    /// 房间数上限（**仍然需要**：它挡的是"磁盘/内存被无限的新房间撑爆"）。
    max_rooms: usize,
    eviction: EvictionPolicy,
    /// **权威侧的角色台账**（每个房间一份克隆）。
    ///
    /// 为什么放在目录上而不是每个房间各自配：它是**部署配置**（谁在这台服务端上
    /// 是什么角色），一个服务端进程一份；房间是按需创建的，配置必须能自动带到
    /// 每个新房间 —— 否则"第二个房间忘了配权限"就会成为一个静默的越权入口。
    policy: draftlink_sync::RolePolicy,
    /// **权威侧的凭证台账**（谁能以哪个 actor 的身份入室；CHG-2026-007）。
    ///
    /// 与角色台账同理放在目录上：它是**部署配置**，一个服务端进程一份，
    /// 且必须自动带到每个新房间 —— 否则"第二个房间忘了配凭证"就是一个静默的越权入口。
    credentials: draftlink_sync::CredentialStore,
    state: Mutex<DirectoryState>,
}

impl RoomDirectory {
    /// 打开一个目录（不存在则创建），并**扫描已有房间**。
    ///
    /// 扫描是启动时的唯一一次全目录遍历：它把"盘上已经有哪些房间"变成内存里的
    /// 索引，此后路由都不需要碰文件系统。
    pub fn open(
        base: impl AsRef<Path>,
        template: Project,
        max_rooms: usize,
        eviction: EvictionPolicy,
    ) -> ServerResult<Self> {
        let base = base.as_ref().to_path_buf();
        std::fs::create_dir_all(&base).map_err(|e| ServerError::Audit {
            message: format!("无法创建房间目录 {}：{e}", base.display()),
        })?;

        let mut index = BTreeMap::new();
        let mut next_slot = 1u64;
        let entries = std::fs::read_dir(&base).map_err(|e| ServerError::Audit {
            message: format!("无法读取房间目录 {}：{e}", base.display()),
        })?;
        for entry in entries {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let dir = entry.path();
            // 目录名是 `room-NNNNNN`：用它推进 `next_slot`，避免新房间覆盖旧目录。
            if let Some(slot) = dir
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix("room-"))
                .and_then(|digits| digits.parse::<u64>().ok())
            {
                next_slot = next_slot.max(slot.saturating_add(1));
            }
            // room_id 从**盘上的元数据**读，而不是从目录名推断。
            if let Ok(storage) = FileStorage::open(&dir) {
                if let Ok(Some((room_id, _project))) = storage.load_meta() {
                    index.insert(room_id, dir);
                }
            }
        }

        Ok(Self {
            base,
            template,
            max_rooms,
            eviction,
            // 默认 = 所有人剪辑师（与既有行为一致；见 `RolePolicy` 的文档）。
            policy: draftlink_sync::RolePolicy::default(),
            // 默认 = 空凭证台账 + 不强制（与既有行为一致；见 `CredentialStore` 的文档）。
            credentials: draftlink_sync::CredentialStore::open(),
            state: Mutex::new(DirectoryState {
                index,
                loaded: BTreeMap::new(),
                next_slot,
                step: 0,
                evicted: 0,
            }),
        })
    }

    /// 换掉角色台账（builder；服务端启动参数用）。
    #[must_use]
    pub fn with_role_policy(mut self, policy: draftlink_sync::RolePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// 换掉凭证台账（builder；服务端启动参数用）。
    #[must_use]
    pub fn with_credentials(mut self, credentials: draftlink_sync::CredentialStore) -> Self {
        self.credentials = credentials;
        self
    }

    /// 当前的凭证台账（只读；启动自述与诊断用）。
    #[must_use]
    pub fn credentials(&self) -> &draftlink_sync::CredentialStore {
        &self.credentials
    }

    /// 当前的角色台账（只读；启动自述与诊断用）。
    #[must_use]
    pub fn role_policy(&self) -> &draftlink_sync::RolePolicy {
        &self.policy
    }

    /// 推进一个逻辑步（每次请求处理时调用一次），并**顺带回收空闲房间**。
    ///
    /// # 为什么回收放在这里而不是起一个后台线程
    ///
    /// 后台线程会让"什么时候回收"变成**不确定**的：同一个测试可能有时回收、
    /// 有时不回收，于是判据会 flaky，而 flaky 的判据会被摘掉。
    /// 放在请求路径上，回收的时机就完全由"发生了多少次请求"决定 ——
    /// 确定、可测、且与真实负载相关（没有请求就没有增长压力）。
    pub fn tick(&self) {
        let mut state = lock_state(&self.state);
        state.step = state.step.saturating_add(1);
        if self.eviction.enabled {
            Self::evict_idle(&mut state, self.eviction.idle_steps);
        }
    }

    /// 放掉所有"空闲够久且没有连接在用"的房间。
    ///
    /// 返回本次放掉的个数。
    fn evict_idle(state: &mut DirectoryState, idle_steps: u64) -> usize {
        let now = state.step;
        let doomed: Vec<String> = state
            .loaded
            .iter()
            .filter(|(_, handle)| {
                let Ok(room) = handle.lock() else {
                    // 锁中毒：房间状态未知，**不**放掉它（放掉等于丢掉未知状态）。
                    return false;
                };
                // 两个条件都满足才放：没人用**且**空闲够久。
                room.open == 0 && now.saturating_sub(room.last_used_step) >= idle_steps
            })
            .map(|(room_id, _)| room_id.clone())
            .collect();

        let count = doomed.len();
        for room_id in doomed {
            // 放掉 = 从内存里丢掉。**盘上的 op 流不动** ——
            // 下一次请求会 `load` 出与丢掉之前逐字节相同的状态（B-41 已证）。
            state.loaded.remove(&room_id);
        }
        state.evicted = state
            .evicted
            .saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
        count
    }

    /// 取一个房间的句柄（不存在则按需创建并加载）。
    pub fn room(&self, room_id: &str) -> ServerResult<Arc<Mutex<LoadedRoom>>> {
        let mut state = lock_state(&self.state);
        let now = state.step;

        if let Some(existing) = state.loaded.get(room_id) {
            let handle = Arc::clone(existing);
            if let Ok(mut room) = handle.lock() {
                room.last_used_step = now;
            }
            return Ok(handle);
        }

        // 不在内存里 —— 从盘上加载（已有）或新建（首次）。
        let dir = match state.index.get(room_id) {
            Some(dir) => dir.clone(),
            None => {
                if state.index.len() >= self.max_rooms {
                    return Err(ServerError::Audit {
                        message: format!(
                            "房间数已达上限 {}，拒绝创建「{room_id}」",
                            self.max_rooms
                        ),
                    });
                }
                // 目录名是**固定格式的序号**，与 room_id 无关 ——
                // 客户端自报的字符串永不参与路径构造（否则是路径穿越）。
                let slot = state.next_slot;
                state.next_slot = state.next_slot.saturating_add(1);
                let dir = self.base.join(format!("room-{slot:06}"));
                state.index.insert(room_id.to_string(), dir.clone());
                dir
            }
        };

        let storage = FileStorage::open(&dir)?;
        let room = PersistentRoom::load_with_authority(
            storage,
            self.template.clone(),
            room_id,
            self.policy.clone(),
            self.credentials.clone(),
        )?;
        // ⚠️ **立刻把元数据落盘**（这里踩过一个坑）：`FileStorage::save_meta` 只在
        // `push` 之后由 `PersistentRoom` 写入，因此"创建了房间但一个 op 都没推"
        // 时盘上只有 `ops.ndjson`（甚至什么都没有），而 `room.json` 缺失。
        //
        // 下一步的后果很具体：**重启后的目录扫描依赖 `room.json` 里的 `room_id`**
        // （目录名是序号，与 room_id 无关）。没有元数据 ⇒ 扫描扫不到这个房间 ⇒
        // 它变成"消失的房间"：目录还在、op 流还在，但房间 id 不再被索引，
        // 于是同名房间会被分配**新目录**，旧历史被孤立。实测就是这样
        // （`reopening_the_directory_restores_rooms_from_disk` 判出 known_count = 0）。
        //
        // 修法：创建（或首次加载）时就把元数据写上。幂等 —— 已有元数据时内容相同。
        let project = room.room.store.timeline.project.clone();
        room.storage.save_meta(room_id, &project)?;
        let handle = Arc::new(Mutex::new(LoadedRoom {
            room,
            // **本次调用就算一次使用**：调用方正是为了处理请求才来取句柄的。
            // 若这里写 0，那么"加载"与"使用"就会差一步，而阈值判定会因此
            // 比预期多等一步（测试会以"第 N 步该回收却没收"的形式失败）。
            last_used_step: now,
            open: 0,
        }));
        state
            .loaded
            .insert(room_id.to_string(), Arc::clone(&handle));
        Ok(handle)
    }

    /// 某个房间当前的"正在使用它的连接数"（诊断用）。
    ///
    /// 房间不在内存里时返回 `None`。
    ///
    /// # 为什么需要这个诊断口径
    ///
    /// **连接关闭是服务端线程观察到的事件**：客户端 `drop(socket)` 只是发起，
    /// 服务端的连接线程要读到 EOF 才会经 RAII 归还 `open` 计数。因此任何
    /// "关掉连接之后就断言房间可回收"的判据，如果不等这个计数归零，测的就是
    /// **服务端线程什么时候被调度**，而不是回收本身 —— 那样的判据是 flaky 的
    /// （实测：`eviction_respects_the_idle_step_threshold` 偶发失败，门禁随机变红）。
    ///
    /// 注意它**不刷新 `last_used_step`**（不像 [`Self::room`]），因此观测这一动作
    /// 不会改变被观测的回收判定 —— 判据可以放心用它做同步。
    #[must_use]
    pub fn open_count(&self, room_id: &str) -> Option<usize> {
        let state = lock_state(&self.state);
        let handle = state.loaded.get(room_id)?;
        // 锁中毒时返回 `None` 而不是 panic：这是诊断口径，不该把调用方拖下水。
        let room = handle.lock().ok()?;
        Some(room.open)
    }

    /// 已加载（常驻内存）的房间数。
    pub fn loaded_count(&self) -> usize {
        lock_state(&self.state).loaded.len()
    }

    /// 已知房间数（含只在盘上、尚未加载的）。
    pub fn known_count(&self) -> usize {
        lock_state(&self.state).index.len()
    }

    /// 已知房间 id（升序）。
    pub fn room_ids(&self) -> Vec<String> {
        lock_state(&self.state).index.keys().cloned().collect()
    }

    /// 已被放掉的房间累计数。
    pub fn evicted_count(&self) -> u64 {
        lock_state(&self.state).evicted
    }

    /// 当前逻辑步。
    pub fn step(&self) -> u64 {
        lock_state(&self.state).step
    }

    /// 强制回收一次（测试与运维用；返回放掉的个数）。
    pub fn evict_idle_now(&self) -> usize {
        let mut state = lock_state(&self.state);
        Self::evict_idle(&mut state, 0)
    }
}

/// 拿目录锁（中毒时继续用：见 `sync::net` 里同一条取舍的说明）。
fn lock_state(state: &Mutex<DirectoryState>) -> MutexGuard<'_, DirectoryState> {
    match state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 处理**一帧**请求：按帧里的 `room_id` 找到（或加载）房间，处理，写回。
///
/// # 与 `draftlink_sync::net::serve_connection_multi` 的关系
///
/// 那个版本服务的是**内存房间**（`ClientRoom`）；本版本服务的是
/// **持久化房间**（`PersistentRoom`），因此每个房间的权威状态在盘上也有一份 ——
/// 这是"可以放掉房间"的前提。
///
/// 三层顺序不可乱：**读帧（不持锁）→ 拿目录锁解析 → 放目录锁 → 拿房间锁处理**。
/// 反过来（持目录锁去等房间锁）就是 B-38 那类死锁。
///
/// # `open` 计数为什么在这里**不**增减
///
/// 见 [`serve_connection_directory`] 的说明：一条连接**整段**占用它用过的房间，
/// 因此计数是**连接级**的，不是请求级的。在这里增减会让计数在每次请求结束时
/// 归零 —— 那时 `evict_idle` 会把"刚刚还在被使用的房间"判成空闲，
/// 而后果是**同一连接上每两次请求之间都发生一次完整重载**（O(审计流)）。
pub fn serve_directory_frame(
    stream: &mut std::net::TcpStream,
    directory: &RoomDirectory,
    admission: &mut draftlink_sync::net::ConnectionAdmission,
    tag: MessageTag,
    payload: &[u8],
) -> ServerResult<()> {
    use draftlink_sync::net::{frame_room_id, handle_one_frame};

    let room_id = frame_room_id(tag, payload)
        .map_err(|e| ServerError::Sync {
            message: e.to_string(),
        })?
        .ok_or_else(|| ServerError::Audit {
            message: format!("{tag:?} 帧没有 room_id，无法路由 —— 不退回默认房间"),
        })?;

    // 推进逻辑步（顺带回收空闲房间）。放在解析之前：
    // 回收的是"上一次请求之后空闲下来的"房间，与本次请求无关。
    directory.tick();

    let handle = directory.room(&room_id)?;
    // 拿房间锁、处理一帧、立刻放掉。
    let mut guard = match handle.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    handle_one_frame(stream, &mut guard.room, admission, tag, payload).map_err(|e| {
        ServerError::Sync {
            message: e.to_string(),
        }
    })
}

/// 监听一个端口，用一个进程服务多个**持久化**房间。
pub fn serve_directory(
    listener: std::net::TcpListener,
    directory: Arc<RoomDirectory>,
) -> ServerResult<std::net::SocketAddr> {
    let addr = listener.local_addr().map_err(|e| ServerError::Audit {
        message: format!("拿不到监听地址：{e}"),
    })?;

    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            match incoming {
                Ok(mut stream) => {
                    let _ = stream.set_nodelay(true);
                    let directory = Arc::clone(&directory);
                    std::thread::spawn(move || {
                        let _ = serve_connection_directory(&mut stream, &directory);
                    });
                }
                Err(_) => break,
            }
        }
    });
    Ok(addr)
}

/// 一条连接的循环：读帧 → 交给 [`serve_directory_frame`] → 直到对端关闭。
///
/// # `open` 计数是**连接级**的（这里踩过一个坑）
///
/// 一条连接**整段存活期间**占用它用过的房间，而不是只占用"正在处理那一帧"的瞬间。
/// 因此本函数维护一个 `被这条连接用过的房间` 集合，连接开始时为空、结束时统一释放。
///
/// 第一版把 `open` 的增减放在 [`serve_directory_frame`] 里（一帧 +1、处理完 -1），
/// 于是计数在每次请求结束时都回到 0 —— `evict_idle` 因此会把"刚用过、
/// 马上还要再用"的房间判成空闲并放掉。后果不是数据错误（放掉是安全的，
/// 盘上有 op 流），而是**同一连接上每两次请求之间都发生一次完整重载**：
/// 与审计流长度成正比的重复工作。实测由 `only_idle_rooms_are_evicted` 判出
/// （它断言"有连接在用的房间不该被放掉"，而计数是 0 ⇒ 两个房间都被放掉了）。
///
/// 判据因此必须落在**连接的生命周期**上：只要这条连接还活着，它用过的房间
/// 就"有人在用"。连接关闭（本函数返回）时统一 -1。
pub fn serve_connection_directory(
    stream: &mut std::net::TcpStream,
    directory: &RoomDirectory,
) -> ServerResult<usize> {
    use draftlink_sync::net::read_frame;

    // 本连接占用过的房间。**由 guard 拥有**（不是借用）：这样"谁负责释放"
    // 是类型上清楚的，而负责释放的那个值一定会被 Drop。
    let mut guard = ConnectionGuard::default();
    // 这条连接的入室身份（CHG-2026-007）：**一条连接一份**，随连接结束而消失。
    let mut admission = draftlink_sync::net::ConnectionAdmission::none();

    let mut served = 0usize;
    loop {
        let frame = match read_frame(stream) {
            Ok(frame) => frame,
            // 对端关闭：正常结束。
            Err(draftlink_sync::SyncError::Transport { ref message })
                if message.contains("读帧头失败") =>
            {
                return Ok(served);
            }
            Err(e) => {
                return Err(ServerError::Sync {
                    message: e.to_string(),
                })
            }
        };
        let (tag, payload) = frame;

        // 解析出房间并**登记为本连接占用**（已登记过则跳过）。
        let room_id =
            draftlink_sync::net::frame_room_id(tag, &payload).map_err(|e| ServerError::Sync {
                message: e.to_string(),
            })?;
        if let Some(room_id) = room_id {
            let handle = directory.room(&room_id)?;
            guard.hold(handle);
        }

        serve_directory_frame(stream, directory, &mut admission, tag, &payload)?;
        served = served.saturating_add(1);
        // `guard` 在函数返回（正常或提前）时 Drop，把计数还回去。
        let _ = &guard;
    }
}

/// RAII：连接结束时把它占用过的房间的 `open` 计数还回去。
///
/// 用 Drop 而不是在每个返回点手写一遍 —— 本函数有多个提前返回
/// （对端关闭、读错误、协议错误），漏掉任何一个都会让计数**只增不减**，
/// 于是那些房间从此**永远不会被回收**。那是"回收悄悄失效"的形态：
/// 没有错误、没有日志，只是内存一直涨。
#[derive(Default)]
struct ConnectionGuard {
    held: Vec<Arc<Mutex<LoadedRoom>>>,
}

impl ConnectionGuard {
    /// 登记一个房间为"本连接占用"（已登记过则不重复计数）。
    fn hold(&mut self, handle: Arc<Mutex<LoadedRoom>>) {
        if self
            .held
            .iter()
            .any(|existing| Arc::ptr_eq(existing, &handle))
        {
            return;
        }
        if let Ok(mut room) = handle.lock() {
            room.open = room.open.saturating_add(1);
        }
        self.held.push(handle);
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        for handle in &self.held {
            if let Ok(mut room) = handle.lock() {
                room.open = room.open.saturating_sub(1);
            }
        }
    }
}

/// 让 `Backend` 在需要时可见（`PersistentRoom` 已实现它，本模块依赖那个实现）。
///
/// 这个函数没有运行期作用，存在的目的是让"本模块要求 `PersistentRoom: Backend`"
/// 在**编译期**成立 —— 若哪天那个实现被删掉，这里会先炸，
/// 而不是等到某条连接上出现运行期错误。
#[allow(dead_code)]
fn assert_persistent_room_is_a_backend(
    room: &PersistentRoom<FileStorage>,
) -> &dyn draftlink_sync::Backend {
    room
}

#[cfg(test)]
mod tests;
