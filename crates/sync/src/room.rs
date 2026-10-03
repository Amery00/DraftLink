//! 房间：服务端的**权威副本** + 可回放审计流（WS2-05 的占位与 §5.3 取证包的基础）。
//!
//! # 这个类型的定位
//!
//! 它是"世界真相"的持有者：所有 op 的到达顺序可能有千万种，但房间应用它们的顺序
//! 是**唯一一条**（按到达顺序追加），并且**全部记录在案**。于是：
//!
//! - [`ClientRoom::replay`] 可以从审计流重放出任意历史时刻的状态（取证包的基础）；
//! - [`ClientRoom::audit`] 是"谁在什么时候改了什么"的唯一书面答案（§5.3）；
//! - 客户端的乐观状态与服务端权威状态可以**逐字段对比**（收敛判定的服务端口径）。
//!
//! # 为什么审计流要记"接受"与"被暂缓"两种
//!
//! 只记"成功应用"的 op，事后就无法回答"为什么这条改动没生效"。
//! 被暂缓的 op（目标还没到）**同样进日志**，并标注它当时的处置 ——
//! 这样重放时能看到完整因果，而不是一条断掉的链。
//!
//! # 权限（WS2-05）：**权威侧真的会拒绝**
//!
//! 早先这里写的是"阶段 0/B0 不拦截任何写入，但每一次『本可拦截而没拦』都要留痕"。
//! 那句话有两个问题，都在第 67 轮被量出来：
//!
//! 1. **留痕不是门禁**：任何能连上端口的人都可以把结构编辑推进权威副本，
//!    审计只记下"它发生了"；
//! 2. 更糟的是**这一列本身是假的**：[`ClientRoom::join`] 给每个成员都发
//!    [`Role::default`]（`Editor`），因此 `role` 恒为 `editor`、`write_allowed`
//!    恒为 `true` —— 一条永远为真的记录比没有记录更危险（G-61 那一族）。
//!
//! 现在的语义：权威侧持有 [`RolePolicy`]（actor → [`Grant`]：产品角色 + 范围），
//! 每次推送**逐条**走同一个 [`Grant::adjudicate`]（与客户端漏斗同一份矩阵），
//! 被拒的 op **一次都不碰内核**（不应用、不进 `seen`/`applied`），
//! 并且拒绝**可见**：带上可操作的理由进 `repairs`、opId 进 `refused`、
//! 审计流里记一条 `Refused`。
//!
//! 三条边界（都有判据/文档，且不是"以后再说"）：
//! - **演示模式权威侧不知道**：它是会话状态（见 [`Grant`] 的说明）；
//! - **角色是配置给的，不是客户端自报的**（身份凭证见 G-52）；
//! - **重放已生效历史不走裁决**（[`ClientRoom::replay_accepted`]）：
//!   今天的政策不许改写昨天的历史 —— 否则收紧角色会让重启后的权威副本**丢掉**
//!   那些当年合法生效的编辑（那是数据丢失，不是权限收紧）。

use std::collections::{BTreeMap, BTreeSet};

use draftlink_model::{LogicalClock, Op, OpKey, OpStatus, Project, RepairNotice, TimelineStore};
use serde::{Deserialize, Serialize};

use crate::credentials::CredentialStore;
use crate::error::{SyncError, SyncResult};
use crate::governance::{refusal_notice, Grant, RolePolicy};
use crate::message::{
    JoinRoomRequest, JoinRoomResponse, PresenceUpdateRequest, PresenceUpdateResponse,
    PullOpsRequest, PullOpsResponse, PushOpsRequest, PushOpsResponse,
};
use crate::presence::PresenceRelay;
use crate::transport::Backend;

/// 房间成员的角色（**权威侧粗粒度门禁**，WS2-05）。
///
/// 它是**产品角色的投影**（[`GovernanceRole::membership`]：主持人/剪辑师/助理 →
/// `Editor`，效果师/观众 → `Viewer`），在审计流里回答"这个人当时算不算能写"。
///
/// ⚠️ **它不是权限的真相源**：真正决定"能写什么"的是权威侧的角色台账
/// [`RolePolicy`]（五角色矩阵 + 助理范围），而 `Role` 只是它的一列投影。
/// 早先这里的文档写的是"只记录、不拦截"—— 那句话当时是实话，
/// 但它描述的是一个**可以推任意结构编辑进权威副本**的服务端（见 G-86）：
/// 留痕不是门禁，`write_allowed` 恒为 `true`（因为 [`ClientRoom::join`] 给每个人
/// 都发默认角色）更是把这一列变成了摆设。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Role {
    /// 只读观察者。
    Viewer,
    /// 可编辑。
    ///
    /// 默认给 Editor：阶段 0/B0 的目标是"打开就能剪"。默认 Viewer 会让每个新成员
    /// 都要人工提权一次，而权限矩阵还不存在，只能人工口口相传。
    #[default]
    Editor,
    /// 可编辑 + 可管理成员与工程设置。
    Owner,
}

