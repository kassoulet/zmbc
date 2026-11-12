/**
 * @vitest-environment node
 *
 * The AV1 player engine, driven end to end over the committed
 * `testdata/av1/av1-opus.mkv` with a **Range-aware fake server** and fake
 * WebCodecs. No browser and no network — the fetch layer, the demuxer, the
 * decoder plumbing, the pacing and the read-ahead gate are all exercised for
 * real, with only the parts that need a real decoder substituted.
 *
 * What this catches that the demuxer's own tests cannot: that the engine asks
 * for byte *ranges* rather than the whole object, that a seek resumes at a
 * cluster boundary, that a `<video>` fallback is reported instead of a crash
 * when WebCodecs is unavailable or cannot decode the stream, and that the
 * picture actually reaches the renderer.
 *
 * The real `VideoDecoder` is not something a unit test can stand in for, so
 * browser-side decoding is verified separately (playwright, chromium) — this
 * suite is the logic around it.
 */
import { afterEach, describe, expect, it } from "vitest";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  Av1MkvPlayer,
  HttpRangeSource,
  browserAv1Env,
  type Av1PlayerEnv,
  type Av1PlayerStatus,
  type Av1VideoFrameLike,
  type Av1WebCodecs,
} from "./av1-mkv-player";
import type { AudioDecoderLike, WebCodecsGlobals } from "./opus-webcodecs";
import type { Renderer } from "./renderer";

function fixture(name: string): Uint8Array {
  const dir = join(
    fileURLToPath(new URL(".", import.meta.url)),
    "..",
    "..",
    "..",
    "testdata",
    "av1",
  );
  const path = join(dir, name);
  if (!existsSync(path)) {
    throw new Error(`missing fixture ${path} — run from a full zmbc checkout`);
  }
  return new Uint8Array(readFileSync(path));
}

// ── A byte-range server over an in-memory file ─────────────────────────────

interface RangeLog {
  requests: { start: number; end: number }[];
}

/**
 * A `fetch` that serves `bytes` with real `Range` semantics: 206 with a
 * `Content-Range` header, clamped to the file. `wholeFile` makes it misbehave
 * like a server with range support switched off, which the source must refuse.
 */
function serveRanges(bytes: Uint8Array, log: RangeLog, opts: { wholeFile?: boolean } = {}) {
  return async (_url: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const header = new Headers(init?.headers).get("Range");
    const match = header ? /bytes=(\d+)-(\d+)/.exec(header) : null;
    if (!match) throw new Error(`unexpected request without a Range header: ${String(header)}`);
    const start = Number(match[1]);
    const end = Math.min(Number(match[2]), bytes.length - 1);
    log.requests.push({ start, end });
    const slice = bytes.subarray(start, end + 1);
    const status = opts.wholeFile ? 200 : 206;
    return new Response(status === 200 ? bytes.slice() : slice.slice(), {
      status,
      statusText: status === 206 ? "Partial Content" : "OK",
      headers:
        status === 206 ? { "Content-Range": `bytes ${start}-${end}/${bytes.length}` } : {},
    });
  };
}

// ── Fake WebCodecs ─────────────────────────────────────────────────────────

interface VideoLog {
  configured: Record<string, unknown>[];
  chunks: { type: string; timestamp: number }[];
  resets: number;
  flushes: number;
  closed: number;
}

/**
 * A `VideoDecoder` that accepts every chunk and emits one frame per chunk,
 * synchronously — the engine's plumbing (ordering, keyframe flags, timestamps,
 * close/discard) is what is under test, not the codec.
 */
function fakeVideo(log: VideoLog, opts: { supported?: boolean } = {}): Av1WebCodecs {
  class FakeDecoder {
    private output: (frame: Av1VideoFrameLike) => void;
    /** Mirrors the real decoder's state machine: chunks are refused until the
     *  decoder is configured, and `reset()` unconfigures it. */
    private ready = false;

    constructor(init: { output: (frame: Av1VideoFrameLike) => void; error: (e: Error) => void }) {
      this.output = init.output;
    }

    configure(config: Record<string, unknown>) {
      this.ready = true;
      log.configured.push(config);
    }

    decode(chunk: unknown) {
      // The exact error Chromium throws, so a seek that forgets to reconfigure
      // fails here the way it fails in a browser.
      if (!this.ready) throw new Error("Decoder must be configured first");
      const { type, timestamp } = chunk as { type: string; timestamp: number };
      log.chunks.push({ type, timestamp });
      const frame: Av1VideoFrameLike = {
        timestamp,
        displayWidth: 320,
        displayHeight: 240,
        copyTo: (destination: Uint8Array) => destination.fill(0x80),
        close: () => {},
      };
      this.output(frame);
    }

    async flush() {
      log.flushes++;
    }

    reset() {
      log.resets++;
      this.ready = false;
    }

    close() {
      log.closed++;
    }
  }

  return {
    VideoDecoder: Object.assign(FakeDecoder, {
      isConfigSupported: async () => ({ supported: opts.supported !== false }),
    }) as unknown as Av1WebCodecs["VideoDecoder"],
    // Mirrors the real chunk: `WebCodecs` copies the fields onto the object, and
    // the engine reads them back off it (`.timestamp` drives presentation).
    EncodedVideoChunk: class {
      readonly type: string;
      readonly timestamp: number;
      constructor(init: { type: string; timestamp: number }) {
        this.type = init.type;
        this.timestamp = init.timestamp;
      }
    } as unknown as Av1WebCodecs["EncodedVideoChunk"],
  };
}

