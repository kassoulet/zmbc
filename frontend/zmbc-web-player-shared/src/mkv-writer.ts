/**
 * Write a Matroska file (AV1 video + Opus audio) from encoded frames —
 * the browser's counterpart to the demuxer in `mkv-demux.ts`.
 *
 * Why this exists: the upload page can produce the 0.4.0 AV1 fallback in the
 * browser only if something turns WebCodecs' raw encoder output into a file
 * the platform accepts. `ffmpeg -c copy` is not available there, so this
 * writes the few EBML elements a player (and the upload check) needs:
 *
 *   EBML header → Segment →
 *     SeekHead (Info / Tracks / Cues positions)
 *     Info (TimestampScale, Duration)
 *     Tracks (V_AV1 + A_OPUS, both with CodecPrivate)
 *     Cluster… each starting on a video keyframe, SimpleBlocks inside
 *     Cues (one CuePoint per keyframe cluster — what the player seeks with)
 *
 * The output is deliberately the shape `parseMkvHeader` / `parseCues` read:
 * sizes everywhere (no unknown-size Clusters), a SeekHead **before** the
 * first Cluster (that is where `cuesOffset` comes from), and `Info` +
 * `Tracks` before the frame data (the Worker's bounded accept check scans
 * the head only). `mkv-writer.test.ts` round-trips every write through the
 * demuxer, so the two cannot drift.
 *
 * Timestamps: WebCodecs speaks microseconds; Matroska timestamps are in
 * `TimestampScale` ticks. This writes the conventional 1 ms scale, which is
 * what every other muxer on the platform produces — a 70 Hz DOS capture
 * therefore lands on 14/15 ms boundaries exactly as it does in ffmpeg.
 */
import type { Av1CodecInfo } from "./av1-codec";

// ── Element IDs (as written, marker bits included) ─────────────────────────

const EBML_HEADER = 0x1a45dfa3;
const EBML_VERSION = 0x4286;
const EBML_READ_VERSION = 0x42f7;
const EBML_MAX_ID_LENGTH = 0x42f2;
const EBML_MAX_SIZE_LENGTH = 0x42f3;
const DOC_TYPE = 0x4282;
const DOC_TYPE_VERSION = 0x4287;
const DOC_TYPE_READ_VERSION = 0x4285;

const SEGMENT = 0x18538067;

const SEEK_HEAD = 0x114d9b74;
const SEEK = 0x4dbb;
const SEEK_ID = 0x53ab;
const SEEK_POSITION = 0x53ac;

const INFO = 0x1549a966;
const TIMESTAMP_SCALE = 0x2ad7b1;
const DURATION = 0x4489;
const MUXING_APP = 0x4d80;
const WRITING_APP = 0x5741;

const TRACKS = 0x1654ae6b;
const TRACK_ENTRY = 0xae;
const TRACK_NUMBER = 0xd7;
const TRACK_UID = 0x73c5;
const TRACK_TYPE = 0x83;
const FLAG_LACING = 0x9c;
const CODEC_ID = 0x86;
const CODEC_PRIVATE = 0x63a2;
const CODEC_DELAY = 0x56aa;
const SEEK_PRE_ROLL = 0x56bb;
const DEFAULT_DURATION = 0x23e383;
const VIDEO = 0xe0;
const PIXEL_WIDTH = 0xb0;
const PIXEL_HEIGHT = 0xba;
const AUDIO = 0xe1;
const SAMPLING_FREQUENCY = 0xb5;
const CHANNELS = 0x9f;

const CLUSTER = 0x1f43b675;
const CLUSTER_TIMESTAMP = 0xe7;
const SIMPLE_BLOCK = 0xa3;

const CUES = 0x1c53bb6b;
const CUE_POINT = 0xbb;
const CUE_TIME = 0xb3;
const CUE_TRACK_POSITIONS = 0xb7;
const CUE_TRACK = 0xf7;
const CUE_CLUSTER_POSITION = 0xf1;

