# CI 停摆期的提交台账与补跑清单（G-91）

> **这份文件的存在理由**：2026-10-03 GitHub Actions 免费额度用尽（2,000/2,000 分钟，
> **2026-11-01 重置**）⇒ 从那一刻起的每一笔提交**都没有 CI 跑过**，而这段时间所有"绿"
> 都来自**同一台机器**。用户当场决定：**继续每轮推 `main`**（代码入库不丢），代价是
> **恢复后必须对停摆期间的每一笔提交各跑一次** —— 不是"只看 HEAD"。
>
> 追踪条目：G-91（CI 停摆）、G-10（工作流门禁）、[`daily-loop.md`](daily-loop.md)。

## 1. 区间怎么定（**用 sha，不用日期**）

| 事实 | 值 |
|---|---|
| 最后一笔**有真实 CI 结果**的提交 | `32af50e`（第 73 轮；CI run `37121927843` 全绿） |
| 停摆开始 | 2026-10-03（额度用尽，由用户当场告知） |
| 预计恢复 | ~~**2026-11-01**（额度重置）~~ → **2026-11-01 实测未恢复**（run 会创建但 job 不启动，见 §2.1）；新口径：**以"job 真的启动"为准，不以日期为准** |

**起点用 sha、终点用日期封口**：起点（`32af50e`）不能靠日期猜 —— 边界那一笔（`b54b2a2`
就是边界上的一笔：推上去了、**没有** CI 跑过）会被时区/提交时间漏掉；而终点必须封口，
否则"停摆期"会把**之后所有**提交都算进来，这张表就会被要求**永远**更新下去。
封口日期取 `2026-11-02`（含 11-01 全天：重置当天恢复跑 CI），于是区间是
`git log 32af50e..HEAD --until=2026-11-02`。

## 2. 恢复后的补跑规则（三条）

1. **逐笔**：对区间内**每一笔**提交各跑一次 CI（`workflow_dispatch` 或临时分支上的 `pr-gate`），
   而不是只跑 HEAD —— 因为停摆期间的"绿"全部来自本机，跨平台的问题（ubuntu 的
   `--frozen-lockfile`、三端构建、Linux 上的 WebKitGTK、以及这段时间新增的跨平台判据）
   **只有 CI 能确认**；
2. **记账**：跑完一笔就把下表那一行改成三种结果之一（都必须附 run 链接）：
   - `已绿`：9 个 hosted job 全成功；
   - `已跑（红）`：跑了，且有 hosted job 红 —— **逐笔写清红在哪条判据**（§5）；
   - `已跑（缺 macOS）`：跑了，且除 macOS 之外全绿；macOS job **在启动前就被 GitHub
     取消**（`runner_name` 为空、`steps=0`），**不是代码红**，环境缺口见 G-100。

   **2026-11-07 对第 2 条做了一处修正**：原文写的是"**全绿之前 G-91 不关闭**"，
   而补跑完成后的事实是：区间里 18 笔提交**结构上不可能绿** —— 它们正是 B-83 在停摆期
   被写进来、到 `8055b53` 才修掉的那一段（红是**历史事实**，不是补跑没做）。义务的原文
   始终是"**每一笔都要真的跑一次**"，因此关闭口径改成：**每一笔都有 run 证据**
   （绿/红/缺三选一，附链接）+ HEAD 侧当前主干全绿；而不是"每一笔都绿"（那会永远不成立，
   于是这条义务就变成了没人能兑现的空话）。
3. **不许倒推**："本机测试通过"不是"CI 通过" —— 二者在停摆期间**不可互相替代**。

### 2.1 2026-11-01 实测：额度按 **UTC 月界**重置（本地 08:00）；11:35 起 CI 真的在跑

> 这一节存在的理由：把"额度重置 ⇒ 恢复"从**假设**变成**实测判据**，并记下"恢复那一刻到底看到了什么"。

