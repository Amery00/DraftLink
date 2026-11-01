/**
 * 段落归属入口的渲染判据（G-86 的 ③ 最后一块 / 第 89 轮）
 *
 * 这一屏是"徽章有真数据"的**写入端**。判据只看"它说了什么"：
 * ① 不在外壳里 ⇒ 说清**为什么没有这个入口**（不摆一个必然失败的表单）；
 * ② 没读到快照 ⇒ 说清"没有数据"，而不是摆一个空下拉框；
 * ③ 在外壳里 ⇒ 轨道下拉 + 归属输入 + 两个按钮，并**写明它是软提示**；
 * ④ 只读 ⇒ 写入口变灰并给出能照做的说明。
 */

import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { createElement } from 'react';
import { SegmentOwnerSection } from './SegmentOwnerSection';
import { parseTimelineSnapshot } from './timelineView';
import type { TimelineBridgeOpening } from './tauriHost';

const snapshot = {
  project_id: 'proj-skeleton',
  project_name: '纵切骨架',
  model_version: '0.1.0',
  resolution_width: 1920,
  resolution_height: 1080,
  color_space: 'bt709',
  frame_rate: { num: 30000, den: 1001 },
  pending_intent_count: 0,
  tracks: [
    {
      track_id: 'track-video-1',
      kind: 'TRACK_KIND_SEQUENCE',
      index: 0,
      locked: false,
      owner_hint: '小李',
      spans: [
        { clip_id: 'c1', start: { num: 0, den: 1 }, duration: { num: 1_000_000, den: 1 }, revision: 1 },
      ],
    },
    {
      track_id: 'track-audio-1',
      kind: 'TRACK_KIND_TIMED',
      index: 1,
      locked: false,
      owner_hint: '',
      spans: [],
    },
  ],
};

function opening(): TimelineBridgeOpening {
  return {
    ok: true,
    why: 'DraftLink 桌面外壳（IPC 通道可用）',
    bridge: {
      snapshot: async () => JSON.stringify(snapshot),
      setTrackOwner: async () => '"op"',
      moveClip: async () => '"move-op"',
      applyOp: async () => {},
    },
  };
}

function view() {
  return parseTimelineSnapshot(JSON.stringify(snapshot));
}

describe('SegmentOwnerSection', () => {
  it('不在外壳里 ⇒ 说明为什么没有这个入口（不摆必然失败的表单）', () => {
    const html = renderToStaticMarkup(
      createElement(SegmentOwnerSection, {
        opening: { ok: false, reason: '当前页面拿不到外壳 IPC 通道（window.__TAURI_INTERNALS__ 不存在）' },
        view: null,
      }),
    );
    expect(html).toContain('__TAURI_INTERNALS__');
    expect(html).not.toContain('设置归属');
  });

  it('还没读到快照 ⇒ 说清"没有数据"，而不是摆一个空下拉框', () => {
    const html = renderToStaticMarkup(
      createElement(SegmentOwnerSection, { opening: opening(), view: null }),
    );
    expect(html).toContain('尚未读取快照');
    expect(html).toContain('还没有读到外壳快照');
    expect(html).not.toContain('<select');
  });

  it('在外壳里 ⇒ 轨道下拉带当前归属 + 归属输入 + 两个按钮 + "软提示不是锁"', () => {
    const html = renderToStaticMarkup(
      createElement(SegmentOwnerSection, { opening: opening(), view: view() }),
    );
    expect(html).toContain('2 条轨道');
    expect(html).toContain('track-video-1');
    expect(html).toContain('现归属 小李');
    expect(html).toContain('负责的人');
    expect(html).toContain('设置归属');
    expect(html).toContain('清除归属');
    // 这条文案是产品语义（§7）：不写清"别人仍能改"，徽章就会被当成锁。
    expect(html).toContain('别人');
    expect(html).toContain('仍然可以改');
  });

  it('只读 ⇒ 写明原因且两个按钮都禁用', () => {
    const html = renderToStaticMarkup(
      createElement(SegmentOwnerSection, { opening: opening(), view: view(), readOnly: true }),
    );
    expect(html).toContain('只读');
    expect(html).toContain('disabled');
  });
});
