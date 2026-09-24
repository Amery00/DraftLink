#!/usr/bin/env node
/**
 * verify-provenance.mjs
 * ============================================================================
 * DraftLink · 投影记录可复现性校验（手册 §6.1）
 *
 * 存在理由：手册 §6.1 要求每次投影记录
 *     `产品版本 + 协议版本 + 模型版本 + 剪映版本 + 哈希`
 *   以保证**任何成片可复现**，并回答手册附则的那个问题：
 *     "某条成片是从哪个结构版本、哪个精修版本、哪个剪映版本产生的？"
 *
 * ── 阶段 0 覆盖范围（真实可跑） ──────────────────────────────────────────────
 *   只做**结构与格式**校验：
 *     · 五个必需字段齐全且非空
 *     · 四个版本号格式合法（各版本号语义不同，格式要求也不同，见下）
 *     · 哈希格式合法（sha256: 64 位小写十六进制；或 blake3: 64 位小写十六进制）
 *     · 可选的投影时间与剪映草稿 schema 版本字段（若有则校验格式）
 *
 * ── 后续阶段扩展（尚未实现，标注在此避免误以为已覆盖） ──────────────────────
 *   · **B3 接真投影记录**：真正的校验必须与投影器联动 ——
 *       1. 按记录中的哈希去内容寻址存储中取出源工程，重跑投影，比对产物哈希是否一致；
 *       2. 校验 `jianying_version` 落在剪映支持矩阵的支持区间内；
 *       3. 校验 `projection_version` 与当前投影器版本一致（否则记录不可复现）；
 *       4. 校验 `protocol_version` / `model_version` 能解释源工程的结构。
 *     这些都需要 crates/jianying 的投影器与剪映环境（自托管 GPU Runner），
 *     属于 B3 交付物（手册 §8：B3 交付物含"投影契约、剪映支持矩阵、配对表"）。
 *     登记位置：docs/process/known-gaps.md（缺口 G-23 支持矩阵结构未定义）
 *
 * ── 为什么阶段 0 也要先做格式校验 ────────────────────────────────────────────
 *   因为"字段缺失"是最常见也最致命的可复现性缺陷：现场记录一旦缺了版本号，
 *   事后无论投入多少人力都无法补回。格式校验可以在导出那一刻就拦住它。
 *
 * 用法：
 *   node scripts/verify-provenance.mjs --record path/to/record.json
 *   node scripts/verify-provenance.mjs --json '{"product_version":...}'
 *   node scripts/verify-provenance.mjs --selftest      # 内置样例，无需外部文件
 *
 * 退出码：0 = 校验通过 / 1 = 校验不通过 / 2 = 用法或文件错误
 * ============================================================================
 */

import { readFileSync, existsSync } from "node:fs";

const argv = process.argv.slice(2);
function argValue(name) {
  const i = argv.indexOf(name);
  return i >= 0 && argv[i + 1] ? argv[i + 1] : null;
}

const RECORD_FILE = argValue("--record");
const RECORD_JSON = argValue("--json");
const SELFTEST = argv.includes("--selftest");

// ---------------------------------------------------------------------------
// 字段规范（手册 §6.1 的五个必需项）
// ---------------------------------------------------------------------------
const REQUIRED_FIELDS = [
  {
    key: "product_version",
    label: "产品版本",
    why: "客户端/服务端发布版本；不兼容时用户可见变更（手册 §6.1）",
    validate: (v) => isVersionLike(v, { minParts: 1, maxParts: 4 }),
    format: "数字点分版本，如 0.1.0 或 1.2.3.4",
  },
  {
    key: "protocol_version",
    label: "协议版本",
    why: "op 协议版本；决定新旧客户端能否互操作。必须与 proto/draftlink/VERSION 一致",
    validate: (v) => isVersionLike(v, { minParts: 2, maxParts: 3 }),
    format: "语义化版本，如 0.1.0（与 proto/draftlink/VERSION 同源）",
  },
  {
    key: "model_version",
    label: "模型版本",
    why: "工程数据结构版本；决定存量工程能否打开",
    validate: (v) => isVersionLike(v, { minParts: 2, maxParts: 3 }),
    format: "语义化版本，如 0.1.0（与 versions.lock.toml 的 model_version 同源）",
  },
  {
    key: "jianying_version",
    label: "剪映版本",
    why: "投影目标的剪映版本；决定投影产物是否落在支持矩阵内（§5.5）",
    validate: (v) => isVersionLike(v, { minParts: 3, maxParts: 5 }),
    format: "剪映的完整版本号，如 6.0.1.12234（**必须完整四段，不要只写 6.0.1**）",
  },
  {
    key: "artifact_hash",
    label: "产物哈希",
    why: "投影产物的内容哈希；没有它就无法证明「这条成片是哪次投影产生的」",
    validate: (v) => isHashLike(v),
    format: "sha256:<64 位小写十六进制> 或 blake3:<64 位小写十六进制>",
  },
];

