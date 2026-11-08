/**
 * Browser-side AV1 encoder: an AVI (ZMBV + PCM) → AV1 + Opus Matroska, with
 * no server-side encode.
 *
 * The upload page picks this rendition itself for a high-bitrate capture
 * (where a lossless `.zmbc` is sub-optimal), and as the replacement when the
 * `.zmbc` encode comes out over the served-size budget. Either way the wasm
 * encoder would have written a `.zmbc`; this runs instead:
 *
 *   AVI ──wasm `AviFrameSource`──► RGBA frames + per-frame PCM
 *        ├─► `VideoEncoder` (av01.…, WebCodecs) ─┐
 *        └─► resample 48 kHz ─► `AudioEncoder` (opus) ─┴─► `MkvWriter`
 *
 * Why WebCodecs and not a wasm AV1 encoder: libopus cannot compile to wasm32
 * (already true of the `.zmbc` Opus path, which is why `opus-encode.ts`
 * exists), and a wasm build of rav1e is one to two orders of magnitude slower
 * than native — minutes of CPU per minute of video. The browser's own encoder
 * is the only implementation that makes a browser-side AV1 encode practical.
 * The trade-off is coverage: AV1 *encode* via WebCodecs is not in every
 * browser today, so `av1EncodeSupported()` gates the feature and the page
 * keeps its `.zmbc` path everywhere else.
 *
 * Video can run on a pool of workers (`parallelism`): each owns a
 * `VideoEncoder` and takes whole GOPs, and since every GOP starts on a
 * keyframe no worker references another's frames. Audio stays on the calling
 * thread, which then muxes the timestamp-ordered chunks into one stream.
 *
 * Quality is rate-controlled: rav1e targets `AV1_BITRATE_KBPS` (3.8 Mbps) mean
 * and may bank a one-second reservoir, so any one-second span stays near
 * `AV1_MAX_BITRATE_KBPS` (7.6 Mbps). `AV1_QUANTIZER` (q96) is the worst quality
 * it may fall back to; the WebCodecs fallback still uses it as a constant
 * quantizer. The upload page
 * always uses the bundled wasm rav1e encoder (speed preset 6), because the
 * rendition is **10-bit 4:4:4** — WebCodecs cannot encode 10-bit AV1 in any
 * shipping browser, and rav1e can. 10-bit 4:4:4 High profile keeps single-pixel
 * chroma and the extra precision costs almost nothing, while removing the
 * 8-bit quantiser's banding.
 *
 * Chroma is a capability question, not a browser one: the WebCodecs path
 * remains as an 8-bit fallback for tests and callers that explicitly do not
 * pass a wasm factory, and the probe (`av1WebCodecs444Supported`) still reports
 * what it can do. An encoder that ignores quantizer mode would otherwise
 * default to a low bitrate, so the config carries a 6-bits-per-pixel target:
 * ignored when the quantizer is honoured, used as a ceiling when it is not.
 */
import {
  buildAv1CodecPrivate,
  buildOpusHead,
  MkvWriter,}

 from "zmbc-web-player-shared/mkv-writer";
import {
  extractAv1SequenceHeaderObu,
  parseAv1Obus,
  type Av1CodecInfo,}

 from "zmbc-web-player-shared/av1-codec";
import {
  clampOpusBitrateKbps,
  OPUS_SAMPLE_RATE,
  opusPreSkipFromDescription,
  Resampler,}

 from "./opus-encode";
import {
  padRgba,
  AV1_COLOR_SPACE,
  rgbaToI420,
  rgbaToI444,
  rgbaToI44410,
  type Av1PixelFormat,}

 from "./av1-frame";
import { dbg }
 from "./debug";

export { rgbaToI420, rgbaToI444, rgbaToI44410 }
;

/** Opus bitrate written into the rendition (matches the `.zmbc` default). */
export const AV1_OPUS_BITRATE_KBPS = 128;

/** One keyframe every two seconds: short enough that a seek re-reads little,
 *  long enough that the Cues index stays small. */
export const AV1_KEYFRAME_INTERVAL_SECS = 2;

/**
 * Worst-quality AV1 quantizer (0–255 qindex, lower is better) the rav1e rate
 * controller may fall back to; a constant quantizer on the WebCodecs path.
 * Equals the qindex libaom spends on average for CRF 25; libaom's canonical
 * CRF 25 ceiling is qindex 100, but its CQ mode varies q per frame and sits a
 * little below it.
 */
export const AV1_QUANTIZER = 96;

/**
 * Mean AV1 video bitrate the rate controller targets, kbps.
 *
 * With a target set, rav1e treats {@link AV1_QUANTIZER} as the worst quality
 * it may fall back to and spends the budget on better frames when the content
 * is easy.
 */
export const AV1_BITRATE_KBPS = 3800;

/** Peak AV1 video bitrate over the rate-control window, kbps. */
export const AV1_MAX_BITRATE_KBPS = 7600;

/**
 * Rate-control reservoir window, seconds. rav1e may bank `target × window`
 * bits, so a one-second window lets any one-second span reach the target plus
 * that bank — here 3.8 Mbps + 3.8 Mbit = 7.6 Mbps.
 */
export const AV1_RATE_CONTROL_WINDOW_SECS = 1;

/**
 * libaom CRF (0–63) alternative to {@link AV1_QUANTIZER}; kept for the quality
 * sweep and callers that prefer the libaom scale.
 */
export const AV1_CRF = 25;

/**
 * libaom CRF → AV1 qindex (0–255), which is what rav1e and WebCodecs take.
 *
 * Measured against libaom on this corpus (CRF 2→7, 6→21, 8→29, 16→59, 25→96,
 * 32→124); `4·crf − 4` is the linear fit through those points. rav1e's qindex
 * scale is the same 0–255.
 */
export function av1CrfToQuantizer(crf: number): number {
  if (!Number.isFinite(crf)) return 0;
  return Math.max(0, Math.min(255, Math.round(crf * 4 - 4)));
}

/**
 * Frames per AV1 keyframe for a framerate — the `keyframeEvery` the encode
 * loop requests and the GOP size the thumbgrid samples over. A single
 * definition so the grid's `gopCount` (and its sampling) match what the
 * encoder actually emits; guarded against the nonsense metadata
 * `Math.max(1, NaN)` would turn into an NaN keyframe interval.
 */
export function av1KeyframeEvery(
  fpsNum: number,
  fpsDen: number,
  keyframeIntervalSecs = AV1_KEYFRAME_INTERVAL_SECS,
): number {
  if (!Number.isFinite(fpsNum) || fpsNum <= 0 || !Number.isFinite(fpsDen) || fpsDen <= 0) {
    return 1;
  }

  return Math.max(1, Math.round(keyframeIntervalSecs * (fpsNum / fpsDen)));
}


