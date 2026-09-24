/**
 * DraftLink · 布局纯函数测试（WS5）
 *
 * 覆盖重点（对照 §1.1 双轨道语义 + layout.ts 的兜底纪律）：
 * 1. 序列型轨道：位置由**顺序 + 时长**派生；
 * 2. 时间型轨道：位置由**位置字段**给出（不重排）；
 * 3. 未确认意图的**幽灵态叠加**（半透明虚线轮廓的数据源），且不污染确认态；
 * 4. `derived` 缺失**必须报错而不是猜位置**（跳过渲染 + 诊断）；
 * 5. 缩放 / 滚动偏移的像素换算。
 *
 * 追踪条目：WS5、§1.1、§2 WS2-02、§1.2。
 */

import { describe, expect, it } from 'vitest';
import type { Anchor, Clip, Project, Rational, Track } from '../model/types';
import { TRACK_KIND_SEQUENCE, TRACK_KIND_TIMED } from '../model/types';
import { ZERO, add, fromMicros, makeRational } from '../model/rational';
import {
  DEFAULT_PX_PER_SECOND,
  MIN_CLIP_WIDTH_PX,
  computeTimelineLayout,
  microsToPx,
  pxToMicros,
  microsToRational,
} from './layout';
import type { LayoutIssueCode, PendingIntent } from './layout';

// ---------------------------------------------------------------------------
// 测试夹具：显式构造，避免依赖演示数据（演示数据是给人看的，不是测试基线）
// ---------------------------------------------------------------------------

interface FixtureClipParams {
  readonly clipId: string;
  readonly trackId: string;
  readonly duration: Rational;
  readonly derivedStart?: Rational;
  /** 传 false 表示刻意不给 derived（测试兜底路径）。 */
  readonly withDerived?: boolean;
  readonly sourceIn?: Rational;
  readonly trackKind?: 'sequence' | 'timed';
}

function tailAnchor(): Anchor {
  return { clipId: '', before: false, fallbackAnchor: '' };
}

function makeFixtureClip(params: FixtureClipParams): Clip {
  const { clipId, trackId, duration, derivedStart, withDerived, sourceIn, trackKind } = params;
  const source = sourceIn ?? ZERO;
  const base: Omit<Clip, 'derived'> = {
    clipId,
    trackId,
    assetId: `sha256:${clipId}`,
    sourceIn: source,
    sourceOut: add(source, duration),
    duration,
    anchor: tailAnchor(),
    properties: [],
    deletedBy: '',
  };
  if (withDerived === false) {
    return base;
  }
  if (trackKind === 'timed' && derivedStart === undefined) {
    // 时间型轨道：proto 里位置为真相；本包用 derived.start 承载内核给出的位置缓存。
    return base;
  }
  return { ...base, derived: { start: derivedStart ?? ZERO, duration, revision: 1 } };
}

function makeFixtureProject(clips: readonly Clip[]): Project {
  const tracks: Track[] = [
    { trackId: 'track-seq', kind: TRACK_KIND_SEQUENCE, index: 0, locked: false, ownerHint: '我' },
    { trackId: 'track-time', kind: TRACK_KIND_TIMED, index: 1, locked: false, ownerHint: '声音同事' },
  ];
  return {
    projectId: 'p-test',
    name: '测试工程',
    modelVersion: '0.1.0',
    // 29.97fps = 30000/1001 **帧/秒**（不是秒/帧 —— 单位写反过一次，见 rational.ts 文件头）
    frameRate: makeRational(30_000, 1001),
    resolutionWidth: 1920,
    resolutionHeight: 1080,
    colorSpace: 'bt709',
    tracks,
    clips,
  };
}

/** noUncheckedIndexedAccess 下的安全取值：取不到就是测试夹具出错，直接响亮失败。 */
function at<T>(items: readonly T[], index: number, hint: string): T {
  const found = items[index];
  if (found === undefined) {
    throw new Error(`测试夹具问题：${hint} 在索引 ${index} 处不存在（共 ${items.length} 项）`);
  }
  return found;
}

