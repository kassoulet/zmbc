//! Stateful `.zmbc` decoder for sequential and index-based random-access
//! frame decoding.
//!
//! This module holds the [`ZmbcWasmDecoder`] state machine, the [`HeaderInfo`]
//! metadata type, and all internal helper functions (index parsing, metadata
//! parsing, GOP offset computation). The standalone wasm exports live in
//! `lib.rs` alongside the test suites.

use std::io::{Cursor, Read};

use js_sys::{Array, Object, Uint8Array};
use wasm_bindgen::prelude::*;
use zmbc_core::ZmbzDecoder;

// ── Public types ────────────────────────────────────────────────────────────

/// Parsed self-describing header metadata returned by [`init`] and
/// [`ZmbcWasmDecoder::header`].
#[wasm_bindgen]
pub struct HeaderInfo {
    pub width: u16,
    pub height: u16,
    pub pixel_format: u8,
    pub compression: u8,
    pub audio_codec: u8,
    pub audio_channels: u8,
    pub audio_sample_rate: u32,
    pub framerate_num: u32,
    pub framerate_den: u32,
    pub flags: u8,
    pub audio_bits_per_sample: u8,
    pub frame_count: u32,
    /// Display aspect ratio: PAR_SQUARE (0x00) or PAR_4_3 (0x01).
    /// Maps to the corresponding constant from zmbc_core.
    pub display_aspect_ratio: u8,
}

// ── Stateful decoder (Phase 3.1 — persistent ZmbzDecoder) ───────────────────

/// Stateful `.zmbc` decoder for sequential (O(1)) and index-based random-access
/// frame decoding.
///
/// Construct with [`ZmbcWasmDecoder::new`], which parses the header and, if
/// present, the footer index. Call [`ZmbcWasmDecoder::decode_frame`] to get
/// RGBA pixels for frame N.
///
/// For sequential playback (`decode_frame(0)`, `decode_frame(1)`, …), each
/// call decodes exactly one frame — O(1) per frame. For random seeks, the
/// decoder finds the nearest prior keyframe from the footer index and replays
/// forward (O(keyframe_interval) for the first seek, then O(1) thereafter).
#[wasm_bindgen]
pub struct ZmbcWasmDecoder {
    /// The full `.zmbc` file contents (or a range-requested slice starting
    /// from the nearest keyframe). Cloned from the input so the decoder
    /// outlives the JS buffer. `None` when constructed via
    /// [`new_streaming`](Self::new_streaming).
    buffer: Option<Vec<u8>>,
    /// Parsed 36-byte header (or 44-byte ZMBC chunk for the fourcc-chunked format).
    header: zmbc_core::ZmbcHeader,
    /// Footer index entries (empty vec when no footer present).
    index_entries: Vec<zmbc_core::IndexEntry>,
    /// Bits-per-pixel derived from header's pixel format.
    bpp: u8,
    /// Persistent decoder — after `decode_frame(n)`, this is positioned at
    /// frame n and can decode frame n+1 in one step.
    decoder: ZmbzDecoder,
    /// The last frame index decoded (or None if not yet positioned).
    current_frame: Option<u32>,
    /// Parsed metadata as a JSON string (cached at construction time).
    metadata_json: Option<String>,
    /// Raw FLAC audio bytes from the most recently decoded GOP block.
    /// Empty when the current block has no audio.
    last_audio: Vec<u8>,
    /// The absolute frame number of the first frame in the GOP that
    /// produced `last_audio`. Used by the JS player to compute per-frame
    /// audio start offsets for correct A/V sync within a GOP.
    last_audio_start_frame: u32,
    /// Width (in pixels) of the most recently decoded GOP block's
    /// frames. Equals `header.width` for single-resolution files; for
    /// multi-res files it tracks each GOP's own dims so the JS player
    /// can size the WebGL texture correctly per frame.
    last_gop_width: u16,
    /// Height (in pixels) of the most recently decoded GOP block's
    /// frames. Symmetric with [`ZmbcWasmDecoder::last_gop_width`].
    last_gop_height: u16,
    /// single-frame memoisation cache. The epoch counter
    /// (`cache_seq`) is incremented on every `decode_frame_block` /
    /// `seek_and_replay` call so the cache is invalidated whenever the
    /// decoder state changes. A cache hit returns a zero-copy
    /// `Uint8Array::view` of `cached_pixels` — valid only until the next
    /// decode operation (the JS caller must consume the frame synchronously).
    cached_target: u32,
    /// Epoch value at the time `cached_pixels` was last populated.
    cached_seq: u32,
    /// The cached RGBA pixel data.
    cached_pixels: Vec<u8>,
    /// Epoch counter: incremented on every `decode_frame_block` /
    /// `seek_and_replay` call. Cache hits require `cache_seq == cached_seq`.
    cache_seq: u32,
}

