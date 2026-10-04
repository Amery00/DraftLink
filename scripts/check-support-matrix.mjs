#!/usr/bin/env node
// 剪映支持矩阵 ↔ 代码白名单 ↔ 交付手册阻断项的**三方一致**（G-23 / WS4-07，第 80 轮）。
//
// # 它防的是哪三种烂掉（都不报错、只是悄悄变旧）
//
//   1. **文档与代码两份白名单漂移**：文档说 `5.9` 支持、代码里却删了 ⇒ 用户照着文档做事，
//      投影器拒绝；反过来更糟（代码放行、文档说不行）。
//   2. **"支持"行没有依据**：矩阵里写"支持"却不说是**真机跑过**还是**承诺的形态** ——
//      而"把没验证过的版本写成支持，等于把打不开草稿的风险转嫁给剪辑师"（`version.rs` 自己写着）。
//   3. **未验证的支持行悄悄从交付阻断项里消失**：交付手册把 G-23 列为阻断项，
//      一旦有人把它拿掉而矩阵仍然没有真机依据，交付现场就会拿一份"看起来已经确认过"的矩阵去承诺。
//
// # 判据的边界
//
// 只查**一致性**与**状态可见性**：不查"某一版剪映到底能不能开"（那要真机，属 L6 / 人；
// 见 `docs/process/support-matrix.md` §4 的回归流程）。也不检查报告模板的措辞。
//
// 用法：`node scripts/check-support-matrix.mjs`（无参数；退出码 0 = 一致）

import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const MATRIX_PATH = "docs/process/support-matrix.md";
const CODE_PATH = "crates/jianying/src/version.rs";
const HANDBOOK_PATH = "docs/process/private-delivery.md";

/** 三态（**用户可见**）词汇；代码里的第四态 `Unknown` 与 `Unsupported` 同为"只读守护"。 */
const SUPPORTED = "支持";
const DEGRADED = "降级";
const READ_ONLY = "只读守护";

function readSource(relPath) {
  try {
    return readFileSync(resolve(repoRoot, relPath), "utf8");
  } catch (error) {
    return { error: `${relPath} 读不到：${error.message}` };
  }
}

// ---------------------------------------------------------------------------
// 解析器
// ---------------------------------------------------------------------------

/** 代码里的白名单：`supported_prefixes: vec!["5.9".to_string()]` 与 degraded 那一行。 */
export function parseCodePrefixes(source) {
  const grab = (field) => {
    const pattern = new RegExp(`${field}\\s*:\\s*vec!\\[([\\s\\S]*?)\\]`);
    const match = pattern.exec(source);
    if (match === null) return null;
    return [...match[1].matchAll(/"([^"]+)"/g)].map((item) => item[1]);
  };
  return {
    supported: grab("supported_prefixes"),
    degraded: grab("degraded_prefixes"),
  };
}

/** 文档 §2 那张表：`| 前缀 | 状态 | 依据 |`（**只扫 §2 那一节** —— §1 是代码四态 ↔ 用户三态的映射表，
 *  形状一模一样，不限定范围就会把它也当成矩阵行，从而报出一串噪声）。 */
