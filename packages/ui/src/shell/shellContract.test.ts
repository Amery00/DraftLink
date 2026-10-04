/**
 * 命令契约表自身的判据（G-88）。
 *
 * 表在 `shellContract.ts`，而"表与真实发出的东西是否一致"由这里判：
 * 造假桥记录 `invoke` 的实参，再与表逐键比 —— 表是**声明**，实参是**事实**，
 * 两者漂移的表现是"改了一处、另一处还在说旧话"（B-75 那一族）。
 *
 * 至于"表的键名与 `ipc.rs` 的形参名是否一致"，那要跨语言读 Rust 源码，
 * 由 [`scripts/check-ui-shell-contract.mjs`](../../../../scripts/check-ui-shell-contract.mjs) 判；
 * Rust 侧那一半（真实派发认不认这些键）由
 * `apps/desktop/src-tauri/tests/ipc_invoke_contract.rs` 判。三处合起来才是完整的一条。
 */

import { describe, expect, it } from 'vitest';
import {
  SHELL_COMMANDS,
  deliverAnchorCopyArgs,
  removeEffectIntentArgs,
  setEffectIntentArgs,
} from './shellContract';
import { createShellBridge } from '../effects/effectIntents';

/** 记录调用的假 `invoke`（与 `tauriHost.test.ts` 里那个同形，刻意不共用：
 * 两处的注入点不同 —— 那边注入的是宿主通道，这边注入的是桥本身）。 */
function recordingInvoke(): {
  readonly calls: readonly { readonly command: string; readonly args?: Record<string, unknown> }[];
  readonly invoke: (command: string, args?: Record<string, unknown>) => Promise<unknown>;
} {
  const calls: { command: string; args?: Record<string, unknown> }[] = [];
  const invoke = async (command: string, args?: Record<string, unknown>): Promise<unknown> => {
    calls.push(args === undefined ? { command } : { command, args });
    return '"ok"';
  };
  return { calls, invoke };
}

describe('SHELL_COMMANDS', () => {
  it('参数键就是实际发出去的那些键（表与事实逐键一致，顺序也一样）', () => {
    const annotateArgs = setEffectIntentArgs({
      intentId: 'i1',
      kind: 'transition',
      label: '淡入淡出',
      atUs: 1_250_000,
      durationUs: 0,
      trackHint: null,
    });
    expect(Object.keys(annotateArgs)).toStrictEqual([...SHELL_COMMANDS.annotate.args]);
    expect(Object.keys(removeEffectIntentArgs('i1'))).toStrictEqual([...SHELL_COMMANDS.remove.args]);
    expect(Object.keys(deliverAnchorCopyArgs('E:\\交付'))).toStrictEqual([
      ...SHELL_COMMANDS.deliverAnchors.args,
    ]);
    expect(SHELL_COMMANDS.list.args).toHaveLength(0);
  });

  it('四条命令都真的被桥用到（表里多一条没人调的命令，也是一种"承诺没人消费"）', async () => {
    const { calls, invoke } = recordingInvoke();
    const bridge = createShellBridge(invoke);
    await bridge.list();
    await bridge.annotate({
      intentId: 'i1',
      kind: 'blur',
      label: '',
      atSeconds: 0,
      durationSeconds: 0,
      trackHint: null,
    });
    await bridge.remove('i1');
    await bridge.deliverAnchors('E:\\交付');
    expect(calls.map((call) => call.command)).toStrictEqual([
      SHELL_COMMANDS.list.command,
      SHELL_COMMANDS.annotate.command,
      SHELL_COMMANDS.remove.command,
      SHELL_COMMANDS.deliverAnchors.command,
    ]);
    // 而且发出去的键就是表里写的那个（`destDir`，不是 `dest_dir`）。
    expect(calls.at(-1)?.args).toStrictEqual(deliverAnchorCopyArgs('E:\\交付'));
  });

  it('键名必须是 camelCase（Tauri v2 只认形参名的 lowerCamelCase：`at_us` 会被拒）', () => {
    const allKeys = [
      ...SHELL_COMMANDS.list.args,
      ...SHELL_COMMANDS.annotate.args,
      ...SHELL_COMMANDS.remove.args,
      ...SHELL_COMMANDS.deliverAnchors.args,
    ];
    for (const key of allKeys) {
      expect(key, `参数键 \`${key}\` 含下划线 —— Tauri 只认 camelCase`).not.toContain('_');
    }
  });

  it('命令名不重复，且都不是空串', () => {
    const names = [
      SHELL_COMMANDS.list.command,
      SHELL_COMMANDS.annotate.command,
      SHELL_COMMANDS.remove.command,
      SHELL_COMMANDS.deliverAnchors.command,
    ];
    for (const name of names) {
      expect(name.length).toBeGreaterThan(0);
    }
    expect(new Set(names).size).toBe(names.length);
  });
});
