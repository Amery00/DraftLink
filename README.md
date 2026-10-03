# DraftLink

**面向专业剪辑团队的协同剪辑工具链** —— 让多个剪辑师在同一个时间线上并行工作，而任何一方的剪辑都不会被静默覆盖。

DraftLink 的内核只有一份工程模型（`crates/model`）：客户端、服务端与 SimClient 全部复用它。
**任何一端需要"再写一遍工程模型"的设计，一律否决** —— 重复实现是协同语义分叉的根源。

---

## 三条硬规矩（违反其一，前面所有投入都会归零）

| # | 硬规矩 | 为什么 | 违反的后果 |
|---|---|---|---|
| **1** | **契约变更必须走变更单** | 协同语义一旦悄悄漂移，产生的是**数据错乱**，不是普通 bug | 两端各自看起来都"正常"，直到用户的剪辑被静默覆盖 |
| **2** | **主干红即停线**（stop-the-line） | 带病主干会让后续所有并发测试的结论失去意义 | 测试全绿也证明不了任何事；破坏者主修，全员优先修复 |
| **3** | **D0 打断一切** | D0 = 可能丢用户剪辑 / 静默覆盖 | 处理优先级高于任何功能与排期；立即冻结发布，24 小时内出根因 |

- 硬规矩 1 的自动化门禁：[`.github/workflows/contract-change.yml`](.github/workflows/contract-change.yml)
- 硬规矩 2 的门禁：[`.github/workflows/pr-gate.yml`](.github/workflows/pr-gate.yml)
- 硬规矩 3 的处置流程：[`docs/process/triage.md`](docs/process/triage.md)

---

## 术语口径（不要混用）

| 记号 | 含义 |
|---|---|
| **L1–L6** | **测试层级**：L1 单元 · L2 属性 · L3 时序回放 · L4 性能基准 · L5 长跑 · L6 剪映版本回归 |
| **B0–B5** | **研发阶段**：B0 单机内核 → B1 房间与协同 → B2 预览管线 → B3 投影与字幕 → B4 治理与交付 → B5 效果回读 |
| **D0–D3** | **问题级别**：D0 可能丢用户剪辑 / 静默覆盖（唯一可打断任何计划的级别）→ D1 阻塞主流程 → D2 体验缺陷 → D3 观感 |
| **WS1–WS5** | **工作流**：WS1 时间线内核 · WS2 协同运行时 · WS3 媒体管线 · WS4 剪映投影 · WS5 客户端外壳 |
| **VS** | **贯穿的验证与质量**（不属于某个工作流，横跨全部） |

---

## 仓库结构（单仓多包）

| 目录 | 内容 | 语言 |
|---|---|---|
| `proto/` | op 协议与消息定义（版本化，**生成物入仓**） | Protobuf |
| `proto/gen/` | 占位说明：生成物的**权威位置是 `crates/proto/gen/`**（见该目录 README，避免两处真相） | 文档 |
| `crates/proto` | 生成物 + `build.rs`（默认直接用仓内生成物，`--features codegen` 才重新生成） | Rust |
| `crates/model` | 时间线数据模型 + 派生引擎 + 约束修复（**三方共享的核心**） | Rust |
| `crates/crdt` | CRDT 集成与意图保持 | Rust |
| `crates/media` | FFmpeg 管线、哈希、波形、缩略图 | Rust |
| `crates/jianying` | 草稿 Schema 适配层 + 投影器 + 版本探测 | Rust |
| `crates/sync` | 传输、房间、逻辑时钟、离线合并 | Rust |
| `crates/server` | 服务端（axum）：房间、权限、审计、存储 | Rust |
| `apps/desktop` | Tauri 外壳与 IPC 边界 | Rust |
| `packages/ui` | React 界面 + 时间线渲染 + 预览合成 | TypeScript |
| `tools/simclient` | 无头测试机器人（**复用 `crates/model` 与 `crates/sync`**） | Rust |
| `tests/timeline-scenarios` | 20+ 组确定性并发时序（可回放） | Rust/数据 |
| `docs/adr/` | 架构决策记录 | 文档 |
| `docs/contracts/` | 契约文档与变更单 | 文档 |
| `docs/process/` | 流程落地清单（日常循环、分级、取证、发布、已知缺口） | 文档 |
| `docs/postmortems/` | D0 复盘报告归档位（**唯一**归档处；未登记 = 未归档） | 文档 |
| `scripts/` | 工具链固定与一致性校验脚本 | Node/PowerShell |

