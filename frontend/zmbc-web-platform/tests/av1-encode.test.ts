/**
 * @vitest-environment node
 *
 * The browser AV1 encoder, driven with fake WebCodecs.
 *
 * The fakes enforce the contract the real encoders have (output callbacks
 * carry chunks with byteLength/copyTo/timestamp/type, `configure` must be
 * called before `encode`, the queue must drain) without needing a browser.
 * `av1-encode.spec.ts` covers the real encoder; this file is about the
 * pipeline: budget → encode → mux, and that the bytes that come out are a
 * Matroska file our own demuxer reads.
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { CLUSTER_ID, parseCluster, parseMkvHeader, scanElement, type MkvHeader, type MkvSample } from "zmbc-web-player-shared/mkv-demux";
import { parseAv1CodecPrivate, parseAv1Obus } from "zmbc-web-player-shared/av1-codec";
import {
  AV1_BITRATE_KBPS,
  AV1_CRF,
  AV1_MAX_BITRATE_KBPS,
  AV1_QUANTIZER,
  AV1_RATE_CONTROL_WINDOW_SECS,
  av1CodecForSize,
  av1CrfToQuantizer,
  av1EncodeSupported,
  av1WasmEncodeSupported,
  av1WebCodecs444Supported,
  av1PoolQueueBytes,
  av1WorkerCount,
  Av1UnsupportedError,
  encodeAv1Mkv,
  rgbaToI420,
  rgbaToI444,
  rgbaToI44410,
} from "../src/av1-encode";

const FIXTURE = fileURLToPath(new URL("../../../testdata/av1/av1-opus.mkv", import.meta.url));

/** A real AV1 keyframe chunk: the fake encoder emits it so the muxer sees a
 *  genuine sequence header and `av1C` describes a real stream. */
function realKeyframe(): Uint8Array {
  const bytes = new Uint8Array(readFileSync(FIXTURE));
  const header = parseMkvHeader(bytes, bytes.length);
  const cluster = scanElement(bytes, header.clustersStart)!;
  const samples = parseCluster(
    bytes.subarray(cluster.dataStart, cluster.end),
    cluster.dataStart,
    header.timestampScaleNs,
  );
  const key = samples.find((s) => s.keyframe && s.trackNumber === header.video!.trackNumber);
  if (!key) throw new Error("fixture has no keyframe");
  return key.data;
}

class FakeVideoEncoder {
  static configs: any[] = [];
  static probes: any[] = [];
  static encodes: any[] = [];
  static async isConfigSupported(config: any) {
    FakeVideoEncoder.probes.push(config);
    return { supported: String(config.codec).startsWith("av01") };
  }
  encodeQueueSize = 0;
  config: any = null;
  private index = 0;
  private readonly key: Uint8Array;
  constructor(private readonly init: { output: (c: any) => void; error: (e: unknown) => void }) {
    this.key = realKeyframe();
  }
  configure(config: any) {
    this.config = config;
    FakeVideoEncoder.configs.push(config);
  }
  encode(frame: any, opts?: any) {
    FakeVideoEncoder.encodes.push({ opts, frame: frame.init });
    const keyframe = opts?.keyFrame === true;
    const data = keyframe ? this.key : new Uint8Array([0x32, 0x01, 0x00, 0x00]);
    const index = this.index++;
    // Deliver asynchronously, like a real encoder.
    Promise.resolve().then(() =>
      this.init.output({
        byteLength: data.length,
        copyTo: (dest: Uint8Array) => dest.set(data),
        timestamp: index * 100_000,
        type: keyframe ? "key" : "delta",
      }),
    );
  }
  async flush() {}
  close() {}
}

/**
 * The fixture's keyframe re-labelled as a High-profile (4:4:4) stream.
 *
 * `seq_profile` is the first three bits of the sequence header's payload, and
 * that is all the probe reads — patching them is what lets a fake model an
 * encoder that really does produce 4:4:4, without inventing a bitstream.
 */
function highProfileKeyframe(): Uint8Array {
  const bytes = realKeyframe().slice();
  let pos = 0;
  while (pos < bytes.length) {
    const header = bytes[pos];
    const type = (header >> 3) & 0x0f;
    const hasSize = (header >> 1) & 1;
    let at = pos + 1 + ((header >> 2) & 1 ? 1 : 0);
    let size = bytes.length - at;
    if (hasSize) {
      size = 0;
      let shift = 0;
      for (;;) {
        const b = bytes[at++];
        size |= (b & 0x7f) << shift;
        if ((b & 0x80) === 0) break;
        shift += 7;
      }
    }
    if (type === 1) {
      bytes[at] = (bytes[at] & 0x1f) | (1 << 5);
      return bytes;
    }
    pos = at + size;
  }
  throw new Error("the AV1 fixture has no sequence header");
}

/** A WebCodecs encoder that really produces 4:4:4 (profile 1). */
class HighProfileVideoEncoder {
  static probes: any[] = [];
  static async isConfigSupported(config: any) {
    HighProfileVideoEncoder.probes.push(config);
    return { supported: String(config.codec).startsWith("av01") };
  }
  encodeQueueSize = 0;
  constructor(private readonly init: { output: (c: any) => void; error: (e: unknown) => void }) {}
  configure() {}
  encode() {
    const data = highProfileKeyframe();
    Promise.resolve().then(() =>
      this.init.output({
        byteLength: data.length,
        copyTo: (dest: Uint8Array) => dest.set(data),
        timestamp: 0,
        type: "key",
      }),
    );
  }
  async flush() {}
  close() {}
}

