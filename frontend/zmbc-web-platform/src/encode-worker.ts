/**
 * Encode worker — runs `encode_avi()` off the main thread so the UI stays
 * responsive during long encodes on large AVI files.
 *
 * Protocol (postMessage):
 *   Main → Worker:  { type: "encode", aviBytes, compressionMode, zstdLevel,
 *                     gopSize, audioCodec? }            — FLAC path (default)
 *   Main → Worker:  { type: "encode", aviFiles: [...], … } — several AVIs joined
 *                     in order into one video; each keeps its own resolution
 *   Main → Worker:  { type: "encode", …, audioCodec: 1 } — two-phase Opus:
 *                     phase 1 pre-encodes the audio with WebCodecs
 *                     `AudioEncoder` (libopus can't compile to wasm32) and
 *                     phase 2 muxes the raw Opus packet tables with
 *                     `encode_avi_with_audio_codec`.
 *   Main → Worker:  { type: "thumbgrid", zmbcBytes }    — render a per-GOP
 *                     AVIF contact sheet from an already-encoded .zmbc
 *                     (direct uploads — the transcode flow renders the grid
 *                     inside the same wasm call below).
 *   Worker → Main:  { type: "progress", progress, phaseProgress, phase }
 *                     — `progress` is the whole transcode (one bar, one ETA),
 *                     `phaseProgress` the current pass ("scan" | "audio" |
 *                     "mux" | "av1"), which the upload page draws as separate
 *                     audio and video readouts: the passes differ in duration
 *                     by orders of magnitude, so one number cannot describe
 *                     both honestly.
 *   Worker → Main:  { type: "result", zmbcBytes, thumbgridBytes?, posterBytes? }
 *                                                       — success; the
 *                     per-GOP AVIF contact sheet (real AVIF via Rust ravif,
 *                     never canvas) rides along when rendering succeeded
 *   Worker → Main:  { type: "thumbgridResult", thumbgridBytes, posterBytes }
 *                     (posterBytes: the 320×240 `<stem>.thumb.avif` browse-
 *                     card poster of GOP 0 — null when it failed)
 *   Worker → Main:  { type: "thumbgridError", message }
 *   Worker → Main:  { type: "error", message }           — failure
 *
 * The worker dynamically imports the `zmbc-encoder-wasm` wasm module and
 * initialises it once on the first request that needs it.
 */

import { dbg } from "./debug";
import { preencodeAviOpus, preencodeAviOpusMany } from "./opus-encode";
import {
  av1EncodeSupported,
  av1GopCount,
  av1WorkerCount,
  encodeAv1Mkv,
  type Av1FrameSource,
} from "./av1-encode";
import { ConcatAviSource, concatGopCount, type Av1ConcatMeta } from "./av1-concat-source";
import { analyseMkvClusters, type ReportGop } from "./encoding-report";

let wasmReady = false;
let encodeStartTime = 0;
let gopCount = 0;

/**
 * Share of the overall bar the Opus pre-pass owns.
 *
 * `AudioEncoder` runs at roughly playback speed while the video pass
 * recompresses every pixel of the same span, so the audio pass is a rounding
 * error next to it — an even split (which this used to be) put the bar at 50%
 * after a couple of seconds and then crawled for the rest of the encode. The
 * upload page also draws the two passes as separate bars; this weight only
 * keeps the combined number honest.
 */
const AUDIO_PHASE_WEIGHT = 0.05;

