/**
 * Matroska (MKV/WebM) demuxing for the AV1 playback path.
 *
 * Phase B streams an uploaded AV1 + Opus `.mkv` **as it is** — no remux, no
 * second object — so the browser has to understand a container it has no API
 * for. `MediaSource.isTypeSupported` answers true for AV1 in MP4 and WebM and
 * **false for Matroska** (measured), while `<video src="….mkv">` does play the
 * file (undocumented, seen in Chromium and Firefox). That is why the `<video>`
 * path is a fallback and not the design: a `<video>` seek costs 21–29 % of the
 * object and cannot be given a byte budget, while this module is what lets the
 * player fetch the spans it chooses.
 *
 * ## Relationship to the upload check
 *
 * The accept/reject rules live in two other places and must not drift:
 * `worker-ts/src/matroska.ts` (a bounded head walk in the Worker) and
 * `crates/zmbc-inspect/src/container.rs` (the CLI, the farm and the relay).
 * Those answer "is this really AV1 + Opus?"; this one answers "where are the
 * samples", so it goes further — `TimestampScale`, `CodecDelay`, per-track
 * numbers, `DefaultDuration`, `CodecPrivate`, and the Cluster → Block walk with
 * all three lacing modes. Element IDs, the variable-length integer handling and
 * the `DocType` rule are deliberately identical, so a file that passed the
 * upload check demuxes here; three implementations read the same fixtures.
 *
 * ## Shape
 *
 * Everything here is pure: it works on byte arrays that are handed to it, and
 * the fetching (which range, when) lives in the player. That keeps the demuxer
 * unit-testable against the committed `testdata/av1` fixtures with no browser
 * and no network, and it keeps the byte-budget decision in one place.
 *
 * A `Cluster` with an unknown size is rejected rather than handled: every muxer
 * that writes a *file* (as opposed to a live stream) writes real sizes, and the
 * alternative is a second, subtly different incremental parser for a case the
 * platform never produces.
 *
 * ## Seeking
 *
 * Matroska writes its own seek index: a `SeekHead` at the front points at a
 * `Cues` element (usually at the end) holding one time → cluster position pair
 * per keyframe. `parseMkvHeader` reports where that `Cues` is and
 * {@link parseCues} turns it into the index the player seeks with; without one,
 * the player falls back to walking clusters.
 */

/** Structural failure inside an EBML/Matroska stream. */
export class MkvError extends Error {}

// ── EBML element IDs, as written (marker bits kept) ────────────────────────
const EBML_HEADER = 0x1a45dfa3;
const DOC_TYPE = 0x4282;
const SEGMENT = 0x18538067;
const INFO = 0x1549a966;
const TIMESTAMP_SCALE = 0x2ad7b1;
const DURATION = 0x4489;
const TRACKS = 0x1654ae6b;
const TRACK_ENTRY = 0xae;
const TRACK_NUMBER = 0xd7;
const TRACK_TYPE = 0x83;
const CODEC_ID = 0x86;
const CODEC_PRIVATE = 0x63a2;
const CODEC_DELAY = 0x56aa;
const DEFAULT_DURATION = 0x23e383;
const VIDEO = 0xe0;
const PIXEL_WIDTH = 0xb0;
const PIXEL_HEIGHT = 0xba;
const AUDIO = 0xe1;
const SAMPLING_FREQUENCY = 0xb5;
const CHANNELS = 0x9f;
const CLUSTER = 0x1f43b675;
const CLUSTER_TIMESTAMP = 0xe7;
const SEEK_HEAD = 0x114d9b74;
const SEEK = 0x4dbb;
const SEEK_ID = 0x53ab;
const SEEK_POSITION = 0x53ac;
const CUES = 0x1c53bb6b;
const CUE_POINT = 0xbb;
const CUE_TIME = 0xb3;
const CUE_TRACK_POSITIONS = 0xb7;
const CUE_TRACK = 0xf7;
const CUE_CLUSTER_POSITION = 0xf1;
const SIMPLE_BLOCK = 0xa3;
const BLOCK_GROUP = 0xa0;
const BLOCK = 0xa1;
const BLOCK_DURATION = 0x9b;
const REFERENCE_BLOCK = 0xfb;

