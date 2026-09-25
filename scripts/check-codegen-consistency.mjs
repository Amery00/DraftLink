#!/usr/bin/env node
/**
 * check-codegen-consistency.mjs
 * ============================================================================
 * DraftLink · 生成物与版本一致性校验（手册 §1.2 工具链固定 / §4.2 门禁规则 3 / §10 硬规矩 1）
 *
 * 存在理由（手册 §4.2 规则 3）：
 *   CI 必须校验「proto 定义 ↔ 生成代码 ↔ 契约文档」三者一致，防止契约悄悄漂移。
 *   契约悄悄漂移产生的是数据错乱，不是普通 bug —— 这是硬规矩 1 要防的东西。
 *
 * ── 本脚本与 scripts/check-toolchain-consistency.mjs 的关系（重要） ──────────
 *   本脚本 = **唯一**的一致性校验脚本。任务清单里预留的
 *   `scripts/check-toolchain-consistency.mjs` **已被合并进本文件**（避免两个脚本
 *   各自解析 versions.lock.toml、规则漂移）。对应关系：
 *
 *     check-toolchain-consistency.mjs 的职责  →  本脚本的检查项
 *     ---------------------------------------------------------------
 *     proto/draftlink/VERSION ↔ protocol_version     → [1] 契约版本一致性
 *     toolchain.versions.json ↔ versions.lock.toml   → [2] 工具链版本一致性
 *     （原计划无）                                    → [3] 生成物存在性（proto/gen）
 *     （原计划无）                                    → [4] 契约变更单归档索引
 *
 *   因此 `scripts/` 下的校验脚本最终是 2 个：
 *     · check-codegen-consistency.mjs  ← 版本 + 生成物 + 契约文档索引（本文件）
 *     · verify-provenance.mjs          ← 投影记录的可复现性结构校验（§6.1）
 *
 * ── 阶段 0 覆盖范围（真实可跑） ──────────────────────────────────────────────
 *   [1] proto/draftlink/VERSION 与 versions.lock.toml 的 protocol_version 一致
 *   [2] toolchain.versions.json 与 versions.lock.toml 的 rust/node/pnpm/protoc/
 *       typescript/ffmpeg 逐项一致
 *   [3] proto/gen/ 若为空 → 输出**明确的待办**（不是静默通过）
 *       注意：仓库里生成目录有两处写法并存（proto/gen 与 crates/proto/gen，
 *       scripts/gen-proto.ps1 实际写后者），本脚本两者都查，宁可多查不可漏查。
 *       路径分叉本身登记为缺口 G-25。
 *   [4] docs/contracts/ 下每个 CHG-*.md 都被 docs/contracts/README.md 索引
 *
 * ── 后续阶段扩展（尚未实现，标注在此避免误以为已覆盖） ──────────────────────
 *   · B0：proto/gen 真正生成后，校验「生成代码 ↔ .proto 定义」的符号级一致
 *         （比对 message/enum/field 名称与序号；由 --require-gen 强制开启）
 *   · B0：校验 packages/ui 的 TS 类型与 proto 定义一致
 *   · B1：校验 docs/contracts/ 下每张归档变更单的必需章节齐全
 *   · B3：投影契约（配对表）与剪映支持矩阵的一致性
 *
 * ── 退出码设计（任务要求：区分"不一致"与"未生成待办"） ──────────────────────
 *   0 = 全部一致；或仅存在「未生成待办」这类**阶段 0 预期内**的缺口（打印警告）
 *   1 = 存在实质不一致（版本对不上 / 变更单未索引）→ 阻塞 PR
 *   2 = 脚本自身无法运行（文件缺失、JSON 解析失败）→ 基建故障，不是契约故障
 *
 * 用法：
 *   node scripts/check-codegen-consistency.mjs
 *   node scripts/check-codegen-consistency.mjs --require-gen   # proto/gen 为空即失败
 *   node scripts/check-codegen-consistency.mjs --json          # 机器可读输出
 * ============================================================================
 */

