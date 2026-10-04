/**
 * 交付结果**解析**与**提交**的判据（G-79 的外壳入口）。
 *
 * 这一层判的是"外壳说的话有没有被原样带住"：
 * - `protection`（"这份副本挡得住谁"）缺了/空了 ⇒ **报错**，绝不自己编一句；
 * - `placement = alongside_local` ⇒ **报错**（外壳本不该产生它，收到就说明有缺陷）；
 * - 外壳给的拒绝理由 ⇒ **原样**回到界面（它已经点名了该换到哪儿）。
 */

import { describe, expect, it } from 'vitest';
import { createShellBridge } from '../effects/effectIntents';
import type { ShellBridge } from '../effects/effectIntents';
import { deliverAnchorsElsewhere, isElsewhere, parseDeliveredAnchorCopy } from './anchorDelivery';

/** 一份**合法**的外壳响应（与本轮 ipc.rs 的字段逐字对应）。 */
function deliveredJson(overrides: Record<string, unknown> = {}): string {
  return JSON.stringify({
    path: 'E:\\交付\\draftlink-anchors-0123456789abcdef.ndjson',
    file_name: 'draftlink-anchors-0123456789abcdef.ndjson',
    bytes: 512,
    sha256: 'a'.repeat(64),
    anchor_count: 2,
    anchored_record_id: 2,
    latest_anchor_hash: 'b'.repeat(64),
    placement: 'another_volume',
    protection: '另一块盘/移动介质上的副本：能改这台机器的人不必然能改到它。',
    local_anchor_path: 'D:\\片子\\film.dlproj.freeze.anchors.ndjson',
    note: 'DraftLink 外部锚交付\n文件：E:\\…\n',
    ...overrides,
  });
}

describe('parseDeliveredAnchorCopy', () => {
  it('把外壳的字段逐条读成展示模型（键名是 snake_case，模型是 camelCase）', () => {
    const copy = parseDeliveredAnchorCopy(deliveredJson());
    expect(copy.fileName).toBe('draftlink-anchors-0123456789abcdef.ndjson');
    expect(copy.bytes).toBe(512);
    expect(copy.anchorCount).toBe(2);
    expect(copy.anchoredRecordId).toBe(2);
    expect(copy.placement).toBe('another_volume');
    expect(copy.localAnchorPath).toContain('film.dlproj.freeze.anchors.ndjson');
  });

  it('少一个字段就报错（不许猜默认值凑合用）', () => {
    const payload = JSON.parse(deliveredJson()) as Record<string, unknown>;
    delete payload.sha256;
    expect(() => parseDeliveredAnchorCopy(JSON.stringify(payload))).toThrow(/sha256/);
  });

  it('空的保护措辞必须报错：那句话是"这份副本挡得住谁"的唯一来源', () => {
    expect(() => parseDeliveredAnchorCopy(deliveredJson({ protection: '   ' }))).toThrow(
      /挡得住谁/,
    );
  });

  it('空交付件（bytes <= 0 或 0 条锚）必须报错 —— 它看起来像保护，实际什么都没锚', () => {
    expect(() => parseDeliveredAnchorCopy(deliveredJson({ bytes: 0 }))).toThrow(/空的交付件/);
    expect(() => parseDeliveredAnchorCopy(deliveredJson({ anchor_count: 0 }))).toThrow(/空锚/);
  });

  it('落点不认识就报错（界面不许猜它算不算"别处"）', () => {
    expect(() => parseDeliveredAnchorCopy(deliveredJson({ placement: 'somewhere' }))).toThrow(
      /未知值/,
    );
  });

  it('alongside_local 是**缺陷**，不是一种正常结果：界面收到它必须报错', () => {
    expect(() => parseDeliveredAnchorCopy(deliveredJson({ placement: 'alongside_local' }))).toThrow(
      /等于没有副本/,
    );
  });

  it('不是合法 JSON / 不是对象也要报错（而不是渲染出一片空白）', () => {
    expect(() => parseDeliveredAnchorCopy('{')).toThrow(/合法 JSON/);
    expect(() => parseDeliveredAnchorCopy('[]')).toThrow(/必须是一个对象/);
  });

  it('isElsewhere：前两态是"别处"，第三态不是', () => {
    expect(isElsewhere('another_volume')).toBe(true);
    expect(isElsewhere('another_directory')).toBe(true);
    expect(isElsewhere('alongside_local')).toBe(false);
  });
});

describe('deliverAnchorsElsewhere', () => {
  function bridgeFrom(response: string | Error): { readonly bridge: ShellBridge; readonly sent: unknown[] } {
    const sent: unknown[] = [];
    const bridge = createShellBridge(async (command, args) => {
      sent.push({ command, args });
      if (response instanceof Error) {
        throw new Error(response.message);
      }
      return response;
    });
    return { bridge, sent };
  }

  it('把目标目录发出去：命令名与键都来自契约表（只有 destDir）', async () => {
    const { bridge, sent } = bridgeFrom(deliveredJson());
    const outcome = await deliverAnchorsElsewhere(bridge, 'E:\\交付');
    expect(outcome.ok).toBe(true);
    expect(sent).toEqual([
      { command: 'deliver_anchor_copy', args: { destDir: 'E:\\交付' } },
    ]);
  });

  it('空目标目录（空串与全是空格）**根本不发出去**，并且说出该怎么做', async () => {
    for (const empty of ['', '   ']) {
      const { bridge, sent } = bridgeFrom(deliveredJson());
      const outcome = await deliverAnchorsElsewhere(bridge, empty);
      expect(outcome.ok).toBe(false);
      if (!outcome.ok) {
        expect(outcome.reason).toMatch(/还没有选目标目录/);
        expect(outcome.reason).toMatch(/工程旁边/);
      }
      expect(sent).toEqual([]);
    }
  });

  it('外壳拒绝 ⇒ 那句中文**原样**回到界面（界面不重写外壳的话术）', async () => {
    const raw =
      '交付件不许落在本机锚日志旁边：本机锚日志是 D:\\片子\\film.dlproj.freeze.anchors.ndjson…' +
      '请换一个目录、或（更强）另一块盘 / U 盘 / 共享盘';
    const { bridge } = bridgeFrom(new Error(raw));
    const outcome = await deliverAnchorsElsewhere(bridge, 'D:\\片子');
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.reason).toBe(raw);
    }
  });

  it('外壳返回的 JSON 不合法 ⇒ 失败原因说得清（不是静默的成功）', async () => {
    const { bridge } = bridgeFrom('{"bytes":1}');
    const outcome = await deliverAnchorsElsewhere(bridge, 'E:\\交付');
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.reason).toMatch(/anchor_count/);
    }
  });
});
