#!/usr/bin/env node
// 私有化交付手册 ↔ 缺口登记表的**一致性**（G-22，第 79 轮）。
//
// # 为什么需要它（它防的是哪一种烂掉）
//
// `docs/process/private-delivery.md` 的 §10 列了"交付前**必须**解决"的阻断项，
// 每一条都引用一个缺口编号与它当时的**状态**。这类清单的腐坏方式非常具体：
//
//   1. **缺口已经关了，清单还写着"阻断"** ⇒ 现场的人去做一件已经做完的事，
//      或者更糟：他开始怀疑"这份手册是不是没人维护"（于是整份手册都被跳过）；
//   2. **缺口编号写错/写没了**（G-5 vs G-52）⇒ 引用一条不存在的缺口，
//      读者找不到上下文，只能自己猜；
//   3. **正文里提到一个从来没登记过的缺口** ⇒ 那是"承诺了一件没有着落的事"。
//
// 三种都**不报错**、只是悄悄变旧 —— 所以由这个脚本在门禁里说。
//
// # 判据的边界（写清楚，免得被当成为更强的保证）
//
// 它只查**一致性**（编号存在、状态与登记表一致），**不查内容对不对**：
// "这条阻断项是不是真的阻断"是人的判断。也不查手册的完整性（有没有缺章节）——
// 那种检查会退化成"标题必须叫某某名字"的形式主义。
//
// 用法：`node scripts/check-delivery-handbook.mjs`（无参数；退出码 0 = 一致）

import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const HANDBOOK_PATH = "docs/process/private-delivery.md";
const GAPS_PATH = "docs/process/known-gaps.md";

// ---------------------------------------------------------------------------
// 解析器
// ---------------------------------------------------------------------------

/** 读取文件（失败即基建故障：**不降级成 WARN**，否则"读不到"看起来像"没问题"）。 */
function readSource(relPath) {
  try {
    return readFileSync(resolve(repoRoot, relPath), "utf8");
  } catch (error) {
    return { error: `${relPath} 读不到：${error.message}` };
  }
}

/**
 * 缺口登记表里的 `G-xx → 状态`。
 *
 * 表格每一行以 `| **G-…** |` 开头，**最后一格**是状态列（`open` / `in-progress` / `closed`，
 * 可能带 `**`）。只认这一种形状：形状变了必须红（见 `parseGaps` 的自检断言），
 * 而不是"没解析到 ⇒ 零问题"。
 */
export function parseGaps(source) {
  const gaps = new Map();
  for (const line of source.split("\n")) {
    if (!/^\|\s*\*\*G-\d+\*\*\s*\|/.test(line)) continue;
    const idMatch = /\*\*(G-\d+)\*\*/.exec(line);
    if (idMatch === null) continue;
    const cells = line.split("|");
    // cells[0] 是行首竖线前的空串，最后一个元素是行尾竖线后的空串。
    const rawStatus = (cells.at(-2) ?? "").replace(/\*/g, "").trim();
    const status = ["open", "in-progress", "closed"].find((known) => rawStatus === known);
    gaps.set(idMatch[1], status ?? `未知状态(${rawStatus})`);
  }
  return gaps;
}

/** 手册里的阻断项块（`<!-- delivery-blockers ... -->`）与正文里提到的所有缺口编号。 */
export function parseHandbook(source) {
  const blockMatch = /<!--\s*delivery-blockers\s*\n([\s\S]*?)-->/.exec(source);
  const blockers = [];
  if (blockMatch !== null) {
    for (const rawLine of blockMatch[1].split("\n")) {
      const line = rawLine.trim();
      if (line.length === 0) continue;
      const parts = line.split(/\s+/);
      const [id, status] = parts;
      if (!/^G-\d+$/.test(id ?? "")) {
        blockers.push({ id: id ?? "", status: status ?? "", malformed: true });
        continue;
      }
      blockers.push({
        id,
        status: status ?? "",
        description: parts.slice(2).join(" "),
      });
    }
  }
  const mentioned = new Set(
    (source.match(/G-\d+/g) ?? []).map((id) => id.trim()),
  );
  return { blockers, mentioned, hasBlock: blockMatch !== null };
}

// ---------------------------------------------------------------------------
// 判据本体（纯函数：喂源码文本，返回问题清单 —— 便于夹具自检）
// ---------------------------------------------------------------------------