/** Matroska's conventional `TimestampScale`: 1 ms, in nanoseconds. */
export const WRITER_TIMESTAMP_SCALE_NS = 1_000_000;

/** `SimpleBlock` relative timestamps are signed 16-bit. */
const MAX_BLOCK_OFFSET_MS = 32_767;

/** Opus decoders need 80 ms of packets before they can start cleanly. */
const OPUS_SEEK_PRE_ROLL_NS = 80_000_000;

/** Video track number, and the audio track's — one of each. */
export const VIDEO_TRACK_NUMBER = 1;
export const AUDIO_TRACK_NUMBER = 2;

// ── Byte building ──────────────────────────────────────────────────────────

/** Growable byte buffer; `finish()` returns the exact-length view. */
class Buf {
  private data = new Uint8Array(1024);
  length = 0;

  push(bytes: Uint8Array): void {
    this.reserve(bytes.length);
    this.data.set(bytes, this.length);
    this.length += bytes.length;
  }

  private reserve(extra: number): void {
    if (this.length + extra <= this.data.length) return;
    let size = this.data.length * 2;
    while (size < this.length + extra) size *= 2;
    const next = new Uint8Array(size);
    next.set(this.data.subarray(0, this.length));
    this.data = next;
  }

  finish(): Uint8Array {
    return this.data.slice(0, this.length);
  }
}

/** Element IDs are 1–4 bytes and already carry their marker bits. */
function idBytes(id: number): Uint8Array {
  if (id <= 0xff) return new Uint8Array([id]);
  if (id <= 0xffff) return new Uint8Array([id >> 8, id & 0xff]);
  if (id <= 0xffffff) return new Uint8Array([id >> 16, (id >> 8) & 0xff, id & 0xff]);
  return new Uint8Array([id >>> 24, (id >> 16) & 0xff, (id >> 8) & 0xff, id & 0xff]);
}

/** Smallest width that holds `value` without using the all-ones "unknown" code. */
function vintWidth(value: number, minWidth = 1): number {
  let width = 1;
  // A width-w VINT holds 7w bits, but an all-ones value means "unknown size",
  // so the largest usable value is 2^(7w) − 1.
  while (width < 8 && value >= 2 ** (7 * width) - 1) width++;
  if (width < minWidth) width = minWidth;
  if (value >= 2 ** (7 * width) - 1) {
    throw new Error(`EBML value ${value} does not fit a ${width}-byte size field`);
  }
  return width;
}

/** EBML variable-length integer with the given width (marker + value bits). */
function vint(value: number, width = vintWidth(value)): Uint8Array {
  if (width < 1 || width > 8) throw new Error(`invalid VINT width ${width}`);
  if (width < 8 && value >= 2 ** (7 * width) - 1) {
    throw new Error(`EBML value ${value} does not fit ${width} bytes`);
  }
  const out = new Uint8Array(width);
  let rest = value;
  for (let i = width - 1; i >= 0; i--) {
    out[i] = rest % 256;
    rest = Math.floor(rest / 256);
  }
  out[0] |= 1 << (8 - width);
  return out;
}

/** Element header (`id` + payload size) followed by `payload`. */
function element(id: number, payload: Uint8Array): Uint8Array {
  const head = new Buf();
  head.push(idBytes(id));
  head.push(vint(payload.length));
  head.push(payload);
  return head.finish();
}

/** Unsigned integer, minimal width unless `width` pins it. */
function uintElement(id: number, value: number, width?: number): Uint8Array {
  let width2 = width ?? 1;
  if (width === undefined) {
    while (width2 < 8 && value >= 2 ** (8 * width2)) width2++;
  }
  const payload = new Uint8Array(width2);
  let rest = value;
  for (let i = width2 - 1; i >= 0; i--) {
    payload[i] = rest % 256;
    rest = Math.floor(rest / 256);
  }
  return element(id, payload);
}

/** 8-byte IEEE double, the EBML float form every muxer uses for Duration. */
function floatElement(id: number, value: number): Uint8Array {
  const payload = new Uint8Array(8);
  new DataView(payload.buffer).setFloat64(0, value, false);
  return element(id, payload);
}