class FakeFrame {
  static formats: string[] = [];
  closed = false;
  constructor(public data: Uint8Array, public init: any) {
    FakeFrame.formats.push(init.format);
  }
  close() {
    this.closed = true;
  }
}

class FakeAudioEncoder {
  static configs: any[] = [];
  static async isConfigSupported(config: any) {
    return { supported: config.codec === "opus" };
  }
  encodeQueueSize = 0;
  config: any = null;
  private index = 0;
  constructor(private readonly init: { output: (c: any, m?: any) => void; error: (e: unknown) => void }) {}
  configure(config: any) {
    this.config = config;
    FakeAudioEncoder.configs.push(config);
  }
  encode(data: any) {
    const index = this.index++;
    const head = new Uint8Array(19);
    head.set(new TextEncoder().encode("OpusHead"), 0);
    head[8] = 1;
    head[9] = data.numberOfChannels;
    new DataView(head.buffer).setUint16(10, 312, true);
    new DataView(head.buffer).setUint32(12, 48_000, true);
    Promise.resolve().then(() =>
      this.init.output(
        {
          byteLength: 3,
          copyTo: (dest: Uint8Array) => dest.set([0xfc, 0x01, index & 0xff]),
          timestamp: data.timestamp,
        },
        index === 0 ? { decoderConfig: { description: head } } : undefined,
      ),
    );
  }
  async flush() {}
  close() {}
}

class FakeAudioData {
  closed = false;
  constructor(public init: any) {}
  close() {
    this.closed = true;
  }
}

/** Every block in every cluster — `parseCluster` covers one at a time. */
function demuxAll(bytes: Uint8Array, header: MkvHeader): MkvSample[] {
  const out: MkvSample[] = [];
  let pos = header.clustersStart;
  while (pos < bytes.length) {
    const element = scanElement(bytes, pos);
    if (!element) break;
    if (element.id === CLUSTER_ID) {
      out.push(
        ...parseCluster(bytes.subarray(element.dataStart, element.end), element.dataStart, header.timestampScaleNs),
      );
    }
    pos = element.end;
  }
  return out;
}

function fakeEnv() {
  return {
    VideoEncoder: FakeVideoEncoder,
    VideoFrame: FakeFrame,
    AudioEncoder: FakeAudioEncoder,
    AudioData: FakeAudioData,
  };
}

/**
 * In-process stand-in for `av1-encode-worker.ts`: emits the same `ready`,
 * `chunk`, `ack` and `done` messages, tagging each chunk with its GOP and
 * intra-GOP index, but delivers them late and in a different order across
 * workers. The muxer must still produce a stream in source order.
 */
class FakeEncodeWorker {
  static instances: FakeEncodeWorker[] = [];
  /** Instances at or after this ordinal report that they cannot encode. */
  static failFrom = Number.POSITIVE_INFINITY;
  onmessage: ((event: { data: any }) => void) | null = null;
  onerror: ((event: { message: string }) => void) | null = null;
  terminated = false;
  private readonly delay: number;
  private readonly seq = new Map<number, number>();
  private pending = 0;
  private flushPosted = false;
  private done = false;

  constructor() {
    const ordinal = FakeEncodeWorker.instances.length;
    this.delay = (ordinal % 2) * 5;
    FakeEncodeWorker.instances.push(this);
  }

  postMessage(msg: any): void {
    if (msg.type === "start") {
      const ordinal = FakeEncodeWorker.instances.indexOf(this);
      setTimeout(() => {
        this.emit(
          ordinal >= FakeEncodeWorker.failFrom
            ? { type: "error", message: "this worker cannot encode AV1" }
            : { type: "ready" },
        );
      }, 0);
      return;
    }
    if (msg.type === "frame") {
      const gop = msg.gopIndex as number;
      const seq = this.seq.get(gop) ?? 0;
      this.seq.set(gop, seq + 1);
      this.pending++;
      setTimeout(() => {
        const data = msg.keyFrame
          ? realKeyframe()
          : new Uint8Array([0x32, 0x01, 0x00, 0x00]);
        this.emit({
          type: "chunk",
          data,
          timestampUs: msg.timestampUs,
          keyframe: msg.keyFrame,
          gop,
          seq,
        });
        this.emit({ type: "ack" });
        if (--this.pending === 0) this.finish();
      }, this.delay);
      return;
    }
    if (msg.type === "flush") {
      this.flushPosted = true;
      this.finish();
    }
  }

  terminate(): void {
    this.terminated = true;
  }

  private finish(): void {
    if (this.done || !this.flushPosted || this.pending > 0) return;
    this.done = true;
    this.emit({ type: "done" });
  }

  private emit(data: any): void {
    if (this.terminated) return;
    this.onmessage?.({ data });
  }
}

/** 30 frames at 10 fps, 320×240, stereo 48 kHz. */
function source(frames = 30, withAudio = true) {
  let index = 0;
  const samplesPerFrame = 4800; // 48 kHz / 10 fps
  return {
    width: 320,
    height: 240,
    fpsNum: 10,
    fpsDen: 1,
    hasAudio: withAudio,
    audioSampleRate: 48_000,
    audioChannels: 2,
    free() {},
    nextFrame() {
      if (index >= frames) return null;
      const rgba = new Uint8Array(320 * 240 * 4);
      rgba.fill(index % 2 === 0 ? 0x20 : 0xc0);
      const pcm = new Uint8Array(samplesPerFrame * 2 * 2); // stereo i16
      const frame = {
        rgba,
        pcm,
        ptsUs: Math.round((index * 1e6) / 10),
        index,
        keyframe: index % 10 === 0,
      };
      index++;
      return frame;
    },
  };
}

