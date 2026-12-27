# DraftLink

**面向专业剪辑团队的协同剪辑工具链**：多个剪辑师在同一个时间线上并行工作，任何一方的剪辑都不会被静默覆盖。

内核只有一份工程模型（`crates/model`），客户端、服务端与 SimClient 全部复用它。任何一端"再写一遍工程模型"的设计都不接受，重复实现是协同语义分叉的根源。

---

## 当前进度

**B1（三人 1 小时零阻塞零丢失）已达成；当前在 B4（私有化交付）。** 最近一次更新：2026-12-18（第 96 轮）。

| 阶段 | 出口/内容 | 状态 |
|---|---|---|
| **B0** 外部剪辑师剪完一条 3 分钟片子 | 时间线内核、投影器、外壳、导出与交付 | 代码与判据齐；出口判据还需真人与真剪映确认（G-48、G-80） |
| **B1** 三人 1 小时零阻塞零丢失 | 房间、协同、重连、崩溃恢复 | 已达成（含 1 小时级真实长跑、真 TCP、真进程崩溃重启） |
| **B2** 媒体 / 预览管线 | ffmpeg 管线、代理、波形、缩略图、播放 | 大部分完成；播放器还没有界面入口（G-74、G-76） |
| **B3** 剪映投影 | 投影、冻结、配对表、外部锚交付、迁移清单 | 已落地；支持矩阵 5.9 缺真机依据（G-23） |
| **B4** 私有化交付（当前） | 权限矩阵、凭证与轮换、证据包、交付手册、两份自检、批注（协议 0.7.0）、治理状态与演示模式、协作者栏 | 进行中；CI 的 macOS runner 拿不到（G-100） |
| **B5** 效果回读 | — | 未开始 |

本机验证口径（第 95 轮，2026-12-05）：

| 项 | 结果 |
|---|---|
| `cargo test --workspace`（`PROPTEST_CASES=1024`） | 827 passed · 0 failed · 5 ignored |
| 外壳库判据 / 真实 IPC 派发 | 167 passed（上一轮 164）/ 18 passed |
| 前端 typecheck、vitest、build | 通过 / 192 passed / 通过 |
| `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check` | 0 告警 / 干净 |
| 九道一致性门禁（`node scripts/check-*.mjs`） | 全通过；前端↔外壳契约表 15 条命令 / 23 个参数键 |
| 协议版本 | 0.7.0（`proto/draftlink/VERSION`） |
| 时序场景 | 24 组（`tests/timeline-scenarios/scenarios/`） |

GitHub Actions 2026-12-05 预算恢复后实测在跑，推送 `main` 会自动触发 nightly。macOS job 在这个账户上仍会在启动前被取消（G-100），所以 CI 上三端构建目前只有 Ubuntu 与 Windows 两端。

## 最近更新

| 日期 | 轮次 | 内容 | 提交 |
|---|---|---|---|
| 2026-12-18 | 第 96 轮 | 重写本 README：阶段进度（B0–B5）、最近七轮更新、CI 现状（含 macOS runner 不可用）、当前缺口与本地验证命令；同时修掉台账门禁的边界漂移（**B-85**：`--until` 写裸日期会被 git 用当前时钟补全，窗口提交集合随之变化） | 本次提交 |
| 2026-12-05 | 第 95 轮 | **协作者栏接上真实数据通路**（G-86 的 ③）：外壳新增 `collaborators` 命令，把"在线 presence"与"已确认 op 的作者历史"分开输出；前端新增协作者面板，时间线光标改读真 presence；无在线数据时面板说明原因，不显示空成员列表。CI 恢复后首跑判出 **B-84**（G-97 判据硬编码 Windows 路径，Linux 上红）并修掉；第二次停摆台账收尾为 5 行（红 4 / 缺 macOS 1 / 待补跑 0） | `81fd76f`、`bc29313`、`e10eedf`、`962f4ea` |
| 2026-11-13 | 第 94 轮 | 停摆台账改成**多窗口**：第二次停摆（`744beb7` 起）也有门禁覆盖，缺块或漏行直接红 | `ac6b7f8` |
| 2026-11-13 | 第 93 轮 | **G-72 关闭**：L3 场景驱动改调生产代码 `ClientSession::settle_push_response`；同一条修复通知经本地应用与推送响应两条路径到达时只报一次；两处场景期望值按契约重推导 | `035b8b3` |
| 2026-11-13 | 第 92 轮 | G-72 第一步：把推送结算从 `flush_to` 抽成 `settle_push_response`；驱动迁移时撞到 L3 期望值冲突，停手留证 | `2ef705c` |
| 2026-11-13 | 第 91 轮 | **G-97 关闭**：交付形态（release，无控制台）启动失败时，屏幕上能看到完整报告（UTF-8 BOM 的 `startup-failure-view.txt` + 记事本窗口） | `5774523` |
| 2026-11-01 | 第 90 轮 | **G-99 关闭**：拖动/键盘编辑接上 `move_clip` op 提交，真实数据下时间线从只读变可编辑；**B-83** 由首次真实 CI 判出并修掉（交付落点路径规范化在 Linux 上失效） | `c70eb0f`、`8055b53` |
| 2026-11-01 | 第 89 轮 | 真派生快照接进时间线 + **段落徽章**（G-86 的 ③）；**G-98** 当场判出并修掉：此前界面写入口只 `build_*` 不 `apply_op`，op 从未提交 | `c011d88` |

