import path from "node:path";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// The board talks to `harn serve` (default 127.0.0.1:7778). In dev, Vite
// proxies /api there; in production `harn serve --web web/dist` serves both.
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
    proxy: { "/api": process.env.HARN_API ?? "http://127.0.0.1:7778" },
  },
});
