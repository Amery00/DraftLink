/**
 * DraftLink · 时间线布局（纯函数，无 React、无副作用）
 *
 * 职责：把渲染视图（`RenderProject`：工程元数据 + 轨道 + 派生区间）的轨道/片段 + 未确认意图，
 * 算成屏幕布局（每条轨道上每个片段的 x/width，
 * 含缩放与滚动偏移）。**这是 UI 里唯一允许把微秒变像素的地方**，其余组件只消费结果。
 *
 * 追踪条目：
 * - WS5（前端包）；
 * - §1.1 序列型/时间型双轨道语义：序列型「顺序为真相、位置由顺序 + 时长派生」，
 *   时间型「位置为真相」；
 * - §2 WS2-02 / op.proto `Intent`：UI 显示的是「已确认状态 + 未确认本地意图」的合成结果；
 * - §1.2 约束修复器：修复可见化 —— 本模块只产出诊断（diagnostics），不吞任何异常。
 *
 * 【派生位置的兜底纪律】
 * 序列型片段的位置**只来自内核回填的 `derived.start`**，前端不自造位置：
 *   - `derived` 缺失 → 记 `derived_missing` 诊断并**跳过该片段渲染**（不猜位置、不落到 0）；
 *   - `duration` 缺失或 ≤ 0 → 记 `duration_invalid` 诊断并跳过（否则其后所有片段位置无从推导）。
 * 唯一的例外是**幽灵态预览**（未确认意图）：它必须在本地算出「松手后会落在哪」，
 * 否则无法给出拖动预览。该例外被严格限定：只对「意图命中的那一条轨道」、
 * 只对确认态位置已知的片段生效（见 deriveSequenceStarts 的注释）。
 */

import type { Anchor, Rational, RepairNotice, TrackKind } from '../model/types';
import { TRACK_KIND_SEQUENCE } from '../model/types';
import type { RenderClip, RenderProject, RenderTrack } from '../model/render';
import { add, formatRational, fromMicros, gte, lt, toFrames, toMicrosWhole } from '../model/rational';

/** 默认轨道行高（px）。真实工作台会做「紧凑/舒适」两档（阶段 1），本包只给一档。 */
export const DEFAULT_TRACK_HEIGHT_PX = 56;

/** 默认每秒像素数（缩放比例 = pxPerSecond / 1_000_000 微秒）。 */
export const DEFAULT_PX_PER_SECOND = 100;

/** 最小片段宽度（px）：零时长被修复成 1 帧后仍要能看见并点中（§1.2 修复可见化）。 */
export const MIN_CLIP_WIDTH_PX = 8;

/**
 * 布局诊断码。每个码都对应一条面向用户的中文说明（见 layoutIssueToNotice / RepairBanner 的 RULE_LABELS）。
 * 刻意不预留未使用的码：原型期只声明真的会发生的错误，避免「声明了却没人报」的假安全感。
 */
export type LayoutIssueCode =
  | 'track_unknown_for_pending'
  | 'clip_unknown'
  | 'derived_missing'
  | 'duration_invalid'
  | 'anchor_unresolved'
  | 'start_missing';

/** 一条布局诊断。绝不静默：调用方（App / RepairBanner）必须能让用户看到。 */
export interface LayoutIssue {
  readonly code: LayoutIssueCode;
  /** 面向用户的中文说明。 */
  readonly message: string;
  /** 相关片段 id（若适用）。 */
  readonly clipId?: string;
  /** 相关轨道 id（若适用）。 */
  readonly trackId?: string;
}

/** 未确认意图的落点。两种语义互斥，用 union 强制调用点选一种（§1.1）。 */
export type Placement =
  | { readonly kind: 'sequence_anchor'; readonly trackId: string; readonly anchor: Anchor }
  | { readonly kind: 'timed_start'; readonly trackId: string; readonly start: Rational };

/** 一条覆盖层：未确认意图的幽灵态（半透明 + 虚线轮廓由 Timeline.tsx/CSS 负责）。 */
export interface PendingIntent {
  /** 本地意图 id（用于 ack/reject 时精确移除）。 */
  readonly intentId: string;
  readonly clipId: string;
  readonly actor: string;
  readonly placement: Placement;
  readonly createdAtMs: number;
}

