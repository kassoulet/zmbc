/**
 * Encode worker — runs `encode_avi()` off the main thread so the UI stays
 * responsive during long encodes on large AVI files.
 *
 * Protocol (postMessage):
 *   Main → Worker:  { type: "encode", aviBytes, compressionMode, zstdLevel, gopSize }
 *   Worker → Main:  { type: "result", zmbcBytes }       — success
 *   Worker → Main:  { type: "error", message }           — failure
 *
 * The worker dynamically imports the `zmbc-web-encoder` wasm module and
 * initialises it once on the first `encode` message.
 */

let wasmReady = false;

self.onmessage = async (e: MessageEvent) => {
  const data = e.data;
  if (!data || data.type !== "encode") return;

  // De-duplicate: ignore messages after the first active encode.
  if ((self as any).__encoding) return;
  (self as any).__encoding = true;

  try {
    // Single dynamic import — the module namespace contains everything.
    const mod = await import("zmbc-web-encoder");

    if (!wasmReady) {
      await mod.default();
      wasmReady = true;
    }

    // Use the progress-enabled encode function. The JS callback runs
    // synchronously within the wasm call, so we forward each progress
    // tick to the main thread via postMessage.
    const result = mod.encode_avi_with_progress(
      data.aviBytes,
      data.compressionMode,
      data.zstdLevel,
      data.gopSize,
      // Per-GOP progress callback — forwards fraction (0.0–1.0) to the UI
      (progress: number) => {
        self.postMessage({ type: "progress", progress });
      },
    );

    // Transfer the result buffer to avoid copying back to the main thread.
    self.postMessage(
      { type: "result", zmbcBytes: result },
      { transfer: [result.buffer as ArrayBuffer] },
    );
  } catch (e: any) {
    self.postMessage({ type: "error", message: e.message ?? String(e) });
  } finally {
    (self as any).__encoding = false;
  }
};