function stringElement(id: number, value: string): Uint8Array {
  return element(id, new TextEncoder().encode(value));
}

function binaryElement(id: number, value: Uint8Array): Uint8Array {
  return element(id, value);
}

// ── Public types ───────────────────────────────────────────────────────────

export interface MkvWriterVideoTrack {
  width: number;
  height: number;
  /** The `av1C` record (`buildAv1CodecPrivate`). */
  codecPrivate: Uint8Array;
  /** Only feeds `DefaultDuration`; the player falls back to timestamps. */
  frameRate?: { num: number; den: number };
}

export interface MkvWriterAudioTrack {
  sampleRate: number;
  channels: number;
  /** The 19-byte `OpusHead` (`buildOpusHead`). */
  codecPrivate: Uint8Array;
  /** Encoder lookahead in samples, written as `CodecDelay`. */
  preSkipSamples?: number;
}

export interface MkvWriterOptions {
  video: MkvWriterVideoTrack;
  audio?: MkvWriterAudioTrack;
  /** `WritingApp`/`MuxingApp`; defaults to `zmbc-web`. */
  writingApp?: string;
}

interface Block {
  /** Absolute timestamp in VINT ticks (1 ms with the default scale). */
  timeMs: number;
  track: number;
  keyframe: boolean;
  data: Uint8Array;
}

interface Cluster {
  timeMs: number;
  blocks: Block[];
}

/**
 * Mux encoded AV1 and Opus chunks into a Matroska file.
 *
 * Chunks are collected and laid out at `finish()`: clusters start on video
 * keyframes, and audio is assigned by timestamp rather than arrival order, so
 * a packet that starts a few milliseconds before a cluster boundary still
 * lands in the cluster it belongs to (with a negative, legal, block offset).
 */
export class MkvWriter {
  private readonly blocks: Block[] = [];
  private readonly warnings: string[] = [];

  constructor(private readonly options: MkvWriterOptions) {
    if (!options.video || options.video.width <= 0 || options.video.height <= 0) {
      throw new Error("MkvWriter: the video track needs a positive width and height");
    }
    if (options.video.codecPrivate.length < 4) {
      throw new Error("MkvWriter: the video CodecPrivate must be an av1C record");
    }
  }

  /** Add one coded AV1 frame. `timestampUs` is the chunk's WebCodecs timestamp. */
  addVideoChunk(data: Uint8Array, timestampUs: number, keyframe: boolean): void {
    if (data.length === 0) throw new Error("MkvWriter: empty video chunk");
    this.blocks.push({ timeMs: Math.round(timestampUs / 1000), track: VIDEO_TRACK_NUMBER, keyframe, data });
  }

  /** Add one coded Opus packet. */
  addAudioChunk(data: Uint8Array, timestampUs: number): void {
    if (!this.options.audio) throw new Error("MkvWriter: no audio track configured");
    if (data.length === 0) throw new Error("MkvWriter: empty audio chunk");
    this.blocks.push({ timeMs: Math.round(timestampUs / 1000), track: AUDIO_TRACK_NUMBER, keyframe: false, data });
  }

  /** Non-fatal layout notes (e.g. an implicit extra cluster). */
  get diagnostics(): readonly string[] {
    return this.warnings;
  }

