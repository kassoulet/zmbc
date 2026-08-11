/// <reference path="./zmbc-decoder-wasm-shim.d.ts" />

import { bppFromPixelFormat } from "./format-helpers";
import { traceFetch, traceReset, traceSummary } from "./fetch-trace";
import { traceGop, traceGopReset, traceGopSummary } from "./gop-trace";

/** Monotonic clock for the boundary timings. `performance` is absent in some
 *  non-browser test environments, where the trace is inert anyway. */
function nowMs(): number {
  return typeof performance !== "undefined" ? performance.now() : Date.now();
}

/**
 * Wasm decoder wrapper — loads .zmbc and decodes frames via stateful API.
 *
 * The web player MUST use **streaming mode** (`loadStreaming()`) for all
 * HTTP-backed loads: fetches the header and the at-start ZIDX index first,
 * then fetches individual GOP frame blocks on demand via HTTP `Range` /
 * `Content-Range` headers.
 *
 * All HTTP reads are batched into aligned chunks of at least
 * `MIN_BATCH_FETCH_SIZE` (1 MiB), served through a small LRU byte-chunk
 * cache on the remote file: `ZmbcRemoteFile.open()` pulls the header, the
 * §E.7 at-start index and the first GOP blocks in ONE request, and every
 * GOP block read (prefetch, cold-start, seek) fetches whole aligned
 * chunks — never a range smaller than 1 MiB — with subsequent reads
 * inside the same chunk served from cache. The decoder additionally
 * coalesces consecutive cold-start / seek-miss blocks (`_fetchBlockBatch`)
 * so a run of small blocks issues a single range request.
 *
 * Fetched blocks are retained in a byte-bounded LRU (`_gopBuffer`) so seeking
 * back into a recently-played block costs no HTTP request.
 *
 * A full-file `load()` is retained only for `loadFromArrayBuffer()` — used
 * when the file is already in memory (e.g. FileReader for drag-and-drop).
 * URL-based loading MUST use `loadStreaming()`.
 */

/** One GOP's decoded audio, carried as a single immutable value.
 *
 *  This used to be five loose fields, repeated in three parallel families
 *  (`_lastAudio*`, `_nextQueueAudio*`, `_cachedFrameAudio*`) plus the worker's
 *  mirror — 20 fields hand-copied between each other at 14 sites. A partial
 *  copy (setting `sampleRate` but forgetting `channels`) was silent and not
 *  expressible as a type error, and both audio-gap bugs fixed in `OPUS.md`
 *  were state-desync bugs of exactly that shape. Passing one value makes the
 *  tuple indivisible. See `OPUS-REVIEW.md` R2a. */
/** A claim on pre-decoding one GOP block.
 *
 *  Validity is the conjunction of both fences that matter: the block is still
 *  the *immediate next* one (playback has not advanced past it and a seek has
 *  not repointed the pipeline), and no seek has bumped the audio generation.
 *
 *  This replaced four hand-placed re-checks of `_isImmediateNextBlock` — before
 *  the fetch, after the fetch, after the decode, and in the catch — whose
 *  completeness depended on remembering to add a fifth alongside any new
 *  `await`. The invariant now lives at the point of mutation, so the number of
 *  awaits stops mattering. Identity also distinguishes two decodes for the same
 *  block index across a seek, which is what the old monotonic
 *  `_backgroundDecodeToken` existed to do. See `OPUS-REVIEW.md` R2b. */
/** What one GOP block's decode produces. Named because `_decodeBlock` and
 *  `_installPreDecode` now share it; it was an inline literal on the former. */
/** The last decode's published state, normalised across execution modes.
 *
 *  `Decoder` runs either worker-backed or in-process, and every accessor used to
 *  re-derive its answer by asking which — `if (worker && workerState) … if
 *  (stateful) … else fallback`, about thirty times over, each repeating the
 *  precedence by hand. The two backends already published the same values, just
 *  under different names (`workerState.lastAudioPcm` vs
 *  `stateful.last_audio_pcm`), so normalising them once lets the accessors read
 *  one field. See `OPUS-REVIEW.md` R2c.
 *
 *  Established when a backend loads, so reading it allocates nothing. */
interface DecoderStateView {
  readonly bpp: number;
  readonly frameCount: number;
  readonly footerIndex: FooterIndexEntry[];
  readonly metadataJson: string | null;
  /** 0 when this backend has not reported per-GOP dimensions yet. */
  readonly lastGopWidth: number;
  readonly lastGopHeight: number;
}

interface BlockDecodeResult {
  allPixels: Uint8Array;
  lastAudio: Uint8Array | null;
  lastAudioPcm: boolean;
  lastAudioSampleRate: number;
  lastAudioChannels: number;
  lastGopWidth: number;
  lastGopHeight: number;
}

interface PreDecodeLease {
  readonly blockIndex: number;
  readonly generation: number;
  /** The block's bytes, captured **with** the index rather than read from
   *  `_prefetchBlockBytes` later.
   *
   *  This binding is load-bearing. The pointer and the bytes are two fields
   *  that `_ensurePrefetchPipeline` updates together; reading the index at
   *  launch and the bytes at decode time leaves a window where they describe
   *  different blocks, and decoding one block's bytes under another's label is
   *  precisely the "second GOP plays in a loop" defect. Capturing both at once
   *  makes that divergence unrepresentable. */
  readonly bytes: Promise<Uint8Array>;
}

export interface GopAudio {
  /** Planar f32 PCM when `isPcm`, otherwise the codec's compressed bytes. */
  readonly bytes: Uint8Array;
  readonly isPcm: boolean;
  /** Sample rate of PCM audio; 0 for compressed. */
  readonly sampleRate: number;
  /** Channel count of PCM audio; 0 for compressed. */
  readonly channels: number;
  /** Absolute frame number of the GOP this audio belongs to. */
  readonly startFrame: number;
}

export interface HeaderInfo {
  width: number;
  height: number;
  framerate_num: number;
  framerate_den: number;
  pixel_format: number;
  compression: number;
  audio_codec: number;
  audio_channels: number;
  audio_sample_rate: number;
  audio_bits_per_sample: number;
  flags: number;
  frame_count: number;
  /** §E.7: GOP count (u24 LE; 0 = unknown, e.g. not yet back-patched). */
  gop_count: number;
  /** Display aspect ratio: 0x00 = square, 0x01 = 4:3. */
  display_aspect_ratio: number;
}

/** Metadata parsed from a .zmbc file's embedded metadata block. */
export interface ZmbcMetadata {
  title?: string;
  author?: string;
  capture_date?: string;
  description?: string;
  tags?: string[];
  pouet_id?: number;
  /** 0-indexed frame number of the keyframe to use as a thumbnail. */
  thumbnail_keyframe?: number;
}

export interface FooterIndexEntry {
  offset: number;
  is_keyframe: boolean;
  /** Number of video frames in this GOP (always present in the §E.7
   *  at-start 5-byte entries). 0 means "use the GOP lead-in's count".
   *  Per-GOP counts let far seeks map a target frame to its containing
   *  GOP without decoding GOPs linearly from block 0. */
  frame_count?: number;
}

/** Bundled per-frame record returned by `Decoder.decodeFrameAt()`.
 *  `width`/`height` are the GOP's own dims (equal to
 *  `header.width`/`header.height` for single-res files; tracks each
 *  GOP's own dims for multi-res files). `audio` is
 *  `null` when the current GOP carries no audio payload; direct Opus GOPs
 *  expose interleaved f32 PCM through `audio` and the `audioPcm` metadata;
 *  `audioStartFrame`
 *  is the absolute (0-indexed) frame number of the GOP's first frame,
 *  used by the player for A/V offset derivation. */
export interface DecodedFrameAt {
  pixels: Uint8Array;
  width: number;
  height: number;
  audio: Uint8Array | null;
  audioPcm?: boolean;
  audioSampleRate?: number;
  audioChannels?: number;
  audioStartFrame: number;
}

interface ZmbcWasmDecoder {
  /** Full-file constructor. */
  new(buffer: Uint8Array): ZmbcWasmDecoder;
  /** Streaming constructor: header bytes + index entries. */
  newStreaming(headerBuf: Uint8Array, indexEntries: FooterIndexEntry[]): ZmbcWasmDecoder;
  readonly header: HeaderInfo;
  readonly frame_count: number;
  readonly bpp: number;
  readonly footer_index: FooterIndexEntry[] | null;
  decode_frame(index: number): Uint8Array;
  /** Decode a single frame block's raw bytes (streaming mode). */
  decode_frame_block(blockBytes: Uint8Array): Uint8Array;
  /** Metadata JSON string (title, author, tags, etc.), or null. */
  readonly metadata_json: string | null;
  /** Audio bytes from the most recent GOP: compressed FLAC or direct PCM. */
  readonly last_audio: Uint8Array;
  /** True when last_audio contains interleaved little-endian f32 PCM. */
  readonly last_audio_pcm?: boolean;
  /** Sample rate of direct PCM audio, or 0 for compressed/no audio. */
  readonly last_audio_sample_rate?: number;
  /** Channel count of direct PCM audio, or 0 for compressed/no audio. */
  readonly last_audio_channels?: number;
  /** Frame number of the first frame of the GOP that produced last_audio. */
  readonly last_audio_start_frame: number;
  /** Width (px) of the most recently decoded GOP block's frames; equal to
   *  `header.width` for single-res files. */
  readonly last_gop_width: number;
  /** Height (px) of the most recently decoded GOP block's frames;
   *  symmetric with [`last_gop_width`]. */
  readonly last_gop_height: number;
  /** wasm-bindgen-generated: releases the Rust struct's WASM memory. Call
   *  when the decoder is no longer needed. */
  free(): void;
}

/** Free-function API (fallback when stateful decoder isn't available). */
interface WasmFallback {
  init(buffer: Uint8Array): HeaderInfo;
  decode_frame(buffer: Uint8Array, index: number, bpp: number): Uint8Array;
  parse_footer_index(buffer: Uint8Array): FooterIndexEntry[] | null;
  decode_range(buffer: Uint8Array, byte_offset: number, max_frames: number, bpp: number): Uint8Array;
}

/** Modern wasm-bindgen exports (stateful decoder + standalone helpers). */
interface WasmApiExports {
  /** Stateful decoder class for full-file and streaming decode. */
  ZmbcWasmDecoder: ZmbcWasmDecoder & { new(buffer: Uint8Array): ZmbcWasmDecoder };
  /**
   * Validate a .zmbc header buffer and return parsed HeaderInfo.
   * Replaces the duplicated ~100-line `ZmbcRemoteFile.parseHeader()` in TS
   * with a single WASM call that delegates to `zmbc_core::ZmbcHeader::read_auto()`.
   */
  validate_header_bytes(headerBuf: Uint8Array): HeaderInfo;
}

type WasmAPI = WasmApiExports & WasmFallback;

// ── Constants ───────────────────────────────────────────────────────────────

/** Chunk header wrapper: 12 bytes (name + length + CRC-32C).
 *  The ZMBC chunk wraps 32 bytes of header content (HEADER_SIZE - MAGIC.len()).
 *  Total first-chunk size = 12 + 32 = 44 bytes. */
const CHUNK_HEADER_SIZE = 12;
/** Size of the flat ZMBC header content in bytes (§3.1, 36 bytes):
 *  magic(4) + version(2) + width(2) + height(2) +
 *  pixel_format(1) + compression(1) + audio_codec(1) +
 *  audio_channels(1) + audio_bits_per_sample(1) + audio_sample_rate(4) +
 *  framerate_num(4) + framerate_den(4) + frame_count(4) + flags(1) +
 *  display_aspect_ratio(1) + reserved(3). */
const HEADER_SIZE = 36;
/** File-absolute byte offset where the first GOP chunk starts.
 *  CHUNK_HEADER_SIZE + (HEADER_SIZE - 4) = 12 + 32 = 44. */
const FIRST_GOP_OFFSET = CHUNK_HEADER_SIZE + (HEADER_SIZE - 4);
/** §E.7 at-start ZIDX chunk: `u32 entry_count` prefix size. */
const ZIDX_AT_START_COUNT_SIZE = 4;
/** §E.7 at-start ZIDX entry size: `u32 keyframe_block_size | u8 frame_count`
 *  (one entry per GOP block). */
const ZIDX_AT_START_ENTRY_SIZE = 5;

/** CRC-32C (Castagnoli) — the chunk-header checksum used across the format
 *  (`crc32c` crate on the Rust side). A mismatch on the ZIDX chunk marks
 *  the index as bogus. */
const CRC32C_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) {
      c = c & 1 ? 0x82f63b78 ^ (c >>> 1) : c >>> 1;
    }
    table[n] = c >>> 0;
  }
  return table;
})();

