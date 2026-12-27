# 参与 DraftLink 开发

欢迎参与。项目当前处于 **B4（私有化交付）** 阶段：协同内核、投影器与外壳都已可用，但部分契约仍在演进，部分验证要真机或真人（见 [`docs/process/known-gaps.md`](docs/process/known-gaps.md)）。

本文是**开工前的检查单与提交规范**。流程的唯一定义处是 [《开发流程手册》](DraftLink-开发流程手册.md)，日常落地清单见 [`docs/process/daily-loop.md`](docs/process/daily-loop.md)。**本文与流程文档冲突时，以流程文档为准。**

> 文档以中文为主；用英文提 issue / PR 也欢迎，维护者会尽量用英文回复。English issues and PRs are welcome.

---

## 0. 外部贡献者：从这里开始

### 0.1 三种参与方式

| 你想做的事 | 怎么做 |
|---|---|
| 报一个可复现的缺陷 | 先查 [`docs/process/known-gaps.md`](docs/process/known-gaps.md)（已知缺口不重复报），再开 [缺陷 issue](.github/ISSUE_TEMPLATE/bug-report.md)。能附上按 [`evidence-pack.md`](docs/process/evidence-pack.md) 导出的取证包最好（四个版本号缺一不可） |
| 提一个功能 / 较大的改动 | 先开 [工作包 issue](.github/ISSUE_TEMPLATE/work-package.md)，按下面 §1 的 DoR 三项对齐（原型 / 判据 / 测试来源）。对齐后再动手 |
| 修一个小问题、改文档、补测试 | 可以直接开 PR（fork → 分支 → 改动 → 本地验证 → PR） |

### 0.2 公开仓库的评审现状