> ⚠️ 上表是**目标结构**。阶段 0 的真实状态以
> [`docs/process/known-gaps.md`](docs/process/known-gaps.md) 为准 —— 那张表是诚实的，
> 它记录了哪些目录/能力还只是骨架、哪些东西从未被验证过。

---

## 如何参与开发

### 1. 先读日常循环

**开工前必读：[`docs/process/daily-loop.md`](docs/process/daily-loop.md)**（九步，每步都有出口条件与批准人）。

### 2. 搭环境（工具链第一天就锁死）

工具链版本的**唯一真相源**是 [`versions.lock.toml`](versions.lock.toml)（Rust 1.98.1 / Node 24.14.0 / pnpm 11.8.0 / protoc 29.6 / FFmpeg 7.1）。

```powershell
# 先看会做什么（不改任何东西）
powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 -DryRun
# 只校验当前环境是否达标
powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 -SkipVerify
# 真正安装
powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1
```

> FFmpeg **不用发行版自带**（许可证可控 + 三端一致）：脚本只从私有制品库拉取**自建 LGPL 构建**，
> 并校验 `ffmpeg -version` 的配置确实是 LGPL。

### 3. 开工前的 DoR 检查

用 [工作包模板](.github/ISSUE_TEMPLATE/work-package.md) 确认三项齐备：**有原型 / 有判据 / 有测试用例来源**。
三项不齐不开工 —— 详见 [`CONTRIBUTING.md`](CONTRIBUTING.md)。

