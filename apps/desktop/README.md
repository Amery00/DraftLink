# apps/desktop · 客户端外壳与 IPC 边界

> 手册 §1.1：`apps/desktop` = **Tauri 外壳与 IPC 边界**（Rust）。
> 前端在 `packages/ui`（React + 时间线渲染 + 预览合成）。

---

## 这个目录负责什么（以及刻意不负责什么）

| 负责 | 不负责 |
|---|---|
| 窗口、菜单、文件对话框、系统托盘 | 任何时间线语义 |
| IPC 边界：把 `TimelineStore` 的能力暴露给前端 | 任何时间计算（那是 `crates/model`） |
| 本地工程文件的读写（打开/保存 DraftLink 工程） | 任何协同逻辑（那是 `crates/sync`） |
| 宿主能力：代理生成调用、剪映草稿目录探测、取证包导出 | 渲染（那是 `packages/ui`） |
| 进程生命周期与更新检查 | 草稿投影的映射规则（那是 `crates/jianying`） |

**一句话**：外壳是"管道与宿主能力"，不是"逻辑"。
把语义写进外壳，就等于在模型之外又开了一个真相源（违反手册 §1.1 纪律）。

---

## IPC 边界设计（阶段 0 冻结）

前端的每一次时间线改动都走同一条路：**构造 op → 交给内核**。
前端**没有**"直接改字段"的通道，这是刻意的 —— op 是唯一能修改模型的入口（§3）。

```
前端 (packages/ui)               外壳 (apps/desktop)              内核 (crates/model)
      │                                  │                                │
      │  invoke("apply_op", {op})        │                                │
      ├─────────────────────────────────►│  Op 反序列化 + 契约校验         │
      │                                  ├───────────────────────────────►│ TimelineStore::apply
      │                                  │                                │
      │  ◄── ApplyOutcome{status,repairs}│◄───────────────────────────────┤
      │      （含 RepairNotice → 显示提示条）                              │
      │                                  │                                │
      │  event("replica_changed", fp)    │  sync 层收到远端 op 时主动推送   │
      │◄─────────────────────────────────┤                                │
```

### 命令面（B0：16 条，语义核心全部就绪）

| 命令 | 用途 | 返回 |
|---|---|---|
| `apply_op(op)` | 应用一条 op（前端的所有编辑都走它） | `ApplyOutcome`（status + repairs） |
| `derive_snapshot()` | 取当前派生快照（轨道顺序 + 每个片段的 `DerivedSpan`） | `DerivedSnapshot` |
| `state_fingerprint()` | 取**已确认状态**指纹（"两端是否一致"的判据） | `String` |
| `export_evidence_pack()` | 导出会话取证包（§5.3：四个版本号 + 可回放 op 流 + 被拒绝的意图） | `EvidencePack` |
| `export_evidence_pack_text()` | 同上，JSON 文本形式（落盘/粘贴用，**确定性**）。**不是**规范交付物 | `String` |
| `export_evidence_bundle(out_dir, request)` | **规范取证包**（§2.2 目录树 + `.zip` + `SHA256SUMS` + 到达溯源），落盘并自校验；返回 `package_id` / `path` / `bytes` / `files` / `provenance_unknown` | JSON 文本 |
| `save_project(path)` | 把已确认状态存成 `.dlproj`（**原子写**） | 写入字节数 |
| `open_project(path)` | 打开 `.dlproj`（重放 op 流 + 自检），并报告被丢弃的未确认意图数 | `(discarded, applied, repairs)` |
| `attach_project(path)` | 关联工程文件并**开始记录恢复日志** | `()` |
| `detect_recovery()` | 上次是否非正常退出、有多少改动可恢复 | `Option<usize>` |
| `recover_from_journal()` | 把恢复日志里的 op 补进已确认状态 | 恢复的 op 数 |
| `discard_journal()` | 丢弃恢复日志（用户明确不要那些改动） | `()` |
| `export_draft(draft_dir, request)` | **投影出口**：把合成视图投影成剪映草稿并原子写入 `draft_content.json` | `ExportOutcome`（路径 + 片段数 + 提示 + 版本戳） |
| `sync_status()` | 连接状态与意图计数（`sync_status_changed` 事件的数据源） | `SyncStatus` |
| `join_room()` | 加入房间，补回缺失的 op | 补回数 |
| `flush_intents()` | 推送待确认队列（断线时链路暂存，不报错） | 被接受数 |
| `pull_remote()` | 主动拉回缺失的 op | 补回数 |
| `reconnect()` | 重连合并：加入 + 补发 + 再拉一次 | `(back, pushed, again)` |

