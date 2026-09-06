/**
 * Encode worker — runs `encode_avi()` off the main thread so the UI stays
 * responsive during long encodes on large AVI files.
 *
 * Protocol (postMessage):
 *   Main → Worker:  { type: "encode", aviBytes, compressionMode, zstdLevel,
 *                     gopSize, audioCodec? }            — FLAC path (default)
 *   Main → Worker:  { type: "encode", …, audioCodec: 1 } — two-phase Opus:
 *                     phase 1 pre-encodes the audio with WebCodecs
 *                     `AudioEncoder` (libopus can't compile to wasm32) and
 *                     phase 2 muxes the raw §6.35 packet tables with
 *                     `encode_avi_with_audio_codec`.
 *   Worker → Main:  { type: "progress", progress, phase?: "audio" | "mux" }
 *   Worker → Main:  { type: "result", zmbcBytes }       — success
 *   Worker → Main:  { type: "error", message }           — failure
 *
 * The worker dynamically imports the `zmbc-encoder-wasm` wasm module and
 * initialises it once on the first `encode` message.
 */

import { dbg } from "./debug";
import { preencodeAviOpus } from "./opus-encode";

let wasmReady = false;
let encodeStartTime = 0;
let gopCount = 0;

interface EncodeMessage {
  type: "encode";
  aviBytes?: Uint8Array;
  compressionMode?: number;
  zstdLevel?: number;
  gopSize?: number;
  /** 0 = FLAC (wasm-encoded, default), 1 = Opus (two-phase, see above). */
  audioCodec?: number;
  /** Audio stream facts from `probe_avi_details` — required for Opus. */
  audioChannels?: number;
  audioSampleRate?: number;
  /** FLAC compression effort (0–8), ignored for Opus. */
  flacLevel?: number;
  /** Opus target bitrate in kbps (32–256). */
  opusBitrate?: number;
}

self.onmessage = async (e: MessageEvent) => {
  const data = e.data as EncodeMessage;
  if (!data || data.type !== "encode") return;

  // De-duplicate: ignore messages after the first active encode.
  if ((self as any).__encoding) return;
  (self as any).__encoding = true;

  try {
    const audioCodec = data.audioCodec === 1 ? 1 : 0;
    dbg("[encode-worker] Encode request received", {
      aviBytes: `${((data.aviBytes?.length || 0) / 1024 / 1024).toFixed(1)} MB`,
      compressionMode: data.compressionMode === 1 ? "zstd" : "zlib",
      zstdLevel: data.zstdLevel,
      gopSize: data.gopSize,
      audioCodec: audioCodec === 1 ? "opus" : "flac",
      flacLevel: data.flacLevel ?? 5,
      opusBitrate: data.opusBitrate ?? 128,
    });

    // ── Phase 1 (Opus only): browser-side audio pre-encode ─────────────
    // No wasm needed for this phase; run it before the module import so a
    // codec-1 request still makes progress if the wasm fetch is slow.
    let opusAudioJson: string | null = null;
    if (audioCodec === 1) {
      const aviBytes = data.aviBytes;
      if (!aviBytes) throw new Error("encode request missing aviBytes");
      dbg("[encode-worker] Opus phase 1: pre-encoding audio with AudioEncoder…");
      const pre = await preencodeAviOpus({
        aviBytes,
        gopSize: data.gopSize ?? 255,
        audioChannels: data.audioChannels ?? 2,
        audioSampleRate: data.audioSampleRate ?? 44100,
        opusBitrateKbps: data.opusBitrate ?? 128,
        onProgress: (fraction) => {
          self.postMessage({ type: "progress", progress: fraction * 0.5, phase: "audio" });
        },
      });
      void pre;
      opusAudioJson = pre.json;
      dbg(
        `[encode-worker] Opus phase 1 done: ${pre.gopCount} GOP table(s), preSkip ${pre.preSkip}`,
      );
    }

    // Single dynamic import — the module namespace contains everything.
    const mod = await import("zmbc-encoder-wasm");
    dbg("[encode-worker] WASM module loaded");

    if (!wasmReady) {
      await mod.default();
      wasmReady = true;
      dbg("[encode-worker] WASM initialized");
    }

    encodeStartTime = performance.now();
    gopCount = 0;

    // Use the progress-enabled encode function. The JS callback runs
    // synchronously within the wasm call, so we forward each progress
    // tick to the main thread via postMessage.
    dbg("[encode-worker] Starting encode…");

    const reportMuxProgress = (progress: number) => {
      gopCount++;
      const elapsed = ((performance.now() - encodeStartTime) / 1000).toFixed(1);
      dbg(
        `[encode-worker] GOP ${gopCount} done — ${Math.round(progress * 100)}% overall (${elapsed}s elapsed)`,
      );
      // Opus: mux is phase 2 → map onto the upper half of the bar.
      const mapped = audioCodec === 1 ? 0.5 + progress * 0.5 : progress;
      self.postMessage({ type: "progress", progress: mapped, phase: "mux" });
    };

    // The quality-aware entry point handles both codecs: FLAC uses the
    // selected lossless compression effort, while Opus consumes the
    // browser-pre-encoded packet tables above.
    const result: Uint8Array = mod.encode_avi_with_audio_codec_quality(
      data.aviBytes!,
      data.compressionMode ?? 1,
      data.zstdLevel ?? 19,
      data.gopSize ?? 255,
      reportMuxProgress,
      null,
      audioCodec,
      opusAudioJson,
      data.flacLevel ?? 5,
    );

    const totalTime = ((performance.now() - encodeStartTime) / 1000).toFixed(1);
    const resultSize = `${(result.length / 1024).toFixed(0)} KB`;
    dbg(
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