/**
 * The rendition's keyframe count — the `gopCount` recorded in the catalog and
 * the cell-count basis for its thumbgrid. `ceil(frameCount / keyframeEvery)`.
 * 0 when the frame count is unknown.
 */
export function av1GopCount(
  frameCount: number,
  fpsNum: number,
  fpsDen: number,
  keyframeIntervalSecs = AV1_KEYFRAME_INTERVAL_SECS,
): number {
  if (!Number.isFinite(frameCount) || frameCount <= 0) return 0;
  return Math.ceil(frameCount / av1KeyframeEvery(fpsNum, fpsDen, keyframeIntervalSecs));
}


/**
 * Default number of AV1 video encode workers for the upload page.
 *
 * This is called from the page's own encode worker (`encode-worker.ts`), not
 * from the page's main thread: the calling thread is already decoding the AVI
 * and encoding Opus, and the page still has to paint progress and stay
 * responsive, so two cores are spoken for before the pool starts. A hardware
 * AV1 encoder does not scale across instances (cap 4: more workers only add
 * frame copies and memory); the software wasm encoder is one thread per
 * worker and scales with the cores, so it gets up to 6.
 */
export function av1WorkerCount(software = false): number {
  const cores = (globalThis as any).navigator?.hardwareConcurrency ?? 2;
  let count = Math.max(1, Math.min(software ? 6 : 4, Math.floor(cores) - 2));
  // Each software encoder keeps its own heap: never more than one per GiB of RAM.
  const gib = Number((globalThis as any).navigator?.deviceMemory);
  if (software && Number.isFinite(gib) && gib > 0) count = Math.min(count, Math.max(1, Math.floor(gib)));
  dbg(`[av1] hardwareConcurrency=${cores} -> ${count} ${software ? "software " : ""}encode worker(s)`);
  return count;}



/** One coded AV1 frame, as WebCodecs hands it back. */
interface Av1VideoChunk {
  data: Uint8Array;
  timestampUs: number;
  keyframe: boolean;}



/** A chunk from a pool worker, tagged with where it belongs in the stream. */
interface PooledChunk extends Av1VideoChunk {
  gop: number;
  seq: number;}



/**
 * The least frames a worker may hold before the decoder waits for it: enough
 * to keep the encoder busy across the parent's `postMessage` turns.
 */
const FRAMES_PER_WORKER = 4;

/**
 * Raw RGBA the pool may have queued across all workers (a 1080p frame is
 * 8 MB). Within it, a worker takes up to a whole GOP: frames arrive in order
 * and a GOP goes to one worker, so a window of a few frames would stall the
 * feed on that worker while the others sat idle — no parallelism at all.
 *
 * Kept small on purpose: a browser tab that runs out of memory is killed, and
 * the encode already holds the decoded source, the encoders' own heaps and the
 * coded output. 192 MiB, less where the browser says the device has little RAM
 * (`navigator.deviceMemory`, in GiB, not exposed by Firefox): 64 MiB per GiB.
 */
export function av1PoolQueueBytes(): number {
  const MIB = 1024 * 1024;
  const gib = Number((globalThis as any).navigator?.deviceMemory);
  if (!Number.isFinite(gib) || gib <= 0) return 192 * MIB;
  return Math.max(64, Math.min(192, Math.floor(gib * 64))) * MIB;
}

/**
 * How long a worker gets to create and configure its encoder. A cold hardware
 * encoder can take a second; past this it is treated as unavailable rather
 * than hanging the upload.
 */
const WORKER_READY_TIMEOUT_MS = 15_000;

/** One decoded AVI frame plus the PCM that belongs to its timeline span. */
export interface Av1Frame {
  /** width × height × 4, RGBA8888. */
  rgba: Uint8Array;
  /** Signed 16-bit LE, interleaved, at the AVI's own sample rate. */
  pcm: Uint8Array;
  ptsUs: number;
  index: number;
  keyframe: boolean;
  /**
   * Multi-file sources only. This frame's own size (default: the source's) and
   * duration (default: the source's fixed frame duration), and `segmentStart`
   * on the first frame of each file, which forces a keyframe so a GOP never
   * spans two video modes.
   */
  width?: number;
  height?: number;
  durationUs?: number;
  segmentStart?: boolean;}



/**
 * The video/audio source the encoder drives — implemented by the wasm
 * `AviFrameSource`, and by a plain object in tests.
 */
export interface Av1FrameSource {
  /** The largest mode's size (the track header size); frames may be smaller. */
  readonly width: number;
  readonly height: number;
  readonly fpsNum: number;
  readonly fpsDen: number;
  readonly hasAudio: boolean;
  readonly audioSampleRate: number;
  readonly audioChannels: number;
  nextFrame(): Av1Frame | null;
  free?(): void;
  /**
   * Encode every frame downscaled by an integer factor, so a capture that is
   * a 2×/3×/4× nearest-neighbour upscale is coded at its true size. Frames
   * then carry their own `width`/`height`.
   */
  setIntegerScale?(scale: number): void;
  /**
   * The smallest integer scale any keyframe of the source exposes
   * (`0` = native), reporting frames scanned through `onFrames`. Consumes the
   * source: it decodes the whole stream.
   */
  scanIntegerScale?(onFrames?: (scanned: number) => void): number;}



/** The WebCodecs globals, injectable so the driver is testable off-browser. */
export interface Av1CodecEnv {
  VideoEncoder: any;
  VideoFrame: any;
  AudioEncoder: any;
  AudioData: any;}



export interface Av1EncodeProgress {
  phase: "video" | "audio" | "mux";
  /** 0…1 within the phase. */
  fraction: number;}



/** One packet returned by the wasm rav1e encoder. */
export interface WasmAv1Packet {
  data: Uint8Array;
  /** 0-based frame number within the GOP. */
  inputFrameno: number;
  keyframe: boolean;}



/** One wasm-encoded GOP. The first pushed frame is its keyframe. */
export interface WasmAv1Gop {
  /** Three full-size 10-bit planes (0–1023). */
  pushI444(y: Uint16Array, u: Uint16Array, v: Uint16Array): WasmAv1Packet[];
  finish(): WasmAv1Packet[];
  free?(): void;}



/** Creates a wasm AV1 GOP encoder (the `Av1GopEncoder` wasm export). */
export interface WasmAv1Factory {
  create(
    width: number,
    height: number,
    fpsNum: number,
    fpsDen: number,
    quantizer: number,
    bitrateBps: number,
    reservoirFrames: number,
  ): WasmAv1Gop;}



