/// <reference path="./zmbc-decoder-wasm-shim.d.ts" />

import { bppFromPixelFormat } from "./format-helpers";

/**
 * Wasm decoder wrapper — loads .zmbc and decodes frames via stateful API.
 *
 * The web player MUST use **streaming mode** (`loadStreaming()`) for all
 * HTTP-backed loads: fetches the 36-byte header and footer index first,
 * then fetches individual GOP frame blocks on demand via HTTP `Range` /
 * `Content-Range` headers.
 *
 * Two fetch paths exist, and they batch differently:
 *   - the **prefetch pipeline** (`_ensurePrefetchPipeline`, the steady-state
 *     path) issues one Range request per GOP block, no batching. At the
 *     default GOP sizes a single block is already ~0.5-1 MB, so it clears
 *     `MIN_BATCH_FETCH_SIZE` on its own;
 *   - the **cold-start / seek-miss path** (`_fetchBlockBatch`) coalesces
 *     consecutive blocks until it has at least `MIN_BATCH_FETCH_SIZE`, which
 *     is what keeps small-GOP files (e.g. the `--kfN` 64-frame variants,
 *     ~140 KB/block) from issuing a request per block.
 *
 * Fetched blocks are retained in a byte-bounded LRU (`_gopBuffer`) so seeking
 * back into a recently-played block costs no HTTP request.
 *
 * A full-file `load()` is retained only for `loadFromArrayBuffer()` — used
 * when the file is already in memory (e.g. FileReader for drag-and-drop).
 * URL-based loading MUST use `loadStreaming()`.
 */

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
  /** Number of video frames in this GOP (current 8-byte index entries
   *  only). Absent or 0 for legacy 4-byte entries, where readers fall
   *  back to a uniform GOP size derived from `frame_count / gop_count`.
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
/** Old 16-byte trailer (flat format). Kept for fallback only. */
const TRAILER_SIZE = 16;
const FOOTER_FLAG_OFFSET = 0x1F;
const FOOTER_FLAG_MASK = 0x01;
/** Header flag bit 1 — index entries carry per-GOP frame counts
 *  (8-byte entries: `u32 size | u16 frame_count | u16 reserved`).
 *  Mirrors `zmbc_core::FLAG_INDEX_FRAME_COUNTS` in `crates/zmbc-core/src/header.rs`. */
const FLAG_INDEX_FRAME_COUNTS_MASK = 0x02;

/** Per-GOP footer index entry size (current 8-byte format: u32 size |
 *  u16 frame_count | u16 reserved). The index is per-GOP (one entry per
 *  GOP block), NOT per-frame. */
const INDEX_ENTRY_SIZE = 8;
/** Legacy 4-byte entry (u32 size only), used when the header's
 *  `FLAG_INDEX_FRAME_COUNTS` bit is clear. */
const LEGACY_INDEX_ENTRY_SIZE = 4;

/** Minimum byte range to fetch in a single Range request (256 KB).
 *  Smaller GOP blocks are batched together to amortize HTTP request
 *  overhead and improve connection utilization.
 *  The web player MUST fetch chunks of at least this size to ensure
 *  efficient streaming. */
