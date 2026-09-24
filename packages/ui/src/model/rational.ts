/**
 * DraftLink · 有理数微秒运算（时间唯一的算入口）
 *
 * 契约来源：proto/draftlink/timeline.proto `Rational` ——
 *   「时间量一律用有理数微秒表示，禁止浮点：投影时间码必须零漂移。
 *     帧率 30000/1001 这类非整数帧率必须精确表达。」
 * 追踪条目：WS5（前端包）、§4/§8-11（代理与投影统一时基）、§1.2（约束修复器：零时长→1 帧）。
 *
 * 纪律（硬性）：
 *   1. 所有比较/加减/乘除**只走本模块**，绝不在调用点写 `Number(a.num) / Number(a.den)`；
 *   2. 中间量一律 bigint：通分后分子极易超过 2^53，用 number 做中间值会静默丢精度；
 *   3. 分母恒 > 0（proto 约束），因此不变量是「负号只出现在分子」；
 *   4. 本模块不引入任何外部依赖，可被内核/传输层复用（同一份算法三端共享是目标，见 README）。
 *
 * # ⚠️ 帧率的单位是「帧/秒」，不是「秒/帧」（§4 契约，与内核一致）
 *
 * 这条曾经在本包里被写反过（`fromFrames` / `toFrames` 把入参当秒/帧用），
 * 后果是 **29.97fps 下帧数换算整体差 1e6 倍**，而单元测试因为使用了同一种
 * 错误的夹具而全部通过 —— 典型的「两边一起错，测试看不出来」。
 * 现以内核 `crates/model/src/time.rs` 的
 * `frames_per_second = new`（裸比值、不做 1e6 折算）与
 * `frame_duration(rate) = 1e6 ÷ rate` 为准，本包与之对齐：
 *
 * | 角色 | 单位 | 29.97fps 下的值 |
 * |---|---|---|
 * | 帧率 `framesPerSecond` | 帧/秒 | `30000/1001` |
 * | 一帧时长 `frameDurationUsecs` | 微秒 | `1001000/30000 = 1001/30` |
 *
 * 换算：`micros = frames × 1e6 ÷ fps`，`frames = micros × fps ÷ 1e6`。
 */

import type { Rational } from './types';

/** 有理数运算错误：分母非正、除以零等。刻意抛错而不是返回 NaN —— 静默错误在时间线上不可接受。 */
export class RationalError extends Error {
  public constructor(message: string) {
    super(message);
    this.name = 'RationalError';
  }
}

/** 有理数的整数输入形式：允许调用点用 number 字面量，构造时立即转 bigint。 */
export type RationalInput = Rational | { readonly num: number | bigint; readonly den: number | bigint };

/** bigint 安全上界：2^53 - 1。超过它转 number 就是丢精度，必须由调用点显式决定（toMicrosF64）。 */
const MAX_SAFE_BIGINT = 9007199254740991n;

function checkDen(den: bigint): void {
  if (den === 0n) {
    throw new RationalError('有理数分母不能为 0');
  }
}

function gcd(a: bigint, b: bigint): bigint {
  let x = a < 0n ? -a : a;
  let y = b < 0n ? -b : b;
  while (y !== 0n) {
    const t = x % y;
    x = y;
    y = t;
  }
  return x;
}

function toBigInt(value: number | bigint, what: string): bigint {
  if (typeof value === 'bigint') {
    return value;
  }
  if (!Number.isInteger(value)) {
    // 用非整数构造有理数 = 调用点已经在用浮点思考，直接拒绝。
    throw new RationalError(`${what} 必须是整数（禁止浮点进入时间量），实际为 ${value}`);
  }
  if (!Number.isSafeInteger(value)) {
    throw new RationalError(`${what} 超出 Number 安全整数范围，请改用 bigint，实际为 ${value}`);
  }
  return BigInt(value);
}

/**
 * 构造：约分 + 规范化符号（**分母恒正**）。
 *
 * # 负分母是「规范化」而不是「报错」（这里改过一次）
 *
 * proto 约束是 `den > 0`，但那是**产出**的约束 —— 它说的是「本模块吐出去的
 * 有理数分母必须为正」，不是「调用方不许传负数进来」。负数分母是
 * `-6/-4`、`6/-4` 这类**同一个数的另一种写法**（数学上完全合法），
 * 直接拒绝会让调用点被迫自己判符号，反而更容易漏。
 *
 * 因此：`den < 0` → 分子分母同时取反（负号只留在分子）；`den == 0` → 报错
 * （零分母没有可规范化的表示）。这与 `parseRational('-7/2')` 直接产出
 * `-7/2` 也是自洽的：解析与构造走同一条规范化路径。
 */
