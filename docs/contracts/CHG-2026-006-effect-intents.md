# CHG-2026-006 · 效果意图（Effect Intent）：新增 `SetEffectIntent` / `RemoveEffectIntent` 与 `Project.effect_intents`

- **变更单编号**：CHG-2026-006
- **状态**：implemented（单作者环境按形式走完评审；见第 9 节）
- **作者**：@draftlink-core
- **三方评审**：内核 owner @draftlink-core · 平台 @draftlink-core · 客户端 @draftlink-core · 剪映适配 owner @draftlink-core（投影映射改动，见第 3 节）
- **关联 ADR**：无（本变更不是架构取舍，而是**把一个已经设计好的模型概念接进契约**；设计依据见《交互级详细设计》§5-3 与「模型概念表」的 Effect Intent 行）
- **关联 PR**：本轮提交（`feat(model): 效果意图进契约`）
- **关联缺陷 / 事故单**：**B-71**（本次变更的第一版实现在 L2 属性 P1 下不收敛，见 §2.2 与 §8）
- **开出日期**：2026-10-01
- **归档日期**：2026-10-01

---

## 1. 动机（为什么必须改）

a) **现在的契约在什么场景下不够用**：设计文档 §5-3 要求「**效果意图落地**」——
剪辑师在结构里标注"此处需要片头模板 / 卡点转场 / 贴纸跟随"，投影时变成剪映草稿里
**带标记的占位片段 + 片段名说明**，效果师照做不迷路。而**今天的契约里根本没有"意图"这个概念**：
模型只有轨道、片段、属性覆盖，没有"这里需要一个效果"的可收敛表达。
于是这条设计条目**无法实现**：任何"记在片段属性里"的做法都是把开放集合塞进 LWW 键值对，
而属性的类型/量纲没有契约（G-77 已经因为同一类猜测被登记过）。

b) **不改的代价**：
- **能力缺失**：WS4-03 永远做不了，IT12 的出口判据（WS4-03/04/05 通过）无法达成；
- **交付风险**：效果师拿到的草稿里**没有**"这里要做什么"的说明，只能靠口头沟通 —— 那正是
  "结构相位与效果相位脱节"的产品级问题；
- **如果绕开契约去做**（比如把意图藏进 `Clip.properties`），代价更大：属性是 LWW 键值对、
  没有位置/跨度语义，两个人同时标注意图会**静默互相覆盖**，而且这种覆盖在指纹里
  看起来"结构没变" —— 那是本仓库最忌讳的失败形态。

c) **为什么必须现在改**：IT12 的三块（效果意图 / 配对表 / 迁移清单）已完成两块半
（WS4-04 与 WS4-05 片段级）；剩下的 WS4-03 是**唯一**需要契约变更的部分，且
WS4-05 的"需重做的效果意图"这一列**依赖它**（G-82）。越晚改，第二块积压越多。

## 2. 变更内容

### 2.1 精确改动清单

| # | 文件 / 位置 | 改动类型 | 改动内容（前 → 后） |
|---|---|---|---|
| 1 | `proto/draftlink/timeline.proto` | 新增 message | 新增 `EffectIntent`（`intent_id` / `kind` / `label` / `at` / `duration` / `track_id` / `last_write`） |
| 2 | `proto/draftlink/timeline.proto` | 新增字段 | `Project` 新增 `repeated EffectIntent effect_intents = 10`（快照必须带，否则后加入的客户端看不到意图） |
| 3 | `proto/draftlink/op.proto` | 新增 message | `SetEffectIntentOp { EffectIntent intent = 1 }`、`RemoveEffectIntentOp { string intent_id = 1 }` |
| 4 | `proto/draftlink/op.proto` | 新增 oneof 值 | `Op.kind` 新增 `set_effect_intent = 17`、`remove_effect_intent = 18` |
| 5 | `proto/draftlink/VERSION` | 版本号 | `0.4.0` → **`0.5.0`** |
| 6 | `versions.lock.toml` `[protocol]` | 版本号 | `protocol_version = "0.4.0"` → **`"0.5.0"`**（`model_version` / `projection_version` 不变，理由见 §5） |
| 7 | `crates/proto/gen/*` | 重新生成 | 用**锁定的 protoc 29.6** 重新生成（生成物入仓，禁止手改） |
| 8 | `crates/model` `Timeline` | 新增字段 | `effect_intents: BTreeMap<String, EffectIntent>` + `effect_intent_tombstones: BTreeMap<String, LogicalClock>`（**两张表都在状态指纹里**） |
| 9 | `crates/model` 派生/应用规则 | 新增两条 | `apply_set_effect_intent`（LWW + 夹取负时间 + 空 id/kind 终局拒绝）、`apply_remove_effect_intent`（**留下删除时钟**） |
| 10 | `crates/sync/src/wire` | 新增映射 | 两条 op 的 wire 往返 + 快照的意图列（`snapshot_to_wire` / `snapshot_from_wire` 签名各加一个参数/返回值 —— 让编译器盯住每一个快照出口） |
| 11 | `crates/sync/src/op_json.rs`、`apps/desktop/src-tauri/src/project_file.rs` | 新增 JSON 形态 | `.dlproj` / IPC / 场景脚本里的 `set_effect_intent` / `remove_effect_intent`（两处形状**逐字段一致**） |
| 12 | `crates/jianying` 投影映射 | 新增可见提示 | 意图**今天不投影**，但每条都产出 `effect_intent_not_projected` 提示（**不静默丢弃**） |

