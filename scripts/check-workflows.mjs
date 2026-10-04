#!/usr/bin/env node
// GitHub Actions 工作流的**结构性一致**（第 82 轮；G-10 的"只能人工逐文件自查"那一半）。
//
// # 为什么需要它
//
// `docs/process/known-gaps.md` 的 G-10 写着：工作流的 YAML"仅经人工逐文件自查"，
// 表达式语法、action 版本可用性、矩阵展开、权限配置**均未机器校验**。本机没有 `actionlint`
// （也不下载它 —— 一个 YAML 解析器换来的东西，下面这些规则用正则就能判），因此这里判**四条**：
//
//   1. **每个 job 都有 `timeout-minutes`** —— 这是本仓的硬规矩（"挂住的判据等于没有判据"），
//      而且它的失效形态最阴：job 一直排队/一直跑，**run 永远不结束**（G-11 就吃过一次）；
//   2. **每个 `uses:` 都带版本**（`@v4` / `@<sha>`）；**本地复合 action（`./…`）例外** ——
//      它们跟仓库一起版本化，钉 `@` 反而是错的；
//   3. **引用的脚本必须存在**：`node scripts/*.mjs` 与本地 action 的路径。
//      仓里已经写了三次"不要引用不存在的脚本"（都是注释），这条把它变成机器判的；
//   4. **`needs:` 指向的 job 必须存在** —— 改名之后悬空的依赖会让整条流水线**永不触发**
//      （而"没触发"在界面上和"没问题"长得一样）。
//
// # 判据的边界（写清楚）
//
// 它**不是** actionlint：不解析表达式 `${{ }}`、不校验 action 的输入参数、不校验权限模型。
// 它只判上面四条 —— 那些都是"改一处、忘一处"的类型，也是最容易在合并前漏掉的类型。
// 只读文件、不改任何东西；夹具自检（4 个）保证它**会红**。
//
// 用法：`node scripts/check-workflows.mjs`（无参数；退出码 0 = 一致）

