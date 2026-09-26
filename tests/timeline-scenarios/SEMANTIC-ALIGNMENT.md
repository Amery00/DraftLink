# 阶段 0 · 内核与用例的语义对账（我自查发现的偏差）

> 这份文件记录的是**我（内核实现者）在写完后回头对账时发现的不一致**，
> 不是流程文档。目的是让"用例期望"与"内核实际行为"的差异**可见**，
> 而不是让它们默默躺在两个文件里互相矛盾。
>
> 对账时间：阶段 0 交付自检。
> **更新（B0）**：L3 时序回放驱动已落地（`crates/server/tests/timeline_scenarios.rs`），
> 8 组用例**已在真实回放**。下面带「已修正」/「已关闭」标记的条目就是驱动跑起来之后的结论；
> 驱动抓出的内核缺陷见 `docs/process/known-gaps.md` §3.2 的 B-14～B-20。
>
> 相关：`crates/model/`、`tests/timeline-scenarios/`、`docs/process/known-gaps.md`

---

## 结论先说

阶段 0 的用例库与内核实现原本存在**一处语义级偏差（K-01）**和若干格式约定差异。
**K-01 已在 B0 修正**：`apply_move` 现在按 `place_clock` 做 LWW，并且定序按
README §2.2–§2.4 的**分组**（`at_head` / `middle` / `at_tail` + 闭包 + 组内 Kahn）实现，
S0-01 与 S0-08 的期望值**已成为真实门禁判据**（驱动实测通过）。

---

## K-01 · 并发移动同一片段：~~用例假设了 LWW，内核按到达顺序取最后一次~~ → **已修正**

> **本条已关闭（B0）**。下面保留原文是为了记住这个坑，**不要**再按原文的结论行事。
> 修正内容：
> 1. `apply_move` 现在按 `place_clock`（最后一次写入锚点/位置的逻辑时钟）做 **LWW**；
> 2. 定序按 README §2.2–§2.4 实现：锚点解析 → `at_head`/`middle`/`at_tail` 分组（带**闭包**）
>    → 组内确定性 Kahn（就绪集合取"最后放置时钟"最小者）→ 组优先级拼接；
> 3. 驱动已能判定 S0-01 / S0-08 的 `order.*`、`resolved.*`、`clip.*.anchor.*`。
>
> 修正过程中发现的两条**规范缺口**（已同步回 README §2.2 的措辞）：
> - 分组闭包必须**双向且取不动点**："锚在 at_head 成员**之前**"也要进 at_head（否则被移到头部的
>   片段会把它前面的片段落在后面）；对称地，"锚在 at_tail 成员**之后**"要进 at_tail。
> - `middle` 只能在闭包收敛**之后**计算，否则同一片段会同时属于两组 ⇒ 顺序表出现重复条目。

**原文（历史记录，结论已作废）**

`tests/timeline-scenarios/scenarios/S0-01-concurrent-move.json` 期望：
alice 与 bob 并发移动同一个片段 `c3`（lamport 相同，bob 决胜）后，
最终顺序为 `["c1", "c3", "c2"]` —— 即 **bob 的移动赢**（LWW）。

而当时的内核 `apply_move` 是**顺序应用**：后到达的 move 覆盖前一个，
且 `reorder_sequence` 按锚点解析。对这份用例的具体输入：

- alice 的 move：`c3` 插到 `c1` 之前 → 顺序表 `[c3, c1, c2]`
- bob 的 move：`c3` 插到 `c2` 之前 → 顺序表 `[c1, c2, c3]`（c3 本来就在 c2 之后）

于是最终是 `[c1, c2, c3]`，与用例期望的 `[c1, c3, c2]` **不同**。

**当时的根因**：用例把"并发移动同一片段"当成了 **LWW 属性**（谁的 opId 大谁赢），
但当时的 op 载荷里**没有携带 before 值**（原锚点/原位置），内核因此无法判断
"这两次移动是针对同一原状态的两个并发候选"，只能按到达顺序应用。

**为什么当时不在阶段 0 直接加上 `from_*` 字段**：
`proto/draftlink/op.proto` 已冻结为 v0，加字段属于**不兼容变更**。
**事后结论**：真正的解法**不需要** `from_*` —— 用"最后一次放置的**逻辑时钟**"
（`place_clock`）就能定义 LWW，而它是**模型内部状态**，不是 wire 契约字段，
因此**不必走契约变更流**。这条经验值得记住：**先问"这个信息是否已经在状态里"**，
再考虑改契约。当前层 0 的 op 无 `from_*` 也足以达到 S0-01 的收敛与 LWW 语义。

