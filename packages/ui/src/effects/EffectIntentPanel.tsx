/**
 * 效果意图面板（G-84 的"看得见 + 标得住"）。
 *
 * # 这个组件的边界（写清楚，免得被当成"已经能用"）
 *
 * - 它**不含任何 Tauri 调用**：外壳桥由宿主注入（[`ShellBridge`]）。
 *   本包没有 `@tauri-apps/api` 依赖，真实接线是宿主的事（G-88）。
 * - 它**不猜数据**：清单解析交给 [`parseEffectIntents`]，缺字段就抛（界面不显示 `undefined`）。
 * - 它也**不静默失败**：标注被拒时把外壳给的理由**原样**显示在面板里
 *   （"我标了没反应"是这一族功能最容易落进去的坑）。
 */
import { useCallback, useState } from 'react';
import type { JSX } from 'react';
import {
  formatAt,
  groupByKind,
  parseEffectIntents,
  submitAnnotation,
  submitEffectIntentRemoval,
} from './effectIntents';
import type {
  EffectIntentDraft,
  EffectIntentList,
  EffectIntentView,
  ShellBridge,
} from './effectIntents';

export interface EffectIntentPanelProps {
  /** 外壳桥（宿主注入；判据里注入假的）。 */
  readonly bridge: ShellBridge;
  /**
   * 初始清单（可选）。
   *
   * 它有两个用处：① 宿主拿到第一份清单后直接传进来（省一次往返）；
   * ② **判据**可以在不跑 effect（服务端渲染没有 effect）的前提下渲染出真实内容。
   */
  readonly initial?: EffectIntentList;
  /** 宿主在清单变化后要做的事（例如刷新迁移清单里那一列）。 */
  readonly onChanged?: (list: EffectIntentList) => void;
  /**
   * 全局只读（治理状态给的）：只读时仍可**看**清单，但写入口变灰并说明原因。
   *
   * 为什么不是"点了再被外壳拒"：两种体验的差别是产品要求 —— 后者让用户以为按钮坏了。
   */
  readonly readOnly?: boolean;
}

/** 把一条意图渲染成一行（导出出来是为了让判据直接验"这一行说了什么"）。 */
export function intentRowText(view: EffectIntentView): string {
  const parts = [view.draftSegmentName, `（${view.kind}）`, formatAt(view.atUs)];
  if (view.momentExtended) {
    parts.push('· 时刻型：投影时会补到 1 帧');
  }
  if (view.trackHint !== null) {
    parts.push(`· 希望落在 ${view.trackHint}`);
  }
  return parts.join(' ');
}

export function EffectIntentPanel(props: EffectIntentPanelProps): JSX.Element {
  const { bridge, initial, onChanged, readOnly } = props;
  const [list, setList] = useState<EffectIntentList | null>(initial ?? null);
  const [reason, setReason] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [kind, setKind] = useState('transition');
  const [label, setLabel] = useState('');
  const [atSeconds, setAtSeconds] = useState('0');
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    setBusy(true);
    try {
      const parsed = parseEffectIntents(await bridge.list());
      setList(parsed);
      setReason(null);
      onChanged?.(parsed);
    } catch (error) {
      // 读不到清单也是**可见**的失败（不是"面板空着，看起来就是没有意图"）。
      setReason(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  }, [bridge, onChanged]);

  const annotate = useCallback(async () => {
    const parsedAt = Number(atSeconds);
    if (!Number.isFinite(parsedAt) || parsedAt < 0) {
      setReason('时间点必须是 ≥ 0 的秒数');
      return;
    }
    const draft: EffectIntentDraft = {
      // 意图 id 由界面生成（它只是这条标注的名字，不参与定序；LWW 用外壳分配的时钟）。
      intentId: `intent-${Date.now().toString(36)}`,
      kind,
      label,
      atSeconds: parsedAt,
      durationSeconds: 0,
      trackHint: null,
    };
    setBusy(true);
    const outcome = await submitAnnotation(bridge, draft);
    if (!outcome.ok) {
      setBusy(false);
      setReason(outcome.reason);
      setNotice(null);
      return;
    }
    setReason(null);
    setNotice('已标注并应用（op 已提交给外壳）；正在刷新清单…');
    // 应用之后**立刻刷新清单**：不刷新的话用户会看到"标注成功但清单里没有"，
    // 那正是第 89 轮修掉的那类"看起来发生了、其实没发生"（G-98）。
    await refresh();
  }, [atSeconds, bridge, kind, label, refresh]);

  const remove = useCallback(
    async (intentId: string) => {
      setBusy(true);
      const outcome = await submitEffectIntentRemoval(bridge, intentId);
      if (!outcome.ok) {
        setBusy(false);
        setReason(outcome.reason);
        setNotice(null);
        return;
      }
      setReason(null);
      setNotice(`已请求删除 ${intentId}（op 已提交给外壳）；正在刷新清单…`);
      await refresh();
    },
    [bridge, refresh],
  );

  const groups = list === null ? [] : groupByKind(list);

  return (
    <section className="effect-intents" aria-label="效果意图">
      <header className="effect-intents__header">
        <h2>效果意图</h2>
        <span data-testid="effect-intents-count">
          {list === null ? '尚未读取' : `${list.count} 条`}
        </span>
        <button type="button" onClick={() => void refresh()} disabled={busy}>
          刷新
        </button>
      </header>

      <p className="effect-intents__hint">
        投影到剪映时，每条意图会变成**占位片段**；效果师看到的是片段名（下面每条都给出会写成什么）。
      </p>

      {readOnly === true ? (
        <p className="effect-intents__readonly" data-testid="effect-intents-readonly">
          只读：现在不能标注意图（演示模式或你的角色没有结构编辑权限）—— 看治理条上的出口说明。
        </p>
      ) : null}

      {reason !== null ? (
        <p className="effect-intents__error" role="alert" data-testid="effect-intents-error">
          {reason}
        </p>
      ) : null}
      {notice !== null ? (
        <p className="effect-intents__notice" data-testid="effect-intents-notice">
          {notice}
        </p>
      ) : null}

      <form
        className="effect-intents__form"
        onSubmit={(event) => {
          event.preventDefault();
          if (readOnly === true) {
            return;
          }
          void annotate();
        }}
      >
        <label>
          种类
          <input
            aria-label="效果种类"
            value={kind}
            onChange={(event) => setKind(event.target.value)}
          />
        </label>
        <label>
          说明（给效果师看）
          <input
            aria-label="效果说明"
            value={label}
            onChange={(event) => setLabel(event.target.value)}
          />
        </label>
        <label>
          时间点（秒）
          <input
            aria-label="时间点（秒）"
            value={atSeconds}
            onChange={(event) => setAtSeconds(event.target.value)}
          />
        </label>
        <button type="submit" disabled={busy || readOnly === true}>
          标注
        </button>
      </form>

      {list !== null && list.count === 0 ? (
        <p data-testid="effect-intents-empty">还没有任何效果意图</p>
      ) : null}

      {groups.map((group) => (
        <div key={group.kind} className="effect-intents__group">
          <h3>
            {group.kind}（{group.items.length}）
          </h3>
          <ul>
            {group.items.map((item) => (
              <li key={item.intentId} data-testid={`effect-intent-${item.intentId}`}>
                <span>{intentRowText(item)}</span>
                <button
                  type="button"
                  onClick={() => void remove(item.intentId)}
                  disabled={busy || readOnly === true}
                >
                  删除
                </button>
              </li>
            ))}
          </ul>
        </div>
      ))}
    </section>
  );
}
