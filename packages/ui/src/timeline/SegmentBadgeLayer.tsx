/**
 * DraftLink · 段落归属徽章层（G-86 的 ③ 最后一块 / 第 89 轮）
 *
 * 纯展示：徽章的区间、纵向位置、文字**全部**由 [`computeSegmentBadges`] 算好，
 * 本组件只负责画。它自己也 `pointer-events: none` —— "软约束不是锁"在实现层面
 * 不可能被一个徽章违背（与 PresenceLayer 同一条纪律）。
 *
 * 追踪条目：WS5、§7、G-86 的 ③。
 */

import type { JSX } from 'react';
import type { TrackRowLayout } from './layout';
import { computeSegmentBadges, segmentBadgeText, segmentBadgeTitle } from './segmentBadges';

export interface SegmentBadgeLayerProps {
  /** 布局结果（与时间线/片段用的是同一份，避免两处各算一遍区间）。 */
  readonly rows: readonly TrackRowLayout[];
}

export function SegmentBadgeLayer(props: SegmentBadgeLayerProps): JSX.Element | null {
  const badges = computeSegmentBadges(props.rows);
  if (badges.length === 0) {
    // 没有归属就不渲染任何节点（**不画占位徽章** —— 见 computeSegmentBadges 的纪律 2）。
    return null;
  }
  return (
    <div className="dl-segments">
      {badges.map((badge) => (
        <div
          key={badge.trackId}
          className="dl-segment"
          data-track-id={badge.trackId}
          data-owner={badge.owner}
          style={{
            left: `${badge.x}px`,
            width: `${badge.width}px`,
            top: `${badge.y}px`,
            height: `${badge.height}px`,
          }}
        >
          <span className="dl-segment__chip" title={segmentBadgeTitle(badge)}>
            {segmentBadgeText(badge)}
          </span>
        </div>
      ))}
    </div>
  );
}
