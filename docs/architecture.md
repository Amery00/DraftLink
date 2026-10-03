# DraftLink 架构总览（实现视角的地图）

> 依据：仓库里**实际存在的文件**（2026-09-27 校对：`main` @ `e2a46e3`）。
> 手册/设计文档说"要什么"，《技术栈清单》说"用什么"，本文说
> **"代码在哪、依赖朝哪、真相只有几份、判据在哪"**。
>
> 每个方框都能落到一个真实路径上：本文出现的路径由 `node scripts/check-doc-links.mjs` 做存在性校验
> （写错一个路径，门禁就会红）。
>
> 相关：[日循环](process/daily-loop.md) · [缺口登记](process/known-gaps.md) ·
> [契约目录](contracts/README.md) · [ADR 目录](adr/README.md) · [项目 README](../README.md)

---

## 0. 速览：一张主图

```mermaid
graph TB
  subgraph CLIENT["客户端进程（每个剪辑师一台机器）"]
    direction TB
    UI["<b>packages/ui</b> · React 时间线<br/>Timeline.tsx 渲染 / intent.ts 意图(幽灵态)<br/>RepairBanner.tsx 修复提示 / PresenceLayer.tsx 光标"]
    IPC["<b>ipc.rs</b> · Tauri IPC 边界<br/>（UI 只能通过它碰内核）"]
    SHELL["<b>apps/desktop/src-tauri</b> · ShellState<br/>apply_op / build_local / flush / pull / reconnect<br/>journal.rs 恢复日志 · auto_save.rs 自动保存<br/>project_file.rs .dlproj · evidence_bundle 取证包"]
    UI --> IPC --> SHELL
  end

  subgraph CORE["crates/model ★ 唯一一份工程模型 ★"]
    MODEL["数据模型 types.rs · 时间/时钟 time.rs<br/>op 载荷 operations.rs<br/>派生引擎 timeline.rs · 约束修复/撤销 apply.rs"]
  end

  subgraph SERVER["服务端进程（draftlink-server.exe / *nix 二进制）"]
    DIR["<b>registry</b> · 房间目录 + 空闲回收 + open 计数"]
    ROOM["<b>room.rs</b> · ClientRoom：幂等去重 + 裁决 + 广播"]
    STORE["<b>storage.rs</b> · PersistentRoom / FileStorage"]
    DIR --> ROOM --> STORE
  end

  subgraph DISK["磁盘（可重建性 = 本项目的核心承诺）"]
    OPS["data/&lt;room&gt;/ops.ndjson<br/>append-only 审计流（裁决过的全部 op）"]
    META["data/&lt;room&gt;/room.json<br/>工程元数据（原子写）"]
    DL["*.dlproj 工程文件 + 恢复日志 + 取证包 .zip"]
  end

  subgraph BOT["无头执行者"]
    SIM["<b>tools/simclient</b><br/>确定性机器人（--connect 走真实 socket）"]
  end

  subgraph JY["剪映专业版（外部）"]
    DRAFT["draft_content.json 草稿<br/>效果/调色/字幕样式（单人在剪映里做）"]
  end

  SHELL -->|"op（唯一改状态入口）"| MODEL
  SHELL -->|"PushOps / PullOps（一问一答）"| ROOM
  SHELL --> DL
  SIM -->|"同一条客户端路径"| ROOM
  SIM -.->|"打印状态指纹"| MODEL
  STORE --> OPS
  STORE --> META
  PROJECTOR["<b>crates/jianying</b> · 投影器<br/>模型 → 剪映明文草稿（字节级确定）"]
  MODEL --> PROJECTOR --> DRAFT
```

**读法（三句话）**：

1. **真相只有一份**：`crates/model` 的时间线模型。客户端、服务端、SimClient 全部复用它 ——
   仓库里**没有第二份工程模型**（手册 §1.1 的硬纪律）。
2. **状态只有一个入口**：`Op`。UI 拖动只产生"意图"，落地成 op 后由 `TimelineStore::apply` 改写状态；
   服务端的权威状态也来自同一批 op 的重放。
3. **可丢的东西与不可丢的东西分得很清**：派生位置、顺序表、修复明细都可以随时重算（缓存/派生）；
   op 流、意图（`placement_intents`）、墓碑、时钟才是真相（落盘、进指纹、参与收敛）。

---

## 1. 分层与依赖朝向（真实依赖，取自各 `Cargo.toml`）

