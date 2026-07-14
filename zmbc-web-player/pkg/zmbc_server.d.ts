/* tslint:disable */
/* eslint-disable */

/**
 * Parsed self-describing header metadata returned by [`init`] and
 * [`ZmbcWasmDecoder::header`].
 */
export class HeaderInfo {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    audio_bits_per_sample: number;
    audio_channels: number;
    audio_codec: number;
    audio_sample_rate: number;
    compression: number;
    flags: number;
    frame_count: number;
    framerate_den: number;
    framerate_num: number;
    height: number;
    pixel_format: number;
    width: number;
}

/**
 * Stateful `.zmbc` decoder for sequential (O(1)) and index-based random-access
 * frame decoding.
 *
 * Construct with [`ZmbcWasmDecoder::new`], which parses the header and, if
 * present, the footer index. Call [`ZmbcWasmDecoder::decode_frame`] to get
 * RGBA pixels for frame N.
 *
 * For sequential playback (`decode_frame(0)`, `decode_frame(1)`, …), each
 * call decodes exactly one frame — O(1) per frame. For random seeks, the
 * decoder finds the nearest prior keyframe from the footer index and replays
 * forward (O(keyframe_interval) for the first seek, then O(1) thereafter).
 */
export class ZmbcWasmDecoder {
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Decode frame `target` into RGBA pixels.
     *
     * In full-file mode, this finds the nearest keyframe and replays forward.
     * In streaming mode (no buffer), only the already-cached current-frame
     * path works; for forward/seek, call [`decode_frame_block`](Self::decode_frame_block).
     *
     * Returns a `Uint8Array` of `width × height × 4` RGBA bytes, row-major.
     */
    decode_frame(target: number): Uint8Array;
    /**
     * Decode a single container block's raw bytes (streaming mode).
     *
     * The caller is responsible for fetching the right bytes (e.g. via
     * `Content-Range: bytes=<offset>-<end>`) and passing them here. The
     * block may be either a legacy per-frame `FrameBlock` or an O.9b
     * per-GOP `GopBlock`; the on-disk GOP-block discriminator bit
     * selects the decoded path.
     *
     * Returns a `Uint8Array` whose layout is:
     *   bytes 0..4  : u32 little-endian frame count
     *   bytes 4..8  : u32 little-endian audio payload length (0 if no audio)
     *   bytes 8..8+N: raw FLAC audio bytes (N = audio payload length)
     *   bytes 8+N.. : concatenated RGBA pixels for every decoded frame
     *
     * For a `FrameBlock` the count is 1. For a `GopBlock` the count is the
     * number of frames in the GOP, allowing the caller to buffer and step
     * through individual frames without fetching a new block on every tick.
     */
    decode_frame_block(block_bytes: Uint8Array): Uint8Array;
    /**
     * Create a new decoder from a full `.zmbc` byte buffer.
     *
     * Parses the 32-byte header and the footer index (if present). Returns
     * an error if the header is malformed. The decoder starts unpositioned;
     * the first call to [`decode_frame`](Self::decode_frame) will seek to
     * the nearest keyframe and replay forward.
     *
     * For range-request streaming, use [`new_streaming`](Self::new_streaming)
     * instead — it doesn't require the full file buffer.
     */
    constructor(buffer: Uint8Array);
    /**
     * Create a streaming decoder from the 32-byte header buffer and a JS
     * array of index entries `[{offset, is_keyframe},...]`.
     *
     * Does **not** store the full `.zmbc` file — use
     * [`decode_frame_block`](Self::decode_frame_block) to feed individual
     * frame-block bytes fetched on demand via `Content-Range`.
     *
     * `decode_frame(n)` still works for the already-decoded (cached) frame,
     * but sequential forward and random seeks require the caller to fetch
     * the raw frame-block bytes and pass them to `decode_frame_block`.
     */
    static newStreaming(header_buf: Uint8Array, index_entries_js: any): ZmbcWasmDecoder;
    /**
     * BPP derived from header at construction time. Exposed so the JS side
     * doesn't need its own pixel-format→bpp mapping.
     */
    readonly bpp: number;
    /**
     * The footer index entries as a JS array of `{offset, is_keyframe}` objects,
     * or `null` if no footer index was parsed.
     */
    readonly footer_index: any;
    /**
     * Total frame count. The header's `frame_count` field is authoritative.
     * The footer index is per-GOP, so its length is the number of GOP blocks,
     * not the number of frames, and must not be used as a frame count.
     */
    readonly frame_count: number;
    /**
     * Return header metadata for canvas sizing and playback timing.
     */
    readonly header: HeaderInfo;
    /**
     * Raw FLAC audio bytes from the most recently decoded GOP block.
     * Returns an empty `Uint8Array` when no audio is available (silent
     * file, per-frame audio, or no GOP decoded yet).
     */
    readonly last_audio: Uint8Array;
    /**
     * The absolute frame number of the first frame in the GOP that
     * produced `last_audio`. The JS player uses this to compute
     * per-frame audio start offsets for correct A/V sync.
     */
    readonly last_audio_start_frame: number;
    /**
     * Metadata as a JSON string (title, author, date, description, tags,
     * pouet_id). `None` when no metadata block is present or parsing fails.
     * Parsed at construction time from the `.zmbc` metadata block.
     */
    readonly metadata_json: string | undefined;
}

