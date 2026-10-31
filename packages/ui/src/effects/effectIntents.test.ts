/**
 * 效果意图展示层的判据（G-84）。
 *
 * 覆盖两件事：① **严格解析**（缺字段/自相矛盾必须报错，而不是显示 `undefined`）；
 * ② **提交逻辑**（成功给 op JSON；被拒给**外壳原话**的理由）。
 *
 * 没覆盖的（写清楚）：真实窗口里点一下（需要 GUI 与人，属 G-48/G-88）。
 */
import { describe, expect, it } from 'vitest';
import {
  createShellBridge,
  formatAt,
  groupByKind,
  parseEffectIntents,
  secondsToMicros,
  submitAnnotation,
} from './effectIntents';
import type { EffectIntentDraft, ShellBridge } from './effectIntents';

const oneIntent = {
  count: 1,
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
  ],
};

describe('parseEffectIntents', () => {
  it('逐字段读出来，并把 moment_extended 与 track_hint 原样带上', () => {
    const parsed = parseEffectIntents(JSON.stringify(oneIntent));
    expect(parsed.count).toBe(1);
    expect(parsed.intents[0]?.intentId).toBe('i1');
    expect(parsed.intents[0]?.momentExtended).toBe(true);
    expect(parsed.intents[0]?.trackHint).toBeNull();
    expect(parsed.intents[0]?.draftSegmentName).toContain('淡入淡出');
  });

  it('缺字段必须报错（不许猜默认值）', () => {
    const broken = {
      count: 1,
      intents: [{ ...oneIntent.intents[0], draft_segment_name: undefined }],
    };
    expect(() => parseEffectIntents(JSON.stringify(broken))).toThrow(/draft_segment_name/);
  });

  it('类型不对必须报错', () => {
    const broken = {
      count: 1,
      intents: [{ ...oneIntent.intents[0], at_us: '1.25' }],
    };
    expect(() => parseEffectIntents(JSON.stringify(broken))).toThrow(/at_us/);
  });

  it('count 与条数不一致必须报错（两侧说的不是同一件事）', () => {
    const broken = { ...oneIntent, count: 2 };
    expect(() => parseEffectIntents(JSON.stringify(broken))).toThrow(/自相矛盾/);
  });

  it('不是 JSON、或压根不是对象，都要报错', () => {
    expect(() => parseEffectIntents('not json')).toThrow(/不是合法 JSON/);
    expect(() => parseEffectIntents('[]')).toThrow(/必须是一个对象/);
  });
});

describe('时间与分组', () => {
  it('毫秒对齐到三位，且不用区域设置（显示必须稳定）', () => {
    expect(formatAt(0)).toBe('@0.000s');
    expect(formatAt(1_250_000)).toBe('@1.250s');
    expect(formatAt(59_999_999)).toBe('@59.999s');
    expect(formatAt(-5)).toBe('@0.000s');
  });

  it('秒 → 整数微秒；荒谬输入必须报错', () => {
    expect(secondsToMicros(1.25)).toBe(1_250_000);
    expect(() => secondsToMicros(-1)).toThrow(/整数微秒/);
    expect(() => secondsToMicros(Number.POSITIVE_INFINITY)).toThrow(/整数微秒/);
  });

  it('按种类分组，顺序是"首次出现"的顺序', () => {
    const parsed = parseEffectIntents(
      JSON.stringify({
        count: 3,
        intents: [
          { ...oneIntent.intents[0], intent_id: 'a', kind: 'blur' },
          { ...oneIntent.intents[0], intent_id: 'b', kind: 'transition' },
          { ...oneIntent.intents[0], intent_id: 'c', kind: 'blur' },
        ],
      }),
    );
    const groups = groupByKind(parsed);
    expect(groups.map((group) => group.kind)).toEqual(['blur', 'transition']);
    expect(groups[0]?.items.map((item) => item.intentId)).toEqual(['a', 'c']);
  });
});