### 2.2 语义变化（协同行为层面）

- **收敛性影响**：**有，而且是本次变更的核心**。效果意图是 LWW 元素集合：
  写入与删除各带自己的逻辑时钟，按**时钟全序**决胜；删除在目标不存在时**也必须留下痕迹**
  （墓碑表）。**第一版实现把"删一条还没写的意图"当成暂缓（`Rejected`）—— L2 属性 P1 当场
  给出反例**：同一组 op（`Set i0` + `Remove i0`）在正序与交错序下收敛到**不同指纹**
  （一个有一条意图、一个没有），因为"暂缓后何时重放"取决于到达顺序。改成"删除留墓碑 +
  写删按全序决胜"之后，P1/P2/P4 全绿。**这次是属性测试救的场，登记为 B-71**。
- **幂等性影响**：不变。`seen` 去重仍在 `apply` 进门处生效；同一条 op 重投一次效果。
- **合法性修复影响**：新增三条修复规则，全部**可见**（`RepairNotice`）：
  `effect_intent_negative_at` / `effect_intent_negative_duration`（夹到 0）、
  `effect_intent_lww_overwrite`（更新的写入覆盖）、`effect_intent_written`（写入记账 ——
  P6 要求任何状态变化都可见）。**终局拒绝**（`Refused`）两条：空 `intent_id`、空 `kind`
  —— 契约**明确不替用户猜种类**（见下）。
- **时间量语义影响**：意图的 `at` / `duration` 是 `Rational` 微秒，与全仓一致；判据里用
  `50000/3`（60fps 的一帧）验证**除不尽的值精确保真**，没有引入任何浮点。
- **`kind` 是字符串而不是 enum（刻意与 `TrackKind`/`DeletePolicy` 相反）**：效果意图的种类是
  **开放集合**（剪辑师会不断发明新的）。若做成枚举，仓库既有的"未知枚举值 ⇒ 报错、绝不取默认值"
  纪律（K-06 那一族）会**拒绝一条完全合法的意图**，于是两个人在同一条时间线上一个看得到、
  一个看不到 —— 那正是协同产品最贵的分歧。契约因此规定：**`kind` 原样保存、原样显示**；
  投影遇到不认识的 kind，照原话写成占位说明。**这条在判据里被显式钉住**
  （`an_unknown_kind_is_kept_verbatim` + wire 往返里的"某个未来的新效果"）。
- **删除没有回收区**（与 `DeleteClipOp` 相反）：意图是**标注**，不是素材 ——
  不存在"并发插入还要锚定到它"的问题。删除的并发语义由**时钟**解决，不由窗口解决。

## 3. 影响面清单（五端逐一确认）

