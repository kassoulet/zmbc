import fs from    "fs";
import path from "path";
import { fileURLToPath } from "url";
import { defineConfig } from "vite";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

// Encoder WASM: use the dev (unoptimized) build for dev/test (npx vite,
// vitest, Playwright E2E) to avoid the wasm-bindgen externref table grow
// bug (WebAssembly.Table.grow(): failed to grow table by N) that affects
// release-optimized wasm in certain V8/Chrome environments.
// The production build (pnpm build → NODE_ENV=production) uses the
// release-optimized build from pkg-encoder/.
const useDevEncoderWasm =
  process.env.NODE_ENV !== "production" &&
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
