/**
 * 治理条（G-86 的 ③ 剩余）：**角色 / 演示模式横幅 / 只读态**（第 88 轮）。
 *
 * 纯展示组件：状态与动作都由宿主给（`App` 用 `useGovernance` 拿到），因此
 * `react-dom/server` 就能把四种画面完整渲染成字符串判据。
 *
 * # 三条必须成立的事
 *
 * 1. **横幅始终可见，出口写在里面**（设计文档 §8 风险 18：一键盘退出、不隐藏出口）；
 * 2. **Esc 真的能退**（`useEffect` 监听 keydown；演示模式开着时才装监听）；
 * 3. **只读态要能照做**：告诉用户"为什么不能写"和"出口在哪"，而不是把按钮变灰了事。
 */

import { useEffect } from 'react';
import type { JSX } from 'react';
import { readOnlyLineText, roleLineText } from './governance';
import type { GovernanceStateView } from './governance';

export interface GovernanceBarProps {
  /** 治理状态；`null` = 还没读到（与"读到且为只读"必须区分开）。 */
  readonly state: GovernanceStateView | null;
  /** 读状态失败的理由（原样显示）。 */
  readonly reason?: string | null;
  /** 开启演示模式（只有主持人有这个按钮）。 */
  readonly onOpenPresentation?: () => void;
  /** 退出演示模式（**任何人**都能按 —— 安全阀）。 */
  readonly onClosePresentation?: () => void;
  /** 按钮是否忙（避免连点）。 */
  readonly busy?: boolean;
}

export function GovernanceBar(props: GovernanceBarProps): JSX.Element {
  const { state, reason, onOpenPresentation, onClosePresentation, busy } = props;

  // Esc = 一键盘退出（演示模式开着时才装监听；关闭时摘掉，不留常驻监听）。
  useEffect(() => {
    if (state === null || !state.presentation.active || onClosePresentation === undefined) {
      return undefined;
    }
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        onClosePresentation();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [state, onClosePresentation]);

  return (
    <section className="governance" aria-label="治理">
      <div className="governance__line">
        <span className="governance__role" data-testid="governance-role">
          {state === null ? '治理状态：尚未读取' : roleLineText(state)}
        </span>
        {state !== null && state.readOnly ? (
          <span className="governance__readonly" data-testid="governance-readonly">
            只读
          </span>
        ) : null}
        {state !== null && !state.presentation.active && state.capabilities.open_presentation ? (
          <button type="button" onClick={onOpenPresentation} disabled={busy === true}>
            开启演示模式
          </button>
        ) : null}
      </div>

      {reason !== null && reason !== undefined ? (
        <p className="governance__error" role="alert" data-testid="governance-error">
          {reason}
        </p>
      ) : null}

      {state !== null && state.presentation.active ? (
        <div className="governance__banner" role="status" data-testid="governance-banner">
          <strong>{state.presentation.banner}</strong>
          <button type="button" onClick={onClosePresentation} disabled={busy === true}>
            退出演示模式（Esc）
          </button>
        </div>
      ) : null}

      {state !== null && state.readOnly ? (
        <p className="governance__hint" data-testid="governance-hint">
          {readOnlyLineText(state)}
        </p>
      ) : null}
    </section>
  );
}
