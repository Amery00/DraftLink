# CHG-2026-008 · 批注（Comment）：新增 `SetComment` / `RemoveComment` 两种 op 与 `Comment` 消息（协议 0.6.0 → 0.7.0）

- **变更单编号**：CHG-2026-008
- **状态**：implemented（单作者环境按形式走完评审；见第 9 节）
- **作者**：@draftlink-core
- **三方评审**：内核 owner @draftlink-core · 平台 @draftlink-core · 客户端 @draftlink-core · 剪映适配 owner @draftlink-core（**本次明确"投影不改"**，见 §3）
- **关联 ADR**：无（不是架构取舍：设计文档 §7 的矩阵里"批注"这一列**早就存在**，缺的只是载体）
- **关联 PR**：本轮提交（`feat(model,sync,docs): 批注载体`）
- **关联缺陷 / 事故单**：**G-86 的 ②**（"批注/标记没有载体"）
- **开出日期**：2026-10-24
- **归档日期**：2026-10-24

---

## 1. 动机（为什么必须改）

a) **现在的契约在什么场景下不够用**：设计文档 §7 的五角色矩阵里**有一列叫"批注"**，
`crates/sync/src/governance.rs` 已经把它做成 `Capability::Comment`（五角色全开，含观众），
**但协议里没有任何"批注"载体**：`Operation` 里没有这种 op，`Project` 里没有这种数据。
于是这一列**只有裁决、没有执行点** —— 「观众可以批注」这句话在通路上不成立，
因为观众根本没有能发出去的批注 op。协作者栏 / 待办 / 批注（WS5-04）全部堆在这上面。

b) **不改的代价**：
- 矩阵里 6 列有 1 列**永远无法被满足**（G-86 因此长期 in-progress，不能说"权限矩阵逐项通过"）；
- 用户能做的"沟通"只剩口头或站外消息：**「这里留白太长」这句话没有地方可放**，
  而它恰恰是客户/制片参与剪辑时最常用的输入；
- 如果绕开契约去做（例如把批注塞进 `Clip.properties` 或效果意图的 `label`），代价更大：
  属性是 LWW 键值对、没有位置/跨度/待办态语义，而且**会被投影进交付物**（效果意图会变成占位片段）
  —— "客户提了一条意见"变成"客户在片子里加了一个片段"，那是产品级事故。

c) **为什么必须现在改**：B4 的收尾项里，"批注载体"是**不需要人、不需要真机**就能推进的最后一块
（其余是 G-12 证书、G-92 TLS、G-23/G-80 真机、G-48 人机验证）。它同时是 G-89 之后
矩阵里**唯一没有 op 载体**的那一列；越晚做，WS5-04 的 UI 就越是"对着空气设计"。

## 2. 变更内容

### 2.1 精确改动清单

| # | 文件 / 位置 | 改动类型 | 改动内容（前 → 后） |
|---|---|---|---|
| 1 | `proto/draftlink/timeline.proto` | 新增 message | 新增 `Comment`（`comment_id` / `text` / `at` / `duration` / `clip_id` / `resolved` / `last_write`） |
| 2 | `proto/draftlink/op.proto` | 新增 message | `SetCommentOp { Comment comment = 1 }`、`RemoveCommentOp { string comment_id = 1 }` |
| 3 | `proto/draftlink/op.proto` | 新增 oneof 成员 | `Op.oneof kind`：`SetCommentOp set_comment = 19`、`RemoveCommentOp remove_comment = 20`（17/18 已被效果意图占用，**不重排**） |
| 4 | `crates/model` `Comment` | 新增类型 | `crates/model/src/types.rs`：正文/位置/跨度/可选挂靠片段/待办态/LWW 时钟；**没有 `author` 字段**（作者 = `last_write.actor`，避免两处真相） |
| 5 | `crates/model` `Timeline` | 新增字段 | `comments: BTreeMap<String, Comment>` + `comment_tombstones: BTreeMap<String, LogicalClock>`；**两张表都进 `state_fingerprint()`** |
| 6 | `crates/model` apply | 新增规则 | 空 id / 空正文 ⇒ **终局拒绝**；负位置 / 负时长 ⇒ 夹到 0 且可见；写与删按逻辑时钟**全序决胜**、删除留墓碑（与效果意图同一套"LWW 元素集合"语义） |
| 7 | `crates/sync` governance | 映射一条 | `Operation::SetComment/RemoveComment` → `Capability::Comment`（矩阵那一列从"只有裁决"变成"有执行点"）；`affected_track` 返回 `None`（批注不绑定轨道，助理的范围不挡它） |
| 8 | `crates/sync` wire / op_json | 映射新增 | 两种 op 的 wire 编解码与 JSON 编解码（`.dlproj` / 取证包 / IPC 复用同一形状） |
| 9 | `crates/jianying` 投影 | **刻意不改** | 投影器**不读** `Timeline.comments`；"批注不进交付物"由逐字节判据盯着（见 §8） |
| 10 | `proto/draftlink/VERSION` | 版本号 | `0.6.0` → **`0.7.0`** |
| 11 | `versions.lock.toml` | 版本号 | `protocol_version` `0.6.0` → **`0.7.0`** |

