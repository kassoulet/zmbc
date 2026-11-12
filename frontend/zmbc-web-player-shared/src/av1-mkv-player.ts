/**
 * The AV1 playback engine: a Matroska (AV1 + Opus) file demuxed in the browser
 * and decoded through WebCodecs, rendered by the shared `Renderer` and clocked
 * by the shared `AudioPlayer`.
 *
 * ## Why this and not `<video>`
 *
 * Option C of the AV1 plan (`AV1.md` §4.3). A `<video src="….mkv">` does play
 * in Chromium and Firefox — measured, undocumented — but the browser owns the
 * fetching, so a far seek costs 21–29 % of the object and there is no way to
 * give it a byte budget. That is the property `.zmbc` exists to guarantee ("one
 * bounded GOP span per range request"), and the reason a seek here costs the
 * spans this player chooses.
 *
 * When the browser's WebCodecs cannot decode the stream's configuration but it
 * is 4:4:4 at 8/10/12 bits (Firefox has no profile 1), the engine decodes with
 * dav1d in wasm instead (`Av1PlayerEnv.wasmVideo`, `./av1-wasm-video`),
 * through the same `VideoDecoder`-shaped surface.
 *
 * `<video>` is still shipped, as the last **fallback**: when neither decoder
 * can take the stream, `open()` reports `kind: "fallback"` and the caller plays
 * the URL natively. That covers Safari on devices without an AV1 hardware
 * decoder, where no JavaScript can help.
 *
 * ## Shape
 *
 * The demuxer (`./mkv-demux`) and the codec string (`./av1-codec`) are pure and
 * tested against the committed fixtures. This module is the stateful half:
 *
 * - a **range-request source** that reads the head once, then walks clusters
 *   forward, one `Cluster` element per request (never the whole file);
 * - **video** → `VideoDecoder` → `VideoFrame` → RGBA → `Renderer.uploadFrame`;
 * - **audio** → packets batched ~1 s → `WebCodecsOpusDecoder` (the same one the
 *   `.zmbc` player uses for Opus) → `AudioPlayer.scheduleGop`;
 * - **pacing** off the audio clock when there is audio, and the wall clock when
 *   there is not.
 *
 * ## Seeking
 *
 * A seek restarts at a cluster boundary. Which one comes from two indexes, and
 * the later of what each knows wins:
 *
 * 1. The container's own **`Cues`** (`this.cues`), fetched once from the
 *    `SeekHead` at open — a few kilobytes for an hour-long rendition, and free
 *    when the head read already covers it. It lists every keyframe, so a jump
 *    anywhere in the file costs one cluster read: no re-scan, no decoding of
 *    the lead-in from the head.
 * 2. The clusters walked so far (`this.keys`), which is all a file muxed to a
 *    non-seekable sink has. A seek into a region not yet read then resumes at
 *    the latest keyframe before the target, or from the first cluster when the
 *    file has no keyframe before it — the linear fallback.
 *
 * Either way, decoding restarts at the keyframe at or before the target and
 * frames before the target are closed without being drawn: the decoder needs
 * the lead-in, the viewer does not see it.
 *
 * ## Timeline units
 *
 * `AudioPlayer.scheduleGop` schedules at `audioTimelineSeconds(startFrame,
 * header)`, i.e. against a *rational framerate*. Matroska timestamps are
 * milliseconds, so this engine hands it a synthetic header with
 * `framerate_num = 1000, framerate_den = 1` and expresses positions in
 * milliseconds: the timeline then lands on exact 48 kHz sample boundaries (48
 * samples per millisecond) instead of rounding through a frame rate the
 * container never had. Per instance, never a shared constant — two players on
 * one page must not write to the same header.
 */
import { AudioPlayer } from "./audio";
import type { HeaderInfo } from "./decoder";
import type { Renderer } from "./renderer";
import { OPUS_PACKET_SAMPLES, WebCodecsOpusDecoder, type WebCodecsGlobals } from "./opus-webcodecs";
import {
  CLUSTER_ID,
  CUES_ID,
  MkvError,
  MkvHeader,
  MkvSample,
  parseCluster,
  parseCues,
  parseMkvHeader,
  parseOpusHead,
  scanElement,
  type MkvCue,
} from "./mkv-demux";
import { av1CodecStringFor } from "./av1-codec";
import { canStreamFromSample } from "./stream-viability";
import { readCachedFile, storeCachedFile } from "./stream-cache";

/** How much of the head to read looking for `Info`/`Tracks`. Mirrors the upload
 *  check's `MKV_SCAN_BYTES`; a muxer that puts a big attachment before `Tracks`
 *  gets one larger read rather than a failure. */
const HEAD_BYTES = 256 * 1024;
const HEAD_BYTES_RETRY = 4 * 1024 * 1024;

/** One element header, read on its own before the element's payload. */
const ELEMENT_HEADER_BYTES = 64;

/** Ceiling on the `Cues` index a player will fetch. A cue per keyframe is
 *  ~20 bytes, so even an hour-long rendition is a few kilobytes; anything past
 *  this is not an index worth a round trip, and the linear seek still works. */
const MAX_CUES_BYTES = 2 * 1024 * 1024;

/** Decoded-but-not-shown video frames held before the reader pauses. */
const MAX_AHEAD_FRAMES = 90;
/** …and the read lead the reader aims for in media seconds. Audio is only
 *  scheduled when a cluster is read, so this lead is also the margin the
 *  timeline has against a slow read: 90 frames is 1.3 s at 70 fps, and a single
 *  range request overrunning that leaves the audio dry at the boundary. */
const AHEAD_SECS = 3;
/** Ceiling on the same read-ahead in bytes, so large frames do not hold
 *  hundreds of MiB: a 1080p RGBA frame is 8 MiB, a wasm 4:4:4 frame 6 MiB. */
const MAX_AHEAD_BYTES = 192 * 1024 * 1024;
const MIN_AHEAD_FRAMES = 8;

/** Opus packets per decode batch (~1 s at 20 ms), the order of magnitude the
 *  `.zmbc` GOP audio path already works in. */
const AUDIO_BATCH_PACKETS = 50;

/** Lead used to pick the frame for "now", so a frame is uploaded just before it
 *  is due rather than exactly as its time passes. */
const PRESENT_LEAD_MS = 6;

// ── What the caller sees ──────────────────────────────────────────────────

export type Av1PlayerStatus =
  | { kind: "loading" }
  | {
      kind: "ready";
      codec: string;
      width: number;
      height: number;
      durationSecs: number;
      hasAudio: boolean;
      /** The container's audio track, when it has one. Present even if this
       *  browser has no `AudioDecoder` (`hasAudio` is false then) — it is what
       *  the file declares, which is what the details overlay reports. */
      audio?: { channels: number; sampleRate: number };
      /** `DefaultDuration` from the video track, when the muxer wrote one. */
      frameDurationMs?: number;
      /** What the head read cost, for the fetch accounting. */
      headBytes: number;
      /** Decoded in software by the wasm decoder, not by WebCodecs. */
      softwareDecode?: boolean;
    }
  /**
   * This browser cannot decode the stream through WebCodecs. The caller should
   * play `url` in a `<video>` element instead — measured to work for a Matroska
   * AV1 + Opus file in Chromium and Firefox, and the only path for a device
   * with no AV1 hardware decoder.
   */
  | { kind: "fallback"; url: string; reason: string }
  | { kind: "error"; message: string };

