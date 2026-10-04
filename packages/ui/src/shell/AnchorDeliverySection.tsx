/**
 * **把外部锚另存一份到别处**的外壳接线（G-79 的入口）。
 *
 * 这个文件只做一件事：**决定给不给用户那个按钮**。
 * 在外壳里就给（并且面板会先说明"这一份必须放在本机之外"）；不在外壳里就把
 * "为什么没有按钮"显示出来，而不是摆一个按了必然失败的按钮。
 *
 * 为什么警告要写在**按钮之前**：这是这次功能唯一会被误解的地方 ——
 * "另存了一份"与"另存到别处了"在用户眼里是同一件事，而在威胁模型里差着整个防护。
 * 因此把话说在动手之前，并且**交付之后**依旧显示外壳那句"挡得住谁"（见 `protection`）。
 */

import { useMemo, useState } from 'react';
import type { JSX } from 'react';
import type { ShellBridge } from '../effects/effectIntents';
import { deliverAnchorsElsewhere } from './anchorDelivery';
import type { DeliverAnchorsOutcome, DeliveredAnchorCopy } from './anchorDelivery';
import { openShellBridge } from './tauriHost';
import type { BridgeOpening } from './tauriHost';

export interface AnchorDeliverySectionProps {
  /**
   * 打开结果（**判据注入**；生产里不传，由 [`openShellBridge`] 现场探测）。
   *
   * 与效果意图那一段同一个入口：没有它，"不在外壳里"这条分支只有真机上才看得到。
   */
  readonly opening?: BridgeOpening;
}

export function AnchorDeliverySection(props: AnchorDeliverySectionProps): JSX.Element {
  const opening = useMemo(() => props.opening ?? openShellBridge(), [props.opening]);
  if (!opening.ok) {
    return (
      <section className="anchor-delivery anchor-delivery--unavailable" aria-label="外部锚交付">
        <header className="anchor-delivery__header">
          <h2>外部锚交付</h2>
        </header>
        <p className="anchor-delivery__error" role="alert" data-testid="anchor-delivery-unavailable">
          {opening.reason}
        </p>
      </section>
    );
  }
  return <AnchorDeliveryPanel bridge={opening.bridge} />;
}

/** 面板的入参（导出出来是为了让判据能注入一个"已经交付过"的结论）。 */
export interface AnchorDeliveryPanelProps {
  readonly bridge: ShellBridge;
  /**
   * 初始结论（可选）。
   *
   * 唯一的用处是**判据**：服务端渲染不跑事件循环，「点一下 → 看到交付件」这条路径
   * 在静态渲染里走不到，而没有它，"交付成功之后界面上到底写了什么"就没有判据
   * （只能靠人在真窗口里看一眼，那正是 G-48 那一跳）。
   */
  readonly initial?: DeliverAnchorsOutcome;
}

export function AnchorDeliveryPanel(props: AnchorDeliveryPanelProps): JSX.Element {
  const [destDir, setDestDir] = useState('');
  const [outcome, setOutcome] = useState<DeliverAnchorsOutcome | null>(props.initial ?? null);
  const [busy, setBusy] = useState(false);
  const ready = destDir.trim().length > 0 && !busy;

  const submit = (): void => {
    setBusy(true);
    // 先清掉上一次的结论：留着上一次的"交付成功"会让人以为刚刚又成功了一次
    // （"看起来成功了"是本仓最想消灭的形态之一）。
    setOutcome(null);
    void deliverAnchorsElsewhere(props.bridge, destDir).then((result) => {
      setOutcome(result);
      setBusy(false);
    });
  };

  return (
    <section className="anchor-delivery" aria-label="外部锚交付">
      <header className="anchor-delivery__header">
        <h2>外部锚交付</h2>
      </header>
      <p className="anchor-delivery__why" data-testid="anchor-delivery-why">
        锚留在工程旁边挡不住能改这台机器的人（他可以把冻结点日志与锚一起重做）。所以这里要做的不是
        &ldquo;再存一份&rdquo;，而是**存到本机之外**：U 盘 / 共享盘 / 另一块盘。存在工程旁边会被外壳
        直接拒绝 —— 那样的副本等于没有副本。
      </p>
      <div className="anchor-delivery__form">
        <label htmlFor="anchor-delivery-dest">另存到哪个目录</label>
        <input
          id="anchor-delivery-dest"
          data-testid="anchor-delivery-dest"
          type="text"
          value={destDir}
          placeholder="例如 E:\ 或 \\共享盘\交付"
          onChange={(event) => setDestDir(event.target.value)}
        />
        <button type="button" onClick={submit} disabled={!ready} data-testid="anchor-delivery-submit">
          {busy ? '正在另存…' : '另存一份到别处'}
        </button>
      </div>
      {!ready && !busy && destDir.trim().length === 0 ? (
        <p className="anchor-delivery__hint" data-testid="anchor-delivery-need-dest">
          还没有填目标目录：这里**没有默认值** —— 默认放在工程旁边正是零保护的那个位置。
        </p>
      ) : null}
      {outcome === null ? null : outcome.ok ? (
        <AnchorDeliveryResult copy={outcome.copy} />
      ) : (
        <p className="anchor-delivery__error" role="alert" data-testid="anchor-delivery-error">
          {outcome.reason}
        </p>
      )}
    </section>
  );
}

/**
 * 一次交付的**结果**（无状态：判据可以直接喂一份交付件进来渲染）。
 *
 * 这里每一行都对应一件**对方要核的事**：文件在哪、多大、身份（sha256）、锚了几条、
 * 锚到日志的第几条、本机那一份还在不在，以及最要紧的那句 —— **这份副本挡得住谁**。
 */
export function AnchorDeliveryResult(props: { readonly copy: DeliveredAnchorCopy }): JSX.Element {
  const { copy } = props;
  return (
    <div className="anchor-delivery__result" data-testid="anchor-delivery-result">
      <p className="anchor-delivery__path">
        已另存一份：<code data-testid="anchor-delivery-path">{copy.path}</code>（{copy.bytes} 字节）
      </p>
      <p className="anchor-delivery__identity">
        身份 sha256：<code data-testid="anchor-delivery-sha256">{copy.sha256}</code>
      </p>
      <p className="anchor-delivery__counts" data-testid="anchor-delivery-counts">
        共 {copy.anchorCount} 条锚，最新一条锚住冻结点日志的第 {copy.anchoredRecordId} 条
      </p>
      {/*
        这句话**原样**来自外壳（`crates/jianying/src/delivery.rs` 的 `Placement::protection`）：
        界面自己再组织一句，就会出现"文档说防不住、界面说已保护"。
      */}
      <p className="anchor-delivery__protection" data-testid="anchor-delivery-protection">
        {copy.protection}
      </p>
      <details className="anchor-delivery__note">
        <summary>交付说明（可整段复制给对方）</summary>
        <pre data-testid="anchor-delivery-note">{copy.note}</pre>
      </details>
      <p className="anchor-delivery__local" data-testid="anchor-delivery-local">
        本机那一份仍在：<code>{copy.localAnchorPath}</code>（它不跟着走）
      </p>
    </div>
  );
}