describe("av1CodecForSize", () => {
  it("rounds the level up by picture size", () => {
    expect(av1CodecForSize(320, 240)).toBe("av01.1.01M.08");
    expect(av1CodecForSize(640, 480)).toBe("av01.1.05M.08");
    expect(av1CodecForSize(1280, 720)).toBe("av01.1.08M.08");
    expect(av1CodecForSize(1920, 1080)).toBe("av01.1.09M.08");
    expect(av1CodecForSize(3840, 2160)).toBe("av01.1.13M.08");
    expect(av1CodecForSize(320, 240, 0)).toBe("av01.0.01M.08");
    expect(av1CodecForSize(320, 240, 1, 10)).toBe("av01.1.01M.10");
  });
});

describe("av1WorkerCount", () => {
  const withCores = (cores: number, run: () => void, deviceMemory?: number) => {
    const nav = globalThis.navigator;
    Object.defineProperty(globalThis, "navigator", {
      value: { hardwareConcurrency: cores, deviceMemory },
      configurable: true,
    });
    try {
      run();
    } finally {
      Object.defineProperty(globalThis, "navigator", { value: nav, configurable: true });
    }
  };

  it("leaves a core for the page and one for the decoder and Opus encoder", () => {
    withCores(12, () => expect(av1WorkerCount()).toBe(4)); // capped at 4
    withCores(6, () => expect(av1WorkerCount()).toBe(4));
    withCores(5, () => expect(av1WorkerCount()).toBe(3));
    withCores(4, () => expect(av1WorkerCount()).toBe(2));
  });

  it("never drops below one worker", () => {
    withCores(3, () => expect(av1WorkerCount()).toBe(1));
    withCores(2, () => expect(av1WorkerCount()).toBe(1));
    withCores(1, () => expect(av1WorkerCount()).toBe(1));
  });
});

describe("software encoder workers and memory", () => {
  const withNav = (nav: object, run: () => void) => {
    const prev = globalThis.navigator;
    Object.defineProperty(globalThis, "navigator", { value: nav, configurable: true });
    try {
      run();
    } finally {
      Object.defineProperty(globalThis, "navigator", { value: prev, configurable: true });
    }
  };

  it("lets the software encoder use more workers than a hardware one, up to 6", () => {
    withNav({ hardwareConcurrency: 16 }, () => {
      expect(av1WorkerCount(false)).toBe(4);
      expect(av1WorkerCount(true)).toBe(6);
    });
  });

  it("never runs more software workers than the device has GiB of RAM", () => {
    withNav({ hardwareConcurrency: 16, deviceMemory: 2 }, () => expect(av1WorkerCount(true)).toBe(2));
    withNav({ hardwareConcurrency: 16, deviceMemory: 8 }, () => expect(av1WorkerCount(true)).toBe(6));
  });

  it("budgets the queued RGBA by device memory, 192 MiB at most", () => {
    const MIB = 1024 * 1024;
    withNav({}, () => expect(av1PoolQueueBytes()).toBe(192 * MIB)); // not exposed (Firefox)
    withNav({ deviceMemory: 8 }, () => expect(av1PoolQueueBytes()).toBe(192 * MIB));
    withNav({ deviceMemory: 2 }, () => expect(av1PoolQueueBytes()).toBe(128 * MIB));
    withNav({ deviceMemory: 0.25 }, () => expect(av1PoolQueueBytes()).toBe(64 * MIB));
  });
});

describe("rgbaToI444", () => {
  it("produces 4:4:4 planes with BT.709 full-range values", () => {
    const black = rgbaToI444(new Uint8Array(4 * 4 * 4), 4, 4);
    expect(black.length).toBe(3 * 16);
    expect(black[0]).toBe(0); // Y
    expect(black[16]).toBe(128); // U
    expect(black[32]).toBe(128); // V

    const white = rgbaToI444(new Uint8Array(4 * 4 * 4).fill(255), 4, 4);
    expect(white[0]).toBe(255);
    expect(white[16]).toBe(128);
    expect(white[32]).toBe(128);
  });

  it("saturates, not wraps, chroma for pure red and pure blue", () => {
    const px = (r: number, g: number, b: number) => rgbaToI444(new Uint8Array([r, g, b, 255]), 1, 1);
    expect(px(255, 0, 0)[2]).toBe(255); // V of red (was 256 → 0)
    expect(px(0, 0, 255)[1]).toBe(255); // U of blue (was 256 → 0)
  });

  it("keeps odd dimensions at full chroma resolution", () => {
    const out = rgbaToI444(new Uint8Array(5 * 3 * 4), 5, 3);
    expect(out.length).toBe(5 * 3 * 3);
  });
});