### 仍然存在的、真正需要契约变更的能力（保留登记）

- **撤销的精确逆操作**：`MoveClip` / `TrimClip` / `DeleteClip` / `SetProperty` / `SetTrack`
  的逆需要 op 载荷里保存 **before 值**。阶段 0 的处置是让它们返回"暂不可撤销"的**可见**结果
  （`crates/model/src/apply.rs` 的 `invert`），而不是做一个会丢数据的假撤销。
  这一条**确实**需要走 `docs/contracts/CHG-*.md`。

---

## K-02 · `anchor.clip_id` 的空串 ↔ `None`（**已定为规范**）

**规范（三种表示必须一致，驱动负责转换）**：

| 语义 | JSON 表示 | 内核表示 |
|---|---|---|
| 轨道头部 | `{"clip_id": "", "before": true}` | `Anchor { clip_id: None, before: true }` |
| 轨道尾部 | `{"clip_id": "", "before": false}` | `Anchor { clip_id: None, before: false }` |
| 锚定到某片段之前 | `{"clip_id": "c1", "before": true}` | `Anchor { clip_id: Some("c1"), before: true }` |
| 锚定到某片段之后 | `{"clip_id": "c1", "before": false}` | `Anchor { clip_id: Some("c1"), before: false }` |

**约定**：`clip_id` 为空表"轨道端点"，**头/尾由 `before` 决定**（`before=true` = 头）。
前端 `packages/ui/src/timeline/layout.ts` 的 `resolveAnchorIndex` 已按此实现，且是单一函数，
改动集中在一处。

**对账结论**：三处（JSON 用例、内核 `Anchor`、前端 TS）表示法不同但映射规则一致，
**不构成偏差**。驱动必须暴露一个统一的转换函数，不允许各调用点自己判断。

---

## K-06 · "时间型轨道的位置存哪" —— 权威答案是**派生**

前端 `packages/ui/README.md` §7 提出的问题：proto 里 `Clip` 没有独立的落库位置字段，
前端该读哪里？

**权威答案（阶段 0 冻结，与 ADR-0002 / ADR-0003 一致；2026-09-27 按 CHG-2026-004 修订措辞）**：

- 时间型轨道的位置**真相**是**位置意图** `Timeline.placement_intents[clip_id]`
  （由插入载荷的 `start` / 移动的 `to_start` 经 LWW 写入，`crates/model/src/timeline.rs`），
  它是**状态的一部分**，参与收敛与状态指纹（指纹里的 `I|` 行）；
- `Clip.start` 是**派生结果**（= `max(意图, 前一段结束点)`，即重叠推后之后实际落在哪），
  它**也**在状态指纹里（`C|` 行的 `start`），但它是意图、时长与活片段集合的函数；
- **对外的位置一律以 `derive_track()` 的结果为准**：`DerivedSpan.start`。
  前端与投影器**只读 `DerivedSpan`**，不直接读 `Clip.start`。

为什么这样分层？`placement_intents` 是"用户意图"，`DerivedSpan.start` 是"实际落点"。
两者在多数时候相等，但在**重叠被推后**之后就不相等了 ——
如果前端读 `Clip.start`，用户会看到一个和实际渲染不一致的位置。

> **措辞修订（B-52 / CHG-2026-004）**：本节原先写"`Clip.start` 是用户意图"。
> 那句话在 B-52 修好之前是**错的**（`Clip.start` 被重叠推后改写，因此它既不是纯意图、
> 也不是纯派生 —— 而"它同时当两者用"正是 B-52 的成因：推后是**单调**的，于是终态取决于
> 推后按什么顺序发生）。现在这句话指的是 `placement_intents`。**上面那条结论不变且更强**：
> 前端读 `derived.start` 是正确实现，而且现在**内核自己**也遵守这条分层（布局 = 意图的纯函数）。

**因此：前端读 `derived.start` 是正确实现，不是待对齐项。** 保持现状。
"`derived` 缺失 → 报诊断并跳过渲染"的行为也是正确的：它把"派生引擎没回填"
变成可见问题，而不是让前端猜一个位置。

**术语统一**：proto 里的 `Clip.derived: DerivedSpan` 字段是**传输载体**（把派生结果
送到 UI 侧），不是"落库字段"。`proto/draftlink/timeline.proto` 的注释已说明
"不落库、不参与 CRDT 收敛"。

---