/** 已确认状态下的一个片段布局。 */
export interface ClipLayoutEntry {
  readonly clipId: string;
  readonly trackId: string;
  readonly trackKind: TrackKind;
  readonly kind: 'clip';
  /** 落点（微秒）。 */
  readonly start: Rational;
  readonly duration: Rational;
  readonly startMicros: number;
  readonly durationMicros: number;
  /** 相对轨道内容原点的像素位置（缩放 + 滚动偏移之后）。 */
  readonly x: number;
  readonly width: number;
  /** 该片段的**确认态**派生位置是否缺失（true 时不会出现在本列表中，仅用于诊断联动）。 */
  readonly derivedMissing: boolean;
}

/** 幽灵态布局：未确认意图的预览位置。 */
export interface GhostLayoutEntry {
  readonly intentId: string;
  readonly clipId: string;
  readonly actor: string;
  readonly trackId: string;
  readonly trackKind: TrackKind;
  readonly kind: 'ghost';
  readonly start: Rational;
  readonly duration: Rational;
  readonly startMicros: number;
  readonly durationMicros: number;
  readonly x: number;
  readonly width: number;
  readonly derivedMissing: boolean;
  /** 拖动到别的轨道时为 true（UI 需额外标出「将移动到 XX 轨」）。 */
  readonly crossTrack: boolean;
}

/** 一条轨道 + 其上的确认态片段 + 幽灵态覆盖层。 */
export interface TrackRowLayout {
  readonly trackId: string;
  readonly kind: TrackKind;
  readonly index: number;
  readonly locked: boolean;
  readonly ownerHint: string;
  readonly y: number;
  readonly height: number;
  readonly clips: readonly ClipLayoutEntry[];
  readonly ghosts: readonly GhostLayoutEntry[];
}

/** 布局总结果。 */
export interface TimelineLayout {
  readonly rows: readonly TrackRowLayout[];
  readonly tracksById: ReadonlyMap<string, TrackRowLayout>;
  readonly pxPerSecond: number;
  readonly scrollLeftPx: number;
  /** 内容总宽度（px）= 片段最右端 + 视口余量；用于撑开滚动容器。 */
  readonly contentWidthPx: number;
  readonly frameRate: Rational;
  readonly issues: readonly LayoutIssue[];
}

/** 布局输入选项。 */
export interface LayoutOptions {
  readonly pxPerSecond: number;
  readonly scrollLeftPx: number;
  /** 单条轨道行高；默认 DEFAULT_TRACK_HEIGHT_PX。 */
  readonly trackHeightPx?: number;
  /** 右端留白（px），方便把片段拖过末尾；默认 240。 */
  readonly tailPaddingPx?: number;
}

/** 像素 → 微秒的换算系数（1 微秒对应的像素数）。**唯一**的浮点出口，且只用于布局。 */
function microsPerPixel(pxPerSecond: number): number {
  return 1_000_000 / pxPerSecond;
}

/** 微秒 → 像素（渲染用近似值，允许浮点：它不进模型）。 */
export function microsToPx(micros: number, pxPerSecond: number): number {
  return (micros / 1_000_000) * pxPerSecond;
}

/** 像素 → 微秒（拖动换算用；向零取整，保证不产生小数微秒）。 */
export function pxToMicros(px: number, pxPerSecond: number): number {
  return Math.trunc(px * microsPerPixel(pxPerSecond));
}

/**
 * 微秒整数 → `Rational`。
 * 微秒本身就是时间量的最小单位（proto `Rational` 表示「有理数微秒」），
 * 因此这里 `num = micros, den = 1` 是**精确**的，不引入任何近似或舍入。
 */
export function microsToRational(micros: number): Rational {
  if (!Number.isInteger(micros)) {
    throw new Error(`微秒必须是整数，实际为 ${micros}（时间量禁止浮点）`);
  }
  return fromMicros(micros);
}

/**
 * 像素 → 帧号（拖动吸附用，向零截断）。
 *
 * ⚠️ `frameRate` 的单位是**帧/秒**（与内核一致），不是秒/帧。
 * 这里**借用** [`toFrames`] 而不是自己再算一遍：吸附判定与第 173 行的落点计算
 * 必须用同一条换算，否则"吸到的帧"与"落到的帧"会悄悄不一致。
 */
export function pxToFrames(px: number, pxPerSecond: number, frameRate: Rational): number {
  return toFrames(microsToRational(microsToPx(px, pxPerSecond)), frameRate);
}

function microsToX(micros: number, options: Required<LayoutOptions>): number {
  return microsToPx(micros, options.pxPerSecond) - options.scrollLeftPx;
}