impl Role {
    /// 该角色是否允许写。
    #[must_use]
    pub const fn can_write(self) -> bool {
        matches!(self, Self::Editor | Self::Owner)
    }

    /// 稳定的字符串名（审计日志用）。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Editor => "editor",
            Self::Owner => "owner",
        }
    }
}

/// 房间成员。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    /// actor（设备级 id）。
    pub actor: String,
    /// 角色。
    pub role: Role,
    /// 客户端版本（诊断与支持矩阵用）。
    pub client_version: String,
    /// 协议版本。
    pub protocol_version: String,
    /// 加入时的逻辑时钟（**不是** wall clock，WS2-01）。
    pub joined_at: LogicalClock,
}

/// 审计条目：**append-only**，一经写入不修改。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// 房间 id。
    pub room_id: String,
    /// 该 op 属于哪个 actor 的推送。
    pub pushed_by: String,
    /// 推送时的服务端序号（从 1 递增）。它**不是**逻辑时钟，只表示"第几次推送"。
    pub server_seq: u64,
    /// op。
    pub op: Op,
    /// 服务端当时的处置。
    pub status: OpStatus,
    /// 该 actor 的角色。
    pub role: Role,
    /// **权限裁决的结果**：`false` = 这条 op 因权限被拒（它**没有**生效）。
    ///
    /// 早先这里的文档写的是"为 `false` 时表示『本可拦截但因权限矩阵为空而未拦』"。
    /// 那是一个**永远不成立**的条件描述：成员角色由 `join` 硬编码为 `Editor`，
    /// 所以这一列恒为 `true`。现在它逐条反映真实裁决（见模块文档）。
    pub write_allowed: bool,
    /// 服务端产生的修复项（原样透传给客户端，绝不静默）。
    pub repairs: Vec<RepairNotice>,
}

/// 推送结果（服务端口径，比 wire 的 `PushOpsResponse` 多一份"逐条处置"）。
#[derive(Clone, Debug, PartialEq)]
pub struct PushOutcome {
    /// wire 响应。
    pub response: PushOpsResponse,
    /// 逐条 op 的处置（键是幂等键 `(actor, seq)`）。
    pub statuses: BTreeMap<OpKey, OpStatus>,
}

/// 房间：权威副本 + 审计流 + 成员表。
#[derive(Clone, Debug)]
pub struct ClientRoom {
    /// 房间 id。
    pub room_id: String,
    /// 权威时间线。
    pub store: TimelineStore,
    /// 审计流（append-only）。
    audit: Vec<AuditEntry>,
    /// 成员（按 actor 有序）。
    members: BTreeMap<String, Member>,
    /// 服务端推送序号。
    server_seq: u64,
    /// 已应用过的 op（按 (actor, seq) 去重；**不含**被暂缓的）。
    applied: BTreeSet<OpKey>,
    /// 一次补发最多返回多少条（CHG-2026-001）。
    ///
    /// 见 [`DEFAULT_BACKFILL_LIMIT`] 与 [`MAX_BACKFILL_LIMIT`] 的说明。
    /// 放在房间上（而不是全局常量）是为了让判据能用**小页面**在少量 op 上
    /// 把"分页 + 循环补齐"这条机制测出来 —— 否则要造 8192 条 op 才能碰到边界。
    backfill_limit: usize,
    /// Presence 扇出表（CHG-2026-002）。
    ///
    /// # 它为什么**不属于**权威状态
    ///
    /// 这张表不进审计流、不进状态指纹、不落盘（见 `presence.rs` 的边界表）：
    /// 它是**易失的观测数据**，重启后为空是正确的（没有人正在移动光标）。
    /// 把它当权威状态会立刻产生一个荒谬结论：一份"谁在什么时候把光标放在哪"
    /// 的永久记录 —— 那既没有产品价值，又是隐私负担。
    presence: PresenceRelay,
    /// 权威侧的角色台账（谁能在本房间做什么）。
    ///
    /// 见模块文档：**它是权限的真相源**，`Member::role` 只是它的投影。
    /// 默认 = 所有人剪辑师 ⇒ 接上裁决不改变既有行为。
    policy: RolePolicy,
    /// 权威侧的**凭证台账**（谁能以哪个 actor 的身份入室；CHG-2026-007）。
    ///
    /// 默认 = 空台账 + 不强制 ⇒ 行为与协议 0.6.0 之前逐字相同。
    credentials: CredentialStore,
}