import { readFileSync, existsSync, readdirSync, statSync } from "node:fs";
import { join, dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(SCRIPT_DIR, "..");

const argv = process.argv.slice(2);
const FLAG_REQUIRE_GEN = argv.includes("--require-gen");
const FLAG_JSON = argv.includes("--json");

/** 检查项收集器：每条检查都带明确的人类可读结论，避免"静默通过"。 */
const checks = [];
function record(id, title, status, detail, lines = []) {
  // status: "pass" | "warn" | "fail"
  checks.push({ id, title, status, detail, lines });
}

const fatal = [];
function fatalError(msg) {
  fatal.push(msg);
}

// ---------------------------------------------------------------------------
// 极简 TOML 读取器（只支持本仓库 versions.lock.toml 用到的子集：表头 + 字符串键值）
// 不引第三方依赖：CI 阶段 0 没有 node_modules，引包会让门禁本身变成不可复现构建。
// ---------------------------------------------------------------------------
function parseLockToml(text) {
  const out = {};
  let section = null;
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === "" || line.startsWith("#")) continue;
    const table = line.match(/^\[([^\]]+)\]$/);
    if (table) {
      section = table[1].trim();
      out[section] = out[section] ?? {};
      continue;
    }
    const kv = line.match(/^([A-Za-z0-9_.-]+)\s*=\s*(.+)$/);
    if (!kv) continue;
    const key = kv[1];
    let value = kv[2].trim();
    // 去掉行尾注释（本文件的值里不含 #）
    const hash = value.indexOf("#");
    if (hash >= 0) value = value.slice(0, hash).trim();
    // 去引号
    if (
      (value.startsWith('"') && value.endsWith('"')) ||
      (value.startsWith("'") && value.endsWith("'"))
    ) {
      value = value.slice(1, -1);
    }
    if (section) out[section][key] = value;
    else out[key] = value;
  }
  return out;
}

/** 去掉可能的 UTF-8 BOM（Windows 上 PowerShell 与部分编辑器会写入 BOM）。 */
function stripBom(text) {
  return text.replace(/^\uFEFF/, "");
}

function readJson(relPath) {
  const abs = join(REPO_ROOT, relPath);
  if (!existsSync(abs)) {
    fatalError(`缺少文件：${relPath}`);
    return null;
  }
  try {
    return JSON.parse(stripBom(readFileSync(abs, "utf8")));
  } catch (err) {
    fatalError(`JSON 解析失败：${relPath} —— ${err.message}`);
    return null;
  }
}

function readText(relPath) {
  const abs = join(REPO_ROOT, relPath);
  if (!existsSync(abs)) {
    fatalError(`缺少文件：${relPath}`);
    return null;
  }
  return stripBom(readFileSync(abs, "utf8"));
}

/** 把 Node 的 semver-ish 字符串规整为可比较形式（"28.3" vs "28.3.0" 视为相同）。*/
function normalizeVersion(v) {
  if (typeof v !== "string") return null;
  const parts = v.trim().split(".");
  while (parts.length < 3) parts.push("0");
  return parts.slice(0, 3).join(".");
}

// ===========================================================================
// 载入真相源
// ===========================================================================
const lockRaw = readText("versions.lock.toml");
const lock = lockRaw ? parseLockToml(lockRaw) : null;
if (lock && !lock.toolchain) fatalError("versions.lock.toml 缺少 [toolchain] 表");
if (lock && !lock.protocol) fatalError("versions.lock.toml 缺少 [protocol] 表");

const toolchainJson = readJson("toolchain.versions.json");
const protoVersionRaw = readText("proto/draftlink/VERSION");

// ===========================================================================
// [1] 契约版本一致性：proto/draftlink/VERSION ↔ versions.lock.toml [protocol]
// ===========================================================================
if (lock && protoVersionRaw !== null) {
  const fileVersion = protoVersionRaw.trim().split(/\r?\n/)[0].trim();
  const lockVersion = (lock.protocol?.protocol_version ?? "").trim();
  if (fileVersion === "") {
    record(
      "[1] 契约版本一致性",
      "proto/draftlink/VERSION ↔ versions.lock.toml:protocol_version",
      "fail",
      "proto/draftlink/VERSION 内容为空",
    );
  } else if (normalizeVersion(fileVersion) === normalizeVersion(lockVersion)) {
    record(
      "[1] 契约版本一致性",
      "proto/draftlink/VERSION ↔ versions.lock.toml:protocol_version",
      "pass",
      `一致：protocol_version = ${lockVersion}`,
      [`proto/draftlink/VERSION = ${fileVersion}`],
    );
  } else {
    record(
      "[1] 契约版本一致性",
      "proto/draftlink/VERSION ↔ versions.lock.toml:protocol_version",
      "fail",
      `不一致：VERSION = "${fileVersion}" 而 protocol_version = "${lockVersion}"`,
      [
        "这是契约级不一致 —— 生成物、客户端与服务端会用不同的协议版本号。",
        "修法：改 proto/draftlink/VERSION 或 versions.lock.toml；",
        "      若属版本决策（minor/major），必须先有已归档的 CHG-YYYY-NNN 变更单。",
      ],
    );
  }
}

