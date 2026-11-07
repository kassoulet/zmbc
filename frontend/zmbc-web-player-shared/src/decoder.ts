/// <reference path="./zmbc-decoder-wasm-shim.d.ts" />

import { bppFromPixelFormat } from "./format-helpers";
import { traceFetch, traceReset, traceSummary } from "./fetch-trace";
import { traceGop, traceGopReset, traceGopSummary } from "./gop-trace";
import {
  DEFAULT_FETCH_POLICY,
  normalizeFetchPolicy,
  planGopBatchEnd,
  gopBufferBudget,
} from "./fetch-policy";
import type { DecoderFetchPolicy } from "./fetch-policy";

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
 * HTTP reads are GOP-batched, never fixed-size chunks:
 * `ZmbcRemoteFile.open()` pulls the header, the at-start ZIDX index and
 * the first GOP blocks in ONE request, and every GOP block read (prefetch,
 * cold-start, seek) fetches a GOP-aligned byte span covering at least
 * `MIN_UNDECODED_GOPS` (2) GOPs — extended to the 1 MiB
 * `MIN_BATCH_FETCH_SIZE` floor when two GOPs are smaller than that, capped
 * by `MAX_BATCH_FETCH_BYTES` — so a request is never smaller than 1 MiB
 * and never wastes bytes on grid alignment. The decoder coalesces
 * consecutive cold-start / seek-miss blocks (`_fetchBlockBatch`) and keeps
 * at least two undecoded GOPs cached or in flight at all times, so a GOP
 * boundary never waits on a fetch.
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
 *  This used to be five loose fields, repeated in parallel families
 *  (`_lastAudio*`, `_cachedFrameAudio*`) plus the worker's mirror — hand-copied
 *  between each other at over a dozen sites. A partial copy (setting
 *  `sampleRate` but forgetting `channels`) was silent and not expressible as a
 *  type error, and two past audio-gap bugs were state-desync bugs of exactly
 *  that shape. Passing one value makes the tuple indivisible. */
/** A claim on pre-decoding one GOP block (now used only by the audio-only
 *  pre-decode, `_maybeStartAudioOnlyPreDecode` — the whole-GOP pixel
 *  decode-ahead this also once guarded was retired in favour of the sliding
 *  window).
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
 *  `_backgroundDecodeToken` existed to do. */
/** The last decode's published state, normalised across execution modes.
 *
 *  `Decoder` runs either worker-backed or in-process, and every accessor used to
 *  re-derive its answer by asking which — `if (worker && workerState) … if
 *  (stateful) … else fallback`, about thirty times over, each repeating the
 *  precedence by hand. The two backends already published the same values, just
 *  under different names (`workerState.lastAudioPcm` vs
 *  `stateful.last_audio_pcm`), so normalising them once lets the accessors read
 *  one field.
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

interface PreDecodeLease {
  readonly blockIndex: number;
  readonly generation: number;
  /** The block's bytes, captured **with** the index at the point the lease is
   *  created, rather than read from a separately-updated pointer later.
   *
   *  This binding is load-bearing: reading the index at launch and the bytes
   *  at decode time would leave a window where they describe different
   *  blocks, and decoding one block's bytes under another's label is
   *  precisely the "second GOP plays in a loop" defect the whole-GOP
   *  decode-ahead machinery this once guarded was retired for. Capturing
   *  both at once makes that divergence unrepresentable. */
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
  /** GOP count (u24 LE; 0 = unknown, e.g. not yet back-patched). */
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
  /** Number of video frames in this GOP (always present in the
   *  at-start ZIDX 5-byte entries). 0 means "use the GOP lead-in's count".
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
  /** RGBA of the frame. Owned by the decoder and REUSED: it is only valid
   *  until the next `decodeFrameAt()` call on the same decoder — consume
   *  or copy it synchronously (every player path uploads / resamples it
   *  right after the `await`). */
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
/** Size of the flat ZMBC header content in bytes (docs/FORMAT.md "Header", 36 bytes):
 *  magic(4) + version(2) + width(2) + height(2) +
 *  pixel_format(1) + compression(1) + audio_codec(1) +
 *  audio_channels(1) + audio_bits_per_sample(1) + audio_sample_rate(4) +
 *  framerate_num(4) + framerate_den(4) + frame_count(4) + flags(1) +
 *  display_aspect_ratio(1) + reserved(3). */
const HEADER_SIZE = 36;
/** File-absolute byte offset where the first GOP chunk starts.
 *  CHUNK_HEADER_SIZE + (HEADER_SIZE - 4) = 12 + 32 = 44. */
const FIRST_GOP_OFFSET = CHUNK_HEADER_SIZE + (HEADER_SIZE - 4);
/** At-start ZIDX chunk: `u32 entry_count` prefix size. */
const ZIDX_AT_START_COUNT_SIZE = 4;
/** At-start ZIDX entry size: `u32 keyframe_block_size | u8 frame_count`
 *  (one entry per GOP block). */
const ZIDX_AT_START_ENTRY_SIZE = 5;
/** Largest GOP block an index entry may declare. A single GOP is fetched
 *  and copied whole (the batch planner cannot split it), so an upload-sized
 *  GOP would cost gigabytes in the tab. Real high-entropy captures reach
 *  ~134 MiB in a 255-frame GOP (hplus_003); keep in sync with the Worker. */
export const MAX_GOP_BLOCK_BYTES = 256 * 1024 * 1024;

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

/** Floor (not target) for a single Range request: 1 MiB by default.
 *  Requests are sized by GOP content — a batch covers at least
 *  `MIN_UNDECODED_GOPS` (2) GOPs, and when two GOPs total less than this
 *  floor the batch is extended with more GOPs until it reaches the floor
 *  (capped by `MAX_BATCH_FETCH_BYTES`). No request smaller than the floor
 *  ever hits the network, except the clamped open() probe on a sub-floor
 *  file. 1 MiB matches typical GOP-block sizes (~0.5-1 MB at the default
 *  500-frame GOP), so the floor rarely adds a full extra GOP.
 *
 *  Both this floor and the GOP depth are tunable per-session via
 *  `DecoderFetchPolicy` (URL params or saved preference — see
 *  `fetch-policy.ts`); this constant is the default when no policy is set. */
const MIN_BATCH_FETCH_SIZE = DEFAULT_FETCH_POLICY.minBatchFetchSize;

// ── Inner-ZMBV chunk flag byte (per-delta short-circuit) ──────────────────

