#!/usr/bin/env node
// =============================================================================
// 前端 ↔ 外壳命令契约（G-88 的机械化）
//
// 为什么需要它：`packages/ui` 调外壳命令时，命令名与参数键在前端是**字符串**
// （`packages/ui/src/shell/shellContract.ts`），在外壳是**函数名与形参名**
// （`apps/desktop/src-tauri/src/ipc.rs`），两份清单之间**没有任何编译期联系**。
// 失配的两种表现都只发生在运行时，而且都读起来像"前端写错了"：
//   · 命令没注册 / 名字写歪 ⇒ `Command effect_intents_v2 not found`；
//   · 键写歪（发 `at_us` 而不是 `atUs`）⇒
//     ``invalid args `intentId` for command `build_set_effect_intent_op`:
//       command build_set_effect_intent_op missing required key intentId``
// 这一类缺陷**已经真实发生过一次**：B-75 的独立审计当场量出"声明 25 条命令、
// 注册 23 条"，差集恰好是前端会调的两条（`build_insert_op` / `build_move_op`）——
// 而 `#[tauri::command]` 加在**未注册**的函数上照样编译通过、照样过 clippy。
//
// 因此本脚本把"两端说的是同一件事"变成一条判据，读两个文件、逐条比对：
//   ① 命令名在不在 `draftlink_ipc_handler!` 的 `generate_handler![...]` 清单里
//      （**只声明不够**：没进清单的命令前端永远调不到）；
//   ② 命令有没有 `#[tauri::command]` 声明；
//   ③ 前端 `args` 的键集 == 外壳**非 `state` 形参**换算出的 lowerCamelCase 键集
//      （两个方向都报：前端发了外壳没有的键 / 外壳声明了前端从不发的形参）；
//   ④ 解析基数下限（≥ 3 条命令、≥ 7 个参数键）—— 一个"什么都没解析到"的解析器
//      **绝不能看起来像通过**（G-31 的教训：第一版 check-doc-links 只扫 markdown
//      链接，在 32 个文件里报告"零悬空引用"，而悬空引用一条都没少，只是全躲在
//      反引号里 —— 查了个寂寞）。
//
// 用法：
//   node scripts/check-ui-shell-contract.mjs
//
// 边界（刻意写清楚，避免它变成"看起来在查、其实没查"）：
//   · 纯文本解析 + 纯 Node：**不 import 那个 TS 文件、不引任何依赖、不碰网络**。
//     一旦依赖 TS 工具链或 node_modules，这条门禁就会在缺环境时变成静默的假通过。
//   · 只判"命令名与参数键"，**不判返回值的字段名** —— 那一半由真实派发判据守着
//     （`apps/desktop/src-tauri/tests/ipc_invoke_contract.rs`）。
//   · 键的换算以形参名是 lower_snake_case 为**前提**：Tauri v2 的默认约定是
//     `at_us` ⇒ 前端键 `atUs`，而 `atUs` 在 Rust 里写出来也是 `atUs`
//     （两者在 Tauri 里都会变成同一个键）⇒ 形参名形状一旦不统一，
//     "前端键 = 形参名的 camelCase" 就不再唯一，本判据**判失败**而不是假装能证明。
//     顺带：rustc 的 `non_snake_case` 也会在 `-D warnings` 下把这种形参判红。
// =============================================================================

import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

/// 两端的**真相源**（路径只写一处：报错行里的文件名也用它）。
const TS_PATH = "packages/ui/src/shell/shellContract.ts";
const RUST_PATH = "apps/desktop/src-tauri/src/ipc.rs";
const SELF_PATH = "scripts/check-ui-shell-contract.mjs";

/// 解析基数下限（G-31 的教训：解析器"什么都没解析到"必须红）。
const MIN_COMMANDS = 3;
const MIN_KEYS = 7;

/// 外壳形参名必须是 lower_snake_case（理由见头部「边界」的最后一条）。
const SNAKE_CASE = /^[a-z][a-z0-9_]*$/;

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

/** 读一份源码；缺文件是**基建故障**，必须红而不是"没有东西要比"。 */
function readSource(relPath) {
  const path = resolve(repoRoot, relPath);
  if (!existsSync(path)) {
    return {
      ok: false,
      error: `${relPath} 不存在 —— 契约的一端没了，判据无从谈起（路径或被搬走、或改名了）`,
    };
  }
  return { ok: true, text: readFileSync(path, "utf8") };
}

