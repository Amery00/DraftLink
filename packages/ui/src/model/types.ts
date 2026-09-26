/**
 * DraftLink · 时间线模型类型（与 proto/draftlink/timeline.proto、op.proto 对齐）
 *
 * 【原型期手写说明 —— 手册 §1.2「生成物一致性」】
 * 本文件是**手写**的 TS 类型，不是生成物。正式方案是：proto → TS 生成物入仓，
 * 并在 CI 校验「生成物与 proto 定义一致」（proto/gen 下只放生成物，禁止手改）。
 * 阶段 0 之所以手写：
 *   1. 本机无网络、无依赖，拿不到 protoc-gen-es / ts-proto 等代码生成器；
 *   2. 纵切骨架只需要读模型 + 发 intent，不需要完整的序列化/反序列化能力（传输层由 Rust 侧负责）。
 * 因此本文件与 proto 的**字段名保持一一对应**（proto 的 snake_case），
 * 唯一目的是：当 B1 引入真正的生成物时，可以逐字段对照替换（见 README「未实现」）。
 *
 * 契约纪律（手册 §3 / §10）：字段增删改必须走 docs/contracts/ 变更单，
 * UI 侧不得先改字段再补内核。
 *
 * 追踪条目：WS5（前端包）、WS2-01（逻辑时钟）、§1.1（序列型/时间型双轨道语义）、§1.2（生成物一致性）。
 */

// ---------------------------------------------------------------------------
// 逻辑时钟：WS2-01「拒绝本地时钟」。三端只认 (lamport, actor, seq)，绝不用 wall clock。
// ---------------------------------------------------------------------------

/** 逻辑时钟。int64/uint64 字段在原型期用 number 承载（见 README「原型取舍」）。 */
export interface LogicalClock {
  readonly lamport: number;
  readonly actor: string;
  readonly seq: number;
}

/** 操作 id。决胜全序：lamport → actor（字典序）→ seq。 */
export interface OpId {
  readonly clock: LogicalClock;
}

// ---------------------------------------------------------------------------
// 时间量：有理数微秒。禁止浮点（proto 注释原文：投影时间码必须零漂移）。
// ---------------------------------------------------------------------------

/**
 * 有理数。字段语义与 proto `Rational` 完全一致：
 * - num：int64，微秒数（分母约分后的分子）；
 * - den：int64，**必须 > 0**。
 *
 * 前端实现约定（见 src/model/rational.ts）：
 * - **num 与 den 都用 bigint**。曾有一版把 `den` 存成 `number`，理由是
 *   「den 只来自帧率这类小整数」—— 这个理由是错的：`den` 是**运算产物**，
 *   `div` / `mul` 会把它变成任意乘积（例如 `1001/30` 的中间量），
 *   而 `Number(den)` 在超过 2^53 后**静默丢精度**（实测把一个值变成了 100 倍）。
 *   与之配套的不变量是「num 与 den 同类型」，脚本因此能用一条规则处理两者。
 * - **禁止** `Number(a.num) / Number(b.num)` 之后再做乘除 —— 一切运算必须回到 rational.ts 的整数算法。
 * - 需要 `number` 的地方（数组下标、像素换算、`JSON.stringify`）必须走**显式**出口
 *   （`toMicrosF64` / `toMicrosWhole` / `toFrames`），让"这里是近似值出口"在代码里看得见。
 */
export interface Rational {
  readonly num: bigint;
  readonly den: bigint;
}

/** 时基语义（proto `Timebase`）。 */
export const TIMEBASE_FRAMES = 'TIMEBASE_FRAMES';

/** 时基语义（proto `Timebase`）。 */
export const TIMEBASE_MICROS = 'TIMEBASE_MICROS';

/** 时基语义（proto `Timebase`）。原型期用字符串字面量联合，避免引入 enum 与生成物的双份定义。 */
export type Timebase = typeof TIMEBASE_FRAMES | typeof TIMEBASE_MICROS;

// ---------------------------------------------------------------------------
// 轨道语义：§1.1 序列型（顺序为真相、位置派生）/ 时间型（位置为真相）
// ---------------------------------------------------------------------------

/** 轨道类型。proto `TrackKind` 的 SEQUENCE / TIMED。 */
export const TRACK_KIND_SEQUENCE = 'TRACK_KIND_SEQUENCE';

