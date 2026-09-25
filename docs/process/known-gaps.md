# 阶段 0 · 已知缺口登记表

> **登记原则**：未被验证的东西不会被说成"已完成"。
> 本表的目的不是自我批评，而是让每个缺口都有：影响、阻塞谁、在哪个阶段关闭、负责人。
> 使用方式：报告问题前先查这里（避免把已登记缺口当新缺陷重复上报）；
> 关闭缺口时必须填「实际关闭阶段」与证据链接。
>
> 相关：[`daily-loop.md`](daily-loop.md) · [`triage.md`](triage.md) · [`../contracts/README.md`](../contracts/README.md) ·
> [PR 模板第 7 节](../../.github/pull_request_template/pull_request_template.md)

## 字段口径

| 字段 | 含义 |
|---|---|
| **缺口** | 什么没做 / 没验证（写事实，不写愿望） |
| **影响** | 不补会怎样（对质量、交付、事故响应的具体后果） |
| **阻塞谁** | 谁的工作因此无法推进或结论不可信 |
| **计划关闭阶段** | B0 / B1 / B2 / B3 / B4 / B5（研发阶段口径，不是测试层级） |
| **负责人** | 占位（`@draftlink/...` 占位团队名需在仓库创建后替换为真实 team，见 [CODEOWNERS](../../.github/CODEOWNERS) 文件头） |
| **状态** | open / in-progress / closed |

---

## 1. 阶段 0 构建与验证缺口（本次交付直接产生）

| # | 缺口 | 影响 | 阻塞谁 | 计划关闭阶段 | 负责人 | 状态 |
|---|---|---|---|---|---|---|
| **G-01** | ~~**本机无 Rust 工具链**（无 `cargo`/`rustc`），`crates/*` 与 `tools/simclient` 全部**未经编译验证**（`cargo check` 都没跑过）~~ → **已关闭**：Rust 工具链已就位（`~/.cargo/bin` 未在 PATH 上，接上即可用）；`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`、`cargo test --workspace` **四项全绿**（实际数字见本节末尾「验证实况」）。同时补齐了本机缺失的 **MSVC 链接器**（VS Build Tools 2022 + Windows SDK 22621/26100） | — | — | **已关闭（阶段 0）** | @draftlink/devops | **closed** |
| **G-02** | ~~**本机无 `protoc` 28.3**，`proto/draftlink/*.proto` **未经语法/兼容性验证**~~ → **已关闭**：装好 protoc **29.6**（原定 28.3 已从 winget 源下架；prost/tonic 只要求 ≥3.15，29.6 远高于此，依据写在 `versions.lock.toml` 的 `[codegen]` 注释里）；`protoc --descriptor_set_out` 实测成功（5305 字节描述符集），两个 proto 的语法与 import 路径均正确 | — | — | **已关闭（阶段 0）** | @draftlink/protocol | **closed** |
| **G-03** | **本机无 FFmpeg**（且明确不用发行版自带，见 `scripts/pin-toolchain.ps1`）；`crates/media` 的 FFmpeg 调用**未经任何验证** | 媒体管线的编码参数、LGPL 构建可用性、三端一致性全部待验证 | WS3 媒体管线 | **B2 前**（预览管线阶段） | @draftlink/media | open |
| **G-04** | ~~**`packages/ui` 未跑 typecheck / test**（无 `node_modules`、无网络无法安装依赖）~~ → **已关闭**：依赖装好（pnpm 11.8.0，105 个包），三项全绿 —— `pnpm --filter @draftlink/ui run typecheck` **0 错**、`run test` **49 passed / 0 failed**、`run build` **成功**（`dist/assets/index-*.js` 171.4 kB，`packages/ui/dist` 已产出，`tauri.conf.json` 的 `frontendDist` 由此可解析）。**首次运行发现了 3 个真实缺陷**（B-29 帧率单位写反、B-30 负分母被拒、B-31 `den` 用 `number` 丢精度），详见 §3.2 的缺陷表 | — | — | **已关闭（阶段 0）** | @draftlink/client | **closed** |
| **G-05** | ~~**`proto/gen` 尚未生成**~~ → **已关闭**：生成物已落地到 **`crates/proto/gen/draftlink.v1.rs`**（15460 字节，prost 生成，零 unwrap/panic/float），`crates/proto/src/lib.rs` 的 `GENERATED` 已置 `true` 并 `include!` 生效。生成路径改为**两步走**（protoc 出描述符集 → prost-build `skip_protoc_run()` 进程内生成），绕开"protoc 输出经管道"在受限环境下必失败的问题（详见 `crates/proto/build.rs` 注释）。`node scripts/check-codegen-consistency.mjs` 现为 **PASS 5 · WARN 0 · FAIL 0** | — | — | **已关闭（阶段 0）** | @draftlink/protocol | **closed** |
| **G-06** | **`crates/media` 的波形 / 缩略图未实现**（**已更新**：内容哈希、ffprobe 探测、代理**计划**已实现；未实现的是 `waveform`/`thumbnail` 两个桩，均返回 `MediaError::NotImplemented{planned_stage:"B2"}`；代理**转码真调用**未实现。） | 预览与媒体处理能力仍为空；L4 性能基线无法建立（无可测对象） | WS3 媒体管线、WS5 预览合成、L4 性能门禁 | **B2**（预览管线 / WS3-02） | @draftlink/media | open |
| **G-07** | **`crates/server` 阶段 0 只有内存实现**（无持久化、无权限、无审计） | 服务端不具备生产可用性；L5 长跑的"真实服务端"结论不可得；私有化交付无载体 | WS2 协同运行时、B4 私有化交付 | **B1**（房间与协同；持久化与审计在 B1→B4 之间补齐） | @draftlink/platform | open |
| **G-08** | ~~**`Cargo.toml` workspace 成员目录不完整**~~ → **已关闭**：9 个 workspace 成员全部具备 `Cargo.toml` + `src/`（`crates/proto`、`model`、`crdt`、`media`、`jianying`、`sync`、`server`、`apps/desktop/src-tauri`、`tools/simclient`）。`cargo` 的结构性阻塞已消除 | ~~任何 cargo 命令立即失败~~ → 现在失败只可能来自代码错误，不再是结构缺失 | — | **已关闭（阶段 0）** | @draftlink/architecture | **closed** |
| **G-24** | ~~**`pnpm-workspace.yaml` 引用了不存在的 `apps/desktop/web`**~~ → **已关闭**：该引用已删除，`packages` 只列 `packages/*`（并写明纪律：只允许列真实存在且带 `package.json` 的目录）。`apps/desktop` 是 Tauri 外壳，其前端就是 `packages/ui`，不需要独立前端目录 | ~~pnpm 命令失败~~ | — | **已关闭（阶段 0）** | @draftlink/devops | **closed** |
| **G-09** | ~~**无 `Cargo.lock` 入仓**~~ → **已关闭**：首次成功编译后 `Cargo.lock` 已生成入仓（`cargo build/check/test` 均可解析）。`.gitignore` 里有显式反忽略（`!Cargo.lock`），确保它不会被当构建产物忽略掉 | — | — | **已关闭（阶段 0）** | @draftlink/devops | **closed** |
| **G-10** | **CI 流水线未在真实 GitHub 环境运行过**（本机无网络、无 actionlint） | YAML 语法仅经人工逐文件自查（缩进/键名/引用路径）；表达式语法（`${{ }}`）、action 版本可用性、矩阵展开、权限配置均未机器校验。首次推送到远端时可能失败 | 所有开发者（门禁不可用会直接诱发"先合并再说"） | **B0 前**（首次推送后立刻修复并发一次"门禁自检"PR） | @draftlink/devops | open |
| **G-11** | **自托管 GPU Runner 不存在**（`nightly.yml` 引用了 `[self-hosted, windows, gpu]` / `[self-hosted, macos, gpu]` 标签） | L4 性能基准（B2 起）与 L6 剪映版本矩阵回归**无法运行**；对应 job 会一直排队等待 | WS3 预览管线（L4）、WS4 剪映投影（L6）、@draftlink/quality | **B2 前**（GPU Runner 上线，手册 §8 明确 B2 才需要） | @draftlink/devops | open |
| **G-12** | **签名材料未接入**（Windows EV 证书 + Apple 公证凭据） | `release.yml` 的签名/公证 job 无法执行；未签名产物不允许流出 → 发布链路在 B4 前不可端到端打通 | B4 发布流程、私有化交付 | **B4 前** | @draftlink/release | open |
| **G-13** | ~~**时序用例库未达 20 组**~~ → **已关闭（B1 交付物达标）**：用例库从 8 组扩到 **20 组**（`S0-01..08` 阶段 0 + `S1-01..08` + `S2-01..04`），覆盖顺序定序 / LWW / 锚点保持与回溯 / 回收窗口 / 乱序与重复投递 / 离线合并 / 时间型重叠推后 / 裁剪夹取 / 波纹顺移 / 暂缓重放 / 成环打破 / 撤销按人独立 / 轨道锁语义。**每组都由驱动独立推导期望值并在回放中判定**，未支持路径 0 条 | ~~有数据无驱动、缺口无判据~~ → L3 门禁真的在跑，且上线后抓出 8 个真实缺陷（见 §3.2） | WS1 时间线内核、WS2 协同运行时、@draftlink/quality | **已关闭（B1）** | @draftlink/timeline-scenarios | **closed** |
| **G-51** | **wire 契约长期"有名无实"：`draftlink-proto` 的生成物从未被使用过**（**已关闭**）：`crates/sync/src/message.rs` 曾自己定义了一套与 proto **同名**的信令结构体，只在注释里写了一张"字段编号照抄 proto"的对照表 —— 也就是说 `proto/draftlink/op.proto` 是名义上的唯一真相源，而实际跑到的地方是手写镜像，**两边可以各自漂移且没有任何机制能发现**（`check-codegen-consistency.mjs` 只校验生成物存在与版本，不校验语义类型是否被使用）。更严重的是：**当时根本不存在线格式编码** —— 没有任何 `.encode()` 调用，`cargo check` 全绿但 `grep encode` 一无所获，"传输"始终是进程内结构体传递。这正是 §1.1「任何一端需要再写一遍工程模型的设计，一律否决」所禁的形态。**已修**：新增 `crates/sync/src/wire/`（语义形态 ⇄ wire 形态的**唯一**适配层）与 `crates/sync/src/wire_link/`（在 `Transport` 外套真实 proto 编解码的 `WireLink`），并把 `draftlink_proto::prost` 重导出以免新增依赖边。**没有改任何 `.proto`**，因此**不需要契约变更单**：这次只是让既有契约**真的生效**。判据见 §3.2 | ~~契约漂移无机制可发现；"传输"实为内存传递~~ → 线格式由 `prost` 生成实现唯一承担；跨进程只差 HTTP/gRPC | WS2 协同运行时、B1 三人协同、§5.3 取证链路 | **已关闭（B0）** | @draftlink/platform | **closed** |
| **G-14** | ~~**SimClient 的真传输未实现**~~ → **部分关闭（B1）**：真传输这条链路**已经具备可判定的长跑夹具** —— 新增 `crates/server/tests/networked_long_run.rs`，跑的是**真实 TCP（`TcpTransport` ↔ `serve_directory`）+ 真实墙钟 + 三人 + 每段强制回收重载**，判据是收敛 / 零阻塞 / 零丢失 / **全新副本能从服务端等价重建**；门禁内 2 秒（另 4 个种子各 1 秒），小时级由 `DRAFTLINK_L5_SECONDS` 指定（`#[ignore]`，需人跑）。**仍未做**：①一次真正的**小时级**墙钟长跑（结论未取得，只有夹具）；②`SimClient` 自己仍走内存 `Transport`（它的定位是"单机确定性回放"，与真传输是两条用途不同的路 —— 不再把它当成 L5 的前置）。**本轮由这个夹具判出 B-44（零阻塞在真实并发下不成立）并量出 G-54（全量补发的帧上限）** | ~~L5 三客户端长跑缺"真传输下的多客户端"~~ → 夹具已就位且当场抓出两个真实结论；剩"人跑满一小时" | WS2 协同运行时、L5 长跑 | **B1**（剩：小时级那一次由人跑） | @draftlink/quality | in-progress |
| **G-15** | **`versions.lock.toml` 与 `toolchain.versions.json` 的一致性已校验，但版本固定脚本（`scripts/pin-toolchain.ps1`）未在真实环境执行过安装** | 脚本逻辑经静态检查与 `-DryRun` 设计，但 `rustup toolchain install` / `corepack` / FFmpeg 制品库拉取均**未实跑**；制品库地址 `internal://draftlink/third-party/ffmpeg` 是占位符，真实地址未接入 | 新机器环境搭建、三端一致性 | **B0 前** | @draftlink/devops | open |
| **G-16** | **契约变更索引机制已就位但无实战**（`docs/contracts/` 下无 `CHG-*.md`） | 索引校验（`check-codegen-consistency.mjs` 检查项 [4]）当前只验证"README 存在且格式可解析"，未验证过真实变更单被索引的路径 | @draftlink/protocol | **B1**（契约变更流首次实战，手册 §8） | @draftlink/protocol | open |
| **G-17** | **`docs/adr/` 的约束仅靠 CODEOWNERS + 模板栏位，无自动化检查** | "改 `versions.lock.toml` 必须附 ADR"目前是人工约定；漏写不会被 CI 拦下 | @draftlink/architecture | **B1 前**（`contract-change.yml` 增加 ADR 链接检查） | @draftlink/devops | open |
| **G-18** | ~~**`DraftLink-开发流程手册.md` 未复制到仓库根**~~ → **已关闭**：手册已复制到仓库根，SHA256 与原始附件一致（`BF5DDEDD…11D31`），`CONTRIBUTING.md` 与 `docs/process/daily-loop.md` 的相对链接现已可达 | ~~文档链接失效~~ | — | **已关闭（阶段 0）** | @draftlink/quality | **closed** |
| **G-25** | ~~**生成物目录路径分叉**~~ → **已关闭（口径已定 + 校验已强制）**：权威位置为 **`crates/proto/gen`**（`crates/proto/build.rs` 的 `out_dir`、`scripts/gen-proto.ps1` 的写入与校验位置、`crates/proto/src/lib.rs` 的 `include!` 路径三者一致）。`proto/gen/` 只保留一份说明其"非权威、避免两处真相"的 README，**不算生成物**。`scripts/check-codegen-consistency.mjs` 的检查项 [3] 据此重写：只认 `crates/proto/gen` 下的 `.rs`/`.desc`/`.bin`/`.json` 为生成物，并且**一旦 `proto/gen/` 下出现生成物就硬失败**（那意味着有人又在别处生成了一遍） | ~~生成物可能落在不被校验的目录~~ → 分叉会被门禁直接拦下 | — | **已关闭（B0）** | @draftlink/protocol | **closed** |

---

## 2. §9 流程资产清单覆盖核对

> 手册 §9 列出 10 项流程资产。下表是逐项核对结果：本次交付覆盖了哪些、还缺哪些。
> "备好时机"按手册原文；缺口的关闭阶段按手册 §8 的 B0–B5 映射推断（见每行「计划关闭阶段」的理由）。

