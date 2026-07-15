import fs from "fs";
import path from "path";
import { fileURLToPath } from "url";
import { defineConfig } from "vite";

const __dirname = fileURLToPath(new URL(".", import.meta.url));

// Tests use an unoptimized dev wasm build to work around a Node/V8 issue
// where release-optimized wasm-bindgen externref tables fail to grow.
// If pkg-dev exists (built by `npm run build:wasm-dev`), alias the
// zmbc-server import to it during tests.
const useDevWasm =
  process.env.VITEST &&
  fs.existsSync(path.resolve(__dirname, "pkg-dev", "zmbc_server.js"));

export default defineConfig({
  base: "./",
  build: {
    target: "es2022",
  },
  optimizeDeps: {
    exclude: ["zmbc-server"],
  },
  resolve: {
    alias: {
      "zmbc-server": useDevWasm
        ? path.resolve(__dirname, "pkg-dev")
        : path.resolve(__dirname, "pkg"),
    },
  },
});
