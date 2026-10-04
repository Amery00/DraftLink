# @draftlink/ui · DraftLink 时间线前端包

> 阶段 0「纵切骨架」的**最薄一层 UI**。目标不是功能，而是把
> **契约 → 内核 → 传输 → UI 渲染** 这条管道打通并纳入 CI。
> 追踪条目：WS5（前端包）、WS2-02（乐观意图/幽灵态）、WS2-03（presence）、§1.1（双轨道语义）、
> §1.2（生成物一致性 / 约束修复器可见化）、§7（软占用不是锁）。

---

## 1. 本包在纵切骨架里的位置

```
proto/draftlink/*.proto   ← 唯一契约定义处（本包只读，绝不改）
        │
        │  本包手写 types.ts 与之逐字段对齐（见 §4 原型取舍）
        ▼
crates/model（内核：派生引擎 + 修复器）      ← 不在本包内
        │  Project 快照（已确认状态，含 derived）
        ▼
crates/sync（传输层：房间/op 广播）          ← 不在本包内
        │  未确认 Intent（op.proto Intent）
        ▼
packages/ui（本包）
   model/rational.ts    有理数微秒运算（唯一的时间算入口）
   model/types.ts       与 proto 对齐的 TS 类型
   timeline/layout.ts   纯函数：Project + 未确认意图 → 屏幕布局（含幽灵态）
   timeline/intent.ts   拖动 → 意图（只产生意图，绝不改模型）+ 本地夹取提示
   timeline/Timeline.tsx / RepairBanner.tsx / PresenceLayer.tsx   渲染
   App.tsx              演示外壳（只读快照 + 意图账本 + 提示条）
```

本包**只做**：把已确认状态与未确认意图合成后渲染；把指针交互翻译成意图。
本包**不做**：改模型字段、分配 opId、发网络请求、算派生位置（唯一例外是拖动预览，见 §4）。

## 2. 如何跑 typecheck / test（第一次联网后）

本机（阶段 0 交付时）**没有依赖、没有网络**，因此下列命令在交付时**没有跑过**（见 §6「未验证项」）。
第一次联网后请在**仓库根目录**依次执行：

```bash
# 0) 前提：Node ≥ 24.14.0、pnpm 11.8.0（versions.lock.toml 是版本真相源）
node -v && pnpm -v

# 1) 安装 workspace 依赖（根目录，会链接 packages/*）
pnpm install --frozen-lockfile

# 2) 本包类型检查（严格模式：strict + noUncheckedIndexedAccess + exactOptionalPropertyTypes + verbatimModuleSyntax）
pnpm --filter @draftlink/ui run typecheck

# 3) 本包单元测试（vitest run，纯逻辑，不需要浏览器环境）
pnpm --filter @draftlink/ui run test

# 4) 本包构建（产出 packages/ui/dist，证明真能打包而不是「看起来像代码」）
pnpm --filter @draftlink/ui run build
```

只想看渲染（本地开发服务器）：

```bash
pnpm --filter @draftlink/ui exec vite        # 打开它打印的 http://localhost:5173
```

> 注意：`packages/ui` 现在**还没有** `dev` script（阶段 0 不需要常驻开发服务器），
> 所以上面用 `exec vite`；B1 阶段补 `"dev": "vite"`。

## 3. 目录与职责

