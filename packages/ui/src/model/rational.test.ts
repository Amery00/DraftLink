/**
 * DraftLink · 有理数运算测试（WS5）
 *
 * 覆盖重点（对照 proto `Rational` 的契约）：
 * 1. 约分与符号规范化（分母恒正）；
 * 2. 加减乘除比较**全程整数**，不出现浮点漂移；
 * 3. **非整数帧率 30000/1001（≈29.97）**下的帧 ↔ 微秒换算精确性；
 * 4. 非法输入必须响亮失败（分母 ≤ 0、除以零、浮点混入）。
 *
 * 追踪条目：WS5、§4/§8-11（时基换算）、§1.2（零时长→1 帧这类修复需要精确的 1 帧定义）。
 */

import { describe, expect, it } from 'vitest';
import {
  RationalError,
  ZERO,
  abs,
  add,
  cmp,
  div,
  eq,
  floor,
  formatRational,
  frameDurationUsecs,
  fromFrames,
  fromMicros,
  fromSeconds,
  gt,
  gte,
  isNegative,
  isZero,
  lt,
  lte,
  makeRational,
  max,
  min,
  mul,
  neg,
  normalize,
  parseRational,
  serializeRational,
  sub,
  toFrames,
  toMicrosF64,
  toMicrosWhole,
  toSecondsExact,
  toSecondsF64,
  trunc,
} from './rational';

/**
 * 29.97fps = 30000/1001 **帧/秒**。
 *
 * ⚠️ 单位是帧/秒，不是秒/帧 —— 这条夹具曾经被写成 `makeRational(1001, 30_000)`
 * 并标注为「秒每帧」，代码（`fromFrames`/`toFrames`）也跟着按秒/帧算，
 * 于是**两边一起错**、测试全绿，而真实帧率下帧数换算整体差 1e6 倍。
 * 现以内核 `crates/model/src/time.rs` 为准（帧率 = 帧/秒，裸比值）。
 */
const FPS_2997 = makeRational(30_000, 1001);

/** 25fps（整数帧率）做对照。单位同样是帧/秒。 */
const FPS_25 = makeRational(25, 1);

describe('rational · 构造与规范化', () => {
  it('约分到最简形式，分母恒正', () => {
    expect(makeRational(2_000_000, 1_000_000)).toEqual({ num: 2n, den: 1n });
    expect(makeRational(-6, -4)).toEqual({ num: 3n, den: 2n });
    expect(makeRational(0, 1_000_000)).toEqual({ num: 0n, den: 1n });
    expect(makeRational(6, -4)).toEqual({ num: -3n, den: 2n });
  });

  it('den = 0 抛错；负分母被规范化为正（负号只留分子）', () => {
    // 零分母没有可规范化的表示 —— 响亮失败。
    expect(() => makeRational(1, 0)).toThrow(RationalError);
    // 负分母是同一个数的另一种写法，规范化而不是拒绝（与 parseRational 自洽）。
    expect(makeRational(1, -3)).toEqual({ num: -1n, den: 3n });
  });

  it('拒绝浮点与越界整数进入时间量', () => {
    expect(() => makeRational(1.5, 1)).toThrow(RationalError);
    expect(() => makeRational(Number.MAX_SAFE_INTEGER + 2, 1)).toThrow(RationalError);
  });

  it('解析 "num/den" 文本；格式错误抛错而不是静默返回 0', () => {
    expect(parseRational('30000/1001')).toEqual({ num: 30_000n, den: 1001n });
    expect(parseRational('-7/2')).toEqual({ num: -7n, den: 2n });
    expect(() => parseRational('30000')).toThrow(RationalError);
    expect(() => parseRational('a/b')).toThrow(RationalError);
  });

  it('文本输出保留精确形式，不做小数近似', () => {
    expect(formatRational(makeRational(1, 1))).toBe('1us');
    expect(formatRational(makeRational(1001, 30_000))).toBe('1001/30000us');
    expect(serializeRational(makeRational(-6, 4))).toBe('-3/2');
  });
});