function withDefaults(options: LayoutOptions): Required<LayoutOptions> {
  return {
    pxPerSecond: options.pxPerSecond,
    scrollLeftPx: options.scrollLeftPx,
    trackHeightPx: options.trackHeightPx ?? DEFAULT_TRACK_HEIGHT_PX,
    tailPaddingPx: options.tailPaddingPx ?? 240,
  };
}

function clampWidth(durationMicros: number, pxPerSecond: number): number {
  return Math.max(MIN_CLIP_WIDTH_PX, microsToPx(durationMicros, pxPerSecond));
}

/** 活动片段（未删除）按输入顺序。原型期**不重排**：顺序即内核给出的顺序（见 README 原型取舍）。 */
function activeClipsOfTrack(project: RenderProject, trackId: string): RenderClip[] {
  const result: RenderClip[] = [];
  for (const clip of project.clips) {
    if (clip.trackId !== trackId) {
      continue;
    }
    // `deletedBy` 缺失 = 这份渲染视图天生只含活片段（外壳快照就是这样）；
    // 演示数据里它是必填字段。两种来源用同一条判定，避免"按来源分支"。
    if (clip.deletedBy !== undefined && clip.deletedBy !== '') {
      continue;
    }
    result.push(clip);
  }
  return result;
}

function findClip(project: RenderProject, clipId: string): RenderClip | undefined {
  for (const clip of project.clips) {
    if (clip.clipId === clipId) {
      return clip;
    }
  }
  return undefined;
}

/**
 * 取片段时长：**永远不猜**。
 * 序列型优先用 derived.duration（派生引擎的结果），确认态下缺失即报错；
 * 时间型可以用 clip.duration（proto 注释：duration 是 source_out - source_in 的派生缓存）。
 */
function durationOfConfirmed(
  clip: RenderClip,
  track: RenderTrack,
): { duration: Rational } | { issue: LayoutIssue } {
  if (clip.derived !== undefined) {
    if (lt(clip.derived.duration, fromMicros(1))) {
      return {
        issue: {
          code: 'duration_invalid',
          clipId: clip.clipId,
          trackId: track.trackId,
          message: `片段「${clip.clipId}」的派生时长 ${formatRational(clip.derived.duration)} 不合法（必须 > 0），已跳过渲染。`,
        },
      };
    }
    return { duration: clip.derived.duration };
  }
  if (track.kind === TRACK_KIND_SEQUENCE) {
    return {
      issue: {
        code: 'derived_missing',
        clipId: clip.clipId,
        trackId: track.trackId,
        message: `片段「${clip.clipId}」缺少派生位置（derived），前端不猜位置，已跳过渲染；请检查内核派生引擎是否已回填。`,
      },
    };
  }
  if (clip.duration === undefined || lt(clip.duration, fromMicros(1))) {
    return {
      issue: {
        code: 'duration_invalid',
        clipId: clip.clipId,
        trackId: track.trackId,
        message: `片段「${clip.clipId}」的时长缺失或不合法（必须 > 0），已跳过渲染。`,
      },
    };
  }
  return { duration: clip.duration };
}

/** 确认态起点：序列型只认 derived.start；时间型认 derived.start，缺失则退回 clip 的锚点语义（0）并报 start_missing。 */
function startOfConfirmed(
  clip: RenderClip,
  track: RenderTrack,
): { start: Rational } | { issue: LayoutIssue } {
  if (clip.derived !== undefined) {
    return { start: clip.derived.start };
  }
  if (track.kind === TRACK_KIND_SEQUENCE) {
    return {
      issue: {
        code: 'derived_missing',
        clipId: clip.clipId,
        trackId: track.trackId,
        message: `片段「${clip.clipId}」缺少派生位置（derived），前端不猜位置，已跳过渲染；请检查内核派生引擎是否已回填。`,
      },
    };
  }
  return {
    issue: {
      code: 'start_missing',
      clipId: clip.clipId,
      trackId: track.trackId,
      message: `片段「${clip.clipId}」缺少起点（时间型轨道既无 derived.start 也无数据库位置），已跳过渲染而不是默认放到 0。`,
    },
  };
}

/**
 * 幽灵态预览：按「顺序 + 时长」算序列型轨道上每个片段的起点。
 *
 * 【为什么这里允许前端派生】未确认意图必须立刻给出落点预览，而内核还没回填 derived；
 * 这不是「前端自造位置」，而是**一次性的、只读的预览投影**：
 * 计算完成后不会写回模型，ack 到达后一切以内核 derived 为准。
 *
 * 输入 spans 必须已按轨道顺序给出（确认态顺序，或「移除被拖动片段后插回目标位置」的顺序）。
 * 返回的 Map 只包含全部位置可推导的片段；遇到无法推导的输入返回 issue 而非猜测值。
 */