| # | §9 资产 | 备好时机 | 本次交付状态 | 载体 / 缺口 | 计划关闭阶段 |
|---|---|---|---|---|---|
| 1 | Issue 模板（含判据与测试来源必填） | 阶段 0 | ✅ **已覆盖** | `.github/ISSUE_TEMPLATE/work-package.md`（DoR 三项必填）、`bug-report.md`、`d0-incident.md`、`config.yml` | 已关闭 |
| 2 | PR 模板（判据/测试/性能/时序用例） | 阶段 0 | ✅ **已覆盖** | `.github/pull_request_template/pull_request_template.md`（四要素 + 契约变更单链接 + "模板不全不进入评审"） | 已关闭 |
| 3 | ADR 模板 | 阶段 0 | ✅ **已覆盖** | `docs/adr/0000-template.md` + `0001-record-architecture-decisions.md` + `README.md`（何时写/编号/状态机） | 已关闭 |
| 4 | 契约变更单模板 | 阶段 0 | ✅ **已覆盖** | `docs/contracts/CHANGE-TEMPLATE.md`（动机/五端影响面/迁移方案/兼容性结论/minor\|major/生成物同步/回归范围）+ `README.md`（六步、禁止事项、归档规则、CHG 编号） | 已关闭 |
| 5 | **时序用例模板（含回放格式）** | B1 前 | ❌ **缺失**（见 G-19） | 需新增 `tests/timeline-scenarios/TEMPLATE.md`（回放格式、起始状态、期望结果、变异序） | **B1 前**（理由：L3 门禁与 20+ 时序用例是 B1 交付物，模板必须先用上） |
| 6 | 取证包规范（格式 + 版本号） | B1 前 | ✅ **已覆盖** | `docs/process/evidence-pack.md`（容器/目录/manifest/四版本号/ndjson 事件日志/裁剪规则/转用例链路） | 已关闭（文档层面；一键导出能力见 G-20） |
| 7 | **D0 复盘模板** | B1 前 | ⚠️ **部分覆盖**（见 G-21） | 已有：`.github/ISSUE_TEMPLATE/d0-incident.md` 第 6 节"复盘与解冻"（含时间线、做对/做错、为什么 CI 没拦住、行动项）。缺：独立的复盘报告模板（用于归档到 `docs/postmortems/`，而非 issue 里） | **B1 前** |
| 8 | 发布清单 | B4 前 | ✅ **已覆盖（提前）** | `docs/process/release-checklist.md`（§6.2 缺一不发 + §6.3 三级节流 + 回滚触发条件 + CI job 映射） | 已关闭（B4 前需按实际发布流程复核） |
| 9 | **私有化交付与验收手册** | B4 前 | ❌ **缺失**（见 G-22） | 需新增 `docs/process/private-delivery.md`：环境评估（网络/存储/GPU）→ 部署包交付 → 数据迁移 → 客户验收（一条真实片子走完结构→投影→导出）→ 培训（"锁与冲突"心智模型）→ 交付报告归档 | **B4 前**（理由：手册 §8 的 B4 交付物含"交付手册"；阶段 0 无部署包可交付，提前写会全是占位） |
| 10 | **支持矩阵与版本回归报告模板** | B3 前 | ⚠️ **部分覆盖**（见 G-23） | 已有：`release.yml` 的 `support-matrix` job 与 `release-checklist.md` 1.4 节要求"剪映支持矩阵已更新"。缺：矩阵本身的结构定义（支持/降级/只读守护三态 × 剪映版本 × 模型版本）与**版本回归报告模板** | **B3 前**（理由：手册 §8 的 B3 交付物含"剪映支持矩阵、配对表"；L6 流程也在 B3 建立） |

### 2.1 §9 覆盖小结

- **已覆盖 6.5 项**：第 1、2、3、4、6、8 项完整覆盖；第 7、10 项部分覆盖（模板存在但归档/矩阵结构未定义）。
- **完全缺失 2 项**：第 5 项时序用例模板、第 9 项私有化交付与验收手册。
- **缺口编号**：G-19（时序用例模板）、G-20（取证包一键导出能力）、G-21（D0 复盘报告模板归档载体）、G-22（私有化交付与验收手册）、G-23（支持矩阵结构与版本回归报告模板）。

---

## 3. §9 缺口的详细登记

| # | 缺口 | 影响 | 阻塞谁 | 计划关闭阶段 | 负责人 | 状态 |
|---|---|---|---|---|---|---|
| **G-19** | **时序用例模板缺失**（**已关闭**：`tests/timeline-scenarios/README.md` 是权威模板（完整 schema + 逐字段规则 + `delivery`/`reconnect` 语义 + 回放格式），而且**驱动已落地并真的在按它校验** —— `crates/server/tests/l3/` 的加载器会拒绝任何不符合 schema 的 JSON（schema_version、id 与文件名一致、actors 唯一、delivery 覆盖每个实例、reconnect 只引用本人的 offline step、断言必须恰好一个操作符）。"模板"与"校验器"是同一条契约的两面，后者才是防漂移的那一面 | ~~用例格式无权威定义~~ → 格式已由驱动强制校验 | — | **已关闭（B0）** | @draftlink/timeline-scenarios | **closed** |
| **G-20** | ~~**取证包"一键导出"能力未实现**~~ → **已关闭（B0）**：`ShellState::export_evidence_pack()` 返回结构化的 `EvidencePack`（`apps/desktop/src-tauri/src/lib.rs`），并且**不再可能缺版本号**：四个版本号由 `draftlink_jianying::four_versions()` 从真相源 `versions.lock.toml` **运行期读取**，读不到就返回错误（**不给默认值** —— 默认值会让残缺的取证包看起来是完整的）。包内含：四版本号、房间/actor、**已确认 op 流**（可逐字节回放）、未确认意图、**被拒绝的意图与原因**（"我改了没反应"的答案在这里）、修复项、双指纹、五项意图计数。`EvidencePack::is_reproducible()` 是包自身的自检（replay 指纹 == 记录指纹）。L1 覆盖：`evidence_pack_carries_four_versions_and_replays` / `evidence_pack_records_rejected_intents_not_just_successes` | ~~现场问题只能人工翻日志，必然缺字段~~ → 包自带"能否复现"的自检 | WS5 客户端外壳、@draftlink/quality、客户支持 | **已关闭（B0）** | @draftlink/client | **closed** |
| **G-40** | ~~**取证包尚未落盘为文件**~~ → **部分关闭**：`export_evidence_pack_text()` 产出确定性的 JSON 文本（同一现场导两次逐字节相同），字段含四版本号、房间/actor、双指纹、五项计数、已确认/未确认 op 流、被拒绝意图与修复项。**仍未做**：规范要求的 `.zip` 容器 + `SHA256SUMS` + 落盘（见 G-44） | ~~现场流程差最后一步~~ → 内容契约已满足，容器与完整性清单仍缺 | WS5 客户端外壳 | **B1**（容器部分，见 G-44） | @draftlink/client | in-progress |
| **G-41** | ~~**`ShellState` 的 IPC 命令面已就绪但 Tauri 管道未接线**~~ → **已关闭（B0）**：`tauri` v2.11.6 + `tauri-build` 已引入（**只开 `wry` 特性**，不引 tray/protocol-asset/native-tls），`build.rs` 运行 `tauri_build::build()`，`main.rs` 用 `tauri::Builder` 注册 **20 条命令**（由 `draftlink_ipc_handler!` 宏统一生成 —— 命令清单只出现一处，少注册一条会在编译期暴露）+ `manage(Mutex<ShellState>)` + 空闲自动保存后台线程。**实测构建通过**：`cargo build -p draftlink-desktop --bin draftlink-desktop` → 14.2 MB 可执行文件，18.9s。语义核心**一行没改** —— 这正是"外壳不含语义"的直接好处（接线只动管道，不动逻辑） | ~~前端拿不到真实 IPC~~ → 命令面已可被前端 `invoke`；**窗口本身仍未经人工交互验证**（无 GUI 环境，见 G-48） | WS5 客户端外壳 | **已关闭（B0）** | @draftlink/client | **closed** |
| **G-48** | **Tauri 窗口未经人工交互验证**：二进制能构建、命令能编译进 handler，但**没有人在真实窗口里点过一次** —— "窗口能开""前端 `invoke` 能拿到数据""事件真的到达前端"这三件事都还没有证据。构建通过只能证明"能编译"，不能证明"能用"（这与 G-14 的"内存传输 ≠ 真传输"是同一类区别） | B0 的判据是"外部剪辑师能剪完一条 3 分钟片子"，而"剪辑师真的能用"必须有人**实际操作一遍**。当前状态：语义链路全部被 L1 覆盖（206 个测试），管道已接线，缺的是一次真实的人机验证 | @draftlink/client、@draftlink/quality | **B0 收尾**（起一次 `tauri dev`，按 `IPC_CONTRACT_TABLE` 逐条点一遍；建议直接作为 §5.4 可用性测试的前置） | @draftlink/quality | open |
| **G-49** | **应用图标是占位图**：`icons/icon.ico` 由 `src/bin/gen_icons.rs` 生成（32×32 纯色占位，合法 ICO）。真实品牌图标属设计交付物 | 用户看到的是占位图。**明确登记的理由**：一个"看起来能用"的图标很容易被当成最终资产留在仓库里，而这类问题只在发布时才发现 | @draftlink/release、设计 | **B4 前**（与签名材料同批） | @draftlink/release | open |
| **G-50** | **`tauri.conf.json` 的 `bundle.targets` 含 `dmg`、`icon` 含 `.icns`，但这两个 mac 资产不存在**，且 `frontendDist` 指向 `packages/ui/dist`（需先 `pnpm build`） | 本地 `cargo build` 不受影响（已实测），但 `tauri build` 打包与 mac 构建会失败。**登记而不是删掉**：删掉会让"三端构建"这个目标从清单里消失，而它仍在计划内 | @draftlink/release、@draftlink/devops | **B1 前**（`packages/ui` 能构建 + 生成 `.icns`；G-04 关闭后一起做） | @draftlink/client | open |
| **G-47** | **投影出口没有"真实剪映草稿目录探测"与"真实剪映打开验证"**：`export_draft` 会投影并原子写入指定目录，但**目录由调用方给出**；草稿目录探测（读剪映配置定位 Drafts 路径）与"用真剪映打开这份草稿"的验证都还没做。阶段 0 的 schema 档案是**占位值**（投影器会产出 `stage0_schema_profile_placeholder` 提示） | 产物**结构完整但未经验证**：剪映能否打开、字段是否被接受都还是未知。所以它当前只能当"链路打通"的证据，不能当"可以交付"的证据 | WS4 剪映投影、@draftlink/jianying、VS-05 | **B2/B3**（真实草稿目录探测属 B2；版本矩阵校正属 B3 的 L6 流程） | @draftlink/jianying | open |
| **G-43** | ~~**工程文件没有崩溃恢复**~~ → **已关闭（B0）**：实现了**恢复日志**（`apps/desktop/src-tauri/src/journal.rs`，`film.dlproj.journal`）。规则：每批 op 进入**已确认**状态时增量追加；保存成功后截断；启动时若日志非空即报告可恢复的增量。**只记已确认的 op，不记未确认意图** —— 把未确认意图写进日志会在下次打开时制造一批"来源不明、无法判断是否被服务端接受"的 op；宁可恢复得少，也不恢复出一份自己都不敢确定是否合法的状态。格式用**长度前缀 + 单行 JSON**：崩溃几乎总会截断最后一条写入，长度前缀让"不完整"变成可判定的（剩余字节不足即尾部截断，丢它并计入诊断）；而**中间**损坏必须报 `Corrupt` 并停下 —— 跳过等于默默接受一份有洞的历史。L1 覆盖 6 条：往返、幂等追加、尾部截断可丢 / 中间损坏必报、截断与保留、丢弃幂等、日志与工程同目录。验收判据见 `unsaved_edits_survive_a_crash_and_can_be_recovered`（编辑 → 已确认 → **从不保存** → 进程消失 → 新会话恢复出逐字节相同的指纹） | ~~"忘记保存"必然丢掉全部改动（§5.2 唯一最高优先级级别最常见的入口）~~ → 未保存的已确认改动可恢复，且恢复后继续留在日志里（"恢复了但又崩一次"也不丢） | WS5 客户端外壳、@draftlink/client | **已关闭（B0）** | @draftlink/client | **closed** |
| **G-45** | ~~**恢复日志没有"自动保存"配套**~~ → **已关闭（B1 前）**：`apps/desktop/src-tauri/src/main.rs` 已挂**空闲自动保存后台线程**（5 秒轮询、只做纯函数判定 `decide_auto_save`、触发 `auto_save_now`、成功/失败都 `emit` 事件 —— 静默失败会让用户以为"已经存了"），判定逻辑有 6 条 L1 判据（闲置阈值、最小间隔、有待确认意图时不存、还在编辑时不存、按理由跳过的枚举、判定是纯函数因此不需要时钟），命令面另有 `auto_save_now` / `should_auto_save` 两条可查询。**诚实边界**：这里能证明的是"逻辑正确 + 已接入运行时并编译通过"；"定时器真的在真实窗口里触发过一次"属 G-48 的人工验证范围（与 G-01 的"写了但没跑"是同一类区别） | ~~用户每次启动都被问一次"是否恢复"（噪音让真提示失效）~~ → 空闲静默保存已接入；恢复提示收敛到"真正非正常退出" | WS5 客户端外壳、@draftlink/client | **已关闭（B1 前）** | @draftlink/client | **closed** |
| **G-41b** | **`tauri` 依赖树尚未引入**（本轮探测结论）：`cargo add --dry-run tauri@2` 能解析成功（网络可用），但引入它会带进整套 webview 平台依赖 —— 而**本环境无法验证窗口**，`cargo check` 只能证明"能编译"。在"保证开发质量"的约束下，先做**可完整验证**的数据安全项（G-43）比"提交一个只在编译层面成立的功能"更稳妥。**这不是放弃**：接线步骤已写在 `apps/desktop/README.md` 的"关闭 G-41 的最小动作"，命令面 16 条已全部 `SemanticsReady` | 前端仍拿不到真实 IPC；B0 的"外部剪辑师能剪完一条 3 分钟片子"仍缺真实宿主 | WS5 客户端外壳、B0 收尾 | **B0 收尾** | @draftlink/client | open |
| **G-44** | ~~**取证包尚未按 `docs/process/evidence-pack.md` 的 `.zip` 容器落盘**~~ → **已关闭**：新增 `apps/desktop/src-tauri/src/evidence_bundle/`（`bundle.rs` 目录树与 manifest、`zip.rs` STORE 容器 + CRC-32、`provenance.rs` 到达溯源、`tests.rs` 规范验收），`ShellState::export_bundle()` / `export_bundle_to()` 产出**规范 §2.2 全量目录树**并落盘自校验。**没有引入任何新依赖**：zip（仅 STORE 子集）与 SHA-256 自带实现，两者都用**外部权威测试向量**钉住（CRC-32 `"123456789" → 0xCBF43926`；SHA-256 FIPS 180-4/NIST 共 10 条含 55/56/64/100 万字节边界）。已知残留（**未关闭**，登记在下方 G-44b）：素材哈希清单为空、剪映版本为 `null`、`convergence`/`projection` 在单机/未接投影时写 `not_applicable` | — | — | **已关闭（阶段 0）** | @draftlink/client | **closed** |
| **G-44b** | **取证包的三个字段目前是"诚实的空"**：① `media/assets.sha256` 为**空清单**（模型里还没有素材内容哈希，编造哈希会让"按哈希重取"变成假承诺）；② `jianying_version` 恒为 `null`（投影环境未探测，编一个版本号会让"版本矩阵归因"变成假信息）；③ `logs/` 只有 `README.txt`（客户端与服务端都还没有落结构化日志文件，`logs/` 内容无法采集）；④ `projection/projection-record.json` 恒为 `not_applicable`（阶段 0 未接投影导出） | 规范 §3 把**剪映版本**列为"缺一无效"的四个版本号之一 —— 因此**涉及投影归因的取证包目前不完整**；素材方面则无法按哈希重取素材本体。这四项都不是裁剪产生的（裁剪顺序里日志排最后），而是"还没实现" | @draftlink/media、@draftlink/jianying、@draftlink/quality | **B2/B3**（素材入库与投影导出落地时各自关闭；剪映版本探测随投影管线一起做） | @draftlink/client | open |
| **G-44c** | **op 到达溯源是"进程内"的**：`ProvenanceLog` 只活在内存里（容量 65536，超限按到达序淘汰并递增 `dropped`）。崩溃重启后**此前所有 op 的溯源都丢失**，导出时会显示 `source: "unknown"` 且 `provenance_dropped` 可见 | 非正常退出后的取证包会缺"这条从哪来/什么时候到"，而这恰恰是乱序到达类缺陷的关键证据。**不静默**（`unknown` 是显式取值，计数进 manifest），但确实不完备 | @draftlink/client、WS5 客户端外壳 | **B1**（把溯源随恢复日志一起增量落盘；`journal` 已有现成的追加-截断结构可挂） | @draftlink/client | open |
| **G-21** | **D0 复盘报告模板缺失**（只有事故单内的复盘小节，无独立归档模板与 `docs/postmortems/` 归档位） | 复盘结论留在 issue 里，无法形成可检索的事故知识库；跨事故的模式（同类根因反复出现）无法被发现 | @draftlink/quality、@draftlink/kernel | **B1 前**（B1 首次契约变更流实战与首次可能的 D0 之前） | @draftlink/quality | open |
| **G-22** | **私有化交付与验收手册缺失** | 私有化交付无标准化流程：环境评估、部署包、数据迁移、客户验收（真实片子走完结构→投影→导出）、培训（锁与冲突心智模型）、交付报告归档全部无据可依 | B4 交付、@draftlink/release、客户成功 | **B4 前**（手册 §8：B4 交付物含"交付手册"；且需先有部署包与迁移脚本才能写实） | @draftlink/release | open |
| **G-23** | **支持矩阵结构与版本回归报告模板缺失**（仅"要求已更新"的检查项，无矩阵结构定义） | 剪映版本回归（L6）无输出格式 → 回归结论无法沉淀为售前/客户可读的支持矩阵；"支持/降级/只读守护"三态无字段定义 | WS4 剪映投影、售前与客户沟通、@draftlink/quality | **B3 前**（手册 §8：B3 交付物含"剪映支持矩阵、配对表"，L6 流程也在 B3 建立） | @draftlink/jianying | open |

