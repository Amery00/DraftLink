/**
 * DraftLink · 拖动意图（intent）的生成、夹取与本地账本
 *
 * 职责边界（硬性）：
 * - 拖动**只产生意图**，绝不直接修改任何模型字段（op.proto 设计约束 4：
 *   「op 必须是唯一能修改模型的入口：UI 不得旁路内核直接改字段」）；
 * - 意图要立刻可见（幽灵态，§2 WS2-02），因此本地需要一份 pending 账本；
 * - 被修复/被夹取时**必须产生 RepairNotice**（§1.2：修复绝不静默）——
 *   本模块是前端唯一允许产生「夹取修复」的地方。
 *
 * 追踪条目：WS5、WS2-02（乐观意图）、§1.1（序列型改锚点 / 时间型改位置，两者不可混用）、§1.2（约束修复器）。
 */

import type { Anchor, Clip, Project, Rational, RepairNotice } from '../model/types';
import { TRACK_KIND_SEQUENCE, headAnchor, isDeleted, tailAnchor } from '../model/types';
import { ZERO, add, cmp, formatRational, gte, isNegative, lt, max as maxRational, serializeRational, toMicrosF64 } from '../model/rational';
import { pxToMicros } from './layout';
import type { PendingIntent, Placement } from './layout';

/** 拖动中/刚落下的意图状态。与 proto `IntentState` 对齐，但 UI 只关心这三种。 */
export type UiIntentState = 'PENDING' | 'ACKED' | 'REJECTED';

/** 本地意图账本里的一条记录。 */
export interface UiIntent {
  readonly intentId: string;
  readonly clipId: string;
  readonly actor: string;
  readonly placement: Placement;
  readonly state: UiIntentState;
  readonly createdAtMs: number;
  /** 该意图在本地被夹取时产生的修复提示（随意图一起显示，ack 后由服务端 RepairNotice 接管）。 */
  readonly repairs: readonly RepairNotice[];
}

/**
 * 本地意图账本。
 * `nextSeq` 是**本地展示序号**，只用于给本地 RepairNotice 造一个稳定且唯一的 `opId.seq`：
 * 它**不是**逻辑时钟、绝不被投递（WS2-01：本地时钟不进模型；真正的 opId 由内核分配）。
 * 显式持有它（而不是模块级 let）是为了让账本可测试、可重放。
 */
export interface UiIntentSet {
  readonly intents: readonly UiIntent[];
  readonly nextSeq: number;
}

/** 空账本。 */
export const EMPTY_INTENT_SET: UiIntentSet = { intents: [], nextSeq: 0 };

/** 移动意图的产生结果：意图本体（可能被夹取）+ 必须展示的修复提示。 */
export interface MoveIntentResult {
  readonly intent: UiIntent;
  /** 本次产生意图后账本要推进到的下一个序号。 */
  readonly nextSeq: number;
  readonly repairs: readonly RepairNotice[];
}

function makeNotice(
  rule: string,
  message: string,
  actor: string,
  seq: number,
  before?: Rational,
  after?: Rational,
): RepairNotice {
  return {
    opId: { clock: { lamport: 0, actor: `ui:${actor}`, seq } },
    rule,
    message,
    ...(before !== undefined ? { beforeJson: JSON.stringify({ start: serializeRational(before) }) } : {}),
    ...(after !== undefined ? { afterJson: JSON.stringify({ start: serializeRational(after) }) } : {}),
  };
}

function findClip(project: Project, clipId: string): Clip | undefined {
  for (const clip of project.clips) {
    if (clip.clipId === clipId) {
      return clip;
    }
  }
  return undefined;
}

/** 轨道上的活动片段（未删除），按工程给定顺序。 */
function activeClipsOnTrack(project: Project, trackId: string): readonly Clip[] {
  const result: Clip[] = [];
  for (const clip of project.clips) {
    if (clip.trackId === trackId && !isDeleted(clip)) {
      result.push(clip);
    }
  }
  return result;
}