// 附加信息：模型版本 / 投影版本（阶段 0 只打印，B3 起接入投影契约校验）
if (lock?.protocol) {
  record(
    "[1b] 四个版本号现状（信息）",
    "产品 / 协议 / 模型 / 投影 版本号快照",
    "pass",
    "仅打印，不做判定（手册 §6.1：四个版本号必须分开管理）",
    [
      `协议版本 protocol_version   = ${lock.protocol.protocol_version ?? "(缺失)"}  ← 与 proto/draftlink/VERSION 必须一致`,
      `模型版本 model_version      = ${lock.protocol.model_version ?? "(缺失)"}      ← 决定存量工程能否打开`,
      `投影版本 projection_version = ${lock.protocol.projection_version ?? "(缺失)"} ← 决定投影产物是否可复现`,
      "产品版本                     = 由 CI 的 release 流程注入（本脚本不读取）",
    ],
  );
}

// ===========================================================================
// [2] 工具链版本一致性：toolchain.versions.json ↔ versions.lock.toml
//     逐项比对 rust / node / pnpm / protoc / typescript / ffmpeg
//     （protoc 与 typescript 在 [codegen]，ffmpeg 与许可证在 [media]）
// ===========================================================================
const TOOLCHAIN_FIELDS = [
  { key: "rust", lockPath: ["toolchain", "rust"], jsonKey: "rust" },
  { key: "node", lockPath: ["toolchain", "node"], jsonKey: "node" },
  { key: "pnpm", lockPath: ["toolchain", "pnpm"], jsonKey: "pnpm" },
  { key: "protoc", lockPath: ["codegen", "protoc"], jsonKey: "protoc" },
  { key: "typescript", lockPath: ["codegen", "typescript"], jsonKey: "typescript" },
  { key: "ffmpeg", lockPath: ["media", "ffmpeg"], jsonKey: "ffmpeg" },
];

if (lock && toolchainJson) {
  const mismatches = [];
  const lines = [];
  for (const f of TOOLCHAIN_FIELDS) {
    const expected = lock[f.lockPath[0]]?.[f.lockPath[1]];
    const actual = toolchainJson[f.jsonKey];
    const ok =
      expected !== undefined &&
      actual !== undefined &&
      normalizeVersion(String(expected)) === normalizeVersion(String(actual));
    if (!ok) {
      mismatches.push(
        `${f.key}: versions.lock.toml=${expected ?? "(缺失)"} ↔ toolchain.versions.json=${actual ?? "(缺失)"}`,
      );
      lines.push(`  ✗ ${f.key.padEnd(11)} lock=${String(expected ?? "(缺失)").padEnd(10)} json=${actual ?? "(缺失)"}`);
    } else {
      lines.push(`  ✓ ${f.key.padEnd(11)} ${String(actual).padEnd(10)}（两处一致）`);
    }
  }
  // 额外：FFmpeg 许可证配置是工具链固定的硬约束（手册 §1.2）
  const lic = lock.media?.ffmpeg_license_profile;
  if (lic && lic !== "LGPL-2.1-only") {
    mismatches.push(
      `ffmpeg_license_profile 必须为 LGPL-2.1-only（许可证可控），当前为 "${lic}"`,
    );
    lines.push(`  ✗ ffmpeg-license 期望 LGPL-2.1-only，实际 ${lic}`);
  } else if (lic) {
    lines.push(`  ✓ ffmpeg-license ${lic}（自建 LGPL 构建，不用发行版自带）`);
  }

  if (mismatches.length === 0) {
    record(
      "[2] 工具链版本一致性",
      "toolchain.versions.json ↔ versions.lock.toml（逐项）",
      "pass",
      `6 项工具链版本 + FFmpeg 许可证配置全部一致`,
      lines,
    );
  } else {
    record(
      "[2] 工具链版本一致性",
      "toolchain.versions.json ↔ versions.lock.toml（逐项）",
      "fail",
      `${mismatches.length} 项不一致：${mismatches.join("；")}`,
      [
        ...lines,
        "修法：以 versions.lock.toml 为唯一真相源（手册 §1.2），同步 toolchain.versions.json、",
        "      rust-toolchain.toml、.node-version 与 .github/workflows 的 env；",
        "      任何版本级改动都需要 ADR（docs/adr/）并同步 CI 校验基线。",
      ],
    );
  }
}