const OPTIONAL_FIELDS = [
  {
    key: "projection_version",
    label: "投影版本（建议填）",
    validate: (v) => isVersionLike(v, { minParts: 1, maxParts: 3 }),
    format: "如 0.0.0（与 versions.lock.toml 的 projection_version 同源）",
  },
  {
    key: "source_hash",
    label: "源工程哈希（建议填）",
    validate: (v) => isHashLike(v),
    format: "sha256:<64 位小写十六进制>",
  },
  {
    key: "draft_schema_version",
    label: "剪映草稿 schema 版本（建议填）",
    validate: (v) => typeof v === "string" && v.trim() !== "",
    format: "剪映草稿文件的 schema 版本标识",
  },
  {
    key: "projected_at",
    label: "投影时间（建议填）",
    validate: (v) => !Number.isNaN(Date.parse(v)),
    format: "ISO 8601，如 2026-01-15T02:00:00Z",
  },
  {
    key: "projector",
    label: "投影器标识（建议填）",
    validate: (v) => typeof v === "string" && v.trim() !== "",
    format: "投影器名称与构建标识，便于定位「哪一版投影器产出的」",
  },
];

// ---------------------------------------------------------------------------
// 格式判定
// ---------------------------------------------------------------------------
function isVersionLike(v, { minParts = 1, maxParts = 3 }) {
  if (typeof v !== "string") return false;
  const t = v.trim();
  // 允许可选的 pre-release / build 后缀（如 1.0.0-rc.1）
  const m = t.match(/^(\d+(?:\.\d+)*)(?:[-+][0-9A-Za-z.-]+)?$/);
  if (!m) return false;
  const parts = m[1].split(".");
  return parts.length >= minParts && parts.length <= maxParts;
}

const HASH_ALGOS = {
  sha256: 64,
  blake3: 64,
  sha512: 128,
};

function isHashLike(v) {
  if (typeof v !== "string") return false;
  const t = v.trim();
  const m = t.match(/^([a-z0-9]+):([0-9a-fA-F]+)$/);
  if (!m) return false;
  const algo = m[1].toLowerCase();
  const hex = m[2];
  if (!(algo in HASH_ALGOS)) return false;
  if (hex.length !== HASH_ALGOS[algo]) return false;
  // 要求小写十六进制：大小写混用是导出实现的常见缺陷，会破坏哈希比对
  return hex === hex.toLowerCase();
}

// ---------------------------------------------------------------------------
// 校验单条记录
// ---------------------------------------------------------------------------
function verifyRecord(record, label) {
  const errors = [];
  const warnings = [];
  const oks = [];

  if (record === null || typeof record !== "object" || Array.isArray(record)) {
    return {
      label,
      errors: ["记录不是 JSON 对象（顶层必须是 {}）"],
      warnings: [],
      oks: [],
    };
  }

  for (const f of REQUIRED_FIELDS) {
    const raw = record[f.key];
    if (raw === undefined || raw === null || raw === "") {
      errors.push(`缺少必需字段「${f.label}」（${f.key}）—— ${f.why}。正确格式：${f.format}`);
      continue;
    }
    if (!f.validate(raw)) {
      errors.push(`字段「${f.label}」（${f.key}）格式非法：${JSON.stringify(raw)}。正确格式：${f.format}`);
      continue;
    }
    oks.push(`${f.label} ${f.key} = ${raw}`);
  }

  for (const f of OPTIONAL_FIELDS) {
    const raw = record[f.key];
    if (raw === undefined || raw === null || raw === "") {
      warnings.push(`建议补充「${f.label}」（${f.key}）—— 缺失会降低可追溯性。格式：${f.format}`);
      continue;
    }
    if (!f.validate(raw)) {
      warnings.push(`「${f.label}」（${f.key}）格式可疑：${JSON.stringify(raw)}。期望：${f.format}`);
      continue;
    }
    oks.push(`${f.label} ${f.key} = ${raw}`);
  }

  // 交叉一致性提示（阶段 0 只做提示：跨文件比对需要读取 versions.lock.toml）
  if (typeof record.protocol_version === "string" && typeof record.model_version === "string") {
    if (record.protocol_version === record.model_version) {
      warnings.push(
        "协议版本与模型版本取值相同 —— 两者是可独立演进的版本号（手册 §6.1），" +
          "取值恰好相同并非错误，但请确认不是导出时误用了同一个字段。",
      );
    }
  }

  return { label, errors, warnings, oks };
}

// ---------------------------------------------------------------------------
// 报告
// ---------------------------------------------------------------------------
function report(result) {
  console.log("-".repeat(78));
  console.log(`记录：${result.label}`);
  for (const o of result.oks) console.log(`  ✓ ${o}`);
  for (const w of result.warnings) console.log(`  ⚠ ${w}`);
  for (const e of result.errors) console.log(`  ✗ ${e}`);
  console.log(
    `  小结：通过 ${result.oks.length} 项 · 警告 ${result.warnings.length} 项 · 错误 ${result.errors.length} 项`,
  );
  return result.errors.length === 0;
}