CI 侧的两次停摆与恢复：2026-10-03 免费额度用尽 → 2026-11-01 恢复（首跑判出 B-83，随后 20 笔历史提交逐笔补跑完成）；2026-11-07 预算耗尽 → 2026-12-05 恢复（首跑判出 B-84，5 笔提交全部有 run 证据）。逐笔 run 链接与状态在 [`docs/process/ci-outage.md`](docs/process/ci-outage.md)。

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
| `proto/` | op 协议与消息定义（版本化，生成物入仓） | Protobuf |
| `proto/gen/` | 占位说明：生成物的权威位置是 `crates/proto/gen/`（见该目录 README，避免两处真相） | 文档 |
| `crates/proto` | 生成物 + `build.rs`（默认直接用仓内生成物，`--features codegen` 才重新生成） | Rust |
| `crates/model` | 时间线数据模型 + 派生引擎 + 约束修复（三方共享的核心） | Rust |
| `crates/crdt` | CRDT 集成与意图保持 | Rust |
| `crates/media` | FFmpeg 管线、哈希、波形、缩略图 | Rust |
| `crates/jianying` | 草稿 Schema 适配层 + 投影器 + 版本探测 | Rust |
| `crates/sync` | 传输、房间、逻辑时钟、离线合并、presence | Rust |
| `crates/server` | 服务端：房间、权限台账、凭证、审计、存储 | Rust |
| `apps/desktop/src-tauri` | Tauri 外壳与 IPC 边界（37 条命令） | Rust |
| `packages/ui` | React 界面 + 时间线渲染 | TypeScript |
| `tools/simclient` | 无头测试机器人（复用 `crates/model` 与 `crates/sync`） | Rust |
| `tests/timeline-scenarios/` | 24 组确定性并发时序（纯数据；驱动在 `crates/server/tests/`） | JSON/数据 |
| `docs/adr/` | 架构决策记录 | 文档 |
| `docs/contracts/` | 契约文档与变更单 | 文档 |
| `docs/process/` | 流程落地清单（日常循环、分级、取证、发布、交付手册、已知缺口、CI 台账） | 文档 |
| `docs/postmortems/` | D0 复盘报告归档位（唯一归档处；未登记 = 未归档） | 文档 |
| `scripts/` | 工具链固定与一致性校验脚本 | Node/PowerShell |

各目录的完成度与未验证项以 [`docs/process/known-gaps.md`](docs/process/known-gaps.md) 为准（G-01～G-100 共 100 个编号，open / in-progress 的条目都写明了卡在哪）。

---

## 如何参与开发

### 1. 先读日常循环

开工前必读：[`docs/process/daily-loop.md`](docs/process/daily-loop.md)（九步，每步都有出口条件与批准人）。

### 2. 搭环境（工具链第一天就锁死）

