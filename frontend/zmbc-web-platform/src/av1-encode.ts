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
 * Quality is chosen to fit the budget, not to a fixed CRF: the over-budget
 * rendition is a delivery copy that has to be servable, so the video bitrate
 * is `budgetBits / duration − audioBitrate` clamped to a sane range. The
 * result stays under the budget unless the clip is so short that the clamp
 * floors it.
 */
import {
  buildAv1CodecPrivate,
  buildOpusHead,
  MkvWriter,
} from "zmbc-web-player-shared/mkv-writer";
import {
  extractAv1SequenceHeaderObu,
  parseAv1Obus,
  type Av1CodecInfo,
} from "zmbc-web-player-shared/av1-codec";
import {
  clampOpusBitrateKbps,
  OPUS_SAMPLE_RATE,
  opusPreSkipFromDescription,
  Resampler,
} from "./opus-encode";

/** Opus bitrate written into the rendition (matches the `.zmbc` default). */
export const AV1_OPUS_BITRATE_KBPS = 128;

/** One keyframe every two seconds: short enough for cheap seeking, long
 *  enough that the Cues index stays small. */
export const AV1_KEYFRAME_INTERVAL_SECS = 2;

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

/** Below this the picture falls apart; above it the budget cannot be met anyway. */
const MIN_VIDEO_BITRATE = 150_000;
const MAX_VIDEO_BITRATE = 12_000_000;

/** One decoded AVI frame plus the PCM that belongs to its timeline span. */
export interface Av1Frame {
  /** width × height × 4, RGBA8888. */
  rgba: Uint8Array;
  /** Signed 16-bit LE, interleaved, at the AVI's own sample rate. */
  pcm: Uint8Array;
  ptsUs: number;
  index: number;
  keyframe: boolean;
}

/**
 * The video/audio source the encoder drives — implemented by the wasm
 * `AviFrameSource`, and by a plain object in tests.
 */
export interface Av1FrameSource {
  readonly width: number;
  readonly height: number;
  readonly fpsNum: number;
  readonly fpsDen: number;
  readonly hasAudio: boolean;
  readonly audioSampleRate: number;
  readonly audioChannels: number;
  nextFrame(): Av1Frame | null;
  free?(): void;
}

/** The WebCodecs globals, injectable so the driver is testable off-browser. */
export interface Av1CodecEnv {
  VideoEncoder: any;
  VideoFrame: any;
  AudioEncoder: any;
  AudioData: any;
}

export interface Av1EncodeProgress {
  phase: "video" | "audio" | "mux";
  /** 0…1 within the phase. */
  fraction: number;
}

export interface Av1MkvResult {
  bytes: Uint8Array;
  width: number;
  height: number;
  durationMs: number;
  /** The video bitrate actually requested from the encoder. */
  videoBitrate: number;
  /** `true` when the audio track was written. */
  hasAudio: boolean;
}

/** The browser cannot encode AV1 (or has no WebCodecs at all). */
export class Av1UnsupportedError extends Error {
  constructor(reason: string) {
    super(reason);
    this.name = "Av1UnsupportedError";
  }
}

