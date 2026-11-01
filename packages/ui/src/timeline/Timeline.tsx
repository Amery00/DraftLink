/**
 * DraftLink · 时间线渲染（阶段 0 纵切骨架里 UI 层的主体）
 *
 * 本组件的纪律（硬性）：
 * 1. **不持有模型状态**：片段位置来自 `layout`（纯函数结果），组件只做渲染；
 * 2. **拖动只产生意图**：pointermove 期间绝不修改任何片段数据，只回调 `onMoveIntent`；
 *    已确认位置从不动，「松手后会落到哪」由 `layout` 输出为幽灵态（半透明 + 虚线轮廓）；
 * 3. **不用 `locked` 阻止编辑**：轨道锁定是段落所有权提醒（§7），不是互斥锁；
 * 4. pointer events + **指针捕获**（setPointerCapture），保证快速拖动时事件不丢。
 *
 * 追踪条目：WS5、§1.1（序列型/时间型双语义）、§2 WS2-02（幽灵态）、§7（软占用不是锁）、§1.2（修复可见化）。
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import type { JSX, KeyboardEvent as ReactKeyboardEvent, PointerEvent as ReactPointerEvent } from 'react';
import type { RepairNotice, TrackKind } from '../model/types';
import { TRACK_KIND_SEQUENCE } from '../model/types';
import type { RenderProject, RenderTrack } from '../model/render';
import { add, div, formatRational, fromMicros, lt, toMicrosWhole } from '../model/rational';
import type { GhostLayoutEntry, LayoutIssue, PendingIntent, Placement, TimelineLayout } from './layout';
import { computeTimelineLayout, microsToRational } from './layout';
import type { PresenceCursor, PresenceRange, SoftLock } from './PresenceLayer';
import { PresenceLayer } from './PresenceLayer';
import { SegmentBadgeLayer } from './SegmentBadgeLayer';
import { RepairBanner } from './RepairBanner';

/** 方向键一次移动的像素量（无鼠标时的可达性路径；也用于键盘微调）。 */
export const KEYBOARD_STEP_PX = 12;

/** 判定「真的在拖」的最小位移（px）：低于它就是点击，不产生意图噪音。 */
export const DRAG_THRESHOLD_PX = 2;

/** 拖动状态：纯交互态，**不进模型**。 */
interface DragState {
  readonly pointerId: number;
  readonly clipId: string;
  readonly fromTrackId: string;
  /** 按下时的内容坐标 x（px，已含滚动偏移）：位移的原点。 */
  readonly grabContentX: number;
  /** 时间型轨道用：按下时该片段的起点（微秒），位移叠加在它上面。 */
  readonly baseStartMicros: number;
  /** 当前指针的内容坐标 x（px，已扣除滚动偏移）——幽灵态预览就落在这里。 */
  pointerContentX: number;
  deltaPx: number;
  moved: boolean;
}

/** 拖动产生的移动意图请求（App 负责把它变成 op / 更新 pending 账本）。 */
export interface MoveIntentRequest {
  readonly clipId: string;
  readonly toTrackId: string;
  /** 目标轨道类型：调用方据此选择锚点语义或起点语义（§1.1）。 */
  readonly toTrackKind: TrackKind;
  /**
   * **落点**（第 90 轮）：由 Timeline 在松手的同一个地方算好，App 直接用它提交 op。
   *
   * 为什么不让 App 再算一遍：像素→锚点/起点的换算必须与拖动预览用**同一条规则**，
   * 否则"预览落在这里、提交落到那里"会是最难查的一类不一致（幽灵态骗人）。
   */
  readonly placement: Placement;
  /** 序列型：指针在内容坐标系里的 x（px）。 */
  readonly pointerContentX: number;
  /** 时间型：相对按下位置的累计位移（px）。 */
  readonly deltaPx: number;
  /** 人读摘要（中文），仅用于调试面板/日志。 */
  readonly summary: string;
}

