import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri 在开发时会从 1420 端口加载前端；
// 打包后前端产物被内嵌，不需要服务器。
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      // 不要监听 Rust 侧的 target 目录，否则编译会触发无限刷新
      ignored: ["**/src-tauri/**", "**/../engine/**"],
    },
  },
  build: {
    target: "chrome105",
    minify: "esbuild",
    sourcemap: false,
  },
});