export function crc32c(data: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < data.length; i++) {
    crc = CRC32C_TABLE[(crc ^ data[i]) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

/** Minimum byte range to fetch in a single Range request (1 MiB).
 *  The remote file rounds every read up to a whole aligned chunk of at
 *  least this size and caches the surplus, so no request below 1 MiB ever
 *  hits the network — a run of small GOP blocks costs one request, and
 *  tiny control-plane reads (header, index) ride along in the first
 *  chunk. 1 MiB matches typical GOP-block sizes (~0.5-1 MB at the default
 *  500-frame GOP), so it does not meaningfully over-fetch. */
const MIN_BATCH_FETCH_SIZE = 1024 * 1024;

// ── Inner-ZMBV chunk flag byte (per-delta short-circuit, §6.15) ────────────

/**
 * Bit layout of the first decompressed byte of each inner-ZMBV chunk
 * (keyframe body, delta body). Bits 4-7 are reserved per
 * `docs/FORMAT.md` §Spec Notes E2.
 *
 * Bit 3 (`SKIP_FRAME`) was unused pre-§6.15 and is now a per-delta
 * in-band short-circuit: when set on a delta-only chunk (bit 0
 * unset, bit 1 unset), the chunk is exactly 1 byte on the wire
 * (just the flag byte) and the decoder reuses the prior delta's
 * pixel buffer byte-exact. Combinatons SKIP|KEYFRAME and
 * SKIP|HAS_PALETTE are reserved as malformed — see
 * `zmbc-core/src/decode.rs::INNER_FLAG_SKIP_FRAME` for the rustdoc.
 *
 * The bit values must stay byte-exact equal to
 * `zmbc-core/src/decode.rs`:
 *   - `0x01` and `0x02` are inline `(flags & 0x01 / 0x02)` literals
 *     throughout `apply_inner_keyframe_body` and `apply_delta`;
 *   - `0x04` is `SUB_FILTER_FLAG` (`pub const` in decode.rs);
 *   - `0x08` is `INNER_FLAG_SKIP_FRAME` (`pub const` in decode.rs,
 *     §6.15).
 *
 * No current consumer in the JS playback path — the WASM
 * `decode_gop_atomic` already handles SKIP-frame chunks transparently
 * (Rust `apply_delta` early-returns `Ok(1)`). This helper exists for
 * any future streaming pre-scanner / OSD telemetry / cross-language
 * fixture-gen that wants per-chunk semantics without round-tripping
 * the actual compressed buffer through the full WASM pipeline.
 */
export const INNER_CHUNK_FLAGS = {
  KEYFRAME: 0x01,
  HAS_PALETTE: 0x02,
  SUB_FILTER: 0x04,
  SKIP_FRAME: 0x08,
} as const;

/**
 * Top-level aliases mirroring the Rust `INNER_FLAG_*` named constants
 * in `zmbc-core/src/decode.rs`. Search-friendliness: a repo-wide grep
 * for `INNER_FLAG_SKIP_FRAME` lands on this line in TS AND on the
 * matching Rust declaration. Prefer `INNER_CHUNK_FLAGS.SKIP_FRAME`
 * for new code that needs the full bit mapping; the top-level alias
 * is provided for symmetry with the Rust naming convention only.
 */
export const INNER_FLAG_KEYFRAME   = INNER_CHUNK_FLAGS.KEYFRAME    as 0x01;
export const INNER_FLAG_HAS_PALETTE = INNER_CHUNK_FLAGS.HAS_PALETTE as 0x02;
export const INNER_FLAG_SUB_FILTER  = INNER_CHUNK_FLAGS.SUB_FILTER as 0x04;
export const INNER_FLAG_SKIP_FRAME  = INNER_CHUNK_FLAGS.SKIP_FRAME as 0x08;

/** Parsed view of an inner-ZMBV chunk flag byte. */
export interface InnerChunkFlagInfo {
  isKeyframe: boolean;
  hasPalette: boolean;
  subFilter: boolean;
  isSkipFrame: boolean;
}

/**
 * Classify an inner-ZMBV chunk from its leading flag byte (the first
 * decompressed byte of a per-frame chunk). Pure function — does NOT
 * decompress the chunk; caller's responsibility to supply the
 * underlying decompressed first byte.
 *
 * The helper is intentionally a pure utility: it does NOT walk the
 * inner-ZMBV opcode stream, decode the palette, or apply per-block
 * deltas — those live entirely in WASM/Rust. This helper exists for
 * wire-format introspection (tests, telemetry, future streaming pre-
 * scanner) where you only have the per-chunk flag byte in hand.
 *
 * Input validation: throws `RangeError` on non-integer or out-of-
 * byte-range input. `NaN`, `-1`, `256`, and `> 0xFF` are all
 * rejected — JavaScript's bitwise operators coerce non-ints to int32
 * in surprising ways (`NaN & 0x08 === 0` is false-positive), so a
 * defensive guard surfaces caller bugs at the boundary instead of
 * silently producing all-false flags.
 */
export function classifyInnerChunkFlag(flagByte: number): InnerChunkFlagInfo {
  if (!Number.isInteger(flagByte) || flagByte < 0 || flagByte > 0xFF) {
    throw new RangeError(
      `classifyInnerChunkFlag requires an integer byte (0..=0xFF), got ${flagByte}`,
    );
  }
  return {
    isKeyframe: (flagByte & INNER_CHUNK_FLAGS.KEYFRAME) !== 0,
    hasPalette: (flagByte & INNER_CHUNK_FLAGS.HAS_PALETTE) !== 0,
    subFilter: (flagByte & INNER_CHUNK_FLAGS.SUB_FILTER) !== 0,
    isSkipFrame: (flagByte & INNER_CHUNK_FLAGS.SKIP_FRAME) !== 0,
  };
}

// ── Range-request helper ────────────────────────────────────────────────────

/**
 * Fetches a byte range from a URL via `Range` header.
 * Returns the response body as a `Uint8Array`.
 */
async function fetchRange(url: string, start: number, end?: number, kind = "video-range"): Promise<Uint8Array> {
  const headers: Record<string, string> = {};
  if (end !== undefined) {
    headers["Range"] = `bytes=${start}-${end}`;
  } else {
    headers["Range"] = `bytes=${start}-`;
  }
  const resp = await fetch(url, { headers });
  if (!resp.ok && resp.status !== 206) {
    traceFetch({
      kind,
      url,
      rangeStart: start,
      rangeEnd: end,
      status: resp.status,
      error: `HTTP ${resp.status}`,
    });
    throw new Error(`Range request failed: HTTP ${resp.status}`);
  }
  const buf = new Uint8Array(await resp.arrayBuffer());
  traceFetch({ kind, url, rangeStart: start, rangeEnd: end, bytes: buf.length, status: resp.status });
  // Defensive: a compliant server answers a bounded Range request with
  // HTTP 206 and exactly the requested byte count. HTTP 200 means the
  // server ignored the Range header and sent the WHOLE file — accepting
  // that would silently misalign every block slice computed from this
  // response. Streaming is gated on `supportsRange` at load (the initial
  // `bytes=0-N` probe throws here and flips it to false), so this is
  // unlikely to fire, but it makes the misbehaviour loud instead of
  // producing corrupt decode (OPUS-REVIEW finding 9e).
  //
  // NOTE: only BOUNDED ranges (`end` set) are checked. The open-ended
  // `bytes=start-` tail-scan fetches below can't verify length without the
  // total file size, so a 200 full-body on those would still slip through
  // — acceptable, since they only run behind the `supportsRange` gate.
  if (resp.status !== 206 && end !== undefined && buf.length > end - start + 1) {
    traceFetch({
      kind,
      url,
      rangeStart: start,
      rangeEnd: end,
      bytes: buf.length,
      status: resp.status,
      error: "server ignored the Range header (full-body 200)",
    });
    throw new Error(
      `Range request failed: server ignored the Range header ` +
      `(HTTP ${resp.status}, got ${buf.length}B for ${end - start + 1}B)`,
    );
  }
  return buf;
}

// ── Remote file: range-request streaming ────────────────────────────────────

/**
 * Manages lazy, on-demand loading of a `.zmbc` file from a URL via HTTP
 * Range requests. Fetches the header and the at-start ZIDX index eagerly, then
 * individual frame blocks as needed.
 */
export class ZmbcRemoteFile {
  readonly url: string;
  /** Total file size (from Content-Range or Content-Length). */
  fileSize: number = 0;
  /** Parsed header metadata. */
  header: HeaderInfo | null = null;
  /** Raw header bytes (44 for chunked, 36 for flat). */
  headerBytes: Uint8Array | null = null;
  /** Seek index entries (empty if no index present). */
  indexEntries: FooterIndexEntry[] = [];
  /** Whether the server supports Range requests. */
  supportsRange: boolean = true;
  /** True when the file uses fourcc-chunked format. */
  private _isChunked: boolean = false;
  /** Byte offset where the GOP stream ends (= end of the last GOP chunk).
   *  Derived from the §E.7 at-start ZIDX Σ of entry sizes; META is
   *  appended beyond it. Used by fetchFrameBlock/fetchFrameRange as the
   *  end bound for the last GOP. */
  private _frameRegionEnd: number = 0;
  /** LRU cache of fetched byte chunks, keyed by chunk start offset
   *  (aligned to `MIN_BATCH_FETCH_SIZE`). Every network read goes through
   *  whole aligned chunks of at least 1 MiB; reads inside an already-fetched
   *  chunk are served here without a request. Seeded by `open()`'s initial
   *  read, so the first GOP blocks cost nothing extra. */
  private readonly _chunkCache = new Map<number, Uint8Array>();
  /** Recency list for `_chunkCache` (least-recently-used first). */
  private readonly _chunkOrder: number[] = [];
  /** In-flight chunk fetches keyed by chunk start offset. Concurrent readers
   *  of the same chunk (the prefetch pipeline and the cold-start batch path
   *  can both want the next 1 MiB) share ONE request instead of duplicating
   *  it. Cleared when the fetch settles so a failure is retried later. */
  private readonly _chunkInflight = new Map<number, Promise<Uint8Array>>();
  /** Byte ceiling for `_chunkCache`. Six 1 MiB chunks covers the prefetch
   *  depth plus headroom; long-term retention is the decoder's `_gopBuffer`. */
  private static readonly CHUNK_CACHE_MAX_BYTES = 6 * 1024 * 1024;

  private constructor(url: string) {
    this.url = url;
  }

  /** Create and initialise: fetch header + at-start ZIDX index.
   *
   *  One initial request reads the first `MIN_BATCH_FETCH_SIZE` bytes. That
   *  single response doubles as the Range-support probe, reports the total
   *  file size (Content-Range), and — because the header, the §E.7 at-start
   *  index and the first GOP blocks all sit at the front of the file —
   *  provides the header bytes and the index too. The old sequence of four
   *  small reads (44-byte header, 1-byte probe, 12-byte chunk header, index
   *  content) is one request; the surplus is seeded into the chunk cache so
   *  the first frame decodes without any further fetch. */
  static async open(url: string): Promise<ZmbcRemoteFile> {
    const rf = new ZmbcRemoteFile(url);

    let initial: Uint8Array;
    try {
      const resp = await fetch(url, {
        headers: { Range: `bytes=0-${MIN_BATCH_FETCH_SIZE - 1}` },
      });
      if (!resp.ok && resp.status !== 206) {
        throw new Error(`Range request failed: HTTP ${resp.status}`);
      }
      initial = new Uint8Array(await resp.arrayBuffer());
      traceFetch({
        kind: "initial",
        url,
        rangeStart: 0,
        rangeEnd: MIN_BATCH_FETCH_SIZE - 1,
        bytes: initial.length,
        status: resp.status,
      });
      // Same defensive guard as fetchRange: a 200 means the server ignored
      // the Range header and sent the whole file — refusing keeps every
      // block slice computed from this buffer aligned. A file smaller than
      // the request still arrives whole and is fine.
      if (resp.status !== 206 && initial.length > MIN_BATCH_FETCH_SIZE) {
        throw new Error(
          `Range request failed: server ignored the Range header ` +
          `(HTTP ${resp.status}, got ${initial.length}B)`,
        );
      }
      // Total file size comes from Content-Range on the same response —
      // no separate probe request.
      const cr = resp.headers.get("Content-Range");
      const m = cr ? cr.match(/bytes \d+-\d+\/(\d+)/) : null;
      if (m) rf.fileSize = parseInt(m[1], 10);
    } catch {
      // Server does not support Range requests — streaming is not possible.
      // The caller (Decoder.loadStreaming) checks supportsRange and throws.
      traceFetch({
        kind: "initial",
        url,
        rangeStart: 0,
        rangeEnd: MIN_BATCH_FETCH_SIZE - 1,
        error: "Range unsupported (streaming unavailable)",
      });
      rf.supportsRange = false;
      return rf;
    }
    rf.supportsRange = true;
    rf.headerBytes = initial.subarray(0, FIRST_GOP_OFFSET);
    if (rf.fileSize === 0) rf.fileSize = await rf.probeFileSize();

    // Detect chunked format from header bytes.
    rf._isChunked = ZmbcRemoteFile.isChunked(rf.headerBytes);

    // NOTE: header parsing is NOT done here. The caller (Decoder.loadStreaming)
    // calls the WASM `validate_header_bytes()` after initWasm(). This eliminates
    // the duplicated ~100-line parseHeader() reimplementation from decoder.ts.
    // The TS parseHeader() is kept as a public method for test backward compat.

    // Seed the chunk cache with the initial read (first GOP blocks included),
    // then parse the §E.7 index from the same buffer when it fits.
    rf._storeChunk(0, initial);
    await rf.fetchFooterIndex(initial);
    return rf;
  }

  /** Probe total file size from Content-Range response. */
  private async probeFileSize(): Promise<number> {
    try {
      const resp = await fetch(this.url, {
        headers: { Range: "bytes=0-0" },
      });
      traceFetch({ kind: "probe", url: this.url, rangeStart: 0, rangeEnd: 0, status: resp.status });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const cr = resp.headers.get("Content-Range");
      if (cr) {
        const m = cr.match(/bytes \d+-\d+\/(\d+)/);
        if (m) return parseInt(m[1], 10);
      }
      // Fallback: full file fetch to get Content-Length.
      const resp2 = await fetch(this.url, { method: "HEAD" });
      traceFetch({ kind: "head", url: this.url, status: resp2.status });
      const cl = resp2.headers.get("Content-Length");
      if (cl) return parseInt(cl, 10);
    } catch {
      // Ignore — fileSize stays 0.
    }
    return 0;
  }

  /** Detect whether the buffer starts with a fourcc-chunked ZMBC
   *  header (bytes 0-3 = "ZMBC", bytes 4-7 as u32 LE = 32). */
  private static isChunked(buf: Uint8Array): boolean {
    if (buf.length < 8) return false;
    const dv = new DataView(buf.buffer, buf.byteOffset, 8);
    return buf[0] === 0x5A && buf[1] === 0x4D && buf[2] === 0x42 && buf[3] === 0x43
        && dv.getUint32(4, true) === (HEADER_SIZE - 4);
  }

  /** Parse header metadata from raw bytes (36-byte ZMBC header, SPEC §3.1).
   *  Auto-detects chunked (44-byte ZMBC chunk) vs flat (36-byte) format. */
  parseHeader(buf: Uint8Array): HeaderInfo {
    // Detect and unwrap chunked format.
    let headerBuf: Uint8Array;
    if (ZmbcRemoteFile.isChunked(buf)) {
      if (buf.length < FIRST_GOP_OFFSET) {
        throw new Error(`Invalid ZMBC chunk header: expected at least ${FIRST_GOP_OFFSET} bytes, got ${buf.length}`);
      }
      // Strip 12-byte chunk header, prepend MAGIC to get 36-byte flat header.
      headerBuf = new Uint8Array(HEADER_SIZE);
      headerBuf.set(new Uint8Array([0x5A, 0x4D, 0x42, 0x43]), 0); // "ZMBC"
      headerBuf.set(buf.subarray(CHUNK_HEADER_SIZE, FIRST_GOP_OFFSET), 4);
    } else {
      if (buf.length < HEADER_SIZE) {
        throw new Error(`Invalid ZMBC header size: expected at least ${HEADER_SIZE} bytes, got ${buf.length}`);
      }
      headerBuf = buf;
    }

    // Parse the 36-byte flat header.
    if (headerBuf[0] !== 0x5A || headerBuf[1] !== 0x4D || headerBuf[2] !== 0x42 || headerBuf[3] !== 0x43) {
      throw new Error("Invalid ZMBC magic bytes: expected 'ZMBC'");
    }

    const dv = new DataView(headerBuf.buffer, headerBuf.byteOffset, headerBuf.byteLength);

    const version = dv.getUint16(4, true);
    if (version !== 1) {
      throw new Error(`Unsupported ZMBC version: expected 1, got ${version}`);
    }

    const width = dv.getUint16(6, true);
    const height = dv.getUint16(8, true);
    const MAX_DIMENSION = 8192;
    if (width === 0 || height === 0) {
      throw new Error(`Invalid dimensions: ${width}x${height} (must each be >= 1)`);
    }
    if (width > MAX_DIMENSION || height > MAX_DIMENSION) {
      throw new Error(`Invalid dimensions: ${width}x${height} (exceeds max of ${MAX_DIMENSION})`);
    }

    const pixel_format = dv.getUint8(10);
    if (pixel_format !== 0x08 && pixel_format !== 0x0F && pixel_format !== 0x10 && pixel_format !== 0x18 && pixel_format !== 0x20) {
      throw new Error(`Unknown pixel format: 0x${pixel_format.toString(16).toUpperCase()}`);
    }

    const compression = dv.getUint8(11);
    if (compression !== 0x00 && compression !== 0x01) {
      throw new Error(`Unknown compression type: 0x${compression.toString(16).toUpperCase()}`);
    }

    const audio_codec = dv.getUint8(12);
    if (audio_codec !== 0x00 && audio_codec !== 0x01 && audio_codec !== 0x02 && audio_codec !== 0x03) {
      throw new Error(`Unknown audio codec: 0x${audio_codec.toString(16).toUpperCase()}`);
    }

    const audio_channels = dv.getUint8(13);
    const audio_bits_per_sample = dv.getUint8(14);
    const audio_sample_rate = dv.getUint32(15, true);
    if (audio_codec === 0x00) {
      if (audio_channels !== 0 || audio_sample_rate !== 0 || audio_bits_per_sample !== 0) {
        throw new Error(`audio codec is None, but audio params are nonzero: ${audio_channels} ch, ${audio_sample_rate} Hz, ${audio_bits_per_sample} bit`);
      }
    }
    if (audio_codec !== 0x00) {
      if (audio_channels === 0 || audio_channels > 32) {
        throw new Error(`Invalid audio channels: ${audio_channels} (must be between 1 and 32)`);
      }
      if (audio_sample_rate === 0 || audio_sample_rate > 1000000) {
        throw new Error(`Invalid audio sample rate: ${audio_sample_rate} Hz (must be between 1 and 1,000,000 Hz)`);
      }
      if (audio_bits_per_sample > 64) {
        throw new Error(`Invalid audio bits per sample: ${audio_bits_per_sample} (must be <= 64)`);
      }
    }
    if (audio_codec === 0x02 && audio_bits_per_sample === 0) {
      throw new Error("audio codec is PCM, but audio bits per sample is 0");
    }

    const framerate_num = dv.getUint32(19, true);
    const framerate_den = dv.getUint32(23, true);
    if (framerate_num === 0 || framerate_den === 0) {
      throw new Error(`invalid framerate: ${framerate_num}/${framerate_den} (num and den must be > 0)`);
    }

    const flags = dv.getUint8(31);
    const display_aspect_ratio = dv.getUint8(32);
    // §E.7: u24 LE GOP count in the header's 3 trailing bytes (0 = unknown).
    const gop_count = dv.getUint8(33) | (dv.getUint8(34) << 8) | (dv.getUint8(35) << 16);
    if (display_aspect_ratio !== 0x00 && display_aspect_ratio !== 0x01) {
      throw new Error(`unknown display aspect ratio: 0x${display_aspect_ratio.toString(16).toUpperCase()} (expected PAR_SQUARE=0x00 or PAR_4_3=0x01)`);
    }

    // Metadata is discovered via fourcc chunk walk, not a header field.

    return {
      width,
      height,
      framerate_num,
      framerate_den,
      pixel_format,
      compression,
      audio_codec,
      audio_channels,
      audio_sample_rate,
      audio_bits_per_sample,
      flags,
      frame_count: dv.getUint32(27, true),
      gop_count,
      display_aspect_ratio,
    };
  }

  /** Locate and parse the §E.7 at-start ZIDX chunk that sits immediately
   *  after the ZMBC header chunk (at FIRST_GOP_OFFSET).
   *
   *  Content: `u32 entry_count` then `entry_count` × 5-byte entries
   *  (`u32 keyframe_block_size | u8 frame_count`), no sentinel. The GOP
   *  stream starts right after this chunk (reserved size); META is
   *  appended after the GOPs. A wrong CRC-32C on the chunk means the
   *  index is bogus (e.g. a file caught mid-encode): the entries are
   *  dropped so decoding falls back to sequential mode, but the chunk's
   *  declared length still locates the first GOP. */
  private async fetchFooterIndex(initial?: Uint8Array): Promise<void> {
    if (this.fileSize < FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE) return;
    const contentStart = FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE;
    // The index lives immediately after the header, so the 1 MiB initial
    // read almost always covers it — parse from that buffer and skip both
    // fetch calls entirely. Fall back to the old two-request path only for
    // pathological index sizes beyond the initial read.
    let hdr: Uint8Array | null = null;
    let content: Uint8Array | null = null;
    if (initial && initial.length >= contentStart) {
      const hdrSlice = initial.subarray(FIRST_GOP_OFFSET, contentStart);
      if (hdrSlice.length >= CHUNK_HEADER_SIZE) {
        const name = String.fromCharCode(hdrSlice[0], hdrSlice[1], hdrSlice[2], hdrSlice[3]);
        // No at-start index (e.g. legacy flat-format files): the bytes are
        // already in hand — bail without fetching anything.
        if (name !== "ZIDX") return;
        const hdv = new DataView(hdrSlice.buffer, hdrSlice.byteOffset, CHUNK_HEADER_SIZE);
        const chunkLen = hdv.getUint32(4, true);
        if (contentStart + chunkLen <= initial.length) {
          hdr = hdrSlice;
          content = initial.subarray(contentStart, contentStart + chunkLen);
        }
      }
    }
    if (!hdr) {
      // Read the 12-byte chunk header at FIRST_GOP_OFFSET: name + length + CRC.
      hdr = await fetchRange(
        this.url,
        FIRST_GOP_OFFSET,
        FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE - 1,
        "index",
      ).catch(() => null);
    }
    if (!hdr || hdr.length < CHUNK_HEADER_SIZE) return;
    if (String.fromCharCode(hdr[0], hdr[1], hdr[2], hdr[3]) !== "ZIDX") return;
    const hdv = new DataView(hdr.buffer, hdr.byteOffset, CHUNK_HEADER_SIZE);
    const chunkLen = hdv.getUint32(4, true);
    const expectedCrc = hdv.getUint32(8, true);
    if (!content) {
      content = await fetchRange(
        this.url,
        contentStart,
        contentStart + chunkLen - 1,
        "index",
      ).catch(() => null);
    }
    if (!content || content.length < chunkLen) return;

    // The first GOP always sits right after the ZIDX chunk.
    const gopBase = FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE + chunkLen;
    if (crc32c(content.subarray(0, chunkLen)) !== expectedCrc) {
      // Bogus index (wrong CRC) — drop entries, keep sequential decoding.
      return;
    }
    if (chunkLen < ZIDX_AT_START_COUNT_SIZE) return;
    const cdv = new DataView(content.buffer, content.byteOffset, chunkLen);
    const entryCount = cdv.getUint32(0, true);
    if (ZIDX_AT_START_COUNT_SIZE + entryCount * ZIDX_AT_START_ENTRY_SIZE > chunkLen) {
      return; // truncated index
    }

    this.indexEntries = [];
    let cumulativeOffset = gopBase;
    for (let e = 0; e < entryCount; e++) {
      const off = ZIDX_AT_START_COUNT_SIZE + e * ZIDX_AT_START_ENTRY_SIZE;
      const blockSize = cdv.getUint32(off, true);
      const frameCount = cdv.getUint8(off + ZIDX_AT_START_COUNT_SIZE);
      this.indexEntries.push({
        offset: cumulativeOffset,
        is_keyframe: true,
        frame_count: frameCount > 0 ? frameCount : undefined,
      });
      cumulativeOffset += blockSize;
    }
    // End of the GOP stream = gopBase + Σ(sizes) (META sits beyond).
    this._frameRegionEnd = cumulativeOffset;
  }
  /**
   * Fetch the raw frame-block bytes for frame `index`.
   *
   * Returns the bytes between `indexEntries[index].offset` and
   * `indexEntries[index+1].offset` (or EOF for the last frame).
   */
  async fetchFrameBlock(index: number): Promise<Uint8Array> {
    if (index >= this.indexEntries.length) {
      throw new Error(`frame ${index} out of range (${this.indexEntries.length} frames)`);
    }
    const start = this.indexEntries[index].offset;
    // For the last entry, use the frame region end (Σ of ZIDX sizes) as
    // the upper bound, falling back to EOF if unknown.
    const regionEnd = this._frameRegionEnd > 0
      ? this._frameRegionEnd
      : this.fileSize - 1;
    const end = index + 1 < this.indexEntries.length
      ? this.indexEntries[index + 1].offset - 1
      : regionEnd > start ? regionEnd - 1 : this.fileSize - 1;
    return this._readBatched(start, end);
  }

  /**
   * Fetch the range covering frames [startIdx, endIdx] (inclusive).
   * Useful for seek-and-replay: fetch from the nearest keyframe to the target.
   */
  async fetchFrameRange(startIdx: number, endIdx: number): Promise<Uint8Array> {
    if (startIdx >= this.indexEntries.length || endIdx >= this.indexEntries.length) {
      throw new Error("index out of range");
    }
    const start = this.indexEntries[startIdx].offset;
    const regionEnd = this._frameRegionEnd > 0
      ? this._frameRegionEnd
      : this.fileSize - 1;
    const end = endIdx + 1 < this.indexEntries.length
      ? this.indexEntries[endIdx + 1].offset - 1
      : regionEnd > start ? regionEnd - 1 : this.fileSize - 1;
    return this._readBatched(start, end);
  }

  /** Read the byte span [start, end] (inclusive), batching the underlying
   *  HTTP requests into whole aligned chunks of at least `MIN_BATCH_FETCH_SIZE`
   *  served through the chunk cache. A read inside an already-fetched chunk
   *  (the overwhelmingly common case during playback, where the decoder
   *  reads consecutive blocks) costs no request. Returns a fresh Uint8Array
   *  of exactly `end - start + 1` bytes. */
  private async _readBatched(start: number, end: number): Promise<Uint8Array> {
    if (end < start) {
      throw new Error(`Invalid byte range ${start}-${end}`);
    }
    if (this.fileSize <= 0) {
      // File size unknown (size probe failed) — fall back to a direct read
      // so the caller still gets its bytes.
      return fetchRange(this.url, start, end);
    }
    const align = MIN_BATCH_FETCH_SIZE;
    const firstChunk = Math.floor(start / align) * align;
    const lastChunk = Math.floor(end / align) * align;

    const parts: { start: number; data: Uint8Array }[] = [];
    for (let chunkStart = firstChunk; chunkStart <= lastChunk; chunkStart += align) {
      const cached = this._chunkCache.get(chunkStart);
      if (cached) {
        this._touchChunk(chunkStart);
        traceFetch({
          kind: "video-cache",
          url: this.url,
          rangeStart: chunkStart,
          rangeEnd: chunkStart + cached.length - 1,
          bytes: cached.length,
          fromCache: true,
        });
        parts.push({ start: chunkStart, data: cached });
        continue;
      }
      // Share one request among concurrent readers of the same chunk.
      let inFlight = this._chunkInflight.get(chunkStart);
      if (!inFlight) {
        const chunkEnd = Math.min(chunkStart + align - 1, this.fileSize - 1);
        inFlight = fetchRange(this.url, chunkStart, chunkEnd).then((chunk) => {
          this._storeChunk(chunkStart, chunk);
          return chunk;
        });
        this._chunkInflight.set(chunkStart, inFlight);
        // Clear the marker once the fetch settles — a failure must be
        // retried by the next reader, not stuck in the map. Both handlers
        // resolve the derived promise, so this never surfaces as an
        // unhandled rejection (awaiters observe the original's fate).
        inFlight.then(
          () => {
            if (this._chunkInflight.get(chunkStart) === inFlight) this._chunkInflight.delete(chunkStart);
          },
          () => {
            if (this._chunkInflight.get(chunkStart) === inFlight) this._chunkInflight.delete(chunkStart);
          },
        );
      }
      const chunk = await inFlight;
      parts.push({ start: chunkStart, data: chunk });
    }

    // Slice [start, end] out of the fetched chunk(s) — a block spanning a
    // chunk boundary is assembled from two adjacent chunks.
    const out = new Uint8Array(end - start + 1);
    let outPos = 0;
    for (const part of parts) {
      const from = Math.max(part.start, start);
      const to = Math.min(part.start + part.data.length - 1, end);
      if (from <= to) {
        out.set(part.data.subarray(from - part.start, to - part.start + 1), outPos);
        outPos += to - from + 1;
      }
    }
    return out;
  }

  /** Insert `bytes` (a whole aligned chunk starting at `chunkStart`) into the
   *  chunk cache, evicting least-recently-used chunks past the byte ceiling. */
  private _storeChunk(chunkStart: number, bytes: Uint8Array): void {
    if (this._chunkCache.has(chunkStart)) {
      this._touchChunk(chunkStart);
      return;
    }
    this._chunkCache.set(chunkStart, bytes);
    this._chunkOrder.push(chunkStart);
    let total = 0;
    for (const c of this._chunkCache.values()) total += c.length;
    while (total > ZmbcRemoteFile.CHUNK_CACHE_MAX_BYTES && this._chunkOrder.length > 1) {
      const lru = this._chunkOrder.shift();
      if (lru === undefined) break;
      const victim = this._chunkCache.get(lru);
      if (victim === undefined) continue;
      total -= victim.length;
      this._chunkCache.delete(lru);
    }
  }

  /** Mark `chunkStart` most-recently-used in the chunk recency list. */
  private _touchChunk(chunkStart: number): void {
    const at = this._chunkOrder.indexOf(chunkStart);
    if (at >= 0) this._chunkOrder.splice(at, 1);
    this._chunkOrder.push(chunkStart);
  }
}

// ── Decoder ─────────────────────────────────────────────────────────────────

export class Decoder {
  /** If provided, all WASM decode calls are proxied to this Web Worker. */
  private _worker: Worker | null = null;
  /** Monotonic message ID counter for worker request/response matching. */
  private _workerMsgId = 0;
  /** Pending worker requests keyed by message ID. */
  private _workerPending = new Map<
    number,
    { resolve: (v: any) => void; reject: (e: Error) => void }
  >();
  /** Monotonic decode-generation fence. A seek/load increments it so a
   * straggling background decode cannot publish audio into the new timeline. */
  private _audioGeneration = 0;
  /** Called as soon as a decoded direct-PCM GOP is available, including
   * background decode-ahead results. Players use this to place audio on the
   * Web Audio timeline before the GOP becomes the active video queue. */
  private _onAudioReady: ((audio: {
    bytes: Uint8Array;
    startFrame: number;
    sampleRate: number;
    channels: number;
    generation: number;
  }) => void) | null = null;
  /** Cached values from the worker (replaces direct `stateful.*` reads). */
  /** Mutable state published by the worker backend. Assigned to `_state` on
   *  load, so the accessors read it through the normalised view. */
  private _workerState: {
    bpp: number;
    frameCount: number;
    footerIndex: FooterIndexEntry[];
    metadataJson: string | null;
    lastGopWidth: number;
    lastGopHeight: number;
  } | null = null;

  /** Normalised view of whichever backend is live — see [`DecoderStateView`].
   *  Null before a file is loaded, or in the free-function fallback mode. */
  private _state: DecoderStateView | null = null;

  /** View over the in-process `stateful` decoder. Getters, so it reflects the
   *  decoder's current values rather than a snapshot. */
  private _statefulStateView(): DecoderStateView {
    const self = this;
    return {
      get bpp() {
        return self.stateful!.bpp;
      },
      get frameCount() {
        return self.stateful!.frame_count;
      },
      get footerIndex() {
        return self.stateful!.footer_index ?? [];
      },
      get metadataJson() {
        return self.stateful!.metadata_json;
      },
      get lastGopWidth() {
        return self.stateful!.last_gop_width as number;
      },
      get lastGopHeight() {
        return self.stateful!.last_gop_height as number;
      },
    };
  }

  private wasm: WasmAPI | null = null;
  /** Stateful decoder (Phase 3.1). Null if using fallback. */
  private stateful: ZmbcWasmDecoder | null = null;
  /** Fallback: full buffer for free-function API. */
  private buffer: ArrayBuffer | null = null;
  private _header: HeaderInfo | null = null;
  /** Remote file handle for streaming mode. */
  private remote: ZmbcRemoteFile | null = null;
  /** Whether we're in streaming mode. */
  private _streaming: boolean = false;
  /** Last decoded frame index (tracked for streaming O(1) sequential). */
  private _currentFrame: number = -1;
  /** Decoded frames currently resident, oldest first. Bounded by
   *  `WINDOW_FRAMES` — this is what makes residency independent of GOP
   *  length. Was `_frameQueue`, which held the entire GOP. */
  private _window: Uint8Array[] = [];
  /** Absolute frame number of `_window[0]`. */
  private _windowStartFrame: number = -1;
  /** Buffers evicted from the window, returned to the worker to be refilled
   *  rather than garbage. Never read after being handed back. */
  private _recycled: ArrayBuffer[] = [];
  /** Frame count of the GOP currently open in the worker, or 0. */
  private _openGopFrameCount: number = 0;
  /** Absolute frame number of the open GOP's first frame. */
  private _openGopStartFrame: number = -1;

  /** Decoded frames held at once. 16 x 1.83 MiB = 29 MiB at 800x600,
   *  against 467 MiB for one whole GOP. */
  static readonly WINDOW_FRAMES = 16;
  /** Frames per worker round-trip. Refill fires at half a window. */
  static readonly BATCH_FRAMES = 8;

  /** In-flight refill, so at most one `nextFrameBatch` request is
   *  outstanding at a time. Callers that need a batch join this promise
   *  instead of issuing a second request. */
  private _batchInFlight: Promise<void> | null = null;

  /** Bumped by `_openStream` and `_closeStream` — i.e. every time the open
   *  stream's identity changes. `_pullBatch` captures this before awaiting
   *  the worker and discards its response if the generation has moved on by
   *  the time it resolves, so a batch answering a GOP that has since been
   *  closed or replaced cannot land in `_window`/`_windowStartFrame` for
   *  whatever stream happens to be current when it arrives. */
  private _streamGeneration: number = 0;

  /** Current GOP block index (streaming mode). */
  private _currentBlockIndex: number = -1;
  /** Total frames decoded up to and including the current queue. */
  private _cumulativeFrameCount: number = 0;
  /** Audio of the most recent GOP block, or null when it carried none.
   *
   *  One value, not five loose fields — see [`GopAudio`]. */
  private _lastAudio: GopAudio | null = null;
  /** Audio captured alongside the last `decodeFrameAt` cache entry. */
  private _cachedFrameAudio: GopAudio | null = null;
  /** Cached Uint8Array from the last `decodeFrameAt` call, keyed by
   *  frame index. Avoids re-entering WASM (and re-creating the Uint8Array)
   *  when the player requests the same frame repeatedly (pause, scrubber
   *  idle). Invalidated on any new decode.
   *  @private */
  private _cachedFrameIndex: number = -1;
  /** @private */
  private _cachedFramePixels: Uint8Array | null = null;
  /** GOP width at the time `_cachedFramePixels` was produced. Stored
   *  alongside the cached pixels so the cache hit path can return the
   *  correct GOP dimensions even when `_currentGopWidth` is 0 (e.g.
   *  after a reset). Without this, the fallback to `_header.width`
   *  returns the header's max dims instead of the actual GOP dims. */
  private _cachedFrameWidth: number = 0;
  /** GOP height at the time `_cachedFramePixels` was produced. */
  private _cachedFrameHeight: number = 0;
  /** Pre-fetched raw bytes for the next GOP block (streaming mode).
   *  Starts as soon as the current block is decoded, so network I/O for
   *  the next block overlaps with the player rendering the current one.
   *  Points to the immediately next block (current + 1) in the prefetch
   *  pipeline; kept for backward compat with _decodeNextBlockInBackground. */
  private _prefetchBlockBytes: Promise<Uint8Array> | null = null;
  /** Block index that `_prefetchBlockBytes` corresponds to. */
  private _prefetchBlockIndex: number = -1;
  /** Pre-fetched raw bytes for GOP blocks beyond the immediately next one.
   *  Populated by `_ensurePrefetchPipeline` for blocks up to 3 ahead,
   *  giving a buffer against network latency spikes. Entries for blocks
   *  at or before `_currentBlockIndex` are pruned on each pipeline fill. */
  private _prefetchQueue: Array<{index: number; bytes: Promise<Uint8Array>}> = [];
  /** How many GOP blocks ahead to pre-fetch. A depth of 3 means blocks
   *  N+1, N+2, N+3 are fetched in parallel while block N plays. */
  /** Byte ceiling for `_gopBuffer`. Once exceeded, least-recently-used
   *  blocks are evicted. 24 MB holds ~24 blocks at the default 500-frame
   *  GOP (~1 MB/block) — enough to cover `PREFETCH_DEPTH` (3) plus real
   *  headroom for seeking back into recently-played blocks. */
  private static readonly GOP_BUFFER_MAX_BYTES = 24 * 1024 * 1024;

  /** Byte ceiling on a single GOP's *decoded* RGBA above which the
   *  decode-ahead queue is not used at all (ROADMAP ).
   *
   *  `decode_frame_block` returns a whole GOP of RGBA, so one queue costs
   *  `K × W × H × 4` — at the default 500-frame GOP that is ~128 MB at
   *  320×200 but ~614 MB at 640×480, and the player holds *two* queues
   *  (`_window` + `_nextQueue`). 1.2 GB is not survivable in a browser
   *  tab. 192 MB admits the sizes real content actually uses (320×200 and
   *  320×240 at K=500) while refusing the double buffer for 640×480, capping
   *  worst-case decoded residency at 2 × 192 MB.
   *
   *  Over the ceiling, GOP boundaries fall back to a synchronous decode —
   *  a stall, but the bytes are already warm in `_gopBuffer` because the
   *  fetch pipeline keeps running. The real fix is delivering frames
   *  incrementally out of the WASM decoder, which is a cross-language
   *  API change; this is the bound in the meantime.
   *
   *  Superseded by the bounded window (Task 5): `decodeFrameStreaming` no
   *  longer builds `_window` from a whole-GOP `decode_frame_block` result, so
   *  this ceiling's decode-ahead check no longer gates anything on the
   *  playback path. The decode-ahead machinery it guards is dead weight
   *  until Task 7 deletes it. */
  static readonly DECODED_LOOKAHEAD_MAX_BYTES = 192 * 1024 * 1024;

  /** Cache of GOP block raw (compressed) bytes.
   *  Populated by the prefetch pipeline and by `_fetchBlockBatch`; read —
   *  and retained — by `_getBlockBytes`. Survives seeks: the bytes are
   *  position-independent, so only decode-derived state is reset. */
  private _gopBuffer: Map<number, Uint8Array> = new Map();
  /** Recency list for `_gopBuffer` (least-recently-used first). Maintained
   *  by `_touchBlock` on every insert and every read; drained by
   *  `_pruneGopBuffer` when the cache exceeds `GOP_BUFFER_MAX_BYTES`. */
  private _gopBufferOrder: number[] = [];
  private static readonly PREFETCH_DEPTH = 3;
  /** Fire-and-forget promise that decodes the next GOP block in the
   *  background while the player renders frames from the current queue. */
  private _backgroundDecodePromise: Promise<void> | null = null;
  /** Lease held by the in-flight background decode, or null when idle. Guards
   *  against launching a second decode for a block already being decoded, and
   *  its identity ensures a straggler settling after a seek cannot free the
   *  slot its successor owns. */
  private _backgroundDecodeLease: PreDecodeLease | null = null;
  /** Diagnostic counters for the decode-ahead pipeline. `_ensurePrefetchPipeline`
   *  runs once per rendered frame, so a launch count that tracks the frame
   *  count (rather than the GOP count) is the signature of the unbounded
   *  fan-out that caused the GOP-loop bug. Surfaced in the details overlay. */
  private _bgDecodesLaunched: number = 0;
  /** @see _bgDecodesLaunched */
  private _bgDecodesSkipped: number = 0;
  /** Lease held by the in-flight audio-only pre-decode, or null. Separate from
   *  `_backgroundDecodeLease` because the two run independently: the pixel
   *  ceiling can disable the full pre-decode while audio still prefetches
   *  (OPUS.md F6). */
  private _audioOnlyLease: PreDecodeLease | null = null;
  private _audioOnlyPromise: Promise<void> | null = null;
  /** Audio-only pre-decodes that landed. Surfaced for diagnostics. */
  private _audioOnlyDecodes: number = 0;
  private _audioBackend: "webcodecs" | "wasm" = "wasm";
  /** Total GOP blocks decoded (sync + background) since load. Incremented
   *  at the single `_decodeBlock` chokepoint. With per-GOP frame counts in
   *  the seek index, a far backward seek decodes only the target block
   *  (+ one prefetch), so this counter stays flat regardless of seek
   *  distance — the deferred backward-seek optimization's observable
   *  signature. Surfaced in the details overlay. */
  private _totalDecodedBlocks: number = 0;
  /** Pre-decoded frames for the next GOP block (populated by background
   *  decode). Was swapped into `_window` (née `_frameQueue`) when the current
   *  queue was exhausted; since Task 5's bounded window, nothing consumes
   *  this anymore — kept until Task 7 deletes the decode-ahead machinery. */
  private _nextQueue: Uint8Array[] = [];
  /** First frame number of `_nextQueue`. */
  private _nextQueueStartFrame: number = -1;
  /** Audio of the next (pre-decoded) GOP block. */
  private _nextQueueAudio: GopAudio | null = null;
  /** GOP width for the next queue (multi-res). */
  private _nextQueueGopWidth: number = 0;
  /** GOP height for the next queue (multi-res). */
  private _nextQueueGopHeight: number = 0;
  /** Stashed width of the current GOP block. Persists across background
   *  decodes so `lastGopWidth` never points to a future GOP. */
  private _currentGopWidth: number = 0;
  /** Stashed height of the current GOP block. */
  private _currentGopHeight: number = 0;
  /** Decoded RGBA size of the GOP currently in `_window`, in bytes.
   *  Drives the `DECODED_LOOKAHEAD_MAX_BYTES` check — a GOP's decoded size
   *  isn't knowable from the header alone (it depends on the per-GOP frame
   *  count and dimensions), so it is measured on the first block decoded and
   *  used to decide whether a second queue can be afforded. */
  private _currentGopDecodedBytes: number = 0;

  // ── Bandwidth tracking (accurate, decoder-side) ───────────────────

  /** Sliding window of fetch completions: each entry records the number
   *  of (compressed) bytes fetched and the wall-clock time (ms via
   *  `performance.now()`) when the response was fully received.
   *  Entries older than BANDWIDTH_WINDOW_MS are pruned on each new fetch.
   *  Bandwidth is computed as sum(bytes in window) / window duration. */
  private _fetchTimestamps: Array<{bytes: number; time: number}> = [];
  /** Cached bandwidth estimate in bytes per second, recomputed after
   *  each fetch completes. 0 until the first fetch is recorded. */
  private _bandwidthBps: number = 0;
  /** How far back (milliseconds) to keep fetch samples for bandwidth
   *  estimation. A 2-second window smooths out request-level bursts
   *  while still responding quickly to changes. */
  private static readonly BANDWIDTH_WINDOW_MS = 2000;

  /**
   * @param worker Optional Web Worker for off-main-thread WASM decode.
   *   When provided, all expensive decode calls are proxied to this worker.
   *   When omitted (e.g. tests), the decoder falls back to direct WASM calls.
   */
  constructor(worker?: Worker) {
    if (worker) {
      this._worker = worker;
      this._worker.onmessage = (e: MessageEvent) => {
        const { id, type, ...data } = e.data;
        const pending = this._workerPending.get(id);
        if (!pending) return;
        this._workerPending.delete(id);
        if (type === "error") {
          pending.reject(new Error(data.message ?? "Worker decode error"));
        } else {
          pending.resolve({ type, ...data });
        }
      };
      this._worker.onerror = (e: ErrorEvent) => {
        console.error("Decode worker error:", e.message);
      };
    }
  }

  /** Register a callback for direct-PCM GOPs as soon as decoding makes them
   * available. The callback is intentionally limited to WASM-decoded PCM;
   * compressed legacy audio still follows the existing `play()` path. */
  /** Current decode generation. Player callbacks can compare their
   * generation token with this value to reject stale pre-seek results. */
  get audioGeneration(): number {
    return this._audioGeneration;
  }

  setAudioReadyCallback(
    callback: ((audio: {
      bytes: Uint8Array;
      startFrame: number;
      sampleRate: number;
      channels: number;
      generation: number;
    }) => void) | null,
  ): void {
    this._onAudioReady = callback;
  }

  private _notifyAudioReady(audio: GopAudio | null): void {
    // A GOP that produced no PCM is dropped here silently. That is the state
    // the wasm decoder lands in when a GOP's Opus decode fails and it degrades
    // to silence rather than aborting the block — the picture keeps going, the
    // sound does not, and nothing downstream says so. `currentGopAudioAvailable`
    // also reads false for such a GOP, which holds the startup gate.
    if (audio && audio.isPcm && audio.bytes.length === 0) {
      traceGop({ kind: "audio-silent", frame: audio.startFrame });
    } else if (audio && audio.isPcm) {
      traceGop({
        kind: "audio",
        frame: audio.startFrame,
        bytes: audio.bytes.length,
        detail: `${audio.sampleRate}Hz ×${audio.channels}`,
      });
    }
    if (!audio || !audio.isPcm || audio.bytes.length === 0 || !this._onAudioReady) return;
    this._onAudioReady({
      bytes: new Uint8Array(audio.bytes),
      startFrame: audio.startFrame,
      sampleRate: audio.sampleRate,
      channels: audio.channels,
      generation: this._audioGeneration,
    });
  }

  /**
   * Release WASM-side resources held by this decoder.
   *
   * wasm-bindgen objects are NOT garbage-collected by the JS engine: the
   * `ZmbcWasmDecoder` wrapper (and, in worker mode, the worker process that
   * holds the decoder state) must be explicitly freed, otherwise every
   * decoder leaks its full-file buffer clone and decode state. Call this
   * when the decoder is no longer needed — view teardown, thumbnail
   * generation done, header-only probes. Safe to call multiple times.
   */
  free(): void {
    if (this.stateful) {
      this.stateful.free();
      this.stateful = null;
      this._state = null;
    }
    if (this._worker) {
      this._worker.terminate();
      this._worker = null;
      // Reject any in-flight worker requests so awaiting code doesn't hang.
      for (const pending of this._workerPending.values()) {
        pending.reject(new Error("Decoder freed"));
      }
      this._workerPending.clear();
      this._workerState = null;
      this._state = null;
    }
    // Release the worker's open GOP body/scratch buffer. By this point the
    // worker (if any) has already been terminated above, so this mostly
    // just tidies local state — the actual memory was already reclaimed by
    // `terminate()` — but it keeps the call symmetric with
    // `resetStreamingState()` and costs nothing (rejects immediately via
    // `_callWorker`'s "no worker" guard, swallowed below) when there is no
    // worker to talk to.
    void this._closeStream().catch(() => {});
    this.remote = null;
    this.buffer = null;
    this._gopBuffer.clear();
    this._prefetchQueue = [];
    this._window = [];
    this._nextQueue = [];
    // Swallow any rejection from an in-flight fire-and-forget background
    // decode — it may resume after free() and touch the now-freed decoder.
    this._backgroundDecodePromise?.catch(() => {});
    this._backgroundDecodePromise = null;
    this._backgroundDecodeLease = null;
    this._onAudioReady = null;
    // Close the trace session: one SUMMARY line per viewed video.
    traceSummary();
    traceGopSummary();
  }

  /**
   * Post a message to the worker and wait for a matching response.
   * @returns The response payload (without `id`/`type`).
   */
  private _callWorker(
    type: string,
    payload: any,
    transfer?: Transferable[],
  ): Promise<any> {
    if (!this._worker) {
      return Promise.reject(new Error("Decode worker not available"));
    }
    return new Promise((resolve, reject) => {
      const id = this._workerMsgId++;
      this._workerPending.set(id, { resolve, reject });
      this._worker!.postMessage({ id, type, ...payload }, transfer ?? []);
    });
  }

  /**
   * Initialise the WASM module.
   *
   * In the browser the `.wasm` file is fetched automatically from the
   * expected relative URL. In Node/Vitest you should pass a pre-compiled
   * `WebAssembly.Module`; passing a raw `ArrayBuffer` can trigger a V8
   * bug where the externref table fails to grow.
   */
  async initWasm(moduleOrPath?: RequestInfo | ArrayBuffer | WebAssembly.Module): Promise<void> {
    if (this._worker) {
      // Worker mode: init WASM inside the worker.
      const payload: any = {};
      if (moduleOrPath instanceof WebAssembly.Module) {
        payload.module = moduleOrPath;
      }
      await this._callWorker("initWasm", payload);
      return;
    }

    if (this.wasm) return;
    const mod: WasmModule = await import("zmbc-decoder-wasm");
    if (moduleOrPath instanceof WebAssembly.Module) {
      // Synchronous initialisation avoids a V8/Node bug where async
      // instantiation from a Buffer/ArrayBuffer can misconfigure the
      // externref table and cause `table.grow()` to fail.
      mod.initSync({ module: moduleOrPath });
    } else if (moduleOrPath) {
      await mod.default({ module_or_path: moduleOrPath });
    } else {
      await mod.default();
    }
    this.wasm = mod as unknown as WasmAPI;
  }

  /** Load a .zmbc from a URL (full-file fetch). */
  async load(url: string): Promise<HeaderInfo> {
    await this.initWasm();
    // Fresh trace session for the full-file path too, so the free()
    // summary never inherits a previous session's counters.
    traceReset(url);
    traceGopReset(url);
    const resp = await fetch(url);
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    this.buffer = await resp.arrayBuffer();
    traceFetch({ kind: "full", url, bytes: this.buffer.byteLength, status: resp.status });
    return this.loadFromArrayBuffer(this.buffer);
  }

  /**
   * Load a .zmbc from a URL using range-request streaming.
   *
   * Fetches only the header and the at-start ZIDX index eagerly (one initial range
   * request); individual GOP frame blocks are fetched on demand via HTTP
   * Range requests, batched into aligned chunks of at least 1 MiB.
   *
   * **This is the only supported loading mode for URL-based playback.**
   * If the server does not support Range requests, or the file lacks a
   * seek index, loading fails with an error — there is no fallback to
   * full-file fetch. Use `loadFromArrayBuffer()` for in-memory files.
   *
   * @throws Error if Range requests are not supported or no seek index.
   */
  async loadStreaming(url: string): Promise<HeaderInfo> {
    await this.initWasm();
    this._streaming = true;
    this.resetStreamingState();
    // Reset the background-decode diagnostics — they count "since load", so
    // reusing a decoder for a second URL must not carry the old counts over
    // (latent today because each view constructs its own decoder;
    // OPUS-REVIEW finding 9g).
    this._bgDecodesLaunched = 0;
    this._bgDecodesSkipped = 0;
    this._audioOnlyDecodes = 0;
    this._totalDecodedBlocks = 0;

    // New trace session per load: the summary printed at free() reflects
    // this video only, and the running totals restart from zero.
    traceReset(url);
    traceGopReset(url);

    this.remote = await ZmbcRemoteFile.open(url);

    // Streaming mode is REQUIRED — no full-file fallback.
    if (!this.remote.supportsRange) {
      throw new Error(
        "Range-request streaming is not supported by the server. " +
        "The web player requires HTTP Range request support for streaming playback. " +
        "Ensure the server sends `Accept-Ranges: bytes` headers."
      );
    }
    if (this.remote.indexEntries.length === 0) {
      throw new Error(
        "No seek index found in the .zmbc file. " +
        "Streaming playback requires the at-start ZIDX seek index. " +
        "Re-encode the file without `--no-footer-index` (the index is on by default)."
      );
    }

    // Parse header via WASM — single source of truth for header validation.
    if (this.wasm) {
      try {
        this._header = this.wasm.validate_header_bytes(this.remote.headerBytes!);
      } catch (e) {
        throw new Error(
          `Header validation failed: ${e instanceof Error ? e.message : e}`
        );
      }
    } else if (this.remote.headerBytes) {
      // Fallback: use the TS parser (defensive — wasm should always be
      // available after initWasm()).
      this._header = this.remote.parseHeader(this.remote.headerBytes);
    }
    if (this._header === null) {
      throw new Error("Header validation failed — could not parse .zmbc header");
    }

    if (this._worker) {
      // Worker mode: create streaming decoder inside the worker.
      const reply: any = await this._callWorker("loadStreaming", {
        headerBytes: this.remote.headerBytes!,
        indexEntries: this.remote.indexEntries,
      });
      this._audioBackend = reply?.audioBackend === "webcodecs" ? "webcodecs" : "wasm";
    } else if (this.wasm) {
      try {
        this.stateful = this.wasm.ZmbcWasmDecoder.newStreaming(
          this.remote.headerBytes!,
          this.remote.indexEntries,
        );
        this._state = this._statefulStateView();
      } catch (e) {
        throw new Error(
          `Streaming decoder initialisation failed: ${e instanceof Error ? e.message : e}`
        );
      }
    }

    return this._header;
  }

  /** Load from an ArrayBuffer (e.g., FileReader). */
  async loadFromArrayBuffer(buf: ArrayBuffer): Promise<HeaderInfo> {
    this._audioGeneration++;
    this.buffer = buf;
    this._currentFrame = -1;
    this._totalDecodedBlocks = 0;

    if (this._worker) {
      // Worker mode: transfer buffer to worker.
      const resp = await this._callWorker("loadFromArrayBuffer", { buffer: buf }, [buf]);
      this._header = resp.header;
      this._workerState = {
        bpp: resp.bpp,
        frameCount: resp.frameCount,
        footerIndex: resp.footerIndex ?? [],
        metadataJson: resp.metadataJson ?? null,
        lastGopWidth: this._header!.width,
        lastGopHeight: this._header!.height,
      };
      this._state = this._workerState;
      return this._header!;
    }

    if (!this.wasm) throw new Error("Wasm not initialized. Call initWasm() first.");

    // Try stateful decoder first (Phase 3.1).
    try {
      this.stateful = new this.wasm.ZmbcWasmDecoder(new Uint8Array(buf));
      this._state = this._statefulStateView();
      this._header = this.stateful.header;
      return this._header!;
    } catch {
      // Fall back to free-function API.
      this.stateful = null;
      this._state = null;
      this._header = this.wasm.init(new Uint8Array(buf));
      return this._header!;
    }
  }

  /** BPP derived from header at construction time. */
  get bpp(): number {
    if (this._state) return this._state.bpp;
    return this._header ? bppFromPixelFormat(this._header.pixel_format) : 32;
  }

  /**
   * Decode frame N.
   *
   * **WARNING:** The returned `Uint8Array` is a direct view into WASM linear
   * memory. It is valid **only until the next call** to `decodeFrame`,
   * `decodeFrameAt`, or `decodeFrameBlock`. If you need to retain the pixel
   * data beyond the current event-loop tick (e.g. store it in a cache,
   * transfer to a Web Worker, or use it after another decode call), you
   * **must** copy it synchronously:
   * ```ts
   * const view = await decoder.decodeFrame(42);
   * const copy = new Uint8Array(view); // safe to retain
   * ```
   *
   * In full-file mode: O(1) sequential, index-based seek.
   * In streaming mode: fetches the frame block bytes on demand via
   * `Content-Range`, then calls `decode_frame_block` for O(1)
   * sequential playback or fetches the keyframe range for seeks.
   */
  async decodeFrame(index: number): Promise<Uint8Array> {
    // ── Worker mode (full-file) ──────────────────────────────────────
    if (this._worker && this._workerState && !this.stateful) {
      const resp = await this._callWorker("decodeFrame", { index });
      this._lastAudio = resp.lastAudio
        ? {
            bytes: resp.lastAudio,
            isPcm: resp.lastAudioPcm === true,
            sampleRate: resp.lastAudioSampleRate ?? 0,
            channels: resp.lastAudioChannels ?? 0,
            startFrame: resp.lastAudioStartFrame,
          }
        : null;
      if (this._workerState) {
        this._workerState.lastGopWidth = resp.lastGopWidth;
        this._workerState.lastGopHeight = resp.lastGopHeight;
      }
      this._notifyAudioReady(this._lastAudio);
      this._currentFrame = index;
      return resp.pixels;
    }

    // ── Streaming mode ────────────────────────────────────────────────
    if (this._streaming && this.remote && (this.stateful || this._worker)) {
      return this.decodeFrameStreaming(index);
    }

    // ── Full-file mode (stateful) ────────────────────────────────────
    if (this.stateful) {
      const result = this.stateful.decode_frame(index);
      // Check for cached audio from the most recent GOP block decode.
      const audio = this.stateful.last_audio as Uint8Array;
      this._lastAudio = audio && audio.length > 0
        ? {
            bytes: new Uint8Array(audio),
            isPcm: this.stateful.last_audio_pcm === true,
            sampleRate: this.stateful.last_audio_sample_rate as number,
            channels: this.stateful.last_audio_channels as number,
            startFrame: this.stateful.last_audio_start_frame as number,
          }
        : null;
      this._notifyAudioReady(this._lastAudio);
      this._currentFrame = index;
      return result;
    }

    // ── Free-function fallback ──────────────────────────────────────────────
    if (!this.wasm || !this.buffer || !this._header) throw new Error("Not loaded");
    const bytes = new Uint8Array(this.buffer);
    const footerIndex = this.wasm.parse_footer_index(bytes);
    if (footerIndex && index < footerIndex.length) {
      let kfIdx = index;
      while (kfIdx > 0 && !footerIndex[kfIdx].is_keyframe) kfIdx--;
      const startOffset = footerIndex[kfIdx].offset;
      return this.wasm.decode_range(bytes, startOffset, index - kfIdx + 1, this.bpp);
    }
    return this.wasm.decode_frame(bytes, index, this.bpp);
  }

  // ── Streaming helpers ─────────────────────────────────────────────────

  /**
   * Decode a frame in streaming mode.
   *
   * The seek index is per-GOP, not per-frame, so we fetch whole GOP
   * blocks, decode them atomically, and queue the individual frames.
   * Sequential playback reuses the queued frames; seeks reset the queue
   * and walk forward from the first GOP.
   */
  /** Decode a GOP block's raw bytes and return the full result bundle.
   *  Calls the worker when available, otherwise direct WASM. */
  private async _decodeBlock(blockBytes: Uint8Array): Promise<BlockDecodeResult> {
    this._totalDecodedBlocks++;
    if (this._worker) {
      // Transfer a *copy* of the compressed block, not the caller's buffer.
      // Transferring `blockBytes.buffer` itself would detach it, and since
      // `_gopBuffer` retains blocks for seek-back reuse (see `_getBlockBytes`)
      // the retained entry would silently become a zero-length detached
      // buffer. One memcpy of a compressed GOP block (~0.5-1 MB at the
      // default 500-frame GOP) is negligible against decoding its frames.
      const owned = new Uint8Array(blockBytes);
      const resp = await this._callWorker(
        "decodeFrameBlock",
        { blockBytes: owned.buffer },
        [owned.buffer],
      );
      return {
        allPixels: resp.allPixels,
        lastAudio: resp.lastAudio ?? null,
        lastAudioPcm: resp.lastAudioPcm === true,
        lastAudioSampleRate: resp.lastAudioSampleRate ?? 0,
        lastAudioChannels: resp.lastAudioChannels ?? 0,
        lastGopWidth: resp.lastGopWidth,
        lastGopHeight: resp.lastGopHeight,
      };
    }
    // Direct WASM path.
    const allPixels = this.stateful!.decode_frame_block(blockBytes);
    const lastAudio = this.stateful!.last_audio as Uint8Array;
    return {
      allPixels,
      lastAudio: lastAudio?.length > 0 ? new Uint8Array(lastAudio) : null,
      lastAudioPcm: this.stateful!.last_audio_pcm === true,
      lastAudioSampleRate: this.stateful!.last_audio_sample_rate as number,
      lastAudioChannels: this.stateful!.last_audio_channels as number,
      lastGopWidth: this.stateful!.last_gop_width as number,
      lastGopHeight: this.stateful!.last_gop_height as number,
    };
  }

  /** Open `blockIndex` in the worker and take its audio. Closes whatever
   *  GOP stream is currently open first — the worker holds at most one. */
  private async _openStream(blockIndex: number, blockBytes: Uint8Array): Promise<void> {
    await this._closeStream();
    this._streamGeneration++;
    const startFrame = this._prefixFrameCount(blockIndex);
    const owned = new Uint8Array(blockBytes);
    const resp = await this._callWorker(
      "openGopStream",
      { blockBytes: owned.buffer, gopStartFrame: startFrame },
      [owned.buffer],
    );
    this._openGopFrameCount = resp.frameCount;
    this._openGopStartFrame = startFrame;
    this._currentBlockIndex = blockIndex;
    this._currentGopWidth = resp.gopWidth;
    this._currentGopHeight = resp.gopHeight;
    this._window = [];
    this._windowStartFrame = startFrame;
    // Estimated whole-GOP RGBA size (frames are delivered incrementally now,
    // so this is never actually allocated at once) — kept accurate so the
    // still-running decode-ahead bridge's `DECODED_LOOKAHEAD_MAX_BYTES` check
    // (`_maybeStartBackgroundDecode`) still gates its whole-GOP pre-decode
    // correctly until Task 7 deletes that machinery.
    this._currentGopDecodedBytes = resp.frameCount * resp.gopWidth * resp.gopHeight * 4;
    this._notifyAudioReady(
      resp.lastAudio
        ? {
            bytes: resp.lastAudio,
            isPcm: resp.lastAudioPcm,
            sampleRate: resp.lastAudioSampleRate,
            channels: resp.lastAudioChannels,
            startFrame: resp.lastAudioStartFrame,
          }
        : null,
    );
  }

  /** Pull one batch from the worker and append it to the window, evicting
   *  from the front past `WINDOW_FRAMES`. Evicted buffers are handed back
   *  to the worker (via `_recycled`) on the *next* `nextFrameBatch` call —
   *  never assume a buffer handed over comes back 1:1: a resolution change
   *  at a GOP boundary makes the worker discard mismatched buffers, and
   *  buffers sent alongside a zero-frame batch are dropped too. This code
   *  must stay correct when `_recycled` is empty.
   *
   *  Also guards against a batch that outlives its stream: the generation is
   *  captured before the (only) await and checked on the way back in, so a
   *  response for a GOP that has since been closed or replaced (`_openStream`
   *  / `_closeStream` both bump `_streamGeneration`) is dropped instead of
   *  being applied to whatever `_window` is current by then. */
  private async _pullBatch(): Promise<void> {
    const generation = this._streamGeneration;
    const recycled = this._recycled;
    this._recycled = [];
    let resp;
    try {
      resp = await this._callWorker(
        "nextFrameBatch",
        { maxFrames: Decoder.BATCH_FRAMES, recycled },
        recycled,
      );
    } catch (err) {
      // A truncated or corrupt GOP body. Keep what decoded, end the GOP
      // here, and let the caller move to the next one — the same policy a
      // bad Opus table gets, and for the same reason: the rest of the file
      // is still playable. Guarded by the same generation fence as the
      // success path below: a stream that was closed or reopened while this
      // request was in flight must not have ITS state clobbered by a
      // failure that belongs to a GOP nobody is looking at anymore.
      if (generation !== this._streamGeneration) return;
      traceGop({
        kind: "stream-error",
        block: this._currentBlockIndex,
        detail: `frame batch failed — ${String(err)}`,
      });
      this._openGopFrameCount = this._window.length;
      return;
    }
    if (generation !== this._streamGeneration) return;
    for (const f of resp.frames as Uint8Array[]) {
      this._window.push(f);
      while (this._window.length > Decoder.WINDOW_FRAMES) {
        const evicted = this._window.shift()!;
        this._windowStartFrame++;
        // Frames in `_window` always come from `nextFrameBatch`'s worker
        // response, which is postMessage-transferred plain `ArrayBuffer`s,
        // never a `SharedArrayBuffer` — narrow the DOM lib's generic
        // `ArrayBufferLike` back down at this one call site (same root cause
        // as the two pre-existing `meta-stamp.ts` errors; not fixed there).
        this._recycled.push(evicted.buffer as ArrayBuffer);
      }
    }
  }

  /** Close whatever GOP stream is open in the worker and clear window state.
   *  A no-op when nothing is open. */
  private async _closeStream(): Promise<void> {
    if (this._openGopFrameCount === 0) return;
    this._streamGeneration++;
    this._openGopFrameCount = 0;
    this._openGopStartFrame = -1;
    this._window = [];
    this._windowStartFrame = -1;
    this._recycled = [];
    this._batchInFlight = null;
    await this._callWorker("closeGopStream", {});
  }

  /** Start the next batch once the window is half consumed, so a frame is
   *  normally already in hand when it is asked for. Fire-and-forget: the
   *  awaiting path in `decodeFrameStreaming` joins the same promise, so at
   *  most one `nextFrameBatch` request is ever outstanding. */
  private _maybeRefill(): void {
    if (this._batchInFlight) return;
    if (this._openGopFrameCount === 0) return;
    const ahead = this._windowStartFrame + this._window.length - this._currentFrame;
    if (ahead > Decoder.WINDOW_FRAMES / 2) return;
    this._batchInFlight = this._pullBatch().finally(() => {
      this._batchInFlight = null;
    });
  }

  /**
   * Decode a frame in streaming mode.
   *
   * The seek index is per-GOP, not per-frame. The target frame's GOP is
   * opened as a resumable stream in the worker (`openGopStream`) and its
   * frames are pulled in `BATCH_FRAMES`-sized batches (`nextFrameBatch`)
   * into a `WINDOW_FRAMES`-deep bounded window — residency no longer scales
   * with GOP length.
   */
  private async decodeFrameStreaming(index: number): Promise<Uint8Array> {
    // 1. Already resident.
    if (this._frameInWindow(index)) {
      this._currentFrame = index;
      this._maybeRefill();
      return this._window[index - this._windowStartFrame];
    }

    const targetBlock = this._indexHasFrameCounts()
      ? this._blockIndexForFrame(index)
      : this._currentBlockIndex;

    // 4. A different GOP, or 3. backward inside this one — both reopen.
    const backwardInGop =
      targetBlock === this._currentBlockIndex && index < this._windowStartFrame;
    if (targetBlock !== this._currentBlockIndex || backwardInGop || this._openGopFrameCount === 0) {
      const _boundaryStart = nowMs();
      const blockBytes = await this._getBlockBytes(targetBlock);
      await this._openStream(targetBlock, blockBytes);
      this._ensurePrefetchPipeline();
      traceGop({
        kind: "sync-decode",
        block: this._currentBlockIndex,
        ms: nowMs() - _boundaryStart,
        bytes: blockBytes.length,
        detail: `${this._currentGopWidth}x${this._currentGopHeight} (streamed open)`,
      });
    }

    // 2. Forward inside the open GOP: pull until it arrives.
    //
    // Progress is measured by the window's forward edge
    // (`_windowStartFrame + _window.length`), NOT `_window.length` alone.
    // Once the window is at its `WINDOW_FRAMES` cap, a batch that pushes N
    // genuinely new frames also evicts N from the front to hold the cap, so
    // `_window.length` is unchanged even though real progress was made — the
    // forward edge still advances by N. Checking length alone would falsely
    // report "no progress" (and throw) on the very first pull after
    // saturation, well before the target frame is out of range.
    const _boundaryStart = nowMs();
    while (!this._frameInWindow(index)) {
      const before = this._windowStartFrame + this._window.length;
      await (this._batchInFlight ?? (this._batchInFlight = this._pullBatch().finally(() => {
        this._batchInFlight = null;
      })));
      const after = this._windowStartFrame + this._window.length;
      if (after === before) {
        throw new Error(`frame ${index} out of range`);
      }
    }
    traceGop({
      kind: "boundary",
      block: this._currentBlockIndex,
      frame: index,
      ms: nowMs() - _boundaryStart,
      detail: "(streamed)",
    });
    this._currentFrame = index;
    this._maybeRefill();
    return this._window[index - this._windowStartFrame];
  }

  /** True when `index` is resident in the window. */
  private _frameInWindow(index: number): boolean {
    return (
      this._windowStartFrame >= 0 &&
      index >= this._windowStartFrame &&
      index < this._windowStartFrame + this._window.length
    );
  }

  /** Fill the prefetch pipeline up to PREFETCH_DEPTH blocks ahead.
   *  Network I/O for multiple upcoming GOP blocks happens in parallel
   *  while the current block is playing, providing a buffer against
   *  network latency spikes. Also kicks off background decode for the
   *  immediately next block. */
  /** Public-facing prefetch kick: call periodically during playback to
   *  keep the network + decode pipeline populated ahead of the current
   *  GOP block. This mitigates hiccups at GOP boundaries by ensuring
   *  the background decode for upcoming blocks starts as early as
   *  possible, rather than only when the current block's frame queue
   *  is exhausted. Safe to call from the player loop. */
  refreshPrefetch(): void {
    this._ensurePrefetchPipeline();
  }

  private _ensurePrefetchPipeline(): void {
    const remote = this.remote;
    if (!remote) return;
    const maxTarget = Math.min(
      this._currentBlockIndex + Decoder.PREFETCH_DEPTH,
      remote.indexEntries.length - 1,
    );

    // Remove stale entries (blocks at or before current).
    this._prefetchQueue = this._prefetchQueue.filter(p => p.index > this._currentBlockIndex);

    // Fill pipeline up to maxTarget. A block that is already queued or
    // already resident in the byte cache needs no new request, but it MUST
    // still update the next-block pointer below — see the comment there.
    for (let idx = this._currentBlockIndex + 1; idx <= maxTarget; idx++) {
      const queued = this._prefetchQueue.find(p => p.index === idx);
      const resident = this._gopBuffer.get(idx);

      let bytes: Promise<Uint8Array>;
      if (queued) {
        bytes = queued.bytes;
      } else if (resident) {
        // Already downloaded and retained — reuse it rather than re-fetching.
        bytes = Promise.resolve(resident);
      } else {
        // Instrument + retain at the point the request is created, so the
        // accounting is independent of which path later consumes it. The
        // background-decode path (`_decodeNextBlockInBackground`) awaits this
        // promise directly and never enters `_getBlockBytes`, so recording
        // there alone missed every block consumed during steady-state
        // playback — bandwidthEstimate read ~0 exactly when playback was
        // healthy.
        bytes = remote.fetchFrameBlock(idx).then(b => {
          this._recordFetch(b.length);
          this._storeBlock(idx, b);
          return b;
        });
        // Mark the promise as handled so a prefetch that is pruned below
        // (or dropped on seek) without ever being awaited cannot surface as
        // an unhandled rejection. Awaiters still observe the rejection.
        bytes.catch(() => {});
        this._prefetchQueue.push({ index: idx, bytes });
      }

      // Point the background-decode path at the immediately next block.
      // This must happen even when the block needed no fetch: now that
      // `_gopBuffer` retains blocks across reads, the next block is usually
      // already resident, and skipping this would leave `_prefetchBlockIndex`
      // pointing at an already-played block — which
      // `_decodeNextBlockInBackground` would then decode and mislabel as the
      // upcoming GOP, serving wrong frames.
      if (idx === this._currentBlockIndex + 1) {
        this._prefetchBlockIndex = idx;
        this._prefetchBlockBytes = bytes;
      }
    }

    // Kick off background decode for the next block.
    this._maybeStartBackgroundDecode();
  }

  /** Launch the background pre-decode for the block after the current one —
   *  unless one is already in flight for that block, or `_nextQueue` already
   *  holds it.
   *
   *  `_ensurePrefetchPipeline` runs once per *rendered frame* (watch.ts's
   *  `refreshPrefetch`, added as the GOP-boundary hiccup fix), and the decode
   *  worker is single-threaded with a synchronous `decode_frame_block`. An
   *  unguarded spawn therefore posted one whole-GOP decode per frame for the
   *  same block: at the default 500-frame GOP that is ~500 jobs, each
   *  allocating `K × W × H × 4` bytes (128 MB at 320×200, 614 MB at 640×480),
   *  into a queue draining a few per second. The worker fell permanently
   *  behind and stale results kept landing as the upcoming GOP — the "second
   *  GOP plays in a loop" bug, and the reason seeks appeared frozen (the
   *  `resetState` message queued behind the backlog).
   *
   *  Fetches were already deduplicated against `_prefetchQueue` and
   *  `_gopBuffer`; only the decode side was not. */
  private _maybeStartBackgroundDecode(): void {
    const nextIdx = this._currentBlockIndex + 1;

    // Already decoded and waiting to be swapped in — nothing to do.
    if (
      this._nextQueue.length > 0 &&
      this._nextQueueStartFrame === this._cumulativeFrameCount
    ) {
      this._bgDecodesSkipped++;
      traceGop({ kind: "predecode", block: nextIdx, reason: "ready" });
      return;
    }
    // Already being decoded — do not queue a duplicate.
    if (this._backgroundDecodeLease?.blockIndex === nextIdx) {
      this._bgDecodesSkipped++;
      traceGop({ kind: "predecode", block: nextIdx, reason: "in-flight" });
      return;
    }
    // Too big to double-buffer the PIXELS: skip the full decode-ahead and let
    // the GOP boundary fall back to a synchronous decode (ROADMAP ). The
    // fetch pipeline above still runs, so the bytes are warm when it does.
    //
    // Audio is prefetched anyway. The ceiling bounds decoded RGBA — 192 MB,
    // exceeded from 640×400 upwards at the default 500-frame GOP — and a GOP's
    // PCM is ~2 MB against 614 MB of pixels, so taking audio down with the
    // pixels was collateral damage that put the next GOP's audio decode on the
    // critical path at every boundary (OPUS.md F6).
    if (this._currentGopDecodedBytes > Decoder.DECODED_LOOKAHEAD_MAX_BYTES) {
      this._bgDecodesSkipped++;
      // THE reason a boundary goes synchronous. Reported with the actual
      // figures so the ceiling can be judged against real content instead
      // of guessed at.
      traceGop({
        kind: "predecode",
        block: nextIdx,
        reason: "pixel-ceiling",
        detail:
          `(GOP decodes to ${(this._currentGopDecodedBytes / (1024 * 1024)).toFixed(0)} MB > ` +
          `${(Decoder.DECODED_LOOKAHEAD_MAX_BYTES / (1024 * 1024)).toFixed(0)} MB ceiling; ` +
          `audio-only prefetch still runs)`,
      });
      this._maybeStartAudioOnlyPreDecode(nextIdx);
      return;
    }

    // The prefetch pointer must already be on the immediate next block. When it
    // is not, the pipeline has not caught up yet and launching would decode
    // some other block's bytes under this one's label — the old code caught
    // this with a fence inside the decode; it belongs here, at the launch.
    if (this._prefetchBlockIndex !== nextIdx || !this._prefetchBlockBytes) {
      this._bgDecodesSkipped++;
      traceGop({
        kind: "predecode",
        block: nextIdx,
        reason: "prefetch-behind",
        detail: `(prefetch is on blk#${this._prefetchBlockIndex})`,
      });
      return;
    }

    this._bgDecodesLaunched++;
    traceGop({ kind: "predecode", block: nextIdx, reason: "launched" });
    const lease = this._beginPreDecode(nextIdx, this._prefetchBlockBytes);
    this._backgroundDecodeLease = lease;
    this._backgroundDecodePromise = this._decodeNextBlockInBackground(lease).finally(() => {
      // Release the slot only if this decode still holds it. Lease identity is
      // what distinguishes two decodes of the same block across a seek — a
      // straggler must not free the slot its successor owns.
      if (this._backgroundDecodeLease === lease) this._backgroundDecodeLease = null;
    });
  }

  /** Pre-decode just the next GOP's audio when the pixel ceiling has disabled
   *  the full pre-decode (OPUS.md F6).
   *
   *  Only available in worker mode — the in-process path shares one decoder
   *  instance with playback, and although `decode_gop_audio_only` does not
   *  mutate streaming state, running it inline would block the main thread for
   *  the very latency this is meant to remove. */
  private _maybeStartAudioOnlyPreDecode(nextIdx: number): void {
    if (!this._worker || !this.remote) return;
    if (this._audioOnlyLease?.blockIndex === nextIdx) return; // already in flight
    if (nextIdx >= this.remote.indexEntries.length) return;
    // Nothing to do for files whose audio the browser decodes itself.
    if (!this._header || this._header.audio_codec === 0) return;

    const startFrame = this._prefixFrameCount(nextIdx);
    const fetch = this._getBlockBytes(nextIdx);
    const lease = this._beginPreDecode(nextIdx, fetch);
    this._audioOnlyLease = lease;
    this._audioOnlyPromise = (async () => {
      try {
        const bytes = await lease.bytes;
        // Playback may have moved on, or a seek bumped the generation, while
        // the fetch was in flight.
        if (!this._leaseValid(lease)) return;
        const copy = bytes.slice(0);
        const res = await this._callWorker(
          "decodeGopAudioOnly",
          { blockBytes: copy.buffer, gopStartFrame: startFrame },
          [copy.buffer],
        );
        if (!this._leaseValid(lease)) return;
        if (!res.pcm || res.pcm.length === 0) return;
        this._audioOnlyDecodes++;
        this._notifyAudioReady({
          bytes: res.pcm,
          isPcm: true,
          sampleRate: res.sampleRate,
          channels: res.channels,
          startFrame,
        });
      } catch {
        // Audio prefetch is an optimisation: on failure the boundary just falls
        // back to decoding audio with the block, as it did before.
      } finally {
        if (this._audioOnlyLease === lease) this._audioOnlyLease = null;
      }
    })();
  }

  /** Fetch raw bytes for a GOP block, checking caches first then
   *  batch-fetching ≥250 KB of contiguous blocks in one Range request.
   *
   *  Priority order:
   *  1. Prefetch pipeline (in-flight HTTP promise, any depth).
   *  2. GOP buffer (already-downloaded bytes from a prior batch-fetch).
   *  3. Batch fetch: fetches a range covering enough consecutive blocks
   *     to reach `MIN_BATCH_FETCH_SIZE`, caches the extras for free. */
  private async _getBlockBytes(blockIndex: number): Promise<Uint8Array> {
    // 1. Check the prefetch pipeline first (in-flight, any prefetch depth).
    //    Bytes are recorded and retained by the pipeline's own `.then`
    //    (see `_ensurePrefetchPipeline`), so nothing is accounted here.
    const prefetched = this._prefetchQueue.find(p => p.index === blockIndex);
    if (prefetched) {
      this._prefetchQueue = this._prefetchQueue.filter(p => p.index !== blockIndex);
      try {
        return await prefetched.bytes;
      } catch {
        // Pre-fetch failed — fall through to cached or batch-fetch.
      }
    }

    // 2. Check the GOP buffer (already downloaded, synchronous).
    //    Kept on read, not consumed: these are raw compressed bytes, so they
    //    stay valid for a later seek back into the same block. Reading marks
    //    the entry most-recently-used for LRU eviction.
    const cached = this._gopBuffer.get(blockIndex);
    if (cached) {
      this._touchBlock(blockIndex);
      return cached;
    }

    // 3. Not cached anywhere — batch-fetch a range of at least MIN_BATCH_FETCH_SIZE.
    return this._fetchBlockBatch(blockIndex);
  }

  /** Fetch a range of consecutive GOP blocks whose total (compressed)
   *  byte size is at least `MIN_BATCH_FETCH_SIZE`. Returns the requested
   *  block's bytes directly and caches the extra blocks in `_gopBuffer`
   *  so subsequent `_getBlockBytes` calls hit the cache instead of
   *  issuing separate Range requests. */
  private async _fetchBlockBatch(startIndex: number): Promise<Uint8Array> {
    const remote = this.remote!;
    const entries = remote.indexEntries;

    // Scan forward from startIndex until we have at least MIN_BATCH_FETCH_SIZE
    // bytes of compressed GOP data (or we've reached the last entry).
    let endIndex = startIndex;
    let accumulatedBytes = 0;
    while (endIndex < entries.length) {
      const blockEnd = endIndex + 1 < entries.length
        ? entries[endIndex + 1].offset
        : remote.fileSize;
      accumulatedBytes += blockEnd - entries[endIndex].offset;
      if (accumulatedBytes >= MIN_BATCH_FETCH_SIZE) break;
      endIndex++;
    }

    // Cap endIndex — if the remaining blocks are smaller than
    // MIN_BATCH_FETCH_SIZE, endIndex may have advanced past the last
    // valid entry during the accumulation scan.
    if (endIndex >= entries.length) endIndex = entries.length - 1;

    // Fetch the entire range in one Range request.
    const batchBytes = await remote.fetchFrameRange(startIndex, endIndex);
    this._recordFetch(batchBytes.length);

    // Split the contiguous response into individual GOP block slices.
    // batchBytes starts at entries[startIndex].offset, so each block N's
    // bytes are at local offset (entries[N].offset - entries[startIndex].offset).
    let localOffset = 0;
    for (let idx = startIndex; idx <= endIndex; idx++) {
      const blockEndInRange = idx + 1 <= endIndex
        ? entries[idx + 1].offset - entries[startIndex].offset
        : batchBytes.length;

      // Copy the block slice into a fresh Uint8Array so the subarray
      // doesn't pin the entire parent buffer in memory.
      const blockSlice = new Uint8Array(batchBytes.subarray(localOffset, blockEndInRange));

      // Retain every block in the batch, including the requested one —
      // `_getBlockBytes` keeps entries on read, so caching `startIndex` too
      // means an immediate seek back into it costs no HTTP request.
      this._storeBlock(idx, blockSlice);
      localOffset = blockEndInRange;
    }

    // The first block (startIndex) is the requested one — return directly.
    const firstBlockEnd = startIndex + 1 <= endIndex
      ? entries[startIndex + 1].offset - entries[startIndex].offset
      : batchBytes.length;
    return new Uint8Array(batchBytes.subarray(0, firstBlockEnd));
  }

  /** Swap the pre-decoded `_nextQueue` into the active frame window.
   *  Resets all `_nextQueue*` fields. Callers must verify the next queue
   *  is populated and targets the correct block before calling this.
   *
   *  Unused by `decodeFrameStreaming` since 's bounded window (Task 5):
   *  the decode-ahead machinery this belongs to still runs (kept as a bridge
   *  until Task 7 deletes it alongside `_nextQueue`), but its whole-GOP
   *  result is no longer consumed for playback. Kept working for its
   *  existing direct test coverage. */
  private _swapInNextQueue(): void {
    this._window = this._nextQueue;
    this._windowStartFrame = this._nextQueueStartFrame;
    // One assignment carries bytes + rate + channels + start frame together;
    // this used to be five, and a missed line desynchronised the tuple.
    this._lastAudio = this._nextQueueAudio;
    this._currentGopWidth = this._nextQueueGopWidth;
    this._currentGopHeight = this._nextQueueGopHeight;
    this._cumulativeFrameCount = this._windowStartFrame + this._window.length;
    this._currentGopDecodedBytes = this._window.length > 0
      ? this._window.length * this._window[0].byteLength
      : 0;
    this._nextQueue = [];
    this._nextQueueStartFrame = -1;
    this._nextQueueAudio = null;
    this._nextQueueGopWidth = 0;
    this._nextQueueGopHeight = 0;
  }

  /** Async background task: decode the next GOP block and store its
   *  frames + metadata in `_nextQueue*` fields. Failures are caught
   *  and silently discarded — the next frame request falls through
   *  to the synchronous fetch+decode path.
   *
   *  Uses `_prefetchBlockIndex` (not `_currentBlockIndex`) because the
   *  pre-fetch is for the NEXT block, one ahead of the current one. */
  private async _decodeNextBlockInBackground(lease: PreDecodeLease): Promise<void> {
    const targetIdx = lease.blockIndex;
    if (targetIdx < 0 || targetIdx >= this.remote!.indexEntries.length) return;

    try {
      const blockBytes = await lease.bytes;
      // Optimisation, not correctness: the sync path may have advanced past
      // this block while the fetch was in flight, so skip a decode whose result
      // `_installPreDecode` would refuse anyway.
      if (!this._leaseValid(lease)) return;
      const result = await this._decodeBlock(blockBytes);
      this._installPreDecode(lease, result);
    } catch {
      // Only clean up if this decode still owns the state. A straggler failing
      // after the sync path (or a seek) moved on would otherwise wipe the
      // *successor's* prefetch pointer and next queue, forcing a redundant
      // synchronous fetch + decode.
      if (!this._leaseValid(lease)) return;
      // Background decode failed — the swap path falls through to a sync fetch.
      // Clear the pre-fetch state so that fallback cannot re-use the
      // already-transferred (detached) ArrayBuffer.
      this._prefetchBlockBytes = null;
      this._prefetchBlockIndex = -1;
      this._nextQueue = [];
      this._nextQueueStartFrame = -1;
      this._nextQueueAudio = null;
      this._nextQueueGopWidth = 0;
      this._nextQueueGopHeight = 0;
    }
  }

  /**
   * Install a completed pre-decode as the upcoming GOP, or refuse it.
   *
   * **This is the single correctness check for the whole pre-decode path.**
   * Everything that mutates `_nextQueue*` lives after the lease test, so a
   * stale result cannot be labelled with the current `_cumulativeFrameCount` —
   * which is what served an already-played block as the upcoming GOP in the
   * "second GOP plays in a loop" bug.
   *
   * @returns whether the result was installed.
   */
  private _installPreDecode(lease: PreDecodeLease, result: BlockDecodeResult): boolean {
    if (!this._leaseValid(lease)) return false;

    const allPixels = result.allPixels;
    const view = new DataView(allPixels.buffer, allPixels.byteOffset, allPixels.byteLength);
    const count = view.getUint32(0, true);
    if (count === 0) return false;
    const audioLen = view.getUint32(4, true);

    this._nextQueueAudio = result.lastAudio
      ? {
          bytes: result.lastAudio,
          isPcm: result.lastAudioPcm,
          sampleRate: result.lastAudioSampleRate,
          channels: result.lastAudioChannels,
          startFrame: this._cumulativeFrameCount,
        }
      : null;
    this._notifyAudioReady(this._nextQueueAudio);
    this._nextQueueGopWidth = result.lastGopWidth;
    this._nextQueueGopHeight = result.lastGopHeight;

    const payload = allPixels.subarray(8 + audioLen);
    const frameSize = Math.floor(payload.length / count);
    this._nextQueue = [];
    this._nextQueueStartFrame = this._cumulativeFrameCount;
    for (let i = 0; i < count; i++) {
      // Views, not copies — see the matching note in `pushBlockFrames`.
      this._nextQueue.push(payload.subarray(i * frameSize, (i + 1) * frameSize));
    }
    return true;
  }

  /** True when `targetIdx` is the GOP block immediately after the one
   *  currently queued. The background-decode label
   *  (`_nextQueueStartFrame = _cumulativeFrameCount`) is only correct for
   *  that block — so the fence must be checked at the START of the
   *  background decode AND re-checked after each await, because the sync
   *  path can advance `_currentBlockIndex` (and `_cumulativeFrameCount`)
   *  while the fetch / decode is in flight. Decoding any other block would
   *  label the wrong pixels with the wrong frame numbers, which the swap
   *  path would then serve as the upcoming GOP ("second GOP plays in a
   *  loop" bug). */
  private _isImmediateNextBlock(targetIdx: number): boolean {
    return targetIdx === this._currentBlockIndex + 1;
  }

  /** Claim a pre-decode of `blockIndex` against the current fences, binding the
   *  bytes to the index — see [`PreDecodeLease.bytes`]. */
  private _beginPreDecode(blockIndex: number, bytes: Promise<Uint8Array>): PreDecodeLease {
    return { blockIndex, generation: this._audioGeneration, bytes };
  }

  /** Whether a lease still describes work the decoder wants installed.
   *
   *  Callers may check this early to abandon a decode that is already doomed —
   *  that is an optimisation. The check that matters for *correctness* is the
   *  one inside `_installPreDecode`, at the point of mutation. */
  private _leaseValid(lease: PreDecodeLease): boolean {
    return (
      this._isImmediateNextBlock(lease.blockIndex) &&
      lease.generation === this._audioGeneration
    );
  }

  /** True when the at-start ZIDX index carries per-GOP frame counts
   *  (5-byte entries always do; false only for an empty index). */
  private _indexHasFrameCounts(): boolean {
    const entries = this.remote?.indexEntries;
    return entries ? entries.length > 0 && (entries[0].frame_count ?? 0) > 0 : false;
  }

  /** Uniform frames-per-GOP estimate used only as a defensive fallback
   *  (the §E.7 at-start 5-byte entries always carry per-GOP counts):
   *  `frame_count / entry_count` rounded up, or 0 when unavailable. */
  private _legacyFramesPerGop(): number {
    const entries = this.remote?.indexEntries ?? [];
    const total = this._header?.frame_count ?? 0;
    if (entries.length === 0 || total === 0) return 0;
    return Math.ceil(total / entries.length);
  }

  /** Cumulative frame count up to (but not including) GOP block
   *  `blockIdx`. Uses per-GOP frame counts when available; falls back to
   *  the uniform `blockIdx × frames_per_gop` estimate for legacy
   *  indexes. Returns 0 for the first block and out-of-range inputs. */
  private _prefixFrameCount(blockIdx: number): number {
    const entries = this.remote?.indexEntries ?? [];
    if (blockIdx <= 0 || entries.length === 0) return 0;
    if (this._indexHasFrameCounts()) {
      let acc = 0;
      for (let i = 0; i < Math.min(blockIdx, entries.length); i++) {
        acc += entries[i].frame_count ?? 0;
      }
      return acc;
    }
    return blockIdx * this._legacyFramesPerGop();
  }

  /** Index of the GOP block containing frame `frameIndex`, or the last
   *  block when out of range. Exact with per-GOP frame counts (walks
   *  cumulative counts); a uniform estimate for legacy indexes. */
  private _blockIndexForFrame(frameIndex: number): number {
    const entries = this.remote?.indexEntries ?? [];
    if (entries.length === 0) return 0;
    if (this._indexHasFrameCounts()) {
      let acc = 0;
      for (let i = 0; i < entries.length; i++) {
        acc += entries[i].frame_count ?? 0;
        if (frameIndex < acc) return i;
      }
      return entries.length - 1;
    }
    const framesPerGop = this._legacyFramesPerGop();
    if (framesPerGop <= 0) return 0;
    return Math.min(Math.floor(frameIndex / framesPerGop), entries.length - 1);
  }

  /** Equivalent to `_frameInWindow`. Kept as a distinct method — rather than
   *  inlined or removed — because it (and `pushBlockFrames` below) still has
   *  direct test coverage of the whole-GOP decode-ahead path; both go away
   *  in Task 7 with the rest of that machinery. */
  private frameInQueue(index: number): boolean {
    return this._frameInWindow(index);
  }

  private pushBlockFrames(
    allPixels: Uint8Array,
    lastAudio?: Uint8Array | null,
    lastAudioPcm = false,
    lastAudioSampleRate = 0,
    lastAudioChannels = 0,
    lastGopWidth?: number,
    lastGopHeight?: number,
  ): void {
    const view = new DataView(allPixels.buffer, allPixels.byteOffset, allPixels.byteLength);
    const count = view.getUint32(0, true);
    if (count === 0) {
      throw new Error("GOP block decoded to zero frames");
    }
    const audioLen = view.getUint32(4, true);
    // Audio bytes are at offset 8..8+audioLen. Direct Opus PCM is carried
    // through the same packed region as a raw f32 payload; the metadata
    // arguments below tell AudioPlayer not to route it through decodeAudioData.
    // The packed block carries compressed audio for legacy paths; direct Opus
    // PCM arrives through the WASM side-channel instead. Either way the whole
    // tuple is built in one place, so the bytes can never be published with a
    // stale rate or channel count attached.
    const bytes = audioLen > 0
      ? new Uint8Array(allPixels.subarray(8, 8 + audioLen))
      : lastAudioPcm && lastAudio && lastAudio.length > 0
        ? new Uint8Array(lastAudio)
        : null;
    this._lastAudio = bytes
      ? {
          bytes,
          isPcm: lastAudioPcm,
          sampleRate: lastAudioSampleRate,
          channels: lastAudioChannels,
          startFrame: this._cumulativeFrameCount,
        }
      : null;
    this._notifyAudioReady(this._lastAudio);
    // Pixels start after the 8-byte header + audio bytes.
    const pixelOffset = 8 + audioLen;
    const payload = allPixels.subarray(pixelOffset);
    const frameSize = Math.floor(payload.length / count);
    this._windowStartFrame = this._cumulativeFrameCount;
    this._window = [];
    for (let i = 0; i < count; i++) {
      // Views into `allPixels`, not copies: copying would hold the decoded
      // block AND a full duplicate of every frame at once, doubling peak for
      // a whole GOP of RGBA (ROADMAP ). The views keep `allPixels` alive
      // for exactly as long as the queue needs it.
      this._window.push(payload.subarray(i * frameSize, (i + 1) * frameSize));
    }
    this._cumulativeFrameCount += count;
    this._currentGopDecodedBytes = count * frameSize;
    // Stash GOP dimensions so background decode doesn't overwrite our getters.
    // Use provided values (worker mode) or read from stateful decoder.
    if (lastGopWidth !== undefined && lastGopHeight !== undefined) {
      this._currentGopWidth = lastGopWidth;
      this._currentGopHeight = lastGopHeight;
    } else if (this.stateful) {
      this._currentGopWidth = this.stateful.last_gop_width as number;
      this._currentGopHeight = this.stateful.last_gop_height as number;
    }
  }

  /** Insert (or refresh) a GOP block's raw bytes in the byte cache and
   *  evict down to the byte ceiling. Safe to call repeatedly for the same
   *  index — the newest bytes win and the entry becomes most-recently-used. */
  private _storeBlock(blockIndex: number, bytes: Uint8Array): void {
    this._gopBuffer.set(blockIndex, bytes);
    this._touchBlock(blockIndex);
    this._pruneGopBuffer();
  }

  /** Mark `blockIndex` most-recently-used in the recency list. */
  private _touchBlock(blockIndex: number): void {
    const at = this._gopBufferOrder.indexOf(blockIndex);
    if (at >= 0) this._gopBufferOrder.splice(at, 1);
    this._gopBufferOrder.push(blockIndex);
  }

  /** Evict least-recently-used entries until `_gopBuffer` fits within
   *  `GOP_BUFFER_MAX_BYTES`.
   *
   *  Bounded by bytes rather than entry count: a fixed entry count means
   *  wildly different memory depending on GOP size (~1 MB/block at the
   *  default 500-frame GOP vs ~140 KB/block for the `--kfN` 64-frame
   *  variants), so an entry cap either wastes the budget or blows it. */
  private _pruneGopBuffer(): void {
    let total = 0;
    for (const [, buf] of this._gopBuffer) total += buf.length;

    while (total > Decoder.GOP_BUFFER_MAX_BYTES && this._gopBufferOrder.length > 1) {
      const lru = this._gopBufferOrder.shift();
      if (lru === undefined) break;
      const victim = this._gopBuffer.get(lru);
      if (victim === undefined) continue;
      total -= victim.length;
      this._gopBuffer.delete(lru);
    }
  }

  private resetStreamingState(): void {
    // A seek invalidates any in-flight audio-only pre-decode: its result would
    // belong to the old timeline. The generation bump below is what actually
    // discards it; clearing the fence lets the successor start immediately.
    this._audioOnlyLease = null;
    this._audioGeneration++;
    this._window = [];
    this._windowStartFrame = -1;
    // Release the worker's open GOP: its decompressed body and scratch
    // buffer are the largest thing it holds. Fire-and-forget — the state
    // above is already cleared synchronously, and a rejection here (e.g.
    // the worker is already gone) has nothing left to corrupt.
    void this._closeStream().catch(() => {});
    this._currentBlockIndex = -1;
    this._cumulativeFrameCount = 0;
    this._currentFrame = -1;
    this._lastAudio = null;

    this._cachedFrameIndex = -1;
    this._cachedFramePixels = null;
    this._cachedFrameAudio = null;

    this._currentGopWidth = 0;
    this._currentGopHeight = 0;
    this._currentGopDecodedBytes = 0;
    // Swallow any stale pre-fetch rejection (e.g. network blip after seek).
    this._prefetchBlockBytes?.catch(() => {});
    this._prefetchBlockBytes = null;
    this._prefetchBlockIndex = -1;
    // Clear the multi-depth prefetch queue (stale after seek).
    this._prefetchQueue = [];
    // NOTE: `_gopBuffer` is deliberately NOT cleared. It holds raw compressed
    // GOP bytes, which are position-independent and remain valid across a
    // seek — retaining them is what makes seeking back into recently-played
    // blocks free. Only decode-derived state (frame queues, the stateful WASM
    // decoder below) is genuinely stale after a seek.
    // Clear any in-flight background decode and its result queue. Releasing
    // the slot lets the pipeline restart immediately; the pre-seek decode's
    // `.finally` cannot re-clear it, because the next launch bumps the token.
    this._backgroundDecodePromise = null;
    this._backgroundDecodeLease = null;
    this._nextQueue = [];
    this._nextQueueStartFrame = -1;
    this._nextQueueAudio = null;

    this._nextQueueGopWidth = 0;
    this._nextQueueGopHeight = 0;
    if (this._worker && this.remote) {
      // Worker mode: reset streaming decoder inside the worker.
      this._callWorker("resetState", {
        headerBytes: this.remote.headerBytes!,
        indexEntries: this.remote.indexEntries,
      }).catch(() => {});
    } else if (this.wasm && this.remote) {
      this.stateful = this.wasm.ZmbcWasmDecoder.newStreaming(
        this.remote.headerBytes!,
        this.remote.indexEntries,
      );
      this._state = this._statefulStateView();
    }
  }

  getHeader(): HeaderInfo | null {
    return this._header;
  }

  get frameCount(): number {
    if (this._state) return this._state.frameCount;
    if (this._header) return this._header.frame_count;
    return 0;
  }

  get footerIndex(): FooterIndexEntry[] {
    if (this._state) return this._state.footerIndex;
    if (this.remote) return this.remote.indexEntries;
    if (!this.wasm || !this.buffer) return [];
    return this.wasm.parse_footer_index(new Uint8Array(this.buffer)) ?? [];
  }

  /** Whether this decoder is using range-request streaming. */
  get streaming(): boolean {
    return this._streaming;
  }    /** Raw FLAC audio bytes from the most recent GOP block, or null. */
  get lastAudio(): Uint8Array | null {
    return this._lastAudio?.bytes ?? null;
  }

  /** Frame number of the first frame of the GOP that produced lastAudio. */
  get lastAudioStartFrame(): number {
    return (
      this._lastAudio?.startFrame || (this._windowStartFrame >= 0 ? this._windowStartFrame : 0)
    );
  }

  /** True when the current audio payload is direct f32 PCM from WASM. */
  get lastAudioPcm(): boolean {
    return this._lastAudio?.isPcm ?? false;
  }

  /** Sample rate of direct PCM audio, or 0 for compressed/no audio. */
  get lastAudioSampleRate(): number {
    return this._lastAudio?.sampleRate ?? 0;
  }

  /** Channel count of direct PCM audio, or 0 for compressed/no audio. */
  get lastAudioChannels(): number {
    return this._lastAudio?.channels ?? 0;
  }

  /** Metadata JSON string from the .zmbc file's embedded metadata block,
   *  or null if none present. */
  get metadata_json(): string | null {
    return this._state?.metadataJson ?? null;
  }

  /** Width (px) of the most recently decoded GOP block's frames. Equal to
   *  `header.width` for single-res files; tracks each GOP's own dims for
   *  multi-res files. ROADMAP / §6.34.
   *
   *  Uses the stashed `_currentGop*` values so that a background decode
   *  of the next GOP doesn't overwrite the getter while the player is
   *  still serving frames from the current GOP. */
  get lastGopWidth(): number {
    if (this._currentGopWidth > 0) return this._currentGopWidth;
    if (this._state && this._state.lastGopWidth > 0) return this._state.lastGopWidth;
    return this._header ? this._header.width : 0;
  }

  /** Height (px) of the most recently decoded GOP block's frames. Symmetric
   *  with [`lastGopWidth`]. ROADMAP / §6.34.
   *
   *  Uses the stashed `_currentGop*` values so that a background decode
   *  of the next GOP doesn't overwrite the getter while the player is
   *  still serving frames from the current GOP. */
  get lastGopHeight(): number {
    if (this._currentGopHeight > 0) return this._currentGopHeight;
    if (this._state && this._state.lastGopHeight > 0) return this._state.lastGopHeight;
    return this._header ? this._header.height : 0;
  }

  /** Index (0-based) of the currently playing GOP block in streaming mode.
   *  Returns 0 for full-file mode or before any block has been decoded. */
  // ── Cache/buffer introspection (displayed in player details overlay) ──

  /** Number of frames currently buffered in the active GOP frame queue
   *  (streaming mode). During sequential playback this equals the current
   *  GOP's frame count. Drops to 0 across GOP boundaries until the new
   *  block is fetched and decoded. */
  get frameQueueLength(): number {
    return this._window.length;
  }

  /** Number of frames pre-decoded in the background queue (streaming mode).
   *  When > 0, the next GOP block has been fetched and decoded ahead of
   *  time, eliminating decode stutter at GOP boundaries. When 0, the next
   *  GOP boundary will require a synchronous fetch+decode, which may cause
   *  a brief pause. */
  get nextQueueLength(): number {
    return this._nextQueue.length;
  }

  /** Whether the most recent `decodeFrame` or `decodeFrameAt` call
   *  returned a cached result. This is true when the same frame is
   *  requested twice within the same GOP window (e.g. scrubber pause,
   *  re-render). A cache hit means zero WASM work was done. */
  get lastFrameCacheHit(): boolean {
    return this._cachedFrameIndex >= 0 && this._cachedFrameIndex === this._currentFrame;
  }

  get currentGopBlock(): number {
    return Math.max(0, this._currentBlockIndex);
  }

  /** Total number of GOP blocks in the file (from the seek index).
   *  Returns 0 in full-file mode or when no index is available. */
  get totalGopBlocks(): number {
    if (this.remote) return this.remote.indexEntries.length;
    return 0;
  }

  /** Absolute frame number of the first frame in the currently loaded GOP
   *  block. Returns 0 in full-file mode or before any block is loaded. */
  get currentGopStartFrame(): number {
    return Math.max(0, this._windowStartFrame);
  }

  /** Number of frames in the currently loaded GOP block.
   *  Returns 0 in full-file mode or before any block is loaded. */
  get currentGopFrameCount(): number {
    return this._window.length;
  }

  /** Number of GOP blocks cached in the raw-byte GOP buffer (excluding
   *  the currently-active block). These are blocks that have been
   *  fetched via batch Range requests and cache-hit on next access. */
  get gopCacheSize(): number {
    return this._gopBuffer.size;
  }

  /** Total bytes of *decoded* RGBA currently resident — the active frame
   *  queue plus the decode-ahead queue.
   *
   *  Distinct from `gopCacheBytes`, which counts compressed bytes and is
   *  bounded at 24 MB. This is the budget ROADMAP is about: it is one
   *  to two whole GOPs of RGBA and dwarfs the byte cache. Surfaced so the
   *  cost can be measured against real content before committing to 's
   *  incremental-delivery redesign. */
  get decodedQueueBytes(): number {
    let total = 0;
    for (const f of this._window) total += f.byteLength;
    for (const f of this._nextQueue) total += f.byteLength;
    return total;
  }

  /** Background GOP pre-decodes actually launched since load. Should track
   *  the number of GOP boundaries crossed — if it tracks the *frame* count,
   *  the decode-ahead is fanning out unbounded (the GOP-loop bug). */
  get backgroundDecodesLaunched(): number {
    return this._bgDecodesLaunched;
  }

  /** Pre-decode requests suppressed by the dedup guard or the byte ceiling.
   *  @see backgroundDecodesLaunched */
  /** Audio-only pre-decodes that completed and published PCM. Non-zero means
   *  the pixel ceiling disabled the full pre-decode but audio still arrived
   *  ahead of its GOP boundary — see OPUS.md F6. */
  get audioOnlyPreDecodes(): number {
    return this._audioOnlyDecodes;
  }

  get backgroundDecodesSkipped(): number {
    return this._bgDecodesSkipped;
  }

  /** Total GOP blocks decoded (sync + background) since load.
   *  @see _totalDecodedBlocks */
  get totalDecodedBlocks(): number {
    return this._totalDecodedBlocks;
  }

  /** Total bytes of compressed GOP data currently in the GOP buffer. */
  get gopCacheBytes(): number {
    let total = 0;
    for (const [, buf] of this._gopBuffer) {
      total += buf.length;
    }
    return total;
  }

  /** Number of GOP blocks tracked by the prefetch pipeline (up to
   *  PREFETCH_DEPTH = 3 ahead).
   *
   *  NOTE: an entry here is *not* necessarily still in flight — a completed
   *  prefetch stays queued until consumed or pruned, and on completion its
   *  bytes also land in `_gopBuffer`. Use `gopCacheSize` for bytes known to
   *  be resident; treat the two as overlapping, not disjoint. */
  get prefetchQueueLength(): number {
    return this._prefetchQueue.length;
  }

  /** Array of {blockIndex, byteLength} for each GOP block currently in
   *  the cached GOP buffer. Used by the player to draw cache-highlighted
   *  regions on the scrubber. */
  get cachedBlockRanges(): Array<{blockIndex: number; byteLength: number}> {
    const result: Array<{blockIndex: number; byteLength: number}> = [];
    for (const [idx, buf] of this._gopBuffer) {
      result.push({ blockIndex: idx, byteLength: buf.length });
    }
    return result;
  }

  /** Current estimated network bandwidth in bytes per second, computed
   *  from a sliding 2-second window of completed Range requests.
   *  Returns 0 until the first fetch completes, or when no data has
   *  been fetched in the last 2 seconds (idle/dead). */
  /** Total compressed size of the loaded file, or 0 when not yet known.
   *  Sourced from the range-request probe, so it needs no extra fetch. */
  get fileBytes(): number {
    return this.remote?.fileSize ?? 0;
  }

  /** Which decoder handles Opus audio.
   *
   *  `wasm` means the pure-Rust decoder, which runs BELOW real-time (see
   *  PERF.md §6) — worth surfacing, because it is the difference between
   *  smooth playback and a multi-second stall at every GOP boundary. Always
   *  `wasm` without a worker, since the passthrough is negotiated there.
   */
  get audioBackend(): "webcodecs" | "wasm" {
    return this._audioBackend;
  }

  get bandwidthEstimate(): number {
    return this._bandwidthBps;
  }

  /** Record a completed fetch and update the bandwidth estimate.
   *  Called after every successful Range request completes.
   *  @param bytesFetched - number of (compressed) bytes received. */
  private _recordFetch(bytesFetched: number): void {
    const now = performance.now();
    this._fetchTimestamps.push({ bytes: bytesFetched, time: now });

    // Prune entries older than BANDWIDTH_WINDOW_MS.
    const cutoff = now - Decoder.BANDWIDTH_WINDOW_MS;
    this._fetchTimestamps = this._fetchTimestamps.filter(t => t.time >= cutoff);

    // Compute bandwidth: sum(bytes) / window duration.
    const windowMs = this._fetchTimestamps.length > 0
      ? now - this._fetchTimestamps[0].time
      : 0;
    const totalBytes = this._fetchTimestamps.reduce((sum, t) => sum + t.bytes, 0);
    this._bandwidthBps = windowMs > 50
      ? totalBytes / (windowMs / 1000)
      : totalBytes > 0
        ? totalBytes / (Decoder.BANDWIDTH_WINDOW_MS / 1000) // Pre-window estimate
        : 0;
  }

  /**
   * Frame N as the full bundled record, with per-GOP dims + optional audio.
   * Additive over [`decodeFrame`] — the existing `Promise<Uint8Array>` API
   * is unchanged for callers that don't need per-frame dim awareness.
   *
   * Ownership: unlike [`decodeFrame`] (a direct, zero-copy view into WASM
   * linear memory / the streaming window, valid only until the next decode
   * call), the `pixels` field here is always a decoder-owned copy — the
   * same one backing the same-frame cache — so it stays valid for the
   * lifetime of the object regardless of later decodes, GOP boundaries, or
   * (in streaming mode) the returned frame being evicted from the bounded
   * window and its buffer handed back to the worker for reuse. No
   * caller-side copy is needed to retain it.
   *
   * ROADMAP returns `{ pixels, width, height, audio, audioStartFrame }`
   * so the player can size the WebGL texture per frame for multi-res
   * playback. `audio` is `null` when the current GOP carries no FLAC
   * payload; `audioStartFrame` is the absolute (0-indexed) frame number
   * of the GOP's first frame, used by the player for A/V offset derivation.
   *
   * Decode failure surfaces as a rejected Promise (matches `decodeFrame`).
   */
  async decodeFrameAt(index: number): Promise<DecodedFrameAt> {
    // return cached Uint8Array on repeated frame requests without
    // re-entering WASM or allocating a new JS buffer. The Rust-side
    // `cached_rgba` + `Uint8Array::view` already avoids re-decoding and
    // copying, but this JS cache skips the WASM call entirely.
    //
    // Dimensions come from `_cachedFrameWidth`/`_cachedFrameHeight`
    // (stored alongside the pixel buffer when it was produced) rather than
    // `stateful.last_gop_*` or `_header.width` — the header only knows the
    // file's max dimensions for multi-res files (ROADMAP §6.34), whereas
    // the cached dims capture the exact GOP dimensions from the original
    // decode. ROADMAP .
    if (this._cachedFrameIndex === index && this._cachedFramePixels !== null) {
      const cachedWidth = this._cachedFrameWidth > 0
        ? this._cachedFrameWidth
        : (this._header ? this._header.width : 0);
      const cachedHeight = this._cachedFrameHeight > 0
        ? this._cachedFrameHeight
        : (this._header ? this._header.height : 0);
      return {
        pixels: this._cachedFramePixels,
        width: cachedWidth,
        height: cachedHeight,
        audio: this._cachedFrameAudio?.bytes ?? null,
        audioPcm: this._cachedFrameAudio?.isPcm ?? false,
        audioSampleRate: this._cachedFrameAudio?.sampleRate ?? 0,
        audioChannels: this._cachedFrameAudio?.channels ?? 0,
        audioStartFrame: this._cachedFrameAudio?.startFrame ?? 0,
      };
    }

    const pixels = await this.decodeFrame(index);

    // update the JS-side cache. Clone the Uint8Array so the cache
    // holds a stable copy independent of future WASM memory operations —
    // and, in streaming mode, independent of `_window` eviction/reuse too
    //. This same copy is what gets returned below.
    const ownedPixels = new Uint8Array(pixels);
    this._cachedFrameIndex = index;
    this._cachedFramePixels = ownedPixels;
    // One assignment: the tuple cannot be partially captured.
    this._cachedFrameAudio = this._lastAudio;

    let width: number;
    let height: number;
    let audio: Uint8Array | null;
    let audioPcm: boolean;
    let audioSampleRate: number;
    let audioChannels: number;
    let audioStartFrame: number;
    if (this._state) {
      // One branch for both backends: the normalised view answers the
      // backend-specific questions, and audio has a single home (`_lastAudio`).
      const a = this._lastAudio;
      width = this._state.lastGopWidth;
      height = this._state.lastGopHeight;
      audio = a?.bytes ?? null;
      audioPcm = a?.isPcm ?? false;
      audioSampleRate = a?.sampleRate ?? 0;
      audioChannels = a?.channels ?? 0;
      audioStartFrame = a?.startFrame ?? 0;
    } else if (this._streaming) {
      // Streaming mode (worker or direct WASM): the GETTERS
      // `lastGopWidth`/`lastGopHeight` check `_currentGopWidth` first
      // (set by `pushBlockFrames`/`_swapInNextQueue`), then fall back
      // to decoder state. This captures the correct per-GOP dimensions
      // for multi-res files instead of falling through to `_header.width`.
      width = this.lastGopWidth;
      height = this.lastGopHeight;
      audio = this._lastAudio?.bytes ?? null;
      audioPcm = this.lastAudioPcm;
      audioSampleRate = this.lastAudioSampleRate;
      audioChannels = this.lastAudioChannels;
      audioStartFrame = this.lastAudioStartFrame;

    } else {
      // Free-function path: WASM doesn't expose last_gop_*; fall
      // back to header dims (multi-res unsupported in flat mode).
      width = this._header ? this._header.width : 0;
      height = this._header ? this._header.height : 0;
      audio = this._lastAudio?.bytes ?? null;
      audioPcm = this._lastAudio?.isPcm ?? false;
      audioSampleRate = this._lastAudio?.sampleRate ?? 0;
      audioChannels = this._lastAudio?.channels ?? 0;
      audioStartFrame = this._lastAudio?.startFrame ?? 0;
    }
    // Store GOP dims alongside the cached pixel buffer so the cache hit
    // path returns correct dimensions even after a streaming reset.
    this._cachedFrameWidth = width;
    this._cachedFrameHeight = height;
    // Return `ownedPixels` (the copy just made above for the JS-side cache),
    // not the raw `pixels` reference `decodeFrame` returned. Same ownership
    // contract as the cache-hit branch above: callers always get a
    // decoder-owned buffer that is never mutated in place, valid for the
    // lifetime of the object. In streaming mode `pixels` is a live view into
    // `_window[...]` that can be evicted and handed back to the worker for
    // reuse — including by this very call's own
    // proactive refill, which can fire before this function returns — so
    // returning it directly would be unsafe for a caller that retains it.
    // The copy costs nothing extra: it already happens unconditionally on
    // every cache miss, a few lines up.
    return {
      pixels: ownedPixels,
      width,
      height,
      audio,
      audioPcm,
      audioSampleRate,
      audioChannels,
      audioStartFrame,
    };
  }
}

type WasmModule = typeof import("zmbc-decoder-wasm");