function anchorIntent(
  intentId: string,
  clipId: string,
  trackId: string,
  anchor: Anchor,
): PendingIntent {
  return { intentId, clipId, actor: 'me', placement: { kind: 'sequence_anchor', trackId, anchor }, createdAtMs: 0 };
}

function timedIntent(intentId: string, clipId: string, trackId: string, start: Rational): PendingIntent {
  return { intentId, clipId, actor: 'me', placement: { kind: 'timed_start', trackId, start }, createdAtMs: 0 };
}

function issueCodes(issues: readonly { readonly code: LayoutIssueCode }[]): LayoutIssueCode[] {
  return issues.map((issue) => issue.code);
}

/** 2 秒夹具时长。 */
const S2 = fromMicros(2_000_000);

// ---------------------------------------------------------------------------
// 1) 序列型轨道：位置由顺序 + 时长派生
// ---------------------------------------------------------------------------

describe('layout · 序列型轨道（顺序为真相，位置派生）', () => {
  const project = makeFixtureProject([
    makeFixtureClip({ clipId: 'clip-a', trackId: 'track-seq', duration: S2, derivedStart: ZERO }),
    makeFixtureClip({ clipId: 'clip-b', trackId: 'track-seq', duration: S2, derivedStart: S2 }),
  ]);

  it('片段位置直接采用内核回填的 derived.start（前端只读不算）', () => {
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 100, scrollLeftPx: 0 });
    expect(layout.issues).toEqual([]);
    const row = at(layout.rows, 0, '第一条轨道');
    expect(row.trackId).toBe('track-seq');
    expect(row.kind).toBe(TRACK_KIND_SEQUENCE);
    expect(row.clips.map((entry) => entry.startMicros)).toEqual([0, 2_000_000]);
    // 100px/秒 → 2 秒 = 200px
    expect(row.clips.map((entry) => entry.x)).toEqual([0, 200]);
    expect(row.clips.map((entry) => entry.width)).toEqual([200, 200]);
    expect(row.clips.map((entry) => entry.kind)).toEqual(['clip', 'clip']);
  });

  it('多轨按 index 升序得到 y，且 tracksById 与 rows 一致', () => {
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 100, scrollLeftPx: 0 });
    expect(layout.rows.map((row) => row.trackId)).toEqual(['track-seq', 'track-time']);
    expect(layout.rows.map((row) => row.y)).toEqual([0, 56]);
    expect(layout.tracksById.get('track-time')?.kind).toBe(TRACK_KIND_TIMED);
  });
});

// ---------------------------------------------------------------------------
// 2) 时间型轨道：位置为真相
// ---------------------------------------------------------------------------

describe('layout · 时间型轨道（位置为真相）', () => {
  it('保持给定位置、允许空隙、不重排、不做任何「紧贴前一个」的推导', () => {
    const project = makeFixtureProject([
      makeFixtureClip({ clipId: 'clip-x', trackId: 'track-time', duration: fromMicros(1_000_000), derivedStart: fromMicros(500_000) }),
      makeFixtureClip({ clipId: 'clip-y', trackId: 'track-time', duration: fromMicros(1_000_000), derivedStart: fromMicros(5_000_000) }),
    ]);
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 50, scrollLeftPx: 0 });
    const row = layout.tracksById.get('track-time');
    expect(row).toBeDefined();
    if (row === undefined) {
      return;
    }
    expect(row.clips.map((entry) => entry.startMicros)).toEqual([500_000, 5_000_000]);
    // 50px/秒 → 0.5 秒 = 25px；5 秒 = 250px；空隙原样保留
    expect(row.clips.map((entry) => entry.x)).toEqual([25, 250]);
  });

  it('时间型片段完全没有位置信息时报 start_missing 而不是默认放到 0', () => {
    const project = makeFixtureProject([
      makeFixtureClip({ clipId: 'clip-lost', trackId: 'track-time', duration: fromMicros(1_000_000), withDerived: false }),
    ]);
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 100, scrollLeftPx: 0 });
    expect(issueCodes(layout.issues)).toContain('start_missing');
    const row = layout.tracksById.get('track-time');
    expect(row?.clips).toEqual([]);
  });

  it('已删除片段（deletedBy 非空）不参与布局', () => {
    const deleted: Clip = {
      ...makeFixtureClip({ clipId: 'clip-dead', trackId: 'track-time', duration: S2, derivedStart: ZERO }),
      deletedBy: 'peer:演员A',
    };
    const project = makeFixtureProject([deleted]);
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 100, scrollLeftPx: 0 });
    expect(layout.rows.every((row) => row.clips.length === 0)).toBe(true);
  });
});

