# DraftLink · 时间线时序用例（数据 + 驱动）

本目录是《开发流程手册》**§1.1** 定义的「数据 + 驱动」目录：`scenarios/` 下是**纯数据**——一组确定性的时序用例（JSON），驱动则是 `crates/server/tests/timeline_scenarios.rs` + `crates/server/tests/l3/`（不归本目录维护，也不在本目录编译）。驱动严格按本文件描述的 schema 解析每个 JSON：先按 `tracks` / `clips` 建出初始时间线，再按 `delivery` 给出的到达顺序把每个 step 投递给各副本与服务端，回放结束后逐条判定 `expect.assertions`。

> **驱动状态（B0 完成）**：已落地并在 CI 的 `test-l3` job 里跑。
> 它实现的内容：schema 校验（含 `id` 与文件名一致、`actors` 唯一、`delivery` 覆盖每个实例、
> `reconnect` 只引用本人的 offline step、断言恰好一个操作符）、按 `delivery` 的
> **多副本 + 服务端**回放、以及 §1.5 判定表的**全部** path。
>
> **8 组用例 100% 可判定，未支持路径 0 条。** 曾经未实现的那五项
> （`pending_intents` / `acked_intents` / `rejected_intents` / `offline_ops_created` /
> `offline_ops_merged`）依赖 `draftlink-sync` 的 `ClientSession`；它已落地，
> 所以驱动现在走的是**真实会话路径**：本地 op 进 pending → 服务端回声确认 → 从 pending 摘掉。
> `unsupported_assertions_are_listed_not_skipped` 精确断言"清单必须为空"——
> 将来若又出现判定表之外的 path，`evaluate` 会返回 `Unsupported` 并让门禁红，
> 而**不是**静默返回一个看似合理的 0。

三条底线：

1. **只放数据**：本目录不写 Rust、不引依赖、不参与编译；JSON 是验收基线唯一的载体。
2. **必须确定性**：同一份 JSON 在任何机器、任何时刻回放，结果逐字段相同；不许依赖 wall clock、随机数、真实网络或真实文件系统。
3. **端到端一致**：每个 step 实例必须在**每一个** actor 的 `delivery` 列表里至少出现一次，否则副本之间会因缺 op 而不一致，`all_replicas_equal` 必然失败。

---

## 1. 格式规范

### 1.1 顶层结构（逐字段）

```jsonc
{
  "id": "S0-01",                 // string，必填，与文件名前缀一致
  "title": "中文标题",            // string，必填
  "source": "§1.2 / WS2-01",     // string，必填，设计文档条目号
  "schema_version": 1,           // int，必填，恒为 1
  "notes": "中文补充说明",         // string，可选
  "actors": ["alice", "bob"],    // string[]，必填，至少 1 个；元素唯一
  "tracks": [                    // 初始时间线轨道，必填（可为空数组）
    { "track_id": "v1", "kind": "sequence", "index": 0, "locked": false, "owner_hint": "" }
  ],
  "clips": [                     // 初始时间线片段，必填（可为空数组）
    {
      "clip_id": "c1",
      "track_id": "v1",
      "asset_id": "asset-a",
      "source_in":  { "num": 0,    "den": 1 },
      "source_out": { "num": 3000, "den": 1 },
      "anchor": { "clip_id": "", "before": false, "fallback_anchor": "" }
    }
  ],
  "steps": [                     // 必填，非空
    {
      "id": "s1",                // string，必填，在 steps 内唯一
      "actor": "alice",          // string，必填，必须 ∈ actors
      "lamport": 1,              // int，可选；省略则由驱动按该 actor 本地计数器自动分配
      "seq": 1,                  // int，可选；同上
      "connection": "online",    // "online" | "offline"，可选，默认 "online"
      "wall_clock_ms": 1700000000000,  // int，可选；仅展示/审计，绝不参与顺序判定
      "repeat": 3,               // int，可选，默认 1；见 §1.3
      "op": { "kind": "move_clip", "...": "见 §1.2" }   // 必填
    }
  ],
  "delivery": {                  // 必填；每个副本的到达顺序
    "alice": ["s1", "s2"],
    "bob":   ["s2", "s1"]
  },
  "reconnect": {                 // 可选，信息性；驱动会校验一致性（见 §1.4）
    "actor": "alice",
    "held_steps": ["s1#*"],
    "merged_steps": ["s1#*"]
  },
  "expect": {
    "converged": true,                                    // bool，必填；恒为 true
    "final_order": { "v1": ["c1", "c2"] },                // object，可选；每轨道最终**存活**片段顺序
    "assertions": [                                       // 数组，必填，非空
      { "actor": "alice", "path": "clip.c1.anchor.clip_id", "eq": "c2" },
      { "path": "all_replicas_equal", "eq": true }
    ]
  }
}
```

