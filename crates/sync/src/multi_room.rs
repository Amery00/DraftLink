//! **多房间调度**：一个服务端进程服务多个房间（`known-gaps.md` 的 §3.3 里
//! "跨机器部署形态"那一行的缺口）。
//!
//! # 为什么"一个 listener 一个房间"不够
//!
//! [`crate::net::serve`] 把**整个进程**绑给一个房间。B1 是三人一个房间，
//! 那条路够用；但真实部署的形态是"一台服务端服务多个项目"——
//! 每个项目（房间）都起一个进程、占一个端口，运维上不可行，
//! 而且端口是有限的、防火墙规则是按端口写的。
//!
//! # 关键的既有事实：这条路上**没有契约变更**
//!
//! 三对请求/响应（`JoinRoomRequest` / `PushOpsRequest` / `PullOpsRequest`）
//! **本来就带 `room_id`** —— 它从阶段 0 起就在契约里。因此"按房间分表"
//! 不需要改 `.proto`、不需要变更单：它只是**把契约里已有的字段用起来**。
//!
//! 这一点值得强调：早先 [`crate::net::handle_one_frame`] 拿到了 `room_id`
//! 却**忽略**它（整条连接默认就是那一个房间）。缺口不在契约，在实现。
//!
//! # 与权限的关系（这里有一条必须写清的边界）
//!
//! 本模块只做**调度**（把请求送到正确的房间），**不做鉴权**：
//! `room_id` 与 `actor` 仍然由客户端自报。这与 [`crate::net`] 的 G-52 是同一条边界 ——
//! 因此纪律不变：**只允许绑定回环地址**。
//!
//! 本模块额外提供的是**两条可见的上界**，因为"多房间"让"无界增长"从
//! 理论问题变成了现实问题：
//!
//! 1. [`RoomPolicy::max_rooms`]：房间数上限。没有它，任何人反复用新 `room_id`
//!    连接就能让服务端的内存无限增长 —— 那是拒绝服务，不是"缺少优化"；
//! 2. **按需创建**（[`RoomPolicy::create_on_demand`]）：默认开启（否则第一个客户端
//!    永远进不去），但可以关掉，让"房间必须预先由管理员创建"成为一种选择。
//!
//! # 未做：空闲房间回收
//!
//! 房间状态目前**只增不减**（`max_rooms` 到顶之后新房间会被拒绝，但旧房间
//! 不会被释放）。正确做法需要"房间的持久化 op 流"作为兜底 ——
//! 回收 = 从内存里丢掉 + 下次需要时从 op 流重放重建。持久化在
//! `crates/server/src/storage.rs` 已经有了，但**接线**（把 `PersistentRoom`
//! 接进本模块）还没做，登记在 G-53。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use draftlink_model::Project;

use crate::error::{SyncError, SyncResult};
use crate::room::ClientRoom;

/// 房间创建与容量策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomPolicy {
    /// 房间数上限。
    ///
    /// **必须有限**：任何人都能用一个新的 `room_id` 触发一次房间创建，
    /// 没有上界就是"连接即内存增长"。
    pub max_rooms: usize,
    /// 是否允许"首个 join 自动创建房间"。
    ///
    /// 默认 `true`：否则客户端必须先由管理员建房间才能进 —— 而本阶段
    /// 没有管理接口，那等于谁都进不去。关掉它用于"房间必须预先存在"的部署。
    pub create_on_demand: bool,
}

impl Default for RoomPolicy {
    fn default() -> Self {
        Self {
            // 1024：一个三人项目一个房间，1024 个并发项目对一个自建协作服务
            // 是远超实际需求的量级；而它把"连接即增长"钉在一个可审计的数上。
            max_rooms: 1024,
            create_on_demand: true,
        }
    }
}

impl RoomPolicy {
    /// 只允许预先创建的房间（不允许自动创建）。
    #[must_use]
    pub const fn pre_created_only() -> Self {
        Self {
            max_rooms: 1024,
            create_on_demand: false,
        }
    }

    /// 指定房间数上限。
    #[must_use]
    pub const fn with_max_rooms(max_rooms: usize) -> Self {
        Self {
            max_rooms,
            create_on_demand: true,
        }
    }
}

/// 多房间注册处。
///
/// 内部是"房间 id → 房间"的映射；每个房间一把锁，
/// 于是**不同房间之间不互相阻塞**（这是多房间相对于"一把大锁"的全部意义）。
#[derive(Debug)]
pub struct RoomRegistry {
    rooms: BTreeMap<String, Arc<Mutex<ClientRoom>>>,
    policy: RoomPolicy,
    /// 新建房间时用的工程模板（房间的起始 Project）。
    template: Project,
}

impl RoomRegistry {
    /// 新建（空注册处）。
    #[must_use]
    pub fn new(template: Project, policy: RoomPolicy) -> Self {
        Self {
            rooms: BTreeMap::new(),
            policy,
            template,
        }
    }