| 时刻（本地） | 观测 |
|---|---|
| 01:25 / 01:46 | run 会被创建，但**每个 job 2~3 秒 `failure`、`steps=0`、`runner_name` 为空**（run `41224459094`，与 `d15e25c` 同 sha；2026-10-26 起 schedule run 同形态）⇒ **尚未恢复**（在 UTC 月界重置时刻之前） |
| 11:35 | push 触发 run `41269793647`：**job 真的启动**（`steps>0`、`runner_name` 非空，9 个 hosted job 全部开跑）⇒ **已恢复** |
| 11:43 | 该 run 结束：**failure** —— `test-l1` / `test-l2` 在 ubuntu 上红了两条交付判据（**B-83**），其余 job 全绿 |
| 12:01 / 12:08 | B-83 修复后的两个 run（`41270945436` @ `8055b53`、`41271029254` @ `1ddaf35`）**全绿**（9 个 hosted job 全成功，自托管三个按守卫 skipped）⇒ Linux 上确认转绿 |
| **2026-11-07 20:03–20:57** | **20 笔待补跑逐笔补跑**（用户当场决定"全部补跑"）：每一笔打一个临时 tag、用 `workflow_dispatch` 在**该 tag 的 ref** 上触发 nightly（tag 之间不共享并发组 ⇒ 并行；自托管三个按守卫 skipped），跑完删 tag。结果 **18 笔红 / 2 笔"缺 macOS" / 0 笔待补跑**，逐笔见 §5。**同一批判出一件环境事实**：20 个 run 的 `build-three-targets（macos-14）` **全部在启动前被 GitHub 取消**（`runner_name` 为空、`steps=0`；tag ref 与临时 branch ref 实测一样；重跑失败 job 仍是被取消；当时 GitHub 状态页 "All Systems Operational"）⇒ 三端构建的 **macOS 那一环在 CI 上仍拿不到结果**，登记为 **G-100**（环境缺口，不是代码红）。 |

**结论**：① "2026-11-01 恢复"成立，但**精确时刻是 UTC 月界**（≈本地 08:00），不是本地零点；
② 恢复后的**第一次真实运行立刻判出一条跨平台缺陷（B-83）** —— 这正是"停摆期只能本地验证"
的代价：那条判据在 Windows 上永远绿、在 Linux 上红；③ 因此台账**不是**"跑一次 HEAD 就完事"：
**每一笔**都要真的跑、跑一笔记一笔；④ **2026-11-07 的补跑把这件事做完了**：20 笔全部有 run 证据，
其中 18 笔的红**就是 B-83 本身**（同一对判据、同两个文件位置：`delivery.rs:683` / `:706`），
到 `8055b53` 才转绿 —— 也就是说"停摆期只做本地验证"的代价被**逐笔量化**了，而不是一句判断。

**判定"真的恢复了"的口径（只有一条）**：出现**某个 job `steps > 0` 且 `runner_name` 非空**的 run。
在那之前，任何 run 的 `failure` 都**不得**被当成代码问题去修（那会去修一段根本没跑的流水线）。
复查方法：`GET .../actions/runs?per_page=N` → 取 `jobs_url` → 逐 job 看 `steps`/`runner_name`
（或看 run 时长是否 > 10 秒）。
## 3. 提交台账（**由 `node scripts/check-ci-outage.mjs --update` 生成/更新**）