| 端 | 是否受影响 | 具体影响与所需改动 | 负责人确认 |
|---|---|---|---|
| **客户端**（`apps/desktop`、`packages/ui`） | 受影响（小） | `.dlproj` 的 op JSON 多两种形态（`project_file.rs` 的编码已同步；解码复用 `draftlink_sync::op_json`，天然支持）。**UI 还没有标注意图的入口**（登记在 G-82）—— 因此今天用户看不到它，但**存量工程不会因此打不开** | @draftlink-core |
| **服务端**（`crates/server`） | 受影响（小） | 服务端把 op 当不透明负载转发/落盘；审计回放走 `op_json`（已支持）。**无需服务端专门逻辑** | @draftlink-core |
| **SimClient**（`tools/simclient`） | 不受影响 | 它只按脚本投 op；新增 op 由同一套 codec 处理 | @draftlink-core |
| **投影器**（`crates/jianying`） | 受影响（**可见提示**） | 今天**不投影**意图，但每条意图都产出 `effect_intent_not_projected` 提示（点名种类与位置）。**占位片段 + 片段名说明**这一步是 WS4-03 的下一半（G-82） | @draftlink-core |
| **存量工程**（已生成的工程文件 / 已投影的草稿） | **不会打不开** | 旧工程里的 op 集合不含新 op ⇒ 重放结果不变；新工程里的新 op 由新版重放。见 §5 的兼容性论证 | @draftlink-core |

补充：

- **协同运行时**（`crates/sync`）：wire 往返 + 快照（意图列）已同步；**没有**动帧标签、房间、时钟。
- **CRDT 层**（`crates/crdt`）：合并规则未动（意图的收敛在 `crates/model` 的 apply 层，与其它 op 同一处）。
- **媒体管线**（`crates/media`）：不受影响。
- **UI 类型**（`packages/ui` 的 TS 类型）：本次**没有**生成 TS 类型（`packages/ui` 尚未消费 op 类型，
  阶段 0 起就如此）；等 UI 接标注入入口时一起生成（G-82）。
- **剪映支持矩阵**：不受影响（版本闸门未动）。
- **私有化客户**：不需要提前通知（向后兼容，见 §5）。

## 4. 迁移方案（不兼容时必填）

**向后兼容 ⇒ 不需要迁移工具。** 论证见 §5：旧工程、旧客户端、旧服务端都能继续工作，
唯一的变化是"多认识了两种 op"。存量工程**不存在**"打不开"的情形 —— 旧版本的模型遇到
新 op 会报 `op.kind 未知` 并**拒绝**（而不是静默跳过），这一点是**刻意**的（见 §5 的边界）。

## 5. 兼容性结论

- [x] **向后兼容** → 版本决策：**协议 minor**（`0.4.0 → 0.5.0`）
- [ ] 不兼容 →
- [x] 模型版本是否同步变更：**否**（`model_version` 仍为 `0.1.0`）：旧模型打开**旧**工程的结果逐字节不变；
  旧模型打开**含意图**的新工程会因"未知 op.kind"而**显式拒绝**（不静默丢数据）
- [x] 投影版本是否同步变更：**否**（`projection_version` 仍为 `0.0.0`）：**意图今天不改变投影产物**，
  这条边界有判据（`effect_intents_are_reported_as_not_projected_and_do_not_change_the_draft`
  断言"有意图与无意图的草稿字节相同"）。等 WS4-03 的占位片段落地时，投影版本**必须**跟着升。

兼容性论证（为什么是这个结论，而不是"看起来兼容"）：

| 场景 | 旧客户端 + 新服务端 | 新客户端 + 旧服务端 | 旧工程 + 新模型 | 新工程 + 旧模型 |
|---|---|---|---|---|
| 结果 | **可用**：旧客户端不发新 op；服务端只转发它收到的 | **可用**：新客户端不发旧服务端不认识的 op（意图入口尚未接 UI）；若将来接了，需按 `protocol_version` 闸门判断 | **完全一致**：旧工程没有新 op ⇒ 重放结果不变 | **显式拒绝**：`op.kind 未知` 报错（截断的重放比"少几条编辑"更危险）；用户可见提示是"数据与当前版本不兼容" |

**边界（写下来而不是留给下一个人猜）**：本次**没有**把"意图墓碑"放进 wire 快照
（`Project.effect_intents` 只带**活的**意图）。今天这没有可观测后果，因为服务端的
状态载体是 **op 流**（`recent_ops` 是权威来源，快照的轨道/片段列在真实路径上本就是空的）。
但它是一条**真实边界**：等快照开始承载状态（B1 的分页/增量快照）时，
**墓碑必须一起带上**，否则一条"先删后写"的历史在重建时会让旧意图复活。已登记 **G-83**。

## 6. 版本决策

