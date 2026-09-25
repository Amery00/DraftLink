# CHG-2026-002 · Presence 接入线格式：新增帧标签 4 + 加入房间的能力位

- **变更单编号**：CHG-2026-002
- **状态**：archived
- **作者**：@draftlink/platform（本机单人会话；见 §9 的评审形式说明）
- **三方评审**：内核 owner @draftlink/kernel · 平台 @draftlink/platform · 客户端 @draftlink/client · 剪映适配 owner（不适用：本次不触碰投影）
- **关联 ADR**：无（本变更不改变架构取舍 —— 它**刻意避免**了"引入单向帧"这条架构级改动，见 §2.2 与 §4）
- **关联 PR**：本仓库尚未接远端；对应提交为 `proto/` + `crates/proto` + `crates/sync` + `crates/server` + `docs/contracts` 的同一批次（见 §7 清单）
- **关联缺陷 / 事故单**：`docs/process/known-gaps.md` 的 **G-59**（presence 没有网络帧标签）、G-38 的残留项（presence 只活在进程内）
- **开出日期**：2026-09-25
- **归档日期**：2026-09-25

---

## 1. 动机（为什么必须改）

**a) 现在的契约在什么场景下不够用（具体场景）**

`PresenceFrame` / `Cursor` 从阶段 0 起就在 `proto/` 里；上一轮又补齐了**通道与预算**
（`crates/sync/src/presence.rs` 的 20fps 预算、合并而非排队、按 actor 独立）
以及**载荷的线格式往返**（`crates/sync/src/wire/` 的 `presence_frame_to_wire`）。

但**光标到不了另一个人那里**：帧格式只有三个标签

```text
tag:1 = Join    tag:2 = Push    tag:3 = Pull
```

而 `SyncService` 的会话只发这三种帧。于是"三人协同"里最直观的一件事 ——
**看见别人在剪哪里** —— 在 B1 里是空的。B1 的判据是"三人 1 小时零阻塞零丢失"，
而 `known-gaps.md` §3.3 的口径表里，"光标广播"一直是 ⚠️。

**b) 不改的代价**

不是"少个花哨功能"。三人协同里，**两个人同时改同一条片段的概率与"看不见对方"强相关**：
看不到光标，用户唯一的判断依据是"我改完它变了没有"。这与 §5.2 里最贵的那类形态
（静默覆盖、冲突后才被发现）是同一条因果链的前半段。

**c) 为什么必须现在改（不能等到 B2/B3）**

1. B1 的交付物里包含光标广播（WS2-03），而 B1 的判据是**当下**要过的；
2. 它是**协议变更**（新增帧标签 + 新增消息），按本目录 README §1 触发点 1 必须走变更单；
3. 越晚改，存量客户端越多 —— 现在仍然**没有任何已发布客户端**，兼容性论证的成本最低。

**不做另一条路（用一条独立的 UDP/WebSocket 旁路发光标）的理由**：那会引入第二套传输、
第二套连接管理、第二套权限模型，而 presence 的价值远小于这套复杂度；
更重要的是**它会让"谁在哪个房间"出现两处真相**（协同连接一处、旁路一处），
迟早分叉。§1.1 禁的是这种形态。

## 2. 变更内容

### 2.1 精确改动清单