### 2.2 语义变化（协同行为层面）

- **收敛性**：批注是 **LWW 元素集合** —— 写入与删除各带自己的逻辑时钟，按**时钟全序**决胜；
  "删一条还没写到的批注"**留下墓碑**（不是暂缓），因此结果与到达顺序无关。
  与效果意图（CHG-2026-006）**逐条同构**，不另立一套规则。
- **幂等性**：同一个 `(actor, seq)` 重复投递只生效一次（走既有 `seen` 去重，无新机制）。
- **合法性修复**：三条新修复规则**全部可见**（`RepairNotice`）——
  `comment_negative_at` / `comment_negative_duration`（夹到 0）、
  `comment_lww_overwrite`（更新覆盖旧的）、`comment_removed`（删除留痕）、
  `comment_written`（写入留账）；被更新的写入挡下来时用既有的 `superseded_notice`（同样可见）。
  空正文/空 id 是**终局拒绝**（`Refused`），理由写清"这里不会替它编一句"。
- **时间量语义**：位置与跨度都是 `Rational` 微秒，**不引入浮点**（`clippy::float_arithmetic = "deny"` 照旧）。
- **投影语义**：**零变化**。批注不是"交付内容"，投影器不读它；
  这条边界用**逐字节判据**钉住（§7 的"生成物同步"与 §8 的"新增判据"）。

## 3. 影响面清单（五端逐一确认，不许写"应该没问题"）

| 端 | 是否受影响 | 具体影响与所需改动 | 负责人确认 |
|---|---|---|---|
| **客户端**（`apps/desktop`、`packages/ui`） | 是（**仅数据层**） | `.dlproj` 的 op 编解码新增两种形状（`project_file.rs` 的 `op_to_json`）；**UI 入口本轮不做**（G-86 剩项：协作者栏 / 待办 / 批注面板属 WS5-04 的前端工作） | @draftlink-core |
| **服务端**（`crates/server`） | **否（代码不改）** | 推送入口早已逐条走 `Grant::adjudicate`（第 67 轮），新 op 自动被同一份矩阵裁决；**批注对观众放行**是矩阵的结果，不是服务端的特例 | @draftlink-core |
| **SimClient**（`tools/simclient`） | **否** | 它只走通用 op 通道，没有按 op 种类分支的代码 | @draftlink-core |
| **投影器**（`crates/jianying`） | **否（刻意）** | 不读 `comments`；新增一条逐字节判据证明"加不加批注，草稿完全相同" | @draftlink-core |
| **存量工程**（`.dlproj`） | 是（**向后兼容**） | 旧工程没有批注 ⇒ 重放结果逐字节不变（`comments` 字段 `serde(default)`）；含批注的新工程被**旧版本**打开时：op 流里出现未知 `kind` ⇒ **显式拒绝**（`op.kind 未知`），不是静默丢数据 | @draftlink-core |

补充：