/// 一次补发默认返回的最大条数（CHG-2026-001）。
///
/// **取值依据**：每条约 125–127 字节（实测），8192 条 ≈ 1.0 MB，
/// 是 [`crate::net::MAX_FRAME_BYTES`] 的 **1/16** —— 留出足够余量让将来 op 变大
/// （加字段、加属性）而不必再改协议；同时把 13.2 万条的补发压到 17 轮往返。
pub const DEFAULT_BACKFILL_LIMIT: usize = 8_192;

/// 一次补发允许返回的上限（CHG-2026-001）。
///
/// **取值依据**：65536 条 ≈ 8.3 MB，**恰好是帧上限的一半** —— 另一半留给同帧可能
/// 携带的 `snapshot`，以及"编码尺寸估算偏小"的安全余量。
/// 这一条由判据钉住（`networked_long_run` 里实测该条数的编码尺寸 ≤ 帧上限的一半）。
pub const MAX_BACKFILL_LIMIT: usize = 65_536;

impl ClientRoom {
    /// 新建房间（服务端自己是一个 actor：`@server`，它的本地时钟不参与业务）。
    #[must_use]
    pub fn new(room_id: impl Into<String>, project: Project) -> Self {
        Self::with_backfill_limit(room_id, project, DEFAULT_BACKFILL_LIMIT)
    }

    /// 新建房间，并指定一次补发的条数上界（判据用它造小页面）。
    ///
    /// `limit` 会被夹到 `1..=[`MAX_BACKFILL_LIMIT`]`：**0 或超大值都不是"无限"**，
    /// 而是被夹到边界 —— 帧上限是硬约束，不能靠调用方自觉。
    #[must_use]
    pub fn with_backfill_limit(room_id: impl Into<String>, project: Project, limit: usize) -> Self {
        let room_id = room_id.into();
        Self {
            store: TimelineStore::new(project, SERVER_ACTOR),
            room_id,
            audit: Vec::new(),
            members: BTreeMap::new(),
            server_seq: 0,
            applied: BTreeSet::new(),
            backfill_limit: limit.clamp(1, MAX_BACKFILL_LIMIT),
            presence: PresenceRelay::new(),
            // 默认台账 = 所有人剪辑师：**这一行是"接上权限不改变既有行为"的全部实现**。
            policy: RolePolicy::default(),
            // 默认凭证台账 = 空 + 不强制：**这一行是"接上凭证不改变既有行为"的全部实现**。
            credentials: CredentialStore::open(),
        }
    }

    /// 换掉凭证台账（builder；服务端启动参数用）。
    #[must_use]
    pub fn with_credentials(mut self, credentials: CredentialStore) -> Self {
        self.credentials = credentials;
        self
    }

    /// 当前的凭证台账（只读；启动自述与诊断用）。它**不提供**任何读取口令/摘要的接口。
    #[must_use]
    pub fn credentials(&self) -> &CredentialStore {
        &self.credentials
    }