function deriveSequenceStarts(
  spans: readonly { readonly clipId: string; readonly duration: Rational }[],
): { readonly starts: ReadonlyMap<string, Rational>; readonly issue?: LayoutIssue } {
  const starts = new Map<string, Rational>();
  let cursor = fromMicros(0);
  for (const span of spans) {
    if (lt(span.duration, fromMicros(1))) {
      return {
        starts,
        issue: {
          code: 'duration_invalid',
          clipId: span.clipId,
          message: `无法推导预览位置：片段「${span.clipId}」时长非法（必须 > 0）。`,
        },
      };
    }
    starts.set(span.clipId, cursor);
    cursor = add(cursor, span.duration);
  }
  return { starts };
}

/**
 * 解析锚点到「插入下标」。
 * 契约（proto `Anchor`，语义已定为规范 K-02）：
 *   - `clip_id` 为空串（内核侧为 None）时**只看 `before`**：true = 轨道头部，false = 轨道尾部；
 *   - `clip_id` 非空时锚到该片段：before = 插在它之前，否则插在它之后；
 *   - `clip_id` 非空但目标片段不在轨道上（并发的删除/移动）→ 记 `anchor_unresolved`，
 *     按「追加到轨道尾部」处理并**必须让用户看到**（这是并发场景的常见修复，不能静默）。
 */
function resolveAnchorIndex(
  anchor: Anchor,
  ordered: readonly RenderClip[],
  trackId: string,
): { readonly index: number } | { readonly issue: LayoutIssue } {
  if (anchor.clipId === '') {
    return { index: anchor.before ? 0 : ordered.length };
  }
  const at = ordered.findIndex((clip) => clip.clipId === anchor.clipId);
  if (at < 0) {
    return {
      issue: {
        code: 'anchor_unresolved',
        clipId: anchor.clipId,
        trackId,
        message: `锚点片段「${anchor.clipId}」不在轨道上（可能已被并发删除或移动），本次落点按追加到轨道尾部处理，请确认。`,
      },
    };
  }
  return { index: anchor.before ? at : at + 1 };
}

/** 取片段时长用于**预览**：derived 优先，其次 clip.duration；两者都非法则返回 undefined（调用点报诊断）。 */
function previewDuration(clip: RenderClip): Rational | undefined {
  if (clip.derived !== undefined && gte(clip.derived.duration, fromMicros(1))) {
    return clip.derived.duration;
  }
  if (clip.duration !== undefined && gte(clip.duration, fromMicros(1))) {
    return clip.duration;
  }
  return undefined;
}

/**
 * 主入口：算出整张时间线的布局。
 *
 * @param project 已确认状态（内核快照）
 * @param pendingIntents 未确认本地意图（幽灵态来源，§2 WS2-02）
 * @param options 缩放 / 滚动 / 行高
 */