---

## 3.1 阶段 0 收尾自检新增的缺口

> 这些是"把骨架真正坐实"的过程中发现的，按 §4 第 3 条登记。
> 编号从 G-26 起，与前表同格式。

| # | 缺口 | 影响 | 阻塞谁 | 计划关闭阶段 | 负责人 | 状态 |
|---|---|---|---|---|---|---|
| **G-26** | **`draftlink-crdt` 的职责尚未收敛**：裁决已定（顺序 CRDT / LWW 写入集 / 回收窗口**归 `draftlink_model`**，见 [`SEMANTIC-ALIGNMENT.md`](../../tests/timeline-scenarios/SEMANTIC-ALIGNMENT.md) 的「crdt 裁决记录」），但**实现未落地**。当前 crdt 只保留 `VersionVector` + 时钟纯函数 + 诊断流；其原自建实现（约 149 KB，8 个模块）**已整体删除** | 若最终确认 crdt 只剩几个纯函数，正确做法是**并入 `draftlink-sync`**（避免为纯函数维护独立 manifest）。在此之前，`VersionVector` 是"提前存在但没人用"的代码 | @draftlink/kernel、@draftlink/platform | **B1**（断线重连"只补发缺失"时首次真正需要它） | @draftlink/kernel | open |
| **G-27** | ~~**`crates/sync` 的传输与离线合并未实现**~~ → **已关闭（B0）**：已实现 [`Transport`] trait、[`InMemoryTransport`]（可注入**乱序 / 重复投递 / 逻辑延迟 / 断线重连**四种故障，全部确定性）、[`FaultyLink`]（会坏的网络 + 真服务端）、[`TransportHub`]（多客户端共享后端、每端独立故障）、[`ClientSession`]（乐观意图 + 离线续编 + 重连合并 + 合成视图 + 三态意图记账）。17 个 L1 单元测试覆盖：断线 op 不丢、重连保序、重复幂等、乱序收敛、离线 100% 合并、被拒绝可见、撞键自检 | ~~L3 判定层剩 4 条断言无判据；WS2-02 判据无法验证~~ → **S0-06 的 `offline_ops_*` 与 `pending_intents` 已成为真实门禁判据**（驱动实测通过） | WS2 协同运行时、WS5 客户端外壳、L3 判定层 | **已关闭（B0）** | @draftlink/platform | **closed** |
| **G-28** | **`crates/server` 只有骨架** → **已具备"可跨进程部署"的完整形态**：①**持久化的权威副本**（`ClientRoom` + `PersistentRoom` + `FileStorage`：append-only `ops.ndjson` + 原子写的 `room.json`，启动按审计重放重建）；②**真实网络端点**（`crates/sync/src/net.rs`，阻塞式 `std::net` + 自带帧格式 + 长度上限 + 每连接一线程 + **每请求**加锁）；③**多房间调度**（`multi_room`：按帧路由、房间上限、隔离已验）；④**房间目录与空闲回收**（`registry`：按逻辑步回收、连接级 `open` 计数、重开目录从盘恢复索引）；⑤**网络 × 持久化接上**（`PersistentRoom` 实现 `Backend`，见 B-41）。**仍未做**：**角色能力矩阵的实际拦截**（WS2-05）—— 现在 `Role::can_write()` 的记录进了审计流，但**没有身份凭证**，任何能连上端口的人都可以冒充任意 actor（见 G-52，属契约级变更） | ~~服务端不具备生产可用性；跨进程不可用~~ → 权威副本可持久化并重放、可跨进程/跨机器通信、可多房间、可回收；剩"权限拦截"这一项且它需要契约变更 | WS2 协同运行时、B4 私有化交付、§5.3 取证链路 | **B1**（剩：角色模型 WS2-05 = G-52） | @draftlink/platform | in-progress |
| **G-29** | **回收窗口的"逻辑时钟上界"判定** → **已实现**：`Timeline.observed_lamport` 随每个 op 到达推进（被拒绝的 op 也推进它 —— "见过"与"生效"是两件事），`Timeline::resolve_anchor` 按 `observed_lamport <= 删除 lamport + recycle_window_ms`（协议常量 1 tick/ms，见 `logical_ticks_from_ms`）判定窗口开合，**绝不读 wall clock**。窗口内 `via = recycle`，窗口关闭后走 fallback（`via = fallback` / `fallback_boundary`）。场景 S0-07 的期望值**已成为真实门禁判据**（驱动实测通过）。**剩余缺口**：窗口"从开到关"那一刻没有 op 到达，因此**不产出 `RepairNotice`**（可见化只能挂靠在 op 上）；目前以 `resolve_anchor` 的 `via` 作为可查询的可见化。需要真正的"窗口到期事件"载体，属 B1 | ~~S0-07 与 S0-01 的期望值不得作为门禁判据~~ → S0-07 已是判据；"窗口关闭的实时通知"仍缺 | WS1 时间线内核、@draftlink/quality | **B1**（只需要"到期事件"这一项） | @draftlink/kernel | in-progress |
| **G-30** | **`RepairNotice.rule` 曾用 `&'static str` 导致无法 `Deserialize`**（**已修复**）：serde 对 `&'static str` 字段需要 `'de: 'static`，不成立 ⇒ 含 `RepairNotice` 的 `TimelineStore`/`ApplyOutcome` 全部无法反序列化，而"修复项要跨进程送到 UI"正是它的用途。已改为 `String` 并补 `RepairNotice::new` / `::with_diff` 构造器 | ~~编译阻塞 + 无法跨进程传输修复项~~ | — | **已关闭（阶段 0）** | @draftlink/kernel | **closed** |
| **G-31** | **`docs/process/private-delivery.md` 与 `docs/postmortems/` 目录不存在**，但流程文档已引用其位置 | 引用指向不存在的文件，读者会以为"文档丢了"而不是"还没写" | @draftlink/quality、@draftlink/release | 与 G-22 / G-21 同步关闭（**B4 前 / B1 前**） | @draftlink/quality | open |
| **G-32** | **本机验证用的是 stable 1.98.1，不是 `rust-toolchain.toml` 锁定的 1.83.0**：1.83.0 的 `rustc` 组件在本机慢链路上**反复下载失败**（多次 `component download failed ... operation timed out`，rustup 保留 `.partial` 续传但始终未完成），因此 `cargo +1.83.0` 不可用；本轮 check/clippy/fmt/test 全部用 `+stable-x86_64-pc-windows-msvc` 完成 | **验证结论仍然有效**（1.98 比 1.83 严格，能过 1.98 的 `-D warnings` 与全部测试，1.83 更不会失败），但"锁定版本可复现"这条还没在本机兑现；且 `cargo fmt` 在 1.83/1.98 之间存在**一处风格差异**（`=> return Err(...)` 的花括号），已就地改成两版本一致的写法（见 `crates/jianying/src/projector.rs` 的相关注释） | 三端构建一致性、发布可复现性 | **B0 前**（在能联网的环境把 1.83.0 装齐并复跑一次门禁） | @draftlink/devops | open |
| **G-33** | **本机 `~/.cargo/bin` 不在 `PATH` 上**（Rust 早就装了，但命令找不到，一度被误判为"无 Rust 工具链"） | 新机器/新 shell 上会重复踩这个坑，表现为"明明装了却说没有 cargo"。`scripts/pin-toolchain.ps1` 已能装工具链，但没有**校验 PATH 是否包含 `~/.cargo/bin`** | 所有本地开发者与自托管 Runner | **B0 前**（给 pin-toolchain 加一步 PATH 校验与提示） | @draftlink/devops | open |
| **G-34** | **`draftlink-crdt` 仍是"提前存在但没人用"的代码**（`VersionVector` + 时钟纯函数 + 诊断流，共 4 个模块）。裁决（C1）说它该收窄为"传输层需要的时钟工具"，若最终只剩纯函数应并入 `draftlink-sync`（需 ADR） | 一个没有人依赖的 crate 会让"状态真相源唯一"这条纪律在依赖图上出现噪音；也让 `cargo test` 跑了一堆与产品路径无关的东西 | @draftlink/kernel、@draftlink/platform | **B1**（断线重连"只补发缺失"时首次真正需要 `VersionVector`；届时要么用起来，要么走 ADR 并入 sync） | @draftlink/kernel | open |
| **G-35** | ~~**L3 判定层仍有 4 条断言未实现**~~ → **已关闭（B0）**：`ClientSession` 落地后，`pending_intents` / `acked_intents` / `rejected_intents` / `offline_ops_created` / `offline_ops_merged` 全部成为真实判定。**8 组用例 100% 可判定**，`unsupported_assertions_are_listed_not_skipped` 现在精确断言"清单必须为空" | ~~S0-05 / S0-06 不能整体当门禁判据~~ → 8 组全部是判据。**⚠️ 后续修正（见 G-57）**：这 5 条断言确实"可判定"（不再返回 unsupported），但其中 3 条（`pending_intents` / `acked_intents` / `rejected_intents`）的**取值来源**是 L3 夹具的"照单全收"，而不是服务端 `ClientRoom::push` 的裁决 —— 也就是说它们对"服务端接受了哪些 op"这一类缺陷**结构性失明**（B-44 就住在那一层）。关闭这条缺口时把"可判定"当成了"有效"，这两件事在 G-57 里被分开了 | — | **已关闭（B0）** | @draftlink/platform | **closed** |
| **G-36** | **`ClientSession` 的本地 opId 可能与已确认的 op 撞键**（**已修复**，记下现象）：会话在收到任何远端 op **之前**就构造好了，它的 `observed` 是空的，于是本地时钟从 `(lamport 1, seq 1)` 起；而作者自己的第一条 op 也可能正是 `(lamport 1, seq 1)`。两者撞键 ⇒ 本地编辑被幂等层判 `Duplicate` **静默丢弃**（症状："我操作了，没反应"，且没有任何提示） | ~~本地编辑无提示地消失~~ → 修法：`ClientSession::local` 主动跳过已占用的键（`try_local` 最多重试 64 次），真到用尽则返回**显式错误**让调用方处理，而不是继续造一条会被吞掉的 op。回归测试 `local_edit_never_collides_with_an_already_confirmed_op` | @draftlink/kernel、@draftlink/platform | **已关闭（B0）** | @draftlink/platform | **closed** |
| **G-37** | **`ClientSession::apply_remote` 的 `status` 语义容易被误读**：它返回的是**已确认内核**的处置。乐观编辑时，服务端回声在已确认侧会看到 `Duplicate`（幂等命中）——这是正确行为，但"Duplicate"这个词很容易被上层误读成"这条没生效"。会话层面的"是否已被服务端接受"要看 `RemoteOutcome::confirmed`。**本轮（B-44）之后这条更要紧**：修好之后"效果与既有状态相同"的 op 也走 `Duplicate` 并会被回复成已接受 —— 于是 `Duplicate` **同时**表示三件事（同一条 op 重复投递 / LWW 败者 / 重复删除），上层绝不能用它当"失败"的同义词（另见 G-55：这三件事在界面上需要不同的措辞） | 上层若按 `status` 判断"编辑成功了吗"，会对**每一条**乐观编辑都得出"失败"的结论 | @draftlink/client、@draftlink/platform | **B1 前**（UI 接入时把口径写进 IPC 契约表，并在 `apps/desktop` 的类型层做一次强制区分） | @draftlink/platform | open |
| **G-38** | **`crates/sync` 的 `PresenceChannel` 未实现**（`PresenceFrame` / `Cursor` 的消息类型已就位，但没有广播通道与 20fps 预算控制） | 光标与"谁在看哪段"不可用；WS2-03 判据无法验证。**不影响正确性**（presence 不落库、不参与收敛），只影响协同体验 | WS5 客户端外壳、@draftlink/client | **B1**（WS2-03） | @draftlink/client | open |
| **G-39** | ~~**真实网络端点与持久化**~~ → **已关闭（B0）**：①**服务端持久化已实现**（`crates/server/src/storage.rs`：`Storage` trait + `FileStorage` + `PersistentRoom`）—— 权威 op 流 append-only 落盘为 `ops.ndjson`、房间元数据原子写为 `room.json`、启动时按审计**重放**重建权威状态。这是 §5.3 取证链路的**必需**一环：只有客户端记了 op 的话，"服务端裁决过的顺序"（判定谁的操作被 LWW 丢掉的唯一依据）在服务端重启后就没了。②**op 的落盘/传输形状统一到 `draftlink_sync::op_json`**（原先 `apps/desktop` 有一份、即将在 server 再写一份）—— 服务端写的客户端必须读得出。~~**仍未做**：真实网络端点~~ → **已关闭（B0）**：新增 `crates/sync/src/net.rs` —— **真实 TCP 端点**（阻塞式 `std::net`，与全仓同步 `Transport` 天然匹配），自带帧格式（`tag:1` + `payload_len:4` BE + `prost` 载荷）、长度上限、坏帧终止；客户端 `TcpTransport` 一问一答，服务端 `serve` 每连接一线程 + **每请求**加锁。**12 个判据真的过 socket**（服务端在另一线程 + 真实端口）：单 op 往返逐字段不变、两客户端两条连接共享一房间、**三端过 TCP 收敛**、帧往返/长度上限/未知标签/截断/标签错位/对端正常关闭/坏帧终止。**仍未做**：多房间/多副本的服务端调度（当前 `serve` 一个 listener 一个房间），以及认证授权（新登记 G-52） | ~~服务端不具备生产可用性；审计不可回放；跨进程/跨机器不可用~~ → 权威审计可持久化并重放，**且已能跨进程/跨机器真实通信**（TCP 端点 + 12 个真过 socket 的判据） | — | — | **已关闭（B0）** | @draftlink/platform | **closed** |
| **G-46** | **`FileStorage::load_meta` 的字段解析是手写的**：`room.json` 的每个字段都用 `Json::get(...)` 逐个取，缺一个就报错。它**正确但冗长**，且新增工程字段时要改两处（`save_meta` 与 `load_meta_impl`） | 将来工程设置字段变多时（B1 可能加"默认代理规格""时间码基准"等），两处不同步会让"存了读不出"。**处置方向**：等 `serde` 派生在 `Json` 上有对应物，或把元数据也改成**由 op 表达**（工程级属性走变更单） | @draftlink/platform | **B1**（与工程级属性契约变更一起做） | @draftlink/platform | open |
| **G-42** | **`apps/desktop` 的 `ShellCluster` 是"内存纵切骨架"，不是真实多进程客户端**：它把房间、链路、外壳捆在一个进程里，`edit()` 用直接调用模拟"服务端广播" | 它**足以验证语义**（三端收敛、修复可见、离线不丢、乐观意图），但**验证不了**跨进程序列化、真实网络时序、进程崩溃恢复。这三件事是 B1 的范围 | WS5 客户端外壳、@draftlink/client | **B1**（与 G-39/G-41 同批） | @draftlink/client | open |
| **G-52** | **TCP 端点没有认证与授权**：`crates/sync/src/net.rs` 的帧里只有客户端**自报**的 `room_id` 与 `actor`，没有身份凭证、没有房间权限检查。任何能连上端口的人都可以冒充任意 actor 推 op、读取任意房间的全部 op 流 | **跨机器可用**与**可暴露在网络上**是两件事。本阶段（B1）的目标是"三人协同跑通"，房间权限属 WS2-04 的角色模型，因此这里是**刻意的**缺口而不是疏漏；但它是一条硬使用纪律：**只能绑回环地址**（`serve` 接收调用方建好的 `TcpListener`，绑哪个地址必须显式出现在调用点 —— 不能藏在默认值里）。绑 `0.0.0.0` 等于把一个无认证写入端口暴露给整个网络 | WS2 协同运行时、B4 私有化交付 | **B1→B4**（角色模型 WS2-04 落地时补身份；B4 私有化交付前必须有传输层加密或明确的内网假设） | @draftlink/platform | open |
| **G-54** | **一次性全量补发没有分页/快照，帧上限是一个会撞到的天花板**（**本轮由真实网络长跑实测**）：`ClientRoom::join` 的 `recent_ops` 是"客户端 `have` 之外的全部 op"，装进**一个**帧；而 `MAX_FRAME_BYTES` = 16 MiB 是硬上限（不设上限的话一个坏前缀就能让对端 OOM）。实测（真实线格式，二分到 1 条精度）：**132,364 条 op 的补发帧 = 16,777,278 字节**（132,363 条 = 16,777,151 字节仍在限内），每条约 125–127 字节。按"三人 5 轮/秒 = 15 条编辑/秒"计，约 **147 分钟**后一次重连补发就会撞线 —— 而"B1 = 三人 1 小时"天生要往这个方向走。**为什么以前看不见**：`soak` 跑进程内（没有帧可言），`net_persistence` 只跑几轮（op 太少），`have`/`pull` 的判据都在小规模上。**处置方向**（都不是小改动，故登记而不是随手补）：①补发**分页**（协议要加 `page_token`/`limit`，属契约变更 → CHG 单）；②`join` 改送**快照 + 尾部 op**（`JoinRoomResponse.snapshot` 字段已经存在，但当前只装工程设置，装"时间线快照"是语义扩展，同样要 CHG 单）；③给 `have` 设上界并显式分页。**在关闭之前有一条硬纪律**：这条天花板必须由判据持续守着（本轮的二分实测判据就是它），否则下一次改动会让它悄悄变低 | 长会话（>2 小时量级）的重连会**必然失败**：客户端补不到历史、服务端报帧过长 ⇒ 用户看到"重连之后项目空了"。当前规模（B1 的一小时）尚在限内，因此不是 P0，但它是一条**已知会到期**的约束 | WS2 协同运行时、@draftlink/protocol、B4 长会话部署 | **B1→B2**（与"补发分页/快照"的契约变更一起做；变更单编号 CHG-2026-001 已预留） | @draftlink/platform | open |
| **G-55** | **"效果与既有状态相同"的编辑现在能被确认，但**没有可见的修复记录****（**由 B-44 的修法暴露出来**）：B-44 修好之后，同字段竞争的败者与重复删除会被回复成"已接受"（pending 正常清零），但 `PushOutcome.statuses` 里的 `OpStatus::Duplicate`（"服务端裁决为：想做的是已经做过的事"）**没有随线格式回到客户端** —— `PushOpsResponse` 只有 `accepted`（id 列表）与 `repairs`。于是用户看到的是"我这次编辑被确认了，但画面上什么都没变"，而 §1.2「修复必须可见」要求的是一句明确的"这条编辑被更新的写入覆盖了"。**注意这一条与 B-44 的关系**：修 B-44 解决的是"**永远卡在未确认**"（更糟），但**没有**解决"确认了却不知道为什么没生效"。**处置方向**：`PushOpsResponse` 增加逐条状态（或让 LWW 败者产出一条 `RepairNotice`），属**契约变更** → 必须走变更单 | LWW 败者/重复删除的用户体验是"编辑消失且无解释"；取证包里有服务端审计（含状态），但界面上没有。这一条**不影响正确性**（状态是收敛的），影响的是手册 §1.2 的可见性纪律 | WS2 协同运行时、WS5 客户端外壳、@draftlink/protocol | **B1→B2**（与 G-54 同批走 CHG-2026-001） | @draftlink/platform | open |
| **G-56** | **工程级属性写入会被判 `Rejected` 并进暂缓队列，且**永远不会推进** ⇒ 该意图永远不清零**（**本轮读代码时发现，尚未造判据**）：`apply_set_property` 对 `target_id == project_id` 的写入刻意不生效（阶段 0 的工程设置变更属契约级），但返回的是 `OpStatus::Rejected`。而 `TimelineStore::apply` 把**所有** `Rejected` 都当成"目标还不存在 ⇒ 可重试"，于是撤回 `seen` 并放进 `deferred`；`drain_deferred` 每轮重试、每轮再被拒 —— **永久循环**，服务端永远不回复接受，客户端 `pending` 永远不为 0。B-26 的修法让"一直在等"这件事**可见**（`op_pending_missing_target`），所以它不是静默的；但它把"**目标缺失（会解决）**"与"**这条规则永远不成立（不会解决）**"混成了一个状态。**为什么值得登记**：B0 的判据是"剪辑师能剪完一条 3 分钟片子"，而"改工程帧率"正是他会做的事 —— 结果是一个永远转圈的未确认意图。**处置方向**：内核需要一个"**终局拒绝**"状态（与"暂缓"分开），或让工程级属性走契约变更后真正生效 | 工程级属性（帧率/分辨率/色彩空间）的编辑会永久停在未确认；用户看到"改了没反应 + 一直在等"。**不是数据丢失**（没有状态被改坏），是可见性与零阻塞的问题 | WS1 时间线内核、WS5 客户端外壳、@draftlink/kernel | **B1**（先补一条判据把它钉住，再决定"终局拒绝"状态怎么表达 —— 可能触及契约） | @draftlink/kernel | open |
| **G-57** | ~~**L3 的服务端副本曾是裸 `TimelineStore`，且意图记账被"服务端回声"路径提前清空 ⇒ "服务端接受了哪些 op" 在 L3 结构性不可见**~~ → **已关闭（B1）**，两半都修好了：<br>**前半**：① 服务端副本改成**真的 `ClientRoom`**，全部实例逐条走 `ClientRoom::push`（"接受哪些 / 拒绝哪些 / 幂等怎么回"这套策略正是 B-44 的藏身处，以前整层不在覆盖面上）；② "服务端接受了哪些"改由**响应**决定（`PushOpsResponse.accepted`）而不是 `seen` —— 客户端能观察到的事实只有响应；③ 增加**重试到不动点**（真实客户端会反复重推未确认的 op，只看第一次投递会把"先暂缓、依赖补上后重放成功"误判成"被拒绝"）；④ 补回缺失的 op 只取**服务端真的生效过**的那些（`Applied`，与 `ClientRoom::pull` 一致）；⑤ 服务端的 `duplicates_skipped` 也记账了。<br>**后半（意图记账与服务端回复对齐）**：⑥ 本人的 op 在交付阶段**不再**走 `ClientSession::apply_remote`（那个方法的语义是"服务端已确认"，会**无条件**把该 op 从待确认队列摘掉 —— 本地编辑自己把自己确认了，B-24 的同一条纪律），改为**状态照旧回放 + 意图记账只认服务端回复**；⑦ 为此补上了 `acknowledge` 的**对称面** `ClientSession::refuse_intent`（"移出待确认队列 + 记下可见原因"一次做完）—— 此前这两步散在调用点（外壳自己 `pending.retain(..)` 再 push 明细），而**散开的记账迟早会漏一半**（B-40 就是这么来的），现在外壳与驱动都走它；⑧ "没被接受但也没有原因"这一类**故意什么都不做**，让它留在 pending —— 那正是 B-44 的客户端症状，而它必须如实出现在 `pending_intents` 里。<br>**验收**：`S2-06`（LWW 败者）**验过会红** —— 把 B-44 的修法退回"只认曾经生效过的 op"之后，alice 的 `acked_intents` 当场读成 0（期望 1）。**21 组已有用例的期望值一条没改** | ~~L3 的五条意图断言里有三条对服务端裁决失明；B-44 在 L3 无守卫~~ → 三条断言现在**只认服务端回复**，B-44 在 L1 / 三端 cluster / L3 / L5 四层都有守卫 | WS2 协同运行时、@draftlink/quality、L3 判定层 | **已关闭（B1）** | @draftlink/quality | **closed** |
| **G-53** | ~~**多房间服务端没有空闲房间回收**~~ → **已关闭（B0）**：新增 `crates/server/src/registry/`（`RoomDirectory` + `LoadedRoom` + `EvictionPolicy` + `serve_directory`）。①**房间可以从磁盘重建** —— 这是回收的前提，而它上一轮才被证明（B-41 的 `net_persistence`）；②**空闲回收按逻辑步**（不是墙钟，因此判据确定、不 flaky），阈值与"是否启用"都可配；③**`open` 计数一票否决**（正在被请求使用的房间不得放掉），且计数是**连接级**并由 RAII 归还（见 B-43）；④**room_id 不参与路径构造** —— 目录名是固定格式序号 `room-NNNNNN`，room_id 只记在 `room.json` 里，启动时扫描建索引。于是客户端自报的任意字符串（`../../escape`、`a/b/c`）**没有路径穿越入口**（有专门判据）；⑤`max_rooms` 上限仍然生效（回收不是"不设上限"的替代品）。**8 条判据**，核心那一条是**"回收前后权威指纹逐字节相同"** —— 回收本身平凡，难的是删了之后还能等价重建 | ~~长期运行的服务端会停在 max_rooms 上、需要重启才能腾房间~~ → 内存可回收，且回收**不丢状态**（盘上是真相） | WS2 协同运行时、B4 私有化交付 | **已关闭（B0）** | @draftlink/platform | **closed** |