/** Feature check the upload page uses before offering the AV1 rendition. */
export async function av1EncodeSupported(env?: Partial<Av1CodecEnv>): Promise<boolean> {
  const e = codecEnv(env);
  if (!e.VideoEncoder || !e.VideoFrame || !e.AudioEncoder || !e.AudioData) return false;
  try {
    const video = await e.VideoEncoder.isConfigSupported({
      codec: av1CodecForSize(320, 240),
      width: 320,
      height: 240,
      bitrate: 500_000,
      framerate: 30,
    });
    if (video?.supported !== true) return false;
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

/**
 * The AV1 level a rendition of this size is allowed to use.
 *
 * Levels bound sample rate and picture size; a level under the stream's is a
 * configuration a decoder may refuse, so this rounds up. The muxed `av1C`
 * carries the *encoder's* actual level (read back from the sequence header),
 * so this value only has to be permissive enough to encode.
 */
export function av1CodecForSize(width: number, height: number): string {
  const pixels = width * height;
  let level = 13; // 5.1 — larger than any capture the platform serves
  if (pixels <= 320 * 240) level = 1; // 2.1
  else if (pixels <= 640 * 480) level = 5; // 3.1
  else if (pixels <= 1280 * 720) level = 8; // 4.0
  else if (pixels <= 1920 * 1080) level = 9; // 4.1
  return `av01.0.${String(level).padStart(2, "0")}M.08`;
}

/**
 * Split the byte budget into a video bitrate for `durationSecs`.
 *
 * Audio takes its fixed Opus bitrate first; the rest is the video's. The
 * clamp matters at both ends: a long clip gets the floor (and will overshoot
 * the budget, reported by the caller), a very short one does not get an
 * absurd bitrate.
 */
export function planAv1Budget(
  budgetBytes: number,
  durationSecs: number,
  opusBitrateKbps = AV1_OPUS_BITRATE_KBPS,
): { videoBitrate: number; audioBitrate: number; fits: boolean } {
  const audioBitrate = clampOpusBitrateKbps(opusBitrateKbps) * 1000;
  const seconds = Math.max(durationSecs, 0.001);
  const target = (budgetBytes * 8) / seconds - audioBitrate;
  const videoBitrate = Math.round(
    Math.min(MAX_VIDEO_BITRATE, Math.max(MIN_VIDEO_BITRATE, target)),
  );
  return { videoBitrate, audioBitrate, fits: target >= MIN_VIDEO_BITRATE };
}

/**
 * RGBA → planar I420 (BT.601 limited range, 4:2:0), the format an AV1
 * encoder is configured for.
 *
 * WebCodecs can take an RGBA `VideoFrame`, but what the encoder does with it
 * is implementation-defined; feeding I420 keeps the muxed `av1C`'s chroma
 * flags (4:2:0, 8-bit) true by construction. Odd dimensions are padded by the
 * caller, so the chroma planes are exactly `ceil(w/2) × ceil(h/2)`.
 */
export function rgbaToI420(rgba: Uint8Array, width: number, height: number): Uint8Array {
  const ySize = width * height;
  const chromaWidth = (width + 1) >> 1;
  const chromaHeight = (height + 1) >> 1;
  const out = new Uint8Array(ySize + 2 * chromaWidth * chromaHeight);
  const uPlane = ySize;
  const vPlane = ySize + chromaWidth * chromaHeight;

  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const at = (y * width + x) * 4;
      const r = rgba[at];
      const g = rgba[at + 1];
      const b = rgba[at + 2];
      out[y * width + x] = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
    }
  }
  for (let cy = 0; cy < chromaHeight; cy++) {
    for (let cx = 0; cx < chromaWidth; cx++) {
      // Average the 2×2 luma block's chroma; a 1-pixel edge row/column is
      // sampled from its single available pixel.
      let r = 0;
      let g = 0;
      let b = 0;
      let n = 0;
      for (let dy = 0; dy < 2; dy++) {
        const sy = cy * 2 + dy;
        if (sy >= height) continue;
        for (let dx = 0; dx < 2; dx++) {
          const sx = cx * 2 + dx;
          if (sx >= width) continue;
          const at = (sy * width + sx) * 4;
          r += rgba[at];
          g += rgba[at + 1];
          b += rgba[at + 2];
          n++;
        }
      }
      r = Math.round(r / n);
      g = Math.round(g / n);
      b = Math.round(b / n);
      const index = cy * chromaWidth + cx;
      out[uPlane + index] = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
      out[vPlane + index] = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
    }
  }
  return out;
}

export interface EncodeAv1Options {
  source: Av1FrameSource;
  /** Frame count from `probe_avi_details`; drives duration and progress. */
  frameCount: number;
  /** Byte budget the rendition should fit (see `planAv1Budget`). */
  budgetBytes: number;
  opusBitrateKbps?: number;
  keyframeIntervalSecs?: number;
  onProgress?: (progress: Av1EncodeProgress) => void;
  /**
   * Called for each encoded keyframe, in order, with its 0-based ordinal and
   * its source-resolution RGBA (before any coded-size padding). Drives the
   * AV1 thumbgrid capture so the grid needs no second pass/decode. Keyframe
   * ordinals are `frameIndex / keyframeEvery`, matching `av1GopCount`.
   */
  onKeyframe?: (gopIndex: number, rgba: Uint8Array, width: number, height: number) => void;
  env?: Partial<Av1CodecEnv>;
}

/**
 * Encode the whole source into an AV1 + Opus Matroska.
 *
 * Video and audio are encoded independently and muxed at the end. That costs
 * the memory of the coded chunks (bounded by the budget) and buys something
 * worth more: cluster layout is decided from complete timestamp-sorted data,
 * so an Opus packet that starts before a keyframe still lands in the right
 * cluster instead of racing the video encode's progress.
 */