export function parseMatrixRows(source) {
  const rows = [];
  const lines = source.split("\n");
  let inside = false;
  for (const line of lines) {
    if (/^##\s*2\./.test(line)) {
      inside = true;
      continue;
    }
    if (inside && /^##\s/.test(line)) break;
    if (!inside) continue;
    if (!line.startsWith("|")) continue;
    const cells = line
      .split("|")
      .map((cell) => cell.trim())
      .filter((cell, index, all) => !(index === 0 || index === all.length - 1));
    if (cells.length < 3) continue;
    const [prefix, state, evidence] = cells;
    if (prefix === "版本前缀" || /^-+$/.test(prefix)) continue;
    // 反引号里的前缀原样取（`` `5.9` ``）⇒ 去掉反引号。
    const clean = prefix.replace(/`/g, "");
    if (clean.length === 0) continue;
    rows.push({ prefix: clean, state, evidence });
  }
  return rows;
}

/**
 * 「这一行的依据里有没有**真机运行记录**」。
 *
 * 约定写在 `support-matrix.md`：真机跑过的行必须写 `真机运行：YYYY-MM-DD`，
 * 没跑过的写 `尚无真机依据`。判据认的是**那个带日期的标记**，而不是"依据里出现过『真机』两个字"
 * —— 后者会被 `尚无真机依据` 这种句子骗过去（本脚本初版就是这么写的，被自己的夹具照出来了）。
 */
export function hasRealMachineRun(evidence) {
  return /真机运行：\s*\d{4}-\d{2}-\d{2}/.test(evidence);
}

/** 交付手册的阻断项编号（`<!-- delivery-blockers … -->` 块里的第一列）。 */
export function parseBlockerIds(source) {
  const block = /<!--\s*delivery-blockers\s*\n([\s\S]*?)-->/.exec(source);
  if (block === null) return null;
  const ids = [];
  for (const rawLine of block[1].split("\n")) {
    const match = /^(G-\d+)\s/.exec(rawLine.trim());
    if (match !== null) ids.push(match[1]);
  }
  return ids;
}

// ---------------------------------------------------------------------------
// 判据本体（纯函数：喂文本，返回问题清单 —— 便于夹具自检）
// ---------------------------------------------------------------------------

export function checkMatrix({ matrixSource, codeSource, handbookSource }) {
  const problems = [];
  const code = parseCodePrefixes(codeSource);
  const rows = parseMatrixRows(matrixSource);

  if (code.supported === null || code.degraded === null) {
    problems.push({
      kind: "code-unparsed",
      text: `${CODE_PATH} 里没解析到 supported_prefixes / degraded_prefixes —— 解析器坏了或代码换了形状（**空结果绝不能看起来像通过**）`,
    });
    return problems;
  }
  if (rows.length === 0) {
    problems.push({
      kind: "matrix-unparsed",
      text: `${MATRIX_PATH} 的 §2 表里一行都没解析到 —— 解析器坏了或表换了形状`,
    });
    return problems;
  }

  // ① 双向比对：支持 ↔ supported_prefixes；降级 ↔ degraded_prefixes。
  const states = new Map(rows.map((row) => [row.prefix, row.state]));
  for (const [label, codeList, expectedState] of [
    ["supported_prefixes", code.supported, SUPPORTED],
    ["degraded_prefixes", code.degraded, DEGRADED],
  ]) {
    for (const prefix of codeList) {
      const state = states.get(prefix);
      if (state === undefined) {
        problems.push({
          kind: "row-missing",
          text: `代码里的 \`${prefix}\`（${label}）在 ${MATRIX_PATH} 的 §2 表里没有对应行 —— 两份白名单已经漂移`,
        });
      } else if (state !== expectedState) {
        problems.push({
          kind: "state-mismatch",
          text: `\`${prefix}\` 在文档里是「${state}」，而代码把它算「${expectedState}」（${label}）`,
        });
      }
    }
  }
  for (const row of rows) {
    if (![SUPPORTED, DEGRADED, READ_ONLY].includes(row.state)) {
      problems.push({
        kind: "state-unknown",
        text: `\`${row.prefix}\` 的状态是 \`${row.state}\` —— 三态只有「${SUPPORTED}/${DEGRADED}/${READ_ONLY}」（代码里的 \`Unknown\` 与 \`Unsupported\` 都归「${READ_ONLY}」）`,
      });
      continue;
    }
    if (row.state === SUPPORTED || row.state === DEGRADED) {
      const expectedList = code[row.state === SUPPORTED ? "supported" : "degraded"];
      const otherList = code[row.state === SUPPORTED ? "degraded" : "supported"];
      if (!expectedList.includes(row.prefix) && !otherList.includes(row.prefix)) {
        problems.push({
          kind: "row-extra",
          text: `文档把 \`${row.prefix}\` 写成「${row.state}」，而代码的两份白名单里都没有它 —— 文档承诺了代码不认的事`,
        });
      }
      // 若它其实在**另一份**名单里，那是 `state-mismatch`（上面已经报过），这里不重复报。
    }
    if (row.evidence.length === 0 || /^(—|-|待补|TBD|todo)$/i.test(row.evidence)) {
      problems.push({
        kind: "evidence-empty",
        text: `\`${row.prefix}\` 那一行的「依据」是空的或占位 —— 矩阵没有依据就等于一串没人敢信的版本号`,
      });
    }
  }

  // ② "支持"行必须有**真机**依据；没有 ⇒ G-23 必须留在交付手册的阻断项里（联动约束）。
  const unverified = rows.filter(
    (row) => row.state === SUPPORTED && !hasRealMachineRun(row.evidence),
  );
  if (unverified.length > 0) {
    const blockers = parseBlockerIds(handbookSource);
    if (blockers === null) {
      problems.push({
        kind: "handbook-unparsed",
        text: `${HANDBOOK_PATH} 里没有阻断项块 —— 无法判定"未验证的支持行"是否已经出现在交付阻断项里`,
      });
    } else if (!blockers.includes("G-23")) {
      problems.push({
        kind: "unverified-not-blocked",
        text:
          `矩阵里有 ${unverified.length} 行「支持」**没有真机依据**（${unverified.map((row) => row.prefix).join("、")}），` +
          `而 ${HANDBOOK_PATH} 的阻断项里没有 G-23 ⇒ 交付现场会拿一份"看起来已经确认过"的矩阵去承诺`,
      });
    }
  }

  return { problems, unverified };
}

