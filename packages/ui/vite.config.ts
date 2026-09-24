// DraftLink UI · Vite 构建配置（阶段 0 纵切骨架：能出真产物，但不接真实同步层）
// 手册 §1.2「UI 可复现构建」：依赖树锁定 + 本文件是唯一的构建入口定义处。
import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  plugins: [react()],
  // 不写 root：Vite 默认以「本配置文件所在目录」为根，index.html 与本配置同级。
  // 刻意不写 `import.meta.dirname` —— 它会把 tsconfig 的 lib/types 拖进 Node 类型依赖，
  // 而本包 tsconfig 只声明 "types": ["vite/client"]。默认值已经是我们想要的行为。
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    // 纵切阶段前端产物只做「能被 CI 打包」的证明，暂不做分包策略（B1 再谈，见 README「未实现」）。
    sourcemap: true,
  },
});