// ===========================================================================
// [3] 生成物存在性：proto/gen/ 为空 → 明确的待办（不是静默通过）
// ===========================================================================
function listFilesRecursive(dir) {
  const out = [];
  if (!existsSync(dir)) return out;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const abs = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...listFilesRecursive(abs));
    else if (entry.isFile()) out.push(abs);
  }
  return out;
}

// 生成物目录（**权威位置唯一**）：crates/proto/gen。
//
// 口径按缺口 G-25 收敛后定死：`crates/proto/build.rs` 的 `out_dir`、
// `scripts/gen-proto.ps1` 的写入与校验位置、`crates/proto/src/lib.rs` 的 `include!`
// 路径三者都是这里。`proto/gen/` 只剩一份解释"这里不是权威位置"的 README，
// 因此**不算生成物**；但它一旦出现生成物就必须硬失败 —— 那意味着有人又在别处
// 生成了一遍（两份真相），而那正是本检查要防的事。
const GEN_AUTHORITATIVE = {
  label: "crates/proto/gen",
  dir: join(REPO_ROOT, "crates", "proto", "gen"),
};
const GEN_LEGACY = { label: "proto/gen", dir: join(REPO_ROOT, "proto", "gen") };

// 什么算"生成物"：真代码与描述符集。README / .gitkeep 之类不算。
const GENERATED_ARTIFACT = /\.(rs|desc|bin|json)$/i;

function generatedArtifacts(dir) {
  return listFilesRecursive(dir).filter((f) => GENERATED_ARTIFACT.test(f));
}

const authoritativeArtifacts = generatedArtifacts(GEN_AUTHORITATIVE.dir);
const legacyArtifacts = generatedArtifacts(GEN_LEGACY.dir);
let genFiles = [];

if (legacyArtifacts.length > 0) {
  record(
    "[3] 生成物存在性（生成目录唯一性）",
    "生成目录分叉",
    "fail",
    `${GEN_LEGACY.label} 下出现了 ${legacyArtifacts.length} 个生成物 —— 生成路径分叉，违反 G-25 的口径（权威位置只有 crates/proto/gen）`,
    [
      ...legacyArtifacts
        .slice(0, 5)
        .map((f) => `  · ${f.replace(REPO_ROOT + "\\", "").replace(REPO_ROOT + "/", "")}`),
      "修法：删除这些文件；生成一律走 `cargo build -p draftlink-proto --features codegen`，",
      "      产物落在 crates/proto/gen（build.rs 的 out_dir）。",
      "登记位置：docs/process/known-gaps.md 的 G-25。",
    ],
  );
} else if (!existsSync(GEN_AUTHORITATIVE.dir) || authoritativeArtifacts.length === 0) {
  record(
    "[3] 生成物存在性（proto/gen）",
    "生成物目录",
    FLAG_REQUIRE_GEN ? "fail" : "warn",
    FLAG_REQUIRE_GEN
      ? `${GEN_AUTHORITATIVE.label} 下没有生成物，但本次以 --require-gen 运行 → 视为失败`
      : `${GEN_AUTHORITATIVE.label} 下没有生成物 —— 生成物必须入仓（手册 §1.2）`,
    [
      "修法：`cargo build -p draftlink-proto --features codegen`（需本机 protoc，版本见 versions.lock.toml），",
      "      生成物入仓（禁止加入 .gitignore），随触碰契约的 PR 一起提交。",
      "登记位置：docs/process/known-gaps.md",
    ],
  );
} else {
  genFiles = authoritativeArtifacts;
  record(
    "[3] 生成物存在性（proto/gen）",
    "生成物目录",
    "pass",
    `权威位置 ${GEN_AUTHORITATIVE.label} 已发现 ${genFiles.length} 个生成文件；${GEN_LEGACY.label} 无生成物（唯一性成立）`,
    genFiles
      .slice(0, 10)
      .map((f) => `  · ${f.replace(REPO_ROOT + "\\", "").replace(REPO_ROOT + "/", "")}`)
      .concat(genFiles.length > 10 ? [`  … 其余 ${genFiles.length - 10} 个省略`] : []),
  );
}

