/**
 * DraftLink · 修复可见化提示条
 *
 * 契约来源：op.proto `RepairNotice` + 注释「修复可见化（§1.2 约束修复器）：修复绝不静默。」
 * 三种必须提示的内核修复（阶段 0）：
 *   - `overlap_push_back`   重叠推后
 *   - `overlap_released`    重叠解除 ⇒ 回到位置意图（B-52 / CHG-2026-004）
 *   - `zero_duration_to_one_frame` 零时长 → 1 帧
 *   - `trim_clamp`          修剪边界夹取
 * 本包另外会传入前端侧提示（`ui_layout_*` / `ui_clamp_to_origin` 等，见 layout.ts、intent.ts）。
 *
 * 追踪条目：WS5、§1.2。
 */

import type { JSX } from 'react';
import type { RepairNotice } from '../model/types';

/** 已知规则 → 中文说明模板。未知规则也**照样显示**（绝不用「未知」把提示吞掉）。 */
const RULE_LABELS: Readonly<Record<string, string>> = {
  overlap_push_back: '重叠推后',
  overlap_released: '重叠解除，回到你放的位置',
  tombstone_position_canonicalized: '已删除片段的位置已规范化',
  zero_duration_to_one_frame: '零时长补足为 1 帧',
  trim_clamp: '修剪边界夹取',
  ui_clamp_to_origin: '预览夹取到时间线原点',
  ui_pointer_before_origin: '指针越界提示',
  ui_neighbor_derived_missing: '相邻片段缺少派生位置',
  ui_layout_derived_missing: '片段缺少派生位置',
  ui_layout_duration_invalid: '片段时长非法',
  ui_layout_anchor_unresolved: '锚点片段已不在轨道上',
  ui_layout_start_missing: '时间型片段缺少起点',
  ui_layout_clip_unknown: '意图引用不存在的片段',
  ui_layout_track_unknown_for_pending: '意图指向不存在的轨道',
};

export interface RepairBannerProps {
  /** 待展示的修复提示（内核 RepairNotice 与前端提示同构）。 */
  readonly notices: readonly RepairNotice[];
  /** 用户确认已读后清空；不传则提示条常驻（阶段 0 的 App 传了）。 */
  readonly onDismiss?: () => void;
  /** 可选标题覆盖，默认「编辑已被修复（提示不会自动消失）」。 */
  readonly title?: string;
}

/** 规则名 → 中文标签。未知规则回落到原文，并对用户可见（可见化优先于好看）。 */
export function ruleLabel(rule: string): string {
  return RULE_LABELS[rule] ?? rule;
}

export function RepairBanner(props: RepairBannerProps): JSX.Element | null {
  const { notices, onDismiss, title } = props;
  if (notices.length === 0) {
    return null;
  }
  return (
    <div className="dl-repair-banner" role="status" aria-live="polite">
      <div className="dl-repair-banner__head">
        <span className="dl-repair-banner__title">{title ?? `编辑已被修复（${notices.length} 条，提示不会自动消失）`}</span>
        {onDismiss !== undefined ? (
          <button type="button" className="dl-repair-banner__dismiss" onClick={onDismiss}>
            我知道了
          </button>
        ) : null}
      </div>
      <ul className="dl-repair-banner__list">
        {notices.map((notice, index) => (
          <li key={`${notice.rule}-${index}-${notice.opId.clock.actor}`} className="dl-repair-banner__item">
            <span className="dl-repair-banner__rule">{ruleLabel(notice.rule)}</span>
            <span className="dl-repair-banner__message">{notice.message}</span>
            {notice.beforeJson !== undefined && notice.afterJson !== undefined ? (
              <span className="dl-repair-banner__diff">
                修复前 {notice.beforeJson} → 修复后 {notice.afterJson}
              </span>
            ) : null}
          </li>
        ))}
      </ul>
    </div>
  );
}