## 3.2 验证实况（阶段 0 · 真实执行记录）

> 这一节存在的意义：把"验证过"与"看起来验证过"分开。
> 下面每一条都是**实际跑出来的**，不是推断。

### 环境（本次实测）

| 项 | 值 | 备注 |
|---|---|---|
| Rust | `stable-x86_64-pc-windows-msvc`（1.98.1） | **注意**：项目 `rust-toolchain.toml` 锁定 1.83.0，但本机 1.83.0 的 `rustc` 组件多次下载失败（慢链路超时），暂时用 stable 完成验证；见 G-32 |
| MSVC | VS Build Tools 2022 + Windows SDK 22621/26100 | 本次新装（原机无任何链接器） |
| protoc | 29.6（winget，`Google.Protobuf`） | 路径：`%LOCALAPPDATA%\Microsoft\WinGet\Packages\Google.Protobuf_*\bin\protoc.exe` |
| 本机特殊配置 | `~/.cargo/bin` **不在 PATH** | 需显式加入；这是环境事实，已记入本节 |
| **编辑 JSON 用例的两种工具坑**（本轮各踩一次，都当场判红） | ① **`write`/`edit` 工具的参数是 JSON**：在它的 `content` 里写 `\n` 会被解码成**真换行**，而 JSON 字符串里不允许裸换行 —— 结果是文件语法错误。要往文件里写**两个字符** `\` `n`，必须写成 `\\n`。② **JSON 字符串里的 ASCII 双引号必须转义**：中文正文里顺手写的 `"服务端回声"` 会**提前结束字符串**，报错信息是"期望 `,` 或 `}`，实际 `<某个汉字>`" —— 看起来像编码问题，其实是引号没转义。**纪律**：这两处一律用 `「」` 代替 ASCII 引号，换行分隔符改用 `<br>`（markdown）或干脆不用换行。它们被记在这里的理由与 PowerShell 那条一样：**踩过一次的错误，如果不写下来，下一轮还会踩** |

### 门禁结果（`cargo +stable-x86_64-pc-windows-msvc`，工作目录 `DraftLink`）

| 门禁 | 命令 | 结果 |
|---|---|---|
| 编译 | `cargo check --workspace --all-targets` | **exit 0** |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` | **exit 0**（零警告） |
| 格式 | `cargo fmt --all -- --check` | **exit 0** |
| 测试 | `cargo test --workspace` | **exit 0**，共 **329** 个测试全过（本轮由 328 → 329）：model 5 单元 + 33 集成 + 12 属性；jianying 24；media 24；**desktop 77（外壳 + 纵切骨架端到端 + 工程文件 + 崩溃恢复 + 自动保存策略 + 投影出口 + 取证包 13 + SHA-256 4 + zip 5 + 溯源 7）**；**sync 102（原 33 + 5 紧凑 JSON + 22 线格式 + 8 按字节传输 + 10 三人协同 + 12 真实 TCP + 5 浸泡 + 9 多房间 + 1 同字段竞争 + 1 拒绝记账单一路径）**；**server 15（7 持久化 + 8 房间目录与回收）+ 5（网络×持久化端到端）+ 13（L3 时序回放驱动，**22 组用例 100% 可判定**）+ 8（真实网络长跑；另有 1 条 `#[ignore]` 的小时级长跑）**；simclient 11 |
| **UI 门禁实况** | `pnpm --filter @draftlink/ui run typecheck` / `run test` / `run build` | **三项全绿**：typecheck **0 错**；test **49 passed / 0 failed**；build 产出 `dist/index.html` + `assets/index-*.js`（171.4 kB，gzip 55.9 kB）。**首次运行即判出 9 条失败，其中 2 个是真实缺陷**（B-29 帧率单位写反、B-30 负分母被拒），另有 B-31（`den` 用 `number` 静默丢精度）由修 B-29 时反查发现 |
| **Tauri 接线实况** | `cargo build -p draftlink-desktop --bin draftlink-desktop` | **exit 0**：tauri v2.11.6 + webview2-com，产出 **14,272,512 字节**可执行文件（18.9s）。20 条命令 + `manage(Mutex<ShellState>)` + 自动保存后台线程全部编译进 handler。**注意**：构建通过 ≠ 窗口可用，见 G-48 |
| L3 回放实况 | `cargo test -p draftlink-server --test timeline_scenarios` | **exit 0**，13 个测试：**22 组用例 100% 可判定**，未支持路径 **0** 条。**本轮新增两组**：`S2-05`（并发删除同一片段 ⇒ 上一轮当场判出 B-45：各副本 `deleted:alice` vs `deleted:bob` 不收敛）与 `S2-06`（迟到的旧写入 = LWW 败者 ⇒ 本轮成为 B-44 在 L3 的守卫，验过会红）。驱动器两轮实质改造的说明见下方"L3 驱动改造实况"；**21 组已有用例的期望值一条没改** | — |
| 服务端持久化实况 | `cargo test -p draftlink-server --lib` | **exit 0**，7 个测试：重启后权威状态逐字节相同、加载后审计可回放、只有被接受的 op 落盘、append-only + 行式、坏行报错不跳过、非整数帧率精确往返、全新目录当作空房间 |
| **B0 出口实况** | `cargo test -p draftlink-desktop` | **exit 0**，**一条端到端判据** `a_whole_edit_session_records_reloads_and_exports` 串起四条通路：编辑（5 条 op，含移动与裁剪）→ 服务端确认（pending 归零）→ 恢复日志有 5 条 → 导出草稿（3 个片段 + 版本戳）→ 保存并截断 → **重开后指纹逐字节相同且不再误报可恢复** → 再导一次（幂等）。另有 6 条投影出口的独立判据（缺素材报错点名片段、删除的片段不要求素材、字节级确定性、目录不存在报错而不自动创建） |
| **取证包规范实况** | `cargo test -p draftlink-desktop --lib evidence_bundle` | **exit 0**，**24 个测试**逐条对应 `docs/process/evidence-pack.md`：规范 §2.2 的 11 个文件一个不少、`SHA256SUMS` 覆盖除自己外全部 10 个文件（**测试扮演接收方把 zip 解回来逐条校验 sha256**）、`ops.ndjson` 一行一条且必备字段齐全、同输入**逐字节**可复现、溯源缺失显式降级为 `unknown` 且计数进 manifest、单机写 `not_applicable`、无快照显式说明。zip/CRC-32 与 SHA-256 用**外部权威向量**钉住（CRC-32 `"123456789" → 0xCBF43926`；SHA-256 FIPS 180-4/NIST 10 条含 55/56/64/100 万字节边界） |
| 同步层实况 | `cargo test -p draftlink-sync` | **exit 0**，17 个测试：断线不丢 / 重连保序 / 重复幂等 / 乱序收敛 / 离线 100% 合并 / 拒绝可见 / 撞键自检 / 审计可回放 |
| 纵切骨架实况 | `cargo test -p draftlink-desktop` | **exit 0**，30 个测试：手册 §1.4 的三条端到端判据（两客户端互见且三端收敛、重叠修复两端可见、离线编辑保持待确认且本地可见）+ 工程文件往返（关闭再打开逐字节相同）+ 坏文件不污染当前状态 + 取证包文本确定性 |
| 生成物一致性 | `node scripts/check-codegen-consistency.mjs` | **exit 0**（PASS 5 · WARN 0 · FAIL 0） |
| **线格式实况** | `cargo test -p draftlink-sync` | **exit 0**，**22 + 8 = 30 个新判据**：七种 op 变体逐一**字节级**往返、非整数帧率（`100100/3` 微秒）精确保住、`derived`/三个决胜时钟**不被凭空造出**、空串⇄`None`（K-02）四方向、未知 `TrackKind`/`DeletePolicy` 一律**报错而不取默认值**、缺失必填嵌套消息报错、垃圾字节拒绝解析、`RepairNotice` 按 proto 命名（K-07）；`WireLink` 把**同一批协同判据换个传输重跑**（重复幂等、断线暂存后补投、乱序收敛、`have` 集合不折叠成 max(seq)），并用 `bytes_sent > 0` 证明字节真的产生了、`codec_failures == 0` 证明失败信号没被静默吞掉 |
| **三人协同实况（B1 前置）** | `cargo test -p draftlink-sync` | **exit 0**，**9 个新判据**（`wire_link::cluster`）跑的是"**共享一个 `TransportHub` 后端 + 每条链路独立故障注入 + 所有消息过 `prost` 编解码**"。三条主断言逐词对应 B1 判据：**收敛**（三端指纹相同）、**零丢失**（三端已确认 op 数相同且都看得到对方片段）、**零阻塞**（pending/rejected 全为 0）；另覆盖**三种到达顺序得到同一终态**（VS-02）、**带洞 `have` 必须补回 seq=2**（B-23 的三端形态）、**三类编辑（移动/裁剪/删除）并发**、**断线重连零丢失**、**重复投递只生效一次**。**夹具自检先于全部主判据**：断言"跨端可见性"（alice 推的 bob 能拉到）——因为"看起来共享"与"真的共享"只差一次 `clone()`，而那正是 B-35 | — |
| **真实网络实况（G-39 关闭）** | `cargo test -p draftlink-sync` | **exit 0**，**12 个判据真的过 socket**（`net::tests`）：服务端跑在**另一个线程**、绑定**真实端口**（`127.0.0.1:0` 由内核分配），客户端用 `TcpTransport` 真的连上去收发帧。覆盖面：①**单 op 过 socket 往返逐字段不变**（含除不尽的一帧 `100100/3` 微秒）；②**两个客户端两条独立连接共享一个房间**（bob 在**自己的连接**上拉到 alice 的 op）；③**三端过 TCP 收敛**（三条断言仍逐词对应 B1 的收敛/零丢失/零阻塞）；④帧解析层的失败模式：长度上限（4 GiB 前缀必须被拒，否则一个坏前缀就能让对端 OOM）、未知标签（必须报错，默认成某类型会解出"看似合法的错东西"）、截断帧、响应标签错位、对端正常关闭视为正常结束、坏帧终止连接而不"跳过重同步"（帧无边界，跳过只会错位） | — |
| **长跑（浸泡）实况** | `cargo test -p draftlink-sync soak` | **exit 0**，**5 个判据**在 200 轮 × 3 人（600 条编辑）下运行，**秒级完成**：①**明细容器有界**（当场判出 B-39 的 10 倍线性增长）；②**拒绝明细有上界且累计计数不受裁剪影响**；③**opId 长跑后仍唯一**（600 条 op 无重复 `(actor, seq)`、lamport 单调不减）；④**几百轮后三端仍收敛**（每 50 轮检查一次，一旦分叉就当场失败而不是等最后）+ 零阻塞 + 每条改动都在时间线里；⑤**反复断线重连**（8 个周期）之后零丢失。**这不是 L5**：L5 是真实墙钟数小时；本组是"L5 里可判定的那部分"（资源有界、时钟单调、收敛不退化）提前进每轮门禁 —— 真实墙钟长跑仍需人跑 | — |
| **多房间调度实况** | `cargo test -p draftlink-sync multi_room` | **exit 0**，**9 个判据**。**这条路上没有契约变更**：`room_id` 本来就在三对请求里（阶段 0 起），早先的实现拿到了却**忽略** —— 缺口不在契约，在实现。覆盖面：①**房间隔离**（room-a 推的 op，room-b 拉不到；且 room-a 自己看得到，避免"谁都没看到"的假阴性）；②**审计流也隔离**；③**首个 join 按需创建**；④**房间数上限被拒绝且拒绝可见**（没有上界就是"连接即内存增长"= 拒绝服务入口）；⑤`create_on_demand=false` 时未知房间被拒；⑥**真实 socket 上三房间互不串**；⑦**一房间的负载不阻塞另一房间**（多房间相对于"一把大锁"的全部意义）；⑧**路由按帧而非按连接**（同一连接先后服务两个房间，第二帧不得被送到第一个房间 —— 那是最隐蔽的串房形态）；⑨**坏帧只结束那一条连接**（错误隔离） | — |
| **网络×持久化端到端实况** | `cargo test -p draftlink-server --test net_persistence` | **exit 0**，**5 个判据**（新增文件，补的是一条**断掉的链路**）：①**从网络推一条 op → 关掉服务端 → 用同一目录重起 → 它还在**；②**三端各推一条 → 重启 → 重启前后的权威指纹逐字节相同**；③**被拒绝的 op 不得落盘**（否则审计流里出现"从未生效"的记录）；④**内存与磁盘的 op 数一致**（用**增量**口径 —— 夹具的网络建轨 op 也落盘，硬编码绝对值会把正确行为判成缺陷）；⑤**只 join / pull 不得往审计流写任何东西**（权威状态的唯一变更入口是 op，手册 §3 —— 否则"重建出什么"会取决于谁在什么时候连过） | — |
| **真实网络长跑实况（G-14 关闭路径）** | `cargo test -p draftlink-server --test networked_long_run` | **exit 0**，**8 + 1 条判据**。这个文件让**"真的过网络" 与 "真的跑久了" 第一次同时成立**（此前 `soak` 跑进程内、`net_persistence` 只跑几轮）。前 2 条是主判据：**真实 TCP + 真实墙钟**（结束时断言墙钟真的流逝了配置的秒数 —— 若有人把 sleep 换成逻辑推进，它会立刻失败）、三人持续编辑混合编辑（插入/移动/裁剪/删除/属性各占一档，且**只挑活着的片段**做目标）、**每隔若干轮**判一次收敛+零阻塞+零丢失，并且**每段结束都关掉全部连接 → 强制回收 → 重连**。回收那段的判据不是"回收成功了"，而是**一个全新副本（空 `have`）能从服务端重建出与在职者逐字节相同的指纹** —— "删了之后还能等价重建"才是回收成立的前提。后 6 条是编辑计划器的 L1 判据（确定性、只挑活着的片段、五种编辑都出现、空时间线退化为插入、裁剪不短于一帧）。**过程中判出 B-44**（见下）；**并量出新的硬约束 G-54**（全量补发的帧上限） | — |
| **真实墙钟长跑实况（L5，本轮真的跑了一次）** | `DRAFTLINK_L5_SECONDS=90 DRAFTLINK_L5_THROTTLE_MS=200 cargo test -p draftlink-server --test networked_long_run long_run_is_opt_in -- --ignored --nocapture` | **exit 0**，**这不是门禁里的那条**：它真跑了 **93.3 秒墙钟**（`#[ignore]`，时长由环境变量给）。实况：**365 轮 × 3 人 · 生效 1077 条 / 裁决 1097 条（其中 20 条的效果与既有状态相同 —— 正是 B-44 那一类）· 强制回收并重载 4 次 · 房间数 1 · 逻辑步 2227**；三端各自 **已确认 365 / 待确认 0 / 被拒 0 / 离线创建 0 / 离线合并 0**，且每段结束时都判定过"收敛 + 零阻塞 + 零丢失 + 全新副本能等价重建"。**仍未做**：一小时级的一次（同一命令把 `DRAFTLINK_L5_SECONDS` 改成 3600 即可；它需要人/定时任务，因此不进门禁） | — |
| **全量补发帧上限实况** | `cargo test -p draftlink-server --test networked_long_run full_backfill` | **exit 0**，**实测撞线档位 = 132,364 条 op**。方法值得记：`recent_ops` 是 `repeated Op`，prost 对它的编码是**逐条拼接**（标签 + 长度前缀 + 载荷），因此"n 条的响应"= 空响应 + 前 n 条各自的开销 —— 逐条量出长度做**前缀和**，二分查撞线档位就是 O(1)。**但"看起来显然"的等式必须被真实编码钉住**：判据先用 6 个条数（0/1/17/1000/2000/7777）把前缀和模型与真实 `encode` 逐字节对齐，**再在撞线点本身（十万量级）做一次真实编码确认**（132,363 条 = 16,777,151 字节仍在 16 MiB 内，132,364 条 = 16,777,278 字节已超）。判据同时断言这个天花板**不得低于"一小时三人协同"的编辑量**（15 条/秒 ⇒ 5.4 万条）—— 否则不是"天花板很远"而是"现在就用不了"。按 15 条/秒计，约 **147 分钟**后一次重连补发会撞线 | — |
| **并发删除与墓碑实况（B-45 关闭）** | `cargo test -p draftlink-model --test convergence` + `--test properties` + `cargo test -p draftlink-server --test timeline_scenarios` | **exit 0**。**这一条是"加用例"而不是"改实现"抓出来的**：新增 `S2-05`（并发删除同一片段）后，驱动当场报 **各副本不收敛** —— `[@server] deleted:alice` / `[alice] deleted:alice` / `[bob] deleted:bob`。根因是 `apply_delete` 的"先到者赢"，于是**墓碑的记名人取决于到达顺序**，而它在状态指纹里（B-45）。修法：墓碑单调、元数据走 LWW（与 `place_clock`/`cut_clock`/属性写入同一惯用法）。判据四层且**都验过会红**（把修法退回"先到者赢"后，`S2-05` 报"各副本必须逐字段收敛"、L1 报"两种到达顺序得到不同状态指纹"）：L1 `concurrent_deletes_of_the_same_clip_converge`（含"回收窗口也随胜者确定"——它**不在**指纹里，必须单独断言）、L1 `replayed_delete_is_idempotent_and_not_reported_as_an_overwrite`（反向：同一条 op 重投**不得**报"墓碑被改名"，否则最该安静的那条路径变成噪音源）、L2 属性 `p7_concurrent_deletes_converge_for_any_order`、L3 `S2-05`（两种到达顺序 + 三端一致性 + 两端意图都被确认） | — |
| **L3 驱动改造实况（G-57 关闭）** | `cargo test -p draftlink-server --test timeline_scenarios` | **exit 0**，**22 组用例全过**（本轮 20 → 22：新增 `S2-05` 并发删除、`S2-06` 迟到的旧写入）。驱动做了两轮实质改造：**前半** —— 服务端副本从**裸 `TimelineStore`** 换成**真的 `ClientRoom`**（逐条 `push`），"接受了哪些"改由**响应**决定而不是 `seen`，加了**重试到不动点**与"只补服务端真的生效过的 op"；**后半** —— 本人的 op 在交付阶段**不再**走 `apply_remote`（它的语义是"服务端已确认"，会无条件把 op 从待确认队列摘掉 —— 本地编辑自己把自己确认了，B-24 的同一条纪律），改为**状态照旧回放 + 意图记账只认服务端回复**。为此补上了 `acknowledge` 的对称面 `ClientSession::refuse_intent`（移出队列 + 记可见原因一次做完；外壳原先自己手写这两步，正是 B-40 的成因），外壳与驱动现在都走它。**21 组已有用例的期望值一条没改**。**验收**：`S2-06` 验过会红 —— 退回 B-44 的旧判据后 alice 的 `acked_intents` 读成 0（期望 1）。**确定性验证**：改造后 L3 连跑 20 次、真实网络长跑连跑 5 次，全部通过（两处都不含墙钟依赖的判据，除了 L5 那条**故意**断言墙钟流逝的） | — |
| **房间目录与回收实况** | `cargo test -p draftlink-server --lib registry` | **exit 0**，**8 个判据**（G-53 关闭）。**回收本身平凡，难的是删了之后还能等价重建**，因此核心判据是"**回收前后权威指纹逐字节相同**"。其余：只回收空闲的（`open > 0` 一票否决）、阈值按**逻辑步**（不是墙钟 ⇒ 判据确定不 flaky）、可整体关闭（"全部常驻"的部署）、重开目录时**扫描**盘上元数据恢复房间索引（且扫描**不预加载**内容，启动成本与房间数无关）、**room_id 不参与路径构造**（`../../escape`、`a/b/c` 这类 id 造不出底座之外的目录 —— 路径穿越判据）、同一 room_id 在多次回收重载后**仍只有一个目录**（否则历史会被分散）、`max_rooms` 上限仍生效。过程中判出 B-42（元数据只在 push 后落盘 ⇒ 重启后房间"消失"）与 B-43（`open` 计数层次错 ⇒ 两次请求之间发生完整重载） | — |

