#!/usr/bin/env node
/**
 * compare-perf.mjs
 * ============================================================================
 * DraftLink · L4 性能门禁对比（手册 §4.1 每日构建 / §4.2 门禁规则 2）
 *
 * 存在理由（§4.2 规则 2）：**性能门禁用对比不用绝对值**。
 *   与上一基线比对，劣化超阈值（默认 5%）即阻塞/报警。
 *   绝对阈值在协同产品里没有意义：机器不同、片段数不同、网络不同都会漂。
 *
 * 用法：
 *   node scripts/compare-perf.mjs --current <cur.json> --baseline <base.json> [--threshold 5]
 *   node scripts/compare-perf.mjs --current <cur.json> --threshold 5   # 无基线 → 退出码 0 并输出待办
 *
 * 基线文件格式（两文件同构）：
 *   {
 *     "generated_at": "2026-01-15T02:00:00Z",
 *     "commit": "<sha>",
 *     "runner": "windows-gpu-01",
 *     "metrics": {
 *       "timeline_apply_1000_clips_ms": 42.5,
 *       "projection_export_ms": 1830.0,
 *       "sync_roundtrip_p95_ms": 88.0,
 *       "first_frame_remote_ms": 1450.0
 *     }
 *   }
 *
 * 退出码：
 *   0 = 全部指标未劣化超阈值；或缺少基线（每晚建立基线阶段，打印待办）
 *   1 = 存在劣化 > 阈值（阻塞 / 报警，由 workflow 决定后续动作）
 *   2 = 脚本自身无法运行（文件缺失、JSON 解析失败、格式错误）
 *
 * ── 阶段 0 覆盖范围 ────────────────────────────────────────────────────────
 *   本脚本在阶段 0 即可运行（纯结构与数值对比）。但**没有真实性能数据**：
 *   基线库与基准用例是 B2 的交付物（手册 §8：B2 交付物含"性能基线库"）。
 *   登记位置：docs/process/known-gaps.md（G-06 媒体管线未实现、G-11 GPU Runner 不存在）。
 * ============================================================================
 */

import { readFileSync, existsSync } from "node:fs";

const argv = process.argv.slice(2);
function argValue(name, fallback) {
  const i = argv.indexOf(name);
  return i >= 0 && argv[i + 1] ? argv[i + 1] : fallback;
}

const CURRENT = argValue("--current", null);
const BASELINE = argValue("--baseline", null);
const THRESHOLD = Number.parseFloat(argValue("--threshold", "5"));

if (!CURRENT) {
  console.error("用法：node scripts/compare-perf.mjs --current <cur.json> [--baseline <base.json>] [--threshold 5]");
  process.exit(2);
}
if (!Number.isFinite(THRESHOLD) || THRESHOLD < 0) {
  console.error(`--threshold 必须是 >= 0 的数字，当前为 "${argValue("--threshold", "5")}"`);
  process.exit(2);
}

function loadMetrics(path, label) {
  if (!existsSync(path)) {
    console.error(`✗ 缺少${label}文件：${path}`);
    console.error("  基线由每日构建（nightly.yml 的 perf-l4）产出并存入私有制品库；");
    console.error("  阶段 0 尚无基线库（B2 交付物，见 docs/process/known-gaps.md）。");
    process.exit(2);
  }
  let data;
  try {
    data = JSON.parse(readFileSync(path, "utf8"));
  } catch (err) {
    console.error(`✗ ${label}文件 JSON 解析失败：${path} —— ${err.message}`);
    process.exit(2);
  }
  if (!data || typeof data.metrics !== "object" || data.metrics === null) {
    console.error(`✗ ${label}文件缺少 "metrics" 对象：${path}`);
    process.exit(2);
  }
  return data;
}

const current = loadMetrics(CURRENT, "本次测量");

console.log("=".repeat(78));
console.log("DraftLink · L4 性能门禁对比（手册 §4.2 规则 2：用对比不用绝对值）");
console.log("=".repeat(78));
console.log(`本次测量：${CURRENT}  (commit ${current.commit ?? "unknown"}, runner ${current.runner ?? "unknown"})`);
console.log(`劣化阈值：> ${THRESHOLD}% 视为报警/阻塞`);
console.log("");