export function computeTimelineLayout(
  project: RenderProject,
  pendingIntents: readonly PendingIntent[] = [],
  options: LayoutOptions = { pxPerSecond: DEFAULT_PX_PER_SECOND, scrollLeftPx: 0 },
): TimelineLayout {
  const opts = withDefaults(options);
  const issues: LayoutIssue[] = [];

  // 1) 轨道按 index 升序（index 是工程层序的真相）。
  const orderedTracks = [...project.tracks].sort((a, b) => a.index - b.index);

  // 2) 确认态：每条轨道算出片段列表（跳过无法定位的片段，绝不猜）。
  const confirmedByTrack = new Map<string, ClipLayoutEntry[]>();
  const confirmedClipsByTrack = new Map<string, RenderClip[]>();
  for (const track of orderedTracks) {
    const clips = activeClipsOfTrack(project, track.trackId);
    const entries: ClipLayoutEntry[] = [];
    for (const clip of clips) {
      const durationResult = durationOfConfirmed(clip, track);
      if ('issue' in durationResult) {
        issues.push(durationResult.issue);
        continue;
      }
      const startResult = startOfConfirmed(clip, track);
      if ('issue' in startResult) {
        issues.push(startResult.issue);
        continue;
      }
      const startMicros = toMicrosWhole(startResult.start);
      const durationMicros = toMicrosWhole(durationResult.duration);
      entries.push({
        clipId: clip.clipId,
        trackId: track.trackId,
        trackKind: track.kind,
        kind: 'clip',
        start: startResult.start,
        duration: durationResult.duration,
        startMicros,
        durationMicros,
        x: microsToX(startMicros, opts),
        width: clampWidth(durationMicros, opts.pxPerSecond),
        derivedMissing: false,
      });
    }
    confirmedByTrack.set(track.trackId, entries);
    confirmedClipsByTrack.set(track.trackId, clips);
  }

  // 3) 幽灵态：每个未确认意图独立计算，多个意图可叠加（并发意图同时可见）。
  const ghostsByTrack = new Map<string, GhostLayoutEntry[]>();
  for (const intent of pendingIntents) {
    const clip = findClip(project, intent.clipId);
    if (clip === undefined) {
      issues.push({
        code: 'clip_unknown',
        clipId: intent.clipId,
        message: `未确认意图引用了不存在的片段「${intent.clipId}」，已忽略该意图的预览。`,
      });
      continue;
    }
    const targetTrack = orderedTracks.find((track) => track.trackId === intent.placement.trackId);
    if (targetTrack === undefined) {
      issues.push({
        code: 'track_unknown_for_pending',
        clipId: intent.clipId,
        trackId: intent.placement.trackId,
        message: `未确认意图想把片段「${intent.clipId}」移到不存在的轨道「${intent.placement.trackId}」，已忽略该意图的预览。`,
      });
      continue;
    }
    const duration = previewDuration(clip);
    if (duration === undefined) {
      issues.push({
        code: 'duration_invalid',
        clipId: intent.clipId,
        trackId: targetTrack.trackId,
        message: `无法预览片段「${intent.clipId}」的落点：其时长缺失或 ≤ 0。`,
      });
      continue;
    }

    const crossTrack = targetTrack.trackId !== clip.trackId;
    const committedOnTarget: readonly RenderClip[] = confirmedClipsByTrack.get(targetTrack.trackId) ?? [];
    // 跨轨移动时，目标轨道上还没有这个片段；同轨移动时先摘掉它再插回，得到「松手后的顺序」。
    const base = crossTrack ? [...committedOnTarget] : committedOnTarget.filter((item) => item.clipId !== clip.clipId);

    let start: Rational | undefined;
    let derivedMissing = false;

    if (intent.placement.kind === 'timed_start') {
      if (targetTrack.kind === TRACK_KIND_SEQUENCE) {
        // 语义冲突：序列型轨道的位置是派生的，不能被「绝对起点」直接指定。
        issues.push({
          code: 'start_missing',
          clipId: intent.clipId,
          trackId: targetTrack.trackId,
          message: `片段「${intent.clipId}」被以「绝对起点」移动，但轨道「${targetTrack.trackId}」是序列型（位置派生），预览落点按锚点语义处理。`,
        });
        const tailIndex = base.length;
        const spans = insertSpanAt(base, clip, duration, tailIndex);
        const derived = deriveSequenceStarts(spans);
        start = derived.starts.get(clip.clipId);
        derivedMissing = start === undefined;
        if (derived.issue !== undefined) {
          issues.push(derived.issue);
        }
      } else {
        start = intent.placement.start;
      }
    } else {
      // 锚点语义：proto 约定「clipId 为空串 = 轨道头/尾」，与 resolveAnchorIndex 一致。
      const resolved = resolveAnchorIndex(intent.placement.anchor, base, targetTrack.trackId);
      if ('issue' in resolved) {
        issues.push({ ...resolved.issue, clipId: intent.clipId });
      }
      const index = 'issue' in resolved ? base.length : resolved.index;
      const spans = insertSpanAt(base, clip, duration, index);
      const derived = deriveSequenceStarts(spans);
      start = derived.starts.get(clip.clipId);
      derivedMissing = start === undefined;
      if (derived.issue !== undefined) {
        issues.push(derived.issue);
      }
    }

    if (start === undefined) {
      // 预览无法定位：报诊断并跳过幽灵态（提交结果仍以内核为准，不影响真值）。
      issues.push({
        code: 'derived_missing',
        clipId: intent.clipId,
        trackId: targetTrack.trackId,
        message: `片段「${intent.clipId}」的幽灵态预览无法定位（缺派生/时长信息），已跳过预览；松手后仍以内核结果为准。`,
      });
      continue;
    }

    const startMicros = toMicrosWhole(start);
    const durationMicros = toMicrosWhole(duration);
    const list = ghostsByTrack.get(targetTrack.trackId) ?? [];
    list.push({
      intentId: intent.intentId,
      clipId: intent.clipId,
      actor: intent.actor,
      trackId: targetTrack.trackId,
      trackKind: targetTrack.kind,
      kind: 'ghost',
      start,
      duration,
      startMicros,
      durationMicros,
      x: microsToX(startMicros, opts),
      width: clampWidth(durationMicros, opts.pxPerSecond),
      derivedMissing,
      crossTrack,
    });
    ghostsByTrack.set(targetTrack.trackId, list);
  }

  // 4) 组装行。
  const rows: TrackRowLayout[] = orderedTracks.map((track, rowIndex) => ({
    trackId: track.trackId,
    kind: track.kind,
    index: track.index,
    locked: track.locked,
    ownerHint: track.ownerHint ?? '',
    y: rowIndex * opts.trackHeightPx,
    height: opts.trackHeightPx,
    clips: confirmedByTrack.get(track.trackId) ?? [],
    ghosts: ghostsByTrack.get(track.trackId) ?? [],
  }));

  const tracksById = new Map<string, TrackRowLayout>();
  for (const row of rows) {
    tracksById.set(row.trackId, row);
  }

  // 5) 内容宽度：所有片段的右端最大者 + 末尾留白（滚动容器用它撑开）。
  let maxRightPx = 0;
  for (const row of rows) {
    for (const entry of row.clips) {
      maxRightPx = Math.max(maxRightPx, entry.x + entry.width);
    }
    for (const ghost of row.ghosts) {
      maxRightPx = Math.max(maxRightPx, ghost.x + ghost.width);
    }
  }
  const scrollOffsetPx = opts.scrollLeftPx;
  const contentWidthPx = Math.max(maxRightPx + scrollOffsetPx + opts.tailPaddingPx, 480);

  return {
    rows,
    tracksById,
    pxPerSecond: opts.pxPerSecond,
    scrollLeftPx: opts.scrollLeftPx,
    contentWidthPx,
    frameRate: project.frameRate,
    issues,
  };
}