export interface Av1PlayerCallbacks {
  onStatus?: (status: Av1PlayerStatus) => void;
  /** The head read measured a link too slow to stream this file, so the
   *  whole object is being downloaded now and will play from memory. Called
   *  before the download starts, so a view can say why it is waiting. */
  onSlowLink?: (info: { measuredBps: number; requiredBps: number }) => void;
  /** The picture advanced; `seconds` is the shown frame's media time. */
  onTime?: (seconds: number) => void;
  onEnded?: () => void;
  onError?: (message: string) => void;
}

// ── WebCodecs surface (injectable, so the engine is testable) ──────────────

export interface Av1VideoFrameLike {
  timestamp: number;
  displayWidth: number;
  displayHeight: number;
  copyTo(destination: Uint8Array, options?: unknown): void;
  close(): void;
}

export interface Av1VideoDecoderLike {
  configure(config: Record<string, unknown>): void;
  decode(chunk: unknown): void;
  flush(): Promise<void>;
  reset(): void;
  close(): void;
}

export interface Av1WebCodecs {
  VideoDecoder: {
    new (init: {
      output: (frame: Av1VideoFrameLike) => void;
      error: (error: Error) => void;
    }): Av1VideoDecoderLike;
    isConfigSupported?: (
      config: Record<string, unknown>,
    ) => Promise<{ supported?: boolean }>;
  };
  EncodedVideoChunk: new (init: {
    type: "key" | "delta";
    timestamp: number;
    duration?: number;
    data: Uint8Array;
  }) => unknown;
}

/** Everything the engine needs from its host, all injectable for tests. */
export interface Av1PlayerEnv {
  /** `null` when this browser has no WebCodecs video support at all. */
  video: Av1WebCodecs | null;
  /** Loads the software decoder used when `video` cannot decode the stream
   *  (4:4:4 at 8/10/12 bits). Absent in tests that do not exercise it. */
  wasmVideo?: (() => Promise<Av1WebCodecs>) | null;
  /** `null` when there is no `AudioDecoder`; audio then plays silent. */
  opus: WebCodecsGlobals | null;
  fetch: typeof fetch;
  now: () => number;
  scheduleFrame: (callback: (time: number) => void) => number;
  cancelFrame: (handle: number) => void;
}

/** The browser's own globals, with absent features reported as `null`. */
export function browserAv1Env(): Av1PlayerEnv {
  const g = globalThis as unknown as {
    VideoDecoder?: Av1WebCodecs["VideoDecoder"];
    EncodedVideoChunk?: Av1WebCodecs["EncodedVideoChunk"];
    AudioDecoder?: WebCodecsGlobals["AudioDecoder"];
    EncodedAudioChunk?: WebCodecsGlobals["EncodedAudioChunk"];
    requestAnimationFrame?: (cb: (time: number) => void) => number;
    cancelAnimationFrame?: (handle: number) => void;
  };
  const hasVideo =
    typeof g.VideoDecoder === "function" && typeof g.EncodedVideoChunk === "function";
  const hasOpus =
    typeof g.AudioDecoder === "function" && typeof g.EncodedAudioChunk === "function";
  return {
    video: hasVideo
      ? { VideoDecoder: g.VideoDecoder!, EncodedVideoChunk: g.EncodedVideoChunk! }
      : null,
    opus: hasOpus
      ? { AudioDecoder: g.AudioDecoder!, EncodedAudioChunk: g.EncodedAudioChunk! }
      : null,
    wasmVideo: async () => (await import("./av1-wasm-video")).loadAv1WasmVideo(),
    fetch: (input, init) => fetch(input, init),
    now: () => performance.now(),
    scheduleFrame: (cb) =>
      typeof g.requestAnimationFrame === "function"
        ? g.requestAnimationFrame(cb)
        : (setTimeout(() => cb(Date.now()), 16) as unknown as number),
    cancelFrame: (handle) => {
      if (typeof g.cancelAnimationFrame === "function") g.cancelAnimationFrame(handle);
      else clearTimeout(handle);
    },
  };
}

// ── Range fetching ────────────────────────────────────────────────────────

/**
 * One byte source the player reads through: a ranged reader over HTTP
 * (`HttpRangeSource`) or a file already in memory (`LocalFileSource`, the
 * slow-link fallback).
 */
export interface Av1ByteSource {
  /** Total object size in bytes; null until the source knows it. */
  readonly size: number | null;
  /** Network bytes this source consumed — the whole file for a local one. */
  bytesFetched: number;
  /** Requests issued to the network. */
  requests: number;
  read(offset: number, length: number): Promise<Uint8Array>;
}

/**
 * A byte-range reader, one exact request per call.
 *
 * Deliberately shaped like `ZmbcRemoteFile`: it asks for a span and **refuses a
 * whole-file 200**, because a server that ignores `Range` would otherwise make
 * the player download the entire object on open — the failure the `.zmbc` path
 * already guards against.
 */
export class HttpRangeSource implements Av1ByteSource {
  /** Total object size, from `Content-Range`. */
  size: number | null = null;
  /** Bytes the client actually consumed, for the seek-cost accounting. */
  bytesFetched = 0;
  requests = 0;

  constructor(
    readonly url: string,
    private readonly fetchImpl: typeof fetch,
  ) {}

  /**
   * Read up to `length` bytes at `offset` (inclusive). Returns a shorter buffer
   * only at end of file, or when the server truncates the response.
   */
  async read(offset: number, length: number): Promise<Uint8Array> {
    if (length <= 0) return new Uint8Array(0);
    const response = await this.fetchImpl(this.url, {
      headers: { Range: `bytes=${offset}-${offset + length - 1}` },
    });
    if (!response.ok) {
      throw new Error(`HTTP ${response.status} ${response.statusText} for ${this.url}`);
    }
    if (response.status !== 206) {
      throw new Error(
        `${this.url}: the server ignored the Range request (HTTP ${response.status}) — ` +
          "the AV1 path streams byte ranges and cannot use a whole-file response",
      );
    }
    const range = response.headers.get("Content-Range");
    const total = range ? /\/(\d+)\s*$/.exec(range) : null;
    if (total) this.size = Number(total[1]);
    const body = new Uint8Array(await response.arrayBuffer());
    this.requests++;
    this.bytesFetched += body.length;
    return body;
  }
}

/**
 * A byte source over a file already resident — the fallback taken when the
 * head read measured a link too slow to stream it. Reads are slices of the same
 * buffer; the accounting reports the single download that preceded them, and
 * `requests` stays 0 because this source issues none.
 */