export interface TimelineProps {
  /**
   * 渲染视图（见 `model/render.ts`）：演示态是 `demoProject` 的完整工程，
   * 接上外壳时是 `derive_snapshot` 的只读快照。**两种来源都只用来画**。
   */
  readonly project: RenderProject;
  /** 未确认意图（幽灵态来源）。 */
  readonly pendingIntents: readonly PendingIntent[];
  readonly pxPerSecond: number;
  /** 滚动偏移（px）：由外层容器提供，滚动事件回调 onScrollChange。 */
  readonly scrollLeftPx: number;
  /** 滚动事件（App 记录下来再传回 scrollLeftPx，形成受控滚动）。 */
  readonly onScrollChange?: (scrollLeftPx: number) => void;
  readonly trackHeightPx?: number;
  readonly onMoveIntent: (request: MoveIntentRequest) => void;
  readonly onSelectClip?: (clipId: string) => void;
  /**
   * **只读**（第 89 轮起；第 90 轮改成只看治理态）：拖动/键盘编辑现在**会真的提交 op**
   * （第 90 轮补的 G-99），因此这里只应因为**授权**（治理只读）而禁用，
   * 不再因为"数据来自外壳"而禁用 —— 那是上一轮临时的诚实做法。
   */
  readonly readOnly?: boolean;
  /** 软占用提示（**不阻塞编辑**，见 PresenceLayer 注释）。 */
  readonly softLocks?: readonly SoftLock[];
  /** 协作者光标与区间高亮（presence 不落库、不参与收敛，WS2-03）。 */
  readonly cursors?: readonly PresenceCursor[];
  readonly ranges?: readonly PresenceRange[];
  /** 额外的修复提示（例如 App 从内核收到的 RepairNotice），与本地夹取提示一起展示。 */
  readonly notices?: readonly RepairNotice[];
  readonly onDismissNotices?: () => void;
  /**
   * 布局诊断回调（可选）。
   * 设计意图：`layout` 只在这里算**一次**（App 需要这些诊断进提示条，但不该再算一遍布局），
   * 因此把诊断向上抛而不是让上层重复调用 computeTimelineLayout。
   */
  readonly onLayoutIssues?: (issues: readonly LayoutIssue[]) => void;
  /**
   * 是否在时间线下方就地列出布局诊断（默认 true）。
   * 独立使用 Timeline（不接 RepairBanner）时需要它；接了自己提示条的 App 传 false，避免同一诊断出现两遍。
   */
  readonly showIssueList?: boolean;
}

function findTrack(project: RenderProject, trackId: string): RenderTrack | undefined {
  return project.tracks.find((track) => track.trackId === trackId);
}

/** 从数据属性里读轨道 id（`data-*` 只有 string，取值即可，无需类型断言）。 */
function readDataTrackId(target: EventTarget | null): string | undefined {
  if (!(target instanceof Element)) {
    return undefined;
  }
  const host = target.closest('[data-track-id]');
  if (host === null) {
    return undefined;
  }
  const value = host.getAttribute('data-track-id');
  return value === null ? undefined : value;
}

/**
 * 取屏幕坐标下的元素。
 * 为什么不能直接用 `event.target`：指针捕获期间所有事件都派发到**被捕获的片段元素**，
 * 于是「拖动跨轨」时 `event.target` 永远是原来那条轨道的行 —— 落点会算错。
 * 因此拖动中一律用 `document.elementFromPoint` 反查真实命中元素。
 */
function elementAtPoint(clientX: number, clientY: number): Element | undefined {
  const element = document.elementFromPoint(clientX, clientY);
  return element === null ? undefined : element;
}

