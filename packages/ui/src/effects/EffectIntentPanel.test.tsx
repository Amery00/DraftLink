/**
 * 面板的渲染判据（G-84）。
 *
 * 用 `react-dom/server` 的 `renderToStaticMarkup` 渲染成字符串再断言 —— **不引新的测试库**
 * （本包只有 react/react-dom/vitest）。它判的是"这一屏说了什么"，
 * 而"点一下真的发了调用"由 `effectIntents.test.ts` 在**逻辑层**判
 * （`submitAnnotation` 是那条逻辑的唯一实现，组件只负责把结果摆出来）。
 */
import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { EffectIntentPanel, intentRowText } from './EffectIntentPanel';
import { parseEffectIntents } from './effectIntents';
import type { ShellBridge } from './effectIntents';

const listing = {
  count: 2,
  intents: [
    {
      intent_id: 'i1',
      kind: 'transition',
      label: '淡入淡出',
      at_us: 1_250_000,
      duration_us: 0,
      track_hint: null,
      draft_segment_name: '【效果意图】transition · 淡入淡出（@1.250s）',
      moment_extended: true,
    },
    {
      intent_id: 'i2',
      kind: 'blur',
      label: '',
      at_us: 4_000_000,
      duration_us: 500_000,
      track_hint: 'track-video-1',
      draft_segment_name: '【效果意图】blur（@4.000s）',
      moment_extended: false,
    },
  ],
};

function neverCalledBridge(): ShellBridge {
  return {
    list: async () => {
      throw new Error('服务端渲染不跑 effect ⇒ 不该调用 list');
    },
    annotate: async () => {
      throw new Error('服务端渲染不跑 effect ⇒ 不该调用 annotate');
    },
    remove: async () => {
      throw new Error('服务端渲染不跑 effect ⇒ 不该调用 remove');
    },
    deliverAnchors: async () => {
      throw new Error('服务端渲染不跑 effect ⇒ 不该调用 deliverAnchors');
    },
    applyOp: async () => {
      throw new Error('服务端渲染不跑 effect ⇒ 不该调用 applyOp');
    },
  };
}

describe('EffectIntentPanel', () => {
  it('把清单摆出来：条数、投出去的名字、时刻型提示、轨道提示', () => {
    const html = renderToStaticMarkup(
      <EffectIntentPanel bridge={neverCalledBridge()} initial={parseEffectIntents(JSON.stringify(listing))} />,
    );
    expect(html).toContain('2 条');
    expect(html).toContain('【效果意图】transition · 淡入淡出（@1.250s）');
    expect(html).toContain('时刻型：投影时会补到 1 帧');
    expect(html).toContain('希望落在 track-video-1');
    // 分组标题带条数（"有几种效果要准备"一眼可见）。
    expect(html).toContain('transition（1）');
    expect(html).toContain('blur（1）');
  });

  it('空清单**明说**是空的（而不是留一片空白让人以为是没加载）', () => {
    const html = renderToStaticMarkup(
      <EffectIntentPanel
        bridge={neverCalledBridge()}
        initial={parseEffectIntents(JSON.stringify({ count: 0, intents: [] }))}
      />,
    );
    expect(html).toContain('还没有任何效果意图');
  });

  it('还没读到时也说清楚（"尚未读取" ≠ "没有意图"）', () => {
    const html = renderToStaticMarkup(<EffectIntentPanel bridge={neverCalledBridge()} />);
    expect(html).toContain('尚未读取');
  });

  it('只读时写明原因并禁用写入口（不是"点了再被拒"）', () => {
    const html = renderToStaticMarkup(
      <EffectIntentPanel
        bridge={neverCalledBridge()}
        initial={parseEffectIntents(JSON.stringify(listing))}
        readOnly
      />,
    );
    expect(html).toContain('只读');
    expect(html).toContain('不能标注意图');
    expect(html).toContain('disabled');
  });

  it('一行文字包含：会写成什么名字 + 时间点（效果师照做不迷路）', () => {
    const parsed = parseEffectIntents(JSON.stringify(listing));
    const first = parsed.intents[0];
    expect(first).toBeDefined();
    if (first !== undefined) {
      expect(intentRowText(first)).toContain('【效果意图】transition');
      expect(intentRowText(first)).toContain('@1.250s');
    }
  });
});