```mermaid
graph BT
  PROTO["draftlink-proto<br/>proto/gen 生成物入仓"]
  MODEL["<b>draftlink-model</b><br/>（叶子：不依赖本项目任何 crate）"]
  CRDT["draftlink-crdt<br/>VersionVector + 时钟纯函数 + 诊断"]
  MEDIA["draftlink-media<br/>哈希 / ffprobe / 代理计划 / 波形 / 缩略图 / 解码 / 常驻解码 / 远端取用"]
  JY["draftlink-jianying<br/>版本探测 + 草稿 Schema + 投影器 + 冻结点"]
  SYNC["draftlink-sync<br/>Transport / 房间 / 会话 / 去重 / presence / 线格式"]
  SERVER["draftlink-server<br/>房间目录 / 持久化 / 真实进程"]
  DESK["draftlink-desktop<br/>Tauri 外壳 + IPC"]
  SIM["draftlink-simclient<br/>无头机器人"]

  CRDT --> MODEL
  MEDIA --> MODEL
  JY --> MODEL
  SYNC --> MODEL
  SYNC --> CRDT
  SYNC --> PROTO
  SERVER --> SYNC
  SERVER --> CRDT
  SERVER --> MODEL
  DESK --> MODEL
  DESK --> SYNC
  DESK --> JY
  SIM --> MODEL
  SIM --> SYNC
  DESK -.->|"仅 dev-dependencies"| SERVER
  SIM -.->|"仅 dev-dependencies"| SERVER
```

> 虚线是**刻意的**：客户端与机器人的**运行路径**不依赖服务端 crate。
> 一旦变成正式依赖，就会出现"客户端把服务端逻辑编进去"这种不可部署的形态。

### 依赖规则（违反即架构事故）

| # | 规则 | 违反的后果 |
|---|---|---|
| 1 | `crates/model` 不依赖本项目其他 crate | 内核被拖进传输/UI 依赖，真相层不再可单测 |
| 2 | 投影器只能调 `derive_track()`，不许自己算时间（ADR-0003） | 时间码出现第二份实现 = 手工制造漂移源 |
| 3 | `crates/sync` 不做派生、不做合法性修复 | 语义混进同步层 ⇒ 断线重连时最难查的一类 bug |
| 4 | UI 不得旁路内核改字段（只能走 `ipc.rs`） | 出现"改不回来"的状态改动，撤销与取证同时失效 |
| 5 | `crates/media` / `crates/jianying` 不依赖 `sync` / `server` | 纯层被污染，无法离线单测 |
| 6 | `draftlink-server` 不重写工程模型（只复用 `model` 的类型） | 出现两份模型 ⇒ 两端对同一 op 得出不同状态 |

---

## 2. 契约层：`proto/` 是唯一定义处

```mermaid
graph LR
  P["<b>proto/draftlink/</b><br/>op.proto（7 种 op + 消息）<br/>timeline.proto（数据类型）<br/>VERSION = 0.4.0"]
  G["crates/proto/gen/draftlink.v1.rs<br/>+ .desc（<b>生成物入仓，禁止手改</b>）"]
  B["crates/proto/build.rs<br/>(features = codegen)"]
  RUST["crates/* 的 Rust 类型"]
  TS["packages/ui 的 TS 类型<br/>model/types.ts"]
  P -->|"scripts/gen-proto.ps1（protoc 29.6）"| G
  G --> RUST
  P --> TS
  B -.->|"cargo build -p draftlink-proto --features codegen"| G
```

**契约面（当前）**：

| 文件 | 内容 | 关键点 |
|---|---|---|
| `proto/draftlink/op.proto` | `Op` + 7 种 op（`MoveClip` / `InsertClip` / `TrimClip` / `DeleteClip` / `SetProperty` / `SetTrack` / `Undo`）、`Intent`、房间请求响应三对、`RepairNotice` | `PushOpsResponse` 三态：`accepted` / **`refused`** / 都不在=暂缓 |
| `proto/draftlink/timeline.proto` | `LogicalClock` / `OpId` / `Rational` / `Track` / `Anchor` / `Clip` / `Project` / `Cursor` / `DerivedSpan` | 时间一律 `{num,den}`（无浮点）；`DerivedSpan` 是**传输载体**，不落库 |
| `proto/draftlink/VERSION` | `0.4.0` | 与 `versions.lock.toml` 的 `protocol_version` 必须一致（codegen 检查项 [1]） |
| `proto/gen/README.md` | 生成物纪律 | 生成物入仓、由工具产生（ADR-0004） |

