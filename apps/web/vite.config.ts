import { defineConfig } from "vite";

const hubOrigin = process.env.AW_HUB_ORIGIN;

export default defineConfig({
  esbuild: {
    jsx: "automatic",
  },
  build: { outDir: "dist", sourcemap: true },
  server: hubOrigin
    ? {
        proxy: {
          "/v1": { target: hubOrigin, changeOrigin: true },
          "/health": { target: hubOrigin, changeOrigin: true },
        },
      }
    : undefined,
});