/**
 * 片段的时间中心（微秒，**仅供拖动落点判定**）。
 * 派生信息不全时返回 undefined —— 不猜；调用点要么跳过该邻居，要么给出可见提示。
 * 这里的浮点只做「指针落在哪个中心之前」的空间比较，结果不写回模型、不参与时间量运算，
 * 因此不违反「时间量禁止浮点」的契约。
 */
function centerMicros(clip: Clip): number | undefined {
  if (clip.derived === undefined) {
    return undefined;
  }
  // 走 `toMicrosF64`（模块唯一的近似出口），而不是在这里手写 `Number(num)/Number(den)`：
  // 手写版在 den 还是 number 的年代能跑，但一旦分子超过 2^53 就会静默丢精度，
  // 而"落点判定"因此会和真正落点不一致。近似值必须从同一个出口出去。
  const start = toMicrosF64(clip.derived.start);
  const duration = toMicrosF64(clip.derived.duration);
  return start + duration / 2;
}

/**
 * 时间型轨道：由「像素位移」算出目标起点。
 *
 * 夹取规则（§1.2 约束修复器，前端侧）：
 *   - 目标起点 < 0（越过时间线原点）→ 夹到 0 并提示；
 *   - 这里**不做**「与邻居重叠就推后」的自动修复：重叠推后属于内核修复器规则
 *     （`overlap_push_back`），前端只负责把结果可见化，不替内核做决定（见 README「原型取舍」）。
 */
export function buildTimedMoveIntent(params: {
  readonly clip: Clip;
  readonly toTrackId: string;
  readonly baseStart: Rational;
  readonly deltaPx: number;
  readonly pxPerSecond: number;
  readonly actor: string;
  readonly createdAtMs: number;
  /** 本地展示序号（由账本的 nextSeq 提供）。 */
  readonly seq: number;
}): MoveIntentResult {
  const { clip, toTrackId, baseStart, deltaPx, pxPerSecond, actor, createdAtMs, seq } = params;
  // 像素 → 微秒换算统一走 layout 的 pxToMicros（向零截断），避免两处各写一份取整规则。
  const deltaMicros = pxToMicros(deltaPx, pxPerSecond);
  const rawStart = add(baseStart, { num: BigInt(deltaMicros), den: 1 });
  const repairs: RepairNotice[] = [];
  let start = rawStart;
  if (lt(rawStart, ZERO)) {
    start = ZERO;
    repairs.push(
      makeNotice(
        'ui_clamp_to_origin',
        `移动被夹取：目标起点 ${formatRational(rawStart)} 早于时间线原点 0，已夹到 0（这是前端预览夹取，最终以内核修复结果为准）。`,
        actor,
        seq,
        rawStart,
        start,
      ),
    );
  }
  const intent: UiIntent = {
    intentId: `local-intent:${clip.clipId}:${seq}`,
    clipId: clip.clipId,
    actor,
    placement: { kind: 'timed_start', trackId: toTrackId, start },
    state: 'PENDING',
    createdAtMs,
    repairs,
  };
  return { intent, nextSeq: seq + 1, repairs };
}

/**
 * 序列型轨道：由「指针在内容坐标系中的 x」算出目标锚点。
 *
 * 序列型轨道的真相是**顺序**，因此拖动产生的是锚点（§1.1 + op.proto `MoveClipOp.to_anchor`）；
 * 用「指针落在哪个片段中线之前」推定插入位置，得到 `Anchor{clipId, before: true}`；
 * 越过全部片段 → 尾部锚点（proto 约定 clipId = "" 且 before = false）；
 * 轨道上没有其他片段 → 头部锚点（clipId = "" 且 before = true）。
 */
