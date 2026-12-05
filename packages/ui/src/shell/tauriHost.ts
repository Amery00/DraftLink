/**
 * 宿主接线：把**真正的** Tauri `invoke` 接到 [`ShellBridge`] 上（G-88 / WS5）。
 *
 * # 这一层为什么存在（而不是让面板直接 `invoke`）
 *
 * ① **面板要能在 vitest 里被完整判据覆盖**：`packages/ui` 的测试环境是 `node`（没有 DOM、
 *    没有 webview），因此"真实调用"必须是一个**可注入**的接口 —— 面板只认
 *    [`ShellBridge`]，本文件负责把它接到外壳上。这条分层在 G-84 就定下了，
 *    本文件是欠着的那一跳（G-88）。
 * ② **"不在外壳里"必须是一句看得懂的话，而不是一次崩溃**：`@tauri-apps/api` 的
 *    `invoke` 在普通浏览器里会抛 `Cannot read properties of undefined` 这类东西，
 *    而这类报错读起来像"代码坏了"而不是"你打开的方式不对"。因此这里先**探测**，
 *    探不到就返回一句**人话**（并且面板把它显示出来）。
 * ③ **拒绝理由必须原样到达界面**：外壳的命令签名是 `Result<T, String>`
 *    （见 `apps/desktop/src-tauri/src/ipc.rs` 的 `IpcResult`），因此拒绝值是一个**字符串**；
 *    但若某天它变成一个对象，`String(error)` 会给出 `[object Object]` ——
 *    那比没有理由更糟（G-86 已经为"理由被一句无关的话盖掉"付过一次代价）。
 *    所以这里**统一归一**成一句非空的话。
 */

import { invoke } from '@tauri-apps/api/core';
import { createShellBridge } from '../effects/effectIntents';
import type { InvokeFn, ShellBridge } from '../effects/effectIntents';
import { createCommentBridge } from '../comments/commentModel';
import type { CommentBridge } from '../comments/commentModel';
import { createGovernanceBridge } from './governance';
import type { GovernanceBridge } from './governance';
import { createTimelineBridge } from './timelineView';
import type { TimelineBridge } from './timelineView';
import { createCollaboratorsBridge } from './collaborators';
import type { CollaboratorsBridge } from './collaborators';

/**
 * 探测宿主所需的最小接口面。
 *
 * 它**刻意**只声明我们真正读的那一个字段：`@tauri-apps/api@2.11.1` 的 `invoke` 实现是
 * `window.__TAURI_INTERNALS__.invoke(cmd, args, options)`（本包的判据会读安装好的
 * `core.cjs` 原文核对这一点），因此"能不能调用外壳"的**准确**判据就是
 * "这个通道在不在"，而不是版本号或 `isTauri` 之类的间接标记。
 */
export interface HostScope {
  readonly __TAURI_INTERNALS__?: { readonly invoke?: unknown } | undefined;
}

/** 宿主的两种形态。两种都要能说清"为什么"。 */
export type HostProbe =
  | { readonly kind: 'shell'; readonly why: string }
  | { readonly kind: 'browser'; readonly why: string };

/** 探测宿主：在 DraftLink 桌面窗口里，还是在一个普通浏览器/测试进程里。 */
export function probeHost(scope: unknown): HostProbe {
  const channel = readInvokeChannel(scope);
  if (channel !== null) {
    return { kind: 'shell', why: 'DraftLink 桌面外壳（IPC 通道可用）' };
  }
  return {
    kind: 'browser',
    why:
      '当前页面拿不到外壳 IPC 通道（window.__TAURI_INTERNALS__ 不存在）：' +
      '效果意图面板必须由 DraftLink 桌面外壳加载。浏览器里预览时它只显示这句话，' +
      '不会假装"还没有任何效果意图"。',
  };
}

/** 打开外壳桥的结果：要么拿到桥（并带上"凭什么认为在外壳里"），要么拿到**为什么拿不到**。 */
export type BridgeOpening =
  | { readonly ok: true; readonly why: string; readonly bridge: ShellBridge }
  | { readonly ok: false; readonly reason: string };

