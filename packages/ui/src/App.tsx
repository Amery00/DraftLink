/**
 * DraftLink · 纵切骨架的演示外壳（阶段 0）
 *
 * 这一层刻意很薄：它只做三件事 ——
 * 1. 持有一份**只读**的已确认状态（演示数据，真实运行时来自内核快照）；
 * 2. 持有**未确认本地意图**账本（幽灵态来源，§2 WS2-02）与修复提示（§1.2 可见化）；
 * 3. 把 UI 事件（拖动）交给 `intent.ts` 变成意图，再把意图喂回 `layout`。
 *
 * 它**不做**：不改片段字段、不生成 opId、不发网络请求 —— 这些属于内核与传输层（B1 阶段）。
 *
 * 追踪条目：WS5、WS2-02、WS2-03、§1.2。
 */

import { useCallback, useEffect, useMemo, useState } from 'react';
import type { JSX } from 'react';
import './App.css';
import { createDemoProject, DEMO_SOFT_LOCK_CLIP_ID } from './model/demoProject';
import type { RepairNotice } from './model/types';
import { TRACK_KIND_SEQUENCE, TRACK_KIND_TIMED } from './model/types';
import type { RenderProject } from './model/render';
import { fromMicros } from './model/rational';
import { Timeline } from './timeline/Timeline';
import type { MoveIntentRequest } from './timeline/Timeline';
import type { PresenceCursor, PresenceRange, SoftLock } from './timeline/PresenceLayer';
import { RepairBanner } from './timeline/RepairBanner';
import {
  EMPTY_INTENT_SET,
  buildMoveIntent,
  collectIntentRepairs,
  describePlacement,
  samePlacement,
  toPendingIntents,
  upsertIntent,
} from './timeline/intent';
import type { UiIntentSet } from './timeline/intent';
import { layoutIssueToNotice, microsToPx } from './timeline/layout';
import type { LayoutIssue } from './timeline/layout';
import { EffectIntentsSection } from './shell/EffectIntentsSection';
import { CommentsSection } from './shell/CommentsSection';
import { AnchorDeliverySection } from './shell/AnchorDeliverySection';
import { GovernanceBar } from './shell/GovernanceBar';
import { useGovernance } from './shell/useGovernance';
import { SegmentOwnerSection } from './shell/SegmentOwnerSection';
import { useTimelineView } from './shell/useTimelineView';
import { submitMove } from './shell/timelineView';
import { CollaboratorsSection } from './shell/CollaboratorsSection';
import { useCollaborators } from './shell/useCollaborators';

/** 刻度尺高度（px），与 App.css 中的 .dl-ruler 高度一致。 */
const RULER_HEIGHT_PX = 28;

/** 缩放范围（px/秒）：下限能看全 1 分钟，上限能对齐到单帧。 */
const MIN_PX_PER_SECOND = 8;
const MAX_PX_PER_SECOND = 800;