export function buildSequenceMoveIntent(params: {
  readonly project: Project;
  readonly clip: Clip;
  readonly toTrackId: string;
  /** 指针在轨道内容坐标系中的 x（px，已扣除滚动偏移）。 */
  readonly pointerContentX: number;
  readonly pxPerSecond: number;
  readonly actor: string;
  readonly createdAtMs: number;
  readonly seq: number;
}): MoveIntentResult {
  const { project, clip, toTrackId, pointerContentX, pxPerSecond, actor, createdAtMs, seq } = params;
  const neighbors = activeClipsOnTrack(project, toTrackId).filter((item) => item.clipId !== clip.clipId);
  const pointerMicros = pointerContentX * (1_000_000 / pxPerSecond);

  const repairs: RepairNotice[] = [];
  let anchor: Anchor = headAnchor();
  let matched = false;
  for (const neighbor of neighbors) {
    const center = centerMicros(neighbor);
    if (center === undefined) {
      // 邻居缺派生位置：跳过它而不是猜。落点仍由锚点表达，内核会给出最终顺序与位置。
      repairs.push(
        makeNotice(
          'ui_neighbor_derived_missing',
          `相邻片段「${neighbor.clipId}」缺少派生位置，落点判定已跳过它；请检查内核派生引擎。`,
          actor,
          seq + repairs.length,
        ),
      );
      continue;
    }
    if (pointerMicros < center) {
      anchor = { clipId: neighbor.clipId, before: true, fallbackAnchor: '' };
      matched = true;
      break;
    }
  }
  if (!matched) {
    anchor = neighbors.length === 0 ? headAnchor() : tailAnchor();
  }

  if (isNegative({ num: BigInt(Math.trunc(pointerMicros)), den: 1 })) {
    // 指针在原点左侧：顺序语义下不构成非法时间（顺序才是真相），只给可见提示。
    repairs.push(
      makeNotice(
        'ui_pointer_before_origin',
        '指针位于时间线原点左侧：序列型轨道按顺序落位（位置由顺序派生），不影响结果。',
        actor,
        seq + repairs.length,
      ),
    );
  }

  const intent: UiIntent = {
    intentId: `local-intent:${clip.clipId}:${seq}`,
    clipId: clip.clipId,
    actor,
    placement: { kind: 'sequence_anchor', trackId: toTrackId, anchor },
    state: 'PENDING',
    createdAtMs,
    repairs,
  };
  return { intent, nextSeq: seq + repairs.length + 1, repairs };
}

/**
 * 通用入口：根据目标轨道类型自动选择语义（序列型 → 锚点；时间型 → 起点）。
 * `pointerContentX` 与 `deltaPx` 分别服务两种语义，调用点（Timeline）两者都知道，因此都给。
 * 失败时返回 `{ error }` 而不是抛异常：UI 要把「意图没产生」也可见化。
 */
export function buildMoveIntent(params: {
  readonly project: Project;
  readonly clipId: string;
  readonly toTrackId: string;
  readonly pointerContentX: number;
  readonly deltaPx: number;
  readonly pxPerSecond: number;
  readonly actor: string;
  readonly createdAtMs: number;
  readonly seq: number;
}): MoveIntentResult | { readonly error: string } {
  const clip = findClip(params.project, params.clipId);
  if (clip === undefined) {
    return { error: `片段「${params.clipId}」不存在，无法产生移动意图。` };
  }
  const track = params.project.tracks.find((item) => item.trackId === params.toTrackId);
  if (track === undefined) {
    return { error: `轨道「${params.toTrackId}」不存在，无法产生移动意图。` };
  }
  if (isDeleted(clip)) {
    return { error: `片段「${params.clipId}」已被并发删除（deletedBy = ${clip.deletedBy}），移动意图未产生。` };
  }
  if (track.kind === TRACK_KIND_SEQUENCE) {
    return buildSequenceMoveIntent({
      project: params.project,
      clip,
      toTrackId: params.toTrackId,
      pointerContentX: params.pointerContentX,
      pxPerSecond: params.pxPerSecond,
      actor: params.actor,
      createdAtMs: params.createdAtMs,
      seq: params.seq,
    });
  }
  // 时间型轨道：起点优先取派生值（内核已给），退而用素材入点（仅为「有东西可拖」，
  // 真实运行时 derived 必然存在；缺失时这条路径不会静默——见 layout 的 start_missing 诊断）。
  const baseStart = clip.derived?.start ?? clip.sourceIn;
  return buildTimedMoveIntent({
    clip,
    toTrackId: params.toTrackId,
    baseStart,
    deltaPx: params.deltaPx,
    pxPerSecond: params.pxPerSecond,
    actor: params.actor,
    createdAtMs: params.createdAtMs,
    seq: params.seq,
  });
}