export function makeRational(num: number | bigint, den: number | bigint): Rational {
  let n = toBigInt(num, 'num');
  let d = toBigInt(den, 'den');
  checkDen(d);
  if (d < 0n) {
    // 负号统一翻到分子：这是「分母恒正」不变量的唯一实现点。
    n = -n;
    d = -d;
  }
  const g = gcd(n, d);
  if (g === 0n) {
    // num = 0：gcd(0, den) = den，直接走 0/1 的标准形。
    return { num: 0n, den: 1n };
  }
  const reduced = { num: n / g, den: d / g };
  return { num: reduced.num, den: reduced.den };
}

/** 再约分/规范化（对已有 Rational 的安全入口）。 */
export function normalize(value: RationalInput): Rational {
  return makeRational(value.num, value.den);
}

/** 零。 */
export const ZERO: Rational = { num: 0n, den: 1n };

/** 从微秒整数构造（时间型轨道的最小单位就是微秒）。 */
export function fromMicros(micros: number | bigint): Rational {
  return makeRational(micros, 1);
}

/**
 * 一帧的时长（**微秒**，精确有理数）。`frameDurationUsecs(fps) = 1e6 / fps`。
 *
 * 与内核 `Rational::frame_duration` 同一契约（29.97fps → `1001/30` 微秒）。
 * 帧率 ≤ 0 时抛错，而不是返回 0 或负数 —— 零帧率没有「一帧多长」这个答案。
 */
export function frameDurationUsecs(framesPerSecond: RationalInput): Rational {
  const fps = normalize(framesPerSecond);
  if (fps.num <= 0n) {
    throw new RationalError(`帧率必须 > 0（单位：帧/秒），实际为 ${fps.num}/${fps.den}`);
  }
  // 分子是标量 1e6（`makeRational`），不是 `fromMicros(1_000_000)` 那种"时间量"。
  // 两者都写成 `makeRational(v, 1)`，所以这里靠**注释**而不是类型来区分量纲 ——
  // 同类型的数字混用是这条契约唯一的弱点，凡是改这行的人请先确认单位。
  return div(makeRational(1_000_000, 1), fps);
}

/**
 * 从整帧数换算成**微秒**（`micros = frames × 1e6 ÷ fps`）。精确有理数。
 *
 * ⚠️ 第 2 个参数的单位是**帧/秒**（与内核一致），不是秒/帧 —— 见文件头契约表。
 *
 * ⚠️ 分子里的 `1_000_000` 是**标量**（`makeRational`），单位由整条式子给出：
 * `micros = frames × 1e6 ÷ fps`。不要在中途乘任何"微秒量"（例如 `fromMicros(1e6)`），
 * 那会再叠一层量纲。
 */
export function fromFrames(frames: number | bigint, framesPerSecond: RationalInput): Rational {
  return div(mul(makeRational(frames, 1), makeRational(1_000_000, 1)), framesPerSecond);
}

/** 从秒构造（仅供测试与演示数据使用；业务路径应走 fromMicros / fromFrames）。 */
export function fromSeconds(seconds: number | bigint): Rational {
  // 1 秒 = 1_000_000 微秒：对整数秒直接放大；对小数秒用「乘以 1e6 后取整」的显式检查，
  // 拒绝无法用微秒精确表达的小数秒（例如 0.0000001 秒），而不是悄悄四舍五入。
  if (typeof seconds === 'bigint') {
    return makeRational(seconds * 1000000n, 1);
  }
  const micros = seconds * 1000000;
  if (!Number.isInteger(micros)) {
    throw new RationalError(`秒值 ${seconds} 无法用整数微秒精确表达（微秒是时间量的最小单位）`);
  }
  if (!Number.isSafeInteger(micros)) {
    throw new RationalError(`秒值 ${seconds} 超出 Number 安全整数范围，请用 bigint`);
  }
  return makeRational(micros, 1);
}

