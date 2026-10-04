/**
 * **把外部锚另存一份到别处**：交付结果的展示模型与提交逻辑（G-79 的外壳入口）。
 *
 * # 这一层为什么存在（而不是写在组件里）
 *
 * 交付这件事有**两个必须被判定**的地方，而它们都不是渲染：
 *
 * 1. **外壳说的那句话必须原样到达界面**：`protection` 是"这份副本防得住谁、防不住谁"
 *    （`crates/jianying/src/delivery.rs` 的 `Placement::protection`，全仓**唯一一处**措辞）。
 *    界面自己再组织一句的后果是"文档说防不住本机改写者、界面说已保护" ——
 *    而用户只会相信界面。因此这里把它当作**必填字段**严格解析，缺了就直接报错。
 * 2. **"另存到别处"的形状必须看得出来**：`placement` 是 `another_volume` /
 *    `another_directory` / `alongside_local` 三态之一。第三种是**外壳拒绝**的那种
 *    （同目录的副本等于没有副本）⇒ 界面**收到它就报错**，绝不把它渲染成一份"保护"。
 *
 * # 与效果意图那一层的关系
 *
 * 同样的分层：本文件不 `import` 任何 Tauri 东西，真实调用由宿主注入的
 * [`ShellBridge`](../effects/effectIntents.ts) 提供 —— 于是这一层可以在 `node`
 * 测试环境里被完整覆盖。
 */

import type { ShellBridge } from '../effects/effectIntents';

/** 交付件相对本机那一份锚**落在哪儿**（与外壳的 `Placement::key()` 逐字对应）。 */
export type AnchorPlacement = 'another_volume' | 'another_directory' | 'alongside_local';

/** 三种落点里，**只有前两种**才是"另存到别处"。 */
export const ELSEWHERE_PLACEMENTS: readonly AnchorPlacement[] = ['another_volume', 'another_directory'];

/** 一次交付的结果（外壳 `deliver_anchor_copy` 的响应）。 */
export interface DeliveredAnchorCopy {
  /** 交付件落在哪儿（对方该拿到的那一份）。 */
  readonly path: string;
  readonly fileName: string;
  readonly bytes: number;
  /** 交付件的 sha256 —— 念给对方 / 写进交付记录的就是它。 */
  readonly sha256: string;
  readonly anchorCount: number;
  /** 最新一条锚锚住冻结点日志的第几条。 */
  readonly anchoredRecordId: number;
  readonly latestAnchorHash: string;
  readonly placement: AnchorPlacement;
  /** **这份副本防得住谁、防不住谁**（外壳的那句话，界面必须原样显示）。 */
  readonly protection: string;
  /** 本机锚日志在哪（副本不跟着走：原件留在工程旁边）。 */
  readonly localAnchorPath: string;
  /** 可以整段粘进交付记录的说明。 */
  readonly note: string;
}

/** 提交一次交付的结果：成功给交付件，失败给**可照做的理由**（绝不静默）。 */
export type DeliverAnchorsOutcome =
  | { readonly ok: true; readonly copy: DeliveredAnchorCopy }
  | { readonly ok: false; readonly reason: string };

/**
 * 严格解析外壳的交付结果。
 *
 * 会**报错**的情形（每一条都有真实后果）：
 * - 字段缺失 / 类型不对 ⇒ 界面会显示 `undefined` 或 NaN，比"什么都不显示"更糟；
 * - `bytes <= 0` / `anchor_count < 1` ⇒ 那是**一份空的保护**，外壳本不该产生它；
 * - `placement` 不认识，或者等于 `alongside_local` ⇒ 界面对着一个"就在本机旁边"的副本
 *   说"另存好了"，正好是这次要消灭的形态；
 * - `protection` 是空的 ⇒ 用户看不到"这份保护挡得住谁"，而那句话是**唯一**的措辞来源。
 */
