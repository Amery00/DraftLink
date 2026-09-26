#!/usr/bin/env node
// ============================================================================
// DraftLink · 工具链真相源改动必须附 ADR（手册 §1.2；缺口 G-17）
// ============================================================================
// 手册 §1.2：**工具链第一天锁死**；升级必须走 ADR，并同步更新 CI 与自托管 Runner 镜像。
// `docs/adr/README.md` §5 把这条写成流程要求，但在这份脚本之前，它只有 CI 里的一段
// shell 检查，而且只看 PR 描述里有没有 `ADR-NNNN` / `docs/adr/`。
//
// 为什么把它改成脚本（这一条比检查本身更重要）
// ---------------------------------------------------------------------------
// 那段 shell **只能在 PR 上跑**：本机复现不了 ⇒ 改没改对、会不会误判，谁也不知道。
// 本仓已经为"只活在 CI 里的检查"付过五次真实运行的代价（G-10 / G-32 / G-63 / G-64 / G-65）。
// 因此这里把它变成**本机可跑、可制造红绿**的判据，并让 CI 调用同一份逻辑
// （一处定义，两处使用 —— 而不是两份会漂移的规则）。
//
// 判定规则（两道证据，满足其一即可）
// ---------------------------------------------------------------------------
//   触碰了工具链真相源（`versions.lock.toml` / `toolchain.versions.json` /
//   `rust-toolchain.toml` / `.node-version`）时，必须满足：
//     ① **本 PR 自己带了 ADR** —— 改动里有 `docs/adr/NNNN-*.md`（新增或修改）。
//        这是最强证据：ADR 就在这次改动里。
//     ② 或者改动说明里引用了 ADR —— `ADR-NNNN` 或 `docs/adr/` 出现在
//        PR 描述（`DRAFTLINK_PR_BODY`）或这段改动的提交信息里。
//
// 用法
// ---------------------------------------------------------------------------
//   node scripts/check-version-adr.mjs                  # 与 origin/main 比较
//   DRAFTLINK_BASE_REF=origin/main node scripts/...     # 指定比较基准
//   # 本机造红造绿（不碰 git 状态，判据自测用）：
//   DRAFTLINK_CHANGED_FILES="versions.lock.toml" node scripts/...
//   DRAFTLINK_CHANGED_FILES="versions.lock.toml" DRAFTLINK_EVIDENCE_TEXT="ADR-0007" node scripts/...
// ============================================================================

import { execFileSync } from 'node:child_process';
import process from 'node:process';

/** 工具链真相源（与 `versions.lock.toml` 的注释、工作流的 env 一一对应）。 */
const WATCHED_NAMES = [
  'versions.lock.toml',
  'toolchain.versions.json',
  'rust-toolchain.toml',
  '.node-version',
];
const WATCHED = WATCHED_NAMES.map((name) => new RegExp(`^${name.replaceAll('.', '\\.')}$`));

/** "本次改动自己带了 ADR"的判定。 */
const ADR_FILE = /^docs\/adr\/\d{4}-.+\.md$/;

/** "改动说明里引用了 ADR"的判定。 */
const ADR_REFERENCE = /ADR-\d{4}|docs\/adr\//;

