/**
 * 批注的**展示模型**与**外壳桥**（G-86 的 ③ 第一块 / WS5-04）。
 *
 * # 为什么与效果意图分成两个模块
 *
 * 两者形状像（清单 + 写入 + 删除），但它们**不是同一种东西**：
 * 效果意图会被投影成剪映草稿里的占位片段（进交付物），批注**不进交付物**
 * （投影器不读它，有逐字节判据）。合成一个模块会让"批注能不能进片子"这件事
 * 在代码里变得含糊；分成两个模块，权限（`Capability::Comment` vs
 * `Capability::AnnotateEffectIntent`）与投影边界都各自有明确的落点。
 *
 * # 这一层只做两件事
 *
 * 1. **严格解析外壳给的 JSON**：字段缺失、类型不对、`count` 与 `comments.length` 不一致
 *    都**报错**，绝不"取个默认值凑合用"（猜默认值会让"界面显示得挺好、实际什么都没发生"
 *    以最难查的方式发生）。
 * 2. **把外壳调用包成可注入的接口**（[`CommentBridge`]）：本文件不 `import` 任何 Tauri
 *    东西，真实接线在 [`../shell/tauriHost.ts`](../shell/tauriHost.ts)。
 */

import { SHELL_COMMANDS, applyOpArgs, removeCommentArgs, setCommentArgs } from '../shell/shellContract';
import { formatAt } from '../model/format';

/** 一条批注（外壳 `comments` 命令的每一行）。 */
export interface CommentView {
  readonly commentId: string;
  readonly text: string;
  /** 位置（整数微秒）。 */
  readonly atUs: number;
  /** 跨度（整数微秒）；`0` = 一个时刻的批注。 */
  readonly durationUs: number;
  /** 挂在哪条片段上；`null` = 只针对时间点。 */
  readonly clipId: string | null;
  /** 待办态：`true` = 已处理。 */
  readonly resolved: boolean;
  /**
   * 最后一次写入的 actor（= 作者）。
   *
   * 模型里**没有** `author` 字段 —— 作者只由 LWW 时钟表达；外壳从 `last_write.actor`
   * 取出来给界面用。`null` 只可能出现在"从没有任何写入时钟"的数据上（正常路径不会）。
   */
  readonly author: string | null;
}

/** 清单（外壳 `comments` 命令的响应）。 */
export interface CommentList {
  readonly count: number;
  readonly comments: readonly CommentView[];
}

/** 写一条批注所需的输入（时间量由调用方用 [`secondsToMicros`] 换算成整数微秒）。 */
export interface CommentDraft {
  readonly commentId: string;
  readonly text: string;
  readonly atUs: number;
  readonly durationUs: number;
  readonly clipId: string | null;
  readonly resolved: boolean;
}

/** 外壳桥：四条命令一一对应（写入 / 删除 / 列出 / **应用 op**）。 */
export interface CommentBridge {
  /** `comments` → 清单 JSON 文本。 */
  listComments(): Promise<string>;
  /** `build_set_comment_op` → op JSON 文本（**由外壳分配 opId 与 LWW 时钟**）。 */
  comment(draft: CommentDraft): Promise<string>;
  /** `build_remove_comment_op` → op JSON 文本。 */
  removeComment(commentId: string): Promise<string>;
  /**
   * `apply_op` → 把构造好的 op **真的交给外壳**（G-98，第 89 轮）。
   *
   * 缺这一步时，"写批注"只拿到了 op 文本 —— 批注从未进入状态，
   * 而界面写着"已写好"。这与效果意图那一侧是**同一条缺陷**（同一轮一起修的）。
   */
  applyOp(opJson: string): Promise<void>;
}

/** 宿主注入的真实调用函数（`@tauri-apps/api` 的 `invoke`，或它的等价物）。 */
export type InvokeFn = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