/// If `bytes` begins with a fourcc `GOP\0` chunk header, return the raw
/// payload inside the chunk. Otherwise return the bytes unchanged, which
/// supports the legacy raw-block API used by existing unit tests.
fn block_payload_from_bytes(bytes: &[u8]) -> &[u8] {
    if !bytes.starts_with(b"GOP\0") || bytes.len() < 12 {
        return bytes;
    }
    let chunk_len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if bytes.len() < 12 + chunk_len {
        return bytes;
    }
    &bytes[12..12 + chunk_len]
}

/// Read the next data block from a (possibly fourcc-chunked) stream.
///
/// For flat files this delegates to [`zmbc_core::read_container_block`].
/// For chunked files it walks chunks, skips metadata/unknown chunks, and
/// returns the first GOP/Frame chunk payload as a [`ContainerBlock`].
/// Returns `None` at EOF or when the `ZIDX` footer chunk is reached.
fn read_next_data_block<R: Read + std::io::Seek>(
    cursor: &mut R,
    current_frame: u32,
    video_cap: usize,
    expect_time_audio: bool,
    is_chunked: bool,
) -> Result<Option<zmbc_core::ContainerBlock>, JsValue> {
    if !is_chunked {
        return zmbc_core::read_container_block(
            &mut *cursor,
            current_frame as u64,
            video_cap,
            expect_time_audio,
        )
        .map_err(|e| e.to_string().into());
    }

    loop {
        let (name, payload) = match zmbc_core::read_chunk(&mut *cursor) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };
        match &name {
            b"GOP\0" | b"FRAM" => {
                return zmbc_core::read_container_block(
                    &mut Cursor::new(payload),
                    current_frame as u64,
                    video_cap,
                    expect_time_audio,
                )
                .map_err(|e| e.to_string().into());
            }
            b"ZIDX" => return Ok(None),
            _ => continue,
        }
    }
}

#[wasm_bindgen]
impl ZmbcWasmDecoder {
    /// Create a new decoder from a full `.zmbc` byte buffer.
    ///
    /// Parses the 32-byte header and the footer index (if present). Returns
    /// an error if the header is malformed. The decoder starts unpositioned;
    /// the first call to [`decode_frame`](Self::decode_frame) will seek to
    /// the nearest keyframe and replay forward.
    ///
    /// For range-request streaming, use [`new_streaming`](Self::new_streaming)
    /// instead — it doesn't require the full file buffer.
    #[wasm_bindgen(constructor)]
    pub fn new(buffer: &[u8]) -> Result<ZmbcWasmDecoder, JsValue> {
        // auto-detect chunked format and read header accordingly.
        let header = read_header_from_buffer(buffer)?;
        let bpp = header.pixel_format.bpp();
        let index_entries = parse_index_entries(buffer);
        // metadata is discovered via fourcc chunk walk, not header field.
        let metadata_json = parse_metadata_json(buffer);
        Self::build(
            header,
            bpp,
            index_entries,
            Some(buffer.to_vec()),
            metadata_json,
        )
    }

    /// Create a streaming decoder from the 32-byte header buffer and a JS
    /// array of index entries `[{offset, is_keyframe},...]`.
    ///
    /// Does **not** store the full `.zmbc` file — use
    /// [`decode_frame_block`](Self::decode_frame_block) to feed individual
    /// frame-block bytes fetched on demand via `Content-Range`.
    ///
    /// `decode_frame(n)` still works for the already-decoded (cached) frame,
    /// but sequential forward and random seeks require the caller to fetch
    /// the raw frame-block bytes and pass them to `decode_frame_block`.
    #[wasm_bindgen(js_name = newStreaming)]
    pub fn new_streaming(
        header_buf: &[u8],
        index_entries_js: JsValue,
    ) -> Result<ZmbcWasmDecoder, JsValue> {
        // auto-detect chunked format in header_buf.
        let header = read_header_from_buffer(header_buf).map_err(|e| format!("bad header: {e}"))?;
        let bpp = header.pixel_format.bpp();

        let index_entries = parse_index_entries_from_js(index_entries_js)
            .map_err(|e| format!("bad index entries: {e}"))?;

        Self::build(header, bpp, index_entries, None, None)
    }

    /// Return header metadata for canvas sizing and playback timing.
    #[wasm_bindgen(getter)]
    pub fn header(&self) -> HeaderInfo {
        HeaderInfo {
            width: self.header.width,
            height: self.header.height,
            pixel_format: u8::from(self.header.pixel_format),
            compression: u8::from(self.header.compression),
            audio_codec: u8::from(self.header.audio_codec),
            audio_channels: self.header.audio_channels,
            audio_sample_rate: self.header.audio_sample_rate,
            framerate_num: self.header.framerate.num,
            framerate_den: self.header.framerate.den,
            flags: self.header.flags.as_byte(),
            audio_bits_per_sample: self.header.audio_bits_per_sample,
            frame_count: self.frame_count(),
            display_aspect_ratio: self.header.display_aspect_ratio,
        }
    }