    /// 换掉角色台账（builder；见 [`RolePolicy`] 为什么不可运行期变更）。
    ///
    /// 典型用法（服务端）：`ClientRoom::new(..).with_role_policy(policy)`。
    #[must_use]
    pub fn with_role_policy(mut self, policy: RolePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// 当前的角色台账（只读）。
    #[must_use]
    pub fn role_policy(&self) -> &RolePolicy {
        &self.policy
    }

    /// 某个 actor 此刻的授权（诊断与审计用）。
    #[must_use]
    pub fn grant_of(&self, actor: &str) -> &Grant {
        self.policy.grant_of(actor)
    }

    /// 当前的一次补发条数上界。
    #[must_use]
    pub const fn backfill_limit(&self) -> usize {
        self.backfill_limit
    }

    /// 审计流（只读）。
    #[must_use]
    pub fn audit(&self) -> &[AuditEntry] {
        &self.audit
    }

    /// 审计流长度。
    #[must_use]
    pub fn audit_len(&self) -> usize {
        self.audit.len()
    }

    /// 成员表（只读）。
    #[must_use]
    pub fn members(&self) -> &BTreeMap<String, Member> {
        &self.members
    }

    /// 已应用 op 的幂等键集合（诊断用）。
    #[must_use]
    pub fn applied_keys(&self) -> &BTreeSet<OpKey> {
        &self.applied
    }

    /// 加入房间（幂等：重复加入只更新版本信息，不重置状态）。
    ///
    /// 返回 `recent_ops` = 客户端 `have` 之后的缺失 op，**至多
    /// [`Self::backfill_limit`] 条**（按审计顺序取前 N 条）。**只补发缺失部分**是
    /// 断线重连的核心：客户端不必重下整份历史，服务端也不必重算。
    ///
    /// # ⚠️ 上界是契约的一部分（CHG-2026-001 / 协议 0.2.0）
    ///
    /// 早先这里是"**全部**缺失 op"，于是长会话重连会撞上帧上限
    ///（实测约 132,364 条 = 16,777,278 字节 > `MAX_FRAME_BYTES` = 16 MiB）——
    /// 那一刻客户端**一条也拿不到**（"重连之后项目空了"）。
    ///
    /// 现在按 `backfill_limit` 截断，并由 [`JoinRoomResponse::has_more`] **显式**
    /// 告诉客户端"这只是第一页"。**消费者必须循环到 `has_more == false`**；
    /// 这一点写进了字段文档与契约变更单，因为"静默截断"是不可接受的
    ///（客户端分不出"补发完了"与"被截断了"）。
    pub fn join(&mut self, request: &JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        if request.room_id != self.room_id {
            return Err(SyncError::RoomMismatch {
                expected: self.room_id.clone(),
                actual: request.room_id.clone(),
            });
        }
        // ① 身份（CHG-2026-007）：**必须发生在登记成员之前**。
        //
        // 顺序不是风格问题：失败时若已经写了 `members`，就会留下一个"有角色、没凭证"
        // 的成员项 —— 而那正是权限台账最怕的状态（下一次推送会按这个角色放行）。
        // 被拒时返回一条**只带理由**的响应（不带快照、不带 op、不登记成员）。
        if let Err(reason) = self.credentials.check(&request.actor, &request.credential) {
            return Ok(JoinRoomResponse {
                room_id: self.room_id.clone(),
                protocol_version: draftlink_proto::PROTOCOL_VERSION.trim().to_string(),
                // 占位工程：客户端**必须**先看 `refused_reason` 再决定要不要用它
                // （见 `wire::join_response_from_wire` 的说明）。
                snapshot: Project::empty(self.room_id.clone(), "（入室被拒，无快照）"),
                recent_ops: Vec::new(),
                has_more: false,
                supports_presence: false,
                refused_reason: reason,
            });
        }
        let clock = self.store.clock.clone();
        // 成员的身份来自**权威侧的台账**；`role` 是它的粗粒度投影。
        // 早先这里硬编码 `Role::default()`，于是每个成员都是 Editor ——
        // 审计流里的 `role`/`write_allowed` 两列因此恒为 `editor`/`true`。
        let grant = self.policy.grant_of(&request.actor).clone();
        self.members.insert(
            request.actor.clone(),
            Member {
                actor: request.actor.clone(),
                role: grant.role().membership(),
                client_version: request.client_version.clone(),
                protocol_version: request.protocol_version.clone(),
                joined_at: clock,
            },
        );

        let have: BTreeSet<OpKey> = request.have.iter().cloned().collect();
        let missing = self.missing_ops(&have);
        // 按审计顺序取前 N 条：**顺序即权威顺序**，因此"取前 N 条"是一个确定的切片，
        // 客户端只要把自己已有的键并入 `have` 再拉下一页，就必然向前推进、不会漏 op。
        let limit = self.backfill_limit;
        let has_more = missing.len() > limit;
        let recent_ops: Vec<Op> = missing.into_iter().take(limit).collect();

        Ok(JoinRoomResponse {
            room_id: self.room_id.clone(),
            protocol_version: draftlink_proto::PROTOCOL_VERSION.trim().to_string(),
            snapshot: self.store.timeline.project.clone(),
            recent_ops,
            has_more,
            // CHG-2026-002：本房间实现了 presence 通道，因此**显式**置位。
            // 客户端只有看到 `true` 才允许发标签 4 —— 对旧服务端发标签 4 会被
            // 判为"不认识的帧"而**终止连接**（见 `net.rs` 的模块说明）。
            supports_presence: true,
            // 走到这里说明入室检查通过了（CHG-2026-007）。
            refused_reason: String::new(),
        })
    }

    /// `have` 之外的、**已生效**的 op，按审计顺序（= 权威顺序）排列。
    fn missing_ops(&self, have: &BTreeSet<OpKey>) -> Vec<Op> {
        self.audit
            .iter()
            .filter(|entry| entry.status == OpStatus::Applied)
            .map(|entry| entry.op.clone())
            .filter(|op| !have.contains(&op.key()))
            .collect()
    }

    /// 推送 op：**逐条裁决**、逐条应用、逐条记账，回复被接受的 opId、被拒的 opId 与修复项。
    ///
    /// **同一批里的顺序就是权威顺序**：客户端推送的顺序会被原样记入审计流，
    /// 因此 `replay` 能精确重建。
    ///
    /// # 裁决跑在**动任何东西之前**（顺序是契约的一部分）
    ///
    /// 被权限拒绝的 op **一次都不碰内核**：不调 `TimelineStore::apply`，
    /// 因此不进 `seen`、不进 `applied`、不改状态指纹、不进暂缓队列。
    /// "拒绝了但改了一半"是最坏的一种拒绝 —— 它让"我有没有权限"这个问题
    /// 变成"我改了一半，不知道哪一半生效了"。
    pub fn push(&mut self, request: &PushOpsRequest) -> SyncResult<PushOutcome> {
        if request.room_id != self.room_id {
            return Err(SyncError::RoomMismatch {
                expected: self.room_id.clone(),
                actual: request.room_id.clone(),
            });
        }
        // 本批次的授权：按 actor 取一次（台账不可变，因此批内不会变）。
        // `role` 是它的**粗粒度投影** —— 只是审计流里那一列，不是门禁本身。
        let grant = self.policy.grant_of(&request.actor).clone();
        let role = grant.role().membership();

        // ⓪ **入室前置**（CHG-2026-007）：受凭证保护的 actor 必须**已经加入过**。
        //
        // 为什么这一条不能省：协议里 push 自己带 `actor`，服务端并不要求先 join ——
        // 于是"只在 join 检查凭证"等于只守住了一扇门，而围墙上有洞：
        // 任何人可以跳过 join 直接推 op（甚至冒充一个配了口令的 actor）。
        // 这里因此要求"要么不受保护，要么当初带着正确凭证进来过"。
        //
        // 拒绝的方式与权限拒绝**完全相同**（进 `refused` + 带理由的 `repairs`）：
        // 发起端必须看到"为什么没生效"，而且不能挂在待确认队列里。
        if self.credentials.requires_admission(&request.actor)
            && !self.members.contains_key(&request.actor)
        {
            let verdict = crate::governance::Verdict::Refused {
                reason: format!(
                    "actor `{}` 配了身份凭证，必须先**带着凭证加入房间**才能推送 —— \
                     这条请求没有对应的入室记录（`room_id` 必须一致；重连后要重新加入）",
                    request.actor
                ),
            };
            let mut repairs = Vec::new();
            let mut refused = Vec::new();
            let mut statuses = BTreeMap::new();
            for op in &request.ops {
                let notice = crate::governance::refusal_notice(op.id.clone(), &verdict);
                self.server_seq = self.server_seq.saturating_add(1);
                self.audit.push(AuditEntry {
                    room_id: self.room_id.clone(),
                    pushed_by: request.actor.clone(),
                    server_seq: self.server_seq,
                    op: op.clone(),
                    status: OpStatus::Refused,
                    role,
                    write_allowed: false,
                    repairs: vec![notice.clone()],
                });
                repairs.push(notice);
                refused.push(op.id.clone());
                statuses.insert(op.key(), OpStatus::Refused);
            }
            return Ok(PushOutcome {
                response: PushOpsResponse {
                    accepted: Vec::new(),
                    refused,
                    repairs,
                },
                statuses,
            });
        }

        let mut accepted = Vec::new();
        let mut refused = Vec::new();
        let mut repairs = Vec::new();
        let mut statuses = BTreeMap::new();

        for op in &request.ops {
            // ① 先裁决。拒绝时不碰内核，只记审计 + 让拒绝可见。
            let verdict = grant.adjudicate(&self.store.timeline, &op.kind);
            if !verdict.is_allowed() {
                let notice = refusal_notice(op.id.clone(), &verdict);
                self.server_seq = self.server_seq.saturating_add(1);
                self.audit.push(AuditEntry {
                    room_id: self.room_id.clone(),
                    pushed_by: request.actor.clone(),
                    server_seq: self.server_seq,
                    op: op.clone(),
                    // `Refused` = "重试也不会成立"（在角色不变的前提下确实如此）。
                    // 与内核自己的 `Refused` 用同一个状态，是因为**客户端侧的处置相同**
                    //（移出待确认 + 记一条可见原因）；两者的区别在审计流里看得见：
                    // 权限拒绝带 `write_allowed: false`，而且它的**理由规则名**是
                    // `permission_refused`（内核的拒绝是别的规则名）。
                    status: OpStatus::Refused,
                    role,
                    write_allowed: false,
                    repairs: vec![notice.clone()],
                });
                repairs.push(notice);
                refused.push(op.id.clone());
                statuses.insert(op.key(), OpStatus::Refused);
                continue;
            }

            let (status, produced) = self.record_pushed(&request.actor, op, role);
            match status {
                OpStatus::Applied => accepted.push(op.id.clone()),
                // 幂等命中：仍然回复"已接受" —— 否则客户端会永远不敢把这条意图
                // 标为已确认，于是"重连后 pending 归零"这条判据永远达不到。
                //
                // ⚠️ **判据必须是"服务端裁决过它"，不是"它曾经生效过"**（这里踩过一个
                // 真实的并发缺陷，见 B-44）。`Duplicate` 有两个来源，而它们的处置相同：
                //
                // ① 同一条 op 重复投递 —— 键已在 `applied` 里；
                // ② 这条 op 想做的是**已经做过的事** —— 重复删除同一个片段、
                //    在 LWW 竞争中败给一条更新的同字段写入。它的键**从未进过
                //    `applied`**（状态本来就是它想要的样子，没有任何字段被改写）。
                //
                // 第一版只判 `self.applied.contains(&op.key())`，于是第 ② 类被漏掉：
                // 服务端裁决过了、审计流里也有它，却**不回复接受**，客户端于是把它
                // 永远留在待确认队列里 —— 界面上表现为"我这次编辑一直没被确认"，
                // 而 B1 判据里的"零阻塞"在真实并发下直接不成立。
                //
                // 为什么 `seen` 是对的判据：`apply` 在**处理之前**就落 `seen`，只有
                // "因目标不存在而被暂缓"的那一类会把它撤回（见 `TimelineStore::apply`）。
                // 因此 `seen` 恰好等于"服务端已经就这条 op 作出裁决"。
                OpStatus::Duplicate => {
                    if self.store.seen.contains(&op.key()) {
                        accepted.push(op.id.clone());
                    }
                }
                // 被暂缓：**不**回复接受（客户端应保持它待确认），但照样记审计。
                //
                // 终局拒绝（`Refused`）同样**不**回复接受 —— 它没有生效。区别在审计流里：
                // `Rejected` 是"还在等依赖"，`Refused` 是"重试也不会成立"，事后的取证
                // 必须能分开这两件事（否则"改了没反应"到底是等还是被拒就无从判断）。
                OpStatus::Rejected => {}
                // 但**终局拒绝必须单独回传**（CHG-2026-003）：它既不进 `accepted`，
                // 也**不会**随补发回来（补发只取生效过的 op，否则会变成每轮重发同一条
                // 永远不生效的 op 的永动机）。少了这一句，发起端的待确认队列永久不归零 ——
                // 而它连"为什么"都拿不到（B-51）。
                OpStatus::Refused => refused.push(op.id.clone()),
            }
            repairs.extend(produced);
            statuses.insert(op.key(), status);
        }
        // 一批投递落定后重放暂缓队列（乱序到达的必需品）。
        let _ = self.store.drain_deferred();

        Ok(PushOutcome {
            response: PushOpsResponse {
                accepted,
                refused,
                repairs,
            },
            statuses,
        })
    }

    /// 应用一条 op 并记账（审计 + 幂等 + 内核应用），返回内核状态与它产出的修复项。
    ///
    /// 它是**推送路径与重放路径共用的那一半** —— 两条路径的差别只有"要不要先裁决"，
    /// 而"怎么应用、怎么记账"必须一模一样（抄两遍的话，重放出来的状态会在某个细节上
    /// 与推送路径不同，而那种差异只在重启后出现）。
    fn record_pushed(&mut self, actor: &str, op: &Op, role: Role) -> (OpStatus, Vec<RepairNotice>) {
        self.server_seq = self.server_seq.saturating_add(1);
        let outcome = self.store.apply(op);
        let status = outcome.status;
        if status == OpStatus::Applied {
            self.applied.insert(op.key());
        }
        let produced = outcome.repairs;
        self.audit.push(AuditEntry {
            room_id: self.room_id.clone(),
            pushed_by: actor.to_string(),
            server_seq: self.server_seq,
            op: op.clone(),
            status,
            role,
            // 走到这里说明**权限裁决放行了**（被拒的 op 根本到不了这个函数）。
            write_allowed: true,
            repairs: produced.clone(),
        });
        (status, produced)
    }

    /// **重放一条已经生效过的 op**（从盘上的审计流重建权威状态）。
    ///
    /// # 为什么它**不走**权限裁决（这是一条数据安全纪律，不是省事）
    ///
    /// 审计流里的 op 是**当年合法生效过**的。今天的政策收紧（例如把某人降为观众）
    /// 不许改写昨天的历史：如果重放也裁决，那么"降级 + 重启"会让权威副本**丢掉**
    /// 那些编辑 —— 而客户端盘上、服务端盘上都还有它们，只有内存里的权威状态少了
    /// 一段。那不是"权限变严格"，那是**数据丢失**（§5.2 的最高优先级）。
    ///
    /// 因此重放是一条**独立入口**，而不是"把 `push` 的 actor 换成别人"：
    /// 后者的语义是"这个人现在推了这些 op"，而重放的语义是"这些 op 已经发生过了"。
    pub fn replay_accepted(&mut self, op: &Op) {
        let role = self
            .members
            .get(op.actor())
            .map(|member| member.role)
            .unwrap_or_default();
        let _ = self.record_pushed(op.actor(), op, role);
    }

    /// 拉取缺失的 op（同样**至多 [`Self::backfill_limit`] 条**，CHG-2026-001）。
    ///
    /// # 读也要先入室（CHG-2026-007）
    ///
    /// 受凭证保护的 actor 若没有入室记录，这里返回 [`SyncError::Unauthenticated`] ——
    /// 也就是**拒绝并且断开**，而不是回一份空数据。
    ///
    /// 为什么"断"比"空"好：`PullOpsResponse` 里没有"被拒理由"这一列（本次变更只给
    /// `JoinRoomResponse` 加了它），回空数据会被客户端读成"服务端没有更多 op" ——
    /// 那正是"重连之后项目看起来空了"这个最贵形态。宁可让连接明确地断掉，
    /// 也不能给一份**看起来正常**的空历史。
    ///
    /// 为什么不给 `PullOpsResponse` 也加一个理由字段：本次变更的范围是"入室要凭证"，
    /// 而读通道的拒绝有一条更简单的表达（先入室）。真要让读也带回理由，那是下一张单。
    pub fn pull(&self, request: &PullOpsRequest) -> SyncResult<PullOpsResponse> {
        if request.room_id != self.room_id {
            return Err(SyncError::RoomMismatch {
                expected: self.room_id.clone(),
                actual: request.room_id.clone(),
            });
        }
        if self.credentials.requires_admission(&request.actor)
            && !self.members.contains_key(&request.actor)
        {
            return Err(SyncError::Unauthenticated {
                reason: format!(
                    "actor `{}` 配了身份凭证，必须先**带着凭证加入房间**才能读取 —— \
                     这条请求没有对应的入室记录（`room_id` 必须一致；重连后要重新加入）",
                    request.actor
                ),
            });
        }
        let have: BTreeSet<OpKey> = request.have.iter().cloned().collect();
        let missing = self.missing_ops(&have);
        let has_more = missing.len() > self.backfill_limit;
        let ops: Vec<Op> = missing.into_iter().take(self.backfill_limit).collect();
        let mut server_clock: BTreeMap<String, LogicalClock> = BTreeMap::new();
        for op in self.audit.iter().map(|e| &e.op) {
            let actor = op.actor().to_string();
            let entry = server_clock
                .entry(actor)
                .or_insert_with(|| op.id.clock.clone());
            if op.id.clock > *entry {
                *entry = op.id.clock.clone();
            }
        }
        Ok(PullOpsResponse {
            ops,
            server_clock: server_clock.into_values().collect(),
            has_more,
        })
    }

    /// 一次 presence 发布 + 扇出（CHG-2026-002）。
    ///
    /// # 它为什么**没有**副作用（而这是判据而不是口号）
    ///
    /// 这个方法只碰 `self.presence`，不碰 `store` / `audit` / `applied` / `members`。
    /// 因此"发一百帧光标之后房间分毫未动"这件事是**结构上**成立的，
    /// 判据（`tests.rs`）只是把它钉住 —— 而不是靠代码评审去保证。
    ///
    /// 也**不检查** `request.room_id` 是否等于本房间：路由已经由
    /// [`crate::net::frame_room_id`] 与服务端目录完成，在这里再判一次等于
    /// 第二处真相（而且两处的处置必然分叉）。
    pub fn presence_update(&mut self, request: &PresenceUpdateRequest) -> PresenceUpdateResponse {
        // 未入室的受保护 actor：**什么都拿不到、什么都不广播**（CHG-2026-007）。
        //
        // 这里刻意**不**报错（与 `pull` 不同）：presence 是**易失观测数据**，
        // 不影响任何权威状态；而报错会关掉整条连接，把"你还没入室"升级成
        // "网络断了"。代价是这一次静默 —— 因此判据必须钉住"未入室者拿不到
        // 任何别人的光标"，让"静默"被限定在"什么都没有"这一种结果上。
        if self.credentials.requires_admission(&request.actor)
            && !self.members.contains_key(&request.actor)
        {
            return PresenceUpdateResponse { frames: Vec::new() };
        }
        PresenceUpdateResponse {
            frames: self.presence.update(&request.actor, &request.frames),
        }
    }

    /// 某个 actor 离开时清掉它的光标（防"幽灵光标"）。
    pub fn presence_leave(&mut self, actor: &str) -> bool {
        self.presence.leave(actor)
    }

    /// 当前有多少个 actor 在广播光标。
    #[must_use]
    pub fn presence_len(&self) -> usize {
        self.presence.len()
    }

    /// **可回放审计流**：从头重放前 `up_to` 条审计记录，返回重放出的时间线状态指纹。
    ///
    /// 这是 §5.3 取证包的基础能力：现场给出的 `log` 必须能在本地**逐字节**重放出
    /// 同一个状态，否则"无法复现"就该被登记成取证能力缺陷（VS-06），而不是
    /// 当成偶发问题糊过去。
    ///
    /// `up_to = None` 表示重放到最新。
    #[must_use]
    pub fn replay(&self, up_to: Option<usize>) -> String {
        let limit = up_to.unwrap_or(self.audit.len()).min(self.audit.len());
        let mut store = TimelineStore::new(self.store.timeline.project.clone(), SERVER_ACTOR);
        for entry in self.audit.iter().take(limit) {
            let _ = store.apply(&entry.op);
        }
        let _ = store.drain_deferred();
        store.state_fingerprint()
    }

    /// 与当前权威状态一致的审计前缀长度（用于"审计可回放"自检）。
    ///
    /// 返回 `Some(n)` 表示"重放前 n 条就与当前状态一致"；
    /// 返回 `None` 表示**任何前缀都对不上** —— 那说明审计流不完整，
    /// 属于严重问题（审计不可回放 = 取证能力失效），调用方必须报告，不能忽略。
    #[must_use]
    pub fn replayable_prefix(&self) -> Option<usize> {
        let target = self.store.state_fingerprint();
        (0..=self.audit.len()).find(|&n| self.replay(Some(n)) == target)
    }
}

impl Backend for ClientRoom {
    fn handle_join(&mut self, request: JoinRoomRequest) -> SyncResult<JoinRoomResponse> {
        self.join(&request)
    }

