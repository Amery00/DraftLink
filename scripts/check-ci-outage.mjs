#!/usr/bin/env node
// CI 停摆期的提交台账（G-91）：**区间内的每一笔提交都必须在表里**。
//
// # 它防的是哪一种烂掉
//
// 额度用尽（2026-10-03 → 2026-11-01）期间推上去的提交**没有 CI 跑过**，而恢复后要
// "对每一笔各跑一次"（不是只看 HEAD）。这句话如果只写在文档里，它的失效形态是：
// 恢复那天有人跑了 HEAD，然后**以为整段都验过了** —— 而中间某几笔引入的跨平台问题
// （ubuntu 的 `--frozen-lockfile`、三端构建、Linux 上的 WebKitGTK）就一直留在主干上。
// 因此：**表必须覆盖区间内的每一笔**（少一笔就红），而"还剩几笔待补跑"每次打出来。
//
// # 两种模式
//
//   node scripts/check-ci-outage.mjs            # 校验（默认）
//   node scripts/check-ci-outage.mjs --update   # 从 git 重算表格（保留已有状态）
//
// # 判据的边界
//
// 它不判"CI 到底跑没跑"（那要 GitHub 的 API 与凭证）：它判的是**台账与事实一致** ——
// 表里的 sha 集合 == 区间内的提交集合。**"已绿"是人的声明**，因此它必须带 run 链接（见文档 §2）。
//
// 用法：见上；退出码 0 = 台账与事实一致（可能有待补跑），1 = 不一致

import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const DOC_PATH = "docs/process/ci-outage.md";
/** 最后一笔**有真实 CI 结果**的提交（第 73 轮，run 37121927843）。 */
export const LAST_VERIFIED_SHA = "32af50e";
const BLOCK_START = "<!-- ci-outage-commits";
/**
 * **第二次停摆的台账块**（第 94 轮加）。
 *
 * 为什么要有第二块：`ci-outage.md` §1 的封口设计是"区间有限"（终点用日期封死），
 * 于是 2026-11-07 之后（预算耗尽 → 12-01 预期恢复）的提交**不在第一块里** ——
 * 而它们同样没有 CI 跑过。不把这一段也变成台账，"每一笔都要真的跑过"就出现一个
 * **没有任何门禁盯着的空档**。
 */
const BLOCK_START_2 = "<!-- ci-outage-commits-2";
/** 第二次停摆的起点（最后一笔"推送即可被 CI 验证"的提交）。 */
export const SECOND_OUTAGE_START = "744beb7";
/**
 * 第二次停摆的**实际**恢复日（2026-12-05：当天 10:26 的定时 nightly 真的启动了 job ——
 * `runner_name` 非空、`steps>0`，见 `ci-outage.md` §6.2）。
 *
 * 终点取"恢复日"而不是某笔提交：`git log` 用 `--until=` 封口，同一自然日内的提交
 * 都会落进这段区间 —— 当日两笔代码提交（`81fd76f` / `bc29313`）也因此被算进来，
 * 它们各自有推送触发的 run 作证据，不算"漏跑"。
 *
 * ⚠️ **必须写完整时刻，不能只写日期**（B-85，2026-12-18 判出）：git 的 `--until=<裸日期>`
 * 走 approxidate，会把"当前时钟"补进那个日期（`2026-12-05` 在 23:xx 运行时等于
 * 12-05 23:xx，在次日 20:38 运行时等于 12-05 20:38）⇒ 同一条命令在一天里的不同时刻
 * 给出**不同的提交集合**。实测：12-05 23:xx 时窗口二是 5 笔；12-18 20:38 再跑变成 3 笔，
 * 台账里两笔 12-05 的提交当场被判成 `row-unknown`。封口写成 `2026-12-05 23:59:59`
 * 之后结果不再随运行时刻变化。
 */
export const SECOND_OUTAGE_UNTIL = "2026-12-05 23:59:59";
const PENDING = "待补跑";
const VERIFIED = "已绿";
/**
 * **补跑过、但结果是红**（第 90 轮加）：它同样是"这一笔已经被真实 CI 跑过"的证据。
 *
 * 为什么必须有第三种状态：补跑途中必然遇到"当时的代码在别的平台上是红的"这种情况
 * （典型：B-83 在 Linux 上红、到修复那一笔才转绿）。把它记成 `待补跑` 是**假话**
 * （明明跑过），记成 `已绿` 更是假话。义务的原文是"每一笔都要真的跑一次"，
 * 不是"每一笔都必须绿" —— 因此状态词必须能把"跑过但红"如实说出来，
 * 详细原因与 run 链接记在文档 §5。
 */
