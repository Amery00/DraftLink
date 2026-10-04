#!/usr/bin/env node
// =============================================================================
// 构建口径一致性（tauri.conf ↔ packages/ui 清单 ↔ vite 端口 ↔ 外壳产物）
//
// 第 85 轮的真缺陷：`apps/desktop/src-tauri/tauri.conf.json` 的 `beforeDevCommand`
// 写着 `pnpm --filter @draftlink/ui run dev`，而 `packages/ui/package.json` 里
// **没有 `dev` 脚本** —— 实测报 `ERR_PNPM_RECURSIVE_RUN_NO_SCRIPT`。
//
// 这类漂移的恶劣之处在于它**不报编译错**：它只是让开发模式那条路默默断掉，
// 而"开发跑不起来"和"还没开发完"在人眼里长得一模一样。所以这里把"配置里点名的
// 包与脚本"变成机器判据。
//
// # 判的五条（每条都会打印 OK/FAIL，空解析/空匹配一律算失败）
//
//   [a] `beforeDevCommand` / `beforeBuildCommand` 的 `--filter <pkg>` 必须等于
//       `packages/ui/package.json` 的 `name` —— 点名错了包，跑的是别人家的脚本；
//   [b] 其中的 `run <script>` 必须在该 package 的 `scripts` 里真实存在 ——
//       **这条正是第 85 轮缺陷的守卫**；
//   [c] `build.devUrl` 的端口必须与 `packages/ui/vite.config.*` 的实际服务端口一致。
//       没有显式 `server.port` 就按 vite 默认 5173 比，并在输出里**点明"用的是默认端口"**
//       —— 默认值是推断，不是读出来的配置，必须让人看见；
//   [d] `build.frontendDist` 指向的目录：存在则打印内容摘要（index.html / 顶层项 /
//       assets 项 / 文件总数）。**不存在分两档**（第 85 轮 Lead 定的口径）：
//         · 默认档（无参数）：打印机器可读的 `WARN`，明说"产物未构建 ⇒ 这一步没验"，
//           **不判失败** —— 因为 `packages/ui/dist/` 是 .gitignore 的产物，而不构建 UI 的
//           job（如 docs-links）不该为了这一条去装依赖；
//         · `--require-dist`：产物不存在 ⇒ **FAIL**（不许静默通过）。
//       两档的**接线位置**：docs-links 跑默认档，build-three-targets 在
//       `pnpm -r --if-present build` 之后跑 `--require-dist` —— 于是"产物存在"这条在 CI 里
//       被真的强制，只是强制的岗位是刚构建过 UI 的那个；
//   [e] `apps/desktop/src-tauri/Cargo.toml` 里必须存在一个把 `tauri/custom-protocol`
//       打开的特性（本仓约定叫 `standalone`）。没有它，release 构建出来的外壳会继续
//       去连 `devUrl`（localhost:5173），装到别人机器上就是一块白板。
//
// # 判据的边界（写清楚，避免它变成"看起来在查、其实没查"）
//
//   - **只读**：不改任何文件（`Cargo.toml` 是 Lead 的范围，这里只读它做断言）；
//   - **空解析 / 空匹配一律算失败**：文件读不到、JSON 坏了、正则没匹配到，都直接红 ——
//     这条判据最大的失效形态是"什么也没解析到，于是什么也没报"，看起来通过；
//   - 不校验 `devUrl` 的主机名、不校验 CSP、不解析 vite 配置里的 `root` / `base`
//     （本仓都用默认值）；vite 配置只按文本找 `server.port` 这个**字面量整数**，
//     读到 `port: Number(...)` 这种非字面量就判失败（读不出来就是读不出来，不许猜）；
//   - `frontendDist` 的存在性分两档（见 [d]）：默认档**只警告**，`--require-dist` 才失败。
//     因此默认档在干净 checkout 上是绿的但**没验产物** —— 这一点由 `WARN` 行显式说出来，
//     不让它变成"看起来验过了"；
//   - 不判断 `custom-protocol` 特性的名字是否恰好叫 `standalone`：只要有一个特性
//     真的打开了 `tauri/custom-protocol`，Rust 侧就成立；脚本会把名字打出来。
//
// 用法：
//   node scripts/check-build-config.mjs                 # 默认档：frontendDist 不在只 WARN
//   node scripts/check-build-config.mjs --require-dist  # 严格档：frontendDist 不在即 FAIL
//   （两档的退出码都是 0 = 一致；默认档在"产物未构建"时仍然退 0，但会打印 WARN）
// =============================================================================