/** Matroska's default `TimestampScale`: 1 ms, in nanoseconds. */
export const DEFAULT_TIMESTAMP_SCALE_NS = 1_000_000;

/** Matroska `TrackType` values this demuxer cares about. */
export const TRACK_TYPE_VIDEO = 1;
export const TRACK_TYPE_AUDIO = 2;

// ── A cursor over one EBML element's payload ───────────────────────────────

/**
 * A cursor bounded by one element's payload end.
 *
 * Reading past `end` throws, so a wrong size can never make the walk consume a
 * neighbouring element's bytes — the property the Worker's reader has too.
 */
export class EbmlReader {
  pos: number;

  constructor(
    private readonly _bytes: Uint8Array,
    private readonly end: number,
    start: number,
  ) {
    this.pos = start;
  }

  get finished(): boolean {
    return this.pos >= this.end;
  }

  /** Bytes from the cursor to the element's end. */
  get remaining(): number {
    return this.end - this.pos;
  }

  /** One byte, bounds-checked. */
  byte(): number {
    if (this.pos >= this.end) {
      throw new MkvError("unexpected end of data inside an EBML element");
    }
    return this._bytes[this.pos++];
  }

  /**
   * Variable-length integer.
   *
   * `null` means "unknown size" — correct for an element sized as all-ones, and
   * only tolerated for the `Segment`. With `signed`, the EBML-lacing form is
   * decoded instead: a `len`-byte two's-complement delta off the running size.
   */
  vint(maxLen = 8, signed = false): number | null {
    const first = this.byte();
    if (first === 0) {
      throw new MkvError("EBML variable-length integer starts with 0x00");
    }
    const len = Math.clz32(first) - 24 + 1;
    if (len > maxLen) {
      throw new MkvError(`EBML value has ${len} bytes (max ${maxLen})`);
    }
    // len === 8 leaves no value bits in the first byte (its marker bit IS the
    // whole byte), so the mask is 0 — a real muxer writes an 8-byte unknown
    // size as `01 FF FF FF FF FF FF FF`.
    const mask = len >= 8 ? 0 : 0xff >> len;
    let value = first & mask;
    let allBitsSet = (first & mask) === mask;
    for (let i = 1; i < len; i++) {
      const b = this.byte();
      value = value * 256 + b;
      allBitsSet = allBitsSet && b === 0xff;
    }
    if (allBitsSet) return null;
    if (signed) {
      const bits = 7 * len;
      return value - (2 ** bits - 1);
    }
    return value;
  }

  /** Element ID, marker bits kept so it compares against the constants above. */
  id(): number {
    const first = this.byte();
    const len = Math.clz32(first) - 24 + 1;
    if (len > 4) throw new MkvError("EBML element id longer than 4 bytes");
    let id = first;
    for (let i = 1; i < len; i++) id = id * 256 + this.byte();
    return id;
  }

  /**
   * A reader over this element's payload, and this reader skips past it.
   *
   * A `null` size (unknown) runs to the end of the parent, which is how a
   * live-muxed `Segment` is written. `clamp` is for the `Segment` only: its
   * payload is the whole file, always larger than the head window the player
   * reads, so a strict check would reject every file bigger than the window.
   */
  child(size: number | null, clamp = false): EbmlReader {
    const rest = this.end - this.pos;
    let len = size === null ? rest : size;
    if (len > rest) {
      if (!clamp) {
        throw new MkvError(
          `element declares ${len} bytes but only ${rest} remain in the window`,
        );
      }
      len = rest;
    }
    const child = new EbmlReader(this._bytes, this.pos + len, this.pos);
    this.pos += len;
    return child;
  }