/**
 * 打开外壳桥。
 *
 * `scope` 默认取当前窗口 —— 判据注入假对象，因此"不在外壳里"这条分支也能被覆盖
 * （不让"只有真机上才走得到"的代码存在）。
 */
export function openShellBridge(scope: unknown = currentScope()): BridgeOpening {
  const probe = probeHost(scope);
  if (probe.kind !== 'shell') {
    return { ok: false, reason: probe.why };
  }
  return { ok: true, why: probe.why, bridge: createShellBridge(guardedInvoke) };
}

/**
 * 批注桥的打开结果（G-86 的 ③ 第一块 / WS5-04）。
 *
 * 为什么与 [`BridgeOpening`] 分成两个类型而不是把批注塞进同一个 `ShellBridge`：
 * 效果意图与批注是**两种 op**（权限与投影边界都不同），合成一个桥会让"批注被当成效果意图"
 * 在某一层悄悄发生；分开之后，两个面板各自的依赖面也就是各自那三条命令。
 * 探测逻辑仍然是**同一份** [`probeHost`]（"能不能调外壳"只有一个判据）。
 */
export type CommentBridgeOpening =
  | { readonly ok: true; readonly why: string; readonly bridge: CommentBridge }
  | { readonly ok: false; readonly reason: string };

/** 打开批注桥（探测规则与 [`openShellBridge`] 同一份；`scope` 供判据注入假对象）。 */
export function openCommentBridge(scope: unknown = currentScope()): CommentBridgeOpening {
  const probe = probeHost(scope);
  if (probe.kind !== 'shell') {
    return { ok: false, reason: probe.why };
  }
  return { ok: true, why: probe.why, bridge: createCommentBridge(guardedInvoke) };
}

/** 治理桥的打开结果（G-86 的 ③ 剩余 / 第 88 轮）。 */
export type GovernanceBridgeOpening =
  | { readonly ok: true; readonly why: string; readonly bridge: GovernanceBridge }
  | { readonly ok: false; readonly reason: string };

/** 打开治理桥（探测逻辑仍是同一份 [`probeHost`]）。 */
export function openGovernanceBridge(scope: unknown = currentScope()): GovernanceBridgeOpening {
  const probe = probeHost(scope);
  if (probe.kind !== 'shell') {
    return { ok: false, reason: probe.why };
  }
  return { ok: true, why: probe.why, bridge: createGovernanceBridge(guardedInvoke) };
}

/**
 * 时间线桥的打开结果（第 89 轮：真派生快照 + 段落归属 + 应用 op）。
 *
 * 与前面三个桥同一个形态：**探不到外壳就返回一句人话**，而 `App` 用它决定
 * "这一屏是外壳的真实快照，还是演示数据" —— 那件事必须让用户看得见，
 * 不能让"浏览器里预览"与"真实工程"长得一模一样。
 */
export type TimelineBridgeOpening =
  | { readonly ok: true; readonly why: string; readonly bridge: TimelineBridge }
  | { readonly ok: false; readonly reason: string };

/** 打开时间线桥（探测逻辑仍是同一份 [`probeHost`]）。 */
export function openTimelineBridge(scope: unknown = currentScope()): TimelineBridgeOpening {
  const probe = probeHost(scope);
  if (probe.kind !== 'shell') {
    return { ok: false, reason: probe.why };
  }
  return { ok: true, why: probe.why, bridge: createTimelineBridge(guardedInvoke) };
}

/**
 * 协作者桥的打开结果（G-86 的 ③：协作者栏数据通路；第 95 轮）。
 *
 * 与前面几个桥同一个形态：**探不到外壳就返回一句人话**。协作者栏尤其需要这一句 ——
 * 它在浏览器预览里显示的必须是"拿不到外壳会话"，而不是一个空成员列表
 * （空列表会被读成"没有协作者"）。
 */
export type CollaboratorsBridgeOpening =
  | { readonly ok: true; readonly why: string; readonly bridge: CollaboratorsBridge }
  | { readonly ok: false; readonly reason: string };

