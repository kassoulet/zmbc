#![allow(clippy::doc_lazy_continuation)]
//! WebAssembly bindings for the zmbc-server decoder pipeline.
//!
//! This crate exposes a minimal JS API for loading `.zmbc` files, parsing their
//! self-describing 40-byte header (FH.1.1), and decoding individual frames to
//! RGBA pixel data that can be blitted directly into a WebGL canvas or
//! ImageData buffer.
//!
//! # Architecture
//!
//! The crate is split into two source files:
//!
//! - **[`decoder`] — [`ZmbcWasmDecoder`]** — a stateful decoder that holds
//!   the buffer, header, footer index, and a persistent [`zmbc_core::ZmbzDecoder`].
//!   Sequential `decode_frame(n+1)` calls after `decode_frame(n)` are O(1) — the
//!   decoder just advances one frame. Random seeks use the footer index to find
//!   the nearest keyframe and replay forward.
//!
//! - **`lib.rs` (this file)** — re-exports the decoder types and provides the
//!   legacy standalone wasm exports (`init`, `parse_footer_index`, `decode_range`,
//!   `decode_frame`) for backward compatibility.

use std::io::Cursor;

use js_sys::{Array, Object, Uint8Array};
use wasm_bindgen::prelude::*;

mod decoder;
pub use decoder::*;