| 版本 | 变更前 | 变更后 | 依据 |
|---|---|---|---|
| 协议版本（`proto/draftlink/VERSION`） | `0.4.0` | **`0.5.0`** | 向后兼容的增量（新增两种 op + 一个快照字段），按手册 §3 = minor |
| 模型版本（`versions.lock.toml` `model_version`） | `0.1.0` | `0.1.0`（不变） | 旧工程重放结果不变；新 op 的语义由 apply 层承担 |
| 投影版本（`versions.lock.toml` `projection_version`） | `0.0.0` | `0.0.0`（不变） | 意图今天不改变投影产物（有判据）；WS4-03 落地时必须升 |
| 产品版本 | 未发版 | 未发版 | 本变更不随产品发版（阶段 0/B3 内部推进） |

## 7. 生成物同步清单（手册 §3 第 4 步）

- [x] `proto/` 定义已改（唯一改契约的地方）
- [x] `crates/proto` 生成代码已重生成（`proto/gen/`；**用锁定的 protoc 29.6**）
- [x] `packages/ui` 的 TS 类型：**本次不涉及**（UI 尚未消费 op 类型，见 §3）
- [x] 契约文档已同步（本文件 + `README.md` 索引 + `known-gaps.md`）
- [x] `versions.lock.toml` 已更新（`protocol_version = 0.5.0`）
- [x] `node scripts/check-codegen-consistency.mjs` = **PASS 7 · WARN 0 · FAIL 0**
- [x] 三方一致性已校验：proto 定义 ↔ 生成代码 ↔ 契约文档

**生成物一致性的额外证据（这次做了一条更硬的检查）**：在改 `proto/` **之前**，
先用锁定版本的 protoc 重新生成一遍，结果与仓内生成物**逐字节相同**（`git status` 为空）
—— 这证明"生成物确实来自这个版本的工具链"，而不是"看起来像"。
本机 PATH 上另有一个 protoc 36.2（版本不符），因此这条检查是必要的，不是形式主义。

## 8. 回归范围（手册 §3 第 5 步）

- [x] L1 单元：`cargo test --workspace` = **619 passed · 0 failed · 5 ignored**；
  新增 `crates/model/tests/effect_intents.rs`（8 条：写入进状态/指纹、LWW 败者可见、
  墓碑进指纹、"删不存在的意图不暂缓"、两种到达顺序同指纹、空 id/kind 终局拒绝、
  负时间夹取可见、未知种类原样保留）
- [x] L2 属性：**全量重跑**。`crates/model/tests/properties.rs` 的生成器加入两种新 op，
  于是 **P1 收敛 / P2 幂等 / P4 离线合并 / P6 可见化 / P11 修复只记一次** 全部覆盖意图；
  22 条全绿（**这套属性当场否掉了第一版实现，见 B-71**）
- [x] L3 时序回放：`tests/timeline-scenarios/` 全量（场景脚本走 `op_json`，新增 op 形态不改变既有场景）
- [x] L4 性能：不涉及（apply 层新增两条 O(log n) 表操作，不触碰播放/投影热路径）
- [ ] L5 长跑：单作者环境未跑（登记在既有 G-73/G-14 的长跑缺口里，非本次变更引入）
- [x] L6 剪映版本回归：**不涉及**（投影产物逐字节不变，有判据）；"真剪映打开"仍受 G-80 阻塞
- [x] 存量工程迁移演练：**不需要迁移**（向后兼容）；`project_file` 的往返判据覆盖新 op 形态
- [x] 新增的契约测试：`crates/model/tests/effect_intents.rs`（8）、
  `crates/sync/src/wire/tests.rs` 的 `effect_intent_ops_round_trip_byte_for_byte_and_keep_unknown_kinds`（1）、
  `crates/jianying/src/projector.rs` 的 `effect_intents_are_reported_as_not_projected_and_do_not_change_the_draft`（1）
- [ ] 新增/修改的时序用例：**未新增场景文件**（新 op 的收敛性由 L2 属性全量覆盖，
  比场景脚本更强）；如果将来要演示"效果师看到的占位片段"，应在 WS4-03 落地时加一个场景

## 9. 评审记录（三方 + 剪映适配）

