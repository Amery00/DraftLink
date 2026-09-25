#!/usr/bin/env node
// =============================================================================
// 文档链接一致性（G-31 的机械化）
//
// 为什么需要它：`docs/process/private-delivery.md` 与 `docs/postmortems/` 曾经
// **被别的文档引用却不存在** —— 读者会以为"文档丢了"而不是"还没写"。
// 这类问题人工排查必漏（一份仓库里有几百条相对链接），而它有一个廉价且确定的判据：
// **每一条指向本地文件的相对链接都必须存在**。
//
// 用法：
//   node scripts/check-doc-links.mjs          # 校验，失败时列出每一处
//   node scripts/check-doc-links.mjs --verbose
//
// 范围与边界（刻意写清楚，避免它变成"看起来在查、其实没查"）：
//   - 查**两类**引用：
//     ① 相对 markdown 链接与图片 `[x](path)` —— 外部协议一律跳过；
//     ② **行内代码里的仓库路径**（本仓的主要写法其实是 `docs/xxx.md` 这种反引号
//        引用，而不是 markdown 链接 —— 第一版只查 ①，结果 32 个文件里"一条悬空
//        引用都没有"，而 G-31 说的那两处恰好全在反引号里：**查了个寂寞**）；
//   - 跳过含通配符 `*` / `{}` 的 token（那是"globs 说明"不是文件引用）；
//   - 只查**目标是否存在**，不查锚点 `#fragment`（需要解析标题 slug，收益低而误报多）；
//   - 不查 http(s) 可达性（本机无网络时的假失败比漏报更糟 —— 那会让人直接关掉门禁）；
//   - 忽略 `node_modules`、`target`、`.git`、`dist` 等生成物目录。
// =============================================================================

import { readFileSync, existsSync, readdirSync } from "node:fs";
import { dirname, join, resolve, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const verbose = process.argv.includes("--verbose");

const SKIP_DIRS = new Set([
  ".git",
  "node_modules",
  "target",
  "dist",
  "build",
  ".next",
  ".turbo",
]);

/// 视为"仓库路径"的前缀（只认这些，避免把 `cargo test` 之类的命令当成路径）。
const PATH_PREFIXES = [
  "docs/",
  "scripts/",
  "crates/",
  "apps/",
  "packages/",
  "tools/",
  "proto/",
  "tests/",
  ".github/",
  "src/",
];

/// **已知缺失、且引用是"有意"的**路径 —— 每一项都必须带缺口编号与理由。
///
/// 这不是"让脚本闭嘴的开关"，而是把"这份资产还不存在"这件事**写进判据**：
/// 允许一条这样的引用，等于同时承担了"将来必须有它"这个义务。
/// 因此脚本会把它们**打印出来**（不静默），并注明对应的缺口。
const KNOWN_ABSENT = new Map([
  [
    "docs/process/private-delivery.md",
    "B4 前落地的资产（G-22）。引用**有意**保留：它标出将来必须有这份手册，" +
      "而不是假装它已经写好 —— 写一份全是占位的交付手册比一个诚实的断链更糟。",
  ],
]);

function collectMarkdown(dir, out = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory()) {
      if (SKIP_DIRS.has(entry.name)) continue;
      collectMarkdown(join(dir, entry.name), out);
    } else if (entry.isFile() && entry.name.toLowerCase().endsWith(".md")) {
      out.push(join(dir, entry.name));
    }
  }
  return out;
}

/** 跳过代码块（```…```），但**保留**行内代码 —— 本仓的路径引用就在行内代码里。 */
function stripFencedBlocks(text) {
  return text.replace(/```[\s\S]*?```/g, (block) =>
    "\n".repeat(block.split("\n").length - 1),
  );
}