  string(size: number | null): string {
    const inner = this.child(size);
    const slice = this._bytes.subarray(inner.pos, inner.end);
    return new TextDecoder().decode(slice).replace(/\0+$/, "");
  }

  uint(size: number | null): number {
    const inner = this.child(size);
    let value = 0;
    while (!inner.finished) value = value * 256 + inner.byte();
    return value;
  }

  /** `Duration` is a float — 4 or 8 bytes. */
  float(size: number | null): number {
    const inner = this.child(size);
    const len = inner.end - inner.pos;
    const view = new DataView(
      this._bytes.buffer,
      this._bytes.byteOffset + inner.pos,
      len,
    );
    if (len === 4) return view.getFloat32(0, false);
    if (len === 8) return view.getFloat64(0, false);
    throw new MkvError(`float element has ${len} bytes (expected 4 or 8)`);
  }

  /** The element's payload as a copy, so the caller can keep it. */
  bytesOf(size: number | null): Uint8Array {
    const inner = this.child(size);
    return this._bytes.slice(inner.pos, inner.end);
  }

  skip(size: number | null): void {
    this.child(size);
  }
}

// ── Header ────────────────────────────────────────────────────────────────

export interface MkvVideoTrack {
  trackNumber: number;
  codecId: string;
  width: number;
  height: number;
  /** `DefaultDuration` in ns, when the muxer wrote one. */
  defaultDurationNs: number | null;
  codecPrivate: Uint8Array | null;
}

export interface MkvAudioTrack {
  trackNumber: number;
  codecId: string;
  channels: number;
  sampleRateHz: number;
  /** Matroska `CodecDelay` in ns — audio to discard from the head. */
  codecDelayNs: number;
  codecPrivate: Uint8Array | null;
}

export interface MkvHeader {
  docType: string;
  /** Declared `Segment` size; `null` when written as "unknown". */
  segmentSize: number | null;
  timestampScaleNs: number;
  durationNs: number | null;
  /** The `V_AV1` track, when there is one. */
  video: MkvVideoTrack | null;
  /** The `A_OPUS` track, when there is one. */
  audio: MkvAudioTrack | null;
  /**
   * Absolute file offset of the first `Cluster` element — where cluster
   * walking starts. (The elements before it — `SeekHead`, `Info`, `Tracks` —
   * are not re-read.)
   */
  clustersStart: number;
  /**
   * Absolute offset of the Segment's first payload byte. `SeekPosition` and
   * `CueClusterPosition` are both relative to it, not to the file.
   */
  segmentDataStart: number;
  /**
   * Absolute offset of the `Cues` element, when the file's `SeekHead` names
   * one. Cues is the container's own seek index — one entry per keyframe — and
   * it is what lets a seek jump straight to the right cluster instead of
   * walking every cluster before it. `null` when the file has no `SeekHead`
   * entry for it, or an entry that points nowhere useful; seeking then falls
   * back to walking clusters.
   */
  cuesOffset: number | null;
}

/** The 19-byte `OpusHead`, as stored in an Opus track's `CodecPrivate`. */
export interface OpusHead {
  version: number;
  channels: number;
  /** Samples at 48 kHz to discard from the head. */
  preSkip: number;
  inputSampleRate: number;
  outputGain: number;
  mappingFamily: number;
}

/**
 * Parse `CodecPrivate` for an Opus track.
 *
 * Matroska stores the Ogg `OpusHead` verbatim, and it is the only place the
 * real channel count and the encoder lookahead come from: a file can declare
 * `Channels = 2` while the bitstream is mono, and dropping the lookahead is
 * what keeps the audio from starting a few milliseconds early. Returns `null`
 * when the private data is absent or not an `OpusHead` — the caller then falls
 * back to the track's `Channels`/`SamplingFrequency` with a zero lookahead.
 */