字段纪律：

- `schema_version` 恒为 `1`；不兼容改动必须提升版本号并同步驱动。
- `actors` 元素唯一；`steps[].actor` 必须是 `actors` 之一。
- `id` 必须与文件名前缀一致（`S0-01-concurrent-move.json` → `S0-01`）。
- `steps[].id` 在 `steps` 内唯一；`repeat` 展开后的实例 id 形如 `s1#1`、`s1#2`。
- 枚举值一律用小写英文：`kind` ∈ `sequence` / `timed`，`connection` ∈ `online` / `offline`，`policy` / `on_anchor_deleted` ∈ `eager` / `recycle`。

### 1.2 op 种类（`op.kind` 决定其余字段）

| `kind` | 字段 | 语义与约束 |
|---|---|---|
| `insert_clip` | `clip`（**完整** clip 对象，必须含 `anchor` 字段）、`on_anchor_deleted`（`eager`\|`recycle`） | 并发插入的入口；`on_anchor_deleted` 决定锚点被并发删除时这次插入的墓碑策略 |
| `move_clip` | `clip_id`、`to_track_id`、`to_anchor`（Anchor）、`to_start`（Rational）、`keep_linkage`（bool） | 序列型轨道移动 = **改锚点**；时间型轨道移动 = 改位置；两者不可混用 |
| `trim_clip` | `clip_id`、`new_source_in`（Rational）、`new_source_out`（Rational）、`ripple`（bool） | 边界夹取；`ripple` = 是否顺移后续片段 |
| `delete_clip` | `clip_id`、`policy`（`eager`\|`recycle`）、`recycle_window_ms`（int） | `recycle` 时开回收窗口，窗口内并发插入仍可找回锚点（见 §2） |
| `set_property` | `target_id`、`key`、`value_json` | 属性走 LWW；`value_json` 是**字符串**，其内容是 JSON 字面量（如 `"\"80\""`） |
| `set_track` | `track`（**完整** track 对象） | 轨道结构变更 |
| `undo` | `actor`、`undone_op_ids`（**step id** 列表）、`redo`（bool） | 按人独立；`undone_op_ids` 只能引用**该 actor 自己**的 step，驱动会解析成 OpId |

Anchor 对象：

```jsonc
{ "clip_id": "c1", "before": true, "fallback_anchor": "" }
// clip_id == "" → 轨道头部（before=true）/ 轨道尾部（before=false）
// before       → true = 插在锚点之前；false = 插在锚点之后
// fallback_anchor → 锚点被并发删除时回溯到的锚（保证插入不丢）
```

### 1.3 `repeat` 规则

`"repeat": n` 表示该 step 实例化 n 次，实例 id 依次为 `"<id>#1"`, `"<id>#2"`, ..., `"<id>#n"`。

- op 内所有字符串字段里的占位符 `${i}` 会被替换成实例序号（从 1 起）。
- `lamport` / `seq` 未显式给出时，**每个实例各占该 actor 的一次自增**（按实例序号递增）。
- `delivery` 里可以用 `"<id>#*"` 代表该 step 的全部实例，按 `1..n` 顺序展开。

### 1.4 `delivery` 与 `reconnect` 规则

`delivery`（必填）：key 是 actor，value 是该副本的**到达顺序**列表。