/** 在预览顺序里把「被拖动片段」插到指定下标（返回新数组，不改入参）。 */
function insertSpanAt(
  base: readonly RenderClip[],
  moving: RenderClip,
  duration: Rational,
  index: number,
): { readonly clipId: string; readonly duration: Rational }[] {
  const clampedIndex = Math.max(0, Math.min(index, base.length));
  const spans: { clipId: string; duration: Rational }[] = [];
  for (let i = 0; i < base.length; i += 1) {
    if (i === clampedIndex) {
      spans.push({ clipId: moving.clipId, duration });
    }
    const item = base[i];
    if (item === undefined) {
      continue;
    }
    const itemDuration = previewDuration(item);
    if (itemDuration === undefined) {
      // 预览顺序里出现无法定时长的片段：保留占位信息由 deriveSequenceStarts 报诊断。
      spans.push({ clipId: item.clipId, duration: fromMicros(0) });
      continue;
    }
    spans.push({ clipId: item.clipId, duration: itemDuration });
  }
  if (clampedIndex >= base.length) {
    spans.push({ clipId: moving.clipId, duration });
  }
  return spans;
}

/**
 * 把布局诊断转成 `RepairNotice`，让「缺失派生」这类硬错误也能进修复提示条（§1.2：修复绝不静默）。
 * 说明：这不是「内核修复器」，而是前端把「渲染被跳过」这件事显式告诉用户。
 * actor 用 `ui:local-layout`、lamport 用 0：它**不是**一个模型操作，只是本地渲染侧的自述，
 * 因此绝不会被当作 op 投递（传输层只接受内核产生的 op）。
 */
export function layoutIssueToNotice(issue: LayoutIssue, index: number): RepairNotice {
  return {
    opId: { clock: { lamport: 0, actor: 'ui:local-layout', seq: index } },
    rule: `ui_layout_${issue.code}`,
    message: issue.message,
  };
}

/** 判断两个布局条目是否在时间上重叠（**只用于诊断/提示**，绝不用于阻止编辑，见软占用语义）。 */
export function overlaps(
  a: { readonly start: Rational; readonly duration: Rational },
  b: { readonly start: Rational; readonly duration: Rational },
): boolean {
  const aEnd = add(a.start, a.duration);
  const bEnd = add(b.start, b.duration);
  return lt(a.start, bEnd) && lt(b.start, aEnd);
}
