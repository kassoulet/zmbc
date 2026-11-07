import { describe, expect, it } from "vitest";
import type { MkvHeader } from "zmbc-web-player-shared/mkv-demux";

import {
  ENCODING_REPORT_SCHEMA,
  analyseMkvClusters,
  analyseZmbcGops,
  buildEncodingReport,
  encodingReportFilename,
  encodingReportJson,
  stampedCompressionLevel,
  summariseGops,
  type EncodingReportInput,
  type ReportGop,
} from "../src/encoding-report";

/** EBML size vint for payloads under 127 bytes. */
const vint = (n: number) => [0x80 | n];

/** One `Cluster` element: 4-byte ID, 1-byte size, then the payload. */
const cluster = (...payload: number[]) => [0x1f, 0x43, 0xb6, 0x75, ...vint(payload.length), ...payload];

/** A `SimpleBlock` for `track`, at cluster-relative time 0, with `data`. */
const simpleBlock = (track: number, data: number[]) => [
  0xa3,
  ...vint(4 + data.length),
  0x80 | track, // track number vint
  0x00,
  0x00, // signed int16 block timestamp, relative to the cluster
  0x80, // flags: keyframe
  ...data,
];

const header = (clustersStart: number): MkvHeader => ({
  docType: "matroska",
  segmentSize: null,
  timestampScaleNs: 1_000_000,
  durationNs: 2_000_000_000,
  video: {
    trackNumber: 1,
    codecId: "V_AV1",
    width: 320,
    height: 200,
    defaultDurationNs: 20_000_000,
    codecPrivate: null,
  },
  audio: null,
  clustersStart,
  segmentDataStart: 0,
  cuesOffset: null,
});

const gop = (over: Partial<ReportGop> = {}): ReportGop => ({
  index: 0,
  offset_bytes: 0,
  bytes: 1000,
  frames: 50,
  duration_ms: 1000,
  bitrate_kbps: 8,
  share_pct: 10,
  width: 320,
  height: 200,
  pixel_format: null,
  keyframe: true,
  ...over,
});

describe("analyseMkvClusters", () => {
  it("reports one entry per cluster, counting only the video track", () => {
    const first = cluster(...[0xe7, 0x81, 0x00], ...simpleBlock(1, [1, 2, 3]));
    const second = cluster(...[0xe7, 0x81, 0x00], ...simpleBlock(2, [4, 5, 6]));
    // Audio-only cluster: it still occupies bytes, so it is still reported.
    const bytes = new Uint8Array([...first, ...second]);

    const gops = analyseMkvClusters(bytes, header(0));

    expect(gops).toHaveLength(2);
    expect(gops[0].offset_bytes).toBe(0);
    expect(gops[0].bytes).toBe(first.length);
    expect(gops[0].frames).toBe(1);
    expect(gops[0].keyframe).toBe(true);
    // One frame with no span: the track's DefaultDuration gives it a length.
    expect(gops[0].duration_ms).toBeCloseTo(20, 5);
    expect(gops[0].width).toBe(320);

    expect(gops[1].offset_bytes).toBe(first.length);
    expect(gops[1].frames).toBe(0); // audio block only
    expect(gops[1].keyframe).toBe(true);
    expect(gops[0].share_pct + gops[1].share_pct).toBeGreaterThan(99.9);
  });

  it("starts at the header's first cluster, skipping earlier elements", () => {
    const prefix = [0x18, 0x53, 0x80, 0x67, ...vint(3), 1, 2, 3]; // a SeekHead-ish element
    const bytes = new Uint8Array([...prefix, ...cluster(...simpleBlock(1, [9]))]);

    const gops = analyseMkvClusters(bytes, header(prefix.length));

    expect(gops).toHaveLength(1);
    expect(gops[0].offset_bytes).toBe(prefix.length);
    expect(gops[0].frames).toBe(1);
  });

  it("returns nothing for bytes that hold no clusters", () => {
    expect(analyseMkvClusters(new Uint8Array(0), header(0))).toEqual([]);
  });
});

describe("analyseZmbcGops", () => {
  it("returns no GOPs and no header for a buffer that is not a .zmbc", () => {
    const result = analyseZmbcGops(new Uint8Array(64).fill(7), 64);
    expect(result.header).toBeNull();
    expect(result.gops).toEqual([]);
  });
});

