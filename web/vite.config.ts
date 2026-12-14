import path from "node:path";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// The board talks to `harn serve` (default 127.0.0.1:7778). In dev, Vite
// proxies /api there; in production `harn serve --web web/dist` serves both.
// `harn serve` guards every request with a loopback Host/Origin check (see
// `serve.rs`'s `host_allowed`/`origin_allowed`), so the proxy must rewrite
// the Host header to the target (`changeOrigin: true`) and drop the
// browser's own Origin header (`http://localhost:7777`), or the backend
// would 403 it.
//
// The PWA manifest, icons and service worker are plain static files under
// `web/public/` (see manifest.webmanifest and sw.js) rather than a Vite
// plugin, so `npm run build` has no extra dependency to keep in sync.
export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: { alias: { "@": path.resolve(__dirname, "src") } },
  server: {
    port: 7777,
    strictPort: true,
    proxy: {
      "/api": {
        target: process.env.HARN_API ?? "http://127.0.0.1:7778",
        changeOrigin: true,
        configure: (proxy) => {
          proxy.on("proxyReq", (proxyReq) => proxyReq.removeHeader("origin"));
        },
      },
    },
  },
});