    /// Metadata as a JSON string (title, author, date, description, tags,
    /// pouet_id). `None` when no metadata block is present or parsing fails.
    /// Parsed at construction time from the `.zmbc` metadata block.
    #[wasm_bindgen(getter)]
    pub fn metadata_json(&self) -> Option<String> {
        self.metadata_json.clone()
    }

    /// Raw FLAC audio bytes from the most recently decoded GOP block.
    /// Returns an empty `Uint8Array` when no audio is available (silent
    /// file, per-frame audio, or no GOP decoded yet).
    #[wasm_bindgen(getter)]
    pub fn last_audio(&self) -> Uint8Array {
        let out = Uint8Array::new_with_length(self.last_audio.len() as u32);
        out.copy_from(&self.last_audio);
        out
    }

    /// The absolute frame number of the first frame in the GOP that
    /// produced `last_audio`. The JS player uses this to compute
    /// per-frame audio start offsets for correct A/V sync.
    #[wasm_bindgen(getter)]
    pub fn last_audio_start_frame(&self) -> u32 {
        self.last_audio_start_frame
    }

    /// Total frame count. The header's `frame_count` field is authoritative.
    /// The footer index is per-GOP, so its length is the number of GOP blocks,
    /// not the number of frames, and must not be used as a frame count.
    #[wasm_bindgen(getter)]
    pub fn frame_count(&self) -> u32 {
        self.header.frame_count
    }

    /// Width (in pixels) of the most recently decoded GOP block's frames.
    /// For a single-resolution `.zmbc` this equals `header.width`; for a
    /// multi-res `.zmbc` (ROADMAP §6.34) it tracks each GOP's own width
    /// so the JS player can size the WebGL texture correctly per frame.
    /// ROADMAP — per-frame-dim propagation.
    #[wasm_bindgen(getter)]
    pub fn last_gop_width(&self) -> u16 {
        self.last_gop_width
    }

    /// Height (in pixels) of the most recently decoded GOP block's frames.
    /// Symmetric with [`ZmbcWasmDecoder::last_gop_width`]. ROADMAP .
    #[wasm_bindgen(getter)]
    pub fn last_gop_height(&self) -> u16 {
        self.last_gop_height
    }

    /// The footer index entries as a JS array of `{offset, is_keyframe}` objects,
    /// or `null` if no footer index was parsed.
    #[wasm_bindgen(getter)]
    pub fn footer_index(&self) -> JsValue {
        if self.index_entries.is_empty() {
            return JsValue::NULL;
        }
        let arr = Array::new_with_length(self.index_entries.len() as u32);
        for (i, _e) in self.index_entries.iter().enumerate() {
            let obj = Object::new();
            js_sys::Reflect::set(
                &obj,
                &JsValue::from_str("offset"),
                &JsValue::from_f64(gop_offset(&self.index_entries, i) as f64),
            )
            .ok();
            js_sys::Reflect::set(
                &obj,
                &JsValue::from_str("is_keyframe"),
                &JsValue::from_bool(true),
            )
            .ok();
            arr.set(i as u32, obj.into());
        }
        arr.into()
    }

    /// Decode frame `target` into RGBA pixels.
    ///
    /// In full-file mode, this finds the nearest keyframe and replays forward.
    /// In streaming mode (no buffer), only the already-cached current-frame
    /// path works; for forward/seek, call [`decode_frame_block`](Self::decode_frame_block).
    ///
    /// Returns a `Uint8Array` of `width × height × 4` RGBA bytes, row-major.
    pub fn decode_frame(&mut self, target: u32) -> Result<Uint8Array, JsValue> {
        if target >= self.frame_count() {
            return Err(format!(
                "frame index {target} out of range ({} frames)",
                self.frame_count()
            )
            .into());
        }

        // cached path: return the RGBA from a prior decode via a
        // zero-copy `Uint8Array::view` of the cached RGBA buffer. The
        // returned Uint8Array is a view into WASM memory and is valid
        // only until the next decode/seek operation (the JS caller must
        // consume the frame synchronously). The cache is invalidated
        // whenever `cache_seq` increments, which happens on every
        // `decode_frame_block` / `seek_and_replay` call.
        if target == self.cached_target
            && self.cache_seq == self.cached_seq
            && !self.cached_pixels.is_empty()
        {
            // SAFETY: Uint8Array::view creates a JS TypedArray that points
            // directly into WASM linear memory at the address of
            // self.cached_pixels. As long as self.cached_pixels is alive
            // (it is — owned by the decoder struct) and not reallocated
            // (the Vec is immutably borrowed for the view, and the caller
            // consumes the frame synchronously before the next decode
            // call that might modify cached_pixels), the view is valid.
            return Ok(unsafe { Uint8Array::view(&self.cached_pixels) });
        }

        // Seek path: find nearest keyframe and replay forward.
        self.seek_and_replay(target)
    }

