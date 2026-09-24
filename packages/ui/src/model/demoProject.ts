/**
 * DraftLink · 纵切骨架演示数据（**仅供本包独立跑起来看渲染**）
 *
 * 为什么手写：
 * 阶段 0 的 UI 要能独立 `vite build` / 独立看渲染，而内核（crates/model 的派生引擎）
 * 与传输层（同步房间）都不在本包内；这里给一份**与内核派生规则一致**的固定数据，
 * 保证「序列型位置 = 前置片段时长累加」这条不变量在演示数据里也是成立的。
 *
 * 纪律：
 * - 这里的 `derived` 是**数据**，不是前端算出来的：真实运行时它来自内核回填；
 * - 数据里含一个**故意缺 derived 的片段**（`clip-text-orphan`，独占一条序列轨），
 *   用来演示「derived 缺失 → 报错而不是猜位置」的兜底与修复提示条（§1.2 可见化）：
 *   该轨会渲染为空 + 一条诊断，而不是把片段画在 0 处骗人。
 *
 * 追踪条目：WS5、§1.1、§1.2、§2 WS2-02。
 */

import type { Clip, Project, Rational } from './types';
import { TRACK_KIND_SEQUENCE, TRACK_KIND_TIMED, headAnchor, tailAnchor } from './types';
import { ZERO, add, fromFrames, fromMicros } from './rational';

/** 演示工程帧率：30000/1001（≈29.97）——刻意用非整数帧率，任何浮点漂移都会立刻显形。 */
export const DEMO_FRAME_RATE: Rational = fromFrames(1001, fromMicros(30000));

function makeClip(params: {
  readonly clipId: string;
  readonly trackId: string;
  readonly assetId: string;
  readonly sourceIn: Rational;
  readonly duration: Rational;
  readonly anchor?: Clip['anchor'];
  readonly derivedStart?: Rational;
  readonly withDerived?: boolean;
}): Clip {
  const { clipId, trackId, assetId, sourceIn, duration, anchor, derivedStart, withDerived } = params;
  const sourceOut = add(sourceIn, duration);
  const base: Omit<Clip, 'derived'> = {
    clipId,
    trackId,
    assetId,
    sourceIn,
    sourceOut,
    duration,
    anchor: anchor ?? tailAnchor(),
    properties: [],
    deletedBy: '',
  };
  if (withDerived === false) {
    // 刻意不给 derived：用于演示 layout 的「不猜位置」兜底。
    return base;
  }
  return {
    ...base,
    derived: {
      start: derivedStart ?? ZERO,
      duration,
      // 派生引擎版本：阶段 0 与 versions.lock.toml 的 projection_version 占位（0.0.0）对齐，
      // 这里用 1 表示「本演示数据的派生快照是第 1 版」。
      revision: 1,
    },
  };
}

/**
 * 构造演示工程：序列型视频轨 + 时间型音频轨 + 一条演示「派生缺失」的序列轨。
 * 序列型起点严格按「前置片段时长累加」得出（与内核派生规则一致）。
 */
export function createDemoProject(): Project {
  const fps = DEMO_FRAME_RATE;
  const oneSecond = fromMicros(1_000_000);
  const twoSeconds = fromMicros(2_000_000);

  const videoA = makeClip({
    clipId: 'clip-video-a',
    trackId: 'track-video-1',
    assetId: 'sha256:aaaa1111',
    sourceIn: ZERO,
    duration: twoSeconds,
    anchor: headAnchor(),
    derivedStart: ZERO,
  });
  const videoB = makeClip({
    clipId: 'clip-video-b',
    trackId: 'track-video-1',
    assetId: 'sha256:bbbb2222',
    sourceIn: fromFrames(30, fps),
    duration: twoSeconds,
    anchor: { clipId: 'clip-video-a', before: false, fallbackAnchor: '' },
    derivedStart: twoSeconds,
  });
  const videoC = makeClip({
    clipId: 'clip-video-c',
    trackId: 'track-video-1',
    assetId: 'sha256:cccc3333',
    sourceIn: fromFrames(90, fps),
    duration: oneSecond,
    anchor: { clipId: 'clip-video-b', before: false, fallbackAnchor: '' },
    derivedStart: add(twoSeconds, twoSeconds),
  });

  // 独占一条序列轨、且刻意缺 derived：该轨渲染为空 + 诊断，用来演示兜底纪律。
  const orphan = makeClip({
    clipId: 'clip-text-orphan',
    trackId: 'track-text-1',
    assetId: 'sha256:dddd4444',
    sourceIn: ZERO,
    duration: oneSecond,
    anchor: headAnchor(),
    withDerived: false,
  });

  const audioA = makeClip({
    clipId: 'clip-audio-a',
    trackId: 'track-audio-1',
    assetId: 'sha256:eeee5555',
    sourceIn: ZERO,
    duration: twoSeconds,
    derivedStart: ZERO,
  });
  const audioB = makeClip({
    clipId: 'clip-audio-b',
    trackId: 'track-audio-1',
    assetId: 'sha256:ffff6666',
    sourceIn: ZERO,
    duration: twoSeconds,
    // 时间型轨道位置为真相：故意留空隙（1.2s 起），演示「位置不必紧贴」。
    derivedStart: fromMicros(1_200_000),
  });

  return {
    projectId: 'demo-project',
    name: '纵切骨架演示工程',
    // 与 proto/draftlink/VERSION 同源；阶段 0 为 0.1.0。
    modelVersion: '0.1.0',
    frameRate: fps,
    resolutionWidth: 1920,
    resolutionHeight: 1080,
    colorSpace: 'bt709',
    tracks: [
      { trackId: 'track-video-1', kind: TRACK_KIND_SEQUENCE, index: 0, locked: false, ownerHint: '我' },
      { trackId: 'track-audio-1', kind: TRACK_KIND_TIMED, index: 1, locked: true, ownerHint: '声音同事' },
      { trackId: 'track-text-1', kind: TRACK_KIND_SEQUENCE, index: 2, locked: false, ownerHint: '字幕同事' },
    ],
    clips: [videoA, videoB, videoC, orphan, audioA, audioB],
  };
}

/** 演示用的协作者软占用（**不是锁**：UI 只显示「XX 正在调整」，绝不阻止编辑）。 */
export const DEMO_SOFT_LOCK_CLIP_ID = 'clip-video-b';