export function parseOpusHead(codecPrivate: Uint8Array | null): OpusHead | null {
  if (!codecPrivate || codecPrivate.length < 19) return null;
  const magic = "OpusHead";
  for (let i = 0; i < magic.length; i++) {
    if (codecPrivate[i] !== magic.charCodeAt(i)) return null;
  }
  const view = new DataView(
    codecPrivate.buffer,
    codecPrivate.byteOffset,
    codecPrivate.byteLength,
  );
  return {
    version: codecPrivate[8],
    channels: codecPrivate[9],
    preSkip: view.getUint16(10, true),
    inputSampleRate: view.getUint32(12, true),
    outputGain: view.getInt16(16, true),
    mappingFamily: codecPrivate[18],
  };
}

/**
 * Read the head of a Matroska file into an [`MkvHeader`].
 *
 * `fileSize` is used only to refuse a `Segment` that declares more bytes than
 * the object holds (a truncation or a lie) before any of its payload is
 * trusted. Throws {@link MkvError} with an actionable message on anything
 * malformed; missing optional fields stay `null` rather than failing, exactly
 * as the upload check does.
 */
export function parseMkvHeader(bytes: Uint8Array, fileSize: number): MkvHeader {
  const header: MkvHeader = {
    docType: "",
    segmentSize: null,
    timestampScaleNs: DEFAULT_TIMESTAMP_SCALE_NS,
    durationNs: null,
    video: null,
    audio: null,
    clustersStart: 0,
    segmentDataStart: 0,
    cuesOffset: null,
  };

  const root = new EbmlReader(bytes, bytes.length, 0);
  const headerId = root.id();
  if (headerId !== EBML_HEADER) {
    throw new MkvError(
      `not a Matroska file: first EBML element is 0x${headerId
        .toString(16)
        .padStart(8, "0")
        .toUpperCase()}, expected the EBML header`,
    );
  }
  const ebml = root.child(root.vint());
  while (!ebml.finished) {
    const id = ebml.id();
    const size = ebml.vint();
    if (id === DOC_TYPE) header.docType = ebml.string(size);
    else ebml.skip(size);
  }

  let segment: EbmlReader | null = null;
  while (!root.finished) {
    const id = root.id();
    const size = root.vint();
    if (id === SEGMENT) {
      header.segmentSize = size;
      if (size !== null && size > fileSize) {
        throw new MkvError(
          `declared Segment size (${size} bytes) exceeds the file size (${fileSize} bytes)`,
        );
      }
      segment = root.child(size, true);
      // Everything the Segment's own elements reference is measured from here.
      header.segmentDataStart = segment.pos;
      break;
    }
    root.skip(size);
  }
  if (!segment) {
    throw new MkvError("no Segment element found (header-only file?)");
  }

  // `Duration` is in timestamp ticks, and the scale can be written after it —
  // so collect the ticks and convert once, after the whole Info is read.
  let durationTicks: number | null = null;

  while (!segment.finished) {
    const elementStart = segment.pos;
    const id = segment.id();
    const size = segment.vint();
    if (id === CLUSTER) {
      // Everything the demuxer needs precedes the frame data.
      header.clustersStart = elementStart;
      header.durationNs = durationNsOf(durationTicks, header.timestampScaleNs);
      if (header.video === null) {
        throw new MkvError("no V_AV1 video track in the Tracks element");
      }
      return header;
    }
    if (id === INFO) {
      const info = segment.child(size);
      while (!info.finished) {
        const childId = info.id();
        const childSize = info.vint();
        if (childId === TIMESTAMP_SCALE) {
          const scale = info.uint(childSize);
          header.timestampScaleNs =
            scale === 0 ? DEFAULT_TIMESTAMP_SCALE_NS : scale;
        } else if (childId === DURATION) {
          durationTicks = info.float(childSize);
        } else {
          info.skip(childSize);
        }
      }
    } else if (id === SEEK_HEAD) {
      readSeekHead(segment.child(size), header);
    } else if (id === TRACKS) {
      const tracks = segment.child(size);
      while (!tracks.finished) {
        const childId = tracks.id();
        const childSize = tracks.vint();
        if (childId === TRACK_ENTRY) {
          readTrackEntry(tracks.child(childSize), header);
        } else {
          tracks.skip(childSize);
        }
      }
    } else {
      segment.skip(size);
    }
  }

  throw new MkvError(
    "no Cluster inside the scanned window — the Tracks element must precede the frame data",
  );
}