### 本轮由"真跑"抓出并修掉的真实缺陷（不是风格问题）

| # | 缺陷 | 后果 | 抓到它的手段 |
|---|---|---|---|
| B-01 | `to_frames_floor` 的单位换算多除/少乘了 1e6 | 29.97fps 下"第几帧"算错 100 万倍 | 单元测试（数值断言） |
| B-02 | `Project::empty` 的帧率构造没折算微秒基准 | 一帧时长错到不可用 | 单元测试 |
| B-03 | `TimelineStore::apply` 用**全房间最大 lamport** 生成 opId | **LWW 判反**：本端新 op 变大，远端更晚的写入被判成旧写入丢弃 | 集成测试 `properties_are_lww_*` |
| B-04 | `apply_trim` 的"是否改动"判据拿**改完之后**的值去比 op 意图值 | 恒为 false ⇒ **正常裁剪静默生效、零记录** | L2 属性 P6（任何状态变化必须可观测） |
| B-05 | `apply_move` 的同类判据问题（含 `place_clock` 未纳入） | 同上 | L2 属性 P6 |
| B-06 | **锚点缺少 LWW**：迟到的旧移动覆盖更新的移动 | 两端状态分歧（`anchor` 一边 `Some("c1")` 一边 `None`） | L2 属性 P1（收敛与到达顺序无关） |
| B-07 | **切点缺少 LWW**：并行裁剪"最后到达者赢" | 两端成片时长不同（差恰好一帧） | L2 属性 P1 |
| B-08 | 目标不存在时 op 被**永久丢弃**（而非暂缓） | 乱序到达下静默丢改动 | L2 属性 P1 |
| B-09 | 自我锚点（锚到自己）被写进状态 | 状态分歧 | L2 属性 P1 |
| B-10 | `drain_deferred` 产生的修复项未回流到 `outcome.repairs` | 状态变了但调用方看不到 | L2 属性 P6 |
| B-11 | jianying `rational_to_micros` 多乘 1e6、且把合法的 0 当非法 | 投影时间码偏 100 万倍 | jianying 单元测试 |
| B-12 | jianying `deterministic_uuid` 按 4 字符切分，产出 37 字符 | 剪映不接受该 id 形状 | jianying 单元测试 |
| B-13 | simclient 在空时间线上抽到 move/trim 直接报错 | 属性测试在部分 seed 上假失败 | simclient 属性测试 |
| B-14 | **定序用"插入时钟"决胜，移动之后不更新** | 被移到轨道**头部**的片段仍被排到最后（S0-08：carol 的移动 LWW 胜出、锚点正确，顺序却是 `[c1, c2, c3]` —— 用户看到"我把它拖到最前面了，它还在最后"）。正确依据是"最后一次放置的时钟"（`place_clock`，缺失时退回 `order_clock`） | L3 用例 S0-08（驱动第一条抓到的真实缺陷） |
| B-15 | **定序只做一次全局拓扑排序，没有 README §2.2–§2.4 的分组** | "锚到轨道端点"不引边，于是"锚到头部的片段"与"某个恰好没有前驱的片段"在就绪集合里地位相同，谁先出取决于决胜键 —— 与"锚到头部就该在最前"的语义相反。修法：`at_head` / `middle` / `at_tail` 三组 + 组内 Kahn + 组优先级拼接 | L3 用例 S0-08 |
| B-16 | **分组闭包不完整**：只按"target 在 at_head 且 before"收，漏了"锚在 at_head 成员**之前**"这一方向 | 被移到头部的片段，它前面的片段仍留在 middle（排到它后面），顺序与用户意图相反。修法：把 `at_head` / `at_tail` 当**成员谓词**取不动点 | L3 用例 S0-08 |
| B-17 | **`middle` 在闭包之前就算好且不重算** | 闭包把成员挪进 head/tail 后，该成员同时留在 middle ⇒ 顺序表出现**重复条目**（实测 `[cA, cB, c1, cA, cB]` ⇒ `sequence_order_changed` 反复触发） | L3 用例 S0-02 |
| B-18 | **用例数据与自身矛盾（两处）**：S0-05 把 bob 的 `duplicates_skipped` 写成 4（列表 6 条、2 个唯一 op ⇒ 应为 5）；S0-08 把 `final_order` 写成 `[c3, c1, c2]`（与同一份 expect 里 c3 锚到轨道头部、README §2.2–§2.4 的推导相矛盾 ⇒ 应为 `[c1, c3, c2]`） | 没有驱动时，这两份文件可以永远互相矛盾；一旦真的回放就会以"内核 bug"的形态爆出来，误导排查方向。已按 README §4 第 4 条改正 `expect` 并在文件 `notes` 里写明原因 | L3 驱动首次全量回放 |
| B-19 | 驱动早期把 `applied_ops` 当"逐副本生效数"并断言各副本相同 | 并发移动同一片段时，LWW 败者不会在**任何**副本上生效，逐副本计数天然不等 ⇒ 断言误报。语义上 `applied_ops` 是"这组 op 里有多少条真的生效了" = **去重并集**；逐副本口径另设 `applied_ops.<actor>` | L3 驱动实现过程中的自检 |
| B-20 | 驱动事后重算 `resolved.*`（在全部 op 应用完之后） | 回收窗口只会关闭，事后重算永远得到"窗口已关" ⇒ S0-07 的 `recycle` 一档**永远测不出来**（断言会被改成 fallback 而没人发现）。修法：每个插入 op 生效**当场**记录解析结果（`ReplicaStats::anchor_trace`） | S0-07 断言失败定位 |
| B-21 | **`ClientSession` 的"合成视图"把 `seen` 一起克隆了** | 待确认的 op 是在**同一个**会话上创建的，它们的键当然已在 `confirmed.seen` 里；往克隆体上重放时每条都被判 `Duplicate` ⇒ **合成视图永远看不到本地未确认的编辑**（用户拖了片段、画面不动）。修法：克隆后清空 `seen`（语义上 `seen` 属于"已确认"那一侧，而 pending 正是尚未进入那一侧的部分） | sync L1 测试 `local_edit_is_visible_immediately_but_stays_pending` |
| B-22 | **`ClientSession` 的本地 opId 与已确认 op 撞键 ⇒ 编辑被静默丢弃** | 会话在收到任何远端 op 之前就构造好，本地时钟从 `(1, seq 1)` 起；作者自己的第一条 op 也可能是 `(1, seq 1)`。撞键后幂等层判 `Duplicate`，**用户什么都看不到**（§5.2 意义上的静默丢改动）。修法：`try_local` 主动跳过已占用的键，用尽则返回显式错误 | sync L1 测试 `local_edit_never_collides_with_an_already_confirmed_op`（编号同 G-36） |
| B-23 | **`JoinRoomRequest.have` 用"每个 actor 的最大时钟"表达** | 乱序到达时客户端可能见过 `seq=3` 却从未见过 `seq=2`（内核会暂缓后者），"最大值"会让服务端认为 `seq=1..3` 都已送达 ⇒ **seq=2 永不补发、永久丢失**。修法：`have` 改成 `(actor, seq)` 的**显式集合**（`Vec<OpKey>`），与内核 `DedupSet` 用显式集合而非 `max(seq)` 是同一个理由 | sync L1 测试 `room_join_backfills_only_what_the_client_lacks` |
| B-24 | **`ShellState::apply_op` 走的是"服务端回声"路径** | 对**本地**编辑调用会话的 `apply_remote` 会把 op 从待确认队列**立刻摘掉**（那条路径的语义是"服务端已确认"）。后果：编辑一创建就被标成已确认，`pending_intents` 恒为 0，UI 幽灵态永不出现，"断网改动还在等补发"在界面上彻底消失。修法：本地编辑只做**校验**（在"除本条外的队列 + 已确认"上试投），确认必须等真正的服务端回声 | 桌面端 L1 测试 `local_edit_is_visible_before_confirmation`（跑测试时第一秒就红） |
| B-25 | **纵切骨架的房间缺起始状态** | `ShellCluster` 只把骨架 op `seed` 进各端，**没有推进权威房间** —— 于是房间的指纹是空的（空时间线），`all_converged` 从第一秒就是 false，而"两端看起来一样"会让人误判成"已经收敛了"。修法：起始 op 流同样必须进房间（"op 是唯一修改入口"对初始状态也成立） | 桌面端 L1 测试 `two_clients_see_each_others_edits_and_converge` 的 `fingerprint_report` |
| B-26 | **暂缓中的 op 可能在修复记录里"消失"** | `op_deferred_missing_target` 只在**暂缓那一刻**产出、且只挂在本次 `ApplyOutcome` 上；若那条 op 后来又通过 `drain_deferred` 成功推进，`TimelineStore::repairs` 里就**从来没有过**它被暂缓的记录。更糟的是"依赖永远不到达"的情形：op 既不在 `seen` 里、也没有任何记录，只是永远躺在 `deferred` 里（症状："我改了但一直没生效，也没有任何提示"）。修法：①停滞时产出 `op_pending_missing_target`，为"一直在等"留下**持久痕迹**；②两个规则名分工写进 `deferred_notice` / `still_pending_notice` 并登记进用例 README §1.7 | 新增用例 `S1-05` 断言 `repair.op_deferred_missing_target` 时判出 0；回归测试 `deferred_op_that_never_resolves_leaves_a_visible_trace` |
| B-27 | **驱动的加载器把"替别人撤销"当 schema 错误拒掉了** | 看起来更严格，实际上把一个**必须被验证的内核行为**挡在门外：手册 WS1-05「撤销只能作用于本人」这条纪律，只有在构造出"替别人撤销"的 op 时才验证得了 —— 内核必须**拒绝它并产出可见修复** `undo_actor_mismatch`。加载器该管的是**数据形状**（字段在不在、类型对不对），不是**语义裁决** | 新增用例 `S1-07` 无法加载时暴露；修法见 `crates/server/tests/l3/mod.rs` 的注释 |
| B-28 | **一次"看起来显然"的算术错误（用例侧）** | 新增用例 `S2-04` 最初想把片段裁到 1000 微秒，忘了工程帧率 29.97 下**一帧是 100100/3 ≈ 33366.7 微秒** —— 1000 微秒比一帧还短，规则 `min_one_frame_enforced` 会把它恢复成 1 帧。这类错误不靠"再读一遍代码"发现，只能靠**把期望值真的算一遍** | L3 驱动回放 S2-04 时判出期望与实际不符 |
| B-29 | **前端的帧率单位写反了（帧/秒 ⇄ 秒/帧）** | `packages/ui/src/model/rational.ts` 的 `fromFrames`/`toFrames` 把第二参数当**秒/帧**用（`fromFrames = frames × rate`、`toFrames = a ÷ rate`），而内核 `crates/model/src/time.rs` 的契约是**帧/秒**（`frames_per_second = new` 是裸比值、`frame_duration = 1e6 ÷ rate`，且有专门的单位回归测试钉住）。`layout.ts::pxToFrames` 也重复了同一个错误。**这个缺陷此前一直没暴露，因为两边的夹具是同一种错**：`rational.test.ts` 的 `FPS_2997` 原本是 `makeRational(1001, 30_000)`（自称"每秒帧数"实为"每帧秒数"），测试全绿而真实帧率下换算差 10⁶ 倍。**修法**：按内核契约改正两个函数 + 新增 `frameDurationUsecs`，把夹具改成 `makeRational(30_000, 1001)`，并新增一条**量纲探针**（"1 秒在 29.97fps 下必须是 29 帧，而不是 30000 帧"） | UI 首次 `pnpm run typecheck` 暴露 `microsOf` 未定义（同一次改动里半成品）后，`run test` 判出 5 条期望不符；单位探针随修法一起加入 |
| B-30 | **`makeRational` 拒绝负分母，与同一文件里的用例自相矛盾** | `rational.test.ts` 里 `it('约分到最简形式，分母恒正')` 断言 `makeRational(6, -4) === {num:-3n, den:2n}`（= **规范化**），而紧邻的 `it('den ≤ 0 直接抛错')` 断言 `makeRational(1, -3)` **抛错**。两条不可能同时成立。正解是把 proto 的 `den > 0` 理解为**产出约束**（本模块吐出去的分母必须为正）而不是**入参约束** —— 负分母是同一个数的另一种写法（`-6/-4`、`6/-4`），拒绝它只会逼调用点自己判符号。**修法**：`den < 0` 时分子分母同时取反，仅 `den == 0` 报错（与 `parseRational('-7/2')` 的既有行为自洽） | UI 首次 `run test` 判出 `den ≤ 0` 用例红 |
| B-31 | **`Rational.den` 存成 JS `number` 会静默丢精度** | `types.ts` 把 `num` 声明为 `bigint` 而 `den` 声明为 `number`，注释给的理由是"den 只来自帧率这类小整数"。这个理由是**错的**：`den` 是**运算产物**，`div`/`mul` 会把它变成任意乘积。实测把一个值算成了 **100 倍**（`100100/3` 而非 `1001/30` 量级的中间量），并且因为它**看起来是合法数字**，直到有一条测试真的去比对数值才发现。**修法**：`den` 改为 `bigint`，于是"num 与 den 同类型"成为可被类型检查器强制的不变量（`Number(den)` 这类转换会立刻编译失败） | 修 B-29 时用 `frameDurationUsecs` 的返回值反查发现；`toMicrosF64` 顺手改为"整数商 + 余数"合成以进一步降低大数丢精度 |
| B-32 | **`SHA256SUMS` 漏掉了 `manifest.json`** | 组装时只把 payload 传给校验清单生成函数，于是**接收方第一个要看的文件**不在清单里 —— 而 `manifest.json` 里恰好写着四版本号与文件清单本身。更值得记的是**测试差点也漏过它**：第一版断言用 `entries.len() - 1` 当期望值，等于"顺着实现推期望"；改成从**规范要求的文件名集合**推出期望（10 个文件）后才判出实际只有 9 个。**修法**：调整组装顺序（先算 payload 哈希 → 造 manifest → 清单里 manifest 居首）。`SHA256SUMS` 无法覆盖自己，这是格式固有限制 | `evidence_bundle::tests::sha256sums_verifies_every_payload_file`（扮演接收方解 zip 逐条校验） |
| B-33 | **测试夹具用了"契约不允许的输入形态"，于是四条测试红了而实现是对的** | 新增的线格式往返测试最初拿一个**内部时钟已填充**的 `Clip`（`order_clock`/`place_clock`/`cut_clock`/`start` 都有值）去做整体相等比较。但 wire 契约里**没有**这四个字段（它们是模型内部状态，只在 `apply_*` 时写入、可由 op 流重建），因此"往返保真"这条性质**只在内部字段为空时才对 `Clip` 整体成立**。红的是夹具，不是实现。**处置**：夹具改为只带用户意图字段，另建 `clip_with_internal_state()` 专门钉住"这些字段不被 wire 传输"这件事。**教训**：测试失败时的第一反应不该是"改实现"，而该先问**"我喂进去的输入是契约允许的吗"** —— 夹具比实现更容易写错，而写错的夹具会把人引去改对的东西 | `wire::tests` 的 4 条往返/快照测试 |
| B-34 | **`ClientRoom` 对空工程推"插入片段"会被暂缓，而测试会误读成"线格式丢数据"** | 房间的 `Project` 是空的（没有轨道），直接推 `insert_clip` 时内核判 `op_deferred_missing_target`（"目标此刻不存在，已暂缓"）⇒ `accepted` 为空。表面症状与"编码把 op 弄丢了"一模一样，很容易误判成线格式缺陷。**处置**：夹具改为先用**骨架的引导 op 流**（`SetTrack`）建轨 —— 这同时也是纪律要求的路径（"op 是唯一修改入口"，建轨也不能手改状态）。另有一条附带结论：服务端对**重复**投递会**照样回"已接受"**（`OpStatus::Duplicate` 分支刻意如此，为了客户端能清掉 pending），所以"幂等"的判据必须是**状态只变一次**，而不是"accepted 只有一条" | 定位用的一次性探针（打印 `PushOutcome.statuses`）；修正后的 `duplicate_delivery_is_still_idempotent_over_bytes` |
| B-35 | **三端夹具给每条链路 `clone()` 了一份房间 ⇒ 三个独立服务端** | 新增的三人协同测试原本给三个客户端各建 `InMemoryTransport::connected_to(room.clone())`。看起来是"三条链路接同一个房间"，实际是**三个各自独立的服务端副本**：三端各自把编辑推给自己的副本，谁也不会看到别人。**每一端的单机行为都完全正确**，症状只有"三端永不收敛"——而那个症状可以有一百种解释，极易被误判成收敛缺陷去改内核。**修法**：夹具改为 `TransportHub`（后端**只有一份**，每条链路只是故障注入器），并**配一条夹具自检**：断言"跨端可见性"（alice 推的东西 bob 能拉到）——那才是"真的共享"的判据；"后端审计条数增加了"**不是**（三个独立副本时各自审计**也会**增加，第一版正是如此） | `wire_link::cluster::an_op_pushed_by_one_client_is_visible_to_another`（夹具自检，先于所有主判据） |
| B-36 | **`TransportHub::advance` 把补投请求的 `room_id` 写成了空串 ⇒ 补投的 op 永久丢失（P0）** | 重连补投的路径是"链路 `advance()` 取出暂存 op → 交给后端"。而 `TransportHub::advance` 构造 `PushOpsRequest` 时 `room_id: String::new()`，后端一看 `"" != "room-b1"` 就返回 `RoomMismatch`；**而那批 op 已经被从链路队列里取走了** —— 于是两侧都不存在：链路说"已放出"，服务端说"房间不匹配"，**改动就此永久消失**。更隐蔽的是 `advance` 返回 `SyncResult<usize>`，调用点只取数量（`unwrap_or(0)`）时那个错误完全不可见，只表现为"补投了 0 条"。**修法**：① `Backend` 增加 `room_id()`（默认 `None`；`ClientRoom` 自报），**由后端自报而不是让调用点传** —— 调用点填错正是本缺陷的成因，而把房间 id 复制进 hub 又是第二处真相；未声明时**报错而不猜**。② `advance` 补投失败时把 op **放回暂存队列**（新增 `InMemoryTransport::hold_back`），否则"取出后失败"就是静默丢失。③ 夹具的 `release_held` 不再用 `unwrap_or(0)` 吞错误 | 三人协同的断线重连判据 `offline_client_rejoins_three_way_session_without_loss`（断言 `released >= 1` 时判出 0，再用一次性探针定位到 `RoomMismatch`） |
| B-37 | **TCP 服务端顺序 accept ⇒ 第 2 个客户端永远收不到响应** | 新增的 `net::serve` 第一版是"accept 一条 → 服务到它关闭为止 → 再 accept 下一条"。那在"一问一答之后客户端就断开"的场景下能用，但**真实客户端不会主动断开** —— 它一直挂着等后续消息。于是服务端卡在第一条连接的 `read_frame` 上，第二、三个客户端 `connect` **会成功**（内核完成三次握手并排进 backlog）却**永远收不到响应**。症状是"多人协同时第二个人卡住"，**不报错**，极易被误判成客户端问题。**修法**：每条连接一个线程 | `net::tests::two_clients_over_separate_connections_share_one_room` / `three_clients_over_tcp_converge` 挂死 |
| B-38 | **锁的持有范围等于连接存活期 ⇒ 必然死锁** | 修 B-37 时把 `lock()` 放在了连接线程的**最外层**（先加锁再进 `serve_connection`）。这是**必然死锁**而非偶发：第一条连接的线程拿到锁后会在 `read_frame` 上阻塞等下一条消息，而它**不肯放锁**，于是第二条连接的线程永远拿不到锁。**教训（值得记牢）**：**锁的持有范围必须等于"对共享状态的访问"，不能等于"连接的存活期"** —— 网络 IO 的等待时间可能无限长，绝不能包在锁里；一旦包进去，锁的语义就从"互斥访问"变成了"独占连接"。**修法**：把"处理一帧"抽成 `handle_one_frame`，循环结构改为 读帧（不持锁）→ 拿锁处理一帧 → 放锁 → 写帧（不持锁）。两处坑都写进了 `net.rs` 的模块/函数文档 | 修 B-37 后 `net::` 整组测试挂死；`--test-threads=1` 逐个隔离定位 |
| B-39 | **`ClientSession` 的四个记账容器只增不减，而其中三个的唯一用途是 `.len()`** | 浸泡测试（`soak::session_detail_containers_do_not_grow_without_bound`）实测：`acked` 在 20 轮 → 200 轮时从 20 涨到 **200**（恰好 10 倍，线性）。四处：① `acked: Vec<OpId>` —— **没有任何调用点读过里面的 id**，唯一口径是 `stats().acked`；② `offline_created: BTreeMap<OpKey, Op>` —— 每条离线 op 克隆**整个 op**（含 `Clip`、属性表、锚点，约 400 字节），而唯一用途是 `contains_key`；③ `rejected: Vec<(Op, RepairNotice)>` —— 同时承担"给 UI 展示最近原因"与"一共被拒了多少条"两个职责；④ `offline_acked: BTreeSet` 只增不减。1 小时会话几千次编辑 ⇒ 几千条 `OpId`（每条含 actor 字符串）+ 几千个整 op 克隆，**无界**。**修法**：`acked_count: u64`（计数即可，明细的正确去处是服务端审计流）、`offline_created: BTreeSet<OpKey>`（只留键）+ `offline_created_count`、`rejected` 保留最近 `REJECTED_HISTORY_CAP = 64` 条（且**保住第 0 条**——它最接近根因）+ `rejected_count` 累计不受裁剪影响。**教训**：**"我只是想要个数"的地方不要顺便存下明细** —— 明细会被当成"以后可能要用"的借口留下，然后变成内存事故 | 浸泡测试（200 轮 × 3 人）当场判出 10 倍增长；修完后外壳单测又判出"绕过计数"（见下条） |
| B-40 | **外壳绕过计数直接 `session.rejected.push(..)`** | 修 B-39 把 `rejected` 的长度改成 `rejected_count` 之后，`apps/desktop` 的 `apply_op` 仍在直接 push 明细 ⇒ 明细里有记录而 `sync_status().rejected` 恒为 **0**。这是 B-39 的**同一条成因**在另一个调用点的重演：**只要记账有两条路径，就一定会有一条被漏掉**。**修法**：把 `remember_rejection` 提升为 `pub`，并让外壳走它 —— 记账路径只能有一条 | 外壳单测 `rejected_op_becomes_a_visible_shell_error` 当场判红（`left: 0, right: 1`）**后续加固（第 23 轮）**：当时只是把 `remember_rejection` 放开，而"移出待确认队列"那一步仍留在调用点手写（外壳 `pending.retain(..)` + `remember_rejection(..)`）—— 也就是**两条路径仍然存在，只是这次没漏**。现已合成一条 API `ClientSession::refuse_intent`（移出队列 + 记可见原因一次做完），外壳与 L3 驱动都走它；`apply_remote` 的拒绝分支也改走它 |
| B-41 | **`PersistentRoom` 没实现 `Backend` ⇒ 走网络进来的 op 一条都不落盘** | 两个零件都齐了：`PersistentRoom`（推送即落盘，7 条测试）与 `net::serve`（真实 TCP，12 条测试）。但它们**没有接上** —— 网络层只能服务一个裸的 `ClientRoom`，而 `ClientRoom::push` **不落盘**。后果：**服务端重启之后，权威审计里缺的恰好是所有通过网络提交的编辑**，而那正是 §5.3 取证链路要依赖的东西。**这个缺陷的特点是：两个零件各自的测试全绿，而缺陷确实存在** —— 属于"各自都对、合起来不通"，只有端到端判据能发现。**修法**：为 `PersistentRoom` 实现 `Backend`（`handle_push` 走 `PersistentRoom::push` 而不是 `room.push`；`join`/`pull` 不改权威状态，无需额外落盘），并新增 `crates/server/tests/net_persistence.rs`（5 条）作为这条链路的判据 | 新增的 `net_persistence` 端到端判据（"从网络推一条 → 重启 → 它还在"）。**没有它，这个缺陷会一直活到 B4** |
| B-42 | **房间元数据只在 push 之后落盘 ⇒ "创建了房间但没推过 op"的房间在重启后消失** | 目录扫描靠 `room.json` 里的 `room_id` 建索引（目录名是序号，与 room_id 无关 —— 这是为了防路径穿越）。但 `FileStorage::save_meta` **只在 `PersistentRoom::push` 之后**被调用，因此"建了房间、还没推过任何 op"时盘上没有元数据 ⇒ 重启后**扫不到这个房间**。后果：目录还在、op 流还在，但 room_id 不再被索引 ⇒ 同名房间会被分配**新目录**，旧历史被孤立（用户看到"我的项目空了"）。**修法**：创建/首次加载时立刻 `save_meta`（幂等）。**这也是"回收"能成立的前提** —— 没有元数据就没有索引，没有索引就没法按需重载 | `registry::tests::reopening_the_directory_restores_rooms_from_disk`（判出 `known_count = 0`） |
| B-43 | **`open` 计数放错了层次（请求级 vs 连接级）⇒ 回收会在两次请求之间放掉正在用的房间** | 第一版把 `open` 的增减放在"处理一帧"里（一帧 +1、处理完 -1），于是计数**每次请求结束都回到 0**，`evict_idle` 因此把"刚用过、马上还要再用"的房间判成空闲并放掉。后果**不是数据错误**（放掉是安全的，盘上有 op 流），而是**同一连接上每两次请求之间都发生一次完整重载** —— 与审计流长度成正比的重复工作。**修法**：计数改为**连接级**：一条连接维护"它用过的房间"集合，连接结束时用 RAII（`ConnectionGuard`）统一 -1。**为什么必须用 RAII**：该函数有多个提前返回（对端关闭、读错误、协议错误），漏掉任何一个都会让计数**只增不减** ⇒ 那些房间**从此永远不会被回收**（"回收悄悄失效"：无错误、无日志、内存一直涨） | `registry::tests::only_idle_rooms_are_evicted`（断言"有连接在用的房间不该被放掉"，而计数恒为 0 ⇒ 两个房间都被放掉） |
| B-44 | **服务端只把"曾经生效过"的 op 回复成已接受 ⇒ 同字段竞争的败者永远停在"未确认"（零阻塞失效）** | `ClientRoom::push` 对 `OpStatus::Duplicate` 只认 `self.applied.contains(&op.key())`（"这一条 op 曾经生效过"）。但 `Duplicate` 有**两个**来源，第二个被漏掉了：**这条 op 想做的是已经做过的事** —— 重复删除同一个片段、在同一字段的 LWW 竞争里败给一条更新的写入。它的键**从未进过 `applied`**（状态本来就是它想要的样子，没有任何字段被改写）。于是服务端裁决过了、审计流里也记了，却**不回复接受**，客户端只能把它**永远**留在待确认队列里。用户看到的是"我这次编辑一直没被确认"（§5.2 意义上的静默），而 B1 判据里的"零阻塞"在**真实并发**下直接不成立。**修法**：判据从"曾经生效过"改成"**服务端裁决过**"（`self.store.seen.contains(&op.key())`；`apply` 在处理**之前**就落 `seen`，只有"因目标不存在被暂缓"的那一类会撤回它 —— 因此 `seen` 恰好等于"已裁决"）。**值得单独记的是它为什么能活这么久**：既有的"三类并发编辑"判据让三端对同一片段做**不同类**的编辑（裁剪/移动/删除），而这三类各有独立的决胜时钟（`cut_clock`/`place_clock`/墓碑），谁也压不过谁 ⇒ 三条**全部 `Applied`**。也就是说，那条 `assert_no_blocking` 从来没有在真正的竞争下被检查过 —— 它检查的是"三个人各干各的"，不是"三个人抢同一个字段"。**只有真实网络长跑里"混合编辑 + 同一片段被反复挑中"才走到这条路** | 新增 L1 判据 `a_new_op_whose_effect_was_already_done_is_still_accepted`（并顺带钉住反向：**目标不存在的 op 不得**被回复成已接受，暂缓 ≠ 送达）+ 三端形态 `concurrent_same_field_edits_do_not_leave_anyone_blocked` + `networked_long_run` 的每段三人判定 |
| B-45 | **并发删除同一片段时墓碑"先到者赢" ⇒ 状态按到达顺序发散（P1 级）** | `apply_delete` 原本是 `Some(_) => return Duplicate`：**谁的删除先到，谁的名字就写进墓碑**。两人同时删同一个片段时，实测一端得到 `deleted:alice`、另一端得到 `deleted:bob`。两层后果：① `deleted_by` **在状态指纹里**（`Timeline::state_fingerprint` 的 `deleted:` 字段），于是**状态按到达顺序发散** —— 这直接违反 L2 的 P1（收敛与到达顺序无关）与手册的"顺序 CRDT"承诺；② `deleted_at` 的逻辑时钟是**回收窗口**的开合基准（`resolve_anchor` 用 `deleted lamport + recycle_window_ms`），而它在指纹之外，所以两端还可能对"窗口还开着吗"给出不同答案 ⇒ 对"某个插入能不能找回被删的片段"给出不同结论，即**派生位置分歧**（不是显示差异）。**修法**：墓碑是**单调的**（没有"撤销删除"这个 op），但它的元数据走 **LWW** —— 按逻辑时钟全序 `(lamport, actor, seq)` 取最大者，与 `place_clock` / `cut_clock` / 属性写入同一个惯用法；"墓碑被更新的删除改名"产出新的可见规则 `delete_tombstone_lww_overwrite`（规则名已登记进 `README` §1.7，新增规则是安全的），而**同一条 op 重投仍然静默幂等**（否则最该安静的那条路径会变成噪音源）。**为什么此前无人发现**：20 组已有用例里，每个片段最多被删一次 —— 一条墓碑只有一条写入，谁先到都一样。这是**输入空间**的缺口，不是断言不够强 | 新增 `S2-05`（两种到达顺序 + 三端一致性）、L1 `concurrent_deletes_of_the_same_clip_converge`（含"回收窗口也随胜者确定"与"改名必须可见"两条）、L1 `replayed_delete_is_idempotent_and_not_reported_as_an_overwrite`（反向：重投不得报改名）、L2 属性 `p7_concurrent_deletes_converge_for_any_order`。**判据都验过会红**：把修法退回"先到者赢"后 `S2-05` 报"各副本必须逐字段收敛"、L1 报"两种到达顺序得到不同状态指纹" |
| B-46 | **回收判据依赖"服务端线程什么时候被调度" ⇒ 门禁随机变红（判据侧缺陷）** | `eviction_respects_the_idle_step_threshold`（以及同一文件里另外三条"关掉连接 → 断言可回收"的判据）在 `drop(transport)` 之后**立刻**推进逻辑步并断言房间被放掉。但 `drop` 只是**客户端**不再用了 —— 服务端的连接线程要读到 EOF 才会经 RAII 归还 `open` 计数。于是这条判据实际测的是**调度时序**：本机实测在全量门禁里偶发失败（`第 3 步（达到阈值）应当放掉空闲房间 left: 1, right: 0`），而同一份代码单独跑又全绿。**危害比"少一条判据"更大**：随机变红的门禁正是"先合并再说"的直接诱因（§10 硬规矩 2 的反面）。**修法**：新增诊断口径 `RoomDirectory::open_count(room_id)`（它**不刷新** `last_used_step`，因此观测这一动作不会改变被观测的判定），并配测试辅助 `wait_until_connection_released`：每条"关连接 → 断言可回收"的判据都先有界等待 `open` 归零，超时即判失败（那说明连接关闭没被察觉或计数没归还 —— 两者都是缺陷，不是"再等等"）。**验证**：该组测试连跑 30 次全绿（修之前在全量门禁里已经挂过一次） | `registry::tests::eviction_respects_the_idle_step_threshold` 等 4 条 + 新增的 `open_count` 诊断口径；30 次重复运行记录 |
| B-47 | **L5 的"零丢失"判据把"服务端裁决过的 op"与"重建状态需要的 op"当成同一个集合（判据侧缺陷）**（**编号说明**：第 21 轮的提交信息把这条记作 B-45；之后又新增了两条（B-45 内核的墓碑 LWW、B-46 判据的调度依赖），故本条顺延为 B-47，**编号以本表为准**） | 第一版判据断言"**盘上的全部 op 键** == 客户端已确认的键"。它看起来是最强的口径，实际是错的：`ops.ndjson` 记的是**服务端裁决过的全部 op**（含 B-44 修好之后那些"效果与既有状态相同"的），而客户端拉回来重建状态的只是其中**生效过**的那一部分（`ClientRoom::pull` 只补发 `Applied` —— 这是正确的，传一条对状态无贡献的 op 只会让接收端多做一次幂等判定）。两者本就不该相等，判据一旦这么写，就**同时**会把正确行为判成缺陷、又会掩盖真正的丢失。**修法**：拆成三条各自可判定的判据 —— ①**生效 ≠ 丢**：服务端生效过的每一条 op 都必须在每个在职者的已确认集合里（用对称差集报错，避免打印几百个键）；②**客户端不多**：在职者不得持有服务端从未裁决过的 op；③**裁决必落盘**：盘上的行数必须等于审计流条数。**教训**：这是 B-19（逐副本口径 vs 去重并集口径）的同一条成因在另一个判据上的重演 —— **先问"这个口径到底在数什么"，再写相等断言**。它由 L5 首次运行当场判出（`left` 比 `right` 多出恰好那些"效果相同"的 op） | `networked_long_run::run_for_wall_clock` 的三条服务端口径判据（并把这三种口径写进 `server_snapshot` 的文档） |
>
> 这 **48** 条里有 **20 条（B-03～B-10、B-14～B-17、B-21～B-27、B-44、B-45）是协同语义/定序级缺陷**，也就是手册 §5.2 说的
> "可能丢用户剪辑 / 静默覆盖"那一档的温床。它们全都被**测试**抓出来，
> 而不是靠读代码 —— 这正是 L1/L2/L3 值得先建的理由。
>
> 其中 **B-14～B-17 是 L3 时序回放驱动上线后的第一批收获**：那四条在只有 L1/L2 的时候
> 一个都没被抓到，因为 L1/L2 用的是测试自己造的小场景，而 L3 用的是**独立写的验收基线**
> （8 组 JSON 由另一套口径推导期望值）。这说明 L3 不是"L2 的重复劳动"：
> **独立来源的期望值**才是它的价值。B-18（用例自身矛盾）同理 —— 那也是只有驱动才能发现。
>
> **B-21～B-23 是 sync 层落地时的收获**，而且三条都属于同一类"静默"：
> 视图看不到自己的编辑（B-21）、编辑无提示消失（B-22）、补发永远漏一条（B-23）。
> 三条的共同特征是**不报错、不崩溃**，只在用户那里表现为"怪怪的"。
> 结论：协同层最贵的缺陷几乎都长这个样子 —— 所以"修复必须可见（§1.2）"这条纪律
> 不是风格要求，而是**唯一能在测试之外发现它们的手段**。
>
> **B-24/B-25 是外壳接到协同路径时的收获**，同样是静默类：乐观编辑被当成已确认
> （B-24，"未确认意图"这个机制整体失效）、权威房间缺起始状态（B-25，"看起来收敛
> 其实没有"）。这两条再次说明：**把"看起来对"和"真的对"分开，是这套门禁的全部价值**。

