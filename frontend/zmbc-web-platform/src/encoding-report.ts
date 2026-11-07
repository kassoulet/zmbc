/**
 * Encoding report — the JSON sidecar written beside an uploaded video.
 *
 * It answers "what is this file, what encoded it and how, and how did the
 * result come out": the original capture(s), the codecs and their compression
 * settings, the delivered container, and one entry per GOP (offset, size,
 * frames, duration, bitrate, share of the file).
 *
 * Built client-side, from data the upload page already holds: the probe
 * results for the source, the transcode settings, and the encoded bytes —
 * a `.zmbc`'s at-start ZIDX (see `parseGopStats`) or a Matroska file's
 * clusters. The Worker only stores it: it is published next to the video as
 * `<stem>.report.json` and never trusted for catalog fields.
 */

import type { HeaderInfo } from "zmbc-web-player-shared/decoder";
import { audioLabel, compressionLabel } from "zmbc-web-player-shared/format-helpers";
import { parseGopStats, pixelFormatLabel } from "zmbc-web-player-shared/gop-stats";
import {
  CLUSTER_ID,
  parseCluster,
  parseMkvHeader,
  scanElement,
  type MkvHeader,
} from "zmbc-web-player-shared/mkv-demux";

/** Written into every report; bump only when the shape changes. */
export const ENCODING_REPORT_SCHEMA = "zmbc-encoding-report/1";

/** The sidecar's suffix, appended to the video's own stem. */
export const ENCODING_REPORT_SUFFIX = ".report.json";

// ── Types ───────────────────────────────────────────────────────────────

/** One file the video was made from (a single AVI, or the joined parts). */
export interface ReportSourceFile {
  name: string;
  size_bytes: number;
}

export interface ReportSource {
  /** What was ingested: an AVI capture, a `.zmbc`, or a `.mkv`. */
  kind: "avi" | "zmbc" | "mkv";
  container: string;
  files: ReportSourceFile[];
  size_bytes: number;
  video_codec: string;
  audio_codec: string | null;
  width: number;
  height: number;
  pixel_format: string | null;
  /** Rational framerate, as `"70/1"`. */
  framerate: string;
  framerate_value: number | null;
  frame_count: number;
  duration_ms: number;
  /** The source file(s)' overall bitrate, kbps. */
  bitrate_kbps: number | null;
}

export interface ReportVideoEncoding {
  codec: string;
  /** Lossless `.zmbc`: the block compressor (`Zstd` / `Zlib`) and its level. */
  compression: string | null;
  compression_level: number | null;
  /** Frames per GOP (`.zmbc`). */
  gop_size: number | null;
  /** AV1: the per-frame quantizer (0–255) and keyframe interval. For a
   *  rate-controlled encode this is the worst quality the encoder may use. */
  quantizer: number | null;
  keyframe_interval_secs: number | null;
  /** AV1 rate control: mean target bitrate, kbps; null for constant-quantizer. */
  bitrate_kbps: number | null;
  /** AV1 rate control: peak over the reservoir window, kbps. */
  max_bitrate_kbps: number | null;
  /** AV1: which encoder produced the stream (`WebCodecs` / `rav1e (wasm)`). */
  encoder: string | null;
  /** AV1: 4:2:0 or 4:4:4 chroma. */
  chroma: string | null;
  /** AV1: samples per channel (8 or 10). */
  bit_depth: number | null;
  /** rav1e speed preset (0–10, lower = slower/better); null for other encoders. */
  speed: number | null;
}

export interface ReportAudioEncoding {
  codec: string;
  /** FLAC effort (0–8) or Opus target bitrate — whichever applies. */
  compression_level: number | null;
  bitrate_kbps: number | null;
  channels: number | null;
  sample_rate_hz: number | null;
}

export interface ReportEncoding {
  /** Which pipeline produced the delivered file. */
  path: "lossless-zmbc" | "av1-mkv" | "passthrough";
  video: ReportVideoEncoding;
  audio: ReportAudioEncoding | null;
  /** Wall-clock time the browser spent producing it, when known. */
  elapsed_ms: number | null;
}