/** 每一行的起始绝对偏移（行号 = 下标 + 1）。 */
function lineOffsets(source) {
  const offsets = [0];
  for (let index = 0; index < source.length; index += 1) {
    if (source[index] === "\n") offsets.push(index + 1);
  }
  return offsets;
}

/** 绝对偏移 → 行号（1 基）。行数很小，线性扫描比二分更不容易写错。 */
function lineAt(offsets, index) {
  let line = 1;
  for (let position = 1; position < offsets.length; position += 1) {
    if (offsets[position] > index) break;
    line = position + 1;
  }
  return line;
}

/**
 * Rust 形参名 → 前端键（Tauri v2 `#[tauri::command]` 的默认 `ArgumentCase::Camel`）。
 *
 * `intent_id` ⇒ `intentId`、`at_us` ⇒ `atUs`、`duration_us` ⇒ `durationUs`。
 * 第一段**小写化**是刻意的：这让"形参名不是 snake_case"（例如 `atUs`）换算成
 * `atus`，于是与前端发的 `atUs` 对不上 —— 见头部「边界」最后一条。
 */
function paramToKey(name) {
  const segments = name.split("_").filter((segment) => segment.length > 0);
  if (segments.length === 0) return name;
  return segments
    .map((segment, index) =>
      index === 0
        ? segment.toLowerCase()
        : segment.charAt(0).toUpperCase() + segment.slice(1).toLowerCase(),
    )
    .join("");
}

/** 从左括号找到配对的右括号（签名里可能有泛型 `Option<String>`、生命周期 `'_`）。 */
function matchParen(source, openIndex) {
  let depth = 0;
  for (let index = openIndex; index < source.length; index += 1) {
    if (source[index] === "(") {
      depth += 1;
    } else if (source[index] === ")") {
      depth -= 1;
      if (depth === 0) return index;
    }
  }
  return -1;
}

/**
 * 把 `名字: 类型, 名字: 类型` 切成形参（**按顺序**）。
 *
 * 两个刻意的细节：
 * - 只在**顶层**逗号上切：`plan_migration(state: State<'_, SharedShell>, freeze_id: u64)`
 *   里那个逗号在 `<>` 里 —— 按字符切会把一个形参切成两半，而症状是"凭空多出一个键"；
 * - 片段不是"名字: 类型"形状时报**解析故障**而不是跳过：静默跳过等于漏掉一个键，
 *   而漏掉的键会让"两边一致"这句话变成假的。
 */