describe("summariseGops", () => {
  it("sums sizes and averages frames and bitrates", () => {
    const summary = summariseGops([
      gop({ bytes: 100, frames: 10, bitrate_kbps: 4 }),
      gop({ index: 1, bytes: 300, frames: 30, bitrate_kbps: 6 }),
    ]);

    expect(summary).toEqual({
      count: 2,
      total_bytes: 400,
      mean_bytes: 200,
      min_bytes: 100,
      max_bytes: 300,
      mean_frames: 20,
      mean_bitrate_kbps: 5,
    });
  });

  it("is null without GOPs, and tolerates GOPs with no timing", () => {
    expect(summariseGops([])).toBeNull();
    const summary = summariseGops([gop({ duration_ms: null, bitrate_kbps: null })]);
    expect(summary?.mean_bitrate_kbps).toBeNull();
  });
});

describe("stampedCompressionLevel", () => {
  it("reads the level the encoder wrote, for the compressor in the header", () => {
    const pairs = [
      ["compression", "zstd"],
      ["compression_level", "19"],
    ] as const;
    expect(stampedCompressionLevel(pairs, "Zstd")).toBe(19);
    expect(stampedCompressionLevel(pairs, "zstd")).toBe(19);
  });

  it("ignores a stamp written by a different compressor", () => {
    const pairs = [
      ["compression", "zstd"],
      ["compression_level", "19"],
    ] as const;
    expect(stampedCompressionLevel(pairs, "Zlib")).toBeNull();
  });

  it("accepts a level with no compressor stamp", () => {
    expect(stampedCompressionLevel([["compression_level", "6"]], "Zlib")).toBe(6);
    expect(stampedCompressionLevel([["compression_level", "0"]], null)).toBe(0);
  });

  it("is null when absent or not a plain integer", () => {
    expect(stampedCompressionLevel([], "Zstd")).toBeNull();
    expect(stampedCompressionLevel([["compression_level", ""]], "Zstd")).toBeNull();
    expect(stampedCompressionLevel([["compression_level", "high"]], "Zstd")).toBeNull();
    expect(stampedCompressionLevel([["compression_level", "19 "]], "Zstd")).toBe(19);
    expect(stampedCompressionLevel([["compression_level", "1e2"]], "Zstd")).toBeNull();
  });
});

describe("buildEncodingReport", () => {
  const input: EncodingReportInput = {
    generatedAt: "2026-10-25T12:00:00.000Z",
    source: {
      kind: "avi",
      container: "AVI (ZMBV capture)",
      files: [{ name: "demo.avi", size_bytes: 40_000_000 }],
      size_bytes: 40_000_000,
      video_codec: "zmbv",
      audio_codec: "pcm_s16le",
      width: 320,
      height: 200,
      pixel_format: null,
      framerate: "70/1",
      framerate_value: 70,
      frame_count: 1400,
      duration_ms: 20_000,
      bitrate_kbps: 16_000,
    },
    encoding: {
      path: "lossless-zmbc",
      video: {
        codec: "zmbv",
        compression: "Zstd",
        compression_level: 19,
        gop_size: 255,
        quantizer: null,
        keyframe_interval_secs: null,
        bitrate_kbps: null,
        max_bitrate_kbps: null,
        encoder: "browser (zmbc-encoder wasm)",
        chroma: null,
        bit_depth: null,
        speed: null,
      },
      audio: {
        codec: "FLAC",
        compression_level: 5,
        bitrate_kbps: null,
        channels: 2,
        sample_rate_hz: 44_100,
      },
      elapsed_ms: 8_000,
    },
    output: {
      name: "demo.zmbc",
      media_type: "zmbc",
      container: "Zmbc/1",
      size_bytes: 10_000,
      duration_ms: 20_000,
      bitrate_kbps: 4,
      gop_count: 6,
    },
    gops: [gop({ bytes: 5000, share_pct: 50 }), gop({ index: 1, bytes: 5000, share_pct: 50 })],
  };

  it("carries the schema, the derived summary and pretty JSON", () => {
    const report = buildEncodingReport(input);

    expect(report.schema).toBe(ENCODING_REPORT_SCHEMA);
    expect(report.generated_at).toBe("2026-10-25T12:00:00.000Z");
    expect(report.output.media_type).toBe("zmbc");
    expect(report.encoding.video.compression_level).toBe(19);
    expect(report.gop_summary?.count).toBe(2);

    const json = JSON.parse(encodingReportJson(report));
    expect(json.schema).toBe(ENCODING_REPORT_SCHEMA);
    expect(json.gops).toHaveLength(2);
    expect(json.gop_summary.total_bytes).toBe(10_000);
  });
});

describe("encodingReportFilename", () => {
  it("replaces the video extension with .report.json", () => {
    expect(encodingReportFilename("u/abc123-demo.zmbc")).toBe("u/abc123-demo.report.json");
    expect(encodingReportFilename("demo.mkv")).toBe("demo.report.json");
  });
});