describe("rgbaToI44410", () => {
  it("lifts the 8-bit codes to 0–1023 and keeps neutral chroma at 512", () => {
    const black = rgbaToI44410(new Uint8Array(4 * 4 * 4), 4, 4);
    expect(black).toBeInstanceOf(Uint16Array);
    expect(black.length).toBe(3 * 16);
    expect(black[0]).toBe(0); // Y
    expect(black[16]).toBe(512); // U
    expect(black[32]).toBe(512); // V

    const white = rgbaToI44410(new Uint8Array(4 * 4 * 4).fill(255), 4, 4);
    expect(white[0]).toBe(1020);
    expect(white[16]).toBe(512);
    expect(white[32]).toBe(512);
  });

  it("keeps odd dimensions at full chroma resolution", () => {
    const out = rgbaToI44410(new Uint8Array(5 * 3 * 4), 5, 3);
    expect(out.length).toBe(5 * 3 * 3);
  });
});

describe("av1CrfToQuantizer", () => {
  it("maps CRF 25 to qindex 96", () => {
    expect(av1CrfToQuantizer(25)).toBe(96);
    expect(av1CrfToQuantizer(AV1_CRF)).toBe(96);
  });

  it("keeps the delivery quantizer and rate-control budget", () => {
    expect(AV1_QUANTIZER).toBe(96);
    expect(AV1_BITRATE_KBPS).toBe(3800);
    expect(AV1_MAX_BITRATE_KBPS).toBe(7600);
    // One-second reservoir at 3.8 Mbps lets a one-second span reach 3.8 + 3.8 Mbps.
    expect(AV1_RATE_CONTROL_WINDOW_SECS).toBe(1);
  });

  it("clamps to the AV1 qindex range", () => {
    expect(av1CrfToQuantizer(0)).toBe(0);
    expect(av1CrfToQuantizer(63)).toBe(248);
    expect(av1CrfToQuantizer(999)).toBe(255);
  });
});

describe("rgbaToI420", () => {
  it("subsamples chroma over 2×2 blocks with BT.709 full-range values", () => {
    const black = rgbaToI420(new Uint8Array(4 * 4 * 4), 4, 4);
    expect(black.length).toBe(16 + 2 * 4);
    expect(black[0]).toBe(0); // Y
    expect(black[16]).toBe(128); // U
    expect(black[20]).toBe(128); // V

    const white = rgbaToI420(new Uint8Array(4 * 4 * 4).fill(255), 4, 4);
    expect(white[0]).toBe(255);
    expect(white[16]).toBe(128);
    expect(white[20]).toBe(128);
  });
});

describe("av1EncodeSupported", () => {
  it("is false without WebCodecs", async () => {
    expect(await av1EncodeSupported({})).toBe(false);
  });

  it("falls back to Main-profile 4:2:0 when 4:4:4 is unsupported", async () => {
    FakeFrame.formats = [];
    FakeVideoEncoder.configs = [];
    FakeVideoEncoder.encodes = [];
    const env = {
      ...fakeEnv(),
      VideoEncoder: class extends FakeVideoEncoder {
        static async isConfigSupported(config: any) {
          return { supported: String(config.codec).startsWith("av01.0") };
        }
      },
    };
    expect(await av1EncodeSupported(env)).toBe(true);
    expect(FakeFrame.formats).toEqual(["I420"]);

    const result = await encodeAv1Mkv({ source: source(), frameCount: 30, env });
    expect(FakeVideoEncoder.configs[0].codec).toBe("av01.0.01M.08");
    expect(FakeVideoEncoder.encodes[0].frame.format).toBe("I420");
    expect(result.width).toBe(320);
  });

  it("probes High-profile 4:4:4 at quantizer mode", async () => {
    FakeVideoEncoder.probes = [];
    FakeFrame.formats = [];
    expect(await av1EncodeSupported(fakeEnv())).toBe(true);
    expect(FakeVideoEncoder.probes[0].codec).toBe("av01.1.01M.08");
    expect(FakeVideoEncoder.probes[0].bitrateMode).toBe("quantizer");
    expect(FakeFrame.formats).toEqual(["I444"]);
  });
});

describe("av1WebCodecs444Supported", () => {
  it("is false without a WebCodecs video encoder", async () => {
    expect(await av1WebCodecs444Supported({})).toBe(false);
  });

  it("probes the High-profile 4:4:4 config the encoder would use", async () => {
    HighProfileVideoEncoder.probes = [];
    expect(await av1WebCodecs444Supported({ ...fakeEnv(), VideoEncoder: HighProfileVideoEncoder })).toBe(
      true,
    );
    expect(HighProfileVideoEncoder.probes[0].codec).toBe("av01.1.01M.08");
    expect(HighProfileVideoEncoder.probes[0].bitrateMode).toBe("quantizer");
  });

  it("is false when the encoder accepts 4:4:4 but emits no High-profile stream", async () => {
    // `isConfigSupported` is a promise an encoder does not always keep, so
    // the probe reads the profile it actually produced. This fake accepts the
    // config and returns bytes with no sequence header the parser can read —
    // the answer must be "no", which sends the upload page to the wasm
    // encoder instead of silently losing 4:4:4.
    class AcceptsButEncodesNoProfile {
      static async isConfigSupported() {
        return { supported: true };
      }
      encodeQueueSize = 0;
      constructor(private readonly init: { output: (c: any) => void; error: (e: unknown) => void }) {}
      configure() {}
      encode() {
        Promise.resolve().then(() =>
          this.init.output({
            byteLength: 4,
            copyTo: (dest: Uint8Array) => dest.set([0x32, 0x01, 0x00, 0x00]),
            timestamp: 0,
            type: "key",
          }),
        );
      }
      async flush() {}
      close() {}
    }
    const env = { ...fakeEnv(), VideoEncoder: AcceptsButEncodesNoProfile };
    expect(await av1WebCodecs444Supported(env)).toBe(false);
  });

  it("is false when the encoder only accepts Main-profile 4:2:0", async () => {
    const env = {
      ...fakeEnv(),
      VideoEncoder: class extends FakeVideoEncoder {
        static async isConfigSupported(config: any) {
          return { supported: String(config.codec).startsWith("av01.0") };
        }
      },
    };
    expect(await av1WebCodecs444Supported(env)).toBe(false);
  });
});