  /**
   * Serialize the file. `durationUs` is the presentation length; when omitted
   * the last block's timestamp is used, which is a few milliseconds short.
   */
  finish(durationUs?: number): Uint8Array {
    if (this.blocks.length === 0) throw new Error("MkvWriter: no chunks were added");
    const clusters = this.layout();

    const videoTrack = this.videoTrackElement();
    const audioTrack = this.options.audio ? this.audioTrackElement() : null;
    const durationTicks = Math.max(
      0,
      Math.round(((durationUs ?? this.lastTimestampUs()) / 1000)),
    );

    const info = this.infoElement(durationTicks);
    // The SeekHead is a fixed-size record: every position is pinned to 8
    // bytes, so it can be measured before the offsets it points at are known.
    const seekHead = this.seekHeadElement({ info: 0, tracks: 0, cues: 0 });
    const tracks = element(
      TRACKS,
      audioTrack ? concat([videoTrack, audioTrack]) : videoTrack,
    );

    // Offsets are relative to the Segment's data start.
    const seekHeadLength = seekHead.length;
    const infoPosition = seekHeadLength;
    const tracksPosition = infoPosition + info.length;
    const clustersPosition = tracksPosition + tracks.length;

    const clusterBytes: Uint8Array[] = [];
    const cues: Array<{ timeMs: number; position: number }> = [];
    let position = clustersPosition;
    for (const cluster of clusters) {
      const bytes = this.clusterElement(cluster);
      if (cluster.blocks.some((b) => b.track === VIDEO_TRACK_NUMBER && b.keyframe)) {
        cues.push({ timeMs: cluster.timeMs, position });
      }
      clusterBytes.push(bytes);
      position += bytes.length;
    }
    const cuesPosition = position;

    const seekHeadFinal = this.seekHeadElement({
      info: infoPosition,
      tracks: tracksPosition,
      cues: cuesPosition,
    });
    if (seekHeadFinal.length !== seekHeadLength) {
      throw new Error("MkvWriter: SeekHead layout is not stable (internal error)");
    }

    const cuesElement = this.cuesElement(cues);
    const segmentPayload = new Buf();
    segmentPayload.push(seekHeadFinal);
    segmentPayload.push(info);
    segmentPayload.push(tracks);
    for (const bytes of clusterBytes) segmentPayload.push(bytes);
    segmentPayload.push(cuesElement);

    const out = new Buf();
    out.push(this.ebmlHeaderElement());
    out.push(element(SEGMENT, segmentPayload.finish()));
    return out.finish();
  }

  // ── Layout ───────────────────────────────────────────────────────────────

  private lastTimestampUs(): number {
    let last = 0;
    for (const block of this.blocks) last = Math.max(last, block.timeMs);
    return last * 1000;
  }

  /** Split blocks into clusters that start on video keyframes. */
  private layout(): Cluster[] {
    const video = this.blocks.filter((b) => b.track === VIDEO_TRACK_NUMBER);
    const starts = video.filter((b) => b.keyframe).map((b) => b.timeMs);
    if (starts.length === 0) throw new Error("MkvWriter: no video keyframe was added");
    // A file must have a cluster at 0 even if the first keyframe is later.
    if (starts[0] !== 0) starts.unshift(0);
    starts.sort((a, b) => a - b);
    const unique = starts.filter((value, index) => index === 0 || value !== starts[index - 1]);

    const clusters: Cluster[] = unique.map((timeMs) => ({ timeMs, blocks: [] }));
    for (const block of this.blocks) {
      let index = unique.length - 1;
      while (index > 0 && unique[index] > block.timeMs) index--;
      // Keep every block within int16 of its cluster's timestamp: a long GOP
      // (no keyframes) splits at the 32 s mark instead of failing.
      while (block.timeMs - clusters[index].timeMs > MAX_BLOCK_OFFSET_MS) {
        const split = clusters[index].timeMs + MAX_BLOCK_OFFSET_MS;
        clusters.splice(index + 1, 0, { timeMs: split, blocks: [] });
        unique.splice(index + 1, 0, split);
        this.warnings.push(
          `cluster split at ${split} ms: the GOP is longer than the SimpleBlock offset allows`,
        );
        index++;
      }
      clusters[index].blocks.push(block);
    }
    // Stable within a cluster: by time, video before audio at the same time.
    for (const cluster of clusters) {
      cluster.blocks.sort((a, b) => a.timeMs - b.timeMs || a.track - b.track);
    }
    return clusters;
  }

  // ── Elements ─────────────────────────────────────────────────────────────

