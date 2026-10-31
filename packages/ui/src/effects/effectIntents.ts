/**
 * 效果意图的**展示模型**与**外壳桥**（G-84 / WS4-03 的最后一跳）。
 *
 * # 这一层为什么只做两件事
 *
 * 1. **严格解析外壳给的 JSON**：字段缺失、类型不对、`count` 与 `intents.length` 不一致
 *    都**报错**，绝不"取个默认值凑合用"。理由与内核侧同一条纪律：猜一个默认值会让
 *    "界面显示得挺好、剪映里什么都没有"以最难查的方式发生。
 * 2. **把外壳的调用包成一个可注入的接口**（[`ShellBridge`]）：
 *    本文件自己**不** `import` 任何 Tauri 东西，真实调用由宿主注入 ——
 *    这样面板可以在 `node` 测试环境里被完整判据覆盖。
 *    宿主那一段接线住在 [`../shell/tauriHost.ts`](../shell/tauriHost.ts)（G-88），
 *    命令名与参数键住在 [`../shell/shellContract.ts`](../shell/shellContract.ts)（两端一致由脚本判）。
 */

import { SHELL_COMMANDS, applyOpArgs, deliverAnchorCopyArgs, removeEffectIntentArgs, setEffectIntentArgs } from '../shell/shellContract';
import { secondsToMicros } from '../model/format';

// 时间量的换算与显示只有一处实现（第 87 轮抽到 `model/format.ts`，批注面板同样用它）。
// 这里**再导出**是为了让既有调用点与判据不必改 import —— 但实现不在这里。
export { formatAt, secondsToMicros } from '../model/format';

/** 一条效果意图（外壳 `effect_intents` 命令的每一行）。 */
export interface EffectIntentView {
  readonly intentId: string;
  readonly kind: string;
  readonly label: string;
  readonly atUs: number;
  readonly durationUs: number;
  /** 希望落在哪条轨；`null` = 由效果师定。 */
  readonly trackHint: string | null;
  /** **投到剪映里会显示成什么名字**（占位片段的素材名，由外壳按投影器那个唯一函数算）。 */
  readonly draftSegmentName: string;
  /** 时刻型意图（`duration = 0`）会被投影器补到 1 帧 ⇒ 用户会看到一小段。 */
  readonly momentExtended: boolean;
}

/** 清单（外壳 `effect_intents` 命令的响应）。 */
export interface EffectIntentList {
  readonly count: number;
  readonly intents: readonly EffectIntentView[];
}

/** 标注一条意图所需的输入（`atSeconds` 用**秒**：界面上的输入是给人看的）。 */
export interface EffectIntentDraft {
  readonly intentId: string;
  readonly kind: string;
  readonly label: string;
  readonly atSeconds: number;
  /** 跨度（秒）；`0` = 时刻型。 */
  readonly durationSeconds: number;
  readonly trackHint: string | null;
}

/** 外壳桥：五个命令一一对应（标注 / 删除 / 列出 / 把锚另存到别处 / **应用 op**）。 */
export interface ShellBridge {
  /** `effect_intents` → 清单 JSON 文本。 */
  list(): Promise<string>;
  /** `build_set_effect_intent_op` → op JSON 文本（**由外壳分配 opId 与逻辑时钟**）。 */
  annotate(draft: EffectIntentDraft): Promise<string>;
  /** `build_remove_effect_intent_op` → op JSON 文本。 */
  remove(intentId: string): Promise<string>;
  /**
   * `deliver_anchor_copy` → 交付结果 JSON 文本（G-79）。
   *
   * `destDir` **必须由用户给出**：外壳没有默认值（默认放在工程旁边正是零保护的位置）。
   */
  deliverAnchors(destDir: string): Promise<string>;
  /**
   * `apply_op` → 把上一步构造的 op **真的交给外壳**（G-98，第 89 轮）。
   *
   * # 为什么这条命令曾经不存在、以及为什么它必须存在
   *
   * 在此之前，面板拿到 `build_*` 返回的 op 文本就结束了 —— op **从未被提交**，
   * 于是"点了标注，清单永远不变"，而界面还写着"op 已交给外壳"（一句假话）。
   * 现在写入路径是 构造 → 应用 两步，缺任何一步都不算"写进去了"。
   */
  applyOp(opJson: string): Promise<void>;
}

/** 宿主注入的真实调用函数（`@tauri-apps/api` 的 `invoke`，或它的等价物）。 */
export type InvokeFn = (
  command: string,
  args?: Record<string, unknown>,
) => Promise<unknown>;

