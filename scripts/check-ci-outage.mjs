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
const PENDING = "待补跑";
const VERIFIED = "已绿";
/**
 * **台账维护提交自身不进台账**：这类提交（subject 以本前缀开头）被排除在区间之外。
 * 理由是自指：一张"必须覆盖区间内每一笔"的表**不可能包含它自己**（生成它时它还不存在）。
 * 因此维护提交用一个固定的 subject 前缀自报身份，门禁据此排除 —— 排除是**显式**的，
 * 不靠"看日期"这种会漂移的判据。
 */
export const LEDGER_COMMIT_PREFIX = "docs(ci-outage):";

/** 区间内的提交：`sha | 日期 | 说明`（由 git 提供，**不是人写的**）。 */
export function commitsInWindow(lastVerified = LAST_VERIFIED_SHA) {
  const output = execFileSync(
    "git",
    [
      "log",
      // 起点用 **sha**（边界那一笔不能靠日期猜），终点用**日期封口**（停摆期是有限的：
      // 2026-11-01 额度重置，之后的新提交不属于停摆期 —— 否则这张表会被要求**永远**更新下去）。
      `${lastVerified}..HEAD`,
      "--until=2026-11-02",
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
export function parseLedger(source) {
  const start = source.indexOf(BLOCK_START);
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
    if (row.status !== VERIFIED && row.status !== PENDING) {
      problems.push({
        kind: "status-unknown",
        text: `台账里 \`${row.sha.slice(0, 7)}\` 的状态是 \`${row.status}\` —— 只有「${PENDING}」与「${VERIFIED}」两种`,
      });
    }
  }
  const pending = rows.filter((row) => row.status === PENDING).length;
  return { problems, pending, verified: rows.length - pending };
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
const ledger = parseLedger(source);
if (ledger === null) {
  console.log(`FAIL [ledger-missing] ${DOC_PATH} 里没有台账块 —— 台账读不到就不能假装"已覆盖"`);
  process.exit(1);
}
const commits = commitsInWindow();
console.log(`  区间：${LAST_VERIFIED_SHA}..HEAD（${commits.length} 笔提交）`);

if (update) {
  const table = renderLedger(commits, ledger.rows);
  const updated =
    source.slice(0, ledger.start) + `${BLOCK_START}\n${table}\n` + source.slice(ledger.end);
  writeFileSync(resolve(repoRoot, DOC_PATH), updated, "utf8");
  console.log(`  已重算台账：${commits.length} 行（已有状态保留）`);
  process.exit(0);
}

const { problems, pending, verified } = compareLedger(commits, ledger.rows);
const all = self.failures
  .map((text) => `FAIL [self-check] ${text}`)
  .concat(problems.map((problem) => `FAIL [${problem.kind}] ${problem.text}`));
console.log(`  台账：${ledger.rows.length} 行（已绿 ${verified} / 待补跑 ${pending}）`);
if (pending > 0) {
  console.log(
    `  ⚠️ 还有 ${pending} 笔提交**没有 CI 跑过**（额度用尽，2026-11-01 重置）—— ` +
      `恢复后必须逐笔补跑（不是只看 HEAD），跑完把状态改成「${VERIFIED}」并附 run 链接`,
  );
}
console.log("-".repeat(78));
if (all.length === 0) {
  console.log("PASS 台账覆盖区间内的每一笔提交（待补跑是**已登记**的义务，不算失败）");
  process.exit(0);
}
for (const text of all) console.log(text);
console.log(`\n汇总：PASS 0 · FAIL ${all.length}`);
process.exit(1);
