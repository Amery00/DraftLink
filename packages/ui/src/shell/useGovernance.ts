/**
 * 治理状态的**读数与动作**（G-86 的 ③ 剩余 / 第 88 轮）。
 *
 * 一个 hook 管三件事：探桥、读状态、开/退演示模式。放在单独文件里是为了让
 * `GovernanceBar` 保持**纯展示**（`react-dom/server` 可完整判据覆盖），
 * 而这里只做"状态机"。
 *
 * # 为什么每次动作后都用**外壳返回的状态**重画（而不是本地改一个布尔值）
 *
 * 外壳那三条命令都返回**最新的治理状态**。本地自己把 `presentation.active` 改成 true
 * 会立刻出现"界面以为开了、外壳其实没开"（或反过来）—— 这与"拒绝必须可见"同一条纪律：
 * 状态要来自唯一真相源，界面只负责显示。
 */

import { useCallback, useEffect, useState } from 'react';
import { openGovernanceBridge } from './tauriHost';
import { parseGovernanceState } from './governance';
import type { GovernanceBridge, GovernanceStateView } from './governance';
import type { GovernanceBridgeOpening } from './tauriHost';

/** 治理控制器（`App` 用；判据可注入假桥）。 */
export interface GovernanceController {
  readonly opening: GovernanceBridgeOpening;
  readonly state: GovernanceStateView | null;
  /** 读/动作失败的理由（原样显示在治理条里）。 */
  readonly reason: string | null;
  readonly busy: boolean;
  refresh(): Promise<void>;
  openPresentation(): Promise<void>;
  closePresentation(): Promise<void>;
}

/** 打开治理桥并持有状态。`bridge` 可注入（判据用）；生产里不传 ⇒ 现场探测。 */
export function useGovernance(bridge?: GovernanceBridge): GovernanceController {
  const opening: GovernanceBridgeOpening =
    bridge === undefined ? openGovernanceBridge() : { ok: true, why: '（注入的桥）', bridge };
  const [state, setState] = useState<GovernanceStateView | null>(null);
  const [reason, setReason] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const applyText = useCallback((text: string) => {
    const parsed = parseGovernanceState(text);
    setState(parsed);
    setReason(null);
  }, []);

  const refresh = useCallback(async () => {
    if (!opening.ok) {
      setReason(opening.reason);
      return;
    }
    try {
      applyText(await opening.bridge.state());
    } catch (error) {
      setReason(error instanceof Error ? error.message : String(error));
    }
  }, [applyText, opening]);

  const run = useCallback(
    async (action: (realBridge: GovernanceBridge) => Promise<string>) => {
      if (!opening.ok) {
        setReason(opening.reason);
        return;
      }
      setBusy(true);
      try {
        applyText(await action(opening.bridge));
      } catch (error) {
        setReason(error instanceof Error ? error.message : String(error));
      } finally {
        setBusy(false);
      }
    },
    [applyText, opening],
  );

  const openPresentation = useCallback(
    async () => run((realBridge) => realBridge.openPresentation()),
    [run],
  );
  const closePresentation = useCallback(
    async () => run((realBridge) => realBridge.closePresentation()),
    [run],
  );

  useEffect(() => {
    void refresh();
  }, [refresh]);

  return { opening, state, reason, busy, refresh, openPresentation, closePresentation };
}