export class LocalFileSource implements Av1ByteSource {
  readonly size: number;
  readonly bytesFetched: number;
  readonly requests = 0;

  constructor(private readonly data: Uint8Array) {
    this.size = data.length;
    this.bytesFetched = data.length;
  }

  async read(offset: number, length: number): Promise<Uint8Array> {
    if (length <= 0 || offset >= this.data.length) return new Uint8Array(0);
    return this.data.slice(offset, Math.min(offset + length, this.data.length));
  }
}

// ── The player ────────────────────────────────────────────────────────────

export class Av1MkvPlayer {
  /** The Web Audio timeline, exposed so a view can wire volume to it. */
  readonly audio = new AudioPlayer();

  private readonly renderer: Renderer;
  private readonly callbacks: Av1PlayerCallbacks;
  private readonly env: Av1PlayerEnv;
  private source: Av1ByteSource | null = null;

  private header: MkvHeader | null = null;
  /** The head read, kept so a small file's `Cues` needs no second request. */
  private headBytes: Uint8Array | null = null;
  /** What the head read cost and how long it took — the sample the slow-link
   *  decision is made from (see `needsLocalDownload`). */
  private headReadBytes = 0;
  private headReadMs = 0;
  /** True once the file was downloaded and is served from memory. */
  private localSource = false;
  /** True when that copy came from the store instead of the network. */
  private cachedDownload = false;
  /** The container's own keyframe index, from `Cues`, sorted by time. Empty
   *  for a file muxed without one — then seeking stays linear. */
  private cues: MkvCue[] = [];
  /** Ascending, deduped `Cluster` element offsets from the cue index: the
   *  brackets that let one read fetch a cluster *and* its header. Audio and
   *  video cues share a cluster, hence the dedupe. Empty when there are no
   *  cues, which sends the reader back to the header probe. */
  private cueClusterOffsets: number[] = [];
  private videoDecoder: Av1VideoDecoderLike | null = null;
  /** The decoder implementation in use: the browser's, or the wasm one. */
  private video: Av1WebCodecs | null = null;
  /** The config the decoder was last given. `reset()` clears the decoder's
   *  configuration too (WebCodecs: it "resets all state including
   *  configuration"), so a seek has to hand this back before decoding again. */
  private videoConfig: Record<string, unknown> | null = null;
  private opus: WebCodecsOpusDecoder | null = null;
  private codec = "";

  /** Next byte offset to read; starts at the first `Cluster`. */
  private pos = 0;
  /** Bumped on load, seek and destroy: in-flight work from an older pass is
   *  dropped instead of mutating the new state. */
  private generation = 0;
  private destroyed = false;

  /** Decoded frames awaiting presentation, in the decoder's output order. */
  private frames: Av1VideoFrameLike[] = [];
  /** Chunks submitted but not yet emitted: part of the read-ahead budget. */
  private pendingDecodes = 0;
  /** False between a decoder `reset()` and the first post-reset keyframe: any
   *  output in that window belongs to the discarded timeline. */
  private acceptOutputs = true;

  /** Cluster byte offset → its first video frame's media time (ms). */
  private readonly keys = new Map<number, number>();
  private audioBatch: MkvSample[] = [];
  private audioPreSkip = 0;

  private playing = false;
  private ended = false;
  /** A paused seek owes the viewer exactly one frame — the first at or after
   *  the target — and then the loop stops again. Kept separate from `playing`
   *  because committing to a still is not the same as resuming playback. */
  private settling = false;
  private frameHandle: number | null = null;
  private wallStartAt = 0;
  private wallStartMediaMs = 0;

  private presentedMs = 0;
  /** Media time the next audio anchor should use (a seek's target). */
  private anchorMs = 0;
  /** Frames before this are decoded but never drawn (a seek's lead-in). */
  private dropBeforeMs = 0;

  private drainWaiters: (() => void)[] = [];
  private rgba: Uint8Array | null = null;
  /** Rolling per-frame render cost (VideoFrame copy + texture upload), ms. */
  private readonly _frameTimes: number[] = [];
  /** Frames the pacer superseded before they could be drawn — the frames a
   *  viewer experienced as missing. Reset only by a new session, never by a
   *  seek: it is a session statistic, and a seek's legitimate lead-in
   *  discard is not a drop (see {@link present}). */
  private _framesDropped = 0;
  /** Frames actually drawn — the denominator for the drop rate. */
  private _framesPresented = 0;
  /** Size of the frame in `rgba`, so {@link redraw} can re-upload it. */
  private lastFrameSize: { width: number; height: number } | null = null;
  /** Set once a `copyTo` format conversion has proven unusable here. */
  private copyToUnsupported = false;
  private scratchCanvas: HTMLCanvasElement | null = null;
  private lastError: string | null = null;

  /**
   * The synthetic header the audio timeline is scheduled against — the unit is
   * one millisecond. See the module docs.
   */
  private readonly timeline: HeaderInfo = {
    width: 0,
    height: 0,
    framerate_num: 1000,
    framerate_den: 1,
    pixel_format: 0,
    compression: 0,
    // 0 means "no audio", which is what the shared audio timeline reads to
    // decide there is nothing to gate on.
    audio_codec: 0,
    audio_channels: 0,
    audio_sample_rate: 0,
    audio_bits_per_sample: 0,
    flags: 0,
    frame_count: 0,
    gop_count: 0,
    display_aspect_ratio: 0,
  };

  constructor(
    renderer: Renderer,
    callbacks: Av1PlayerCallbacks = {},
    env: Av1PlayerEnv = browserAv1Env(),
  ) {
    this.renderer = renderer;
    this.callbacks = callbacks;
    this.env = env;
  }

  // ── Loading ─────────────────────────────────────────────────────────────

