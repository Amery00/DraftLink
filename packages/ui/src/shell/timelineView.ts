/**
 * DraftLink · **时间线视图**：把外壳的 `derive_snapshot` 变成渲染视图（第 89 轮）
 *
 * # 这一轮补的是哪一段
 *
 * 第 89 轮以前，`App.tsx` 的时间线喂的是 `demoProject.ts` 的演示数据 —— 交接文档把
 * 它写成诚实边界：「UI 的时间线仍是演示数据，没有接外壳派生快照」。外壳其实**早就**
 * 有 `derive_snapshot`（ADR-0003 说它是"前端渲染的唯一位置来源"），只是**没有消费者**。
 * 这与 G-61/G-68 是同一族（"协议里承诺、没人消费"），本文件就是第一个消费者。
 *
 * # 三条纪律
 *
 * 1. **严格解析**：字段缺失 / 类型不对 / 帧率不是有理数 / 片段重复出现在两条轨道上
 *    都**报错**。界面不许"取个默认值凑合用" —— 那会让"这一屏画的是不是真数据"
 *    变成一句谁也答不准的话；
 * 2. **只读**：解析出来的 `RenderProject`（见 `model/render.ts`）**没有**素材/属性/锚点
 *    字段，因此"界面偷偷改了模型"在类型上写不出来；编辑通路要等 B1/B2 那批接线；
 * 3. **空解析不是通过**：轨道数组为空时仍然返回一份合法视图（空时间线是真实状态），
 *    但**字段缺失**一律红 —— 这两件事必须分开（G-31 的教训）。
 *
 * 追踪条目：WS5、ADR-0003、G-86 的 ③（段落徽章的"真数据"那一半）。
 */

import type { Rational, TrackKind } from '../model/types';
import { TRACK_KIND_SEQUENCE, TRACK_KIND_TIMED } from '../model/types';
import type { RenderClip, RenderProject, RenderTrack } from '../model/render';
import { toMicrosWhole } from '../model/rational';
import type { Placement } from '../timeline/layout';
import { SHELL_COMMANDS, applyOpArgs, moveClipArgs, setTrackOwnerArgs } from './shellContract';

/**
 * 一条轨道上的派生区间（外壳 `derive_snapshot` 的 `spans`）。
 *
 * 保留原始形态：视图构造要把它同时写进 `RenderClip.derived`，
 * 而"派生位置只来自内核"这条纪律在类型上就是 `RenderDerivedSpan`（只读）。
 */
export interface SnapshotSpan {
  readonly clipId: string;
  readonly start: Rational;
  readonly duration: Rational;
  readonly revision: number;
}

/** 解析结果：渲染视图 + 未确认意图数（幽灵态需要它，虽然本轮还没接上）。 */
export interface TimelineView {
  readonly project: RenderProject;
  readonly pendingIntentCount: number;
}

/** 外壳桥：读快照 / 设置段落归属 / 移动片段 / 应用 op。 */
export interface TimelineBridge {
  /** `derive_snapshot` → 快照 JSON 文本。 */
  snapshot(): Promise<string>;
  /** `build_set_track_owner_op` → op JSON 文本（**应用由 [`TimelineBridge.applyOp`] 完成**）。 */
  setTrackOwner(trackId: string, ownerHint: string | null): Promise<string>;
  /** `build_move_op` → op JSON 文本（拖动/键盘编辑的提交，G-99）。 */
  moveClip(clipId: string, toTrackId: string, placement: Placement): Promise<string>;
  /** `apply_op` → 把上一步构造的 op 真的交给外壳（否则"设置归属/移动"只是一句话）。 */
  applyOp(opJson: string): Promise<void>;
}

/** 宿主注入的真实调用函数（与其它桥同一个形状）。 */
export type TimelineInvokeFn = (
  command: string,
  args?: Record<string, unknown>,
) => Promise<unknown>;