/**
 * The same fixture with its `DefaultDuration` rewritten from 100 ms to
 * 14 285 714 ns — a 70 fps capture, where the fixed 90-frame read-ahead was
 * only 1.29 s and a single slow range request ran the audio dry.
 */
function at70fps(): Uint8Array {
  const bytes = fixture("av1-opus.mkv").slice();
  const tenFpsNs = [0x05, 0xf5, 0xe1, 0x00];
  const seventyFpsNs = [0x00, 0xd9, 0xfb, 0x92];
  for (let at = 0; at < bytes.length - 4; at++) {
    if (tenFpsNs.every((byte, k) => bytes[at + k] === byte)) {
      bytes.set(seventyFpsNs, at);
      return bytes;
    }
  }
  throw new Error("fixture declares no 100 ms DefaultDuration");
}

/**
 * The indexed fixture with its `SeekHead` no longer naming `Cues` — the shape
 * of a rendition muxed without a seek index. The rewrite stays inside the
 * `SeekHead` (the first few hundred bytes) so the Cues element itself is still
 * there at the end: a player that ignored the `SeekHead` would still find it.
 */
function withoutCues(): Uint8Array {
  const bytes = fixture("av1-opus-indexed.mkv").slice();
  const cuesId = [0x1c, 0x53, 0xbb, 0x6b];
  for (let at = 0; at < 256; at++) {
    if (cuesId.every((byte, k) => bytes[at + k] === byte)) {
      bytes[at + 3] = 0x6a; // Cues → an id no walker cares about
      return bytes;
    }
  }
  throw new Error("fixture has no Cues entry in its SeekHead");
}

/** An `AudioDecoder` that emits one 960-frame silence chunk per packet. */
function fakeOpus(): WebCodecsGlobals {
  class FakeAudioDecoder implements AudioDecoderLike {
    private output: (data: unknown) => void;

    constructor(init: { output: (data: unknown) => void; error: (e: Error) => void }) {
      this.output = init.output;
    }

    configure() {}
    decode() {
      this.output({
        numberOfFrames: 960,
        numberOfChannels: 1,
        copyTo: (dest: Float32Array) => dest.fill(0),
        close: () => {},
      });
    }
    async flush() {}
    close() {}
  }
  return {
    AudioDecoder: Object.assign(FakeAudioDecoder, {
      isConfigSupported: async () => ({ supported: true }),
    }) as unknown as WebCodecsGlobals["AudioDecoder"],
    EncodedAudioChunk: class {} as unknown as WebCodecsGlobals["EncodedAudioChunk"],
  };
}

/** Enough of the Web Audio API for `AudioPlayer.scheduleGop`. */
class FakeAudioContext {
  state: AudioContextState = "running";
  currentTime = 0;
  destination = {} as AudioDestinationNode;
  createGain() {
    return { gain: { value: 1 }, connect() {} } as unknown as GainNode;
  }
  createBuffer(channels: number, frames: number, rate: number) {
    const planes = Array.from({ length: channels }, () => new Float32Array(frames));
    return {
      numberOfChannels: channels,
      length: frames,
      sampleRate: rate,
      duration: frames / rate,
      getChannelData: (c: number) => planes[c],
      copyToChannel: (src: Float32Array, c: number) => {
        planes[c].set(src.subarray(0, Math.min(frames, src.length)));
      },
    } as unknown as AudioBuffer;
  }
  createBufferSource() {
    return {
      buffer: null,
      connect() {},
      start() {},
      stop() {},
      onended: null,
    } as unknown as AudioBufferSourceNode;
  }
  resume() {
    return Promise.resolve();
  }
  suspend() {
    return Promise.resolve();
  }
  close() {
    return Promise.resolve();
  }
}