/**
 * Bit layout of the first decompressed byte of each inner-ZMBV chunk
 * (keyframe body, delta body). Bits 4-7 are reserved per
 * `docs/FORMAT.md` §Spec Notes E2.
 *
 * Bit 3 (`SKIP_FRAME`) was once unused and is now a per-delta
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
 *   - `0x08` is `INNER_FLAG_SKIP_FRAME` (`pub const` in decode.rs).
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
  // producing corrupt decode.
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

// The slow-link decision lives in its own module (the AV1 engine needs the
// same comparison without pulling this file's wasm glue into its bundle).
import { canStreamFromSample } from "./stream-viability";
import { readCachedFile, storeCachedFile } from "./stream-cache";
export { MIN_SPEED_SAMPLE_MS, STREAM_SPEED_MARGIN, canStreamFromSample } from "./stream-viability";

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
   *  Derived from the at-start ZIDX Σ of entry sizes; META is
   *  appended beyond it. Used by fetchFrameRange as the end bound for the
   *  last GOP. */
  private _frameRegionEnd: number = 0;
  /** The initial Range response (bytes 0..N, clamped at the file size),
   *  kept for the session. Every GOP batch starts at or before it, so the
   *  overlapping prefix is served from here instead of being re-downloaded
   *  — a file smaller than 1 MiB is fully served by it and costs no further
   *  requests. When the fetch policy's GOP depth spans more than the floor,
   *  `_extendInitialReadToPolicySpan` appends the exact tail, so the first
   *  `minUndecodedGops` GOPs are resident before playback starts. This is
   *  the ONLY byte span cached here: GOP batches fetch exact spans and the
   *  decoder's `_gopBuffer` retains those bytes. */
  private _initialChunk: Uint8Array | null = null;
  /** Bytes the first chunk delivered (header + index + first GOPs) and how
   *  long it took, for the speed estimate that decides whether this link can
   *  stream the file. `initialChunkMs` is 0 when the read failed. */
  initialChunkBytes: number = 0;
  initialChunkMs: number = 0;

  private constructor(url: string) {
    this.url = url;
  }

  /** Create and initialise: fetch header + at-start ZIDX index.
   *
   *  The first request reads the policy's `minBatchFetchSize` (the floor,
   *  default 1 MiB). That single response doubles as the Range-support
   *  probe, reports the total file size (Content-Range), and — because the
   *  header, the at-start ZIDX index and the first GOP blocks all sit at
   *  the front of the file — provides the header bytes and the index too.
   *  The old sequence of four small reads (44-byte header, 1-byte probe,
   *  12-byte chunk header, index content) is one request; the surplus is
   *  retained as `_initialChunk` so the first GOP batch — which always
   *  overlaps it — is served from it without any further fetch.
   *
   *  When the index shows that the policy's first batch spans more than the
   *  floor (a deep `minUndecodedGops` on large-GOP files), the exact tail
   *  is fetched and appended to `_initialChunk` before `open()` resolves:
   *  playback starts with the first batch already resident, so blk#0 never
   *  waits on a multi-GOP transfer (the measured 2.6 s → 8.5 s cold-start
   *  regression at `?gops=4` on a 0.3 MiB/s link — see PERF.md §7).
   *
   *  @param policy The normalized fetch policy. The floor sizes the first
   *   request; `minUndecodedGops`/`maxBatchFetchBytes` size the extension
   *   via the same GOP walk the batch planner uses. */
  static async open(
    url: string,
    policy: Required<DecoderFetchPolicy> = DEFAULT_FETCH_POLICY,
  ): Promise<ZmbcRemoteFile> {
    const rf = new ZmbcRemoteFile(url);
    const startedAt = performance.now();
    const initialReadSize = policy.minBatchFetchSize;

    let initial: Uint8Array;
    try {
      const resp = await fetch(url, {
        headers: { Range: `bytes=0-${initialReadSize - 1}` },
      });
      if (!resp.ok && resp.status !== 206) {
        throw new Error(`Range request failed: HTTP ${resp.status}`);
      }
      initial = new Uint8Array(await resp.arrayBuffer());
      traceFetch({
        kind: "initial",
        url,
        rangeStart: 0,
        rangeEnd: initialReadSize - 1,
        bytes: initial.length,
        status: resp.status,
      });
      // Same defensive guard as fetchRange: a 200 means the server ignored
      // the Range header and sent the whole file — refusing keeps every
      // block slice computed from this buffer aligned. A file smaller than
      // the request still arrives whole and is fine.
      if (resp.status !== 206 && initial.length > initialReadSize) {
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
        rangeEnd: initialReadSize - 1,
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

    // Retain the initial read (first GOP blocks included) so the first GOP
    // batch is served from it, then parse the ZIDX index from the same
    // buffer when it fits, and extend the read to the policy's first-batch
    // span if that is larger than the floor.
    rf._initialChunk = initial;
    await rf.fetchFooterIndex(initial);
    await rf._extendInitialReadToPolicySpan(policy);
    // The whole first chunk, however many requests it took, is one sample of
    // this link's download speed.
    rf.initialChunkBytes = rf._initialChunk.length;
    rf.initialChunkMs = performance.now() - startedAt;
    return rf;
  }

  /**
   * Size the initial read up to where the policy's `minUndecodedGops`-th
   * GOP ends — `max(floor, depth × mean-GOP-bytes)`, computed exactly from
   * the index (the file position where the depth-th GOP ends) and clamped
   * to `[floor, cap]` since the batch planner would never fetch past the
   * cap. The floor-sized first request can leave blk#0 straddling its end
   * on large-GOP files; a deep `?gops=N` policy then makes the very first
   * block's open wait for a whole multi-GOP batch transfer (the measured
   * 2.6 s → 8.5 s cold-start regression at `?gops=4`, PERF.md §7).
   * Fetching the tail NOW — still inside `open()`, before playback starts
   * — moves that wait off the critical path: playback begins with
   * `minUndecodedGops` GOPs resident and blk#0 opens in ~wasm time. No-op
   * when the index is absent or the floor already covers the depth GOPs.
   */
  private async _extendInitialReadToPolicySpan(
    policy: Required<DecoderFetchPolicy>,
  ): Promise<void> {
    const initial = this._initialChunk;
    if (!initial || this.indexEntries.length === 0) return;
    // Whole file already resident (server clamped the initial read below
    // the floor) — nothing left to extend, and a `max(…, floor)` below
    // would otherwise re-raise the target past EOF and fire an empty
    // request.
    if (this.fileSize > 0 && initial.length >= this.fileSize) return;
    // The byte position where the depth-th GOP ends: the start offset of
    // the next entry, or the frame-region end for the last GOP. Never past
    // EOF, never below the floor, never past the cap.
    const depth = Math.min(policy.minUndecodedGops, this.indexEntries.length);
    let targetEndByte =
      depth < this.indexEntries.length
        ? this.indexEntries[depth].offset
        : this._frameRegionEnd > 0
          ? this._frameRegionEnd
          : this.fileSize;
    if (this.fileSize > 0 && targetEndByte > this.fileSize) targetEndByte = this.fileSize;
    targetEndByte = Math.min(
      Math.max(targetEndByte, policy.minBatchFetchSize),
      policy.maxBatchFetchBytes,
    );
    if (targetEndByte <= initial.length) return;
    // The tail is contiguous with the initial read (starts exactly where it
    // ended), so the two splice into one cache span.
    const tail = await fetchRange(this.url, initial.length, targetEndByte - 1, "initial");
    const merged = new Uint8Array(initial.length + tail.length);
    merged.set(initial);
    merged.set(tail, initial.length);
    this._initialChunk = merged;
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

  /** Try to parse just enough of a buffer to confirm it is a valid .zmbc header
   *  and return a minimal {@link HeaderInfo}, or null when the buffer does not look
   *  like a .zmbc file at all (wrong magic, too short, or unparseable). This is the
   *  cheap pre-check used by {@link Decoder.loadStreaming} so a wrong URL does not
   *  surface as an obscure index/error downstream.
   *
   *  It deliberately does NOT touch the WASM module and does NOT require the full
   *  header to be parseable — a file whose magic is right but whose pixel format is
   *  bogus still returns non-null here, because downstream validation (WASM
   *  `validate_header_bytes` / the full `parseHeader`) will report that properly.
   */
  static tryParseHeader(buf: Uint8Array): HeaderInfo | null {
    if (!buf || buf.length < HEADER_SIZE) return null;
    if (buf[0] !== 0x5A || buf[1] !== 0x4D || buf[2] !== 0x42 || buf[3] !== 0x43) return null;
    try {
      return new ZmbcRemoteFile("").parseHeader(buf);
    } catch {
      return null;
    }
  }

  /** Parse header metadata from raw bytes (36-byte ZMBC header, docs/FORMAT.md "Header").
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
    // u24 LE GOP count in the header's 3 trailing bytes (0 = unknown).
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

  /** Locate and parse the at-start ZIDX chunk that sits immediately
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
    // An index longer than the file is bogus — never fetch it.
    if (contentStart + chunkLen > this.fileSize) return;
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

    const entries: FooterIndexEntry[] = [];
    let cumulativeOffset = gopBase;
    for (let e = 0; e < entryCount; e++) {
      const off = ZIDX_AT_START_COUNT_SIZE + e * ZIDX_AT_START_ENTRY_SIZE;
      const blockSize = cdv.getUint32(off, true);
      const frameCount = cdv.getUint8(off + ZIDX_AT_START_COUNT_SIZE);
      // Refuse the file outright — sequential fallback would still
      // fetch the oversized GOP whole.
      if (blockSize > MAX_GOP_BLOCK_BYTES) {
        throw new Error(
          `GOP ${e} declares ${blockSize} bytes (max ${MAX_GOP_BLOCK_BYTES})`,
        );
      }
      // GOPs past the end of the file mean a bogus index — drop it
      // like a CRC mismatch and keep sequential decoding.
      if (cumulativeOffset + blockSize > this.fileSize) return;
      entries.push({
        offset: cumulativeOffset,
        is_keyframe: true,
        frame_count: frameCount > 0 ? frameCount : undefined,
      });
      cumulativeOffset += blockSize;
    }
    this.indexEntries = entries;
    // End of the GOP stream = gopBase + Σ(sizes) (META sits beyond).
    this._frameRegionEnd = cumulativeOffset;
  }
  /** End of the GOP stream (exclusive) — the META chunk sits beyond it.
   *  Derived from the at-start ZIDX Σ of entry sizes; 0 when unknown.
   *  Lets callers estimate the last GOP's byte size consistently with what
   *  `fetchFrameRange` actually fetches. */
  get frameRegionEnd(): number {
    return this._frameRegionEnd;
  }

  /**
   * Fetch the range covering frames [startIdx, endIdx] (inclusive) as ONE
   * exact GOP-aligned byte span — no fixed-size chunking or alignment.
   * Request sizing is the caller's job: the decoder batches at least
   * `MIN_UNDECODED_GOPS` GOPs and never issues a span below the
   * `MIN_BATCH_FETCH_SIZE` (1 MiB) floor (see `_planBlockBatch`). This
   * exact-span contract is what keeps network requests GOP-shaped instead
   * of 1 MiB grid-aligned.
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
    if (end < start) {
      throw new Error(`Invalid GOP byte span ${start}-${end}`);
    }

    // Serve the overlap with the initial read (bytes 0..N from open()) so
    // the first GOP batch does not re-download the initial chunk — this is
    // the only cached span, and a seek back into it is free too. The
    // uncovered suffix — if any — is fetched as ONE exact GOP-aligned
    // request.
    const out = new Uint8Array(end - start + 1);
    const initial = this._initialChunk;
    let pos = start;
    if (initial && pos < initial.length) {
      const to = Math.min(initial.length - 1, end);
      traceFetch({
        kind: "video-cache",
        url: this.url,
        rangeStart: pos,
        rangeEnd: to,
        bytes: to - pos + 1,
        fromCache: true,
      });
      out.set(initial.subarray(pos, to + 1), 0);
      pos = to + 1;
    }
    if (pos <= end) {
      const buf = await fetchRange(this.url, pos, end);
      out.set(buf, pos - start);
    }
    return out;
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
  /** Stateful decoder. Null if using fallback. */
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
  private _batchInFlight: Promise<boolean> | null = null;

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
  /** Number of frames that were skipped/dropped (not decoded/presented). */
  private _missedFrames: number = 0;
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
  /** Backing store `decodeFrameAt` copies each frame into, reused across
   *  frames of the same size. A fresh `new Uint8Array(pixels)` per frame
   *  was ~85 MB/s of garbage at 640×480 × 70 fps — GC pauses show up as
   *  dropped frames. */
  private _frameBuf: Uint8Array | null = null;
  /** GOP width at the time `_cachedFramePixels` was produced. Stored
   *  alongside the cached pixels so the cache hit path can return the
   *  correct GOP dimensions even when `_currentGopWidth` is 0 (e.g.
   *  after a reset). Without this, the fallback to `_header.width`
   *  returns the header's max dims instead of the actual GOP dims. */
  private _cachedFrameWidth: number = 0;
  /** GOP height at the time `_cachedFramePixels` was produced. */
  private _cachedFrameHeight: number = 0;
  /** In-flight GOP batch requests (compressed bytes for a run of upcoming
   *  blocks). Each entry is ONE Range request covering `[index..endIndex]`
   *  (≥ `MIN_UNDECODED_GOPS` GOPs, grown to the 1 MiB floor); `bytes`
   *  resolves to the first block's bytes and every block in the batch is
   *  also stored in `_gopBuffer`. Entries are kept after consumption (they
   *  still represent coverage) and pruned once playback passes them, or on
   *  failure. `endIndex` is absent on manually-constructed entries (tests),
   *  where it defaults to `index`. */
  private _prefetchQueue: Array<{index: number; endIndex?: number; bytes: Promise<Uint8Array>}> = [];
  /** How many GOP blocks ahead must always be cached or in flight. The
   *  prefetch pipeline refires as soon as coverage drops below this, so a
   *  GOP boundary never waits on a fetch. Instance value: the constructor
   *  sets it from the session's `DecoderFetchPolicy`; the static is the
   *  default. */
  private static readonly MIN_UNDECODED_GOPS = DEFAULT_FETCH_POLICY.minUndecodedGops;
  /** Hard cap on one batch request's byte size. Bounds memory when GOPs
   *  are large (a two-GOP batch of ~4 MB GOPs would otherwise be ~8 MB);
   *  small GOPs stop at the floor long before hitting this. Instance value
   *  from the session policy; static is the default. */
  private static readonly MAX_BATCH_FETCH_BYTES = DEFAULT_FETCH_POLICY.maxBatchFetchBytes;
  /** Effective GOP depth for this decoder: how many undecoded GOPs the
   *  pipeline keeps cached or in flight. Set from the constructor's
   *  `fetchPolicy` (default 2). */
  private _minUndecodedGops = Decoder.MIN_UNDECODED_GOPS;
  /** Effective request floor (bytes) for this decoder. Set from the
   *  constructor's `fetchPolicy` (default 1 MiB). */
  private _minBatchFetchSize = MIN_BATCH_FETCH_SIZE;
  /** Effective per-request byte cap for this decoder. Set from the
   *  constructor's `fetchPolicy` (default 8 MiB). */
  private _maxBatchFetchBytes = Decoder.MAX_BATCH_FETCH_BYTES;
  /** Byte ceiling for `_gopBuffer`. Once exceeded, least-recently-used
   *  blocks are evicted. 24 MB holds ~24 blocks at the default 500-frame
   *  GOP (~1 MB/block) — comfortably more than the two undecoded GOPs the
   *  pipeline keeps ahead, plus real headroom for seeking back into
   *  recently-played blocks. */
  private static readonly GOP_BUFFER_MAX_BYTES = 24 * 1024 * 1024;
  /** The budget actually enforced: `GOP_BUFFER_MAX_BYTES` until `open()` has
   *  the index, then `gopBufferBudget` (grows for high-bitrate files whose
   *  single GOP outweighs the fixed default). */
  private _gopBufferMaxBytes = Decoder.GOP_BUFFER_MAX_BYTES;

  /** Cache of GOP block raw (compressed) bytes.
   *  Populated by the prefetch pipeline and by `_fetchBlockBatch`; read —
   *  and retained — by `_getBlockBytes`. Survives seeks: the bytes are
   *  position-independent, so only decode-derived state is reset. */
  private _gopBuffer: Map<number, Uint8Array> = new Map();
  /** Recency list for `_gopBuffer` (least-recently-used first). Maintained
   *  by `_touchBlock` on every insert and every read; drained by
   *  `_pruneGopBuffer` when the cache exceeds `GOP_BUFFER_MAX_BYTES`. */
  private _gopBufferOrder: number[] = [];
  /** Frame batches pulled from the worker since load (`_pullBatch`
   *  successes). The sliding window's real analogue of the whole-GOP
   *  decode-ahead's launch/skip counters (that pipeline was deleted;
   *  this replaces `_bgDecodesLaunched` / `_bgDecodesSkipped`, which never
   *  incremented once the pipeline was gone and always read 0). Increments
   *  roughly once per `BATCH_FRAMES` frames played — a healthy session's
   *  count tracks frame count / `BATCH_FRAMES`, not GOP count, since a
   *  batch pull happens continuously through a GOP, not just at its
   *  boundary. Surfaced in the details overlay. */
  private _batchesPulled: number = 0;
  /** Lease held by the in-flight audio-only pre-decode, or null when idle.
   *  Guards `_maybeStartAudioOnlyPreDecode` against launching a second
   *  decode for a block already being decoded (see `_maybeStartAudioOnlyPreDecode`). */
  private _audioOnlyLease: PreDecodeLease | null = null;
  private _audioOnlyPromise: Promise<void> | null = null;
  /** Block index whose audio-only pre-decode most recently *finished*
   *  (success or failure), or -1. `_audioOnlyLease` only dedups while a
   *  decode is in flight — the instant it settles, `finally` nulls the
   *  lease, and `_ensurePrefetchPipeline` (called from `showFrame` on every
   *  rendered frame) would otherwise relaunch the same block's decode for
   *  the rest of the GOP. This is cleared on `_openStream` /
   *  `resetStreamingState` so a fresh block (including a backward reopen)
   *  gets its own attempt. */
  private _audioOnlyCompletedBlock: number = -1;
  /** Block whose video body the worker was last asked to decompress ahead of
   *  its boundary (`prepareGopStream`); -1 = none. Reset on seek. */
  private _preparedBlock: number = -1;
  /** Audio-only pre-decodes that landed. Surfaced for diagnostics. */
  private _audioOnlyDecodes: number = 0;
  private _audioBackend: "webcodecs" | "unavailable" = "unavailable";
  /** Total GOP blocks opened as a stream since load. Incremented at the
   *  single `_openStream` chokepoint. With per-GOP frame counts in the seek
   *  index, a far backward seek opens only the target block, so this counter
   *  does not scale with seek distance — the deferred backward-seek
   *  optimization's observable signature. It is not flat in an absolute
   *  sense, though: a backward scrub to an earlier point *within* the
   *  currently open GOP also reopens the stream (streamed seek), so
   *  this increments on that path too, not only on GOP boundaries. Surfaced
   *  in the details overlay. */
  private _totalDecodedBlocks: number = 0;
  /** Stashed width of the current GOP block, set by `_openStream`. */
  private _currentGopWidth: number = 0;
  /** Stashed height of the current GOP block. */
  private _currentGopHeight: number = 0;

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
   * @param fetchPolicy Optional tunable streaming fetch policy (GOP depth,
   *   request floor, cap). Missing fields keep the defaults — see
   *   `fetch-policy.ts`. Pass the per-session policy resolved from URL
   *   params / saved preference here; the defaults match what the player
   *   has shipped with.
   */
  constructor(worker?: Worker, fetchPolicy?: DecoderFetchPolicy) {
    const policy = normalizeFetchPolicy(fetchPolicy);
    this._minUndecodedGops = policy.minUndecodedGops;
    this._minBatchFetchSize = policy.minBatchFetchSize;
    this._maxBatchFetchBytes = policy.maxBatchFetchBytes;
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

  /**
   * Load a .zmbc from a URL (full-file fetch).
   *
   * @param cacheKey When set, keep the download under this key before handing
   *   the buffer to the decoder (see `stream-cache.ts`). The copy has to
   *   happen here: `loadFromArrayBuffer` transfers the buffer to the decode
   *   worker, which detaches it — a `byteLength` of 0 is all that is left
   *   afterwards.
   */
  async load(url: string, cacheKey?: string): Promise<HeaderInfo> {
    await this.initWasm();
    // Fresh trace session for the full-file path too, so the free()
    // summary never inherits a previous session's counters.
    traceReset(url);
    traceGopReset(url);
    const resp = await fetch(url);
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    this.buffer = await resp.arrayBuffer();
    traceFetch({ kind: "full", url, bytes: this.buffer.byteLength, status: resp.status });
    if (cacheKey) await storeCachedFile(cacheKey, this.buffer);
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
    // (latent today because each view constructs its own decoder).
    this._batchesPulled = 0;
    this._audioOnlyDecodes = 0;
    this._totalDecodedBlocks = 0;

    // New trace session per load: the summary printed at free() reflects
    // this video only, and the running totals restart from zero.
    traceReset(url);
    traceGopReset(url);

    // Open with the session's fetch policy: the initial read covers
    // header + index + first GOP blocks sized to the floor, extended to the
    // policy's first-batch span (max(floor, GOP depth)) so blk#0 never
    // waits on a multi-GOP transfer after playback starts.
    this.remote = await ZmbcRemoteFile.open(url, this.fetchPolicy);
    this._gopBufferMaxBytes = gopBufferBudget(
      this.remote.indexEntries,
      this.remote.frameRegionEnd,
      this.remote.fileSize,
      this.fetchPolicy,
    );

    // Validate the remote payload is actually a .zmbc file before we do anything
    // else. This turns generic "No seek index found" / chunked decode errors into
    // a readable message when the URL points at HTML, a wrong object, or a corrupt
    // file whose first bytes are not a ZMBC header.
    const hdrBytes = this.remote.headerBytes;
    if (hdrBytes) {
      const hdr = ZmbcRemoteFile.tryParseHeader(hdrBytes);
      if (!hdr) {
        throw new Error(
          `Not a valid .zmbc file: the response does not start with a ZMBC header. ` +
          `Got ${hdrBytes.length} header bytes starting with ` +
          `${Array.from(hdrBytes.slice(0, 8)).map((b) => b.toString(16).padStart(2, "0")).join(" ")} ` +
          `(expected "5a 4d 42 43" = "ZMBC"). ` +
          `If this is a direct .zmbc URL, confirm the object key and that the server returned the video, ` +
          `not an HTML page or redirect.`
        );
      }
      this._header = hdr;
    }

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

    if (this._worker) {
      // Worker mode: create streaming decoder inside the worker.
      const reply: any = await this._callWorker("loadStreaming", {
        headerBytes: this.remote.headerBytes!,
        indexEntries: this.remote.indexEntries,
      });
      this._audioBackend = reply?.audioBackend === "webcodecs" ? "webcodecs" : "unavailable";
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

    return this._header!;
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

    // Try stateful decoder first.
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
   * memory. It is valid **only until the next call** to `decodeFrame` or
   * `decodeFrameAt`. If you need to retain the pixel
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
      // Track missed frames
      if (this._currentFrame >= 0 && index > this._currentFrame + 1) {
        this._missedFrames += index - this._currentFrame - 1;
      }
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

  /** Open `blockIndex` in the worker and take its audio. Closes whatever
   *  GOP stream is currently open first — the worker holds at most one.
   *
   *  The single chokepoint for `_totalDecodedBlocks`: since the bounded
   *  window, opening a GOP stream (not a whole-GOP `decode_frame_block` call)
   *  is what "decoding a block" means on the streaming path, and this runs
   *  exactly once per GOP boundary crossed — never per frame. */
  private async _openStream(blockIndex: number, blockBytes: Uint8Array): Promise<void> {
    await this._closeStream();
    this._streamGeneration++;
    this._totalDecodedBlocks++;
    // Did the audio-only prefetch already deliver THIS block's
    // PCM to the player's timeline? If so the worker can skip its duplicate
    // inline decode: `openGopStream` otherwise waits for a whole-GOP Opus
    // decode before answering `gopStreamOpened`, which gates the first video
    // batch of the new GOP — the 27-120 ms boundary stall that survives even
    // when the prefetch landed. Must be read before the reset below.
    const audioPrefetched = this._audioOnlyCompletedBlock === blockIndex;
    // A new open block (including a within-GOP backward reopen) is a fresh
    // audio-only pre-decode target, even if this block index was already
    // completed once before the reopen.
    this._audioOnlyCompletedBlock = -1;
    const startFrame = this._prefixFrameCount(blockIndex);
    const owned = new Uint8Array(blockBytes);
    const resp = await this._callWorker(
      "openGopStream",
      { blockBytes: owned.buffer, gopStartFrame: startFrame, skipAudio: audioPrefetched },
      [owned.buffer],
    );
    this._openGopFrameCount = resp.frameCount;
    this._openGopStartFrame = startFrame;
    this._currentBlockIndex = blockIndex;
    this._currentGopWidth = resp.gopWidth;
    this._currentGopHeight = resp.gopHeight;
    this._window = [];
    this._windowStartFrame = startFrame;
    // Publish the opened block's audio through `_lastAudio` as well as the
    // ready callback: `_notifyAudioReady` forwards ONLY direct PCM (Opus) to
    // the timeline and silently drops compressed legacy FLAC — if the open
    // response is the only place `_lastAudio` gets assigned, `decoder.lastAudio`
    // stays null for FLAC files and the players' compressed-audio branch
    // (`audio.play()` → `decodeAudioData`) never fires. Opus is unaffected
    // (its PCM reaches the timeline via the callback below); FLAC is restored
    // to the pre-streaming behaviour of playing through the browser decoder.
    this._lastAudio = resp.lastAudio
      ? {
          bytes: resp.lastAudio,
          isPcm: resp.lastAudioPcm,
          sampleRate: resp.lastAudioSampleRate,
          channels: resp.lastAudioChannels,
          startFrame: resp.lastAudioStartFrame,
        }
      : null;
    this._notifyAudioReady(this._lastAudio);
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
   *  being applied to whatever `_window` is current by then. Resolves `true`
   *  when the batch was dropped that way (superseded by a seek), `false`
   *  otherwise — including a failure, which closes the stream itself. */
  private async _pullBatch(): Promise<boolean> {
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
      // A truncated or corrupt GOP body. Keep what decoded (frames already
      // in `_window` stay valid) but treat the stream as dead rather than
      // leaving it open: the wasm side has already poisoned its `GopStream`
      // for the same reason (a batch can fail after partially mutating the
      // shared decoder, so its saved cursor may no longer match that
      // decoder's actual reference frame) — resuming here against a
      // wasm-side stream that refuses to resume would just keep failing
      // deterministically on the stale cursor. Closing on both sides is the
      // real fix, not a cosmetic one: it also makes `_openGopFrameCount`'s
      // 0 sentinel ("no stream open") correct instead of an accident of
      // `_window.length` happening to be 0 when the failure lands before
      // any frame does.
      //
      // Playback does NOT auto-advance to the next GOP after this — the
      // forward-pull loop in `decodeFrameStreaming` will make no further
      // progress and throw `frame N out of range` for any later in-GOP
      // frame request, and a seek is required to resume. Guarded by the
      // same generation fence as the success path below: a stream that was
      // closed or reopened while this request was in flight must not have
      // ITS state clobbered by a failure that belongs to a GOP nobody is
      // looking at anymore.
      if (generation !== this._streamGeneration) return true;
      traceGop({
        kind: "stream-error",
        block: this._currentBlockIndex,
        detail: `frame batch failed — ${String(err)}`,
      });
      await this._closeStream();
      return false;
    }
    if (generation !== this._streamGeneration) return true;
    this._batchesPulled++;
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
    return false;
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
    this._startPull();
  }

  /** Start a batch pull and publish it as `_batchInFlight`. Clears the slot
   *  only if it still holds THIS pull: a pull orphaned by a seek settles after
   *  its successor was published and must not null the successor. */
  private _startPull(): Promise<boolean> {
    const pull: Promise<boolean> = this._pullBatch().finally(() => {
      if (this._batchInFlight === pull) this._batchInFlight = null;
    });
    return (this._batchInFlight = pull);
  }

  /**
   * Decode a frame in streaming mode.
   *
   * The seek index is per-GOP, not per-frame. The target frame's GOP is
   * opened as a resumable stream in the worker (`openGopStream`) and its
   * frames are pulled in `BATCH_FRAMES`-sized batches (`nextFrameBatch`)
   * into a `WINDOW_FRAMES`-deep bounded window — residency no longer scales
   * with GOP length (was: decode the whole GOP into `_frameQueue`).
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
      // A seek replaced the stream under this request: its batch was dropped
      // (`_pullBatch`'s generation fence), which is not "out of range" — redo
      // the request against whatever stream is open now.
      if (await (this._batchInFlight ?? this._startPull())) return this.decodeFrameStreaming(index);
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

  /** Fill the prefetch pipeline so at least `MIN_UNDECODED_GOPS` GOPs are
   *  always cached (or in flight) ahead of the current block. Each fill
   *  issues ONE Range request covering a GOP-aligned batch (`_planBlockBatch`
   *  sizes it: ≥2 GOPs, grown to the 1 MiB floor, capped by
   *  `MAX_BATCH_FETCH_BYTES`), so steady-state playback costs a fraction of
   *  the requests of per-block fetching. Also kicks off background decode
   *  for the immediately next block. */
  /** Public-facing prefetch kick: call periodically during playback to
   *  keep the network + decode pipeline populated ahead of the current
   *  GOP block. This mitigates hiccups at GOP boundaries by ensuring
   *  the background decode for upcoming blocks starts as early as
   *  possible, rather than only when the current block's frame queue
   *  is exhausted. Safe to call from the player loop. */
  refreshPrefetch(): void {
    this._ensurePrefetchPipeline();
  }

  /** The effective streaming fetch policy for this decoder (defaults or the
   *  constructor's `fetchPolicy`). Surfaced in the details overlay so the
   *  active GOP depth / floor / cap are visible. */
  get fetchPolicy(): Required<DecoderFetchPolicy> {
    return {
      minUndecodedGops: this._minUndecodedGops,
      minBatchFetchSize: this._minBatchFetchSize,
      maxBatchFetchBytes: this._maxBatchFetchBytes,
    };
  }

  /** Live-update the streaming fetch policy (details-overlay editor).
   *  Normalizes the input, then applies it to the very next batch plan:
   *  the instance knobs are replaced and the prefetch pipeline is refired
   *  immediately, so a stricter depth/floor/cap takes effect without a
   *  reload (the initial read from `open()` keeps its size — only future
   *  batch spans are re-planned). */
  setFetchPolicy(policy: DecoderFetchPolicy): void {
    const p = normalizeFetchPolicy(policy);
    this._minUndecodedGops = p.minUndecodedGops;
    this._minBatchFetchSize = p.minBatchFetchSize;
    this._maxBatchFetchBytes = p.maxBatchFetchBytes;
    if (this.remote) {
      this._gopBufferMaxBytes = gopBufferBudget(
        this.remote.indexEntries,
        this.remote.frameRegionEnd,
        this.remote.fileSize,
        p,
      );
    }
    this.refreshPrefetch();
  }

  private _ensurePrefetchPipeline(): void {
    const remote = this.remote;
    if (!remote) return;

    // Drop entries playback has already passed. Entries are NOT removed on
    // consumption — they still represent coverage while the batch is in
    // flight or freshly resolved.
    this._prefetchQueue = this._prefetchQueue.filter(
      p => (p.endIndex ?? p.index) > this._currentBlockIndex,
    );

    // How many consecutive blocks strictly ahead are already resident in
    // the byte cache. Only the GOP-depth threshold matters, so the walk
    // stops there (it runs once per rendered frame via refreshPrefetch).
    const depth = this._minUndecodedGops;
    let ahead = 0;
    while (
      ahead < depth &&
      this._gopBuffer.has(this._currentBlockIndex + 1 + ahead)
    ) ahead++;

    // How far ahead the in-flight batches already reach.
    let inFlight = 0;
    for (const p of this._prefetchQueue) {
      inFlight = Math.max(inFlight, (p.endIndex ?? p.index) - this._currentBlockIndex);
    }

    // Always keep at least the configured GOP depth undecoded ahead: fire
    // ONE GOP-batched request when coverage drops below the guarantee.
    if (ahead < depth && inFlight < depth) {
      const startIdx = this._currentBlockIndex + 1 + Math.max(ahead, inFlight);
      if (startIdx < remote.indexEntries.length) {
        // One GOP-batched request covering [startIdx..endIndex]. All blocks
        // in the batch land in `_gopBuffer` when it resolves.
        const endIndex = this._planBlockBatch(startIdx);
        const batch = this._fetchBlockBatch(startIdx);
        // Mark the promise as handled so a batch pruned on seek without
        // ever being awaited cannot surface as an unhandled rejection.
        // Prune the entry on BOTH outcomes: once a batch resolves, its
        // blocks live in `_gopBuffer` (until LRU eviction) and the entry is
        // only needed for in-flight coverage — keeping it would let a stale
        // endIndex mask eviction-driven coverage loss and suppress the next
        // refill; on failure it must go so the next fill retries. Awaiters
        // still observe the outcome.
        const pruneBatch = () => {
          this._prefetchQueue = this._prefetchQueue.filter(p => p.bytes !== batch);
        };
        batch.then(pruneBatch, pruneBatch);
        this._prefetchQueue.push({ index: startIdx, endIndex, bytes: batch });
      }
    }

    // Audio for the next GOP, decoded ahead of the boundary — runs on every
    // fill (its own lease + completed-block fences make it once-per-block).
    // It must run AFTER the batch is queued so `_getBlockBytes` joins the
    // in-flight request instead of issuing a duplicate one. Was reached via
    // the pixel-ceiling branch, which the sliding window retired.
    this._maybeStartAudioOnlyPreDecode(this._currentBlockIndex + 1);
    this._maybePrepareNextGop(this._currentBlockIndex + 1);
  }

  /** Have the worker zstd-decompress the next GOP while the picture is still
   *  playing from this one, so the boundary's `openGopStream` skips the
   *  whole-GOP decompress — at 50 Mbps that is ~250 ms, i.e. the hitch.
   *
   *  Fired once per block, only right after a refill (window freshly topped
   *  up, the most cover the worker can be busy for) and never while a batch
   *  is in flight. Best-effort: a failure or a seek just means the open
   *  decompresses for itself. Worker mode only — in-process, the call would
   *  block playback instead of overlapping it. */
  private _maybePrepareNextGop(next: number): void {
    if (!this._worker || !this.remote || this._openGopFrameCount === 0) return;
    if (next >= this.remote.indexEntries.length || this._preparedBlock === next) return;
    if (this._batchInFlight) return;
    const ahead = this._windowStartFrame + this._window.length - this._currentFrame;
    if (ahead <= Decoder.WINDOW_FRAMES / 2) return;
    const bytes = this._gopBuffer.get(next);
    if (!bytes) return;
    this._preparedBlock = next;
    const owned = new Uint8Array(bytes);
    this._callWorker(
      "prepareGopStream",
      { blockBytes: owned.buffer, gopStartFrame: this._prefixFrameCount(next) },
      [owned.buffer],
    ).catch(() => {});
  }

  /** Pre-decode just the next GOP's audio, ahead of the boundary.
   *  Called from `_ensurePrefetchPipeline` — this used to be reached only
   *  through the pixel-ceiling branch of the now-deleted whole-GOP
   *  decode-ahead, which gated it on skipping the full pre-decode.
   *  `_ensurePrefetchPipeline` now runs once per rendered frame
   *  (`refreshPrefetch` is called from `showFrame`), so two guards below
   *  keep this a true once-per-block operation: `_audioOnlyLease` dedups
   *  while a decode is in flight, and `_audioOnlyCompletedBlock` dedups
   *  after it has finished — without the latter, the instant a decode
   *  completes and clears its lease, the very next rendered frame would
   *  relaunch it for the same block, for the rest of the GOP.
   *
   *  Only available in worker mode — the in-process path shares one decoder
   *  instance with playback, and although `decode_gop_audio_only` does not
   *  mutate streaming state, running it inline would block the main thread for
   *  the very latency this is meant to remove. */
  private _maybeStartAudioOnlyPreDecode(nextIdx: number): void {
    if (!this._worker || !this.remote) return;
    if (this._audioOnlyLease?.blockIndex === nextIdx) return; // already in flight
    if (this._audioOnlyCompletedBlock === nextIdx) return; // already finished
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
        if (!this._leaseValid(lease)) {
          traceGop({ kind: "audio-prefetch-miss", block: nextIdx, detail: "(superseded)" });
          return;
        }
        if (!res.pcm || res.pcm.length === 0) {
          traceGop({ kind: "audio-prefetch-miss", block: nextIdx, detail: "(no pcm)" });
          return;
        }
        this._audioOnlyDecodes++;
        // Only a delivered prefetch counts as done. Marking the block complete
        // on any exit — as this used to, from a `finally` — meant one miss
        // disabled the prefetch for that block permanently, and the boundary
        // paid the synchronous audio decode instead.
        this._audioOnlyCompletedBlock = nextIdx;
        this._notifyAudioReady({
          bytes: res.pcm,
          isPcm: true,
          sampleRate: res.sampleRate,
          channels: res.channels,
          startFrame,
        });
      } catch (err) {
        // Audio prefetch is an optimisation: on failure the boundary just falls
        // back to decoding audio with the block, as it did before. Deliberately
        // NOT marked complete — the next rendered frame retries.
        traceGop({ kind: "audio-prefetch-miss", block: nextIdx, detail: `(${String(err)})` });
      } finally {
        if (this._audioOnlyLease === lease) this._audioOnlyLease = null;
      }
    })();
  }

  /** Fetch raw bytes for a GOP block, checking caches first then
   *  batch-fetching a GOP-aligned range in one Range request.
   *
   *  Priority order:
   *  1. Prefetch pipeline — either an entry whose batch STARTS at this
   *     block (its promise resolves to this block's bytes) or one whose
   *     batch CONTAINS it (await the batch, then read from `_gopBuffer`).
   *  2. GOP buffer (already-downloaded bytes from a prior batch-fetch).
   *  3. Batch fetch: fetches a range covering at least `MIN_UNDECODED_GOPS`
   *     GOPs (extended to the 1 MiB floor when the GOPs are small),
   *     caches the extras for free. */
  private async _getBlockBytes(blockIndex: number): Promise<Uint8Array> {
    // 1. Check the prefetch pipeline first. The entry's promise is the
    //    whole batch; its first block's bytes are this block's when
    //    `p.index === blockIndex`. Bytes are recorded and retained by
    //    `_fetchBlockBatch` itself, so nothing is accounted here.
    const prefetched = this._prefetchQueue.find(p => p.index === blockIndex);
    if (prefetched) {
      try {
        return await prefetched.bytes;
      } catch {
        // Pre-fetch failed — fall through to cached or batch-fetch.
      }
    }

    // 1b. The block may sit INSIDE an in-flight batch (the pipeline only
    //     starts batches at the first block not already covered). Await the
    //     batch, then read the block from the byte cache it populated.
    const covering = this._prefetchQueue.find(
      p => blockIndex > p.index && blockIndex <= (p.endIndex ?? p.index),
    );
    if (covering) {
      try {
        await covering.bytes;
        const cached = this._gopBuffer.get(blockIndex);
        if (cached) {
          this._touchBlock(blockIndex);
          return cached;
        }
      } catch {
        // Batch failed — fall through to a fresh batch fetch (retry).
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

    // 3. Not cached anywhere — batch-fetch a GOP-aligned range.
    return this._fetchBlockBatch(blockIndex);
  }

  /** Plan the batch of consecutive GOP blocks starting at `startIndex`:
   *  always at least the configured GOP depth; if those total less than
   *  the request floor, keep adding GOPs until the request reaches it;
   *  hard-capped by `_maxBatchFetchBytes` so a run of very large GOPs
   *  cannot balloon one request. Returns the inclusive end index
   *  (≥ `startIndex`). */
  private _planBlockBatch(startIndex: number): number {
    const remote = this.remote!;
    return planGopBatchEnd(
      remote.indexEntries,
      remote.frameRegionEnd,
      remote.fileSize,
      this.fetchPolicy,
      startIndex,
    );
  }

  /** Fetch a range of consecutive GOP blocks covering at least
   *  `MIN_UNDECODED_GOPS` GOPs (grown to the 1 MiB `MIN_BATCH_FETCH_SIZE`
   *  floor, capped by `MAX_BATCH_FETCH_BYTES` — see `_planBlockBatch`) as
   *  ONE exact GOP-aligned Range request. Returns the requested block's
   *  bytes directly and caches every block in the batch in `_gopBuffer`
   *  so subsequent `_getBlockBytes` calls hit the cache instead of
   *  issuing separate requests. */
  private async _fetchBlockBatch(startIndex: number): Promise<Uint8Array> {
    const remote = this.remote!;
    const entries = remote.indexEntries;

    const endIndex = this._planBlockBatch(startIndex);

    // Fetch the exact GOP-aligned span in one Range request.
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

  /** True when `targetIdx` is the GOP block immediately after the one
   *  currently playing. Used by `_leaseValid` to fence the audio-only
   *  pre-decode: the lease is only honoured while playback has not advanced
   *  past the block it was taken for, and a seek has not repointed the
   *  pipeline — otherwise a stale result could publish audio for a GOP that
   *  is no longer next. */
  private _isImmediateNextBlock(targetIdx: number): boolean {
    // The block that just *became* current still counts. The prefetch for N+1
    // is launched while N plays and typically completes around the boundary
    // into N+1 — at which point `_currentBlockIndex` is already N+1 and a
    // strict `+ 1` test would discard the result at the exact moment its
    // audio is due, forcing the boundary to decode that audio synchronously
    // inside `openGopStream` (27-120 ms of dead air). Anything older than
    // current is genuinely stale and still rejected.
    return (
      targetIdx === this._currentBlockIndex + 1 || targetIdx === this._currentBlockIndex
    );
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
   *  one right before the audio is published, in
   *  `_maybeStartAudioOnlyPreDecode`. */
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
   *  (the at-start ZIDX 5-byte entries always carry per-GOP counts):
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

    while (total > this._gopBufferMaxBytes && this._gopBufferOrder.length > 1) {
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
    this._audioOnlyCompletedBlock = -1;
    this._preparedBlock = -1;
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
    this._frameBuf = null;
    this._cachedFrameAudio = null;

    this._currentGopWidth = 0;
    this._currentGopHeight = 0;
    // Clear the multi-depth prefetch queue (stale after seek).
    this._prefetchQueue = [];
    // NOTE: `_gopBuffer` is deliberately NOT cleared. It holds raw compressed
    // GOP bytes, which are position-independent and remain valid across a
    // seek — retaining them is what makes seeking back into recently-played
    // blocks free. Only decode-derived state (frame queues, the stateful WASM
    // decoder below) is genuinely stale after a seek.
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
   *  multi-res files (per-GOP dimensions).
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
   *  with [`lastGopWidth`] (per-GOP dimensions).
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
   *  (streaming mode). Capped at `WINDOW_FRAMES` (16) by the sliding window
   *  — it no longer tracks the current GOP's frame count for GOPs
   *  longer than the window. Drops to 0 across GOP boundaries until the new
   *  block is fetched and decoded. */
  get frameQueueLength(): number {
    return this._window.length;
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

  /** Absolute frame number of the first frame of the GOP block currently
   *  open in the worker. Returns 0 in full-file mode or before any block is
   *  loaded. Deliberately `_openGopStartFrame`, not `_windowStartFrame`: the
   *  latter is the sliding window's leading edge, which advances *within*
   *  the open GOP as frames are decoded and evicted — using it here would
   *  make the reported GOP start drift forward during playback instead of
   *  naming the GOP's actual first frame. */
  get currentGopStartFrame(): number {
    return Math.max(0, this._openGopStartFrame);
  }

  /** Number of frames in the GOP block currently open in the worker.
   *  Returns 0 in full-file mode or before any block is loaded. Deliberately
   *  `_openGopFrameCount`, not `_window.length`: the latter is capped at
   *  `WINDOW_FRAMES` (16) by the sliding window, so for any GOP
   *  longer than the window it would report the window size, not the GOP's
   *  real frame count. */
  get currentGopFrameCount(): number {
    return this._openGopFrameCount;
  }

  /** Absolute frame number of the first frame of the GOP block containing
   *  `frameIndex` (clamped to the last block). Exact with per-GOP frame
   *  counts; a uniform estimate for legacy indexes. Public so the watch
   *  page can step by GOP (← / → keys). */
  gopStartFrameOf(frameIndex: number): number {
    return this._prefixFrameCount(this._blockIndexForFrame(frameIndex));
  }

  /** Number of GOP blocks cached in the raw-byte GOP buffer (excluding
   *  the currently-active block). These are blocks that have been
   *  fetched via batch Range requests and cache-hit on next access. */
  get gopCacheSize(): number {
    return this._gopBuffer.size;
  }

  /** Bytes of decoded RGBA currently resident. Was two whole GOPs (up to
   *  ~934 MiB: the active queue plus a full decode-ahead copy); now the
   *  bounded sliding window — `WINDOW_FRAMES` frames at the current
   *  GOP's frame size, independent of GOP length. At 800×600 that is
   *  16 × 1.83 MiB ≈ 29 MiB.
   *
   *  Distinct from `gopCacheBytes`, which counts compressed bytes and is
   *  bounded at 24 MB. */
  get decodedQueueBytes(): number {
    return this._window.reduce((n, f) => n + f.byteLength, 0);
  }

  /** Audio-only pre-decodes that completed and published PCM. Non-zero means
   *  audio for the next GOP arrived ahead of its boundary.
   *  (Historically gated on a pixel decode-ahead ceiling; that ceiling
   *  was later deleted, so this now runs once per GOP boundary, deduped by
   *  `_audioOnlyLease`/`_audioOnlyCompletedBlock` against the once-per-
   *  rendered-frame calls `_ensurePrefetchPipeline` makes.) */
  get audioOnlyPreDecodes(): number {
    return this._audioOnlyDecodes;
  }

  /** Frame batches pulled from the worker since load. @see _batchesPulled */
  get batchesPulled(): number {
    return this._batchesPulled;
  }

  /** Total GOP blocks decoded (sync + background) since load.
   *  @see _totalDecodedBlocks */
  get totalDecodedBlocks(): number {
    return this._totalDecodedBlocks;
  }

  /** Number of frames that were skipped/dropped (not decoded/presented). */
  get missedFrames(): number {
    return this._missedFrames;
  }

  /** Total bytes of compressed GOP data currently in the GOP buffer. */
  get gopCacheBytes(): number {
    let total = 0;
    for (const [, buf] of this._gopBuffer) {
      total += buf.length;
    }
    return total;
  }

  /** Number of GOP batch requests tracked by the prefetch pipeline (each
   *  covering ≥ MIN_UNDECODED_GOPS = 2 GOPs).
   *
   *  NOTE: an entry here is *not* necessarily still in flight — a completed
   *  batch stays queued until playback passes it, and on completion its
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
  get audioBackend(): "webcodecs" | "unavailable" {
    return this._audioBackend;
  }

  /** Current WASM linear memory size in pages (64 KiB each). */
  get wasmMemoryPages(): number | undefined {
    if (!this.wasm) return undefined;
    const mem = (this.wasm as any).memory;
    if (!mem) return undefined;
    return mem.buffer ? mem.buffer.byteLength / 65536 : undefined;
  }

  /** Maximum WASM linear memory pages (if capped), or undefined if uncapped. */
  get wasmMemoryMaxPages(): number | undefined {
    if (!this.wasm) return undefined;
    const mem = (this.wasm as any).memory;
    if (!mem) return undefined;
    // WebAssembly.Memory doesn't expose max pages directly in TS types
    // but we can try to read it from the memory object
    const max = (mem as WebAssembly.Memory & { max?: number }).max;
    return max !== undefined ? max : undefined;
  }

  /** GOP video uncompressed bytes (for the decompressed-size bound reference: 1 + 768 + w×h×4). */
  get gopVideoUncompressed(): number | undefined {
    if (!this._header) return undefined;
    const w = this._header.width;
    const h = this._header.height;
    const bpp = 4; // RGBA
    return 1 + 768 + w * h * bpp;
  }

  get bandwidthEstimate(): number {
    return this._bandwidthBps;
  }

  /** Download speed measured on the first chunk, bytes per second (0 when the
   *  load was not a streaming one or nothing was measured). */
  get initialDownloadBps(): number {
    const rf = this.remote;
    if (!rf || rf.initialChunkMs <= 0) return 0;
    return (rf.initialChunkBytes * 1000) / rf.initialChunkMs;
  }

  /** Average bytes per second this file needs while it plays. 0 = unknown. */
  get streamRequiredBps(): number {
    const h = this._header;
    const size = this.remote?.fileSize ?? 0;
    if (!h || h.framerate_num <= 0 || size <= 0) return 0;
    const durationSecs = (this.frameCount * h.framerate_den) / h.framerate_num;
    return durationSecs > 0 ? size / durationSecs : 0;
  }

  /**
   * True when the first chunk arrived too slowly to stream this file: the
   * measured rate cannot cover the file's average bitrate plus headroom, so a
   * range-request playback would stall at the first GOP it cannot fetch in
   * time. `loadFull()` is the caller's answer.
   */
  needsLocalDownload(): boolean {
    const h = this._header;
    if (!this._streaming || !this.remote || !h || h.framerate_num <= 0) return false;
    const durationSecs = (this.frameCount * h.framerate_den) / h.framerate_num;
    return !canStreamFromSample(
      this.remote.initialChunkBytes,
      this.remote.initialChunkMs,
      this.remote.fileSize,
      durationSecs,
    );
  }

  /** Whether the last `loadFull()` played a stored copy instead of fetching. */
  private _loadedFromCache = false;

  /**
   * Give up range streaming and load the whole file into memory.
   *
   * The player calls this when `needsLocalDownload()` says the link cannot
   * keep up: one sequential download replaces a fetch pattern the connection
   * would lose a race against, and once it lands playback has no network
   * dependency. Streaming state is dropped first — the remote handle, the GOP
   * byte cache prepared from it — so nothing stale is served against the new
   * buffer, and the worker's old decoder is replaced by `loadFromArrayBuffer`.
   *
   * The download is kept in IndexedDB (see `stream-cache.ts`), so a reload of
   * the same slow link plays the copy instead of paying for it again.
   */
  async loadFull(url: string): Promise<HeaderInfo> {
    const expectedSize = this.remote?.fileSize ?? 0;
    this._streaming = false;
    this.remote = null;
    this.resetStreamingState();
    this._gopBuffer.clear();
    this._gopBufferOrder = [];
    const cached = await readCachedFile(url, expectedSize);
    if (cached) {
      this._loadedFromCache = true;
      return this.loadFromArrayBuffer(cached);
    }
    this._loadedFromCache = false;
    return this.load(url, url);
  }

  /** True when the last `loadFull()` played a stored copy, not a download. */
  get loadedFromCache(): boolean {
    return this._loadedFromCache;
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
   * Returns `{ pixels, width, height, audio, audioStartFrame }`
   * so the player can size the WebGL texture per frame for multi-res
   * playback. `audio` is `null` when the current GOP carries no FLAC
   * payload; `audioStartFrame` is the absolute (0-indexed) frame number
   * of the GOP's first frame, used by the player for A/V offset derivation.
   *
   * Decode failure surfaces as a rejected Promise (matches `decodeFrame`).
   */
  async decodeFrameAt(index: number): Promise<DecodedFrameAt> {
    // Return cached Uint8Array on repeated frame requests without
    // re-entering WASM or allocating a new JS buffer. The Rust-side
    // `cached_rgba` + `Uint8Array::view` already avoids re-decoding and
    // copying, but this JS cache skips the WASM call entirely.
    //
    // Dimensions come from `_cachedFrameWidth`/`_cachedFrameHeight`
    // (stored alongside the pixel buffer when it was produced) rather than
    // `stateful.last_gop_*` or `_header.width` — the header only knows the
    // file's max dimensions for multi-res files (per-GOP dimensions), whereas
    // the cached dims capture the exact GOP dimensions from the original
    // decode.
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

    // Update the JS-side cache. Copy into the decoder-owned buffer so
    // the cache holds data independent of future WASM memory operations —
    // and, in streaming mode, independent of `_window` eviction/reuse too
    // (the bounded window). The buffer is reused across frames (see
    // `_frameBuf`); this same copy is what gets returned below.
    if (!this._frameBuf || this._frameBuf.length !== pixels.length) {
      this._frameBuf = new Uint8Array(pixels.length);
    }
    this._frameBuf.set(pixels);
    const ownedPixels = this._frameBuf;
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
      // (set by `_openStream`), then fall back to decoder state. This
      // captures the correct per-GOP dimensions for multi-res files instead
      // of falling through to `_header.width`.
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
    // reuse (the bounded window) — including by this very call's own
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