| # | 文件 / 位置 | 改动类型 | 改动内容（前 → 后） |
|---|---|---|---|
| 1 | `proto/draftlink/op.proto` | 新增 message | `PresenceUpdateRequest{room_id=1, actor=2, repeated PresenceFrame frames=3}`；`PresenceUpdateResponse{repeated PresenceFrame frames=1}` |
| 2 | `proto/draftlink/op.proto` | 新增字段 | `JoinRoomResponse.supports_presence = 6`（bool，缺省 `false`） |
| 3 | `proto/draftlink/op.proto` | 新增 rpc | `SyncService.PresenceUpdate`（保持 service 定义完整，供将来的 gRPC 形态使用） |
| 4 | `crates/sync/src/net.rs` | 新增 enum 值 | `MessageTag::Presence = 4`（**1/2/3 一个没动**；4 是新增的，不是重排） |
| 5 | `crates/sync/src/presence.rs` | 新增类型 | `PresenceRelay`（服务端扇出表）+ `MAX_RELAY_ACTORS = 64` + 可见淘汰计数 |
| 6 | `crates/sync/src/transport.rs` | 新增方法 | `Transport::presence` / `Backend::handle_presence`（**默认实现是报错**，见 §2.2） |
| 7 | `crates/sync/src/session.rs` | 新增方法 | `ClientSession::publish_presence` + `PresencePublish` 三态结果 + 能力位记录 |
| 8 | `crates/sync/src/room.rs`、`crates/server/src/storage.rs` | 新增状态 | 房间持有 `PresenceRelay`；`join` **显式**置 `supports_presence = true` |
| 9 | `crates/model` 派生规则 | **无改动** | presence 不进模型、不进指纹、不进审计流 |
| 10 | `crates/jianying` 投影映射 | **无改动** | 投影不消费 presence |
| 11 | `proto/draftlink/VERSION` | 版本号 | `0.2.0 → 0.3.0` |
| 12 | `versions.lock.toml` | 版本号 | `protocol_version = "0.2.0" → "0.3.0"` |

### 2.2 语义变化（协同行为层面）

- **收敛性影响：无。** presence 不产生 op、不进状态指纹、不进审计流。
  这条边界不是靠"我们没写那行代码"保证的，而是**结构上**成立：`PresenceRelay`
  不持有任何 `TimelineStore` / 审计流引用（与 `PresenceChannel` 同一纪律），
  且判据要求"一百帧光标之后房间的 `audit_len` 与状态指纹逐字节不变"。
- **幂等性影响：新增一条消费者义务。** 服务端**不设**每接收者的水位线，
  因此**同一条最新帧被重复返回是合法且常见的**。消费者必须按 actor 取最新（LWW），
  **不得当成事件流**。理由是状态上界：有水位线就要为每个 (接收者, 发送者) 对存位置，
  那是 O(n²) 且会在"有人再也不回来"时永久泄漏；没有水位线则表与响应都是 O(参与者数)。
- **合法性修复影响：无。** 不新增任何静默修复规则。
- **时间量语义影响：无。** 帧里的 `sent_at_unix_ms` 是**墙钟展示字段**，
  **不参与任何顺序判定**（顺序由接收/合并顺序决定）；它也不进指纹。
  扇出表的淘汰顺序**不用它**（客户端墙钟不可比，用它会让淘汰不可复现）——
  改用表内自增序号。
- **通道语义（搭车送达）**：presence 走的是**一问一答**，因此它是**搭车**送达的：
  收方的**下一次请求**才会带回别人的位置。`frames` 允许为空 = 只收不发
  （只读观察者不必伪造一个光标）。这条必须写进契约，否则调用方会以为它像推送一样实时。

## 3. 影响面清单（五端逐一确认，不许写"应该没问题"）

| 端 | 是否受影响 | 具体影响与所需改动 | 负责人确认 |
|---|---|---|---|
| **客户端**（`apps/desktop`、`packages/ui`） | 是（新增能力） | `crates/sync` 的 `ClientSession::publish_presence` 是仓库内唯一客户端路径；`packages/ui` 目前不消费协议类型，**无需重生成 TS 类型**。UI 侧接线（把光标画出来）属 WS2-03 的界面工作，不在本次契约范围 | @draftlink/client |
| **服务端**（`crates/server`） | 是 | `PersistentRoom` 增加 `handle_presence`（**不落盘**：重启后扇出表为空是正确行为）；`serve_directory_frame` 经 `frame_room_id` 自动路由 presence 帧，无需新代码 | @draftlink/platform |
| **SimClient**（`tools/simclient`） | 否（编译层面） | 它的 `LocalMemoryTransport` 走 `Transport` 的**默认实现**（显式报错"本传输未实现 presence 通道"）。发话机不发光标，因此不影响其职责 | @draftlink/quality |
| **投影器**（`crates/jianying`） | 否 | 投影不消费 presence；本次零改动 | 不适用 |
| **存量工程**（已生成的工程文件 / 已投影的草稿） | 否 | presence **从不落盘**，工程文件格式与指纹**逐字节不变**；旧工程照常打开 | @draftlink/timeline-scenarios |