/**
 * Read a `SeekHead`: the file's table of contents.
 *
 * Only the `Cues` entry is kept — the other three (`Info`, `Tracks`, `Tags`)
 * are already read from the head by the walk itself. A position of 0 would point
 * at the Segment's first payload byte, which is the `SeekHead` itself and can
 * never be `Cues`, so it is treated as "no index" rather than followed.
 */
function readSeekHead(head: EbmlReader, header: MkvHeader): void {
  while (!head.finished) {
    const id = head.id();
    const size = head.vint();
    if (id !== SEEK) {
      head.skip(size);
      continue;
    }
    const seek = head.child(size);
    let target = 0;
    let position: number | null = null;
    while (!seek.finished) {
      const childId = seek.id();
      const childSize = seek.vint();
      if (childId === SEEK_ID) {
        const inner = seek.child(childSize);
        target = 0;
        while (!inner.finished) target = target * 256 + inner.byte();
      } else if (childId === SEEK_POSITION) {
        position = seek.uint(childSize);
      } else {
        seek.skip(childSize);
      }
    }
    if (target === CUES && position !== null && position > 0) {
      header.cuesOffset = header.segmentDataStart + position;
    }
  }
}

/** `Info > Duration` (ticks) × `TimestampScale` → nanoseconds. */
export function durationNsOf(ticks: number | null, timestampScaleNs: number): number | null {
  return ticks === null ? null : ticks * timestampScaleNs;
}

function readTrackEntry(entry: EbmlReader, header: MkvHeader): void {
  let trackNumber = 0;
  let trackType = 0;
  let codecId = "";
  let codecPrivate: Uint8Array | null = null;
  let codecDelayNs = 0;
  let width = 0;
  let height = 0;
  let defaultDurationNs: number | null = null;
  let channels = 0;
  let sampleRateHz = 0;

  while (!entry.finished) {
    const id = entry.id();
    const size = entry.vint();
    if (id === TRACK_NUMBER) {
      trackNumber = entry.uint(size);
    } else if (id === TRACK_TYPE) {
      trackType = entry.uint(size);
    } else if (id === CODEC_ID) {
      codecId = entry.string(size);
    } else if (id === CODEC_PRIVATE) {
      codecPrivate = entry.bytesOf(size);
    } else if (id === CODEC_DELAY) {
      codecDelayNs = entry.uint(size);
    } else if (id === DEFAULT_DURATION) {
      defaultDurationNs = entry.uint(size);
    } else if (id === VIDEO) {
      const video = entry.child(size);
      while (!video.finished) {
        const childId = video.id();
        const childSize = video.vint();
        if (childId === PIXEL_WIDTH) width = video.uint(childSize);
        else if (childId === PIXEL_HEIGHT) height = video.uint(childSize);
        else video.skip(childSize);
      }
    } else if (id === AUDIO) {
      const audio = entry.child(size);
      while (!audio.finished) {
        const childId = audio.id();
        const childSize = audio.vint();
        if (childId === CHANNELS) channels = audio.uint(childSize);
        else if (childId === SAMPLING_FREQUENCY) sampleRateHz = audio.float(childSize);
        else audio.skip(childSize);
      }
    } else {
      entry.skip(size);
    }
  }

  if (trackNumber === 0) return;
  if (trackType === TRACK_TYPE_VIDEO && header.video === null && codecId === "V_AV1") {
    header.video = {
      trackNumber,
      codecId,
      width,
      height,
      defaultDurationNs,
      codecPrivate,
    };
  } else if (
    trackType === TRACK_TYPE_AUDIO &&
    header.audio === null &&
    codecId === "A_OPUS"
  ) {
    header.audio = {
      trackNumber,
      codecId,
      channels,
      sampleRateHz,
      codecDelayNs,
      codecPrivate,
    };
  }
}

