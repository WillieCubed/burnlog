import { defineConfig } from "vite";
import preact from "@preact/preset-vite";

export default defineConfig({
  plugins: [preact()],
  build: {
    outDir: "../crates/burnlog-ui/dist",
    emptyOutDir: true,
    assetsInlineLimit: 8192,
  },
  server: {
    port: 5173,
    proxy: {
      "/api": "http://127.0.0.1:4319",
    },
  },
});