    fn handle_push(&mut self, request: PushOpsRequest) -> SyncResult<PushOpsResponse> {
        Ok(self.push(&request)?.response)
    }

    fn handle_pull(&mut self, request: PullOpsRequest) -> SyncResult<PullOpsResponse> {
        self.pull(&request)
    }

    fn handle_presence(
        &mut self,
        request: PresenceUpdateRequest,
    ) -> SyncResult<PresenceUpdateResponse> {
        Ok(self.presence_update(&request))
    }

    /// 房间 id（后端自报，供 `TransportHub::advance` 构造补投请求）。
    ///
    /// 自报而不是让调用点传：填错会让补投的 op 被判 `RoomMismatch`
    /// 而**永久丢失**（见 `Backend::room_id` 的说明）。
    fn room_id(&self) -> Option<String> {
        Some(self.room_id.clone())
    }

    /// 这个 actor 是否受身份凭证保护（CHG-2026-007）。
    ///
    /// 权威侧的两个入口都用它：
    ///
    /// - **网络层**（`net::handle_one_frame`）用它决定"受保护的 actor 必须在这条连接上入过室"。
    ///   这才是**权威的门**：身份是**连接级**的事实，冒充者拿不到别人的连接。
    /// - **房间层**（本类型的 `push` / `pull`）也判一次，但它的范围是**房间级**的
    ///   （看 `members` 里有没有这个 actor，而不是"这条连接是不是他"）。它守的是
    ///   **进程内调用者**（L3 驱动、`SimClient`、将来的本地 API），以及"网络层被绕过"的情形；
    ///   它**不足以**单独作为网络侧的防线 —— 合法用户一旦入室，`members` 里就有了他，
    ///   另一个连接上的人自称他就不会被这一层拦住。两条一起才是完整的（判据分别覆盖两者）。
    fn requires_credential(&self, actor: &str) -> bool {
        self.credentials.requires_admission(actor)
    }
}

/// 服务端自己的 actor 标识。**不是**真实参与者：它只用于持有权威副本的本地时钟，
/// 因此与任何真实 actor 的 `(actor, seq)` 空间不重叠。
pub const SERVER_ACTOR: &str = "@server";

/// 服务端错误的便捷包装（把 [`SyncError::Backend`] 的用法收敛到一处）。
pub fn backend_error(message: impl Into<String>) -> SyncError {
    SyncError::Backend {
        message: message.into(),
    }
}