- 每个 step 实例（含 `#*` 展开后的每一个）必须**至少出现一次**在**每一个** actor 的列表里；缺 op 会导致该副本状态不同步、`all_replicas_equal` 失败。
- 同一个 id 在同一个列表里出现多次 = **重复投递**（用于幂等场景，见 S0-05）。
- 列表顺序 = 该副本的 op 到达顺序（用于乱序场景，见 S0-01 / S0-04 / S0-07）。
- 创建者自己的 op 也会经由列表回送到自己（服务端 echo），不能省略。

`reconnect`（可选，信息性）：驱动会校验一致性，违反即报错。

- `actor` 必须 ∈ `actors`。
- `held_steps` 的每一项必须是「**该 actor 的、且 `connection` 为 `"offline"` 的 step**」的 id（可用 `#*`）。
- `merged_steps` 约束同上。

### 1.5 断言 `path` 迷你语言

驱动支持的**全部**形式（不要写别的）：

| `path` | 取值类型 | 含义 |
|---|---|---|
| `clip.<clip_id>.anchor.clip_id` | string | 该片段当前锚点指向的 clip_id（`""` = 轨道端点） |
| `clip.<clip_id>.anchor.before` | bool | 该片段当前锚点的偏向 |
| `clip.<clip_id>.anchor.fallback_anchor` | string | 该片段当前锚点的回溯锚 |
| `clip.<clip_id>.track_id` | string | 该片段所在轨道 |
| `clip.<clip_id>.source_in` | `{"num":N,"den":D}` | 素材内切点 |
| `clip.<clip_id>.source_out` | `{"num":N,"den":D}` | 素材出点 |
| `clip.<clip_id>.deleted` | bool | 有任何墓碑即 true（含 `recycle`） |
| `clip.<clip_id>.property.<key>` | string | 该片段某属性的当前值 |
| `derived.<clip_id>.start` | `{"num":N,"den":D}` | **派生**起点（ADR-0003：对外位置一律取派生结果，不读 `Clip.start`） |
| `derived.<clip_id>.duration` | `{"num":N,"den":D}` | **派生**时长 |
| `repairs_total` | int | 该副本已记录的修复项数（**口径见下**） |
| `repair.<rule>` | int | **指定规则名**的修复项数（见 §1.7；`>= 1` 表示"这条修复确实留下了记录"） |
| `track.<track_id>.kind` | string | 轨道类型 |
| `track.<track_id>.index` | int | 轨道层序 |
| `track.<track_id>.locked` | bool | 是否锁定（提醒语义，非互斥锁） |
| `track.<track_id>.owner_hint` | string | 段落归属提示 |
| `order.<track_id>` | string[] | 该轨道**存活**片段顺序 |
| `resolved.<clip_id>.target` | string | 锚点解析结果：`"__head__"` / `"__tail__"` / `<clip_id>` |
| `resolved.<clip_id>.before` | bool | 解析结果的偏向 |
| `resolved.<clip_id>.via` | string | 解析路径，见下 |
| `pending_intents` | int | 未确认意图数 |
| `acked_intents` | int | 已确认意图数 |
| `rejected_intents` | int | 被拒绝的意图数 |
| `applied_ops` | int | 去重后真正生效的 op 数（各副本应相同） |
| `duplicates_skipped` | int | 该副本收到的、(actor,seq) 已生效过的投递次数 |
| `deferred_ops` | int | 该副本收到的、"目标还不存在"而**被暂缓**的投递次数（**会**随时间被解决 —— 依赖到达后重放） |
| `refused_ops` | int | 该副本收到的、**终局拒绝**的投递次数（**不会**随时间被解决：替别人撤销、工程级属性写入） |
| `offline_ops_created` | int | 该副本 `connection:"offline"` 的 step 实例数 |
| `offline_ops_merged` | int | 其中最终被服务端确认的数量 |
| `wall_clock_seen_ms` | int | 该副本收到过的 step 的 `wall_clock_ms` 最大值；**仅展示/审计** |
| `version_vector.<actor>.lamport` | int | 该 actor 的 lamport 分量 |
| `all_replicas_equal` | bool | 所有 actor 副本 + 服务端的已确认状态**逐字段**相等 |