// ── Clusters ──────────────────────────────────────────────────────────────

/** One demuxed block: one coded frame, after de-lacing. */
export interface MkvSample {
  trackNumber: number;
  /** Presentation timestamp in nanoseconds, from the cluster + block offset. */
  timestampNs: number;
  /**
   * A random-access point: the `SimpleBlock` key flag, or a `BlockGroup` with
   * no `ReferenceBlock`. For a laced video block only the first frame can be
   * one, so the rest are reported as references.
   */
  keyframe: boolean;
  data: Uint8Array;
  /** Absolute file offset of this frame's first byte (counting, diagnostics). */
  offset: number;
}

/** An element header found by scanning from a position in a byte window. */
export interface MkvElement {
  id: number;
  size: number | null;
  /** Offset of the element's first payload byte. */
  dataStart: number;
  /** Offset just past the element's payload (needs a known `size`). */
  end: number;
}

/**
 * Scan one element header at `pos`.
 *
 * Returns `null` when the window does not hold the whole header, which is the
 * caller's signal to re-read from `pos` with a bigger window — the reason this
 * is a function over a caller-supplied buffer rather than a reader that throws.
 */
export function scanElement(bytes: Uint8Array, pos: number): MkvElement | null {
  const reader = new EbmlReader(bytes, bytes.length, pos);
  try {
    const id = reader.id();
    const size = reader.vint();
    const dataStart = reader.pos;
    if (size === null) {
      // Unknown size: only the Segment is allowed to do this, and it is not
      // walked with `scanElement`.
      return null;
    }
    return { id, size, dataStart, end: dataStart + size };
  } catch (e) {
    if (e instanceof MkvError) return null;
    throw e;
  }
}

/** The `Cluster` element ID, for callers walking the Segment. */
export const CLUSTER_ID = CLUSTER;

/** The `Cues` element ID, for callers fetching the seek index. */
export const CUES_ID = CUES;

/** One entry of the container's seek index. */
export interface MkvCue {
  /** The keyframe's time in the segment's timeline, in milliseconds. */
  timeMs: number;
  /** Absolute offset of the `Cluster` element that holds the keyframe. */
  offset: number;
}

/**
 * Parse a `Cues` element into a keyframe index, sorted by time.
 *
 * `bytes` must start at the `Cues` element itself (header included); the
 * offsets it reports are made absolute against `segmentDataStart`, because
 * Matroska stores `CueClusterPosition` relative to the Segment's payload.
 *
 * A cue point is skipped rather than guessed at when it has no `CueTime` or no
 * `CueClusterPosition`, and a cue for a track other than the video one is used
 * only as a fallback: audio and subtitle cues point into the same clusters, so
 * they are still better than no index at all. A malformed `Cues` yields `[]` —
 * losing the index costs a slower seek, which must never cost the playback.
 */
export function parseCues(
  bytes: Uint8Array,
  segmentDataStart: number,
  timestampScaleNs: number,
  videoTrackNumber: number | null,
): MkvCue[] {
  const out: MkvCue[] = [];
  try {
    const reader = new EbmlReader(bytes, bytes.length, 0);
    if (reader.id() !== CUES) return [];
    const cues = reader.child(reader.vint());
    while (!cues.finished) {
      const id = cues.id();
      const size = cues.vint();
      if (id !== CUE_POINT) {
        cues.skip(size);
        continue;
      }
      const cue = readCuePoint(
        cues.child(size),
        segmentDataStart,
        timestampScaleNs,
        videoTrackNumber,
      );
      if (cue) out.push(cue);
    }
  } catch (e) {
    if (e instanceof MkvError) return [];
    throw e;
  }
  out.sort((a, b) => a.timeMs - b.timeMs);
  return out;
}