---

## 3. 内核：真相 / 派生 / 缓存 三层

```mermaid
graph TB
  subgraph TRUTH["真相（进状态指纹、参与收敛、可落盘）"]
    OPS["<b>op 流</b>（seen 去重 + deferred 暂缓队列 + history 撤销栈）"]
    CLIP["<b>Clip</b>：source_in/out · anchor · order_clock · cut_clock · place_clock · tombstone · properties"]
    INTENT["<b>placement_intents</b>（B-52/CHG-2026-004）<br/>时间型轨道上『用户把它放在哪』= 位置意图"]
    LAMP["observed_lamport（回收窗口的开合基准，不读 wall clock）"]
  end
  subgraph DERIVED["派生（随时可重算，不进指纹）"]
    SEQ["<b>sequences</b>：序列型轨道顺序（由锚点重算）"]
    POS["<b>Clip.start</b>：时间型轨道的落点 = max(意图, 前一段结束点)"]
    SPAN["<b>derive_track()</b> → DerivedSpan（对外唯一位置来源，ADR-0003）"]
  end
  subgraph REPAIR["约束修复（绝不静默，全部产出 RepairNotice）"]
    R1["overlap_push_back / overlap_released"]
    R2["zero_duration_to_one_frame / min_one_frame_enforced / source_in_negative_clamped"]
    R3["anchor_*（归一化/回环打破/回退） · delete_tombstoned · *_lww_superseded · tombstone_position_canonicalized"]
  end
  OPS --> CLIP
  CLIP --> INTENT
  CLIP --> SEQ
  INTENT --> POS
  SEQ --> SPAN
  POS --> SPAN
  CLIP --> REPAIR --> OPS
```

**B-52 的教训就写在这张图上**：`Clip.start` 曾经同时被当成"意图"与"派生结果"，而重叠推后**只推后永不前移**
⇒ 到达顺序被固化进状态 ⇒ 同一 op 集合在不同到达顺序下落到两套都合法但不同的布局。
现在**意图是真相、落点是派生**，并且每次 op 生效后都对**所有**时间型轨道重算一次
（`crates/model/src/apply.rs` 的 `pack_all_timed`）。

**内核文件分工**：

| 文件 | 职责 |
|---|---|
| `crates/model/src/types.rs` | `Clip` / `Track` / `Tombstone` / `Anchor` / `PropertyOverride` |
| `crates/model/src/time.rs` | `Rational`（有理数时间）+ `LogicalClock` / `OpId` 全序 |
| `crates/model/src/timeline.rs` | `Timeline` / `TimelineStore`（`apply` / `seen` / `deferred` / `repairs`）、派生引擎、锚点解析、**状态指纹** |
| `crates/model/src/operations.rs` | op 载荷与 `envelope` / `bootstrap_op` |
| `crates/model/src/apply.rs` | 七种 op 的应用、约束修复、撤销、`pack_all_timed`、`repair_overlaps` |
| `crates/model/src/playback.rs` | **播放计划**：某一时刻的层集合与源时间（位置只读派生结果）、预取、每帧工作量计数（WS3-03 的**计划**半边；解码与上屏不在内核里） |

---

## 4. 一条 op 的完整生命周期

```mermaid
sequenceDiagram
  autonumber
  participant U as UI（packages/ui）
  participant S as 外壳 ShellState
  participant M as 内核 TimelineStore
  participant SSE as ClientSession（sync）
  participant SV as 服务端 ClientRoom
  participant D as ops.ndjson
  participant O as 其他副本

  U->>S: 拖动（只产生意图；幽灵态，不产生 op）
  U->>S: 松手 → build_local(MoveClipOp)
  S->>M: apply_op（乐观本地应用）
  M-->>S: ApplyOutcome{status, repairs}
  S->>SSE: 意图记账（待确认 pending +1）
  S->>SV: flush → PushOpsRequest（过 wire / TCP）
  SV->>SV: 幂等去重（seen）→ apply（同一份内核）
  SV->>D: 追加审计（只追加、已裁决的都记）
  SV-->>SSE: PushOpsResponse{accepted, refused, repairs}
  Note over SSE: 三条归宿必须分开：<br/>accepted→acknowledge；<br/>refused→refuse_intent（当场结清+可见原因，CHG-2026-003）；<br/>都不在=暂缓（继续挂着等依赖）
  O->>SV: pull（分页 has_more + have）
  SV-->>O: PullOpsResponse{ops}
  O->>M: apply_remote（同一份内核，同一套修复）
  M-->>U: RepairNotice → RepairBanner 提示条
  Note over SV,D: 回收：RoomDirectory 按逻辑步放掉房间 →<br/>重载时从 ops.ndjson 重放 ⇒ <b>必须等价重建</b>（B-52 判的就是这条）
```