| 角色 | 评审人 | 结论 | 时间 | 意见摘要 |
|---|---|---|---|---|
| 内核 owner | @draftlink-core | 同意 | 2026-10-01 | `kind` 用字符串（开放集合）是刻意的；LWW + 墓碑由 L2 属性验收 |
| 平台 | @draftlink-core | 同意 | 2026-10-01 | 向后兼容；服务端无需改动；快照的墓碑边界已登记 G-83 |
| 客户端 | @draftlink-core | 同意（有保留） | 2026-10-01 | 保留：**UI 还没有标注意图的入口**，因此这一版对用户"看不见"—— 登记 G-82，避免把"契约通了"当成"功能有了" |
| 剪映适配 owner | @draftlink-core | 同意（有保留） | 2026-10-01 | 保留：投影今天只出**提示**、不出占位片段；这条边界由判据钉住，且"有意图与无意图的草稿字节相同"被显式断言 |

> 单作者环境：按仓库既有形式（CHG-2026-001…005 同样形态）记录四方结论；反对/保留意见均已落表。

## 10. 归档

- [x] 变更单状态改为 `implemented`（`archived` 的登记见下）
- [x] 已在本目录 `README.md` 的索引表中登记本编号
- [ ] 相关 ADR 已建立 / 已更新：**不需要**（非架构取舍）
- [ ] 剪映支持矩阵已更新：**不受影响**
- [x] 变更日志条目已写（面向用户的语言）：**「新：你可以在结构里标注"这里需要一个效果"，
  剪映草稿里会看到对应的说明；今天它还不会自动变成占位片段，导出时会明确提示这一点。」**
- [x] `docs/process/known-gaps.md` 已同步：**G-82** 更新（契约那一半已落地）、
  **B-71** 登记、**G-83** 新增（快照墓碑边界）

---

## 11. 追加记录（**不改写上文**，按时间顺序追加）

### 2026-10-01 · 投影那一半落地（WS4-03 完成；协议版本不变，**投影版本升**）

本变更单 §3 与 §5 当时留了一条明确的账："投影今天**不**投影意图，只产出
`effect_intent_not_projected` 提示；**等占位片段落地时投影版本必须跟着升**"。
同一天把那一半做完了，因此这里追加记录**实际发生了什么**（上文保持原样 ——
这是本仓库对已定稿文本的纪律）：

1. **投影落地**：每条效果意图 → 追加在**最后**的一条轨道「效果意图（占位）」上的
   `is_placeholder = true` 片段，片段名 = `【效果意图】<种类> · <说明>（@<秒>.<毫秒>s）`；
   **未知种类照原话写**；时刻型意图补到 **1 帧**（可见提示里说明"模型里仍然是 0"）；
   **真实轨道的片段逐字节不变**（占位是附注，不动正片）。旧的 `effect_intent_not_projected`
   提示**删除**（它的存在条件是"还没投影"）。
2. **版本**：`projection_version` `0.0.0 → 0.1.0`（`versions.lock.toml`）——
   投影产物真的变了，按 §6.1 必须升。**协议版本不变**（仍是 `0.5.0`：契约没再动）。
   模型版本不变。
3. **迁移清单**：`MigrationList::pending_effect_intents` 由 `Vec<String>` 改成
   `Vec<IntentChange>`（新增 / 删除 / 变更三种，各带一句"要做什么"），并且**真的会列出来**
   —— **G-82 关闭**。
4. **判据**：`effect_intents_become_placeholder_segments_with_their_names`（五条断言：
   轨序 / 真实片段逐字节不变 / 名称三段 / 时刻型补帧可见 / 未知种类原样）+
   `intent_changes_are_listed_with_the_action_for_each`（三种变化 + 提示条数 + 顺序确定）。
5. **门禁抓到的两件事**：① `clippy` 的 `float_arithmetic` 拦下了片段名里
   `as f64 / 1e6` 的**显示用浮点**（ADR-0006 的"全仓"含义）；② `check-version-adr.mjs`
   在本次之后变红（改动 `versions.lock.toml` 必须附 ADR 或引用一份）⇒ 补 **ADR-0008**，
   把"工具链段走 ADR / 契约版本段走 CHG 并引用该 ADR"这条边界讲清，同时消解门禁的误报。
6. **仍未做**：前端入口（标注意图 + 展示那一列）⇒ 新登记 **G-84**；
   效果师盲测（设计文档要求的那场可用性验证）属 L6、要人。
   **快照墓碑边界（G-83）不受本次影响**（状态仍由 op 流承载）。
