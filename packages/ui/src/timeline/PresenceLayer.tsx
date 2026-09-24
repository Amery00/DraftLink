/**
 * DraftLink · Presence 层（协作者光标 / 区间高亮 / 软占用提示）
 *
 * 契约来源：
 * - `presence`（op.proto `PresenceFrame` / `timeline.proto Cursor`）：
 *   「光标广播（20fps 预算，见 WS2-03）；不落库、不参与收敛。」
 * - **软占用语义（产品硬要求）**：别人正在编辑某片段时只显示占用提示，**不是锁**，
 *   绝不阻止用户编辑（对应 `Track.locked` 注释「段落所有权提醒（§7）用，不是互斥锁」）。
 *
 * 本组件是**纯展示 + pointer-events: none**：它自己不可能拦下任何输入事件，
 * 这是「不阻塞」在实现层面的保证（CSS 里 .dl-presence { pointer-events: none; }）。
 *
 * 追踪条目：WS5、WS2-03、§7。
 */

import type { JSX } from 'react';
import type { Rational, TrackKind } from '../model/types';
import { formatRational, toMicrosF64 } from '../model/rational';
import { microsToPx } from './layout';

/** 一条协作者区间高亮（例如「某人正在调整这段」）。不落库。 */
export interface PresenceRange {
  /** 稳定 key，用于 React 列表。 */
  readonly key: string;
  readonly actor: string;
  readonly trackId: string;
  readonly start: Rational;
  readonly duration: Rational;
  /** 中文标签，例如「正在调整」「正在预览」。 */
  readonly label: string;
}

/** 软占用：某片段正被某人编辑。**只是提示**。 */
export interface SoftLock {
  readonly clipId: string;
  readonly actor: string;
  /** 可选的时间区间（用于在轨道上把占用区间也画出来）。 */
  readonly start?: Rational;
  readonly duration?: Rational;
}

/** 协作者光标（时间线内的播放头位置 + 焦点轨道）。 */
export interface PresenceCursor {
  readonly actor: string;
  readonly trackId: string;
  readonly trackKind: TrackKind;
  readonly playhead: Rational;
}

export interface PresenceLayerProps {
  readonly cursors: readonly PresenceCursor[];
  readonly ranges: readonly PresenceRange[];
  readonly softLocks: readonly SoftLock[];
  readonly pxPerSecond: number;
  readonly scrollLeftPx: number;
  readonly trackHeightPx: number;
  /** 轨道 id → 行号（由 layout 结果给出，避免本组件自己再排一次序）。 */
  readonly rowIndexByTrackId: ReadonlyMap<string, number>;
  /** 片段 id → 布局条目（软占用徽标要贴着片段画，而不是堆在角落）。 */
  readonly clipEntryByClipId?: ReadonlyMap<
    string,
    { readonly x: number; readonly width: number; readonly trackId: string }
  >;
}

function xOf(rational: Rational, pxPerSecond: number, scrollLeftPx: number): number {
  return microsToPx(toMicrosF64(rational), pxPerSecond) - scrollLeftPx;
}

export function PresenceLayer(props: PresenceLayerProps): JSX.Element | null {
  const {
    cursors,
    ranges,
    softLocks,
    pxPerSecond,
    scrollLeftPx,
    trackHeightPx,
    rowIndexByTrackId,
    clipEntryByClipId,
  } = props;
  if (cursors.length === 0 && ranges.length === 0 && softLocks.length === 0) {
    // 没有 presence 数据时不渲染任何节点（presence 不落库、不参与收敛，空就是空）。
    return null;
  }
  return (
    <div className="dl-presence" aria-hidden="true">
      {ranges.map((range) => {
        const row = rowIndexByTrackId.get(range.trackId);
        if (row === undefined) {
          return null;
        }
        return (
          <div
            key={range.key}
            className="dl-presence__range"
            style={{
              left: `${xOf(range.start, pxPerSecond, scrollLeftPx)}px`,
              width: `${Math.max(microsToPx(toMicrosF64(range.duration), pxPerSecond), 2)}px`,
              top: `${row * trackHeightPx}px`,
              height: `${trackHeightPx}px`,
            }}
            title={`${range.actor} ${range.label}`}
          >
            <span className="dl-presence__range-label">
              {range.actor} · {range.label}
            </span>
          </div>
        );
      })}

      {cursors.map((cursor) => {
        const row = rowIndexByTrackId.get(cursor.trackId);
        if (row === undefined) {
          return null;
        }
        return (
          <div
            key={`${cursor.actor}-${cursor.trackId}`}
            className="dl-presence__cursor"
            style={{
              left: `${xOf(cursor.playhead, pxPerSecond, scrollLeftPx)}px`,
              top: `${row * trackHeightPx}px`,
              height: `${trackHeightPx}px`,
            }}
          >
            <span className="dl-presence__cursor-badge">
              {cursor.actor} @ {formatRational(cursor.playhead)}
            </span>
          </div>
        );
      })}

      {softLocks.map((lock) => {
        const entry = clipEntryByClipId?.get(lock.clipId);
        const row = entry === undefined ? undefined : rowIndexByTrackId.get(entry.trackId);
        if (entry === undefined || row === undefined) {
          // 找不到片段的软占用：不静默丢弃，退化成一条不定位的提示（仍然不阻塞任何编辑）。
          return (
            <span key={`${lock.clipId}-${lock.actor}`} className="dl-presence__soft-lock dl-presence__soft-lock--floating">
              {softLockLabel(lock)}
            </span>
          );
        }
        return (
          <span
            key={`${lock.clipId}-${lock.actor}`}
            className="dl-presence__soft-lock"
            style={{ left: `${entry.x + entry.width / 2}px`, top: `${row * trackHeightPx + 4}px` }}
            title="软占用：只是提示，不会阻止你编辑"
          >
            {softLockLabel(lock)}
          </span>
        );
      })}
    </div>
  );
}

/**
 * 软占用的中文文案（集中在一处，方便统一措辞；**不含任何「锁定」字样**，
 * 因为它是提示而非锁）。
 */
export function softLockLabel(lock: SoftLock): string {
  return `${lock.actor} 正在调整`;
}