export function parseDeliveredAnchorCopy(json: string): DeliveredAnchorCopy {
  let raw: unknown;
  try {
    raw = JSON.parse(json);
  } catch (error) {
    throw new Error(`交付结果不是合法 JSON：${String(error)}`);
  }
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    throw new Error('交付结果必须是一个对象');
  }
  const source = raw as Record<string, unknown>;
  const what = '交付结果';
  const bytes = requireInteger(source, 'bytes', what);
  if (bytes <= 0) {
    throw new Error(`${what} 的 \`bytes\` 必须大于 0（实际是 ${bytes}）—— 空的交付件不是交付`);
  }
  const anchorCount = requireInteger(source, 'anchor_count', what);
  if (anchorCount < 1) {
    throw new Error(
      `${what} 的 \`anchor_count\` 必须至少 1（实际是 ${anchorCount}）—— 外壳不许交付一份空锚`,
    );
  }
  const anchoredRecordId = requireInteger(source, 'anchored_record_id', what);
  if (anchoredRecordId < 1) {
    throw new Error(`${what} 的 \`anchored_record_id\` 必须至少 1（实际是 ${anchoredRecordId}）`);
  }
  const placement = requireString(source, 'placement', what);
  if (!isAnchorPlacement(placement)) {
    throw new Error(
      `${what} 的 \`placement\` 是未知值 \`${placement}\` —— 界面不许猜它算不算"别处"`,
    );
  }
  if (placement === 'alongside_local') {
    throw new Error(
      `${what} 说这份副本就在本机锚日志旁边 —— 那样的副本等于没有副本` +
        '（改写者能把它和原件一起改掉）。外壳本不该产生它，这是缺陷：请把它当成外面上报。',
    );
  }
  const protection = requireString(source, 'protection', what);
  if (protection.trim().length === 0) {
    throw new Error(`${what} 没有说「这份副本挡得住谁」—— 那是外壳的缺陷，界面不许自己编一句`);
  }
  return {
    path: requireNonEmptyString(source, 'path', what),
    fileName: requireNonEmptyString(source, 'file_name', what),
    bytes,
    sha256: requireNonEmptyString(source, 'sha256', what),
    anchorCount,
    anchoredRecordId,
    latestAnchorHash: requireNonEmptyString(source, 'latest_anchor_hash', what),
    placement,
    protection,
    localAnchorPath: requireNonEmptyString(source, 'local_anchor_path', what),
    note: requireNonEmptyString(source, 'note', what),
  };
}

/**
 * 提交一次"另存到别处"。
 *
 * 两条本地拦截（**不发出必然失败的请求**）与一条"原样带回"：
 * - 目标目录是空的 ⇒ 根本不该发出去（外壳会拒，但那是最后一次机会，不是唯一一道）；
 * - 成功 ⇒ 严格解析（上面那条）；
 * - 失败 ⇒ **原样**用外壳给的那一句（它已经点名了该换到哪儿，界面再包一层只会失真）。
 */
export async function deliverAnchorsElsewhere(
  bridge: ShellBridge,
  destDir: string,
): Promise<DeliverAnchorsOutcome> {
  const trimmed = destDir.trim();
  if (trimmed.length === 0) {
    return {
      ok: false,
      reason:
        '还没有选目标目录：这份副本要放到**本机之外**（U 盘 / 共享盘 / 另一块盘）——' +
        '放在工程旁边会被外壳直接拒绝，因为那样的副本挡不住能改这台机器的人。',
    };
  }
  try {
    const json = await bridge.deliverAnchors(trimmed);
    return { ok: true, copy: parseDeliveredAnchorCopy(json) };
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    return { ok: false, reason };
  }
}

/** 这条落点算不算"另存到了别处"（界面据此决定要不要显示那句提醒）。 */
export function isElsewhere(placement: AnchorPlacement): boolean {
  return ELSEWHERE_PLACEMENTS.includes(placement);
}

function isAnchorPlacement(value: string): value is AnchorPlacement {
  return value === 'another_volume' || value === 'another_directory' || value === 'alongside_local';
}

function requireField(source: Record<string, unknown>, key: string, what: string): unknown {
  if (!(key in source)) {
    throw new Error(`${what} 缺少字段 \`${key}\` —— 界面不许猜一个默认值凑合用`);
  }
  return source[key];
}

function requireString(source: Record<string, unknown>, key: string, what: string): string {
  const value = requireField(source, key, what);
  if (typeof value !== 'string') {
    throw new Error(`${what} 的 \`${key}\` 必须是字符串（实际是 ${typeof value}）`);
  }
  return value;
}

function requireNonEmptyString(source: Record<string, unknown>, key: string, what: string): string {
  const value = requireString(source, key, what);
  if (value.length === 0) {
    throw new Error(`${what} 的 \`${key}\` 不能是空串（空的东西显示出来等于没显示）`);
  }
  return value;
}

function requireInteger(source: Record<string, unknown>, key: string, what: string): number {
  const value = requireField(source, key, what);
  if (typeof value !== 'number' || !Number.isSafeInteger(value)) {
    throw new Error(`${what} 的 \`${key}\` 必须是安全整数（实际是 ${String(value)}）`);
  }
  return value;
}