function git(args) {
  try {
    return execFileSync('git', args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
  } catch {
    return '';
  }
}

function lines(text) {
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
}

function changedFiles() {
  const fromEnv = process.env.DRAFTLINK_CHANGED_FILES;
  if (fromEnv !== undefined) {
    return { files: lines(fromEnv), source: 'DRAFTLINK_CHANGED_FILES（调用方给定）' };
  }
  const base = process.env.DRAFTLINK_BASE_REF || 'origin/main';
  const ranges = [[`${base}...HEAD`], ['HEAD~1', 'HEAD']];
  for (const range of ranges) {
    const diff = git(['diff', '--name-only', ...range]);
    const files = lines(diff);
    if (files.length > 0) {
      return { files, source: `git diff --name-only ${range.join(' ')}` };
    }
  }
  return { files: [], source: `git diff（与 ${base} 无差异，且 HEAD~1 也无差异）` };
}

function evidenceText() {
  const parts = [];
  // ① PR 描述（CI 里由工作流传进来）。
  const prBody = process.env.DRAFTLINK_PR_BODY;
  if (prBody) parts.push(prBody);
  // ② 显式的判定文本（本机造红造绿用；也是"改动说明"这个概念的通用入口）。
  const explicit = process.env.DRAFTLINK_EVIDENCE_TEXT;
  if (explicit) parts.push(explicit);
  // ③ 兜底：这段改动的提交信息。本机没有 PR 描述，但"引用 ADR"在提交信息里同样成立。
  const base = process.env.DRAFTLINK_BASE_REF || 'origin/main';
  for (const range of [[`${base}..HEAD`], ['-1']]) {
    const log = git(['log', '--format=%B', ...range]);
    if (log.trim().length > 0) {
      parts.push(log);
      break;
    }
  }
  return parts.join('\n');
}

function main() {
  const { files, source } = changedFiles();
  const watched = files.filter((file) => WATCHED.some((pattern) => pattern.test(file)));
  const adrFiles = files.filter((file) => ADR_FILE.test(file));
  const evidence = evidenceText();
  const reference = evidence.match(ADR_REFERENCE);

  console.log('='.repeat(78));
  console.log('DraftLink · 工具链真相源改动的 ADR 检查（scripts/check-version-adr.mjs）');
  console.log('='.repeat(78));
  console.log(`改动来源：${source}`);
  console.log(`改动文件：${files.length} 个`);
  console.log(`触碰的工具链真相源：${watched.length === 0 ? '（无）' : watched.join('、')}`);
  console.log(`改动里自带的 ADR：${adrFiles.length === 0 ? '（无）' : adrFiles.join('、')}`);
  console.log(`改动说明里的 ADR 引用：${reference ? reference[0] : '（无）'}`);
  console.log('-'.repeat(78));

  if (watched.length === 0) {
    console.log('✓ PASS  本 PR 未触碰工具链真相源，无需 ADR。');
    console.log(`  判定依据：改动文件不含 ${WATCHED_NAMES.join(' / ')}。`);
    console.log('='.repeat(78));
    console.log('汇总：PASS 1 · FAIL 0');
    return 0;
  }

  if (adrFiles.length > 0 || reference) {
    console.log('✓ PASS  触碰了工具链真相源，且附有 ADR。');
    if (adrFiles.length > 0) console.log(`  证据①（最强）：ADR 就在本次改动里 —— ${adrFiles.join('、')}`);
    if (reference) console.log(`  证据②：改动说明里引用了 —— ${reference[0]}`);
    console.log('='.repeat(78));
    console.log('汇总：PASS 1 · FAIL 0');
    return 0;
  }

  console.log('✗ FAIL  改动了工具链真相源，但没有附 ADR。');
  console.log(`  触碰的文件：${watched.join('、')}`);
  console.log('');
  console.log('手册 §1.2：工具链第一天锁死；升级必须走 ADR，并同步更新 CI 与自托管 Runner 镜像。');
  console.log('两道证据满足其一即可：');
  console.log('  ① 在 docs/adr/ 新增（或修改）ADR-NNNN-<短标题>.md（模板见 docs/adr/0000-template.md）；');
  console.log('  ② 在 PR 描述或提交信息里引用它（写 ADR-NNNN 或路径 docs/adr/…）。');
  console.log('  提示：新增 ADR 后别忘了登记 docs/adr/README.md 的索引表 ——');
  console.log('        那一条由 scripts/check-codegen-consistency.mjs 的检查项 [6] 守着。');
  console.log('='.repeat(78));
  console.log('汇总：PASS 0 · FAIL 1');
  return 1;
}

process.exit(main());