## K-07 · `RepairNotice` 的字段名：`before`/`after` vs `before_json`/`after_json`

- proto：`RepairNotice { op_id, rule, message, before_json, after_json }`
- 内核：`RepairNotice { op_id, rule, message, before, after }`

**处置（B0 已落地一半，剩余部分仍待契约流）**：

1. **线格式层面已按 proto 命名**（这是真正影响互操作的那一半）：
   `crates/sync/src/wire/mod.rs` 的 `repair_to_wire` 明确写进 `before_json` / `after_json`，
   并有测试 `repair_notice_uses_proto_field_names` 钉住。因此**跨端传输的形状是正确的**，
   不会出现"客户端写 `before`、服务端读 `before_json`"这类静默字段丢失。
2. **内核字段名仍是 `before`/`after`**：改名是纯机械重命名，但它触碰
   `crates/model`（README §1 第 2 条「数据模型」），因此**仍须走变更单**。
   在变更单落地前，**禁止**依赖内核字段名做解析 —— 一切跨边界的地方走 `wire` 适配层。

> **这一条顺带澄清了一个更重要的判断**：K-07 从阶段 0 起被记为"命名不一致"，
> 但真正危险的不是名字，而是**当时根本不存在线格式编码** ——
> `crates/sync` 自己定义了一套同名结构体，只在注释里写了一张"字段编号照抄 proto"的对照表。
> 于是 proto 是名义上的真相源，实际跑的是手写镜像，两边可以各自漂移而**没有任何机制能发现**。
> B0 补上了 `wire` 适配层与 `WireLink`，这个漂移通道才被真正关掉（见 known-gaps 的 G-51）。

---

## K-03 · `tracks[].owner_hint` 在 JSON 里是空串

内核是 `Option<String>`（`""` ↔ `None`）。同 K-02，属序列化约定。

---

## K-04 · 用例里的 `"kind": "sequence"` 是小写

proto 枚举是 `TRACK_KIND_SEQUENCE`，内核是 `TrackKind::Sequence`。
**处置**：JSON 用小写 `sequence` / `timed` 作为规范形式，驱动负责映射。
选择小写是为了让人写用例时不必记住 proto 的枚举前缀。

---

## K-05 · 用例的 `delivery` 是"每端到达顺序"，不是"执行顺序"

用例用 `delivery: { alice: [s1, s2], bob: [s2, s1] }` 表达每个副本的到达顺序。
这是**正确且必要的**表达方式（否则无法测试乱序），但要求驱动必须支持
"同一组 step、每端不同的应用顺序"。阶段 0 的 `TimelineStore::apply` 天然支持，
驱动不需要额外能力。

### 补充（B0）：同一批乱序判据现在在**字节层**也跑一遍

`crates/sync/src/wire_link/tests.rs` 的 `out_of_order_arrival_still_converges_over_bytes`
把"正序与逆序得到同一指纹"这条判据换到 `WireLink`（消息真的经过 proto 编解码）上重跑。
理由：乱序下的收敛判定依赖 `deps` 与 `opId` 完整到达，而**编码丢字段**恰恰会让它失效 ——
那是"只在内存里成立"的典型假设。

---

## 对账清单（其余项目已核对一致）

| 项 | 状态 |
|---|---|
| `Rational` 用 `{num, den}` 表达，禁浮点 | ✅ 用例与内核一致 |
| 时间量单位（用例用"微秒"，内核 `Rational` 精确表示） | ✅ 一致 |
| `delete_clip` 的 `policy` = `eager` / `recycle` | ✅ 一致 |
| `repair` 规则名（`overlap_push_back` / `zero_duration_to_one_frame` 等） | ✅ 用例不与规则名强耦合，只查 `applied`/`converged` |
| `applied_ops` 计数语义（`Applied` 才计，`Duplicate`/`Rejected` 不计） | ⚠️ 需驱动明确：本文件约定**只计 `Applied`** |
| 逻辑时钟：`lamport` 相同 → `actor` 字典序 → `seq` | ✅ 与 `LogicalClock` 的 `Ord` 派生一致 |

---

## K-08 · 顺序表必须是锚点的纯函数（阶段 0 自检抓到的**真实收敛缺陷**）

**这是阶段 0 交付自检中唯一一个"真 bug"，值得单独记清楚。**

### 症状

内核第一版把片段"插到顺序表的某个下标"。它在单副本上完全正确，却有一个致命性质：
**顺序表是"到达顺序"的函数，而不是"锚点状态"的函数**。