export async function encodeAv1Mkv(options: EncodeAv1Options): Promise<Av1MkvResult> {
  const env = codecEnv(options.env);
  const source = options.source;
  // 4:2:0 needs even coded dimensions; pad rather than refuse a 319-pixel-wide
  // capture, and let the muxer report the coded size (the picture's right/bottom
  // edge is the only thing affected, by one pixel).
  const width = source.width + (source.width & 1);
  const height = source.height + (source.height & 1);
  // Refuse nonsense metadata explicitly: `Math.max(1, undefined)` is NaN, and
  // a NaN bitrate is rejected by WebCodecs with a message about unsigned long
  // long that tells nobody what actually went wrong.
  if (!Number.isFinite(source.fpsNum) || source.fpsNum <= 0 || !Number.isFinite(source.fpsDen) || source.fpsDen <= 0) {
    throw new Error(`invalid AVI framerate from the frame source: ${source.fpsNum}/${source.fpsDen}`);
  }
  if (!Number.isFinite(options.frameCount) || options.frameCount <= 0) {
    throw new Error(`invalid frame count from the AVI probe: ${options.frameCount}`);
  }
  const fpsNum = source.fpsNum;
  const fpsDen = source.fpsDen;
  const frameDurationUs = (1e6 * fpsDen) / fpsNum;
  const durationSecs = (options.frameCount * fpsDen) / fpsNum;
  const durationUs = options.frameCount * frameDurationUs;

  const { videoBitrate, audioBitrate } = planAv1Budget(
    options.budgetBytes,
    durationSecs,
    options.opusBitrateKbps,
  );
  const keyframeEvery = av1KeyframeEvery(fpsNum, fpsDen, options.keyframeIntervalSecs);

  if (!env.VideoEncoder || !env.VideoFrame || !env.AudioEncoder || !env.AudioData) {
    throw new Av1UnsupportedError("this browser has no WebCodecs AV1 encoder");
  }

  // ── Video ────────────────────────────────────────────────────────────────
  const videoChunks: Array<{ data: Uint8Array; timestampUs: number; keyframe: boolean }> = [];
  let videoError: unknown = null;
  const videoEncoder = new env.VideoEncoder({
    output: (chunk: any) => {
      const data = new Uint8Array(chunk.byteLength);
      chunk.copyTo(data);
      videoChunks.push({
        data,
        timestampUs: Number(chunk.timestamp),
        keyframe: chunk.type === "key",
      });
    },
    error: (error: unknown) => {
      videoError = error;
    },
  });

  const config = {
    codec: av1CodecForSize(width, height),
    width,
    height,
    bitrate: videoBitrate,
    framerate: fpsNum / fpsDen,
    latencyMode: "quality" as const,
  };
  try {
    const support = await env.VideoEncoder.isConfigSupported(config);
    if (!support?.supported) {
      throw new Av1UnsupportedError(
        `this browser cannot encode ${config.codec} at ${width}×${height}`,
      );
    }
  } catch (e) {
    videoEncoder.close?.();
    throw e instanceof Av1UnsupportedError
      ? e
      : new Av1UnsupportedError(`AV1 encoder configuration failed: ${message(e)}`);
  }
  videoEncoder.configure(config);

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

  try {
    let index = 0;
    for (;;) {
      const frame = source.nextFrame();
      if (!frame) break;
      const frameIndex = frame.index ?? index;
      index++;

      // Video: pad the RGBA rows/columns up to the coded size, then I420.
      const rgba = width === source.width && height === source.height
        ? frame.rgba
        : padRgba(frame.rgba, source.width, source.height, width, height);
      const i420 = rgbaToI420(rgba, width, height);
      const videoFrame = new env.VideoFrame(i420, {
        format: "I420",
        codedWidth: width,
        codedHeight: height,
        timestamp: Math.round(frame.ptsUs),
        duration: Math.round(frameDurationUs),
      });
      const isKeyframe = frameIndex % keyframeEvery === 0;
      videoEncoder.encode(videoFrame, { keyFrame: isKeyframe });
      videoFrame.close();

      // Hand the keyframe to the thumbgrid capture (source-resolution RGBA,
      // before padding) — the grid is built from these, not a second pass.
      if (isKeyframe && options.onKeyframe) {
        options.onKeyframe(
          Math.floor(frameIndex / keyframeEvery),
          frame.rgba,
          source.width,
          source.height,
        );
      }

      if (audioEncoder) {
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
      }

      if (videoError) throw new Error(`AV1 video encode failed: ${message(videoError)}`);
      if (audioError) throw new Error(`Opus encode failed: ${message(audioError)}`);
      // Let the encoders drain so the UI thread is not flooded with frames.
      // A macrotask, not a microtask: the encoder's output callbacks are
      // tasks, so yielding only microtasks would spin here forever.
      while (videoEncoder.encodeQueueSize > 8) await yieldToEventLoop();
      if (options.frameCount > 0 && index % 15 === 0) {
        options.onProgress?.({ phase: "video", fraction: Math.min(1, index / options.frameCount) });
      }
    }

    await videoEncoder.flush();
    if (audioEncoder) {
      await audioEncoder.flush();
      // The Opus encoder may hold a final partial packet; `flush()` emits it.
    }
    if (videoError) throw new Error(`AV1 video encode failed: ${message(videoError)}`);
    if (audioError) throw new Error(`Opus encode failed: ${message(audioError)}`);
  } finally {
    videoEncoder.close?.();
    audioEncoder?.close?.();
    source.free?.();
  }

  if (videoChunks.length === 0) throw new Error("AV1 encode produced no frames");
  const keyChunk = videoChunks.find((chunk) => chunk.keyframe);
  const sequenceHeader = keyChunk ? extractAv1SequenceHeaderObu(keyChunk.data) : null;
  const codecInfo: Av1CodecInfo | null = keyChunk ? parseAv1Obus(keyChunk.data) : null;
  if (!codecInfo) {
    throw new Error("the AV1 encoder emitted no sequence header; cannot describe the track");
  }

  // ── Mux ──────────────────────────────────────────────────────────────────
  options.onProgress?.({ phase: "mux", fraction: 0 });
  const writer = new MkvWriter({
    video: {
      width,
      height,
      codecPrivate: buildAv1CodecPrivate(codecInfo, sequenceHeader),
      frameRate: { num: fpsNum, den: fpsDen },
    },
    audio: hasAudio
      ? {
          sampleRate: OPUS_SAMPLE_RATE,
          channels: audioChannels,
          codecPrivate: buildOpusHead(audioChannels, audioPreSkip, OPUS_SAMPLE_RATE),
          preSkipSamples: audioPreSkip,
        }
      : undefined,
  });
  for (const chunk of videoChunks) {
    writer.addVideoChunk(chunk.data, chunk.timestampUs, chunk.keyframe);
  }
  for (const chunk of audioChunks) {
    writer.addAudioChunk(chunk.data, chunk.timestampUs);
  }
  options.onProgress?.({ phase: "mux", fraction: 0.5 });
  const bytes = writer.finish(Math.max(durationUs, 0));
  options.onProgress?.({ phase: "mux", fraction: 1 });

  return {
    bytes,
    width,
    height,
    durationMs: Math.max(durationUs, 0) / 1000,
    videoBitrate,
    hasAudio: hasAudio && audioSamples > 0,
  };
}