- **协同运行时**（`crates/sync`）：新 op 走既有队列/补发/审计通路；权限拒绝照旧可见（`permission_refused`）。
- **CRDT 层**（`crates/crdt`）：不受影响（本仓的"CRDT 合并"仍在 `crates/model` 的 LWW 语义里）。
- **媒体管线**（`crates/media`）：不受影响（批注不碰任何素材/哈希）。
- **UI 类型**（`packages/ui`）：本次不涉及（UI 还没有批注类型，见第 3 节）。
- **剪映支持矩阵**：不受影响（投影产物不变）。
- **私有化客户**：不需要提前通知（向后兼容，见 §5）；**混跑纪律**照旧：部署内各端版本一致。

## 4. 迁移方案（不兼容时必填）

**向后兼容 ⇒ 不需要迁移工具。** 论证见 §5。

## 5. 兼容性结论

- [x] **向后兼容** → 版本决策：**协议 minor**（`0.6.0 → 0.7.0`）
- [ ] 不兼容 →
- [x] 模型版本是否同步变更：**否**（`model_version` 仍为 `0.1.0`）——
  `Timeline` 的新字段是 `#[serde(default)]`，旧工程读进来是空表，重放结果逐字节不变
- [x] 投影版本是否同步变更：**否**（`projection_version` 不变）——
  **批注不进交付物**，投影产物逐字节不变（有判据）

兼容性论证（为什么是这个结论，而不是"看起来兼容"）：

| 场景 | 旧客户端 + 新服务端 | 新客户端 + 旧服务端 | 旧工程 + 新模型 | 新工程 + 旧模型 |
|---|---|---|---|---|
| 结果 | **可用**：旧客户端不发新 op；服务端只转发它收到的 | **显式失败**：旧服务端不认识 oneof 标签 19/20 ⇒ 帧解码失败（**不会**猜一个默认值）；因此混跑必须避免，版本闸门由 `protocol_version` 承担（与 CHG-2026-006 同一处置） | **完全一致**：旧工程没有批注数据，`comments`/`comment_tombstones` 为空 ⇒ 重放/指纹不变 | **显式拒绝**：`.dlproj` 的 op 流里有 `set_comment` ⇒ 旧解析器报 `op.kind 未知`；**不静默丢数据**（截断的重放比"少几条编辑"更危险） |

**边界（写下来而不是留给下一个人猜）**：本变更**没有**把批注放进 wire 快照
（`Project` 不新增列）。今天没有可观测后果 —— 真实 join 路径的状态载体是 **op 流**
（`recent_ops` 是权威来源），这与 G-71/G-83 的前提**逐字一致**（"快照只带 op、不带状态列"）。
等到某天快照开始承载状态时，**批注与批注墓碑必须同一批进快照**（与 G-83 对效果意图的结论同一条）。

## 6. 版本决策

| 版本 | 变更前 | 变更后 | 依据 |
|---|---|---|---|
| 协议版本（`proto/draftlink/VERSION`） | `0.6.0` | **`0.7.0`** | 向后兼容的增量（新增两种 op + 一个 message），按手册 §3 = minor |
| 模型版本（`versions.lock.toml` `model_version`） | `0.1.0` | `0.1.0`（不变） | 旧工程重放结果不变；批注语义由 apply 层承担 |
| 投影版本（`versions.lock.toml` `projection_version`） | 不变 | 不变 | 投影器不读批注（有判据） |
| 产品版本 | 未发版 | 未发版 | 本变更不随产品发版（B4 内部推进） |

## 7. 生成物同步清单（手册 §3 第 4 步）

- [x] `proto/` 定义已改（唯一改契约的地方）
- [x] `crates/proto` 生成代码已重生成（`crates/proto/gen/`；**用锁定的 protoc 29.6**）
- [x] `packages/ui` 的 TS 类型：**本次不涉及**
- [x] 契约文档已同步（本文件 + `README.md` 索引 + `known-gaps.md`）
- [x] `versions.lock.toml` 已更新（`protocol_version = "0.7.0"`）
- [x] `node scripts/check-codegen-consistency.mjs` = **PASS**
- [x] 三方一致性已校验：proto 定义 ↔ 生成代码 ↔ 契约文档