export interface ReportOutput {
  name: string;
  media_type: "zmbc" | "av1_mkv";
  container: string;
  size_bytes: number;
  duration_ms: number | null;
  /** Overall delivered bitrate, kbps. */
  bitrate_kbps: number | null;
  gop_count: number;
}

export interface ReportGop {
  index: number;
  /** File-absolute offset of the GOP (chunk or cluster). */
  offset_bytes: number;
  /** On-disk size of the GOP, header included. */
  bytes: number;
  frames: number;
  duration_ms: number | null;
  bitrate_kbps: number | null;
  /** Fraction of the delivered file this GOP occupies, in percent. */
  share_pct: number;
  /** Only known where the analysis could read it (see the module doc). */
  width: number | null;
  height: number | null;
  pixel_format: string | null;
  keyframe: boolean;
}

export interface ReportGopSummary {
  count: number;
  total_bytes: number;
  mean_bytes: number;
  min_bytes: number;
  max_bytes: number;
  mean_frames: number;
  mean_bitrate_kbps: number | null;
}

export interface EncodingReport {
  schema: string;
  generated_at: string;
  source: ReportSource;
  encoding: ReportEncoding;
  output: ReportOutput;
  gops: ReportGop[];
  gop_summary: ReportGopSummary | null;
}

export interface EncodingReportInput {
  source: ReportSource;
  encoding: ReportEncoding;
  output: ReportOutput;
  gops: ReportGop[];
  /** Overridable for tests; defaults to now. */
  generatedAt?: string;
}

const round = (value: number, digits = 2): number => {
  const factor = 10 ** digits;
  return Math.round(value * factor) / factor;
};

/** bytes over milliseconds, in kbps — `null` for a zero-length span. */
function kbps(bytes: number, durationMs: number | null | undefined): number | null {
  if (!durationMs || durationMs <= 0 || bytes <= 0) return null;
  return round((bytes * 8) / durationMs);
}

export function summariseGops(gops: ReportGop[]): ReportGopSummary | null {
  if (gops.length === 0) return null;
  const sizes = gops.map((g) => g.bytes);
  const total = sizes.reduce((a, b) => a + b, 0);
  const frames = gops.reduce((a, g) => a + g.frames, 0);
  const timed = gops.filter((g) => g.bitrate_kbps !== null);
  return {
    count: gops.length,
    total_bytes: total,
    mean_bytes: Math.round(total / gops.length),
    min_bytes: Math.min(...sizes),
    max_bytes: Math.max(...sizes),
    mean_frames: round(frames / gops.length),
    mean_bitrate_kbps: timed.length
      ? round(timed.reduce((a, g) => a + (g.bitrate_kbps ?? 0), 0) / timed.length)
      : null,
  };
}

/** Finish the report: the summary is derived, never passed in. */
export function buildEncodingReport(input: EncodingReportInput): EncodingReport {
  return {
    schema: ENCODING_REPORT_SCHEMA,
    generated_at: input.generatedAt ?? new Date().toISOString(),
    source: input.source,
    encoding: input.encoding,
    output: input.output,
    gops: input.gops,
    gop_summary: summariseGops(input.gops),
  };
}

/** Pretty JSON — the sidecar is read by people at least as often as by tools. */
export function encodingReportJson(report: EncodingReport): string {
  return JSON.stringify(report, null, 2);
}

export function encodingReportBlob(report: EncodingReport): Blob {
  return new Blob([encodingReportJson(report)], { type: "application/json" });
}

/** `<stem>.report.json` for a video key or file name. */
export function encodingReportFilename(videoKeyOrName: string): string {
  return `${videoKeyOrName.replace(/\.(zmbc|mkv)$/i, "")}${ENCODING_REPORT_SUFFIX}`;
}