// ===========================================================================
// [4] 契约变更单归档索引：docs/contracts/CHG-*.md ⊆ docs/contracts/README.md 索引
//     阶段 0 允许为空（尚无变更单），但一旦存在未索引的文件即失败。
// ===========================================================================
const contractsDir = join(REPO_ROOT, "docs", "contracts");
const contractsReadmePath = join(contractsDir, "README.md");
if (!existsSync(contractsReadmePath)) {
  record(
    "[4] 契约变更单索引",
    "docs/contracts/README.md",
    "fail",
    "缺少 docs/contracts/README.md —— 变更单没有索引页（§3 第 6 步要求归档）",
  );
} else {
  const readme = stripBom(readFileSync(contractsReadmePath, "utf8"));
  const chgFiles = existsSync(contractsDir)
    ? readdirSync(contractsDir).filter((n) => /^CHG-[0-9]{4}-[0-9]{3}.*\.md$/.test(n))
    : [];
  const chgPattern = /CHG-\d{4}-\d{3}/;

  // 重复编号检测（编号规则：不复用、不重排）
  const seen = new Map();
  for (const f of chgFiles) {
    const id = f.match(chgPattern)[0];
    seen.set(id, [...(seen.get(id) ?? []), f]);
  }
  const duplicated = [...seen.entries()].filter(([, fs]) => fs.length > 1);

  const missing = chgFiles.filter((f) => !readme.includes(f) && !readme.includes(f.match(chgPattern)[0]));
  const indexed = chgFiles.length - missing.length;

  const lines = [
    `已归档变更单：${chgFiles.length} 个；已在 README.md 索引：${indexed} 个`,
  ];
  if (chgFiles.length === 0) {
    lines.push(
      "阶段 0 尚无契约变更单，索引为空属预期（第一条变更单预计出现在 B0/B1 契约变更流首次实战）。",
    );
    lines.push("索引格式要求：README.md 的索引表每行含 `CHG-YYYY-NNN` 编号与文件名，本脚本按字符串包含判定。");
  }
  for (const f of chgFiles) lines.push(`  · ${f}${missing.includes(f) ? "   ← 未索引！" : "   ✓ 已索引"}`);
  for (const [id, fs] of duplicated) lines.push(`  ✗ 编号重复：${id} 出现在 ${fs.join(", ")}`);

  if (missing.length > 0 || duplicated.length > 0) {
    record(
      "[4] 契约变更单索引",
      "docs/contracts/CHG-*.md ⊆ docs/contracts/README.md 索引",
      "fail",
      `${missing.length} 个变更单未索引，${duplicated.length} 个编号重复`,
      [
        ...lines,
        "修法：在 docs/contracts/README.md 的索引表中登记编号与文件名（§3 第 6 步：未登记 = 未归档）。",
      ],
    );
  } else {
    record(
      "[4] 契约变更单索引",
      "docs/contracts/CHG-*.md ⊆ docs/contracts/README.md 索引",
      "pass",
      chgFiles.length === 0 ? "阶段 0 允许为空（已确认 README.md 存在且格式可解析）" : "全部已索引",
      lines,
    );
  }
}