    /// 预先创建一个房间（`create_on_demand = false` 的部署必须用这个）。
    ///
    /// 已存在时返回 `false`（幂等，不覆盖 —— 覆盖等于丢掉房间里已有的 op）。
    pub fn pre_create(&mut self, room_id: &str) -> SyncResult<bool> {
        if self.rooms.contains_key(room_id) {
            return Ok(false);
        }
        if self.rooms.len() >= self.policy.max_rooms {
            return Err(SyncError::Backend {
                message: format!(
                    "房间数已达上限 {}，拒绝创建「{room_id}」",
                    self.policy.max_rooms
                ),
            });
        }
        self.rooms.insert(
            room_id.to_string(),
            Arc::new(Mutex::new(ClientRoom::new(
                room_id.to_string(),
                self.template.clone(),
            ))),
        );
        Ok(true)
    }

    /// 房间数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.rooms.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rooms.is_empty()
    }

    /// 房间 id 列表（升序，确定性）。
    #[must_use]
    pub fn room_ids(&self) -> Vec<String> {
        self.rooms.keys().cloned().collect()
    }

    /// 取（或按策略创建）一个房间的句柄。
    ///
    /// # 锁的层次（这里的顺序是刻意的）
    ///
    /// 1. 先拿**注册处**的锁（在外面那层 `Mutex`，由 [`MultiRoom`] 持有）；
    /// 2. 克隆出房间的 `Arc`，**立刻释放注册处锁**（作用域结束）；
    /// 3. 再去拿**房间**的锁。
    ///
    /// 因此永远不存在"持有注册处锁的同时等服务端房间锁"的情形 ——
    /// 那正是 B-38 那类死锁的成因（锁的持有范围超出它该管的范围）。
    pub fn resolve(
        rooms: &mut BTreeMap<String, Arc<Mutex<ClientRoom>>>,
        policy: RoomPolicy,
        template: &Project,
        room_id: &str,
    ) -> SyncResult<Arc<Mutex<ClientRoom>>> {
        if let Some(existing) = rooms.get(room_id) {
            return Ok(Arc::clone(existing));
        }
        if !policy.create_on_demand {
            return Err(SyncError::Backend {
                message: format!(
                    "房间「{room_id}」不存在，且本服务端不允许自动创建（create_on_demand = false）"
                ),
            });
        }
        if rooms.len() >= policy.max_rooms {
            return Err(SyncError::Backend {
                message: format!(
                    "房间数已达上限 {}，拒绝自动创建「{room_id}」。\
                     没有这个上界的话，任何人反复用新 room_id 连接就能让内存无限增长",
                    policy.max_rooms
                ),
            });
        }
        let room = Arc::new(Mutex::new(ClientRoom::new(
            room_id.to_string(),
            template.clone(),
        )));
        rooms.insert(room_id.to_string(), Arc::clone(&room));
        Ok(room)
    }
}

/// 线程安全的多房间服务端（`Arc` 里面是注册处）。
#[derive(Debug)]
pub struct MultiRoom {
    inner: Arc<Mutex<RoomRegistry>>,
}

impl MultiRoom {
    /// 新建。
    #[must_use]
    pub fn new(registry: RoomRegistry) -> Self {
        Self {
            inner: Arc::new(Mutex::new(registry)),
        }
    }

    /// 取一个房间的句柄（不存在则按策略创建）。
    ///
    /// 返回的 `Arc<Mutex<ClientRoom>>` 就是"我可以独占这个房间一会儿"的凭据。
    pub fn room(&self, room_id: &str) -> SyncResult<Arc<Mutex<ClientRoom>>> {
        // 1) 拿注册处锁。
        let mut guard = lock_registry(&self.inner);
        // 2) 解析房间，并**在同一个作用域里**把需要的东西复制出来。
        let policy = guard.policy;
        let template = guard.template.clone();
        let room = RoomRegistry::resolve(&mut guard.rooms, policy, &template, room_id)?;
        // 3) `guard` 在这里 drop —— 注册处锁**在拿到房间锁之前**就释放了。
        drop(guard);
        Ok(room)
    }

    /// 房间数（诊断）。
    #[must_use]
    pub fn room_count(&self) -> usize {
        lock_registry(&self.inner).len()
    }

    /// 房间 id 列表（诊断，升序）。
    #[must_use]
    pub fn room_ids(&self) -> Vec<String> {
        lock_registry(&self.inner).room_ids()
    }

    /// 预先创建一个房间。
    pub fn pre_create(&self, room_id: &str) -> SyncResult<bool> {
        lock_registry(&self.inner).pre_create(room_id)
    }

    /// 共享句柄（供 `serve_multi` 起连接线程）。
    #[must_use]
    pub fn share(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl Clone for MultiRoom {
    fn clone(&self) -> Self {
        self.share()
    }
}

/// 拿注册处锁（中毒时继续用：见 `net.rs` 里同一条取舍的说明）。
fn lock_registry(inner: &Arc<Mutex<RoomRegistry>>) -> MutexGuard<'_, RoomRegistry> {
    match inner.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 拿房间锁（同样中毒即恢复）。
pub fn lock_room(room: &Arc<Mutex<ClientRoom>>) -> MutexGuard<'_, ClientRoom> {
    match room.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests;
