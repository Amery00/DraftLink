/**
 * DraftLink · **渲染视图**的类型（G-86 的 ③ 最后一块 / 第 89 轮）
 *
 * # 为什么单列一份"渲染视图"，而不是直接复用 `model/types.ts` 的 `Project`
 *
 * 第 89 轮以前，时间线只有一种数据来源：`demoProject.ts` 的**演示数据**（完整的
 * `Project`）。把外壳的 `derive_snapshot` 接进来之后出现了第二种来源，而它**故意**
 * 只带渲染需要的东西：工程元数据 + 轨道（含段落归属）+ 派生区间。
 * 素材引用、属性表、锚点、锁与墓碑都**没有**（见 `DerivedSnapshot` 的文档）。
 *
 * 如果让它填进完整的 `Project`，就得给这些字段编造占位值 —— 那会造出第二份真相：
 * 哪天有人从渲染视图里读 `anchor` 去做拖动意图，用的就是编造值，而**没有任何地方
 * 会报错**。因此渲染层只声明它真正读取的字段：
 *
 * | 类型 | 谁读它 |
 * |---|---|
 * | [`RenderProject`] | `layout.ts` / `Timeline.tsx` / 段落徽章 |
 * | `model/types.ts` 的 `Project` | 编辑意图（`intent.ts`：锚点、属性…）——**只在演示态用** |
 *
 * `Project` 在结构上**满足** `RenderProject`（它字段更多），因此演示数据不需要转换；
 * 而外壳快照构造出来的视图**没有**那些字段，"界面偷偷改了模型"在类型上就写不出来。
 *
 * 追踪条目：WS5、G-86 的 ③、ADR-0003（派生位置一律来自内核）。
 */

import type { Rational, TrackKind } from './types';

/** 派生区间（只读）：位置由内核派生引擎给出，前端只渲染。 */
export interface RenderDerivedSpan {
  /** 起点（微秒，有理数）。 */
  readonly start: Rational;
  /** 时长（微秒，有理数）。 */
  readonly duration: Rational;
  /** 派生引擎版本（诊断"两端为什么位置不同"时要看它）。 */
  readonly revision: number;
}

/**
 * 渲染用的片段视图。
 *
 * 三个可选字段各自对应一种**"没有数据"**的真实情形，而不是"忘了填"：
 * - `derived` 缺失 ⇒ 内核没回填派生位置（序列型轨道上就**不该**渲染它，见 layout 的兜底）；
 * - `duration` 缺失 ⇒ 连兜底的时长都没有（时间型轨道用得上它）；
 * - `deletedBy` 缺失 ⇒ 这份视图天生只含活片段（外壳的 `derive_track` 只吐活片段）。
 */
export interface RenderClip {
  readonly clipId: string;
  readonly trackId: string;
  readonly duration?: Rational;
  readonly derived?: RenderDerivedSpan;
  /** 非空 = 已删除。外壳快照不带这个字段 ⇒ 视为活片段。 */
  readonly deletedBy?: string;
}

/** 渲染用的轨道视图。`ownerHint` 缺失 = 没有段落归属（不画徽章，不猜）。 */
export interface RenderTrack {
  readonly trackId: string;
  readonly kind: TrackKind;
  readonly index: number;
  readonly locked: boolean;
  /** 段落归属：**模型里那个人**（外壳原样透出），不是界面按角色推出来的。 */
  readonly ownerHint?: string;
}

/** 渲染用的工程视图（见文件头：它**不是**模型，只是"画这一屏需要的东西"）。 */
export interface RenderProject {
  readonly projectId: string;
  readonly name: string;
  readonly modelVersion: string;
  readonly frameRate: Rational;
  readonly resolutionWidth: number;
  readonly resolutionHeight: number;
  readonly colorSpace: string;
  readonly tracks: readonly RenderTrack[];
  readonly clips: readonly RenderClip[];
}