  /**
   * Read the head, decide how to play, and start filling the pipeline.
   *
   * The return value is the same status the `onStatus` callback receives, so a
   * view can branch on `kind === "fallback"` without keeping its own copy.
   */
  async open(url: string): Promise<Av1PlayerStatus> {
    this.callbacks.onStatus?.({ kind: "loading" });
    this.source = new HttpRangeSource(url, this.env.fetch);
    try {
      // No AV1 video support at all: nothing to sniff for, and the decision is
      // already made — hand the URL back for a `<video>` element.
      if (!this.env.video && !this.env.wasmVideo) {
        return this.report({
          kind: "fallback",
          url,
          reason: "this browser has no WebCodecs VideoDecoder",
        });
      }

      let header: MkvHeader;
      try {
        header = await this.readHead();
      } catch (e) {
        // Not EBML at all: the caller may have been handed any media URL, and
        // `<video>` is the right tool for one this player does not understand.
        // A Matroska file that is malformed or carries no AV1 is a real error
        // and is reported as one.
        if (e instanceof MkvError && /not a Matroska file/.test(e.message)) {
          return this.report({ kind: "fallback", url, reason: e.message });
        }
        throw e;
      }
      this.header = header;

      // The head read doubles as the link measurement. If it arrived slower
      // than this file's average bitrate, streaming would stall at the next
      // cluster, so download the object once and read it from memory instead
      // — the same decision the `.zmbc` player takes on its first GOP batch.
      const headCost = this.source!.bytesFetched;
      if (this.needsLocalDownload()) {
        this.callbacks.onSlowLink?.({
          measuredBps: this.headDownloadBps,
          requiredBps: this.streamRequiredBps,
        });
        this.source = new LocalFileSource(await this.downloadWholeFile(url));
        this.localSource = true;
      }

      const codec = av1CodecStringFor(header, null);
      if (!codec) {
        return this.report({
          kind: "fallback",
          url,
          reason:
            "the file does not describe its AV1 configuration (no av1C record), " +
            "so it cannot be handed to WebCodecs",
        });
      }
      this.video = this.env.video;
      if (!this.video || !(await this.videoConfigSupported(codec, header))) {
        this.video = await this.loadWasmVideo(codec);
        if (!this.video) {
          return this.report({
            kind: "fallback",
            url,
            reason: `${codec} is not decodable by this browser`,
          });
        }
      }

      this.codec = codec;
      this.pos = header.clustersStart;
      // The container's own index, read before anything is decoded: a seek
      // that has it costs one cluster read no matter how far into the file it
      // lands. It is a few kilobytes, and `Cues` inside the head read costs
      // no request at all.
      this.cues = await this.loadCues();
      this.cueClusterOffsets = [...new Set(this.cues.map((cue) => cue.offset))].sort(
        (a, b) => a - b,
      );
      this.configureVideo(codec, header);
      this.configureAudio(header);
      // The track size (the largest mode's) seeds the viewport: the renderer
      // needs it before the first upload, and the scale/aspect controls work
      // off it.
      this.renderer.setViewport(header.video!.width, header.video!.height);
      // Rendition of several video modes: each GOP at its own size and aspect.
      this.renderer.followFrameSize = true;

      const ready: Av1PlayerStatus = {
        kind: "ready",
        codec,
        width: header.video!.width,
        height: header.video!.height,
        durationSecs: this.durationSecs,
        hasAudio: this.opus !== null,
        audio: header.audio
          ? { channels: header.audio.channels, sampleRate: header.audio.sampleRateHz }
          : undefined,
        frameDurationMs: header.video?.defaultDurationNs
          ? header.video.defaultDurationNs / 1e6
          : undefined,
        headBytes: headCost,
        softwareDecode: this.video !== this.env.video ? true : undefined,
      };
      this.callbacks.onStatus?.(ready);
      void this.pump(this.generation);
      return ready;
    } catch (e) {
      return this.report({ kind: "error", message: message(e) });
    }
  }

  /** Parse the head, growing the window once if the muxer front-loads junk. */
  private async readHead(): Promise<MkvHeader> {
    const started = this.env.now();
    const first = await this.source!.read(0, HEAD_BYTES);
    this.headBytes = first;
    this.headReadBytes = first.length;
    this.headReadMs = this.env.now() - started;
    try {
      return parseMkvHeader(first, this.fileSize(first));
    } catch (e) {
      // A pre-`Tracks` element (cover art, a large attachment) can push `Tracks`
      // past the first window; one bigger read covers it. A genuinely malformed
      // file fails again, with the same message — and a file that is not EBML at
      // all will fail identically however much is read, so it is not re-read.
      const notEbml = e instanceof MkvError && /not a Matroska file/.test(e.message);
      if (!(e instanceof MkvError) || notEbml || first.length >= HEAD_BYTES_RETRY) throw e;
      const bigger = await this.source!.read(0, HEAD_BYTES_RETRY);
      this.headBytes = bigger;
      // The retry re-reads the head: the whole attempt is the sample.
      this.headReadBytes = bigger.length;
      this.headReadMs = this.env.now() - started;
      return parseMkvHeader(bigger, this.fileSize(bigger));
    }
  }

  /**
   * The whole object, for the slow-link fallback: the stored copy from an
   * earlier load of this file if there is one (see `stream-cache.ts`), else
   * one plain request whose result is kept for the next reload.
   */
  private async downloadWholeFile(url: string): Promise<Uint8Array> {
    const cached = await readCachedFile(url, this.source?.size ?? 0);
    if (cached) {
      this.cachedDownload = true;
      return new Uint8Array(cached);
    }
    const response = await this.env.fetch(url);
    if (!response.ok) {
      throw new Error(`HTTP ${response.status} ${response.statusText} for ${url}`);
    }
    const bytes = new Uint8Array(await response.arrayBuffer());
    void storeCachedFile(url, bytes);
    return bytes;
  }

  /** Whether the local copy came from the store rather than the network. */
  get playedFromCache(): boolean {
    return this.cachedDownload;
  }

  /** Bytes per second measured on the head read (0 = unknown). */
  get headDownloadBps(): number {
    return this.headReadMs > 0 ? (this.headReadBytes * 1000) / this.headReadMs : 0;
  }

  /** Average bytes per second this file needs while it plays (0 = unknown). */
  get streamRequiredBps(): number {
    const size = this.source?.size ?? 0;
    const duration = this.durationSecs;
    return size > 0 && duration > 0 ? size / duration : 0;
  }

  /** Whether the head read was too slow to stream this file. */
  needsLocalDownload(): boolean {
    if (this.localSource) return false;
    return !canStreamFromSample(
      this.headReadBytes,
      this.headReadMs,
      this.source?.size ?? 0,
      this.durationSecs,
    );
  }

  /** `"local"` once the file was downloaded instead of range-streamed. */
  get sourceMode(): "range" | "local" {
    return this.localSource ? "local" : "range";
  }

  /** The object's size for the Segment-size rule; the head read is a floor when
   *  the server did not send a `Content-Range`. */
  private fileSize(headBytes: Uint8Array): number {
    return Math.max(this.source?.size ?? 0, headBytes.length);
  }

  /** The wasm decoder, when the stream is one it can decode; else `null`. */
  private async loadWasmVideo(codec: string): Promise<Av1WebCodecs | null> {
    // Profile 1 (High = 4:4:4), any level/tier, 8, 10 or 12-bit.
    if (!this.env.wasmVideo || !/^av01\.1\.\d+[MH]\.(08|10|12)$/.test(codec)) return null;
    try {
      return await this.env.wasmVideo();
    } catch {
      return null; // module missing or workers blocked: fall back to `<video>`
    }
  }

  private async videoConfigSupported(codec: string, header: MkvHeader): Promise<boolean> {
    const decoder = this.env.video!.VideoDecoder;
    const probe = decoder.isConfigSupported;
    if (typeof probe !== "function") return true; // no probe: try it and see
    try {
      const result = await probe.call(decoder, {
        codec,
        codedWidth: header.video!.width,
        codedHeight: header.video!.height,
      });
      return result?.supported !== false;
    } catch {
      return false;
    }
  }