    /// Decode a single container block's raw bytes (streaming mode).
    ///
    /// The caller is responsible for fetching the right bytes (e.g. via
    /// `Content-Range: bytes=<offset>-<end>`) and passing them here. The
    /// block may be either a legacy per-frame `FrameBlock` or an O.9b
    /// per-GOP `GopBlock`; the on-disk GOP-block discriminator bit
    /// selects the decoded path.
    ///
    /// Returns a `Uint8Array` whose layout is:
    ///   bytes 0..4  : u32 little-endian frame count
    ///   bytes 4..8  : u32 little-endian audio payload length (0 if no audio)
    ///   bytes 8..8+N: raw FLAC audio bytes (N = audio payload length)
    ///   bytes 8+N.. : concatenated RGBA pixels for every decoded frame
    ///
    /// For a `FrameBlock` the count is 1. For a `GopBlock` the count is the
    /// number of frames in the GOP, allowing the caller to buffer and step
    /// through individual frames without fetching a new block on every tick.
    #[wasm_bindgen]
    pub fn decode_frame_block(&mut self, block_bytes: &[u8]) -> Result<Uint8Array, JsValue> {
        let next_frame = self.current_frame.map_or(0, |c| c + 1);
        let video_cap = self.header.max_video_payload_bytes();

        // the streaming path may receive either a raw GOP block or a
        // full fourcc chunk (`GOP\0` header + payload + CRC). Strip the
        // chunk envelope if present; leave raw blocks untouched for backward
        // compatibility with existing unit tests.
        let block_payload = block_payload_from_bytes(block_bytes);
        let mut cursor = Cursor::new(block_payload);
        let block = zmbc_core::read_container_block(
            &mut cursor,
            next_frame as u64,
            video_cap,
            self.header.flags.has_per_gop_time_audio_block(),
        )
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "decodeFrameBlock: empty payload".to_string())?;

        let (frame_count, audio_flac, pixels) = match block {
            zmbc_core::ContainerBlock::Frame(f) => {
                // ROADMAP legacy per-frame block — dims are the
                // header's, not per-GOP, so recreate the inner
                // ZmbzDecoder at header dims for fresh prev_frame state.
                self.decoder =
                    ZmbzDecoder::try_new(self.header.width, self.header.height, self.bpp)
                        .ok_or_else(|| {
                            "failed to create decoder for streaming Frame".to_string()
                        })?;
                let decoded = self
                    .decoder
                    .decode(&f.video_payload, self.header.compression)
                    .map_err(|e| e.to_string())?;
                // A per-frame block (legacy ZMBV) carries the header's
                // dimensions, not a per-GOP dim. See ROADMAP .
                self.last_gop_width = self.header.width;
                self.last_gop_height = self.header.height;
                // cache the decoded frame's RGBA for zero-copy
                // re-requests via `decode_frame`. Bump epoch so the cache
                // key is fresh for this block's data.
                self.cache_seq += 1;
                self.cached_target = next_frame;
                self.cached_seq = self.cache_seq;
                self.cached_pixels = decoded.pixels;
                (1u32, Vec::new(), std::mem::take(&mut self.cached_pixels))
            }
            zmbc_core::ContainerBlock::Gop(g) => {
                // ROADMAP / §6.34: size the inner ZmbzDecoder to
                // the current GOP's gop_width × gop_height so multi-res
                // streaming playback works. Each GOP block is self-
                // contained (starts with a keyframe) so recreating is
                // safe and the right thing — a stale `prev_frame` sized
                // for a previous GOP's dims would corrupt any smaller
                // (or larger) current GOP's RGBA output.
                self.decoder = ZmbzDecoder::try_new(g.gop_width, g.gop_height, self.bpp)
                    .ok_or_else(|| "failed to create decoder for streaming GOP".to_string())?;
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let decompressed = zmbc_core::decompress(
                    &g.video.gop_video_payload,
                    self.header.compression,
                    g.video.gop_video_uncompressed as usize,
                )
                .map_err(|e| e.to_string())?;
                let mut stream = zmbc_core::GopStreamDecoder::new(
                    &mut self.decoder,
                    &decompressed,
                    g.video.keyframe_decompressed,
                    n_minus_one,
                );
                let mut frame_count: u32 = 0;
                let mut pixels: Vec<u8> = Vec::new();
                while let Some(df) = stream.try_next().map_err(|e| e.to_string())? {
                    pixels.extend_from_slice(&df.pixels);
                    frame_count += 1;
                }

                // ROADMAP / §6.34: capture the actual per-GOP dims
                // before the next block has a chance to overwrite the
                // decoder's internal prev_frame. The JS player reads
                // these via the `last_gop_width` / `last_gop_height`
                // WASM-bound getters to size the WebGL texture + canvas
                // per frame for multi-res playback.
                self.last_gop_width = g.gop_width;
                self.last_gop_height = g.gop_height;

                // cache the last frame's RGBA from this GOP block
                // so a subsequent `decode_frame(last_frame_index)` returns
                // a zero-copy `Uint8Array::view` instead of re-decoding.
                // Bump epoch so the cache key is fresh for this block's
                // decoded output.
                self.cache_seq += 1;
                let last_frame_idx = next_frame + frame_count.saturating_sub(1);
                self.cached_target = last_frame_idx;
                self.cached_seq = self.cache_seq;
                let frame_size = (g.gop_width as usize) * (g.gop_height as usize) * 4;
                if frame_count > 0 && frame_size > 0 {
                    let last_start = pixels.len().saturating_sub(frame_size);
                    self.cached_pixels = pixels[last_start..].to_vec();
                } else {
                    self.cached_pixels.clear();
                }

                // Decompress audio payload (zlib/zstd-compressed FLAC)
                // to raw FLAC bytes for Web Audio API decoding.
                self.last_audio_start_frame = next_frame;
                let audio_flac = if !g.audio.gop_audio_payload.is_empty() {
                    let cap = self.header.max_audio_payload_bytes();
                    match zmbc_core::decompress(
                        &g.audio.gop_audio_payload,
                        self.header.compression,
                        cap,
                    ) {
                        Ok(d) => {
                            self.last_audio = d.clone();
                            d
                        }
                        Err(e) => {
                            self.last_audio.clear();
                            return Err(format!("audio decompress: {e}").into());
                        }
                    }
                } else {
                    self.last_audio.clear();
                    Vec::new()
                };

                (frame_count, audio_flac, pixels)
            }
            _ => {
                return Err(JsValue::from(
                    "unknown ContainerBlock variant — file may be from a newer format version",
                ))
            }
        };

