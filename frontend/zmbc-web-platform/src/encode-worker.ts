/**
 * Encode worker — runs `encode_avi()` off the main thread so the UI stays
 * responsive during long encodes on large AVI files.
 *
 * Protocol (postMessage):
 *   Main → Worker:  { type: "encode", aviBytes, compressionMode, zstdLevel, gopSize }
 *   Worker → Main:  { type: "result", zmbcBytes }       — success
 *   Worker → Main:  { type: "error", message }           — failure
 *
 * The worker dynamically imports the `zmbc-encoder-wasm` wasm module and
 * initialises it once on the first `encode` message.
 */

let wasmReady = false;
let encodeStartTime = 0;
let gopCount = 0;

self.onmessage = async (e: MessageEvent) => {
  const data = e.data;
  if (!data || data.type !== "encode") return;

  // De-duplicate: ignore messages after the first active encode.
  if ((self as any).__encoding) return;
  (self as any).__encoding = true;

  try {
    console.log("[encode-worker] Encode request received", {
      aviBytes: `${((data.aviBytes?.length || 0) / 1024 / 1024).toFixed(1)} MB`,
      compressionMode: data.compressionMode === 1 ? "zstd" : "zlib",
      zstdLevel: data.zstdLevel,
      gopSize: data.gopSize,
    });

    // Single dynamic import — the module namespace contains everything.
    const mod = await import("zmbc-encoder-wasm");
    console.log("[encode-worker] WASM module loaded");

    if (!wasmReady) {
      await mod.default();
      wasmReady = true;
      console.log("[encode-worker] WASM initialized");
    }

    encodeStartTime = performance.now();
    gopCount = 0;

    // Use the progress-enabled encode function. The JS callback runs
    // synchronously within the wasm call, so we forward each progress
    // tick to the main thread via postMessage.
    console.log("[encode-worker] Starting encode…");

    const result = mod.encode_avi_with_progress(
      data.aviBytes,
      data.compressionMode,
      data.zstdLevel,
      data.gopSize,
      // Per-GOP progress callback — forwards fraction (0.0–1.0) to the UI
      (progress: number) => {
        gopCount++;
        const elapsed = ((performance.now() - encodeStartTime) / 1000).toFixed(1);
        console.log(
          `[encode-worker] GOP ${gopCount} done — ${Math.round(progress * 100)}% overall (${elapsed}s elapsed)`,
        );
        self.postMessage({ type: "progress", progress });
      },
    );

    const totalTime = ((performance.now() - encodeStartTime) / 1000).toFixed(1);
    const resultSize = `${(result.length / 1024).toFixed(0)} KB`;
    console.log(
      `[encode-worker] Encode complete: ${resultSize} in ${totalTime}s (${gopCount} GOPs)`,
    );

    // Transfer the result buffer to avoid copying back to the main thread.
    self.postMessage(
      { type: "result", zmbcBytes: result },
      { transfer: [result.buffer as ArrayBuffer] },
    );
  } catch (e: any) {
    console.error("[encode-worker] Encode failed:", e.message ?? String(e));
    self.postMessage({ type: "error", message: e.message ?? String(e) });
  } finally {
    (self as any).__encoding = false;
  }
};