  /**
   * Read the file's `Cues` into `this.cues`.
   *
   * Three cases, in the order they cost: no `Cues` at all (a file muxed to a
   * pipe), `Cues` inside the head bytes already fetched, or one ranged read of
   * the element. A failure at any point yields no index rather than an error:
   * seeking is then the linear path, which is slower but correct.
   */
  private async loadCues(): Promise<MkvCue[]> {
    const header = this.header!;
    const offset = header.cuesOffset;
    if (offset === null) return [];
    if (this.source!.size !== null && offset >= this.source!.size) return [];
    const parse = (bytes: Uint8Array) =>
      parseCues(
        bytes,
        header.segmentDataStart,
        header.timestampScaleNs,
        header.video?.trackNumber ?? null,
      );

    const head = this.headBytes;
    if (head && offset < head.length) {
      const element = scanElement(head, offset);
      if (element && element.id === CUES_ID && element.end <= head.length) {
        return parse(head.subarray(offset, element.end));
      }
    }

    try {
      const element = await this.readElementAt(offset, this.generation);
      if (!element || element.id !== CUES_ID) return [];
      if (element.size === null || element.size > MAX_CUES_BYTES) return [];
      const bytes = await this.source!.read(offset, element.end - offset);
      return parse(bytes);
    } catch {
      return [];
    }
  }

  private configureVideo(codec: string, header: MkvHeader): void {
    this.videoDecoder = new this.video!.VideoDecoder({
      output: (frame) => this.onFrame(frame),
      error: (error) => this.fail(`AV1 decode failed: ${message(error)}`),
    });
    // No `description`: an AV1 rendition in Matroska is self-describing and the
    // sequence header is in-band in the first keyframe (verified on the
    // committed fixture). A description would tell the decoder *not* to expect
    // it in the bitstream.
    this.videoConfig = {
      codec,
      codedWidth: header.video!.width,
      codedHeight: header.video!.height,
    };
    this.videoDecoder.configure(this.videoConfig);
  }

  /**
   * Drop the in-flight work and put the decoder back into the state a seek's
   * keyframe re-read needs.
   *
   * `reset()` unconfigures the decoder, so it must be configured again before
   * the next chunk: without that, the first `decode()` after a seek throws
   * "Decoder must be configured first" and the player dies on every seek.
   */
  private resetVideoDecoder(): void {
    if (!this.videoDecoder) return;
    this.videoDecoder.reset();
    if (this.videoConfig) this.videoDecoder.configure(this.videoConfig);
  }

  private configureAudio(header: MkvHeader): void {
    const track = header.audio;
    if (!track || !this.env.opus) return;
    const opusHead = parseOpusHead(track.codecPrivate);
    this.timeline.audio_codec = 1;
    this.timeline.audio_channels = opusHead?.channels ?? track.channels;
    this.timeline.audio_sample_rate = track.sampleRateHz || 48000;
    this.audioPreSkip = opusHead?.preSkip ?? 0;
    try {
      this.opus = new WebCodecsOpusDecoder(this.env.opus);
    } catch {
      // Audio is optional: a rendition whose Opus cannot be decoded still plays
      // silently rather than failing the whole load.
      this.opus = null;
      this.timeline.audio_codec = 0;
    }
  }

  // ── Reading clusters ────────────────────────────────────────────────────

  /**
   * Walk the Segment's clusters forward, one element at a time.
   *
   * Pauses when the read-ahead budget is full, so a fast disk or network cannot
   * buffer a whole rendition of decoded frames in memory.
   */
  private async pump(generation: number): Promise<void> {
    try {
      for (;;) {
        if (this.destroyed || generation !== this.generation) return;
        if (this.frames.length + this.pendingDecodes >= this.maxAheadFrames()) {
          await this.waitForDrain();
          continue;
        }
        // The element's own offset, which is where a seek must resume: the
        // payload offset is inside the cluster, and reading an element header
        // from there finds frame data instead.
        const elementOffset = this.pos;
        // One request per cluster when the cue index brackets it: the span
        // tells us the size the header would, so the header is parsed out of
        // the same buffer instead of costing a round trip of its own.
        const span = this.clusterSpanAt(elementOffset);
        const bounded =
          span !== null ? await this.readClusterInSpan(elementOffset, span, generation) : null;
        if (this.destroyed || generation !== this.generation) return;
        if (bounded) {
          if (bounded.id === CLUSTER_ID) {
            const samples = parseCluster(
              bounded.payload,
              bounded.dataStart,
              this.header!.timestampScaleNs,
            );
            this.recordKeyframe(elementOffset, samples);
            await this.route(samples, generation);
          }
          this.pos = bounded.end;
          continue;
        }
        const element = await this.readElementAt(elementOffset, generation);
        if (this.destroyed || generation !== this.generation) return;
        if (!element) break; // end of file
        if (element.size !== null && element.id === CLUSTER_ID) {
          const payload = await this.source!.read(element.dataStart, element.size);
          if (this.destroyed || generation !== this.generation) return;
          if (payload.length < element.size) break; // truncated tail
          const samples = parseCluster(
            payload,
            element.dataStart,
            this.header!.timestampScaleNs,
          );
          this.recordKeyframe(elementOffset, samples);
          await this.route(samples, generation);
        }
        this.pos = element.end;
      }
    } catch (e) {
      if (generation !== this.generation || this.destroyed) return;
      this.fail(message(e));
      return;
    }
    if (generation === this.generation && !this.destroyed) await this.finish(generation);
  }