**`OpStatus` 四态**（定义在 `crates/model/src/timeline.rs`，判定散布在 `crates/model/src/apply.rs` 的七种 op 实现里）：

| 状态 | 含义 | 服务端应答 | 客户端处置 |
|---|---|---|---|
| `Applied` | 生效 | 进 `accepted` | 结清意图 |
| `Duplicate` | 幂等（重复投递，或 LWW 败者） | 进 `accepted`（B-44 口径：**裁决过**就算） | 结清；败者另有可见记录 |
| `Rejected` | **目标还不存在**（可重试） | 两个列表都不进 | 继续挂（暂缓队列） |
| `Refused` | **重试也不会成立**（静态性质） | 进 `refused` | 当场结清 + 可见原因 |

---

## 5. 服务端：进程、房间目录、可重建的盘上真相

```mermaid
graph LR
  subgraph PROC["draftlink-server（真实进程）"]
    MAIN["bin/draftlink-server.rs<br/>--dir / --bind / --max-rooms /<br/>--idle-steps / --heartbeat-seconds"]
    REG["registry/mod.rs<br/>房间目录 · 空闲回收 · open 计数<br/>room_id 不参与路径构造"]
    CM["room.rs · ClientRoom<br/>幂等 + 裁决 + 广播 + presence 扇出"]
    PR["storage.rs · PersistentRoom / FileStorage<br/>append-only + 原子写"]
    MAIN --> REG --> CM --> PR
  end
  NET["crates/sync/src/net.rs<br/>真实 TCP：tag:1 + len:4 + prost 载荷"]
  CM <--> NET
  PR --> F1["ops.ndjson（审计流）"]
  PR --> F2["room.json（元数据，原子写）"]
```

要点（都有判据：`crates/server/tests/server_process.rs`、
`crates/server/tests/net_persistence.rs`、
`crates/server/tests/networked_long_run.rs`）：

- 启动只绑**回环**（非回环默认拒绝，且拒绝发生在**打开数据目录之前**）；端口由它自己 `listening=` 报出并 flush。
- 权威状态的唯一变更入口是 op：**只 join / pull 不写审计流**。
- 被拒绝（未生效）的 op **不落盘**；落盘的是"服务端裁决过的"。
- 回收（把房间从内存放掉）之后必须能**从 `ops.ndjson` 等价重建** —— 这条是 B1 的命门（B-52 即在此判出）。
- 盘上格式由 `draftlink_sync::op_json` 单点提供，客户端与服务端共用一份读写实现。

---

## 6. 客户端外壳：状态、账本、本地文件

```mermaid
graph TB
  subgraph SHELL["apps/desktop/src-tauri"]
    LS["lib.rs · ShellState<br/>store / session_mut / build_local / apply_op / apply_remote<br/>join_room / flush / pull / reconnect / sync_status"]
    JN["journal.rs · 恢复日志<br/>每条 op + 溯源（source / received_at）"]
    PF["project_file.rs · .dlproj<br/>工程文件读写 + 打开时重放"]
    AS["auto_save.rs · 自动保存策略"]
    EB["evidence_bundle/ · 取证包<br/>bundle.rs 组装 · provenance.rs 溯源 · zip.rs"]
    JB["jianying_bridge.rs · 投影桥<br/>把内核派生结果交给 crates/jianying"]
    IP["ipc.rs · Tauri command 边界"]
    IP --> LS
    LS --> JN
    LS --> PF
    LS --> AS
    LS --> EB
    LS --> JB
  end
  UI["packages/ui"] -->|"invoke"| IP
  JB --> JY["crates/jianying"]
  JN --> FJ["恢复日志文件"]
  PF --> FP["*.dlproj"]
  EB --> FZ["证据包 .zip（含指纹与溯源）"]
```