export interface Av1MkvResult {
  bytes: Uint8Array;
  width: number;
  height: number;
  durationMs: number;
  /** The per-frame AV1 quantizer requested from the encoder (0–255 qindex). */
  quantizer: number;
  /** The delivery CRF the quantizer was derived from (0–63). */
  crf: number;
  /** `true` when the audio track was written. */
  hasAudio: boolean;
  /** 4:2:0 fallback (no 4:4:4 encoder and no wasm AV1): single-pixel chroma
   *  detail is not preserved. */
  chroma420: boolean;}



/** The browser cannot encode AV1 (or has no WebCodecs at all). */
export class Av1UnsupportedError extends Error {
  constructor(reason: string) {
    super(reason);
    this.name = "Av1UnsupportedError";
  }
}



/** How long the profile probe waits for one encoded frame. */
const PROFILE_PROBE_TIMEOUT_MS = 3_000;

/**
 * The AV1 profile of the stream this encoder actually produces for `config`.
 *
 * `isConfigSupported` is a promise the encoder does not always keep: Firefox
 * accepts the High-profile 4:4:4 config and then emits a Main-profile 4:2:0
 * stream, so asking is not evidence. Encoding one frame and reading the
 * sequence header it returned is — that header is the truth the `av1C` record
 * and every decoder will be built from.
 *
 * `null` when no usable sequence header arrived (an error, an encoder that
 * emits nothing, or the timeout).
 */
async function encodedProfile(e: Av1CodecEnv, config: any): Promise<number | null> {
  return await new Promise<number | null>((resolve) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let encoder: any = null;
    const finish = (value: number | null) => {
      if (settled) return;
      settled = true;
      if (timer !== null) clearTimeout(timer);
      try {
        encoder?.close?.();
      } catch {
        // Closing a failed encoder may throw; the answer is already decided.
      }
      resolve(value);
    };
    timer = setTimeout(() => finish(null), PROFILE_PROBE_TIMEOUT_MS);
    try {
      encoder = new e.VideoEncoder({
        output: (chunk: any) => {
          const data = new Uint8Array(chunk.byteLength);
          chunk.copyTo(data);
          // The keyframe's first OBU carries the sequence header.
          const info = parseAv1Obus(data);
          if (info) finish(info.profile);
        },
        error: () => finish(null),
      });
      encoder.configure(config);
      const { width, height } = config;
      const frame = new e.VideoFrame(new Uint8Array(width * height * 3), {
        format: "I444",
        codedWidth: width,
        codedHeight: height,
        timestamp: 0,
        colorSpace: AV1_COLOR_SPACE,
      });
      encoder.encode(frame, { keyFrame: true });
      frame.close?.();
      // An encoder that accepted the frame but says nothing more is not 4:4:4.
      Promise.resolve(encoder.flush?.())
        .then(() => finish(null))
        .catch(() => finish(null));
    } catch {
      finish(null);
    }
  });
}

/**
 * Whether this browser's WebCodecs AV1 encoder can produce 4:4:4 frames
 * (High profile) — the profile the pipeline prefers, because it keeps
 * single-pixel chroma. Probed with the same config `pickAv1VideoConfig` would
 * hand the encoder, and then **verified**: the encoder has to return a
 * High-profile sequence header, because some builds (Firefox) accept the
 * 4:4:4 config and encode 4:2:0 anyway. A `true` here means the 4:4:4 path
 * will actually be taken; `false` means the upload page should encode with the
 * wasm encoder.
 *
 * A browser without WebCodecs video encoding at all reports `false` too.
 */
export async function av1WebCodecs444Supported(env?: Partial<Av1CodecEnv>): Promise<boolean> {
  const e = codecEnv(env);
  if (!e.VideoEncoder || !e.VideoFrame) return false;
  const config = {
    codec: av1CodecForSize(320, 240, 1),
    width: 320,
    height: 240,
    framerate: 30,
    latencyMode: "quality" as const,
    bitrateMode: "quantizer" as const,
    bitrate: 4_000_000,
  };
  try {
    if ((await e.VideoEncoder.isConfigSupported(config))?.supported !== true) return false;
  } catch {
    return false;
  }
  const profile = await encodedProfile(e, config);
  dbg(`[av1] WebCodecs 4:4:4 probe: encoder emitted profile ${profile}`);
  return profile === 1;
}

/**
 * Whether the bundled wasm AV1 encoder can run here. Its video encode needs no
 * WebCodecs video encoder — rav1e runs in wasm — but the rendition's audio
 * track is Opus through WebCodecs `AudioEncoder`, so that must be available.
 */
export async function av1WasmEncodeSupported(env?: Partial<Av1CodecEnv>): Promise<boolean> {
  const e = codecEnv(env);
  if (!e.AudioEncoder || !e.AudioData) return false;
  try {
    const audio = await e.AudioEncoder.isConfigSupported({
      codec: "opus",
      sampleRate: OPUS_SAMPLE_RATE,
      numberOfChannels: 2,
      bitrate: AV1_OPUS_BITRATE_KBPS * 1000,
    });
    return audio?.supported === true;
  } catch {
    return false;
  }
}

/** Feature check the upload page uses before offering the AV1 rendition. */
export async function av1EncodeSupported(env?: Partial<Av1CodecEnv>): Promise<boolean> {
  const e = codecEnv(env);
  if (!e.VideoEncoder || !e.VideoFrame || !e.AudioEncoder || !e.AudioData) return false;
  try {
    const picked = await pickAv1VideoConfig(e.VideoEncoder, 320, 240, 30);
    if (!picked) return false;
    const { width, height }
 = picked.config;
    // The encoder must also accept the pixel format the pipeline feeds it.
    const chroma = ((width + 1) >> 1) * ((height + 1) >> 1);
    const bytes = picked.pixelFormat === "I444" ? width * height * 3 : width * height + 2 * chroma;
    const probe = new e.VideoFrame(new Uint8Array(bytes), {
      format: picked.pixelFormat,
      codedWidth: width,
      codedHeight: height,
      timestamp: 0,
    }
);
    probe.close?.();
    const audio = await e.AudioEncoder.isConfigSupported({
      codec: "opus",
      sampleRate: OPUS_SAMPLE_RATE,
      numberOfChannels: 2,
      bitrate: AV1_OPUS_BITRATE_KBPS * 1000,
    }
);
    return audio?.supported === true;
  }
 catch {
    return false;
  }
}



/**
 * The AV1 codec string for a rendition of this size.
 *
 * Levels bound sample rate and picture size; a level under the stream's is a
 * configuration a decoder may refuse, so this rounds up. The muxed `av1C`
 * carries the *encoder's* actual level (read back from the sequence header),
 * so this value only has to be permissive enough to encode.
 *
 * Profile 1 (High) is 4:4:4 and keeps single-pixel chroma; profile 0 (Main)
 * is 4:2:0, the fallback for an encoder with no 4:4:4 support. The wasm path
 * passes 10 (High profile still; 10-bit is a bit-depth flag, not a profile).
 */