// ── .zmbc analysis ──────────────────────────────────────────────────────

/**
 * One entry per GOP of a `.zmbc`, from its at-start ZIDX.
 *
 * `head` may be only a prefix of the file: the header and the complete index
 * live at the front, so a few MiB describe every GOP's size and frame count.
 * Per-GOP dimensions and pixel format need each GOP's own lead-in, so only
 * the GOPs whose lead-in is inside `head` carry them (the rest inherit
 * nothing rather than being guessed at).
 */
export function analyseZmbcGops(
  head: Uint8Array,
  fileSize: number,
): { header: HeaderInfo | null; gops: ReportGop[] } {
  const stats = parseGopStats(head, fileSize);
  if (!stats) return { header: null, gops: [] };

  const fpsNum = stats.header.framerate_num;
  const fpsDen = stats.header.framerate_den;
  const fps = fpsNum > 0 && fpsDen > 0 ? fpsNum / fpsDen : null;

  const gops = stats.gops.map((gop) => {
    const durationMs = fps && gop.frameCount > 0 ? (gop.frameCount / fps) * 1000 : null;
    const detailed = gop.index < stats.leadinsRead;
    return {
      index: gop.index,
      offset_bytes: gop.offset,
      bytes: gop.chunkSize,
      frames: gop.frameCount,
      duration_ms: durationMs === null ? null : round(durationMs, 1),
      bitrate_kbps: kbps(gop.chunkSize, durationMs),
      share_pct: fileSize > 0 ? round((gop.chunkSize / fileSize) * 100) : 0,
      width: detailed ? gop.width : null,
      height: detailed ? gop.height : null,
      pixel_format: detailed && gop.pixelFormat !== null ? pixelFormatLabel(gop.pixelFormat) : null,
      keyframe: true,
    } satisfies ReportGop;
  });
  return { header: stats.header, gops };
}

/** The source/encoding facts a `.zmbc` header and the transcode settings give. */
export function describeZmbcOutput(opts: {
  header: HeaderInfo;
  /** Only the per-GOP counts are needed; pass `null` for a passthrough. */
  gopCount: number;
}): { container: string; durationMs: number | null; gopCount: number } {
  const { header } = opts;
  const fps = header.framerate_num / header.framerate_den;
  const durationMs =
    Number.isFinite(fps) && fps > 0 && header.frame_count > 0
      ? (header.frame_count / fps) * 1000
      : null;
  return {
    container: `Zmbc/1 · ${compressionLabel(header.compression)}`,
    durationMs,
    gopCount: opts.gopCount > 0 ? opts.gopCount : header.gop_count,
  };
}

/** `"FLAC"` → `"FLAC"`; `0` (no audio) → `null`. */
export function zmbcAudioLabel(codec: number): string | null {
  if (!codec) return null;
  const label = audioLabel(codec);
  return label.startsWith("Unknown") ? null : label;
}

/**
 * The compression level a `.zmbc` records about itself in its META chunk.
 *
 * The web encoder stamps `compression` / `compression_level` when it writes
 * the file, so a `.zmbc` uploaded directly can still say which level produced
 * it — the portal did not encode that file and has no settings to report
 * otherwise.
 *
 * `compressor` is the label read from the header (`"Zstd"` / `"Zlib"`); a
 * stamp written by a different compressor is ignored rather than reported
 * against the header's, so a stale key cannot invent a level.
 */
export function stampedCompressionLevel(
  pairs: readonly (readonly [string, string])[],
  compressor: string | null,
): number | null {
  const meta = new Map(pairs);
  const recorded = meta.get("compression_level");
  if (recorded === undefined) return null;

  const level = Number.parseInt(recorded, 10);
  if (!Number.isFinite(level) || String(level) !== recorded.trim()) return null;

  const recordedCompressor = meta.get("compression");
  if (
    recordedCompressor !== undefined &&
    compressor !== null &&
    recordedCompressor.trim().toLowerCase() !== compressor.trim().toLowerCase()
  ) {
    return null;
  }
  return level;
}