import { existsSync, readFileSync, readdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const WORKFLOW_DIR = ".github/workflows";

/** 顶格的两个空格 + 名字 + 冒号 = 一个 job 的开始（本仓所有工作流都用这个缩进）。 */
const JOB_START = /^ {2}([A-Za-z0-9_-]+):\s*$/;

/**
 * 解析一份工作流文本（**只用它判上面四条**，因此不需要完整 YAML）。
 *
 * 返回：`{ jobs: [{name, line, hasTimeout, uses: [], needs: [], scripts: []}] }`
 */
export function parseWorkflow(source) {
  const lines = source.split("\n");
  const jobs = [];
  let insideJobs = false;
  let current = null;
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index];
    // `jobs:` 之后才是 job；再遇到下一个顶格键（如 `env:`）就收工。
    if (/^jobs:\s*$/.test(line)) {
      insideJobs = true;
      continue;
    }
    if (insideJobs && /^[A-Za-z]/.test(line)) {
      insideJobs = false;
      current = null;
      continue;
    }
    if (!insideJobs) continue;
    const start = JOB_START.exec(line);
    if (start !== null) {
      current = {
        name: start[1],
        line: index + 1,
        hasTimeout: false,
        uses: [],
        needs: [],
        scripts: [],
      };
      jobs.push(current);
      continue;
    }
    if (current === null) continue;
    if (/^ {4}timeout-minutes:/.test(line)) current.hasTimeout = true;
    // 步骤里的写法是 `- uses: owner/repo@vX`，因此允许一个前导的 `- `。
    for (const match of line.matchAll(/^\s*-?\s*uses:\s*(\S+)/g)) {
      current.uses.push({ value: match[1], line: index + 1 });
    }
    const needs = /^\s*needs:\s*(.+)$/.exec(line);
    if (needs !== null) {
      const list = needs[1].startsWith("[")
        ? needs[1].replace(/[[\]]/g, "").split(",")
        : [needs[1]];
      for (const item of list) {
        const trimmed = item.trim().replace(/["']/g, "");
        if (trimmed.length > 0) current.needs.push({ value: trimmed, line: index + 1 });
      }
    }
    for (const match of line.matchAll(/node\s+(scripts\/[\w.-]+\.mjs)/g)) {
      current.scripts.push({ value: match[1], line: index + 1 });
    }
  }
  return { jobs };
}

/** 一条违规。 */
function problem(file, line, kind, text) {
  return { file, line, kind, text };
}

/**
 * **判据本体**（纯函数：喂 `(文件名, 文本)` 列表，返回问题清单 —— 便于夹具自检）。
 */
export function checkWorkflows(files) {
  const problems = [];
  const jobNames = new Map();
  const parsed = new Map();
  for (const [name, source] of files) {
    const { jobs } = parseWorkflow(source);
    parsed.set(name, jobs);
    // 同名 job **只在同一个文件里**才算冲突：GitHub 的 job id 是按工作流文件作用域的，
    // `pr-gate.yml` 与 `nightly.yml` 各有一个 `lint-rust` 是完全正常的（第一版把这条
    // 判成全局唯一，于是把 7 个正常的复用报成了冲突 —— 判据自己的假阳性）。
    const seen = new Map();
    for (const job of jobs) {
      if (seen.has(job.name)) {
        problems.push(
          problem(name, job.line, "duplicate-job", `job「${job.name}」在本文件里第 ${seen.get(job.name)} 行已经有了（同名 job 会让 needs 指向不确定的那一个）`),
        );
      }
      seen.set(job.name, job.line);
    }
  }
  for (const [name, jobs] of parsed) {
    // `needs` 指的是**同一个工作流文件**里的 job（作用域同 `duplicate-job` 那条注释）。
    const jobNames = new Set(jobs.map((job) => job.name));
    for (const job of jobs) {
      if (!job.hasTimeout) {
        problems.push(
          problem(
            name,
            job.line,
            "no-timeout",
            `job \`${job.name}\` 没有 \`timeout-minutes\` —— 挂住的 job 会让整个 run **永远不结束**（G-11 吃过一次：状态停在 queued，其余全绿也没用）`,
          ),
        );
      }
      for (const use of job.uses) {
        if (use.value.startsWith("./")) {
          // 本地复合 action：路径必须存在（它们跟仓库一起版本化，不钉 `@`）。
          if (!existsSync(resolve(repoRoot, use.value))) {
            problems.push(
              problem(name, use.line, "missing-local-action", `本地 action 不存在：\`${use.value}\``),
            );
          }
          continue;
        }
        if (!use.value.includes("@")) {
          problems.push(
            problem(
              name,
              use.line,
              "unpinned-action",
              `\`${use.value}\` 没有版本（写成 \`owner/repo@vX\` 或 \`@<sha>\`）—— 上游一次破坏性改动会直接打到主干`,
            ),
          );
        }
      }
      for (const need of job.needs) {
        if (!jobNames.has(need.value)) {
          problems.push(
            problem(
              name,
              need.line,
              "needs-unknown",
              `job \`${job.name}\` 依赖的 \`${need.value}\` 不存在 —— 悬空依赖会让这条流水线**永不触发**，而"没触发"在界面上和"没问题"长得一样`,
            ),
          );
        }
      }
      for (const script of job.scripts) {
        if (!existsSync(resolve(repoRoot, script.value))) {
          problems.push(
            problem(name, script.line, "missing-script", `引用的脚本不存在：\`${script.value}\``),
          );
        }
      }
    }
  }
  return problems;
}

// ---------------------------------------------------------------------------
// 夹具自检（**每次运行都跑**；失败即 FAIL，绝不降级成 WARN）
// ---------------------------------------------------------------------------

function runSelfChecks() {
  const failures = [];
  const good = [
    "jobs:",
    "  build:",
    "    timeout-minutes: 30",
    "    steps:",
    "      - uses: actions/checkout@v4",
    "      - uses: ./.github/actions/local-ok",
    "      - run: node scripts/check-doc-links.mjs",
  ].join("\n");
  // 夹具用的本地 action 与脚本要真的存在，否则"好"的夹具会红（这正是判据在做的事）。
  const localAction = ".github/actions/tauri-linux-deps";
  const script = "scripts/check-doc-links.mjs";

  const fixtures = [
    {
      name: "合格的工作流 ⇒ 零问题",
      files: [["good.yml", good.replace("./.github/actions/local-ok", `./${localAction}`)]],
      expect: [],
    },
    {
      name: "缺 timeout-minutes ⇒ no-timeout",
      files: [["bad.yml", good.replace("    timeout-minutes: 30\n", "").replace("./.github/actions/local-ok", `./${localAction}`)]],
      expect: ["no-timeout"],
    },
    {
      name: "action 没钉版本 ⇒ unpinned-action",
      files: [
        [
          "bad.yml",
          good.replace("actions/checkout@v4", "actions/checkout").replace("./.github/actions/local-ok", `./${localAction}`),
        ],
      ],
      expect: ["unpinned-action"],
    },
    {
      name: "引用不存在的脚本 ⇒ missing-script",
      files: [
        [
          "bad.yml",
          good
            .replace("./.github/actions/local-ok", `./${localAction}`)
            .replace(script, "scripts/check-nonexistent.mjs"),
        ],
      ],
      expect: ["missing-script"],
    },
    {
      name: "needs 指向不存在的 job ⇒ needs-unknown",
      files: [
        [
          "bad.yml",
          `${good.replace("./.github/actions/local-ok", `./${localAction}`)}\n  test:\n    timeout-minutes: 10\n    needs: [根本没有]\n`,
        ],
      ],
      expect: ["needs-unknown"],
    },
  ];
  for (const fixture of fixtures) {
    let observed;
    try {
      observed = checkWorkflows(fixture.files).map((item) => item.kind);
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

const self = runSelfChecks();
console.log("GitHub Actions 工作流结构一致（G-10 的机器化那一半）");
console.log(`  自检：${self.total - self.failures.length}/${self.total} 通过`);

const dir = resolve(repoRoot, WORKFLOW_DIR);
let files = [];
try {
  files = readdirSync(dir)
    .filter((name) => name.endsWith(".yml") || name.endsWith(".yaml"))
    .map((name) => [name, readFileSync(resolve(dir, name), "utf8")]);
} catch (error) {
  console.log(`FAIL [io] ${WORKFLOW_DIR} 读不到：${error.message}`);
  process.exit(1);
}
if (files.length === 0) {
  console.log(`FAIL [io] ${WORKFLOW_DIR} 里一个工作流都没读到 —— **空结果绝不能看起来像通过**`);
  process.exit(1);
}

const problems = [
  ...self.failures.map((text) => ({ file: "self-check", line: 0, kind: "self-check", text })),
  ...checkWorkflows(files),
];

const jobCount = files.reduce((sum, [, source]) => sum + parseWorkflow(source).jobs.length, 0);
console.log(`  工作流：${files.length} 个文件 / ${jobCount} 个 job`);
console.log("-".repeat(78));
if (problems.length === 0) {
  console.log("PASS 每个 job 都有超时、action 都钉了版本、引用的脚本与 action 都存在、needs 没有悬空");
  process.exit(0);
}
for (const item of problems) {
  console.log(`FAIL ${item.file}:${item.line} [${item.kind}] ${item.text}`);
}
console.log(`\n汇总：PASS 0 · FAIL ${problems.length}`);
process.exit(1);