/**
 * Decode a single frame (legacy O(n) API). Prefer [`ZmbcWasmDecoder`].
 * Routes through the polymorphic reader so GOP bodies land in
 * `decode_gop_atomic` and the picked slot is `frame_index % gop_frame_count`.
 */
export function decode_frame(buffer: Uint8Array, frame_index: number, bpp: number): Uint8Array;

/**
 * Decode frames starting at a specific byte offset. Routes through the
 * polymorphic reader so GOP bodies land in `decode_gop_atomic`.
 */
export function decode_range(buffer: Uint8Array, byte_offset: number, max_frames: number, bpp: number): Uint8Array;

/**
 * Initialise the decoder from a `.zmbc` byte buffer.
 *
 * Returns [`HeaderInfo`] so the caller can set up canvas dimensions,
 * playback timing, and call [`decode_frame`] per frame. The walk also
 * counts frames; that count is exposed as `HeaderInfo.frame_count` when
 * the header doesn't pre-declare one.
 *
 * Prefer [`ZmbcWasmDecoder::new`] for new code — it holds persistent
 * state for O(1) sequential decode.
 */
export function init(buffer: Uint8Array): HeaderInfo;

/**
 * Parse the footer index from the end of a `.zmbc` buffer.
 *
 * **Requires a full-file buffer** — this function reads the header flags byte
 * at offset `0x1E` and the footer trailer from the last 16 bytes.
 */
export function parse_footer_index(buffer: Uint8Array): any;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_get_headerinfo_audio_bits_per_sample: (a: number) => number;
    readonly __wbg_get_headerinfo_audio_channels: (a: number) => number;
    readonly __wbg_get_headerinfo_audio_codec: (a: number) => number;
    readonly __wbg_get_headerinfo_audio_sample_rate: (a: number) => number;
    readonly __wbg_get_headerinfo_compression: (a: number) => number;
    readonly __wbg_get_headerinfo_flags: (a: number) => number;
    readonly __wbg_get_headerinfo_frame_count: (a: number) => number;
    readonly __wbg_get_headerinfo_framerate_den: (a: number) => number;
    readonly __wbg_get_headerinfo_framerate_num: (a: number) => number;
    readonly __wbg_get_headerinfo_height: (a: number) => number;
    readonly __wbg_get_headerinfo_pixel_format: (a: number) => number;
    readonly __wbg_get_headerinfo_width: (a: number) => number;
    readonly __wbg_headerinfo_free: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_audio_bits_per_sample: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_audio_channels: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_audio_codec: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_audio_sample_rate: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_compression: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_flags: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_frame_count: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_framerate_den: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_framerate_num: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_height: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_pixel_format: (a: number, b: number) => void;
    readonly __wbg_set_headerinfo_width: (a: number, b: number) => void;
    readonly __wbg_zmbcwasmdecoder_free: (a: number, b: number) => void;
    readonly decode_frame: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly decode_range: (a: number, b: number, c: number, d: number, e: number) => [number, number, number];
    readonly init: (a: number, b: number) => [number, number, number];
    readonly parse_footer_index: (a: number, b: number) => any;
    readonly zmbcwasmdecoder_bpp: (a: number) => number;
    readonly zmbcwasmdecoder_decode_frame: (a: number, b: number) => [number, number, number];
    readonly zmbcwasmdecoder_decode_frame_block: (a: number, b: number, c: number) => [number, number, number];
    readonly zmbcwasmdecoder_footer_index: (a: number) => any;
    readonly zmbcwasmdecoder_frame_count: (a: number) => number;
    readonly zmbcwasmdecoder_header: (a: number) => number;
    readonly zmbcwasmdecoder_last_audio: (a: number) => any;
    readonly zmbcwasmdecoder_last_audio_start_frame: (a: number) => number;
    readonly zmbcwasmdecoder_metadata_json: (a: number) => [number, number];
    readonly zmbcwasmdecoder_new: (a: number, b: number) => [number, number, number];
    readonly zmbcwasmdecoder_newStreaming: (a: number, b: number, c: any) => [number, number, number];
    readonly rust_zstd_wasm_shim_calloc: (a: number, b: number) => number;
    readonly rust_zstd_wasm_shim_free: (a: number) => void;
    readonly rust_zstd_wasm_shim_malloc: (a: number) => number;
    readonly rust_zstd_wasm_shim_memcmp: (a: number, b: number, c: number) => number;
    readonly rust_zstd_wasm_shim_memcpy: (a: number, b: number, c: number) => number;
    readonly rust_zstd_wasm_shim_memmove: (a: number, b: number, c: number) => number;
    readonly rust_zstd_wasm_shim_memset: (a: number, b: number, c: number) => number;
    readonly rust_zstd_wasm_shim_qsort: (a: number, b: number, c: number, d: number) => void;
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