补充：

- **协同运行时**（`crates/sync`）：本次改动的主体。新增一个帧标签、一对消息、
  一个扇出表、一条会话发布路径；`Transport`/`Backend` 各新增一个**带默认实现**的方法，
  因此所有既有实现都能编译 —— 而"默认实现是**报错**"是刻意的：把"对端不支持"
  与"此刻没有别人的光标"混为一谈，会让协同**看起来正常而光标永远不动**。
- **CRDT 层**（`crates/crdt`）：不受影响（presence 不走合并）。
- **媒体管线**（`crates/media`）：不受影响。
- **UI 类型**（`packages/ui` 的 TS 类型）：**无需重生成**（不消费协议类型，与 CHG-2026-001 同一结论）。
- **剪映支持矩阵**：不受影响（不触碰投影）。
- **私有化客户**：本次为协议 minor 且**向后兼容**（§5），无需提前通知；升级窗口在 B1 之后。

## 4. 迁移方案（不兼容时必填）

本变更**向后兼容**，无迁移工具需求。但"新客户端 + 旧服务端"这一格有**真风险**，
因此**迁移机制就是能力位本身**，必须写清楚：

- 存量工程是否会打不开：**否**（presence 不落盘，工程文件格式未动）；
- **旧服务端 + 新客户端**（真实存在的组合：客户先升级、服务端后升级）：
  旧服务端读到标签 4 会判"不认识的帧标签"并**终止连接** —— 那是**对**的处置
  （帧无边界，跳过一帧只会在流里越滑越远），但后果是"用户连不上了"。
  **防止它发生的唯一机制**是：客户端**先看** `JoinRoomResponse.supports_presence`，
  只有服务端自报 `true` 才发标签 4。缺省 `false` ⇒ 客户端不发布 presence，
  只降级这一项功能，且**降级可见**（`PresencePublish::Unsupported`，
  不是"静默成功"）；
- **新服务端 + 旧客户端**：旧客户端从不发标签 4，新服务端因此永远收不到它 —— 无影响；
- 用户可见提示文案：连接正常但服务端自报不支持时，界面应显示"当前服务端不支持
  实时光标"（而不是让光标区一直空着）。**这条属 UI 跟进项**，本次只保证
  信号传到会话层（`presence_supported() == false`）。

## 5. 兼容性结论

- [x] **向后兼容** → 版本决策：**协议 minor**（`0.2.0 → 0.3.0`）
- [ ] 不兼容 → 协议 major
- [x] 模型版本是否同步变更：**否**（模型层零改动）
- [x] 投影版本是否同步变更：**否**（投影层零改动）

兼容性论证（为什么是这个结论，而不是"看起来兼容"）：

| 场景 | 旧客户端 + 新服务端 | 新客户端 + 旧服务端 | 旧工程 + 新模型 | 新工程 + 旧模型 |
|---|---|---|---|---|
| 结果 | **完全兼容**：旧客户端只发 1/2/3，新服务端对它们的处置一字未改 | **兼容但需能力位**：`supports_presence` 缺省 `false` ⇒ 新客户端**一个字节都不发**（判据：`publishing_presence_to_a_server_that_never_advertised_it_sends_nothing`） | **不受影响**：presence 不落盘，工程文件与指纹不变 | **不受影响**（同左） |

> 兼容性不能靠"版本号字符串比大小"论证 —— 那是给人看的。真正的判据是**行为**：
> `a_join_response_without_the_capability_field_reads_as_unsupported` 把协议 0.2.0
> 时代的字节（不含字段 6）解出来，断言客户端得出"不支持"，于是它不发标签 4。

## 6. 版本决策

| 版本 | 变更前 | 变更后 | 依据 |
|---|---|---|---|
| 协议版本（`proto/draftlink/VERSION`） | `0.2.0` | **`0.3.0`** | 新增标签与消息、新增字段：**向后兼容**，minor |
| 模型版本（`versions.lock.toml` `model_version`） | `0.1.0` | `0.1.0` | 模型层零改动（presence 不是 op） |
| 投影版本（`versions.lock.toml` `projection_version`） | `0.0.0` | `0.0.0` | 投影层零改动 |
| 产品版本 | 未发版 | 未发版 | B1 尚未发布，不随本次发版 |

