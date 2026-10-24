/**
 * 治理状态的**展示模型**与**外壳桥**（G-86 的 ③ 剩余：横幅 / 只读态；第 88 轮）。
 *
 * # 这一层要解决什么
 *
 * 界面必须能回答三个问题：**我是谁**（角色）、**我现在能不能写**（只读态）、
 * **演示模式开没开**（横幅与出口）。这三个答案都来自外壳的 `governance_state`
 * （能力逐项来自内核矩阵 `GovernanceRole::may`），界面**不再自己推**
 * （否则就是第二份权限真相，矩阵改一处、界面漏一处）。
 *
 * # 纪律（与其它面板一致）
 *
 * - **严格解析**：七块字段缺一不可、类型不对就报错，绝不"取个默认值凑合用"；
 * - **桥可注入**：本文件不 import 任何 Tauri 东西（真实接线在 `tauriHost.ts`）；
 * - **拒绝原样显示**：开启演示模式被拒时，把外壳给的理由（"只有主持人可开启"）原样摆出来。
 */

import { SHELL_COMMANDS } from './shellContract';

/** 六列能力的**稳定键**（与外壳 `capability_key` 逐字一致；中文只用于显示）。 */
export const GOVERNANCE_CAPABILITY_KEYS = [
  'edit_structure',
  'edit_properties',
  'comment',
  'annotate_effect_intent',
  'freeze_and_project',
  'open_presentation',
] as const;

export type GovernanceCapabilityKey = (typeof GOVERNANCE_CAPABILITY_KEYS)[number];

/** 六列能力（少一列就解析失败 —— 界面不许把"缺一列"当成"不许"）。 */
export type GovernanceCapabilities = { readonly [key in GovernanceCapabilityKey]: boolean };

/** 演示模式状态。 */
export interface GovernancePresentation {
  readonly active: boolean;
  /** 横幅文字（未开启时为空串；开启时**必须含出口说明**，由外壳给）。 */
  readonly banner: string;
  readonly openedBy: string | null;
}

/** 助理的编辑范围（其它角色是 `["*"]`）。 */
export interface GovernanceScope {
  readonly tracks: readonly string[];
  readonly properties: readonly string[];
}

/** 一次治理状态读取的结果。 */
export interface GovernanceStateView {
  readonly role: string;
  readonly roleLabel: string;
  readonly capabilities: GovernanceCapabilities;
  readonly presentation: GovernancePresentation;
  /** 全局只读：演示模式开着，或这个角色连结构编辑都没有（观众 / 效果师）。 */
  readonly readOnly: boolean;
  readonly scope: GovernanceScope;
}

/** 外壳桥：三条命令（读状态 / 开演示模式 / 退演示模式）。 */
export interface GovernanceBridge {
  state(): Promise<string>;
  openPresentation(): Promise<string>;
  closePresentation(): Promise<string>;
}

/** 宿主注入的真实调用函数（与其它桥同一个形状）。 */
export type GovernanceInvokeFn = (
  command: string,
  args?: Record<string, unknown>,
) => Promise<unknown>;

/** 把一条 `invoke` 包成 [`GovernanceBridge`]（本文件不引 Tauri 依赖）。 */
export function createGovernanceBridge(invoke: GovernanceInvokeFn): GovernanceBridge {
  return {
    async state(): Promise<string> {
      return asText(await invoke(SHELL_COMMANDS.governanceState.command), SHELL_COMMANDS.governanceState.command);
    },
    async openPresentation(): Promise<string> {
      return asText(
        await invoke(SHELL_COMMANDS.openPresentation.command),
        SHELL_COMMANDS.openPresentation.command,
      );
    },
    async closePresentation(): Promise<string> {
      return asText(
        await invoke(SHELL_COMMANDS.closePresentation.command),
        SHELL_COMMANDS.closePresentation.command,
      );
    },
  };
}

function asText(value: unknown, command: string): string {
  if (typeof value !== 'string') {
    throw new Error(`${command} 的返回值必须是 JSON 文本（实际是 ${typeof value}）`);
  }
  return value;
}

function requireField(source: Record<string, unknown>, key: string, what: string): unknown {
  if (!(key in source)) {
    throw new Error(`${what} 缺少字段 \`${key}\` —— 界面不许猜一个默认值凑合用`);
  }
  return source[key];
}