  /**
   * How many bytes the element at `offset` occupies, when the cue index can
   * say: from here to the next cluster the cues name.
   *
   * Every cue offset is a `Cluster` element's first byte, so two adjoining
   * cues bracket a whole cluster. That is what lets {@link readClusterInSpan}
   * fetch a cluster and its header in one request instead of probing for the
   * size first. `null` when the index cannot answer — no `Cues`, or the last
   * cue of the file — which sends the reader back to the probe.
   */
  private clusterSpanAt(offset: number): number | null {
    const offsets = this.cueClusterOffsets;
    if (offsets.length === 0) return null;
    // The first cue past `offset` is the next cluster; a file whose cues all
    // precede it (the tail elements) has none, and ends at the object's size.
    let lo = 0;
    let hi = offsets.length - 1;
    let next: number | null = null;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (offsets[mid] > offset) {
        next = offsets[mid];
        hi = mid - 1;
      } else {
        lo = mid + 1;
      }
    }
    // Only a *pair* of cues brackets a cluster. With no following cue the end
    // of this element is unknown, and guessing end-of-object would fetch every
    // cluster left in a file whose index names only its first.
    if (next === null) return null;
    return next - offset;
  }

  /**
   * Read the element at `offset` in one request, parsing its header out of the
   * same buffer.
   *
   * `null` unless the span holds exactly one whole element, which is how a
   * `Cues`-less file, a cue pointing *inside* a cluster (a muxer that packs
   * several keyframes into one), a gap element between clusters, an
   * unknown-size cluster or a truncated tail all fall back to the probe. The
   * payload slice starts after the header, so `parseCluster` sees the same
   * bytes the two-request path hands it.
   */
  private async readClusterInSpan(
    offset: number,
    span: number,
    generation: number,
  ): Promise<{ id: number; dataStart: number; end: number; payload: Uint8Array } | null> {
    const buffer = await this.source!.read(offset, span);
    if (generation !== this.generation) return null;
    const element = buffer.length > 0 ? scanElement(buffer, 0) : null;
    if (!element || element.size === null) return null;
    if (element.end > buffer.length) return null;
    return {
      id: element.id,
      dataStart: offset + element.dataStart,
      end: offset + element.end,
      payload: buffer.subarray(element.dataStart, element.end),
    };
  }

  /** The read-ahead budget in frames: {@link MAX_AHEAD_FRAMES} or
   *  {@link AHEAD_SECS} of video, whichever is longer, lowered for big pictures
   *  so the decoded queue stays under {@link MAX_AHEAD_BYTES}. */
  private maxAheadFrames(): number {
    const size = this.lastFrameSize ?? this.header?.video;
    const bytes = size ? size.width * size.height * 4 : 0;
    const frameNs = this.header?.video?.defaultDurationNs ?? 0;
    const byTime = frameNs > 0 ? Math.round((AHEAD_SECS * 1e9) / frameNs) : 0;
    const wanted = Math.max(MAX_AHEAD_FRAMES, byTime);
    if (bytes <= 0) return wanted;
    // shortcut: a picture big enough to hit the byte ceiling (1080p → 24
    // frames) keeps the old sub-second lead; raise MAX_AHEAD_BYTES if such a
    // rendition is heard to choke.
    return Math.max(
      MIN_AHEAD_FRAMES,
      Math.min(wanted, Math.floor(MAX_AHEAD_BYTES / bytes)),
    );
  }

  /**
   * The element header at `offset`, or `null` at end of file.
   *
   * Reads a small window rather than exactly the header: a header is 2–12 bytes
   * and a fixed window avoids a second round-trip when the size is written in
   * its 8-byte form.
   */
  private async readElementAt(
    offset: number,
    generation: number,
  ): Promise<{ id: number; size: number | null; dataStart: number; end: number } | null> {
    if (this.source!.size !== null && offset >= this.source!.size) return null;
    const window = await this.source!.read(offset, ELEMENT_HEADER_BYTES);
    if (generation !== this.generation) return null;
    const element = window.length > 0 ? scanElement(window, 0) : null;
    if (!element || element.size === null) {
      // A truncated tail, or a header split across the window: treat it as EOF
      // rather than looping forever on the same offset.
      return null;
    }
    return {
      id: element.id,
      size: element.size,
      dataStart: offset + element.dataStart,
      end: offset + element.end,
    };
  }

  /**
   * Remember where a cluster whose first video frame is a keyframe lives, so a
   * later forward seek resumes there instead of re-reading from the head.
   *
   * `clusterOffset` is the cluster *element's* first byte — the offset a seek
   * hands back to {@link readElementAt}, which reads an element header there.
   */
  private recordKeyframe(clusterOffset: number, samples: MkvSample[]): void {
    const track = this.header?.video?.trackNumber;
    if (track === undefined) return;
    const first = samples.find((s) => s.trackNumber === track);
    if (first?.keyframe) this.keys.set(clusterOffset, first.timestampNs / 1e6);
  }

  /** Send this cluster's samples to the video decoder and the audio batcher. */
  private async route(samples: MkvSample[], generation: number): Promise<void> {
    const videoTrack = this.header?.video?.trackNumber;
    const audioTrack = this.header?.audio?.trackNumber;
    for (const sample of samples) {
      if (sample.trackNumber === videoTrack) this.decodeVideoSample(sample);
      else if (audioTrack !== undefined && sample.trackNumber === audioTrack) {
        this.audioBatch.push(sample);
        if (this.audioBatch.length >= AUDIO_BATCH_PACKETS) await this.flushAudio(generation);
      }
    }
  }

  private decodeVideoSample(sample: MkvSample): void {
    if (!this.videoDecoder) return;
    // The first frame after a reset is the keyframe the decoder needs; from
    // there on its outputs belong to this timeline again.
    if (sample.keyframe) this.acceptOutputs = true;
    const durationNs = this.header?.video?.defaultDurationNs ?? 0;
    this.pendingDecodes++;
    try {
      this.videoDecoder.decode(
        new this.video!.EncodedVideoChunk({
          type: sample.keyframe ? "key" : "delta",
          timestamp: Math.round(sample.timestampNs / 1000), // µs
          duration: durationNs > 0 ? Math.round(durationNs / 1000) : undefined,
          data: sample.data,
        }),
      );
    } catch (e) {
      this.pendingDecodes--;
      this.fail(`AV1 decode failed: ${message(e)}`);
    }
  }

  /**
   * Decode the batched Opus packets and place them on the timeline.
   *
   * The batch's slot starts at its first packet's media time and is as long as
   * the packets actually decode to — `OPUS_PACKET_SAMPLES` per packet, the same
   * 20 ms assumption the shared Opus decoder makes, so the two cannot disagree
   * about where a batch ends and the next begins. The container's millisecond
   * timestamps are deliberately *not* used for the length: the muxer's rounding
   * would leave a few tens of samples of silence or truncate real audio at every
   * batch boundary.
   */
  private async flushAudio(generation: number): Promise<void> {
    const batch = this.audioBatch;
    if (batch.length === 0 || !this.opus) return;
    this.audioBatch = [];
    const channels = this.timeline.audio_channels;
    const sampleRate = this.timeline.audio_sample_rate;

    let total = 0;
    for (const sample of batch) total += sample.data.length;
    const payload = new Uint8Array(total);
    const packetLens: number[] = [];
    let at = 0;
    for (const sample of batch) {
      payload.set(sample.data, at);
      packetLens.push(sample.data.length);
      at += sample.data.length;
    }

    const startMs = batch[0].timestampNs / 1e6;
    let pcm: Float32Array;
    try {
      pcm = await this.opus.decodeGop({
        payload,
        packetLens,
        // The encoder lookahead is dropped once, from the head of the stream.
        preSkip: startMs <= 0 ? this.audioPreSkip : 0,
        spanSamples: batch.length * OPUS_PACKET_SAMPLES,
        channels,
        sampleRate,
      });
    } catch {
      // A batch that will not decode plays silent; the rest of the file is
      // unaffected, which matters more than one second of audio.
      return;
    }
    if (generation !== this.generation || this.destroyed) return;
    // Entirely before the seek target: nothing of it is owed to the viewer.
    if (startMs + (batch.length * OPUS_PACKET_SAMPLES * 1000) / sampleRate <= this.dropBeforeMs) {
      return;
    }
    try {
      this.audio.scheduleGop(
        new Uint8Array(pcm.buffer, pcm.byteOffset, pcm.byteLength),
        startMs,
        this.timeline,
        {
          sampleRate,
          channels,
          audioKey: `${startMs}:${batch.length}`,
          // Only consulted when the timeline is unanchored (a load or a seek):
          // a batch that starts before the target is entered part-way through.
          playbackFrame: this.anchorMs,
        },
      );
    } catch {
      // A browser that will not give us an AudioContext (a blocked or absent
      // Web Audio) plays the rendition silently: losing the sound must not cost
      // the picture.
    }
  }

  // ── Presentation ────────────────────────────────────────────────────────

  private onFrame(frame: Av1VideoFrameLike): void {
    this.pendingDecodes = Math.max(0, this.pendingDecodes - 1);
    if (this.destroyed || !this.acceptOutputs) {
      frame.close();
      this.releaseDrain();
      return;
    }
    this.frames.push(frame);
    this.releaseDrain();
  }

  /** The media clock: the audio timeline when it is anchored, else the wall
   *  clock — the same reconciliation `resyncFrame` does for `.zmbc`. */
  private mediaTimeMs(): number {
    if (!this.playing) return this.presentedMs;
    const audioPos = this.audio.mediaPosition;
    if (audioPos !== null) return audioPos * 1000;
    return this.wallStartMediaMs + (this.env.now() - this.wallStartAt);
  }

  private tick = (): void => {
    this.frameHandle = null;
    if (this.destroyed) return;
    if (this.playing) this.present(this.mediaTimeMs());
    else if (this.settling) this.settle();

    // End of stream: everything was read, decoded and shown.
    if (this.ended && this.frames.length === 0 && this.pendingDecodes === 0) {
      const wasPlaying = this.playing;
      this.playing = false;
      this.settling = false;
      if (wasPlaying) this.callbacks.onEnded?.();
      return;
    }
    // Nothing left to show: a paused player must not hold a rAF loop open just
    // because the reader still has frames buffered ahead.
    if (!this.playing && !this.settling) return;
    this.frameHandle = this.env.scheduleFrame(this.tick);
  };

  /** Show the newest frame whose timestamp has arrived, dropping older ones. */
  private present(nowMs: number): void {
    let show: Av1VideoFrameLike | null = null;
    while (
      this.frames.length > 0 &&
      this.frames[0].timestamp / 1000 <= nowMs + PRESENT_LEAD_MS
    ) {
      const frame = this.frames.shift()!;
      if (show) {
        // A newer frame is already due, so this one can never be shown: that
        // is a dropped frame. A frame before the seek target is not — the
        // decoder has to hand us the keyframe's lead-in to reach the target.
        if (show.timestamp / 1000 >= this.dropBeforeMs) this._framesDropped++;
        show.close();
      }
      show = frame;
    }
    if (!show) {
      this.releaseDrain();
      return;
    }
    const atMs = show.timestamp / 1000;
    if (atMs >= this.dropBeforeMs) this.commit(show);
    show.close();
    this.releaseDrain();
  }

  /**
   * The paused seek's one frame: the first at or after the target.
   *
   * Distinct from {@link present} on purpose — `present` picks the newest frame
   * the clock has passed, which for a still would pick a frame *before* a target
   * that falls between two frames, and then never draw one at all.
   */
  private settle(): void {
    while (this.frames.length > 0 && this.frames[0].timestamp / 1000 < this.dropBeforeMs) {
      this.frames.shift()!.close();
    }
    if (this.frames.length === 0) return; // more frames are still being read
    const frame = this.frames.shift()!;
    this.commit(frame);
    frame.close();
    this.settling = false;
  }

  /** Upload one frame and record it as the current position. */
  private commit(frame: Av1VideoFrameLike): void {
    try {
      const t0 = performance.now();
      this.draw(frame);
      this._frameTimes.push(performance.now() - t0);
      if (this._frameTimes.length > 120) this._frameTimes.shift();
      this._framesPresented++;
      this.presentedMs = frame.timestamp / 1000;
      this.callbacks.onTime?.(this.presentedMs / 1000);
    } catch (e) {
      this.fail(`cannot render an AV1 frame: ${message(e)}`);
    }
  }

  /** One `VideoFrame` → RGBA → the shared WebGL renderer. */
  private draw(frame: Av1VideoFrameLike): void {
    const width = frame.displayWidth;
    const height = frame.displayHeight;
    const need = width * height * 4;
    if (need <= 0) return;
    if (!this.rgba || this.rgba.length < need) this.rgba = new Uint8Array(need);
    this.lastFrameSize = { width, height };
    const buffer = this.rgba.length === need ? this.rgba : this.rgba.subarray(0, need);

    if (!this.copyToUnsupported) {
      try {
        frame.copyTo(buffer, { format: "RGBA" });
        this.renderer.uploadFrame(buffer, width, height);
        return;
      } catch {
        // Browsers differ on `copyTo` format conversion; a canvas round-trip is
        // the portable equivalent and costs one copy.
        this.copyToUnsupported = true;
      }
    }
    this.drawViaCanvas(frame, width, height);
  }

  private drawViaCanvas(frame: Av1VideoFrameLike, width: number, height: number): void {
    if (typeof document === "undefined") {
      throw new Error("VideoFrame.copyTo refused the conversion and there is no canvas");
    }
    if (!this.scratchCanvas) this.scratchCanvas = document.createElement("canvas");
    const canvas = this.scratchCanvas;
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    if (!ctx) throw new Error("no 2D canvas context for the AV1 frame conversion");
    ctx.drawImage(frame as unknown as CanvasImageSource, 0, 0);
    const image = ctx.getImageData(0, 0, width, height);
    this.renderer.uploadFrame(new Uint8Array(image.data.buffer), width, height);
  }

  // ── Transport ───────────────────────────────────────────────────────────

  get durationSecs(): number {
    return (this.header?.durationNs ?? 0) / 1e9;
  }

  get currentTimeSecs(): number {
    return this.presentedMs / 1000;
  }

  get isPlaying(): boolean {
    return this.playing;
  }

  get statusCodec(): string {
    return this.codec;
  }

  /** Keyframes the container itself indexed; 0 when the file has no `Cues`. */
  get indexedKeyframes(): number {
    return this.cues.length;
  }

  /** Bytes this session has actually consumed — the accounting byte-bounded
   *  streaming is judged on. */
  get bytesFetched(): number {
    return this.source?.bytesFetched ?? 0;
  }

  get requestCount(): number {
    return this.source?.requests ?? 0;
  }

  /** Rolling frame-render cost (VideoFrame copy + texture upload), ms. */
  get frameTimes(): readonly number[] {
    return this._frameTimes;
  }

  /** Decoded frames waiting to be presented — the read-ahead buffer depth. */
  get bufferedFrameCount(): number {
    return this.frames.length;
  }

  /**
   * Seconds of decoded video waiting ahead of the playhead.
   *
   * The same buffer as {@link bufferedFrameCount}, in the unit a viewer
   * actually feels: 20 frames is comfortable at 10 fps and a stutter at 60.
   * 0 when the container declares no frame duration.
   */
  get bufferAheadSecs(): number {
    const interval = this.frameIntervalMs;
    return interval === null ? 0 : (this.frames.length * interval) / 1000;
  }

  /** The read-ahead budget in frames — what {@link bufferAheadSecs} can reach
   *  before the reader pauses itself. */
  get readAheadBudgetFrames(): number {
    return this.maxAheadFrames();
  }

  /** The stream's frame interval in ms, from the container's default frame
   *  duration; null when it declares none. */
  get frameIntervalMs(): number | null {
    const ns = this.header?.video?.defaultDurationNs ?? 0;
    return ns > 0 ? ns / 1e6 : null;
  }

  /** Frames the pacer superseded before they could be drawn (session total).
   *  The viewer's "it stutters" in one number. */
  get framesDropped(): number {
    return this._framesDropped;
  }

  /** Frames drawn this session — pair with {@link framesDropped} for a rate. */
  get framesPresented(): number {
    return this._framesPresented;
  }

  /** Chunks submitted to the decoder but not yet output. */
  get pendingDecodeCount(): number {
    return this.pendingDecodes;
  }

  /** Keyframes found while walking clusters (the in-memory seek index). */
  get walkedKeyframeCount(): number {
    return this.keys.size;
  }

  /** Last `Renderer.uploadFrame` cost, for the performance tab. */
  get uploadTiming(): { uploadMs: number; drawMs: number } {
    return this.renderer.timing;
  }

  /** Size of the RGBA frame buffer reused for every upload. */
  get rgbaBytes(): number {
    return this.rgba?.length ?? 0;
  }

  get error(): string | null {
    return this.lastError;
  }

  /**
   * Re-upload the frame that is already on screen.
   *
   * The renderer applies scale, aspect and CRT at *draw* time, so changing any
   * of them only needs the last frame back — a re-decode or a seek would both
   * be wasted work, and a seek would move the position.
   */
  redraw(): void {
    const size = this.lastFrameSize;
    if (!this.rgba || !size) return;
    const need = size.width * size.height * 4;
    this.renderer.uploadFrame(
      this.rgba.length === need ? this.rgba : this.rgba.subarray(0, need),
      size.width,
      size.height,
    );
  }

  play(): void {
    if (this.playing || this.destroyed) return;
    this.settling = false;
    this.playing = true;
    this.wallStartAt = this.env.now();
    this.wallStartMediaMs = this.presentedMs;
    this.audio.resume();
    if (this.frameHandle === null) this.frameHandle = this.env.scheduleFrame(this.tick);
    // A pump waiting on the read-ahead budget has to be let go: it was only
    // waiting because nothing was draining.
    this.releaseDrain();
  }

  pause(): void {
    this.playing = false;
    this.audio.pause();
    if (this.frameHandle !== null) {
      this.env.cancelFrame(this.frameHandle);
      this.frameHandle = null;
    }
  }

  /**
   * Jump to `seconds`, resuming at the closest keyframe cluster at or before
   * the target — from the container's `Cues` when it has one, else from the
   * clusters already walked, else from the head of the cluster data.
   */
  seek(seconds: number): void {
    const target = Math.max(0, Math.min(seconds, this.durationSecs)) * 1000;
    const resumeAt = this.keyframeAtOrBefore(target);
    this.generation++;
    const generation = this.generation;

    this.dropBeforeMs = target;
    this.anchorMs = target;
    this.presentedMs = target;
    this.frames.forEach((f) => f.close());
    this.frames = [];
    this.pendingDecodes = 0;
    this.audioBatch = [];
    this.audio.resetTimeline();
    this.ended = false;
    this.releaseDrain();

    // A reset decoder must be given the keyframe before the target: it cannot
    // be handed a delta frame as its first input. Outputs in the window between
    // the reset and that keyframe belong to the discarded timeline.
    this.acceptOutputs = false;
    this.resetVideoDecoder();
    this.pos = resumeAt;
    this.callbacks.onTime?.(target / 1000);
    // A seek after the stream ended (or while paused) still owes the viewer a
    // picture at the new position: the loop is off in both cases, so restart it
    // for one frame. While playing, the loop is simply already running.
    if (!this.playing) this.settling = true;
    if (this.frameHandle === null) this.frameHandle = this.env.scheduleFrame(this.tick);
    void this.pump(generation);
  }

  /**
   * The byte offset to resume from: the latest keyframe cluster at or before
   * `targetMs`, else the first cluster.
   *
   * Two sources, and the newer of what each knows wins: the clusters the pump
   * has walked (which is all a file without `Cues` ever has), and the file's
   * own cue index (which covers the whole file, including the parts never
   * read). With cues, a backward seek or a jump past the scanned region lands
   * on the nearest keyframe instead of re-reading from the first cluster.
   */
  private keyframeAtOrBefore(targetMs: number): number {
    let best = this.header?.clustersStart ?? 0;
    let bestTime = -Infinity;
    for (const [offset, timeMs] of this.keys) {
      if (timeMs <= targetMs && timeMs > bestTime) {
        bestTime = timeMs;
        best = offset;
      }
    }
    // Cues are sorted, so the answer is a binary search for the last cue at or
    // before the target — a few thousand entries stay instant.
    let lo = 0;
    let hi = this.cues.length - 1;
    let at = -1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (this.cues[mid].timeMs <= targetMs) {
        at = mid;
        lo = mid + 1;
      } else {
        hi = mid - 1;
      }
    }
    if (at >= 0 && this.cues[at].timeMs > bestTime) {
      return this.cues[at].offset;
    }
    return best;
  }

  /** End of file: drain what is left, and only then declare the end — frames
   *  emitted by a flush are still owed to the viewer. */
  private async finish(generation: number): Promise<void> {
    if (generation !== this.generation) return;
    await this.flushAudio(generation);
    try {
      await this.videoDecoder?.flush();
    } catch {
      /* a decoder that will not flush has already been reported */
    }
    if (generation !== this.generation) return;
    this.ended = true;
  }

  destroy(): void {
    this.destroyed = true;
    this.generation++;
    this.playing = false;
    if (this.frameHandle !== null) this.env.cancelFrame(this.frameHandle);
    this.frameHandle = null;
    this.frames.forEach((f) => f.close());
    this.frames = [];
    this.releaseDrain();
    try {
      this.videoDecoder?.close();
    } catch {
      /* already closed */
    }
    this.videoDecoder = null;
    this.opus?.close();
    this.opus = null;
    this.audio.close();
  }

  // ── Read-ahead gate ─────────────────────────────────────────────────────

  private waitForDrain(): Promise<void> {
    return new Promise((resolve) => this.drainWaiters.push(resolve));
  }

  private releaseDrain(): void {
    const waiters = this.drainWaiters;
    this.drainWaiters = [];
    for (const resolve of waiters) resolve();
  }

  private report(status: Av1PlayerStatus): Av1PlayerStatus {
    this.callbacks.onStatus?.(status);
    if (status.kind === "error") {
      this.lastError = status.message;
      this.callbacks.onError?.(status.message);
    }
    return status;
  }

  private fail(msg: string): void {
    this.pause();
    this.report({ kind: "error", message: msg });
  }
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}