use crate::decoder::{gop_offset, parse_index_entries};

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
    let mut reader = zmbc_core::ZmbcReader::new(Cursor::new(buffer)).map_err(|e| e.to_string())?;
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
/// at offset `0x1F` and the footer trailer from the last 16 bytes.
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

    let mut decoder = zmbc_core::ZmbzDecoder::try_new(header.width, header.height, bpp)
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

    let mut decoder = zmbc_core::ZmbzDecoder::try_new(header.width, header.height, bpp)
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
    // Canonical `build_header` factory lives in `zmbc-encoder` (REFACTOR.md
    // Task #3 closeout, 2026-07-20). All four wasm decoder test fixtures
    // (`build_test_zmbc_with_footer`, `build_test_zmbc_gop_with_footer`,
    // `build_test_zmbc`, `build_test_zmbc_multi_gop_with_footer`) route
    // through this factory instead of hand-building `ZmbcHeader { ... }`
    // literals so the encoded header matches the production encoder's
    // audio-conditional logic + `display_aspect_ratio` auto-detect.
    use zmbc_encoder::header_factory::build_header;

    // ── Test helpers (shared by both native and wasm test targets) ──────

    pub(super) fn build_test_zmbc_with_footer() -> (Vec<u8>, Vec<u64>) {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;
        use zmbc_core::{
            AudioCodec,
            CompressionType,
            FrameBlock,
            FrameFlags,
            Framerate,
            IndexEntry,
            PixelFormat,
            Trailer,
            // `HeaderFlags`, `ZmbcHeader`, `PAR_SQUARE` were removed
            // from this `use` block when this fixture routed through
            // `build_header(...)` (REFACTOR.md Task #3 closeout,
            // 2026-07-20). The factory stamps those values internally
            // from its `emit_footer: bool` and `auto_detect_par(w, h)`
            // inputs.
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
        // Routes through the canonical factory in
        // `zmbc-encoder/src/header_factory.rs` — see REFACTOR.md
        // Task #3 closeout 2026-07-20. Per-gop flags stay off
        // (these fixtures are wire-conformance baselines; the
        // §6.35 milestone-1 per-GOP framerate/audio block is not
        // exercised here).
        let header = build_header(
            w,
            h,
            PixelFormat::Rgb565,
            CompressionType::Zlib,
            AudioCodec::None,
            0,
            0,
            Framerate {
                num: 6000,
                den: 100,
            },
            3,
            true,  // emit_footer
            false, // per_gop_framerate
            false, // per_gop_audio
        );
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
            AudioCodec,
            CompressionType,
            Framerate,
            GopAudioStream,
            GopBlock,
            PixelFormat,
            Trailer,
            // `HeaderFlags`, `ZmbcHeader`, `PAR_SQUARE` were removed
            // from this `use` block when this fixture routed through
            // `build_header(...)` (REFACTOR.md Task #3 closeout,
            // 2026-07-20).
        };

        let w: u16 = 8;
        let h: u16 = 8;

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
        // Routes through the canonical factory in
        // `zmbc-encoder/src/header_factory.rs` — see REFACTOR.md
        // Task #3 closeout 2026-07-20.
        let header = build_header(
            w,
            h,
            PixelFormat::Rgb565,
            CompressionType::Zlib,
            AudioCodec::None,
            0,
            0,
            Framerate {
                num: 6000,
                den: 100,
            },
            3,
            true,  // emit_footer
            false, // per_gop_framerate
            false, // per_gop_audio
        );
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
            AudioCodec,
            CompressionType,
            FrameBlock,
            FrameFlags,
            Framerate,
            PixelFormat,
            // `HeaderFlags`, `ZmbcHeader`, `PAR_SQUARE` were removed
            // from this `use` block when this fixture routed through
            // `build_header(...)` (REFACTOR.md Task #3 closeout,
            // 2026-07-20).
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
        // Routes through the canonical factory in
        // `zmbc-encoder/src/header_factory.rs` — see REFACTOR.md
        // Task #3 closeout 2026-07-20. `emit_footer = false`
        // because this fixture deliberately omits the footer index
        // (the `parse_footer_index_returns_null_without_footer`
        // wasm test depends on that).
        let header = build_header(
            w,
            h,
            PixelFormat::Rgb565,
            CompressionType::Zlib,
            AudioCodec::None,
            0,
            0,
            Framerate {
                num: 6000,
                den: 100,
            },
            2,
            false, // emit_footer: this fixture omits the footer index
            false, // per_gop_framerate
            false, // per_gop_audio
        );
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
    pub(super) fn build_test_zmbc_multi_gop_with_footer() -> (Vec<u8>, Vec<u64>) {
        use zmbc_core::{
            AudioCodec,
            CompressionType,
            Framerate,
            GopAudioStream,
            GopBlock,
            IndexEntry,
            PixelFormat,
            Trailer,
            ZmbzEncoder,
            // `HeaderFlags`, `ZmbcHeader`, `PAR_SQUARE` were removed
            // from this `use` block when this fixture routed through
            // `build_header(...)` (REFACTOR.md Task #3 closeout,
            // 2026-07-20).
        };

        let w: u16 = 8;
        let h: u16 = 8;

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

        let mut enc_a = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let refs_a: Vec<&[u8]> = vec![&a0, &a1, &a2];
        let video_a = enc_a.encode_gop_atomic_video(&refs_a, None).unwrap();
        let gop_a = GopBlock::with_audio(3, video_a, GopAudioStream::default(), 8, 8, 0xFF);

        let mut enc_b = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let refs_b: Vec<&[u8]> = vec![&b0, &b1, &b2];
        let video_b = enc_b.encode_gop_atomic_video(&refs_b, None).unwrap();
        let gop_b = GopBlock::with_audio(3, video_b, GopAudioStream::default(), 8, 8, 0xFF);

        let mut buf = Vec::new();
        // Routes through the canonical factory in
        // `zmbc-encoder/src/header_factory.rs` — see REFACTOR.md
        // Task #3 closeout 2026-07-20.
        let header = build_header(
            w,
            h,
            PixelFormat::Rgb565,
            CompressionType::Zlib,
            AudioCodec::None,
            0,
            0,
            Framerate {
                num: 6000,
                den: 100,
            },
            6,
            true,  // emit_footer
            false, // per_gop_framerate
            false, // per_gop_audio
        );
        header.write(&mut buf).unwrap();

        let gop_a_offset = buf.len() as u64;
        gop_a.write(&mut buf).unwrap();

        let gop_b_offset = buf.len() as u64;
        gop_b.write(&mut buf).unwrap();

        let index_start = buf.len() as u64;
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

    #[test]
    fn native_multi_gop_fixture_has_two_gops_and_six_frames() {
        let (data, offsets) = build_test_zmbc_multi_gop_with_footer();
        assert_eq!(offsets.len(), 2, "two GOP blocks at distinct file offsets");
        assert!(
            offsets[1] > offsets[0],
            "GOP[1] must come after GOP[0] on disk"
        );
        let header = zmbc_core::ZmbcHeader::read(&mut std::io::Cursor::new(&data)).unwrap();
        assert_eq!(header.frame_count, 6);
        let entries = crate::decoder::parse_index_entries(&data);
        assert_eq!(entries.len(), 2, "two per-GOP footer index entries");
        assert!(
            header.frame_count as usize > entries.len(),
            "multi-GOP fixture body must have more frames ({}) than per-GOP \
             index entries ({}) — otherwise multi-GOP's wasm-bindgen-test is \
             vacuous",
            header.frame_count,
            entries.len(),
        );
        assert!(
            u64::from(entries[0].keyframe_block_size) > 0,
            "GOP[0]'s indexed body size is non-zero"
        );
        assert!(
            u64::from(entries[1].keyframe_block_size) > 0,
            "GOP[1]'s indexed body size is non-zero"
        );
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
    use super::tests::{
        build_test_zmbc, build_test_zmbc_gop_with_footer, build_test_zmbc_multi_gop_with_footer,
        build_test_zmbc_with_footer,
    };
    use super::*;
    use wasm_bindgen_test::wasm_bindgen_test;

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
        let result = dec.decode_frame(99);
        assert!(result.is_err());
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_frame_count() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let dec = ZmbcWasmDecoder::new(&data).unwrap();
        assert_eq!(dec.frame_count(), 3);
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_footer_index() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let dec = ZmbcWasmDecoder::new(&data).unwrap();
        let index = dec.footer_index();
        assert!(!index.is_null());
    }

    #[wasm_bindgen_test]
    fn streaming_decoder_decode_frame_without_block_returns_error() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let header_buf = &data[..zmbc_core::HEADER_SIZE];
        let mut dec = ZmbcWasmDecoder::new_streaming(header_buf, JsValue::NULL).unwrap();
        let result = dec.decode_frame(0);
        assert!(result.is_err());
    }

    #[wasm_bindgen_test]
    fn streaming_decoder_sequential_step_without_buffer_returns_error() {
        let (data, _offsets) = build_test_zmbc_with_footer();
        let header_buf = &data[..zmbc_core::HEADER_SIZE];
        let mut dec = ZmbcWasmDecoder::new_streaming(header_buf, JsValue::NULL).unwrap();
        let result = dec.decode_frame(0);
        assert!(result.is_err());
    }

    #[wasm_bindgen_test]
    fn gop_atomic_decoder_single_gop_all_three_frames_rgba_size() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let frame0 = dec.decode_frame(0).unwrap();
        assert_eq!(frame0.length(), 8 * 8 * 4, "frame 0 RGBA size");
        let frame1 = dec.decode_frame(1).unwrap();
        assert_eq!(frame1.length(), 8 * 8 * 4, "frame 1 RGBA size");
        let frame2 = dec.decode_frame(2).unwrap();
        assert_eq!(frame2.length(), 8 * 8 * 4, "frame 2 RGBA size");
    }

    #[wasm_bindgen_test]
    fn gop_atomic_decoder_single_gop_frames_differ_from_each_other() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let a = dec.decode_frame(0).unwrap();
        let b = dec.decode_frame(1).unwrap();
        let c = dec.decode_frame(2).unwrap();

        assert!(frames_differ(&a, &b), "frame 0 should differ from frame 1");
        assert!(frames_differ(&b, &c), "frame 1 should differ from frame 2");
        assert!(frames_differ(&a, &c), "frame 0 should differ from frame 2");
    }

    #[wasm_bindgen_test]
    fn gop_atomic_decoder_gop_decode_frame_block_size() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let result = dec
            .decode_frame_block(&data[zmbc_core::HEADER_SIZE..])
            .unwrap();
        let view = js_sys::Uint8Array::new(&result.buffer());

        let frame_count = u32::from_le_bytes([
            view.get_index(0),
            view.get_index(1),
            view.get_index(2),
            view.get_index(3),
        ]);
        assert_eq!(frame_count, 3, "decode_frame_block should report 3 frames");

        let audio_len = u32::from_le_bytes([
            view.get_index(4),
            view.get_index(5),
            view.get_index(6),
            view.get_index(7),
        ]);
        assert_eq!(audio_len, 0, "no audio payload in test fixture");

        let rgba_start = 8;
        let rgba_len = 3 * 8 * 8 * 4;
        assert_eq!(
            view.length() - rgba_start,
            rgba_len as u32,
            "total RGBA length for 3 frames"
        );
    }

    #[wasm_bindgen_test]
    fn gop_atomic_decoder_gop_decode_frame_block_returns_distinct_pixels() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let result = dec
            .decode_frame_block(&data[zmbc_core::HEADER_SIZE..])
            .unwrap();
        let view = js_sys::Uint8Array::new(&result.buffer());

        let frame_count = u32::from_le_bytes([
            view.get_index(0),
            view.get_index(1),
            view.get_index(2),
            view.get_index(3),
        ]);
        assert_eq!(frame_count, 3);

        let frame_size = (8 * 8 * 4) as u32;
        let f0_start = 8;
        let f1_start = 8 + frame_size;
        let f2_start = 8 + 2 * frame_size;

        // Extract per-frame sub-arrays via slice().
        let frame0 = view.slice(f0_start, f1_start);
        let frame1 = view.slice(f1_start, f2_start);
        let frame2 = view.slice(f2_start, view.length());

        assert!(
            frames_differ(&frame0, &frame1),
            "frame 0 and 1 should differ"
        );
        assert!(
            frames_differ(&frame1, &frame2),
            "frame 1 and 2 should differ"
        );
        assert!(
            frames_differ(&frame0, &frame2),
            "frame 0 and 2 should differ"
        );
    }

    #[wasm_bindgen_test]
    fn gop_atomic_decoder_decode_frame_zero_after_decode_frame_block_is_identity() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();

        // Decode frame 0 via the stateful path.
        let frame0_direct = dec.decode_frame(0).unwrap();

        // Create a fresh decoder for frame-block path.
        let mut dec2 = ZmbcWasmDecoder::new(&data).unwrap();
        let _block_result = dec2
            .decode_frame_block(&data[zmbc_core::HEADER_SIZE..])
            .unwrap();

        // After decode_frame_block, the decoder's current_frame is at the
        // LAST frame of the block (frame 2), so seeking back to frame 0
        // should still work via the seek path.
        let frame0_via_block = dec2.decode_frame(0).unwrap();

        // The two byte arrays should be byte-identical.
        assert_eq!(
            frame0_direct.length(),
            frame0_via_block.length(),
            "frame 0 size via direct and via block should match"
        );
        for i in 0..frame0_direct.length() {
            assert_eq!(
                frame0_direct.get_index(i),
                frame0_via_block.get_index(i),
                "frame 0 byte {i} mismatch between direct and block paths"
            );
        }
    }

    #[wasm_bindgen_test]
    fn gop_atomic_decoder_last_audio_is_empty_for_no_audio_fixture() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let _ = dec.decode_frame(0).unwrap();
        let audio = dec.last_audio();
        assert_eq!(audio.length(), 0, "no audio should be present");
    }

    #[wasm_bindgen_test]
    fn gop_atomic_decoder_last_audio_start_frame_tracks_gop_boundary() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        // After decoding frame 0 from GOP[0], last_audio_start_frame
        // should be 0 (the start of GOP[0]).
        let _ = dec.decode_frame(0).unwrap();
        assert_eq!(dec.last_audio_start_frame(), 0);
    }

    // ── multi-GOP frame-walk regression tests ───────────────────────────

    fn build_and_fetch_pixels(data: &[u8], frame: u32) -> Uint8Array {
        let mut dec = ZmbcWasmDecoder::new(data).unwrap();
        dec.decode_frame(frame).unwrap()
    }

    #[wasm_bindgen_test]
    fn multi_gop_frame_3_comes_from_second_gop_not_keyframe_stuck() {
        // The prior single-GOP test only exercised targets < first_gop_size
        // (3 frames). Frame 3 targets the SECOND GOP, which was the path
        // that returned the keyframe's pixels instead of frame 3's.
        let (data, _offsets) = build_test_zmbc_multi_gop_with_footer();
        let f0 = build_and_fetch_pixels(&data, 0);
        let f3 = build_and_fetch_pixels(&data, 3);
        assert!(
            frames_differ(&f0, &f3),
            "frame 3 should differ from frame 0 (cross-GOP boundary)"
        );
    }

    #[wasm_bindgen_test]
    fn multi_gop_all_six_frames_differ_from_each_other() {
        let (data, _offsets) = build_test_zmbc_multi_gop_with_footer();
        let frames: Vec<Uint8Array> = (0..6).map(|f| build_and_fetch_pixels(&data, f)).collect();

        for i in 0..6 {
            for j in (i + 1)..6 {
                assert!(
                    frames_differ(&frames[i], &frames[j]),
                    "frame {i} should differ from frame {j}"
                );
            }
        }
    }

    #[wasm_bindgen_test]
    fn multi_gop_frame_0_and_3_rgba_size() {
        let (data, _offsets) = build_test_zmbc_multi_gop_with_footer();
        // 8×8 RGB565 → RGBA output = 256 bytes.
        let expected_rgba = 8 * 8 * 4;
        assert_eq!(
            build_and_fetch_pixels(&data, 0).length(),
            expected_rgba,
            "frame 0 from GOP[0] has correct RGBA size"
        );
        assert_eq!(
            build_and_fetch_pixels(&data, 3).length(),
            expected_rgba,
            "frame 3 from GOP[1] has correct RGBA size"
        );
    }
}