const RAN_RED = "已跑（红）";
/**
 * **补跑过、但有一环根本没被分配 runner（第 91 轮加）**：第三种状态说的是"跑了、结果红"，
 * 而 2026-11-07 的补跑撞上的是另一种事实 —— **macOS hosted job 在启动前就被 GitHub 取消**
 * （`runner_name` 为空、`steps=0`，tag ref 与 branch ref 一样；GitHub 状态页当时无事故），
 * 于是那一次 run 的结论是 `cancelled`，但它的其余 8 个 hosted job **全绿**。
 *
 * 把它记成 `已绿` 是假话（macOS 那一环确实没有结果）；记成 `已跑（红）` 也是假话
 * （没有任何 job 红）。**义务的原文是"每一笔都要真的跑一次"，状态词就必须能把
 * "跑了、但有一环因环境原因没跑"如实说出来** —— 详细原因与 run 链接见文档 §5，
 * 环境缺口本身登记为 G-100。
 */
const RAN_NO_MACOS = "已跑（缺 macOS）";
/**
 * **台账维护提交自身不进台账**：这类提交（subject 以本前缀开头）被排除在区间之外。
 * 理由是自指：一张"必须覆盖区间内每一笔"的表**不可能包含它自己**（生成它时它还不存在）。
 * 因此维护提交用一个固定的 subject 前缀自报身份，门禁据此排除 —— 排除是**显式**的，
 * 不靠"看日期"这种会漂移的判据。
 */
export const LEDGER_COMMIT_PREFIX = "docs(ci-outage):";

/** 区间内的提交：`sha | 日期 | 说明`（由 git 提供，**不是人写的**）。 */
export function commitsInWindow(lastVerified = LAST_VERIFIED_SHA, until = "2026-11-02 00:00:00") {
  const output = execFileSync(
    "git",
    [
      "log",
      // 起点用 **sha**（边界那一笔不能靠日期猜），终点用**日期封口**（停摆期是有限的：
      // 2026-11-01 额度重置，之后的新提交不属于停摆期 —— 否则这张表会被要求**永远**更新下去）。
      `${lastVerified}..HEAD`,
      `--until=${until}`,
      "--format=%H%x7c%ad%x7c%s",
      "--date=short",
    ],
    { cwd: repoRoot, encoding: "utf8" },
  );
  return output
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
    .filter((line) => !line.split("|")[2]?.startsWith(LEDGER_COMMIT_PREFIX))
    .map((line) => {
      const [sha, date, subject] = line.split("|");
      return { sha: sha ?? "", date: date ?? "", subject: subject ?? "" };
    });
}

/** 解析文档里的台账块：`| sha | 日期 | 说明 | 状态 |`。 */
export function parseLedger(source, blockStart = BLOCK_START) {
  const start = source.indexOf(blockStart);
  if (start < 0) return null;
  const end = source.indexOf("-->", start);
  if (end < 0) return null;
  const block = source.slice(start, end);
  const rows = [];
  for (const line of block.split("\n")) {
    if (!line.trim().startsWith("|")) continue;
    const cells = line
      .split("|")
      .map((cell) => cell.trim())
      .filter((cell, index, all) => !(index === 0 || index === all.length - 1));
    if (cells.length < 4) continue;
    const [sha, date, subject, status] = cells;
    // 表头与分隔行不是数据（第一版把它当成了数据，于是报出"台账里的 `提交` 不在区间内"）。
    if (sha === "提交" || /^-+$/.test(sha) || sha.includes("sha")) continue;
    rows.push({ sha: sha.replace(/`/g, ""), date, subject, status });
  }
  return { rows, start, end };
}

/**
 * **判据本体**（纯函数：喂提交列表与台账行，返回问题清单 —— 便于夹具自检）。
 *
 * 只判"集合一致"：缺一笔 ⇒ FAIL；多一个不在区间里的 sha ⇒ FAIL。状态由人维护。
 */
export function compareLedger(commits, rows) {
  const problems = [];
  const wanted = new Set(commits.map((commit) => commit.sha));
  const have = new Set(rows.map((row) => row.sha));
  for (const commit of commits) {
    if (!have.has(commit.sha)) {
      problems.push({
        kind: "commit-missing",
        text: `区间内的提交 \`${commit.sha.slice(0, 7)}\`（${commit.date} ${commit.subject.slice(0, 40)}）不在台账里 —— 恢复后会漏跑它`,
      });
    }
  }
  for (const row of rows) {
    if (!wanted.has(row.sha)) {
      problems.push({
        kind: "row-unknown",
        text: `台账里的 \`${row.sha.slice(0, 7)}\` 不在区间 \`${LAST_VERIFIED_SHA}..HEAD\` 内 —— 可能区间起点被改错了`,
      });
    }
    if (
      row.status !== VERIFIED &&
      row.status !== PENDING &&
      row.status !== RAN_RED &&
      row.status !== RAN_NO_MACOS
    ) {
      problems.push({
        kind: "status-unknown",
        text:
          `台账里 \`${row.sha.slice(0, 7)}\` 的状态是 \`${row.status}\` —— ` +
          `只有「${PENDING}」「${VERIFIED}」「${RAN_RED}」「${RAN_NO_MACOS}」四种` +
          `（绿/红/缺都必须附 run 链接，见文档 §4/§5）`,
      });
    }
  }
  const pending = rows.filter((row) => row.status === PENDING).length;
  const ranRed = rows.filter((row) => row.status === RAN_RED).length;
  const ranNoMacos = rows.filter((row) => row.status === RAN_NO_MACOS).length;
  return { problems, pending, ranRed, ranNoMacos, verified: rows.length - pending - ranRed - ranNoMacos };
}