// ---------------------------------------------------------------------------
// 夹具自检（**每次运行都跑**；失败即 FAIL，绝不降级成 WARN）
// ---------------------------------------------------------------------------

function runSelfChecks() {
  const failures = [];
  const code = [
    "    pub fn stage0() -> Self {",
    "        Self {",
    '            supported_prefixes: vec!["5.9".to_string()],',
    '            degraded_prefixes: vec!["5.".to_string()],',
    "        }",
    "    }",
  ].join("\n");
  const table = (rows) =>
    [
      "## 2. 今天的矩阵",
      "",
      "| 版本前缀 | 用户可见状态 | 依据 |",
      "|---|---|---|",
      ...rows,
      "",
      "## 3. 下一节",
    ].join("\n");
  const withBlocker = (id) => `<!-- delivery-blockers\n${id} open 说明\n-->\n`;
  const fixtures = [
    {
      name: "一致（未验证的支持行 + G-23 是阻断项）⇒ 零问题",
      matrix: table([
        "| `5.9` | 支持 | `crates/jianying/src/version.rs` 的白名单；尚无真机依据 |",
        "| `5.` | 降级 | 同族前缀；未逐版本验证 |",
      ]),
      handbook: withBlocker("G-23"),
      expect: [],
    },
    {
      name: "文档多一行（代码不认）⇒ row-extra",
      matrix: table([
        "| `5.9` | 支持 | 真机运行：2026-01-02 |",
        "| `5.` | 降级 | 同族前缀 |",
        "| `6.0` | 支持 | 猜的 |",
      ]),
      handbook: withBlocker("G-23"),
      expect: ["row-extra"],
    },
    {
      name: "状态对不上代码 ⇒ state-mismatch",
      matrix: table([
        "| `5.9` | 降级 | 真机运行：2026-01-02 |",
        "| `5.` | 降级 | 同族前缀 |",
      ]),
      handbook: withBlocker("G-23"),
      expect: ["state-mismatch"],
    },
    {
      name: "支持行没真机运行记录、而 G-23 不在阻断项里 ⇒ unverified-not-blocked",
      matrix: table([
        "| `5.9` | 支持 | `crates/jianying/src/version.rs` 的白名单；尚无真机依据 |",
        "| `5.` | 降级 | 同族前缀 |",
      ]),
      handbook: withBlocker("G-12"),
      expect: ["unverified-not-blocked"],
    },
    {
      name: "状态词不认识 ⇒ state-mismatch（代码那一侧先报）+ state-unknown（行那一侧再报）",
      matrix: table([
        "| `5.9` | 大概行吧 | 真机运行：2026-01-02 |",
        "| `5.` | 降级 | 同族前缀 |",
      ]),
      handbook: withBlocker("G-23"),
      expect: ["state-mismatch", "state-unknown"],
    },
    {
      name: "§1 的映射表**不许**被当成矩阵行（只扫 §2）",
      matrix: [
        "## 1. 三态映射",
        "",
        "| 代码取值 | 用户可见状态 | 行为 |",
        "|---|---|---|",
        "| `VersionSupport::Supported` | **支持** | 正常投影 |",
        "",
        "## 2. 今天的矩阵",
        "",
        "| 版本前缀 | 用户可见状态 | 依据 |",
        "|---|---|---|",
        "| `5.9` | 支持 | 真机运行：2026-01-02 |",
        "| `5.` | 降级 | 同族前缀 |",
      ].join("\n"),
      handbook: withBlocker("G-23"),
      expect: [],
    },
  ];
  for (const fixture of fixtures) {
    let observed;
    try {
      observed = checkMatrix({
        matrixSource: fixture.matrix,
        codeSource: code,
        handbookSource: fixture.handbook,
      }).problems.map((problem) => problem.kind);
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

console.log("剪映支持矩阵 ↔ 代码白名单 ↔ 交付阻断项（G-23）");

const matrixRead = readSource(MATRIX_PATH);
const codeRead = readSource(CODE_PATH);
const handbookRead = readSource(HANDBOOK_PATH);

const problems = [];
for (const [path, value] of [
  [MATRIX_PATH, matrixRead],
  [CODE_PATH, codeRead],
  [HANDBOOK_PATH, handbookRead],
]) {
  if (!existsSync(resolve(repoRoot, path)) || typeof value !== "string") {
    problems.push({ kind: "io", text: typeof value === "string" ? `${path} 不存在` : value.error });
  }
}

let selfCheck = { failures: [], total: 0 };
if (problems.length === 0) {
  const code = parseCodePrefixes(codeRead);
  const rows = parseMatrixRows(matrixRead);
  console.log(
    `  代码白名单：支持 ${(code.supported ?? []).join("、") || "（空）"} / 降级 ${(code.degraded ?? []).join("、") || "（空）"}（${CODE_PATH}）`,
  );
  console.log(`  文档矩阵：${rows.length} 行（${MATRIX_PATH}）`);

  selfCheck = runSelfChecks();
  problems.push(...selfCheck.failures.map((text) => ({ kind: "self-check", text })));
  console.log(`  自检：${selfCheck.total - selfCheck.failures.length}/${selfCheck.total} 通过`);

  const result = checkMatrix({
    matrixSource: matrixRead,
    codeSource: codeRead,
    handbookSource: handbookRead,
  });
  for (const row of result.unverified) {
    console.log(
      `  ⚠️ 「支持」行没有真机依据：\`${row.prefix}\` —— 交付前必须补（support-matrix.md §4 的回归流程）；` +
        `在此之前 G-23 必须留在交付手册的阻断项里（本项由门禁联判）`,
    );
  }
  problems.push(...result.problems);
}

console.log("-".repeat(78));
if (problems.length === 0) {
  console.log("PASS 支持矩阵与代码白名单逐行一致，且未验证的支持行仍被列为交付阻断项");
  process.exit(0);
}
for (const problem of problems) {
  console.log(`FAIL [${problem.kind}] ${problem.text}`);
}
console.log(`\n汇总：PASS 0 · FAIL ${problems.length}`);
process.exit(1);