**B0 新增了后十二条**（五条协同 + 七条持久化/恢复）—— 它们不是新语义，而是
`ClientSession` / `project_file` / `journal` 已有能力的转发。
新增命令属**兼容变更**；改动已有命令的名字/入参/返回属破坏性变更，必须走
`docs/contracts/CHG-*.md`。

**为什么"持久化"是 D0 级**：手册 §5.2 把"可能丢用户剪辑"定为唯一的最高优先级级别。
在 `save_project` / `open_project` / 恢复日志之前，外壳**没有任何保存通路** ——
一次崩溃就等于整份工程没了。而"剪完一条 3 分钟片子"必然跨会话。

> **宿主接线时必须记住一条成对约束**：`save_project` 是只读（`&self`），
> 截断恢复日志要靠 `mark_saved()`。**保存成功后必须调用它** ——
> 漏掉的后果是"每次启动都误报有可恢复的改动"，而误报会让用户对真正的提示失去敏感。

### 事件面

| 事件 | 何时 | 前端反应 |
|---|---|---|
| `replica_changed` | 本地 apply 或远端 op 到达后 | 重新取 `derive_snapshot()` 并重绘 |
| `repairs_available` | 产生新的 `RepairNotice` | 显示修复提示条（**绝不静默**） |
| `intent_state_changed` | 本地意图 Pending → Acked/Rejected | 幽灵态转为实体 / 显示被拒绝原因 |
| `sync_status_changed` | 连接状态变化 | 顶部状态指示（离线时明确提示"当前离线，改动会在重连后合并"） |

后两个事件在 B0 之前**没有数据源**；现在它们是 `SyncStatus`（由 `sync_status()` 返回）
与 `session.rejected()` 的直接投影 —— 前端不需要自己算。

---

## 与 `packages/ui` 的分工纪律

1. **前端不持有权威状态**：`packages/ui` 里的一切都是"渲染用的投影"，
   权威状态在外壳进程内的 `TimelineStore`。
2. **前端不允许自己算时间**：布局用外壳回填的 `derived.start` / `derived.duration`。
   若 `derived` 缺失，前端**报诊断并跳过渲染该片段**，绝不猜位置
   （见 `packages/ui/src/timeline/layout.ts` 的 `derived_missing`）。
   唯一例外是**未确认意图的落点预览**（幽灵态必须先显示出来），
   且预览结果绝不写回模型。
3. **前端不允许自己修数据**：约束修复只在 `crates/model` 里发生，前端只负责**显示**修复项。

---

## B0 状态（诚实登记）