```
初始            顺序表 = [c1]
alice 插 cA 在 c1 之前  →  [cA, c1]
bob   插 cB 在 c1 之前  →  [cB, c1]
alice 收到 cB    →  [cB, cA, c1]
bob   收到 cA    →  [cA, cB, c1]      ← 两端永久发散
```

发散的表现不是崩溃，而是**两个客户端对"片段排第几"有不同看法**。
按手册 §5.2 的分级，这属于 **D0 级（可能丢/静默覆盖用户剪辑）** 的温床：
用户会继续在各自看到的顺序上编辑，越编越远。

### 为什么 L2 属性测试没能拦住它（以及这是好事）

`crates/model/tests/properties.rs` 的 P1（收敛与到达顺序无关）**本来会拦住它**。
但它当时没跑到 —— 本机没有 Rust 工具链。这条缺陷是**人工对账**发现的：
在核对"用例期望 vs 内核行为"时，发现并发插入同一锚点的终态取决于谁先到。

这说明一件重要的事：**L2 属性测试的价值不在于"跑绿"，而在于它写下来之后，
人会被迫去想"这个不变量真的成立吗"**。如果当时没写 P1，这个缺陷会一直活到 B1。

### 修法

顺序 = **锚点的纯函数**：

1. 建图：锚定 `X` 之前 ⇒ 本片段 → `X`；锚定 `X` 之后 ⇒ `X` → 本片段；锚点为轨道端点 ⇒ 不加边。
2. **确定性拓扑排序**：就绪集合内一律取 `clip_id` 字典序最小者。
   这是"到达顺序无关"的唯一来源 —— 顺序由**内容**决定，不由**到达**决定
   （与 ADR-0005 对 `HashMap` 的否决是同一个道理）。
3. 成环（锚点互指）时按 `clip_id` 顺序打破，并产出可见修复 `anchor_cycle_broken_by_clip_id`。
4. 锚点降级（fallback 生效）时产出可见修复 `anchor_fallback_applied`。

**顺序表仍然存在，但定位从"状态"降级为"缓存"**：它每次都由锚点重算，
没有任何操作可以直接写它。`reconcile_sequences` 是它唯一的生成入口。

### 同时被这条修复纠正的两件事

- **`Eager` 与 `Recycle` 必须行为不同**：`Eager` 让片段退出定序（不再占槽位），
  `Recycle` 保留槽位（回收区的定义）。这正是 `Tombstone.policy` 存在的理由 ——
  如果两种策略行为相同，那个字段就是装饰（见裁决记录 C2）。
- **移动操作不再"手工插到某处"**：`MoveClip` 只改锚点，顺序交给重建。
  手工插入就是把到达顺序写进状态。

### 回归测试

- `concurrent_insert_at_same_anchor_does_not_diverges`（两端顺序 + 指纹必须相同）
- `same_anchor_insert_order_is_stable_across_three_replicas`（三种到达顺序 → 同一结果，对应 VS-02）
- `eager_delete_exits_ordering_recycle_keeps_slot`（两种策略状态可区分）
- `anchor_cycle_is_broken_deterministically_and_visibly`（成环不丢片段、不死循环、可见）

---

## crdt 裁决记录（12 个语义分歧点的结论）

`crates/crdt` 第一版在"`crates/model` 尚未落盘"的前提下写成，因此自建了一套类型与状态机，
落盘后成了**两个真相源**。返工时它提出了 12 个"机械替换会改语义"的点，以下是逐条裁决。
这些结论的价值在于：**它们解释了"为什么 crdt 不再持有状态"**，而这个判断比当时的代码重要。

