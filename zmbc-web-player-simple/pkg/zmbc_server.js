/* @ts-self-types="./zmbc_server.d.ts" */

//#region exports

/**
 * Parsed self-describing header metadata returned by [`init`] and
 * [`ZmbcWasmDecoder::header`].
 */
export class HeaderInfo {
    constructor() {
        throw new Error('cannot invoke `new` directly');
    }
    static __wrap(ptr) {
        const obj = Object.create(HeaderInfo.prototype);
        obj.__wbg_ptr = ptr;
        HeaderInfoFinalization.register(obj, obj.__wbg_ptr, obj);
        return obj;
    }
    __destroy_into_raw() {
        const ptr = this.__wbg_ptr;
        this.__wbg_ptr = 0;
        HeaderInfoFinalization.unregister(this);
        return ptr;
    }
    free() {
        const ptr = this.__destroy_into_raw();
        wasm.__wbg_headerinfo_free(ptr, 0);
    }
    /**
     * @returns {number}
     */
    get audio_bits_per_sample() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_audio_bits_per_sample(this.__wbg_ptr);
        return ret;
    }
    /**
     * @returns {number}
     */
    get audio_channels() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_audio_channels(this.__wbg_ptr);
        return ret;
    }
    /**
     * @returns {number}
     */
    get audio_codec() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_audio_codec(this.__wbg_ptr);
        return ret;
    }
    /**
     * @returns {number}
     */
    get audio_sample_rate() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_audio_sample_rate(this.__wbg_ptr);
        return ret >>> 0;
    }
    /**
     * @returns {number}
     */
    get compression() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_compression(this.__wbg_ptr);
        return ret;
    }
    /**
     * @returns {number}
     */
    get flags() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_flags(this.__wbg_ptr);
        return ret;
    }
    /**
     * @returns {number}
     */
    get frame_count() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_frame_count(this.__wbg_ptr);
        return ret >>> 0;
    }
    /**
     * @returns {number}
     */
    get framerate_den() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_framerate_den(this.__wbg_ptr);
        return ret >>> 0;
    }
    /**
     * @returns {number}
     */
    get framerate_num() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_framerate_num(this.__wbg_ptr);
        return ret >>> 0;
    }
    /**
     * @returns {number}
     */
    get height() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_height(this.__wbg_ptr);
        return ret;
    }
    /**
     * @returns {number}
     */
    get pixel_format() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_pixel_format(this.__wbg_ptr);
        return ret;
    }
    /**
     * @returns {number}
     */
    get width() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.__wbg_get_headerinfo_width(this.__wbg_ptr);
        return ret;
    }
    /**
     * @param {number} arg0
     */
    set audio_bits_per_sample(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_audio_bits_per_sample(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set audio_channels(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_audio_channels(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set audio_codec(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_audio_codec(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set audio_sample_rate(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_audio_sample_rate(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set compression(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_compression(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set flags(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_flags(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set frame_count(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_frame_count(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set framerate_den(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_framerate_den(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set framerate_num(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_framerate_num(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set height(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_height(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set pixel_format(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_pixel_format(this.__wbg_ptr, arg0);
    }
    /**
     * @param {number} arg0
     */
    set width(arg0) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(arg0);
        wasm.__wbg_set_headerinfo_width(this.__wbg_ptr, arg0);
    }
}
if (Symbol.dispose) HeaderInfo.prototype[Symbol.dispose] = HeaderInfo.prototype.free;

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
    static __wrap(ptr) {
        const obj = Object.create(ZmbcWasmDecoder.prototype);
        obj.__wbg_ptr = ptr;
        ZmbcWasmDecoderFinalization.register(obj, obj.__wbg_ptr, obj);
        return obj;
    }
    __destroy_into_raw() {
        const ptr = this.__wbg_ptr;
        this.__wbg_ptr = 0;
        ZmbcWasmDecoderFinalization.unregister(this);
        return ptr;
    }
    free() {
        const ptr = this.__destroy_into_raw();
        wasm.__wbg_zmbcwasmdecoder_free(ptr, 0);
    }
    /**
     * BPP derived from header at construction time. Exposed so the JS side
     * doesn't need its own pixel-format→bpp mapping.
     * @returns {number}
     */
    get bpp() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.zmbcwasmdecoder_bpp(this.__wbg_ptr);
        return ret;
    }
    /**
     * Decode frame `target` into RGBA pixels.
     *
     * In full-file mode, this finds the nearest keyframe and replays forward.
     * In streaming mode (no buffer), only the already-cached current-frame
     * path works; for forward/seek, call [`decode_frame_block`](Self::decode_frame_block).
     *
     * Returns a `Uint8Array` of `width × height × 4` RGBA bytes, row-major.
     * @param {number} target
     * @returns {Uint8Array}
     */
    decode_frame(target) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        _assertNum(target);
        const ret = wasm.zmbcwasmdecoder_decode_frame(this.__wbg_ptr, target);
        if (ret[2]) {
            throw takeFromExternrefTable0(ret[1]);
        }
        return takeFromExternrefTable0(ret[0]);
    }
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
     *   bytes 4..end: concatenated RGBA pixels for every decoded frame
     *
     * For a `FrameBlock` the count is 1. For a `GopBlock` the count is the
     * number of frames in the GOP, allowing the caller to buffer and step
     * through individual frames without fetching a new block on every tick.
     * @param {Uint8Array} block_bytes
     * @returns {Uint8Array}
     */
    decode_frame_block(block_bytes) {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ptr0 = passArray8ToWasm0(block_bytes, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.zmbcwasmdecoder_decode_frame_block(this.__wbg_ptr, ptr0, len0);
        if (ret[2]) {
            throw takeFromExternrefTable0(ret[1]);
        }
        return takeFromExternrefTable0(ret[0]);
    }
    /**
     * The footer index entries as a JS array of `{offset, is_keyframe}` objects,
     * or `null` if no footer index was parsed.
     * @returns {any}
     */
    get footer_index() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.zmbcwasmdecoder_footer_index(this.__wbg_ptr);
        return ret;
    }
    /**
     * Total frame count. The header's `frame_count` field is authoritative
     * when present. The footer index is per-GOP, so its length is the number
     * of GOP blocks, not the number of frames; it is only used as a fallback
     * when the header does not pre-declare a frame count.
     * @returns {number}
     */
    get frame_count() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.zmbcwasmdecoder_frame_count(this.__wbg_ptr);
        return ret >>> 0;
    }
    /**
     * Return header metadata for canvas sizing and playback timing.
     * @returns {HeaderInfo}
     */
    get header() {
        if (this.__wbg_ptr == 0) throw new Error('Attempt to use a moved value');
        _assertNum(this.__wbg_ptr);
        const ret = wasm.zmbcwasmdecoder_header(this.__wbg_ptr);
        return HeaderInfo.__wrap(ret);
    }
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
     * @param {Uint8Array} buffer
     */
    constructor(buffer) {
        const ptr0 = passArray8ToWasm0(buffer, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.zmbcwasmdecoder_new(ptr0, len0);
        if (ret[2]) {
            throw takeFromExternrefTable0(ret[1]);
        }
        this.__wbg_ptr = ret[0];
        ZmbcWasmDecoderFinalization.register(this, this.__wbg_ptr, this);
        return this;
    }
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
     * @param {Uint8Array} header_buf
     * @param {any} index_entries_js
     * @returns {ZmbcWasmDecoder}
     */
    static newStreaming(header_buf, index_entries_js) {
        const ptr0 = passArray8ToWasm0(header_buf, wasm.__wbindgen_malloc);
        const len0 = WASM_VECTOR_LEN;
        const ret = wasm.zmbcwasmdecoder_newStreaming(ptr0, len0, index_entries_js);
        if (ret[2]) {
            throw takeFromExternrefTable0(ret[1]);
        }
        return ZmbcWasmDecoder.__wrap(ret[0]);
    }
}
if (Symbol.dispose) ZmbcWasmDecoder.prototype[Symbol.dispose] = ZmbcWasmDecoder.prototype.free;

/**
 * Decode a single frame (legacy O(n) API). Prefer [`ZmbcWasmDecoder`].
 * Routes through the polymorphic reader so GOP bodies land in
 * `decode_gop_atomic` and the picked slot is `frame_index % gop_frame_count`.
 * @param {Uint8Array} buffer
 * @param {number} frame_index
 * @param {number} bpp
 * @returns {Uint8Array}
 */
export function decode_frame(buffer, frame_index, bpp) {
    const ptr0 = passArray8ToWasm0(buffer, wasm.__wbindgen_malloc);
    const len0 = WASM_VECTOR_LEN;
    _assertNum(frame_index);
    _assertNum(bpp);
    const ret = wasm.decode_frame(ptr0, len0, frame_index, bpp);
    if (ret[2]) {
        throw takeFromExternrefTable0(ret[1]);
    }
    return takeFromExternrefTable0(ret[0]);
}

/**
 * Decode frames starting at a specific byte offset. Routes through the
 * polymorphic reader so GOP bodies land in `decode_gop_atomic`.
 * @param {Uint8Array} buffer
 * @param {number} byte_offset
 * @param {number} max_frames
 * @param {number} bpp
 * @returns {Uint8Array}
 */
export function decode_range(buffer, byte_offset, max_frames, bpp) {
    const ptr0 = passArray8ToWasm0(buffer, wasm.__wbindgen_malloc);
    const len0 = WASM_VECTOR_LEN;
    _assertNum(byte_offset);
    _assertNum(max_frames);
    _assertNum(bpp);
    const ret = wasm.decode_range(ptr0, len0, byte_offset, max_frames, bpp);
    if (ret[2]) {
        throw takeFromExternrefTable0(ret[1]);
    }
    return takeFromExternrefTable0(ret[0]);
}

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
 * @param {Uint8Array} buffer
 * @returns {HeaderInfo}
 */
export function init(buffer) {
    const ptr0 = passArray8ToWasm0(buffer, wasm.__wbindgen_malloc);
    const len0 = WASM_VECTOR_LEN;
    const ret = wasm.init(ptr0, len0);
    if (ret[2]) {
        throw takeFromExternrefTable0(ret[1]);
    }
    return HeaderInfo.__wrap(ret[0]);
}

/**
 * Parse the footer index from the end of a `.zmbc` buffer.
 *
 * **Requires a full-file buffer** — this function reads the header flags byte
 * at offset `0x1E` and the footer trailer from the last 16 bytes.
 * @param {Uint8Array} buffer
 * @returns {any}
 */
export function parse_footer_index(buffer) {
    const ptr0 = passArray8ToWasm0(buffer, wasm.__wbindgen_malloc);
    const len0 = WASM_VECTOR_LEN;
    const ret = wasm.parse_footer_index(ptr0, len0);
    return ret;
}

//#endregion

//#region wasm imports
function __wbg_get_imports() {
    const import0 = {
        __proto__: null,
        __wbg___wbindgen_boolean_get_fa956cfa2d1bd751: function(arg0) {
            const v = arg0;
            const ret = typeof(v) === 'boolean' ? v : undefined;
            if (!isLikeNone(ret)) {
                _assertBoolean(ret);
            }
            return isLikeNone(ret) ? 0xFFFFFF : ret ? 1 : 0;
        },
        __wbg___wbindgen_is_null_ea9085d691f535d3: function(arg0) {
            const ret = arg0 === null;
            _assertBoolean(ret);
            return ret;
        },
        __wbg___wbindgen_is_undefined_c05833b95a3cf397: function(arg0) {
            const ret = arg0 === undefined;
            _assertBoolean(ret);
            return ret;
        },
        __wbg___wbindgen_number_get_394265ed1e1b84ee: function(arg0, arg1) {
            const obj = arg1;
            const ret = typeof(obj) === 'number' ? obj : undefined;
            if (!isLikeNone(ret)) {
                _assertNum(ret);
            }
            getDataViewMemory0().setFloat64(arg0 + 8 * 1, isLikeNone(ret) ? 0 : ret, true);
            getDataViewMemory0().setInt32(arg0 + 4 * 0, !isLikeNone(ret), true);
        },
        __wbg___wbindgen_throw_344f42d3211c4765: function(arg0, arg1) {
            throw new Error(getStringFromWasm0(arg0, arg1));
        },
        __wbg_from_13e323c65fc8f464: function() { return logError(function (arg0) {
            const ret = Array.from(arg0);
            return ret;
        }, arguments); },
        __wbg_get_507a50627bffa49b: function() { return logError(function (arg0, arg1) {
            const ret = arg0[arg1 >>> 0];
            return ret;
        }, arguments); },
        __wbg_get_78f252d074a84d0b: function() { return handleError(function (arg0, arg1) {
            const ret = Reflect.get(arg0, arg1);
            return ret;
        }, arguments); },
        __wbg_length_1f0964f4a5e2c6d8: function() { return logError(function (arg0) {
            const ret = arg0.length;
            _assertNum(ret);
            return ret;
        }, arguments); },
        __wbg_length_370319915dc99107: function() { return logError(function (arg0) {
            const ret = arg0.length;
            _assertNum(ret);
            return ret;
        }, arguments); },
        __wbg_new_da52cf8fe3429cb2: function() { return logError(function () {
            const ret = new Object();
            return ret;
        }, arguments); },
        __wbg_new_with_length_e6785c33c8e4cce8: function() { return logError(function (arg0) {
            const ret = new Uint8Array(arg0 >>> 0);
            return ret;
        }, arguments); },
        __wbg_new_with_length_f8cbc3a5b9ff9368: function() { return logError(function (arg0) {
            const ret = new Array(arg0 >>> 0);
            return ret;
        }, arguments); },
        __wbg_set_4d7dd76f3dae2926: function() { return logError(function (arg0, arg1, arg2) {
            arg0.set(getArrayU8FromWasm0(arg1, arg2));
        }, arguments); },
        __wbg_set_8535240470bf2500: function() { return handleError(function (arg0, arg1, arg2) {
            const ret = Reflect.set(arg0, arg1, arg2);
            _assertBoolean(ret);
            return ret;
        }, arguments); },
        __wbg_set_8a16b38e4805b298: function() { return logError(function (arg0, arg1, arg2) {
            arg0[arg1 >>> 0] = arg2;
        }, arguments); },
        __wbindgen_cast_0000000000000001: function() { return logError(function (arg0) {
            // Cast intrinsic for `F64 -> Externref`.
            const ret = arg0;
            return ret;
        }, arguments); },
        __wbindgen_cast_0000000000000002: function() { return logError(function (arg0, arg1) {
            // Cast intrinsic for `Ref(String) -> Externref`.
            const ret = getStringFromWasm0(arg0, arg1);
            return ret;
        }, arguments); },
        __wbindgen_init_externref_table: function() {
            const table = wasm.__wbindgen_externrefs;
            const offset = table.grow(4);
            table.set(0, undefined);
            table.set(offset + 0, undefined);
            table.set(offset + 1, null);
            table.set(offset + 2, true);
            table.set(offset + 3, false);
        },
    };
    return {
        __proto__: null,
        "./zmbc_server_bg.js": import0,
    };
}


//#endregion
const HeaderInfoFinalization = (typeof FinalizationRegistry === 'undefined')
    ? { register: () => {}, unregister: () => {} }
    : new FinalizationRegistry(ptr => wasm.__wbg_headerinfo_free(ptr, 1));
const ZmbcWasmDecoderFinalization = (typeof FinalizationRegistry === 'undefined')
    ? { register: () => {}, unregister: () => {} }
    : new FinalizationRegistry(ptr => wasm.__wbg_zmbcwasmdecoder_free(ptr, 1));


//#region intrinsics
function addToExternrefTable0(obj) {
    const idx = wasm.__externref_table_alloc();
    wasm.__wbindgen_externrefs.set(idx, obj);
    return idx;
}

function _assertBoolean(n) {
    if (typeof(n) !== 'boolean') {
        throw new Error(`expected a boolean argument, found ${typeof(n)}`);
    }
}

function _assertNum(n) {
    if (typeof(n) !== 'number') throw new Error(`expected a number argument, found ${typeof(n)}`);
}

function getArrayU8FromWasm0(ptr, len) {
    ptr = ptr >>> 0;
    return getUint8ArrayMemory0().subarray(ptr / 1, ptr / 1 + len);
}

let cachedDataViewMemory0 = null;
function getDataViewMemory0() {
    if (cachedDataViewMemory0 === null || cachedDataViewMemory0.buffer.detached === true || (cachedDataViewMemory0.buffer.detached === undefined && cachedDataViewMemory0.buffer !== wasm.memory.buffer)) {
        cachedDataViewMemory0 = new DataView(wasm.memory.buffer);
    }
    return cachedDataViewMemory0;
}

function getStringFromWasm0(ptr, len) {
    return decodeText(ptr >>> 0, len);
}

let cachedUint8ArrayMemory0 = null;
function getUint8ArrayMemory0() {
    if (cachedUint8ArrayMemory0 === null || cachedUint8ArrayMemory0.byteLength === 0) {
        cachedUint8ArrayMemory0 = new Uint8Array(wasm.memory.buffer);
    }
    return cachedUint8ArrayMemory0;
}

function handleError(f, args) {
    try {
        return f.apply(this, args);
    } catch (e) {
        const idx = addToExternrefTable0(e);
        wasm.__wbindgen_exn_store(idx);
    }
}

function isLikeNone(x) {
    return x === undefined || x === null;
}

function logError(f, args) {
    try {
        return f.apply(this, args);
    } catch (e) {
        let error = (function () {
            try {
                return e instanceof Error ? `${e.message}\n\nStack:\n${e.stack}` : e.toString();
            } catch(_) {
                return "<failed to stringify thrown value>";
            }
        }());
        console.error("wasm-bindgen: imported JS function that was not marked as `catch` threw an error:", error);
        throw e;
    }
}

function passArray8ToWasm0(arg, malloc) {
    const ptr = malloc(arg.length * 1, 1) >>> 0;
    getUint8ArrayMemory0().set(arg, ptr / 1);
    WASM_VECTOR_LEN = arg.length;
    return ptr;
}

function takeFromExternrefTable0(idx) {
    const value = wasm.__wbindgen_externrefs.get(idx);
    wasm.__externref_table_dealloc(idx);
    return value;
}

let cachedTextDecoder = new TextDecoder('utf-8', { ignoreBOM: true, fatal: true });
cachedTextDecoder.decode();
const MAX_SAFARI_DECODE_BYTES = 2146435072;
let numBytesDecoded = 0;
function decodeText(ptr, len) {
    numBytesDecoded += len;
    if (numBytesDecoded >= MAX_SAFARI_DECODE_BYTES) {
        cachedTextDecoder = new TextDecoder('utf-8', { ignoreBOM: true, fatal: true });
        cachedTextDecoder.decode();
        numBytesDecoded = len;
    }
    return cachedTextDecoder.decode(getUint8ArrayMemory0().subarray(ptr, ptr + len));
}

let WASM_VECTOR_LEN = 0;


//#endregion

//#region wasm loading
let wasmModule, wasmInstance, wasm;
function __wbg_finalize_init(instance, module) {
    wasmInstance = instance;
    wasm = instance.exports;
    wasmModule = module;
    cachedDataViewMemory0 = null;
    cachedUint8ArrayMemory0 = null;
    wasm.__wbindgen_start();
    return wasm;
}

async function __wbg_load(module, imports) {
    if (typeof Response === 'function' && module instanceof Response) {
        if (typeof WebAssembly.instantiateStreaming === 'function') {
            try {
                return await WebAssembly.instantiateStreaming(module, imports);
            } catch (e) {
                const validResponse = module.ok && expectedResponseType(module.type);

                if (validResponse && module.headers.get('Content-Type') !== 'application/wasm') {
                    console.warn("`WebAssembly.instantiateStreaming` failed because your server does not serve Wasm with `application/wasm` MIME type. Falling back to `WebAssembly.instantiate` which is slower. Original error:\n", e);

                } else { throw e; }
            }
        }

        const bytes = await module.arrayBuffer();
        return await WebAssembly.instantiate(bytes, imports);
    } else {
        const instance = await WebAssembly.instantiate(module, imports);

        if (instance instanceof WebAssembly.Instance) {
            return { instance, module };
        } else {
            return instance;
        }
    }

    function expectedResponseType(type) {
        switch (type) {
            case 'basic': case 'cors': case 'default': return true;
        }
        return false;
    }
}

function initSync(module) {
    if (wasm !== undefined) return wasm;


    if (module !== undefined) {
        if (Object.getPrototypeOf(module) === Object.prototype) {
            ({module} = module)
        } else {
            console.warn('using deprecated parameters for `initSync()`; pass a single object instead')
        }
    }

    const imports = __wbg_get_imports();
    if (!(module instanceof WebAssembly.Module)) {
        module = new WebAssembly.Module(module);
    }
    const instance = new WebAssembly.Instance(module, imports);
    return __wbg_finalize_init(instance, module);
}

async function __wbg_init(module_or_path) {
    if (wasm !== undefined) return wasm;


    if (module_or_path !== undefined) {
        if (Object.getPrototypeOf(module_or_path) === Object.prototype) {
            ({module_or_path} = module_or_path)
        } else {
            console.warn('using deprecated parameters for the initialization function; pass a single object instead')
        }
    }

    if (module_or_path === undefined) {
        module_or_path = new URL('zmbc_server_bg.wasm', import.meta.url);
    }
    const imports = __wbg_get_imports();

    if (typeof module_or_path === 'string' || (typeof Request === 'function' && module_or_path instanceof Request) || (typeof URL === 'function' && module_or_path instanceof URL)) {
        module_or_path = fetch(module_or_path);
    }

    const { instance, module } = await __wbg_load(await module_or_path, imports);

    return __wbg_finalize_init(instance, module);
}

export { initSync, __wbg_init as default };
//#endregion
export { wasm as __wasm }