/** 把一条 `invoke` 包成 [`CommentBridge`]（宿主接线用；本文件不引 Tauri 依赖）。 */
export function createCommentBridge(invoke: InvokeFn): CommentBridge {
  return {
    async listComments(): Promise<string> {
      return asText(
        await invoke(SHELL_COMMANDS.listComments.command),
        SHELL_COMMANDS.listComments.command,
      );
    },
    async comment(draft: CommentDraft): Promise<string> {
      const args = setCommentArgs({
        commentId: draft.commentId,
        text: draft.text,
        atUs: draft.atUs,
        durationUs: draft.durationUs,
        clipId: draft.clipId,
        resolved: draft.resolved,
      });
      return asText(
        await invoke(SHELL_COMMANDS.comment.command, args),
        SHELL_COMMANDS.comment.command,
      );
    },
    async removeComment(commentId: string): Promise<string> {
      return asText(
        await invoke(SHELL_COMMANDS.removeComment.command, removeCommentArgs(commentId)),
        SHELL_COMMANDS.removeComment.command,
      );
    },
    async applyOp(opJson: string): Promise<void> {
      const text = await invoke(SHELL_COMMANDS.applyOp.command, applyOpArgs(opJson));
      asText(text, SHELL_COMMANDS.applyOp.command);
    },
  };
}

function asText(value: unknown, command: string): string {
  if (typeof value !== 'string') {
    throw new Error(`${command} 的返回值必须是 JSON 文本（实际是 ${typeof value}）`);
  }
  return value;
}

function requireField(source: Record<string, unknown>, key: string, what: string): unknown {
  if (!(key in source)) {
    throw new Error(`${what} 缺少字段 \`${key}\` —— 界面不许猜一个默认值凑合用`);
  }
  return source[key];
}

function requireString(source: Record<string, unknown>, key: string, what: string): string {
  const value = requireField(source, key, what);
  if (typeof value !== 'string') {
    throw new Error(`${what} 的 \`${key}\` 必须是字符串（实际是 ${typeof value}）`);
  }
  return value;
}

function requireNullableString(
  source: Record<string, unknown>,
  key: string,
  what: string,
): string | null {
  const value = requireField(source, key, what);
  if (value !== null && typeof value !== 'string') {
    throw new Error(`${what} 的 \`${key}\` 必须是字符串或 null`);
  }
  return value;
}

function requireInteger(source: Record<string, unknown>, key: string, what: string): number {
  const value = requireField(source, key, what);
  if (typeof value !== 'number' || !Number.isSafeInteger(value)) {
    throw new Error(`${what} 的 \`${key}\` 必须是安全整数（实际是 ${String(value)}）`);
  }
  return value;
}

function requireBoolean(source: Record<string, unknown>, key: string, what: string): boolean {
  const value = requireField(source, key, what);
  if (typeof value !== 'boolean') {
    throw new Error(`${what} 的 \`${key}\` 必须是布尔值（实际是 ${typeof value}）`);
  }
  return value;
}

/**
 * 严格解析外壳的批注清单 JSON。
 *
 * 会**报错**的情形（每一条都见过真实后果）：
 * - 字段缺失/类型不对 ⇒ 界面会显示 `undefined` 或 NaN，比"什么都不显示"更糟；
 * - `count` 与 `comments.length` 不一致 ⇒ 外壳与界面说的不是同一件事（宁可当场红）；
 * - 正文为空 ⇒ 内核对它只有**终局拒绝**一条路，它**不该**出现在清单里（出现了就是缺陷）；
 * - 负的时间量 ⇒ 时间量是整数微秒且不许为负，负值说明外壳那一侧算错了。
 */
