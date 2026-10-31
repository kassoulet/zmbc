// Matroska (MKV/WebM) accept check for AV1 renditions — the upload path's
// answer to "is this really AV1 video + Opus audio?".
//
// The Worker cannot run binaries, so this is a bounded EBML walk of the
// object's head rather than `ffprobe`: `Info` and `Tracks` precede the first
// `Cluster` in a front-loaded file (every real muxer writes them there), so a
// few hundred bytes decide the question and the object never has to be
// buffered. The Rust `zmbc-inspect container` check (crates/zmbc-inspect)
// implements the same rules for the CLI, the encode farm and the upload relay;
// both read the same fixtures, so the two cannot drift apart silently.
//
// Extension is NOT evidence: EBML codec IDs are strings inside the file, so
// every claim here comes from the bytes.

/** How much of the object the walk may read. Mirrors the Rust `SCAN_CAP`. */
export const MKV_SCAN_BYTES = 4 * 1024 * 1024;

// ── EBML element IDs (as written, marker bits included) ────────────────────
const EBML_HEADER = 0x1a45dfa3;
const DOC_TYPE = 0x4282;
const SEGMENT = 0x18538067;
const INFO = 0x1549a966;
const TRACKS = 0x1654ae6b;
const CLUSTER = 0x1f43b675;
const TIMESTAMP_SCALE = 0x2ad7b1;
const DURATION = 0x4489;
const TRACK_ENTRY = 0xae;
const TRACK_TYPE = 0x83;
const CODEC_ID = 0x86;
const VIDEO = 0xe0;
const AUDIO = 0xe1;
const PIXEL_WIDTH = 0xb0;
const PIXEL_HEIGHT = 0xba;
const SAMPLING_FREQUENCY = 0xb5;
const CHANNELS = 0x9f;

/** Matroska's default `TimestampScale` (1 ms in nanoseconds). */
const DEFAULT_TIMESTAMP_SCALE = 1_000_000;

export interface MatroskaTrack {
  /** 1 = video, 2 = audio, 17 = subtitle, … */
  trackType: number;
  codecId: string;
  width: number;
  height: number;
  channels: number;
  sampleRateHz: number;
}

export interface MatroskaFile {
  docType: string;
  /** Declared `Segment` size; `null` when the muxer wrote "unknown". */
  segmentSize: number | null;
  timestampScale: number;
  /** `Info > Duration` in timestamp ticks, when present. */
  durationTicks: number | null;
  tracks: MatroskaTrack[];
}

/** What an accepted AV1 rendition reports back (never trusted from a client). */
export interface Av1TrackInfo {
  width: number;
  height: number;
  durationMs: number;
  videoTracks: number;
  audioTracks: number;
}

/** A structural EBML failure. Caught at the parse entry point, reported as a
 *  plain reason string like `parseZmbcStart` does. */
class EbmlError extends Error {}

/**
 * A cursor over one EBML element's bytes.
 *
 * `end` is the element's payload end; reading past it throws, so a malformed
 * size can never make the walk read another element's bytes.
 */
class Reader {
  pos: number;

  constructor(
    private readonly bytes: Uint8Array,
    private readonly end: number,
    start: number
  ) {
    this.pos = start;
  }

  get finished(): boolean {
    return this.pos >= this.end;
  }

  private byte(): number {
    if (this.pos >= this.end) {
      throw new EbmlError('unexpected end of data inside an EBML element');
    }
    return this.bytes[this.pos++];
  }