export function Timeline(props: TimelineProps): JSX.Element {
  const {
    project,
    pendingIntents,
    pxPerSecond,
    scrollLeftPx,
    onScrollChange,
    trackHeightPx,
    onMoveIntent,
    onSelectClip,
    softLocks,
    cursors,
    ranges,
    notices,
    onDismissNotices,
    onLayoutIssues,
    showIssueList,
    readOnly,
  } = props;

  const [drag, setDrag] = useState<DragState | null>(null);
  const [pointerTrackId, setPointerTrackId] = useState<string | null>(null);
  const [selectedClipId, setSelectedClipId] = useState<string | null>(null);
  const scrollerRef = useRef<HTMLDivElement | null>(null);

  const contentXOf = useCallback(
    (clientX: number): number => {
      const rect = scrollerRef.current?.getBoundingClientRect();
      const left = rect === undefined ? 0 : rect.left;
      // 内容坐标 = 视口坐标 - 容器左边界 + 已滚动距离；后面统一用它做所有换算。
      return clientX - left + scrollLeftPx;
    },
    [scrollLeftPx],
  );

  // 拖动中的幽灵态预览：只对「被拖动的那一个片段」临时插入一条 pending 意图。
  // 组件自身仍然不持有模型状态 —— 这条意图是纯渲染输入，松手即消失。
  const previewIntents: PendingIntent[] = [...pendingIntents];
  if (drag !== null && drag.moved) {
    const targetTrackId = pointerTrackId ?? drag.fromTrackId;
    const targetTrack = findTrack(project, targetTrackId);
    const baseStartMicros = drag.baseStartMicros;
    if (targetTrack !== undefined) {
      const placement: Placement =
        targetTrack.kind === TRACK_KIND_SEQUENCE
          ? {
              kind: 'sequence_anchor',
              trackId: targetTrack.trackId,
              anchor: resolveDragAnchor(project, targetTrack.trackId, drag.clipId, drag.pointerContentX, pxPerSecond),
            }
          : {
              kind: 'timed_start',
              trackId: targetTrack.trackId,
              start: microsToRational(baseStartMicros + Math.trunc(drag.deltaPx * (1_000_000 / pxPerSecond))),
            };
      previewIntents.push({
        intentId: `drag-preview:${drag.pointerId}`,
        clipId: drag.clipId,
        actor: '我',
        placement,
        createdAtMs: 0,
      });
    }
  }

  const layout: TimelineLayout = computeTimelineLayout(project, previewIntents, {
    pxPerSecond,
    scrollLeftPx,
    ...(trackHeightPx !== undefined ? { trackHeightPx } : {}),
  });

  // 诊断向上抛（App 用它填修复提示条）；这里不再重复计算布局。
  // 注意：`layout.issues` 是每次布局新生成的数组，因此用状态判等（Object.is）就能天然去抖。
  useEffect(() => {
    onLayoutIssues?.(layout.issues);
  }, [layout, onLayoutIssues]);

  const rowIndexByTrackId = new Map<string, number>();
  layout.rows.forEach((row, index) => {
    rowIndexByTrackId.set(row.trackId, index);
  });

  const softLocksByClipId = new Map<string, SoftLock>();
  for (const lock of softLocks ?? []) {
    softLocksByClipId.set(lock.clipId, lock);
  }

  // 软占用徽标要贴着片段画：把确认态片段的屏幕位置交给 PresenceLayer。
  const clipEntryByClipId = new Map<
    string,
    { readonly x: number; readonly width: number; readonly trackId: string }
  >();
  for (const row of layout.rows) {
    for (const entry of row.clips) {
      clipEntryByClipId.set(entry.clipId, { x: entry.x, width: entry.width, trackId: entry.trackId });
    }
  }

  const effectiveTrackHeight = trackHeightPx ?? 56;
  const canvasHeight = Math.max(layout.rows.length * effectiveTrackHeight, effectiveTrackHeight);

  /**
   * 发出一条移动请求。
   *
   * `placement` 在这里算（不是 App 算）：像素→锚点/起点的换算必须与**拖动预览**用同一条
   * 规则，否则"预览落在这里、提交落到那里"会是最难查的一类不一致。
   * `baseStartMicros` 是时间型的基线（按下时的起点 / 键盘微调时的当前起点）。
   */
  const emit = useCallback(
    (
      clipId: string,
      toTrackId: string,
      pointerContentX: number,
      deltaPx: number,
      baseStartMicros: number,
      summary: string,
    ) => {
      const track = findTrack(project, toTrackId);
      if (track === undefined) {
        return;
      }
      const placement: Placement =
        track.kind === TRACK_KIND_SEQUENCE
          ? {
              kind: 'sequence_anchor',
              trackId: track.trackId,
              anchor: resolveDragAnchor(project, track.trackId, clipId, pointerContentX, pxPerSecond),
            }
          : {
              kind: 'timed_start',
              trackId: track.trackId,
              // 唯一的时间换算出口（与拖动预览同一条规则：`Math.trunc`，微秒整数）。
              start: microsToRational(
                baseStartMicros + Math.trunc(deltaPx * (1_000_000 / pxPerSecond)),
              ),
            };
      onMoveIntent({
        clipId,
        toTrackId,
        toTrackKind: track.kind,
        placement,
        pointerContentX,
        deltaPx,
        summary,
      });
    },
    [onMoveIntent, project, pxPerSecond],
  );

  const handlePointerDown = useCallback(
    (event: ReactPointerEvent<HTMLDivElement>, clipId: string, trackId: string, startMicros: number) => {
      // 只处理主键；中键/右键留给后续的「上下文菜单 / 平移」阶段（README 已列为未实现）。
      if (event.button !== 0) {
        return;
      }
      // 只读态：**连拖动都不开始**。继续拖会产出一条永远不会被提交的意图 ——
      // 那正是"看起来生效、其实没发生"，比直接禁止更糟（第 89 轮）。
      if (readOnly === true) {
        setSelectedClipId(clipId);
        onSelectClip?.(clipId);
        return;
      }
      // 指针捕获：拖动过程中即使指针离开元素或窗口，事件仍回到本元素（快速拖动事件不丢）。
      event.currentTarget.setPointerCapture(event.pointerId);
      setDrag({
        pointerId: event.pointerId,
        clipId,
        fromTrackId: trackId,
        grabContentX: contentXOf(event.clientX),
        baseStartMicros: startMicros,
        pointerContentX: contentXOf(event.clientX),
        deltaPx: 0,
        moved: false,
      });
      setPointerTrackId(trackId);
      setSelectedClipId(clipId);
      onSelectClip?.(clipId);
    },
    [contentXOf, onSelectClip, readOnly],
  );

  const handlePointerMove = useCallback(
    (event: ReactPointerEvent<HTMLDivElement>) => {
      // 悬停轨道：用 elementFromPoint 反查（指针捕获期间 event.target 恒为被捕获元素）。
      const hovered = readDataTrackId(elementAtPoint(event.clientX, event.clientY) ?? null);
      if (hovered !== undefined) {
        setPointerTrackId(hovered);
      }
      const contentX = contentXOf(event.clientX);
      setDrag((previous) => {
        if (previous === null || previous.pointerId !== event.pointerId) {
          return previous;
        }
        const deltaPx = contentX - previous.grabContentX;
        return {
          ...previous,
          pointerContentX: contentX,
          deltaPx,
          moved: previous.moved || Math.abs(deltaPx) >= DRAG_THRESHOLD_PX,
        };
      });
    },
    [contentXOf],
  );

  const handlePointerUp = useCallback(
    (event: ReactPointerEvent<HTMLDivElement>) => {
      const current = drag;
      if (current === null || current.pointerId !== event.pointerId) {
        return;
      }
      if (event.currentTarget.hasPointerCapture(event.pointerId)) {
        event.currentTarget.releasePointerCapture(event.pointerId);
      }
      const droppedOn = readDataTrackId(elementAtPoint(event.clientX, event.clientY) ?? null);
      const targetTrackId = droppedOn ?? current.fromTrackId;
      const targetTrack = findTrack(project, targetTrackId);
      if (current.moved && targetTrack !== undefined) {
        const summary =
          targetTrack.kind === TRACK_KIND_SEQUENCE
            ? `拖动到「${targetTrackId}」的内容坐标 ${Math.trunc(current.pointerContentX)}px（序列型：按顺序落位）`
            : `拖动 ${Math.trunc(current.deltaPx)}px（时间型：改位置）`;
        emit(
          current.clipId,
          targetTrackId,
          current.pointerContentX,
          current.deltaPx,
          current.baseStartMicros,
          summary,
        );
      }
      setDrag(null);
    },
    [drag, emit, project],
  );

  const handlePointerCancel = useCallback((event: ReactPointerEvent<HTMLDivElement>) => {
    setDrag((previous) => (previous !== null && previous.pointerId === event.pointerId ? null : previous));
  }, []);

  const handleKeyDown = useCallback(
    (event: ReactKeyboardEvent<HTMLDivElement>, clipId: string, trackId: string) => {
      const step = event.key === 'ArrowRight' ? KEYBOARD_STEP_PX : event.key === 'ArrowLeft' ? -KEYBOARD_STEP_PX : 0;
      if (step === 0) {
        return;
      }
      event.preventDefault();
      if (readOnly === true) {
        // 只读态：键盘微调也不许产出意图（与拖动同一条理由）。
        return;
      }
      emit(
        clipId,
        trackId,
        0,
        step,
        // 键盘微调：基线 = 该片段当前的派生起点（拿不到就 0，仍以 intent 的诊断为准）。
        startMicrosOf(project, clipId),
        `键盘微调 ${step}px（轨道「${trackId}」）`,
      );
    },
    [emit, readOnly, project],
  );

  return (
    <section className={readOnly === true ? 'dl-timeline dl-timeline--readonly' : 'dl-timeline'}>
      {readOnly === true ? (
        <p className="dl-timeline__readonly" data-testid="timeline-readonly">
          只读：现在不能拖动/微调（演示模式或你的角色没有结构编辑权限）—— 看治理条上的出口说明。
          批注、效果意图、段落归属仍按各自的权限各自判断。
        </p>
      ) : null}
      {notices !== undefined && notices.length > 0 ? (
        <RepairBanner
          notices={notices}
          {...(onDismissNotices !== undefined ? { onDismiss: onDismissNotices } : {})}
        />
      ) : null}

      <div
        className="dl-timeline__scroller"
        ref={scrollerRef}
        onScroll={(event) => onScrollChange?.(event.currentTarget.scrollLeft)}
      >
        <div
          className="dl-timeline__canvas"
          style={{ height: `${canvasHeight}px`, width: `${layout.contentWidthPx}px` }}
        >
          {layout.rows.map((row) => (
            <div
              key={row.trackId}
              className={row.kind === TRACK_KIND_SEQUENCE ? 'dl-track dl-track--sequence' : 'dl-track dl-track--timed'}
              data-track-id={row.trackId}
              style={{ top: `${row.y}px`, height: `${row.height}px` }}
            >
              <div className="dl-track__label">
                <span className="dl-track__name">{row.trackId}</span>
                <span className="dl-track__kind">{row.kind === TRACK_KIND_SEQUENCE ? '序列型' : '时间型'}</span>
                {row.ownerHint !== '' ? <span className="dl-track__owner">归属 {row.ownerHint}</span> : null}
                {row.locked ? (
                  <span className="dl-track__locked" title="段落所有权提醒，不是锁：你仍然可以编辑">
                    提醒中（非锁定）
                  </span>
                ) : null}
              </div>

              {row.clips.map((entry) => {
                const isDragging = drag !== null && drag.clipId === entry.clipId && drag.moved;
                const lock = softLocksByClipId.get(entry.clipId);
                const classNames = ['dl-clip'];
                if (isDragging) {
                  classNames.push('dl-clip--dragging');
                }
                if (selectedClipId === entry.clipId) {
                  classNames.push('dl-clip--selected');
                }
                if (lock !== undefined) {
                  classNames.push('dl-clip--soft-locked');
                }
                return (
                  <div
                    key={entry.clipId}
                    className={classNames.join(' ')}
                    role="button"
                    tabIndex={0}
                    aria-label={`片段 ${entry.clipId}，起点 ${formatRational(entry.start)}，时长 ${formatRational(entry.duration)}`}
                    data-clip-id={entry.clipId}
                    data-track-id={row.trackId}
                    style={{ left: `${entry.x}px`, width: `${entry.width}px` }}
                    onPointerDown={(event) =>
                      handlePointerDown(event, entry.clipId, row.trackId, entry.startMicros)
                    }
                    onPointerMove={handlePointerMove}
                    onPointerUp={handlePointerUp}
                    onPointerCancel={handlePointerCancel}
                    onKeyDown={(event) => handleKeyDown(event, entry.clipId, row.trackId)}
                  >
                    <span className="dl-clip__id">{entry.clipId}</span>
                    <span className="dl-clip__time">{formatRational(entry.duration)}</span>
                    {lock !== undefined ? <span className="dl-clip__soft-lock">{lock.actor} 正在调整</span> : null}
                  </div>
                );
              })}

              {row.ghosts.map((ghost) => (
                <GhostClip key={ghost.intentId} ghost={ghost} />
              ))}
            </div>
          ))}

          {/*
            段落归属徽章（G-86 的 ③ 最后一块 / 第 89 轮）：画在片段**之上**的一层，
            自己不吃指针事件 ⇒ 它不可能把"软约束"变成"锁"。
            区间来自 `layout.rows` 的片段位置（与片段本身同一套像素）。
          */}
          <SegmentBadgeLayer rows={layout.rows} />

          <PresenceLayer
            cursors={cursors ?? []}
            ranges={ranges ?? []}
            softLocks={softLocks ?? []}
            pxPerSecond={pxPerSecond}
            scrollLeftPx={scrollLeftPx}
            trackHeightPx={effectiveTrackHeight}
            rowIndexByTrackId={rowIndexByTrackId}
            clipEntryByClipId={clipEntryByClipId}
          />
        </div>
      </div>

      {(showIssueList ?? true) && layout.issues.length > 0 ? (
        <ul className="dl-timeline__issues">
          {layout.issues.map((issue, index) => (
            <li key={`${issue.code}-${index}`} className="dl-timeline__issue">
              [{issue.code}] {issue.message}
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}

/** 幽灵态片段：半透明 + 虚线轮廓（样式在 App.css），标注「未确认」。 */
function GhostClip(props: { readonly ghost: GhostLayoutEntry }): JSX.Element {  const { ghost } = props;
  return (
    <div
      className="dl-clip dl-clip--ghost"
      style={{ left: `${ghost.x}px`, width: `${ghost.width}px` }}
      title={`未确认意图（${ghost.actor}）：松手后才生效`}
      aria-hidden="true"
    >
      <span className="dl-clip__id">{ghost.clipId}</span>
      <span className="dl-clip__ghost-tag">未确认{ghost.crossTrack ? ' · 换轨' : ''}</span>
    </div>
  );
}

/**
 * 取某片段当前的**派生起点**（微秒整数）——键盘微调的基线。
 * 拿不到（缺 derived 的片段）就返回 0：这类片段本来就会被 layout 报诊断并跳过渲染。
 */
function startMicrosOf(project: RenderProject, clipId: string): number {
  for (const clip of project.clips) {
    if (clip.clipId === clipId && clip.derived !== undefined) {
      return toMicrosWhole(clip.derived.start);
    }
  }
  return 0;
}

/**
 * 拖动预览的锚点判定：指针落在哪个片段中线之前，就插到它前面（与 intent.ts 的语义一致）。
 * 缺 `derived` 的邻居被跳过（不猜位置）——最终落点仍以内核修复结果为准。
 */
function resolveDragAnchor(
  project: RenderProject,
  trackId: string,
  movingClipId: string,
  pointerContentX: number,
  pxPerSecond: number,
): { readonly clipId: string; readonly before: boolean; readonly fallbackAnchor: string } {
  // 像素 → 微秒：**唯一的取整点**，与 line 173 的落点计算用同一条规则（`Math.trunc`）。
  // 之后的比较全部在**精确有理数**域里做，不再出现浮点 ——
  // 否则"落点"和"锚点判定"会用两套精度，判出来的前后关系与实际落点可能不一致。
  const pointerMicros = microsToRational(Math.trunc(pointerContentX * (1_000_000 / pxPerSecond)));
  for (const clip of project.clips) {
    if (clip.trackId !== trackId || clip.clipId === movingClipId) {
      continue;
    }
    // `deletedBy` 缺失 = 只含活片段的渲染视图（外壳快照）；非空 = 已删除（演示数据）。
    if (clip.deletedBy !== undefined && clip.deletedBy !== '') {
      continue;
    }
    if (clip.derived === undefined) {
      continue;
    }
    // 中线 = start + duration/2，用有理数精确算（`/2` 即 `den *= 2`）。
    const center = add(clip.derived.start, div(clip.derived.duration, fromMicros(2)));
    if (lt(pointerMicros, center)) {
      return { clipId: clip.clipId, before: true, fallbackAnchor: '' };
    }
  }
  // 没有更靠后的片段：追加到尾部（proto 约定 clipId = "" 且 before = false）。
  return { clipId: '', before: false, fallbackAnchor: '' };
}
