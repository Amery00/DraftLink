/**
 * 时间线视图的判据（第 89 轮：把 `derive_snapshot` 接进 UI）
 *
 * 分三层：
 * ① **解析器**：外壳快照的每个字段都要判（缺字段/类型不对/自相矛盾都报错，
 *    绝不"取个默认值凑合用" —— 那会让"这一屏画的是不是真数据"变成一句谁也答不准的话）；
 * ② **命令**：桥真的调了那三条命令，且参数键与契约表逐字一致；
 * ③ **写入**：设置段落归属必须"构造 → 应用"两步都真的发出去了（G-98 的承重接线）。
 */

import { describe, expect, it } from 'vitest';
import {
  createTimelineBridge,
  parseTimelineSnapshot,
  submitMove,
  submitTrackOwner,
} from './timelineView';
import type { TimelineBridge } from './timelineView';
import { SHELL_COMMANDS } from './shellContract';
import { fromMicros } from '../model/rational';

/** 一份最小但**完整**的快照（外壳 `derive_snapshot` 的真实形状）。 */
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
        { clip_id: 'c1', start: { num: 0, den: 1 }, duration: { num: 2_000_000, den: 1 }, revision: 7 },
        { clip_id: 'c2', start: { num: 2_000_000, den: 1 }, duration: { num: 1_000_000, den: 1 }, revision: 7 },
      ],
    },
    {
      track_id: 'track-audio-1',
      kind: 'TRACK_KIND_TIMED',
      index: 1,
      locked: true,
      owner_hint: '',
      spans: [],
    },
  ],
};

function parse(overrides: Record<string, unknown> = {}) {
  return parseTimelineSnapshot(JSON.stringify({ ...snapshot, ...overrides }));
}

function trackOf(index: number): Record<string, unknown> {
  const tracks = snapshot.tracks[index];
  if (tracks === undefined) {
    throw new Error(`夹具里没有第 ${index} 条轨道`);
  }
  return tracks;
}

describe('parseTimelineSnapshot', () => {
  it('正常快照 ⇒ 工程元数据 + 轨道 + 派生片段（位置只来自外壳）', () => {
    const view = parse();
    expect(view.project.projectId).toBe('proj-skeleton');
    expect(view.project.name).toBe('纵切骨架');
    expect(view.project.frameRate).toStrictEqual({ num: 30000n, den: 1001n });
    expect(view.pendingIntentCount).toBe(0);
    expect(view.project.tracks.map((track) => track.trackId)).toStrictEqual([
      'track-video-1',
      'track-audio-1',
    ]);
    expect(view.project.clips.map((clip) => clip.clipId)).toStrictEqual(['c1', 'c2']);
    // 片段的派生位置必须原样带上（前端不自己算时间）。
    expect(view.project.clips[1]?.derived?.start).toStrictEqual({ num: 2_000_000n, den: 1n });
    expect(view.project.clips[1]?.derived?.revision).toBe(7);
  });

  it('段落归属：非空 ⇒ ownerHint；空串 ⇒ **没有**归属（不画空徽章）', () => {
    const view = parse();
    expect(view.project.tracks[0]?.ownerHint).toBe('小李');
    expect(view.project.tracks[1]?.ownerHint).toBeUndefined();
  });

  it('不是合法 JSON ⇒ 报错（不返回一份空视图）', () => {
    expect(() => parseTimelineSnapshot('{')).toThrow(/不是合法 JSON/);
  });

  it('缺任何一块工程元数据 ⇒ 报错（顶栏会显示 undefined）', () => {
    for (const key of [
      'project_id',
      'project_name',
      'model_version',
      'resolution_width',
      'resolution_height',
      'color_space',
      'frame_rate',
    ]) {
      const broken: Record<string, unknown> = { ...snapshot };
      delete broken[key];
      expect(() => parseTimelineSnapshot(JSON.stringify(broken)), key).toThrow(new RegExp(key));
    }
  });

  it('帧率不是有理数 / den ≤ 0 ⇒ 报错（像素换算会用 NaN）', () => {
    expect(() => parse({ frame_rate: { num: 30 } })).toThrow(/den/);
    expect(() => parse({ frame_rate: { num: 30, den: 0 } })).toThrow(/den/);
    expect(() => parse({ frame_rate: { num: 30.5, den: 1 } })).toThrow(/num/);
  });

  it('轨道类型不在 proto 词表里 ⇒ 报错（Debug 形状变了会让类型判断静默失效）', () => {
    expect(() =>
      parse({
        tracks: [{ ...trackOf(0), kind: 'Sequence' }],
      }),
    ).toThrow(/只认 proto 词表/);
  });

  it('轨道 id 重复 ⇒ 报错（片段会挂错地方）', () => {
    expect(() =>
      parse({
        tracks: [
          { ...trackOf(0), spans: [] },
          { ...trackOf(1), track_id: 'track-video-1' },
        ],
      }),
    ).toThrow(/重复/);
  });

  it('缺 owner_hint ⇒ 报错（缺"有没有归属"这件事，界面会自己猜）', () => {
    const track: Record<string, unknown> = { ...trackOf(0) };
    delete track['owner_hint'];
    expect(() => parse({ tracks: [track] })).toThrow(/owner_hint/);
  });

  it('片段在两条轨道上重复出现 ⇒ 报错（会画两遍）', () => {
    expect(() =>
      parse({
        tracks: [
          trackOf(0),
          {
            ...trackOf(1),
            spans: [{ clip_id: 'c1', start: { num: 0, den: 1 }, duration: { num: 1, den: 1 }, revision: 1 }],
          },
        ],
      }),
    ).toThrow(/已经在别的区间里出现过/);
  });

  it('revision 是负数 ⇒ 报错（派生引擎版本不可能是负的）', () => {
    expect(() =>
      parse({
        tracks: [
          {
            ...trackOf(0),
            spans: [{ clip_id: 'c1', start: { num: 0, den: 1 }, duration: { num: 1, den: 1 }, revision: -1 }],
          },
        ],
      }),
    ).toThrow(/revision/);
  });

  it('空轨道数组是**合法**的空时间线（与"缺字段"必须分开）', () => {
    const view = parse({ tracks: [] });
    expect(view.project.tracks).toHaveLength(0);
    expect(view.project.clips).toHaveLength(0);
  });
});