`resolved.<clip_id>.via` 的取值：`anchor`（目标存活）/ `recycle`（目标是回收窗口内的墓碑）/ `fallback`（回溯到非空 `fallback_anchor`）/ `fallback_boundary`（回溯后落到头/尾）/ `boundary`（原 anchor 的 `clip_id` 为空，直接落头/尾）。

> **修复项计数的口径（`CHG-2026-005` / G-68 起）**：明细是**集合语义** ——
> `TimelineStore.repairs` 里**没有两条完全相同**的通知
> （相等判据 = op id + 规则名 + 文案 + before/after），`repairs_total` 数的是
> "**不同的**修复事实"。这么定的原因是：修复项有**两条**到达路径
> （服务端在推送响应里裁决 / 拉回声后本地重放），它们是**同一件事** ——
> 不去重就会让同一条修复在提示条里出现两次、计数也多算一次。
> 注意去重键**不是** `(op_id, rule)`：一条 op 合法地产生**多条同规则**通知
> （一次插入把三个片段各推后一次就是三条 `overlap_push_back`），
> 按规则名去重会**静默吃掉**其中两条。因此 `repair.<rule>` 的期望值仍然可以写成
> 精确的 `N`（小场景远达不到明细上界 `REPAIRS_HISTORY_CAP = 4096`）。
> **"时刻"类判据（例如"修复在推送那一刻就可见"）在场景层表达不了** ——
> 场景断言只在整条用例回放完之后求值，且驱动不调用 `flush_to`（见 **G-72**）；
> 那一层由 `crates/server/tests/repair_visibility_over_the_wire.rs` 单独判。

### 1.7 修复规则名（`repair.<rule>` 的合法取值）

**为什么要能断言"修复发生过"**：只看最终状态，一个"静默修好"的实现会全部通过 ——
而§1.2 的纪律恰恰是"修复必须可见"。`repair.<rule>` 让"这条规则确实留下了记录"
成为可机械判定的断言。

规则名是**契约**（UI 文案、审计检索、断言都依赖它），**一旦发布不允许改名**；
新增规则是安全的。当前取值（唯一定义处是 `crates/model/src/apply.rs`）：

| 规则名 | 何时产生 |
|---|---|
| `zero_duration_to_one_frame` | 裁剪后时长 ≤ 0 ⇒ 夹到 1 帧 |
| `source_in_negative_clamped` | 入点早于素材起点 ⇒ 夹到 0 |
| `min_one_frame_enforced` | 裁剪结果短于一帧 ⇒ 恢复为 1 帧 |
| `trim_applied` | 裁剪正常生效（未触发夹取） |
| `move_applied` | 移动正常生效 |
| `anchor_self_reference_normalized` | 锚点指向自己 ⇒ 归一化为轨道端点 |
| `delete_tombstoned` | 片段被删除（`eager` 或 `recycle`） |
| `delete_tombstone_lww_overwrite` | 墓碑已存在，但本次删除的时钟**更新** ⇒ 墓碑改由本次写入记名（B-46；只有这种"另一条更新的删除"才报，同一条 op 重投是静默幂等） |
| `property_lww_overwrite` | 属性被更新的写入覆盖 |
| `property_lww_superseded` | **本端**的属性写入被一条更新的写入取代（败者；本端想写的值没有生效 ⇒ 必须可见。同一条 op 重投**不报**这条，那是静默幂等） |
| `move_lww_superseded` | **本端**的移动被一条更新的移动取代（败者；片段此刻在别人给的位置上） |
| `trim_lww_superseded` | **本端**的裁剪被一条更新的裁剪取代（败者；切点是别人写的那一份） |
| `project_property_not_applied` | 工程级属性未生效（需走变更单） |
| `track_created` / `track_index_replaced` / `track_kind_changed` | 轨道的结构性变更 |
| `track_lock_is_hint_only` | 轨道标记为 `locked`（**只是提醒**，不阻止编辑） |
| `sequence_order_changed` | 序列型轨道顺序被重算后发生变化 |
| `anchor_fallback_applied` | 锚点不可用，回退到 `fallback_anchor` 或轨道端点 |
| `anchor_cycle_broken_by_clip_id` | 锚点互指成环，按确定顺序打破 |
| `overlap_push_back` | 时间型轨道重叠，片段被推后 |
| `overlap_released` | 挤开某片段的重叠**已经不在了**（前一段被删掉或变短）⇒ 片段前移回到它的**位置意图**（B-52 / CHG-2026-004）。**刻意不叫 `overlap_push_back`**：往前挪却报"重叠推后"会把用户读到的成因搞错 |
| `tombstone_position_canonicalized` | 墓碑片段不参与布局，但它的 `start` 在状态指纹里 ⇒ 被规范化到它的位置意图（B-52 / CHG-2026-004；不规范化就是把"删除那一刻的历史位置"留在状态里） |
| `op_deferred_missing_target` | 该 op **本次**因目标不存在被暂缓 |
| `op_pending_missing_target` | 重放一轮后**仍然**在暂缓队列里（一直在等） |
| `undo_actor_mismatch` | 试图撤销别人的操作 ⇒ 拒绝 |
| `undo_nothing_to_undo` | 没有可撤销的操作 |
| `undo_not_invertible` | 该操作无法构建逆操作 |
| `undo_inverse_applied` | 逆操作已应用 |

