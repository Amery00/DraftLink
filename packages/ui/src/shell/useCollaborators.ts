/**
 * 协作者栏的**读数**（G-86 的 ③：协作者栏数据通路；第 95 轮）。
 *
 * 一个 hook 只做两件事：探桥、读数据。放在单独文件里是为了让
 * `CollaboratorsSection` 保持**纯展示**（`react-dom/server` 可完整判据覆盖）。
 *
 * # 为什么读失败必须保留理由
 *
 * "读到空"与"没读到"是两件完全不同的事：后者若被画成空列表，用户会以为
 * 房间里没有人。因此 `view === null && reason !== null` 在面板上是一条**报错**，
 * 而不是一段空白（与 §1.2「拒绝必须可见」同一条纪律）。
 */

import { useCallback, useEffect, useState } from 'react';
import { openCollaboratorsBridge } from './tauriHost';
import { parseCollaborators } from './collaborators';
import type { CollaboratorsBridge, CollaboratorsView } from './collaborators';
import type { CollaboratorsBridgeOpening } from './tauriHost';

/** 协作者控制器（`App` 用；判据可注入假桥）。 */
export interface CollaboratorsController {
  readonly opening: CollaboratorsBridgeOpening;
  readonly view: CollaboratorsView | null;
  /** 读失败的理由（原样显示在面板里）。 */
  readonly reason: string | null;
  readonly busy: boolean;
  refresh(): Promise<void>;
}

/** 打开协作者桥并持有数据。`bridge` 可注入（判据用）；生产里不传 ⇒ 现场探测。 */
export function useCollaborators(bridge?: CollaboratorsBridge): CollaboratorsController {
  const opening: CollaboratorsBridgeOpening =
    bridge === undefined ? openCollaboratorsBridge() : { ok: true, why: '（注入的桥）', bridge };
  const [view, setView] = useState<CollaboratorsView | null>(null);
  const [reason, setReason] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    if (!opening.ok) {
      // 桥不可用：理由由面板原样显示（`bridgeReason`），这里不再造第二句。
      return;
    }
    setBusy(true);
    try {
      setView(parseCollaborators(await opening.bridge.list()));
      setReason(null);
    } catch (error) {
      setReason(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  }, [opening]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  return { opening, view, reason, busy, refresh };
}
