/**
 * DraftLink · 时间线 UI 挂载入口（阶段 0）
 *
 * 只做一件事：把 `<App />` 挂到 `#root`。
 * 之所以不做 React 严格模式之外的任何配置，是因为阶段 0 的目标是「管道打通」而不是框架选型：
 * 真实工作台外壳（路由、多窗口、菜单）属于 apps/desktop（阶段 1）。
 *
 * 追踪条目：WS5。
 */

import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';

const container = document.getElementById('root');
if (container === null) {
  // 挂载点缺失是配置错误，直接响亮失败（不静默白屏）。
  throw new Error('找不到挂载点 #root：请检查 index.html 是否与 main.tsx 配套。');
}

createRoot(container).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
