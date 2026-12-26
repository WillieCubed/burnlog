import type { Plugin } from "vite";
import { defineConfig } from "vite";
import preact from "@preact/preset-vite";

/** Puts the stylesheet in the page itself, so the first paint does not wait for a second request. */
const inlineCss: Plugin = {
  name: "inline-css",
  apply: "build",
  enforce: "post",
  generateBundle(_, bundle) {
    const page = bundle["index.html"];
    if (!page || page.type !== "asset") return;
    let html = String(page.source);
    for (const [name, file] of Object.entries(bundle)) {
      if (file.type !== "asset" || !name.endsWith(".css")) continue;
      const tag = new RegExp(`<link[^>]+href="/${name}"[^>]*>`);
      if (!tag.test(html)) continue;
      html = html.replace(tag, () => `<style>${String(file.source)}</style>`);
      delete bundle[name];
    }
    page.source = html;
  },
};

export default defineConfig({
  plugins: [inlineCss, preact()],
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