console.log("=".repeat(78));
console.log("DraftLink · 投影记录可复现性校验（手册 §6.1）");
console.log("=".repeat(78));
console.log("阶段 0 覆盖范围：仅**结构与格式**校验（字段齐全 + 版本号格式 + 哈希格式）。");
console.log("未覆盖（B3 接真投影记录）：重跑投影比对产物哈希、剪映支持矩阵区间校验、");
console.log("                        投影器版本一致性。见 docs/process/known-gaps.md 缺口 G-23。");
console.log("");

// ---------------------------------------------------------------------------
// 输入来源
// ---------------------------------------------------------------------------
let records = [];

const SAMPLE_GOOD = {
  product_version: "0.1.0",
  protocol_version: "0.1.0",
  model_version: "0.1.0",
  projection_version: "0.0.0",
  jianying_version: "6.0.1.12234",
  draft_schema_version: "draft-v3",
  artifact_hash: `sha256:${"a1b2c3d4".repeat(8)}`,
  source_hash: `sha256:${"deadbeef".repeat(8)}`,
  projected_at: "2026-01-15T02:00:00Z",
  projector: "draftlink-jianying 0.1.0 (linux-x86_64)",
};

const SAMPLE_BAD = {
  // 故意缺 model_version 与 artifact_hash
  product_version: "0.1.0",
  protocol_version: "0.1.0",
  // 剪映版本只写三段（真实版本是四段）——现场最常见的错误
  jianying_version: "6.0.1",
  // 哈希用了大写十六进制 + 不存在的前缀
  artifact_hash: `SHA1:${"AB".repeat(20)}`,
};

const SAMPLE_EMPTY = {
  product_version: "",
  protocol_version: null,
  model_version: "0.1.0",
  jianying_version: "6.0.1.12234",
  artifact_hash: "sha256:zzzz",
};

if (SELFTEST) {
  records = [
    { label: "内置样例 A（期望：通过）", data: SAMPLE_GOOD },
    { label: "内置样例 B（期望：失败 —— 缺字段 + 剪映版本不完整 + 哈希非法）", data: SAMPLE_BAD },
    { label: "内置样例 C（期望：失败 —— 空值 + 非十六进制哈希）", data: SAMPLE_EMPTY },
  ];
} else if (RECORD_JSON) {
  try {
    records = [{ label: "--json 内联记录", data: JSON.parse(RECORD_JSON) }];
  } catch (err) {
    console.error(`✗ --json 解析失败：${err.message}`);
    process.exit(2);
  }
} else if (RECORD_FILE) {
  if (!existsSync(RECORD_FILE)) {
    console.error(`✗ 记录文件不存在：${RECORD_FILE}`);
    process.exit(2);
  }
  let parsed;
  try {
    // 去掉可能的 UTF-8 BOM：Windows 上的 PowerShell（Out-File / Set-Content -Encoding utf8）
    // 与部分编辑器会写 BOM，而 JSON.parse 不接受它。真实现场导出的记录文件同样可能带 BOM。
    parsed = JSON.parse(readFileSync(RECORD_FILE, "utf8").replace(/^\uFEFF/, ""));
  } catch (err) {
    console.error(`✗ 记录文件 JSON 解析失败：${RECORD_FILE} —— ${err.message}`);
    process.exit(2);
  }
  // 支持单个对象，或 { "records": [...] } 批量形式
  if (Array.isArray(parsed)) {
    records = parsed.map((d, i) => ({ label: `${RECORD_FILE} #${i + 1}`, data: d }));
  } else if (parsed && Array.isArray(parsed.records)) {
    records = parsed.records.map((d, i) => ({ label: `${RECORD_FILE} #${i + 1}`, data: d }));
  } else {
    records = [{ label: RECORD_FILE, data: parsed }];
  }
} else {
  console.error("用法：");
  console.error("  node scripts/verify-provenance.mjs --record <record.json>");
  console.error("  node scripts/verify-provenance.mjs --json '<JSON>'");
  console.error("  node scripts/verify-provenance.mjs --selftest");
  process.exit(2);
}

// ---------------------------------------------------------------------------
// 逐条校验
// ---------------------------------------------------------------------------
const results = records.map((r) => verifyRecord(r.data, r.label));
let allPass = true;
for (const r of results) {
  if (!report(r)) allPass = false;
}

const totalErrors = results.reduce((n, r) => n + r.errors.length, 0);
const totalWarnings = results.reduce((n, r) => n + r.warnings.length, 0);

console.log("-".repeat(78));
console.log(
  `汇总：${results.length} 条记录 · 错误 ${totalErrors} 项 · 警告 ${totalWarnings} 项`,
);
console.log("");
if (!allPass) {
  console.log("结论：退出码 1 —— 投影记录不可复现（结构/格式校验未通过）。");
  console.log("      手册 §6.1：每次投影必须记录 产品版本 + 协议版本 + 模型版本 + 剪映版本 + 哈希。");
  console.log("      缺任一版本号 = 事后无法回溯成片来源，属于可复现性缺陷。");
} else {
  console.log("结论：退出码 0 —— 结构与格式校验通过。");
  console.log("      注意：B3 起还需与投影器联动做真复现校验（重跑投影比对哈希）。");
}
console.log("=".repeat(78));

process.exit(allPass ? 0 : 1);
