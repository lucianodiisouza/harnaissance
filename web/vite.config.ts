import path from "node:path";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// The board talks to `harn serve` (default 127.0.0.1:7778). In dev, Vite
// proxies /api there; in production `harn serve --web web/dist` serves both.
export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: { alias: { "@": path.resolve(__dirname, "src") } },
  server: {
    port: 7777,
    strictPort: true,
    proxy: { "/api": process.env.HARN_API ?? "http://127.0.0.1:7778" },
  },
});