// ── Helpers ────────────────────────────────────────────────────────────────

function codecEnv(env?: Partial<Av1CodecEnv>): Av1CodecEnv {
  const g = globalThis as unknown as Partial<Av1CodecEnv>;
  return {
    VideoEncoder: env?.VideoEncoder ?? g.VideoEncoder,
    VideoFrame: env?.VideoFrame ?? g.VideoFrame,
    AudioEncoder: env?.AudioEncoder ?? g.AudioEncoder,
    AudioData: env?.AudioData ?? g.AudioData,
  };
}

/** Raw little-endian i16 bytes → the typed view `AudioData` and the resampler take. */
function toInt16(bytes: Uint8Array): Int16Array {
  // The wasm source hands back a fresh, even-length buffer; copy so a
  // byteOffset into a larger buffer cannot misalign the view.
  const copy = new Uint8Array(bytes.length - (bytes.length % 2));
  copy.set(bytes.subarray(0, copy.length));
  return new Int16Array(copy.buffer);
}

/** Grow `rgba` from `w×h` to `toW×toH`, replicating the last row/column. */
function padRgba(
  rgba: Uint8Array,
  width: number,
  height: number,
  toWidth: number,
  toHeight: number,
): Uint8Array {
  const out = new Uint8Array(toWidth * toHeight * 4);
  for (let y = 0; y < toHeight; y++) {
    const sy = Math.min(y, height - 1);
    for (let x = 0; x < toWidth; x++) {
      const sx = Math.min(x, width - 1);
      const from = (sy * width + sx) * 4;
      const to = (y * toWidth + x) * 4;
      out[to] = rgba[from];
      out[to + 1] = rgba[from + 1];
      out[to + 2] = rgba[from + 2];
      out[to + 3] = rgba[from + 3];
    }
  }
  return out;
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function yieldToEventLoop(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}
