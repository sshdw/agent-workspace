import { defineConfig } from "vite";

const upstream = process.env.AW_STACK_SPIKE_ORIGIN;

export default defineConfig({
  build: { outDir: "target/dist" },
  preview: { proxy: upstream ? { "/probe": upstream } : undefined },
});