// ── Test harness ───────────────────────────────────────────────────────────

interface Harness {
  player: Av1MkvPlayer;
  env: Av1PlayerEnv;
  videoLog: VideoLog;
  fetched: RangeLog;
  uploads: { bytes: number; width: number; height: number }[];
  statuses: Av1PlayerStatus[];
  states: { time: number[]; ended: number };
  /** Advance the injected clock and run the frames the engine scheduled. */
  tick(advanceMs: number): Promise<void>;
  clock: { ms: number };
}

function makeHarness(
  bytesFn: (name: string) => Uint8Array,
  name: string,
  opts: {
    video?: boolean;
    supported?: boolean;
    audio?: boolean;
    wholeFile?: boolean;
    /** The software decoder loader; its own log records what it was asked to do. */
    wasmVideo?: () => Promise<Av1WebCodecs>;
  } = {},
): Harness {
  const bytes = bytesFn(name);
  const fetched: RangeLog = { requests: [] };
  const videoLog: VideoLog = {
    configured: [],
    chunks: [],
    resets: 0,
    flushes: 0,
    closed: 0,
  };
  const uploads: { bytes: number; width: number; height: number }[] = [];
  const statuses: Av1PlayerStatus[] = [];
  const states = { time: [] as number[], ended: 0 };
  const clock = { ms: 0 };
  const pending: ((time: number) => void)[] = [];

  const env: Av1PlayerEnv = {
    video: opts.video === false ? null : fakeVideo(videoLog, { supported: opts.supported }),
    wasmVideo: opts.wasmVideo,
    opus: opts.audio ? fakeOpus() : null,
    fetch: serveRanges(bytes, fetched, { wholeFile: opts.wholeFile }),
    now: () => clock.ms,
    scheduleFrame: (cb) => {
      pending.push(cb);
      return pending.length;
    },
    cancelFrame: () => {},
  };

  const renderer = {
    setViewport: () => {},
    uploadFrame: (pixels: Uint8Array, width: number, height: number) => {
      uploads.push({ bytes: pixels.length, width, height });
    },
  } as unknown as Renderer;

  const player = new Av1MkvPlayer(
    renderer,
    {
      onStatus: (status) => statuses.push(status),
      onTime: (seconds) => states.time.push(seconds),
      onEnded: () => {
        states.ended++;
      },
    },
    env,
  );

  return {
    player,
    env,
    videoLog,
    fetched,
    uploads,
    statuses,
    states,
    clock,
    async tick(advanceMs: number) {
      clock.ms += advanceMs;
      const running = pending.splice(0, pending.length);
      for (const cb of running) cb(clock.ms);
      // Let the pump's async reads/demux settle before the next tick.
      await new Promise((resolve) => setTimeout(resolve, 0));
    },
  };
}

// ── Slow-link fallback ─────────────────────────────────────────────────────

/**
 * Serve `bytes` at a fixed rate, advancing the injected clock by the time each
 * transfer would take, so the head read's measured speed is exactly
 * `bytesPerSec`. A request with no `Range` header is the whole-file download
 * the fallback issues.
 */
function slowServer(bytes: Uint8Array, bytesPerSec: number) {
  const requests: { range: string | null }[] = [];
  const clock = { ms: 0 };
  const fetchImpl = async (
    _url: string | URL | Request,
    init?: RequestInit,
  ): Promise<Response> => {
    const range = new Headers(init?.headers).get("Range");
    requests.push({ range });
    if (!range) {
      clock.ms += (bytes.length / bytesPerSec) * 1000;
      return new Response(bytes.slice(), { status: 200 });
    }
    const match = /bytes=(\d+)-(\d+)/.exec(range)!;
    const start = Number(match[1]);
    const end = Math.min(Number(match[2]), bytes.length - 1);
    clock.ms += ((end - start + 1) / bytesPerSec) * 1000;
    return new Response(bytes.subarray(start, end + 1).slice(), {
      status: 206,
      headers: { "Content-Range": `bytes ${start}-${end}/${bytes.length}` },
    });
  };
  return { requests, clock, fetchImpl };
}