describe('rational · 加减乘除比较（整数语义）', () => {
  it('同分母/异分母加法都不丢精度，且自动约分', () => {
    expect(add(fromMicros(1), fromMicros(2))).toEqual({ num: 3n, den: 1n });
    expect(add(makeRational(1, 3), makeRational(1, 6))).toEqual({ num: 1n, den: 2n });
    // 1/3 + 1/3 + 1/3 必须**精确等于** 1：三个微秒的三分之一也能正好凑回 1 微秒。
    const third = makeRational(1, 3);
    const sum = add(add(third, third), third);
    expect(sum).toEqual({ num: 1n, den: 1n });
    expect(toMicrosWhole(sum)).toBe(1);
  });

  it('中间量超过 2^53 也不丢精度（bigint 分子的意义）', () => {
    const big = makeRational(3_000_000_000_000_000_000n, 7); // 3e18 / 7
    const twice = add(big, big);
    expect(twice).toEqual({ num: 6_000_000_000_000_000_000n, den: 7n });
    expect(eq(sub(twice, big), big)).toBe(true);
  });

  it('减法/取负/绝对值/0 的判定', () => {
    expect(sub(fromMicros(5), fromMicros(8))).toEqual({ num: -3n, den: 1n });
    expect(neg(fromMicros(3))).toEqual({ num: -3n, den: 1n });
    expect(abs(fromMicros(-3))).toEqual({ num: 3n, den: 1n });
    expect(isZero(ZERO)).toBe(true);
    expect(isNegative(fromMicros(-1))).toBe(true);
    expect(isNegative(ZERO)).toBe(false);
  });

  it('乘除', () => {
    expect(mul(makeRational(2, 3), makeRational(3, 4))).toEqual({ num: 1n, den: 2n });
    expect(div(makeRational(1, 2), makeRational(1, 4))).toEqual({ num: 2n, den: 1n });
    expect(() => div(fromMicros(1), ZERO)).toThrow(RationalError);
  });

  it('比较是全序且自洽（cmp/lt/lte/gt/gte/eq）', () => {
    expect(cmp(makeRational(1, 3), makeRational(1, 2))).toBe(-1);
    expect(cmp(makeRational(2, 4), makeRational(1, 2))).toBe(0);
    expect(cmp(makeRational(3, 4), makeRational(1, 2))).toBe(1);
    expect(lt(fromMicros(1), fromMicros(2))).toBe(true);
    expect(lte(fromMicros(2), fromMicros(2))).toBe(true);
    expect(gt(fromMicros(3), fromMicros(2))).toBe(true);
    expect(gte(fromMicros(2), fromMicros(2))).toBe(true);
    expect(eq(fromMicros(2), makeRational(4, 2))).toBe(true);
  });

  it('min/max 返回规范化值', () => {
    expect(min(makeRational(1, 2), makeRational(1, 3))).toEqual({ num: 1n, den: 3n });
    expect(max(makeRational(1, 2), makeRational(1, 3))).toEqual({ num: 1n, den: 2n });
    expect(max(fromMicros(2), fromMicros(2))).toEqual({ num: 2n, den: 1n });
  });

  it('floor 朝负无穷、trunc 朝零（两者在负数上必须不同）', () => {
    expect(floor(makeRational(7, 2))).toEqual({ num: 3n, den: 1n });
    expect(floor(makeRational(-7, 2))).toEqual({ num: -4n, den: 1n });
    expect(trunc(makeRational(-7, 2))).toEqual({ num: -3n, den: 1n });
    expect(trunc(makeRational(7, 2))).toEqual({ num: 3n, den: 1n });
  });
});