// ===========================================================================
// [5] 工作流 env 的版本 pin：.github/workflows/*.yml + rust-toolchain.toml
//     ↔ versions.lock.toml
//
//     为什么必须有这一条：`pr-gate.yml` 的注释写着「工具链版本的真值在
//     versions.lock.toml……此处与它保持一致，不一致会被 codegen-consistency job
//     抓出来」。**在本检查项存在之前，那句话是假的** —— 本脚本只比对
//     `toolchain.versions.json`，从不读工作流。实测后果：三个工作流的
//     `PROTOC_VERSION` 写着 `28.3`，而真相源早已是 `29.6`，漂了整整一个阶段
//     没人发现（是首次真实 CI 运行才顺带暴露的）。
//
//     一句话：**凡是"文档声称某处会被校验"的地方，都必须真的有一条校验**，
//     否则那句声称本身就是缺陷来源。
// ===========================================================================
const WORKFLOW_ENV_FIELDS = [
  { env: "RUST_VERSION", lockPath: ["toolchain", "rust"] },
  { env: "NODE_VERSION", lockPath: ["toolchain", "node"] },
  { env: "PNPM_VERSION", lockPath: ["toolchain", "pnpm"] },
  { env: "PROTOC_VERSION", lockPath: ["codegen", "protoc"] },
];
const workflowsDir = join(REPO_ROOT, ".github", "workflows");
if (lock) {
  const pinProblems = [];
  const pinLines = [];

  // ① 三个工作流的 env 块
  const wfFiles = existsSync(workflowsDir)
    ? readdirSync(workflowsDir)
        .filter((n) => /\.ya?ml$/i.test(n))
        .sort()
    : [];
  for (const f of wfFiles) {
    const text = stripBom(readFileSync(join(workflowsDir, f), "utf8"));
    for (const field of WORKFLOW_ENV_FIELDS) {
      const m = text.match(new RegExp(`^[ \\t]*${field.env}[ \\t]*:[ \\t]*"([^"]*)"`, "m"));
      if (!m) continue;
      const expected = lock[field.lockPath[0]]?.[field.lockPath[1]];
      if (expected === undefined) continue;
      const declared = m[1];
      if (normalizeVersion(declared) !== normalizeVersion(String(expected))) {
        pinProblems.push(`${f}: ${field.env}="${declared}" 与 versions.lock.toml 的 ${expected} 不一致`);
        pinLines.push(`  ✗ ${f.padEnd(20)} ${field.env.padEnd(15)} ${declared.padEnd(9)} ≠ lock ${expected}`);
      } else {
        pinLines.push(`  ✓ ${f.padEnd(20)} ${field.env.padEnd(15)} ${declared}`);
      }
    }
  }

  // ② rust-toolchain.toml 的 channel（第四处 pin：它决定"在仓库目录里裸跑 cargo"用哪个版本）
  const toolchainToml = readText("rust-toolchain.toml");
  if (toolchainToml) {
    const m = toolchainToml.match(/^[ \t]*channel[ \t]*=[ \t]*"([^"]*)"/m);
    const expected = lock.toolchain?.rust;
    if (m && expected !== undefined) {
      if (normalizeVersion(m[1]) !== normalizeVersion(String(expected))) {
        pinProblems.push(`rust-toolchain.toml: channel="${m[1]}" 与 versions.lock.toml 的 ${expected} 不一致`);
        pinLines.push(`  ✗ rust-toolchain.toml   channel         ${m[1].padEnd(9)} ≠ lock ${expected}`);
      } else {
        pinLines.push(`  ✓ rust-toolchain.toml   channel         ${m[1]}`);
      }
    }
  }

  if (pinProblems.length === 0) {
    record(
      "[5] 工作流/工具链 pin ↔ 版本真相源",
      ".github/workflows/*.yml 的 env + rust-toolchain.toml ↔ versions.lock.toml",
      "pass",
      `三个工作流的 4 个版本 env + rust-toolchain.toml 的 channel 全部与真相源一致`,
      pinLines,
    );
  } else {
    record(
      "[5] 工作流/工具链 pin ↔ 版本真相源",
      ".github/workflows/*.yml 的 env + rust-toolchain.toml ↔ versions.lock.toml",
      "fail",
      `${pinProblems.length} 处漂移：${pinProblems.join("；")}`,
      [
        ...pinLines,
        "修法：以 versions.lock.toml 为唯一真相源，同步三个工作流的 env 与 rust-toolchain.toml；",
        "      版本级改动需要 ADR（docs/adr/）—— 例：ADR-0007（Rust 1.83.0 → 1.98.1）。",
      ],
    );
  }
}

