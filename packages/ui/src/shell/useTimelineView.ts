/**
 * DraftLink · 时间线视图的读数（第 89 轮）
 *
 * 一个 hook 管三件事：探桥、读快照、**在失败时如实说清楚为什么退回演示数据**。
 * 放在单独文件里是为了让 `App.tsx` 保持"选数据 + 摆布局"，而 `Timeline` 保持纯渲染
 * （与 `useGovernance` 同一个分工）。
 *
 * # 退回演示数据必须**说出来**
 *
 * 读不到快照时界面仍然要能画（否则整个窗口白屏），但"画的是演示数据"这件事
 * 不能藏在代码里：`App` 顶栏会显示数据来源，失败理由原样显示在时间线上方。
 * 这与"空清单 ≠ 拿不到外壳"是同一条纪律（G-88 的注释里写过一次）。
 *
 * 追踪条目：WS5、ADR-0003、G-86 的 ③。
 */

import { useCallback, useEffect, useState } from 'react';
import { openTimelineBridge } from './tauriHost';
import { parseTimelineSnapshot } from './timelineView';
import type { TimelineBridge, TimelineView } from './timelineView';
import type { TimelineBridgeOpening } from './tauriHost';

/** 数据来源：外壳的真实派生快照，或本包的演示数据。**界面上必须显示它。** */
export type TimelineSource = 'shell' | 'demo';

/** 时间线控制器（`App` 用；判据可注入假桥）。 */
export interface TimelineController {
  readonly opening: TimelineBridgeOpening;
  /** 外壳快照（解析好后才有；`null` = 还没读到 / 读失败 ⇒ 用演示数据）。 */
  readonly view: TimelineView | null;
  readonly source: TimelineSource;
  /** 读/写失败的理由（原样显示，不重新措辞）。 */
  readonly reason: string | null;
  readonly busy: boolean;
  refresh(): Promise<void>;
}

/** 打开时间线桥并读一份快照。`bridge` 可注入（判据用）；生产里不传 ⇒ 现场探测。 */
export function useTimelineView(bridge?: TimelineBridge): TimelineController {
  const opening: TimelineBridgeOpening =
    bridge === undefined ? openTimelineBridge() : { ok: true, why: '（注入的桥）', bridge };
  const [view, setView] = useState<TimelineView | null>(null);
  const [reason, setReason] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    if (!opening.ok) {
      // 不在外壳里是**正常情形**（浏览器预览），不是错误：给一句人话，不设 reason
      // （`App` 顶栏会显示"演示数据"，那已经足够诚实）。
      setReason(null);
      return;
    }
    setBusy(true);
    try {
      const parsed = parseTimelineSnapshot(await opening.bridge.snapshot());
      setView(parsed);
      setReason(null);
    } catch (error) {
      // 读不到就退回演示数据，但**必须说出来** —— 静默回退会让用户以为看到的是工程。
      setView(null);
      setReason(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  }, [opening]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  return { opening, view, source: view === null ? 'demo' : 'shell', reason, busy, refresh };
}