describe('rational · 非整数帧率 30000/1001（≈29.97fps，单位：帧/秒）的时基换算', () => {
  it('帧率的单位是「帧/秒」，与内核 frames_per_second 一致（裸比值，不做 1e6 折算）', () => {
    expect(FPS_2997).toEqual({ num: 30_000n, den: 1001n });
    // 25fps 也必须是裸比值：写成 1/25 就变成了「25 秒一帧」。
    expect(FPS_25).toEqual({ num: 25n, den: 1n });
  });

  it('一帧 = 1001/30000 秒 = 100100/3 微秒（精确，不是 33366.7 的近似）', () => {
    const oneFrameMicros = frameDurationUsecs(FPS_2997);
    // 1e6 ÷ (30000/1001) = 1001000/30 = 100100/3 ≈ 33366.67 微秒（约 1/30 秒）。
    expect(oneFrameMicros).toEqual({ num: 100_100n, den: 3n });
    expect(toMicrosF64(oneFrameMicros)).toBeCloseTo(33_366.666666666664, 9);
    // 25fps 下 1 帧 = 40000 微秒（对照，验证不是碰巧）。
    expect(frameDurationUsecs(FPS_25)).toEqual({ num: 40_000n, den: 1n });
  });

  it('帧率的量纲自检：1 秒在 29.97fps 下必须是 29.97 帧，而不是 30000 帧', () => {
    // 这条是「单位写反」的**直接探针**：若 toFrames 把参数当秒/帧，
    // 1e6 微秒会被算成 30000 帧（差 1e6 倍），而不是 29 帧。
    expect(toFrames(fromMicros(1_000_000), FPS_2997)).toBe(29);
    expect(toFrames(fromMicros(1_000_000), FPS_25)).toBe(25);
  });

  it('fromFrames 精确换算成微秒（1001 帧 @29.97fps ≈ 33.4 秒）', () => {
    // 1001 帧 × 100100/3 微秒/帧 = 100200100/3 微秒 ≈ 33400033.33 微秒。
    // 注意：**1001 帧不是 1 秒**。那是「1001/1000 秒每帧」这套旧语义下的巧合；
    // 按真正的 29.97fps（30000/1001 帧/秒），1 秒 = 29.97 帧，1001 帧 ≈ 33.4 秒。
    expect(fromFrames(1001, FPS_2997)).toEqual({ num: 100_200_100n, den: 3n });
    expect(toMicrosF64(fromFrames(1001, FPS_2997))).toBeCloseTo(33_400_033.333333332, 6);
    // 30000 帧 @29.97fps = 30000 × 100100/3 = 1001000000 微秒 ≈ 1001 秒（30000 ÷ 29.97 ≈ 1001）。
    expect(fromFrames(30_000, FPS_2997)).toEqual({ num: 1_001_000_000n, den: 1n });
    // 反向自检：1 秒 @25fps 恰好是 25 帧。
    expect(fromFrames(25, FPS_25)).toEqual({ num: 1_000_000n, den: 1n });
  });

  it('toFrames 对 29.97fps 精确取整（向零截断）', () => {
    expect(toFrames(fromMicros(0), FPS_2997)).toBe(0);
    expect(toFrames(fromFrames(1, FPS_2997), FPS_2997)).toBe(1);
    expect(toFrames(fromFrames(2, FPS_2997), FPS_2997)).toBe(2);
    // 差一点点不到 3 帧：1 帧 = 100100/3 微秒，3 帧 = 100100 微秒。
    // 100099 微秒（差 1 微秒）不足 3 帧 → 必须截断成 2，而不是四舍五入成 3。
    expect(toFrames(makeRational(100_099, 1), FPS_2997)).toBe(2);
    expect(toFrames(makeRational(100_100, 1), FPS_2997)).toBe(3);
  });

  it('帧 → 微秒后再转回帧是幂等的（丢掉的只是不足一帧的余数）', () => {
    for (const f of [0, 1, 7, 99, 1001, 30_000]) {
      expect(toFrames(fromFrames(f, FPS_2997), FPS_2997)).toBe(f);
    }
    // 反向不成立：整数微秒未必落在一帧边界上，这是离散化的必然损失，
    // 因此**模型里存的是有理数，只有渲染层才允许出现整数微秒**（见 toMicrosWhole 契约）。
    expect(toFrames(fromMicros(33), FPS_2997)).toBe(0);
  });

  it('1 帧是「零时长→1 帧」修复器（§1.2）的判定基准', () => {
    const oneFrame = frameDurationUsecs(FPS_2997);
    expect(gt(oneFrame, ZERO)).toBe(true);

    // ⚠️ 一帧 = 100100/3 微秒 ≈ 33366.67，**不是**整数，位于 33366 与 33367 之间。
    // 这里同时钉住两半：33366 微秒不足一帧、33367 微秒已超过一帧 ——
    // 这正是「零时长→1 帧修复器」所要的判定基准（下界是非零、上界是一帧）。
    expect(lt(fromMicros(33_366), oneFrame)).toBe(true);
    expect(lt(oneFrame, fromMicros(33_367))).toBe(true);
    // 逐微秒自检：这就是「向零截断成 0 帧 / 1 帧」的边界。
    expect(toFrames(fromMicros(33_366), FPS_2997)).toBe(0);
    expect(toFrames(fromMicros(33_367), FPS_2997)).toBe(1);

    // 25fps 下 1 帧就是 40000 微秒
    expect(frameDurationUsecs(FPS_25)).toEqual({ num: 40_000n, den: 1n });
    // 非正帧率没有「一帧多长」这个答案 —— 必须报错而不是给 0/负数。
    expect(() => frameDurationUsecs(ZERO)).toThrow(RationalError);
    expect(() => frameDurationUsecs(makeRational(-25, 1))).toThrow(RationalError);
  });

  it('toFrames 对非法帧率抛错', () => {
    expect(() => toFrames(fromMicros(1), ZERO)).toThrow(RationalError);
  });
});