| 项 | 状态 |
|---|---|
| 目录与职责边界 | 已定义（本文件） |
| `src-tauri/` Cargo 工程（含 `tauri.conf.json` / `capabilities/default.json` / `build.rs`） | **已就位**（骨架：manifest + 配置 + 语义核心） |
| 语义核心（`ShellState` / `apply_op` / `derive_snapshot` / `state_fingerprint` / `build_move_op` / `build_insert_op`） | **已实现**，含 L1 测试；不依赖 Tauri 运行时，因此可被 CI 直接覆盖 |
| **接到协同路径**（`ShellState` 持有 `ClientSession`） | **已完成（B0）**：乐观编辑、离线续编、服务端确认、被拒绝可见 —— 全部由 `crates/sync` 提供，外壳**没有**自己实现任何协同逻辑 |
| **取证包**（`export_evidence_pack` / `export_evidence_pack_text`） | **已实现（B0，关闭 G-20）**：四个版本号从 `versions.lock.toml` 运行期读取（缺一个就报错），含可回放 op 流、被拒绝的意图与 `is_reproducible()` 自检；文本形式**确定性**（同现场两次导出逐字节相同）。这是**会话视图**（单文件 JSON），不是规范交付物 |
| **规范取证包**（`export_evidence_bundle`） | **已实现（B0，关闭 G-44）**：`evidence_bundle/` 自带 zip（STORE）+ CRC-32 + SHA-256（**零新增依赖**，均以外部权威向量钉住），产出规范 §2.2 的**全量目录树**并落盘自校验（写坏则删除半成品）。`events/ops.ndjson` 一行一条并带 `source` / `received_at_unix_ms`（到达溯源在事件发生时采集，导出时现编会让乱序证据消失）。**仍不完整**：素材清单为空、剪映版本为 `null`、`logs/` 无内容、单机写 `not_applicable` —— 见 G-44b；溯源**随恢复日志一起落盘**（崩溃窗口已覆盖，见 G-44c），但已保存进 `.dlproj` 的 op 的溯源仍会退化为 `unknown` —— 见 G-44c 的剩余部分 |
| **工程文件 `.dlproj`**（`save_project` / `open_project`） | **已实现（B0）**：op 流为唯一真相源 + 快照做打开加速与完整性交叉校验；**原子写**（写临时文件 → `sync_all` → `rename`）；写前自检（读不回来的文件宁可不写） |
| **崩溃恢复日志**（`attach_project` / `detect_recovery` / `recover_from_journal` / `discard_journal`） | **已实现（B0，关闭 G-43）**：已确认 op 增量追加到 `film.dlproj.journal`；保存成功后截断；启动时报告可恢复增量。**只记已确认 op**（未确认意图写进去会产生"来源不明、无法判断是否被接受"的 op）。缺空闲自动保存（G-45） |
| **纵切骨架端到端**（`ShellCluster`：两个客户端 + 权威房间） | **已实现（B0）**：L1 覆盖手册 §1.4 的三条判据。它是**内存**骨架（`edit()` 直接调 `room.push` + `apply_remote`），**不经过** `join_room` / `flush` / `pull` / `reconnect` 这四条真正泛型于 `Transport` 的方法 |
| **外壳接真实 socket**（`src-tauri/src/networked_shell_tests.rs`，4 条） | **已实现（B1，关闭 G-42）**：三个 `ShellState` 真的过 TCP 对真的服务端（`serve_directory`，另一线程 + 真实端口 + 真实落盘），覆盖**加入已有房间**（`ShellState::joining`：起始状态只能来自房间补发）、三端收敛（指纹**与已确认 op 条数**两条都对得上）、重叠修复两端可见、**断链**（`drop` 掉 socket）后离线编辑重连合并。**仍未做**：独立客户端 **OS 进程**与 GUI 真实交互（G-48） |
| **投影出口**（`export_draft`） | **已实现（B0）**：把合成视图投影成剪映草稿并**原子写**到 `draft_content.json`；素材映射缺失**报错并点名片段**（绝不"跳过片段然后说导出成功"）；提示与版本戳原样回流。**仍未做**：真实草稿目录探测与真实剪映打开验证（VS-05/G-11） |
| `tauri` / `tauri-build` 依赖 | **已引入（B0）**：`tauri` v2.11.6，**只开 `wry` 特性**（不引 tray/protocol-asset/native-tls —— 依赖面越窄，三端构建越稳） |
| Tauri 窗口与 IPC 管道接线 | **已完成（B0，关闭 G-41）**：`build.rs` 运行 `tauri_build::build()`；`main.rs` 用 `tauri::Builder` + `manage(Mutex<ShellState>)` + `draftlink_ipc_handler!()`；**21 条命令**全部注册。实测 `cargo build` 产出 14.2 MB 可执行文件。**第 85 轮改动**：窗口改由 `main.rs` 的 `setup` 自己建（`tauri.conf.json` 的窗口写 `"create": false`），唯一原因是要把 WebView2 的 user data folder 交给 `webview_data_dir` 解析（G-96）；窗口属性仍然**只来自配置**（`from_config`），不在代码里留第二份 |
| 应用图标 | **占位图**（`apps/desktop/src-tauri/src/bin/gen_icons.rs` 生成的合法 32×32 ICO）。真图标待设计交付（G-49） |
| **窗口的人工验证** | **未做**（G-48）：二进制能构建，但**没有人在真实窗口里点过** —— "窗口能开""`invoke` 拿得到数据""事件到达前端"这三件事还没有证据 |
| 与 `packages/ui` 的联调 | **未做**（UI 侧已能渲染 demo 工程 + 单测） |
| 预览合成（WS3） | B2 阶段 |

