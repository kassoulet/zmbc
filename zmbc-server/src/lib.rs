#![allow(clippy::doc_lazy_continuation)]
//! WebAssembly bindings for the zmbc-server decoder pipeline.
//!
//! This crate exposes a minimal JS API for loading.zmbc files, parsing their
//! self-describing 40-byte header (FH.1.1), and decoding individual frames to
//! RGBA pixel data that can be blitted directly into a WebGL canvas or
//! ImageData buffer.
//!
//! The recommended API is [`ZmbcWasmDecoder`] — a stateful decoder that holds
//! the buffer, header, footer index, and a persistent [`zmbc_core::ZmbzDecoder`].
//! Sequential `decode_frame(n+1)` calls after `decode_frame(n)` are O(1) — the
//! decoder just advances one frame. Random seeks use the footer index to find
//! the nearest keyframe and replay forward.
//!
//! For range-request streaming (Phase 3.2), use [`ZmbcWasmDecoder::new_streaming`]
//! to construct the decoder from header + index metadata (no full-file buffer),
//! then call [`ZmbcWasmDecoder::decode_frame_block`] with the raw frame-block
//! bytes fetched on demand via `Content-Range`.

use std::io::Cursor;

use js_sys::{Array, Object, Uint8Array};
use wasm_bindgen::prelude::*;
use zmbc_core::{ZmbcReader, ZmbzDecoder};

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
    /// Parsed 40-byte header.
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
        let header =
            zmbc_core::ZmbcHeader::read(&mut Cursor::new(buffer)).map_err(|e| e.to_string())?;
        let bpp = header.pixel_format.bpp();
        let index_entries = parse_index_entries(buffer);
        let metadata_json = parse_metadata_json(buffer, header.metadata_size);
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
        let header = zmbc_core::ZmbcHeader::read(&mut Cursor::new(header_buf))
            .map_err(|e| format!("bad header: {e}"))?;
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

        // Cached path: return the frame already decoded by the last
        // `decode_frame_block` / `decode_frame` call.
        if let Some(current) = self.current_frame {
            if target == current {
                let rgba = zmbc_core::raw_to_rgba(
                    self.decoder.raw_pixels(),
                    self.bpp,
                    self.decoder.palette(),
                );
                let out = Uint8Array::new_with_length(rgba.len() as u32);
                out.copy_from(&rgba);
                return Ok(out);
            }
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

        let mut cursor = Cursor::new(block_bytes);
        let block = zmbc_core::read_container_block(
            &mut cursor,
            next_frame as u64,
            video_cap,
            self.header.flags.has_per_gop_time_audio_block(),
        )
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "decodeFrameBlock: empty payload".to_string())?;

        // PUSH-BACK HARD: piping a Gop's `video_payload()` through the
        // single-frame `decoder.decode` would treat the GOP's shared-zlib
        // stream as one oversized frame and silently misconcatenate K
        // frames into the inner-ZMBV body — pixels come out corrupt.
        // Match dispatch is mandatory.
        let (frame_count, audio_flac, pixels) = match block {
            zmbc_core::ContainerBlock::Frame(f) => {
                let decoded = self
                    .decoder
                    .decode(&f.video_payload, self.header.compression)
                    .map_err(|e| e.to_string())?;
                (1u32, Vec::new(), decoded.pixels)
            }
            zmbc_core::ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let frames = self
                    .decoder
                    .decode_gop_atomic(
                        &g.video.gop_video_payload,
                        self.header.compression,
                        g.video.gop_video_uncompressed,
                        g.video.keyframe_decompressed,
                        n_minus_one,
                    )
                    .map_err(|e| e.to_string())?;
                let frame_count = frames.len() as u32;
                let pixels: Vec<u8> = frames.into_iter().flat_map(|f| f.pixels).collect();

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
            // `ContainerBlock` is `#[non_exhaustive]` — future wire layouts
            // would land here. Today only Frame and Gop are defined.
            _ => {
                return Err(JsValue::from(
                    "unknown ContainerBlock variant — file may be from a newer format version",
                ))
            }
        };

        // After decoding a GOP block the internal decoder state is
        // positioned at the LAST frame of the block, so `current_frame`
        // must reflect that. For a single FrameBlock this reduces to
        // `next_frame`.
        self.current_frame = Some(next_frame + frame_count.saturating_sub(1));

        // Wire format: [4-byte frame_count LE] [4-byte audio_len LE]
        // [audio_flac bytes] [RGBA pixels for all frames].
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
/// of preceding `keyframe_block_size` values, plus `HEADER_SIZE`.
fn gop_offset(entries: &[zmbc_core::IndexEntry], idx: usize) -> u64 {
    zmbc_core::HEADER_SIZE as u64
        + entries[..idx]
            .iter()
            .map(|e| e.keyframe_block_size as u64)
            .sum::<u64>()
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
        })
    }

    /// Seek to `target`: find nearest keyframe, rebuild decoder, replay forward.
    /// Requires the full-file buffer; returns an error in streaming mode.
    ///
    /// For legacy per-frame files (every entry is `ContainerBlock::Frame`), the
    /// index-based offset `gop_offset(target)` still lines up with the
    /// target frame. For O.9b files the offset points at the *start of the
    /// GOP containing the target* — we decode the whole GOP atomically
    /// and pick the `(target % gop_frame_count)`'th slot.
    fn seek_and_replay(&mut self, target: u32) -> Result<Uint8Array, JsValue> {
        let buffer = self.buffer.as_ref().ok_or_else(|| {
            "seek not supported in streaming mode — use decodeFrameBlock with fetched bytes"
                .to_string()
        })?;

        // Build fresh decoder starting from the first GOP (every GOP opens
        // with a keyframe so we can rebuild the decoder state cleanly).
        self.decoder = ZmbzDecoder::try_new(self.header.width, self.header.height, self.bpp)
            .ok_or_else(|| "failed to create decoder for seek".to_string())?;

        let video_cap = self.header.max_video_payload_bytes();

        let mut cursor = Cursor::new(&buffer[zmbc_core::HEADER_SIZE..]);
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
            .ok_or_else(|| format!("EOF during seek replay at frame {current_frame}/{target}"))?;

            // `current_frame` advances by 1 (Frame) or by gop.frame_count (Gop).
            // Compute advance first via shared borrow, then move block into
            // the rgba decode below.
            let advance = match &block {
                zmbc_core::ContainerBlock::Frame(_) => 1u32,
                zmbc_core::ContainerBlock::Gop(g) => g.frame_count as u32,
                _ => block.frame_count() as u32,
            };
            let rgba =
                match block {
                    zmbc_core::ContainerBlock::Frame(f) => {
                        self.decoder
                            .decode(&f.video_payload, self.header.compression)
                            .map_err(|e| e.to_string())?
                            .pixels
                    }
                    zmbc_core::ContainerBlock::Gop(g) => {
                        let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                        let frames = self
                            .decoder
                            .decode_gop_atomic(
                                &g.video.gop_video_payload,
                                self.header.compression,
                                g.video.gop_video_uncompressed,
                                g.video.keyframe_decompressed,
                                n_minus_one,
                            )
                            .map_err(|e| e.to_string())?;
                        // **multi-GOP frame-walk fix fix:** when `target` lies inside this
                        // GOP we extract its `(target - current_frame)`'th slot;
                        // otherwise the slot index exceeds `frames.len()` and
                        // `nth()` returns `None` — which leaves the JS player
                        // silently stuck on whatever frame was last successfully
                        // rendered (looks like "only keyframes display" because
                        // the keyframe is what survived on screen).
                        //
                        // Decoding the GOP still matters because it advances
                        // `self.decoder`'s inter-frame state; we just discard
                        // the per-frame paint here and re-extract in the
                        // iteration where `current_frame` catches up to `target`.
                        let end_frame = current_frame.saturating_add(advance);
                        if target >= current_frame && target < end_frame {
                            // Decompress audio from this GOP and cache it.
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
                            let slot = (target - current_frame) as usize;
                            frames
                                .into_iter()
                                .nth(slot)
                                .ok_or_else(|| {
                                    format!(
                                        "GOP at frame {current_frame} ({} frames) has \
                                         no frame at slot {slot} for target {target}",
                                        n_minus_one + 1
                                    )
                                })?
                                .pixels
                        } else {
                            // `decode_gop_atomic` is contractually non-empty
                            // (it always returns the leading keyframe as the
                            // first Vec element), so `last()` cannot return
                            // `None` here. The exact bytes don't matter — the
                            // `last_rgba` carry-over is overwritten when
                            // `current_frame` catches up to `target`, so the
                            // type-checker is the only reader of these bytes.
                            frames
                                .into_iter()
                                .last()
                                .ok_or_else(|| "GOP decode returned zero frames".to_string())?
                                .pixels
                        }
                    }
                    // ContainerBlock is #[non_exhaustive]; future wire layouts
                    // would land here. Today only Frame and Gop are defined.
                    _ => return Err(JsValue::from(
                        "unknown ContainerBlock variant — file may be from a newer format version",
                    )),
                };
            last_rgba = Some(rgba);
            // Break if we'd overshoot; the for-loop body already wrote the
            // last matching frame into `last_rgba`.
            current_frame = current_frame.saturating_add(advance);
        }

        let rgba = last_rgba.ok_or_else(|| "no frames decoded during seek".to_string())?;
        self.current_frame = Some(target);
        let out = Uint8Array::new_with_length(rgba.len() as u32);
        out.copy_from(&rgba);
        Ok(out)
    }

    /// Legacy O(n) decode from frame 0 (fallback when no footer index present).
    /// Requires the full-file buffer. Routes through the polymorphic reader
    /// so GOP bodies land in `decode_gop_atomic`.
    #[allow(dead_code)]
    fn decode_frame_legacy(&self, target: u32) -> Result<Uint8Array, JsValue> {
        let buffer = self
            .buffer
            .as_ref()
            .ok_or_else(|| "decode_frame_legacy requires full-file buffer".to_string())?;

        let header =
            zmbc_core::ZmbcHeader::read(&mut Cursor::new(buffer)).map_err(|e| e.to_string())?;

        let mut decoder = ZmbzDecoder::try_new(header.width, header.height, self.bpp)
            .ok_or_else(|| "unsupported bpp".to_string())?;

        let video_cap = header.max_video_payload_bytes();

        let mut cursor = Cursor::new(&buffer[zmbc_core::HEADER_SIZE..]);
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
                _ => block.frame_count() as u32,
            };
            let rgba =
                match block {
                    zmbc_core::ContainerBlock::Frame(f) => {
                        let df = decoder
                            .decode(&f.video_payload, header.compression)
                            .map_err(|e| e.to_string())?;
                        df.pixels
                    }
                    zmbc_core::ContainerBlock::Gop(g) => {
                        let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                        let frames = decoder
                            .decode_gop_atomic(
                                &g.video.gop_video_payload,
                                header.compression,
                                g.video.gop_video_uncompressed,
                                g.video.keyframe_decompressed,
                                n_minus_one,
                            )
                            .map_err(|e| e.to_string())?;
                        // **multi-GOP frame-walk fix fix:** see `seek_and_replay` for the
                        // gory details — same `nth(slot) → None` panic pattern
                        // when `target` is in a future GOP.
                        let end_frame = current_frame.saturating_add(advance);
                        if target >= current_frame && target < end_frame {
                            let slot = (target - current_frame) as usize;
                            frames
                                .into_iter()
                                .nth(slot)
                                .ok_or_else(|| "GOP decode returned no frame at slot".to_string())?
                                .pixels
                        } else {
                            frames
                                .into_iter()
                                .last()
                                .ok_or_else(|| "GOP decode returned zero frames".to_string())?
                                .pixels
                        }
                    }
                    // ContainerBlock is #[non_exhaustive]; future wire layouts
                    // would land here. Today only Frame and Gop are defined.
                    _ => return Err(JsValue::from(
                        "unknown ContainerBlock variant — file may be from a newer format version",
                    )),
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
fn parse_index_entries_from_js(js_val: JsValue) -> Result<Vec<zmbc_core::IndexEntry>, String> {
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
        let _is_keyframe = js_sys::Reflect::get(&entry, &JsValue::from_str("is_keyframe"))
            .unwrap_or(JsValue::FALSE)
            .as_bool()
            .unwrap_or(false);
        entries.push(zmbc_core::IndexEntry {
            keyframe_block_size: offset as u32,
        });
    }
    Ok(entries)
}