/** `[文本](目标)` 与 `![alt](目标)`。 */
const LINK = /!?\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g;
/** 行内代码 `…`。 */
const INLINE_CODE = /`([^`\n]+)`/g;

/** 从一个行内代码片段里挑出"看起来像仓库路径"的 token。 */
function pathTokens(span) {
  return span
    .split(/[\s,;()（）、]+/)
    .map((token) => token.replace(/[.。:：]+$/, ""))
    .filter((token) => PATH_PREFIXES.some((prefix) => token.startsWith(prefix)))
    // 通配符写法（`docs/contracts/CHG-*.md`）是"说明形状"，不是文件引用。
    .filter((token) => !/[*{}<>]/.test(token));
}

const files = collectMarkdown(repoRoot).sort();
const problems = [];
const exempt = [];
let checkedLinks = 0;
let checkedCodePaths = 0;
let skippedExternal = 0;

for (const file of files) {
  const rel = relative(repoRoot, file).split(sep).join("/");
  // 行内代码与 markdown 链接都要在**原始文本**上扫；代码块先挖掉。
  const text = stripFencedBlocks(readFileSync(file, "utf8"));
  const lines = text.split("\n");

  lines.forEach((line, index) => {
    for (const match of line.matchAll(LINK)) {
      const raw = match[1];
      if (/^(https?:|mailto:|tel:|#)/i.test(raw)) {
        skippedExternal += 1;
        continue;
      }
      const target = raw.split("#")[0];
      if (target === "") continue;
      checkedLinks += 1;
      // 链接是相对**所在文件**解析的，不是相对仓库根。
      const resolved = resolve(dirname(file), decodeURIComponent(target));
      if (!existsSync(resolved)) {
        problems.push({ file: rel, line: index + 1, target: raw, kind: "链接" });
      } else if (verbose) {
        console.log(`  ok  ${rel}:${index + 1} → ${raw}`);
      }
    }

    for (const code of line.matchAll(INLINE_CODE)) {
      for (const token of pathTokens(code[1])) {
        checkedCodePaths += 1;
        // 行内路径的解析基数有**两种**写法，都必须接受：
        //   · 相对**仓库根**（跨目录引用，如 `crates/sync/src/net.rs`）；
        //   · 相对**所在文件**（同一目录的 README 会用 `src/time.rs` 这种写法）。
        // 第一版只认前者，于是把 25 条**本来正确**的文件相对路径判成了悬空引用 ——
        // 又一次"失败的是判据，不是被判断的东西"。
        const candidateA = resolve(repoRoot, token);
        const candidateB = resolve(dirname(file), token);
        if (existsSync(candidateA) || existsSync(candidateB)) {
          if (verbose) {
            console.log(`  ok  ${rel}:${index + 1} → \`${token}\``);
          }
          continue;
        }
        if (KNOWN_ABSENT.has(token)) {
          exempt.push({ file: rel, line: index + 1, target: token });
          continue;
        }
        problems.push({ file: rel, line: index + 1, target: token, kind: "行内路径" });
      }
    }
  });
}

console.log("=".repeat(78));
console.log("文档链接一致性（scripts/check-doc-links.mjs）");
console.log("=".repeat(78));
console.log(`扫描 Markdown 文件：${files.length} 个`);
console.log(
  `校验引用        ：${checkedLinks} 条 markdown 链接 + ${checkedCodePaths} 条行内路径` +
    `（跳过外部 URL ${skippedExternal} 条）`,
);
console.log(
  "覆盖边界：不校验 `#fragment` 锚点（需要解析标题 slug，收益低而误报多）；" +
    "不校验 http(s) 可达性（本机无网络时的假失败更糟）。",
);
if (KNOWN_ABSENT.size > 0) {
  console.log(`已知缺失（**有意**，不静默 —— 每一项都带着缺口编号）：`);
  for (const [path, reason] of KNOWN_ABSENT) {
    console.log(`  · \`${path}\` —— ${reason}`);
  }
}
console.log("-".repeat(78));

if (problems.length === 0) {
  console.log(
    `✓ PASS  全部 ${checkedLinks + checkedCodePaths} 条引用都存在（含行内路径写法）` +
      (exempt.length > 0 ? `；另有 ${exempt.length} 处落在"已知缺失"清单里` : ""),
  );
  for (const item of exempt) {
    console.log(`    （有意缺失）${item.file}:${item.line} → ${item.target}`);
  }
  console.log(`\n汇总：PASS 1 · FAIL 0`);
  process.exit(0);
}

console.log(`✗ FAIL  ${problems.length} 条引用指向不存在的路径：`);
for (const problem of problems) {
  console.log(`    ${problem.file}:${problem.line} [${problem.kind}] → ${problem.target}`);
}
console.log(
  "\n处置：**修引用**（指向正确的文件或改成文字说明）或**补文件**（真的缺那份资产）。" +
    "不要为了让脚本闭嘴而删掉引用 —— 那会把「文档丢了」变回「没人知道该有这份文档」。",
);
console.log(`\n汇总：PASS 0 · FAIL ${problems.length}`);
process.exit(1);
