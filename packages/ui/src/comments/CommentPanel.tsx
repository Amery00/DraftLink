/**
 * 批注面板（G-86 的 ③ 第一块 / WS5-04：协作者栏里"批注"那一列的界面）。
 *
 * # 边界（写清楚，免得被当成"协作者栏做完了"）
 *
 * - **不含任何 Tauri 调用**：外壳桥由宿主注入（[`CommentBridge`]），面板在 node 里可完整判据覆盖。
 * - **不猜数据**：清单解析交给 [`parseComments`]，缺字段就抛（界面不显示 `undefined`）。
 * - **不静默失败**：写入被拒时把外壳给的理由**原样**摆出来（"我写了没反应"是这一族最深的坑）。
 * - **不假装进了片子**：顶部说明写清"批注不进交付物"——这正是它对观众也开放的理由。
 */

import { useCallback, useState } from 'react';
import type { JSX } from 'react';
import { commentRowText, parseComments, submitComment, submitCommentRemoval } from './commentModel';
import type { CommentBridge, CommentDraft, CommentList, CommentView } from './commentModel';
import { secondsToMicros } from '../model/format';

export interface CommentPanelProps {
  /** 外壳桥（宿主注入；判据里注入假的）。 */
  readonly bridge: CommentBridge;
  /**
   * 初始清单（可选）。
   *
   * 它有两个用处：① 宿主拿到第一份清单后直接传进来（省一次往返）；
   * ② **判据**可以在不跑 effect（`react-dom/server` 没有 effect）的前提下渲染出真实内容。
   */
  readonly initial?: CommentList;
  /** 宿主在清单变化后要做的事。 */
  readonly onChanged?: (list: CommentList) => void;
  /** 全局只读（治理状态给的）：可看清单，但写入口变灰并说明原因。 */
  readonly readOnly?: boolean;
}

