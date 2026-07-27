import fs from    "fs";
import path from "path";
import { fileURLToPath } from "url";
import { defineConfig } from "vite";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

// Encoder WASM: use dev build in test environments (VITEST) to avoid
// the wasm-bindgen externref table grow issue.
const useDevEncoderWasm =
  process.env.VITEST &&
  fs.existsSync(path.resolve(__dirname, "pkg-encoder-dev", "zmbc_web_encoder.js"));

export default defineConfig({
  base: "./",
  build: {
    target: "es2022",
  },
  optimizeDeps: {
    exclude: ["zmbc-decoder-wasm", "zmbc-web-encoder", "zmbc-web-player-shared"],
  },
  server: {
    proxy: {
      "/manifest.json": {
        target: "http://localhost:8000",
        changeOrigin: true,
      },
      "/zmbc-tv": {
        target: "http://localhost:8000",
        changeOrigin: true,
      },
      "/data": {
        target: "http://localhost:8000",
        changeOrigin: true,
      },
    },
  },
  resolve: {
    alias: {
      "zmbc-decoder-wasm": path.resolve(
        __dirname,
        "pkg",
        "zmbc_decoder_wasm.js",
      ),
      "zmbc-web-encoder": useDevEncoderWasm
        ? path.resolve(__dirname, "pkg-encoder-dev", "zmbc_web_encoder.js")
        : path.resolve(__dirname, "pkg-encoder", "zmbc_web_encoder.js"),
      "zmbc-web-player-shared": path.resolve(
        __dirname,
        "..",
        "zmbc-web-player-shared",
        "src",
      ),
    },
  },
  test: {
    // Exclude Playwright E2E tests from vitest.
    exclude: ["**/*.spec.ts", "node_modules/**"],
  },
});