// ── Matroska analysis ───────────────────────────────────────────────────

/**
 * One entry per `Cluster` of an AV1 + Opus Matroska file — the browser
 * encoder starts every cluster with a keyframe, so a cluster is a GOP.
 *
 * `bytes` must be the whole file (clusters are spread through it): the walk
 * reads element headers only, and parses a cluster's blocks for its frame
 * count and timestamp span. A cluster that fails to parse keeps its size and
 * offset with `frames: 0` — one bad cluster must not cost the whole report.
 */
export function analyseMkvClusters(bytes: Uint8Array, parsedHeader?: MkvHeader): ReportGop[] {
  if (bytes.length === 0) return [];
  let header: MkvHeader;
  try {
    header = parsedHeader ?? parseMkvHeader(bytes, bytes.length);
  } catch {
    return [];
  }

  const videoTrack = header.video?.trackNumber ?? null;
  const defaultDurationNs = header.video?.defaultDurationNs ?? null;
  const gops: ReportGop[] = [];

  let pos = header.clustersStart;
  while (pos < bytes.length) {
    const element = scanElement(bytes, pos);
    if (!element) break;
    if (element.id === CLUSTER_ID) {
      const clusterStart = pos;
      const clusterBytes = element.end - clusterStart;
      let frames = 0;
      let firstNs: number | null = null;
      let lastNs: number | null = null;
      let keyframe = true;
      try {
        const samples = parseCluster(
          bytes.subarray(element.dataStart, element.end),
          element.dataStart,
          header.timestampScaleNs,
        );
        for (const sample of samples) {
          if (videoTrack !== null && sample.trackNumber !== videoTrack) continue;
          if (frames === 0) {
            keyframe = sample.keyframe;
            firstNs = sample.timestampNs;
          }
          lastNs = sample.timestampNs;
          frames++;
        }
      } catch {
        // Leave the cluster in the report without frame detail.
      }

      let durationMs: number | null = null;
      if (frames > 1 && firstNs !== null && lastNs !== null) {
        const spanNs = lastNs - firstNs;
        durationMs = spanNs > 0 ? (spanNs / 1e6) * (frames / (frames - 1)) : null;
      } else if (frames === 1 && defaultDurationNs) {
        durationMs = defaultDurationNs / 1e6;
      }

      gops.push({
        index: gops.length,
        offset_bytes: clusterStart,
        bytes: clusterBytes,
        frames,
        duration_ms: durationMs === null ? null : round(durationMs, 1),
        bitrate_kbps: kbps(clusterBytes, durationMs),
        share_pct: bytes.length > 0 ? round((clusterBytes / bytes.length) * 100) : 0,
        width: header.video?.width ?? null,
        height: header.video?.height ?? null,
        pixel_format: null,
        keyframe,
      });
    }
    pos = element.end;
  }
  return gops;
}

/** What a Matroska header alone says about the delivered file. */
export function describeMkvHeader(header: MkvHeader): {
  container: string;
  width: number | null;
  height: number | null;
  videoCodec: string | null;
  audioCodec: string | null;
  channels: number | null;
  sampleRateHz: number | null;
  durationMs: number | null;
  framerateValue: number | null;
} {
  const defaultNs = header.video?.defaultDurationNs ?? null;
  return {
    container: "Matroska (EBML)",
    width: header.video?.width ?? null,
    height: header.video?.height ?? null,
    videoCodec: header.video ? header.video.codecId.replace(/^V_/, "").toLowerCase() : null,
    audioCodec: header.audio ? header.audio.codecId.replace(/^A_/, "").toLowerCase() : null,
    channels: header.audio?.channels ?? null,
    sampleRateHz: header.audio?.sampleRateHz ?? null,
    durationMs: header.durationNs !== null ? header.durationNs / 1e6 : null,
    framerateValue: defaultNs ? 1e9 / defaultNs : null,
  };
}