/** 打开协作者桥（探测逻辑仍是同一份 [`probeHost`]）。 */
export function openCollaboratorsBridge(scope: unknown = currentScope()): CollaboratorsBridgeOpening {
  const probe = probeHost(scope);
  if (probe.kind !== 'shell') {
    return { ok: false, reason: probe.why };
  }
  return { ok: true, why: probe.why, bridge: createCollaboratorsBridge(guardedInvoke) };
}

/**
 * 把 `@tauri-apps/api` 的 `invoke` 包一层，使**拒绝值**变成一句非空的话。
 *
 * 为什么不让面板自己 `String(error)`：面板要处理三种来源（真 `invoke`、假桥、本地校验），
 * 而"拒绝值长什么样"是**外壳的知识**，属于这一层。归一化的规则只有一条主线 ——
 * **能说出一句话就用它，说不出来就点名这是缺陷**：
 * - 非空字符串（今天的真实形态，`Result<T, String>`）⇒ **原样**；
 * - `Error` / 带非空 `message` 的对象 ⇒ 用 `message`；
 * - 其它对象 ⇒ `JSON.stringify`（结构化错误仍有信息量）；
 * - 剩下的（`''`、`{}`、`null`、`undefined`、函数、循环引用）⇒ [`NO_REASON`]。
 *
 * **空字符串也算缺陷**：条款上"拒绝必须可见"（§1.2），因此空理由会被替换成一句
 * 明确点名"外壳没给理由"的话 —— 宁可显得难听，也不要让人对着空提示发呆。
 * 同理 `String(null)`（`'null'`）与 `String({})`（`'[object Object]'`）都**不许**当成理由：
 * 它们非空，却什么都没说 —— 这条弯路已经由判据钉住（本文件那组 `normalizeRejection` 用例
 * 第一次跑就抓出了 `[object Object]`）。
 */
export function normalizeRejection(error: unknown): string {
  if (typeof error === 'string') {
    return error.trim().length > 0 ? error : NO_REASON;
  }
  if (error instanceof Error) {
    return error.message.trim().length > 0 ? error.message : NO_REASON;
  }
  if (typeof error === 'object' && error !== null) {
    const message = (error as { readonly message?: unknown }).message;
    if (typeof message === 'string' && message.trim().length > 0) {
      return message;
    }
    try {
      const text = JSON.stringify(error);
      if (typeof text === 'string' && text.length > 0 && text !== '{}') {
        return text;
      }
    } catch {
      // 循环引用等：与"没有理由"同一条出口。
    }
    // 对象给了我们一个**空的**东西（`{}` / 循环引用）：这就是"没有理由"。
    // 绝不能落到 `String(error)` —— 那是 `'[object Object]'`，非空，且看起来像一条信息。
    return NO_REASON;
  }
  if (typeof error === 'function') {
    // 函数没有"理由"可言；`String(fn)` 是源码文本，显示它只会误导。
    return NO_REASON;
  }
  // 其余一律算"没有理由"：`String(null)` / `String(undefined)` / `String(403)` 都是
  // **看起来像信息、其实什么都没说**的东西（`'null'` 尤其糟）。
  // 这一层的契约是"外壳必须给一个字符串理由"，不给就点名它是缺陷。
  return NO_REASON;
}

/** 外壳拒绝但**没给理由**时的兜底文案（把它当成缺陷说出来，而不是显示空白）。 */
export const NO_REASON =
  '外壳拒绝了这次调用，但没有给出理由 —— 拒绝必须可见（§1.2）：请把这条当成外壳的缺陷上报。';

const guardedInvoke: InvokeFn = async (command, args) => {
  try {
    return await invoke(command, args ?? {});
  } catch (error) {
    throw new Error(normalizeRejection(error));
  }
};

function readInvokeChannel(scope: unknown): unknown {
  if (typeof scope !== 'object' || scope === null) {
    return null;
  }
  const channel = (scope as HostScope).__TAURI_INTERNALS__;
  if (typeof channel !== 'object' || channel === null) {
    return null;
  }
  const call = (channel as { readonly invoke?: unknown }).invoke;
  return typeof call === 'function' ? call : null;
}

function currentScope(): unknown {
  return typeof window === 'undefined' ? {} : window;
}
