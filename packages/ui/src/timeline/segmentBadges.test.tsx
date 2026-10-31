/**
 * 段落徽章的判据（G-86 的 ③ 最后一块 / 第 89 轮）
 *
 * 三层：
 * ① **纯函数**：区间/名字/条数怎么算（不猜名字、不画空区间、多轨不合并）；
 * ② **渲染**：`react-dom/server` 判"这一屏画了什么"（含 `title` —— 它必须说清"不是锁"）；
 * ③ **边界**：没有归属 / 没有片段 ⇒ 一个节点都不渲染（画假徽章比不画更糟）。
 */

import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { createElement } from 'react';
import type { TrackRowLayout } from './layout';
import { TRACK_KIND_SEQUENCE, TRACK_KIND_TIMED } from '../model/types';
import { fromMicros } from '../model/rational';
import { computeSegmentBadges, segmentBadgeText, segmentBadgeTitle } from './segmentBadges';
import { SegmentBadgeLayer } from './SegmentBadgeLayer';

/** 造一条布局行：只填徽章会读的那些字段（其余用固定值，避免夹具比被测代码还复杂）。 */
function row(params: {
  readonly trackId: string;
  readonly ownerHint: string;
  readonly y?: number;
  readonly clips?: readonly { readonly clipId: string; readonly x: number; readonly width: number }[];
  readonly kind?: typeof TRACK_KIND_SEQUENCE | typeof TRACK_KIND_TIMED;
}): TrackRowLayout {
  const clips = (params.clips ?? []).map((entry, index) => ({
    clipId: entry.clipId,
    trackId: params.trackId,
    trackKind: params.kind ?? TRACK_KIND_SEQUENCE,
    kind: 'clip' as const,
    start: fromMicros(index * 1_000_000),
    duration: fromMicros(1_000_000),
    startMicros: index * 1_000_000,
    durationMicros: 1_000_000,
    x: entry.x,
    width: entry.width,
    derivedMissing: false,
  }));
  return {
    trackId: params.trackId,
    kind: params.kind ?? TRACK_KIND_SEQUENCE,
    index: 0,
    locked: false,
    ownerHint: params.ownerHint,
    y: params.y ?? 0,
    height: 56,
    clips,
    ghosts: [],
  };
}

describe('computeSegmentBadges', () => {
  it('区间 = 该轨道上片段的最小起点到最大终点（与片段同一套像素）', () => {
    const badges = computeSegmentBadges([
      row({
        trackId: 'track-video-1',
        ownerHint: '小李',
        clips: [
          { clipId: 'c2', x: 120, width: 80 },
          { clipId: 'c1', x: 40, width: 80 },
        ],
      }),
    ]);
    expect(badges).toHaveLength(1);
    const badge = badges[0];
    expect(badge?.owner).toBe('小李');
    expect(badge?.x).toBe(40);
    // 右边界 = max(40+80, 120+80) = 200 ⇒ 宽 160
    expect(badge?.width).toBe(160);
    expect(badge?.clipCount).toBe(2);
  });

  it('没有归属 ⇒ 不画（不拿"我"顶上：假徽章会让用户以为已经有人负责）', () => {
    expect(
      computeSegmentBadges([row({ trackId: 't', ownerHint: '   ', clips: [{ clipId: 'c1', x: 0, width: 50 }] })]),
    ).toHaveLength(0);
  });

  it('没有片段 ⇒ 不画（空轨道没有"负责的区间"）', () => {
    expect(computeSegmentBadges([row({ trackId: 't', ownerHint: '小李', clips: [] })])).toHaveLength(0);
  });

  it('两条轨道各自的归属不会合并（一个徽章只属于一条轨道）', () => {
    const badges = computeSegmentBadges([
      row({ trackId: 'track-video-1', ownerHint: '小李', y: 0, clips: [{ clipId: 'c1', x: 0, width: 100 }] }),
      row({ trackId: 'track-audio-1', ownerHint: '小王', y: 56, kind: TRACK_KIND_TIMED, clips: [{ clipId: 'a1', x: 0, width: 100 }] }),
    ]);
    expect(badges.map((badge) => badge.owner)).toStrictEqual(['小李', '小王']);
    expect(badges.map((badge) => badge.y)).toStrictEqual([0, 56]);
  });

  it('极短片段也要看得清名字（最小宽度）', () => {
    const badges = computeSegmentBadges([
      row({ trackId: 't', ownerHint: '小李', clips: [{ clipId: 'c1', x: 10, width: 2 }] }),
    ]);
    expect(badges[0]?.width).toBeGreaterThanOrEqual(64);
  });
});

describe('segmentBadgeText / Title', () => {
  it('文字里有名字，且**不出现"锁定"**（它是软提示，不是锁）', () => {
    const badge = computeSegmentBadges([
      row({ trackId: 't', ownerHint: '小李', clips: [{ clipId: 'c1', x: 0, width: 100 }] }),
    ])[0];
    expect(badge).toBeDefined();
    if (badge === undefined) {
      return;
    }
    expect(segmentBadgeText(badge)).toContain('小李');
    expect(segmentBadgeText(badge)).toContain('负责的段落');
    expect(segmentBadgeText(badge)).not.toContain('锁定');
    const title = segmentBadgeTitle(badge);
    expect(title).toContain('小李');
    expect(title).toContain('软提示');
    expect(title).toContain('仍然可以编辑');
  });
});

describe('SegmentBadgeLayer', () => {
  it('有归属 ⇒ 渲染带名字的徽章，位置与宽度来自布局', () => {
    const html = renderToStaticMarkup(
      createElement(SegmentBadgeLayer, {
        rows: [
          row({ trackId: 'track-video-1', ownerHint: '小李', clips: [{ clipId: 'c1', x: 40, width: 160 }] }),
        ],
      }),
    );
    expect(html).toContain('小李 负责的段落');
    expect(html).toContain('data-owner="小李"');
    expect(html).toContain('left:40px');
    // 整层不吃指针事件：段落所有权是软提示，徽章不可能变成锁（§7）。
    expect(html).toContain('dl-segments');
  });

  it('没有归属 ⇒ 一个节点都不渲染（不是"渲染一个空徽章"）', () => {
    const html = renderToStaticMarkup(
      createElement(SegmentBadgeLayer, {
        rows: [row({ trackId: 'track-video-1', ownerHint: '', clips: [{ clipId: 'c1', x: 0, width: 100 }] })],
      }),
    );
    expect(html).toBe('');
  });
});