| 概念 | 落点 | 为什么重要 |
|---|---|---|
| **已确认状态** vs **未确认意图** | `ShellState::store()` / `ClientSession` | 用户看到的"已生效"必须只来自服务端回声（B-24） |
| **崩溃恢复** | `journal.rs` + `recover_from_journal` | 崩溃那一刻唯一已有内容的通道；`sync_all` 保证不丢 |
| **自动保存** | `auto_save.rs` | 恢复日志与工程文件的"什么时候真的落盘" |
| **取证包** | `evidence_bundle/` | 乱序/被拒/被取代都能归因（含 provenance：local / remote / unknown） |

---

## 7. 投影链路与"两层"边界

```mermaid
graph LR
  TL["结构层：DraftLink 自研时间线<br/>顺序 / 时长 / 切点 / 意图<br/><b>实时协同</b>"]
  PR["crates/jianying<br/>projector.rs 投影器<br/>schema.rs 草稿 Schema 子集<br/>version.rs 版本探测"]
  DRAFT["精修层：剪映草稿<br/>效果 / 调色 / 字幕样式<br/><b>单人在剪映里做</b>"]
  OUT["成片（导出的视频）"]
  TL -->|"derive_track() 派生位置 → 明文草稿（字节级确定）"| PR --> DRAFT --> OUT
  DRAFT -. "反向不存在（刻意）" .-> TL
```

- 投影器**不许自己算时间**（ADR-0003）：它只能读 `derive_track()` 的结果，保证时间码零漂移只有一处实现。
- 反向（解析剪映草稿回结构）**刻意不存在** —— 否则"谁是真相"会变成两个答案。
- 投影产物带四个版本号（产品 / 协议 / 模型 / 投影），来源是 `crates/jianying/src/versions.rs`；
  对外可核对：`node scripts/verify-provenance.mjs`。

---

## 8. 无头执行者与长跑

```mermaid
graph LR
  SC["tools/simclient/src/main.rs"]
  L["本进程假房间（默认）<br/>LocalMemoryTransport"]
  R["--connect &lt;addr&gt;<br/>ClientSession + TcpTransport（真实路径）"]
  SRV["draftlink-server 进程"]
  SC --> L
  SC --> R --> SRV
  SH["scripts/run-soak.ps1<br/>1 服务端进程 + 3 客户端进程<br/>按<b>产物证据</b>判定（指纹/待确认/退出码）"]
  SH --> SRV
  SH --> SC
```

- 摘要行（产物证据）：`SIM_NET room=… rounds=… accepted=… pulled=… pending=… have=… fingerprint=…` + `SIM_NET_RULES`（按规则分解修复项）。
- **"三个客户端各是一个 OS 进程"** 由此具备执行者；判据是三个进程打印的**完整状态指纹 SHA-256 相同**。
- L5（小时级）由 `crates/server/tests/networked_long_run.rs` 驱动，与它共用同一条客户端路径。

---

## 9. 测试与门禁：判据在哪一层

```mermaid
graph TB
  L6["<b>L6</b> 剪映版本矩阵回归（投影映射改动必跑）"]
  L5["<b>L5</b> 长跑（三人 · 真实 TCP · 回收重载 · 数小时）<br/>networked_long_run.rs"]
  L4["<b>L4</b> 性能基准与基线对比（劣化 &gt; 5% 阻塞）<br/>scripts/compare-perf.mjs"]
  L3["<b>L3</b> 时序回放（24 组 JSON 用例 · 独立来源的期望值）<br/>tests/timeline-scenarios/ · crates/server/tests/timeline_scenarios.rs"]
  L2["<b>L2</b> 属性（收敛 / 幂等 / 可见性，proptest）<br/>crates/model/tests/properties.rs"]
  L1["<b>L1</b> 单元 + 集成（每个 crate 的 tests/）"]
  L1 --> L2 --> L3 --> L4 --> L5 --> L6
  G["<b>四道门禁</b>：cargo check --workspace --all-targets · clippy -D warnings · fmt --check · test --workspace"]
  C["<b>文本/一致性门禁</b>：check-codegen-consistency.mjs（7 项）· check-doc-links.mjs<br/>check-version-adr.mjs · check-pr-template.mjs · check-ui-shell-contract.mjs"]
  G --> L1
  C --> L3
```