function readCuePoint(
  point: EbmlReader,
  segmentDataStart: number,
  timestampScaleNs: number,
  videoTrackNumber: number | null,
): MkvCue | null {
  let timeMs: number | null = null;
  /** Cue for another track — used only when this cue has no video position. */
  let other: number | null = null;
  /** Cue for the video track. */
  let video: number | null = null;

  while (!point.finished) {
    const id = point.id();
    const size = point.vint();
    if (id === CUE_TIME) {
      timeMs = (point.uint(size) * timestampScaleNs) / 1e6;
    } else if (id === CUE_TRACK_POSITIONS) {
      const positions = readCueTrackPositions(point.child(size));
      if (positions.clusterPosition !== null) {
        other ??= positions.clusterPosition;
        if (videoTrackNumber === null || positions.track === videoTrackNumber) {
          video ??= positions.clusterPosition;
        }
      }
    } else {
      point.skip(size);
    }
  }

  const clusterPosition = video ?? other;
  if (timeMs === null || clusterPosition === null) return null;
  return { timeMs, offset: segmentDataStart + clusterPosition };
}

function readCueTrackPositions(positions: EbmlReader): {
  track: number | null;
  clusterPosition: number | null;
} {
  let track: number | null = null;
  let clusterPosition: number | null = null;
  while (!positions.finished) {
    const id = positions.id();
    const size = positions.vint();
    if (id === CUE_TRACK) track = positions.uint(size);
    else if (id === CUE_CLUSTER_POSITION) clusterPosition = positions.uint(size);
    else positions.skip(size);
  }
  return { track, clusterPosition };
}

/**
 * Parse one `Cluster`'s payload into samples, in file order.
 *
 * `payloadOffset` is the payload's absolute file offset — the timestamps are
 * cluster-relative and the offsets are only reported, but both have to line up
 * with the bytes the caller actually fetched. Track filtering is the caller's
 * job: a subtitle or a second audio track costs nothing extra here (their bytes
 * are inside a cluster already in hand) and dropping them would mean parsing
 * them anyway to find the end of their block.
 */
export function parseCluster(
  payload: Uint8Array,
  payloadOffset: number,
  timestampScaleNs: number,
): MkvSample[] {
  const out: MkvSample[] = [];
  const cluster = new EbmlReader(payload, payload.length, 0);
  let clusterTimestamp = 0;

  while (!cluster.finished) {
    const id = cluster.id();
    const size = cluster.vint();
    if (id === CLUSTER_TIMESTAMP) {
      clusterTimestamp = cluster.uint(size);
    } else if (id === SIMPLE_BLOCK) {
      const block = cluster.child(size);
      out.push(
        ...readBlock(block, payloadOffset, clusterTimestamp, timestampScaleNs, null, true),
      );
    } else if (id === BLOCK_GROUP) {
      out.push(
        ...readBlockGroup(cluster.child(size), payloadOffset, clusterTimestamp, timestampScaleNs),
      );
    } else {
      cluster.skip(size);
    }
  }
  return out;
}

/**
 * A `BlockGroup`: its `Block`, whether the block is a random-access point, and
 * the `BlockDuration` that spaces laced frames when the track has no
 * `DefaultDuration`.
 */