// ---------------------------------------------------------------------------
// 无基线：每晚建立基线阶段的预期情形 —— 打印待办，不阻塞
// ---------------------------------------------------------------------------
if (!BASELINE) {
  console.log("⚠ 未提供 --baseline：跳过对比。");
  console.log("");
  console.log("【待办】本模式仅用于「基线尚不存在」的阶段。它不会给出任何质量结论。");
  console.log("  1) 首次成功运行后，把本次 metrics 存入私有制品库作为基线 v1；");
  console.log("  2) 其后每次 nightly 必须带上 --baseline 运行（否则门禁形同虚设）；");
  console.log("  3) 基线更新必须有理由：性能优化后更新基线需附说明（防止用调高基线掩盖劣化）。");
  console.log("");
  console.log("结论：退出码 0（无基线可对比，不作质量判定）。");
  console.log("=".repeat(78));
  process.exit(0);
}

const baseline = loadMetrics(BASELINE, "基线");

console.log(`基线：    ${BASELINE}  (commit ${baseline.commit ?? "unknown"}, runner ${baseline.runner ?? "unknown"})`);
if (baseline.runner && current.runner && baseline.runner !== current.runner) {
  console.log(`⚠ 警告：基线与本次测量不在同一 Runner（${baseline.runner} vs ${current.runner}）—— 对比结论不可靠。`);
  console.log("  手册 §1.2：L4/L6 需真机；对比必须在同类机器上进行。");
}
console.log("");
console.log("指标".padEnd(34) + "基线".padStart(12) + "本次".padStart(12) + "变化".padStart(12) + "  结论");
console.log("-".repeat(78));

const regressions = [];
const improvements = [];
const missing = [];

for (const [name, curRaw] of Object.entries(current.metrics)) {
  const cur = Number(curRaw);
  if (!Number.isFinite(cur)) {
    missing.push(`${name}（本次值非法：${JSON.stringify(curRaw)}）`);
    continue;
  }
  if (!(name in baseline.metrics)) {
    missing.push(`${name}（基线中无此指标）`);
    continue;
  }
  const base = Number(baseline.metrics[name]);
  if (!Number.isFinite(base) || base === 0) {
    missing.push(`${name}（基线值非法或为 0：${JSON.stringify(baseline.metrics[name])}）`);
    continue;
  }
  const deltaPct = ((cur - base) / base) * 100;
  const worse = deltaPct > THRESHOLD;
  const better = deltaPct < -THRESHOLD;
  const verdict = worse ? "✗ 劣化超阈值" : better ? "✓ 明显改善" : "✓ 在阈值内";
  const sign = deltaPct >= 0 ? "+" : "";
  console.log(
    name.padEnd(34) +
      base.toFixed(2).padStart(12) +
      cur.toFixed(2).padStart(12) +
      `${sign}${deltaPct.toFixed(2)}%`.padStart(12) +
      `  ${verdict}`,
  );
  if (worse) regressions.push(`${name}: ${base} → ${cur}（${sign}${deltaPct.toFixed(2)}%）`);
  else if (better) improvements.push(`${name}: ${base} → ${cur}（${deltaPct.toFixed(2)}%）`);
}

// 基线里有、本次没测的指标：说明基准用例被删了 —— 这是门禁完整性问题，不是通过
for (const name of Object.keys(baseline.metrics)) {
  if (!(name in current.metrics)) missing.push(`${name}（基线有但本次未测）`);
}

console.log("-".repeat(78));
if (improvements.length) {
  console.log("");
  console.log("改善（可考虑更新基线，但更新需附说明，防止用调高基线掩盖劣化）：");
  for (const i of improvements) console.log(`  · ${i}`);
}
if (missing.length) {
  console.log("");
  console.log("⚠ 指标覆盖不完整（基准用例可能被删改，属门禁完整性缺陷）：");
  for (const m of missing) console.log(`  · ${m}`);
}
console.log("");
if (regressions.length) {
  console.log(`✗ 结论：${regressions.length} 项劣化超过 ${THRESHOLD}% —— 阻塞/报警：`);
  for (const r of regressions) console.log(`  · ${r}`);
  console.log("");
  console.log("处置（手册 §4.2 规则 2 + §6.3）：");
  console.log("  1) 当日处理：修回基线，或");
  console.log("  2) 提交新基线并说明理由（附 ADR 或性能分析，不允许静默调高）；");
  console.log("  3) 若已发布且劣化影响用户体验：按 docs/process/release-checklist.md 第 3 节考虑回滚。");
  console.log("");
  console.log("结论：退出码 1。");
  console.log("=".repeat(78));
  process.exit(1);
}

console.log(`✓ 结论：全部 ${Object.keys(current.metrics).length} 项指标劣化均在 ${THRESHOLD}% 阈值内。`);
console.log("=".repeat(78));
process.exit(0);
