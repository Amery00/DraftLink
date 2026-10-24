/**
 * 时间量在**界面这一侧**的唯一换算处（G-84 起，第 87 轮抽成独立模块）。
 *
 * 为什么单独一个模块：效果意图（G-84）与批注（G-86 的 ③）都要做同一件事 ——
 * **界面上给人看的是秒，线路上是整数微秒**。两份实现必然漂移，而漂移的表现是
 * "同一个时间点在两个面板里显示得不一样"（两边都看起来对，最难查）。
 *
 * 纪律与内核侧一致：**不允许浮点时间量**。秒只是**输入/显示**用的表现形式，
 * 一切参与判定与传输的值都必须是安全整数微秒；换算不出整数就是输入侧做了浮点运算 ——
 * 那是本仓明令禁止的形态，因此这里直接抛错，而不是四舍五入过去。
 */

/** 秒 → 微秒（**只允许整数微秒**：非整数说明输入侧做了浮点运算，那是本仓禁止的）。 */
export function secondsToMicros(seconds: number): number {
  const micros = Math.round(seconds * 1_000_000);
  if (!Number.isFinite(micros) || !Number.isSafeInteger(micros) || micros < 0) {
    throw new Error(`秒数 ${seconds} 换算不出安全的整数微秒 —— 时间量必须是有理数`);
  }
  return micros;
}

/** 微秒 → 界面上给人看的时间点（`@1.250s`；不用 Intl，避免区域设置改变显示）。 */
export function formatAt(atUs: number): string {
  const safe = Number.isFinite(atUs) ? Math.max(0, Math.trunc(atUs)) : 0;
  const seconds = Math.trunc(safe / 1_000_000);
  const millis = Math.trunc(safe % 1_000_000 / 1_000);
  return `@${seconds}.${String(millis).padStart(3, '0')}s`;
}