/** 轨道类型。proto `TrackKind` 的 SEQUENCE / TIMED。 */
export const TRACK_KIND_TIMED = 'TRACK_KIND_TIMED';

/** 轨道类型（原型期字符串字面量联合）。 */
export type TrackKind = typeof TRACK_KIND_SEQUENCE | typeof TRACK_KIND_TIMED;

/** 轨道。`locked` 是「段落所有权提醒」（手册 §7），**不是互斥锁**，UI 绝不用它阻止编辑。 */
export interface Track {
  readonly trackId: string;
  readonly kind: TrackKind;
  readonly index: number;
  readonly locked: boolean;
  readonly ownerHint: string;
}

// ---------------------------------------------------------------------------
// 派生位置：只读结果，不落库、不参与 CRDT 收敛
// ---------------------------------------------------------------------------

/**
 * 派生结果。由 crates/model 的派生引擎按「顺序 + 时长」推导。
 * UI 侧**只读不算**：前端不得自行反推 start（除 layout 的幽灵态预览，见 layout.ts 说明）。
 */
export interface DerivedSpan {
  readonly start: Rational;
  readonly duration: Rational;
  /** 派生引擎版本，用于诊断「为什么两端位置不同」。 */
  readonly revision: number;
}

// ---------------------------------------------------------------------------
// 片段
// ---------------------------------------------------------------------------

/** 并发插入锚点（意图保持三件套之一）。 */
export interface Anchor {
  /** 锚向哪个片段；空串表示「轨道头部 / 轨道尾部」（配合 before 判定）。 */
  readonly clipId: string;
  /** 相对锚点的插入偏向：true = 插在锚点之前。 */
  readonly before: boolean;
  /** 锚点片段被并发删除时回溯到它的锚（保证插入不丢）。 */
  readonly fallbackAnchor: string;
}

/** 删除策略（意图保持三件套之二：删除优先 + 回收区）。 */
export const DELETE_POLICY_EAGER = 'DELETE_POLICY_EAGER';

/** 删除策略（意图保持三件套之二：删除优先 + 回收区）。 */
export const DELETE_POLICY_RECYCLE = 'DELETE_POLICY_RECYCLE';

/** 删除策略。 */
export type DeletePolicy = typeof DELETE_POLICY_EAGER | typeof DELETE_POLICY_RECYCLE;

/** 属性覆盖（属性走 LWW，决胜靠 LogicalClock 全序）。 */
export interface PropertyOverrides {
  readonly key: string;
  readonly valueJson: string;
  readonly lastWrite: LogicalClock;
}

/** 片段。 */
export interface Clip {
  readonly clipId: string;
  readonly trackId: string;
  /** 内容寻址（哈希）素材引用。 */
  readonly assetId: string;
  readonly sourceIn: Rational;
  readonly sourceOut: Rational;
  /** 派生缓存：= source_out - source_in。 */
  readonly duration: Rational;
  /** 顺序语义的真相所在（序列型轨道）。 */
  readonly anchor: Anchor;
  /** 只读派生结果；缺失 = 内核尚未回填，UI **报错而不是猜**（见 layout.ts）。 */
  readonly derived?: DerivedSpan;
  readonly properties: readonly PropertyOverrides[];
  /** 非空 = 已删除；配合回收区判定。 */
  readonly deletedBy: string;
}

/** 工程。 */
export interface Project {
  readonly projectId: string;
  readonly name: string;
  /** 与 proto/draftlink/VERSION 同源。 */
  readonly modelVersion: string;
  /** 一个工程一个帧率，代理与投影统一（§4、§8-11）。 */
  readonly frameRate: Rational;
  readonly resolutionWidth: number;
  readonly resolutionHeight: number;
  /** 如 "bt709" / "bt2020"。 */
  readonly colorSpace: string;
  readonly tracks: readonly Track[];
  readonly clips: readonly Clip[];
}

// ---------------------------------------------------------------------------
// op 协议（op.proto）：纵切骨架只发 MoveClip，其余 op 类型在此声明以便 B1 复用。
// ---------------------------------------------------------------------------