describe("av1WasmEncodeSupported", () => {
  it("needs WebCodecs audio, not a WebCodecs video encoder", async () => {
    expect(await av1WasmEncodeSupported({ ...fakeEnv(), VideoEncoder: undefined })).toBe(true);
  });

  it("is false when the browser cannot encode Opus", async () => {
    const env = {
      ...fakeEnv(),
      AudioEncoder: class {
        static async isConfigSupported() {
          return { supported: false };
        }
      },
    };
    expect(await av1WasmEncodeSupported(env)).toBe(false);
  });

  it("is false without WebCodecs audio at all", async () => {
    expect(await av1WasmEncodeSupported({})).toBe(false);
  });
});

describe("encodeAv1Mkv", () => {
  it("muxes the encoded chunks into a file the demuxer reads", async () => {
    FakeVideoEncoder.configs = [];
    FakeVideoEncoder.encodes = [];
    const result = await encodeAv1Mkv({
      source: source(),
      frameCount: 30,
      env: fakeEnv(),
    });

    expect(result.hasAudio).toBe(true);
    expect(result.width).toBe(320);
    expect(result.height).toBe(240);
    expect(result.durationMs).toBe(3000);

    // The encoder was configured for 4:4:4 at a real AV1 level, and every
    // frame carries the quantizer. The bitrate is the Firefox fallback for
    // encoders that ignore quantizer mode; Chrome ignores it.
    expect(FakeVideoEncoder.configs[0].codec).toBe("av01.1.01M.08");
    expect(FakeVideoEncoder.configs[0].bitrateMode).toBe("quantizer");
    expect(FakeVideoEncoder.configs[0].bitrate).toBe(4_608_000);
    expect(result.quantizer).toBe(AV1_QUANTIZER);
    expect(result.chroma420).toBe(false);
    expect(FakeVideoEncoder.encodes[0].frame.format).toBe("I444");
    expect(FakeVideoEncoder.encodes[0].frame.codedWidth).toBe(320);
    expect(FakeVideoEncoder.encodes[0].opts.av1.quantizer).toBe(AV1_QUANTIZER);

    const header = parseMkvHeader(result.bytes, result.bytes.length);
    expect(header.docType).toBe("matroska");
    expect(header.video?.codecId).toBe("V_AV1");
    expect(header.video?.width).toBe(320);
    expect(header.audio?.codecId).toBe("A_OPUS");
    expect(header.audio?.channels).toBe(2);
    expect(header.durationNs).toBe(3_000_000_000);

    // av1C came from the real sequence header the fake encoder emitted.
    const codec = parseAv1CodecPrivate(header.video!.codecPrivate);
    const stream = parseAv1Obus(realKeyframe());
    expect(codec).not.toBeNull();
    expect(stream).not.toBeNull();
    // The record describes the stream the frames actually came from — profile,
    // level and depth are read back from the sequence header, not guessed.
    expect(codec!.profile).toBe(stream!.profile);
    expect(codec!.level).toBe(stream!.level);
    expect(codec!.bitDepth).toBe(stream!.bitDepth);
    expect(codec!.bitDepth).toBe(8);

    // Every frame is in the file, keyframes included.
    const samples = demuxAll(result.bytes, header);
    const video = samples.filter((s) => s.trackNumber === 1);
    expect(video.length).toBe(30);
    // 3 s at 10 fps with the default 2 s keyframe interval: frames 0 and 20.
    expect(video.filter((s) => s.keyframe).length).toBe(2);
  });

  it("uses the caller's quantizer and keyframe interval", async () => {
    FakeVideoEncoder.configs = [];
    FakeVideoEncoder.encodes = [];
    const result = await encodeAv1Mkv({
      source: source(),
      frameCount: 30,
      quantizer: 16,
      keyframeIntervalSecs: 1,
      env: fakeEnv(),
    });

    expect(result.quantizer).toBe(16);
    expect(FakeVideoEncoder.encodes[0].opts.av1.quantizer).toBe(16);

    // One second at 10 fps → a keyframe every 10 frames.
    const header = parseMkvHeader(result.bytes, result.bytes.length);
    const video = demuxAll(result.bytes, header).filter((s) => s.trackNumber === 1);
    expect(video.map((s, i) => (s.keyframe ? i : -1)).filter((i) => i >= 0)).toEqual([0, 10, 20]);
  });

  it("encodes video with the wasm rav1e factory and no WebCodecs video", async () => {
    FakeVideoEncoder.configs = [];
    FakeVideoEncoder.encodes = [];
    const gops: any[] = [];
    const wasmAv1 = {
      create: (
        width: number,
        height: number,
        fpsNum: number,
        fpsDen: number,
        quantizer: number,
        bitrateBps: number,
        reservoirFrames: number,
      ) => {
        const gop = { width, height, fpsNum, fpsDen, quantizer, bitrateBps, reservoirFrames, frames: 0 };
        gops.push(gop);
        return {
          pushI444: () => {
            const n = gop.frames++;
            if (n === 0) return [{ data: realKeyframe(), inputFrameno: 0, keyframe: true }];
            return [];
          },
          finish: () => {
            const out = [];
            for (let i = 1; i < gop.frames; i++) {
              out.push({ data: new Uint8Array([0x32, 0x01, 0x00, 0x00]), inputFrameno: i, keyframe: false });
            }
            return out;
          },
          free() {},
        };
      },
    };
    // No WebCodecs video encoder at all: this path must not need one.
    const result = await encodeAv1Mkv({
      source: source(60),
      frameCount: 60,
      wasmAv1,
      env: { ...fakeEnv(), VideoEncoder: undefined, VideoFrame: undefined },
    });

    expect(FakeVideoEncoder.configs).toEqual([]);
    expect(FakeVideoEncoder.encodes).toEqual([]);
    // 60 frames at 10 fps with the default 2 s interval: three GOPs.
    expect(gops.length).toBe(3);
    expect(gops[0]).toMatchObject({
      width: 320,
      height: 240,
      fpsNum: 10,
      fpsDen: 1,
      quantizer: AV1_QUANTIZER,
      bitrateBps: AV1_BITRATE_KBPS * 1000,
      reservoirFrames: 12,
    });
    expect(result.chroma420).toBe(false);

    const header = parseMkvHeader(result.bytes, result.bytes.length);
    const video = demuxAll(result.bytes, header).filter((s) => s.trackNumber === header.video!.trackNumber);
    expect(video.length).toBe(60);
    expect(video.filter((s) => s.keyframe).length).toBe(3);
    expect(video.map((s) => s.timestampNs)).toEqual([...video.map((s) => s.timestampNs)].sort((a, b) => a - b));
  });

  it("muxes chunks from parallel workers in source order", async () => {
    FakeEncodeWorker.instances = [];
    FakeEncodeWorker.failFrom = Number.POSITIVE_INFINITY;
    FakeVideoEncoder.configs = [];
    const previousWorker = (globalThis as any).Worker;
    (globalThis as any).Worker = FakeEncodeWorker;
    try {
      // 60 frames / keyframe every 20 → 3 GOPs on 2 workers: worker 0 gets
      // GOPs 0 and 2, so its chunks are not contiguous.
      const result = await encodeAv1Mkv({
        source: source(60),
        frameCount: 60,
        parallelism: 2,
        keyframeIntervalSecs: 2,
        env: fakeEnv(),
      });

      // No VideoEncoder was built on this thread: the workers did the work.
      expect(FakeVideoEncoder.configs).toEqual([]);
      expect(FakeEncodeWorker.instances.length).toBe(2);

      const header = parseMkvHeader(result.bytes, result.bytes.length);
      const video = demuxAll(result.bytes, header).filter((s) => s.trackNumber === 1);
      expect(video.length).toBe(60);
      // Worker 0 emitted GOP 0 and GOP 2; concatenating per worker would put
      // GOP 2 before GOP 1. The muxer restores source order regardless.
      const timestamps = video.map((s) => s.timestampNs);
      expect(timestamps).toEqual([...timestamps].sort((a, b) => a - b));
      expect(video.filter((s) => s.keyframe).length).toBe(3);
    } finally {
      (globalThis as any).Worker = previousWorker;
    }
  });

  it("runs the wasm encoder inside the pool workers", async () => {
    FakeEncodeWorker.instances = [];
    FakeEncodeWorker.failFrom = Number.POSITIVE_INFINITY;
    const starts: any[] = [];
    const previousWorker = (globalThis as any).Worker;
    class SpyWorker extends FakeEncodeWorker {
      postMessage(msg: any): void {
        if (msg.type === "start") starts.push(msg);
        super.postMessage(msg);
      }
    }
    (globalThis as any).Worker = SpyWorker;
    try {
      const created: number[] = [];
      const result = await encodeAv1Mkv({
        source: source(60),
        frameCount: 60,
        parallelism: 2,
        // Must stay unused: the workers own the rav1e instances.
        wasmAv1: { create: () => { created.push(1); throw new Error("main thread encoded"); } },
        env: fakeEnv(),
      });
      expect(created).toEqual([]);
      expect(starts.length).toBe(2);
      expect(starts.every(
        (m) =>
          m.wasm === true &&
          m.fpsNum === 10 &&
          m.fpsDen === 1 &&
          m.bitrateBps === AV1_BITRATE_KBPS * 1000 &&
          m.reservoirFrames === 12,
      )).toBe(true);
      const header = parseMkvHeader(result.bytes, result.bytes.length);
      const video = demuxAll(result.bytes, header).filter((s) => s.trackNumber === 1);
      expect(video.length).toBe(60);
    } finally {
      (globalThis as any).Worker = previousWorker;
    }
  });

  it("encodes on this thread when the workers cannot start", async () => {
    // No `VideoEncoder` in a worker is the Safari-without-hardware case, and a
    // hardware encoder that refuses a second instance looks the same to us:
    // every worker drops out during the handshake, before a frame is consumed.
    FakeEncodeWorker.instances = [];
    FakeEncodeWorker.failFrom = 0;
    FakeVideoEncoder.configs = [];
    const previousWorker = (globalThis as any).Worker;
    (globalThis as any).Worker = FakeEncodeWorker;
    try {
      const result = await encodeAv1Mkv({
        source: source(80),
        frameCount: 80,
        parallelism: 4,
        // 80 frames at 10 fps is 8 s: four 2-second GOPs, so all four
        // requested workers really are built and each fails its handshake.
        keyframeIntervalSecs: 2,
        env: fakeEnv(),
      });

      expect(FakeEncodeWorker.instances.length).toBe(4);
      expect(FakeEncodeWorker.instances.every((w) => w.terminated)).toBe(true);
      // The fallback is the single on-thread encoder, not a failed upload.
      expect(FakeVideoEncoder.configs.length).toBe(1);
      const header = parseMkvHeader(result.bytes, result.bytes.length);
      const video = demuxAll(result.bytes, header).filter((s) => s.trackNumber === 1);
      expect(video.length).toBe(80);
    } finally {
      (globalThis as any).Worker = previousWorker;
      FakeEncodeWorker.failFrom = Number.POSITIVE_INFINITY;
    }
  });

  it("keeps the workers that did start when one cannot", async () => {
    // Three requested, the third has no encoder: two encode, so the pool is
    // still worth more than the single-thread fallback.
    FakeEncodeWorker.instances = [];
    FakeEncodeWorker.failFrom = 2;
    FakeVideoEncoder.configs = [];
    const previousWorker = (globalThis as any).Worker;
    (globalThis as any).Worker = FakeEncodeWorker;
    try {
      const result = await encodeAv1Mkv({
        source: source(60),
        frameCount: 60,
        parallelism: 3,
        keyframeIntervalSecs: 2,
        env: fakeEnv(),
      });

      expect(FakeEncodeWorker.instances.length).toBe(3);
      expect(FakeEncodeWorker.instances[2].terminated).toBe(true);
      // Two live workers, so no encoder on this thread and no GOP lost.
      expect(FakeVideoEncoder.configs).toEqual([]);
      const header = parseMkvHeader(result.bytes, result.bytes.length);
      const video = demuxAll(result.bytes, header).filter((s) => s.trackNumber === 1);
      expect(video.length).toBe(60);
      expect(video.filter((s) => s.keyframe).length).toBe(3);
    } finally {
      (globalThis as any).Worker = previousWorker;
      FakeEncodeWorker.failFrom = Number.POSITIVE_INFINITY;
    }
  });

  it("encodes single-threaded when the source has one GOP", async () => {
    FakeEncodeWorker.instances = [];
    FakeVideoEncoder.configs = [];
    const previousWorker = (globalThis as any).Worker;
    (globalThis as any).Worker = FakeEncodeWorker;
    try {
      // 20 frames, a keyframe every 20: one GOP, so a pool would have nothing
      // to hand to a second worker.
      await encodeAv1Mkv({
        source: source(20),
        frameCount: 20,
        parallelism: 4,
        env: fakeEnv(),
      });
      expect(FakeEncodeWorker.instances.length).toBe(0);
      expect(FakeVideoEncoder.configs.length).toBe(1);
    } finally {
      (globalThis as any).Worker = previousWorker;
    }
  });

  it("starts a GOP and reconfigures at each file's video mode", async () => {
    FakeVideoEncoder.configs = [];
    FakeVideoEncoder.encodes = [];
    // File A: 320×240 @ 10 fps ×10; file B: 160×120 @ 20 fps ×5 (own timestamps).
    const modes = [
      { w: 320, h: 240, dur: 100_000, n: 10 },
      { w: 160, h: 120, dur: 50_000, n: 5 },
    ];
    const queue = modes.flatMap((m, file) =>
      Array.from({ length: m.n }, (_, i) => ({ m, file, i })),
    );
    let at = 0;
    let pts = 0;
    const keys: Array<[number, number, number]> = [];
    const multi = {
      ...source(),
      hasAudio: false,
      nextFrame() {
        const item = queue[at];
        if (!item) return null;
        const frame = {
          rgba: new Uint8Array(item.m.w * item.m.h * 4),
          pcm: new Uint8Array(0),
          ptsUs: pts,
          index: at++,
          keyframe: false,
          width: item.m.w,
          height: item.m.h,
          durationUs: item.m.dur,
          segmentStart: item.i === 0,
        };
        pts += item.m.dur;
        return frame;
      },
    };
    const result = await encodeAv1Mkv({
      source: multi,
      frameCount: 15,
      env: fakeEnv(),
      onKeyframe: (gop, _rgba, w, h) => keys.push([gop, w, h]),
    });
    expect(keys).toEqual([[0, 320, 240], [1, 160, 120]]);
    expect(FakeVideoEncoder.configs.map((c) => `${c.width}x${c.height}`)).toEqual(["320x240", "160x120"]);
    // Level comes from the largest mode for both configs.
    expect(FakeVideoEncoder.configs[1].codec).toBe(FakeVideoEncoder.configs[0].codec.replace(/\.01M/, ".01M"));
    expect(FakeVideoEncoder.encodes[10].opts.keyFrame).toBe(true);
    expect(FakeVideoEncoder.encodes[10].frame.codedWidth).toBe(160);
    expect(result.width).toBe(320);
    // 10×100 ms + 5×50 ms
    expect(result.durationMs).toBe(1250);
  });

  it("codes a downscaled file at its base size, not the capture size", async () => {
    FakeVideoEncoder.configs = [];
    FakeVideoEncoder.encodes = [];
    let index = 0;
    // A 2× capture of a 320×200 game: the source's own size is the capture's
    // (640×400), but after its integer-scale scan it emits 320×200 frames.
    const scaled = {
      ...source(0, false),
      width: 640,
      height: 400,
      nextFrame() {
        if (index >= 20) return null;
        return {
          rgba: new Uint8Array(320 * 200 * 4),
          pcm: new Uint8Array(0),
          ptsUs: index * 100_000,
          index: index++,
          keyframe: false,
          width: 320,
          height: 200,
        };
      },
    };
    const result = await encodeAv1Mkv({ source: scaled, frameCount: 20, env: fakeEnv() });
    // The capture-size config is replaced at the first keyframe…
    expect(FakeVideoEncoder.configs.map((c) => `${c.width}x${c.height}`)).toEqual([
      "640x400",
      "320x200",
    ]);
    expect(FakeVideoEncoder.encodes.every((e) => e.frame.codedWidth === 320)).toBe(true);
    // …and the track is the coded size, so a player shows native pixels.
    expect([result.width, result.height]).toEqual([320, 200]);
  });

  it("tells the pool worker each GOP's video mode, not only the first of a new size", async () => {
    // GOPs go round-robin, so the worker that takes a later GOP of the small
    // file may last have encoded the large one: every keyframe must carry its mode.
    FakeEncodeWorker.instances = [];
    FakeEncodeWorker.failFrom = Number.POSITIVE_INFINITY;
    const frames: any[] = [];
    class SpyWorker extends FakeEncodeWorker {
      postMessage(msg: any): void {
        if (msg.type === "frame") frames.push(msg);
        super.postMessage(msg);
      }
    }
    const previousWorker = (globalThis as any).Worker;
    (globalThis as any).Worker = SpyWorker;
    try {
      // 20 frames @320×240, then 40 frames @160×120 (two GOPs at 10 fps / 2 s).
      const modes = [
        { w: 320, h: 240, n: 20 },
        { w: 160, h: 120, n: 40 },
      ];
      const queue = modes.flatMap((m) => Array.from({ length: m.n }, (_, i) => ({ m, i })));
      let at = 0;
      const multi = {
        ...source(),
        hasAudio: false,
        nextFrame() {
          const item = queue[at];
          if (!item) return null;
          return {
            rgba: new Uint8Array(item.m.w * item.m.h * 4),
            pcm: new Uint8Array(0),
            ptsUs: at * 100_000,
            index: at++,
            keyframe: false,
            width: item.m.w,
            height: item.m.h,
            durationUs: 100_000,
            segmentStart: item.i === 0,
          };
        },
      };
      await encodeAv1Mkv({ source: multi, frameCount: 60, parallelism: 2, keyframeIntervalSecs: 2, env: fakeEnv() });

      const keys = frames.filter((f) => f.keyFrame);
      expect(keys.map((f) => f.gopIndex)).toEqual([0, 1, 2]);
      expect(keys.map((f) => `${f.config?.width}x${f.config?.height}`)).toEqual(["320x240", "160x120", "160x120"]);
    } finally {
      (globalThis as any).Worker = previousWorker;
    }
  });

  it("keeps every worker busy: the feed is not held up by one worker's window", async () => {
    // Workers that acknowledge nothing until flushed. With a window of a few
    // frames the feed would block on worker 0 after 4 frames and never reach
    // GOP 1 (and this test would hang); a GOP-sized window feeds both at once.
    FakeEncodeWorker.instances = [];
    FakeEncodeWorker.failFrom = Number.POSITIVE_INFINITY;
    const held = new Map<FakeEncodeWorker, any[]>();
    const postedBeforeFlush = new Map<FakeEncodeWorker, number>();
    class HoldingWorker extends FakeEncodeWorker {
      postMessage(msg: any): void {
        if (msg.type === "frame") {
          const list = held.get(this) ?? [];
          list.push(msg);
          held.set(this, list);
          return;
        }
        if (msg.type === "flush") {
          for (const [worker, list] of held) postedBeforeFlush.set(worker, list.length);
          for (const m of held.get(this) ?? []) super.postMessage(m);
        }
        super.postMessage(msg);
      }
    }
    const previousWorker = (globalThis as any).Worker;
    (globalThis as any).Worker = HoldingWorker;
    try {
      // 40 frames at 10 fps, keyframe every 20: two GOPs, one per worker.
      await encodeAv1Mkv({ source: source(40), frameCount: 40, parallelism: 2, keyframeIntervalSecs: 2, env: fakeEnv() });
      expect([...postedBeforeFlush.values()].sort()).toEqual([20, 20]);
    } finally {
      (globalThis as any).Worker = previousWorker;
    }
  });

  it("writes no audio track for a silent AVI", async () => {
    const result = await encodeAv1Mkv({
      source: source(10, false),
      frameCount: 10,
      env: fakeEnv(),
    });
    expect(result.hasAudio).toBe(false);
    const header = parseMkvHeader(result.bytes, result.bytes.length);
    expect(header.audio).toBeNull();
  });

  it("refuses a browser whose encoder rejects the configuration", async () => {
    const env = { ...fakeEnv(), VideoEncoder: class extends FakeVideoEncoder {
      static async isConfigSupported() {
        return { supported: false };
      }
    } };
    await expect(
      encodeAv1Mkv({ source: source(), frameCount: 30, env }),
    ).rejects.toBeInstanceOf(Av1UnsupportedError);
  });
});
