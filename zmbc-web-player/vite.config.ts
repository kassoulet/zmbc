import fs from "fs";
import path from "path";
import { fileURLToPath } from "url";
import { defineConfig } from "vite";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

// Use unoptimized dev wasm builds in development and test environments to
// work around a Node/V8 issue where release-optimized wasm-bindgen externref
// tables fail to grow. Production builds always use the release package.
const useDevWasm =
  (process.env.NODE_ENV === "development" || process.env.VITEST) &&
  fs.existsSync(path.resolve(__dirname, "pkg-dev", "zmbc_decoder_wasm.js"));

const useDevEncoderWasm =
  process.env.VITEST &&
  fs.existsSync(path.resolve(__dirname, "pkg-encoder-dev", "zmbc_web_encoder.js"));

export default defineConfig({
  base: "./",
  build: {
    target: "es2022",
  },
  optimizeDeps: {
    exclude: ["zmbc-decoder-wasm", "zmbc-web-encoder"],
  },
  resolve: {
    alias: {
      "zmbc-decoder-wasm": useDevWasm
        ? path.resolve(__dirname, "pkg-dev", "zmbc_decoder_wasm.js")
        : path.resolve(__dirname, "pkg", "zmbc_decoder_wasm.js"),
      "zmbc-web-encoder": useDevEncoderWasm
        ? path.resolve(__dirname, "pkg-encoder-dev", "zmbc_web_encoder.js")
        : path.resolve(__dirname, "pkg-encoder", "zmbc_web_encoder.js"),
    },
  },
  test: {
    // Exclude Playwright E2E tests from vitest.
    exclude: ["**/*.spec.ts", "node_modules/**"],
  },
});
