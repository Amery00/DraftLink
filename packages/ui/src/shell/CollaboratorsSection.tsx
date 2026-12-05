/**
 * 协作者栏（G-86 的 ③：协作者栏数据通路；第 95 轮）。
 *
 * 纯展示组件：状态由宿主给（`App` 用 `useCollaborators` 拿到），因此
 * `react-dom/server` 就能把每种画面完整渲染成字符串判据。
 *
 * # 它要回答的三个问题（也就是三条判据）
 *
 * 1. **我在哪个房间、我是谁** —— 否则"协作者"没有坐标；
 * 2. **在线那一路通没通** —— `channel` 三种状态各有各的话，**绝不显示成空列表**
 *    （空列表会被读成"没有协作者"，那是在撒谎）；
 * 3. **历史那一路是谁** —— 明确标注"来自已确认 op，**不是**在线状态"。
 */

import type { JSX } from 'react';
import {
  authorLineText,
  cursorLineText,
  meLineText,
  presenceChannelText,
  presenceCountersText,
} from './collaborators';
import type { CollaboratorsView } from './collaborators';

export interface CollaboratorsSectionProps {
  /** 协作者数据；`null` = 还没读到（与"读到且为空"必须区分开）。 */
  readonly view: CollaboratorsView | null;
  /** 桥不可用的理由（例如不在外壳里）—— **原样显示**，不静默变成空列表。 */
  readonly bridgeReason?: string | null;
  /** 读失败的运营理由（外壳拒绝 / 解析失败）。 */
  readonly reason?: string | null;
  readonly busy?: boolean;
  readonly onRefresh?: () => void;
}

export function CollaboratorsSection(props: CollaboratorsSectionProps): JSX.Element {
  const { view, bridgeReason, reason, busy, onRefresh } = props;
  const why = bridgeReason ?? reason ?? null;

  return (
    <section className="collaborators" aria-label="协作者">
      <div className="collaborators__head">
        <strong>协作者</strong>
        {view === null ? (
          <span className="collaborators__source" data-testid="collaborators-source">
            尚未读取外壳会话
          </span>
        ) : (
          <span className="collaborators__source" data-testid="collaborators-source">
            数据来源：外壳实时会话（只读）
          </span>
        )}
        {onRefresh === undefined ? null : (
          <button type="button" onClick={onRefresh} disabled={busy === true}>
            刷新协作者
          </button>
        )}
      </div>

      {why === null ? null : (
        <p className="collaborators__error" role="alert" data-testid="collaborators-error">
          {why}
        </p>
      )}

      {view === null ? null : (
        <>
          <p className="collaborators__me" data-testid="collaborators-me">
            {meLineText(view)}
          </p>

          {/*
            在线那一路：三种状态三种话。**不要**在没有数据时渲染一个空清单 ——
            那与"有人但都离线"长得一模一样。
          */}
          <p
            className={`collaborators__channel collaborators__channel--${view.presence.channel}`}
            data-testid="collaborators-presence"
          >
            {presenceChannelText(view.presence.channel)}
          </p>
          <p className="collaborators__counters" data-testid="collaborators-counters">
            {presenceCountersText(view.presence)}
          </p>

          {view.presence.channel !== 'live' || view.presence.cursors.length === 0 ? null : (
            <ul className="collaborators__cursors" data-testid="collaborators-cursors">
              {view.presence.cursors.map((cursor) => (
                <li key={cursor.actor} className="collaborators__cursor">
                  {cursorLineText(cursor)}
                </li>
              ))}
            </ul>
          )}

          {view.presence.channel === 'live' && view.presence.cursors.length === 0 ? (
            <p className="collaborators__hint" data-testid="collaborators-no-cursors">
              已接通，但此刻还没收到别人的光标（房间里可能只有你，或别人的帧还没到 ——
              presence 是搭车送达的，最多晚一次往返）
            </p>
          ) : null}

          <p className="collaborators__authors-title" data-testid="collaborators-authors-title">
            参与者（来自**已确认 op** 的历史 —— 不是在线状态；「谁在线」只看上面那一段）
          </p>
          {view.authors.length === 0 ? (
            <p className="collaborators__hint" data-testid="collaborators-no-authors">
              这份工程的历史里还没有任何 op
            </p>
          ) : (
            <ul className="collaborators__authors" data-testid="collaborators-authors">
              {view.authors.map((author) => (
                <li key={author.actor} className="collaborators__author">
                  {authorLineText(author)}
                </li>
              ))}
            </ul>
          )}
        </>
      )}
    </section>
  );
}