function slowLinkPlayer(bytes: Uint8Array, bytesPerSec: number) {
  const server = slowServer(bytes, bytesPerSec);
  const videoLog: VideoLog = {
    configured: [],
    chunks: [],
    resets: 0,
    flushes: 0,
    closed: 0,
  };
  const statuses: Av1PlayerStatus[] = [];
  const slow: { measuredBps: number; requiredBps: number }[] = [];
  const renderer = {
    setViewport: () => {},
    uploadFrame: () => {},
  } as unknown as Renderer;
  const env: Av1PlayerEnv = {
    video: fakeVideo(videoLog),
    opus: null,
    fetch: server.fetchImpl as unknown as typeof fetch,
    now: () => server.clock.ms,
    scheduleFrame: () => 1,
    cancelFrame: () => {},
  };
  const player = new Av1MkvPlayer(
    renderer,
    {
      onStatus: (status) => statuses.push(status),
      onSlowLink: (info) => slow.push(info),
    },
    env,
  );
  return { player, server, statuses, slow };
}

/**
 * Extend a fixture with a trailing EBML `Void` element.
 *
 * Every committed AV1 fixture is smaller than `HEAD_BYTES` (256 KiB), so the
 * head read delivers the whole file and there is nothing left to stream —
 * correctly judged viable at any speed. Padding past the head window is what
 * makes the slow-link branch reachable with a real demuxable stream: the
 * element is legal EBML, sits after the Segment, and only moves `size`.
 */
function padFixture(bytes: Uint8Array, total: number): Uint8Array {
  const out = new Uint8Array(total);
  out.set(bytes);
  const tail = total - bytes.length;
  if (tail >= 9) {
    out[bytes.length] = 0xec; // Void
    out[bytes.length + 1] = 0x01; // 8-byte size field follows
    let payload = tail - 9;
    for (let i = 0; i < 7; i++) {
      out[bytes.length + 2 + (6 - i)] = payload & 0xff;
      payload = Math.floor(payload / 256);
    }
  }
  return out;
}

describe("slow link", () => {
  it("downloads the object once and plays it locally when the head read is too slow", async () => {
    const bytes = padFixture(fixture("av1-opus.mkv"), 4 * 1024 * 1024);
    const { player, server, slow } = slowLinkPlayer(bytes, 1024);
    const status = await player.open("https://example.test/v.mkv");
    expect(status.kind).toBe("ready");
    expect(player.streamRequiredBps).toBeGreaterThan(0);
    expect(slow).toHaveLength(1);
    expect(slow[0].measuredBps).toBeLessThan(slow[0].requiredBps);
    expect(player.sourceMode).toBe("local");
    // Exactly one plain GET — the whole object.
    expect(server.requests.filter((r) => r.range === null)).toHaveLength(1);
    expect(player.bytesFetched).toBe(bytes.length);
    expect(player.requestCount).toBe(0);
    player.destroy();
  });

  it("keeps range-streaming when the head read is fast enough", async () => {
    const bytes = fixture("av1-opus.mkv");
    const { player, server, slow } = slowLinkPlayer(bytes, 100 * 1024 * 1024);
    const status = await player.open("https://example.test/v.mkv");
    expect(status.kind).toBe("ready");
    expect(slow).toHaveLength(0);
    expect(player.sourceMode).toBe("range");
    expect(server.requests.every((r) => r.range !== null)).toBe(true);
    player.destroy();
  });
});

const globalAny = globalThis as Record<string, unknown>;
let savedAudioContext: unknown;

afterEach(() => {
  if (savedAudioContext === undefined) delete globalAny.AudioContext;
  else globalAny.AudioContext = savedAudioContext;
  savedAudioContext = undefined;
});

function installFakeAudioContext(): void {
  savedAudioContext = globalAny.AudioContext;
  globalAny.AudioContext = FakeAudioContext;
}

// ── Tests ──────────────────────────────────────────────────────────────────

describe("HttpRangeSource", () => {
  it("refuses a whole-file 200 the way the .zmbc path does", async () => {
    const bytes = fixture("av1-opus.mkv");
    const source = new HttpRangeSource(
      "https://example.test/a.mkv",
      serveRanges(bytes, { requests: [] }, { wholeFile: true }),
    );
    await expect(source.read(0, 64)).rejects.toThrow(/ignored the Range request/);
  });

  it("records the object size and the bytes it actually consumed", async () => {
    const bytes = fixture("av1-opus.mkv");
    const source = new HttpRangeSource(
      "https://example.test/a.mkv",
      serveRanges(bytes, { requests: [] }),
    );
    const head = await source.read(0, 1024);
    expect(head.length).toBe(1024);
    expect(source.size).toBe(bytes.length);
    expect(source.bytesFetched).toBe(1024);
    expect(source.requests).toBe(1);
  });
});

describe("browserAv1Env", () => {
  it("reports absent WebCodecs as null rather than throwing", () => {
    const savedVideo = globalAny.VideoDecoder;
    const savedChunk = globalAny.EncodedVideoChunk;
    delete globalAny.VideoDecoder;
    delete globalAny.EncodedVideoChunk;
    try {
      expect(browserAv1Env().video).toBeNull();
    } finally {
      if (savedVideo !== undefined) globalAny.VideoDecoder = savedVideo;
      if (savedChunk !== undefined) globalAny.EncodedVideoChunk = savedChunk;
    }
  });
});