export function add(a: RationalInput, b: RationalInput): Rational {
  const left = normalize(a);
  const right = normalize(b);
  return makeRational(left.num * right.den + right.num * left.den, left.den * right.den);
}

export function sub(a: RationalInput, b: RationalInput): Rational {
  const left = normalize(a);
  const right = normalize(b);
  return makeRational(left.num * right.den - right.num * left.den, left.den * right.den);
}

export function mul(a: RationalInput, b: RationalInput): Rational {
  const left = normalize(a);
  const right = normalize(b);
  return makeRational(left.num * right.num, left.den * right.den);
}

/** 除法。除数为 0 时抛 RationalError（时间线上除以零必须响亮失败）。 */
export function div(a: RationalInput, b: RationalInput): Rational {
  const left = normalize(a);
  const right = normalize(b);
  if (right.num === 0n) {
    throw new RationalError('有理数除以零');
  }
  // 分母恒正的不变量：把右侧符号翻转到左侧。
  const sign = right.num < 0n ? -1n : 1n;
  return makeRational(left.num * right.den * sign, left.den * (right.num * sign));
}

/**
 * 精确比较：a < b → -1；a === b → 0；a > b → 1。
 * 交叉相乘比较，全程整数，**不做任何浮点近似**。
 */
export function cmp(a: RationalInput, b: RationalInput): number {
  const left = normalize(a);
  const right = normalize(b);
  const lhs = left.num * right.den;
  const rhs = right.num * left.den;
  if (lhs < rhs) {
    return -1;
  }
  if (lhs > rhs) {
    return 1;
  }
  return 0;
}

export function lt(a: RationalInput, b: RationalInput): boolean {
  return cmp(a, b) < 0;
}

export function lte(a: RationalInput, b: RationalInput): boolean {
  return cmp(a, b) <= 0;
}

export function gt(a: RationalInput, b: RationalInput): boolean {
  return cmp(a, b) > 0;
}

export function gte(a: RationalInput, b: RationalInput): boolean {
  return cmp(a, b) >= 0;
}

export function eq(a: RationalInput, b: RationalInput): boolean {
  return cmp(a, b) === 0;
}

export function min(a: RationalInput, b: RationalInput): Rational {
  return cmp(a, b) <= 0 ? normalize(a) : normalize(b);
}

export function max(a: RationalInput, b: RationalInput): Rational {
  return cmp(a, b) >= 0 ? normalize(a) : normalize(b);
}

export function isZero(a: RationalInput): boolean {
  return normalize(a).num === 0n;
}

export function isNegative(a: RationalInput): boolean {
  return normalize(a).num < 0n;
}

export function neg(a: RationalInput): Rational {
  const value = normalize(a);
  return { num: -value.num, den: value.den };
}

/** 绝对值。 */
export function abs(a: RationalInput): Rational {
  const value = normalize(a);
  return { num: value.num < 0n ? -value.num : value.num, den: value.den };
}

/** 向下取整（返回整数有理数）。负数朝负无穷方向取整，与 Math.floor 语义一致。 */
export function floor(a: RationalInput): Rational {
  const value = normalize(a);
  const d = value.den;
  const quotient = value.num / d;
  const remainder = value.num % d;
  if (remainder !== 0n && value.num < 0n) {
    return makeRational(quotient - 1n, 1);
  }
  return makeRational(quotient, 1);
}

/** 向零截断取整（时间线上「取当前帧」用这个，避免负时间被推后一帧）。 */
export function trunc(a: RationalInput): Rational {
  const value = normalize(a);
  return makeRational(value.num / value.den, 1);
}

/** 分数部分的分子/分母（0 ≤ 结果 < 1）。 */
export function fract(a: RationalInput): Rational {
  return sub(a, trunc(a));
}

/**
 * 换算成帧号（向零截断，返回 number —— 这是**渲染**用的近似值，不是时间量）。
 *
 * 只有「毫秒级像素布局」这种明确允许离散化的场景才可以用它；
 * 任何回到模型/op 的路径都必须继续用 Rational（见 toMicrosWhole 保持整数的说明）。
 *
 * ⚠️ 第 2 个参数的单位是**帧/秒**（`frames = micros × fps ÷ 1e6`），与内核一致。
 * 29.97fps 下 1 秒（1e6 微秒）必须得到 29.97 → 截断 29 帧，而不是 30000 帧。
 */
