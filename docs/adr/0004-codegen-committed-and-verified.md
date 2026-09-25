# ADR-0004：proto 生成物入仓，并由 CI 校验一致性

- 状态：accepted
- 日期：阶段 0（项目初始化期）
- 决策者：协议 owner + 平台
- 相关：`crates/proto/`、`scripts/gen-proto.ps1`、`scripts/check-codegen-consistency.mjs`、`.github/workflows/pr-gate.yml`
- 相关判据：§4.2 第 3 条（生成物一致性）、§10 硬规矩 1（契约变更必须走变更单）

## 背景

`proto/draftlink/*.proto` 是 model 契约与 op 协议的唯一真相源。由它生成三端代码：
Rust（prost/tonic）、TypeScript（UI 类型）、以及人读的契约文档。

生成物有两种常见管理方式：

- **A. 不入仓**：CI 每次构建时重新生成。仓里干净，没有"生成的文件混在源码里"的困扰。
- **B. 入仓**：把生成结果提交进仓库。

直觉上 A 更干净。但对 DraftLink 来说，A 有一个致命问题：
**"有人手改了生成物"这件事永远不会被发现**。当生成物不入仓时，"手改"通常表现为
"改了本地文件但没改 proto"，CI 重新生成后改动消失，于是那个人改为**直接改 proto 的生成源**
或者干脆绕过 proto 改下游类型 —— 协议就在没有变更单的情况下漂移了。

而协同产品的协议漂移不是普通 bug：

> §10 硬规矩 1：协同语义一旦悄悄漂移，产生的是数据错乱，不是普通 bug。

一次悄悄加上的字段，会让新旧客户端对同一份工程产生不同理解，而症状要到用户的工程
开始错乱之后才出现。

## 决策

**生成物入仓，并在 PR 门禁里校验"proto 定义 ↔ 生成代码 ↔ 契约文档"三者一致。**

1. `crates/proto/gen/` 提交进仓库；`.gitignore` 明确**不忽略**它。
2. `crates/proto/build.rs` 默认**不生成**，直接用仓内生成物
   （只有显式 `--features codegen` 才重新生成）。
3. `scripts/gen-proto.ps1 -Check` 重新生成到临时目录并与仓内产物比对，不一致即失败。
4. `scripts/check-codegen-consistency.mjs` 校验版本号三方一致
   （`proto/draftlink/VERSION` ↔ `versions.lock.toml` ↔ `toolchain.versions.json`）。
5. `protoc` 版本固定（`versions.lock.toml` 的 `codegen.protoc`），版本不符时脚本**报错退出**，
   不允许用任意版本生成。

## 后果

- "手改生成物"这件事从"无法发现"变成"PR 门禁直接红"。
- `proto/gen` 的 diff 出现在 PR 里，评审者能一眼看到"协议真的变了"，而不是去翻生成器。
- 生成物会在多处仓库里产生噪音 diff —— 这是**刻意的代价**：噪音换来的是"协议变更必须显式"。
- 触碰 `proto/`（或 model 字段、投影映射规则）的 PR **必须**附带
  `docs/contracts/CHG-*.md` 变更单，由 CI 强制检查（`.github/workflows/contract-change.yml`）。

## 被否决的替代方案

| 方案 | 为什么否决 |
|---|---|
| 生成物不入仓，CI 生成 | 手改生成物无法被发现，协议可能悄悄漂移 |
| 入仓但不做一致性校验 | 入仓后"忘了重新生成"会变成常态，仓内产物与定义不一致且无人发现 |
| 用任意 protoc 版本生成 | 不同 protoc 版本的输出有差异，校验会变成"看运气"，且三端不一致 |

## 违反这条决策的征兆

- PR 里 `crates/proto/gen/` 的改动与 `proto/draftlink/*.proto` 的改动**不成对**出现
- 有人在 `.gitignore` 里加了 `gen/`
- 有人直接在 `crates/proto/gen/` 改字段以满足下游需求
