/**
 * @vitest-environment node
 *
 * The AV1 fallback encoder, driven with fake WebCodecs.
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
  av1CodecForSize,
  av1FallbackSupported,
  Av1UnsupportedError,
  encodeAv1Mkv,
  planAv1Budget,
  rgbaToI420,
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
  static async isConfigSupported(config: any) {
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
  encode(_frame: any, opts?: { keyFrame?: boolean }) {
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

class FakeFrame {
  closed = false;
  constructor(public data: Uint8Array, public init: any) {}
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
    expect(av1CodecForSize(320, 240)).toBe("av01.0.01M.08");
    expect(av1CodecForSize(640, 480)).toBe("av01.0.05M.08");
    expect(av1CodecForSize(1280, 720)).toBe("av01.0.08M.08");
    expect(av1CodecForSize(1920, 1080)).toBe("av01.0.09M.08");
    expect(av1CodecForSize(3840, 2160)).toBe("av01.0.13M.08");
  });
});

describe("planAv1Budget", () => {
  it("spends the budget on video after the Opus track", () => {
    // 60 s, 200 MiB → ~27.9 Mbps total, clamped to the 12 Mbps ceiling.
    const short = planAv1Budget(200 * 1024 * 1024, 60);
    expect(short.audioBitrate).toBe(128_000);
    expect(short.videoBitrate).toBe(12_000_000);
    expect(short.fits).toBe(true);

    // 30 min, 200 MiB → ~0.9 Mbps, comfortably inside the clamp.
    const long = planAv1Budget(200 * 1024 * 1024, 1800);
    expect(long.videoBitrate).toBe(Math.round((200 * 1024 * 1024 * 8) / 1800 - 128_000));
    expect(long.fits).toBe(true);
  });

  it("reports when the budget cannot be met at all", () => {
    const impossible = planAv1Budget(20 * 1024 * 1024, 3600); // 20 MiB for an hour
    expect(impossible.videoBitrate).toBe(150_000);
    expect(impossible.fits).toBe(false);
  });
});

describe("rgbaToI420", () => {
  it("produces 4:2:0 planes with BT.601 limited-range values", () => {
    const black = rgbaToI420(new Uint8Array(4 * 4 * 4), 4, 4);
    expect(black.length).toBe(16 + 2 * 4);
    expect(black[0]).toBe(16); // Y
    expect(black[16]).toBe(128); // U
    expect(black[20]).toBe(128); // V

    const white = rgbaToI420(new Uint8Array(4 * 4 * 4).fill(255), 4, 4);
    expect(white[0]).toBe(235);
    expect(white[16]).toBe(128);
    expect(white[20]).toBe(128);
  });

  it("pads odd dimensions into whole chroma samples", () => {
    const out = rgbaToI420(new Uint8Array(5 * 3 * 4), 5, 3);
    expect(out.length).toBe(5 * 3 + 2 * 3 * 2);
  });
});

describe("av1FallbackSupported", () => {
  it("is false without WebCodecs", async () => {
    expect(await av1FallbackSupported({})).toBe(false);
  });

  it("is true when both encoders accept the configuration", async () => {
    expect(await av1FallbackSupported(fakeEnv())).toBe(true);
  });
});

describe("encodeAv1Mkv", () => {
  it("muxes the encoded chunks into a file the demuxer reads", async () => {
    FakeVideoEncoder.configs = [];
    const result = await encodeAv1Mkv({
      source: source(),
      frameCount: 30,
      budgetBytes: 200 * 1024 * 1024,
      env: fakeEnv(),
    });

    expect(result.hasAudio).toBe(true);
    expect(result.width).toBe(320);
    expect(result.height).toBe(240);
    expect(result.durationMs).toBe(3000);

    // The encoder was configured for a real AV1 level at this size.
    expect(FakeVideoEncoder.configs[0].codec).toBe("av01.0.01M.08");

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
    // Two seconds at 10 fps → keyframes on frames 0 and 20.
    expect(video.filter((s) => s.keyframe).length).toBe(2);
  });

  it("writes no audio track for a silent AVI", async () => {
    const result = await encodeAv1Mkv({
      source: source(10, false),
      frameCount: 10,
      budgetBytes: 10 * 1024 * 1024,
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
      encodeAv1Mkv({ source: source(), frameCount: 30, budgetBytes: 1e9, env }),
    ).rejects.toBeInstanceOf(Av1UnsupportedError);
  });
});