---

## 3.3 B1 判据的当前状态（"三人 1 小时零阻塞零丢失"）

> 这一节把阶段判据拆成**可判定的项**，逐项给出证据或缺口。
> 目的：让"B1 到底还差什么"是一张清单，而不是一句感觉。

| 判据要素 | 证据 | 状态 |
|---|---|---|
| **三端**（不是两端） | `wire_link::cluster` 9 条 + `net::tests` 3 条，全部三客户端 | ✅ |
| **并发编辑**（互相不知情同时改） | `three_concurrent_editors_converge_without_loss_or_blocking`（三类编辑并发也有） | ✅ |
| **收敛**（与到达顺序无关） | 三端指纹相同；三种到达顺序得到同一终态（VS-02） | ✅ |
| **零丢失** | 三端 op 数相同 + 都看得到彼此的片段；断线重连后离线编辑与在线编辑都在 | ✅ |
| **零阻塞** | 三端 `pending == 0 && rejected == 0`。**本轮补上了真正的竞争形态**：此前这条断言只在**插入**（不会输给任何 LWW 竞争）与**不同类**编辑（各有独立决胜时钟，谁也压不过谁）上检查过，因此同字段竞争的败者会永远停在"未确认"而无人发现（B-44）。现在有 `a_new_op_whose_effect_was_already_done_is_still_accepted`（L1）+ `concurrent_same_field_edits_do_not_leave_anyone_blocked`（三端，过线格式）+ `networked_long_run` 的每段三人判定（真实 TCP）+ **`S2-06`（L3，已验过会红）**。⚠️ 但"零阻塞"还有**一个已知的不成立入口**：工程级属性写入会被判 `Rejected` 后进暂缓队列且永不推进（G-56）—— 那是 B0 判据"剪辑师能剪完一条片子"会碰到的事 | ✅（G-56 除外） |
| **跨进程真实通信** | `net::tests` 全部真过 socket（服务端另一线程 + 真实端口） | ✅ |
| **服务端重启不丢** | `net_persistence` 5 条：网络推的 op 落盘、重启后指纹逐字节相同、被拒的 op 不落盘、内存与磁盘条数一致、join/pull 不写审计流。**这一条补的是"两个零件各自都对、合起来不通"**（见 B-41） | ✅ |
| **跨机器部署形态** | **多房间 + 持久化 + 空闲回收全部已做**：`multi_room` 9 条（房间互不可见、独立审计流、按需创建、上限拒绝可见、真实 socket 三房间、一房间不阻塞另一房间、**路由按帧而非按连接**、坏帧只结束那条连接）+ `registry` 8 条（**回收前后权威指纹逐字节相同**、只回收空闲的、按逻辑步的阈值、可关闭、重开目录从盘恢复、**room_id 不参与路径构造**、同一 room_id 目录稳定、上限仍生效）。**未做**：多副本（同一房间多实例 —— 尚未需要） | ✅ |
| **"1 小时"**（长跑、L5） | **已具备可判定的长跑夹具**（本轮新增 `crates/server/tests/networked_long_run.rs`）：**真实 TCP + 真实墙钟 + 三人 + 每段回收重载**，门禁内跑 2 秒（另有 4 个种子各 1 秒的性质判据），并把时长交给环境变量（`DRAFTLINK_L5_SECONDS`）。**仍未做**：一次**小时级**的真实墙钟长跑 —— 那需要人（或定时任务）真的让它跑满，**默认不进门禁**（`#[ignore]`）。**这一项的诚实地说是"夹具已就位、结论未取得"**，不是"已完成" | ⚠️ |
| **全量补发的天花板** | **本轮实测出来的硬约束**（G-54）：`join` 的补发是**一次性全量**的，装进**一个**帧，而帧上限 16 MiB。实测撞线档位 = **132,364 条 op**（由真实编码确认），按三人 5 轮/秒计约 **147 分钟**。此前"要跑一小时"这句话掩盖了"跑到两小时半重连就必然失败"这件事 —— 因为从来没有人在真实线格式上量过每条约多少字节 | ⚠️（已登记 G-54） |
| **人真的能用** | GUI 未做真实交互验证（G-48）；`ShellCluster` 仍是内存骨架（G-42） | ❌ |
| **可暴露在网络上** | 无认证授权（G-52）；纪律是**只允许绑回环** | ❌（刻意） |