> `op_deferred_missing_target` 与 `op_pending_missing_target` 的分工值得单独记住：
> 前者是"刚开始等"，后者是"一直在等"。**后者是"依赖永远不会到达"的唯一痕迹** ——
> 没有它，这类 op 会无声无息地躺在暂缓队列里（用户看到的是"我改了但一直没生效，
> 也没有任何提示"）。两者的完整说明见 `crates/model/src/timeline.rs` 的
> `deferred_notice` / `still_pending_notice`。

### 1.6 断言对象与判定操作符

断言对象字段：

- `actor`（可选）：省略 = **全局/服务端口径**，要求各副本一致。
- `path`（必填）：见 §1.5。
- 判定之一（必须恰好给一个）：

| 操作符 | 类型 | 含义 |
|---|---|---|
| `eq` | 任意 JSON 值 | 深比较相等 |
| `ne` | 任意 JSON 值 | 深比较不等 |
| `in` | 数组 | 值 ∈ 数组 |
| `same_as` | 另一个 actor 名（string） | 本 actor 在该 `path` 上的值与指定 actor 相等 |
| `gte` | int | 整数比较 `>=` |
| `lte` | int | 整数比较 `<=` |

---

## 2. 锚点解析与定序语义

本节是**驱动实现的规范**，也是推导每个场景 `expect` 的依据。驱动实现的是**分组定序**算法：先逐个解析锚点，再把片段分到 `at_head` / `middle` / `at_tail` 三组，组内拓扑排序，最后按组优先级拼接。

### 2.1 解析锚点（对应 `resolved.*`）

1. **`anchor.clip_id == ""`**：`before == true` → 轨道头部（target `__head__`，via `boundary`）；`before == false` → 轨道尾部（target `__tail__`，via `boundary`）。
2. **`anchor.clip_id == X` 且 X 存活**（无墓碑）→ target = X，via `anchor`。
3. **X 有墓碑，且墓碑策略是 `recycle`，且回收窗口仍开着** → target = X，via `recycle`。
   - 回收窗口上界 = `删除 op 的 lamport + recycle_window_ms * 1`，单位是**逻辑 tick**（协议常量：**1 tick / ms**）。
   - 窗口是否开着，按「该副本当前观测到的最大 lamport（`observed_lamport`）」判定：`observed_lamport <= window_end` 即窗口仍开。
   - **绝不读 wall clock** 来判定窗口（WS2-01）。
4. **否则**（`eager` 删除 / 窗口已关 / X 不存在）→ 回溯 `fallback_anchor`：非空则 target = 它（**沿用同一个 `before` 偏向**），via `fallback`；为空则按第 1 条落到轨道头/尾，via `fallback_boundary`。回溯链最多「记录数 + 1」跳，防止环。
5. 若第 1 条适用（原 anchor 的 `clip_id` 为空），via 就是 `boundary`，**不会**走 fallback。

### 2.2 分组