/** 把一个新意图并入账本：同一片段同一时刻只保留一条未确认意图，新意图覆盖旧的。 */
export function upsertIntent(set: UiIntentSet, next: UiIntent, nextSeq: number): UiIntentSet {
  return {
    intents: [...set.intents.filter((item) => item.clipId !== next.clipId || item.state !== 'PENDING'), next],
    nextSeq: Math.max(set.nextSeq, nextSeq),
  };
}

/** 确认：内核 ack 到达后移除本地意图（此后位置一律以内核 derived 为准）。 */
export function ackIntent(set: UiIntentSet, intentId: string): UiIntentSet {
  return { intents: set.intents.filter((item) => item.intentId !== intentId), nextSeq: set.nextSeq };
}

/**
 * 拒绝：保留意图但标记 REJECTED，让用户看到「这次编辑没生效」而不是东西自己弹回去（§1.2）。
 * 真正的移除由用户关闭提示后调用 `dropIntent`。
 */
export function rejectIntent(set: UiIntentSet, intentId: string, notice: RepairNotice): UiIntentSet {
  return {
    intents: set.intents.map((item) =>
      item.intentId === intentId ? { ...item, state: 'REJECTED', repairs: [...item.repairs, notice] } : item,
    ),
    nextSeq: set.nextSeq,
  };
}

/** 移除意图（用户关闭提示 / 清理）。 */
export function dropIntent(set: UiIntentSet, intentId: string): UiIntentSet {
  return { intents: set.intents.filter((item) => item.intentId !== intentId), nextSeq: set.nextSeq };
}

/** pending 意图 → 布局层输入（layout 只关心 PENDING）。 */
export function toPendingIntents(set: UiIntentSet): PendingIntent[] {
  const result: PendingIntent[] = [];
  for (const item of set.intents) {
    if (item.state !== 'PENDING') {
      continue;
    }
    result.push({
      intentId: item.intentId,
      clipId: item.clipId,
      actor: item.actor,
      placement: item.placement,
      createdAtMs: item.createdAtMs,
    });
  }
  return result;
}

/** 收集所有意图上的本地修复提示（供 RepairBanner 展示）。 */
export function collectIntentRepairs(set: UiIntentSet): RepairNotice[] {
  const result: RepairNotice[] = [];
  for (const item of set.intents) {
    for (const notice of item.repairs) {
      result.push(notice);
    }
  }
  return result;
}

/** 比较两个落点是否等价（用于判断拖动是否真的产生了变化，避免空意图噪音）。 */
export function samePlacement(a: Placement, b: Placement): boolean {
  if (a.kind !== b.kind || a.trackId !== b.trackId) {
    return false;
  }
  if (a.kind === 'timed_start' && b.kind === 'timed_start') {
    return cmp(a.start, b.start) === 0;
  }
  if (a.kind === 'sequence_anchor' && b.kind === 'sequence_anchor') {
    return a.anchor.clipId === b.anchor.clipId && a.anchor.before === b.anchor.before;
  }
  return false;
}

/** 目标起点是否合法（≥ 0）。规则集中在此，避免各处重复写。 */
export function isPlacementValid(placement: Placement): boolean {
  if (placement.kind === 'timed_start') {
    return gte(placement.start, ZERO);
  }
  return true;
}

/** 供 UI 显示的落点摘要（中文，不含浮点近似）。 */
export function describePlacement(placement: Placement): string {
  if (placement.kind === 'timed_start') {
    return `起点 ${formatRational(placement.start)}`;
  }
  if (placement.anchor.clipId === '') {
    return placement.anchor.before ? '插入轨道头部' : '追加到轨道尾部';
  }
  return placement.anchor.before ? `插到「${placement.anchor.clipId}」之前` : `插到「${placement.anchor.clipId}」之后`;
}

/** 取两个起点中的较大者（供 UI 在夹取后保持单调时使用）。 */
export function laterOf(a: Rational, b: Rational): Rational {
  return maxRational(a, b);
}
