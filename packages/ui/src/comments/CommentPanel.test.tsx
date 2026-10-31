/**
 * 批注面板的渲染判据（G-86 的 ③ 第一块 / WS5-04）。
 *
 * 与效果意图面板同一条思路：用 `react-dom/server` 的 `renderToStaticMarkup` 渲染成字符串
 * 再断言 —— 判的是"这一屏说了什么"；"点一下真的发了调用"由 `commentModel.test.ts`
 * 在**逻辑层**判（`submitComment` 是那条逻辑的唯一实现）。
 */
import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { CommentPanel } from './CommentPanel';
import { commentRowText, parseComments } from './commentModel';
import type { CommentBridge } from './commentModel';

const listing = {
  count: 2,
  comments: [
    {
      comment_id: 'c1',
      text: '这里再留半秒，客户说的',
      at_us: 1_250_000,
      duration_us: 0,
      clip_id: 'clip-7',
      resolved: false,
      author: 'alice',
    },
    {
      comment_id: 'c2',
      text: '这段颜色偏暖',
      at_us: 4_000_000,
      duration_us: 500_000,
      clip_id: null,
      resolved: true,
      author: 'bob',
    },
  ],
};

function neverCalledBridge(): CommentBridge {
  return {
    listComments: async () => {
      throw new Error('服务端渲染不跑 effect ⇒ 不该调用 listComments');
    },
    comment: async () => {
      throw new Error('服务端渲染不跑 effect ⇒ 不该调用 comment');
    },
    removeComment: async () => {
      throw new Error('服务端渲染不跑 effect ⇒ 不该调用 removeComment');
    },
    applyOp: async () => {
      throw new Error('服务端渲染不跑 effect ⇒ 不该调用 applyOp');
    },
  };
}

describe('CommentPanel', () => {
  it('把清单摆出来：条数、正文、作者、待办态、挂靠片段', () => {
    const html = renderToStaticMarkup(
      <CommentPanel bridge={neverCalledBridge()} initial={parseComments(JSON.stringify(listing))} />,
    );
    expect(html).toContain('2 条');
    expect(html).toContain('这里再留半秒，客户说的');
    expect(html).toContain('@1.250s');
    expect(html).toContain('alice');
    expect(html).toContain('挂在 clip-7');
    expect(html).toContain('这段颜色偏暖');
    expect(html).toContain('已处理');
  });

  it('顶部**明说**批注不进交付物（这是它对观众也开放的理由）', () => {
    const html = renderToStaticMarkup(
      <CommentPanel bridge={neverCalledBridge()} initial={parseComments(JSON.stringify(listing))} />,
    );
    expect(html).toContain('不进交付物');
    expect(html).toContain('草稿里不会出现');
  });

  it('空清单**明说**是空的（而不是留一片空白让人以为是没加载）', () => {
    const html = renderToStaticMarkup(
      <CommentPanel
        bridge={neverCalledBridge()}
        initial={parseComments(JSON.stringify({ count: 0, comments: [] }))}
      />,
    );
    expect(html).toContain('还没有任何批注');
  });

  it('还没读到时也说清楚（"尚未读取" ≠ "没有批注"）', () => {
    const html = renderToStaticMarkup(<CommentPanel bridge={neverCalledBridge()} />);
    expect(html).toContain('尚未读取');
  });

  it('只读时写明原因并禁用写入口（不是"点了再被拒"）', () => {
    const html = renderToStaticMarkup(
      <CommentPanel
        bridge={neverCalledBridge()}
        initial={parseComments(JSON.stringify(listing))}
        readOnly
      />,
    );
    expect(html).toContain('只读');
    expect(html).toContain('不能写批注');
    // 写入口被禁用（`disabled` 出现在渲染结果里才是事实，靠"点了会报错"不算）。
    expect(html).toContain('disabled');
  });

  it('一行文字包含正文 + 时间点（导出函数与面板用的是同一份）', () => {
    const parsed = parseComments(JSON.stringify(listing));
    const first = parsed.comments[0];
    expect(first).toBeDefined();
    if (first !== undefined) {
      expect(commentRowText(first)).toContain('这里再留半秒，客户说的');
      expect(commentRowText(first)).toContain('@1.250s');
      expect(commentRowText(first)).toContain('alice');
    }
  });
});
