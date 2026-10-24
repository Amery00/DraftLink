/**
 * 效果意图的**外壳接线**（G-88 的最后一跳）。
 *
 * 这个组件是"面板 + 宿主探测"的唯一交汇处，它只做一个决定：
 * **在外壳里就给面板一条能用的桥；不在外壳里就把"为什么没有桥"显示出来。**
 *
 * 为什么"不在外壳里"也要占一屏：面板本身在浏览器里也能渲染（清单可以是空的），
 * 但**空清单**与**拿不到外壳**是两件完全不同的事 —— 前者是"还没有人标注"，
 * 后者是"你现在看到的东西不来自工程"。把两者显示成同一个画面，
 * 会让"浏览器预览里一切正常"变成一句不成立的话。
 */

import { useMemo } from 'react';
import type { JSX } from 'react';
import { EffectIntentPanel } from '../effects/EffectIntentPanel';
import { openShellBridge } from './tauriHost';
import type { BridgeOpening } from './tauriHost';

export interface EffectIntentsSectionProps {
  /**
   * 打开结果（**判据注入**；生产里不传，由 [`openShellBridge`] 现场探测）。
   *
   * 有了这个入口，"在外壳里"与"不在外壳里"两条分支都能在 `node` 测试环境里被渲染出来 ——
   * 否则后者只有"在真实浏览器里打开一次"才看得到，等于没有判据。
   */
  readonly opening?: BridgeOpening;
  /**
   * 全局只读（G-86 的 ③ 剩余 / 第 88 轮）：来自 `App` 的治理状态。
   * 只读时面板仍可**看**清单，但写入口变灰并说明原因。
   */
  readonly readOnly?: boolean;
}

export function EffectIntentsSection(props: EffectIntentsSectionProps): JSX.Element {
  const opening = useMemo(() => props.opening ?? openShellBridge(), [props.opening]);
  if (!opening.ok) {
    return (
      <section className="effect-intents effect-intents--unavailable" aria-label="效果意图">
        <header className="effect-intents__header">
          <h2>效果意图</h2>
        </header>
        <p className="effect-intents__error" role="alert" data-testid="effect-intents-unavailable">
          {opening.reason}
        </p>
      </section>
    );
  }
  return (
    <>
      {/*
        "桥是活的"这件事必须**看得见**：G-88 剩下的那一跳是"真实窗口里点一下"，
        而人眼能判的第一件事就是这一行 —— 没有它，用户只能靠"面板看起来正常"来推测，
        而"面板看起来正常"在浏览器里同样成立（那正是本轮要消灭的混淆）。
      */}
      <p className="effect-intents__host" data-testid="effect-intents-host">
        外壳：{opening.why}
      </p>
      <EffectIntentPanel bridge={opening.bridge} readOnly={props.readOnly === true} />
    </>
  );
}