function requireString(source: Record<string, unknown>, key: string, what: string): string {
  const value = requireField(source, key, what);
  if (typeof value !== 'string') {
    throw new Error(`${what} 的 \`${key}\` 必须是字符串（实际是 ${typeof value}）`);
  }
  return value;
}

function requireBoolean(source: Record<string, unknown>, key: string, what: string): boolean {
  const value = requireField(source, key, what);
  if (typeof value !== 'boolean') {
    throw new Error(`${what} 的 \`${key}\` 必须是布尔值（实际是 ${typeof value}）`);
  }
  return value;
}

function requireStringArray(value: unknown, what: string): readonly string[] {
  if (!Array.isArray(value)) {
    throw new Error(`${what} 必须是字符串数组`);
  }
  return value.map((entry, index) => {
    if (typeof entry !== 'string') {
      throw new Error(`${what} 的第 ${index + 1} 项必须是字符串`);
    }
    return entry;
  });
}

function requireObject(value: unknown, what: string): Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error(`${what} 必须是一个对象`);
  }
  return value as Record<string, unknown>;
}

/**
 * 严格解析 `governance_state` 的 JSON。
 *
 * 会**报错**的情形（每一条都有具体后果）：
 * - 缺少任何一块（能力 / 演示模式 / 只读态 / 范围）⇒ 界面会把"不知道"画成"允许/不允许"；
 * - 能力缺少任何一列 ⇒ 界面会把"外壳没给"当成"不许"（**默认拒绝是对的，但不能因为坏数据而拒绝**）；
 * - `presentation.active` 为真却没有横幅文字 ⇒ 用户看到一个没有出口说明的"只读"。
 */
export function parseGovernanceState(json: string): GovernanceStateView {
  let raw: unknown;
  try {
    raw = JSON.parse(json);
  } catch (error) {
    throw new Error(`治理状态不是合法 JSON：${String(error)}`);
  }
  const source = requireObject(raw, '治理状态');
  const what = '治理状态';
  const capabilitySource = requireObject(requireField(source, 'capabilities', what), '治理状态的 capabilities');
  const capabilities = {} as Record<GovernanceCapabilityKey, boolean>;
  for (const key of GOVERNANCE_CAPABILITY_KEYS) {
    capabilities[key] = requireBoolean(capabilitySource, key, `治理状态的能力`);
  }
  const presentationSource = requireObject(requireField(source, 'presentation', what), '治理状态的 presentation');
  const active = requireBoolean(presentationSource, 'active', '治理状态的演示模式');
  const banner = requireString(presentationSource, 'banner', '治理状态的演示模式');
  if (active && banner.trim().length === 0) {
    throw new Error('演示模式开着但横幅是空的 —— 出口不能隐藏（设计文档 §8 风险 18）');
  }
  const openedByValue = requireField(presentationSource, 'opened_by', '治理状态的演示模式');
  if (openedByValue !== null && typeof openedByValue !== 'string') {
    throw new Error('治理状态的演示模式的 `opened_by` 必须是字符串或 null');
  }
  const scopeSource = requireObject(requireField(source, 'scope', what), '治理状态的 scope');
  return {
    role: requireString(source, 'role', what),
    roleLabel: requireString(source, 'role_label', what),
    capabilities,
    presentation: { active, banner, openedBy: openedByValue },
    readOnly: requireBoolean(source, 'read_only', what),
    scope: {
      tracks: requireStringArray(requireField(scopeSource, 'tracks', '治理状态的 scope'), '治理状态的 scope.tracks'),
      properties: requireStringArray(
        requireField(scopeSource, 'properties', '治理状态的 scope'),
        '治理状态的 scope.properties',
      ),
    },
  };
}

/** 一行角色说明（给人看；不含"能不能写"的结论 —— 那是横幅与只读标记的职责）。 */
export function roleLineText(state: GovernanceStateView): string {
  return `角色：${state.roleLabel}（${state.role}）`;
}

/** 只读态的一行说明（**必须能照做**：告诉用户出口在哪）。 */
export function readOnlyLineText(state: GovernanceStateView): string {
  if (state.presentation.active) {
    return '演示模式：全员只读 —— 按 Esc（或点「退出演示模式」）一键盘退出';
  }
  if (!state.capabilities.edit_structure) {
    return '你的角色没有「结构编辑」权限：可以看、可以批注，改动需要主持人或剪辑师来落';
  }
  return '';
}
