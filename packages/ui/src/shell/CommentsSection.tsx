/**
 * 批注的**外壳接线**（G-86 的 ③ 第一块 / WS5-04）。
 *
 * 与 [`EffectIntentsSection`](./EffectIntentsSection.tsx) 同一个形态、同一个理由：
 * **在外壳里就给面板一条能用的桥；不在外壳里就把"为什么没有桥"显示出来。**
 * 空清单（"还没有人批注"）与拿不到外壳（"你看到的东西不来自工程"）必须显示成两件事。
 */

import { useMemo } from 'react';
import type { JSX } from 'react';
import { CommentPanel } from '../comments/CommentPanel';
import { openCommentBridge } from './tauriHost';
import type { CommentBridgeOpening } from './tauriHost';

export interface CommentsSectionProps {
  /**
   * 打开结果（**判据注入**；生产里不传，由 [`openCommentBridge`] 现场探测）。
   *
   * 有了这个入口，"在外壳里"与"不在外壳里"两条分支都能在 `node` 测试环境里被渲染出来。
   */
  readonly opening?: CommentBridgeOpening;
  /** 全局只读（来自治理状态）：只读时面板可看清单，但写入口变灰并说明原因。 */
  readonly readOnly?: boolean;
}

export function CommentsSection(props: CommentsSectionProps): JSX.Element {
  const opening = useMemo(() => props.opening ?? openCommentBridge(), [props.opening]);
  if (!opening.ok) {
    return (
      <section className="comments comments--unavailable" aria-label="批注">
        <header className="comments__header">
          <h2>批注</h2>
        </header>
        <p className="comments__error" role="alert" data-testid="comments-unavailable">
          {opening.reason}
        </p>
      </section>
    );
  }
  return (
    <>
      {/* "桥是活的"必须**看得见**（与效果意图面板同一条）：人眼判"真实窗口里点一下"的第一件事。 */}
      <p className="comments__host" data-testid="comments-host">
        外壳：{opening.why}
      </p>
      <CommentPanel bridge={opening.bridge} readOnly={props.readOnly === true} />
    </>
  );
}