| 文件 | 职责 | 关键纪律 |
| --- | --- | --- |
| `src/model/types.ts` | 手写 TS 类型，与 `timeline.proto` / `op.proto` 字段一一对应 | 只读契约；不在 UI 侧发明字段 |
| `src/model/rational.ts` | 有理数微秒：`add/sub/mul/div/cmp/toFrames/toSeconds` 等 | **全程整数**，中间量用 `bigint`；`toMicrosF64` 是唯一显式的浮点出口 |
| `src/model/demoProject.ts` | 演示数据（含一条 `derived` 缺失的片段） | 演示用，不是测试基线 |
| `src/timeline/layout.ts` | 纯函数：`Project` + 未确认意图 → 轨道/片段/幽灵态的 x/width | 序列型位置只认 `derived.start`；缺失则**报错并跳过渲染**，绝不猜 |
| `src/timeline/intent.ts` | 拖动 → `UiIntent`（含本地夹取与 `RepairNotice`） | 只产生意图，绝不改模型 |
| `src/timeline/Timeline.tsx` | 渲染轨道/片段/幽灵态；pointer events + 指针捕获 | 拖动只回调 `onMoveIntent`；`locked` 不阻止编辑 |
| `src/timeline/RepairBanner.tsx` | 修复可见化提示条（中文说明 + 修复前/后对比） | 未知规则也照显示，绝不吞提示 |
| `src/timeline/PresenceLayer.tsx` | 协作者光标 / 区间高亮 / 软占用徽标 | 整层 `pointer-events: none`；文案是「XX 正在调整」，不是「锁定」 |
| `src/effects/effectIntents.ts` | 效果意图的**展示模型 + 外壳桥**（严格解析清单 JSON、秒→整数微秒、按种类分组、提交标注） | 缺字段 / 类型不对 / `count` 与条数不一致**一律报错**（不许猜默认值）；命令名与参数键取自 `src/shell/shellContract.ts`（两端一致由脚本判） |
| `src/effects/EffectIntentPanel.tsx` | 效果意图面板：清单（含"投出去会写成什么名字"）+ 标注 + 删除 + **拒绝理由原样显示** | 不猜数据、不静默失败；`intentRowText` 是"这一行说了什么"的唯一实现 |
| `src/shell/shellContract.ts` | 前端 ↔ 外壳的**命令契约表**（命令名 + 参数键，前端侧的**唯一**一份） | 参数键必须是外壳形参名的 camelCase（Tauri v2 默认）；与 `ipc.rs` 的一致性由 `scripts/check-ui-shell-contract.mjs` 判 |
| `src/shell/tauriHost.ts` | 宿主接线（G-88）：探测 `window.__TAURI_INTERNALS__.invoke` → 真桥；探不到 ⇒ 一句**人话** | 探测的必须是**库真正读的那个全局**；拒绝理由归一化（空/`null`/`{}` 一律说成"外壳没给理由"） |
| `src/shell/EffectIntentsSection.tsx` | 把面板挂进外壳：在外壳里给真桥，不在外壳里**显示原因** | 不在外壳里**不摆**能点的表单（空清单 ≠ 拿不到外壳） |
| `src/shell/anchorDelivery.ts` | 外部锚交付（G-79）的**展示模型 + 提交**：严格解析交付结果 JSON、空目标目录本地拦下 | `protection`（"这份副本挡得住谁"）缺失或为空**一律报错** —— 那句话是外壳的唯一措辞，界面不许自己编；收到 `placement = alongside_local` 直接报缺陷 |
| `src/shell/AnchorDeliverySection.tsx` | 外部锚交付面板：目标目录输入 + 「另存一份到别处」 + 结果（路径/字节数/sha256/条数/**那句保护措辞原样显示**） | 不在外壳里**不摆**按钮；按钮之前先说清"必须放在本机之外"（"再存一份"与"存到别处"差着整个防护） |
| `src/App.tsx` | 演示外壳：只读快照 + 意图账本 + 提示条 + 缩放/滚动 | 不写模型；ack 模拟按钮只清本地意图 |
| `src/App.css` | 深色剪映式最小样式 | 幽灵态 = 半透明 + 虚线；软占用不加遮罩 |

## 4. 原型取舍（**刻意**的简化，不是遗漏）

1. **类型是手写的，不是生成物**（§1.2「生成物一致性」）。
   正式方案是 `proto → TS 生成物入仓` + CI 校验「生成物与 proto 一致」。
   阶段 0 手写的原因：本机无网络拿不到代码生成器，且纵切只需要「读模型 + 发意图」，不需要序列化。
   代价：proto 改字段时本文件不会自动跟着变 —— **B1 必须换成生成物**（见 §5）。
2. **int64/uint64 用 `number` 承载**（`LogicalClock.lamport/seq`、`DerivedSpan.revision`）。
   proto 是 64 位整数；原型期这些值只做比较/展示，不参与时间量运算，因此不上 `bigint`。
   时间量 `Rational.num` 则**必须**用 `bigint`（中间量极易超过 2^53）。
3. **时间型轨道的「位置」放在 `derived.start` 里读**。
   proto 没有给 `Clip` 单独的「落库位置」字段（`derived.start` 注释说是派生结果与缓存），
   而纵切骨架的两个客户端都必须能显示位置。因此本包沿用一条约定：
   **`derived.start` 是内核给出的位置缓存，缺它就是内核还没填 —— UI 报错而不是猜**。
   该约定必须在 B1 与内核组对齐（见 §7「不确定点」）。
4. **序列型轨道的顺序取自 `project.clips` 的给定顺序**，本包不做基于 `Anchor` 的全序排序。
   原型期认为「内核快照里的顺序就是权威顺序」；真正的 anchor 排序属于内核派生引擎（B1）。
   本包只在**拖动预览**里做一次性的顺序重排（见下一条）。
5. **唯一允许前端「派生」的地方是拖动预览**（`layout.ts` 的 `deriveSequenceStarts`）。
   未确认意图必须立刻可见，而内核还没回填新 `derived`，所以预览要本地算「松手后落在哪」。
   该计算是**只读的、一次性的**：不写回模型，ack 到达后一切以内核 `derived` 为准。
6. **前端只做一种夹取修复**：目标起点 < 0 → 夹到 0（`ui_clamp_to_origin`）。
   「重叠推后」（`overlap_push_back`）、「零时长 → 1 帧」（`zero_duration_to_one_frame`）、
   「修剪边界夹取」（`trim_clamp`）**都是内核修复器**的规则：前端只负责**可见化**
   （`RepairBanner` 会在收到 `RepairNotice` 时显示），绝不替内核做决定。
7. **演示数据里有一个故意缺 `derived` 的片段**（`clip-text-orphan`，独占 `track-text-1`）。
   它的轨道会渲染为空 + 一条诊断，用来现场验证「不猜位置」这条纪律。
8. **没有虚拟化**：几百个片段全量渲染。纵切骨架的量级够用；万级片段属于 B2（见 §5）。
9. **演示数据里的播放头用 33ms 定时器推进**，只为让画面有动静；真实播放时钟属于 B2，不是时间基准实现。

## 5. 未实现（以及计划在哪个阶段做）

| 未实现 | 计划阶段 | 说明 |
| --- | --- | --- |
| proto → TS 生成物 + CI 一致性校验 | **B1** | 替换 `model/types.ts` 的手写类型（§1.2） |
| 与内核/传输层的真实接线（房间、op 推送、ack） | **B1** | 本包现在只有「模拟 ack / 模拟修复通知」按钮 |
| 用 `Anchor` 做序列型全序解析（并发插入锚点 + 回收区） | **B1** | 现在信任快照顺序；`fallback_anchor` 已建模但未参与求解 |
| `InsertClip` / `TrimClip` / `DeleteClip` / `SetProperty` / `Undo` 的 UI 入口 | **B1** | op 类型已在 `types.ts` 声明，UI 只实现了 `MoveClip` |
| 撤销/重做（按人独立，WS1-05） | **B1** | 需要内核的逆操作栈 |
| 修剪手柄（拖动片段左右边缘 → `TrimClipOp` + 边界夹取提示） | **B1** | 现在是整片段拖动（MoveClip） |
| 帧吸附 / 磁吸对齐 / 波纹编辑 | **B1** | 拖动现在按自由像素位移算，不吸附到帧边界 |
| 虚拟化渲染（大工程） | **B2** | 当前全量渲染 |
| 多选、框选、右键菜单、中键平移、时间线缩放快捷键 | **B2** | 现在只有单选 + 左右方向键微调（`KEYBOARD_STEP_PX`） |
| 真实播放时钟 / 预览窗 / 音频波形 | **B2** | 播放头是本地定时器 |
| Presence 的真实收发（20fps 预算、节流） | **B1** | `PresenceLayer` 只做渲染；App 用固定假数据 |
| i18n（现在中文硬编码） | 未排期 | 文案集中度尚可（`RULE_LABELS`、`softLockLabel`） |

## 6. 未验证项（**重要**）

**本包未经过 `tsc` / `vitest` / `vite` 的本地验证：交付环境无依赖、无网络，禁止 `pnpm install` / 构建。**
因此下列内容只是「逐文件自查」的结果，不是编译器与测试运行器的结论：

- 未验证：tsconfig 严格模式（`strict`、`noUncheckedIndexedAccess`、`exactOptionalPropertyTypes`、
  `verbatimModuleSyntax`、`noUnusedLocals` 等）下是否**零错误**；
- 未验证：`vitest run` 是否全绿（测试的**断言数值是按 `rational.ts` / `layout.ts` 的算法手工推演**的，
  例如 100px/秒下 2 秒 = 200px、`30000/1001` 帧率下 `toFrames(1001/30 秒) = 1`）；
- 未验证：`vite build` 能否产出 `dist/`（`index.html` + `main.tsx` 的挂载路径按 Vite 默认根目录编写）；
- 未验证：依赖版本能否解析（见下方版本表，本机无锁文件可核对）；
- 未验证：React 组件在浏览器里的真实交互（指针捕获、跨轨拖动、幽灵态视觉、CSS 布局）。
  `Timeline.tsx` 里跨轨落点用 `document.elementFromPoint` 反查（指针捕获期间 `event.target` 恒为被捕获元素）；
  该行为**只有真浏览器能验证**。

**第一次联网后要跑的准确命令**（顺序执行，全部在仓库根目录）：

```bash
pnpm install --frozen-lockfile
pnpm --filter @draftlink/ui run typecheck
pnpm --filter @draftlink/ui run test
pnpm --filter @draftlink/ui run build
```

若 `--frozen-lockfile` 因缺少 `pnpm-lock.yaml`（本包新增依赖）而失败，先执行一次
`pnpm install`（它会写入锁文件），随后**必须**提交锁文件，再回到 `--frozen-lockfile` 复跑上面四条。

### 依赖版本选择

`.npmrc` 固定 `save-exact=true`、`engine-strict=true`、`strict-peer-dependencies=true`、
`auto-install-peers=false`，因此本包**全部使用精确版本**（不用 `^`/`~`）：

| 依赖 | 版本 | 理由 |
| --- | --- | --- |
| `typescript` | `5.7.2` | **与 `versions.lock.toml` 的 `[codegen].typescript` 逐字一致**（手册 §1.2 工具链固定） |
| `react` / `react-dom` | `18.3.1` | 阶段 0 的稳定选择；React 19 涉及 `@types` 与 JSX 命名空间迁移，不是纵切骨架该承担的变量 |
| `@types/react` | `18.3.12` | 与 React 18.3 配套（提供全局 `JSX` 命名空间） |
| `@types/react-dom` | `18.3.1` | 同上 |
| `vite` | `6.3.5` | 支持 Node 24；`vite.config.ts` 不使用 `import.meta.dirname`，因此不依赖 Node 类型 |
| `@vitejs/plugin-react` | `4.3.4` | 与 Vite 6 配套 |
| `vitest` | `3.2.4` | 与 Vite 6 配套；测试不需要 DOM 环境，故不引入 `jsdom` |
| `@tauri-apps/api` | `2.11.1` | **唯一的运行期依赖新增**（G-88）：与外壳的 `tauri` crate `2.11.6` 同一个次版本族；只用它的 `core` 的 `invoke`（`src/shell/tauriHost.ts`）。**没有它，前端就得自己去读 `window.__TAURI_INTERNALS__`** —— 那是内部实现，不该由我们复制一份 |

**没有引入任何第三方状态库**（无 Redux / Zustand / Jotai / MobX / immer）：状态只有
「已确认快照（只读）+ 未确认意图账本（`UiIntentSet`）」，`useState`/`useMemo` 足够。
`versions.lock.toml` 里没有前端依赖版本表，因此上表是本包自定的，**建议在 B1 把它并入
`versions.lock.toml` 或引入 `catalog:`**，以免版本真相源分裂。

## 7. 不确定 / 待对齐的类型点（交给 B1 与内核组确认）

1. **时间型轨道的「位置」到底存在哪**：本包读 `derived.start`（见 §4-3）。
   若内核打算给 `Clip` 增加独立的落库位置字段（例如 `stored_start`），本包的
   `startOfConfirmed` 与 `timeline.proto` 都要一起改（走契约变更单）。
2. **`Anchor.clip_id = ""` 的尾部语义**：本包按「空串 + `before=false` 就是轨道尾部」实现
   （`resolveAnchorIndex`）。proto 注释只写了「空串表示轨道头部/尾部」，未明确
   「空串是否也需要 anchor 到某个具体片段」。若内核语义不同，只需改这一个函数。
3. **`Anchor.fallback_anchor`**：已建模但**未参与求解**（并发删除的回溯锚）。
   它属于内核派生引擎的责任；本包在 `anchor_unresolved` 时退化为尾部并提示。
4. **`RepairNotice.before_json/after_json` 的结构**：proto 是裸 string。本包在
   `intent.ts` 里写的是 `{"start":"num/den"}`；若内核用别的 schema，`RepairBanner` 只做字符串展示，
   不会误解内容，但仍建议 B1 站会后统一。
5. **`PropertyOverrides.value_json`**：本包只透传字符串，不解析（属性走 LWW，解析属于内核）。
6. **多 `Rational` 输入的中间量增长**：`add/sub` 会通分，连续运算会把 `den` 撑大
   （理论上无上限）。本包在转 `number` 的地方（`toMicrosWhole`/`toFrames`）都会检查安全整数范围并抛错，
   但**没有**做「分母上限」保护。长链运算（B1 的波纹剪辑）需要内核侧统一「规范化时间量」的策略。
7. **`Clip.sourceIn` 兜底**：时间型轨道在 `derived` 缺失时，`intent.ts` 会用 `clip.sourceIn`
   当作拖动基准（仅为「有东西可拖」）。这条路径不会静默 —— `layout` 会同时报 `start_missing` ——
   但语义上它是近似，B1 接线后 `derived` 必然存在，应该删掉这条兜底。

## 8. 测试覆盖了什么

`src/model/rational.test.ts`
- 约分 / 符号规范化 / 分母 ≤ 0 抛错 / 拒绝浮点；
- 加减乘除比较全程整数；中间量超过 2^53 仍精确（`bigint` 的意义）；
- **30000/1001（≈29.97fps）** 下帧 ↔ 微秒换算：`1 帧 = 1001/30 微秒`、
  `toFrames` 向零截断（不到一帧就不算一帧）、帧→微秒→帧幂等；
- 「零时长 → 1 帧」修复器所需的「1 帧」判定基准（29.97fps 与 25fps 对照）；
- 微秒离散化出口 `toMicrosWhole` 向零截断、超范围抛错。

`src/timeline/layout.test.ts`
- 序列型：位置来自 `derived.start`，轨道按 `index` 排序；
- 时间型：位置为真相、允许空隙、不重排；完全无位置时 `start_missing` 而不是默认 0；
- 幽灵态：拖到头部时幽灵落在 0 且确认态**不被改写**、幽灵宽度与确认时长一致、
  并发两条幽灵态可叠加、跨轨标记 `crossTrack`；
- 兜底：缺 `derived` → `derived_missing` 且**跳过渲染**；`duration ≤ 0` → `duration_invalid`；
  锚点不存在 → `anchor_unresolved`；意图引用不存在的片段/轨道 → 诊断；
- 缩放/滚动：`x = 微秒→像素 − 滚动偏移`、极短片段保底宽度、内容宽度留白、像素↔微秒截断。

`src/effects/effectIntents.test.ts` / `EffectIntentPanel.test.tsx` / `src/shell/*.test.ts(x)`
- 效果意图：严格解析的三条拒绝路径、秒→整数微秒、按种类分组、提交（成功 / 本地拦截 / 外壳原话）、
  面板四种状态（有数据 / 空 / 未读取 / 一行说什么）；
- **宿主接线（G-88）**：`probeHost`（有通道 / 通道坏 / 不给 `isTauri` 面子）、
  `openShellBridge`（不在外壳里就说清原因）、**真库 `invoke` 落在那条假通道上**（命令名与参数键逐个对）、
  拒绝理由归一化（字符串原样 / `Error` / 结构化对象 / 六种"没有理由"的值 ⇒ 点名它是缺陷）、
  两条渲染分支（外壳里给面板、不在外壳里只给原因）。
  这些判据在 `node` 环境里跑 —— 不需要 DOM、不需要窗口。
- **外部锚交付（G-79）**：交付结果 JSON 的严格解析（缺字段 / 空交付件 / 未知落点 /
  `alongside_local` 报缺陷 / 不是 JSON）、空目标目录**不发出请求**、外壳原话原样带回、
  面板两条渲染分支（在外壳里给按钮并先说清"必须放在本机之外" / 不在外壳里只给原因）、
  以及交付成功之后**保护措辞原样来自外壳**（判据注入一句别处不会出现的话，界面自己编一句就会红）。