只有 **alive 片段 + `recycle` 墓碑**参与定序；`eager` 删除的片段**完全退出**定序。

- **`at_head`**：target 为 `__head__` 的片段。
- **`at_tail`**：target 为 `__tail__` 的片段。
- **`middle`**：其余片段。

**闭包（取不动点，两个方向都要）**：

- 若某片段的 target 已在 `at_head` 里、且 `before == true`，该片段也进 `at_head`；
- 若某片段的 target 已在 `at_tail` 里、且 `before == false`，该片段也进 `at_tail`。

第二条（"锚在 at_head 成员**之前**"）与第一条是**同一件事的两面**：`X` 在头部、
`Y` 锚在 `X` 之前 ⇒ `Y` 必然也在头部。漏掉任何一个方向，都会出现"被移到头部的片段
把排在它前面的片段落在后面"这种与用户意图相反的顺序（实测见 S0-08）。

`middle` **只能在闭包收敛之后**计算（`members − at_head − at_tail`）：若提前算好又不重算，
闭包挪走的成员会同时留在 `middle`，顺序表就会出现**重复条目**。

`at_head` 与 `at_tail` 的闭包**可能重叠**（例如 `X` 与 `Y` 互指）；此时按
"先 `at_head`、后 `at_tail`"决定归属，保证分组是划分。

### 2.3 组内定序

每组内部做 **Kahn 拓扑排序**，边的方向 = 「**before 在前**」（`X.anchor = {Y, before:true}` → 边 `X → Y`；`X.anchor = {Y, before:false}` → 边 `Y → X`）。

**只有两端都落在本组内的边才参与**（跨组的大方向由组优先级保证）。

同一锚点、同一偏向的并发插入属于「同时就绪」，此时**取决胜键最小者先输出**。
决胜键 = **`(最后放置时钟, clip_id)`**，其中"最后放置时钟"是最后一次写入该片段锚点/位置的
逻辑时钟（`Clip::place_clock`），若从未被移动过则取"进入定序时的时钟"（`Clip::order_clock`，
即插入 op 的 OpId）。因此对并发插入而言，它就等于 **OpId 全序**：
**`(lamport, actor 字典序, seq)`** —— 与"先写下的人排在前面"一致。

> 为什么用"最后放置时钟"而不是"插入时钟"：片段被移动到新位置之后，它的排序依据必须是
> **现在放在哪儿、什么时候放的**。用插入时钟决胜会让"被移到头部"的片段仍然排在最后
> （实测 S0-08）。`clip_id` 只是最后一道确定性兜底。

成环（锚点互指）时按**同一决胜键**打破，并产出可见修复 `anchor_cycle_broken_by_clip_id`
（规则名是契约，不随实现细节改名）。

### 2.4 最终顺序

**最终顺序 = `at_head` 组内序 ++ `middle` 组内序 ++ `at_tail` 组内序**，输出时**过滤掉墓碑**（`final_order` 只列存活片段）。

### 2.5 初始片段的 OpId

初始时间线的片段由驱动生成插入记录，OpId = **`(lamport 0, actor "__init__", seq = 该片段在 clips 数组里的下标 + 1)`**。因此初始片段之间「谁先谁后」按 `clips` 数组下标决定。

### 2.6 时间基准纪律（WS2-01）

操作顺序**只**由逻辑时钟 `(lamport, actor, seq)` 决定，**任何地方都不许用 wall clock 判定顺序**。场景里出现的 `wall_clock_ms` 纯粹是展示 / 审计用的干扰项（S0-08 故意让三台机器的 wall clock 相差 ±5 分钟，用来证明顺序不受影响）；回收窗口同样走**逻辑 tick**，不走真实时间。

---

## 3. 场景清单

