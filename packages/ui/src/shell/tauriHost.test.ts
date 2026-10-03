/**
 * 宿主接线与拒绝理由归一化的判据（G-88）。
 *
 * # 这一份判据为什么值得存在
 *
 * G-88 的原话是"前端与外壳之间没有桥"。桥写出来之后，**唯一**证明它真的通的方式是把
 * `@tauri-apps/api` 的 `invoke` 真的跑一遍 —— 因此这里在 `node` 里**装一个假的
 * `window.__TAURI_INTERNALS__`**，让真库里那句
 * `window.__TAURI_INTERNALS__.invoke(cmd, args, options)` 落到我们的记录器上。
 *
 * 这样做的代价与收益都很清楚：
 * - 收益：**探测与库是耦合的**这件事由执行证明（探测读的正是库真正用的那个全局），
 *   而不是靠一句注释。将来库换了全局名，这里会当场红。
 * - 代价：判据依赖 `@tauri-apps/api` 的内部实现细节（那个全局名）。这是**愿意付**的代价 ——
 *   换了名字就该有人来看一眼，而不是让"真实窗口里点一下"变成第一次发现它的场合。
 */

import { afterEach, describe, expect, it } from 'vitest';
import { NO_REASON, normalizeRejection, openShellBridge, probeHost } from './tauriHost';
import { SHELL_COMMANDS } from './shellContract';
import { submitAnnotation } from '../effects/effectIntents';
import type { EffectIntentDraft } from '../effects/effectIntents';

interface Recorded {
  readonly command: string;
  readonly args: Record<string, unknown> | undefined;
}

/** 假的 IPC 通道：记录每一次调用，并按 `respond` 给出返回值（或抛出）。 */
function recordingChannel(respond: (command: string) => unknown): {
  readonly calls: Recorded[];
  readonly invoke: (command: string, args?: Record<string, unknown>) => Promise<unknown>;
} {
  const calls: Recorded[] = [];
  const invoke = async (command: string, args?: Record<string, unknown>): Promise<unknown> => {
    calls.push({ command, args });
    return respond(command);
  };
  return { calls, invoke };
}

/** 装一个"看起来像 Tauri 窗口"的全局（只有这一条通道）。 */
function installFakeWindow(scope: unknown): void {
  (globalThis as { window?: unknown }).window = scope;
}

afterEach(() => {
  delete (globalThis as { window?: unknown }).window;
});

describe('probeHost', () => {
  it('有 IPC 通道 ⇒ 认得这是外壳', () => {
    const probe = probeHost({ __TAURI_INTERNALS__: { invoke: () => undefined } });
    expect(probe.kind).toBe('shell');
  });

  it('通道存在但 invoke 不是函数 ⇒ 仍然算"不在外壳里"（不能拿一个坏的通道去调）', () => {
    expect(probeHost({ __TAURI_INTERNALS__: {} }).kind).toBe('browser');
    expect(probeHost({ __TAURI_INTERNALS__: { invoke: 'not-a-function' } }).kind).toBe('browser');
  });

  it('不在外壳里时给出一句人话（点名缺的是哪个通道），而不是一个空对象', () => {
    for (const scope of [{}, undefined, null, 42, { isTauri: true }]) {
      const probe = probeHost(scope);
      expect(probe.kind).toBe('browser');
      if (probe.kind === 'browser') {
        expect(probe.why).toContain('__TAURI_INTERNALS__');
        expect(probe.why.length).toBeGreaterThan(20);
      }
    }
  });

  it('**刻意不认 `isTauri`**：那个标记在而通道不在时，调下去就是一次崩溃', () => {
    // `@tauri-apps/api` 的 `isTauri()` 读的是 `(globalThis||window).isTauri`，
    // 而 `invoke()` 读的是 `window.__TAURI_INTERNALS__.invoke` —— 两者不是同一件事。
    // 我们探的是**能调用的那个**，所以这里必须是 browser。
    expect(probeHost({ isTauri: true }).kind).toBe('browser');
  });
});

