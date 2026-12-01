import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { harnApi } from "./server/harn-api";

// The dashboard reads the `.harn/` folder of the repo it is pointed at:
// HARN_ROOT, or the repo this folder lives in.
export default defineConfig({
  plugins: [react(), harnApi()],
  server: { port: 7777 },
});