export function App(): JSX.Element {
  // 演示数据：**只在**没有外壳快照时用（浏览器预览 / 外壳读快照失败）。
  // 它是完整的模型（`Project`），因此拖动意图那条通路仍然按它构造 —— 但只在演示态可达。
  const demoProject = useMemo(() => createDemoProject(), []);
  /**
   * 时间线视图（第 89 轮）：接上外壳时是 `derive_snapshot` 的**真实派生快照**
   * （含段落归属 ⇒ 段落徽章有真数据）；没接上时退回演示数据，并且**界面上说清楚**
   * 现在看的是哪一种（顶栏的「数据来源」）。
   */
  const timelineView = useTimelineView();
  const liveView = timelineView.view;
  const project: RenderProject = liveView?.project ?? demoProject;
  const usingShellSnapshot = liveView !== null;
  const [pxPerSecond, setPxPerSecond] = useState(80);
  const [scrollLeftPx, setScrollLeftPx] = useState(0);
  const [intentSet, setIntentSet] = useState<UiIntentSet>(EMPTY_INTENT_SET);
  const [ackNotices, setAckNotices] = useState<readonly RepairNotice[]>([]);
  const [localNotices, setLocalNotices] = useState<readonly RepairNotice[]>([]);
  const [selectedClipId, setSelectedClipId] = useState<string | null>(null);
  const [playheadMicros, setPlayheadMicros] = useState(0);
  const [playing, setPlaying] = useState(false);
  /** 布局诊断（由 Timeline 算出后回传）：缺失派生这类硬错误必须进提示条，绝不静默。 */
  const [layoutIssues, setLayoutIssues] = useState<readonly LayoutIssue[]>([]);
  /**
   * 治理状态（G-86 的 ③ 剩余）：角色 / 演示模式 / 只读态。
   *
   * 只读时要**如实**反映到写入口上（批注 / 效果意图面板的按钮变灰并说明原因）——
   * "按钮能点、点了被拒"与"按钮不能点、并告诉你去哪退出"是两种体验，后者才是产品要求。
   */
  const governance = useGovernance();
  const readOnly = governance.state?.readOnly ?? false;
  /**
   * 协作者栏（G-86 的 ③ / 第 95 轮）：接上外壳会话 —— `presence`（在线，易失）
   * 与 `authors`（从已确认 op 推导的历史）。**它不是演示数据**：在此之前这一栏
   * 画的是写死的假协作者（`peerCursor` / `softLocks`），那正是本轮要换掉的东西。
   */
  const collaborators = useCollaborators();

  // 演示用的本地播放头推进（30fps 的整数微秒近似：每 33ms 推 33ms）。
  // 注意：**不是**时间基准实现 —— 真实播放走内核/解码器时钟（B2 阶段），这里只为让画面有动静。
  useEffect(() => {
    if (!playing) {
      return undefined;
    }
    const handle = window.setInterval(() => {
      setPlayheadMicros((previous) => previous + 33_000);
    }, 33);
    return () => {
      window.clearInterval(handle);
    };
  }, [playing]);

  const rulerMarks = useMemo(() => buildRulerMarks(30, pxPerSecond, scrollLeftPx), [pxPerSecond, scrollLeftPx]);

  /**
   * 拖动/键盘微调 → **两条路**（第 90 轮起）：
   *
   * - 接上外壳真快照 ⇒ **构造 → 应用**一条真的 `move_clip` op，然后重读快照
   *   （G-99：编辑通路终于接上了；失败理由原样显示）；
   * - 没有外壳（浏览器预览）⇒ 演示态：只记本地意图（幽灵态），从来不假装提交。
   *
   * 两条路的落点都由 `Timeline` 在松手处算好（与拖动预览同一套像素规则）。
   */
  const handleMoveIntent = useCallback(
    (request: MoveIntentRequest) => {
      if (usingShellSnapshot) {
        const opening = timelineView.opening;
        if (!opening.ok) {
          return;
        }
        void (async () => {
          const outcome = await submitMove(opening.bridge, {
            clipId: request.clipId,
            toTrackId: request.toTrackId,
            placement: request.placement,
          });
          setLocalNotices((previous) => [
            ...previous,
            outcome.ok
              ? {
                  opId: { clock: { lamport: 0, actor: 'ui:move', seq: previous.length } },
                  rule: 'ui_move_submitted',
                  message: `已提交移动（${request.clipId}）：op 已交给外壳，等它被确认后才会写进工程`,
                }
              : {
                  opId: { clock: { lamport: 0, actor: 'ui:move', seq: previous.length } },
                  rule: 'ui_move_rejected',
                  message: outcome.reason,
                },
          ]);
          if (outcome.ok) {
            // 重读快照：位置由外壳的派生引擎给（前端不算时间），pending 数也随之更新。
            await timelineView.refresh();
          }
        })();
        return;
      }
      // 演示态：意图要用**完整的模型**（锚点/属性都在里面），因此固定用演示工程。
      const result = buildMoveIntent({
        project: demoProject,
        clipId: request.clipId,
        toTrackId: request.toTrackId,
        pointerContentX: request.pointerContentX,
        deltaPx: request.deltaPx,
        pxPerSecond,
        actor: 'me',
        createdAtMs: Date.now(),
        seq: intentSet.nextSeq,
      });
      if ('error' in result) {
        // 意图没产生也要可见化（绝不静默）。
        setLocalNotices((previous) => [
          ...previous,
          {
            opId: { clock: { lamport: 0, actor: 'ui:me', seq: intentSet.nextSeq } },
            rule: 'ui_intent_rejected',
            message: result.error,
          },
        ]);
        return;
      }
      // 落点与已有的未确认意图等价 → 不产生新意图（避免拖动噪音刷屏）。
      const previous = intentSet.intents.find((item) => item.clipId === request.clipId);
      if (previous !== undefined && samePlacement(previous.placement, result.intent.placement)) {
        return;
      }
      setIntentSet((current) => upsertIntent(current, result.intent, result.nextSeq));
      if (result.repairs.length > 0) {
        setLocalNotices((previousNotices) => [...previousNotices, ...result.repairs]);
      }
    },
    [demoProject, intentSet, pxPerSecond, timelineView, usingShellSnapshot],
  );

  /** 模拟「内核 ack 到达」：清空未确认意图与本地提示（真实实现由同步层回调驱动）。 */
  const simulateAck = useCallback(() => {
    setIntentSet(EMPTY_INTENT_SET);
    setLocalNotices([]);
  }, []);

  /** 模拟「内核修复器回传」：展示一条服务端 RepairNotice（§1.2 修复可见化）。 */
  const simulateRemoteRepair = useCallback(() => {
    const notice: RepairNotice = {
      opId: { clock: { lamport: 42, actor: 'peer:演员A', seq: 7 } },
      rule: 'overlap_push_back',
      message: '与相邻片段重叠：已把本片段推后 1 帧（29.97fps），请确认。',
      beforeJson: JSON.stringify({ start: '3200000/1' }),
      afterJson: JSON.stringify({ start: '3233367/1' }),
    };
    setAckNotices((previous) => [...previous, notice]);
  }, []);

  /**
   * 「我知道了」：清空已读提示。
   * 只在**本地已读状态**上生效 —— 不掩盖任何真值：布局诊断只要仍成立，下一帧布局重算后会再回来
   * （这正是「修复绝不静默」的取舍：可见化优先于干净）。
   */
  const dismissAllNotices = useCallback(() => {
    setAckNotices([]);
    setLocalNotices([]);
  }, []);

  const pendingCount = intentSet.intents.filter((item) => item.state === 'PENDING').length;
  const pendingIntentSummary = intentSet.intents
    .filter((item) => item.state === 'PENDING')
    .map((item) => ({ clipId: item.clipId, text: describePlacement(item.placement) }));
  const localCursor: PresenceCursor = {
    actor: '我',
    trackId: 'track-video-1',
    trackKind: TRACK_KIND_SEQUENCE,
    playhead: fromMicros(playheadMicros),
  };
  const peerCursor: PresenceCursor = {
    actor: '演员A',
    trackId: 'track-video-1',
    trackKind: TRACK_KIND_SEQUENCE,
    playhead: fromMicros(4_200_000),
  };
  const peerRange: PresenceRange = {
    key: 'peer-range-1',
    actor: '演员A',
    trackId: 'track-video-1',
    start: fromMicros(2_000_000),
    duration: fromMicros(2_000_000),
    label: '正在看这一段',
  };
  const softLocks: readonly SoftLock[] = [
    { clipId: DEMO_SOFT_LOCK_CLIP_ID, actor: '演员A', start: fromMicros(2_000_000), duration: fromMicros(2_000_000) },
  ];
  /**
   * 时间线上的**真 presence 光标**（G-86 的 ③ / 第 95 轮）。
   *
   * 只保留"聚焦轨道"已知的那些：没有轨道就无从在轨道上定位，宁可不画，也不画一条
   * 漂在角落里的假光标。presence 是**易失观测数据** —— 这里不做任何推算
   * （不插值、不外推、不往未来推），画的就是收到的位置。
   */
  const shellPresenceCursors: readonly PresenceCursor[] = useMemo(
    () =>
      (collaborators.view?.presence.cursors ?? []).flatMap((cursor) =>
        cursor.focusTrackId === null || cursor.focusTrackKind === null
          ? []
          : [
              {
                actor: cursor.actor,
                trackId: cursor.focusTrackId,
                trackKind: cursor.focusTrackKind === 'timed' ? TRACK_KIND_TIMED : TRACK_KIND_SEQUENCE,
                playhead: fromMicros(cursor.playheadUs),
              },
            ],
      ),
    [collaborators.view],
  );

  const notices: readonly RepairNotice[] = [
    ...ackNotices,
    // layout 的硬错误（例如 derived 缺失）也进提示条：跳过渲染绝不允许静默（§1.2 + 本包 layout 纪律）。
    ...localNotices,
    ...layoutIssues.map((issue, index) => ({
      ...layoutIssueToNotice(issue, index),
      // 覆盖 actor：这里的诊断来自「App 侧布局汇总」，与 Timeline 内部的布局是同一份结果，
      // 因此沿用同一条诊断文案，只把来源标清便于排查。
      opId: { clock: { lamport: 0, actor: 'ui:layout', seq: index } },
    })),
    ...collectIntentRepairs(intentSet),
  ];

  return (
    <div className="dl-app">
      <header className="dl-app__bar">
        <div className="dl-app__title">
          {project.name}
          <span className="dl-app__badge">阶段 0 · 纵切骨架</span>
          {/*
            数据来源（第 89 轮）：**必须**显示。演示数据与真实工程长得一模一样，
            不写出来就等于让用户以为"浏览器预览里一切正常"（G-88 的注释里已为
            "空清单 vs 拿不到外壳"付过一次代价，这里是同一族）。
          */}
          <span
            className={
              usingShellSnapshot ? 'dl-app__source dl-app__source--shell' : 'dl-app__source dl-app__source--demo'
            }
            data-testid="data-source"
          >
            {usingShellSnapshot ? '数据来源：外壳实时快照（只读）' : '数据来源：演示数据（未连外壳）'}
          </span>
        </div>
        <div className="dl-app__meta">
          <span>model {project.modelVersion}</span>
          <span>
            帧率 {project.frameRate.num.toString()}/{project.frameRate.den.toString()} 帧/秒
          </span>
          <span>
            分辨率 {project.resolutionWidth}×{project.resolutionHeight} · {project.colorSpace}
          </span>
          <span>未确认意图 {liveView?.pendingIntentCount ?? pendingCount}</span>
        </div>
        <div className="dl-app__actions">
          <button type="button" onClick={() => setPlaying((value) => !value)}>
            {playing ? '暂停' : '播放'}
          </button>
          <button type="button" onClick={() => setPxPerSecond((value) => clamp(value / 1.5, MIN_PX_PER_SECOND, MAX_PX_PER_SECOND))}>
            缩小
          </button>
          <button type="button" onClick={() => setPxPerSecond((value) => clamp(value * 1.5, MIN_PX_PER_SECOND, MAX_PX_PER_SECOND))}>
            放大
          </button>
          {timelineView.opening.ok ? (
            <button type="button" onClick={() => void timelineView.refresh()} disabled={timelineView.busy}>
              刷新快照
            </button>
          ) : null}
          {/* 这两个按钮模拟内核/同步层的回传，证明「ack 后本地意图消失、修复提示接管」这条链路。 */}
          <button type="button" onClick={simulateAck} disabled={pendingCount === 0}>
            模拟内核 ack
          </button>
          <button type="button" onClick={simulateRemoteRepair}>
            模拟收到修复通知
          </button>
        </div>
      </header>

      {/*
        读外壳快照失败时必须**当场**说出来（而不是静默退回演示数据）：
        否则用户会以为屏幕上画的是自己的工程。
      */}
      {timelineView.reason !== null ? (
        <p className="dl-app__source-error" role="alert" data-testid="snapshot-error">
          读取外壳快照失败：{timelineView.reason} —— 下面显示的是**演示数据**，不是你的工程。
        </p>
      ) : null}

      <RepairBanner notices={notices} onDismiss={dismissAllNotices} />

      {/*
        治理条（G-86 的 ③ 剩余 / 第 88 轮）：角色 + 演示模式横幅（含 Esc 出口）+ 只读态。
        它读的是外壳 `governance_state`（能力逐项来自内核矩阵），界面**不自己推**权限。
        只读态会传给下面两个写入面板（批注 / 效果意图），让"不能写"在按钮上也是事实。
      */}
      <GovernanceBar
        state={governance.state}
        reason={governance.reason}
        busy={governance.busy}
        onOpenPresentation={() => {
          void governance.openPresentation();
        }}
        onClosePresentation={() => {
          void governance.closePresentation();
        }}
      />

      {/*
        协作者栏（G-86 的 ③ / 第 95 轮）：**在线**（presence，易失）与**历史**
        （从已确认 op 推导的作者）分开显示。它读的是外壳 `collaborators`，
        因此在浏览器预览里会如实说"拿不到外壳会话"，而不是显示一个空成员列表。
      */}
      <CollaboratorsSection
        view={collaborators.view}
        bridgeReason={collaborators.opening.ok ? null : collaborators.opening.reason}
        reason={collaborators.reason}
        busy={collaborators.busy}
        onRefresh={() => {
          void collaborators.refresh();
        }}
      />

      <div className="dl-app__stage">
        <div className="dl-ruler" style={{ height: `${RULER_HEIGHT_PX}px` }}>
          {rulerMarks.map((mark) => (
            <span key={mark.key} className="dl-ruler__mark" style={{ left: `${mark.x}px` }}>
              {mark.label}
            </span>
          ))}
          <span
            className="dl-ruler__playhead"
            style={{ left: `${playheadX(playheadMicros, pxPerSecond, scrollLeftPx)}px` }}
            title={`播放头 ${playheadMicros}us`}
          />
        </div>
        <Timeline
          project={project}
          pendingIntents={usingShellSnapshot ? [] : toPendingIntents(intentSet)}
          pxPerSecond={pxPerSecond}
          scrollLeftPx={scrollLeftPx}
          onScrollChange={setScrollLeftPx}
          onMoveIntent={handleMoveIntent}
          onSelectClip={setSelectedClipId}
          /*
            软占用 / 光标 / 区间（presence）：光标那一路已经接上**真数据**
            （G-86 的 ③ / 第 95 轮 —— `collaborators` 命令 → 外壳会话的 presence 中继）。
            `ranges` / `softLocks` 仍是演示数据：协议里的 presence 只承载**光标**，
            没有区间/占用这两种载荷，凭空画出来就是在演示一个不存在的功能。
          */
          softLocks={usingShellSnapshot ? [] : softLocks}
          cursors={usingShellSnapshot ? shellPresenceCursors : [localCursor, peerCursor]}
          ranges={usingShellSnapshot ? [] : [peerRange]}
          notices={[]}
          onDismissNotices={dismissAllNotices}
          onLayoutIssues={setLayoutIssues}
          showIssueList={false}
          /*
            只读**只看治理态**（演示模式 / 角色没有结构编辑权限）：第 90 轮把拖动接到了
            真的 `move_clip` op 提交，因此"数据来自外壳"不再是禁用编辑的理由。
          */
          readOnly={readOnly}
        />
      </div>

      {/*
        段落归属的写入入口（G-86 的 ③ 最后一块 / 第 89 轮）：没有它，时间线上的
        段落徽章就只能显示演示数据里的名字。写完之后它会让 App **重读快照**，
        于是"改完归属 ⇒ 徽章立刻变"走的是同一条真数据通路。
      */}
      <SegmentOwnerSection
        opening={timelineView.opening}
        view={liveView}
        onChanged={() => {
          void timelineView.refresh();
        }}
        readOnly={readOnly}
      />

      {/*
        效果意图面板（G-84 + G-88）：它自带宿主探测 —— 在外壳里是一条真桥，
        不在外壳里显示的是一句"为什么没有桥"。挂在这里而不是嵌进演示数据里：
        它的数据**只**来自外壳命令，与上面那份演示用只读状态无关。
      */}
      <EffectIntentsSection readOnly={readOnly} />

      {/*
        批注面板（G-86 的 ③ 第一块 / WS5-04）：与效果意图同一个形态（自带宿主探测）。
        它写的是**不进交付物**的批注 —— 投影器不读它，所以观众也能写；
        这条边界在界面上也写出来了（面板顶部那一句），不留给用户猜。
      */}
      <CommentsSection readOnly={readOnly} />

      {/*
        外部锚交付（G-79 的入口）：与上面那段同一个形态 —— 探不到外壳就显示
        "为什么没有这个按钮"。它放在这里而不是藏在导出之后：交付这件事的时限
        是"用户还记得这次交付是什么时候"，不是"下次打开工程时"。
      */}
      <AnchorDeliverySection />

      <footer className="dl-app__status">
        <span>选中：{selectedClipId ?? '无'}</span>
        <span>缩放：{pxPerSecond.toFixed(0)} px/秒</span>
        <span>滚动：{scrollLeftPx.toFixed(0)} px</span>
        <span>播放头：{playheadMicros}us</span>
        {/* 幽灵态是 aria-hidden 的视觉预览，因此把「未确认意图是什么」用文字说一遍（可达性 + 可见化）。 */}
        <span>
          未确认意图：
          {pendingIntentSummary.length === 0
            ? '无'
            : pendingIntentSummary.map((item) => `${item.clipId} ${item.text}`).join('；')}
        </span>
        <span className="dl-app__hint">
          {usingShellSnapshot
            ? '时间线是外壳的真实派生快照：拖动/键盘微调会提交一条 move op（未确认前在提示条里可见），位置始终由外壳的派生引擎给。'
            : '拖动片段：松手前是幽灵态（虚线 + 半透明）；序列型按顺序落位，时间型改位置；软占用只是提示，不阻止你编辑。'}
        </span>
      </footer>
    </div>
  );
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), max);
}

function playheadX(playheadMicros: number, pxPerSecond: number, scrollLeftPx: number): number {
  return microsToPx(playheadMicros, pxPerSecond) - scrollLeftPx;
}

/** 刻度尺刻度：每 stepSeconds 秒一个记号（纯展示，不参与时间量运算）。 */
function buildRulerMarks(
  stepSeconds: number,
  pxPerSecond: number,
  scrollLeftPx: number,
): readonly { readonly key: string; readonly x: number; readonly label: string }[] {
  const marks: { key: string; x: number; label: string }[] = [];
  for (let second = 0; second < 120; second += stepSeconds) {
    const x = second * pxPerSecond - scrollLeftPx;
    if (x < -80 || x > 4000) {
      continue;
    }
    marks.push({ key: `t${second}`, x, label: `${second}s` });
  }
  return marks;
}