<!-- ci-outage-commits
| 提交 | 日期 | 说明 | 状态 |
|---|---|---|---|
| `93baaa13d7b5b3ffa3f2c287709c2915c4fdf976` | 2026-11-01 | docs(gaps): 记录第 89/90 轮实况与 B-83；G-91 的"CI 是否恢复"改成实测口径与时间线 | 已跑（缺 macOS） |
| `8055b53ee3ca7f683d0a5c00fe3a3bf131782a62` | 2026-11-01 | fix(jianying): 交付落点的路径规范化改成自写词法折叠 —— 同一目录换个写法在 Linux 上也判得对（B-83；第一次真实 CI 当场判出） | 已绿 |
| `c70eb0f2868e89b851c6debdf13bcad9639216ea` | 2026-11-01 | feat(desktop,ui): 拖动/键盘编辑接上外壳 op 提交 —— 真实数据下时间线从只读变可编辑（G-99 关闭；第 90 轮） | 已跑（红） |
| `c011d884f4375854d6a7d23ee9d7193fdcc794e4` | 2026-11-01 | feat(desktop,ui): 真派生快照接进时间线 + 段落徽章 —— 关闭「UI 时间线是演示数据」这条边界（G-86 的 ③ 最后一块；G-98 修复；第 89 轮） | 已跑（红） |
| `c1e33c9c564aa269d551be97010177ca1f0cfab0` | 2026-10-24 | feat(desktop,ui): 治理状态通路 + 演示模式 —— 横幅与只读态真的能看见、能退出（G-86 的 ③ 剩余两块；B4 第 88 轮） | 已跑（红） |
| `26fab21a60e2796f35401588f909b666a21e9f6b` | 2026-10-24 | feat(desktop,ui): 批注前端入口 —— 矩阵"批注"那一列从"能落"到"点得到"（G-86 的 ③ 第一块；B4 第 87 轮） | 已跑（红） |
| `794f27eb08ee4a104282d796c16b184cf2e8eda9` | 2026-10-24 | feat(model,sync,docs): 批注载体 —— 矩阵最后一条没有 op 的列真的能落（G-86 的 ② 关闭；CHG-2026-008；协议 0.7.0） | 已跑（红） |
| `bb08d7a7bfa2fbe5f61e990f38fed4731e235f92` | 2026-10-04 | fix(desktop): 双击闪退的根因处置 —— 生产模式开关 / 失败可见 / 诊断实测 / 数据目录可配置（G-93…G-96，另登记 G-97） | 已跑（红） |
| `18a802d830e3c7a4d172f35d2978ccd80de1b18d` | 2026-10-04 | feat(sync,desktop,docs): G-89 定案 —— 效果意图标注单列一列能力（矩阵 6 列 × 5 角色；关闭 G-89）；G-52① 定案 —— 走明确的内网假设（ADR-0009，TLS 转 G-92） | 已跑（红） |
| `5b77fdaeaaca6ecec519c91d9fcf8a90c3c4a96b` | 2026-10-04 | docs(gaps): G-91 指向 CI 停摆台账与门禁（第 83 轮） | 已跑（红） |
| `098bde6f2303d8c4a4a64a79de8924234724854f` | 2026-10-04 | ci(pr-gate): 把 CI 停摆期台账门禁接进 docs-links job（G-91） | 已跑（红） |
| `fba7703d848148c624ff44530173bc67025c78ef` | 2026-10-04 | ci(workflows): CI 停摆期的提交台账与补跑清单（G-91） | 已跑（红） |
| `9bbb3e1067d86ae24e01dc12c2be97f47a68aaee` | 2026-10-04 | ci(workflows): 工作流结构门禁 —— 把 G-10 的"仅经人工逐文件自查"那一半机器化（四条规则 + 5 个夹具自检） | 已跑（红） |
| `0e826831489f46e4d6d4f2f0ed9770e09b2c539b` | 2026-10-04 | feat(desktop,docs): 客户机环境自检 `--self-check`（交付手册 §2 的环境评估落地） | 已跑（红） |
| `0fc9dac8fd71646a85b7916690362ac83af9da21` | 2026-10-04 | docs(process): 剪映支持矩阵的结构定义与版本回归模板（G-23 结构与模板落地）；三条门禁把"矩阵不许漂移/不许没有依据"钉住 | 已跑（红） |
| `ff598eba57f1a47618d5b76d02816ebcd5d6f4db` | 2026-10-04 | docs(process): 私有化交付与验收手册落地（G-22 关闭），并用一条门禁不让它的阻断项变旧 | 已跑（红） |
| `5c652be2cba6e7ec61ece666645db896335c0bd5` | 2026-10-04 | feat(server): 交付前自检 —— 把"看起来一切正常"的部署配置变成一条有着落的结论（G-22 的第一块可执行部分） | 已跑（红） |
| `d864b7ef1df8b9a70f7a835b77940abb76f7b15e` | 2026-10-04 | feat(sync,server): 凭证轮换不再是一次硬切换（G-52 的② 落地；顺带判出 B-82） | 已跑（红） |
| `c539687e717160e243f8c5e782b42b690010170a` | 2026-10-04 | fix(media): 把"秒还是微秒"写进类型 —— 探测结果的时长再也不能被静默读错（关闭 G-75；B2 收尾） | 已跑（红） |
| `8f1b53a2ca1d744704cdca05f4da73420530e9f5` | 2026-10-04 | feat(jianying,desktop,ui): 让"把锚另存一份到别处"变成用户点得到的一件事（G-79 的外壳入口；"别处"本身被判出来） | 已跑（红） |
| `b54b2a2fd658faa95a8538240746c9057694748c` | 2026-10-03 | feat(jianying): 把外部锚真的送出去 —— 交付件、独立核对、以及一条会红的对照（G-79 的"送出去"那一半；新登记 G-91） | 已跑（缺 macOS） |
-->

