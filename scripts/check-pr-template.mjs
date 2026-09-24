#!/usr/bin/env node
/**
 * check-pr-template.mjs
 * ============================================================================
 * DraftLink · PR 描述完整性校验（手册 §2 第 5 步 + §5.1 + §10 硬规矩 1）
 *
 * 存在理由：手册 §2 第 5 步的出口条件是「模板不全不进入评审」。
 *   "不全"如果只靠人判断，就会退化成"作者勾了框、评审者没核对"。
 *   本脚本把「留有实际内容」变成机械判定：空壳、只有勾选框、只有 HTML 注释
 *   （模板自带说明）都会被判为"没填"。
 *
 * 校验的四要素（对应 .github/pull_request_template/pull_request_template.md）：
 *   1. 关联判据            —— 没有判据的 PR 无法被验收（§2 第 9 步对着判据演示）
 *   2. 新增/修改的测试      —— 位置 + 层级（L1–L6）
 *   3. 性能影响            —— 无影响要给依据；有影响要给基线对比
 *   4. 新增的时序用例       —— 修 bug 时必填（§5.1：不允许只修代码不补用例）
 *
 * 第 5 要素「契约变更单链接」不在本脚本内判定：它由
 *   .github/workflows/contract-change.yml 单独作为必需状态检查强制，
 *   只在 PR 触碰 proto/ 、crates/model 、crates/jianying 投影映射时触发。
 *
 * 用法：
 *   node scripts/check-pr-template.mjs                    # CI：读环境变量 PR_BODY
 *   node scripts/check-pr-template.mjs --body-file x.md   # 本地：读文件
 *   node scripts/check-pr-template.mjs --soft             # 本地演练：只警告不失败
 *
 * 退出码：0 = 模板齐备 / 1 = 有必需章节未填 / 2 = 无法取得 PR 描述（配置故障）
 * ============================================================================
 */

import { readFileSync, existsSync } from "node:fs";

const argv = process.argv.slice(2);

function argValue(name) {
  const i = argv.indexOf(name);
  return i >= 0 && argv[i + 1] ? argv[i + 1] : null;
}

const SOFT = argv.includes("--soft");
const BODY_FILE = argValue("--body-file");

let body = "";
let source = "";

if (BODY_FILE) {
  if (!existsSync(BODY_FILE)) {
    console.error(`✗ 无法读取 PR 描述文件：${BODY_FILE}`);
    process.exit(2);
  }
  body = readFileSync(BODY_FILE, "utf8");
  source = `文件 ${BODY_FILE}`;
} else if (process.env.PR_BODY && process.env.PR_BODY.trim() !== "") {
  body = process.env.PR_BODY;
  source = `环境变量 PR_BODY（PR #${process.env.PR_NUMBER ?? "unknown"}）`;
} else {
  console.error("✗ 未取得 PR 描述。");
  console.error("  CI 用法：通过 env PR_BODY=\"${{ github.event.pull_request.body }}\" 传入；");
  console.error("  本地用法：node scripts/check-pr-template.mjs --body-file 你的PR描述.md");
  process.exit(2);
}

/** 去掉 HTML 注释与 Markdown 引用块：模板自带的说明文字不算"作者填的内容"。 */
function stripTemplateNoise(text) {
  return text
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/^\s*>.*$/gm, "");
}

const cleaned = stripTemplateNoise(body);
const bodyLower = cleaned.toLowerCase();