**结论**：B1 的**语义、传输与持久化内核**已基本具备可判定证据（三端、收敛、零丢失、零阻塞、
真实 TCP、多房间调度、服务端重启不丢、空闲房间可回收且回收不丢状态），且长跑暴露的
**失败形态**已进门禁（资源有界、时钟单调、收敛不退化 —— 实测当场判出 B-39）。
**仍未具备**：真实墙钟长跑（L5）、真实宿主交互（G-42/G-48）、认证（G-52）。
后两者需要**人**或**契约变更**，不是继续写代码能解决的；因此 B1 的剩余项已经收敛到
"人的验证"与"契约/权限模型"两类。

---

## 4. 缺口关闭流程
1. 关闭缺口时**必须**：状态改 `closed`、填「实际关闭阶段」、附证据链接（PR / 流水线运行 / 报告）。
2. 缺口若因优先级变化不再计划关闭 → 状态改 `wont-fix` 并写明理由与风险接受人（不得静默删除）。
3. 新增缺口：任何人在 PR 中发现"这件事没验证"即应在此登记一行
   （[PR 模板第 7 节](../../.github/pull_request_template/pull_request_template.md) 已留勾选项）。
4. 本表在**每次迭代末的判据演示**（[`daily-loop.md`](daily-loop.md) 步骤 9）中过一遍。