import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

const TAURI_CONF_PATH = "apps/desktop/src-tauri/tauri.conf.json";
const UI_PACKAGE_PATH = "packages/ui/package.json";
const CARGO_PATH = "apps/desktop/src-tauri/Cargo.toml";

/** vite 配置的候选名（找到第一个即用；真实项目里就这几种写法）。 */
const VITE_CONFIG_CANDIDATES = [
  "packages/ui/vite.config.ts",
  "packages/ui/vite.config.mts",
  "packages/ui/vite.config.cts",
  "packages/ui/vite.config.js",
  "packages/ui/vite.config.mjs",
  "packages/ui/vite.config.cjs",
];

/** vite 没有显式 `server.port` 时的默认端口（vite 6 的官方默认值）。 */
const VITE_DEFAULT_PORT = 5173;

// ---------------------------------------------------------------------------
// 解析器（纯函数，便于夹具自检直接喂构造出来的文本）
// ---------------------------------------------------------------------------

/**
 * 从 `pnpm --filter <pkg> run <script>` 形态的命令里取出包名与脚本名。
 *
 * 取不到就返回 `null`（调用方必须把 `null` 当失败 —— **空匹配不是"没问题"**）。
 * 值允许带引号：`--filter "@draftlink/ui"` 与 `--filter @draftlink/ui` 等价。
 */
export function parseTauriCommand(command) {
  const pick = (match) => (match === null ? null : (match[2] ?? match[3] ?? match[4]));
  const filter = /--filter[=\s]+("([^"]+)"|'([^']+)'|(\S+))/.exec(command);
  const run = /(?:^|\s)run\s+("([^"]+)"|'([^']+)'|(\S+))/.exec(command);
  return { package: pick(filter), script: pick(run) };
}

/**
 * 读 vite 配置文本里的 `server.port`（只认字面量整数）。
 *
 * 返回三态：
 *   - `{ declared: true, port: <n> }`  显式写了字面量端口；
 *   - `{ declared: false, port: null }` 没有 `server` 段 / 没有 port ⇒ 用 vite 默认值；
 *   - `{ opaque: true }`                声明了 port 但不是字面量 ⇒ **读不出来，必须失败**。
 */