| id | 文件 | 守的是什么 | source |
|---|---|---|---|
| `S0-01` | `scenarios/S0-01-concurrent-move.json` | 两人并发移动同一片段：lamport 相同 → 按 OpId 全序决胜（LWW），且 alice/bob 乱序到达也收敛一致 | `§1.2 / WS2-01` |
| `S0-02` | `scenarios/S0-02-concurrent-insert-same-anchor.json` | 两人在同一锚点并发插入：顺序确定（就绪集按 OpId 最小先出）且两端一致 | `§1.2 / WS1-03` |
| `S0-03` | `scenarios/S0-03-insert-survives-eager-anchor-delete.json` | 锚点片段被并发 `eager` 删除后插入仍然不丢：回溯 `fallback_anchor` | `WS1-02 / §1.2` |
| `S0-04` | `scenarios/S0-04-out-of-order-convergence.json` | 同一组 op 以三种不同到达顺序重放，收敛结果相同（L2 的确定性） | `L2 / WS2-02` |
| `S0-05` | `scenarios/S0-05-duplicate-delivery-idempotent.json` | 重复投递同一 opId 只生效一次；去重按 `(actor,seq)`，重复计数可审计 | `WS2-02 / §3` |
| `S0-06` | `scenarios/S0-06-offline-30min-reconnect-merge.json` | 断线 30 分钟后重连合并：100 条离线改动 100% 保留、无 pending 残留 | `WS2-02` |
| `S0-07` | `scenarios/S0-07-recycle-window-anchor-resolvable.json` | 回收窗口内并发插入仍可找回锚点（via `recycle`）；窗口按逻辑 tick 关闭后切 `fallback` | `WS1-02 / §1.2` |
| `S0-08` | `scenarios/S0-08-clock-skew-order-unchanged.json` | 三机 wall clock 漂移 ±5 分钟，操作顺序判定仍一致（顺序只看逻辑时钟） | `WS2-01 / §2` |
| `S1-01` | `scenarios/S1-01-timed-overlap-push-back.json` | 时间型轨道重叠：后插入者被确定性推后，且推后可见（`overlap_push_back`） | `§1.2 / WS1-04` |
| `S1-02` | `scenarios/S1-02-trim-clamped-to-one-frame.json` | 裁剪夹取：零时长被夹到 1 帧（29.97fps 下是 100100/3 微秒），且夹取可见 | `§1.2 / WS1-01` |
| `S1-03` | `scenarios/S1-03-property-concurrent-lww.json` | 属性并发写：LWW 按逻辑时钟全序决胜，两端到达顺序相反仍同解 | `WS1-06 / §1.2` |
| `S1-04` | `scenarios/S1-04-self-anchor-normalized.json` | 自锚点归一化为轨道端点，且归一化可见 | `§1.2 / WS1-03` |
| `S1-05` | `scenarios/S1-05-delete-before-insert-deferred.json` | 删除先于插入到达：暂缓后重放，绝不丢改动 | `§5.2 / WS2-02` |
| `S1-06` | `scenarios/S1-06-recycle-window-both-orders.json` | 回收窗口内并发插入：删除先到与插入先到两端同解 | `WS1-02 / §1.2` |
| `S1-07` | `scenarios/S1-07-undo-cannot-touch-others.json` | 撤销只能作用于本人：替别人撤销必须被拒且可见（`undo_actor_mismatch`） | `WS1-05 / §1.2` |
| `S1-08` | `scenarios/S1-08-track-lock-is-hint-only.json` | 轨道 `locked` 只是所有权提醒：留痕（`track_lock_is_hint_only`）但绝不阻止编辑 | `WS2-04 / §1.2` |
| `S2-01` | `scenarios/S2-01-timed-move-without-overlap.json` | 时间型轨道移动后不重叠 ⇒ **不该**触发推后（反向断言：防"任何移动都推后"） | `§1.2 / WS1-04` |
| `S2-02` | `scenarios/S2-02-property-write-before-insert.json` | 属性写入先于插入到达：暂缓后重放，属性最终生效 | `§5.2 / WS2-02` |
| `S2-03` | `scenarios/S2-03-anchor-cycle-broken-visibly.json` | 锚点互指成环：按确定顺序打破，不丢片段、两端同序、可见 | `§1.2 / WS1-03` |
| `S2-04` | `scenarios/S2-04-timed-ripple-trim.json` | 时间型轨道波纹裁剪：后续片段顺移到新的结束点（`derived.*` 断言） | `§1.2 / WS1-01` |
| `S2-05` | `scenarios/S2-05-concurrent-same-clip-delete.json` | 同一片段被并发删除：墓碑**元数据**走 LWW（与到达顺序无关），两条删除都要被确认 | `WS2-02 / §1.2 / B-45` |
| `S2-06` | `scenarios/S2-06-lww-loser-is-a-late-old-write.json` | 同字段并发写入的败者是一条迟到的旧写入：它必须被丢弃，但作者必须收到「已接受」（否则意图永远挂着） | `WS1-06 / §1.2 / B-44` |
| `S2-07` | `scenarios/S2-07-project-property-is-a-terminal-refusal.json` | 工程级属性写入是**终局**拒绝：意图必须清零，且不得被扔进暂缓队列 | `§3 / §1.2 / G-56` |
| `S2-08` | `scenarios/S2-08-timed-layout-follows-intent.json` | 时间型轨道的布局是**位置意图**的纯函数：成因消失后片段**前移**回到意图位置（`overlap_released`）、墓碑位置被规范化（B-52） | `ADR-0002 修订 / B-52 / §1.2` |

