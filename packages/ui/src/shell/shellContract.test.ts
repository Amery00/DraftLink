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
  applyOpArgs,
  deliverAnchorCopyArgs,
  removeCommentArgs,
  removeEffectIntentArgs,
  moveClipArgs,
  setCommentArgs,
  setEffectIntentArgs,
  setTrackOwnerArgs,
} from './shellContract';
import { createShellBridge } from '../effects/effectIntents';
import { createCommentBridge } from '../comments/commentModel';
import { createGovernanceBridge } from './governance';
import { createTimelineBridge } from './timelineView';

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
    // 批注那三条（第 87 轮）：参数键同一条纪律 —— 表是声明，构造函数是事实。
    expect(
      Object.keys(
        setCommentArgs({
          commentId: 'c1',
          text: '这里再留半秒',
          atUs: 1_250_000,
          durationUs: 0,
          clipId: null,
          resolved: false,
        }),
      ),
    ).toStrictEqual([...SHELL_COMMANDS.comment.args]);
    expect(Object.keys(removeCommentArgs('c1'))).toStrictEqual([
      ...SHELL_COMMANDS.removeComment.args,
    ]);
    expect(SHELL_COMMANDS.listComments.args).toHaveLength(0);
    // 第 89 轮：时间线快照 / 段落归属 / 应用 op
    expect(SHELL_COMMANDS.timelineSnapshot.args).toHaveLength(0);
    expect(Object.keys(setTrackOwnerArgs('track-video-1', '小李'))).toStrictEqual([
      ...SHELL_COMMANDS.setTrackOwner.args,
    ]);
    expect(Object.keys(applyOpArgs('{"op":"x"}'))).toStrictEqual([...SHELL_COMMANDS.applyOp.args]);
    // 第 90 轮：移动的落点是**二选一**，但五个键始终都在（混用由外壳拒绝）。
    expect(
      Object.keys(
        moveClipArgs('c1', 'track-video-1', { anchorClipId: 'c2', anchorBefore: true }),
      ),
    ).toStrictEqual([...SHELL_COMMANDS.moveClip.args]);
    expect(
      Object.keys(moveClipArgs('a1', 'track-audio-1', { toStartUs: 1_500_000 })),
    ).toStrictEqual([...SHELL_COMMANDS.moveClip.args]);
  });

  it('十四条命令都真的被桥用到（表里多一条没人调的命令，也是一种"承诺没人消费"）', async () => {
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
    // 批注走的是**另一个桥**（两种 op 的权限与投影边界不同，刻意不合成一个接口）。
    const commentBridge = createCommentBridge(invoke);
    await commentBridge.listComments();
    await commentBridge.comment({
      commentId: 'c1',
      text: '这里再留半秒',
      atUs: 0,
      durationUs: 0,
      clipId: null,
      resolved: false,
    });
    await commentBridge.removeComment('c1');
    // 治理桥（第 88 轮）：三条都不带参数。
    const governanceBridge = createGovernanceBridge(invoke);
    await governanceBridge.state();
    await governanceBridge.openPresentation();
    await governanceBridge.closePresentation();
    // 时间线桥（第 89 轮）：读快照 / 设置段落归属 / 应用 op。
    const timelineBridge = createTimelineBridge(invoke);
    await timelineBridge.snapshot();
    const ownerOp = await timelineBridge.setTrackOwner('track-video-1', '小李');
    await timelineBridge.applyOp(ownerOp);
    // 移动（第 90 轮 / G-99）：拖动/键盘编辑的提交命令。
    await timelineBridge.moveClip('c1', 'track-video-1', {
      kind: 'sequence_anchor',
      trackId: 'track-video-1',
      anchor: { clipId: '', before: true, fallbackAnchor: '' },
    });
    expect(calls.map((call) => call.command)).toStrictEqual([
      SHELL_COMMANDS.list.command,
      SHELL_COMMANDS.annotate.command,
      SHELL_COMMANDS.remove.command,
      SHELL_COMMANDS.deliverAnchors.command,
      SHELL_COMMANDS.listComments.command,
      SHELL_COMMANDS.comment.command,
      SHELL_COMMANDS.removeComment.command,
      SHELL_COMMANDS.governanceState.command,
      SHELL_COMMANDS.openPresentation.command,
      SHELL_COMMANDS.closePresentation.command,
      SHELL_COMMANDS.timelineSnapshot.command,
      SHELL_COMMANDS.setTrackOwner.command,
      SHELL_COMMANDS.applyOp.command,
      SHELL_COMMANDS.moveClip.command,
    ]);
    // 而且发出去的键就是表里写的那个（`destDir`，不是 `dest_dir`）。
    expect(calls.at(3)?.args).toStrictEqual(deliverAnchorCopyArgs('E:\\交付'));
  });

  it('键名必须是 camelCase（Tauri v2 只认形参名的 lowerCamelCase：`at_us` 会被拒）', () => {
    const allKeys = [
      ...SHELL_COMMANDS.list.args,
      ...SHELL_COMMANDS.annotate.args,
      ...SHELL_COMMANDS.remove.args,
      ...SHELL_COMMANDS.deliverAnchors.args,
      ...SHELL_COMMANDS.listComments.args,
      ...SHELL_COMMANDS.comment.args,
      ...SHELL_COMMANDS.removeComment.args,
      ...SHELL_COMMANDS.governanceState.args,
      ...SHELL_COMMANDS.openPresentation.args,
      ...SHELL_COMMANDS.closePresentation.args,
      ...SHELL_COMMANDS.timelineSnapshot.args,
      ...SHELL_COMMANDS.setTrackOwner.args,
      ...SHELL_COMMANDS.applyOp.args,
      ...SHELL_COMMANDS.moveClip.args,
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
      SHELL_COMMANDS.listComments.command,
      SHELL_COMMANDS.comment.command,
      SHELL_COMMANDS.removeComment.command,
      SHELL_COMMANDS.governanceState.command,
      SHELL_COMMANDS.openPresentation.command,
      SHELL_COMMANDS.closePresentation.command,
      SHELL_COMMANDS.timelineSnapshot.command,
      SHELL_COMMANDS.setTrackOwner.command,
      SHELL_COMMANDS.applyOp.command,
      SHELL_COMMANDS.moveClip.command,
    ];
    for (const name of names) {
      expect(name.length).toBeGreaterThan(0);
    }
    expect(new Set(names).size).toBe(names.length);
  });
});
