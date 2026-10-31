/**
 * "在外壳里 / 不在外壳里"以及"交付之后界面上写了什么"的渲染判据（G-79 的入口）。
 *
 * 最要紧的两条：
 * 1. **不在外壳里 ⇒ 不给按钮**（摆一个按了必然失败的按钮比什么都不摆更糟）；
 * 2. **交付成功之后显示的那句"挡得住谁"必须来自外壳** —— 判据用一句**别处不会出现**的
 *    保护措辞注入，因此"界面自己编一句"这种写法会当场红。
 */

import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { AnchorDeliveryPanel, AnchorDeliveryResult, AnchorDeliverySection } from './AnchorDeliverySection';
import type { DeliverAnchorsOutcome, DeliveredAnchorCopy } from './anchorDelivery';
import type { BridgeOpening } from './tauriHost';
import type { ShellBridge } from '../effects/effectIntents';

function fakeBridge(): ShellBridge {
  return {
    list: async () => '{"count":0,"intents":[]}',
    annotate: async () => '"op"',
    remove: async () => '"op"',
    deliverAnchors: async () => '{}',
    applyOp: async () => {},
  };
}

/** 一份交付件；`protection` 刻意写成一句**只有外壳会说**的话。 */
function copy(overrides: Partial<DeliveredAnchorCopy> = {}): DeliveredAnchorCopy {
  return {
    path: 'E:\\交付\\draftlink-anchors-0123456789abcdef.ndjson',
    fileName: 'draftlink-anchors-0123456789abcdef.ndjson',
    bytes: 512,
    sha256: 'a'.repeat(64),
    anchorCount: 2,
    anchoredRecordId: 2,
    latestAnchorHash: 'b'.repeat(64),
    placement: 'another_volume',
    protection: '判据注入的措辞：能改这台机器的人不必然能改到它。',
    localAnchorPath: 'D:\\片子\\film.dlproj.freeze.anchors.ndjson',
    note: 'DraftLink 外部锚交付（判据注入）',
    ...overrides,
  };
}

describe('AnchorDeliverySection', () => {
  it('在外壳里 ⇒ 有输入框与按钮，并且**先说清**为什么必须放在本机之外', () => {
    const opening: BridgeOpening = { ok: true, why: '外壳在', bridge: fakeBridge() };
    const html = renderToStaticMarkup(<AnchorDeliverySection opening={opening} />);
    expect(html).toContain('外部锚交付');
    expect(html).toContain('另存一份到别处');
    expect(html).toContain('存到本机之外');
    expect(html).toContain('存在工程旁边会被外壳');
    // 还没填目录 ⇒ 按钮是禁用的，并且说明"没有默认值"（不是摆一个能点但必然失败的按钮）。
    expect(html).toContain('disabled');
    expect(html).toContain('没有默认值');
  });

  it('不在外壳里 ⇒ 显示"为什么没有按钮"，且**不摆**输入框与按钮', () => {
    const opening: BridgeOpening = { ok: false, reason: '拿不到外壳 IPC 通道（测试注入）' };
    const html = renderToStaticMarkup(<AnchorDeliverySection opening={opening} />);
    expect(html).toContain('拿不到外壳 IPC 通道（测试注入）');
    expect(html).toContain('role="alert"');
    expect(html).not.toContain('另存一份到别处');
    expect(html).not.toContain('anchor-delivery-dest');
  });

  it('不注入时走**真实探测**：Node 里没有 window ⇒ 显示的是那句"需要桌面外壳"', () => {
    const html = renderToStaticMarkup(<AnchorDeliverySection />);
    expect(html).toContain('__TAURI_INTERNALS__');
    expect(html).toContain('DraftLink 桌面外壳');
    expect(html).not.toContain('另存一份到别处');
  });
});

describe('AnchorDeliveryPanel（判据注入结论）', () => {
  it('交付成功 ⇒ 路径 / 字节数 / sha256 / 条数与"锚住第几条"都在，且保护那句**原样**来自外壳', () => {
    const outcome: DeliverAnchorsOutcome = { ok: true, copy: copy() };
    const html = renderToStaticMarkup(<AnchorDeliveryPanel bridge={fakeBridge()} initial={outcome} />);
    expect(html).toContain('E:\\交付\\draftlink-anchors-0123456789abcdef.ndjson');
    expect(html).toContain('512 字节');
    expect(html).toContain('a'.repeat(64));
    expect(html).toContain('共 2 条锚');
    expect(html).toContain('第 2 条');
    // 这一条是本次判据的重点：界面**不许**自己组织那句保护措辞。
    expect(html).toContain('判据注入的措辞：能改这台机器的人不必然能改到它。');
    // 本机那一份还在（"副本不跟着走"这件事要说出来）。
    expect(html).toContain('film.dlproj.freeze.anchors.ndjson');
    expect(html).not.toContain('role="alert"');
  });

  it('交付失败 ⇒ 只显示外壳给的理由（`role="alert"`），且**不显示**任何"已另存"的结论', () => {
    const outcome: DeliverAnchorsOutcome = {
      ok: false,
      reason: '交付件不许落在本机锚日志旁边：……请换一个目录',
    };
    const html = renderToStaticMarkup(<AnchorDeliveryPanel bridge={fakeBridge()} initial={outcome} />);
    expect(html).toContain('role="alert"');
    expect(html).toContain('不许落在本机锚日志旁边');
    expect(html).not.toContain('已另存一份');
    expect(html).not.toContain('身份 sha256');
  });
});

describe('AnchorDeliveryResult', () => {
  it('同一卷上的另一个目录：那句措辞里"防不住"必须被显示出来（不许被界面美化）', () => {
    const html = renderToStaticMarkup(
      <AnchorDeliveryResult
        copy={copy({
          placement: 'another_directory',
          protection: '同一个卷上的另一个目录：防得住误删，**防不住能改这台机器的人**。',
        })}
      />,
    );
    expect(html).toContain('防不住能改这台机器的人');
  });
});