describe("open() — deciding how to play", () => {
  it("falls back to <video> when the browser has no WebCodecs video", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", { video: false });
    const status = await harness.player.open("https://example.test/a.mkv");
    expect(status.kind).toBe("fallback");
    expect(status.kind === "fallback" && status.reason).toMatch(/no WebCodecs VideoDecoder/);
    // Nothing was fetched: with no decoder there is nothing to sniff for.
    expect(harness.fetched.requests).toHaveLength(0);
    harness.player.destroy();
  });

  it("falls back when the browser cannot decode the stream's AV1 configuration", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", { supported: false });
    const status = await harness.player.open("https://example.test/a.mkv");
    expect(status.kind).toBe("fallback");
    expect(status.kind === "fallback" && status.reason).toContain("av01.0.00M.08");
    harness.player.destroy();
  });

  describe("software (wasm) decoder", () => {
    const newLog = (): VideoLog => ({ configured: [], chunks: [], resets: 0, flushes: 0, closed: 0 });

    it("decodes 4:4:4 in software when the browser's decoder rejects the profile", async () => {
      const wasmLog = newLog();
      const harness = makeHarness(fixture, "av1-444.mkv", {
        supported: false,
        wasmVideo: async () => fakeVideo(wasmLog),
      });
      const status = await harness.player.open("https://example.test/a.mkv");
      expect(status.kind).toBe("ready");
      expect(status.kind === "ready" && status.softwareDecode).toBe(true);
      // The wasm decoder was configured and fed; the native one never was.
      expect(wasmLog.configured).toHaveLength(1);
      expect(harness.videoLog.configured).toHaveLength(0);
      harness.player.destroy();
    });

    it("plays 4:4:4 through the wasm decoder when there is no WebCodecs at all", async () => {
      const wasmLog = newLog();
      const harness = makeHarness(fixture, "av1-444.mkv", {
        video: false,
        wasmVideo: async () => fakeVideo(wasmLog),
      });
      const status = await harness.player.open("https://example.test/a.mkv");
      expect(status.kind).toBe("ready");
      await harness.tick(0);
      expect(wasmLog.chunks.length).toBeGreaterThan(0);
      harness.player.destroy();
    });

    it("leaves a stream the browser can decode to the browser", async () => {
      let loaded = false;
      const harness = makeHarness(fixture, "av1-444.mkv", {
        wasmVideo: async () => {
          loaded = true;
          return fakeVideo(newLog());
        },
      });
      const status = await harness.player.open("https://example.test/a.mkv");
      expect(status.kind === "ready" && status.softwareDecode).toBeUndefined();
      expect(loaded).toBe(false);
      harness.player.destroy();
    });

    it("does not offer the wasm decoder a stream it cannot decode (4:2:0)", async () => {
      let loaded = false;
      const harness = makeHarness(fixture, "av1-opus.mkv", {
        supported: false,
        wasmVideo: async () => {
          loaded = true;
          return fakeVideo(newLog());
        },
      });
      const status = await harness.player.open("https://example.test/a.mkv");
      expect(status.kind).toBe("fallback");
      expect(loaded).toBe(false);
      harness.player.destroy();
    });

    it("falls back to <video> when the wasm decoder cannot be loaded", async () => {
      const harness = makeHarness(fixture, "av1-444.mkv", {
        supported: false,
        wasmVideo: async () => {
          throw new Error("no module");
        },
      });
      const status = await harness.player.open("https://example.test/a.mkv");
      expect(status.kind).toBe("fallback");
      harness.player.destroy();
    });
  });

  it("falls back for a file that is not Matroska at all", async () => {
    const notMkv = new Uint8Array(4096);
    notMkv.set([0x5a, 0x4d, 0x42, 0x43]); // "ZMBC"
    const harness = makeHarness(() => notMkv, "x", {});
    const status = await harness.player.open("https://example.test/a.zmbc");
    expect(status.kind).toBe("fallback");
    expect(status.kind === "fallback" && status.reason).toMatch(/not a Matroska file/);
    harness.player.destroy();
  });

  it("reports a Matroska file that is not AV1 as an error, with the reason", async () => {
    const harness = makeHarness(fixture, "h264-opus.mkv", {});
    const status = await harness.player.open("https://example.test/h264.mkv");
    expect(status.kind).toBe("error");
    expect(status.kind === "error" && status.message).toMatch(/V_AV1/);
    harness.player.destroy();
  });

  it("reads the rendition's own geometry, duration and codec", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", {});
    const status = await harness.player.open("https://example.test/a.mkv");
    expect(status).toMatchObject({
      kind: "ready",
      codec: "av01.0.00M.08",
      width: 320,
      height: 240,
      hasAudio: false, // this harness injects no Opus decoder
    });
    expect(status.kind === "ready" && status.durationSecs).toBeCloseTo(1.008, 3);
    harness.player.destroy();
  });

  it("starts the decoder configured for the stream, with no description", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", {});
    await harness.player.open("https://example.test/a.mkv");
    expect(harness.videoLog.configured).toHaveLength(1);
    const config = harness.videoLog.configured[0];
    expect(config.codec).toBe("av01.0.00M.08");
    expect(config.codedWidth).toBe(320);
    expect(config.codedHeight).toBe(240);
    // An AV1 rendition in Matroska carries its sequence header in-band; passing
    // the av1C record as a description would tell the decoder not to expect it.
    expect(config).not.toHaveProperty("description");
    harness.player.destroy();
  });
});