### 4. 本地验证（全绿才提 PR）

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --lib --bins                          # L1 单元
$env:PROPTEST_CASES=64; cargo test --workspace --test proptest # L2 属性（快档）
pnpm -r typecheck; pnpm -r test                               # TS
node scripts/check-codegen-consistency.mjs                    # 生成物/版本一致性
node scripts/check-doc-links.mjs                              # 文档相对引用全部存在（G-31）
node scripts/check-version-adr.mjs                            # 改工具链真相源必须附 ADR（G-17）
node scripts/check-ui-shell-contract.mjs                      # 前端 ↔ 外壳命令契约（G-88）
```

### 5. 提 PR

按 [PR 模板](.github/pull_request_template/pull_request_template.md) 填四要素：
**关联判据 · 新增/修改的测试 · 性能影响 · 新增的时序用例（修 bug 时必填）**，
触碰契约时另加**契约变更单链接**。**模板不全不进入评审。**

---

## CI/CD 门禁一览

| 流水线 | 触发 | 内容 | 预算 |
|---|---|---|---|
| [`pr-gate.yml`](.github/workflows/pr-gate.yml) | PR | L1 + L2（限时）+ L3 + 三端构建 + 生成物一致性 + PR 描述完整性 | **< 15 分钟**（超时即流程缺陷） |
| [`contract-change.yml`](.github/workflows/contract-change.yml) | PR | 触碰 `proto/`、`crates/model`、`crates/jianying` 投影映射时**强制要求契约变更单链接** | 秒级 |
| [`nightly.yml`](.github/workflows/nightly.yml) | 每日 / 每周 | PR 全部内容 + **L4 性能基准与基线对比（劣化 > 5% 报警）**；夜间/每周跑 **L5 三客户端 8 小时长跑 + L6 剪映版本矩阵回归**（自托管 GPU Runner） | < 60 分钟 / 夜间 |
| [`release.yml`](.github/workflows/release.yml) | 标签 `v*` | 全量 L1–L6 + 签名打包 + 内网离线包 + 支持矩阵更新；逐条对应 [`release-checklist.md`](docs/process/release-checklist.md)，**缺一不发** | 半日 |

---

## 文档索引

| 文档 | 内容 |
|---|---|
| [`docs/architecture.md`](docs/architecture.md) | **架构总览（实现视角）**：一张主图 + 依赖朝向 + op 生命周期 + 判据在哪一层（每个方框都对应真实文件） |
| [`docs/process/daily-loop.md`](docs/process/daily-loop.md) | §2 九步日常循环（每步出口条件 + 批准人） |
| [`docs/process/triage.md`](docs/process/triage.md) | D0–D3 分级、响应时限、D0 应急流十步 |
| [`docs/process/evidence-pack.md`](docs/process/evidence-pack.md) | 取证包规范（格式 + 四版本号 + "无法复现即取证能力缺陷"） |
| [`docs/process/release-checklist.md`](docs/process/release-checklist.md) | §6.2 发布清单（缺一不发）+ §6.3 三级节流 + 回滚触发条件 |
| [`docs/process/known-gaps.md`](docs/process/known-gaps.md) | **阶段 0 已知缺口登记表**（未被验证的东西不会被说成已完成） |
| [`docs/contracts/README.md`](docs/contracts/README.md) | §3 契约变更流六步、禁止事项、归档规则、`CHG-YYYY-NNN` 编号 |
| [`docs/adr/README.md`](docs/adr/README.md) | 何时写 ADR、编号规则、状态机 |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | DoR、分支与 PR 规范、Review 重点（按风险排序） |
| `DraftLink-开发流程手册.md` | 完整《开发流程手册》v1.0 —— ⚠️ **尚未复制到仓库根**（[缺口 G-18](docs/process/known-gaps.md)），待补入仓后此处即为有效链接 |

---

## 当前阶段状态：**阶段 0（项目初始化）**

阶段 0 的目标是**把管道全部打通并纳入 CI**，而不是堆功能。已落地的是流程资产与门禁定义；
**大量东西尚未验证**，这一点必须说清楚：

> **读法**：下表是**阶段 0 当时**的快照（它记的是"那时哪些没验过"）。
> 缺口是否仍然成立**以 [`known-gaps.md`](docs/process/known-gaps.md) 的行内状态为准** ——
> 其中 G-01～G-05、G-08、G-24 等已关闭；`crates/media` 的代理/波形/缩略图也已在 B2/IT8 落地（G-06 已关闭）。

| 已就绪 | 尚未验证 / 未实现（见 [`known-gaps.md`](docs/process/known-gaps.md)） |
|---|---|
| 工具链版本真相源与固定脚本 | 本机无 Rust / protoc / FFmpeg，`crates/*`、`tools/simclient` **未编译验证**（G-01/G-02/G-03） |
| 契约定义 v0（`proto/`，含 VERSION 0.1.0） | `proto/gen` 生成物**尚未生成**，故"proto ↔ 生成代码"一致性当前无法校验（G-05） |
| 仓库治理（CODEOWNERS / PR / issue / ADR / 契约变更单模板） | `packages/ui` 未跑 typecheck/test（无依赖无网络）（G-04） |
| CI/CD 四条流水线定义 | 流水线**未在真实 GitHub 环境运行过**（G-10）；自托管 GPU Runner 不存在（G-11） |
| 一致性校验脚本（真实可跑，退出码 0/1/2 已验证） | ~~`crates/media` 代理/波形/缩略图未实现（G-06）~~ → **已关闭（B2/IT8）**：代理转码执行器、内容寻址缓存、重链索引、音频波形、缩略图都是真实实现（真调 ffmpeg，缺工具时显式失败）；**仍未做**的是播放器与远端按需渲染（G-74）。`crates/server` 仅内存实现（G-07） |
| 流程文档（日常循环 / 分级 / 取证 / 发布 / 缺口） | `Cargo.toml` 声明的 `crates/proto`（空目录、无 manifest）与 `apps/desktop/src-tauri` 尚不存在 → `cargo` 无法运行（G-08）；`pnpm-workspace.yaml` 引用的前端目录不存在（`apps/desktop/` 下并无 `web/`）（G-24） |

**判据口径**：阶段 0 的完成标志不是"文档写完"，而是**纵切骨架跑通并被 CI 覆盖**
（一个空时间线 + 两个客户端能实时同步"移动一个片段"）。
当前状态：**纵切骨架尚未跑通**。缺口关闭优先级：**G-08 / G-24 / G-10 最先**（没有绿色主干，其余门禁讨论都没有意义）。