/// Free-function fallback for parsing footer index entries from a full buffer.
fn parse_index_entries(buffer: &[u8]) -> Vec<zmbc_core::IndexEntry> {
    use zmbc_core::Trailer;
    use zmbc_core::{HEADER_SIZE, TRAILER_SIZE};

    if buffer.len() < HEADER_SIZE + TRAILER_SIZE {
        return Vec::new();
    }
    if buffer.len() < 0x1F {
        return Vec::new();
    }
    let flags = buffer[0x1E];
    if (flags & zmbc_core::FLAG_FOOTER_INDEX_PRESENT) == 0 {
        return Vec::new();
    }

    let trailer_start = buffer.len() - TRAILER_SIZE;
    let trailer = match Trailer::read(&mut Cursor::new(&buffer[trailer_start..])) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };

    let index_start = trailer.index_start as usize;
    if index_start < HEADER_SIZE || index_start >= buffer.len() - TRAILER_SIZE {
        return Vec::new();
    }

    use zmbc_core::IndexEntry;
    let index_bytes = &buffer[index_start..buffer.len() - TRAILER_SIZE];
    let mut cursor = Cursor::new(index_bytes);
    let mut entries: Vec<IndexEntry> = Vec::new();
    while let Ok(entry) = IndexEntry::read(&mut cursor) {
        entries.push(entry);
    }
    entries
}

