import path from "node:path";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { VitePWA } from "vite-plugin-pwa";

// The board talks to `harn serve` (default 127.0.0.1:7778). In dev, Vite
// proxies /api there; in production `harn serve --web web/dist` serves both.
export default defineConfig({
  plugins: [
    react(),
    tailwindcss(),
    VitePWA({
      registerType: "autoUpdate",
      injectRegister: null,
      devOptions: { enabled: true },
      manifest: {
        name: "harnaissance",
        short_name: "harn",
        display: "standalone",
        theme_color: "#0b0b0c",
        background_color: "#0b0b0c",
        icons: [
          { src: "/icon-192.png", sizes: "192x192", type: "image/png" },
          { src: "/icon-512.png", sizes: "512x512", type: "image/png" },
        ],
      },
    }),
  ],
  resolve: { alias: { "@": path.resolve(__dirname, "src") } },
  server: {
    port: 7777,
    strictPort: true,
    proxy: { "/api": process.env.HARN_API ?? "http://127.0.0.1:7778" },
  },
});