describe('openShellBridge', () => {
  it('不在外壳里 ⇒ 明确说"拿不到桥"，而不是给一个坏掉的桥', () => {
    const opening = openShellBridge({});
    expect(opening.ok).toBe(false);
    if (!opening.ok) {
      expect(opening.reason).toContain('__TAURI_INTERNALS__');
    }
  });

  it('在外壳里 ⇒ 真库的 invoke 落到那条通道上，命令名与参数键逐个对得上', async () => {
    const { calls, invoke } = recordingChannel((command) =>
      command === SHELL_COMMANDS.annotate.command ? '{"op":"set-effect-intent"}' : '"ok"',
    );
    installFakeWindow({ __TAURI_INTERNALS__: { invoke } });

    const opening = openShellBridge();
    expect(opening.ok).toBe(true);
    if (!opening.ok) {
      return;
    }
    const draft: EffectIntentDraft = {
      intentId: 'intent-1',
      kind: 'transition',
      label: '淡入淡出',
      atSeconds: 1.25,
      durationSeconds: 0.5,
      trackHint: 'track-video-1',
    };
    const opJson = await opening.bridge.annotate(draft);
    expect(opJson).toBe('{"op":"set-effect-intent"}');
    expect(calls).toHaveLength(1);
    const first = calls[0];
    expect(first?.command).toBe('build_set_effect_intent_op');
    // **秒 → 整数微秒**发生在桥的边界上（界面给人看秒，线路上是微秒）。
    expect(first?.args).toStrictEqual({
      intentId: 'intent-1',
      kind: 'transition',
      label: '淡入淡出',
      atUs: 1_250_000,
      durationUs: 500_000,
      trackId: 'track-video-1',
    });
  });

  it('三条命令都真的发得出去（清单 / 标注 / 删除），且与契约表逐字一致', async () => {
    const { calls, invoke } = recordingChannel(() => '"ok"');
    installFakeWindow({ __TAURI_INTERNALS__: { invoke } });
    const opening = openShellBridge();
    expect(opening.ok).toBe(true);
    if (!opening.ok) {
      return;
    }
    await opening.bridge.list();
    await opening.bridge.remove('intent-9');
    expect(calls.map((call) => call.command)).toStrictEqual([
      SHELL_COMMANDS.list.command,
      SHELL_COMMANDS.remove.command,
    ]);
    expect(calls[1]?.args).toStrictEqual({ intentId: 'intent-9' });
  });
});

describe('normalizeRejection', () => {
  it('字符串（外壳今天的真实形态：`Result<T, String>`）**原样**保留', () => {
    expect(normalizeRejection('效果师 没有「结构编辑」权限：你可以批注')).toBe(
      '效果师 没有「结构编辑」权限：你可以批注',
    );
  });

  it('Error / 带 message 的对象 ⇒ 用 message', () => {
    expect(normalizeRejection(new Error('被拒了'))).toBe('被拒了');
    expect(normalizeRejection({ message: '被拒了' })).toBe('被拒了');
  });

  it('对象 ⇒ 序列化成 JSON（不许变成 `[object Object]`）', () => {
    const text = normalizeRejection({ code: 403, reason: 'no-capability' });
    expect(text).toContain('no-capability');
    expect(text).not.toContain('[object Object]');
  });

  it('**没有理由**也算缺陷：给出点名"外壳没给理由"的那句话，而不是空字符串', () => {
    for (const error of ['', '   ', {}, null, undefined, new Error('')]) {
      expect(normalizeRejection(error)).toBe(NO_REASON);
    }
  });

  it('拒绝值经过桥之后仍然是那句话（界面显示的就是外壳说的）', async () => {
    const { invoke } = recordingChannel(() => {
      throw '权限不足：效果师不能标注效果意图';
    });
    installFakeWindow({ __TAURI_INTERNALS__: { invoke } });
    const opening = openShellBridge();
    expect(opening.ok).toBe(true);
    if (!opening.ok) {
      return;
    }
    const outcome = await submitAnnotation(opening.bridge, {
      intentId: 'i1',
      kind: 'blur',
      label: '模糊',
      atSeconds: 0,
      durationSeconds: 0,
      trackHint: null,
    });
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.reason).toBe('权限不足：效果师不能标注效果意图');
    }
  });
});