export function parseVitePort(source) {
  const server = /server\s*:\s*\{([\s\S]*?)\}/.exec(source);
  if (server === null) return { declared: false, port: null, opaque: false };
  const numeric = /["']?port["']?\s*:\s*(\d+)/.exec(server[1]);
  if (numeric !== null) return { declared: true, port: Number(numeric[1]), opaque: false };
  const opaque = /["']?port["']?\s*:/.test(server[1]);
  return { declared: false, port: null, opaque };
}

/**
 * 找 `Cargo.toml` 里所有"打开 `tauri/custom-protocol`"的地方。
 *
 * 两种等价写法都认（并各自标出来源）：
 *   ① `[features]` 里某个特性把它列进依赖特性：`standalone = ["tauri/custom-protocol"]`；
 *   ② `tauri` 依赖行自己的 `features = [..., "custom-protocol"]`。
 */
export function parseCustomProtocol(source) {
  const hits = [];
  let inFeatures = false;
  let pending = null;
  const flush = () => {
    if (pending !== null && /tauri\s*\/\s*custom-protocol/.test(pending.value)) {
      hits.push({ kind: "feature", name: pending.name });
    }
    pending = null;
  };
  for (const raw of source.split("\n")) {
    const line = raw.replace(/#.*$/, "");
    if (/^\s*\[/.test(line)) {
      flush();
      inFeatures = /^\s*\[features\]\s*$/.test(line);
      continue;
    }
    if (!inFeatures) continue;
    if (pending !== null) {
      // 特性列表跨行：一直攒到出现 `]` 为止。
      pending.value += ` ${line}`;
      if (line.includes("]")) flush();
      continue;
    }
    const start = /^\s*([A-Za-z0-9_-]+)\s*=\s*\[(.*)$/.exec(line);
    if (start === null) continue;
    pending = { name: start[1], value: start[2] };
    if (start[2].includes("]")) flush();
  }
  flush();
  for (const raw of source.split("\n")) {
    if (/^\s*tauri\s*=/.test(raw) && /custom-protocol/.test(raw)) {
      hits.push({ kind: "dependency", name: "tauri" });
    }
  }
  return hits;
}

// ---------------------------------------------------------------------------
// 判据本体（纯函数：喂文本与目录摘要，返回问题清单 —— 便于夹具自检）
// ---------------------------------------------------------------------------

/**
 * @param {object} input
 * @param {string} input.tauriSource      tauri.conf.json 文本
 * @param {string} input.uiPackageSource  packages/ui/package.json 文本
 * @param {string} input.cargoSource      Cargo.toml 文本（读不到传 null）
 * @param {{path: string, source: string}|null} input.vite  vite 配置（找不到传 null）
 * @param {object|null} input.frontendDist 目录摘要（不存在用 `{exists:false}`）
 * @param {boolean} [input.requireDist]   严格档：产物不存在即失败（默认只警告）
 * @returns {{problems: Array, oks: Array, warnings: Array, notes: string[]}}
 */
export function checkBuildConfig(input) {
  const problems = [];
  const oks = [];
  const warnings = [];
  const notes = [];
  const ok = (id, text) => oks.push({ id, text });
  const fail = (id, text) => problems.push({ id, text });
  const warn = (id, text) => warnings.push({ id, text });

  // ---- 真值解析：坏 JSON / 读不到都直接红 ---------------------------------
  let conf = null;
  try {
    conf = JSON.parse(input.tauriSource);
    if (conf === null || typeof conf !== "object" || Array.isArray(conf)) {
      throw new Error("顶层不是对象");
    }
    ok("parse-tauri-conf", `${input.tauriConfPath} 可解析`);
  } catch (error) {
    fail(
      "parse-tauri-conf",
      `${input.tauriConfPath} 解析失败：${error.message} —— 空解析/坏解析一律算失败，绝不"看起来通过"`,
    );
  }
  let ui = null;
  try {
    ui = JSON.parse(input.uiPackageSource);
    if (ui === null || typeof ui !== "object" || Array.isArray(ui)) throw new Error("顶层不是对象");
    ok("parse-ui-package", `${input.uiPackagePath} 可解析（name=${JSON.stringify(ui.name)}）`);
  } catch (error) {
    fail("parse-ui-package", `${input.uiPackagePath} 解析失败：${error.message} —— 清单读不到就无法校验它点名的脚本`);
  }

  const build = conf !== null && typeof conf.build === "object" && conf.build !== null ? conf.build : null;
  if (conf !== null && build === null) {
    fail("parse-tauri-conf", `${input.tauriConfPath} 里没有 build 段 —— 没有构建口径就没有可守卫的对象`);
  }

  if (build !== null && ui !== null) {
    // ---- [a] + [b] 命令点名的包与脚本 ------------------------------------
    const scriptTable = typeof ui.scripts === "object" && ui.scripts !== null ? ui.scripts : {};
    const scriptNames = Object.keys(scriptTable).join("、") || "（空）";
    for (const field of ["beforeDevCommand", "beforeBuildCommand"]) {
      const value = build[field];
      if (typeof value !== "string" || value.trim() === "") {
        fail(
          "filter-package",
          `build.${field} 不是非空字符串（读到 ${JSON.stringify(value)}）—— 配置里没有这条命令，这条口径就没有守卫对象`,
        );
        fail("run-script", `build.${field} 读不到 ⇒ 无法校验它点名要跑的脚本（空值一律算失败）`);
        continue;
      }
      const parsed = parseTauriCommand(value);
      if (parsed.package === null) {
        fail(
          "filter-package",
          `build.${field} 里没解析到 \`--filter <pkg>\`（读到 \`${value}\`）—— 正则空匹配算失败`,
        );
      } else if (parsed.package !== ui.name) {
        fail(
          "filter-package",
          `build.${field} 点名的包是 \`${parsed.package}\`，而 ${input.uiPackagePath} 的 name 是 \`${ui.name}\` —— 点名错了包，跑的是别人家的脚本`,
        );
      } else {
        ok("filter-package", `build.${field}: --filter ${parsed.package} 与 ${input.uiPackagePath} 的 name 一致`);
      }
      if (parsed.script === null) {
        fail(
          "run-script",
          `build.${field} 里没解析到 \`run <script>\`（读到 \`${value}\`）—— 正则空匹配算失败`,
        );
      } else if (typeof scriptTable[parsed.script] !== "string") {
        fail(
          "run-script",
          `build.${field} 要跑 \`${parsed.script}\`，但 ${input.uiPackagePath} 的 scripts 里没有它（现有：${scriptNames}）—— **这正是第 85 轮的真缺陷**：这条路会以 ERR_PNPM_RECURSIVE_RUN_NO_SCRIPT 断掉，而且不报编译错`,
        );
      } else {
        ok(
          "run-script",
          `build.${field}: run ${parsed.script} 在 ${input.uiPackagePath} 里存在（→ \`${scriptTable[parsed.script]}\`）`,
        );
      }
    }

    // ---- [c] devUrl 端口 ↔ vite 实际端口 --------------------------------
    let urlPort = null;
    const devUrl = build.devUrl;
    if (typeof devUrl !== "string" || devUrl.trim() === "") {
      fail("dev-url-port", `build.devUrl 不是非空字符串（读到 ${JSON.stringify(devUrl)}）—— 外壳不知道去连哪里`);
    } else {
      try {
        const url = new URL(devUrl);
        if (url.port === "") {
          fail(
            "dev-url-port",
            `build.devUrl（${devUrl}）没有显式端口 —— 无法与 vite 端口比对（空解析算失败，不许按协议默认端口猜）`,
          );
        } else {
          urlPort = Number(url.port);
        }
      } catch (error) {
        fail("dev-url-port", `build.devUrl（${devUrl}）不是合法 URL：${error.message}`);
      }
    }

    let vitePort = null;
    let vitePortSource = "";
    if (input.vite === null || typeof input.vite.source !== "string") {
      fail(
        "dev-url-port",
        `找不到 packages/ui/vite.config.*（候选：${VITE_CONFIG_CANDIDATES.join("、")}）—— 端口无从校验，读不到就一定红`,
      );
    } else {
      const parsedVite = parseVitePort(input.vite.source);
      if (parsedVite.opaque === true) {
        fail(
          "dev-url-port",
          `${input.vite.path} 里声明了 server.port 但不是字面量整数 —— 机器判据读不出来，端口必须写成字面量（不许猜）`,
        );
      } else if (parsedVite.declared === true) {
        vitePort = parsedVite.port;
        vitePortSource = `${input.vite.path} 的 server.port`;
      } else {
        vitePort = VITE_DEFAULT_PORT;
        vitePortSource = `vite 默认端口 ${VITE_DEFAULT_PORT}（${input.vite.path} 里没有显式 server.port）`;
        notes.push(
          `⚠️ ${input.vite.path} 没有显式 \`server.port\` ⇒ 本项按 **vite 默认端口 ${VITE_DEFAULT_PORT}** 比对：这是**推断的默认值**，不是从配置里读出来的；一旦加了 server.port 或改用 --port，这条判据要跟着改`,
        );
      }
    }
    if (urlPort !== null && vitePort !== null) {
      if (urlPort === vitePort) {
        ok("dev-url-port", `build.devUrl 端口 ${urlPort} 与 ${vitePortSource} 一致`);
      } else {
        fail(
          "dev-url-port",
          `build.devUrl 端口是 ${urlPort}，而 ${vitePortSource} —— 外壳会去连一个没人监听的端口`,
        );
      }
    }

    // ---- [d] frontendDist 存在性与内容摘要 -------------------------------
    const frontendDist = build.frontendDist;
    if (typeof frontendDist !== "string" || frontendDist.trim() === "") {
      fail("frontend-dist", `build.frontendDist 不是非空字符串（读到 ${JSON.stringify(frontendDist)}）—— 外壳不知道该把哪个目录当界面`);
    } else if (input.frontendDist === null || input.frontendDist.exists !== true) {
      if (input.requireDist === true) {
        fail(
          "frontend-dist",
          `build.frontendDist 指向的目录**不存在**：${input.frontendDistPath}（按 ${input.tauriConfPath} 所在目录解析）—— 严格档（--require-dist）下这是失败：产物不在，外壳装出来就是白板`,
        );
      } else {
        warn(
          "frontend-dist",
          `build.frontendDist 指向的目录**不存在**：${input.frontendDistPath} —— 产物未构建 ⇒ [d] 这一步**没验**（默认档不判失败；要强制请加 --require-dist）。干净 checkout 上先 \`pnpm -r --if-present build\`，CI 里由 build-three-targets 的 --require-dist 那一档强制`,
        );
      }
    } else {
      const info = input.frontendDist;
      notes.push(
        `build.frontendDist 内容摘要：${input.frontendDistPath} → index.html ${info.indexHtml ? "存在" : "**缺失**"}；顶层 ${info.topLevelCount} 项；assets/ ${info.assetsCount} 项；文件合计 ${info.fileCount} 个`,
      );
      if (info.indexHtml !== true) {
        fail("frontend-dist", `${input.frontendDistPath} 里没有 index.html —— 目录在但入口不在，外壳加载不出任何东西`);
      }
      if (info.assetsExists !== true) {
        fail("frontend-dist", `${input.frontendDistPath} 里没有 assets/ 目录 —— vite 产物缺资源目录（空产物不允许被当作通过）`);
      }
      // 只有"入口 + 资源"都在时才打 OK：否则上面两条 FAIL 才是这一项的真结论。
      if (info.indexHtml === true && info.assetsExists === true) {
        ok("frontend-dist", `build.frontendDist 存在且内容完整（index.html 在，assets ${info.assetsCount} 项，文件合计 ${info.fileCount} 个）`);
      }
    }
  }

  // ---- [e] Cargo.toml 必须有一个打开 tauri/custom-protocol 的特性 -------
  if (typeof input.cargoSource !== "string") {
    fail("cargo-custom-protocol", `${input.cargoPath} 读不到 —— 无法断言 custom-protocol 特性（读不到就一定红）`);
  } else {
    const hits = parseCustomProtocol(input.cargoSource);
    if (hits.length === 0) {
      fail(
        "cargo-custom-protocol",
        `${input.cargoPath} 里没有任何地方打开 \`tauri/custom-protocol\` —— release 构建出来的外壳会**继续加载 devUrl**，装到别人机器上就是一块白板（第 85 轮缺陷的另一半）`,
      );
    } else {
      const names = [
        ...new Set(
          hits.map((hit) => (hit.kind === "feature" ? `特性 ${hit.name}` : "tauri 依赖行的 features")),
        ),
      ];
      ok("cargo-custom-protocol", `${input.cargoPath} 里有打开 \`tauri/custom-protocol\` 的声明：${names.join("、")}`);
    }
  }

  return { problems, oks, warnings, notes };
}

// ---------------------------------------------------------------------------
// 夹具自检（**每次运行都跑**；失败即 FAIL，绝不降级成 WARN）
// ---------------------------------------------------------------------------

function runSelfChecks() {
  const failures = [];
  const tauriWith = (over) =>
    JSON.stringify({
      build: {
        frontendDist: "../../../packages/ui/dist",
        devUrl: "http://localhost:5173",
        beforeDevCommand: "pnpm --filter @draftlink/ui run dev",
        beforeBuildCommand: "pnpm --filter @draftlink/ui run build",
        ...over,
      },
    });
  const okDist = { exists: true, indexHtml: true, assetsExists: true, assetsCount: 2, topLevelCount: 3, fileCount: 5 };
  const base = {
    tauriConfPath: TAURI_CONF_PATH,
    uiPackagePath: UI_PACKAGE_PATH,
    cargoPath: CARGO_PATH,
    frontendDistPath: "packages/ui/dist",
    tauriSource: tauriWith({}),
    uiPackageSource: JSON.stringify({ name: "@draftlink/ui", scripts: { dev: "vite", build: "vite build" } }),
    // 夹具里刻意**不写** server.port：正好覆盖"用默认端口"那条路径。
    vite: { path: "packages/ui/vite.config.ts", source: "export default defineConfig({ plugins: [react()] });" },
    cargoSource: '[features]\nstandalone = ["tauri/custom-protocol"]\n',
    frontendDist: okDist,
  };
  const make = (over = {}) => ({ ...base, ...over, vite: over.vite === undefined ? base.vite : over.vite, frontendDist: over.frontendDist === undefined ? base.frontendDist : over.frontendDist });

  const fixtures = [
    {
      name: "口径一致（vite 用默认端口）⇒ 零问题，且注记点明用的是默认端口",
      input: make({}),
      expect: [],
      expectNotes: ["vite 默认端口 5173"],
    },
    {
      name: "beforeDevCommand 指向不存在的脚本 ⇒ run-script（**第 85 轮的缺陷形态**）",
      input: make({ tauriSource: tauriWith({ beforeDevCommand: "pnpm --filter @draftlink/ui run 根本没有这个脚本" }) }),
      expect: ["run-script"],
    },
    {
      name: "--filter 点了别的包 ⇒ filter-package",
      input: make({ tauriSource: tauriWith({ beforeDevCommand: "pnpm --filter @draftlink/not-ui run dev" }) }),
      expect: ["filter-package"],
    },
    {
      name: "命令为空字符串 ⇒ filter-package + run-script（空匹配算失败）",
      input: make({ tauriSource: tauriWith({ beforeDevCommand: "" }) }),
      expect: ["filter-package", "run-script"],
    },
    {
      name: "命令行里没有 --filter / run ⇒ filter-package + run-script",
      input: make({ tauriSource: tauriWith({ beforeDevCommand: "pnpm dev" }) }),
      expect: ["filter-package", "run-script"],
    },
    {
      name: "devUrl 端口与 vite 显式端口不一致 ⇒ dev-url-port",
      input: make({
        tauriSource: tauriWith({ devUrl: "http://localhost:6000" }),
        vite: { path: "packages/ui/vite.config.ts", source: "export default defineConfig({ server: { port: 5173 } });" },
      }),
      expect: ["dev-url-port"],
    },
    {
      name: "devUrl 端口与 vite 显式端口一致 ⇒ 零问题",
      input: make({
        tauriSource: tauriWith({ devUrl: "http://localhost:4000" }),
        vite: { path: "packages/ui/vite.config.ts", source: "export default defineConfig({ server: { port: 4000 } });" },
      }),
      expect: [],
      expectNotes: [],
    },
    {
      name: "vite 的端口不是字面量 ⇒ dev-url-port（读不出来不许猜）",
      input: make({
        vite: {
          path: "packages/ui/vite.config.ts",
          source: "export default defineConfig({ server: { port: Number(process.env.PORT) } });",
        },
      }),
      expect: ["dev-url-port"],
    },
    {
      name: "devUrl 没有端口 ⇒ dev-url-port",
      input: make({ tauriSource: tauriWith({ devUrl: "http://localhost" }) }),
      expect: ["dev-url-port"],
    },
    {
      name: "frontendDist 目录不存在 + 默认档 ⇒ 只 WARN，不算失败（并明说这一步没验）",
      input: make({ frontendDist: { exists: false } }),
      expect: [],
      expectWarnings: ["frontend-dist"],
    },
    {
      name: "frontendDist 目录不存在 + --require-dist ⇒ frontend-dist 失败",
      input: make({ frontendDist: { exists: false }, requireDist: true }),
      expect: ["frontend-dist"],
      expectWarnings: [],
    },
    {
      name: "frontendDist 存在 + --require-dist ⇒ 零问题（严格档不误伤）",
      input: make({ requireDist: true }),
      expect: [],
      expectWarnings: [],
    },
    {
      name: "frontendDist 里缺 index.html ⇒ frontend-dist",
      input: make({ frontendDist: { ...okDist, indexHtml: false } }),
      expect: ["frontend-dist"],
    },
    {
      name: "frontendDist 里缺 assets/ ⇒ frontend-dist",
      input: make({ frontendDist: { ...okDist, assetsExists: false, assetsCount: 0 } }),
      expect: ["frontend-dist"],
    },
    {
      name: "Cargo.toml 没有打开 custom-protocol 的特性 ⇒ cargo-custom-protocol",
      input: make({ cargoSource: '[features]\nstandalone = ["wry"]\n' }),
      expect: ["cargo-custom-protocol"],
    },
    {
      name: "tauri 依赖行直接打开 custom-protocol ⇒ 也算成立",
      input: make({ cargoSource: 'tauri = { version = "2", features = ["wry", "custom-protocol"] }\n' }),
      expect: [],
    },
    {
      name: "tauri.conf.json 坏 JSON ⇒ parse-tauri-conf",
      input: make({ tauriSource: "{ 这不是 JSON" }),
      expect: ["parse-tauri-conf"],
    },
  ];

  for (const fixture of fixtures) {
    let result;
    try {
      result = checkBuildConfig(fixture.input);
    } catch (error) {
      failures.push(`夹具「${fixture.name}」抛异常：${error.message}`);
      continue;
    }
    const observed = result.problems.map((problem) => problem.id);
    if (JSON.stringify(observed) !== JSON.stringify(fixture.expect)) {
      failures.push(
        `夹具「${fixture.name}」期望问题 ${JSON.stringify(fixture.expect)}，实际 ${JSON.stringify(observed)}（问题：${result.problems.map((p) => p.text).join(" | ")}）`,
      );
    }
    const observedWarnings = result.warnings.map((warning) => warning.id);
    if (JSON.stringify(observedWarnings) !== JSON.stringify(fixture.expectWarnings ?? [])) {
      failures.push(
        `夹具「${fixture.name}」期望警告 ${JSON.stringify(fixture.expectWarnings ?? [])}，实际 ${JSON.stringify(observedWarnings)}（警告：${result.warnings.map((w) => w.text).join(" | ")}）`,
      );
    }
    for (const needle of fixture.expectNotes ?? []) {
      if (!result.notes.some((note) => note.includes(needle))) {
        failures.push(`夹具「${fixture.name}」期望注记里含「${needle}」，实际注记：${JSON.stringify(result.notes)}`);
      }
    }
  }
  return { failures, total: fixtures.length };
}

// ---------------------------------------------------------------------------
// 真实输入
// ---------------------------------------------------------------------------

function readText(relPath) {
  try {
    return readFileSync(resolve(repoRoot, relPath), "utf8");
  } catch (error) {
    return { error: `${relPath} 读不到：${error.message}` };
  }
}

/** 目录摘要：顶层项数 / index.html / assets 项数 / 文件总数（递归）。 */
function summarizeDir(absPath) {
  if (!existsSync(absPath)) return null;
  let stat = null;
  try {
    stat = statSync(absPath);
  } catch {
    return null;
  }
  if (!stat.isDirectory()) return null;
  const topLevel = readdirSync(absPath, { withFileTypes: true });
  let fileCount = 0;
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (entry.isDirectory()) walk(join(dir, entry.name));
      else if (entry.isFile()) fileCount += 1;
    }
  };
  walk(absPath);
  const assetsDir = join(absPath, "assets");
  const assetsExists = existsSync(assetsDir) && statSync(assetsDir).isDirectory();
  return {
    exists: true,
    topLevelCount: topLevel.length,
    indexHtml: existsSync(join(absPath, "index.html")),
    assetsExists,
    assetsCount: assetsExists ? readdirSync(assetsDir).length : 0,
    fileCount,
  };
}

function findViteConfig() {
  for (const candidate of VITE_CONFIG_CANDIDATES) {
    if (existsSync(resolve(repoRoot, candidate))) return candidate;
  }
  return null;
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

console.log("构建口径一致性（tauri.conf ↔ packages/ui 清单 ↔ vite 端口 ↔ 外壳产物；第 85 轮）");

// 两档口径（第 85 轮 Lead 定）：默认档只警告"产物未构建"，`--require-dist` 才判失败。
// 接线：docs-links 跑默认档；build-three-targets 在 `pnpm -r --if-present build` 之后跑严格档。
const requireDist = process.argv.includes("--require-dist");
console.log(
  requireDist
    ? "  档位：**严格档**（--require-dist）：frontendDist 目录不存在 ⇒ FAIL"
    : "  档位：默认档：frontendDist 目录不存在 ⇒ 只打 WARN（明说这一步没验），不判失败",
);

const tauriConfPath = resolve(repoRoot, TAURI_CONF_PATH);
const tauriRead = readText(TAURI_CONF_PATH);
const uiRead = readText(UI_PACKAGE_PATH);
const cargoRead = readText(CARGO_PATH);
const viteRel = findViteConfig();
const viteRead = viteRel === null ? null : readText(viteRel);

const ioProblems = [];
for (const [path, value] of [
  [TAURI_CONF_PATH, tauriRead],
  [UI_PACKAGE_PATH, uiRead],
]) {
  if (typeof value !== "string") ioProblems.push({ id: "io", text: value.error });
}
if (cargoRead !== null && typeof cargoRead !== "string") {
  console.log(`  ⚠️ ${cargoRead.error}（这一条会判失败：读不到就不许"看起来通过"）`);
}

// `frontendDist` 相对 tauri.conf.json 所在目录解析；配置坏了就没法解析路径。
let frontendDistPath = "（无法解析：tauri.conf.json 读不到或坏 JSON）";
let frontendDist = null;
if (typeof tauriRead === "string") {
  try {
    const frontendDistValue = JSON.parse(tauriRead)?.build?.frontendDist;
    if (typeof frontendDistValue === "string" && frontendDistValue.trim() !== "") {
      frontendDistPath = resolve(dirname(tauriConfPath), frontendDistValue);
      frontendDist = summarizeDir(frontendDistPath) ?? { exists: false };
    }
  } catch {
    // 坏 JSON 由判据本体报 `parse-tauri-conf`，这里不重复报错。
  }
}

console.log(`  tauri.conf.json：${TAURI_CONF_PATH}`);
console.log(`  UI 清单：${UI_PACKAGE_PATH}`);
console.log(`  vite 配置：${viteRel ?? "（没找到）"}`);
console.log(`  外壳清单：${CARGO_PATH}`);

const self = runSelfChecks();
console.log(`  自检：${self.total - self.failures.length}/${self.total} 通过`);

const result = checkBuildConfig({
  tauriConfPath: TAURI_CONF_PATH,
  uiPackagePath: UI_PACKAGE_PATH,
  cargoPath: CARGO_PATH,
  tauriSource: typeof tauriRead === "string" ? tauriRead : "",
  uiPackageSource: typeof uiRead === "string" ? uiRead : "",
  cargoSource: typeof cargoRead === "string" ? cargoRead : null,
  vite: viteRel !== null && typeof viteRead === "string" ? { path: viteRel, source: viteRead } : null,
  frontendDistPath,
  frontendDist,
  requireDist,
});

console.log("-".repeat(78));
for (const note of result.notes) console.log(`  ${note}`);

const problems = [
  ...self.failures.map((text) => ({ id: "self-check", text })),
  ...ioProblems,
  ...result.problems,
];

for (const item of result.oks) console.log(`OK   [${item.id}] ${item.text}`);
for (const item of result.warnings) console.log(`WARN [${item.id}] ${item.text}`);
for (const item of problems) console.log(`FAIL [${item.id}] ${item.text}`);

if (problems.length === 0) {
  // 摘要必须与事实一致：默认档在"产物不在"时**没有验** frontendDist，就不能写成"有产物"。
  const distText =
    result.warnings.length === 0 ? "frontendDist 有产物" : "frontendDist **未验**（WARN：产物未构建）";
  const warnText =
    result.warnings.length === 0
      ? ""
      : `；WARN ${result.warnings.length} 条：[d] 未验产物（严格档 --require-dist 在 build-three-targets 跑）`;
  console.log(
    `\nPASS 构建口径一致：命令点名的包与脚本存在、devUrl 端口与 vite 一致、${distText}、外壳有 custom-protocol 特性（OK ${result.oks.length} 条${warnText}）`,
  );
  process.exit(0);
}
console.log(`\n汇总：OK ${result.oks.length} · WARN ${result.warnings.length} · FAIL ${problems.length}`);
process.exit(1);
