/**
 * 治理状态判据（G-86 的 ③ 剩余 / 第 88 轮）。
 *
 * 两条主线：**严格解析**（缺块/缺列/类型不对/横幅为空都报错）与**桥的键**
 * （命令名与参数键与 `SHELL_COMMANDS` 逐条一致）。
 *
 * # 诚实边界
 * Esc 一键退出的**键盘监听**活在 `useEffect` 里，本包的测试环境是 `node`
 * （没有 DOM、没有 jsdom）⇒ 那一段只有代码评审覆盖，**没有**自动判据。
 * 所以这里把"横幅文字必须含出口"当成可判的那一半，把"按下去真的退"留给
 * 真实窗口（G-48 的人机验证）。
 */

import { describe, expect, it } from 'vitest';
import {
  GOVERNANCE_CAPABILITY_KEYS,
  createGovernanceBridge,
  parseGovernanceState,
  readOnlyLineText,
  roleLineText,
} from './governance';
import { SHELL_COMMANDS } from './shellContract';

const hostState = {
  role: 'host',
  role_label: '主持人（主剪/导演）',
  capabilities: {
    edit_structure: true,
    edit_properties: true,
    comment: true,
    annotate_effect_intent: true,
    freeze_and_project: true,
    open_presentation: true,
  },
  presentation: { active: false, banner: '', opened_by: null },
  read_only: false,
  scope: { tracks: ['*'], properties: ['*'] },
};

describe('parseGovernanceState', () => {
  it('逐字段解析（六列能力全在）', () => {
    const parsed = parseGovernanceState(JSON.stringify(hostState));
    expect(parsed.role).toBe('host');
    expect(parsed.roleLabel).toContain('主持人');
    expect(Object.keys(parsed.capabilities).sort()).toStrictEqual(
      [...GOVERNANCE_CAPABILITY_KEYS].sort(),
    );
    expect(parsed.presentation.active).toBe(false);
    expect(parsed.readOnly).toBe(false);
    expect(parsed.scope.tracks).toStrictEqual(['*']);
  });

  it('缺任何一块都报错（不许把"不知道"画成"允许"）', () => {
    const missingReadOnly: Record<string, unknown> = { ...hostState };
    delete missingReadOnly.read_only;
    expect(() => parseGovernanceState(JSON.stringify(missingReadOnly))).toThrow(/read_only/);

    const missingCapability = {
      ...hostState,
      capabilities: { edit_structure: true },
    };
    expect(() => parseGovernanceState(JSON.stringify(missingCapability))).toThrow(
      /edit_properties/,
    );

    const missingScope = { ...hostState };
    delete (missingScope as Record<string, unknown>).scope;
    expect(() => parseGovernanceState(JSON.stringify(missingScope))).toThrow(/scope/);
  });

  it('演示模式开着但横幅为空 ⇒ 报错（出口不能隐藏）', () => {
    const broken = {
      ...hostState,
      presentation: { active: true, banner: '', opened_by: 'alice' },
    };
    expect(() => parseGovernanceState(JSON.stringify(broken))).toThrow(/横幅是空的/);
  });

  it('opened_by 类型不对 ⇒ 报错', () => {
    const broken = {
      ...hostState,
      presentation: { active: true, banner: '演示模式', opened_by: 42 },
    };
    expect(() => parseGovernanceState(JSON.stringify(broken))).toThrow(/opened_by/);
  });
});

describe('createGovernanceBridge', () => {
  it('三条命令名与契约表一致，且都不带参数', async () => {
    const calls: { command: string; args?: Record<string, unknown> }[] = [];
    const bridge = createGovernanceBridge(async (command, args) => {
      calls.push(args === undefined ? { command } : { command, args });
      return JSON.stringify(hostState);
    });
    await bridge.state();
    await bridge.openPresentation();
    await bridge.closePresentation();
    expect(calls.map((call) => call.command)).toStrictEqual([
      SHELL_COMMANDS.governanceState.command,
      SHELL_COMMANDS.openPresentation.command,
      SHELL_COMMANDS.closePresentation.command,
    ]);
    for (const call of calls) {
      expect(call.args).toBeUndefined();
    }
  });

  it('返回值不是字符串 ⇒ 报错', async () => {
    const bridge = createGovernanceBridge(async () => 42);
    await expect(bridge.state()).rejects.toThrow(/JSON 文本/);
  });
});

describe('文案', () => {
  it('角色行包含中文名与稳定名', () => {
    const parsed = parseGovernanceState(JSON.stringify(hostState));
    expect(roleLineText(parsed)).toContain('主持人');
    expect(roleLineText(parsed)).toContain('host');
  });

  it('只读态说明**必须能照做**：演示模式指出 Esc 出口；角色不足指出该找谁', () => {
    const readOnlyPresentation = parseGovernanceState(
      JSON.stringify({
        ...hostState,
        presentation: { active: true, banner: '演示模式：全员只读（由 alice 开启）—— 按 Esc 一键盘退出', opened_by: 'alice' },
        read_only: true,
      }),
    );
    expect(readOnlyLineText(readOnlyPresentation)).toContain('Esc');

    const readOnlyRole = parseGovernanceState(
      JSON.stringify({
        ...hostState,
        role: 'viewer',
        role_label: '观众',
        capabilities: {
          ...hostState.capabilities,
          edit_structure: false,
          edit_properties: false,
          freeze_and_project: false,
          open_presentation: false,
        },
        read_only: true,
      }),
    );
    expect(readOnlyLineText(readOnlyRole)).toContain('主持人');
    // 可写角色没有只读说明。
    expect(readOnlyLineText(parseGovernanceState(JSON.stringify(hostState)))).toBe('');
  });
});