export function CommentPanel(props: CommentPanelProps): JSX.Element {
  const { bridge, initial, onChanged, readOnly } = props;
  const [list, setList] = useState<CommentList | null>(initial ?? null);
  const [reason, setReason] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [text, setText] = useState('');
  const [atSeconds, setAtSeconds] = useState('0');
  const [clipId, setClipId] = useState('');
  const [resolved, setResolved] = useState(false);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    setBusy(true);
    try {
      const parsed = parseComments(await bridge.listComments());
      setList(parsed);
      setReason(null);
      onChanged?.(parsed);
    } catch (error) {
      // 读不到清单也是**可见**的失败（不是"面板空着，看起来就是没有批注"）。
      setReason(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  }, [bridge, onChanged]);

  const write = useCallback(async () => {
    const parsedAt = Number(atSeconds);
    if (!Number.isFinite(parsedAt) || parsedAt < 0) {
      setReason('时间点必须是 ≥ 0 的秒数');
      return;
    }
    let atUs: number;
    try {
      // 秒 → 微秒的换算只在这一处（非整数微秒会抛 —— 那说明输入侧做了浮点运算）。
      atUs = secondsToMicros(parsedAt);
    } catch (error) {
      setReason(error instanceof Error ? error.message : String(error));
      return;
    }
    const trimmedClip = clipId.trim();
    const draft: CommentDraft = {
      // 批注 id 由界面生成（它只是这条意见的名字，不参与定序；LWW 用外壳分配的时钟）。
      commentId: `comment-${Date.now().toString(36)}`,
      text,
      atUs,
      durationUs: 0,
      clipId: trimmedClip.length === 0 ? null : trimmedClip,
      resolved,
    };
    setBusy(true);
    const outcome = await submitComment(bridge, draft);
    if (!outcome.ok) {
      setBusy(false);
      setReason(outcome.reason);
      setNotice(null);
      return;
    }
    // 外壳把 op 交给唯一入队漏斗之后，**合成视图**里立刻就有它 ⇒ 清单可以马上刷新。
    try {
      const parsed = parseComments(await bridge.listComments());
      setList(parsed);
      onChanged?.(parsed);
      setReason(null);
      setNotice('已写下（批注不进交付物，只给协作者看）');
      setText('');
    } catch (error) {
      setReason(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  }, [atSeconds, bridge, clipId, onChanged, resolved, text]);

  const toggleResolved = useCallback(
    async (view: CommentView) => {
      setBusy(true);
      const outcome = await submitComment(bridge, {
        commentId: view.commentId,
        text: view.text,
        atUs: view.atUs,
        durationUs: view.durationUs,
        clipId: view.clipId,
        resolved: !view.resolved,
      });
      if (!outcome.ok) {
        setBusy(false);
        setReason(outcome.reason);
        return;
      }
      try {
        const parsed = parseComments(await bridge.listComments());
        setList(parsed);
        onChanged?.(parsed);
        setReason(null);
        setNotice(view.resolved ? '已标回待处理' : '已标为处理完');
      } catch (error) {
        setReason(error instanceof Error ? error.message : String(error));
      } finally {
        setBusy(false);
      }
    },
    [bridge, onChanged],
  );

  const remove = useCallback(
    async (commentId: string) => {
      setBusy(true);
      const outcome = await submitCommentRemoval(bridge, commentId);
      if (!outcome.ok) {
        setBusy(false);
        setReason(outcome.reason);
        setNotice(null);
        return;
      }
      try {
        const parsed = parseComments(await bridge.listComments());
        setList(parsed);
        onChanged?.(parsed);
        setReason(null);
        setNotice(`已删除 ${commentId}（op 已提交给外壳）`);
      } catch (error) {
        setReason(error instanceof Error ? error.message : String(error));
      } finally {
        setBusy(false);
      }
    },
    [bridge, onChanged],
  );

  return (
    <section className="comments" aria-label="批注">
      <header className="comments__header">
        <h2>批注</h2>
        <span data-testid="comments-count">{list === null ? '尚未读取' : `${list.count} 条`}</span>
        <button type="button" onClick={() => void refresh()} disabled={busy}>
          刷新
        </button>
      </header>

      <p className="comments__hint">
        批注**不进交付物**（投影器不读它，草稿里不会出现）：这里写的是给协作者看的意见，
        所以观众也能写。
      </p>

      {readOnly === true ? (
        <p className="comments__readonly" data-testid="comments-readonly">
          只读：现在不能写批注（演示模式或你的角色没有对应权限）—— 看治理条上的出口说明。
        </p>
      ) : null}

      {reason !== null ? (
        <p className="comments__error" role="alert" data-testid="comments-error">
          {reason}
        </p>
      ) : null}
      {notice !== null ? (
        <p className="comments__notice" data-testid="comments-notice">
          {notice}
        </p>
      ) : null}

      <form
        className="comments__form"
        onSubmit={(event) => {
          event.preventDefault();
          if (readOnly === true) {
            return;
          }
          void write();
        }}
      >
        <label>
          正文
          <input
            aria-label="批注正文"
            value={text}
            onChange={(event) => setText(event.target.value)}
          />
        </label>
        <label>
          时间点（秒）
          <input
            aria-label="批注时间点（秒）"
            value={atSeconds}
            onChange={(event) => setAtSeconds(event.target.value)}
          />
        </label>
        <label>
          片段 id（可选）
          <input
            aria-label="批注片段 id（可选）"
            value={clipId}
            onChange={(event) => setClipId(event.target.value)}
          />
        </label>
        <label>
          已处理
          <input
            type="checkbox"
            aria-label="批注已处理"
            checked={resolved}
            onChange={(event) => setResolved(event.target.checked)}
          />
        </label>
        <button type="submit" disabled={busy || readOnly === true}>
          写批注
        </button>
      </form>

      {list !== null && list.count === 0 ? (
        <p data-testid="comments-empty">还没有任何批注</p>
      ) : null}

      {list !== null && list.count > 0 ? (
        <ul className="comments__list">
          {list.comments.map((item) => (
            <li key={item.commentId} data-testid={`comment-${item.commentId}`}>
              <span>{commentRowText(item)}</span>
              <button
                type="button"
                onClick={() => void toggleResolved(item)}
                disabled={busy || readOnly === true}
              >
                {item.resolved ? '标回待处理' : '标为处理完'}
              </button>
              <button
                type="button"
                onClick={() => void remove(item.commentId)}
                disabled={busy || readOnly === true}
              >
                删除
              </button>
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}
