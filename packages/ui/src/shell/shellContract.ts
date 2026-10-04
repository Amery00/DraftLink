/**
 * 前端 ↔ 外壳的**命令契约表**（G-88）。
 *
 * # 这一张表存在的唯一理由：让两端"说的是同一件事"成为判据
 *
 * 面板要通过 IPC 调三条壳里的命令。命令名与参数名在前端是**字符串**，
 * 在外壳是**函数名与形参名** —— 这两份清单之间没有任何编译期联系。
 * 而失配的表现（B-75 已经付过一次代价）是运行时一句
 * `command not found` 或 `invalid args … missing required key`，
 * 读起来像"前端写错了"，实际上只是两端各写了一遍。
 *
 * 因此这里把前端侧的那一份**收在一处**，并让
 * [`scripts/check-ui-shell-contract.mjs`](../../../../scripts/check-ui-shell-contract.mjs)
 * 拿它与 `apps/desktop/src-tauri/src/ipc.rs` 的**声明**逐条比对（名字 + 参数名）。
 *
 * # 参数名为什么是 camelCase
 *
 * Tauri v2 的默认约定是：Rust 形参 `at_us` 在 JS 里写成 `atUs`
 * （`#[tauri::command]` 不做 `rename_all` 时的默认行为）。因此本表的键
 * **必须是外壳形参名的 camelCase**，而不是原样的 `at_us` —— 这一条由上面那个脚本核对。
 */

/** 一条外壳命令：命令名 + 前端会传的参数键（**顺序也要对得上**，因为它是同一份清单）。 */
export interface ShellCommandSpec {
  readonly command: string;
  readonly args: readonly string[];
}

/**
 * 面板用到的全部外壳命令。
 *
 * 键（`list` / `annotate` / `remove`）是前端侧的**角色**，值是命令名与参数键。
 * 新增一条命令时**必须同时**改 `ipc.rs` 的注册表 —— 否则脚本会红
 * （这正是它存在的意义：让"忘了注册/忘了改名"变成一次门禁失败，而不是一次运行时惊讶）。
 */
export const SHELL_COMMANDS = {
  list: { command: 'effect_intents', args: [] },
  annotate: {
    command: 'build_set_effect_intent_op',
    args: ['intentId', 'kind', 'label', 'atUs', 'durationUs', 'trackId'],
  },
  remove: { command: 'build_remove_effect_intent_op', args: ['intentId'] },
  /**
   * 把外部锚另存一份到别处（G-79 的外壳入口，第 75 轮）。
   *
   * **只有一个参数**：目标目录。这不是省事 —— 目标目录**没有默认值**是刻意的
   * （默认放在工程旁边正好是零保护的那个位置），因此界面必须让用户给出它。
   */
  deliverAnchors: { command: 'deliver_anchor_copy', args: ['destDir'] },
} as const;

/** 标注一条意图时实际发出去的参数（微秒已在调用方换算好）。 */
export interface SetEffectIntentArgsInput {
  readonly intentId: string;
  readonly kind: string;
  readonly label: string;
  readonly atUs: number;
  readonly durationUs: number;
  readonly trackHint: string | null;
}

/**
 * 构造 `build_set_effect_intent_op` 的参数对象。
 *
 * 单独一个函数而不是写在 `invoke(...)` 的字面量里：判据要能**问出实际的键**
 * （`Object.keys(setEffectIntentArgs(...))`）并与上面的 `args` 比 ——
 * 否则表与实际发出的东西会各自漂移。
 */
export function setEffectIntentArgs(input: SetEffectIntentArgsInput): Record<string, unknown> {
  return {
    intentId: input.intentId,
    kind: input.kind,
    label: input.label,
    atUs: input.atUs,
    durationUs: input.durationUs,
    trackId: input.trackHint,
  };
}

/** 构造 `build_remove_effect_intent_op` 的参数对象。 */
export function removeEffectIntentArgs(intentId: string): Record<string, unknown> {
  return { intentId };
}

/**
 * 构造 `deliver_anchor_copy` 的参数对象（**唯一一处**：判据要能问出实际的键）。
 *
 * 这里**不 trim**：空串与"全是空格"该不该算"没给"，是外壳那条规则的判断
 * （`jianying_bridge::deliver_anchor_copy` 里归一化，规则只住一处）。
 */
export function deliverAnchorCopyArgs(destDir: string): Record<string, unknown> {
  return { destDir };
}