## 8. 回归范围（手册 §3 第 5 步）

- [x] L1 单元：`cargo test --workspace`（数字见轮次日志）；新增
  `crates/model/tests/comments.rs`（7 条：写入进状态/指纹、空正文终局拒绝且不改状态、
  负值夹取可见、LWW 败者可见、墓碑挡住更旧写入、"写/删"两种到达顺序同指纹、
  **批注不动结构** —— 去掉 `A|`/`AX|` 行后指纹逐字相同）
- [x] L2 属性：**全量重跑**（`PROPTEST_CASES=1024`）。批注不加入 proptest 生成器
  （它不参与结构推导，生成器覆盖的是"会改动结构/位置的 op"）；它的收敛性由 L1 的
  到达顺序判据 + 与效果意图**同构的语义**承担。**诚实边界**：这是"没进属性生成器"，不是"属性覆盖了它"
- [x] L3 时序回放：全量（场景脚本走 `op_json`，未知 kind 的旧场景不受影响）
- [x] L4 性能：不涉及（两条 O(log n) 表操作，不进播放/投影热路径）
- [ ] L5 长跑：单作者环境未跑（既有 G-73/G-14 的长跑缺口，非本次引入）
- [x] L6 剪映版本回归：**不涉及**（投影逐字节不变，有判据）；"真剪映打开"仍受 G-80 阻塞
- [x] 存量工程迁移演练：**不需要迁移**（向后兼容）；含批注的 `.dlproj` 往返由 op JSON 判据覆盖
- [x] 新增的判据：
  - `crates/model/tests/comments.rs`（7 条，见上）
  - `crates/sync/src/wire/tests.rs` 的 `comment_ops_round_trip_byte_for_byte`（1 条：wire bytes + JSON 往返 + 缺字段报错）
  - `crates/sync/src/governance.rs` 的 `every_role_may_annotate_including_the_viewer`
    （矩阵五角色 × 两种 op 全通过；观众结构编辑仍拒且理由点名"批注"；演示模式连批注也停）
    与 `a_viewer_can_enqueue_a_comment_through_the_same_funnel`
    （观众**真的**能过唯一入队漏斗，而同一条漏斗仍拦他的结构编辑）
  - `crates/jianying/tests/comments_never_reach_the_draft.rs`（1 条：加不加批注草稿**逐字节相同**、
    正文片段不出现、**指纹确实变了**（非空洞证明））
- [ ] 新增/修改的时序用例：**未新增场景文件**（批注不参与结构推导，L3 的场景语义不涉及它）

## 9. 评审记录（三方 + 剪映适配）

| 角色 | 评审人 | 结论 | 时间 | 意见摘要 |
|---|---|---|---|---|
| 内核 owner | @draftlink-core | 同意 | 2026-10-24 | 与效果意图共用同一套 LWW+墓碑语义，**不另立规则**；墓碑与活体都进指纹 |
| 平台 | @draftlink-core | 同意 | 2026-10-24 | 服务端零改动（矩阵裁决已就位）；"观众可批注"是矩阵结果不是特例 |
| 客户端 | @draftlink-core | 同意（**有保留**） | 2026-10-24 | UI 入口本轮不做 ⇒ G-86 保持 in-progress（不得宣称"批注从界面可用"） |
| 剪映适配 owner | @draftlink-core | 同意 | 2026-10-24 | **投影不变**是本次最强的一条承诺，用逐字节判据守 |

> 按 G-58 的诚实口径：本机单人会话里这是**四个角色范围的自查**，
> 满足"逐端有结论"，**不满足**"独立第三方评审"的实质要求。

## 10. 归档

- [x] 变更单状态改为 `implemented`（归档规则见 `docs/contracts/README.md`）
- [x] 已在本目录 `README.md` 的索引表中登记本编号
- [ ] 相关 ADR：无需（不是架构取舍）
- [x] 剪映支持矩阵 / 支持矩阵：不受影响
- [x] `docs/process/known-gaps.md` 已同步（G-86 的 ② 关闭；G-83 补一句"同一条规则约束批注"）
- [ ] 变更日志条目：未发版，随 B4 发布时统一写