## 5. 与 D0 的关系

本节所有缺口本身都**不是**缺陷，但它们决定我们**发现缺陷的能力**：

- ~~G-13 / G-19（时序用例库与模板缺失）→ 缺陷防复发机制缺失~~ → **B0 已部分关闭**：
  L3 驱动已上线且真的在跑，**上线当天就抓出 4 个内核定序缺陷（B-14～B-17）与 1 个用例数据缺陷（B-18）**。
  这反过来证明了这一节的原判断：**门禁不在跑 = 发现能力等于零**。剩余部分是"用例数量到 20+"（B1）；
- G-27 / G-35（sync 的 ClientSession 未实现）→ L3 判定层还有 4 条断言不能当判据；
- G-20（取证包导不出）→ 现场问题无法复现 → 手册 §5.3 明确：**无法复现视为取证能力缺陷（VS-06），不是偶发问题**；
- G-10 / G-11（门禁未实跑、GPU Runner 不存在）→ 门禁形同虚设或长期排队，"主干红即停线"（硬规矩 2）失去执行力。

因此本表的关闭优先级与 §10 三条硬规矩的落地直接相关：**G-08 / G-24 / G-25 / G-19 已关闭**
（绿色主干的结构性阻塞已消除，生成物路径分叉与用例格式都已由门禁强制），
**G-10 应最先关闭**（门禁从未在真实 GitHub 跑过）。
其余一切门禁讨论，在没有"跑过一次的流水线"之前都没有意义。

## 6. 一处值得单独强调的教训（G-13 的由来）

阶段 0 交付自检时发现了一个**真实的收敛缺陷**，它没有被任何测试拦住，因为
**本机没有 Rust 工具链，L2 属性测试从未运行过**。它最终是靠"人工把用例期望与内核行为
逐条对账"发现的：并发插入同一锚点时，终态取决于**谁先到**。

详见 [`SEMANTIC-ALIGNMENT.md`](../../tests/timeline-scenarios/SEMANTIC-ALIGNMENT.md) 的 K-08。
三点结论值得留在流程文档里：

1. **"没编译过"不等于"没验证过"**：本表里 G-01/G-04 这类"未编译验证"的缺口，
   实际影响比看上去大 —— 它让所有 L1/L2 门禁处于"写了但没跑"的状态，
   而"写了但没跑"的测试提供的信心接近于零。
2. **对账本身就是一种验证手段**：把"用例期望"与"内核实际行为"逐条对照，
   能在没有编译器的环境下抓出真实缺陷。这正是本表要求的"诚实登记"为什么有用的原因
   —— 它逼着人去核对，而不是假设。
3. **L3 不是 L2 的重复劳动（B0 的实测结论）**：B-14～B-17 那四个定序缺陷在只有 L1/L2 时
   一个都没被抓到，因为 L1/L2 用的是**测试自己造的小场景**；而 L3 用的是**独立推导的验收基线**
   （8 组 JSON 的期望值由 README 的规范另行推导）。同一个内核被两套独立来源的期望值夹住，
   才逼出了"锚到头部却排在最后"这类只在组合语义下暴露的问题。
   推论：**新用例的期望值必须由规范推导，而不是由内核输出反填** —— 后者等于把测试变成镜子。