> `versions.lock.toml` 的 `protocol_version` 必须与 `proto/draftlink/VERSION` 同步为 `0.3.0`；
> 该文件本身属契约级（改动需 ADR），但它**跟随**本变更单的协议版本决策，
> 因此按"同一变更单的一部分"处理，不另开 ADR（未改变版本真相源的**结构**）。

## 7. 生成物同步清单

- [x] `proto/draftlink` 定义已改（唯一改契约的地方）
- [x] `crates/proto` 生成代码已重生成（`crates/proto/gen/draftlink.v1.rs`，**生成物入仓，禁止手改**）
- [x] `packages/ui` 的 TS 类型已重生成 —— **不适用**（`packages/ui` 不消费协议类型，见 §3）
- [x] 契约文档已同步更新（本变更单 + `docs/contracts/README.md` 索引与消费者义务）
- [x] `versions.lock.toml` 的 `protocol_version` 已更新为 `0.3.0`
- [x] `toolchain.versions.json` 与 `versions.lock.toml` 仍逐项一致（`node scripts/check-codegen-consistency.mjs` 通过）
- [x] 三方一致性已校验：`proto` 定义 ↔ 生成代码 ↔ 契约文档

## 8. 回归范围

- [x] **L1 单元**：`cargo test --workspace`（受影响 crate 全量）
- [x] **L2 属性**：收敛性 / 幂等性 / 合法性属性测试**全量重跑**（P1–P9）——
      本变更不触碰 op 通路，属性测试是"没碰坏"的证据而不是"新功能"的证据
- [x] **L3 时序回放**：`tests/timeline-scenarios/` **23 组全量**重跑
- [x] **L4 性能**：本机无 GPU Runner（G-11），**未跑**；本次变更不触碰热路径
      （presence 走独立通道，且不进 op 处理路径），风险接受人：@draftlink/platform（见 §9）
- [x] **L5 长跑**：`networked_long_run` 一轮（门禁内那 2 秒墙钟 × 4 段 + 4 个种子）；
      **小时级那一轮仍需人**（G-14 残留），本变更不改变这一结论
- [ ] L6 剪映版本回归：不适用（不触碰投影）
- [ ] 存量工程迁移演练：不适用（无存量工程，且工程格式未动）
- [x] **新增的契约测试**（全部在 `crates/sync`）：
  - `presence/relay_tests.rs`（8 条，L1）：扇出**不含自己**、只取最后一条、重复调用结果相同、
    空 `frames` = 纯轮询且**不留位置**、表满淘汰**最久没更新**的（含"倒序插入"的反向用例，
    排除"其实是按字典序淘汰"的假象）、更新已存在的 actor **不**触发淘汰、离开幂等、
    `remember` 共用同一上界；
  - `wire/tests.rs`（3 条）：请求/应答**过字节**逐字段不变（含 `100100/3` 微秒的播放头
    与空 `frames`）、能力位**两个方向**都不漂（尤其 `false` 不能变 `true`）、
    旧服务端的响应（无字段 6）必须被读成"不支持"；
  - `net/tests.rs`（3 条）：标签 4 **恰好**是 4 且 1/2/3 未动、未知标签仍报错；
    **光标真的过了一条 socket** 被另一个客户端看到（含"看不到自己"与"两边各看各的"）；
    一百帧光标过网络之后指纹 / pending / acked 计数**分毫未动**（含"发出 + 丢弃 = 调用次数"
    这条会计等式与上下界两侧）；
  - `tests.rs`（2 条）：两个会话共享**同一份**房间时扇出真的走通（且夹具自检先证明
    一次编辑能互见 —— B-35 的教训），房间 `audit_len` 与指纹逐字节不变；
    **服务端没自报支持时一个字节都不发**（用计数传输断言 `presence()` 从未被调用）。