/** 把一条 `invoke` 包成 [`ShellBridge`]（宿主接线用；本文件不引 Tauri 依赖）。 */
export function createShellBridge(invoke: InvokeFn): ShellBridge {
  return {
    async list(): Promise<string> {
      return asText(await invoke(SHELL_COMMANDS.list.command), SHELL_COMMANDS.list.command);
    },
    async annotate(draft: EffectIntentDraft): Promise<string> {
      const args = setEffectIntentArgs({
        intentId: draft.intentId,
        kind: draft.kind,
        label: draft.label,
        // 秒 → 微秒的换算**只在这一处**：界面上给人看的是秒，线路上是整数微秒。
        atUs: secondsToMicros(draft.atSeconds),
        durationUs: secondsToMicros(draft.durationSeconds),
        trackHint: draft.trackHint,
      });
      return asText(await invoke(SHELL_COMMANDS.annotate.command, args), SHELL_COMMANDS.annotate.command);
    },
    async remove(intentId: string): Promise<string> {
      return asText(
        await invoke(SHELL_COMMANDS.remove.command, removeEffectIntentArgs(intentId)),
        SHELL_COMMANDS.remove.command,
      );
    },
    async deliverAnchors(destDir: string): Promise<string> {
      return asText(
        await invoke(SHELL_COMMANDS.deliverAnchors.command, deliverAnchorCopyArgs(destDir)),
        SHELL_COMMANDS.deliverAnchors.command,
      );
    },
    async applyOp(opJson: string): Promise<void> {
      const text = await invoke(SHELL_COMMANDS.applyOp.command, applyOpArgs(opJson));
      // 返回值是 `ApplyOutcome` 文本；这里只判"它是一段文本"（界面不需要细节，
      // 但一次静默的坏返回不能变成"写进去了"）。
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
 * 严格解析外壳的清单 JSON。
 *
 * 三条会**报错**的情形（都见过真实后果）：
 * - 字段缺失/类型不对 ⇒ 界面会显示 `undefined` 或 NaN，比"什么都不显示"更糟；
 * - `count` 与 `intents.length` 不一致 ⇒ 外壳与界面说的不是同一件事（宁可当场红）；
 * - `momentExtended` 缺失 ⇒ 用户不知道"时刻型意图会被补一帧"。
 */
export function parseEffectIntents(json: string): EffectIntentList {
  let raw: unknown;
  try {
    raw = JSON.parse(json);
  } catch (error) {
    throw new Error(`效果意图清单不是合法 JSON：${String(error)}`);
  }
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    throw new Error('效果意图清单必须是一个对象');
  }
  const source = raw as Record<string, unknown>;
  const what = '效果意图清单';
  const count = requireInteger(source, 'count', what);
  const list = requireField(source, 'intents', what);
  if (!Array.isArray(list)) {
    throw new Error(`${what} 的 \`intents\` 必须是数组`);
  }
  const intents: EffectIntentView[] = list.map((entry, index) => {
    if (typeof entry !== 'object' || entry === null || Array.isArray(entry)) {
      throw new Error(`${what} 的第 ${index + 1} 条不是对象`);
    }
    const item = entry as Record<string, unknown>;
    const itemWhat = `${what} 的第 ${index + 1} 条`;
    const trackHint = requireField(item, 'track_hint', itemWhat);
    if (trackHint !== null && typeof trackHint !== 'string') {
      throw new Error(`${itemWhat} 的 \`track_hint\` 必须是字符串或 null`);
    }
    return {
      intentId: requireString(item, 'intent_id', itemWhat),
      kind: requireString(item, 'kind', itemWhat),
      label: requireString(item, 'label', itemWhat),
      atUs: requireInteger(item, 'at_us', itemWhat),
      durationUs: requireInteger(item, 'duration_us', itemWhat),
      trackHint,
      draftSegmentName: requireString(item, 'draft_segment_name', itemWhat),
      momentExtended: requireBoolean(item, 'moment_extended', itemWhat),
    };
  });
  if (count !== intents.length) {
    throw new Error(
      `${what} 自相矛盾：count = ${count}，而 intents 有 ${intents.length} 条 —— ` +
        '两侧说的不是同一件事，界面不许挑一个信',
    );
  }
  return { count, intents };
}

/** 按种类分组（用于"一眼看出有几种效果要准备"）。分组顺序 = 种类**首次出现**的顺序。 */
export function groupByKind(
  list: EffectIntentList,
): readonly { readonly kind: string; readonly items: readonly EffectIntentView[] }[] {
  const groups = new Map<string, EffectIntentView[]>();
  for (const item of list.intents) {
    const bucket = groups.get(item.kind);
    if (bucket === undefined) {
      groups.set(item.kind, [item]);
    } else {
      bucket.push(item);
    }
  }
  return Array.from(groups.entries()).map(([kind, items]) => ({ kind, items }));
}

/** 标注的结果：成功给 op JSON，失败给**可操作的理由**（绝不静默）。 */
export type AnnotateOutcome =
  | { readonly ok: true; readonly opJson: string }
  | { readonly ok: false; readonly reason: string };

/**
 * 提交一次标注（把"调用 → 应用 → 取理由"这段逻辑从组件里拿出来，好让判据覆盖它）。
 *
 * # 两步：构造 → 应用（G-98，第 89 轮）
 *
 * `annotate` 只拿到 op 文本；**必须**再 `applyOp` 才算写进去了。此前缺的正是第二步 ——
 * 于是"标注成功"只是拿到了一段谁也没消费的 JSON。
 *
 * 失败理由**原样**用外壳给的那一句：外壳的理由已经点名了角色与缺失的能力
 * （例如「效果师 没有「结构编辑」权限……你可以批注」），界面再包一层话术只会失真。
 */
export async function submitAnnotation(
  bridge: ShellBridge,
  draft: EffectIntentDraft,
): Promise<AnnotateOutcome> {
  const trimmedKind = draft.kind.trim();
  if (trimmedKind.length === 0) {
    return { ok: false, reason: '请先写效果种类（例如 transition / blur）—— 空种类没人能照做' };
  }
  try {
    const opJson = await bridge.annotate({ ...draft, kind: trimmedKind });
    await bridge.applyOp(opJson);
    return { ok: true, opJson };
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return { ok: false, reason };
  }
}

/** 删除一条效果意图：同样两步（构造 → 应用），否则"删了"只是拿到一段文本。 */
export async function submitEffectIntentRemoval(
  bridge: ShellBridge,
  intentId: string,
): Promise<AnnotateOutcome> {
  try {
    const opJson = await bridge.remove(intentId);
    await bridge.applyOp(opJson);
    return { ok: true, opJson };
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return { ok: false, reason };
  }
}