## 4. 已绿记录（**状态写 `已绿` 时，链接记在这里**）

| 提交 | run（判据：9 个 hosted job 全成功；自托管三个按守卫 skipped） | 时刻 |
|---|---|---|
| `8055b53`（B-83 修复） | https://github.com/Amery00/DraftLink/actions/runs/41270945436 | 2026-11-01 12:01（本地） |
| `1ddaf35`（docs(ci-outage) 台账提交） | https://github.com/Amery00/DraftLink/actions/runs/41271029254 | 2026-11-01 12:08（本地） |

> 为什么链接不塞进表格的状态列：`scripts/check-ci-outage.mjs` 只认**四个整词**
> （`待补跑` / `已绿` / `已跑（红）` / `已跑（缺 macOS）`，带任何修饰都会被判 `status-unknown`）；
> 而"结论必须附 run 链接"这条要求本身是对的，因此链接记在这张表（绿）与 §5（红/缺）里 ——
> 两者都能满足，不靠"脚本放宽一点"。
>
> **判"已绿"的边界（2026-11-07 补记）**：`8055b53` / `1ddaf35` 那两次真的是 **9 个 hosted job
> 全成功（含 macOS）**；而 2026-11-07 的补跑里 macOS job **一次都没被分配 runner**（§5），
> 所以那 20 笔最多只能到 `已跑（缺 macOS）` / `已跑（红）` —— **没有一笔在这天被记成 `已绿`**。
> 这条边界是刻意的：`已绿` 不许因为"其余 8 个都绿了"而被降格使用。
**门禁**：`node scripts/check-ci-outage.mjs`
- 默认（校验）：表必须**恰好覆盖**区间内的每一笔提交（少一笔 ⇒ FAIL；多出一个不在区间里的 sha ⇒ FAIL），
  并报出还有几笔是 `待补跑`（**待补跑不算失败** —— 它是**已登记的**义务，见 G-91；但**必须看得见**）；
- `--update`：从 `git log 32af50e..HEAD --until=2026-11-02` 重新生成表格（**保留已有状态**，新提交默认 `待补跑`）。

**台账维护提交自身不进台账**：subject 以 `docs(ci-outage):` 开头的提交被**显式排除**
（理由自指：一张"必须覆盖区间内每一笔"的表**不可能包含它自己** —— 生成它时它还不存在）。
因此每轮收尾的做法是：① 提交本轮工作；② 跑 `--update`；③ 用 `docs(ci-outage): …` 这个 subject
把台账更新**单独提交一次** ⇒ 门禁仍绿，而区间里那一笔（本轮工作）已经被覆盖。
**排除靠 subject 前缀自报身份**，不靠"看日期"这种会漂移的判据。

> **为什么"待补跑"不判失败**：额度用尽不是我们的错，把它判红会让门禁长期红着、于是所有人
> 学会忽略它（与支持矩阵里"未验证的支持行"同一条取舍）。但**"忘记补跑"必须能被发现** ——
> 所以表格与区间的一致性由门禁判，而"还剩几笔"每次都打出来。

## 5. 补跑记录（**2026-11-07：20 笔逐笔补跑**，用户当场决定"全部补跑"）

**怎么跑的**：给每一笔提交打一个临时 tag（`ci-backfill-<short>`，走 `git push` —— 本机这把 PAT 对
`POST /git/refs` 返回 403，实测；反过来 `workflow_dispatch` 的 REST 接口是通的），再用
`POST /actions/workflows/nightly.yml/dispatches` 把 ref 指到**那个 tag**（`inputs.run_long_tests=false`
⇒ 自托管三个 job 按守卫 skipped）。tag 之间不共享 `concurrency` 组，因此多个 run 可以同时在队里；
跑完逐笔取结论与失败 job 的日志，最后删掉全部临时 tag（20:57 删完）。
**补跑脚本刻意做成可中断/可续跑**：状态写进一个本地 state 文件，已触发的不会再触发一次
（重复触发 = 重复烧额度）。