describe('createTimelineBridge', () => {
  it('四条命令真的发得出去，且参数键与契约表逐字一致', async () => {
    const calls: { command: string; args: Record<string, unknown> | undefined }[] = [];
    const bridge = createTimelineBridge(async (command, args) => {
      calls.push({ command, args });
      return command === SHELL_COMMANDS.timelineSnapshot.command ? JSON.stringify(snapshot) : '"ok"';
    });
    await bridge.snapshot();
    const op = await bridge.setTrackOwner('track-video-1', '小李');
    expect(op).toBe('"ok"');
    // 序列型移动：给锚点。
    await bridge.moveClip('c1', 'track-video-1', {
      kind: 'sequence_anchor',
      trackId: 'track-video-1',
      anchor: { clipId: 'c2', before: true, fallbackAnchor: '' },
    });
    // 时间型移动：给起点（整数微秒）。
    await bridge.moveClip('a1', 'track-audio-1', {
      kind: 'timed_start',
      trackId: 'track-audio-1',
      start: fromMicros(1_500_000),
    });
    await bridge.applyOp('{"op":"x"}');

    expect(calls.map((call) => call.command)).toStrictEqual([
      SHELL_COMMANDS.timelineSnapshot.command,
      SHELL_COMMANDS.setTrackOwner.command,
      SHELL_COMMANDS.moveClip.command,
      SHELL_COMMANDS.moveClip.command,
      SHELL_COMMANDS.applyOp.command,
    ]);
    expect(calls[1]?.args).toStrictEqual({ trackId: 'track-video-1', ownerHint: '小李' });
    // 锚点那一半：起点必须是 null（混用会被外壳拒）。
    expect(calls[2]?.args).toStrictEqual({
      clipId: 'c1',
      toTrackId: 'track-video-1',
      toStartUs: null,
      anchorClipId: 'c2',
      anchorBefore: true,
    });
    // 起点那一半：锚点必须是 null。
    expect(calls[3]?.args).toStrictEqual({
      clipId: 'a1',
      toTrackId: 'track-audio-1',
      toStartUs: 1_500_000,
      anchorClipId: null,
      anchorBefore: null,
    });
    expect(calls[4]?.args).toStrictEqual({ op: '{"op":"x"}' });
  });

  it('返回值不是 JSON 文本 ⇒ 报错（否则下游会拿一个 undefined 去解析）', async () => {
    const bridge = createTimelineBridge(async () => 42);
    await expect(bridge.snapshot()).rejects.toThrow(/必须是 JSON 文本/);
  });
});