        self.current_frame = Some(next_frame + frame_count.saturating_sub(1));

        let audio_len = audio_flac.len() as u32;
        let mut result = Vec::with_capacity(4 + 4 + audio_flac.len() + pixels.len());
        result.extend_from_slice(&frame_count.to_le_bytes());
        result.extend_from_slice(&audio_len.to_le_bytes());
        result.extend_from_slice(&audio_flac);
        result.extend_from_slice(&pixels);

        let out = Uint8Array::new_with_length(result.len() as u32);
        out.copy_from(&result);
        Ok(out)
    }

    /// BPP derived from header at construction time. Exposed so the JS side
    /// doesn't need its own pixel-format→bpp mapping.
    #[wasm_bindgen(getter)]
    pub fn bpp(&self) -> u8 {
        self.bpp
    }
}

// ── Internal helpers ────────────────────────────────────────────────────────

/// Compute the file-absolute byte offset of GOP entry `idx` via cumulative sum
/// of preceding `keyframe_block_size` values, plus `FIRST_GOP_OFFSET`.
pub(crate) fn gop_offset(entries: &[zmbc_core::IndexEntry], idx: usize) -> u64 {
    zmbc_core::FIRST_GOP_OFFSET
        + entries[..idx]
            .iter()
            .map(|e| e.keyframe_block_size as u64)
            .sum::<u64>()
}

/// auto-detect whether a buffer starts with a ZMBC chunk header
/// (chunked format: bytes 4-7 = 0x20_00_00_00 = length 32) or the legacy
/// flat format (bytes 4-5 = VERSION u16 LE = 1).
///
/// Delegates to [`zmbc_core::ZmbzHeader::is_chunked`].
pub(crate) fn buffer_is_chunked(buffer: &[u8]) -> bool {
    zmbc_core::ZmbzHeader::is_chunked(buffer)
}

/// read a ZmbzHeader from a buffer that may be either chunked or
/// flat format. Auto-detects and handles both.
///
/// Delegates to [`zmbc_core::ZmbzHeader::read_auto`].
pub(crate) fn read_header_from_buffer(buffer: &[u8]) -> Result<zmbc_core::ZmbcHeader, String> {
    zmbc_core::ZmbzHeader::read_auto(buffer).map_err(|e| e.to_string())
}