/** 用提交列表重算台账（**保留已有状态**；新提交默认待补跑）。 */
export function renderLedger(commits, rows) {
  const previous = new Map(rows.map((row) => [row.sha, row.status]));
  const lines = ["| 提交 | 日期 | 说明 | 状态 |", "|---|---|---|---|"];
  for (const commit of commits) {
    const status = previous.get(commit.sha) ?? PENDING;
    const subject = commit.subject.replace(/\|/g, "/");
    lines.push(`| \`${commit.sha}\` | ${commit.date} | ${subject} | ${status} |`);
  }
  return lines.join("\n");
}

// ---------------------------------------------------------------------------
// 夹具自检（**每次运行都跑**）
// ---------------------------------------------------------------------------

function runSelfChecks() {
  const failures = [];
  const commits = [
    { sha: "a".repeat(40), date: "2026-10-04", subject: "第一笔" },
    { sha: "b".repeat(40), date: "2026-10-04", subject: "第二笔" },
  ];
  const rows = (items) =>
    items.map((item) => ({ sha: item, date: "2026-10-04", subject: "x", status: PENDING }));
  const fixtures = [
    { name: "全覆盖 ⇒ 零问题（待补跑不算失败）", rows: rows(commits.map((c) => c.sha)), expect: [] },
    { name: "少一笔 ⇒ commit-missing", rows: rows([commits[0].sha]), expect: ["commit-missing"] },
    {
      name: "多一个区间外的 sha ⇒ row-unknown",
      rows: rows([...commits.map((c) => c.sha), "c".repeat(40)]),
      expect: ["row-unknown"],
    },
    {
      name: "状态词不认识 ⇒ status-unknown",
      rows: [{ sha: commits[0].sha, date: "x", subject: "y", status: "不知道" }],
      expect: ["commit-missing", "status-unknown"],
    },
    {
      // 第三种状态是"跑过但红"：它必须是**合法**的（否则只能谎报成待补跑/已绿）。
      name: "『已跑（红）』是合法状态（只报缺的那一笔）",
      rows: [
        { sha: commits[0].sha, date: "x", subject: "a", status: RAN_RED },
        { sha: commits[1].sha, date: "x", subject: "b", status: VERIFIED },
      ],
      expect: [],
    },
    {
      // 第四种状态是"跑了、但 macOS 那一环没被分配 runner"：同样必须是**合法**的。
      name: "『已跑（缺 macOS）』是合法状态（只报缺的那一笔）",
      rows: [
        { sha: commits[0].sha, date: "x", subject: "a", status: RAN_NO_MACOS },
        { sha: commits[1].sha, date: "x", subject: "b", status: RAN_RED },
      ],
      expect: [],
    },
  ];
  for (const fixture of fixtures) {
    let observed;
    try {
      observed = compareLedger(commits, fixture.rows).problems.map((problem) => problem.kind);
    } catch (error) {
      failures.push(`夹具「${fixture.name}」抛异常：${error.message}`);
      continue;
    }
    if (JSON.stringify(observed) !== JSON.stringify(fixture.expect)) {
      failures.push(
        `夹具「${fixture.name}」期望 ${JSON.stringify(fixture.expect)}，实际 ${JSON.stringify(observed)}`,
      );
    }
  }
  return { failures, total: fixtures.length };
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

const update = process.argv.includes("--update");
console.log("CI 停摆期提交台账（G-91）");

const self = runSelfChecks();
console.log(`  自检：${self.total - self.failures.length}/${self.total} 通过`);

let source;
try {
  source = readFileSync(resolve(repoRoot, DOC_PATH), "utf8");
} catch (error) {
  console.log(`FAIL [io] ${DOC_PATH} 读不到：${error.message}`);
  console.log(`\n汇总：PASS 0 · FAIL 1`);
  process.exit(1);
}
// 窗口定义：**每一段停摆各一块台账**（起点用 sha、终点用日期封口，理由见 §1）。
const WINDOWS = [
  {
    label: "第一次停摆（2026-10-03 额度用尽 → 2026-11-01 恢复）",
    marker: BLOCK_START,
    start: LAST_VERIFIED_SHA,
    // 完整时刻（B-85）：裸日期会被 git 用"当前时钟"补全，窗口边界随之漂移。`11-02 00:00:00` = 11-01 全天截止。
    until: "2026-11-02 00:00:00",
  },
  {
    label: "第二次停摆（2026-11-07 预算耗尽 → 2026-12-05 恢复）",
    marker: BLOCK_START_2,
    start: SECOND_OUTAGE_START,
    until: SECOND_OUTAGE_UNTIL,
  },
];

if (update) {
  // **逐窗口重算**：每处理一个窗口就重新读一遍文件（前一次改写会移动偏移量）。
  for (const win of WINDOWS) {
    const current = readFileSync(resolve(repoRoot, DOC_PATH), "utf8");
    const ledger = parseLedger(current, win.marker);
    if (ledger === null) {
      console.log(`FAIL [ledger-missing] ${DOC_PATH} 里没有台账块 ${win.marker}（${win.label}）`);
      process.exit(1);
    }
    const commits = commitsInWindow(win.start, win.until);
    const table = renderLedger(commits, ledger.rows);
    const updated =
      current.slice(0, ledger.start) + `${win.marker}\n${table}\n` + current.slice(ledger.end);
    writeFileSync(resolve(repoRoot, DOC_PATH), updated, "utf8");
    console.log(`  已重算「${win.label}」：${commits.length} 行（已有状态保留）`);
  }
  process.exit(0);
}

const all = [...self.failures.map((text) => `FAIL [self-check] ${text}`)];
for (const win of WINDOWS) {
  console.log("-".repeat(78));
  console.log(`  「${win.label}」区间：${win.start}..HEAD（--until=${win.until}）`);
  const ledger = parseLedger(source, win.marker);
  if (ledger === null) {
    all.push(
      `FAIL [ledger-missing] ${DOC_PATH} 里没有台账块 ${win.marker} —— 这一段停摆没有任何门禁盯着：${win.label}`,
    );
    continue;
  }
  const commits = commitsInWindow(win.start, win.until);
  console.log(`  台账 ${ledger.rows.length} 行 / 区间内 ${commits.length} 笔提交`);
  const result = compareLedger(commits, ledger.rows);
  all.push(...result.problems.map((problem) => `FAIL [${problem.kind}] ${problem.text}`));
  console.log(
    `  状态：已绿 ${result.verified} / 已跑（红） ${result.ranRed} / 已跑（缺 macOS） ${result.ranNoMacos} / 待补跑 ${result.pending}`,
  );
  if (result.pending > 0) {
    console.log(
      `  ⚠️ 有 ${result.pending} 笔提交**没有 CI 跑过**（${win.label}）—— 恢复后必须逐笔补跑（不是只看 HEAD），` +
        `跑完把状态改成「${VERIFIED}」并附 run 链接`,
    );
  }
}
console.log("-".repeat(78));
if (all.length === 0) {
  console.log("PASS 每一段停摆台账都覆盖了它区间内的每一笔提交（待补跑是**已登记**的义务，不算失败）");
  process.exit(0);
}
for (const text of all) console.log(text);
console.log(`\n汇总：PASS 0 · FAIL ${all.length}`);
process.exit(1);