// ===========================================================================
// [6] ADR 索引：docs/adr/NNNN-*.md ⊆ docs/adr/README.md 的索引表
//
//     为什么要有这一条：`docs/adr/README.md` 自己写着「新增 ADR 时必须同步更新本表，
//     否则视为 PR 不完整」。实测：**0002–0006 五条 ADR 全都没登记**（表里只有 0001）。
//     又是"规则存在、机制不存在"。
//
//     不做的事：不校验状态与日期字段的准确性（那需要解析每家 ADR 的自由格式，
//     收益低而误报多）。只守一件事：**每条 ADR 都在索引里出现过**。
// ===========================================================================
const adrDir = join(REPO_ROOT, "docs", "adr");
const adrReadmePath = join(adrDir, "README.md");
if (!existsSync(adrReadmePath)) {
  record(
    "[6] ADR 索引",
    "docs/adr/README.md",
    "fail",
    "缺少 docs/adr/README.md —— ADR 没有索引页（无法回答「我们做过哪些决策」）",
  );
} else {
  const adrReadme = stripBom(readFileSync(adrReadmePath, "utf8"));
  const adrFiles = existsSync(adrDir)
    ? readdirSync(adrDir)
        .filter((n) => /^\d{4}-.+\.md$/.test(n) && !n.startsWith("0000-"))
        .sort()
    : [];
  const adrLines = [];
  const adrMissing = [];
  for (const f of adrFiles) {
    const id = f.slice(0, 4);
    // 索引里可以是 `[0007](0007-....md)` 或裸编号，两种写法都接受。
    const indexed = adrReadme.includes(f) || adrReadme.includes(`[${id}]`) || adrReadme.includes(`| ${id} `);
    if (!indexed) adrMissing.push(f);
    adrLines.push(`  ${indexed ? "✓" : "✗"} ${f}${indexed ? "" : "   ← 未索引！"}`);
  }
  if (adrMissing.length > 0) {
    record(
      "[6] ADR 索引",
      "docs/adr/NNNN-*.md ⊆ docs/adr/README.md 索引",
      "fail",
      `${adrMissing.length} 条 ADR 未登记：${adrMissing.join(", ")}`,
      [...adrLines, "修法：在 docs/adr/README.md §8 的索引表里补行（编号 / 标题 / 状态 / 日期）。"],
    );
  } else {
    record(
      "[6] ADR 索引",
      "docs/adr/NNNN-*.md ⊆ docs/adr/README.md 索引",
      "pass",
      `${adrFiles.length} 条 ADR 全部已登记`,
      adrLines,
    );
  }
}

// ===========================================================================
// 报告
// ===========================================================================
const fails = checks.filter((c) => c.status === "fail");
const warns = checks.filter((c) => c.status === "warn");

if (FLAG_JSON) {
  console.log(
    JSON.stringify(
      {
        repoRoot: REPO_ROOT,
        requireGen: FLAG_REQUIRE_GEN,
        fatalErrors: fatal,
        checks,
        summary: { pass: checks.length - fails.length - warns.length, warn: warns.length, fail: fails.length },
      },
      null,
      2,
    ),
  );
} else {
  console.log("=".repeat(78));
  console.log("DraftLink · 生成物与版本一致性报告（手册 §1.2 / §4.2 规则 3 / §10 硬规矩 1）");
  console.log("=".repeat(78));
  console.log(`仓库根：${REPO_ROOT}`);
  console.log(`模式：${FLAG_REQUIRE_GEN ? "--require-gen（proto/gen 为空即失败）" : "阶段 0 默认模式（proto/gen 为空仅警告）"}`);
  console.log("");
  for (const c of checks) {
    const icon = c.status === "pass" ? "✓ PASS" : c.status === "warn" ? "⚠ WARN" : "✗ FAIL";
    console.log(`${icon}  ${c.id}`);
    console.log(`        ${c.title}`);
    console.log(`        ${c.detail}`);
    for (const l of c.lines) console.log(`        ${l}`);
    console.log("");
  }
  console.log("-".repeat(78));
  console.log(
    `汇总：PASS ${checks.length - fails.length - warns.length} · WARN ${warns.length} · FAIL ${fails.length}` +
      (fatal.length ? ` · FATAL ${fatal.length}` : ""),
  );
  if (fatal.length) {
    console.log("");
    console.log("致命错误（脚本无法完成校验，属基建故障而非契约故障）：");
    for (const f of fatal) console.log(`  ! ${f}`);
  }
  console.log("");
  if (fatal.length) {
    console.log("结论：退出码 2 —— 基建故障。先修复缺失/损坏的真相源文件。");
  } else if (fails.length) {
    console.log("结论：退出码 1 —— 存在实质不一致，阻塞 PR（详见上方 FAIL 项）。");
  } else if (warns.length) {
    console.log("结论：退出码 0 —— 无实质不一致；但存在「未生成待办」，见上方 WARN。");
    console.log("      注意：WARN ≠ 通过。生成物缺失意味着「proto ↔ 生成代码」一致性当前无法校验。");
  } else {
    console.log("结论：退出码 0 —— 全部一致。");
  }
  console.log("=".repeat(78));
}

process.exit(fatal.length ? 2 : fails.length ? 1 : 0);