| 层 | 载体 | 现在跑在哪 |
|---|---|---|
| L1 单元/集成 | 各 crate `src/**/tests.rs` + `tests/*.rs` | 本机 + CI `test-l1` |
| L2 属性 | `crates/model/tests/properties.rs`（P1–P10） | 本机 + CI `test-l2`（限时档） |
| L3 时序回放 | `tests/timeline-scenarios/README.md`（24 组）+ 驱动 `crates/server/tests/l3/mod.rs` | 本机 + CI `test-l3` |
| L4 性能 | `scripts/compare-perf.mjs` | nightly（需自托管 runner） |
| L5 长跑 | `crates/server/tests/networked_long_run.rs`（`--ignored`，环境变量给时长） | 手动/nightly |
| L6 剪映矩阵 | 投影器 + 支持矩阵 | nightly（需真实剪映/GPU runner） |
| 门禁 | 见上 | `.github/workflows/pr-gate.yml` 9 个 job |

CI 工作流分工：`.github/workflows/pr-gate.yml`（PR，< 15 分钟）·
`.github/workflows/nightly.yml`（每日 + 夜间 L4/L5/L6）·
`.github/workflows/release.yml`（打标签发布，全量 L1–L6）·
`.github/workflows/contract-change.yml`（触碰契约必须带变更单链接）。

---

## 10. 版本与契约身份链（"谁是真相"的第二张图）

```mermaid
graph TB
  VL["<b>versions.lock.toml</b><br/>toolchain: rust 1.98.1 / node 24.14.0 / pnpm 11.8.0<br/>codegen: protoc 29.6 / prost 0.13<br/>protocol: 0.4.0 / model: 0.1.0 / projection: 0.0.0"]
  RT["rust-toolchain.toml（channel=1.98.1）"]
  PV["proto/draftlink/VERSION = 0.4.0"]
  GEN["crates/proto/gen（生成物入仓）"]
  CHG["docs/contracts/CHG-YYYY-NNN（变更单）<br/>索引 docs/contracts/README.md"]
  ADR["docs/adr/ADR-NNNN（架构决策）"]
  CK["scripts/check-codegen-consistency.mjs"]
  VA["scripts/check-version-adr.mjs"]
  VL --> RT
  VL --> PV
  PV --> GEN
  CHG --> VL
  CHG --> ADR
  CK -->|"检查 [1]/[3]/[4]/[5]/[6]"| PV
  CK --> CHG
  CK --> ADR
  VA -->|"碰真相源必须带 ADR"| VL
```

- **改版本真相源 = 契约级变更**：先开 ADR（工具链/版本）或变更单（协议/语义），再由
  `scripts/check-version-adr.mjs` 与 `check-codegen-consistency.mjs` 拦住"改了没说"。
- 已归档的变更单：CHG-2026-001（补发分页，协议 0.1.0→0.2.0）·
  CHG-2026-002（presence 帧标签 4）· CHG-2026-003（`refused` 回传，0.3.0→0.4.0）·
  CHG-2026-004（时间型轨道的位置改为派生结果，B-52）。

---

## 11. 六个不可动摇的实现纪律

| 纪律 | 为什么 | 违反会怎样 | 由谁执行 |
|---|---|---|---|
| 时间一律有理数，禁浮点 | 29.97fps 精确表达、投影零漂移 | 成片对不上帧，几百个片段后才暴露 | `clippy::float_arithmetic = "deny"`（workspace lint） |
| 状态容器一律 `BTreeMap`/`BTreeSet` | 迭代顺序必须确定 | 收敛判据变成随机失败，结论全部失去意义 | ADR-0005 + 代码评审 |
| 派生位置不落库（`Clip.start` 是派生） | 存了就会"看起来不同、其实相同" | 两端误判不收敛，触发无意义修复 | ADR-0003 + `derive_track` |
| 修复必须可见（`RepairNotice`） | 静默改动用户意图 = 数据事故 | 用户发现片段位置和自己放的不一样且不知道为什么 | P6 属性 + 每条修复规则都有判据 |
| 逻辑时钟判序，不读 wall clock | 三机时钟可漂 ±5 分钟 | 操作顺序判定不一致，收敛性直接破坏 | 回收窗口用 `observed_lamport` |
| op 是唯一改状态入口 | 可回放、可审计、可幂等 | 出现"改不回来"的操作，撤销与取证失效 | `TimelineStore::apply` 是唯一入口 |

---