// ---------------------------------------------------------------------------
// 3) 未确认意图的幽灵态叠加（§2 WS2-02）
// ---------------------------------------------------------------------------

describe('layout · 幽灵态叠加（未确认意图）', () => {
  const project = makeFixtureProject([
    makeFixtureClip({ clipId: 'clip-a', trackId: 'track-seq', duration: S2, derivedStart: ZERO }),
    makeFixtureClip({ clipId: 'clip-b', trackId: 'track-seq', duration: S2, derivedStart: S2 }),
    makeFixtureClip({ clipId: 'clip-c', trackId: 'track-seq', duration: S2, derivedStart: add(S2, S2) }),
  ]);

  it('把片段拖到轨道头部：幽灵态落在 0，后续片段按「顺序 + 时长」后移（纯预览，不动模型）', () => {
    // 语义：把 clip-c 插到 clip-a 之前 → 顺序变为 c, a, b
    const intents: PendingIntent[] = [
      anchorIntent('i-1', 'clip-c', 'track-seq', { clipId: 'clip-a', before: true, fallbackAnchor: '' }),
    ];
    const layout = computeTimelineLayout(project, intents, { pxPerSecond: 100, scrollLeftPx: 0 });
    const row = at(layout.rows, 0, '序列轨');

    // 确认态仍是内核给的：a=0, b=2s, c=4s（布局绝不改写确认态）
    expect(row.clips.map((entry) => [entry.clipId, entry.startMicros])).toEqual([
      ['clip-a', 0],
      ['clip-b', 2_000_000],
      ['clip-c', 4_000_000],
    ]);

    // 幽灵态只有一条：clip-c 落在 0
    expect(row.ghosts).toHaveLength(1);
    const ghost = at(row.ghosts, 0, '幽灵态条目');
    expect(ghost.clipId).toBe('clip-c');
    expect(ghost.kind).toBe('ghost');
    expect(ghost.startMicros).toBe(0);
    expect(ghost.x).toBe(0);
    expect(ghost.crossTrack).toBe(false);
    expect(ghost.derivedMissing).toBe(false);
  });

  it('幽灵时长与确认时长一致（宽度不因拖动而变），且不修改传入的 project', () => {
    const intents: PendingIntent[] = [
      anchorIntent('i-1', 'clip-c', 'track-seq', { clipId: 'clip-a', before: true, fallbackAnchor: '' }),
    ];
    const before = JSON.stringify(project, (_, value: unknown) => (typeof value === 'bigint' ? value.toString() : value));
    const layout = computeTimelineLayout(project, intents, { pxPerSecond: 100, scrollLeftPx: 0 });
    const ghost = at(at(layout.rows, 0, '序列轨').ghosts, 0, '幽灵态条目');
    expect(ghost.durationMicros).toBe(2_000_000);
    expect(ghost.width).toBe(200);
    const after = JSON.stringify(project, (_, value: unknown) => (typeof value === 'bigint' ? value.toString() : value));
    expect(after).toBe(before);
  });

  it('并发意图可以叠加：两条幽灵态同时可见（不同片段）', () => {
    const intents: PendingIntent[] = [
      anchorIntent('i-1', 'clip-c', 'track-seq', { clipId: 'clip-a', before: true, fallbackAnchor: '' }),
      anchorIntent('i-2', 'clip-a', 'track-seq', { clipId: '', before: false, fallbackAnchor: '' }),
    ];
    const layout = computeTimelineLayout(project, intents, { pxPerSecond: 100, scrollLeftPx: 0 });
    const row = at(layout.rows, 0, '序列轨');
    expect(row.ghosts.map((ghost) => ghost.clipId).sort()).toEqual(['clip-a', 'clip-c']);
    // 不变量：任意两条幽灵态的起点都不相同（同一顺序不能有两个片段重叠在 0）
    const starts = row.ghosts.map((ghost) => ghost.startMicros);
    expect(new Set(starts).size).toBe(starts.length);
  });

  it('时间型轨道的意图用绝对起点，跨轨时标记 crossTrack', () => {
    const intents: PendingIntent[] = [timedIntent('i-1', 'clip-a', 'track-time', fromMicros(1_000_000))];
    const layout = computeTimelineLayout(project, intents, { pxPerSecond: 100, scrollLeftPx: 0 });
    const timeRow = layout.tracksById.get('track-time');
    expect(timeRow?.ghosts).toHaveLength(1);
    const ghost = at(timeRow?.ghosts ?? [], 0, '跨轨幽灵态');
    expect(ghost.crossTrack).toBe(true);
    expect(ghost.startMicros).toBe(1_000_000);
    expect(ghost.x).toBe(100);
  });

  it('锚点指向已被并发删除的片段（无 fallback）→ 仍出幽灵态 + anchor_unresolved，绝不静默丢弃', async () => {
    const intents: PendingIntent[] = [
      anchorIntent('i-1', 'clip-c', 'track-seq', { clipId: 'clip-gone', before: true, fallbackAnchor: '' }),
    ];
    const layout = computeTimelineLayout(project, intents, { pxPerSecond: 100, scrollLeftPx: 0 });
    expect(issueCodes(layout.issues)).toContain('anchor_unresolved');

    // ⚠️ 这条用例曾断言 `startMicros === 0`，并注释说「anchor.clipId 是空串」——
    // 但夹具里传的是 `'clip-gone'`（非空）。注释与夹具自相矛盾，
    // 而实现是对的：非空且找不到目标 → 追加到轨道尾部。
    // 那条断言在写下时从未被执行过（前端测试在阶段 0 没跑起来），
    // 现在按**实现所依据的契约**（layout.ts `resolveAnchorIndex`）修正。
    //
    // 本用例真正要守的不变量是**「绝不静默丢弃」**：锚点失效时幽灵态仍然存在，
    // 只是位置退回尾部，并且必须留下可见诊断。
    const ghost = at(at(layout.rows, 0, '序列轨').ghosts, 0, '幽灵态条目');
    // 摘下待移动的 clip-c 后剩 a、b 各 2 秒 → 追加到 4 秒。
    expect(ghost.startMicros).toBe(4_000_000);

    // 诊断必须能被转成用户可见的提示（§1.2 可见化），而不是只躺在 issues 里。
    const { layoutIssueToNotice } = await import('./layout');
    const notice = layout.issues
      .filter((issue) => issue.code === 'anchor_unresolved')
      .map((issue, index) => layoutIssueToNotice(issue, index))[0];
    expect(notice).toBeDefined();
    expect(notice?.rule).toBe('ui_layout_anchor_unresolved');
    // 提示必须点名失效的那个锚点，否则用户无法判断是哪次操作出了问题。
    expect(notice?.message).toContain('clip-gone');
  });

  it('锚点指向非空但不存在的片段 → 退回尾部并给出 anchor_unresolved（并发删除的常见情形）', () => {
    const intents: PendingIntent[] = [
      anchorIntent('i-1', 'clip-c', 'track-seq', { clipId: 'clip-gone', before: true, fallbackAnchor: 'clip-a' }),
    ];
    const layout = computeTimelineLayout(project, intents, { pxPerSecond: 100, scrollLeftPx: 0 });
    expect(issueCodes(layout.issues)).toContain('anchor_unresolved');
    const ghost = at(at(layout.rows, 0, '序列轨').ghosts, 0, '幽灵态条目');
    // 退回尾部：先摘掉待移动的 clip-c，剩下 a, b（各 2 秒）→ c 追加到 4 秒。
    expect(ghost.startMicros).toBe(4_000_000);
  });

  it('意图引用不存在的片段/轨道都必须产生诊断（绝不静默）', () => {
    const intents: PendingIntent[] = [
      anchorIntent('i-1', 'clip-nope', 'track-seq', { clipId: '', before: false, fallbackAnchor: '' }),
      timedIntent('i-2', 'clip-a', 'track-nope', ZERO),
    ];
    const layout = computeTimelineLayout(project, intents, { pxPerSecond: 100, scrollLeftPx: 0 });
    expect(issueCodes(layout.issues)).toContain('clip_unknown');
    expect(issueCodes(layout.issues)).toContain('track_unknown_for_pending');
  });

  it('序列型轨道收到「绝对起点」意图时给出语义冲突诊断，并按锚点语义预览', () => {
    const intents: PendingIntent[] = [timedIntent('i-1', 'clip-c', 'track-seq', fromMicros(123))];
    const layout = computeTimelineLayout(project, intents, { pxPerSecond: 100, scrollLeftPx: 0 });
    expect(issueCodes(layout.issues)).toContain('start_missing');
    expect(at(layout.rows, 0, '序列轨').ghosts).toHaveLength(1);
  });
});