  /** Variable-length integer. `value === null` means "unknown size". */
  vint(maxLen = 8): number | null {
    const first = this.byte();
    if (first === 0) {
      throw new EbmlError('EBML variable-length integer starts with 0x00');
    }
    const len = Math.clz32(first) - 24 + 1;
    if (len > maxLen) {
      throw new EbmlError(`EBML value has ${len} bytes (max ${maxLen})`);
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
    return allBitsSet ? null : value;
  }

  /** Element ID, marker bits kept (so it compares against the constants). */
  id(): number {
    const first = this.byte();
    const len = Math.clz32(first) - 24 + 1;
    if (len > 4) throw new EbmlError('EBML element id longer than 4 bytes');
    let id = first;
    for (let i = 1; i < len; i++) id = id * 256 + this.byte();
    return id;
  }

  /**
   * A reader over this element's payload. A `null` size (unknown) runs to the
   * end of the parent, which is how a live-muxed Segment is written.
   *
   * `clamp` is for the `Segment` only: its payload is the whole object, which
   * is always larger than the head we read, so a strict check would reject
   * every rendition bigger than the window. The walk then ends at the window
   * and the `Info`/`Tracks` policy reports what was (not) found in it. Value
   * elements stay strict — a size that does not fit means corrupt data, not a
   * window boundary.
   */
  child(size: number | null, clamp = false): Reader {
    const rest = this.end - this.pos;
    let len = size === null ? rest : size;
    if (len > rest) {
      if (!clamp) {
        throw new EbmlError(
          `element declares ${len} bytes but only ${rest} remain in the window`
        );
      }
      len = rest;
    }
    const child = new Reader(this.bytes, this.pos + len, this.pos);
    this.pos += len;
    return child;
  }

  string(size: number | null): string {
    const inner = this.child(size);
    const slice = this.bytes.subarray(inner.pos, inner.end);
    return new TextDecoder().decode(slice).replace(/\0+$/, '');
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
    const view = new DataView(this.bytes.buffer, this.bytes.byteOffset + inner.pos, len);
    if (len === 4) return view.getFloat32(0, false);
    if (len === 8) return view.getFloat64(0, false);
    throw new EbmlError(`float element has ${len} bytes (expected 4 or 8)`);
  }

  skip(size: number | null): void {
    this.child(size);
  }
}

/**
 * Parse the head of an EBML file into a [`MatroskaFile`] — or return a reason
 * string. Structural errors are reasons; missing optional fields stay `null`,
 * so the accept/reject wording lives in [`verifyAv1Matroska`] alone.
 */
export function parseMatroskaStart(bytes: Uint8Array, fileSize: number): MatroskaFile | string {
  const file: MatroskaFile = {
    docType: '',
    segmentSize: null,
    timestampScale: DEFAULT_TIMESTAMP_SCALE,
    durationTicks: null,
    tracks: [],
  };

  try {
    const root = new Reader(bytes, bytes.length, 0);

    // ── EBML header ────────────────────────────────────────────────────
    let headerId: number;
    try {
      headerId = root.id();
    } catch (e) {
      // Not EBML at all (an MP4, a `.zmbc`, garbage): the first id is the
      // tell, so report the reason under the same banner as a wrong DocType.
      return `not a Matroska file: ${e instanceof EbmlError ? e.message : String(e)}`;
    }
    if (headerId !== EBML_HEADER) {
      return `not a Matroska file: first EBML element is 0x${headerId
        .toString(16)
        .padStart(8, '0')
        .toUpperCase()}, expected the EBML header`;
    }
    const header = root.child(root.vint());
    while (!header.finished) {
      const id = header.id();
      const size = header.vint();
      if (id === DOC_TYPE) {
        file.docType = header.string(size);
      } else {
        header.skip(size);
      }
    }

    // ── Segment: the first thing after the header ──────────────────────
    let segment: Reader | null = null;
    while (!root.finished) {
      const id = root.id();
      const size = root.vint();
      if (id === SEGMENT) {
        file.segmentSize = size;
        // The size rule before the payload is trusted: a Segment claiming
        // more than the object holds is a truncation or a lie.
        if (size !== null && size > fileSize) {
          return `declared Segment size (${size} bytes) exceeds the file size (${fileSize} bytes)`;
        }
        segment = root.child(size, true);
        break;
      }
      root.skip(size);
    }
    if (!segment) return 'no Segment element found (file is header-only?)';

    // ── Segment children up to the first Cluster ───────────────────────
    let seenInfo = false;
    let seenTracks = false;
    while (!segment.finished) {
      const id = segment.id();
      const size = segment.vint();
      if (id === CLUSTER) break; // everything the check needs precedes it
      if (id === INFO) {
        const info = segment.child(size);
        seenInfo = true;
        while (!info.finished) {
          const childId = info.id();
          const childSize = info.vint();
          if (childId === TIMESTAMP_SCALE) {
            const scale = info.uint(childSize);
            file.timestampScale = scale === 0 ? DEFAULT_TIMESTAMP_SCALE : scale;
          } else if (childId === DURATION) {
            file.durationTicks = info.float(childSize);
          } else {
            info.skip(childSize);
          }
        }
      } else if (id === TRACKS) {
        const tracks = segment.child(size);
        seenTracks = true;
        while (!tracks.finished) {
          const childId = tracks.id();
          const childSize = tracks.vint();
          if (childId === TRACK_ENTRY) {
            file.tracks.push(readTrackEntry(tracks.child(childSize)));
          } else {
            tracks.skip(childSize);
          }
        }
      } else {
        segment.skip(size);
      }
    }

    // Everything the decision needs has to precede the first Cluster (frame
    // data) — or it is outside the window we read.
    if (!seenTracks) {
      return 'no Tracks element before the first Cluster (or outside the scanned window)';
    }
    if (!seenInfo) {
      return 'no Info element before the first Cluster';
    }

    return file;
  } catch (e) {
    if (e instanceof EbmlError) return e.message;
    throw e;
  }
}

function readTrackEntry(entry: Reader): MatroskaTrack {
  const track: MatroskaTrack = {
    trackType: 0,
    codecId: '',
    width: 0,
    height: 0,
    channels: 0,
    sampleRateHz: 0,
  };
  while (!entry.finished) {
    const id = entry.id();
    const size = entry.vint();
    if (id === TRACK_TYPE) {
      track.trackType = entry.uint(size);
    } else if (id === CODEC_ID) {
      track.codecId = entry.string(size);
    } else if (id === VIDEO) {
      const video = entry.child(size);
      while (!video.finished) {
        const childId = video.id();
        const childSize = video.vint();
        if (childId === PIXEL_WIDTH) track.width = video.uint(childSize);
        else if (childId === PIXEL_HEIGHT) track.height = video.uint(childSize);
        else video.skip(childSize);
      }
    } else if (id === AUDIO) {
      const audio = entry.child(size);
      while (!audio.finished) {
        const childId = audio.id();
        const childSize = audio.vint();
        if (childId === CHANNELS) track.channels = audio.uint(childSize);
        else if (childId === SAMPLING_FREQUENCY) track.sampleRateHz = audio.float(childSize);
        else audio.skip(childSize);
      }
    } else {
      entry.skip(size);
    }
  }
  return track;
}

/**
 * The accept/reject policy, identical to the Rust `verify`: Matroska (or WebM)
 * carrying AV1 video with real geometry, Opus audio, and a resolvable
 * duration. Extra tracks (subtitles, a second audio track) are accepted and
 * ignored — they are common in real captures and harmless. Returns the
 * first failed check as a reason string, else what the check learned.
 */
export function verifyAv1Matroska(file: MatroskaFile): Av1TrackInfo | string {
  if (file.docType !== 'matroska' && file.docType !== 'webm') {
    return `DocType is '${file.docType}', expected 'matroska' (or 'webm')`;
  }

  const videoTracks = file.tracks.filter((t) => t.trackType === 1);
  if (videoTracks.length === 0) return 'no video track';
  for (const track of videoTracks) {
    if (track.codecId !== 'V_AV1') {
      return `video track codec is '${track.codecId}', expected 'V_AV1' (AV1)`;
    }
  }
  const video = videoTracks[0];
  if (video.width === 0 || video.height === 0) {
    return 'video track has no PixelWidth/PixelHeight';
  }

  const audioTracks = file.tracks.filter((t) => t.trackType === 2);
  if (audioTracks.length === 0) {
    return 'no audio track (an Opus track is required)';
  }
  if (!audioTracks.some((t) => t.codecId === 'A_OPUS')) {
    return `audio track codec is '${audioTracks[0].codecId}', expected 'A_OPUS' (Opus)`;
  }

  const durationSecs = durationSecsOf(file);
  if (durationSecs === null) {
    return 'no Info > Duration — the video cannot be catalogued without one';
  }

  return {
    width: video.width,
    height: video.height,
    durationMs: Math.round(durationSecs * 1000),
    videoTracks: videoTracks.length,
    audioTracks: audioTracks.length,
  };
}

/** `Info > Duration` (ticks) × `TimestampScale` (ns) → seconds. */
export function durationSecsOf(file: MatroskaFile): number | null {
  if (file.durationTicks === null) return null;
  const scale = file.timestampScale === 0 ? DEFAULT_TIMESTAMP_SCALE : file.timestampScale;
  return (file.durationTicks * scale) / 1e9;
}

/**
 * Parse + check in one call, for an object's head bytes. Returns the accepted
 * rendition's info, or the reason to reject with.
 */
export function checkAv1Matroska(bytes: Uint8Array, fileSize: number): Av1TrackInfo | string {
  const parsed = parseMatroskaStart(bytes, fileSize);
  if (typeof parsed === 'string') return parsed;
  return verifyAv1Matroska(parsed);
}