export function av1CodecForSize(
  width: number,
  height: number,
  profile: 0 | 1 = 1,
  bitDepth: 8 | 10 = 8,
): string {
  const pixels = width * height;
  let level = 13; // 5.1 — larger than any capture the platform serves
  if (pixels <= 320 * 240) level = 1; // 2.1
  else if (pixels <= 640 * 480) level = 5; // 3.1
  else if (pixels <= 1280 * 720) level = 8; // 4.0
  else if (pixels <= 1920 * 1080) level = 9; // 4.1
  return `av01.${profile}.${String(level).padStart(2, "0")}M.${String(bitDepth).padStart(2, "0")}`;}



interface Av1VideoConfig {
  config: {
    codec: string;
    width: number;
    height: number;
    framerate: number;
    latencyMode: "quality";
    bitrateMode: "quantizer";
    bitrate: number;
  }
;
  pixelFormat: Av1PixelFormat;}



/**
 * Pick the best encoder configuration this browser supports: 4:4:4 High
 * first, then 4:2:0 Main. 4:2:0 needs even coded dimensions, so its config
 * pads odd captures by one pixel.
 */
async function pickAv1VideoConfig(
  videoEncoder: any,
  sourceWidth: number,
  sourceHeight: number,
  framerate: number,
  levelSize: { width: number; height: number }
 = { width: sourceWidth, height: sourceHeight }
,
): Promise<Av1VideoConfig | null> {
  const evenWidth = sourceWidth + (sourceWidth & 1);
  const evenHeight = sourceHeight + (sourceHeight & 1);
  const candidates = [
    { profile: 1 as const, pixelFormat: "I444" as const, width: sourceWidth, height: sourceHeight }
,
    { profile: 0 as const, pixelFormat: "I420" as const, width: evenWidth, height: evenHeight }
,
  ];
  for (const candidate of candidates) {
    // An encoder that ignores `bitrateMode: "quantizer"` falls back to a low
    // default bitrate, but honors `bitrate` even in that mode. Chrome ignores
    // `bitrate` in quantizer mode. 6 bits per pixel per frame matches the
    // delivery output on real captures (~29 Mbps at 320×200/70 fps, measured),
    // clamped so tiny test sources still get a usable target and huge ones
    // cannot balloon.
    const bitrate = Math.round(
      Math.max(4_000_000, Math.min(100_000_000, candidate.width * candidate.height * framerate * 6)),
    );
    const config = {
      // The level covers the largest mode of a multi-file source, so every
      // GOP's sequence header (and the muxed `av1C`) is valid for all of them.
      codec: av1CodecForSize(
        Math.max(candidate.width, levelSize.width),
        Math.max(candidate.height, levelSize.height),
        candidate.profile,
      ),
      width: candidate.width,
      height: candidate.height,
      framerate,
      latencyMode: "quality" as const,
      bitrateMode: "quantizer" as const,
      bitrate,
    }
;
    try {
      if ((await videoEncoder.isConfigSupported(config))?.supported) {
        return { config, pixelFormat: candidate.pixelFormat }
;
      }

    }
 catch {
      // Try the next profile.
    }

  }

  return null;}



export interface EncodeAv1Options {
  source: Av1FrameSource;
  /** Frame count from `probe_avi_details`; drives duration and progress. */
  frameCount: number;
  opusBitrateKbps?: number;
  keyframeIntervalSecs?: number;
  onProgress?: (progress: Av1EncodeProgress) => void;
  /**
   * Called for each encoded keyframe, in order, with its 0-based ordinal and
   * source-resolution RGBA. Drives the AV1 thumbgrid capture so the grid needs
   * no second pass/decode. Keyframe
   * ordinals are `frameIndex / keyframeEvery`, matching `av1GopCount`.
   */
  onKeyframe?: (gopIndex: number, rgba: Uint8Array, width: number, height: number) => void;
  /**
   * Video encode workers to run in parallel. Each takes whole GOPs, so its
   * encoder never references another worker's frames. 1 (default) encodes on
   * the calling thread.
   */
  parallelism?: number;
  /** Per-frame AV1 quantizer (0–255, AV1 qindex); defaults to {@link AV1_QUANTIZER}. */
  quantizer?: number;
  /** Delivery CRF (0–63, libaom scale); overrides {@link AV1_QUANTIZER} when set. */
  crf?: number;
  /**
   * Encode video with the bundled wasm rav1e encoder instead of WebCodecs.
   * Used when the browser's WebCodecs AV1 encoder cannot do 4:4:4 (so its
   * output would lose single-pixel chroma); the wasm path is 4:4:4 and
   * single-threaded. Audio still uses WebCodecs Opus.
   */
  wasmAv1?: WasmAv1Factory;
  env?: Partial<Av1CodecEnv>;}



/** One worker and the bookkeeping the pool keeps for it. */
interface PoolSlot {
  worker: Worker;
  /** The worker created and configured its encoder. */
  ready: boolean;
  /** Dropped (handshake failure, timeout, or closed). */
  dead: boolean;
  /** Chunks it emitted, in its own decode order. */
  chunks: PooledChunk[];
  /** Frames posted but not yet queued into its encoder. */
  inFlight: number;
  /** Parents waiting for `inFlight` to drop. */
  waiters: Array<() => void>;}



/**
 * A pool of AV1 encode workers, each owning one WebCodecs `VideoEncoder`.
 *
 * GOPs are handed out round-robin, so workers encode concurrently while the
 * single decoder feeds them in source order. Every GOP starts on a keyframe:
 * no worker's stream references another's frames. Each returned chunk carries
 * its GOP and intra-GOP emission index, which restores the single-encoder
 * order (and preserves any reordering the encoder itself did).
 *
 * Frame buffers are transferred, not copied, and each worker holds at most
 * a bounded number of them (`av1PoolQueueBytes`), so a multi-hundred-megabyte capture cannot
 * pile up RGBA frames in memory.
 *
 * A worker is only trusted once it has created and configured its encoder:
 * `start()` waits for that handshake and returns null when fewer than two
 * workers come up. That is the single-encoder fallback — a browser without a
 * worker-safe `VideoEncoder`, a CSP that blocks module workers, and a
 * hardware AV1 encoder that refuses a second instance all land there, before
 * a single frame has been consumed.
 */
class Av1WorkerPool {
  private readonly slots: PoolSlot[] = [];
  /** Slots that completed the handshake; GOP → slot is modulo its length. */
  private live: PoolSlot[] = [];
  private error: unknown = null;
  private chunkCount = 0;
  private started = false;
  private done = 0;
  private flushed: (() => void) | null = null;
  private settleStart: (() => void) | null = null;
  private startTimer: ReturnType<typeof setTimeout> | null = null;