// ---------------------------------------------------------------------------
// 4) derived 缺失的兜底：报错而不是猜
// ---------------------------------------------------------------------------

describe('layout · derived 缺失兜底（不猜位置）', () => {
  const project = makeFixtureProject([
    makeFixtureClip({ clipId: 'clip-ok', trackId: 'track-seq', duration: S2, derivedStart: ZERO }),
    makeFixtureClip({ clipId: 'clip-noderived', trackId: 'track-seq', duration: S2, withDerived: false }),
  ]);

  it('缺 derived 的序列型片段被跳过渲染，并产生 derived_missing 诊断（位置绝不落到 0）', () => {
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 100, scrollLeftPx: 0 });
    const row = at(layout.rows, 0, '序列轨');
    expect(row.clips.map((entry) => entry.clipId)).toEqual(['clip-ok']);
    expect(issueCodes(layout.issues)).toContain('derived_missing');
    const issue = layout.issues.find((item) => item.code === 'derived_missing');
    expect(issue?.clipId).toBe('clip-noderived');
    expect(issue?.message).toContain('不猜位置');
  });

  it('被跳过的片段不影响其他片段的位置（不产生「补位」假象）', () => {
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 100, scrollLeftPx: 0 });
    const row = at(layout.rows, 0, '序列轨');
    expect(at(row.clips, 0, '唯一可见片段').startMicros).toBe(0);
  });

  it('时长 ≤ 0 的片段产生 duration_invalid 诊断并跳过（零时长在模型里非法，由修复器补 1 帧）', () => {
    const project2 = makeFixtureProject([
      makeFixtureClip({ clipId: 'clip-zero', trackId: 'track-seq', duration: ZERO, derivedStart: ZERO }),
    ]);
    const layout = computeTimelineLayout(project2, [], { pxPerSecond: 100, scrollLeftPx: 0 });
    expect(issueCodes(layout.issues)).toContain('duration_invalid');
    expect(at(layout.rows, 0, '序列轨').clips).toEqual([]);
  });

  it('layoutIssueToNotice 把布局诊断转成可见化提示（规则名带 ui_layout_ 前缀）', async () => {
    const { layoutIssueToNotice } = await import('./layout');
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 100, scrollLeftPx: 0 });
    const first = at(layout.issues, 0, '第一条诊断');
    const notice = layoutIssueToNotice(first, 0);
    expect(notice.rule).toBe('ui_layout_derived_missing');
    expect(notice.message).toBe(first.message);
    expect(notice.opId.clock.actor).toBe('ui:local-layout');
  });
});