interface EncodeMessage {
  type: "encode";
  aviBytes?: Uint8Array;
  /** Several AVIs joined, in order, into one video (each keeps its own
   *  resolution). When present it replaces `aviBytes`. */
  aviFiles?: Uint8Array[];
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
  /** AV1 quantizer (0–255 qindex, lower is better); defaults to `AV1_QUANTIZER`. */
  av1Quantizer?: number;
  /** AV1 keyframe interval in seconds; defaults to `AV1_KEYFRAME_INTERVAL_SECS`. */
  av1KeyframeSecs?: number;
  /** AV1 encode workers; 0/undefined = auto from the core count. */
  av1Workers?: number;
  /** Served-byte budget; a larger `.zmbc` is re-encoded as AV1 + Opus MKV. */
  av1BudgetBytes?: number;
  /** Probe-time media-type selection (input video bitrate ≥ 2 Mbps): encode
   *  the HQ AV1 + Opus MKV rendition directly instead of lossless `.zmbc`. */
  preferAv1?: boolean;
  /** Use the bundled wasm rav1e encoder for AV1 instead of WebCodecs (set on
   *  a browser whose WebCodecs AV1 encoder cannot do 4:4:4). */
  preferWasmAv1?: boolean;
}

interface ThumbgridMessage {
  type: "thumbgrid";
  zmbcBytes?: Uint8Array;
}

/** The input AVIs in order: one for a single drop, several for a joined video. */
function aviList(data: EncodeMessage): Uint8Array[] {
  const files = data.aviFiles?.length ? data.aviFiles : data.aviBytes ? [data.aviBytes] : [];
  if (files.length === 0) throw new Error("encode request missing aviBytes");
  return files;
}

/** Lazily initialise (once) and return the encoder wasm module namespace. */
async function encoderModule(): Promise<any> {
  const mod = await import("zmbc-encoder-wasm");
  if (!wasmReady) {
    await mod.default();
    wasmReady = true;
    dbg("[encode-worker] WASM initialized");
  }
  return mod;
}

/** The browse-card poster (GOP 0 — a fresh upload has no
 *  thumbnail selection yet). Best-effort, like the grid. */
function renderPoster(mod: any, zmbcBytes: Uint8Array): Uint8Array | null {
  try {
    return mod.render_zmbc_poster(zmbcBytes, 0) as Uint8Array;
  } catch (e: any) {
    console.warn("[encode-worker] Poster generation failed (non-fatal):", e?.message ?? String(e));
    return null;
  }
}

/**
 * Smallest integer scale any keyframe of one AVI exposes (`0` = native), from
 * the wasm keyframe scan. The scan decodes the whole file, so `onFrames`
 * reports how far it has got.
 *
 * Best-effort: a capture that cannot be scanned is encoded at its own size
 * rather than failing the rendition.
 */
function scanIntegerScale(
  mod: any,
  avi: Uint8Array,
  onFrames: (frames: number) => void,
): number {
  let source: any = null;
  try {
    source = new mod.AviFrameSource(avi);
    const scale = Number(source.scanIntegerScale(onFrames));
    return Number.isInteger(scale) && scale >= 2 ? scale : 0;
  } catch (e: any) {
    console.warn(
      "[encode-worker] integer-scale scan failed — encoding at the capture's own size:",
      e?.message ?? String(e),
    );
    return 0;
  } finally {
    source?.free?.();
  }
}

/**
 * Encode the AV1 + Opus Matroska rendition and post `av1Result` on success.
 *
 * Shared by the two AV1 entry points: the over-budget replacement (an
 * oversized `.zmbc` is replaced, `zmbcSize` = its size) and the probe-time
 * media-type selection (`forced` — input video ≥ 2 Mbps, no `.zmbc` is made
 * at all, `zmbcSize` = 0). Posts `av1Error` and returns false on failure so
 * the caller can fall back to the `.zmbc` path.
 */