describe('submitMove', () => {
  function moveBridge(options: {
    readonly build?: () => Promise<string>;
    readonly apply?: () => Promise<void>;
  }): { readonly bridge: TimelineBridge; readonly calls: string[] } {
    const calls: string[] = [];
    const bridge: TimelineBridge = {
      snapshot: async () => JSON.stringify(snapshot),
      setTrackOwner: async () => '"op"',
      moveClip: async (clipId, toTrackId, placement) => {
        calls.push(`build:${clipId}->${toTrackId}:${placement.kind}`);
        return options.build === undefined ? '"move-op"' : options.build();
      },
      applyOp: async (opJson) => {
        calls.push(`apply:${opJson}`);
        if (options.apply !== undefined) {
          await options.apply();
        }
      },
    };
    return { bridge, calls };
  }

  it('**构造 → 应用**两步都必须发生（G-99：否则拖动只是幽灵态）', async () => {
    const { bridge, calls } = moveBridge({});
    const outcome = await submitMove(bridge, {
      clipId: 'c1',
      toTrackId: 'track-video-1',
      placement: {
        kind: 'sequence_anchor',
        trackId: 'track-video-1',
        anchor: { clipId: '', before: false, fallbackAnchor: '' },
      },
    });
    expect(outcome).toEqual({ ok: true });
    expect(calls).toStrictEqual(['build:c1->track-video-1:sequence_anchor', 'apply:"move-op"']);
  });

  it('外壳拒绝（例如混用语义）⇒ 理由原样传回；应用失败也算失败', async () => {
    const rejected = moveBridge({
      build: async () => {
        throw new Error('轨道 `track-video-1` 是**序列型**：只能给锚点，不能给绝对起点');
      },
    });
    const first = await submitMove(rejected.bridge, {
      clipId: 'c1',
      toTrackId: 'track-video-1',
      placement: { kind: 'timed_start', trackId: 'track-video-1', start: fromMicros(1_000_000) },
    });
    expect(first.ok).toBe(false);
    if (!first.ok) {
      expect(first.reason).toContain('序列型');
    }

    const applyFails = moveBridge({
      apply: async () => {
        throw new Error('apply_op 被拒：内核拒绝了该操作');
      },
    });
    const second = await submitMove(applyFails.bridge, {
      clipId: 'c1',
      toTrackId: 'track-video-1',
      placement: {
        kind: 'sequence_anchor',
        trackId: 'track-video-1',
        anchor: { clipId: '', before: true, fallbackAnchor: '' },
      },
    });
    expect(second.ok).toBe(false);
    if (!second.ok) {
      expect(second.reason).toContain('apply_op 被拒');
    }
  });

  it('没有片段 id ⇒ 本地拦下（不许发出一个空目标的 move op）', async () => {
    const { bridge, calls } = moveBridge({});
    const outcome = await submitMove(bridge, {
      clipId: '  ',
      toTrackId: 'track-video-1',
      placement: {
        kind: 'sequence_anchor',
        trackId: 'track-video-1',
        anchor: { clipId: '', before: true, fallbackAnchor: '' },
      },
    });
    expect(outcome.ok).toBe(false);
    expect(calls).toHaveLength(0);
  });
});

describe('submitTrackOwner', () => {
  function recordingBridge(options: {
    readonly build?: () => Promise<string>;
    readonly apply?: () => Promise<void>;
  }): { readonly bridge: TimelineBridge; readonly calls: string[] } {
    const calls: string[] = [];
    const bridge: TimelineBridge = {
      snapshot: async () => JSON.stringify(snapshot),
      setTrackOwner: async (trackId, ownerHint) => {
        calls.push(`build:${trackId}:${String(ownerHint)}`);
        return options.build === undefined ? '"op"' : options.build();
      },
      moveClip: async () => '"move-op"',
      applyOp: async (opJson) => {
        calls.push(`apply:${opJson}`);
        if (options.apply !== undefined) {
          await options.apply();
        }
      },
    };
    return { bridge, calls };
  }

  it('**构造 → 应用**两步都必须发生（G-98：只构造不应用 = 什么都没写）', async () => {
    const { bridge, calls } = recordingBridge({});
    const outcome = await submitTrackOwner(bridge, 'track-video-1', ' 小李 ');
    expect(outcome).toEqual({ ok: true });
    expect(calls).toStrictEqual(['build:track-video-1:小李', 'apply:"op"']);
  });

  it('空名字 ⇒ 传 null（清除归属由外壳那一条规则归一）', async () => {
    const { bridge, calls } = recordingBridge({});
    await submitTrackOwner(bridge, 'track-video-1', '   ');
    expect(calls[0]).toBe('build:track-video-1:null');
  });

  it('没选轨道 ⇒ 本地拦下（不许把归属写到空 id 上）', async () => {
    const { bridge, calls } = recordingBridge({});
    const outcome = await submitTrackOwner(bridge, '  ', '小李');
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.reason).toContain('轨道');
    }
    expect(calls).toHaveLength(0);
  });

  it('外壳拒绝 ⇒ 理由原样传回；应用失败 ⇒ 也算失败（不许报成功）', async () => {
    const rejected = recordingBridge({
      build: async () => {
        throw new Error('观众 没有「结构编辑」权限');
      },
    });
    const first = await submitTrackOwner(rejected.bridge, 'track-video-1', '小李');
    expect(first.ok).toBe(false);
    if (!first.ok) {
      expect(first.reason).toContain('结构编辑');
    }

    const applyFails = recordingBridge({
      apply: async () => {
        throw new Error('apply_op 被拒：内核拒绝了该操作');
      },
    });
    const second = await submitTrackOwner(applyFails.bridge, 'track-video-1', '小李');
    expect(second.ok).toBe(false);
    if (!second.ok) {
      expect(second.reason).toContain('apply_op 被拒');
    }
  });
});