// ---------------------------------------------------------------------------
// 5) 缩放 / 滚动 / 像素换算
// ---------------------------------------------------------------------------

describe('layout · 缩放与滚动偏移', () => {
  const project = makeFixtureProject([
    makeFixtureClip({ clipId: 'clip-a', trackId: 'track-seq', duration: S2, derivedStart: ZERO }),
    makeFixtureClip({ clipId: 'clip-b', trackId: 'track-seq', duration: S2, derivedStart: add(S2, S2) }),
  ]);

  it('x = 微秒→像素 - 滚动偏移；width 只受缩放影响', () => {
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 100, scrollLeftPx: 150 });
    const row = at(layout.rows, 0, '序列轨');
    // a: 0px - 150 = -150（滚出左边，仍然要给坐标，由容器裁剪）
    expect(at(row.clips, 0, 'clip-a').x).toBe(-150);
    // b: 4 秒 = 400px - 150 = 250
    expect(at(row.clips, 1, 'clip-b').x).toBe(250);
    expect(at(row.clips, 1, 'clip-b').width).toBe(200);
    expect(layout.scrollLeftPx).toBe(150);
  });

  it('缩放翻倍 → 宽度与 x 同步翻倍', () => {
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 200, scrollLeftPx: 0 });
    const row = at(layout.rows, 0, '序列轨');
    expect(at(row.clips, 1, 'clip-b').x).toBe(800);
    expect(at(row.clips, 1, 'clip-b').width).toBe(400);
  });

  it('极短片段仍保底可点（MIN_CLIP_WIDTH_PX）', () => {
    const project2 = makeFixtureProject([
      makeFixtureClip({ clipId: 'clip-tiny', trackId: 'track-seq', duration: fromMicros(100), derivedStart: ZERO }),
    ]);
    const layout = computeTimelineLayout(project2, [], { pxPerSecond: 1, scrollLeftPx: 0 });
    expect(at(at(layout.rows, 0, '序列轨').clips, 0, 'clip-tiny').width).toBe(MIN_CLIP_WIDTH_PX);
  });

  it('contentWidthPx 覆盖最右片段并保留尾部留白', () => {
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 100, scrollLeftPx: 0 });
    // clip-b 起点 4 秒、宽 200px → 右端 600，加尾部留白 240
    expect(layout.contentWidthPx).toBe(840);
  });

  it('默认缩放为 DEFAULT_PX_PER_SECOND，且 options 可省略', () => {
    const layout = computeTimelineLayout(project);
    expect(layout.pxPerSecond).toBe(DEFAULT_PX_PER_SECOND);
    expect(microsToPx(1_000_000, DEFAULT_PX_PER_SECOND)).toBe(DEFAULT_PX_PER_SECOND);
  });

  it('像素 ↔ 微秒换算向零截断，且 microsToRational 拒绝非整数微秒', () => {
    expect(pxToMicros(100, 100)).toBe(1_000_000);
    expect(pxToMicros(-1, 100)).toBe(-10_000);
    expect(pxToMicros(0.5, 100)).toBe(5_000);
    expect(microsToRational(1_000_000)).toEqual({ num: 1_000_000n, den: 1n });
    expect(() => microsToRational(1.5)).toThrow();
  });

  it('frameRate 原样透出（布局不参与时基换算，换算交给 rational）', () => {
    const layout = computeTimelineLayout(project, [], { pxPerSecond: 100, scrollLeftPx: 0 });
    // 单位是帧/秒：29.97fps ⇒ 30000/1001，而不是 1001/30000。
    expect(layout.frameRate).toEqual({ num: 30_000n, den: 1001n });
  });
});
