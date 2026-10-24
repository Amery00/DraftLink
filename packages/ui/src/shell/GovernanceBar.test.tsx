/**
 * 治理条的渲染判据（G-86 的 ③ 剩余 / 第 88 轮）。
 *
 * 用 `react-dom/server` 判"这一屏说了什么"：
 * ① 还没读到 ≠ 只读；② 演示模式横幅**必须**含出口说明；③ 只读态要能照做；
 * ④ 只有主持人有"开启演示模式"按钮；⑤ 读失败的理由**原样**显示。
 */
import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { GovernanceBar } from './GovernanceBar';
import { parseGovernanceState } from './governance';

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

const viewerState = {
  ...hostState,
  role: 'viewer',
  role_label: '观众（客户/制片）',
  capabilities: {
    edit_structure: false,
    edit_properties: false,
    comment: true,
    annotate_effect_intent: false,
    freeze_and_project: false,
    open_presentation: false,
  },
  read_only: true,
};

const presentationState = {
  ...hostState,
  presentation: {
    active: true,
    banner: '演示模式：全员只读（由 alice 开启）—— 按 Esc 一键盘退出',
    opened_by: 'alice',
  },
  read_only: true,
};

describe('GovernanceBar', () => {
  it('还没读到 ⇒ 明说"尚未读取"（不是一片空白，也不是"可写"）', () => {
    const html = renderToStaticMarkup(<GovernanceBar state={null} />);
    expect(html).toContain('尚未读取');
    expect(html).not.toContain('只读');
  });

  it('主持人未开演示模式 ⇒ 角色行 + 有开启按钮（没有横幅）', () => {
    const html = renderToStaticMarkup(
      <GovernanceBar state={parseGovernanceState(JSON.stringify(hostState))} />,
    );
    expect(html).toContain('主持人');
    expect(html).toContain('开启演示模式');
    expect(html).not.toContain('退出演示模式');
  });

  it('观众 ⇒ 只读标记 + 能照做的说明，且**没有**开启演示模式的按钮', () => {
    const html = renderToStaticMarkup(
      <GovernanceBar state={parseGovernanceState(JSON.stringify(viewerState))} />,
    );
    expect(html).toContain('只读');
    expect(html).toContain('没有「结构编辑」权限');
    expect(html).not.toContain('开启演示模式');
  });

  it('演示模式开着 ⇒ 横幅含状态与出口，且有退出按钮', () => {
    const html = renderToStaticMarkup(
      <GovernanceBar state={parseGovernanceState(JSON.stringify(presentationState))} />,
    );
    expect(html).toContain('全员只读');
    expect(html).toContain('Esc');
    expect(html).toContain('退出演示模式');
  });

  it('读失败的理由原样显示（role=alert）', () => {
    const html = renderToStaticMarkup(
      <GovernanceBar state={null} reason="governance_state 的返回值必须是 JSON 文本（实际是 number）" />,
    );
    expect(html).toContain('role="alert"');
    expect(html).toContain('必须是 JSON 文本');
  });
});