function readBlockGroup(
  group: EbmlReader,
  payloadOffset: number,
  clusterTimestamp: number,
  timestampScaleNs: number,
): MkvSample[] {
  let block: EbmlReader | null = null;
  let keyframe = true;
  let durationTicks: number | null = null;

  while (!group.finished) {
    const id = group.id();
    const size = group.vint();
    if (id === BLOCK) {
      block = group.child(size);
    } else if (id === BLOCK_DURATION) {
      durationTicks = group.uint(size);
    } else if (id === REFERENCE_BLOCK) {
      // A block that references another is not a random-access point. Its
      // value is the referenced timestamp, which is not needed here.
      keyframe = false;
      group.skip(size);
    } else {
      group.skip(size);
    }
  }
  if (!block) return [];
  return readBlock(
    block,
    payloadOffset,
    clusterTimestamp,
    timestampScaleNs,
    durationTicks,
    keyframe,
  );
}

/**
 * Read one `Block`/`SimpleBlock` into one sample per laced frame.
 *
 * `payloadOffset` is the absolute file offset of the cluster payload these
 * bytes came from: nested readers keep positions relative to that one array, so
 * a frame's offset is `payloadOffset + <its index>`.
 */
function readBlock(
  block: EbmlReader,
  payloadOffset: number,
  clusterTimestamp: number,
  timestampScaleNs: number,
  durationTicks: number | null,
  keyframe: boolean,
): MkvSample[] {
  const trackNumber = block.vint(8);
  if (trackNumber === null) {
    throw new MkvError("block has an unknown track number");
  }
  const relative = readInt16(block);
  const flags = block.byte();
  const key = keyframe && (flags & 0x80) !== 0;
  const lacing = (flags >> 1) & 0x03;

  const timestampNs = (clusterTimestamp + relative) * timestampScaleNs;

  if (lacing === 0) {
    const dataStart = block.pos;
    const data = block.bytesOf(block.remaining);
    return [
      {
        trackNumber,
        timestampNs,
        keyframe: key,
        data,
        offset: payloadOffset + dataStart,
      },
    ];
  }

  const frameCount = block.byte() + 1;
  const sizes: number[] = [];
  if (lacing === 2) {
    // Fixed-size lacing: every frame is `remaining / frameCount`; any remainder
    // at the end of the block is padding.
    const per = Math.floor(block.remaining / frameCount);
    for (let i = 0; i < frameCount; i++) sizes.push(per);
  } else if (lacing === 1) {
    // Xiph lacing: each of the first n-1 sizes is a sum of 0xFF bytes plus one
    // terminator byte; the last frame takes whatever is left.
    for (let i = 0; i < frameCount - 1; i++) {
      let size = 0;
      for (;;) {
        const b = block.byte();
        size += b;
        if (b !== 0xff) break;
      }
      sizes.push(size);
    }
  } else {
    // EBML lacing: the first size is unsigned, the rest are signed deltas off
    // the running total.
    let running = 0;
    for (let i = 0; i < frameCount - 1; i++) {
      const value = block.vint(8, i > 0);
      if (value === null) throw new MkvError("EBML lacing size is unknown");
      running = i === 0 ? value : running + value;
      sizes.push(running);
    }
  }

  if (lacing !== 2) {
    let sum = 0;
    for (const s of sizes) sum += s;
    sizes.push(block.remaining - sum);
  }

  const frameDurationNs = durationTicks === null ? 0 : durationTicks * timestampScaleNs;
  const out: MkvSample[] = [];
  let at = block.pos;
  for (let i = 0; i < sizes.length; i++) {
    const size = sizes[i];
    if (size < 0 || size > block.remaining) {
      throw new MkvError("laced frame sizes overrun the block payload");
    }
    out.push({
      trackNumber,
      timestampNs: timestampNs + i * frameDurationNs,
      // Only the first frame of a laced block can be a random-access point.
      keyframe: key && i === 0,
      data: block.bytesOf(size),
      offset: payloadOffset + at,
    });
    at = block.pos;
  }
  return out;
}

/** Signed 16-bit big-endian: a block's cluster-relative timestamp. */
function readInt16(reader: EbmlReader): number {
  const hi = reader.byte();
  const lo = reader.byte();
  const value = (hi << 8) | lo;
  return value >= 0x8000 ? value - 0x10000 : value;
}