## 12. 现状（阶段判据）与已知缺口

| 阶段 | 判据 | 现状 |
|---|---|---|
| **B0** | 外部剪辑师能剪完一条 3 分钟片子 | ✅（纵切骨架 + 真实工程文件 + 取证包） |
| **B1** | 三人 1 小时零阻塞零丢失 | ⚠️ **当前不成立**：回收重载后等价重建这条子判据被判红（B-52），机制已修并已在 L1/L2/L3 与 `reorder_stress` 上验证，**小时级 L5 重跑尚未做** |
| B2–B5 | 预览/媒体、剪映投影矩阵、私有化、权限 | 未开始（`crates/media`、`crates/jianying` 为骨架） |

主要开口（详见 `docs/process/known-gaps.md`）：
G-48（GUI 真实交互验证，需要人）· G-52（认证授权，刻意留到 B4）· G-60（成员表上界）·
G-68（推送响应 `repairs` 客户端未消费）· G-71（快照若承载片段必须同时带意图）·
G-44c 残留（已保存 op 的溯源）· G-66（L4/L5/L6 拆分到独立 workflow，B2）。

---

## 13. 目录 → 职责（派工与追溯用）

| 路径 | 一句话职责 | 主要判据 |
|---|---|---|
| `crates/model/README.md` | 唯一一份工程模型 + 派生 + 约束修复 + 撤销 | `crates/model/tests/convergence.rs`、`crates/model/tests/properties.rs`、`crates/model/tests/reorder_stress.rs` |
| `crates/sync/src/lib.rs` | 传输抽象、房间/会话、幂等去重、presence、线格式 | `crates/sync/src/tests.rs`、`crates/sync/src/net/tests.rs`、`crates/sync/src/wire/tests.rs`、`crates/sync/src/soak.rs` |
| `crates/server/README.md` | 服务端进程、房间目录、审计流与持久化 | `crates/server/tests/server_process.rs`、`crates/server/tests/net_persistence.rs`、`crates/server/tests/timeline_scenarios.rs` |
| `crates/jianying/src/lib.rs` | 剪映草稿投影（版本探测 + Schema + 确定性投影 + **冻结点**） | `crates/jianying/src/{projector,freeze}.rs` 内判据 + `crates/jianying/tests/freeze_log_over_a_real_file.rs` + `scripts/verify-provenance.mjs` |
| `crates/media/src/lib.rs` | 媒体管线（哈希/探测/代理计划/波形/缩略图） | 各模块单测 |
| `crates/crdt/src/lib.rs` | 只留时钟工具与诊断（裁决：语义归 model） | `crates/crdt/src/clock.rs` 单测 |
| `crates/proto/README.md` | 生成物 + 契约版本常量 | codegen 检查项 [1]/[2]/[3] |
| `apps/desktop/README.md` | Tauri 外壳：状态、账本、本地文件、取证包 | `apps/desktop/src-tauri/src/networked_shell_tests.rs`、`apps/desktop/src-tauri/src/icon_tests.rs`、`apps/desktop/src-tauri/src/evidence_bundle/tests.rs` |
| `packages/ui/README.md` | 时间线渲染、意图（幽灵态）、修复提示、光标层 | `packages/ui/src/model/rational.test.ts`、`packages/ui/src/timeline/layout.test.ts` |
| `tools/simclient/README.md` | 无头机器人（确定性编辑流 + 网络模式） | `--connect` 端到端 + 指纹对比 |
| `scripts/run-soak.ps1` | 门禁脚本与浸泡/性能工具 | 各自退出码 |
| `docs/process/daily-loop.md` | 契约/ADR/流程/缺口登记 | `scripts/check-doc-links.mjs` |

---

## 14. 与工作流的映射