工具链版本的唯一真相源是 [`versions.lock.toml`](versions.lock.toml)（Rust 1.98.1 / Node 24.14.0 / pnpm 11.8.0 / protoc 29.6 / FFmpeg 7.1）。

```powershell
# 先看会做什么（不改任何东西）
powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 -DryRun
# 只校验当前环境是否达标
powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 -SkipVerify
# 真正安装
powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1
```

FFmpeg 不用发行版自带（许可证可控 + 三端一致）：脚本只从私有制品库拉取自建 LGPL 构建，并校验 `ffmpeg -version` 的配置确实是 LGPL。

### 3. 开工前的 DoR 检查

用 [工作包模板](.github/ISSUE_TEMPLATE/work-package.md) 确认三项齐备：有原型 / 有判据 / 有测试用例来源。三项不齐不开工，详见 [`CONTRIBUTING.md`](CONTRIBUTING.md)。

### 4. 本地验证（全绿才提 PR）

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --lib --bins                     # L1 单元
$env:PROPTEST_CASES=64; cargo test -p draftlink-model -p draftlink-sync -p draftlink-jianying -p draftlink-media -p draftlink-crdt -p draftlink-simclient   # L2 属性（PR 档 64 例；nightly 用 1024）
cargo test -p draftlink-server --test timeline_scenarios # L3 时序回放
cargo test -p draftlink-server --tests                   # 服务端集成：真进程 / 真 TCP / 落盘 / 崩溃恢复
cargo test -p draftlink-desktop --tests                  # 外壳：真 IPC 派发 + 真 socket 纵切
pnpm -r --if-present typecheck
pnpm -r --if-present test
pnpm --filter @draftlink/ui run build
# 九道一致性门禁
node scripts/check-codegen-consistency.mjs
node scripts/check-ui-shell-contract.mjs
node scripts/check-doc-links.mjs
node scripts/check-version-adr.mjs
node scripts/check-workflows.mjs
node scripts/check-build-config.mjs
node scripts/check-delivery-handbook.mjs
node scripts/check-support-matrix.mjs
node scripts/check-ci-outage.mjs
```

### 5. 提 PR

按 [PR 模板](.github/pull_request_template/pull_request_template.md) 填四要素：关联判据 · 新增/修改的测试 · 性能影响 · 新增的时序用例（修 bug 时必填），触碰契约时另加契约变更单链接。模板不全不进入评审。

---

## CI/CD 门禁一览

| 流水线 | 触发 | 内容 | 预算 |
|---|---|---|---|
| [`pr-gate.yml`](.github/workflows/pr-gate.yml) | PR | L1 + L2（限时）+ L3 + 三端构建 + 生成物一致性 + PR 描述完整性 | < 15 分钟（超时即流程缺陷） |
| [`contract-change.yml`](.github/workflows/contract-change.yml) | PR | 触碰 `proto/`、`crates/model`、`crates/jianying` 投影映射时强制要求契约变更单链接 | 秒级 |
| [`nightly.yml`](.github/workflows/nightly.yml) | 每日 / 每周 / **推送 `main`** | PR 全部内容 + **L4 性能基准与基线对比（劣化 > 5% 报警）**；夜间/每周跑 **L5 三客户端 8 小时长跑 + L6 剪映版本矩阵回归**（自托管 GPU Runner） | < 60 分钟 / 夜间 |
| [`release.yml`](.github/workflows/release.yml) | 标签 `v*` | 全量 L1–L6 + 签名打包 + 内网离线包 + 支持矩阵更新；逐条对应 [`release-checklist.md`](docs/process/release-checklist.md)，缺一不发 | 半日 |

当前 CI 的实际情况（2026-12-05 实测）：

- 预算已恢复，推送 `main` 会自动触发 nightly 并在约 7 分钟内跑完；白天提交不需要带 `[skip ci]`。
- **macOS hosted runner 在这个账户上拿不到**（G-100：Free 计划 + 无付款方式）。`build-three-targets（macos-14）` 启动前即被取消（`runner_name` 为空、0 步），同批 Ubuntu / Windows 正常。因此 CI 上"三端构建"实际只跑两端，台账里状态最好也只能记到「已跑（缺 macOS）」。
- 停摆期间的提交逐笔补跑，状态与 run 链接见 [`docs/process/ci-outage.md`](docs/process/ci-outage.md)；`node scripts/check-ci-outage.mjs` 守着"区间内每一笔都必须出现在台账里"。

## 已知缺口

完整清单见 [`docs/process/known-gaps.md`](docs/process/known-gaps.md)。当前开着的主要几条：

| 编号 | 内容 | 卡在哪 |
|---|---|---|
| **G-100** | CI 上 macOS runner 不可用 | 需要账户侧处理（绑付款方式或升级计划），或把 macOS 腿改成"可缺席但可见"；已实测与预算无关 |
| **G-86** | 权限矩阵的界面落地（in-progress） | 协作者栏已接上（第 95 轮）；只剩「待办」（WS5-04），还没有独立的语义与 op 载体 |
| **G-74 / G-76** | 播放器上屏与 IPC 接线 | 需要新增播放器界面，B2 剩余的主要工作 |
| **G-48** | 真实窗口里的点击 / 拖动 / 播放确认 | 需要人在真窗口里走一遍（载体已备） |
| **G-23 / G-80** | 支持矩阵中剪映 5.9 的真机依据 | 需要真机验证；剪映 9.5.0 草稿不透明 |
| **G-92** | 链路加密（TLS） | 有触发条件：客户要求保密性，或部署越过受控内网；当前按 ADR-0009 走明确的内网假设 |

## 贡献与许可证

- 参与开发：见 [`CONTRIBUTING.md`](CONTRIBUTING.md) —— 外部贡献者的最短路径、DoR 三项、契约变更流程、本地验证命令、Review 的风险顺序与红线。
- 许可证：[`MIT`](LICENSE)（Copyright (c) 2026 DraftLink contributors）。提交 PR 即表示同意以 MIT 许可发布你的贡献，无需 CLA / DCO。
- 安全漏洞请走私下报告（见 CONTRIBUTING §0.4），不要开公开 issue。

## 文档索引

| 文档 | 内容 |
|---|---|
| [`docs/architecture.md`](docs/architecture.md) | 架构总览（实现视角）：一张主图 + 依赖朝向 + op 生命周期 + 判据在哪一层 |
| [`docs/process/daily-loop.md`](docs/process/daily-loop.md) | §2 九步日常循环（每步出口条件 + 批准人） |
| [`docs/process/triage.md`](docs/process/triage.md) | D0–D3 分级、响应时限、D0 应急流十步 |
| [`docs/process/evidence-pack.md`](docs/process/evidence-pack.md) | 取证包规范（格式 + 四版本号 + "无法复现即取证能力缺陷"） |
| [`docs/process/release-checklist.md`](docs/process/release-checklist.md) | §6.2 发布清单（缺一不发）+ §6.3 三级节流 + 回滚触发条件 |
| [`docs/process/private-delivery.md`](docs/process/private-delivery.md) | 私有化交付手册：环境评估、部署、数据迁移、客户验收、培训、回滚 |
| [`docs/process/support-matrix.md`](docs/process/support-matrix.md) | 剪映版本支持矩阵（三态语义、回归流程） |
| [`docs/process/ci-outage.md`](docs/process/ci-outage.md) | 两次 CI 停摆的提交台账与逐笔补跑记录（含实测证据与 run 链接） |
| [`docs/process/known-gaps.md`](docs/process/known-gaps.md) | 已知缺口登记表（G-01～G-100；未被验证的东西不会被说成已完成） |
| [`docs/contracts/README.md`](docs/contracts/README.md) | §3 契约变更流六步、禁止事项、归档规则、`CHG-YYYY-NNN` 编号 |
| [`docs/adr/README.md`](docs/adr/README.md) | 何时写 ADR、编号规则、状态机 |
| [`DraftLink-开发流程手册.md`](DraftLink-开发流程手册.md) | 完整《开发流程手册》v1.0（已入仓） |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | 贡献指南：外部贡献路径、DoR、分支与 PR 规范、本地验证、Review 风险顺序、红线 |