async function encodeAndPostAv1(
  mod: any,
  data: EncodeMessage,
  budgetBytes: number,
  zmbcSize: number,
  forced: boolean,
): Promise<boolean> {
  try {
    const files = aviList(data);
    const metas: Av1ConcatMeta[] = files.map((file) => {
      const meta = mod.probe_avi_details(file) as any;
      return {
        width: Number(meta?.width ?? 0),
        height: Number(meta?.height ?? 0),
        fpsNum: Number(meta?.fps_num ?? 0),
        fpsDen: Number(meta?.fps_den ?? 1),
        frameCount: Number(meta?.frame_count ?? 0),
        hasAudio: meta?.has_audio === true,
        audioSampleRate: Number(meta?.audio_sample_rate ?? 0),
        audioChannels: Number(meta?.audio_channels ?? 0),
      };
    });
    const frameCount = metas.reduce((total, m) => total + m.frameCount, 0);
    const { fpsNum, fpsDen } = metas[0];

    // ── Integer-scale detection ──────────────────────────────────────
    // Each file is scanned over its keyframes only, and the whole rendition is
    // then coded at that file's smallest detected factor: a 2× capture of a
    // 320×200 game becomes a 320×200 AV1 rendition instead of spending 4× the
    // pixels — and 4× the bitrate — on pixels the capture never had.
    self.postMessage({ type: "progress", progress: 0, phase: "scan", phaseProgress: 0 });
    const totalFrames = metas.reduce((total, m) => total + Math.max(1, m.frameCount), 0);
    let scannedFrames = 0;
    const scales = files.map((file, i) => {
      const base = scannedFrames;
      const scale = scanIntegerScale(mod, file, (frames) => {
        const scanned = Math.min(1, (base + frames) / totalFrames);
        self.postMessage({
          type: "progress",
          phase: "scan",
          progress: scanned,
          phaseProgress: scanned,
        });
      });
      scannedFrames = base + Math.max(1, metas[i].frameCount);
      if (scale > 1) {
        dbg(
          `[encode-worker] file ${i + 1}: ${metas[i].width}×${metas[i].height} is a ` +
            `${scale}× capture — coding ${metas[i].width / scale}×${metas[i].height / scale}`,
        );
      }
      return scale;
    });
    const openSource = (i: number): Av1FrameSource => {
      const src = new mod.AviFrameSource(files[i]) as Av1FrameSource;
      if (scales[i] > 1) src.setIntegerScale?.(scales[i]);
      return src;
    };
    // One file: the wasm source directly. Several: each file keeps its own size
    // and frame rate, opened one at a time so only one AVI is decoded at once.
    const source = files.length === 1 ? openSource(0) : new ConcatAviSource(metas, openSource);

    // ── In-pass thumbgrid ────────────────────────────────────────────
    // The AV1 encoder is already handed every decoded keyframe; the builder
    // resamples the sampled ones (≤ 64) and composes the AVIF grid + poster
    // at the end, so the rendition needs no second pass and no server-side
    // ffmpeg. Best-effort: a capture failure rides along as null.
    const gopCount =
      files.length === 1
        ? av1GopCount(frameCount, fpsNum, fpsDen, data.av1KeyframeSecs)
        : concatGopCount(metas, data.av1KeyframeSecs);
    const gridBuilder: any = gopCount > 0 ? new mod.ThumbgridBuilder(gopCount, 0) : null;

    self.postMessage({ type: "progress", progress: 0, phase: "av1", phaseProgress: 0 });
    const av1Start = performance.now();
    const softwareAv1 = data.preferWasmAv1 === true && typeof mod.Av1GopEncoder === "function";
    dbg(
      `[av1] encoder choice: preferWasmAv1=${String(data.preferWasmAv1)} ` +
        `Av1GopEncoder=${typeof mod.Av1GopEncoder} -> ${softwareAv1 ? "wasm rav1e" : "WebCodecs"}`,
    );
    const av1 = await encodeAv1Mkv({
      source,
      frameCount,
      opusBitrateKbps: data.opusBitrate,
      quantizer: data.av1Quantizer,
      keyframeIntervalSecs: data.av1KeyframeSecs,
      parallelism:
        data.av1Workers && data.av1Workers > 0
          ? data.av1Workers
          : av1WorkerCount(softwareAv1),
      wasmAv1:
        softwareAv1
          ? {
              create: (width, height, fpsNum, fpsDen, quantizer, bitrateBps, reservoirFrames) => {
                const gop = new mod.Av1GopEncoder(width, height, fpsNum, fpsDen, quantizer, bitrateBps, reservoirFrames);
                return {
                  pushI444: (y, u, v) => gop.push_i444(y, u, v),
                  finish: () => gop.finish(),
                  free: () => gop.free(),
                };
              },
            }
          : undefined,
      onKeyframe: gridBuilder
        ? (gopIndex, rgba, w, h) => {
            try {
              gridBuilder.push_keyframe(gopIndex, rgba, w, h);
            } catch (e: any) {
              console.warn("[encode-worker] thumbgrid keyframe capture failed:", e?.message ?? e);
            }
          }
        : undefined,
      onProgress: (p) => {
        // Video dominates; the bar reaches 90% there, the mux finishes it.
        const progress = p.phase === "video" ? p.fraction * 0.9 : 0.9 + p.fraction * 0.1;
        self.postMessage({ type: "progress", progress, phase: "av1", phaseProgress: p.fraction });
      },
    });

    dbg(`[encode-worker] AV1 video+mux took ${(performance.now() - av1Start).toFixed(0)} ms`);
    let thumbgridBytes: Uint8Array | null = null;
    let posterBytes: Uint8Array | null = null;
    let gridMs = 0;
    if (gridBuilder) {
      const gridStart = performance.now();
      try {
        const grid = gridBuilder.finish();
        thumbgridBytes = grid.thumbgridBytes ?? null;
        posterBytes = grid.posterBytes ?? null;
      } catch (e: any) {
        console.warn("[encode-worker] AV1 thumbgrid compose failed (non-fatal):", e?.message ?? e);
      }
      gridMs = performance.now() - gridStart;
      gridBuilder.free?.();
    }

    // Per-GOP analysis for the encoding report. The muxed bytes are in hand
    // here and nowhere else (they are transferred to the page below), so the
    // cluster walk happens now: cluster offsets/sizes, frames and timestamps.
    let gops: ReportGop[] = [];
    try {
      gops = analyseMkvClusters(av1.bytes);
    } catch (e: any) {
      console.warn("[encode-worker] GOP analysis failed (non-fatal):", e?.message ?? e);
    }

    dbg(
      `[encode-worker] AV1 ${forced ? "rendition" : "rendition (over budget)"} encoded: ` +
        `${(av1.bytes.length / 1024 / 1024).toFixed(1)} MB ` +
        `(${av1.width}×${av1.height}, ${av1.durationMs} ms, q${av1.quantizer}, ` +
        `${gopCount} keyframes${thumbgridBytes ? `, grid ${gridMs.toFixed(0)}ms` : ""})`,
    );
    // On the budget path the oversized .zmbc is dropped: the rendition is
    // what gets uploaded. On the forced path there is no .zmbc at all.
    const transfers: ArrayBuffer[] = [av1.bytes.buffer as ArrayBuffer];
    if (thumbgridBytes) transfers.push(thumbgridBytes.buffer as ArrayBuffer);
    if (posterBytes) transfers.push(posterBytes.buffer as ArrayBuffer);
    self.postMessage(
      {
        type: "av1Result",
        mkvBytes: av1.bytes,
        thumbgridBytes,
        posterBytes,
        gopCount,
        zmbcSize,
        width: av1.width,
        height: av1.height,
        // Per-file integer scale the keyframe scan detected; 0 = native.
        detectedScales: scales,
        durationMs: av1.durationMs,
        chroma420: av1.chroma420,
        // The wasm rav1e path is 10-bit 4:4:4; the WebCodecs fallback is 8-bit.
        bitDepth: softwareAv1 ? 10 : 8,
        crf: av1.crf,
        quantizer: av1.quantizer,
        gops,
        budgetBytes,
        forced,
      },
      { transfer: transfers },
    );
    return true;
  } catch (e: any) {
    console.error(
      `[encode-worker] AV1 ${forced ? "rendition" : "rendition (over budget)"} failed:`,
      e?.stack ?? e?.message ?? String(e),
    );
    self.postMessage({
      type: "av1Error",
      message: e?.message ?? String(e),
    });
    return false;
  }
}