// ---------------------------------------------------------------------------
// 章节定位：按 Markdown 标题切段（'## N. 标题'）
// ---------------------------------------------------------------------------
function sectionText(titleKeyword) {
  const lines = cleaned.split(/\r?\n/);
  let start = -1;
  let level = 99;
  for (let i = 0; i < lines.length; i += 1) {
    const m = lines[i].match(/^(#{1,6})\s+(.*)$/);
    if (m && m[2].includes(titleKeyword)) {
      start = i;
      level = m[1].length;
      break;
    }
  }
  if (start < 0) return null;
  const out = [];
  for (let i = start + 1; i < lines.length; i += 1) {
    const m = lines[i].match(/^(#{1,6})\s+/);
    if (m && m[1].length <= level) break;
    out.push(lines[i]);
  }
  return out.join("\n");
}

/** 判定一段文本是否"留有实际内容"：既不是空白，也不是纯占位词。 */
const PLACEHOLDER_RE = /^(待补充|待填|TBD|todo|to be determined|无|none|n\/a|na|-+|—+|\s*)$/i;
const PLACEHOLDER_ANYWHERE_RE = /(待补充|待填|TBD|请填写|XXXXXXXX)/i;

function substantiveLines(sec) {
  if (sec === null) return [];
  return sec
    .split(/\r?\n/)
    .map((l) => l.trim())
    // 去掉 Markdown 表格分隔行与空行
    .filter((l) => l !== "" && !/^\|[\s:|-]+\|$/.test(l))
    .filter((l) => !/^[-*]\s*\[[ xX]\]\s*$/.test(l));
}

function stripMarkup(line) {
  return line
    .replace(/^[-*]\s*\[[ xX]\]\s*/, "")
    .replace(/^[-*]\s+/, "")
    .replace(/^#+\s*/, "")
    .replace(/^\|/, "")
    .replace(/\|$/, "")
    .replace(/\|/g, " ")
    .replace(/`/g, "")
    .trim();
}

function hasSubstantive(sec) {
  return substantiveLines(sec).some((l) => {
    const t = stripMarkup(l);
    return t !== "" && !PLACEHOLDER_RE.test(t);
  });
}

// ---------------------------------------------------------------------------
// 判定
// ---------------------------------------------------------------------------
const findings = [];

function checkSection(id, title, required, sec, hint) {
  if (sec === null) {
    findings.push({
      id,
      title,
      status: required ? "fail" : "warn",
      detail: `缺少章节「${title}」—— PR 描述可能未使用模板`,
      hint,
    });
    return;
  }
  const lines = substantiveLines(sec);
  const filled = hasSubstantive(sec);
  const placeholder = lines.some((l) => PLACEHOLDER_ANYWHERE_RE.test(stripMarkup(l)));
  if (!filled) {
    findings.push({
      id,
      title,
      status: required ? "fail" : "warn",
      detail: `章节「${title}」没有实际内容（只勾了框或留空）`,
      hint,
    });
  } else if (placeholder) {
    findings.push({
      id,
      title,
      status: required ? "fail" : "warn",
      detail: `章节「${title}」仍含未替换的占位词`,
      hint,
    });
  } else {
    findings.push({ id, title, status: "pass", detail: "已填", hint: "" });
  }
}

const secCriteria = sectionText("关联判据");
const secTests = sectionText("新增/修改的测试");
const secPerf = sectionText("性能影响");
const secTimeline = sectionText("新增的时序用例");
const secContract = sectionText("契约变更单链接");
const secRisk = sectionText("风险自查");

checkSection(
  "1",
  "关联判据",
  true,
  secCriteria,
  "填：工作包编号 + 从《开发流与研发计划》抄录的判据**原文** + 当前状态。概括判据 = 未填。",
);

checkSection(
  "2",
  "新增/修改的测试",
  true,
  secTests,
  "填：测试位置 + 层级（L1 单元 / L2 属性 / L3 时序回放 / L4 性能基准 / L5 长跑 / L6 剪映版本回归）+ 覆盖的行为。",
);

checkSection(
  "3",
  "性能影响",
  true,
  secPerf,
  "填：勾选「无性能影响」并给依据，或给出基线与本次的对比数据。",
);

checkSection(
  "4",
  "新增的时序用例",
  true,
  secTimeline,
  "填：勾「不是 bug 修复」，或勾「是 bug 修复」并写出 tests/timeline-scenarios/scenarios/ 下的用例文件名（§5.1 硬要求）。",
);

checkSection(
  "5",
  "契约变更单链接",
  false,
  secContract,
  "若触碰 proto/ 、crates/model 、crates/jianying 投影映射，必须填 CHG-YYYY-NNN 编号与文件路径。",
);

checkSection(
  "6",
  "风险自查",
  false,
  secRisk,
  "按风险排序逐条回答：① 是否可能丢数据 ② 是否破坏收敛性/合法性 ③ 是否绕过契约 ④ 性能是否劣化 ⑤ 可读性。",
);

// ---------------------------------------------------------------------------
// 独立校验：填写了「契约变更单链接」时，编号格式必须合法
// ---------------------------------------------------------------------------
if (secContract !== null) {
  const markedTouched = /\[[xX]\]\s*触碰了契约/.test(secContract.replace(/\r/g, ""));
  const hasChgId = /CHG-\d{4}-\d{3}/.test(secContract);
  if (markedTouched && !hasChgId) {
    findings.push({
      id: "5b",
      title: "契约变更单编号格式",
      status: "fail",
      detail: "勾选了「触碰了契约」但未给出 CHG-YYYY-NNN 形式的变更单编号",
      hint: "示例：CHG-2026-001，文件位于 docs/contracts/CHG-2026-001-<短标题>.md",
    });
  } else {
    findings.push({
      id: "5b",
      title: "契约变更单编号格式",
      status: "pass",
      detail: markedTouched ? "已给出合法编号" : "未声明触碰契约（由 contract-change.yml 复核路径）",
      hint: "",
    });
  }
}

// 模板未使用（连第一个必需章节都没有）时的显著提示
if (secCriteria === null && secTests === null && secPerf === null) {
  findings.push({
    id: "0",
    title: "是否使用 PR 模板",
    status: "fail",
    detail: "PR 描述中找不到模板章节 —— 请使用 .github/pull_request_template/pull_request_template.md",
    hint: "仓库已配置 PR 模板，新建 PR 时会自动带入；若被手动清空，请重新填写。",
  });
}

// ---------------------------------------------------------------------------
// 报告
// ---------------------------------------------------------------------------
const fails = findings.filter((f) => f.status === "fail");
const warns = findings.filter((f) => f.status === "warn");

console.log("=".repeat(78));
console.log("DraftLink · PR 描述完整性校验（手册 §2 第 5 步：模板不全不进入评审）");
console.log("=".repeat(78));
console.log(`来源：${source}`);
console.log(`模式：${SOFT ? "--soft（本地演练：只警告，不失败）" : "CI（失败即阻塞 PR）"}`);
console.log("");
for (const f of findings) {
  const icon = f.status === "pass" ? "✓ PASS" : f.status === "warn" ? "⚠ WARN" : "✗ FAIL";
  console.log(`${icon}  [${f.id}] ${f.title}`);
  console.log(`        ${f.detail}`);
  if (f.status !== "pass" && f.hint) console.log(`        怎么填：${f.hint}`);
}
console.log("");
console.log("-".repeat(78));
console.log(`汇总：PASS ${findings.length - fails.length - warns.length} · WARN ${warns.length} · FAIL ${fails.length}`);
console.log("");
if (fails.length) {
  console.log("结论：退出码 1 —— PR 描述不完整。");
  console.log("      按手册 §2 第 5 步：**模板不全不进入评审**，评审者不得开始评审，直接退回作者补全。");
} else if (warns.length) {
  console.log("结论：退出码 0 —— 四要素齐备；存在可选章节未填（见 WARN）。");
} else {
  console.log("结论：退出码 0 —— PR 描述完整。");
}
console.log("=".repeat(78));

process.exit(fails.length && !SOFT ? 1 : 0);