  private constructor(
    count: number,
    config: any,
    pixelFormat: Av1PixelFormat,
    quantizer: number,
    private readonly frameCount: number,
    private readonly onProgress?: (progress: Av1EncodeProgress) => void,
    wasm?: { fpsNum: number; fpsDen: number; bitrateBps: number; reservoirFrames: number },
  ) {
    for (let index = 0; index < count; index++) {
      const worker = new Worker(new URL("./av1-encode-worker.ts", import.meta.url), {
        type: "module",
      }
);
      const slot: PoolSlot = { worker, ready: false, dead: false, chunks: [], inFlight: 0, waiters: [] }
;
      worker.onmessage = (event: MessageEvent) => this.handle(slot, event.data);
      worker.onerror = (event: ErrorEvent) => {
        this.slotFailed(slot, event.message || "AV1 encode worker failed");
      }
;
      this.slots.push(slot);
      worker.postMessage({ type: "start", config, pixelFormat, quantizer, wasm: wasm !== undefined, ...wasm }
);
    }

  }


  /**
   * Build the pool and wait for every worker's encoder to be configured.
   * `null` means "encode on the calling thread": no workers, workers that
   * never came up, or fewer than two of them.
   */
  static async start(
    count: number,
    config: any,
    pixelFormat: Av1PixelFormat,
    quantizer: number,
    frameCount: number,
    onProgress?: (progress: Av1EncodeProgress) => void,
    /** Encode with the wasm rav1e module in each worker instead of WebCodecs. */
    wasm?: { fpsNum: number; fpsDen: number; bitrateBps: number; reservoirFrames: number },
  ): Promise<Av1WorkerPool | null> {
    if (count < 2) return null;
    let pool: Av1WorkerPool;
    try {
      pool = new Av1WorkerPool(count, config, pixelFormat, quantizer, frameCount, onProgress, wasm);
    }
 catch (error) {
      // No module workers, or a CSP that blocks them.
      console.warn("[av1] cannot create encode workers; using one thread:", error);
      return null;
    }

    if (!(await pool.waitReady())) {
      const reason = pool.error === null ? "" : `: ${String(pool.error)}`;
      console.warn(
        `[av1] parallel encode unavailable (${pool.live.length}/${count} workers ready${reason}); using one thread`,
      );
      pool.close();
      return null;
    }

    dbg(`[av1] parallel encode with ${pool.live.length} worker(s)`);
    return pool;
  }


  private async waitReady(): Promise<boolean> {
    if (!this.slots.every((slot) => slot.ready || slot.dead)) {
      await new Promise<void>((resolve) => {
        this.settleStart = resolve;
        this.startTimer = setTimeout(() => {
          for (const slot of this.slots) if (!slot.ready) this.markDead(slot);
          this.finishStart();
        }
, WORKER_READY_TIMEOUT_MS);
      }
);
    }

    this.live = this.slots.filter((slot) => slot.ready && !slot.dead);
    this.started = true;
    return this.live.length >= 2 && !this.error;
  }


  async encode(
    rgba: Uint8Array,
    timestampUs: number,
    durationUs: number,
    keyFrame: boolean,
    gopIndex: number,
    mode?: { config: any; pixelFormat: Av1PixelFormat }
,
  ): Promise<void> {
    const slot = this.live[gopIndex % this.live.length];
    const window = this.windowFor(rgba.byteLength);
    while (slot.inFlight >= window && !this.error && !slot.dead) {
      await new Promise<void>((resolve) => slot.waiters.push(resolve));
    }

    this.throwIfFailed();
    slot.inFlight++;
    slot.worker.postMessage(
      { type: "frame", rgba, timestampUs, durationUs, keyFrame, gopIndex, ...mode }
,
      [rgba.buffer as ArrayBuffer],
    );
  }


  /** Frames per GOP; set by the driver so a worker can take a whole GOP. */
  gopFrames = FRAMES_PER_WORKER;

  /** Frames one worker may hold: a whole GOP, within the pool's byte budget. */
  private windowFor(frameBytes: number): number {
    const share = av1PoolQueueBytes() / Math.max(1, this.live.length) / Math.max(1, frameBytes);
    return Math.max(FRAMES_PER_WORKER, Math.min(this.gopFrames, Math.floor(share)));
  }

  /** The whole stream: GOP order, then each GOP's own emission order. */
  orderedChunks(): Av1VideoChunk[] {
    return this.live
      .flatMap((slot) => slot.chunks)
      .sort((a, b) => a.gop - b.gop || a.seq - b.seq);
  }


  async flush(): Promise<void> {
    this.throwIfFailed();
    if (this.live.length === 0) return;
    await new Promise<void>((resolve) => {
      this.flushed = resolve;
      for (const slot of this.live) slot.worker.postMessage({ type: "flush" }
);
    }
);
    this.throwIfFailed();
  }


  /** Workers that completed the handshake (≥2 when the pool is in use). */
  get workerCount(): number {
    return this.live.length;
  }


  close(): void {
    for (const slot of this.slots) this.markDead(slot);
  }


  private handle(slot: PoolSlot, msg: any): void {
    switch (msg?.type) {
      case "ready":
        slot.ready = true;
        this.maybeFinishStart();
        return;
      case "chunk":
        if (slot.dead) return;
        slot.chunks.push({
          data: msg.data,
          timestampUs: msg.timestampUs,
          keyframe: msg.keyframe,
          gop: msg.gop,
          seq: msg.seq,
        }
);
        if (++this.chunkCount % 8 === 0) {
          this.onProgress?.({
            phase: "video",
            fraction: Math.min(1, this.chunkCount / this.frameCount),
          }
);
        }

        return;
      case "ack":
        if (slot.inFlight > 0) slot.inFlight--;
        slot.waiters.shift()?.();
        return;
      case "done":
        if (++this.done >= this.live.length) this.flushed?.();
        return;
      case "error":
        this.slotFailed(slot, msg.message);
        return;
    }

  }


  /**
   * A worker that cannot encode. During the handshake it is dropped and the
   * pool carries on with the rest; once encoding has started its chunks are
   * missing from the stream, so the whole encode fails.
   */
  private slotFailed(slot: PoolSlot, reason: unknown): void {
    if (this.started) {
      this.fail(reason);
      return;
    }

    console.warn("[av1] encode worker failed during startup:", reason);
    this.markDead(slot);
    this.maybeFinishStart();
  }


  private markDead(slot: PoolSlot): void {
    if (slot.dead) return;
    slot.dead = true;
    slot.worker.terminate();
    while (slot.waiters.length) slot.waiters.pop()?.();
  }