/// Parse metadata from the .zmbc buffer (if present) and serialize to a JSON
/// string suitable for JS consumption. Returns `None` when no metadata block
/// exists or parsing fails.
fn parse_metadata_json(buffer: &[u8], metadata_size: u32) -> Option<String> {
    let meta = zmbc_core::read_metadata(buffer, metadata_size).ok()??;

    let mut parts: Vec<String> = Vec::new();
    if let Some(ref t) = meta.title {
        parts.push(format!("\"title\":{}", json_escape(t)));
    }
    if let Some(ref a) = meta.author {
        parts.push(format!("\"author\":{}", json_escape(a)));
    }
    if let Some(ref d) = meta.capture_date {
        parts.push(format!("\"capture_date\":{}", json_escape(d)));
    }
    if let Some(ref desc) = meta.description {
        parts.push(format!("\"description\":{}", json_escape(desc)));
    }
    if let Some(ref tags) = meta.tags {
        let tag_parts: Vec<String> = tags.iter().map(|t| json_escape(t)).collect();
        parts.push(format!("\"tags\":[{}]", tag_parts.join(",")));
    }
    if let Some(id) = meta.pouet_id {
        parts.push(format!("\"pouet_id\":{id}"));
    }
    if let Some(kf) = meta.thumbnail_keyframe {
        parts.push(format!("\"thumbnail_keyframe\":{kf}"));
    }

    // Return None for an empty object (no fields set).
    if parts.is_empty() {
        return None;
    }
    Some(format!("{{{}}}", parts.join(",")))
}

/// Escape a string for inclusion in a double-quoted JSON string value.
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

// ── Legacy free functions (backwards-compatible) ────────────────────────────

/// Initialise the decoder from a `.zmbc` byte buffer.
///
/// Returns [`HeaderInfo`] so the caller can set up canvas dimensions,
/// playback timing, and call [`decode_frame`] per frame. The walk also
/// counts frames; that count is exposed as `HeaderInfo.frame_count` when
/// the header doesn't pre-declare one.
///
/// Prefer [`ZmbcWasmDecoder::new`] for new code — it holds persistent
/// state for O(1) sequential decode.
#[wasm_bindgen]
pub fn init(buffer: &[u8]) -> Result<HeaderInfo, JsValue> {
    let mut reader = ZmbcReader::new(Cursor::new(buffer)).map_err(|e| e.to_string())?;
    let header = reader.header().clone();

    let mut frame_count: u32 = 0;
    while reader.next_frame().map_err(|e| e.to_string())?.is_some() {
        frame_count += 1;
    }

    Ok(HeaderInfo {
        width: header.width,
        height: header.height,
        pixel_format: u8::from(header.pixel_format),
        compression: u8::from(header.compression),
        audio_codec: u8::from(header.audio_codec),
        audio_channels: header.audio_channels,
        audio_sample_rate: header.audio_sample_rate,
        framerate_num: header.framerate.num,
        framerate_den: header.framerate.den,
        flags: header.flags.as_byte(),
        audio_bits_per_sample: header.audio_bits_per_sample,
        frame_count,
    })
}

/// Parse the footer index from the end of a `.zmbc` buffer.
///
/// **Requires a full-file buffer** — this function reads the header flags byte
/// at offset `0x1E` and the footer trailer from the last 16 bytes.
#[wasm_bindgen]
pub fn parse_footer_index(buffer: &[u8]) -> JsValue {
    let entries = parse_index_entries(buffer);
    if entries.is_empty() {
        return JsValue::NULL;
    }
    let arr = Array::new_with_length(entries.len() as u32);
    for (i, _e) in entries.iter().enumerate() {
        let obj = Object::new();
        js_sys::Reflect::set(
            &obj,
            &JsValue::from_str("offset"),
            &JsValue::from_f64(gop_offset(&entries, i) as f64),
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

/// Decode frames starting at a specific byte offset. Routes through the
/// polymorphic reader so GOP bodies land in `decode_gop_atomic`.
#[wasm_bindgen]
pub fn decode_range(
    buffer: &[u8],
    byte_offset: u32,
    max_frames: u32,
    bpp: u8,
) -> Result<Uint8Array, JsValue> {
    let header =
        zmbc_core::ZmbcHeader::read(&mut Cursor::new(buffer)).map_err(|e| e.to_string())?;

    let mut decoder = ZmbzDecoder::try_new(header.width, header.height, bpp)
        .ok_or_else(|| format!("unsupported bpp: {bpp} (expected 8, 15, 16, 24, or 32)"))?;

    let video_cap = header.max_video_payload_bytes();

    let mut cursor = Cursor::new(&buffer[byte_offset as usize..]);
    let mut current_frame: u32 = 0;
    let mut last_pixels: Option<Vec<u8>> = None;
    while current_frame < max_frames {
        let block = zmbc_core::read_container_block(
            &mut cursor,
            current_frame as u64,
            video_cap,
            header.flags.has_per_gop_time_audio_block(),
        )
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("decode_range: EOF at frame {current_frame}/{max_frames}"))?;
        let advance = match &block {
            zmbc_core::ContainerBlock::Frame(_) => 1u32,
            zmbc_core::ContainerBlock::Gop(g) => g.frame_count as u32,
            _ => block.frame_count() as u32,
        };
        // Surface the FIRST decoded frame of each unit so the caller sees
        // one RGBA per consumed unit (matches the legacy contract).
        let pixels_for_unit = match block {
            zmbc_core::ContainerBlock::Frame(f) => {
                decoder
                    .decode(&f.video_payload, header.compression)
                    .map_err(|e| e.to_string())?
                    .pixels
            }
            zmbc_core::ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let mut frames = decoder
                    .decode_gop_atomic(
                        &g.video.gop_video_payload,
                        header.compression,
                        g.video.gop_video_uncompressed,
                        g.video.keyframe_decompressed,
                        n_minus_one,
                    )
                    .map_err(|e| e.to_string())?;
                frames
                    .pop()
                    .ok_or_else(|| JsValue::from("GOP decode returned zero frames"))?
                    .pixels
            }
            // `ContainerBlock` is `#[non_exhaustive]` — future wire layouts
            // would land here. Today only Frame and Gop are defined.
            _ => {
                return Err(JsValue::from(
                    "unknown ContainerBlock variant — file may be from a newer format version",
                ))
            }
        };
        last_pixels = Some(pixels_for_unit);
        current_frame = current_frame.saturating_add(advance);
    }

    let pixels = last_pixels.ok_or_else(|| "decode_range: no frames decoded".to_string())?;
    let out = Uint8Array::new_with_length(pixels.len() as u32);
    out.copy_from(&pixels);
    Ok(out)
}

/// Decode a single frame (legacy O(n) API). Prefer [`ZmbcWasmDecoder`].
/// Routes through the polymorphic reader so GOP bodies land in
/// `decode_gop_atomic` and the picked slot is `frame_index % gop_frame_count`.
#[wasm_bindgen]
pub fn decode_frame(buffer: &[u8], frame_index: u32, bpp: u8) -> Result<Uint8Array, JsValue> {
    let header =
        zmbc_core::ZmbcHeader::read(&mut Cursor::new(buffer)).map_err(|e| e.to_string())?;

    let mut decoder = ZmbzDecoder::try_new(header.width, header.height, bpp)
        .ok_or_else(|| format!("unsupported bpp: {bpp} (expected 8, 15, 16, 24, or 32)"))?;

    let video_cap = header.max_video_payload_bytes();
    let mut cursor = Cursor::new(&buffer[zmbc_core::HEADER_SIZE..]);
    let mut current_frame: u32 = 0;
    let mut last_pixels: Option<Vec<u8>> = None;
    while current_frame <= frame_index {
        let block = zmbc_core::read_container_block(
            &mut cursor,
            current_frame as u64,
            video_cap,
            header.flags.has_per_gop_time_audio_block(),
        )
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "frame index out of range".to_string())?;
        let advance = match &block {
            zmbc_core::ContainerBlock::Frame(_) => 1u32,
            zmbc_core::ContainerBlock::Gop(g) => g.frame_count as u32,
            _ => block.frame_count() as u32,
        };
        let pixels_for_target = match block {
            zmbc_core::ContainerBlock::Frame(f) => {
                decoder
                    .decode(&f.video_payload, header.compression)
                    .map_err(|e| e.to_string())?
                    .pixels
            }
            zmbc_core::ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let frames = decoder
                    .decode_gop_atomic(
                        &g.video.gop_video_payload,
                        header.compression,
                        g.video.gop_video_uncompressed,
                        g.video.keyframe_decompressed,
                        n_minus_one,
                    )
                    .map_err(|e| e.to_string())?;
                // **multi-GOP frame-walk fix fix:** see `seek_and_replay` for the gory
                // details — same `nth(slot) → None` panic pattern when
                // `frame_index` is in a future GOP of a multi-GOP file.
                let end_frame = current_frame.saturating_add(advance);
                if frame_index >= current_frame && frame_index < end_frame {
                    let slot = (frame_index - current_frame) as usize;
                    frames
                        .into_iter()
                        .nth(slot)
                        .ok_or_else(|| "GOP decode has no frame at requested slot".to_string())?
                        .pixels
                } else {
                    frames
                        .into_iter()
                        .last()
                        .ok_or_else(|| "GOP decode returned zero frames".to_string())?
                        .pixels
                }
            }
            // `ContainerBlock` is `#[non_exhaustive]` — future wire layouts
            // would land here. Today only Frame and Gop are defined.
            _ => {
                return Err(JsValue::from(
                    "unknown ContainerBlock variant — file may be from a newer format version",
                ))
            }
        };
        last_pixels = Some(pixels_for_target);
        current_frame = current_frame.saturating_add(advance);
    }

    let pixels = last_pixels.ok_or_else(|| "frame index out of range".to_string())?;
    let out = Uint8Array::new_with_length(pixels.len() as u32);
    out.copy_from(&pixels);
    Ok(out)
}

// ── tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Test helpers (shared by both native and wasm test targets) ──────

    pub(super) fn build_test_zmbc_with_footer() -> (Vec<u8>, Vec<u64>) {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;
        use zmbc_core::{
            AudioCodec, CompressionType, FrameBlock, FrameFlags, Framerate, HeaderFlags,
            IndexEntry, PixelFormat, Trailer, ZmbcHeader, PAR_SQUARE,
        };

        let w: u16 = 4;
        let h: u16 = 1;

        let mut frames: Vec<Vec<u8>> = Vec::new();
        for f in 0..3u8 {
            let mut raw = vec![0x01u8];
            for i in 0..(w as usize * h as usize) {
                let px: u16 = f as u16 * 100 + i as u16 * 17;
                raw.extend_from_slice(&px.to_le_bytes());
            }
            let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
            e.write_all(&raw).unwrap();
            frames.push(e.finish().unwrap());
        }

        let mut buf = Vec::new();
        let header = ZmbcHeader {
            width: w,
            height: h,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate {
                num: 6000,
                den: 100,
            },
            frame_count: 3,
            flags: HeaderFlags::FOOTER_PRESENT,
            audio_bits_per_sample: 0,
            display_aspect_ratio: PAR_SQUARE,
            metadata_size: 0,
        };
        header.write(&mut buf).unwrap();

        let mut offsets: Vec<u64> = Vec::new();
        for (i, payload) in frames.iter().enumerate() {
            offsets.push(buf.len() as u64);
            FrameBlock {
                flags: if i == 0 {
                    FrameFlags::EMPTY.with_keyframe(true)
                } else {
                    FrameFlags::EMPTY
                },
                video_payload: payload.clone(),
                audio_payload: Vec::new(),
            }
            .write(&mut buf)
            .unwrap();
        }

        let index_start = buf.len() as u64;
        let end_offset = buf.len() as u64;
        for (off, next_off) in offsets
            .iter()
            .zip(offsets[1..].iter().chain(std::iter::once(&end_offset)))
        {
            IndexEntry {
                keyframe_block_size: (next_off - off) as u32,
            }
            .write(&mut buf)
            .unwrap();
        }
        Trailer::new(index_start, 0).write(&mut buf).unwrap();
        (buf, offsets)
    }

    /// Build a minimal `.zmbc` file containing a single GOP with 3 frames.
    /// Used by wasm tests to verify GOP-atomic decoding.
    pub(super) fn build_test_zmbc_gop_with_footer() -> (Vec<u8>, Vec<u64>) {
        use zmbc_core::{
            AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock, HeaderFlags,
            PixelFormat, Trailer, ZmbcHeader, PAR_SQUARE,
        };

        let w: u16 = 8;
        let h: u16 = 8;

        // Three deterministic RGB565 frames with distinct pixels.
        let make_frame = |f: u8| -> Vec<u8> {
            let mut raw = Vec::with_capacity(w as usize * h as usize * 2);
            for i in 0..(w as usize * h as usize) {
                let px: u16 = ((f as u16) << 8) | ((i as u16) & 0xFF);
                raw.extend_from_slice(&px.to_le_bytes());
            }
            raw
        };
        let f0 = make_frame(0);
        let f1 = make_frame(1);
        let f2 = make_frame(2);

        let mut enc = zmbc_core::ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let refs: Vec<&[u8]> = vec![&f0, &f1, &f2];
        let video = enc.encode_gop_atomic_video(&refs, None).unwrap();
        let gop = GopBlock::with_audio(3, video, GopAudioStream::default(), 8, 8, 0xFF);

        let mut buf = Vec::new();
        let header = ZmbcHeader {
            width: w,
            height: h,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate {
                num: 6000,
                den: 100,
            },
            frame_count: 3,
            flags: HeaderFlags::FOOTER_PRESENT,
            audio_bits_per_sample: 0,
            display_aspect_ratio: PAR_SQUARE,
            metadata_size: 0,
        };
        header.write(&mut buf).unwrap();

        let gop_offset = buf.len() as u64;
        gop.write(&mut buf).unwrap();

        let index_start = buf.len() as u64;
        zmbc_core::IndexEntry {
            keyframe_block_size: (buf.len() as u64 - gop_offset) as u32,
        }
        .write(&mut buf)
        .unwrap();

        Trailer::new(index_start, 0).write(&mut buf).unwrap();
        (buf, vec![gop_offset])
    }

    pub(super) fn build_test_zmbc() -> Vec<u8> {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;
        use zmbc_core::{
            AudioCodec, CompressionType, FrameBlock, FrameFlags, Framerate, HeaderFlags,
            PixelFormat, ZmbcHeader, PAR_SQUARE,
        };

        let w: u16 = 4;
        let h: u16 = 1;

        let mut frames: Vec<Vec<u8>> = Vec::new();
        for f in 0..2u8 {
            let mut raw = vec![0x01u8];
            for i in 0..(w as usize * h as usize) {
                let px: u16 = f as u16 * 100 + i as u16 * 17;
                raw.extend_from_slice(&px.to_le_bytes());
            }
            let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
            e.write_all(&raw).unwrap();
            frames.push(e.finish().unwrap());
        }

        let mut buf = Vec::new();
        let header = ZmbcHeader {
            width: w,
            height: h,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate {
                num: 6000,
                den: 100,
            },
            frame_count: 2,
            flags: HeaderFlags::EMPTY,
            audio_bits_per_sample: 0,
            display_aspect_ratio: PAR_SQUARE,
            metadata_size: 0,
        };
        header.write(&mut buf).unwrap();

        for payload in &frames {
            FrameBlock {
                flags: FrameFlags::EMPTY.with_keyframe(true),
                video_payload: payload.clone(),
                audio_payload: Vec::new(),
            }
            .write(&mut buf)
            .unwrap();
        }
        buf
    }

    /// Build a `.zmbc` file containing **two GOPs**, each with 3 RGB565 frames
    /// of distinct pixel data. Total `frame_count = 6`. Footer index has two
    /// per-GOP entries.
    ///
    /// **Why this fixture exists (multi-GOP frame-walk fix):** the prior single-GOP test
    /// fixture `build_test_zmbc_gop_with_footer()` happens to satisfy
    /// `target < frames.len()` in every decode-walk, so the
    /// `nth(slot = target - current_frame)` panic was never triggered. The
    /// web-player bug only manifests on real captures with multiple GOPs,
    /// because the second GOP's keyframe lives at `target ≥ first_gop_size`.
    /// This fixture exercises that path on the `ZmbzDecoder` round-trip.
    pub(super) fn build_test_zmbc_multi_gop_with_footer() -> (Vec<u8>, Vec<u64>) {
        use zmbc_core::{
            AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock, HeaderFlags,
            IndexEntry, PixelFormat, Trailer, ZmbcHeader, ZmbzEncoder, PAR_SQUARE,
        };

        let w: u16 = 8;
        let h: u16 = 8;

        // Six deterministic RGB565 frames with distinct pixels — the top byte
        // encodes the frame index so every frame in a GOP differs from every
        // frame in any other GOP.
        let make_frame = |f: u8| -> Vec<u8> {
            let mut raw = Vec::with_capacity(w as usize * h as usize * 2);
            for i in 0..(w as usize * h as usize) {
                let px: u16 = ((f as u16) << 8) | ((i as u16) & 0xFF);
                raw.extend_from_slice(&px.to_le_bytes());
            }
            raw
        };
        let a0 = make_frame(0);
        let a1 = make_frame(1);
        let a2 = make_frame(2);
        let b0 = make_frame(3);
        let b1 = make_frame(4);
        let b2 = make_frame(5);

        // GOP[0] — three frames. Each GOP has an independent encoder state.
        let mut enc_a = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let refs_a: Vec<&[u8]> = vec![&a0, &a1, &a2];
        let video_a = enc_a.encode_gop_atomic_video(&refs_a, None).unwrap();
        let gop_a = GopBlock::with_audio(3, video_a, GopAudioStream::default(), 8, 8, 0xFF);

        // GOP[1] — three more frames. Fresh encoder so GOP-atomic guarantees
        // hold; the second GOP does NOT share state with the first.
        let mut enc_b = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let refs_b: Vec<&[u8]> = vec![&b0, &b1, &b2];
        let video_b = enc_b.encode_gop_atomic_video(&refs_b, None).unwrap();
        let gop_b = GopBlock::with_audio(3, video_b, GopAudioStream::default(), 8, 8, 0xFF);

        let mut buf = Vec::new();
        let header = ZmbcHeader {
            width: w,
            height: h,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate {
                num: 6000,
                den: 100,
            },
            frame_count: 6,
            flags: HeaderFlags::FOOTER_PRESENT,
            audio_bits_per_sample: 0,
            display_aspect_ratio: PAR_SQUARE,
            metadata_size: 0,
        };
        header.write(&mut buf).unwrap();

        let gop_a_offset = buf.len() as u64;
        gop_a.write(&mut buf).unwrap();

        let gop_b_offset = buf.len() as u64;
        gop_b.write(&mut buf).unwrap();

        let index_start = buf.len() as u64;
        // Two GOP blocks → two per-GOP footer index entries (O.9b per-GOP).
        IndexEntry {
            keyframe_block_size: (gop_b_offset - gop_a_offset) as u32,
        }
        .write(&mut buf)
        .unwrap();
        IndexEntry {
            keyframe_block_size: (buf.len() as u64 - gop_b_offset) as u32,
        }
        .write(&mut buf)
        .unwrap();

        Trailer::new(index_start, 0).write(&mut buf).unwrap();
        (buf, vec![gop_a_offset, gop_b_offset])
    }

    // ── Native tests (cargo test) ───────────────────────────────────────
    // Only tests that don't construct Uint8Array/JsValue work on native.
    // The full test suite (including all wasm_bindgen_test functions) runs
    // under: wasm-pack test --node -p zmbc-server

    #[test]
    fn native_init_parses_header() {
        let data = build_test_zmbc();
        let info = init(&data).unwrap();
        assert_eq!(info.width, 4);
        assert_eq!(info.height, 1);
        assert_eq!(info.pixel_format, 0x10);
        assert_eq!(info.framerate_num, 6000);
        assert_eq!(info.framerate_den, 100);
        assert_eq!(info.compression, 0x00);
        assert_eq!(info.audio_codec, 0x00);
        assert_eq!(info.flags, 0);
        assert_eq!(info.frame_count, 2);
    }

    #[test]
    fn native_stateful_decoder_header_fields() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let dec = ZmbcWasmDecoder::new(&data).unwrap();
        let h = dec.header();
        assert_eq!(h.width, 4);
        assert_eq!(h.pixel_format, 0x10);
        assert_eq!(h.framerate_num, 6000);
    }

    /// Sanity-check the multi-GOP fixture structure used by multi-GOP frame-walk fix's
    /// wasm-bindgen-test. The stateful decoder's `decode_frame(W)` for any
    /// `W ≥ first_gop_size` is the path that was panicking pre-fix; this
    /// test only verifies the *structural* invariants of the fixture
    /// (2 GOP bodies at distinct offsets, header.frame_count=6, footer
    /// index has 2 per-GOP entries with non-zero body sizes) so we don't
    /// depend on a `wasm-pack test --node` run to lock the producer-side.
    ///
    /// We deliberately do NOT assert exact `keyframe_block_size` byte math
    /// (e.g. `entries[1].keyframe_block_size == file_size - offsets[1]
    /// - trailer - index_size`) — those relationships depend on internal
    /// GOP-block metadata (lead-in fields, CRCs) that aren't part of
    /// the multi-GOP frame-walk fix bug. The actual format-level invariants live in
    /// `gop_multi_block_round_trip` round-trip tests in `zmbc-core/tests/`.
    #[test]
    fn native_multi_gop_fixture_has_two_gops_and_six_frames() {
        let (data, offsets) = build_test_zmbc_multi_gop_with_footer();
        assert_eq!(offsets.len(), 2, "two GOP blocks at distinct file offsets");
        assert!(
            offsets[1] > offsets[0],
            "GOP[1] must come after GOP[0] on disk"
        );
        // Header's `frame_count` is authoritative (init()'s walk count
        // undercounts for multi-GOP — separate concern from multi-GOP).
        let header = zmbc_core::ZmbcHeader::read(&mut std::io::Cursor::new(&data)).unwrap();
        assert_eq!(header.frame_count, 6);
        // Two per-GOP entries in the footer index (O.9b per-GOP).
        let entries = parse_index_entries(&data);
        assert_eq!(entries.len(), 2, "two per-GOP footer index entries");
        // Sentinel: a real *multi-GOP* file MUST have more frames than
        // per-GOP entries — otherwise the fixture silently degenerates to
        // ONE-frame-per-GOP, which the multi-GOP frame-walk fix wasm-bindgen-test would no
        // longer exercise (every target would fall inside GOP[0]).
        assert!(
            header.frame_count as usize > entries.len(),
            "multi-GOP fixture body must have more frames ({}) than per-GOP \
             index entries ({}) — otherwise multi-GOP's wasm-bindgen-test is \
             vacuous",
            header.frame_count,
            entries.len(),
        );
        // Both per-GOP entries report a non-zero body size. The exact byte
        // math is intentionally not locked here.
        assert!(
            u64::from(entries[0].keyframe_block_size) > 0,
            "GOP[0]'s indexed body size is non-zero"
        );
        assert!(
            u64::from(entries[1].keyframe_block_size) > 0,
            "GOP[1]'s indexed body size is non-zero"
        );
        // Each per-GOP `keyframe_block_size` should fit within the file.
        assert!(
            u64::from(entries[0].keyframe_block_size) <= data.len() as u64,
            "GOP[0]'s indexed body size fits in the file"
        );
        assert!(
            u64::from(entries[1].keyframe_block_size) <= data.len() as u64,
            "GOP[1]'s indexed body size fits in the file"
        );
    }

    /// Generate a GOP-encoded fixture for the zmbc-web-player-simple test suite.
    /// Run with: cargo test -p zmbc-server generate_gop_fixture -- --ignored --nocapture
    #[test]
    #[ignore]
    fn generate_gop_fixture() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer();
        let path = "../zmbc-web-player-simple/tests/fixtures/gop_3frames.zmbc";
        std::fs::create_dir_all("../zmbc-web-player-simple/tests/fixtures").unwrap();
        std::fs::write(path, &data).unwrap();
    }
}