| # | 分歧 | 裁决 | 依据 |
|---|---|---|---|
| **C1** | `draftlink-crdt` 还有没有存在理由？（`TimelineStore` 已提供 apply / 指纹 / 锚点保持 / 重叠推后 / 撤销栈） | **收窄为"传输层需要的时钟工具"**：顺序定序、LWW 写入集、回收窗口**归 model**（它们是模型语义）。crdt 只留 `VersionVector` + 时钟纯函数 + 诊断流。若最终只剩纯函数，应并入 `draftlink-sync`（需 ADR） | 状态只能有一个真相源；ADR-0005 的同一逻辑 |
| **C2** | `Tombstone` 没有 `policy`，"eager 退出定序 / recycle 保留槽位"无法表达 | **给 `Tombstone` 加 `policy: DeletePolicy`**。不靠 `recycle_window_ms > 0` 反推意图（那是用数据猜语义，组合一变就静默出错） | 语义决定要显式记录 |
| **C3** | 删除先到、插入后到时的收敛：墓碑在 `Clip` 内，要"删除一个还没见过的 clip_id"就必须造占位 `Clip` | **由 `TimelineStore::apply` 负责造占位墓碑**，不要靠契约层保证因果到达 | 同步层不做语义（§2 依赖规则 3） |
| **C4** | LWW 平局需要 `V: Ord`，而 `Anchor` / `serde_json::Value` 不满足 | **平局不可能发生**：`LogicalClock` 派生 `Ord` 且在 `lamport` 相同时用 `actor` 决胜，而同一 actor 的同一个 `(lamport, seq)` 只会产生一条 op（重复投递已被幂等层拦掉）。因此属性 LWW 按**写入时钟严格全序**即可，不需要值比较 | 已有全序就不该再造一个 |
| **C5** | `DeletePolicy` 无 `Unspecified`、无 `Ord`，并发删除的合并规则无法表达 | **只要任一端是 `Recycle` 就保留回收区**（放宽窗口）。宁可多留一会儿可找回的锚点，也不要把并发插入变成静默丢失 | 最贵风险前置：插入丢失是数据事故 |
| **C6** | 两套 `observe`（model 是同 actor `seq+1`；crdt 是 `max(seq)+1`） | **只保留 model 那一套**，删除 crdt 的包装 | 时钟规则只能有一份 |
| **C7** | `compare_clock` 与 model 的 `clock_total_order` 重复 | **保留 model 的 `clock_total_order`**，删除重复实现 | 同上 |
| **C8** | `Anchor` 边界：model 用 `Option<String>`，crdt 用空串 | 纯机械差异，**已定为规范**（见 K-02）。`fallback_anchor: None` = 无可回退，回退到锚点片段自身的位置或轨道端点 | 语义一致，只是表示法 |
| **C9** | `Cursor` 该放哪（proto 里在 `timeline.proto`，语义属模型，但 model 未导出） | **归属 model**：presence 的坐标语义属模型；`crates/sync` 暂存定义时必须标注"model 提供后立即删除" | 类型归属按语义，不按"谁先用" |
| **C10** | 派生时长与 `clip.duration()` 的关系 | 见 K-06：**对外位置与时长一律取派生结果**；`clip.duration()` 是用户意图，返回 `Option`（负值交修复器） | ADR-0003 |
| **C11** | `Track.owner_hint` 是 `Option<String>` | 纯机械差异，已对齐 | 与 K-03 同一约定 |
| **C12** | `Clip` / `Track` / `PropertyOverride` 无 `Eq`（`serde_json::Value` 不实现 `Eq`） | 任何持有它们的类型只能是 `PartialEq`。**指纹走字符串**（`state_fingerprint`），不依赖 `Eq` | 已有更可靠的比较手段 |

### 被删除而不是被保留的代码（附理由）

返工期间产生的 9 个 `*.rs.parked` 素材（约 149 KB：`document` / `time` / `op` / `lww` /
`order` / `recycle` / `state` / `traits` + 一份自写收敛测试）**整体删除**。

理由：它们**从未被编译过**，且与 model 的语义存在多处已确认的不一致（上表 C2/C4/C5/C8/C10/C12）。
留在一个「未登记、不参与编译」的角落里，只会让后来的人以为"这是待接线的实现"。
**判断留下了（上表），未编译的代码没有留下** —— 这是刻意的取舍。

---

## K-01 补充：为什么这些分歧不在阶段 0 直接修

上表里有若干项（C1 的 crate 归属、C9 的 `Cursor` 归属）**涉及结构调整**而非纯语义对齐：

- 移动 `Cursor` 到 model 是**契约级变更**（它出现在 `proto/draftlink/timeline.proto`），
  要走变更单 + 三方评审（§3、§10 硬规矩 1）；
- 把 `draftlink-crdt` 并入 `sync` 会改变**架构边界**，属 ADR 范畴。

阶段 0 的正确动作是**把这些判断写成文字并登记**，而不是在收尾阶段做结构性搬迁 ——
后者会在没有编译验证的情况下同时改动依赖图与语义，风险远大于收益。

---

## 这份对账文件什么时候可以删

当 K-01 通过契约变更（`CHG-*.md`）落地、S0-01 的期望值成为真实门禁判据之后，
本文件可以合并进 `tests/timeline-scenarios/README.md` 的"语义约定"一节。
在那之前，**它必须跟着仓库走** —— 它是"用例与内核为什么不一致"的唯一书面解释。