  private maybeFinishStart(): void {
    if (this.slots.every((slot) => slot.ready || slot.dead)) this.finishStart();
  }


  private finishStart(): void {
    if (!this.settleStart) return;
    const resolve = this.settleStart;
    this.settleStart = null;
    if (this.startTimer !== null) {
      clearTimeout(this.startTimer);
      this.startTimer = null;
    }

    resolve();
  }


  private fail(reason: unknown): void {
    if (!this.error) this.error = reason;
    this.flushed?.();
    for (const slot of this.slots) {
      while (slot.waiters.length) slot.waiters.pop()?.();
    }

  }


  private throwIfFailed(): void {
    if (this.error) throw new Error(`AV1 video encode failed: ${message(this.error)}`);
  }
}



/**
 * Encode the whole source into an AV1 + Opus Matroska.
 *
 * Video and audio are encoded independently and muxed at the end. That costs
 * the memory of the coded chunks and buys something
 * worth more: cluster layout is decided from complete timestamp-sorted data,
 * so an Opus packet that starts before a keyframe still lands in the right
 * cluster instead of racing the video encode's progress.
 */
export async function encodeAv1Mkv(options: EncodeAv1Options): Promise<Av1MkvResult> {
  const env = codecEnv(options.env);
  const source = options.source;
  // Refuse nonsense metadata explicitly rather than letting the config fail
  // with a message that tells nobody what actually went wrong.
  if (!Number.isFinite(source.fpsNum) || source.fpsNum <= 0 || !Number.isFinite(source.fpsDen) || source.fpsDen <= 0) {
    throw new Error(`invalid AVI framerate from the frame source: ${source.fpsNum}/${source.fpsDen}`);
  }

  if (!Number.isFinite(options.frameCount) || options.frameCount <= 0) {
    throw new Error(`invalid frame count from the AVI probe: ${options.frameCount}`);
  }

  const fpsNum = source.fpsNum;
  const fpsDen = source.fpsDen;
  const frameDurationUs = (1e6 * fpsDen) / fpsNum;
  let durationUs = options.frameCount * frameDurationUs;

  const audioBitrate = clampOpusBitrateKbps(
    options.opusBitrateKbps ?? AV1_OPUS_BITRATE_KBPS,
  ) * 1000;
  const keyframeEvery = av1KeyframeEvery(fpsNum, fpsDen, options.keyframeIntervalSecs);

  const wasmAv1 = options.wasmAv1;
  if (!wasmAv1 && (!env.VideoEncoder || !env.VideoFrame)) {
    throw new Av1UnsupportedError("this browser has no WebCodecs AV1 encoder");
  }

  if (!env.AudioEncoder || !env.AudioData) {
    throw new Av1UnsupportedError("this browser has no WebCodecs audio encoder");
  }


  // ── Video ────────────────────────────────────────────────────────────────
  const videoChunks: Av1VideoChunk[] = [];
  let videoError: unknown = null;
  let videoEncoder: any = null;
  let wasmGop: WasmAv1Gop | null = null;
  let wasmGopFrames: Array<{ timestampUs: number; durationUs: number }
> = [];

  // 10-bit 4:4:4 High profile: the wasm rav1e path's delivery format.
  const wasmMode = (w: number, h: number): Av1VideoConfig => ({
    config: {
      codec: av1CodecForSize(w, h, 1, 10),
      width: w,
      height: h,
      framerate: fpsNum / fpsDen,
      latencyMode: "quality",
      bitrateMode: "quantizer",
      bitrate: 0,
    }
,
    pixelFormat: "I444",
  }
);

  const picked = wasmAv1
    ? wasmMode(source.width, source.height)
    : await pickAv1VideoConfig(
        env.VideoEncoder,
        source.width,
        source.height,
        fpsNum / fpsDen,
      );
  if (!picked) {
    throw new Av1UnsupportedError(
      `this browser cannot encode AV1 at ${source.width}×${source.height}`,
    );
  }

  const { config, pixelFormat }
 = picked;
  const { width, height }
 = config;
  // Video modes seen so far, by source size. The first (largest) fixes the
  // profile; a smaller mode the browser would only encode in another profile
  // cannot share the stream's `av1C`.
  const modes = new Map<string, Av1VideoConfig>([[`${source.width}x${source.height}`, picked]]);
  const modeFor = async (w: number, h: number): Promise<Av1VideoConfig> => {
    if (wasmAv1) return wasmMode(w, h);
    const key = `${w}x${h}`;
    let mode = modes.get(key);
    if (!mode) {
      const next = await pickAv1VideoConfig(env.VideoEncoder, w, h, fpsNum / fpsDen, {
        width: source.width,
        height: source.height,
      }
);
      if (!next || next.pixelFormat !== pixelFormat) {
        throw new Av1UnsupportedError(`this browser cannot encode AV1 at ${w}×${h} in the stream's format`);
      }

      mode = next;
      modes.set(key, mode);
    }

    return mode;
  }
;
  let currentMode = `${source.width}x${source.height}`;
  const crf = Math.max(0, Math.min(63, Math.round(options.crf ?? AV1_CRF)));
  const quantizer = options.quantizer !== undefined
    ? Math.max(0, Math.min(255, Math.round(options.quantizer)))
    : options.crf !== undefined
      ? av1CrfToQuantizer(crf)
      : AV1_QUANTIZER;
  // rav1e's rate control: target the mean, bank a one-second reservoir so the
  // peak over any one-second span stays near AV1_MAX_BITRATE_KBPS.
  const bitrateBps = AV1_BITRATE_KBPS * 1000;
  // rav1e requires a reservoir of at least 12 frames.
  const reservoirFrames = Math.min(
    131_072,
    Math.max(12, Math.round((fpsNum / fpsDen) * AV1_RATE_CONTROL_WINDOW_SECS)),
  );
  // Largest mode actually coded. A source that put its frames on an integer
  // scale makes the track *that* size, not the capture size: a 2× capture of
  // a 320×200 game is a 320×200 rendition, not a 320×200 picture in a
  // 640×400 frame.
  let trackWidth = 0;
  let trackHeight = 0;

  const emitWasmPackets = (packets: WasmAv1Packet[]) => {
    for (const packet of packets) {
      const meta = wasmGopFrames[packet.inputFrameno];
      if (!meta) {
        throw new Error(`wasm AV1 packet for unknown frame ${packet.inputFrameno}`);
      }

      videoChunks.push({
        data: packet.data,
        timestampUs: meta.timestampUs,
        keyframe: packet.keyframe,
      }
);
    }

  }
;
  const finishWasmGop = () => {
    if (!wasmGop) return;
    emitWasmPackets(wasmGop.finish());
    wasmGop.free?.();
    wasmGop = null;
    wasmGopFrames = [];
  }
;

  let pool: Av1WorkerPool | null = null;
  const parallelism = Math.max(
    1,
    Math.min(
      Math.floor(options.parallelism ?? 1),
      Math.ceil(options.frameCount / keyframeEvery),
    ),
  );
  if (parallelism > 1 && typeof Worker !== "undefined") {
    // Joins workers that report they cannot encode (no `VideoEncoder` in a
    // worker, a hardware encoder with a single instance, a blocked module
    // worker) *before* any frame is consumed, so the fallback loses nothing.
    pool = await Av1WorkerPool.start(
      parallelism,
      config,
      pixelFormat,
      quantizer,
      options.frameCount,
      options.onProgress,
      wasmAv1 ? { fpsNum, fpsDen, bitrateBps, reservoirFrames } : undefined,
    );
    if (pool) pool.gopFrames = keyframeEvery;
  }

  if (!pool && !wasmAv1) {
    videoEncoder = new env.VideoEncoder({
      output: (chunk: any) => {
        const data = new Uint8Array(chunk.byteLength);
        chunk.copyTo(data);
        videoChunks.push({
          data,
          timestampUs: Number(chunk.timestamp),
          keyframe: chunk.type === "key",
        }
);
      }
,
      error: (error: unknown) => {
        videoError = error;
      }
,
    }
);
    videoEncoder.configure(config);
  }


  // ── Audio (collected in the same pass, fed to its own encoder) ───────────
  // Capture the source's own facts before the loop: `free()` at the end of the
  // try block detaches the wasm object, and the mux section still needs them.
  const audioChannels = source.audioChannels;
  const hasAudio = source.hasAudio && audioChannels > 0;
  const audioChunks: Array<{ data: Uint8Array; timestampUs: number }> = [];
  let audioError: unknown = null;
  let audioPreSkip = 0;
  let audioEncoder: any = null;
  let resampler: Resampler | null = null;
  let audioTimestampUs = 0;
  let audioSamples = 0;
  if (hasAudio) {
    audioEncoder = new env.AudioEncoder({
      output: (chunk: any, metadata?: any) => {
        const data = new Uint8Array(chunk.byteLength);
        chunk.copyTo(data);
        audioChunks.push({ data, timestampUs: Number(chunk.timestamp) });
        if (audioPreSkip === 0 && metadata?.decoderConfig?.description) {
          audioPreSkip = opusPreSkipFromDescription(metadata.decoderConfig.description);
        }
      },
      error: (error: unknown) => {
        audioError = error;
      },
    });
    audioEncoder.configure({
      codec: "opus",
      sampleRate: OPUS_SAMPLE_RATE,
      numberOfChannels: audioChannels,
      bitrate: audioBitrate,
    });
    if (source.audioSampleRate !== OPUS_SAMPLE_RATE) {
      resampler = new Resampler(source.audioSampleRate, OPUS_SAMPLE_RATE, audioChannels);
    }
  }

  let decodeMs = 0;
  let feedMs = 0;
  let keyMs = 0;
  let audioMs = 0;
  try {
    let index = 0;
    // Frames since the last keyframe, and keyframes so far (the GOP ordinal).
    // A multi-file source can change frame rate, so the interval is per frame.
    let sinceKey = Number.POSITIVE_INFINITY;
    let gopIndex = -1;
    let totalUs = 0;
    for (;;) {
      const decodeStart = performance.now();
      const frame = source.nextFrame();
      decodeMs += performance.now() - decodeStart;
      if (!frame) break;
      index++;

      const frameW = frame.width ?? source.width;
      const frameH = frame.height ?? source.height;
      const frameUs = frame.durationUs ?? frameDurationUs;
      totalUs += frameUs;
      const every = frame.durationUs
        ? av1KeyframeEvery(1e6, frame.durationUs, options.keyframeIntervalSecs)
        : keyframeEvery;
      // A new file starts a GOP: one never spans two video modes.
      const isKeyframe = frame.segmentStart === true || sinceKey >= every;
      sinceKey = isKeyframe ? 1 : sinceKey + 1;
      if (isKeyframe) gopIndex++;

      // Hand the keyframe to the thumbgrid capture before its buffer is
      // transferred to a worker — the grid is built from the source RGBA,
      // not a second pass.
      if (isKeyframe && options.onKeyframe) {
        const keyStart = performance.now();
        options.onKeyframe(gopIndex, frame.rgba, frameW, frameH);
        keyMs += performance.now() - keyStart;
      }

      // A mode only changes at a keyframe (`segmentStart` forces one).
      const mode = await modeFor(frameW, frameH);
      const modeKey = `${frameW}x${frameH}`;
      const modeChanged = modeKey !== currentMode;
      if (modeChanged) currentMode = modeKey;
      const { width: codedW, height: codedH } = mode.config;
      if (codedW * codedH > trackWidth * trackHeight) {
        trackWidth = codedW;
        trackHeight = codedH;
      }

      // 4:2:0 needs even coded dimensions; 4:4:4 uses the source size.
      const rgba = codedW === frameW && codedH === frameH
        ? frame.rgba
        : padRgba(frame.rgba, frameW, frameH, codedW, codedH);

      if (pool) {
        const feedStart = performance.now();
        await pool.encode(
          rgba,
          Math.round(frame.ptsUs),
          Math.round(frameUs),
          isKeyframe,
          gopIndex,
          // Every keyframe carries its mode, not just a change: GOPs go round-robin,
          // so the worker taking this one may last have encoded another size. A
          // worker reconfigures only when the size really differs.
          isKeyframe ? { config: mode.config, pixelFormat: mode.pixelFormat } : undefined,
        );
        feedMs += performance.now() - feedStart;
      } else if (wasmAv1) {
        if (isKeyframe) {
          finishWasmGop();
          wasmGop = wasmAv1.create(codedW, codedH, fpsNum, fpsDen, quantizer, bitrateBps, reservoirFrames);
        }
        const i444 = rgbaToI44410(rgba, codedW, codedH);
        const plane = codedW * codedH;
        wasmGopFrames.push({
          timestampUs: Math.round(frame.ptsUs),
          durationUs: Math.round(frameUs),
        });
        emitWasmPackets(
          wasmGop!.pushI444(
            i444.subarray(0, plane),
            i444.subarray(plane, plane * 2),
            i444.subarray(plane * 2),
          ),
        );
      } else {
        // The encoder's control queue is ordered, so frames already queued
        // still use the old config.
        if (modeChanged) videoEncoder.configure(mode.config);
        const planes = mode.pixelFormat === "I444"
          ? rgbaToI444(rgba, codedW, codedH)
          : rgbaToI420(rgba, codedW, codedH);
        const videoFrame = new env.VideoFrame(planes, {
          format: mode.pixelFormat,
          codedWidth: codedW,
          codedHeight: codedH,
          timestamp: Math.round(frame.ptsUs),
          duration: Math.round(frameUs),
          colorSpace: AV1_COLOR_SPACE,
        });
        videoEncoder.encode(videoFrame, {
          keyFrame: isKeyframe,
          av1: { quantizer },
        });
        videoFrame.close();
      }

      if (audioEncoder) {
        const audioStart = performance.now();
        const pcm = resampler
          ? resampler.process(toInt16(frame.pcm))
          : toInt16(frame.pcm);
        const frames = Math.floor(pcm.length / audioChannels);
        if (frames > 0) {
          const audioData = new env.AudioData({
            format: "s16",
            sampleRate: OPUS_SAMPLE_RATE,
            numberOfFrames: frames,
            numberOfChannels: audioChannels,
            timestamp: Math.round(audioTimestampUs),
            data: pcm,
          });
          audioEncoder.encode(audioData);
          audioData.close();
          audioTimestampUs += (frames * 1e6) / OPUS_SAMPLE_RATE;
          audioSamples += frames;
        }
        audioMs += performance.now() - audioStart;
      }

      if (videoError) throw new Error(`AV1 video encode failed: ${message(videoError)}`);
      if (audioError) throw new Error(`Opus encode failed: ${message(audioError)}`);
      // With a pool the workers report progress as they emit chunks; on this
      // thread there is no such signal, so report what has been fed in.
      if (!pool) {
        // Let the encoder drain so the UI thread is not flooded with frames.
        // A macrotask, not a microtask: the encoder's output callbacks are
        // tasks, so yielding only microtasks would spin here forever.
        if (videoEncoder) while (videoEncoder.encodeQueueSize > 8) await yieldToEventLoop();
        else if (index % 8 === 0) await yieldToEventLoop();
        if (options.frameCount > 0 && index % 15 === 0) {
          options.onProgress?.({ phase: "video", fraction: Math.min(1, index / options.frameCount) });
        }
      }
    }

    // Multi-file sources know their true length only now.
    durationUs = totalUs;
    if (pool) await pool.flush();
    else if (wasmAv1) finishWasmGop();
    else await videoEncoder.flush();
    if (audioEncoder) {
      await audioEncoder.flush();
      // The Opus encoder may hold a final partial packet; `flush()` emits it.
    }
    if (videoError) throw new Error(`AV1 video encode failed: ${message(videoError)}`);
    if (audioError) throw new Error(`Opus encode failed: ${message(audioError)}`);
  } finally {
    videoEncoder?.close?.();
    pool?.close();
    wasmGop?.free?.();
    audioEncoder?.close?.();
    source.free?.();
  }

  // Workers emit their own ranges in decode order; concatenating the ranges
  // in worker order restores the single-encoder order.
  const outputChunks = pool ? pool.orderedChunks() : videoChunks;

  if (outputChunks.length === 0) throw new Error("AV1 encode produced no frames");
  const keyChunk = outputChunks.find((chunk) => chunk.keyframe);
  const sequenceHeader = keyChunk ? extractAv1SequenceHeaderObu(keyChunk.data) : null;
  const codecInfo: Av1CodecInfo | null = keyChunk ? parseAv1Obus(keyChunk.data) : null;
  if (!codecInfo) {
    throw new Error("the AV1 encoder emitted no sequence header; cannot describe the track");
  }


  // ── Mux ──────────────────────────────────────────────────────────────────
  options.onProgress?.({ phase: "mux", fraction: 0 }
);
  const writer = new MkvWriter({
    video: {
      width: trackWidth || width,
      height: trackHeight || height,
      codecPrivate: buildAv1CodecPrivate(codecInfo, sequenceHeader),
      frameRate: { num: fpsNum, den: fpsDen }
,
    }
,
    audio: hasAudio
      ? {
          sampleRate: OPUS_SAMPLE_RATE,
          channels: audioChannels,
          codecPrivate: buildOpusHead(audioChannels, audioPreSkip, OPUS_SAMPLE_RATE),
          preSkipSamples: audioPreSkip,
        }

      : undefined,
  }
);
  for (const chunk of outputChunks) {
    writer.addVideoChunk(chunk.data, chunk.timestampUs, chunk.keyframe);
  }

  for (const chunk of audioChunks) {
    writer.addAudioChunk(chunk.data, chunk.timestampUs);
  }

  options.onProgress?.({ phase: "mux", fraction: 0.5 }
);
  const bytes = writer.finish(Math.max(durationUs, 0));
  options.onProgress?.({ phase: "mux", fraction: 1 }
);

  dbg(
    `[av1] parent timing: decode ${decodeMs.toFixed(0)}ms, feed ${feedMs.toFixed(0)}ms, ` +
      `keyframe-capture ${keyMs.toFixed(0)}ms, audio ${audioMs.toFixed(0)}ms`,
  );

  dbg(
    wasmAv1
      ? "[av1] video encoded with the wasm rav1e encoder"
      : pool
        ? `[av1] video encoded with ${pool.workerCount} parallel worker(s)`
        : "[av1] video encoded on the calling thread (1 worker)",
  );

  return {
    bytes,
    width: trackWidth || width,
    height: trackHeight || height,
    durationMs: Math.max(durationUs, 0) / 1000,
    quantizer,
    crf,
    hasAudio: hasAudio && audioSamples > 0,chroma420: pixelFormat === "I420",
  }
;}



// ── Helpers ────────────────────────────────────────────────────────────────

function codecEnv(env?: Partial<Av1CodecEnv>): Av1CodecEnv {
  const g = globalThis as unknown as Partial<Av1CodecEnv>;
  return {
    VideoEncoder: env?.VideoEncoder ?? g.VideoEncoder,
    VideoFrame: env?.VideoFrame ?? g.VideoFrame,
    AudioEncoder: env?.AudioEncoder ?? g.AudioEncoder,
    AudioData: env?.AudioData ?? g.AudioData,
  }
;}



/** Raw little-endian i16 bytes → the typed view `AudioData` and the resampler take. */
function toInt16(bytes: Uint8Array): Int16Array {
  // The wasm source hands back a fresh, even-length buffer; copy so a
  // byteOffset into a larger buffer cannot misalign the view.
  const copy = new Uint8Array(bytes.length - (bytes.length % 2));
  copy.set(bytes.subarray(0, copy.length));
  return new Int16Array(copy.buffer);
}



function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}



function yieldToEventLoop(): Promise<void> {  return new Promise((resolve) => setTimeout(resolve, 0));
}