describe('submitAnnotation', () => {
  const draft: EffectIntentDraft = {
    intentId: 'i9',
    kind: 'transition',
    label: '这里来一个转场',
    atSeconds: 2.5,
    durationSeconds: 0,
    trackHint: null,
  };

  it('成功时把 op JSON 原样交回，并且 op **真的被应用**（G-98）', async () => {
    const applied: string[] = [];
    const bridge: ShellBridge = {
      list: async () => JSON.stringify(oneIntent),
      annotate: async (received) => {
        // 界面传下去的必须是**整数微秒**（浮点时间在本仓是禁止的）。
        expect(received.atSeconds).toBe(2.5);
        return '{"op":"ok"}';
      },
      remove: async () => '',
      // 交付锚（G-79）的入口与这些用例无关：假装"不该被调用"最诚实。
      deliverAnchors: async () => {
        throw new Error('这些用例不判交付 ⇒ 不该调用 deliverAnchors');
      },
      applyOp: async (opJson) => {
        // 应用这一步是 G-98 的承重接线：拿到 op 之后必须真的交给外壳。
        applied.push(opJson);
      },
    };
    const outcome = await submitAnnotation(bridge, draft);
    expect(outcome).toEqual({ ok: true, opJson: '{"op":"ok"}' });
    expect(applied).toStrictEqual(['{"op":"ok"}']);
  });

  it('空种类在本地就被拦下（远处报错的代价更大）', async () => {
    const bridge: ShellBridge = {
      list: async () => '',
      annotate: async () => {
        throw new Error('不该被调用');
      },
      remove: async () => '',
      // 交付锚（G-79）的入口与这些用例无关：假装"不该被调用"最诚实。
      deliverAnchors: async () => {
        throw new Error('这些用例不判交付 ⇒ 不该调用 deliverAnchors');
      },
      applyOp: async () => {
        throw new Error('这条用例走不到应用那一步 ⇒ 不该调用 applyOp');
      },
    };
    const outcome = await submitAnnotation(bridge, { ...draft, kind: '   ' });
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.reason).toContain('效果种类');
    }
  });

  it('被拒时把**外壳原话**带回来（界面不重新措辞）', async () => {
    const bridge: ShellBridge = {
      list: async () => '',
      annotate: async () => {
        throw new Error('效果师 没有「结构编辑」权限（设计文档 §7 的五角色矩阵）—— 你可以批注');
      },
      remove: async () => '',
      // 交付锚（G-79）的入口与这些用例无关：假装"不该被调用"最诚实。
      deliverAnchors: async () => {
        throw new Error('这些用例不判交付 ⇒ 不该调用 deliverAnchors');
      },
      applyOp: async () => {
        throw new Error('这条用例走不到应用那一步 ⇒ 不该调用 applyOp');
      },
    };
    const outcome = await submitAnnotation(bridge, draft);
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.reason).toContain('效果师');
      expect(outcome.reason).toContain('结构编辑');
    }
  });
});

describe('createShellBridge', () => {
  it('把界面输入的秒换算成整数微秒再交给 invoke（不让浮点进内核）', async () => {
    const calls: { command: string; args: Record<string, unknown> | undefined }[] = [];
    const bridge = createShellBridge(async (command, args) => {
      calls.push({ command, args });
      return '{}';
    });
    await bridge.annotate({
      intentId: 'i1',
      kind: 'blur',
      label: '',
      atSeconds: 1.25,
      durationSeconds: 0.5,
      trackHint: 'track-video-1',
    });
    expect(calls[0]?.command).toBe('build_set_effect_intent_op');
    expect(calls[0]?.args?.atUs).toBe(1_250_000);
    expect(calls[0]?.args?.durationUs).toBe(500_000);
    expect(calls[0]?.args?.trackId).toBe('track-video-1');
  });

  it('返回值不是文本时必须报错（否则后面 JSON.parse 会给出无关的错）', async () => {
    const bridge = createShellBridge(async () => 42);
    await expect(bridge.list()).rejects.toThrow(/必须是 JSON 文本/);
  });
});