describe("playback", () => {
  it("presents the video frames it decodes, at the right size, to the renderer", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", {});
    await harness.player.open("https://example.test/a.mkv");
    harness.player.play();
    for (let i = 0; i < 14; i++) await harness.tick(120);

    // The fixture has 10 video frames; a few are dropped as superseded while
    // the clock catches up, so assert the presented set rather than a count.
    expect(harness.uploads.length).toBeGreaterThan(0);
    expect(harness.uploads[0]).toEqual({ bytes: 320 * 240 * 4, width: 320, height: 240 });
    expect(harness.states.time.length).toBeGreaterThan(0);
    expect(harness.player.currentTimeSecs).toBeGreaterThan(0);
    harness.player.destroy();
  });

  it("counts the frames the pacer had to skip, and the frames it showed", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", {});
    await harness.player.open("https://example.test/a.mkv");
    harness.player.play();
    // One long step: several frames are already due when the pacer next runs,
    // so it shows the newest and supersedes the rest — a dropped frame.
    await harness.tick(1000);
    for (let i = 0; i < 14; i++) await harness.tick(120);

    expect(harness.player.framesDropped).toBeGreaterThan(0);
    expect(harness.player.framesPresented).toBeGreaterThan(0);
    // Both are session totals: they only ever grow, so a playback rate can be
    // read off two snapshots.
    const dropped = harness.player.framesDropped;
    const presented = harness.player.framesPresented;
    await harness.tick(120);
    expect(harness.player.framesDropped).toBeGreaterThanOrEqual(dropped);
    expect(harness.player.framesPresented).toBeGreaterThanOrEqual(presented);
    harness.player.destroy();
  });

  it("reports the decoded-ahead buffer in seconds, from the frame interval", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", {});
    await harness.player.open("https://example.test/a.mkv");
    harness.player.play();
    for (let i = 0; i < 4; i++) await harness.tick(120);

    const interval = harness.player.frameIntervalMs;
    expect(interval).toBeGreaterThan(0);
    expect(harness.player.bufferAheadSecs).toBeCloseTo(
      (harness.player.bufferedFrameCount * interval!) / 1000,
      9,
    );
    // The read-ahead budget is what the buffer fills towards; it is at least
    // one frame so the pump cannot deadlock on a huge picture.
    expect(harness.player.readAheadBudgetFrames).toBeGreaterThan(0);
    harness.player.destroy();
  });

  it("reads ahead by media time, so a 70 fps stream keeps seconds of audio lead", async () => {
    const harness = makeHarness(at70fps, "av1-opus.mkv", { audio: true });
    await harness.player.open("https://example.test/a.mkv");
    // 3 s of 70 fps video is 210 frames. The fixed 90-frame ceiling was 1.29 s,
    // less than one cluster read can take on a slow link — the audio for the
    // next cluster then arrives after the timeline has run dry.
    expect(harness.player.readAheadBudgetFrames).toBe(210);
    harness.player.destroy();
  });

  it("stops the decoder when the clock runs off the end of the stream", async () => {
    // A file with one keyframe at 0 and no audio: the wall clock drives it.
    const bytes = fixture("av1-noaudio.mkv");
    const harness = makeHarness(() => bytes, "x", {});
    await harness.player.open("https://example.test/a.mkv");
    harness.player.play();
    for (let i = 0; i < 30; i++) await harness.tick(100);
    expect(harness.states.ended).toBeGreaterThan(0);
    expect(harness.player.isPlaying).toBe(false);
    harness.player.destroy();
  });

  it("reads the object as one range per element, never the whole file at once", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", {});
    await harness.player.open("https://example.test/a.mkv");
    harness.player.play();
    for (let i = 0; i < 14; i++) await harness.tick(120);

    // The head read is capped at the head budget, and each cluster is its own
    // request. The point of the assertion is that no single request is
    // unbounded and that the file is not re-read: the fixture is smaller than
    // the head budget, so the walk must cost a bounded number of requests.
    const size = fixture("av1-opus.mkv").length;
    expect(harness.fetched.requests.length).toBeGreaterThan(0);
    expect(harness.fetched.requests.length).toBeLessThanOrEqual(4);
    for (const request of harness.fetched.requests) {
      const span = request.end - request.start + 1;
      expect(span).toBeLessThanOrEqual(Math.max(size, 4 * 1024 * 1024));
    }
    // A full pass over this file costs about its own size, not a multiple of it.
    expect(harness.player.bytesFetched).toBeLessThanOrEqual(size * 2);
    harness.player.destroy();
  });

  it("needs no header probe for a cluster the cue index brackets", async () => {
    // The same bytes twice: `av1-opus-indexed.mkv` names every keyframe in
    // `Cues`, `withoutCues()` is that file with the `SeekHead`'s cues entry
    // renamed so the index is unreachable. Two adjoining cues bracket a
    // cluster, so the indexed file reads each bracketed one in a single
    // request; the other has to probe every cluster for its size.
    const probes = (harness: Harness): number =>
      harness.fetched.requests.filter((r) => r.end - r.start + 1 === 64).length;

    const indexed = makeHarness(fixture, "av1-opus-indexed.mkv", {});
    await indexed.player.open("https://example.test/a.mkv");
    expect(indexed.player.indexedKeyframes).toBe(3);
    indexed.player.play();
    for (let i = 0; i < 20; i++) await indexed.tick(120);

    const plainBytes = withoutCues();
    const plain = makeHarness(() => plainBytes, "x", {});
    await plain.player.open("https://example.test/a.mkv");
    expect(plain.player.indexedKeyframes).toBe(0);
    plain.player.play();
    for (let i = 0; i < 20; i++) await plain.tick(120);

    // Three clusters, two of them bracketed by a pair of cues: the last cue
    // brackets nothing, so that cluster and the trailing elements still probe.
    expect(probes(indexed)).toBe(probes(plain) - 2);
    expect(indexed.fetched.requests.length).toBeLessThan(plain.fetched.requests.length);
    // Both still decode to the same pictures — the saving is requests, not data.
    expect(indexed.player.framesPresented).toBeGreaterThan(0);
    expect(indexed.player.error).toBeNull();
    indexed.player.destroy();
    plain.player.destroy();
  });
});