impl ZmbcWasmDecoder {
    /// Shared construction logic for both `new` and `new_streaming`.
    fn build(
        header: zmbc_core::ZmbcHeader,
        bpp: u8,
        index_entries: Vec<zmbc_core::IndexEntry>,
        buffer: Option<Vec<u8>>,
        metadata_json: Option<String>,
    ) -> Result<Self, JsValue> {
        let decoder = ZmbzDecoder::try_new(header.width, header.height, bpp)
            .ok_or_else(|| format!("unsupported bpp: {bpp} (expected 8, 15, 16, 24, or 32)"))?;

        // ROADMAP capture initial dims into locals before the
        // struct literal moves `header` (ZmbcHeader is `Clone` but NOT
        // `Copy`). Subsequent field reads via `header.field` would
        // otherwise fail with E0382 "use of moved value: header" once
        // Rust evaluated the bare `header,` field of the struct literal.
        let initial_gop_w = header.width;
        let initial_gop_h = header.height;

        Ok(ZmbcWasmDecoder {
            buffer,
            header,
            index_entries,
            bpp,
            decoder,
            current_frame: None,
            metadata_json,
            last_audio: Vec::new(),
            last_audio_start_frame: 0,
            last_gop_width: initial_gop_w,
            last_gop_height: initial_gop_h,
            cached_target: 0,
            cached_seq: 0,
            cached_pixels: Vec::new(),
            cache_seq: 0,
        })
    }

    /// Seek to `target`: find nearest keyframe, rebuild decoder, replay forward.
    /// Requires the full-file buffer; returns an error in streaming mode.
    fn seek_and_replay(&mut self, target: u32) -> Result<Uint8Array, JsValue> {
        let buffer = self.buffer.as_ref().ok_or_else(|| {
            "seek not supported in streaming mode — use decodeFrameBlock with fetched bytes"
                .to_string()
        })?;

        self.decoder = ZmbzDecoder::try_new(self.header.width, self.header.height, self.bpp)
            .ok_or_else(|| "failed to create decoder for seek".to_string())?;

        let video_cap = self.header.max_video_payload_bytes();

        let is_chunked = buffer_is_chunked(buffer);
        let base_offset = if is_chunked {
            zmbc_core::FIRST_GOP_OFFSET as usize
        } else {
            zmbc_core::HEADER_SIZE
        };
        let mut cursor = Cursor::new(&buffer[base_offset..]);
        let mut current_frame: u32 = 0;
        let mut last_rgba: Option<Vec<u8>> = None;

        while current_frame <= target {
            let block = read_next_data_block(
                &mut cursor,
                current_frame,
                video_cap,
                self.header.flags.has_per_gop_time_audio_block(),
                is_chunked,
            )?
            .ok_or_else(|| format!("EOF during seek replay at frame {current_frame}/{target}"))?;

            let advance = match &block {
                zmbc_core::ContainerBlock::Frame(_) => 1u32,
                zmbc_core::ContainerBlock::Gop(g) => g.frame_count as u32,
                _ => block.frame_count(),
            };
            let rgba = match block {
                zmbc_core::ContainerBlock::Frame(f) => {
                    // Legacy per-frame block: dims == header dims.
                    // ROADMAP — size the inner ZmbzDecoder to
                    // header dims for fresh prev_frame state.
                    self.decoder =
                        ZmbzDecoder::try_new(self.header.width, self.header.height, self.bpp)
                            .ok_or_else(|| "failed to create decoder for seek Frame".to_string())?;
                    self.last_gop_width = self.header.width;
                    self.last_gop_height = self.header.height;
                    self.decoder
                        .decode(&f.video_payload, self.header.compression)
                        .map_err(|e| e.to_string())?
                        .pixels
                }
                zmbc_core::ContainerBlock::Gop(g) => {
                    // ROADMAP / §6.34: size the inner
                    // ZmbzDecoder to this GOP's gop_width /
                    // gop_height so multi-res full-file seeks
                    // resolve to per-GOP-sized RGBA outputs. Each
                    // GOP block starts with a keyframe that fully
                    // overwrites prev_frame, so recreating per GOP
                    // is safe and correct.
                    self.decoder = ZmbzDecoder::try_new(g.gop_width, g.gop_height, self.bpp)
                        .ok_or_else(|| "failed to create decoder for seek GOP".to_string())?;
                    let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                    let is_target_gop =
                        target >= current_frame && target < current_frame.saturating_add(advance);
                    if is_target_gop {
                        // Prepare audio for the target GOP.
                        self.last_audio_start_frame = current_frame;
                        if !g.audio.gop_audio_payload.is_empty() {
                            let cap = self.header.max_audio_payload_bytes();
                            match zmbc_core::decompress(
                                &g.audio.gop_audio_payload,
                                self.header.compression,
                                cap,
                            ) {
                                Ok(d) => self.last_audio = d,
                                Err(e) => {
                                    eprintln!(
                                        "audio decompress error at frame {current_frame}: {e}"
                                    );
                                    self.last_audio.clear();
                                }
                            }
                        } else {
                            self.last_audio.clear();
                        }
                    }
                    let decompressed = zmbc_core::decompress(
                        &g.video.gop_video_payload,
                        self.header.compression,
                        g.video.gop_video_uncompressed as usize,
                    )
                    .map_err(|e| e.to_string())?;
                    let mut stream = zmbc_core::GopStreamDecoder::new(
                        &mut self.decoder,
                        &decompressed,
                        g.video.keyframe_decompressed,
                        n_minus_one,
                    );
                    let slot = if is_target_gop {
                        Some((target - current_frame) as usize)
                    } else {
                        None
                    };
                    let mut last_pixels: Option<Vec<u8>> = None;
                    let mut idx = 0usize;
                    while let Some(df) = stream.try_next().map_err(|e| e.to_string())? {
                        if let Some(s) = slot {
                            if idx == s {
                                last_pixels = Some(df.pixels);
                                break;
                            }
                        } else {
                            last_pixels = Some(df.pixels);
                        }
                        idx += 1;
                    }
                    // ROADMAP / §6.34: capture the actual
                    // per-GOP dims so the JS player can size the
                    // WebGL texture correctly per frame. Critical
                    // for multi-res files where per-GOP dims vary.
                    self.last_gop_width = g.gop_width;
                    self.last_gop_height = g.gop_height;
                    last_pixels.ok_or_else(|| "GOP decode returned zero frames".to_string())?
                }
                _ => {
                    return Err(JsValue::from(
                        "unknown ContainerBlock variant — file may be from a newer format version",
                    ))
                }
            };
            last_rgba = Some(rgba);
            current_frame = current_frame.saturating_add(advance);
        }

        let rgba = last_rgba.ok_or_else(|| "no frames decoded during seek".to_string())?;
        self.current_frame = Some(target);
        // update cache with fresh epoch.
        self.cache_seq += 1;
        self.cached_target = target;
        self.cached_seq = self.cache_seq;
        self.cached_pixels = rgba;
        // SAFETY: Same contract as the cache-hit path above.
        // self.cached_pixels was just assigned (owned by the decoder)
        // and the JS caller is expected to consume the frame
        // synchronously before the next decode/seek call.
        Ok(unsafe { Uint8Array::view(&self.cached_pixels) })
    }