  private ebmlHeaderElement(): Uint8Array {
    return element(
      EBML_HEADER,
      concat([
        uintElement(EBML_VERSION, 1),
        uintElement(EBML_READ_VERSION, 1),
        uintElement(EBML_MAX_ID_LENGTH, 4),
        uintElement(EBML_MAX_SIZE_LENGTH, 8),
        stringElement(DOC_TYPE, "matroska"),
        uintElement(DOC_TYPE_VERSION, 4),
        uintElement(DOC_TYPE_READ_VERSION, 2),
      ]),
    );
  }

  private seekHeadElement(positions: { info: number; tracks: number; cues: number }): Uint8Array {
    const entry = (target: number, at: number): Uint8Array =>
      element(
        SEEK,
        concat([
          binaryElement(SEEK_ID, idBytes(target)),
          uintElement(SEEK_POSITION, at, 8),
        ]),
      );
    return element(
      SEEK_HEAD,
      concat([entry(INFO, positions.info), entry(TRACKS, positions.tracks), entry(CUES, positions.cues)]),
    );
  }

  private infoElement(durationTicks: number): Uint8Array {
    const app = this.options.writingApp ?? "zmbc-web";
    return element(
      INFO,
      concat([
        uintElement(TIMESTAMP_SCALE, WRITER_TIMESTAMP_SCALE_NS),
        floatElement(DURATION, durationTicks),
        stringElement(MUXING_APP, app),
        stringElement(WRITING_APP, app),
      ]),
    );
  }

  private videoTrackElement(): Uint8Array {
    const video = this.options.video;
    const parts: Uint8Array[] = [
      uintElement(TRACK_NUMBER, VIDEO_TRACK_NUMBER),
      uintElement(TRACK_UID, VIDEO_TRACK_NUMBER),
      uintElement(TRACK_TYPE, 1),
      uintElement(FLAG_LACING, 0),
      stringElement(CODEC_ID, "V_AV1"),
      binaryElement(CODEC_PRIVATE, video.codecPrivate),
    ];
    if (video.frameRate && video.frameRate.num > 0) {
      const nsPerFrame = Math.round((1e9 * video.frameRate.den) / video.frameRate.num);
      parts.push(uintElement(DEFAULT_DURATION, nsPerFrame));
    }
    parts.push(
      element(
        VIDEO,
        concat([uintElement(PIXEL_WIDTH, video.width), uintElement(PIXEL_HEIGHT, video.height)]),
      ),
    );
    return element(TRACK_ENTRY, concat(parts));
  }

  private audioTrackElement(): Uint8Array {
    const audio = this.options.audio!;
    const preSkip = audio.preSkipSamples ?? 0;
    const codecDelayNs = Math.round((preSkip / 48_000) * 1e9);
    return element(
      TRACK_ENTRY,
      concat([
        uintElement(TRACK_NUMBER, AUDIO_TRACK_NUMBER),
        uintElement(TRACK_UID, AUDIO_TRACK_NUMBER),
        uintElement(TRACK_TYPE, 2),
        uintElement(FLAG_LACING, 0),
        stringElement(CODEC_ID, "A_OPUS"),
        binaryElement(CODEC_PRIVATE, audio.codecPrivate),
        uintElement(CODEC_DELAY, codecDelayNs),
        uintElement(SEEK_PRE_ROLL, OPUS_SEEK_PRE_ROLL_NS),
        element(
          AUDIO,
          concat([
            floatElement(SAMPLING_FREQUENCY, audio.sampleRate),
            uintElement(CHANNELS, audio.channels),
          ]),
        ),
      ]),
    );
  }