/** 把一条 `invoke` 包成 [`TimelineBridge`]（本文件不引 Tauri 依赖）。 */
export function createTimelineBridge(invoke: TimelineInvokeFn): TimelineBridge {
  return {
    async snapshot(): Promise<string> {
      return asText(await invoke(SHELL_COMMANDS.timelineSnapshot.command), SHELL_COMMANDS.timelineSnapshot.command);
    },
    async setTrackOwner(trackId: string, ownerHint: string | null): Promise<string> {
      return asText(
        await invoke(SHELL_COMMANDS.setTrackOwner.command, setTrackOwnerArgs(trackId, ownerHint)),
        SHELL_COMMANDS.setTrackOwner.command,
      );
    },
    async moveClip(clipId: string, toTrackId: string, placement: Placement): Promise<string> {
      const args =
        placement.kind === 'sequence_anchor'
          ? moveClipArgs(clipId, toTrackId, {
              // 空串 = 轨道头/尾（proto 约定），锚点到片段时给它的 id。
              anchorClipId: placement.anchor.clipId,
              anchorBefore: placement.anchor.before,
            })
          : moveClipArgs(clipId, toTrackId, {
              // 时间型：位置是真相 ⇒ 起点换算成**整数微秒**（唯一出口）。
              toStartUs: toMicrosWhole(placement.start),
            });
      return asText(
        await invoke(SHELL_COMMANDS.moveClip.command, args),
        SHELL_COMMANDS.moveClip.command,
      );
    },
    async applyOp(opJson: string): Promise<void> {
      const text = await invoke(SHELL_COMMANDS.applyOp.command, applyOpArgs(opJson));
      // `apply_op` 返回的是 ApplyOutcome 文本；这里**不解析**它（界面不需要细节），
      // 但"返回的是不是文本"仍然要判 —— 否则一次静默的坏返回会变成"设置成功"。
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

function requireObject(value: unknown, what: string): Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error(`${what} 必须是一个对象`);
  }
  return value as Record<string, unknown>;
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

function requireArray(source: Record<string, unknown>, key: string, what: string): unknown[] {
  const value = requireField(source, key, what);
  if (!Array.isArray(value)) {
    throw new Error(`${what} 的 \`${key}\` 必须是数组`);
  }
  return value;
}

/**
 * 解析有理数（proto `Rational`：`{ num, den }`，两个都是整数、`den > 0`）。
 *
 * 为什么不用 number 承载：与内核同一条纪律 —— 29.97fps 这类非整数帧率的换算
 * 一旦过浮点就会漂，而"时间码差一帧"是投影事故。因此这里直接产出 `bigint`。
 */
function requireRational(value: unknown, what: string): Rational {
  const source = requireObject(value, what);
  const num = requireField(source, 'num', what);
  const den = requireField(source, 'den', what);
  if (typeof num !== 'number' || !Number.isSafeInteger(num)) {
    throw new Error(`${what} 的 \`num\` 必须是安全整数（实际是 ${String(num)}）`);
  }
  if (typeof den !== 'number' || !Number.isSafeInteger(den)) {
    throw new Error(`${what} 的 \`den\` 必须是安全整数（实际是 ${String(den)}）`);
  }
  if (den <= 0) {
    throw new Error(`${what} 的 \`den\` 必须 > 0（proto 约束；实际是 ${den}）`);
  }
  return { num: BigInt(num), den: BigInt(den) };
}

function requireTrackKind(source: Record<string, unknown>, what: string): TrackKind {
  const value = requireString(source, 'kind', what);
  if (value === TRACK_KIND_SEQUENCE || value === TRACK_KIND_TIMED) {
    return value;
  }
  // 外壳用的是 Rust 枚举的 `Debug` 形状（`Sequence` / `Timed`）—— 这里**只认 proto 词表**，
  // 因为界面与投影器说的是同一套词。形状变了要有人来看（而不是被兼容层悄悄吃掉）。
  throw new Error(
    `${what} 的 \`kind\` 是 \`${value}\` —— 只认 proto 词表 ${TRACK_KIND_SEQUENCE} / ${TRACK_KIND_TIMED}` +
      '（外壳的 Debug 形状变了会让轨道类型判断静默失效）',
  );
}

/**
 * 严格解析 `derive_snapshot` 的 JSON。
 *
 * 会**报错**的情形（每一条都有具体后果）：
 * - 缺工程元数据（名字 / 模型版本 / 分辨率 / 色彩空间）⇒ 顶栏会显示 `undefined`；
 * - 帧率不是有理数对象 ⇒ 像素换算会用 NaN（画面直接散架）；
 * - 某条轨道没有 `owner_hint` / `spans` ⇒ 徽章与片段都无从来；
 * - 片段在两个轨道上重复出现 ⇒ 会画两遍（而"同一个片段出现两次"是内核不可能的状态）。
 */
export function parseTimelineSnapshot(json: string): TimelineView {
  let raw: unknown;
  try {
    raw = JSON.parse(json);
  } catch (error) {
    throw new Error(`时间线快照不是合法 JSON：${String(error)}`);
  }
  const source = requireObject(raw, '时间线快照');
  const what = '时间线快照';

  const project: {
    projectId: string;
    name: string;
    modelVersion: string;
    frameRate: Rational;
    resolutionWidth: number;
    resolutionHeight: number;
    colorSpace: string;
  } = {
    projectId: requireString(source, 'project_id', what),
    name: requireString(source, 'project_name', what),
    modelVersion: requireString(source, 'model_version', what),
    frameRate: requireRational(requireField(source, 'frame_rate', what), '时间线快照的 frame_rate'),
    resolutionWidth: requireInteger(source, 'resolution_width', what),
    resolutionHeight: requireInteger(source, 'resolution_height', what),
    colorSpace: requireString(source, 'color_space', what),
  };

  const tracks: RenderTrack[] = [];
  const clips: RenderClip[] = [];
  const seenClipIds = new Set<string>();
  const trackIds = new Set<string>();

  requireArray(source, 'tracks', what).forEach((entry, trackIndex) => {
    const trackWhat = `${what}的第 ${trackIndex + 1} 条轨道`;
    const track = requireObject(entry, trackWhat);
    const trackId = requireString(track, 'track_id', trackWhat);
    if (trackIds.has(trackId)) {
      throw new Error(`${trackWhat} 的轨道 id \`${trackId}\` 重复 —— 两条同名轨道会让片段挂错地方`);
    }
    trackIds.add(trackId);
    const ownerText = requireString(track, 'owner_hint', trackWhat);
    tracks.push({
      trackId,
      kind: requireTrackKind(track, trackWhat),
      index: requireInteger(track, 'index', trackWhat),
      locked: requireBoolean(track, 'locked', trackWhat),
      // 空串 = 没有归属（proto3 的 string 没有 presence）⇒ 读成 `undefined`，
      // 于是界面上"没有归属"不会被画成一个空徽章。
      ...(ownerText.trim().length > 0 ? { ownerHint: ownerText } : {}),
    });

    requireArray(track, 'spans', trackWhat).forEach((spanEntry, spanIndex) => {
      const spanWhat = `${trackWhat}的第 ${spanIndex + 1} 个派生区间`;
      const span = requireObject(spanEntry, spanWhat);
      const clipId = requireString(span, 'clip_id', spanWhat);
      if (seenClipIds.has(clipId)) {
        throw new Error(
          `${spanWhat} 的片段 id \`${clipId}\` 已经在别的区间里出现过 —— ` +
            '同一个片段出现在两处是内核不可能的状态（画两遍会让人以为有两个片段）',
        );
      }
      seenClipIds.add(clipId);
      const start = requireRational(requireField(span, 'start', spanWhat), `${spanWhat} 的 start`);
      const duration = requireRational(
        requireField(span, 'duration', spanWhat),
        `${spanWhat} 的 duration`,
      );
      const revision = requireInteger(span, 'revision', spanWhat);
      if (revision < 0) {
        throw new Error(`${spanWhat} 的 revision 不能是负数（实际是 ${revision}）`);
      }
      clips.push({
        clipId,
        trackId,
        // 外壳快照**只带派生结果**（derive_track 的输出）；`duration` 与 `deletedBy`
        // 刻意不填：填了就是"用派生值装作模型字段"，而渲染层只需要 derived。
        derived: { start, duration, revision },
      });
    });
  });

  return {
    project: { ...project, tracks, clips },
    // 未确认意图数：本轮界面上还画不出幽灵态（编辑通路未接），但**必须解析并保留** ——
    // 丢掉它会让"还有 N 条未确认"这件事在界面上永远显示 0（看起来像全同步了）。
    pendingIntentCount: requireInteger(source, 'pending_intent_count', what),
  };
}

/** 设置段落归属的结果（与其它面板同一个形状：失败给**可操作的理由**）。 */
export type SetOwnerOutcome =
  | { readonly ok: true }
  | { readonly ok: false; readonly reason: string };

/**
 * 设置/清除一条轨道的段落归属：**构造 → 应用 → 成功**。
 *
 * # 为什么必须"应用"（第 89 轮补的那一刀）
 *
 * 第 89 轮之前，界面上几个写入面板都只调 `build_*` 拿到 op 文本就结束了 ——
 * op **从未被交给外壳**，于是"点了标注/批注却什么都没发生"。
 * 那不只是少一行代码：界面还告诉用户"op 已交给外壳"（一句假话）。
 * 这里的顺序（构造 → 应用）就是纠正它，并且由判据钉住"两个命令都真的发出去了"。
 */
export async function submitTrackOwner(
  bridge: TimelineBridge,
  trackId: string,
  ownerHint: string,
): Promise<SetOwnerOutcome> {
  const trimmedTrack = trackId.trim();
  if (trimmedTrack.length === 0) {
    return { ok: false, reason: '请先选一条轨道 —— 归属必须写在一条真实存在的轨道上' };
  }
  // 空串 = 清除归属（外壳那条规则只住一处：`build_set_track_owner_op`）；
  // 这里不做 trim 与否的判断，只把用户输入原样交出去。
  const owner = ownerHint.trim();
  try {
    const opJson = await bridge.setTrackOwner(trimmedTrack, owner.length === 0 ? null : owner);
    await bridge.applyOp(opJson);
    return { ok: true };
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return { ok: false, reason };
  }
}

/** 一次移动提交：片段 + 落点（落点由 `Timeline` 在松手处算好，与拖动预览同一套规则）。 */
export interface MoveDraft {
  readonly clipId: string;
  readonly toTrackId: string;
  readonly placement: Placement;
}

/**
 * 提交一次移动：**构造 → 应用**（G-99，第 90 轮）。
 *
 * 这是"真实数据下时间线可编辑"的那一跳：在此之前拖动只产生本地幽灵态，
 * **没有任何提交通路**（所以第 89 轮只好把真实数据下的时间线标成只读）。
 *
 * 失败理由**原样**用外壳给的那一句（例如"序列型轨道只能给锚点"），
 * 界面不重新措辞 —— 那句理由本身就是用户要照做的动作。
 */
export async function submitMove(
  bridge: TimelineBridge,
  draft: MoveDraft,
): Promise<SetOwnerOutcome> {
  if (draft.clipId.trim().length === 0) {
    return { ok: false, reason: '没有选中片段 —— 拖动必须先落到一个片段上' };
  }
  try {
    const opJson = await bridge.moveClip(draft.clipId, draft.toTrackId, draft.placement);
    await bridge.applyOp(opJson);
    return { ok: true };
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return { ok: false, reason };
  }
}
