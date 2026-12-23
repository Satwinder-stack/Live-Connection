import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";
import tailwindcss from "@tailwindcss/vite";

// Tauri expects a fixed dev-server port (see src-tauri/tauri.conf.json → build.devUrl).
export default defineConfig({
  plugins: [vue(), tailwindcss()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**", "**/crates/**", "**/target/**"] },
  },
  build: {
    // WebView2 is Chromium-based and evergreen.
    target: "chrome120",
    sourcemap: false,
  },
});