export function toFrames(a: RationalInput, framesPerSecond: RationalInput): number {
  const fps = normalize(framesPerSecond);
  if (fps.num === 0n) {
    throw new RationalError('帧率不能为 0');
  }
  const value = normalize(a);
  // frames = micros × fps ÷ 1e6 → 分子 = micros.num × fps.num，
  // 分母 = micros.den × fps.den × 1e6。整数除法即向零截断。
  const numerator = value.num * fps.num;
  const denominator = value.den * fps.den * 1_000_000n;
  if (denominator === 0n) {
    throw new RationalError('帧率换算分母为 0');
  }
  // 分母可能为负（帧率为负是非法输入），统一翻到分子上再做整数截断。
  const sign = denominator < 0n ? -1n : 1n;
  const quotient = (numerator * sign) / (denominator * sign);
  return bigIntToNumber(quotient, 'toFrames');
}

/** 换算成秒的**精确**有理数（不返回浮点，调用方需要浮点时自己显式 toFloat）。 */
export function toSecondsExact(a: RationalInput): Rational {
  return div(a, fromMicros(1000000));
}

/**
 * 换算成「微秒整数」：时间量的真实存储单位就是微秒，
 * 因此这里只做**截断**（向零），不做四舍五入 —— 与内核保持同一套离散化规则。
 */
export function toMicrosWhole(a: RationalInput): number {
  const value = normalize(a);
  const quotient = value.num / value.den;
  return bigIntToNumber(quotient, 'toMicrosWhole');
}

/**
 * 显式转浮点。**只允许渲染层调用**（例如 CSS 宽度、像素换算），
 * 函数名刻意带 F64 以便 code review 时一眼看出「这里是近似值出口」。
 */
export function toMicrosF64(a: RationalInput): number {
  const value = normalize(a);
  // 先精确算整数商与余数，再在最后一步合成浮点 —— 比 `Number(num)/Number(den)` 精确：
  // 后者会把超过 2^53 的分子先砍掉精度，而本函数把大数留在 bigint 域里。
  const quotient = value.num / value.den;
  const remainder = value.num % value.den;
  return Number(quotient) + Number(remainder) / Number(value.den);
}

/** 秒的浮点表示，同样只允许渲染层使用。 */
export function toSecondsF64(a: RationalInput): number {
  return toMicrosF64(a) / 1_000_000;
}

/** 解析 "num/den" 文本（诊断/日志用；解析失败抛错而不是返回 0）。 */
export function parseRational(text: string): Rational {
  const trimmed = text.trim();
  const slash = trimmed.indexOf('/');
  if (slash < 0) {
    throw new RationalError(`无法解析有理数 "${text}"：缺少 "/"`);
  }
  const numText = trimmed.slice(0, slash);
  const denText = trimmed.slice(slash + 1);
  if (!/^-?\d+$/.test(numText) || !/^\d+$/.test(denText)) {
    throw new RationalError(`无法解析有理数 "${text}"：分子/分母必须是整数`);
  }
  return makeRational(BigInt(numText), BigInt(denText));
}

/**
 * 展示用文本。
 * - den === 1 → 直接输出微秒整数；
 * - 否则输出 "num/den us"，保留精确形式（**不做小数近似**，避免把漂移显示成真值）。
 * 刻意用 ASCII 的 "us" 而不是 "µs"：控制台/日志编码千奇百怪，诊断文本不能变成乱码。
 */
export function formatRational(a: RationalInput): string {
  const value = normalize(a);
  return value.den === 1n ? `${value.num}us` : `${value.num}/${value.den}us`;
}

/** "num/den" 机器可读文本，用于诊断面板与 before_json/after_json。 */
export function serializeRational(a: RationalInput): string {
  const value = normalize(a);
  return `${value.num}/${value.den}`;
}

/** 大整数 → number 的唯一出口（越界即抛错，绝不静默丢精度）。 */
function bigIntToNumber(value: bigint, what: string): number {
  if (value > MAX_SAFE_BIGINT || value < -MAX_SAFE_BIGINT) {
    throw new RationalError(`${what} 的结果超出 Number 安全整数范围（${value}），请保持在 Rational 域内运算`);
  }
  return Number(value);
}