const MIN_BATCH_FETCH_SIZE = 256 * 1024;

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
async function fetchRange(url: string, start: number, end?: number): Promise<Uint8Array> {
  const headers: Record<string, string> = {};
  if (end !== undefined) {
    headers["Range"] = `bytes=${start}-${end}`;
  } else {
    headers["Range"] = `bytes=${start}-`;
  }
  const resp = await fetch(url, { headers });
  if (!resp.ok && resp.status !== 206) {
    throw new Error(`Range request failed: HTTP ${resp.status}`);
  }
  const buf = new Uint8Array(await resp.arrayBuffer());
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
 * Range requests. Fetches the header and footer index eagerly, then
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
  /** Footer index entries (empty if no footer present). */
  indexEntries: FooterIndexEntry[] = [];
  /** Whether the server supports Range requests. */
  supportsRange: boolean = true;
  /** True when the file uses fourcc-chunked format. */
  private _isChunked: boolean = false;
  /** Byte offset where the ZIDX chunk (or flat index) starts.
   *  Used by fetchFrameBlock/fetchFrameRange as the end bound for the
   *  last GOP instead of the hardcoded TRAILER_SIZE. */
  private _frameRegionEnd: number = 0;
  /** True when the footer index entries carry per-GOP frame counts
   *  (header `FLAG_INDEX_FRAME_COUNTS` bit set). Selects the 8-byte vs
   *  legacy 4-byte entry stride during ZIDX / flat-trailer parsing. */
  private _indexHasFrameCounts: boolean = false;

  private constructor(url: string) {
    this.url = url;
  }

  /** Create and initialise: fetch header + footer index. */
  static async open(url: string): Promise<ZmbcRemoteFile> {
    const rf = new ZmbcRemoteFile(url);

    // Fetch FIRST_GOP_OFFSET bytes to cover both chunked (44)
    // and flat (36) header formats.
    try {
      rf.headerBytes = await fetchRange(url, 0, FIRST_GOP_OFFSET - 1);
      rf.supportsRange = true;
    } catch {
      // Server does not support Range requests — streaming is not possible.
      // The caller (Decoder.loadStreaming) checks supportsRange and throws.
      rf.supportsRange = false;
      return rf;
    }

    // Determine file size.
    rf.fileSize = await rf.probeFileSize();

    // Detect chunked format from header bytes.
    rf._isChunked = ZmbcRemoteFile.isChunked(rf.headerBytes);

    // NOTE: header parsing is NOT done here. The caller (Decoder.loadStreaming)
    // calls the WASM `validate_header_bytes()` after initWasm(). This eliminates
    // the duplicated ~100-line parseHeader() reimplementation from decoder.ts.
    // The TS parseHeader() is kept as a public method for test backward compat.

    // Try to fetch the footer index.
    await rf.fetchFooterIndex();
    return rf;
  }

  /** Probe total file size from Content-Range response. */
  private async probeFileSize(): Promise<number> {
    try {
      const resp = await fetch(this.url, {
        headers: { Range: "bytes=0-0" },
      });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const cr = resp.headers.get("Content-Range");
      if (cr) {
        const m = cr.match(/bytes \d+-\d+\/(\d+)/);
        if (m) return parseInt(m[1], 10);
      }
      // Fallback: full file fetch to get Content-Length.
      const resp2 = await fetch(this.url, { method: "HEAD" });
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
      display_aspect_ratio,
    };
  }

  /** Detect and parse the footer index (ZIDX chunk or flat Trailer).
   *
   *  First checks the header flags byte for `FLAG_FOOTER_INDEX_PRESENT`.
   *  If set, parses the footer index eagerly. If not set, still attempts
   *  a fallback tail scan for a ZIDX fourcc. */
  private async fetchFooterIndex(): Promise<void> {
    const minFileSize = this._isChunked
      ? FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE + 4  // ZMBC chunk + ZIDX chunk header + sentinel
      : HEADER_SIZE + TRAILER_SIZE;
    if (this.fileSize < minFileSize) return;

    // Check the header flags byte for footer index presence.
    // For the fourcc-chunked format the 32-byte ZMBC chunk content is the
    // flat header MINUS the 4-byte magic (the chunk name serves as the
    // magic), so the flags byte sits 4 bytes earlier than in a flat header
    // (content offset 0x1B, not 0x1F). Reading at the wrong offset landed in
    // the reserved region and silently reported no footer index.
    const flagsOff = this._isChunked
      ? CHUNK_HEADER_SIZE + FOOTER_FLAG_OFFSET - 4
      : FOOTER_FLAG_OFFSET;
    const flags = this.headerBytes![flagsOff];
    this._indexHasFrameCounts = (flags & FLAG_INDEX_FRAME_COUNTS_MASK) !== 0;
    if (flags & FOOTER_FLAG_MASK) {
      // Try ZIDX chunk format first, then flat Trailer fallback.
      if (this._isChunked) {
        await this.fetchZidxFooter();
      } else {
        await this.fetchTrailerFooter();
      }
      return;
    }

    // Fallback: header flag not set, but try a tail scan for ZIDX anyway.
    // Some files have a ZIDX chunk at EOF despite the flag being 0.
    // This is a best-effort scan — if it fails, the file falls back to
    // full-file mode (no streaming, but still decodable).
    if (this._isChunked && this.fileSize >= FIRST_GOP_OFFSET + CHUNK_HEADER_SIZE + 4) {
      await this.fetchZidxFooter();
    } else if (!this._isChunked && this.fileSize >= HEADER_SIZE + TRAILER_SIZE) {
      await this.fetchTrailerFooter();
    }
  }

  /** Parse the ZIDX fourcc chunk at end of file.
   *
   *  Uses a doubling tail scan to find the "ZIDX" fourcc: starts reading
   *  the last 256 bytes, doubling the window until the ZIDX chunk header
   *  is found or we've scanned the entire framestream region. */
  private async fetchZidxFooter(): Promise<void> {
    // Read last 4 bytes to check for ZMBC sentinel.
    const sentinelBytes = await fetchRange(this.url, this.fileSize - 4).catch(() => null);
    if (!sentinelBytes || sentinelBytes.length < 4) return;
    // Direct byte check for "ZMBC" — immune to buffer/offset issues.
    if (sentinelBytes[0] !== 0x5A || sentinelBytes[1] !== 0x4D ||
        sentinelBytes[2] !== 0x42 || sentinelBytes[3] !== 0x43) return;

    // Doubling tail scan: read increasingly large tails until we find
    // the "ZIDX" fourcc or exhaust the framestream region. The initial
    // window is 256 bytes, clamped to the framestream region so tiny
    // files (e.g. a 3-frame 8×8 fixture under 300 bytes) still get one
    // scan pass instead of silently reporting no footer.
    const maxTail = this.fileSize - FIRST_GOP_OFFSET;
    if (maxTail <= 0) return;
    let tailSize = Math.min(256, maxTail);
    let zidxOff = -1;
    let tailStart = 0;
    let tailBytes: Uint8Array | null = null;

    while (tailSize <= maxTail) {
      tailStart = this.fileSize - tailSize;
      tailBytes = await fetchRange(this.url, tailStart).catch(() => null);
      if (!tailBytes) return;

      // Scan for "ZIDX" fourcc in the tail.
      for (let i = 0; i <= tailBytes.length - 12; i++) {
        if (tailBytes[i] === 0x5A && tailBytes[i+1] === 0x49 &&
            tailBytes[i+2] === 0x44 && tailBytes[i+3] === 0x58) { // "ZIDX"
          zidxOff = tailStart + i;
          break;
        }
      }
      if (zidxOff >= 0) break;

      // Double the tail window for the next attempt, cap at maxTail.
      tailSize = Math.min(tailSize * 2, maxTail);
    }

    if (zidxOff < 0 || !tailBytes) return;

    // Parse the ZIDX chunk: 12-byte header + entries + 4-byte sentinel.
    const zidxLocal = zidxOff - tailStart;
    const td = new DataView(tailBytes.buffer, tailBytes.byteOffset + zidxLocal, 12);
    const chunkLen = td.getUint32(4, true);
    const entriesLen = chunkLen - 4; // exclude sentinel
    // Entry stride is 8 bytes when the header's FLAG_INDEX_FRAME_COUNTS bit
    // is set (current format), else legacy 4-byte size-only entries.
    const entrySize = this._indexHasFrameCounts ? INDEX_ENTRY_SIZE : LEGACY_INDEX_ENTRY_SIZE;
    if (entriesLen % entrySize !== 0) return;
    const entryCount = entriesLen / entrySize;

    // Compute the absolute offset of the FIRST GOP chunk and use it as the
    // base for cumulative-offset reconstruction. The ZIDX entries store only
    // per-GOP sizes; hardcoding FIRST_GOP_OFFSET as the base breaks any file
    // with a leading non-GOP chunk (places a META chunk immediately
    // after the header — e.g. --thumbgrid thumbnail metadata). With the base
    // off by the META chunk's wrapped length, every fetched GOP slice starts
    // mid-chunk and read_container_block misparses the first GOP's lead-in
    // (garbage keyframe_decompressed → "GOP inner byte range invalid").
    // Mirrors the Rust ZmbcIndex::parse_zidx_chunk gop_base walk.
    const gopBase = await this._findGopBase();
    this.indexEntries = [];
    let cumulativeOffset = gopBase;
    for (let e = 0; e < entryCount; e++) {
      const off = zidxLocal + CHUNK_HEADER_SIZE + e * entrySize;
      const ed = new DataView(tailBytes.buffer, tailBytes.byteOffset + off, entrySize);
      const blockSize = ed.getUint32(0, true);
      const frameCount = this._indexHasFrameCounts ? ed.getUint16(4, true) : 0;
      this.indexEntries.push({
        offset: cumulativeOffset,
        is_keyframe: true,
        frame_count: frameCount > 0 ? frameCount : undefined,
      });
      cumulativeOffset += blockSize;
    }
    // Save where the ZIDX chunk starts (= end of last GOP).
    this._frameRegionEnd = zidxOff;
  }

  /**
   * Absolute offset of the first GOP/FRAM chunk in the file.
   *
   * Walks fourcc chunks forward from `FIRST_GOP_OFFSET`, skipping
   * non-GOP chunks (the META chunk, forward-compat unknowns) until
   * the first GOP chunk header is found, then returns its file-absolute
   * offset. Falls back to `FIRST_GOP_OFFSET` when the walk is
   * inconclusive (no footer index, oversized leading chunks, fetch
   * failure) — the base is only used to reconstruct index offsets for
   * files that DO have a ZIDX footer, where a leading META chunk is the
   * only realistic offset shifter.
   */
  private async _findGopBase(): Promise<number> {
    // Walk fourcc chunks from FIRST_GOP_OFFSET until the first GOP/FRAM
    // chunk header is found. Leading non-GOP chunks are the META
    // chunk and any forward-compat unknowns. Chunks are skipped by their
    // parsed lengths (never a raw byte scan, so a "GOP\0" byte sequence
    // inside a payload can't false-positive). When a leading chunk
    // extends past the fetched window, the window is doubled (bounded to
    // 1 MiB of leading non-GOP data, after which the walk is abandoned)
    // and the walk resumes at that chunk's start. Falls back to
    // FIRST_GOP_OFFSET on fetch failure or malformed input — the base is
    // only used to reconstruct index offsets for files that DO have a
    // ZIDX footer, where a leading META chunk is the only realistic
    // offset shifter.
    const INITIAL_WINDOW = 64 * 1024;
    const MAX_LEADING_BYTES = 1024 * 1024;
    let pos = FIRST_GOP_OFFSET;
    let windowLen = INITIAL_WINDOW;
    while (pos < this.fileSize) {
      const end = Math.min(pos + windowLen - 1, this.fileSize - 1);
      let win: Uint8Array;
      try {
        win = await fetchRange(this.url, pos, end);
      } catch {
        return FIRST_GOP_OFFSET;
      }
      const dv = new DataView(win.buffer, win.byteOffset, win.byteLength);
      let i = 0;
      while (i + CHUNK_HEADER_SIZE <= win.length) {
        const name = String.fromCharCode(win[i], win[i + 1], win[i + 2], win[i + 3]);
        const len = dv.getUint32(i + 4, true);
        if (name === "GOP\u0000" || name === "FRAM") {
          return pos + i;
        }
        // A zero-length chunk is well-formed and skippable (advance its
        // 12-byte header); it is NOT a reason to abandon the walk — bailing
        // here would silently reintroduce the broken FIRST_GOP_OFFSET base
        // for files whose leading META has empty content.
        if (i + CHUNK_HEADER_SIZE + len > win.length) break;
        i += CHUNK_HEADER_SIZE + len;
      }
      // `i` is the offset of the chunk that overflowed the window (or a
      // partial next-chunk header). Widen and resume there; when i === 0
      // (the first chunk itself overflows) pos is unchanged and the loop
      // keeps widening, bounded by MAX_LEADING_BYTES below.
      pos += i;
      windowLen *= 2;
      if (windowLen > MAX_LEADING_BYTES) return FIRST_GOP_OFFSET;
    }
    return FIRST_GOP_OFFSET;
  }

  /** Flat format: 16-byte trailer at EOF (backward compat). */
  private async fetchTrailerFooter(): Promise<void> {
    // Fetch trailer (last TRAILER_SIZE bytes).
    let trailerBytes: Uint8Array;
    try {
      trailerBytes = await fetchRange(this.url, this.fileSize - TRAILER_SIZE);
    } catch {
      return;
    }

    // Parse trailer to get index_start.
    const tdv = new DataView(trailerBytes.buffer, trailerBytes.byteOffset, trailerBytes.byteLength);
    const indexStart = tdv.getBigUint64(0, true);
    if (indexStart < BigInt(HEADER_SIZE) || indexStart >= BigInt(this.fileSize - TRAILER_SIZE)) return;

    const indexEnd = this.fileSize - TRAILER_SIZE;
    const indexSize = indexEnd - Number(indexStart);

    // Fetch the index entries.
    let indexBytes: Uint8Array;
    try {
      indexBytes = await fetchRange(this.url, Number(indexStart), indexEnd - 1);
    } catch {
      return;
    }

    // Parse per-GOP index entries. Entry stride is 8 bytes when the
    // header's FLAG_INDEX_FRAME_COUNTS bit is set (current format), else
    // legacy 4-byte size-only entries.
    const entrySize = this._indexHasFrameCounts ? INDEX_ENTRY_SIZE : LEGACY_INDEX_ENTRY_SIZE;
    this.indexEntries = [];
    let cumulativeOffset = HEADER_SIZE;
    for (let pos = 0; pos + entrySize <= indexSize; pos += entrySize) {
      const idv = new DataView(indexBytes.buffer, indexBytes.byteOffset + pos, entrySize);
      const blockSize = idv.getUint32(0, true);
      const frameCount = this._indexHasFrameCounts ? idv.getUint16(4, true) : 0;
      this.indexEntries.push({
        offset: cumulativeOffset,
        is_keyframe: true,
        frame_count: frameCount > 0 ? frameCount : undefined,
      });
      cumulativeOffset += blockSize;
    }
    // Save where the index starts (= end of last frame/GOP).
    this._frameRegionEnd = Number(indexStart);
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
    // For the last entry, use the frame region end (ZIDX chunk start or
    // index_start) as the upper bound, falling back to TRAILER_SIZE
    // estimate if unknown.
    const regionEnd = this._frameRegionEnd > 0
      ? this._frameRegionEnd
      : (this.fileSize > TRAILER_SIZE ? this.fileSize - TRAILER_SIZE : 0);
    const end = index + 1 < this.indexEntries.length
      ? this.indexEntries[index + 1].offset - 1
      : regionEnd > start ? regionEnd - 1 : this.fileSize - 1;
    return fetchRange(this.url, start, end);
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
      : (this.fileSize > TRAILER_SIZE ? this.fileSize - TRAILER_SIZE : 0);
    const end = endIdx + 1 < this.indexEntries.length
      ? this.indexEntries[endIdx + 1].offset - 1
      : regionEnd > start ? regionEnd - 1 : this.fileSize - 1;
    return fetchRange(this.url, start, end);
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
  private _workerState: {
    bpp: number;
    frameCount: number;
    footerIndex: FooterIndexEntry[];
    metadataJson: string | null;
    lastAudio: Uint8Array | null;
    lastAudioPcm: boolean;
    lastAudioSampleRate: number;
    lastAudioChannels: number;
    lastAudioStartFrame: number;
    lastGopWidth: number;
    lastGopHeight: number;
  } | null = null;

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
  /** Frame queue for the current GOP block (streaming mode). */
  private _frameQueue: Uint8Array[] = [];
  /** First frame number currently held in _frameQueue. */
  private _queueStartFrame: number = -1;
  /** Current GOP block index (streaming mode). */
  private _currentBlockIndex: number = -1;
  /** Total frames decoded up to and including the current queue. */
  private _cumulativeFrameCount: number = 0;
  /** Audio bytes from the most recent GOP block (null if no audio). */
  private _lastAudio: Uint8Array | null = null;
  /** True when `_lastAudio` contains direct interleaved f32 PCM. */
  private _lastAudioPcm = false;
  /** Sample rate of direct PCM audio. */
  private _lastAudioSampleRate = 0;
  /** Channel count of direct PCM audio. */
  private _lastAudioChannels = 0;
  /** Absolute frame number of the GOP that produced `_lastAudio`. Used by
   *  the free-function fallback path in `decodeFrameAt` to provide
   *  `audioStartFrame` when the stateful WASM decoder isn't available.
   *  ROADMAP . Initialised to 0; updated alongside `_lastAudio` in
   *  the stateful full-file / streaming GOP-block decode paths. */
  private _lastAudioStartFrame: number = 0;
  /** Complete audio metadata captured with the last frame cache entry. */
  private _cachedFrameAudio: Uint8Array | null = null;
  private _cachedFrameAudioPcm = false;
  private _cachedFrameAudioSampleRate = 0;
  private _cachedFrameAudioChannels = 0;
  private _cachedFrameAudioStartFrame = 0;
  /** Cached direct audio metadata from the last decoded GOP. */
  // Metadata is held in the primary fields above; this comment documents
  // the values consumed by decodeFrameAt cache hits.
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
   *  (`_frameQueue` + `_nextQueue`). 1.2 GB is not survivable in a browser
   *  tab. 192 MB admits the sizes real content actually uses (320×200 and
   *  320×240 at K=500) while refusing the double buffer for 640×480, capping
   *  worst-case decoded residency at 2 × 192 MB.
   *
   *  Over the ceiling, GOP boundaries fall back to a synchronous decode —
   *  a stall, but the bytes are already warm in `_gopBuffer` because the
   *  fetch pipeline keeps running. The real fix is delivering frames
   *  incrementally out of the WASM decoder, which is a cross-language
   *  API change; this is the bound in the meantime. */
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
  /** Block index the in-flight background decode is working on, or -1 when
   *  idle. Guards `_maybeStartBackgroundDecode` against launching a second
   *  decode for a block that is already being decoded. */
  private _backgroundDecodeIndex: number = -1;
  /** Monotonic token identifying the most recently launched background
   *  decode. Only that decode may release `_backgroundDecodeIndex`, so a
   *  straggler settling after a seek cannot free a slot its successor owns. */
  private _backgroundDecodeToken: number = 0;
  /** Diagnostic counters for the decode-ahead pipeline. `_ensurePrefetchPipeline`
   *  runs once per rendered frame, so a launch count that tracks the frame
   *  count (rather than the GOP count) is the signature of the unbounded
   *  fan-out that caused the GOP-loop bug. Surfaced in the details overlay. */
  private _bgDecodesLaunched: number = 0;
  /** @see _bgDecodesLaunched */
  private _bgDecodesSkipped: number = 0;
  /** Total GOP blocks decoded (sync + background) since load. Incremented
   *  at the single `_decodeBlock` chokepoint. With per-GOP frame counts in
   *  the footer index, a far backward seek decodes only the target block
   *  (+ one prefetch), so this counter stays flat regardless of seek
   *  distance — the deferred backward-seek optimization's observable
   *  signature. Surfaced in the details overlay. */
  private _totalDecodedBlocks: number = 0;
  /** Pre-decoded frames for the next GOP block (populated by background
   *  decode). Swapped into `_frameQueue` when the current queue is
   *  exhausted, eliminating decode stutter at GOP boundaries. */
  private _nextQueue: Uint8Array[] = [];
  /** First frame number of `_nextQueue`. */
  private _nextQueueStartFrame: number = -1;
  /** Audio bytes from the next GOP block. */
  private _nextQueueAudio: Uint8Array | null = null;
  private _nextQueueAudioPcm = false;
  private _nextQueueAudioSampleRate = 0;
  private _nextQueueAudioChannels = 0;
  /** Absolute frame number of the next queue's GOP start. */
  private _nextQueueAudioStartFrame = 0;
  /** GOP width for the next queue (multi-res). */
  private _nextQueueGopWidth: number = 0;
  /** GOP height for the next queue (multi-res). */
  private _nextQueueGopHeight: number = 0;
  /** Stashed width of the current GOP block. Persists across background
   *  decodes so `lastGopWidth` never points to a future GOP. */
  private _currentGopWidth: number = 0;
  /** Stashed height of the current GOP block. */
  private _currentGopHeight: number = 0;
  /** Decoded RGBA size of the GOP currently in `_frameQueue`, in bytes.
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

  private _notifyAudioReady(
    bytes: Uint8Array | null,
    startFrame: number,
    isPcm: boolean,
    sampleRate: number,
    channels: number,
  ): void {
    if (!isPcm || !bytes || bytes.length === 0 || !this._onAudioReady) return;
    this._onAudioReady({
      bytes: new Uint8Array(bytes),
      startFrame,
      sampleRate,
      channels,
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
    }
    this.remote = null;
    this.buffer = null;
    this._gopBuffer.clear();
    this._prefetchQueue = [];
    this._frameQueue = [];
    this._nextQueue = [];
    // Swallow any rejection from an in-flight fire-and-forget background
    // decode — it may resume after free() and touch the now-freed decoder.
    this._backgroundDecodePromise?.catch(() => {});
    this._backgroundDecodePromise = null;
    this._backgroundDecodeIndex = -1;
    this._onAudioReady = null;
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
    const resp = await fetch(url);
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    this.buffer = await resp.arrayBuffer();
    return this.loadFromArrayBuffer(this.buffer);
  }

  /**
   * Load a .zmbc from a URL using range-request streaming.
   *
   * Fetches only the 36-byte header and footer index eagerly; individual
   * GOP frame blocks are fetched on demand via HTTP Range requests,
   * batched in chunks of at least 256 KB.
   *
   * **This is the only supported loading mode for URL-based playback.**
   * If the server does not support Range requests, or the file lacks a
   * footer index, loading fails with an error — there is no fallback to
   * full-file fetch. Use `loadFromArrayBuffer()` for in-memory files.
   *
   * @throws Error if Range requests are not supported or no footer index.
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
    this._totalDecodedBlocks = 0;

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
        "No footer index found in the .zmbc file. " +
        "Streaming playback requires a footer seek index. " +
        "Re-encode the file with `--footer-index` (default)."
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
      await this._callWorker("loadStreaming", {
        headerBytes: this.remote.headerBytes!,
        indexEntries: this.remote.indexEntries,
      });
    } else if (this.wasm) {
      try {
        this.stateful = this.wasm.ZmbcWasmDecoder.newStreaming(
          this.remote.headerBytes!,
          this.remote.indexEntries,
        );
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
        lastAudio: null,
        lastAudioPcm: false,
        lastAudioSampleRate: 0,
        lastAudioChannels: 0,
        lastAudioStartFrame: 0,
        lastGopWidth: this._header!.width,
        lastGopHeight: this._header!.height,
      };
      return this._header!;
    }

    if (!this.wasm) throw new Error("Wasm not initialized. Call initWasm() first.");

    // Try stateful decoder first (Phase 3.1).
    try {
      this.stateful = new this.wasm.ZmbcWasmDecoder(new Uint8Array(buf));
      this._header = this.stateful.header;
      return this._header!;
    } catch {
      // Fall back to free-function API.
      this.stateful = null;
      this._header = this.wasm.init(new Uint8Array(buf));
      return this._header!;
    }
  }

  /** BPP derived from header at construction time. */
  get bpp(): number {
    if (this._worker && this._workerState) return this._workerState.bpp;
    if (this.stateful) return this.stateful.bpp;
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
      this._lastAudio = resp.lastAudio ?? null;
      this._lastAudioPcm = resp.lastAudioPcm === true;
      this._lastAudioSampleRate = resp.lastAudioSampleRate ?? 0;
      this._lastAudioChannels = resp.lastAudioChannels ?? 0;
      this._lastAudioStartFrame = resp.lastAudioStartFrame;
      if (this._workerState) {
        this._workerState.lastAudio = resp.lastAudio ?? null;
        this._workerState.lastAudioPcm = resp.lastAudioPcm === true;
        this._workerState.lastAudioSampleRate = resp.lastAudioSampleRate ?? 0;
        this._workerState.lastAudioChannels = resp.lastAudioChannels ?? 0;
        this._workerState.lastAudioStartFrame = resp.lastAudioStartFrame;
        this._workerState.lastGopWidth = resp.lastGopWidth;
        this._workerState.lastGopHeight = resp.lastGopHeight;
      }
      this._notifyAudioReady(
        this._lastAudio,
        this._lastAudioStartFrame,
        this._lastAudioPcm,
        this._lastAudioSampleRate,
        this._lastAudioChannels,
      );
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
      if (audio && audio.length > 0) {
        this._lastAudio = new Uint8Array(audio);
      } else {
        this._lastAudio = null;
      }
      this._lastAudioPcm = this.stateful.last_audio_pcm === true;
      this._lastAudioSampleRate = this.stateful.last_audio_sample_rate as number;
      this._lastAudioChannels = this.stateful.last_audio_channels as number;
      this._notifyAudioReady(
        this._lastAudio,
        this.stateful.last_audio_start_frame as number,
        this._lastAudioPcm,
        this._lastAudioSampleRate,
        this._lastAudioChannels,
      );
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
   * The footer index is per-GOP, not per-frame, so we fetch whole GOP
   * blocks, decode them atomically, and queue the individual frames.
   * Sequential playback reuses the queued frames; seeks reset the queue
   * and walk forward from the first GOP.
   */
  /** Decode a GOP block's raw bytes and return the full result bundle.
   *  Calls the worker when available, otherwise direct WASM. */
  private async _decodeBlock(
    blockBytes: Uint8Array,
  ): Promise<{
    allPixels: Uint8Array;
    lastAudio: Uint8Array | null;
    lastAudioPcm: boolean;
    lastAudioSampleRate: number;
    lastAudioChannels: number;
    lastGopWidth: number;
    lastGopHeight: number;
  }> {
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

  private async decodeFrameStreaming(index: number): Promise<Uint8Array> {
    if (this.frameInQueue(index)) {
      this._currentFrame = index;
      return this._frameQueue[index - this._queueStartFrame];
    }

    // ── Backward / far-forward seek ──────────────────────────────────
    // With per-GOP frame counts in the footer index (current 8-byte
    // format), map the target frame to its containing GOP and jump
    // straight there — no linear decode of every GOP from block 0 (the
    // deferred backward-seek optimization). Falls back to a full reset
    // (decode from the first GOP) for legacy 4-byte indexes, whose
    // per-GOP frame counts are unknown.
    if (this._indexHasFrameCounts()) {
      const targetBlock = this._blockIndexForFrame(index);
      const isBackward = index < this._queueStartFrame;
      const isFresh = this._currentBlockIndex < 0;
      const isFarForward = targetBlock > this._currentBlockIndex + 1;
      if (isBackward || isFresh || isFarForward) {
        this.resetStreamingState();
        // The sync loop below increments before decoding, so back up one.
        this._currentBlockIndex = targetBlock - 1;
        this._cumulativeFrameCount = this._prefixFrameCount(targetBlock);
      }
    } else if (index < this._queueStartFrame) {
      this.resetStreamingState();
    }

    // ── Try swapping in a pre-decoded next queue (decode-ahead) ────────
    if (this._nextQueue.length > 0 && index >= this._nextQueueStartFrame) {
      this._swapInNextQueue();
      // Start pre-fetch + background decode for the block after this.
      if (this._currentBlockIndex + 1 < this.remote!.indexEntries.length) {
        this._currentBlockIndex++;
        this._ensurePrefetchPipeline();
      }

      if (this.frameInQueue(index)) {
        this._currentFrame = index;
        return this._frameQueue[index - this._queueStartFrame];
      }
    }

    // ── Synchronous path: fetch + decode block by block ──────────────
    while (this._currentBlockIndex + 1 < this.remote!.indexEntries.length) {
      this._currentBlockIndex++;

      // Discard stale background-decode result if it decoded the same
      // block we're about to fetch synchronously (prevents wrong re-swap
      // after the sync path catches up).
      if (this._nextQueue.length > 0 && this._nextQueueStartFrame < this._cumulativeFrameCount) {
        this._nextQueue = [];
        this._nextQueueStartFrame = -1;
        this._nextQueueAudio = null;
        this._nextQueueGopWidth = 0;
        this._nextQueueGopHeight = 0;
      }

      // If the background decode has already completed for this block,
      // swap in its result and skip the synchronous fetch+decode.
      if (this._nextQueue.length > 0 && this._nextQueueStartFrame === this._cumulativeFrameCount) {
        this._swapInNextQueue();
        // Kick off pre-fetch + background decode for the next block.
        this._ensurePrefetchPipeline();

        if (this.frameInQueue(index)) {
          this._currentFrame = index;
          return this._frameQueue[index - this._queueStartFrame];
        }
        // Frame not in this block — continue to next block.
        continue;
      }

      // Use the prefetch pipeline (up to PREFETCH_DEPTH ahead) if available,
      // otherwise fetch fresh. The multi-depth queue provides a buffer
      // against network latency spikes — blocks N+1, N+2, N+3 are fetched
      // in parallel while block N plays.
      const blockBytes = await this._getBlockBytes(this._currentBlockIndex);

      const result = await this._decodeBlock(blockBytes);
      this.pushBlockFrames(
        result.allPixels,
        result.lastAudio,
        result.lastAudioPcm,
        result.lastAudioSampleRate,
        result.lastAudioChannels,
        result.lastGopWidth,
        result.lastGopHeight,
      );

      // Kick off pre-fetch + background decode for the next block.
      this._ensurePrefetchPipeline();

      if (this.frameInQueue(index)) {
        this._currentFrame = index;
        return this._frameQueue[index - this._queueStartFrame];
      }
    }

    throw new Error(`frame ${index} out of range`);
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
      return;
    }
    // Already being decoded — do not queue a duplicate.
    if (this._backgroundDecodeIndex === nextIdx) {
      this._bgDecodesSkipped++;
      return;
    }
    // Too big to double-buffer: skip the decode-ahead entirely and let the
    // GOP boundary fall back to a synchronous decode (ROADMAP ). The
    // fetch pipeline above still runs, so the bytes are warm when it does.
    if (this._currentGopDecodedBytes > Decoder.DECODED_LOOKAHEAD_MAX_BYTES) {
      this._bgDecodesSkipped++;
      return;
    }

    this._bgDecodesLaunched++;
    const token = ++this._backgroundDecodeToken;
    this._backgroundDecodeIndex = nextIdx;
    this._backgroundDecodePromise = this._decodeNextBlockInBackground().finally(() => {
      // Release the slot only if this is still the newest decode. A seek may
      // have reset the pipeline and launched a successor while we were in
      // flight; freeing its slot would let a duplicate through.
      if (this._backgroundDecodeToken === token) this._backgroundDecodeIndex = -1;
    });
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

  /** Swap the pre-decoded `_nextQueue` into the active frame queue.
   *  Resets all `_nextQueue*` fields. Callers must verify the next queue
   *  is populated and targets the correct block before calling this. */
  private _swapInNextQueue(): void {
    this._frameQueue = this._nextQueue;
    this._queueStartFrame = this._nextQueueStartFrame;
    this._lastAudio = this._nextQueueAudio;
    this._lastAudioPcm = this._nextQueueAudioPcm;
    this._lastAudioSampleRate = this._nextQueueAudioSampleRate;
    this._lastAudioChannels = this._nextQueueAudioChannels;
    this._lastAudioStartFrame = this._nextQueueAudioStartFrame;
    this._currentGopWidth = this._nextQueueGopWidth;

    this._currentGopHeight = this._nextQueueGopHeight;
    this._cumulativeFrameCount = this._queueStartFrame + this._frameQueue.length;
    this._currentGopDecodedBytes = this._frameQueue.length > 0
      ? this._frameQueue.length * this._frameQueue[0].byteLength
      : 0;
    this._nextQueue = [];
    this._nextQueueStartFrame = -1;
    this._nextQueueAudio = null;
    this._nextQueueAudioPcm = false;
    this._nextQueueAudioSampleRate = 0;
    this._nextQueueAudioChannels = 0;
    this._nextQueueAudioStartFrame = 0;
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
  private async _decodeNextBlockInBackground(): Promise<void> {
    const generation = this._audioGeneration;
    const targetIdx = this._prefetchBlockIndex;
    if (targetIdx < 0 || targetIdx >= this.remote!.indexEntries.length) return;

    // Fence: only ever pre-decode the block immediately after the current one
    // (see `_isImmediateNextBlock` for the invariant). Cheap guard against
    // `_prefetchBlockIndex` drifting out of sync with playback.
    if (!this._isImmediateNextBlock(targetIdx)) return;

    const promise = this._prefetchBlockBytes;
    if (!promise) return;

    try {
      const blockBytes = await promise;

      // Re-check the fence AFTER the fetch: the sync path (`decodeFrameStreaming`)
      // may have already advanced past `targetIdx` while the fetch was in flight.
      // Labeling these frames with the *current* `_cumulativeFrameCount` would
      // then serve an already-played block as the upcoming GOP — the "second
      // GOP plays in a loop" bug, where the swap path replays the same pixels
      // under shifted frame numbers.
      if (!this._isImmediateNextBlock(targetIdx)) return;

      const result = await this._decodeBlock(blockBytes);

      // The decode itself is async (worker round-trip / WASM decode), and
      // `_ensurePrefetchPipeline` may have launched a newer background decode
      // without awaiting this one — so re-check once more before installing.
      if (!this._isImmediateNextBlock(targetIdx) || generation !== this._audioGeneration) return;

      const allPixels = result.allPixels;

      const view = new DataView(allPixels.buffer, allPixels.byteOffset, allPixels.byteLength);
      const count = view.getUint32(0, true);
      if (count === 0) return;

      const audioLen = view.getUint32(4, true);
      this._nextQueueAudio = result.lastAudio;
      this._nextQueueAudioPcm = result.lastAudioPcm;
      this._nextQueueAudioSampleRate = result.lastAudioSampleRate;
      this._nextQueueAudioChannels = result.lastAudioChannels;
      this._nextQueueAudioStartFrame = this._cumulativeFrameCount;
      if (generation !== this._audioGeneration) return;
      this._notifyAudioReady(
        result.lastAudio,
        this._nextQueueAudioStartFrame,
        result.lastAudioPcm,
        result.lastAudioSampleRate,
        result.lastAudioChannels,
      );
      this._nextQueueGopWidth = result.lastGopWidth;
      this._nextQueueGopHeight = result.lastGopHeight;

      const pixelOffset = 8 + audioLen;
      const payload = allPixels.subarray(pixelOffset);
      const frameSize = Math.floor(payload.length / count);

      this._nextQueue = [];
      this._nextQueueStartFrame = this._cumulativeFrameCount;
      for (let i = 0; i < count; i++) {
        // Views, not copies — see the matching note in `pushBlockFrames`.
        this._nextQueue.push(payload.subarray(i * frameSize, (i + 1) * frameSize));
      }
    } catch (e) {
      // Only clean up if we are still the decode that owns this state. A
      // straggler failing after the sync path (or a seek) moved on would
      // otherwise wipe the *successor's* prefetch pointer and next queue,
      // forcing a redundant synchronous fetch + decode.
      if (!this._isImmediateNextBlock(targetIdx)) return;
      // Background decode failed — swap path falls through to sync fetch.
      // Clear the pre-fetch state so the sync fallback doesn't try to
      // re-use the already-transferred (detached) ArrayBuffer.
      this._prefetchBlockBytes = null;
      this._prefetchBlockIndex = -1;
      this._nextQueue = [];
      this._nextQueueStartFrame = -1;
      this._nextQueueAudio = null;
      this._nextQueueAudioPcm = false;
      this._nextQueueAudioSampleRate = 0;
      this._nextQueueAudioChannels = 0;
      this._nextQueueGopWidth = 0;
      this._nextQueueGopHeight = 0;
    }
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

  /** True when the footer index carries per-GOP frame counts (current
   *  8-byte entries). False for legacy 4-byte indexes, where every
   *  entry's frame count is unknown (0/undefined). */
  private _indexHasFrameCounts(): boolean {
    const entries = this.remote?.indexEntries;
    return entries ? entries.length > 0 && (entries[0].frame_count ?? 0) > 0 : false;
  }

  /** Uniform frames-per-GOP estimate for legacy indexes (per-GOP frame
   *  counts unknown): `frame_count / gop_count` rounded up. Returns 0
   *  when the header frame count or GOP count is unavailable. */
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

  private frameInQueue(index: number): boolean {
    return (
      this._frameQueue.length > 0 &&
      index >= this._queueStartFrame &&
      index < this._queueStartFrame + this._frameQueue.length
    );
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
    if (audioLen > 0) {
      const audioBytes = allPixels.subarray(8, 8 + audioLen);
      this._lastAudio = new Uint8Array(audioBytes);
    } else {
      // The Rust side-channel carries direct Opus PCM outside the packed
      // payload, but an empty payload still means this GOP has no audio.
      // Always clear the prior GOP's bytes before publishing the new flags.
      this._lastAudio = lastAudioPcm && lastAudio && lastAudio.length > 0
        ? new Uint8Array(lastAudio)
        : null;
    }

    // The packed block carries compressed FLAC for legacy paths. Direct
    // Opus PCM is delivered through the WASM side-channel metadata.
    this._lastAudioPcm = lastAudioPcm;
    this._lastAudioSampleRate = lastAudioSampleRate;
    this._lastAudioChannels = lastAudioChannels;
    this._lastAudioStartFrame = this._cumulativeFrameCount;
    this._notifyAudioReady(
      this._lastAudio,
      this._lastAudioStartFrame,
      lastAudioPcm,
      lastAudioSampleRate,
      lastAudioChannels,
    );
    // Pixels start after the 8-byte header + audio bytes.
    const pixelOffset = 8 + audioLen;
    const payload = allPixels.subarray(pixelOffset);
    const frameSize = Math.floor(payload.length / count);
    this._queueStartFrame = this._cumulativeFrameCount;
    this._frameQueue = [];
    for (let i = 0; i < count; i++) {
      // Views into `allPixels`, not copies: copying would hold the decoded
      // block AND a full duplicate of every frame at once, doubling peak for
      // a whole GOP of RGBA (ROADMAP ). The views keep `allPixels` alive
      // for exactly as long as the queue needs it.
      this._frameQueue.push(payload.subarray(i * frameSize, (i + 1) * frameSize));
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
    this._audioGeneration++;
    this._frameQueue = [];
    this._queueStartFrame = -1;
    this._currentBlockIndex = -1;
    this._cumulativeFrameCount = 0;
    this._currentFrame = -1;
    this._lastAudio = null;
    this._lastAudioPcm = false;
    this._lastAudioSampleRate = 0;
    this._lastAudioChannels = 0;
    this._lastAudioStartFrame = 0;
    this._cachedFrameIndex = -1;
    this._cachedFramePixels = null;
    this._cachedFrameAudio = null;
    this._cachedFrameAudioPcm = false;
    this._cachedFrameAudioSampleRate = 0;
    this._cachedFrameAudioChannels = 0;
    this._cachedFrameAudioStartFrame = 0;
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
    this._backgroundDecodeIndex = -1;
    this._nextQueue = [];
    this._nextQueueStartFrame = -1;
    this._nextQueueAudio = null;
    this._nextQueueAudioPcm = false;
    this._nextQueueAudioSampleRate = 0;
    this._nextQueueAudioChannels = 0;
    this._nextQueueAudioStartFrame = 0;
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
    }
  }

  getHeader(): HeaderInfo | null {
    return this._header;
  }

  get frameCount(): number {
    if (this._worker && this._workerState) return this._workerState.frameCount;
    if (this.stateful) return this.stateful.frame_count;
    if (this._header) return this._header.frame_count;
    return 0;
  }

  get footerIndex(): FooterIndexEntry[] {
    if (this._worker && this._workerState) return this._workerState.footerIndex;
    if (this.stateful) return this.stateful.footer_index ?? [];
    if (this.remote) return this.remote.indexEntries;
    if (!this.wasm || !this.buffer) return [];
    return this.wasm.parse_footer_index(new Uint8Array(this.buffer)) ?? [];
  }

  /** Whether this decoder is using range-request streaming. */
  get streaming(): boolean {
    return this._streaming;
  }    /** Raw FLAC audio bytes from the most recent GOP block, or null. */
  get lastAudio(): Uint8Array | null {
    return this._lastAudio;
  }

  /** Frame number of the first frame of the GOP that produced lastAudio. */
  get lastAudioStartFrame(): number {
    if (this._worker && this._workerState) return this._workerState.lastAudioStartFrame;
    if (this.stateful) return this.stateful.last_audio_start_frame as number;
    return this._lastAudioStartFrame || (this._queueStartFrame >= 0 ? this._queueStartFrame : 0);
  }

  /** True when the current audio payload is direct f32 PCM from WASM. */
  get lastAudioPcm(): boolean {
    if (this._worker && this._workerState) return this._workerState.lastAudioPcm;
    if (this.stateful) return this.stateful.last_audio_pcm === true;
    return this._lastAudioPcm;
  }

  /** Sample rate of direct PCM audio, or 0 for compressed/no audio. */
  get lastAudioSampleRate(): number {
    if (this._worker && this._workerState) return this._workerState.lastAudioSampleRate;
    if (this.stateful) return this.stateful.last_audio_sample_rate as number;
    return this._lastAudioSampleRate;
  }

  /** Channel count of direct PCM audio, or 0 for compressed/no audio. */
  get lastAudioChannels(): number {
    if (this._worker && this._workerState) return this._workerState.lastAudioChannels;
    if (this.stateful) return this.stateful.last_audio_channels as number;
    return this._lastAudioChannels;
  }

  /** Metadata JSON string from the .zmbc file's embedded metadata block,
   *  or null if none present. */
  get metadata_json(): string | null {
    if (this._worker && this._workerState) return this._workerState.metadataJson;
    if (this.stateful) return this.stateful.metadata_json;
    return null;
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
    if (this._worker && this._workerState && this._workerState.lastGopWidth > 0) return this._workerState.lastGopWidth;
    if (this.stateful) return this.stateful.last_gop_width as number;
    const fallback = this._header ? this._header.width : 0;
    return fallback;
  }

  /** Height (px) of the most recently decoded GOP block's frames. Symmetric
   *  with [`lastGopWidth`]. ROADMAP / §6.34.
   *
   *  Uses the stashed `_currentGop*` values so that a background decode
   *  of the next GOP doesn't overwrite the getter while the player is
   *  still serving frames from the current GOP. */
  get lastGopHeight(): number {
    if (this._currentGopHeight > 0) return this._currentGopHeight;
    if (this._worker && this._workerState && this._workerState.lastGopHeight > 0) return this._workerState.lastGopHeight;
    if (this.stateful) return this.stateful.last_gop_height as number;
    const fallback = this._header ? this._header.height : 0;
    return fallback;
  }

  /** Index (0-based) of the currently playing GOP block in streaming mode.
   *  Returns 0 for full-file mode or before any block has been decoded. */
  // ── Cache/buffer introspection (displayed in player details overlay) ──

  /** Number of frames currently buffered in the active GOP frame queue
   *  (streaming mode). During sequential playback this equals the current
   *  GOP's frame count. Drops to 0 across GOP boundaries until the new
   *  block is fetched and decoded. */
  get frameQueueLength(): number {
    return this._frameQueue.length;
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

  /** Total number of GOP blocks in the file (from the footer index).
   *  Returns 0 in full-file mode or when no index is available. */
  get totalGopBlocks(): number {
    if (this.remote) return this.remote.indexEntries.length;
    return 0;
  }

  /** Absolute frame number of the first frame in the currently loaded GOP
   *  block. Returns 0 in full-file mode or before any block is loaded. */
  get currentGopStartFrame(): number {
    return Math.max(0, this._queueStartFrame);
  }

  /** Number of frames in the currently loaded GOP block.
   *  Returns 0 in full-file mode or before any block is loaded. */
  get currentGopFrameCount(): number {
    return this._frameQueue.length;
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
    for (const f of this._frameQueue) total += f.byteLength;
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
   * **WARNING:** The `pixels` field in the returned `DecodedFrameAt` is a
   * direct view into WASM linear memory (same zero-copy semantics as
   * [`decodeFrame`]). It is valid **only until the next decode call**. Copy
   * it synchronously if you need to retain the buffer:
   * ```ts
   * const { pixels } = await decoder.decodeFrameAt(42);
   * const safe = new Uint8Array(pixels);
   * ```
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
        audio: this._cachedFrameAudio,
        audioPcm: this._cachedFrameAudioPcm,
        audioSampleRate: this._cachedFrameAudioSampleRate,
        audioChannels: this._cachedFrameAudioChannels,
        audioStartFrame: this._cachedFrameAudioStartFrame,
      };
    }

    const pixels = await this.decodeFrame(index);

    // update the JS-side cache. Clone the Uint8Array so the cache
    // holds a stable copy independent of future WASM memory operations.
    this._cachedFrameIndex = index;
    this._cachedFramePixels = new Uint8Array(pixels);
    this._cachedFrameAudio = this._lastAudio;
    this._cachedFrameAudioPcm = this.lastAudioPcm;
    this._cachedFrameAudioSampleRate = this.lastAudioSampleRate;
    this._cachedFrameAudioChannels = this.lastAudioChannels;
    this._cachedFrameAudioStartFrame = this.lastAudioStartFrame;

    let width: number;
    let height: number;
    let audio: Uint8Array | null;
    let audioPcm: boolean;
    let audioSampleRate: number;
    let audioChannels: number;
    let audioStartFrame: number;
    if (this._worker && this._workerState) {
      width = this._workerState.lastGopWidth;
      height = this._workerState.lastGopHeight;
      audio = this._workerState.lastAudio;
      audioPcm = this._workerState.lastAudioPcm;
      audioSampleRate = this._workerState.lastAudioSampleRate;
      audioChannels = this._workerState.lastAudioChannels;
      audioStartFrame = this._workerState.lastAudioStartFrame;
    } else if (this.stateful) {
      width = this.stateful.last_gop_width as number;
      height = this.stateful.last_gop_height as number;
      const a = this.stateful.last_audio as Uint8Array;
      audio = a && a.length > 0 ? new Uint8Array(a) : null;
      audioPcm = this.stateful.last_audio_pcm === true;
      audioSampleRate = this.stateful.last_audio_sample_rate as number;
      audioChannels = this.stateful.last_audio_channels as number;
      audioStartFrame = this.stateful.last_audio_start_frame as number;
    } else if (this._streaming) {
      // Streaming mode (worker or direct WASM): the GETTERS
      // `lastGopWidth`/`lastGopHeight` check `_currentGopWidth` first
      // (set by `pushBlockFrames`/`_swapInNextQueue`), then fall back
      // to decoder state. This captures the correct per-GOP dimensions
      // for multi-res files instead of falling through to `_header.width`.
      width = this.lastGopWidth;
      height = this.lastGopHeight;
      audio = this._lastAudio;
      audioPcm = this._lastAudioPcm;
      audioSampleRate = this._lastAudioSampleRate;
      audioChannels = this._lastAudioChannels;
      audioStartFrame = this.lastAudioStartFrame;

    } else {
      // Free-function path: WASM doesn't expose last_gop_*; fall
      // back to header dims (multi-res unsupported in flat mode).
      width = this._header ? this._header.width : 0;
      height = this._header ? this._header.height : 0;
      audio = this._lastAudio;
      audioPcm = this._lastAudioPcm;
      audioSampleRate = this._lastAudioSampleRate;
      audioChannels = this._lastAudioChannels;
      audioStartFrame = this._lastAudioStartFrame;
    }
    // Store GOP dims alongside the cached pixel buffer so the cache hit
    // path returns correct dimensions even after a streaming reset.
    this._cachedFrameWidth = width;
    this._cachedFrameHeight = height;
    return {
      pixels,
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