  private clusterElement(cluster: Cluster): Uint8Array {
    const body = new Buf();
    body.push(uintElement(CLUSTER_TIMESTAMP, cluster.timeMs));
    for (const block of cluster.blocks) {
      const relative = block.timeMs - cluster.timeMs;
      if (relative < -MAX_BLOCK_OFFSET_MS - 1 || relative > MAX_BLOCK_OFFSET_MS) {
        throw new Error(
          `MkvWriter: block at ${block.timeMs} ms is ${relative} ms from its cluster`,
        );
      }
      const payload = new Uint8Array(4 + block.data.length);
      payload[0] = 0x80 | block.track; // track number as a 1-byte VINT
      new DataView(payload.buffer).setInt16(1, relative, false);
      payload[3] = block.keyframe && block.track === VIDEO_TRACK_NUMBER ? 0x80 : 0x00;
      payload.set(block.data, 4);
      body.push(element(SIMPLE_BLOCK, payload));
    }
    return element(CLUSTER, body.finish());
  }

  private cuesElement(cues: Array<{ timeMs: number; position: number }>): Uint8Array {
    const points = cues.map((cue) =>
      element(
        CUE_POINT,
        concat([
          uintElement(CUE_TIME, cue.timeMs),
          element(
            CUE_TRACK_POSITIONS,
            concat([
              uintElement(CUE_TRACK, VIDEO_TRACK_NUMBER),
              uintElement(CUE_CLUSTER_POSITION, cue.position),
            ]),
          ),
        ]),
      ),
    );
    return element(CUES, concat(points));
  }
}

// ── CodecPrivate helpers ──────────────────────────────────────────────────

/**
 * The `OpusHead` Matroska stores verbatim (19 bytes, no channel-mapping table
 * for 1–2 channels): `OpusHead`, version 1, channels, pre-skip, input rate,
 * output gain 0, mapping family 0.
 */
export function buildOpusHead(channels: number, preSkip: number, inputSampleRate: number): Uint8Array {
  if (channels < 1 || channels > 2) {
    throw new Error(`buildOpusHead: mapping family 0 covers 1–2 channels, got ${channels}`);
  }
  const head = new Uint8Array(19);
  head.set(new TextEncoder().encode("OpusHead"), 0);
  head[8] = 1; // version
  head[9] = channels;
  new DataView(head.buffer).setUint16(10, preSkip, true);
  new DataView(head.buffer).setUint32(12, inputSampleRate, true);
  new DataView(head.buffer).setInt16(16, 0, true); // output gain
  head[18] = 0; // mapping family
  return head;
}

/**
 * The `AV1CodecConfigurationRecord` (`av1C`) Matroska stores in
 * `CodecPrivate`, built from the stream's own sequence header.
 *
 * Reading the parameters from `info` (which came from the sequence header
 * OBU) rather than from the encoder configuration is what keeps the record
 * honest: Chrome's encoder chooses the actual level, and a record that
 * disagrees with the bitstream is a decode configuration the player cannot
 * trust.
 */
export function buildAv1CodecPrivate(info: Av1CodecInfo, sequenceHeaderObu: Uint8Array | null): Uint8Array {
  const chromaX = info.profile === 1 ? 0 : 1;
  const chromaY = info.profile === 1 ? 0 : 1;
  const header = new Uint8Array(4);
  header[0] = 0x80 | 1; // marker bit + version 1
  header[1] = ((info.profile & 0x07) << 5) | (info.level & 0x1f);
  header[2] =
    (info.tier === "H" ? 0x80 : 0x00) |
    (info.bitDepth > 8 ? 0x40 : 0x00) |
    (info.bitDepth === 12 ? 0x20 : 0x00) |
    (0x00 << 4) | // monochrome
    (chromaX ? 0x10 : 0x00) |
    (chromaY ? 0x08 : 0x00) |
    0x00; // chroma_sample_position: unknown
  header[3] = 0x00; // reserved + no initial presentation delay
  if (!sequenceHeaderObu) return header;
  // A configuration record's configOBUs must use size-delimited OBUs; the
  // sequence header WebCodecs emits already does.
  const out = new Uint8Array(header.length + sequenceHeaderObu.length);
  out.set(header, 0);
  out.set(sequenceHeaderObu, header.length);
  return out;
}

function concat(parts: Uint8Array[]): Uint8Array {
  let length = 0;
  for (const part of parts) length += part.length;
  const out = new Uint8Array(length);
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
}