- 当前由维护者（[@Amery00](https://github.com/Amery00)）评审与合并。`.github/CODEOWNERS` 里的 `@draftlink/*` 是团队占位名，公开仓里没有这些 team、不会生效；等团队建立后按手册 §1.3 替换。
- §4 的「最少评审人数」（内核/协议/媒体 2 人）是团队口径；人手不足时至少由维护者完整走一遍 §4 的风险顺序，并在 PR 里记录。
- CI 的 `macOS` 构建 job 目前拿不到 runner（[G-100](docs/process/known-gaps.md)）——CI 上三端构建实际只跑 Ubuntu / Windows 两端，macOS 相关改动请在本机补验并在 PR 里说明。
- 涉及真剪映、真机的验证（G-23 / G-48 等）需要人在真环境确认，PR 里如实写明"已验证 / 未验证"。

### 0.3 贡献即同意 MIT 许可

- 本仓库以 [MIT 许可证](LICENSE) 发布。**提交 PR 即表示你同意把自己的贡献以 MIT 许可发布**（无需单独签 CLA，也不要求 DCO 签名）。
- 请只提交你自己有权贡献的内容：代码、测试数据、截图等要能与 MIT 兼容；从别处搬来的代码必须注明来源与许可证，并确认与 MIT 兼容。项目新增依赖需要 ADR（见 [`docs/adr/README.md`](docs/adr/README.md)）。
- 不要提交任何密钥、口令、个人令牌、私有服务器地址或客户的私有数据。

### 0.4 安全漏洞

**不要公开开 issue**。请通过仓库页面的 **Security → Report a vulnerability** 私下报告（若该入口尚未开启，先开一个不含漏洞细节的 issue 请维护者开启）。普通缺陷按 §0.1 正常报即可。

### 0.5 提交信息怎么写

- **主题（第一行）说明「为什么」**，不是只写「做了什么」——事后定位决策理由全靠它；用中文或英文均可。
- 正文写清证据：跑了哪些命令、结果如何、关联哪条缺口 / 判据、有什么诚实边界（没验证什么）。
- 例：`fix(sync): 重放已生效历史时不再重新裁决权限（G-86）`，正文附"为什么这样改 + 验证命令与结果"。
- 合并采用 **squash merge**，一个工作包一个 PR。

---

## 1. 开工前的 DoR 检查（三项不齐不开工）

手册 §2 第 1 步。用 [工作包模板](.github/ISSUE_TEMPLATE/work-package.md) 逐项确认：

| # | DoR 项 | 合格的标准 | 不合格的例子 |
|---|---|---|---|
| 1 | **有原型** | 设计稿 / 交互原型 / 参考实现链接**可打开** | "我心里有数"；"照着剪映做" |
| 2 | **有判据** | 从《开发流与研发计划》**抄录判据原文** + 写清如何观测（谁、什么环境、看到什么算过） | 把判据概括成"能正常拖动" |
| 3 | **有测试用例来源** | 明确指出测试从哪来（扩展既有 / 新写 / 来自缺陷 / 来自时序库）与落在哪一层 | "到时候补测试" |

**为什么这么严**：判据不先定，就会变成"判据被实现倒推"，那等于没有判据；
迭代末的演示（§2 第 9 步）就是对着判据演，没有判据就无法验收。

**不齐怎么办**：回到需求侧补原型与判据，**不要先开分支写代码**。

> 外部贡献者：Issue / PR 里把这三项写清楚即可，不需要内部工作包编号；「关联判据」填 issue 链接 + 期望行为。

### 1.1 第 2 步：契约影响评估（在动手写代码之前）

逐条判断，任一为"是"就必须先走 [契约变更流](docs/contracts/README.md)（[变更单模板](docs/contracts/CHANGE-TEMPLATE.md)）：

- [ ] 改 `proto/` 下任何 `.proto` 或 `proto/draftlink/VERSION`
- [ ] 改 `crates/model` 的字段、派生引擎规则、约束修复规则
- [ ] 增删改 op 类型（含 `proto/draftlink/op.proto` 的 `oneof kind` 分支）
- [ ] 改 `crates/jianying` 的"模型 → 剪映草稿"投影映射规则
- [ ] 改变了收敛 / 幂等 / 逻辑时钟决胜顺序的**语义**（即使字段没变）

> 最后一条最容易漏。例：把 LWW 决胜依据从 `(lamport, actor, seq)` 改成 `(lamport, seq)` ——
> 没有任何字段增删，但两端可能对同一对操作排出不同顺序，这是**收敛性破坏**。

**判断不了就按"触碰"处理。** 多走一遍流程的成本远低于一次数据事故。

---

## 2. 分支与 PR 规范

### 2.1 分支（trunk-based）

| 规则 | 值 | 违反的后果 |
|---|---|---|
| 分支模型 | trunk-based：从最新 `main` 切短分支（公开仓用 fork + 分支） | 长命分支造成大规模合并冲突，协同语义回归无法定位 |
| **生命周期** | **< 3 天** | 超过即**必须拆包**（手册 §2 第 3 步） |
| 命名 | `wp/<工作包编号>-<短描述>`、`fix/<缺陷号>-<短描述>` | 无法从分支名追溯判据 |
| 基线 | 从最新 `main` 切出；合并前先 rebase 到最新 `main` | 在过期基线上跑绿的 CI 没有意义 |

**超过 3 天怎么办**：拆成两个可独立合并的工作包，而不是延期。
如果拆不开，说明判据边界没定义清楚，回到 DoR。

### 2.2 PR（一个工作包一个 PR）

- **一个工作包一个 PR**，避免巨型 PR。巨型 PR 无法有效评审，D0 风险会被藏在细节里。
- 提交信息说明"**为什么**"，不只是"做了什么"——事后定位决策理由全靠它。
- 用 **squash merge** 保持主干历史可读。

**PR 描述必须填全**（[模板](.github/pull_request_template/pull_request_template.md)）：

1. **关联判据**（工作包编号 + 判据原文 + 当前状态；外部贡献者填 issue 链接）
2. **新增/修改的测试**（位置 + 层级 L1–L6 + 覆盖的行为）
3. **性能影响**（无影响要给依据；有影响要给基线对比数据）
4. **新增的时序用例**（**修 bug 时必填**，进 `tests/timeline-scenarios/scenarios/`）
5. **契约变更单链接**（若触碰契约）

> **模板不全不进入评审。** 评审者不得开始评审，直接退回作者补全。
> 这由 CI 的 `pr-policy` 环节机械校验 —— 空壳与"待补充"都会被判为未填。

### 2.3 修 bug 的铁律

**每个真实缺陷的修复必须附带一条可回放的时序用例**（手册 §5.1），必要时再加一条属性测试约束。

**不允许只修代码不补用例** —— 协同产品的缺陷会反复回来。
补的用例必须在**修复前确实失败**（评审时会看这条证据）。
外部贡献者不熟悉用例格式时，可以先在 PR 里给出最小复现步骤，由维护者协助补成时序用例。

---

## 3. 本地验证命令（全绿才提 PR）

手册 §2 第 4 步。**不要依赖 CI 发现本该本地发现的问题** —— CI 是门禁，不是调试器。

```powershell
# ---------- Rust 侧 ----------
cargo fmt --all -- --check                                   # 格式
cargo clippy --workspace --all-targets -- -D warnings        # lint（workspace 配置为 deny panic/unwrap/float）
cargo test --workspace --lib --bins                          # L1 单元
$env:PROPTEST_CASES = "64"
cargo test -p draftlink-model -p draftlink-sync -p draftlink-jianying -p draftlink-media -p draftlink-crdt -p draftlink-simclient   # L2 属性（PR 档 64 例；nightly 用 1024）
cargo test -p draftlink-server --test timeline_scenarios     # L3 时序回放（24 组场景）
cargo test -p draftlink-server --tests                       # 服务端集成：真进程 / 真 TCP / 落盘 / 崩溃恢复
cargo test -p draftlink-desktop --tests                      # 外壳：真 IPC 派发 + 真 socket 纵切

# ---------- TypeScript 侧 ----------
pnpm -r --if-present typecheck
pnpm -r --if-present test
pnpm --filter @draftlink/ui run build

# ---------- 九道一致性与流程门禁 ----------
node scripts/check-codegen-consistency.mjs                   # 版本 + 生成物 + 契约文档索引
node scripts/check-ui-shell-contract.mjs                     # 前端 ↔ 外壳命令契约（G-88）
node scripts/check-doc-links.mjs                             # 文档相对引用全部存在（G-31）
node scripts/check-version-adr.mjs                           # 改工具链真相源必须附 ADR（G-17）
node scripts/check-workflows.mjs                             # 工作流结构（超时 / 版本钉死 / 引用存在）
node scripts/check-build-config.mjs                          # 构建口径一致（包名 / devUrl 端口 / 产物 / 特性）
node scripts/check-delivery-handbook.mjs                     # 交付手册阻断项与缺口登记表一致
node scripts/check-support-matrix.mjs                        # 支持矩阵与代码白名单一致
node scripts/check-ci-outage.mjs                             # CI 停摆期提交台账逐笔有 run 证据

# ---------- 其它自检 ----------
node scripts/verify-provenance.mjs --selftest                # 投影记录格式校验（自检样例）
powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 -SkipVerify   # 工具链环境（换机器 / 首次开工）
```

`node scripts/check-pr-template.mjs` 需要 PR body，本地跑会 exit 2，属正常（CI 里跑）。

### 3.1 跑不了怎么办

本机缺工具链（无 Rust / 无 protoc / 无 FFmpeg / 无网络）时**允许跳过，但必须说明**：

1. 在 PR 描述里写清**是哪条命令**跑不了、**原因**是什么；
2. 确认该环境限制已在 [`docs/process/known-gaps.md`](docs/process/known-gaps.md) 登记；
3. **不允许"跳过且不说明"** —— 静默的未验证是最危险的未验证。

---

## 4. Review 重点（**按风险排序，顺序不可调换**）

手册 §2 把风险从高到低排列。请按这个顺序分配注意力 —— 把精力留给最危险的部分，
不要先看命名与格式（那些有 `fmt`/`clippy` 兜底）。

| 序 | 关注点 | 具体要问什么 |
|---|---|---|
| **①** | **是否可能丢数据** | 有没有静默覆盖/丢弃用户操作的路径？合法性夹取是否**可见化**（`RepairNotice`）而不是静默改写？崩溃或断线时未确认的意图会怎样？ |
| **②** | **是否破坏收敛性/合法性** | 同一 op 集合在不同到达顺序下结果是否仍一致？op 是否仍幂等（重复投递只生效一次）？有无对应的 L2 属性或 L3 时序用例？ |
| **③** | **是否绕过契约** | 是否手改了 `proto/gen` 生成物？UI 或服务端是否直接改模型字段（绕过内核）？是否在某一端"再写一遍工程模型"（§1.1 纪律：**一律否决**）？ |
| **④** | **性能是否劣化** | 命中派生引擎 / 投影器 / 序列化 / CRDT 合并路径时，有无与基线的对比数据？门禁用**对比不用绝对值**（劣化 > 5% 即阻塞） |
| **⑤** | **可读性** | 三个月后的人能否看懂**为什么**这么写？命名与结构是否表达了意图？ |

### 4.1 评审人数要求

| 改动范围 | 最少评审人（团队口径） |
|---|---|
| 内核（`crates/model`、`crates/crdt`） | **2 人** |
| 协议（`proto/`、`docs/contracts/`） | **2 人** |
| 媒体（`crates/media`） | **2 人** |
| 触碰 D0 相关路径 | **必须含内核 owner**（`@draftlink/kernel`） |
| UI（`packages/ui`） | 1 人 |

> 公开仓现阶段由维护者一人评审（见 §0.2）；上表是团队建立后的口径。评审人由 [`.github/CODEOWNERS`](.github/CODEOWNERS) 自动请求（其中的 `@draftlink/...` 为占位团队名，公开仓不生效，团队建立后按手册 §1.3 替换）。

### 4.2 评审者不该做的事

- 不因为"CI 绿了"就跳过 ① ② ③ —— CI 只能覆盖已有的用例；
- 不放过"这个下次再补测试"—— 下次不会来（§5.1 的用例是**合并条件**，不是后续工作）；
- 不在 `proposed` 状态的 ADR 上做"反正是草案"的让步 —— 涉及契约的取舍要么 accepted，要么别合代码。

---

## 5. 遇到问题时

| 情况 | 去哪 |
|---|---|
| 怀疑**可能丢用户剪辑 / 静默覆盖** | **[`docs/process/triage.md`](docs/process/triage.md) 的 D0 应急流** —— 立即冻结发布、开 [D0 事故单](.github/ISSUE_TEMPLATE/d0-incident.md)，**不要先私下复现两天** |
| 要报一个可复现缺陷 | [缺陷模板](.github/ISSUE_TEMPLATE/bug-report.md)；先按 [`evidence-pack.md`](docs/process/evidence-pack.md) 导出取证包（四版本号缺一不可） |
| 要改契约 | [`docs/contracts/README.md`](docs/contracts/README.md) 六步流程 + [`CHANGE-TEMPLATE.md`](docs/contracts/CHANGE-TEMPLATE.md) |
| 要做架构级取舍 | [`docs/adr/README.md`](docs/adr/README.md)（改工具链、加依赖、跨模块约束一律先写 ADR） |
| 要发布 | [`docs/process/release-checklist.md`](docs/process/release-checklist.md)（**缺一不发**） |
| 发现某件事没验证 | 先查 [`docs/process/known-gaps.md`](docs/process/known-gaps.md)；是新缺口就登记一行 |
| 发现安全漏洞 | 按 §0.4 私下报告（Security → Report a vulnerability），不要开公开 issue |

---

## 6. 红线（违反即停线）

| 红线 | 依据 |
|---|---|
| 契约变更不走变更单 | §10 硬规矩 1 —— CI 会拦；绕过按事故复盘 |
| 主干红了继续合并别的 PR | §10 硬规矩 2 —— 破坏者主修，全员优先修复 |
| 因为功能排期而推迟 D0 处理 | §10 硬规矩 3 —— D0 打断一切 |
| 用管理员权限强推红的 PR | §4.2 门禁规则 1 |
| 只修代码不补时序用例 | §5.1 —— PR 不予合并 |
| 手改生成物（`proto/gen`、UI TS 类型） | §3 禁止事项 4 —— 改 `.proto` 重新生成 |