- [x] **判据验过会红**：去掉能力位守卫 + 去掉"不回传自己"的过滤后，
      **4 条判据同时变红**（含真实 socket 的 `a_cursor_reaches_the_other_client_over_a_real_socket`、
      `relay_fans_out_everyone_else_and_never_the_sender`，以及两条会话级判据）；恢复后全绿。
- [x] **新增/修改的时序用例**：**无需新增**（`net/tests.rs` 的 `unknown_tag_is_refused_not_defaulted`
      把 `4` 从"未知标签"里移除 —— 这是本次变更**必然**要改的一处既有判据，因为 4 从
      未定义变成了 `Presence`）。**这一条是刻意判断，不是遗漏**：L3 的时序用例描述的是
      **op 集合与到达顺序**，而 presence 根本不产生 op、不进指纹、不进审计流 ——
      它不在时序用例的表达范围内（与 CHG-2026-001 对"分页"的处置同理）。

## 9. 评审记录

> ⚠️ **评审形式说明（与 CHG-2026-001 同一诚实边界）**：本次实施在**单人、无网络的本地会话**中进行，
> **不存在**三个独立的评审人。下表是**按三个角色各自的范围**做的自查，每条都给出了
> 该角色**可能提出的反对意见**及其处置。它满足"逐端有结论、反对意见不得以线下讨论结案"的
> **形式**要求，但**不满足**"独立第三方视角"的**实质**要求 —— 已登记为缺口 **G-58**，
> 待有真实团队时在 PR 上补真实评审。请勿把本表读成"三方已签字"。

| 角色 | 评审人 | 结论 | 时间 | 意见摘要 |
|---|---|---|---|---|
| 内核 owner | @draftlink/kernel（自查） | 有保留 | 2026-09-25 | **反对意见**：`PresenceRelay` 引入了一个新的**服务端状态**，而它按 actor 存 —— actor 是客户端自报的（本阶段无认证）⇒ 这是一个内存增长入口。**处置**：① 加上界 `MAX_RELAY_ACTORS = 64` 与**可见**淘汰计数；② 淘汰规则**不用**客户端墙钟（不可比、不可复现），改用表内自增序号；③ 判据覆盖"表满""更新不淘汰""倒序插入"三种形态。**保留意见**：房间成员表（`ClientRoom::members`）有同样的"按唯一 actor 增长"形状且**未**加上界，已登记为新缺口 **G-60** |
| 平台 | @draftlink/platform（自查） | 同意 | 2026-09-25 | 服务端侧是"路由免费、语义一行"：`frame_room_id` 与 `serve_directory_frame` 自动覆盖新标签，`PersistentRoom::handle_presence` 只转发给房间。**反对意见**：presence 会不会被误当成 op 落盘？**处置**：`handle_presence` **不调用** `self.push`（那是唯一落盘路径），并用判据钉住"一百帧光标之后审计流长度不变" |
| 客户端 | @draftlink/client（自查） | 同意 | 2026-09-25 | 仓库内唯一客户端是 `ClientSession`，本次一并实现 `publish_presence`，因此**不存在**"旧客户端"。**反对意见**：把"服务端不支持"与"被预算节流"都做成"没发出去"，会不会让功能静默失效？**处置**：三态结果 `PresencePublish{Sent, Throttled, Unsupported}`，并写明 `Unsupported` **必须让用户看见**；另加判据"不支持时一个字节都不发、也不记成已广播" |
| 剪映适配 owner | 不适用 | — | — | 本次不触碰投影映射（`crates/jianying` 零改动），因此不触发该角色的评审 |

## 10. 归档

- [x] 变更单状态改为 `archived`
- [x] 已在本目录 `README.md` 的索引表中登记本编号
- [x] 相关 ADR 已建立 / 已更新 —— **不适用**：本次刻意*避免*了架构级改动
      （引入单向帧），因此没有新的架构取舍需要记录（这条"为什么不做"本身写在 §1）
- [x] 剪映支持矩阵 / 支持矩阵已更新（若受影响）—— 不适用（不触碰投影）
- [ ] 变更日志条目已写（面向用户的语言）—— 待 B1 首次发布时统一撰写（尚未发版）
- [x] `docs/process/known-gaps.md` 已同步：**G-59 关闭**；新增 **G-60**（房间成员表无上界）
