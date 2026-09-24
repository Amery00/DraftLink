// DraftLink UI · Vitest 配置（与 vite.config.ts 分开：测试不需要 React 插件即可跑纯函数，
// 但保留插件以便后续接入组件级测试时行为与构建一致）。
// 说明：阶段 0 的测试只覆盖纯逻辑（rational / layout / intent），没有 DOM 环境依赖，
// 因此不引入 jsdom —— 少一个依赖少一处版本漂移风险（手册 §1.2）。
import { defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    environment: 'node',
    include: ['src/**/*.test.ts', 'src/**/*.test.tsx'],
    reporters: ['default'],
  },
});