function parseParams(text, base, offsets, issues, commandName) {
  const params = [];
  let depth = 0;
  let start = 0;
  for (let index = 0; index <= text.length; index += 1) {
    // 末尾补一个逗号，让最后一段也走同一条收尾路径。
    const ch = index < text.length ? text[index] : ",";
    if (ch === "<" || ch === "(" || ch === "[") {
      depth += 1;
      continue;
    }
    if (ch === ">" || ch === ")" || ch === "]") {
      depth -= 1;
      continue;
    }
    if (ch !== "," || depth !== 0) continue;
    const raw = text.slice(start, index);
    const absolute = base + start;
    start = index + 1;
    if (raw.trim() === "") continue; // 无参命令 / 尾随逗号
    const match = /^\s*(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:/.exec(raw);
    if (match === null) {
      issues.push({
        file: RUST_PATH,
        line: lineAt(offsets, absolute),
        text: `\`${commandName}\` 的形参片段 \`${raw.trim()}\` 不是"名字: 类型"的形状 —— 解析器可能坏了（静默跳过它等于漏掉一个键）`,
      });
      continue;
    }
    params.push({
      name: match[1],
      line: lineAt(offsets, absolute + match.index + match[0].indexOf(match[1])),
    });
  }
  return params;
}

// ---------------------------------------------------------------------------
// 解析器①：前端契约表（纯正则/行扫描，**不 import、不用 TS 工具链**）
// ---------------------------------------------------------------------------

/**
 * 解析 `export const SHELL_COMMANDS = { … } as const;`。
 *
 * 形状是固定的（每个角色一个 `{ command: '…', args: [...] }`，体内没有嵌套花括号），
 * 所以一条正则就够 —— 刻意不上 TypeScript 解析器：这条门禁必须在**没有 node_modules**
 * 的机器上也能跑（G-10 / G-32 的教训："CI 里有这条"与"这条真的能跑"是两件事）。
 */
function parseShellCommands(source) {
  const offsets = lineOffsets(source);
  const entries = [];
  const issues = [];

  const start = /export const SHELL_COMMANDS\s*=\s*\{/.exec(source);
  if (start === null) {
    issues.push({
      file: TS_PATH,
      line: 1,
      text: '没找到 `export const SHELL_COMMANDS = {` —— 契约表改名/搬走了。判据读不到它就必须红，不能当成"没有命令要查"',
    });
    return { entries, issues };
  }
  const blockStart = start.index + start[0].length;
  const blockEnd = source.indexOf("} as const", blockStart);
  if (blockEnd < 0) {
    issues.push({
      file: TS_PATH,
      line: lineAt(offsets, start.index),
      text: '`SHELL_COMMANDS` 没有以 `} as const` 收尾 —— 表的结构变了，解析器读不完整（宁可红，也不要"读了一半就通过"）',
    });
    return { entries, issues };
  }

  const block = source.slice(blockStart, blockEnd);
  const entryPattern = /([A-Za-z_$][\w$]*)\s*:\s*\{([^{}]*)\}/g;
  let entryMatch;
  while ((entryMatch = entryPattern.exec(block)) !== null) {
    const role = entryMatch[1];
    const bodyStart = blockStart + entryMatch.index + entryMatch[0].indexOf("{") + 1;
    const body = entryMatch[2];
    const roleLine = lineAt(offsets, blockStart + entryMatch.index);
    const commandMatch = /command\s*:\s*(['"])([^'"]*)\1/.exec(body);
    const argsMatch = /args\s*:\s*\[([\s\S]*?)\]/.exec(body);
    if (commandMatch === null || argsMatch === null) {
      issues.push({
        file: TS_PATH,
        line: roleLine,
        text: `角色 \`${role}\` 的条目没解析出 \`command\` 与 \`args\` —— 解析器可能坏了（命令不能被静默跳过）`,
      });
      continue;
    }
    const argsContentStart = bodyStart + argsMatch.index + argsMatch[0].indexOf("[") + 1;
    const args = [];
    const keyPattern = /(['"])([^'"]+)\1/g;
    let keyMatch;
    while ((keyMatch = keyPattern.exec(argsMatch[1])) !== null) {
      args.push({
        key: keyMatch[2],
        line: lineAt(offsets, argsContentStart + keyMatch.index),
      });
    }
    entries.push({
      role,
      command: commandMatch[2],
      commandLine: lineAt(offsets, bodyStart + commandMatch.index),
      args,
      argsLine: lineAt(offsets, argsContentStart),
    });
  }

  if (entries.length === 0) {
    issues.push({
      file: TS_PATH,
      line: 1,
      text: "`SHELL_COMMANDS` 里一条命令都没解析到 —— 解析器可能坏了（G-31 的教训：空解析结果绝不能看起来像通过）",
    });
  }
  return { entries, issues };
}

// ---------------------------------------------------------------------------
// 解析器②：外壳（与 ipc.rs 测试模块里的 declared_commands / registered_commands
//          同一风格：读源码文本，而不是"导出两份清单再比"）
// ---------------------------------------------------------------------------

function parseRustCommands(source) {
  const offsets = lineOffsets(source);
  const lines = source.split("\n");
  const issues = [];
  const registered = [];
  const declared = [];

  // (a) 宏的 `generate_handler![...]` 注册清单。
  let insideHandler = false;
  let handlerLine = 1;
  for (let index = 0; index < lines.length; index += 1) {
    const trimmed = lines[index].trim();
    if (!insideHandler) {
      if (trimmed.includes("tauri::generate_handler![")) {
        insideHandler = true;
        handlerLine = index + 1;
      }
      continue;
    }
    if (trimmed.startsWith("]")) break;
    const match = /^\$crate::ipc::([A-Za-z_][A-Za-z0-9_]*)\s*,?$/.exec(trimmed);
    if (match !== null) registered.push({ name: match[1], line: index + 1 });
  }
  if (registered.length === 0) {
    issues.push({
      file: RUST_PATH,
      line: 1,
      text: '`generate_handler![...]` 里一条命令都没解析到 —— 解析器可能坏了（空清单会让每条命令都"看起来像没注册"）',
    });
  }

  // (b) `#[tauri::command]` 声明的函数名与形参名（按顺序）。
  for (let index = 0; index < lines.length; index += 1) {
    const trimmed = lines[index].trim();
    if (!/^#\[tauri::command(\s*\(.*\))?\]$/.test(trimmed)) continue;
    if (trimmed.includes("rename_all")) {
      issues.push({
        file: RUST_PATH,
        line: index + 1,
        text: `\`${trimmed}\` 带 rename_all：键的换算规则被改写了，本判据按 Tauri 默认的 camelCase 算 —— 不能假装还成立（要支持它必须同时改这里的换算与三个自检）`,
      });
    }
    // 属性与 `pub fn` 之间允许有别的属性/注释 ⇒ 往后找有限行数（同 ipc.rs 测试模块）。
    let signatureLine = -1;
    for (let probe = index + 1; probe <= index + 6 && probe < lines.length; probe += 1) {
      if (/^\s*pub fn\s+[A-Za-z_][A-Za-z0-9_]*\s*\(/.test(lines[probe])) {
        signatureLine = probe;
        break;
      }
    }
    if (signatureLine < 0) {
      issues.push({
        file: RUST_PATH,
        line: index + 1,
        text: '`#[tauri::command]` 之后 6 行内没有 `pub fn` —— 解析器可能坏了（它会把"声明了"读成"没声明"）',
      });
      continue;
    }
    const signature = /^\s*pub fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(/.exec(lines[signatureLine]);
    const name = signature[1];
    const openParen = offsets[signatureLine] + signature[0].length - 1;
    const closeParen = matchParen(source, openParen);
    if (closeParen < 0) {
      issues.push({
        file: RUST_PATH,
        line: signatureLine + 1,
        text: `\`${name}\` 的签名括号没有闭合 —— 解析器可能坏了`,
      });
      continue;
    }
    const params = parseParams(
      source.slice(openParen + 1, closeParen),
      openParen + 1,
      offsets,
      issues,
      name,
    );
    declared.push({ name, line: signatureLine + 1, params });
  }
  if (declared.length === 0) {
    issues.push({
      file: RUST_PATH,
      line: 1,
      text: "一条 `#[tauri::command]` 声明都没解析到 —— 解析器可能坏了",
    });
  }

  return { registered, declared, issues, handlerLine };
}

// ---------------------------------------------------------------------------
// 判据：两份清单逐条比对（纯函数，便于自检直接喂构造出来的源码）
// ---------------------------------------------------------------------------

/**
 * 前端键必须是 camelCase（**独立于外壳侧的换算**的一条判据）。
 *
 * 为什么不能省：如果两端一起写成 snake_case（前端 `at_us` + 外壳形参 `at_us`），
 * 集合比对是**自洽的**（换算出的键也是 `at_us` 那一支照样对得上），但 Tauri 只认
 * `atUs` ⇒ 运行时必错。这一条专门拦这种"自洽却必错"的形态，也是 G-88 的核心风险。
 */
function checkCamelCaseKeys(entries) {
  const problems = [];
  const snakeCase = [];
  let total = 0;
  for (const entry of entries) {
    for (const arg of entry.args) {
      total += 1;
      if (!arg.key.includes("_")) continue;
      snakeCase.push(arg.key);
      problems.push({
        kind: "ui-snake-case",
        file: TS_PATH,
        line: arg.line,
        command: entry.command,
        key: arg.key,
        text:
          `前端键 \`${arg.key}\` 是 snake_case：Tauri v2 只认 camelCase` +
          `（Rust 形参 \`x_y\` ⇒ 前端键 \`xY\`），发 \`${arg.key}\` 会被拒` +
          `（missing required key ${paramToKey(arg.key)}）`,
      });
    }
  }
  return { problems, snakeCase, total };
}

/** 解析基数下限：解析器"什么都没解析到"必须红（G-31 的教训）。 */
function checkCardinality(entries, rust) {
  const problems = [];
  const keyCount = entries.reduce((sum, entry) => sum + entry.args.length, 0);
  if (entries.length < MIN_COMMANDS) {
    problems.push({
      kind: "parse-cardinality",
      file: TS_PATH,
      line: 1,
      text: `只解析到 ${entries.length} 条前端命令（下限 ${MIN_COMMANDS}）—— 解析器可能坏了；一个空的解析结果绝不能看起来像通过`,
    });
  }
  if (keyCount < MIN_KEYS) {
    problems.push({
      kind: "parse-cardinality",
      file: TS_PATH,
      line: 1,
      text: `只解析到 ${keyCount} 个参数键（下限 ${MIN_KEYS}）—— 解析器可能坏了；一个空的解析结果绝不能看起来像通过`,
    });
  }
  if (rust.registered.length < MIN_COMMANDS) {
    problems.push({
      kind: "parse-cardinality",
      file: RUST_PATH,
      line: 1,
      text: `只解析到 ${rust.registered.length} 条注册命令（下限 ${MIN_COMMANDS}）—— 解析器可能坏了`,
    });
  }
  if (rust.declared.length < MIN_COMMANDS) {
    problems.push({
      kind: "parse-cardinality",
      file: RUST_PATH,
      line: 1,
      text: `只解析到 ${rust.declared.length} 条命令声明（下限 ${MIN_COMMANDS}）—— 解析器可能坏了`,
    });
  }
  return { problems, keyCount };
}

/** 比对本体：每条前端命令 × 三条判断（注册 / 声明 / 键集两个方向）。 */
function compareContract(entries, rust) {
  const problems = [];
  const registeredNames = new Set(rust.registered.map((item) => item.name));
  const declaredByName = new Map(rust.declared.map((item) => [item.name, item]));

  for (const entry of entries) {
    const roleNote = `（角色 \`${entry.role}\`）`;

    // 判断 ①：注册清单里必须有它 —— **只声明不够**。
    if (!registeredNames.has(entry.command)) {
      problems.push({
        kind: "unregistered",
        // 报在 ipc.rs 的注册清单那一行：**改这里才修得好**（前端那一行只是"它被谁需要"）。
        file: RUST_PATH,
        line: rust.handlerLine,
        command: entry.command,
        text:
          `命令 \`${entry.command}\`${roleNote} 不在 ipc.rs 的 \`generate_handler![...]\` 注册清单里` +
          `（前端在 ${TS_PATH}:${entry.commandLine} 声明了它；**声明了不等于注册了**）` +
          `⇒ 前端只会拿到 "Command ${entry.command} not found"，` +
          `而那读起来像前端写错了。B-75：声明 25 条、注册 23 条，差集恰好是前端会调的两条`,
      });
    }

    // 判断 ②：必须有 `#[tauri::command]` 声明。
    const declared = declaredByName.get(entry.command);
    if (declared === undefined) {
      problems.push({
        kind: "undeclared",
        file: TS_PATH,
        line: entry.commandLine,
        command: entry.command,
        text: `命令 \`${entry.command}\`${roleNote} 在 ipc.rs 里没有 \`#[tauri::command]\` 声明 ⇒ 两端已经各说各话`,
      });
      continue;
    }

    // 判断 ③：键集两个方向（`state` 是注入的共享状态，前端**不该**发它）。
    const params = declared.params.filter((param) => param.name !== "state");
    const expected = params.map((param) => ({ param, key: paramToKey(param.name) }));
    const uiKeys = entry.args.map((arg) => arg.key);
    const argLine = (key) => {
      const found = entry.args.find((arg) => arg.key === key);
      return found === undefined ? entry.argsLine : found.line;
    };
    const consumed = new Set();

    for (const item of expected) {
      if (uiKeys.includes(item.key)) continue;
      // 只差大小写形状的那一对，单独归因：错的到底是外壳还是前端，不能一句话带过。
      const near = uiKeys.find(
        (key) => !consumed.has(key) && key.toLowerCase() === item.key.toLowerCase(),
      );
      if (near !== undefined) consumed.add(near);

      if (near !== undefined && !SNAKE_CASE.test(item.param.name)) {
        problems.push({
          kind: "key-shape-shell",
          file: RUST_PATH,
          line: item.param.line,
          command: entry.command,
          param: item.param.name,
          key: near,
          text:
            `外壳形参 \`${item.param.name}\` 不是 lower_snake_case：按 Tauri 的换算它是前端键` +
            ` \`${item.key}\`，而前端发的是 \`${near}\`。形参名形状一旦不统一，` +
            `"前端键 = 形参名的 camelCase" 这一步就不再唯一（\`at_us\` 与 \`atUs\` 在 Tauri 里` +
            `都会变成 \`atUs\`），判据无法证明前端发的是哪一个；rustc 的 non_snake_case 也会在` +
            ` \`-D warnings\` 下红`,
        });
      } else if (near !== undefined) {
        problems.push({
          kind: "key-shape-ui",
          file: TS_PATH,
          line: argLine(near),
          command: entry.command,
          param: item.param.name,
          key: near,
          text:
            `前端键 \`${near}\` 与外壳形参 \`${item.param.name}\` 换算出的 \`${item.key}\` 只差大小写：` +
            `Tauri v2 只认 lowerCamelCase ⇒ 会得到 "invalid args \`${item.key}\` for command` +
            ` \`${entry.command}\`: command ${entry.command} missing required key ${item.key}"`,
        });
      } else {
        problems.push({
          kind: "key-never-sent",
          file: RUST_PATH,
          line: item.param.line,
          command: entry.command,
          param: item.param.name,
          key: item.key,
          text:
            `外壳声明的形参 \`${item.param.name}\`（前端键应为 \`${item.key}\`）前端从未发送` +
            ` ⇒ 外壳会拒掉这次调用（missing required key ${item.key}）`,
        });
      }
    }

    for (const key of uiKeys) {
      if (consumed.has(key)) continue;
      if (expected.some((item) => item.key === key)) continue;
      const declaredNames = params.map((param) => param.name).join(", ") || "（无非 state 形参）";
      problems.push({
        kind: "key-not-declared",
        file: TS_PATH,
        line: argLine(key),
        command: entry.command,
        key,
        text:
          `前端键 \`${key}\` 在外壳的 \`${entry.command}\` 里没有对应形参` +
          `（外壳声明的是：${declaredNames}）⇒ 这个键不会被消费`,
      });
    }
  }

  return problems;
}

// ---------------------------------------------------------------------------
// 夹具自检（**每次调用都跑**；失败即 FAIL，绝不降级成 WARN）
// ---------------------------------------------------------------------------

/** 问题类别的中文名（自检输出用：让"观察到了什么"是一句人话，而不是一个内部字符串）。 */
const KIND_LABEL = {
  unregistered: "未注册（只在 ipc.rs 里声明、没进 generate_handler![...]）",
  undeclared: "没有 #[tauri::command] 声明",
  "key-shape-shell": "外壳形参不是 lower_snake_case",
  "key-shape-ui": "前端键的大小写不符",
  "key-never-sent": "外壳形参前端从未发送",
  "key-not-declared": "前端键外壳没有对应形参",
  "ui-snake-case": "前端键是 snake_case",
  "parse-cardinality": "解析基数不足",
};

/** 一条问题是否命中夹具的期望（kind 必中；命令/键/形参按需校验）。 */
function matchesExpectation(problem, expect) {
  if (!expect.kinds.includes(problem.kind)) return false;
  if (expect.command !== undefined && problem.command !== expect.command) return false;
  if (expect.key !== undefined && problem.key !== expect.key) return false;
  if (expect.param !== undefined && problem.param !== expect.param) return false;
  return true;
}

/**
 * 为什么必须有：一个"永远通过"的检查比没有检查更糟 —— 它会让"两端已经对齐了"
 * 变成错觉（B-75 的教训；`ipc.rs` 的测试模块里有一条同样形状的自检）。
 *
 * 三个夹具各改一处**真实源码文本**，然后要求比对必须报出对应的那一类问题：
 *   A 前端命令名改成外壳没有的 ⇒ 必须报「未注册」；
 *   B 前端键的大小写改歪 ⇒ 必须报「前端键的大小写不符」；
 *   C 外壳形参改成 camelCase ⇒ 必须报出与这个形参有关的键失配。
 *
 * 两个刻意的设计：
 * - 夹具优先用**具名锚点**（`'effect_intents'` / `'atUs'` / `    at_us: i64,`），
 *   锚点不在时退一步按解析结果构造同类变异 —— 这样"真实源码已经坏了"不会让自检
 *   看起来像是**检查器**坏了（那会让真正的缺陷淹没在噪声里），而"改不到任何东西"
 *   仍然是自检失败（一个改不动的夹具等于没有夹具）。
 * - 夹具 C 只要求"报出与那个形参有关的失配"，不锁死归因：前端那一份如果同时坏了
 *   （例如键写成了 snake_case），同一个形参改名的表现会是"外壳形参前端从未发送" ——
 *   两种都是"看得见外壳侧的改名"，而自检要证明的正是这一点。
 */
function runSelfChecks(tsSource, rustSource) {
  const fixtures = [
    {
      label: "A",
      what: "前端把一条命令名改成外壳没有的名字（真实源码里是 effect_intents ⇒ effect_intents_v2）",
      mutate: (ts, rust) => {
        const anchor = "'effect_intents'";
        if (ts.includes(anchor)) {
          return {
            ts: ts.replace(anchor, "'effect_intents_v2'"),
            rust,
            expect: { kinds: ["unregistered"], command: "effect_intents_v2" },
          };
        }
        // 锚点不在（命令改名/表被改写）：拿第一条命令加一个外壳一定没有的后缀。
        const first = parseShellCommands(ts).entries[0];
        if (first === undefined) return { ts, rust };
        const renamed = `${first.command}_v2`;
        return {
          ts: ts.replace(`'${first.command}'`, `'${renamed}'`),
          rust,
          expect: { kinds: ["unregistered"], command: renamed },
        };
      },
    },
    {
      label: "B",
      what: "前端把一条参数键的大小写改歪（真实源码里是 atUs ⇒ atUS）",
      mutate: (ts, rust) => {
        const anchor = "'atUs'";
        if (ts.includes(anchor)) {
          return {
            ts: ts.replace(anchor, "'atUS'"),
            rust,
            expect: { kinds: ["key-shape-ui"], key: "atUS" },
          };
        }
        // 锚点不在：取第一条有多个键的命令里第一个 camelCase 键，改掉末字母的大小写。
        const entries = parseShellCommands(ts).entries;
        const entry = entries.find((item) => item.args.length >= 2) ?? entries[0];
        const arg = entry?.args.find(
          (item) => !item.key.includes("_") && /[a-z]$/.test(item.key),
        );
        if (arg === undefined) return { ts, rust };
        const miscased = `${arg.key.slice(0, -1)}${arg.key.slice(-1).toUpperCase()}`;
        return {
          ts: ts.replace(`'${arg.key}'`, `'${miscased}'`),
          rust,
          expect: { kinds: ["key-shape-ui"], key: miscased },
        };
      },
    },
    {
      label: "C",
      what: "外壳把一个形参名改成 camelCase（真实源码里是 at_us ⇒ atUs）",
      mutate: (ts, rust) => {
        const anchor = "    at_us: i64,";
        if (rust.includes(anchor)) {
          return {
            ts,
            rust: rust.replace(anchor, "    atUs: i64,"),
            expect: {
              kinds: ["key-shape-shell", "key-never-sent"],
              param: paramToKey("at_us"),
            },
          };
        }
        // 锚点不在：取第一条声明里第一个含 `_` 的非 state 形参，就地改成它的 camelCase。
        const parsed = parseRustCommands(rust);
        for (const command of parsed.declared) {
          const param = command.params.find(
            (item) => item.name !== "state" && item.name.includes("_"),
          );
          if (param === undefined) continue;
          const camel = paramToKey(param.name);
          if (camel === param.name) continue;
          const rustLines = rust.split("\n");
          rustLines[param.line - 1] = rustLines[param.line - 1].replace(
            `${param.name}:`,
            `${camel}:`,
          );
          return {
            ts,
            rust: rustLines.join("\n"),
            expect: { kinds: ["key-shape-shell", "key-never-sent"], param: camel },
          };
        }
        return { ts, rust };
      },
    },
  ];

  const lines = [];
  const failures = [];
  let passed = 0;

  for (const fixture of fixtures) {
    const mutated = fixture.mutate(tsSource, rustSource);
    if (mutated.ts === tsSource && mutated.rust === rustSource) {
      const wanted = KIND_LABEL[fixture.expect?.kinds[0]] ?? fixture.expect?.kinds[0] ?? "?";
      failures.push({
        file: SELF_PATH,
        command: `自检${fixture.label}`,
        text:
          `夹具没能改到任何源码文本（它的锚点既不在真实源码里、也构造不出同类变异）` +
          ` —— 这一条自检**没有执行**：检查器尚未被证明看得见「${wanted}」`,
      });
      lines.push(
        `自检 ${fixture.label}（${fixture.what}）：**夹具没改到东西** ⇒ 自检失败` +
          `（这一条没有被证明）`,
      );
      continue;
    }
    const problems = compareContract(
      parseShellCommands(mutated.ts).entries,
      parseRustCommands(mutated.rust),
    );
    const hits = problems.filter((problem) => matchesExpectation(problem, mutated.expect));
    if (hits.length > 0) {
      passed += 1;
      const first = hits[0];
      const detail = [`命令 ${first.command}`];
      if (first.key !== undefined) detail.push(`键 ${first.key}`);
      if (first.param !== undefined) detail.push(`形参 ${first.param}`);
      lines.push(
        `自检 ${fixture.label}（${fixture.what}）：观察到「${KIND_LABEL[first.kind] ?? first.kind}」` +
          `${hits.length} 条（${detail.join(" / ")}）✓`,
      );
    } else {
      const wanted = KIND_LABEL[mutated.expect.kinds[0]] ?? mutated.expect.kinds[0];
      failures.push({
        file: SELF_PATH,
        command: `自检${fixture.label}`,
        text:
          `一条都没报 —— 自检失败：检查器看不见「${wanted}」；一个"永远通过"的检查比没有检查更糟` +
          `（夹具=${fixture.what}）`,
      });
      lines.push(
        `自检 ${fixture.label}（${fixture.what}）：**一条都没报** ⇒ 自检失败` +
          `（检查器看不见「${wanted}」）`,
      );
    }
  }

  return { lines, failures, passed, total: fixtures.length };
}

// ---------------------------------------------------------------------------
// 主流程
// ---------------------------------------------------------------------------

const problems = [];
console.log("前端 ↔ 外壳命令契约（G-88）");

const tsRead = readSource(TS_PATH);
const rustRead = readSource(RUST_PATH);

let commandCount = 0;
let keyCount = 0;

if (!tsRead.ok || !rustRead.ok) {
  // 缺文件是基建故障：后面的解析全免（继续跑只会产生一串噪声）。
  for (const [relPath, read] of [
    [TS_PATH, tsRead],
    [RUST_PATH, rustRead],
  ]) {
    if (!read.ok) problems.push({ file: relPath, line: 1, text: read.error });
  }
  console.log(`  前端清单：读不到（${TS_PATH}）`);
  console.log(`  外壳注册：读不到（${RUST_PATH}）`);
} else {
  const typeScript = parseShellCommands(tsRead.text);
  const rust = parseRustCommands(rustRead.text);
  problems.push(...typeScript.issues, ...rust.issues);

  const camelCase = checkCamelCaseKeys(typeScript.entries);
  problems.push(...camelCase.problems);

  const cardinality = checkCardinality(typeScript.entries, rust);
  problems.push(...cardinality.problems);

  // 自检在**真比对之前**跑：先证明检查器看得见东西，再由它去判真源码。
  const selfChecks = runSelfChecks(tsRead.text, rustRead.text);
  problems.push(...selfChecks.failures);

  const comparisons = compareContract(typeScript.entries, rust);
  problems.push(...comparisons);

  commandCount = typeScript.entries.length;
  keyCount = cardinality.keyCount;

  console.log(`  前端清单：${commandCount} 条命令 / ${keyCount} 个参数键（${TS_PATH}）`);
  console.log(
    `  外壳注册：${rust.registered.length} 条命令（声明 ${rust.declared.length} 条）（${RUST_PATH}）`,
  );
  console.log(
    camelCase.snakeCase.length === 0
      ? `  camelCase：${camelCase.total}/${camelCase.total} 个参数键不含 \`_\`（Tauri v2 只认 lowerCamelCase）`
      : `  camelCase：✗ ${camelCase.snakeCase.length} 个参数键含 \`_\`（${camelCase.snakeCase.join(", ")}）` +
          ` —— Tauri v2 只认 lowerCamelCase`,
  );
  console.log(`  自检：${selfChecks.passed}/${selfChecks.total} 通过`);
  for (const line of selfChecks.lines) console.log(`  ${line}`);
}

console.log("-".repeat(78));

if (problems.length === 0) {
  console.log(
    `PASS 前端 ↔ 外壳命令契约：${commandCount} 条命令、${keyCount} 个参数键与 ipc.rs 的声明逐条一致`,
  );
  process.exitCode = 0;
} else {
  for (const problem of problems) {
    const where =
      problem.line === undefined
        ? `${problem.file}:${problem.command ?? "?"}`
        : `${problem.file}:${problem.line}`;
    console.log(`FAIL ${where}: ${problem.text}`);
  }
  console.log(`\n汇总：PASS 0 · FAIL ${problems.length}`);
  console.log(
    "处置：没注册 ⇒ 把它加进 ipc.rs 的 `generate_handler![...]`（声明了不等于能调）；" +
      "名字或键不一致 ⇒ 改**前端那一份**（或改外壳形参名并同步前端）——" +
      "不要两边各写一半，那正是这条判据要消灭的形态。",
  );
  process.exitCode = 1;
}