### 为什么 `tauri` 依赖在 B0 才引入（而不是更早）

阶段 0 的判据是"语义链路通了"，而那件事不需要 GUI：`ShellState` / `ShellCluster` /
`export_draft`、`export_evidence_bundle` 全部由 `cargo test -p draftlink-desktop` 覆盖（本轮 84 条判据），
当时引入 GUI 依赖只会让三端构建变脆，却没有任何可验证的收益。

B0 的判据变成"**外部剪辑师能剪完一条 3 分钟片子**"—— 那必须有窗口。
于是本轮先做了一次**有界探针**（独立目录里 `cargo build` 一个只依赖 `tauri` 的空包），
确认工具链能构建（1m12s，tauri v2.11.6 + webview2-com），**再**动仓库依赖。
探针的价值：把"能不能构建"这个未知量在改动仓库之前就消掉。

两个实测踩到的坑记在这里，省得下次再撞：

1. **`tauri-build` 在 Windows 上必须要有 `icons/icon.ico`**，否则构建脚本直接失败。
   而"用 cargo 跑图标生成器"是**死锁**的 —— 本包的 build.rs 会先运行并因缺图标失败。
   所以 `gen_icons.rs` 是**独立编译的**（`rustc --edition 2021 -O -o target\gen-icons.exe …`）。
2. **ICO 只放单尺寸（32×32）**。多尺寸 + AND 掩码的组合会让 `RC.EXE` 报
   `Failed("RC.EXE failed to compile specified resource file")` —— 报错里没有任何细节，
   只能靠二分定位（四尺寸失败、单尺寸通过）。

### 怎么把外壳**真的跑起来**（第 85 轮：这两条路原本都是断的）

| 目的 | 命令 | 说明 |
|---|---|---|
| **交付 / 演示（双击即用）** | `pnpm --filter @draftlink/ui run build` 然后 `cargo build --release -p draftlink-desktop --features standalone` | `standalone` 就是 Tauri 的 `custom-protocol`：把 `packages/ui/dist` **内嵌**进二进制，不依赖任何服务。**不带它构建出来的外壳会按开发模式加载 `devUrl`**（`http://localhost:5173`）—— 现场看到的会是浏览器那句「localhost 拒绝连接」 |
| **开发（热更新）** | 终端 A：`pnpm --filter @draftlink/ui run dev`；终端 B：`cargo build -p draftlink-desktop` 后运行 | 与 `tauri.conf.json` 的 `devUrl` 对齐（Vite 默认 5173）。这两个数由 `scripts/check-build-config.mjs` 守着 —— 只改一个会红 |

**三条实测约束**（2026-10-04 第 85 轮，本机实测，不是推断）：

1. **exe 别放在"被限制只能写某个目录之内"的位置**：WebView2 建不出 user data folder
   ⇒ `CreateCoreWebView2EnvironmentWithOptions` 返回`拒绝访问` ⇒ Tauri **自己** panic
   （`tauri/src/app.rs:1425`，`os error 5`）⇒ **窗口一闪就关、什么现场都不留**。
   受限制时用 `DRAFTLINK_WEBVIEW_DATA_DIR=<可写目录>` 把数据目录指到写得进去的地方（G-96）。
   本仓库的工作区恰好就是这样一个位置：**把 exe 复制到工作区之外运行**是当时唯一能起窗口的办法。
2. **失败信息必须留得住**（G-94）：双击场景下控制台窗口是唯一去处，所以**有控制台的构建**
   失败时会**停住等你按回车**（脚本/CI 用 `DRAFTLINK_NO_HOLD=1` 关掉；**交付形态是 GUI 子系统、
   没有控制台 ⇒ 不会停住，屏幕上也没有字，见 G-97**）；日志依次尝试
   `%LOCALAPPDATA%\DraftLink\logs\startup-failure.log` → **exe 同级** → `%TEMP%` → 当前目录，
   报告里写明**实际**落在哪；全都写不出去就直说"没有日志文件可发"。
