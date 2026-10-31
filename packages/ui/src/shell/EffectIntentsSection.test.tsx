/**
 * "在外壳里 / 不在外壳里"两条分支的渲染判据（G-88）。
 *
 * 这一条判的是**最容易被跳过的一句话**：不在外壳里时，用户看到的必须是一句
 * "为什么没有桥"，而**不是**一个看起来正常的空面板。
 * 空清单（"还没有人标注"）与拿不到外壳（"你看到的东西不来自工程"）是两件不同的事。
 */

import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { EffectIntentsSection } from './EffectIntentsSection';
import { NO_REASON } from './tauriHost';
import type { BridgeOpening } from './tauriHost';
import type { ShellBridge } from '../effects/effectIntents';

function fakeBridge(): ShellBridge {
  return {
    list: async () => '{"count":0,"intents":[]}',
    annotate: async () => '"op"',
    remove: async () => '"op"',
    deliverAnchors: async () => '{}',
    applyOp: async () => {},
  };
}

describe('EffectIntentsSection', () => {
  it('在外壳里 ⇒ 渲染的就是那个面板，并**明说**"凭什么认为在外壳里"', () => {
    const opening: BridgeOpening = {
      ok: true,
      why: 'DraftLink 桌面外壳（IPC 通道可用）',
      bridge: fakeBridge(),
    };
    const html = renderToStaticMarkup(<EffectIntentsSection opening={opening} />);
    expect(html).toContain('效果意图');
    expect(html).toContain('标注');
    expect(html).toContain('尚未读取');
    // 这一行是"真实窗口里点一下"时人眼能判的第一件事（G-88 的剩余那一跳）。
    expect(html).toContain('外壳：DraftLink 桌面外壳（IPC 通道可用）');
    expect(html).not.toContain('拿不到外壳 IPC 通道');
  });

  it('不在外壳里 ⇒ 把理由**原样**显示，且不摆出一个能点的表单', () => {
    const opening: BridgeOpening = { ok: false, reason: '拿不到外壳 IPC 通道（测试注入）' };
    const html = renderToStaticMarkup(<EffectIntentsSection opening={opening} />);
    expect(html).toContain('拿不到外壳 IPC 通道（测试注入）');
    expect(html).toContain('role="alert"');
    // 不给"标注"按钮：在没有外壳的地方摆一个必然失败的按钮，比什么都不摆更糟。
    expect(html).not.toContain('标注');
    // 更不许出现"外壳：…"那种"看起来接上了"的徽标。
    expect(html).not.toContain('外壳：');
  });

  it('不注入时走**真实探测**：Node 里没有 window ⇒ 显示的是那句"需要桌面外壳"', () => {
    const html = renderToStaticMarkup(<EffectIntentsSection />);
    expect(html).toContain('__TAURI_INTERNALS__');
    expect(html).toContain('DraftLink 桌面外壳');
    // 兜底文案本身也是判据的一部分（"没有理由"必须被说出来，而不是留空）。
    expect(NO_REASON.length).toBeGreaterThan(20);
  });
});