export function parseComments(json: string): CommentList {
  let raw: unknown;
  try {
    raw = JSON.parse(json);
  } catch (error) {
    throw new Error(`批注清单不是合法 JSON：${String(error)}`);
  }
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    throw new Error('批注清单必须是一个对象');
  }
  const source = raw as Record<string, unknown>;
  const what = '批注清单';
  const count = requireInteger(source, 'count', what);
  const list = requireField(source, 'comments', what);
  if (!Array.isArray(list)) {
    throw new Error(`${what} 的 \`comments\` 必须是数组`);
  }
  const comments: CommentView[] = list.map((entry, index) => {
    if (typeof entry !== 'object' || entry === null || Array.isArray(entry)) {
      throw new Error(`${what} 的第 ${index + 1} 条不是对象`);
    }
    const item = entry as Record<string, unknown>;
    const itemWhat = `${what} 的第 ${index + 1} 条`;
    const text = requireString(item, 'text', itemWhat);
    if (text.trim().length === 0) {
      throw new Error(
        `${itemWhat} 的正文是空的 —— 内核只会**终局拒绝**空批注，它不该出现在清单里（这是缺陷）`,
      );
    }
    const atUs = requireInteger(item, 'at_us', itemWhat);
    const durationUs = requireInteger(item, 'duration_us', itemWhat);
    if (atUs < 0 || durationUs < 0) {
      throw new Error(`${itemWhat} 的时间量是负的（at_us=${atUs}, duration_us=${durationUs}）`);
    }
    return {
      commentId: requireString(item, 'comment_id', itemWhat),
      text,
      atUs,
      durationUs,
      clipId: requireNullableString(item, 'clip_id', itemWhat),
      resolved: requireBoolean(item, 'resolved', itemWhat),
      author: requireNullableString(item, 'author', itemWhat),
    };
  });
  if (count !== comments.length) {
    throw new Error(
      `${what} 自相矛盾：count = ${count}，而 comments 有 ${comments.length} 条 —— ` +
        '两侧说的不是同一件事，界面不许挑一个信',
    );
  }
  return { count, comments };
}

/**
 * 一条批注的一行文字（导出出来是为了让判据直接验"这一行说了什么"）。
 *
 * 三类信息必须都在：**谁说的**（作者）、**在哪儿**（时间点）、**处理了吗**（待办态）。
 * 缺任何一类，用户就得点开逐条看才能知道这份清单该不该处理。
 */
export function commentRowText(view: CommentView): string {
  const parts = [`「${view.text}」`, formatAt(view.atUs)];
  if (view.author !== null) {
    parts.push(`· ${view.author}`);
  }
  if (view.resolved) {
    parts.push('· 已处理');
  }
  if (view.clipId !== null) {
    parts.push(`· 挂在 ${view.clipId}`);
  }
  return parts.join(' ');
}

/** 写入的结果：成功给 op JSON，失败给**可操作的理由**（绝不静默）。 */
export type CommentOutcome =
  | { readonly ok: true; readonly opJson: string }
  | { readonly ok: false; readonly reason: string };

/**
 * 提交一次批注：**构造 → 应用**（G-98，第 89 轮）。
 *
 * 空正文在这里**本地拦一次**（内核还会终局拒绝一次 —— 两层都有，不是重复：
 * 界面这一层给出可照做的提示，内核那一层保证**任何来源**的空批注都进不来）。
 * 失败理由**原样**用外壳给的那一句（外壳已经点名了角色与缺失的能力）。
 */
export async function submitComment(
  bridge: CommentBridge,
  draft: CommentDraft,
): Promise<CommentOutcome> {
  const text = draft.text.trim();
  if (text.length === 0) {
    return {
      ok: false,
      reason: '请先写一句要说的话 —— 空批注写不进去（内核会终局拒绝，界面上也不会出现）',
    };
  }
  try {
    const opJson = await bridge.comment({ ...draft, text });
    // 第二步：真的交出去。缺它的话，批注只存在于一段没人消费的 JSON 里。
    await bridge.applyOp(opJson);
    return { ok: true, opJson };
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return { ok: false, reason };
  }
}

/** 删除一条批注：同样两步（构造 → 应用）。 */
export async function submitCommentRemoval(
  bridge: CommentBridge,
  commentId: string,
): Promise<CommentOutcome> {
  try {
    const opJson = await bridge.removeComment(commentId);
    await bridge.applyOp(opJson);
    return { ok: true, opJson };
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return { ok: false, reason };
  }
}