3. **窗口是人眼验过的**（G-48 的一半）：用 `--features standalone` 构建的二进制真的画出了界面
   （时间线三轨 / 派生修复横幅 / 效果意图 / 外部锚交付 / 底部「IPC 通道可用」），GDI 抓屏保全；
   **点击、拖拽、播放这些交互仍未验**。

### 崩溃恢复日志（`.dlproj.journal`）

```
film.dlproj          ← 用户显式保存的完整工程（op 流 + 快照）
film.dlproj.journal  ← 本次会话里每一批**已确认** op 的增量
```

规则：已确认 op 增量追加 → 保存成功后截断 → 启动时若日志非空则报告可恢复增量。

| 决定 | 理由 |
|---|---|
| **只记已确认的 op** | 未确认意图是"用户想做但世界还没认可"的编辑。写进日志会在下次打开时制造一批**来源不明**的 op —— 而"这条到底有没有被服务端接受"在崩溃之后再也无法回答。宁可恢复得少 |
| **长度前缀 + 单行 JSON** | 崩溃几乎总会截断最后一条写入。长度前缀让"不完整"变成**可判定的**：剩余字节不足即尾部截断，安全丢弃 |
| **尾部截断可丢，中间损坏必报** | 尾部截断是崩溃的正常后果；中间损坏说明文件被外部改过 —— 跳过它等于默默接受一份**有洞的历史**，而历史有洞正是协同系统最不能容忍的事 |
| **恢复之后日志不删** | 这些 op 还没进工程文件。"恢复了但又崩一次"不该把改动弄丢；只有 `mark_saved()`（保存成功后）才截断 |
| **与工程文件同目录** | 跨目录会让"拷了工程却漏了日志"变成隐性数据丢失 |

日志记录格式（可人眼查看、可 `grep`）：

```text
<十进制长度>:<JSON 文本>\n
```

分隔符用 `:` 而不是 `/`：`/` 在 JSON 正文里出现得太频繁（路径、URL、分数），
`split_once('/')` 会把正文里的斜杠误当成前缀结束 —— 写测试时就踩过一次
（`replacen("1:", ...)` 匹配到了正文里的 `"source_in": {"num": 10, ...}` 而不是前缀）。

---

### 工程文件格式（`.dlproj`）

JSON 文本，`schema_version` 为 1（**不兼容改动必须提升它**）。三个顶层块：

| 块 | 权威性 | 说明 |
|---|---|---|
| `project` | 权威 | 工程元数据（id / 名称 / 模型版本 / 帧率 / 分辨率 / 色彩空间） |
| `ops` | **唯一真相源** | 按 `(lamport, actor, seq)` 有序的 op 流 |
| `snapshot` | **非权威** | 打开加速 + 完整性交叉校验：`state_fingerprint` / `track_count` / `clip_count` / `frame_rate` |

**为什么 `ops` 是唯一真相源**：加载 = 把 op 流投进内核（`seed`），因此 `seen` 与状态
必然一致。若只存快照，读回来的是一个"内核没见过"的状态 —— 重连时服务端补发的历史
会被当成新 op，同一个片段插两次。而且快照格式一改就打不开，没有中间地带。

`snapshot` 在加载时会被重放结果**逐字节比对**；对不上就报 `SelfCheckFailed`，
**不会**用任何一侧覆盖另一侧。这一条把"文件损坏"从"以后某个时刻出现诡异行为"
变成"打开时立刻看得见"。

**写入是原子的**：写 `xxx.dlproj.tmp` → `sync_all` → `rename`。直接写目标文件时，
写到一半断电会留下**半截 JSON** —— 用户丢的不是"这次保存"，而是"整份工程"。
另外落盘前会做一次"序列化 → 反序列化 → 指纹比对"的自检：
**宁可不保存，也不写出一个自己都读不回来的文件**。