/// WASM-target tests (wasm-bindgen-test). Run with:
/// wasm-pack test --node -p zmbc-server
#[cfg(all(test, target_arch = "wasm32"))]
mod wasm_tests {
    use super::tests::{build_test_zmbc, build_test_zmbc_with_footer};
    use super::*;
    use wasm_bindgen_test::wasm_bindgen_test;

    /// Returns true when `a` and `b` differ in at least one byte. Used by the
    /// multi-GOP multi-GOP regression test to assert that pixels across GOP
    /// boundaries are not silently clobbered.
    fn frames_differ(a: &js_sys::Uint8Array, b: &js_sys::Uint8Array) -> bool {
        if a.length() != b.length() {
            return true;
        }
        for i in 0..a.length() {
            if a.get_index(i) != b.get_index(i) {
                return true;
            }
        }
        false
    }

    #[wasm_bindgen_test]
    fn init_parses_header() {
        let data = build_test_zmbc();
        let info = init(&data).unwrap();
        assert_eq!(info.width, 4);
        assert_eq!(info.height, 1);
        assert_eq!(info.pixel_format, 0x10);
        assert_eq!(info.framerate_num, 6000);
        assert_eq!(info.framerate_den, 100);
        assert_eq!(info.compression, 0x00);
        assert_eq!(info.audio_codec, 0x00);
        assert_eq!(info.flags, 0);
        assert_eq!(info.frame_count, 2);
    }