**24 组**（B1 的交付物门槛是 20+）。新增用例的纪律：每组必须守一条**可独立推导**的判据，
期望值由本文件的规范推导，**不是**由内核输出反填 —— 后者等于把测试变成镜子
（详见 §4）。

---

## 4. 纪律（手册 §5.1）

1. **修复必须带用例**：任何真实缺陷的修复**必须**补一条可回放用例（在 `scenarios/` 下新增 JSON 或扩展已有 JSON），否则修复不算完成——「改了但不可回放」等价于没修。
2. **用例必须确定性**：不许依赖 wall clock、随机数、真实网络或真实文件系统；时间一律走逻辑 tick，网络一律走 `delivery` 列表，素材一律走 `asset_id` 字符串。
3. **断言必须可自动判定**：每条断言都要能被驱动自动判定，不许写「人工检查」「目测」之类的说明；能用 `path` 表达的就必须落成 `assertions`。
4. **改 `expect` = 改验收基线**：修改已有用例的 `expect` 等价于改验收基线，必须在提交信息里说明原因并标注来源条目号（`source`），必要时同步更新本文件的场景清单。

---

## 5. 验证状态

**驱动已落地并已在 CI 的 `test-l3` job 里运行**（`cargo test --workspace --test 'timeline*'`）。
同一个 job 里还有一步 **`cargo test -p draftlink-server --tests`**（G-73 的修法）：这一步覆盖
`crates/server/tests` 下**另外 4 个**集成 target（真进程 / 真端口 / 落盘 / 崩溃恢复）——
`--test 'timeline*'` 这样的**按名字**过滤只覆盖本驱动，今后新增的集成测试文件会静默漏跑，
而"计划里跑过"与"CI 上跑过"是两件事。
20 组用例的真实回放结果：

- schema 与数据校验：20/20 通过；
- 多副本 + 服务端收敛（`all_replicas_equal`）：20/20 通过；
- 交付顺序无关（同一 op 集合，按交付顺序 vs 按 step 顺序 → 同一指纹）：20/20 通过；
- 判定层：**20/20 全绿**，未支持路径 **0** 条（判定表已全部实现）。

驱动上线后抓出的**内核缺陷**（B-14～B-17）、**用例数据缺陷**（B-18）、
**同步层缺陷**（B-21～B-23）与**外壳缺陷**（B-24～B-25）逐条记在
`docs/process/known-gaps.md` §3.2。

新增用例时最常见的两类错误，也是驱动唯一能替人抓出来的：
**算术错误**（S2-04 最初把 1000 微秒当成合法时长，忘了 29.97fps 下一帧是 100100/3）
与**自相矛盾的期望**（S0-08 的 `final_order` 与同一份 expect 里的锚点断言冲突）。
两者的原因都写在对应 JSON 的 `notes` 字段里 ——
**改 `expect` 就是改验收基线，必须留下原因**。

首次联调时若驱动报告 schema 不符或断言失败，**以驱动结果为准**，先据实修数据（走 §4 第 4 条流程），
不得为了让用例通过而放宽驱动。