**逐笔结果**（判据：9 个 hosted job；自托管三个按守卫 skipped）：

| 提交 | run | 状态 | 红的判据 / 缺的那一环 |
|---|---|---|---|
| `93baaa1` | https://github.com/Amery00/DraftLink/actions/runs/42372660926 | 已跑（缺 macOS） | 8 个 hosted job 全绿（含 `test-l1` / `test-l2`）；macOS job 未分配 runner |
| `c70eb0f` | https://github.com/Amery00/DraftLink/actions/runs/42372646306 | 已跑（红） | `test-l1` / `test-l2` 红在 B-83 的两条判据（见下）；其余 6 个绿；macOS 未分配 runner |
| `c011d88` | https://github.com/Amery00/DraftLink/actions/runs/42372628780 | 已跑（红） | 同上（B-83 两条判据） |
| `c1e33c9` | https://github.com/Amery00/DraftLink/actions/runs/42372613426 | 已跑（红） | 同上 |
| `26fab21` | https://github.com/Amery00/DraftLink/actions/runs/42372599029 | 已跑（红） | 同上 |
| `794f27e` | https://github.com/Amery00/DraftLink/actions/runs/42372585558 | 已跑（红） | 同上 |
| `bb08d7a` | https://github.com/Amery00/DraftLink/actions/runs/42372571572 | 已跑（红） | 同上 |
| `18a802d` | https://github.com/Amery00/DraftLink/actions/runs/42372557299 | 已跑（红） | 同上 |
| `5b77fda` | https://github.com/Amery00/DraftLink/actions/runs/42372543849 | 已跑（红） | 同上 |
| `098bde6` | https://github.com/Amery00/DraftLink/actions/runs/42372531640 | 已跑（红） | 同上 |
| `fba7703` | https://github.com/Amery00/DraftLink/actions/runs/42372516576 | 已跑（红） | 同上 |
| `9bbb3e1` | https://github.com/Amery00/DraftLink/actions/runs/42372501943 | 已跑（红） | 同上 |
| `0e82683` | https://github.com/Amery00/DraftLink/actions/runs/42372482550 | 已跑（红） | 同上 |
| `0fc9dac` | https://github.com/Amery00/DraftLink/actions/runs/42372464551 | 已跑（红） | 同上 |
| `ff598eb` | https://github.com/Amery00/DraftLink/actions/runs/42372448345 | 已跑（红） | 同上 |
| `5c652be` | https://github.com/Amery00/DraftLink/actions/runs/42372433885 | 已跑（红） | 同上 |
| `d864b7e` | https://github.com/Amery00/DraftLink/actions/runs/42372420233 | 已跑（红） | 同上 |
| `c539687` | https://github.com/Amery00/DraftLink/actions/runs/42372406390 | 已跑（红） | 同上 |
| `8f1b53a` | https://github.com/Amery00/DraftLink/actions/runs/42372391854 | 已跑（红） | 同上（B-83 那两条判据正是在这一笔引入的） |
| `b54b2a2` | https://github.com/Amery00/DraftLink/actions/runs/42371344974 | 已跑（缺 macOS） | 8 个 hosted job 全绿；macOS job 未分配 runner（这一笔早于 B-83 那两条判据） |

**口径（2026-11-07 独立审计补记）**：这里的「20 个 run」= **20 笔补跑各一个 tag-ref run**；
当天另有 1 次**同一 sha 的 branch-ref 复跑实验**（`42372242272`，见上），合计 **21 个 dispatch run**。
**run 级 conclusion 的分布是 18 `failure` + 2 `cancelled` + 0 `success`** —— 那 2 笔 `cancelled` 正是
「已跑（缺 macOS）」（macOS job 被取消会把整条 run 也标成 cancelled），所以**判「跑过」要看 job 级证据，
不能用 `run.conclusion == success`**（下游脚本若按后者筛，会把这两笔漏掉）。

**两件必须写清的事**：