export function checkConsistency(handbookSource, gapsSource) {
  const problems = [];
  const gaps = parseGaps(gapsSource);
  const { blockers, mentioned, hasBlock } = parseHandbook(handbookSource);

  if (gaps.size === 0) {
    problems.push({
      kind: "gaps-unparsed",
      text: `在 ${GAPS_PATH} 里一个缺口编号都没解析到 —— 解析器坏了，或者表格形状变了（**空结果绝不能看起来像通过**）`,
    });
    return problems;
  }
  if (!hasBlock) {
    problems.push({
      kind: "blockers-missing",
      text: `${HANDBOOK_PATH} 里没有 \`<!-- delivery-blockers … -->\` 块 —— 阻断项清单是这份手册最有用的一节，缺了它交付现场就没有可核的清单`,
    });
    return problems;
  }

  // ① 每一条阻断项：编号必须存在、状态必须与登记表一致。
  for (const blocker of blockers) {
    if (blocker.malformed) {
      problems.push({
        kind: "blocker-malformed",
        text: `阻断项那一行的格式不是 \`G-xx 状态 说明\`：\`${blocker.id} ${blocker.status}\``,
      });
      continue;
    }
    const actual = gaps.get(blocker.id);
    if (actual === undefined) {
      problems.push({
        kind: "blocker-unknown",
        text: `阻断项引用了 ${GAPS_PATH} 里不存在的缺口 \`${blocker.id}\` —— 引用一条没有着落的事`,
      });
      continue;
    }
    if (actual !== blocker.status) {
      problems.push({
        kind: "blocker-status-stale",
        text:
          `阻断项 \`${blocker.id}\` 写的是 \`${blocker.status}\`，而登记表里它是 \`${actual}\` —— ` +
          `清单已经变旧：缺口一旦关闭（或开始处理），手册必须跟着改（否则现场的人在等一件已经做完的事）`,
      });
    }
  }

  // ② 正文里提到的每个缺口编号都必须存在（不许出现"幽灵编号"）。
  for (const id of mentioned) {
    if (!gaps.has(id)) {
      problems.push({
        kind: "mention-unknown",
        text: `${HANDBOOK_PATH} 提到了不存在的缺口 \`${id}\`（幽灵编号：读者找不到上下文）`,
      });
    }
  }

  return problems;
}

// ---------------------------------------------------------------------------
// 夹具自检（**每次运行都跑**；失败即 FAIL，绝不降级成 WARN）
// ---------------------------------------------------------------------------

function runSelfChecks() {
  const failures = [];
  // **夹具自带一份假登记表**：不依赖真表当前的状态 —— 否则"某个缺口今天恰好是 open"
  // 会变成夹具能不能过的隐藏前提（那种判据会在真正的缺口关闭那天莫名其妙地红）。
  const fixtureGaps = [
    "| # | 缺口 | 影响 | 阻塞谁 | 计划关闭阶段 | 负责人 | 状态 |",
    "|---|---|---|---|---|---|---|",
    "| **G-52** | x | y | z | w | @a | in-progress |",
    "| **G-12** | x | y | z | w | @a | **closed** |",
  ].join("\n");
  const fixtures = [
    {
      name: "一致的手册 ⇒ 零问题",
      source: "<!-- delivery-blockers\nG-52 in-progress 链路加密\n-->\n正文提到 G-52 与 G-12。\n",
      expect: [],
    },
    {
      name: "编号不存在 ⇒ blocker-unknown（正文里同一个幽灵编号也算一条）",
      source: "<!-- delivery-blockers\nG-999 open 不存在的缺口\n-->\n",
      expect: ["blocker-unknown", "mention-unknown"],
    },
    {
      name: "状态与登记表不一致 ⇒ blocker-status-stale",
      source: "<!-- delivery-blockers\nG-12 open 已经归档的缺口还写着阻断\n-->\n",
      expect: ["blocker-status-stale"],
    },
    {
      name: "正文提到幽灵编号 ⇒ mention-unknown",
      source: "<!-- delivery-blockers\nG-52 in-progress 链路加密\n-->\n正文提到 G-777。\n",
      expect: ["mention-unknown"],
    },
    {
      name: "没有阻断项块 ⇒ blockers-missing",
      source: "正文只提到 G-52。\n",
      expect: ["blockers-missing"],
    },
    {
      name: "阻断项那一行写歪了 ⇒ blocker-malformed",
      source: "<!-- delivery-blockers\n链路加密 open 少了编号\n-->\n",
      expect: ["blocker-malformed"],
    },
  ];
  for (const fixture of fixtures) {
    let observed;
    try {
      observed = checkConsistency(fixture.source, fixtureGaps).map((problem) => problem.kind);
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

const gapsRead = readSource(GAPS_PATH);
const handbookRead = readSource(HANDBOOK_PATH);

console.log("私有化交付手册 ↔ 缺口登记表一致性（G-22）");

const problems = [];
if (typeof gapsRead !== "string") {
  problems.push({ kind: "io", text: gapsRead.error });
} else if (typeof handbookRead !== "string") {
  problems.push({ kind: "io", text: handbookRead.error });
}

let selfCheck = { failures: [], total: 0 };
if (problems.length === 0) {
  const parsedGaps = parseGaps(gapsRead);
  console.log(`  缺口登记表：解析到 ${parsedGaps.size} 条缺口（${GAPS_PATH}）`);
  const handbook = parseHandbook(handbookRead);
  console.log(`  手册阻断项：${handbook.blockers.length} 条；正文提到 ${handbook.mentioned.size} 个缺口编号`);

  // 自检在**真比对之前**跑：先证明检查器看得见东西，再由它去判真源码。
  selfCheck = runSelfChecks();
  problems.push(...selfCheck.failures.map((text) => ({ kind: "self-check", text })));
  console.log(`  自检：${selfCheck.total - selfCheck.failures.length}/${selfCheck.total} 通过`);
  problems.push(...checkConsistency(handbookRead, gapsRead));
}

console.log("-".repeat(78));
if (problems.length === 0) {
  console.log("PASS 交付手册的阻断项与缺口登记表逐条一致");
  process.exit(0);
}
for (const problem of problems) {
  console.log(`FAIL [${problem.kind}] ${problem.text}`);
}
console.log(`\n汇总：PASS 0 · FAIL ${problems.length}`);
process.exit(1);