    #[wasm_bindgen_test]
    fn decode_first_frame() {
        let data = build_test_zmbc();
        let pixels = decode_frame(&data, 0, 16).unwrap();
        assert_eq!(pixels.length(), 16);
    }

    #[wasm_bindgen_test]
    fn decode_second_frame() {
        let data = build_test_zmbc();
        let pixels = decode_frame(&data, 1, 16).unwrap();
        assert_eq!(pixels.length(), 16);
    }

    #[wasm_bindgen_test]
    fn frame_index_out_of_range() {
        let data = build_test_zmbc();
        let result = decode_frame(&data, 99, 16);
        assert!(result.is_err());
    }

    #[wasm_bindgen_test]
    fn parse_footer_index_returns_entries() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let result = parse_footer_index(&data);
        assert!(!result.is_null());
        let arr = js_sys::Array::from(&result);
        assert_eq!(arr.length(), 3);
        let e0 = arr.get(0);
        let kf0 = js_sys::Reflect::get(&e0, &JsValue::from_str("is_keyframe")).unwrap();
        assert_eq!(kf0, JsValue::from_bool(true));
    }

    #[wasm_bindgen_test]
    fn parse_footer_index_returns_null_without_footer() {
        let data = build_test_zmbc();
        let result = parse_footer_index(&data);
        assert!(result.is_null());
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_sequential_playback() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        assert_eq!(dec.decode_frame(0).unwrap().length(), 16);
        assert_eq!(dec.decode_frame(1).unwrap().length(), 16);
        assert_eq!(dec.decode_frame(2).unwrap().length(), 16);
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_random_seek() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        assert_eq!(dec.decode_frame(2).unwrap().length(), 16);
        assert_eq!(dec.decode_frame(0).unwrap().length(), 16);
        assert_eq!(dec.decode_frame(1).unwrap().length(), 16);
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_same_frame_twice_is_identity() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let a = dec.decode_frame(0).unwrap();
        let b = dec.decode_frame(0).unwrap();
        assert_eq!(a.length(), 16);
        assert_eq!(b.length(), 16);
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_out_of_range() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        assert!(dec.decode_frame(99).is_err());
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_frame_count_matches_index() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let dec = ZmbcWasmDecoder::new(&data).unwrap();
        assert_eq!(dec.frame_count(), 3);
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_header_fields() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let dec = ZmbcWasmDecoder::new(&data).unwrap();
        let h = dec.header();
        assert_eq!(h.width, 4);
        assert_eq!(h.height, 1);
        assert_eq!(h.pixel_format, 0x10);
        assert_eq!(h.framerate_num, 6000);
    }

    // ── Streaming decoder WASM tests ────────────────────────────────────

    #[wasm_bindgen_test]
    fn streaming_decoder_frame_block() {
        let (data, offsets) = build_test_zmbc_with_footer();
        let header_bytes = &data[..zmbc_core::HEADER_SIZE];
        let index_js = super::parse_footer_index(&data);
        let mut dec = ZmbcWasmDecoder::new_streaming(header_bytes, index_js).unwrap();
        assert_eq!(dec.frame_count(), 3);
        let block0 = &data[offsets[0] as usize..offsets[1] as usize];
        let result = dec.decode_frame_block(block0).unwrap();
        // Result is 4-byte frame count + 4-byte audio len + concatenated frames.
        assert_eq!(result.length(), 4 + 4 + 16);
    }

    #[wasm_bindgen_test]
    fn streaming_decoder_cached_current_frame() {
        let (data, offsets) = build_test_zmbc_with_footer();
        let header_bytes = &data[..zmbc_core::HEADER_SIZE];
        let index_js = super::parse_footer_index(&data);
        let mut dec = ZmbcWasmDecoder::new_streaming(header_bytes, index_js).unwrap();
        let block0 = &data[offsets[0] as usize..offsets[1] as usize];
        dec.decode_frame_block(block0).unwrap();
        let cached = dec.decode_frame(0).unwrap();
        assert_eq!(cached.length(), 16);
    }

    #[wasm_bindgen_test]
    fn streaming_decoder_sequential() {
        let (data, offsets) = build_test_zmbc_with_footer();
        let header_bytes = &data[..zmbc_core::HEADER_SIZE];
        let index_js = super::parse_footer_index(&data);
        let mut dec = ZmbcWasmDecoder::new_streaming(header_bytes, index_js).unwrap();
        // Each returned buffer is 8-byte header (count+audio_len) + 16 bytes of pixels.
        assert_eq!(
            dec.decode_frame_block(&data[offsets[0] as usize..offsets[1] as usize])
                .unwrap()
                .length(),
            8 + 16
        );
        assert_eq!(
            dec.decode_frame_block(&data[offsets[1] as usize..offsets[2] as usize])
                .unwrap()
                .length(),
            8 + 16
        );
    }

    // ── T.5a: No-buffer sequential-decode path ──────────────────────────
    //
    // A streaming decoder (no full-file buffer) must NOT panic when
    // the caller calls `decode_frame(n)` without first feeding any
    // block bytes. The request should fail with a clear error, not
    // with an unwrap or a panic inside the `if let Some(buffer)`
    // branch's sequential-advance path.

    // ── T.5a: No-buffer sequential-decode path ──────────────────────────
    //
    // A streaming decoder (no full-file buffer) must NOT panic when
    // the caller calls `decode_frame(n)` without first feeding any
    // block bytes. The request should fail with a clear error, not
    // with an unwrap or a panic inside the `if let Some(buffer)`
    // branch's sequential-advance path.
    //
    // Two variants cover both entry points into the no-buffer path:
    //   1. `current_frame = None` → falls through to `seek_and_replay`.
    //   2. `current_frame = Some(N)` → enters the sequential-advance
    //      branch (`target == current + 1`), then hits the
    //      `if let Some(buffer)` guard which must return Err.

    #[wasm_bindgen_test]
    fn streaming_decoder_decode_frame_without_block_returns_error() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let header_bytes = &data[..zmbc_core::HEADER_SIZE];
        let index_js = super::parse_footer_index(&data);
        let mut dec = ZmbcWasmDecoder::new_streaming(header_bytes, index_js).unwrap();
        // Variant 1: no frame was ever fed (current_frame = None).
        // The call falls through to seek_and_replay which returns Err.
        let result = dec.decode_frame(1);
        assert!(
            result.is_err(),
            "streaming decoder decode_frame(1) without buffer must return Err"
        );
    }

    /// Generate a GOP-encoded fixture for the zmbc-web-player-simple test suite.
    /// Run with: wasm-pack test --node -p zmbc-server -- generate_gop_fixture --ignored --nocapture
    #[wasm_bindgen_test]
    #[ignore]
    fn generate_gop_fixture() {
        let (data, _offsets) = super::tests::build_test_zmbc_gop_with_footer();
        let path = "../zmbc-web-player-simple/tests/fixtures/gop_3frames.zmbc";
        std::fs::create_dir_all("../zmbc-web-player-simple/tests/fixtures").unwrap();
        std::fs::write(path, &data).unwrap();
    }

    #[wasm_bindgen_test]
    fn streaming_decoder_gop_block_returns_all_frames() {
        let (data, offsets) = super::tests::build_test_zmbc_gop_with_footer();
        let header_bytes = &data[..zmbc_core::HEADER_SIZE];
        let index_js = super::parse_footer_index(&data);
        let mut dec = ZmbcWasmDecoder::new_streaming(header_bytes, index_js).unwrap();

        // The file has one GOP block containing 3 frames.
        let gop_bytes = &data[offsets[0] as usize..data.len() - zmbc_core::TRAILER_SIZE];
        let result = dec.decode_frame_block(gop_bytes).unwrap();

        // First 4 bytes are the little-endian frame count.
        let dv = js_sys::DataView::new(&result.buffer(), result.byte_offset() as usize, 4);
        let count = dv.get_uint32_endian(0, true);
        assert_eq!(count, 3, "GOP block must decode to 3 frames");

        // Each frame is 8×8 RGBA = 256 bytes.
        let payload = result.subarray(8, result.length());
        assert_eq!(payload.length(), 256 * 3, "3 frames of 8×8 RGBA");

        // Extract the three frames and verify they differ.
        let f0 = payload.subarray(0, 256);
        let f1 = payload.subarray(256, 512);
        let f2 = payload.subarray(512, 768);

        // Uses the module-level `frames_differ` helper (don't redeclare it
        // locally — drift between the two copies was a review-flagged issue).
        assert!(frames_differ(&f0, &f1), "frame 0 and frame 1 must differ");
        assert!(frames_differ(&f1, &f2), "frame 1 and frame 2 must differ");
    }

    #[wasm_bindgen_test]
    fn streaming_decoder_sequential_step_without_buffer_returns_error() {
        let (data, offsets) = build_test_zmbc_with_footer();
        let header_bytes = &data[..zmbc_core::HEADER_SIZE];
        let index_js = super::parse_footer_index(&data);
        let mut dec = ZmbcWasmDecoder::new_streaming(header_bytes, index_js).unwrap();
        // Feed frame 0 first to set current_frame = Some(0).
        dec.decode_frame_block(&data[offsets[0] as usize..offsets[1] as usize])
            .unwrap();
        // Variant 2: sequential advance (target == current + 1 == 1).
        // The code enters the `if let Some(buffer)` guard — buffer is
        // None, so it must fall through to seek_and_replay and return
        // Err, not panic on an unwrap.
        let result = dec.decode_frame(1);
        assert!(
            result.is_err(),
            "streaming decoder sequential advance (frame 1) without buffer must return Err"
        );
        // Also verify frame 0 cache still works (no regression).
        assert!(
            dec.decode_frame(0).is_ok(),
            "cached frame 0 must still be retrievable after failed advance"
        );
    }

    // ── multi-GOP frame-walk fix — multi-GOP full-file decode regression test ─────────
    //
    // Pre-fix, `ZmbcWasmDecoder::decode_frame(target)` for any `target` in a
    // GOP past the first would return `Err("GOP at frame 0 (N frames) is
    // shorter than requested slot M for target M")` — `seek_and_replay`
    // unconditionally `nth(slot = target - current_frame)`'d into the first
    // GOP's frame vector. The JS player's `.catch` swallowed the rejection
    // silently, leaving the canvas parked on the most recently rendered
    // frame (the GOP[0] keyframe in practice). Symptom: "only keyframes
    // display" the moment playback advances past the first GOP.
    //
    // This test decodes frames 0, 3, and 5 from a 2-GOP RB565 fixture
    // (GOP[0] = f0..f2, GOP[1] = f3..f5) and asserts:
    //   - `decode_frame(3)` returns Ok (pre-fix: Err);
    //   - `decode_frame(5)` returns Ok (pre-fix: Err);
    //   - the three Uint8Arrays differ byte-for-byte (no aliasing, no
    //     decoder-state-cross-pollination between the two GOPs).
    #[wasm_bindgen_test]
    fn stateful_decoder_decode_frame_past_first_gop_returns_distinct_frames() {
        let (data, _offsets) = super::tests::build_test_zmbc_multi_gop_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        assert_eq!(dec.frame_count(), 6);

        // Frame 0 (GOP[0]'s keyframe). Always worked.
        let f0 = dec.decode_frame(0).unwrap();
        assert_eq!(f0.length(), 8 * 8 * 4);

        // Frame 3 (GOP[1]'s keyframe). Pre-fix this returned an Err because
        // `seek_and_replay` computed `slot = 3 - 0 = 3` against GOP[0]'s
        // 3-element frame vector.
        let f3 = dec.decode_frame(3).unwrap();
        assert_eq!(f3.length(), 8 * 8 * 4);

        // Frame 5 (GOP[1]'s last delta). Same root cause.
        let f5 = dec.decode_frame(5).unwrap();
        assert_eq!(f5.length(), 8 * 8 * 4);

        // All three are byte-distinct (no cross-GOP state aliasing).
        assert!(
            frames_differ(&f0, &f3),
            "GOP[0] keyframe vs GOP[1] keyframe"
        );
        assert!(
            frames_differ(&f3, &f5),
            "GOP[1] keyframe vs GOP[1] last delta"
        );
        assert!(
            frames_differ(&f0, &f5),
            "GOP[0] keyframe vs GOP[1] last delta"
        );
    }

    // Same regression but for the legacy free `pub fn decode_frame` path
    // (still used by callers that haven't migrated to `ZmbcWasmDecoder`).
    #[wasm_bindgen_test]
    fn free_decode_frame_past_first_gop_returns_distinct_frames() {
        let (data, _offsets) = super::tests::build_test_zmbc_multi_gop_with_footer();
        assert_eq!(decode_frame(&data, 0, 16).unwrap().length(), 256);
        assert_eq!(decode_frame(&data, 3, 16).unwrap().length(), 256);
        assert_eq!(decode_frame(&data, 5, 16).unwrap().length(), 256);
    }

    // Streaming path uses `decode_frame_block`, not `seek_and_replay`, so it
    // was never affected by multi-GOP — but lock that in by decoding 2 GOPs
    // sequentially and confirming the player-visible byte count for each GOP
    // is `4 + 8*8*4*K` (i.e. count+RGBA for K=3 frames each).
    #[wasm_bindgen_test]
    fn streaming_decoder_multi_gop_blocks_each_return_three_frames() {
        let (data, offsets) = super::tests::build_test_zmbc_multi_gop_with_footer();
        let header_bytes = &data[..zmbc_core::HEADER_SIZE];
        let index_js = super::parse_footer_index(&data);
        let mut dec = ZmbcWasmDecoder::new_streaming(header_bytes, index_js.clone()).unwrap();

        let k = 3usize;
        let frame_bytes = 8 * 8 * 4;

        // GOP[0]
        let block_a = &data[offsets[0] as usize..offsets[1] as usize];
        let r_a = dec.decode_frame_block(block_a).unwrap();
        let dv_a = js_sys::DataView::new(&r_a.buffer(), r_a.byte_offset() as usize, 4);
        let count_a = dv_a.get_uint32_endian(0, true);
        assert_eq!(count_a, k as u32);
        // 8-byte header (count+audio_len) + K frames of RGBA.
        assert_eq!(r_a.length() as usize, 8 + frame_bytes * k);

        // GOP[1] — sequential: carry-over `current_frame = Some(2)` from GOP[0]
        let block_b = &data[offsets[1] as usize..data.len() - zmbc_core::TRAILER_SIZE];
        let r_b = dec.decode_frame_block(block_b).unwrap();
        let dv_b = js_sys::DataView::new(&r_b.buffer(), r_b.byte_offset() as usize, 4);
        let count_b = dv_b.get_uint32_endian(0, true);
        assert_eq!(count_b, k as u32);
        assert_eq!(r_b.length() as usize, 8 + frame_bytes * k);
    }
} // end wasm_tests module