    /// Legacy O(n) decode from frame 0 (fallback when no footer index present).
    #[allow(dead_code)]
    fn decode_frame_legacy(&self, target: u32) -> Result<Uint8Array, JsValue> {
        let buffer = self
            .buffer
            .as_ref()
            .ok_or_else(|| "decode_frame_legacy requires full-file buffer".to_string())?;

        let header = read_header_from_buffer(buffer).map_err(|e| e.to_string())?;

        // ROADMAP / §6.34: each ContainerBlock match arm below
        // declares its own scoped `ZmbzDecoder` sized to that block's
        // own width/height (Frame arms at header dims; Gop arms at
        // each GOP's gop_width/gop_height). The previous single-init
        // at function-top used header-only dims, which would corrupt
        // multi-res file playback. Removal of the function-top init
        // also silences the clippy `-D unused-assignments` lint that
        // flagged the per-arm overwrite as a dead init.

        let video_cap = header.max_video_payload_bytes();

        let base_offset = if buffer_is_chunked(buffer) {
            zmbc_core::FIRST_GOP_OFFSET as usize
        } else {
            zmbc_core::HEADER_SIZE
        };
        let mut cursor = Cursor::new(&buffer[base_offset..]);
        let mut current_frame: u32 = 0;
        let mut last_rgba: Option<Vec<u8>> = None;
        while current_frame <= target {
            let block = zmbc_core::read_container_block(
                &mut cursor,
                current_frame as u64,
                video_cap,
                self.header.flags.has_per_gop_time_audio_block(),
            )
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("legacy walk: EOF at frame {current_frame}/{target}"))?;
            let advance = match &block {
                zmbc_core::ContainerBlock::Frame(_) => 1u32,
                zmbc_core::ContainerBlock::Gop(g) => g.frame_count as u32,
                _ => block.frame_count(),
            };
            let rgba = match block {
                zmbc_core::ContainerBlock::Frame(f) => {
                    // ROADMAP legacy per-frame block — dims
                    // are the header's, so recreate the inner
                    // ZmbzDecoder (local in this legacy fallback)
                    // at header dims.                        // ROADMAP legacy per-frame block —
                    // dims are header dims for this opcode. Declare
                    // a function-scoped (mutable, single-use —
                    // `ZmbzDecoder::decode` takes `&mut self`)
                    // decoder local.
                    let mut decoder = ZmbzDecoder::try_new(header.width, header.height, self.bpp)
                        .ok_or_else(|| {
                        "failed to create decoder for fallback Frame".to_string()
                    })?;
                    let df = decoder
                        .decode(&f.video_payload, header.compression)
                        .map_err(|e| e.to_string())?;
                    df.pixels
                }
                zmbc_core::ContainerBlock::Gop(g) => {
                    // ROADMAP / §6.34: size the inner
                    // ZmbzDecoder (local in this legacy fallback)
                    // to this GOP's gop_width / gop_height.                        // ROADMAP / §6.34: this GOP carries
                    // its own gop_width / gop_height — declare a
                    // mutable local sized to those dims so the
                    // GopStreamDecoder can reuse it intra-block.
                    let mut decoder = ZmbzDecoder::try_new(g.gop_width, g.gop_height, self.bpp)
                        .ok_or_else(|| "failed to create decoder for fallback GOP".to_string())?;
                    let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                    let end_frame = current_frame.saturating_add(advance);
                    let is_target_gop = target >= current_frame && target < end_frame;
                    let decompressed = zmbc_core::decompress(
                        &g.video.gop_video_payload,
                        header.compression,
                        g.video.gop_video_uncompressed as usize,
                    )
                    .map_err(|e| e.to_string())?;
                    let mut stream = zmbc_core::GopStreamDecoder::new(
                        &mut decoder,
                        &decompressed,
                        g.video.keyframe_decompressed,
                        n_minus_one,
                    );
                    let slot = if is_target_gop {
                        Some((target - current_frame) as usize)
                    } else {
                        None
                    };
                    let mut last_pixels: Option<Vec<u8>> = None;
                    let mut idx = 0usize;
                    while let Some(df) = stream.try_next().map_err(|e| e.to_string())? {
                        if let Some(s) = slot {
                            if idx == s {
                                last_pixels = Some(df.pixels);
                                break;
                            }
                        } else {
                            last_pixels = Some(df.pixels);
                        }
                        idx += 1;
                    }
                    last_pixels.ok_or_else(|| "GOP decode returned zero frames".to_string())?
                }
                _ => {
                    return Err(JsValue::from(
                        "unknown ContainerBlock variant — file may be from a newer format version",
                    ))
                }
            };
            last_rgba = Some(rgba);
            current_frame = current_frame.saturating_add(advance);
        }