/** 移动片段 op：序列型移动 = 改锚点；时间型移动 = 改位置。两者不可混用。 */
export interface MoveClipOp {
  readonly clipId: string;
  readonly toTrackId: string;
  /** 序列型：新锚点。时间型移动时忽略。 */
  readonly toAnchor?: Anchor;
  /** 时间型：新起点。序列型移动时忽略。 */
  readonly toStart?: Rational;
  /** 音视频联动是否保持。 */
  readonly keepLinkage: boolean;
}

/** op 类型判别标签：op.proto 的 `oneof kind`。 */
export type OpKind = 'move_clip' | 'insert_clip' | 'trim_clip' | 'delete_clip' | 'set_property' | 'set_track' | 'undo';

/**
 * op 信封。原型期只实现 `move_clip` 分支；其余分支**显式标注未实现**，
 * 而不是留一个 `// TODO` 就没有下文（见 README「未实现（哪个阶段做）」）。
 */
export type Op = {
  readonly id: OpId;
  /** 幂等去重键：(actor, seq) 唯一。 */
  readonly roomId: string;
  readonly deps: readonly OpId[];
  /** 结构版本：投影与冻结点需要（WS4-01）。 */
  readonly modelVersion: string;
} & (
  | { readonly kind: 'move_clip'; readonly moveClip: MoveClipOp }
  | { readonly kind: 'insert_clip' }
  | { readonly kind: 'trim_clip' }
  | { readonly kind: 'delete_clip' }
  | { readonly kind: 'set_property' }
  | { readonly kind: 'set_track' }
  | { readonly kind: 'undo' }
);

/** 意图状态。REJECTED 必须可见化提示（§1.2 约束修复器）。 */
export type IntentState = 'INTENT_STATE_PENDING' | 'INTENT_STATE_ACKED' | 'INTENT_STATE_REJECTED';

/** 意图：本地产生、尚未被服务端确认的乐观操作。 */
export interface Intent {
  readonly op: Op;
  readonly createdAtUnixMs: number;
  readonly state: IntentState;
}

// ---------------------------------------------------------------------------
// 修复可见化（§1.2 约束修复器）：修复绝不静默。
// ---------------------------------------------------------------------------

/**
 * 修复通知。规则名与 op.proto 的 `RepairNotice.rule` 对齐：
 * `overlap_push_back` / `overlap_released` / `tombstone_position_canonicalized` /
 * `zero_duration_to_one_frame` / `trim_clamp`（+ 本包新增的纯前端规则）。
 *
 * 与 proto 的差异说明：proto3 的 string 标量没有 presence，因此 proto 侧「无值」= 空串。
 * 本包为了在 UI 侧区分「没有对比数据」与「对比数据是空」，
 * 把 before/after **可选化**：undefined 表示 proto 侧空串，非空字符串按原文携带。
 * 即 `undefined` 与 `""` 在渲染上是同一件事（RepairBanner 都不显示对比行）。
 * `Track.ownerHint`、`Anchor` 各字段则保持与 proto 同形的「required + 空串即无值」，
 * 避免 reader 在本包内出现两种缺失约定。
 */
export interface RepairNotice {
  readonly opId: OpId;
  /** 机器可读规则名，如 "overlap_push_back"。 */
  readonly rule: string;
  /** 面向用户的中文说明。 */
  readonly message: string;
  readonly beforeJson?: string;
  readonly afterJson?: string;
}

// ---------------------------------------------------------------------------
// Presence（WS2-03：光标广播 20fps 预算；不落库、不参与收敛）
// ---------------------------------------------------------------------------

/** 协作者光标。 */
export interface Cursor {
  readonly actor: string;
  readonly focusTrackKind: TrackKind;
  readonly focusTrackId: string;
  readonly playhead: Rational;
  readonly at: LogicalClock;
}

/** 是否已删除（deletedBy 非空）。 */
export function isDeleted(clip: Clip): boolean {
  return clip.deletedBy !== '';
}

/** 空锚点：proto 约定 clip_id = "" 表示轨道头部/尾部。 */
export function headAnchor(): Anchor {
  return { clipId: '', before: true, fallbackAnchor: '' };
}

/** 追加到轨道尾部的锚点：clip_id = "" 且 before = false。 */
export function tailAnchor(): Anchor {
  return { clipId: '', before: false, fallbackAnchor: '' };
}