1. **18 笔的红是历史事实，不是"补跑没做好"**：那 18 笔全部红在**同一对**判据上 ——
   `delivery::tests::a_copy_that_lands_beside_the_original_is_refused`（`crates/jianying/src/delivery.rs` 第 683 行）
   与 `delivery::tests::where_the_copy_lands_decides_what_it_protects`（`delivery.rs:706`），
   也就是 **B-83**（`std::path::absolute` 在 Unix 上不折叠 `..` ⇒ "复制到工程目录里"没被识别）。
   这 18 笔是 `8f1b53a`（引入这两条判据）到 `c70eb0f` 之间的一段；到 **`8055b53`（B-83 修复）转绿**，
   之后的 `93baaa1` 也不再红。**换句话说：停摆期"本地全绿"掩盖的正是这一段 —— 逐笔补跑把它量化了。**
2. **macOS 一环一次都没跑起来（不是代码红）**：20 个 run 的 `build-three-targets（macos-14）`
   **全部在启动前被 GitHub 取消**（`runner_name` 为空、`steps=0`）。排除过的解释（每条都实跑）：
   ① **不是 tag-ref 怪癖** —— 同一个 sha（`b54b2a2`）换临时 branch ref 再 dispatch 一次的 run 是
   [`42372242272`](https://github.com/Amery00/DraftLink/actions/runs/42372242272)，macOS 同样被取消
   （8 个 hosted 全绿 + macOS cancelled）；② **不是一次性偶发** —— 对被取消的 job 做 `rerun-failed-jobs`，
   复跑依然被取消；③ macOS job 从创建到被取消的停留**最长 10.4 分钟**（≥6 分钟的有 6 笔）——
   也就是说它在队列里待过，只是**始终没有 runner 被分配**。
   **根因（2026-11-07 22:32 用户从 GitHub 设置页取实证）**：失败 job 上 GitHub 的原话是
   **`The configuration 'macos-14-arm64-us-default' is not supported`**；同页显示账户是
   **GitHub Free（$0/月）且未绑付款方式** ⇒ **Free + 无付款方式 = 私有仓的 macOS hosted runner 不被支持**（2026-12-27 仓库转公开后仍被取消，见 G-100）
   （"取消得那么快、又没有 runner"由此解释；11-01 还能跑、11-07 不能，是这之间失去的）。
   当时 **GitHub 状态页显示 "All Systems Operational"**，同一批 run 的 ubuntu / windows hosted job
   全部正常启动 ⇒ 这是**账户/仓库侧的 macOS runner 不可用**，不是本仓工作流或代码问题。
   环境缺口单独登记为 **G-100**（"CI 上 macOS hosted runner 拿不到 ⇒ 三端构建的 macOS 那一端仍无 CI 判据"）。
   **因此这 20 笔没有一笔被记成 `已绿`**（`已绿` 要求 9 个 hosted job 全成功，见 §4 的边界说明）。

**顺带记下的额度事实（2026-11-07 独立实测 + 用户提供的设置页实证）**：20 个 run 的 hosted job
**实跑墙钟合计 8.1 小时**（另有 macOS 排队 99.5 分钟 —— 因未分配 runner 而**不计费**）；
按旧口径（macOS ×10、Windows ×2；本批 macOS 为 0）折算约 **699 分钟**（Windows 按 ×1 则是 567）。

但**账户实际是按美元计量的**：设置页显示 11 月 **included usage `$12.00`、已用 `$10.13`**
（重置于 24 天后，≈ 12-01），本月 gross 用量 `$10.16` 全被折扣覆盖、应付 **`$0`**。
**也就是说这批补跑（20 个 run，加上之后几次 push 触发的 nightly）几乎用尽了 11 月的 CI 预算** ——
原句写的"远低于 2,000/月的免费额度"是把旧口径（2,000 分钟）当成了当前事实，**已更正**。
在这条额度下，**真正的限制是预算；macOS 还要额外遇到"Free 计划不支持"**。
⇒ 到 12-01 之前每次 push 都要算成本，**纯文档提交应带 `[skip ci]`**（本文件最后两笔文档提交就是这么推送的）。

## 6. 第二次停摆（**2026-11-07 起：预算耗尽**）

> 用户 2026-11-07 提醒"CI 又没额度了"。实测口径见 §5 的额度段：11 月 included usage **`$12.00`、已用 `$10.13`**（≈12-01 重置），
> 因此**从 `744beb7` 之后**的提交不再有真实 CI 结果。

| 事实 | 值 |
|---|---|
| 停摆起点 | `744beb7`（2026-11-07 最后一笔"推送即可被 CI 验证"的提交；之后的提交只在本地验证） |
| 预计恢复 | **2026-12-01**（UTC 月界 ≈ 本地 12-01 08:00）；或账户绑付款方式/升级计划（与 G-100 同一件事）→ **实际恢复：2026-12-05**（当天 10:26 的定时 nightly 真的启动了 job，见 §6.2） |
| 这段时间的验证口径 | **本地门禁全绿 + 已推送**；**纯文档/死数据提交带 `[skip ci]`**（省预算、不制造"0 步失败"的假红 run）；代码提交正常推，但**不得**声称有 CI 结果 |
| 恢复后要做 | ~~把脚本里的 `SECOND_OUTAGE_UNTIL`（当前 `2026-12-01`）改成**实际恢复日**~~ → **已完成（2026-12-05）**：常量改成 `2026-12-05`、`--update` 重算 §6.1（**5 行**：4 `已跑（红）` + 1 `已跑（缺 macOS）`、0 `待补跑`）、逐笔补跑记录见 §6.2 |

**为什么第 94 轮还是把台账扩到了第二次停摆（§6.1）**：上一版这里写的是"等恢复那天再扩"——但那样在恢复日之前
**没有任何门禁盯着这一段停摆的提交**（G-97 / G-72 那三笔就是这样裸奔的）。改法是：第二块的**起点固定**（`744beb7`）、
**终点用「预期恢复日」封口**（`2026-12-01`，脚本里是 `SECOND_OUTAGE_UNTIL`）—— 它仍然是一个**有限区间**
（不是"永远要更新"）；恢复那天把终点改成实际日期、跑 `--update`、逐笔补跑即可。

**这一节与 §5 的关系**：§5 是第一次停摆（额度用尽 → 11-01 恢复）的逐笔补跑记录；§6 是第二次（预算耗尽 → 12-01 预期恢复）。
两次都遵守同一条义务：**恢复后对停摆期每一笔各跑一次**，而不是只看 HEAD。

### 6.1 第二次停摆的台账（**由 `node scripts/check-ci-outage.mjs --update` 生成**）

> 与 §3 同一套格式与门禁；**两个窗口各一块**（第一次停摆到 2026-11-02 封口，第二次从 `744beb7` 起）。
> 状态词同样是四种：`待补跑` / `已绿` / `已跑（红）` / `已跑（缺 macOS）`；红与缺都要附 run 链接（§4/§5 的做法照搬）。

<!-- ci-outage-commits-2
| 提交 | 日期 | 说明 | 状态 |
|---|---|---|---|
| `bc29313ad75e5eabfe47f1cb97251f6012d2dc1a` | 2026-12-05 | fix(desktop): G-97 的判据在非 Windows 上红 —— 硬编码 Windows 路径（B-84，CI 恢复后首跑判出） | 已跑（缺 macOS） |
| `81fd76f00086218f89acff92b76c6db5fdc29791` | 2026-12-05 | feat(desktop,ui): 协作者栏接上真数据通路 —— G-86 的 ③ 协作者栏那一路（第 95 轮） | 已跑（红） |
| `035b8b33f67c99c45a07842b10e0fd893465185d` | 2026-11-13 | refactor(sync,server): L3 驱动改调生产结算 —— G-72 关闭（第 93 轮） [skip ci] | 已跑（红） |
| `2ef705cc287d61dc4a43049d34f132128e2e5428` | 2026-11-13 | refactor(sync): 抽出 settle_push_response —— G-72 第一步；第二步撞到 L3 期望值冲突（留下证据） [skip ci] | 已跑（红） |
| `5774523b156f0897eccceb25e82c712f96f0ee1a` | 2026-11-13 | feat(desktop): 交付形态启动失败时在屏幕上给出报告 —— G-97 关闭（第 91 轮） [skip ci] | 已跑（红） |
-->

### 6.2 第二次停摆的逐笔补跑记录（**2026-12-05**）

> 口径与 §5 相同：**每笔各跑一次**（临时 tag `ci-backfill-<短 sha>` + `workflow_dispatch`，`run_long_tests=false`），
> 不是只看 HEAD。每笔都真的跑完：**8 个 hosted job 启动**（`runner_name` 非空、`steps>0`），
> `build-three-targets（macos-14）` 照旧**启动前即被取消**（G-100 不变 ⇒ 这个账户上结构性地不可能出现 `已绿`）。

| 提交 | 触发方式 | run | 结论 | 说明 |
|---|---|---|---|---|
| `5774523`（G-97） | 补跑（tag） | [47533536939](https://github.com/Amery00/DraftLink/actions/runs/47533536939) | **已跑（红）** | `test-l1` 红在 **B-84**（G-97 的判据硬编码 Windows 路径，Linux 上路径分隔符不同）；其余 7 个 hosted job 绿；macOS 取消 |
| `2ef705c`（G-72 第一步） | 补跑（tag） | [47533540075](https://github.com/Amery00/DraftLink/actions/runs/47533540075) | **已跑（红）** | 同上：`test-l1` 红在 B-84（那笔提交里已经有 G-97 的判据） |
| `035b8b3`（G-72 关闭） | 补跑（tag） | [47533543116](https://github.com/Amery00/DraftLink/actions/runs/47533543116) | **已跑（红）** | 同上 |
| `81fd76f`（第 95 轮功能提交） | 推送即触发（`push` → nightly） | [47533293120](https://github.com/Amery00/DraftLink/actions/runs/47533293120) | **已跑（红）** | 同一条 B-84 红；这一笔的意义是"恢复后的第一笔**推送即被 CI 验证**"，不再需要补跑 |
| `bc29313`（B-84 修复） | 推送即触发 | [47533504459](https://github.com/Amery00/DraftLink/actions/runs/47533504459) | **已跑（缺 macOS）** | **8 个 hosted job 全绿**（含 Ubuntu 的 `test-l1` —— B-84 修复的直接证据）；运行整体 `cancelled` 只因 macOS job 被取消（G-100） |

**恢复的实证**（不是"日期到了所以应该恢复了"）：2026-12-05 **10:26Z** 的定时 nightly（run [47509381323](https://github.com/Amery00/DraftLink/actions/runs/47509381323)，`ac6b7f8`）**真的启动了 job** ——
`lint-rust` / `build-three-targets（ubuntu/windows）` / `ui-typecheck` / `test-l2` / `test-l3` / `codegen-consistency` 全部 success、`test-l1` 红在 **B-84**、macOS 取消。
也就是说"预算恢复"在本日 10:26 已被实测；本轮随后用 4 个 run（3 笔补跑 + B-84 修复那一笔）把 §6.1 的 5 行全部变成"跑过"。

**两点诚实边界**：
① **没有一笔能记 `已绿`**：`已绿` 要求 9 个 hosted job 全成功，而 macOS job 在这个账户上拿不到（G-100）⇒ 最多只能到 `已跑（缺 macOS）`（`bc29313` 就是这种"除 macOS 外全绿"的形态）。
② 台账只为"停摆期提交"而设：`ac6b7f8` 的 subject 以 `docs(ci-outage)` 开头，按脚本的 `LEDGER_COMMIT_PREFIX` 过滤**不进区间**（台账提交本身不需要行）；`81fd76f` / `bc29313` 之所以落进第二窗口，是因为 `--until=2026-12-05` 按**自然日**封口，而它们恰好是同一天——它们各自有推送触发的 run，属于"已跑"，不是"漏跑"。
**边界写法的教训（B-85，2026-12-18 判出）**：`--until=` 封口**必须写完整时刻**。git 会把"当前时钟"补进裸日期 —— 2026-12-05 深夜跑时窗口二是 5 笔（PASS），2026-12-18 20:38 再跑同一条命令变成 3 笔，台账里两笔 12-05 的提交当场被判成 `row-unknown`。现在封口写成 `2026-12-05 23:59:59`（窗口一 `2026-11-02 00:00:00`），结果不再随运行时刻变化；证伪做过一次（改回裸日期 ⇒ 当场 `FAIL [row-unknown]` ×2，见 `known-gaps.md` 的 B-85 行）。