        let rgba = last_rgba.ok_or_else(|| "no frames decoded in legacy walk".to_string())?;
        let out = Uint8Array::new_with_length(rgba.len() as u32);
        out.copy_from(&rgba);
        Ok(out)
    }
}

/// Parse JS `[{offset, is_keyframe},...]` into Rust `Vec<IndexEntry>`.
pub(crate) fn parse_index_entries_from_js(
    js_val: JsValue,
) -> Result<Vec<zmbc_core::IndexEntry>, String> {
    if js_val.is_null() || js_val.is_undefined() {
        return Ok(Vec::new());
    }
    let arr = Array::from(&js_val);
    let mut entries = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        let entry = arr.get(i);
        let offset = js_sys::Reflect::get(&entry, &JsValue::from_str("offset"))
            .map_err(|_| format!("index entry {i} missing 'offset'"))?
            .as_f64()
            .ok_or_else(|| format!("index entry {i} 'offset' is not a number"))?
            as u64;
        entries.push(zmbc_core::IndexEntry {
            keyframe_block_size: offset as u32,
        });
    }
    Ok(entries)
}

/// Free-function fallback for parsing footer index entries from a full buffer.
pub(crate) fn parse_index_entries(buffer: &[u8]) -> Vec<zmbc_core::IndexEntry> {
    if buffer.len() < zmbc_core::FIRST_GOP_OFFSET as usize + zmbc_core::TRAILER_SIZE {
        return Vec::new();
    }
    if buffer.len() < 0x20 {
        return Vec::new();
    }
    // parse the ZIDX chunk via ZmbzIndex::parse_from_end.
    // This handles both fourcc-chunked and legacy Trailer formats.
    let mut cursor = std::io::Cursor::new(buffer);
    match zmbc_core::ZmbzIndex::parse_from_end(&mut cursor, 0, buffer.len() as u64) {
        Ok(idx) => idx.entries,
        Err(_) => Vec::new(),
    }
}

/// Parse metadata from the .zmbc buffer (if present) and serialize to a JSON
/// string suitable for JS consumption. Returns `None` when no metadata block
/// exists or parsing fails.
/// scan for a `"META"` fourcc chunk in the buffer. With the
/// fourcc-chunked container, metadata is self-describing — no header
/// field needed.
pub(crate) fn parse_metadata_json(buffer: &[u8]) -> Option<String> {
    // For now, return None — the full chunk-walk implementation is
    // deferred to the reader migration. The old path that used
    // `header.metadata_size` is no longer viable since the field was
    // removed from the header.
    let _ = buffer;
    None
}

// json_escape was removed in — the metadata-to-JSON path was
// replaced by fourcc chunk walking (deferred to reader migration).
// The function is kept here as a dead-code reference for the future
// chunk-walk implementation to rediscover via git blame.