| 工作流 | 触碰 | 交付 |
|---|---|---|
| WS1 时间线内核 | `crates/model` | 数据模型、派生引擎、锚点保持、重叠推后（含 B-52 的意图/派生分离）、撤销栈、**播放计划**（层集合与源时间）与**共享播放的跟随策略**（WS3-03/WS3-05 的计划半边） |
| WS2 协同运行时 | `crates/sync`、`crates/server` | 逻辑时钟全序、幂等去重、真实 TCP、持久化与回收、presence、**权限与治理**（WS2-05：五角色能力矩阵 + 段落所有权**软约束** + 演示模式**全局只读 / 一键盘退出**；与既有的 `room::Role` **只有一份映射**）—— ⚠️ **裁决今天还没有执行点**（通路层仍是"能不能写"的粗门禁）⇒ 见 **G-86** |
| WS3 媒体管线 | `crates/media`、`crates/model/src/playback.rs` | 内容哈希、ffprobe 探测、代理计划 + **代理转码执行器 / 内容寻址缓存 / 重链索引**、**音频波形**（流式定点聚合）、**缩略图**（有理数取帧 + PNG 结构与尺寸校验）—— IT8 已落地；**播放计划**（WS3-03 计划半边）与**共享播放跟随策略**（WS3-05：`SharedPlayhead`，presence 搭车通道上已有的 `Cursor.playhead`）在 `crates/model/src/playback.rs`、**按计划驱动解码**（本地优先解析 + 有界帧缓存 + 解码提前量 + **取帧语义**：`floor(时刻 × 帧率 ÷ 1e6)`，与模型同一条式子）在 `crates/media/src/decode.rs`、**常驻解码器**（一素材一长驻进程 + 顺序游标 + 环形缓冲回看，实测 1.18 ms/帧，预算 16.6 ms）在 `crates/media/src/resident.rs`、**多轨合成**（画序 + 整数盒式缩放 + 整数不透明度混合 + 会计；端到端 2.17 ms/帧）在 `crates/media/src/compose.rs`、**远端素材按需取用**（HTTP `Range` + 本地稀疏缓存 + 首帧前缀预算）在 `crates/media/src/remote.rs`、**随机跳取**（解析 `moov` 的样本表：时刻 → 字节窗口；900/900 与 ffprobe 包表逐条一致）在 `crates/media/src/mp4.rs`；**服务端按需渲染 / GPU 上屏 / 属性→变换的映射 / 多段并发取用 / 解码线程与缓冲的解耦 / 调速追赶**见 G-74 ③、G-76 与 G-77 |
| WS4 剪映投影 | `crates/jianying`、`crates/media` | 版本探测、草稿 Schema 子集、确定性投影器、**冻结点与结构版本记录**（WS4-01：只追加 + 链校验 + 字节级复现核对；机制在 `chain.rs` 的 `ChainedLog<T>`，冻结点与配对表**共用同一份**；**外部锚** `ExternalAnchor`/`AnchorLog` 让"末尾截断""整链重写"变为可判定 —— 锚必须真的离开本机才算数，见 **G-79**）—— **已接进外壳的导出流程**（每次导出在工程旁边留一条冻结点记录、**一条配对链接**和**一个锚**）；**真实环境探测**（WS4-07：草稿目录 / 本机版本 / 既有草稿内容是否加密，见 G-47）—— **本机 9.5.0 的草稿内容是加密的**，那意味着"投影能不能自证"在加密版本上不成立（**G-80**，硬阻塞）；**配对表**（WS4-04：结构 ↔ 我们的草稿 ↔ 成片，成片由人登记）—— 剪映精修之后那一份没有身份（**G-81**）；**效果意图**（WS4-03 完成：契约 CHG-2026-006 / 协议 0.5.0 + 投影把每条意图变成追加轨「效果意图（占位）」上的 `is_placeholder` 片段 + 片段名说明，未知种类原样写、时刻型补 1 帧且可见、真实片段逐字节不变；`projection_version` 0.1.0；前端入口见 G-84）+ **二次结构改动的人工迁移清单**（WS4-05：受影响片段 + 序列轨整体位移 + 受影响交付 + **需重做的效果意图**；**只提示、不做自动迁移**）+ **字幕闭环的前半段**（WS4-06：`crates/media/src/subtitle.rs` 的 SRT 宽容解析 / 往返保真 / 分派；认领走模型现成的 LWW 属性通道 ⇒ **不需要新契约**）—— **回投影那一半未做**（文本素材形状属 VS-05 的未校正私有格式；且字幕片段带属性 ⇒ 投影器**显式拒绝**，计划里的降级路径是"单向导入 + 人工回贴"，见 **G-85**） |
| WS5 客户端外壳 | `packages/ui`、`apps/desktop` | 时间线渲染、幽灵态意图、修复提示、光标层、工程文件与取证包 |
| VS 验证与质量 | `tests/timeline-scenarios`、`tools/simclient`、`scripts` | 24 组时序用例、可回放日志、L1–L6 与四道门禁 |
