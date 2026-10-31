/**
 * DraftLink · 段落归属的**写入入口**（G-86 的 ③ 最后一块 / 第 89 轮）
 *
 * # 为什么它必须存在
 *
 * "段落徽章"要显示"某人负责的区间"。名字来自模型的 `Track.owner_hint`，
 * 而在此之前**没有任何地方能设置它** —— 徽章就算做出来，也永远只有演示数据里的名字。
 * 这一屏就是那个缺失的入口：选一条轨道、写一个名字、应用。
 *
 * # 三条纪律（与其它面板一致）
 *
 * - **不含 Tauri 调用**：桥由宿主注入（[`TimelineBridge`]），本组件在 node 里可完整判据覆盖；
 * - **不静默失败**：写入被拒（例如观众没有结构编辑权限）时把外壳理由**原样**摆出来；
 * - **说清它是软提示**："某人负责"不代表别人不能改（§7：段落所有权是软约束，不是锁）。
 */

import { useCallback, useMemo, useState } from 'react';
import type { JSX } from 'react';
import { submitTrackOwner } from './timelineView';
import type { TimelineView } from './timelineView';
import type { TimelineBridgeOpening } from './tauriHost';

export interface SegmentOwnerSectionProps {
  /** 打开结果（判据注入；生产里不传，用 `App` 传进来的那一份）。 */
  readonly opening: TimelineBridgeOpening;
  /** 外壳快照（`null` = 还没读到 / 读失败）。 */
  readonly view: TimelineView | null;
  /** 写入成功后要做的事（`App` 用它重读快照 ⇒ 徽章与片段一起更新）。 */
  readonly onChanged?: () => void;
  /** 全局只读（治理状态）：仍可看归属，但写入口变灰并说明原因。 */
  readonly readOnly?: boolean;
}

export function SegmentOwnerSection(props: SegmentOwnerSectionProps): JSX.Element {
  const { opening, view, onChanged, readOnly } = props;
  const tracks = useMemo(() => view?.project.tracks ?? [], [view]);
  const [trackId, setTrackId] = useState('');
  const [owner, setOwner] = useState('');
  const [reason, setReason] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // 选中的轨道：用户没选过就默认第一条（"没选"不该让按钮悄悄失效）。
  const effectiveTrackId = trackId.length > 0 ? trackId : (tracks[0]?.trackId ?? '');
  const currentOwner =
    tracks.find((track) => track.trackId === effectiveTrackId)?.ownerHint ?? null;

  const apply = useCallback(
    async (nextOwner: string) => {
      if (!opening.ok) {
        setReason(opening.reason);
        return;
      }
      if (effectiveTrackId.length === 0) {
        setReason('还没有可写归属的轨道 —— 先让外壳给出一份快照（点「刷新快照」）');
        return;
      }
      setBusy(true);
      const outcome = await submitTrackOwner(opening.bridge, effectiveTrackId, nextOwner);
      setBusy(false);
      if (!outcome.ok) {
        // 拒绝理由**原样**显示（外壳已经点名了角色与缺失的能力）。
        setReason(outcome.reason);
        setNotice(null);
        return;
      }
      setReason(null);
      setNotice(
        nextOwner.trim().length === 0
          ? `已清除 ${effectiveTrackId} 的段落归属`
          : `已把 ${effectiveTrackId} 的段落归属设为「${nextOwner.trim()}」`,
      );
      onChanged?.();
    },
    [effectiveTrackId, onChanged, opening],
  );

  if (!opening.ok) {
    // 不在外壳里时显示**为什么没有这个入口**，而不是摆一个必然失败的表单。
    return (
      <section className="segment-owner segment-owner--unavailable" aria-label="段落归属">
        <header className="segment-owner__header">
          <h2>段落归属</h2>
        </header>
        <p className="segment-owner__error" role="alert" data-testid="segment-owner-unavailable">
          {opening.reason}
        </p>
      </section>
    );
  }

  return (
    <section className="segment-owner" aria-label="段落归属">
      <header className="segment-owner__header">
        <h2>段落归属</h2>
        <span data-testid="segment-owner-count">
          {view === null ? '尚未读取快照' : `${tracks.length} 条轨道`}
        </span>
      </header>

      <p className="segment-owner__hint">
        段落归属是**软提示**（§7）：写上名字只表示"这一段由他负责"，别人**仍然可以改**，
        徽章不会阻止任何编辑。
      </p>

      {readOnly === true ? (
        <p className="segment-owner__readonly" data-testid="segment-owner-readonly">
          只读：现在不能改归属（演示模式或你的角色没有结构编辑权限）—— 看治理条上的出口说明。
        </p>
      ) : null}

      {reason !== null ? (
        <p className="segment-owner__error" role="alert" data-testid="segment-owner-error">
          {reason}
        </p>
      ) : null}
      {notice !== null ? (
        <p className="segment-owner__notice" data-testid="segment-owner-notice">
          {notice}
        </p>
      ) : null}

      {view === null ? (
        <p className="segment-owner__empty" data-testid="segment-owner-empty">
          还没有读到外壳快照 —— 归属写在哪条轨道上无从判断（先说清"没有数据"，而不是摆一个空下拉框）。
        </p>
      ) : (
        <form
          className="segment-owner__form"
          onSubmit={(event) => {
            event.preventDefault();
            if (readOnly === true) {
              return;
            }
            void apply(owner);
          }}
        >
          <label>
            轨道
            <select
              aria-label="轨道"
              value={effectiveTrackId}
              onChange={(event) => setTrackId(event.target.value)}
            >
              {tracks.map((track) => (
                <option key={track.trackId} value={track.trackId}>
                  {track.trackId}
                  {track.ownerHint === undefined ? '' : `（现归属 ${track.ownerHint}）`}
                </option>
              ))}
            </select>
          </label>
          <label>
            负责的人
            <input
              aria-label="负责的人"
              value={owner}
              placeholder={currentOwner === null ? '例如：小李' : currentOwner}
              onChange={(event) => setOwner(event.target.value)}
            />
          </label>
          <button type="submit" disabled={busy || readOnly === true}>
            设置归属
          </button>
          <button
            type="button"
            disabled={busy || readOnly === true}
            onClick={() => {
              if (readOnly === true) {
                return;
              }
              setOwner('');
              void apply('');
            }}
          >
            清除归属
          </button>
        </form>
      )}
    </section>
  );
}