/**
 * Render a per-GOP AVIF contact sheet from an already-encoded .zmbc via
 * the Rust `render_zmbc_thumbgrid` (ravif — real AVIF in every browser,
 * no canvas dependency). Runs off the main thread; posts
 * `thumbgridResult` with the AVIF bytes, or `thumbgridError` on failure.
 */
async function handleThumbgridRequest(zmbcBytes: Uint8Array | undefined): Promise<void> {
  if (!zmbcBytes) {
    self.postMessage({ type: "thumbgridError", message: "thumbgrid request missing zmbcBytes" });
    return;
  }
  // De-duplicate concurrent thumbgrid renders (same class of guard as the
  // encode path).
  if ((self as any).__thumbgrid) return;
  (self as any).__thumbgrid = true;
  try {
    dbg(`[encode-worker] Rendering thumbgrid from ${zmbcBytes.length.toLocaleString()} bytes…`);
    const mod = await encoderModule();
    const grid = mod.render_zmbc_thumbgrid(zmbcBytes);
    dbg(`[encode-worker] Thumbgrid rendered: ${grid.length.toLocaleString()} bytes AVIF`);
    self.postMessage({
      type: "thumbgridResult",
      thumbgridBytes: grid as Uint8Array,
      posterBytes: renderPoster(mod, zmbcBytes),
    });
  } catch (e: any) {
    console.error("[encode-worker] Thumbgrid generation failed:", e?.message ?? String(e));
    self.postMessage({ type: "thumbgridError", message: e?.message ?? String(e) });
  } finally {
    (self as any).__thumbgrid = false;
  }
}

