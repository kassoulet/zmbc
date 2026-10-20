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
 * Quality is constant-quantizer, not bitrate: every frame asks for
 * `AV1_QUANTIZER` (8), and the encoder is free to spend whatever the content
 * needs. The budget only decides *when* this rendition is used. 4:4:4 High
 * profile keeps single-pixel chroma; WebCodecs exposes no 10-bit AV1 encode
 * in Chrome, so 8-bit 4:4:4 is the highest-fidelity portable mode here.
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
 * Per-frame AV1 quantizer (0–255, lower is better). 8 is the delivery
 * setting: visually indistinguishable from 0 on these captures at a fraction
 * of the size.
 */
export const AV1_QUANTIZER = 8;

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
  /** The per-frame AV1 quantizer requested from the encoder. */
  quantizer: number;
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
      framerate: 30,
      latencyMode: "quality",
      bitrateMode: "quantizer",
    });
    if (video?.supported !== true) return false;
    // The encoder must also accept the 4:4:4 frames the pipeline feeds it.
    const probe = new e.VideoFrame(new Uint8Array(320 * 240 * 3), {
      format: "I444",
      codedWidth: 320,
      codedHeight: 240,
      timestamp: 0,
    });
    probe.close?.();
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
 * The AV1 High-profile (4:4:4) codec string for a rendition of this size.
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
  // Profile 1 (High) is 4:4:4. Pixel art keeps single-pixel chroma instead
  // of having it averaged away by 4:2:0.
  return `av01.1.${String(level).padStart(2, "0")}M.08`;
}

/**
 * RGBA → planar I444 (BT.601 limited range, 4:4:4), the format the AV1
 * encoder is configured for.
 *
 * WebCodecs can take an RGBA `VideoFrame`, but what the encoder does with it
 * is implementation-defined; feeding I444 keeps the muxed `av1C`'s chroma
 * flags (4:4:4, 8-bit) true by construction.
 */
export function rgbaToI444(rgba: Uint8Array, width: number, height: number): Uint8Array {
  const planeSize = width * height;
  const out = new Uint8Array(planeSize * 3);
  for (let i = 0; i < planeSize; i++) {
    const at = i * 4;
    const r = rgba[at];
    const g = rgba[at + 1];
    const b = rgba[at + 2];
    out[i] = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
    out[planeSize + i] = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
    out[planeSize * 2 + i] = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
  }
  return out;
}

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
  env?: Partial<Av1CodecEnv>;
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
  // 4:4:4 has no chroma subsampling, so odd dimensions need no padding.
  const width = source.width;
  const height = source.height;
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
  const durationUs = options.frameCount * frameDurationUs;

  const audioBitrate = clampOpusBitrateKbps(
    options.opusBitrateKbps ?? AV1_OPUS_BITRATE_KBPS,
  ) * 1000;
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
    framerate: fpsNum / fpsDen,
    latencyMode: "quality" as const,
    bitrateMode: "quantizer" as const,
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

      const i444 = rgbaToI444(frame.rgba, width, height);
      const videoFrame = new env.VideoFrame(i444, {
        format: "I444",
        codedWidth: width,
        codedHeight: height,
        timestamp: Math.round(frame.ptsUs),
        duration: Math.round(frameDurationUs),
      });
      const isKeyframe = frameIndex % keyframeEvery === 0;
      videoEncoder.encode(videoFrame, {
        keyFrame: isKeyframe,
        av1: { quantizer: AV1_QUANTIZER },
      });
      videoFrame.close();

      // Hand the keyframe to the thumbgrid capture — the grid is built from
      // the source RGBA, not a second pass.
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
    quantizer: AV1_QUANTIZER,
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

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function yieldToEventLoop(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}
