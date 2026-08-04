import { defineConfig } from "vitest/config";
import path from "path";
import { fileURLToPath } from "url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

export default defineConfig({
  // Explicitly set the Vite root to this config file's directory.
  root: __dirname,
  resolve: {
    alias: {
      // The shared package imports `zmbc-decoder-wasm` for Decoder type
      // imports. Point to the web-player's WASM build so type resolution
      // and any runtime imports work correctly from this project context.
      "zmbc-decoder-wasm": path.resolve(
        __dirname,
        "..",
        "zmbc-web-platform",
        "pkg",
        "zmbc_decoder_wasm.js",
      ),
    },
  },
  test: {
    // Environment is set per-file via @vitest-environment docblocks.
    include: ["src/**/*.{test,spec}.{js,mjs,cjs,ts,mts,cts,jsx,tsx}"],
  },
});