describe("seeking", () => {
  it("resumes at a keyframe boundary and keeps playing from there", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", {});
    await harness.player.open("https://example.test/a.mkv");
    harness.player.play();
    for (let i = 0; i < 4; i++) await harness.tick(120);
    const requestsBefore = harness.fetched.requests.length;

    harness.player.seek(0.5);
    // The fixture's only keyframe is at 0.0, so the walk restarts from the
    // cluster data's first byte — and the file's one cue agrees.
    expect(harness.player.indexedKeyframes).toBe(1);
    expect(harness.fetched.requests.length).toBeGreaterThan(requestsBefore);
    for (let i = 0; i < 14; i++) await harness.tick(120);
    // Strictly past the target: `seek()` alone echoes 0.5 to `onTime`, so a
    // value greater than it can only come from a frame being presented.
    expect(harness.player.currentTimeSecs).toBeGreaterThan(0.5);
    harness.player.destroy();
  });

  it("resets the decoder and discards the lead-in before the target while playing", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", {});
    await harness.player.open("https://example.test/a.mkv");
    harness.player.play();
    await harness.tick(50);
    const uploadsBefore = harness.uploads.length;

    // Between the frames at 0.6 s and 0.7 s, so the frame that ends up on
    // screen is strictly later than the target: the frames between the
    // keyframe at 0.0 and the target are decoded for the decoder's sake, and
    // an engine that drew them would leave the position at 0.6 or below.
    const timesBefore = harness.states.time.length;
    harness.player.seek(0.65);
    expect(harness.videoLog.resets).toBe(1);
    for (let i = 0; i < 14; i++) await harness.tick(120);
    expect(harness.uploads.length).toBeGreaterThan(uploadsBefore);

    const times = harness.states.time.slice(timesBefore);
    expect(times[0]).toBe(0.65); // the seek's own echo to `onTime`
    // The first frame actually drawn is the one at 0.7 — the first at or after
    // the target. Frames 0.0 to 0.6 were decoded (the decoder needs the lead-in
    // from the keyframe) and dropped, and nothing moved the position backwards.
    expect(times[1]).toBe(0.7);
    harness.player.destroy();
  });

  it("jumps to the container's cue instead of decoding from the head", async () => {
    const harness = makeHarness(fixture, "av1-opus-indexed.mkv", {});
    await harness.player.open("https://example.test/a.mkv");
    // The rendition's own index: a keyframe every second for three seconds.
    expect(harness.player.indexedKeyframes).toBe(3);

    const chunksBefore = harness.videoLog.chunks.length;
    harness.player.seek(2.5);
    for (let i = 0; i < 8; i++) await harness.tick(120);

    // The first chunk submitted after the seek is the 2.0 s cue's keyframe:
    // the reader resumed at that cluster rather than at the first one and
    // decoding two seconds of lead-in it would then drop. Without the index
    // this test sees a chunk at 0 first.
    const after = harness.videoLog.chunks.slice(chunksBefore);
    expect(after[0]).toEqual({ type: "key", timestamp: 2_000_000 });
    expect(after.every((chunk) => chunk.timestamp >= 2_000_000)).toBe(true);
    expect(harness.player.currentTimeSecs).toBeGreaterThanOrEqual(2.5);
    harness.player.destroy();
  });

  it("falls back to walking clusters when the file has no seek index", async () => {
    const bytes = withoutCues();
    const harness = makeHarness(() => bytes, "x", {});
    await harness.player.open("https://example.test/a.mkv");
    expect(harness.player.indexedKeyframes).toBe(0);

    const chunksBefore = harness.videoLog.chunks.length;
    harness.player.seek(2.5);
    for (let i = 0; i < 16; i++) await harness.tick(120);

    // Without an index the only resume point before 2.5 s is the first
    // cluster, so the lead-in is decoded from 0 — slower, still correct.
    const after = harness.videoLog.chunks.slice(chunksBefore);
    expect(after[0]).toEqual({ type: "key", timestamp: 0 });
    expect(harness.player.currentTimeSecs).toBeGreaterThanOrEqual(2.5);
    harness.player.destroy();
  });

  it("reconfigures the decoder after the reset a seek performs", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", {});
    await harness.player.open("https://example.test/a.mkv");
    harness.player.play();
    await harness.tick(50);

    harness.player.seek(0.65);
    for (let i = 0; i < 14; i++) await harness.tick(120);

    // `reset()` drops the configuration, so the seek must configure again —
    // otherwise the next chunk is refused with "Decoder must be configured
    // first" and playback stops for good.
    expect(harness.videoLog.resets).toBe(1);
    expect(harness.videoLog.configured).toHaveLength(2);
    expect(harness.videoLog.configured[1]).toEqual(harness.videoLog.configured[0]);
    expect(harness.videoLog.chunks.length).toBeGreaterThan(0);
    expect(harness.player.error).toBeNull();
    harness.player.destroy();
  });

  it("shows the target frame as a still when a paused player is seeked", async () => {
    const harness = makeHarness(fixture, "av1-opus.mkv", {});
    await harness.player.open("https://example.test/a.mkv");
    harness.player.play();
    for (let i = 0; i < 2; i++) await harness.tick(120);
    harness.player.pause();
    const uploadsBefore = harness.uploads.length;

    harness.player.seek(0.65);
    for (let i = 0; i < 4; i++) await harness.tick(120);

    // A seek is not a resume: the position moves to the target's frame and the
    // player stays paused — but the viewer still has to see where they landed.
    expect(harness.player.isPlaying).toBe(false);
    expect(harness.uploads.length).toBe(uploadsBefore + 1);
    expect(harness.player.currentTimeSecs).toBe(0.7);
    harness.player.destroy();
  });
});

describe("audio", () => {
  it("schedules decoded Opus batches on the shared audio timeline", async () => {
    installFakeAudioContext();
    const harness = makeHarness(fixture, "av1-opus.mkv", { audio: true });
    const status = await harness.player.open("https://example.test/a.mkv");
    expect(status.kind === "ready" && status.hasAudio).toBe(true);
    harness.player.play();
    for (let i = 0; i < 6; i++) await harness.tick(120);

    // 51 mono packets in one cluster → one full batch of 50 plus the tail,
    // each placed on the timeline by `scheduleGop`.
    const trace = harness.player.audio.timelineTrace;
    expect(trace.length).toBeGreaterThan(0);
    harness.player.destroy();
  });
});