self.onmessage = async (e: MessageEvent) => {
  const data = e.data as EncodeMessage | ThumbgridMessage;
  if (!data) return;

  if (data.type === "thumbgrid") {
    await handleThumbgridRequest((data as ThumbgridMessage).zmbcBytes);
    return;
  }
  if (data.type !== "encode") return;

  // De-duplicate: ignore messages after the first active encode.
  if ((self as any).__encoding) return;
  (self as any).__encoding = true;

  try {
    const audioCodec = data.audioCodec === 1 ? 1 : 0;
    const files = aviList(data);
    const totalBytes = files.reduce((total, file) => total + file.length, 0);
    dbg("[encode-worker] Encode request received", {
      aviBytes: `${(totalBytes / 1024 / 1024).toFixed(1)} MB`,
      files: files.length,
      compressionMode: data.compressionMode === 1 ? "zstd" : "zlib",
      zstdLevel: data.zstdLevel,
      gopSize: data.gopSize,
      audioCodec: audioCodec === 1 ? "opus" : "flac",
      flacLevel: data.flacLevel ?? 5,
      opusBitrate: data.opusBitrate ?? 128,
      preferAv1: data.preferAv1 ?? false,
    });

    // Served-byte budget for every AV1 entry point (hoisted — Phase 0 may
    // encode AV1 before any `.zmbc` exists).
    const budget = data.av1BudgetBytes ?? 0;

    // ── Phase 0 (media-type selection): input video ≥ 2 Mbps → HQ AV1 ──
    // The probe-time rule (upload.ts, AV1_MIN_VIDEO_BITRATE_BPS) picked the
    // AV1 rendition up front: lossless `.zmbc` is sub-optimal at that
    // bitrate, so when the browser can encode AV1 the `.zmbc` pass is
    // skipped entirely and this posts `av1Result` (forced = true).
    if (data.preferAv1) {
      const av1Mod = await encoderModule();
      const canEncodeAv1 =
        (data.preferWasmAv1 && typeof av1Mod.Av1GopEncoder === "function") ||
        (await av1EncodeSupported());
      if (canEncodeAv1) {
        dbg("[encode-worker] preferAv1: encoding the HQ AV1 rendition directly (no .zmbc pass)");
        encodeStartTime = performance.now();
        const done = await encodeAndPostAv1(av1Mod, data, budget, 0, true);
        if (done) return;
        // av1Error already posted — fall through to the `.zmbc` path below.
        dbg("[encode-worker] forced AV1 encode failed — falling back to the .zmbc path");
      } else {
        dbg("[encode-worker] preferAv1 but AV1 encode is unavailable in this browser");
        self.postMessage({
          type: "av1Error",
          message: "this browser cannot encode AV1 — producing the .zmbc rendition instead",
        });
      }
    }

    // ── Phase 1 (Opus only): browser-side audio pre-encode ─────────────
    // No wasm needed for this phase; run it before the module import so a
    // codec-1 request still makes progress if the wasm fetch is slow.
    let opusAudioJson: string | null = null;
    if (audioCodec === 1) {
      dbg("[encode-worker] Opus phase 1: pre-encoding audio with AudioEncoder…");
      const preOptions = {
        gopSize: data.gopSize ?? 255,
        audioChannels: data.audioChannels ?? 2,
        audioSampleRate: data.audioSampleRate ?? 44100,
        opusBitrateKbps: data.opusBitrate ?? 128,
        onProgress: (fraction: number) => {
          self.postMessage({
            type: "progress",
            progress: fraction * AUDIO_PHASE_WEIGHT,
            phase: "audio",
            phaseProgress: fraction,
          });
        },
      };
      // Several files: every file's GOP tables, in order (same audio layout).
      const pre =
        files.length === 1
          ? await preencodeAviOpus({ ...preOptions, aviBytes: files[0] })
          : await preencodeAviOpusMany(files, preOptions);
      opusAudioJson = pre.json;
      dbg(
        `[encode-worker] Opus phase 1 done: ${pre.gopCount} GOP table(s), preSkip ${pre.preSkip}`,
      );
    }

    const mod = await encoderModule();

    encodeStartTime = performance.now();
    gopCount = 0;

    // Use the progress-enabled encode function. The JS callback runs
    // synchronously within the wasm call, so we forward each progress
    // tick to the main thread via postMessage.
    dbg("[encode-worker] Starting encode…");

    // `gopKbps` is the GOP's compressed bitrate, computed by the Rust
    // encoder from the just-written chunk bytes over the GOP's media
    // duration (second callback argument; 0.0 on the initial pre-work
    // tick, which still moves the bar but counts no GOP).
    const reportMuxProgress = (progress: number, gopKbps = 0) => {
      const now = performance.now();
      const elapsedSec = (now - encodeStartTime) / 1000;
      if (gopKbps > 0) {
        gopCount++;
        dbg(
          `[encode-worker] GOP ${gopCount} done — ${Math.round(progress * 100)}% overall ` +
            `(${elapsedSec.toFixed(1)}s elapsed) ${gopKbps.toFixed(1)} kbps`,
        );
      }
      // Opus: the mux pass is phase 2 → map it onto the rest of the bar.
      const mapped =
        audioCodec === 1
          ? AUDIO_PHASE_WEIGHT + progress * (1 - AUDIO_PHASE_WEIGHT)
          : progress;
      self.postMessage({ type: "progress", progress: mapped, phase: "mux", phaseProgress: progress });
    };

    // The quality-aware entry point handles both codecs: FLAC uses the
    // selected lossless compression effort, while Opus consumes the
    // browser-pre-encoded packet tables above.
    // Renders the AVIF thumbgrid + poster during the encode pass and returns
    // them alongside the .zmbc, so no second pass over the finished file.
    // Several files go through the multi-input entry point: one `.zmbc`, each
    // file's GOPs carrying that file's own resolution.
    const encodeArgs = [
      data.compressionMode ?? 1,
      data.zstdLevel ?? 19,
      data.gopSize ?? 255,
      reportMuxProgress,
      null,
      audioCodec,
      opusAudioJson,
      data.flacLevel ?? 5,
    ] as const;
    const enc = (
      files.length === 1
        ? mod.encode_avi_with_audio_codec_quality_and_thumbgrid(files[0], ...encodeArgs)
        : mod.encode_avis_with_audio_codec_quality_and_thumbgrid(files, ...encodeArgs)
    ) as {
      zmbcBytes: Uint8Array;
      thumbgridBytes: Uint8Array | null;
      posterBytes: Uint8Array | null;
    };
    const result: Uint8Array = enc.zmbcBytes;

    const totalTime = ((performance.now() - encodeStartTime) / 1000).toFixed(1);
    const resultSize = `${(result.length / 1024).toFixed(0)} KB`;
    dbg(
      `[encode-worker] Encode complete: ${resultSize} in ${totalTime}s (${gopCount} GOPs)`,
    );

    // ── Thumbgrid / poster ────────────────────────────────────────────
    // Captured during the encode pass above: the encoder grabbed every
    // sampled GOP keyframe as it sealed it and composed the AVIF contact
    // sheet + GOP-0 poster in the same wasm call (the upload page ships them
    // as <stem>-thumbgrid.avif / <stem>.thumb.avif, so the studio has
    // thumbnails the moment the upload lands — no second pass, no
    // server-side wait). Real AVIF via Rust ravif. Best-effort: a render
    // failure rides along as null and must never fail the encode.
    const thumbgridBytes: Uint8Array | null = enc.thumbgridBytes ?? null;
    const posterBytes: Uint8Array | null = enc.posterBytes ?? null;
    if (thumbgridBytes) {
      dbg(
        `[encode-worker] Thumbgrid captured in-pass: ${(thumbgridBytes.length / 1024).toFixed(0)} KB AVIF`,
      );
    }

    // ── Size budget: over it, the AV1 rendition replaces the .zmbc ──
    // The budget exists because a `.zmbc`'s size is a property of the
    // capture: past it the object is not something the platform can serve
    // (and past 1 GiB not even something it can accept). The AV1 encode runs
    // here, on the same bytes, so the AVI never has to cross threads twice.
    const overBudget = budget > 0 && result.length > budget;
    if (overBudget) {
      dbg(
        `[encode-worker] .zmbc is ${(result.length / 1024 / 1024).toFixed(1)} MB, over the ` +
          `${(budget / 1024 / 1024).toFixed(0)} MB budget — switching to the AV1 rendition`,
      );
      const supported =
        (data.preferWasmAv1 && typeof mod.Av1GopEncoder === "function") ||
        (await av1EncodeSupported());
      if (supported) {
        // Posts `av1Result` and returns on success (the oversized .zmbc is
        // dropped — the rendition is what gets uploaded).
        const done = await encodeAndPostAv1(mod, data, budget, result.length, false);
        if (done) return;
        // Fall through: the .zmbc still gets offered (with the warning).
      } else {
        dbg("[encode-worker] AV1 encode unavailable in this browser");
      }
    }

    // Transfer every buffer to avoid copying back to the main thread.
    const transfers: ArrayBuffer[] = [result.buffer as ArrayBuffer];
    if (thumbgridBytes) transfers.push(thumbgridBytes.buffer as ArrayBuffer);
    if (posterBytes) transfers.push(posterBytes.buffer as ArrayBuffer);
    self.postMessage(
      {
        type: "result",
        zmbcBytes: result,
        thumbgridBytes,
        posterBytes,
        overBudget,
        budgetBytes: budget,
      },
      { transfer: transfers },
    );
  } catch (e: any) {
    console.error("[encode-worker] Encode failed:", e.message ?? String(e));
    self.postMessage({ type: "error", message: e.message ?? String(e) });
  } finally {
    (self as any).__encoding = false;
  }
};