describe('rational · 微秒/秒的离散化出口', () => {
  it('toMicrosWhole 向零截断，绝不四舍五入', () => {
    expect(toMicrosWhole(makeRational(1, 3))).toBe(0);
    expect(toMicrosWhole(makeRational(-1, 3))).toBe(0);
    expect(toMicrosWhole(makeRational(7, 2))).toBe(3);
    expect(toMicrosWhole(makeRational(-7, 2))).toBe(-3);
    expect(toMicrosWhole(fromMicros(1_000_000))).toBe(1_000_000);
  });

  it('超出安全整数范围时抛错（不允许静默丢精度）', () => {
    const huge = makeRational(10n ** 20n, 1);
    expect(() => toMicrosWhole(huge)).toThrow(RationalError);
    // 浮点出口同样不做担保：显式调用的调用点自担近似责任。
    expect(Number.isFinite(toMicrosF64(huge))).toBe(true);
  });

  it('toSecondsExact 保持有理数，toSecondsF64 是显式近似出口', () => {
    expect(toSecondsExact(fromMicros(2_500_000))).toEqual({ num: 5n, den: 2n });
    expect(toSecondsF64(fromMicros(2_500_000))).toBe(2.5);
    // 29.97fps 下 1 帧 ≈ 0.0333667 秒（约 1/30 秒，含 1000/1001 的 NTSC 修正）。
    expect(toSecondsF64(frameDurationUsecs(FPS_2997))).toBeCloseTo(0.03336666666666667, 12);
  });

  it('fromSeconds 只接受能用整数微秒精确表达的秒值', () => {
    expect(fromSeconds(2)).toEqual({ num: 2_000_000n, den: 1n });
    expect(fromSeconds(0)).toEqual({ num: 0n, den: 1n });
    expect(() => fromSeconds(0.0000001)).toThrow(RationalError);
  });

  it('normalize 对已经是规范形/非规范形的输入都得同一结果', () => {
    expect(normalize({ num: 6n, den: 4n })).toEqual({ num: 3n, den: 2n });
    expect(normalize({ num: 6, den: 4n })).toEqual({ num: 3n, den: 2n });
  });
});
