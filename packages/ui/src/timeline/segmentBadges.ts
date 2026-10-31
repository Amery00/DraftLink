/**
 * DraftLink · **段落归属徽章**（G-86 的 ③ 最后一块 / 第 89 轮）
 *
 * # 它显示什么
 *
 * 某条轨道上、**有片段的那一段区间**，归属给谁 —— 名字来自模型的
 * `Track.owner_hint`（外壳的派生快照原样透出，见 `DerivedSnapshot::TrackSnapshot`）。
 *
 * # 三条纪律（都与"软约束"语义有关）
 *
 * 1. **不是锁**：模型里 `owner_hint` 的注释是"某人负责不代表别人不能改"，
 *    因此徽章只**提示**，不带任何禁用行为（它自己 `pointer-events: none`）；
 * 2. **不猜名字**：没有归属就不画徽章（不填"我"，不拿角色名顶上）——
 *    画一个假徽章比不画更糟：用户会以为"这条轨道已经有人负责"；
 * 3. **区间来自片段**：徽章的范围 = 该轨道上活片段的最小起点到最大终点；
 *    没有片段就没有区间（空轨道不画一条横跨全屏的"归属"）。
 *
 * 为什么区间取"片段占用的范围"而不是"整条轨道"：文案说的是"某人**负责的区间**"。
 * 没有片段的地方没有内容可负责，画出来只会让人以为那一段也被占着。
 *
 * 追踪条目：WS5、§7（段落所有权是软约束）、G-86 的 ③。
 */

import type { TrackRowLayout } from './layout';

/** 徽章的最小宽度（px）：只有一个零点几秒的片段时，仍要能看清名字。 */
export const MIN_SEGMENT_BADGE_WIDTH_PX = 64;

/** 一条段落归属徽章（渲染所需的一切都已算好，组件里不再做判断）。 */
export interface SegmentBadge {
  readonly trackId: string;
  /** 归属人（已 trim，**保证非空** —— 空的就是没有徽章）。 */
  readonly owner: string;
  /** 区间左边界（px，内容坐标）。 */
  readonly x: number;
  /** 区间宽度（px）。 */
  readonly width: number;
  /** 覆盖的片段数（只用于给人看的说明）。 */
  readonly clipCount: number;
  /** 该轨道在画布里的纵向位置与高度（来自 layout，组件不再自己排一遍）。 */
  readonly y: number;
  readonly height: number;
}

/**
 * 从布局结果算出段落徽章。
 *
 * 纯函数：`rows` 是 `computeTimelineLayout` 的输出（每条轨道上**已定位**的确认态片段），
 * 因此这里不需要再碰时间量 —— 区间边界直接用片段的 `x` / `width`，
 * 与片段本身**用的是同一套像素**（两处各算一遍必然漂移）。
 *
 * 排序按 `(轨道层序, trackId)`：同一屏里徽章的绘制顺序必须确定，否则判据会 flaky。
 */
export function computeSegmentBadges(rows: readonly TrackRowLayout[]): readonly SegmentBadge[] {
  const badges: SegmentBadge[] = [];
  for (const row of rows) {
    const owner = (row.ownerHint ?? '').trim();
    if (owner.length === 0) {
      continue;
    }
    if (row.clips.length === 0) {
      // 没有片段 = 没有"负责的区间"。轨道头的归属文字仍然在（那是另一条信息）。
      continue;
    }
    let left = row.clips[0]?.x ?? 0;
    let right = left;
    for (const entry of row.clips) {
      left = Math.min(left, entry.x);
      right = Math.max(right, entry.x + entry.width);
    }
    badges.push({
      trackId: row.trackId,
      owner,
      x: left,
      width: Math.max(right - left, MIN_SEGMENT_BADGE_WIDTH_PX),
      clipCount: row.clips.length,
      y: row.y,
      height: row.height,
    });
  }
  return badges;
}

/**
 * 徽章上的文字。
 *
 * 刻意**不写"锁定"**：这两个字会让用户以为不能改，而模型里它是软提示
 * （`Track.locked` 的注释、`governance::ownership_advisories` 都写着"从不拒绝"）。
 */
export function segmentBadgeText(badge: SegmentBadge): string {
  return `${badge.owner} 负责的段落`;
}

/**
 * 徽章的 `title`（悬停说明）。
 *
 * 它必须说清三件事，否则徽章会被误读成锁：归属是谁、覆盖多少片段、
 * **别人仍然可以改**。与 `PresenceLayer.softLockLabel` 同一条纪律。
 */
export function segmentBadgeTitle(badge: SegmentBadge): string {
  return (
    `「${badge.owner}」负责的段落：覆盖 ${badge.clipCount} 个片段。` +
    '段落所有权是**软提示**（§7）——别人仍然可以编辑，改了记得说一声'
  );
}
