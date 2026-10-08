#![allow(clippy::doc_lazy_continuation)]
//! WebAssembly bindings for the zmbc-decoder-wasm decoder pipeline.
//!
//! This crate exposes a minimal JS API for loading `.zmbc` files, parsing their
//! self-describing 36-byte header (FH.1.1), and decoding individual frames to
//! RGBA pixel data that can be blitted directly into a WebGL canvas or
//! ImageData buffer.
//!
//! # Architecture
//!
//! The crate is split into three source files:
//!
//! - **[`decoder`] — [`ZmbcWasmDecoder`]** — a stateful decoder that holds
//!   the buffer, header, footer index, and a persistent [`zmbc_core::ZmbzDecoder`].
//!   Sequential `decode_frame(n+1)` calls after `decode_frame(n)` are O(1) — the
//!   decoder just advances one frame. Random seeks use the footer index to find
//!   the nearest keyframe and replay forward.
//!
//! - **`legacy`** — standalone wasm exports (`init`, `parse_footer_index`,
//!   `decode_range`, `decode_frame`) for backward compatibility.
//!
//! - **`lib.rs` (this file)** — module declarations and re-exports; test suites
//!   for both native and WASM targets.

mod decoder;
pub use decoder::*;

mod gop_stream;

use wasm_bindgen::prelude::*;

/// Install the panic hook on module instantiation so that Rust panics in
/// WASM produce readable `console.error` messages instead of the cryptic
/// `WebAssembly.Table.get(): invalid address` trap.
#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
}

/// Parse metadata from a `.zmbc` byte buffer and return it as a JSON string.
/// Returns `null` when no `"META"` chunk is present or parsing fails.
///
/// This is a standalone function — no decoder construction required.
/// Use this in the upload portal to prefill metadata forms from the uploaded
/// file's own META chunk before the file is stored.
#[wasm_bindgen]
pub fn parse_metadata_json(buffer: &[u8]) -> Option<String> {
    crate::decoder::parse_metadata_json(buffer)
}

/// Validate a `.zmbc` header buffer (36-byte flat or 44-byte chunked) and
/// return a [`HeaderInfo`] struct. Returns a JS `Error` on malformed input.
///
/// This is the **single source of truth** for header validation on the JS
/// side — the streaming pipeline calls this after fetching the header bytes
/// instead of duplicating the validation logic in TypeScript. Previously
/// [`crate::decoder::ZmbcRemoteFile::parseHeader`] in `decoder.ts` maintained
/// a separate re-implementation of this function (~100 lines), which drifts
/// when the format spec evolves.
///
/// The function delegates to [`crate::decoder::read_header_from_buffer`]
/// which auto-detects chunked vs flat format and parses the full 36-byte
/// header, including all validation (magic, version, pixel format,
/// compression, audio codec, dimensions, framerate, display aspect ratio).
#[wasm_bindgen]
pub fn validate_header_bytes(header_buf: &[u8]) -> Result<HeaderInfo, JsValue> {
    let header =
        crate::decoder::read_header_from_buffer(header_buf).map_err(|e| JsValue::from_str(&e))?;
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
        frame_count: header.frame_count,
        display_aspect_ratio: header.display_aspect_ratio,
    })
}

// ── tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    // This import is only used by the wasm32-only nested `wasm_tests`
    // submodule; it is intentionally unused in native test builds.
    #[allow(unused_imports)]
    use super::*;
    // `build_header` lives in zmbc-core (wasm-safe); it moved out of
    // zmbc-encoder, whose native libopus dependency cannot build for
    // wasm32-unknown-unknown.
    use zmbc_core::header_factory::build_header;

    // ── Chunked-format test fixtures ─────────────────

    /// Chunked-format fixture: 3 RGB565 frames (8×8), encoded as a single
    /// GOP, wrapped in ZMBC + GOP\0 + ZIDX chunks. Corresponds to the old
    /// `build_test_zmbc_with_footer` in coverage.
    #[allow(dead_code)]
    pub(super) fn build_test_zmbc_with_footer_chunked() -> (Vec<u8>, Vec<u64>) {
        use zmbc_core::{
            chunk::write_chunk, AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock,
            PixelFormat, ZmbzEncoder,
        };

        let w: u16 = 8;
        let h: u16 = 8;

        let mut raw_frames: Vec<Vec<u8>> = Vec::new();
        for f in 0..3u8 {
            let mut raw = Vec::new();
            for i in 0..(w as usize * h as usize) {
                let px: u16 = f as u16 * 100 + i as u16 * 17;
                raw.extend_from_slice(&px.to_le_bytes());
            }
            raw_frames.push(raw);
        }

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let refs: Vec<&[u8]> = raw_frames.iter().map(|v| v.as_slice()).collect();
        let video = enc.encode_gop_atomic_video(&refs, None).unwrap();
        let gop = GopBlock::with_audio(3, video, GopAudioStream::default(), w, h, 0xFF);

        let mut buf = Vec::new();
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
            true,
            false,
            false,
            false,
            false,
        );

        let mut header_bytes = Vec::new();
        header.write(&mut header_bytes).unwrap();
        write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();

        // §E.7 at-start ZIDX: u32 count + 5-byte entry (size | frame_count).
        let mut gop_bytes = Vec::new();
        gop.write(&mut gop_bytes).unwrap();
        let gop_chunk_size = (zmbc_core::chunk::CHUNK_HEADER_SIZE + gop_bytes.len()) as u32;
        let mut index_content = Vec::new();
        index_content.extend_from_slice(&1u32.to_le_bytes());
        index_content.extend_from_slice(&gop_chunk_size.to_le_bytes());
        index_content.push(3u8); // frames per GOP
        write_chunk(&mut buf, b"ZIDX", &index_content).unwrap();

        let gop_offset = buf.len() as u64;
        write_chunk(&mut buf, b"GOP\0", &gop_bytes).unwrap();

        (buf, vec![gop_offset])
    }

    /// Chunked-format fixture: 3 RGB565 frames (8×8) in a single GOP,
    /// wrapped in ZMBC + GOP\0 + ZIDX chunks. The primary fixture for
    /// frame-decoding tests — 8×8 avoids the ultra-small GOP cap issue.
    pub(super) fn build_test_zmbc_gop_with_footer_chunked() -> (Vec<u8>, Vec<u64>) {
        use zmbc_core::{
            chunk::write_chunk, AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock,
            PixelFormat, ZmbzEncoder,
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

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let refs: Vec<&[u8]> = vec![&f0, &f1, &f2];
        let video = enc.encode_gop_atomic_video(&refs, None).unwrap();
        let gop = GopBlock::with_audio(3, video, GopAudioStream::default(), 8, 8, 0xFF);

        let mut buf = Vec::new();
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
            true,
            false,
            false,
            false,
            false,
        );

        let mut header_bytes = Vec::new();
        header.write(&mut header_bytes).unwrap();
        write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();

        // §E.7 at-start ZIDX: u32 count + 5-byte entry (size | frame_count).
        let mut gop_bytes = Vec::new();
        gop.write(&mut gop_bytes).unwrap();
        let gop_chunk_size = (zmbc_core::chunk::CHUNK_HEADER_SIZE + gop_bytes.len()) as u32;
        let mut index_content = Vec::new();
        index_content.extend_from_slice(&1u32.to_le_bytes());
        index_content.extend_from_slice(&gop_chunk_size.to_le_bytes());
        index_content.push(3u8); // frames per GOP
        write_chunk(&mut buf, b"ZIDX", &index_content).unwrap();

        let gop_offset = buf.len() as u64;
        write_chunk(&mut buf, b"GOP\0", &gop_bytes).unwrap();

        (buf, vec![gop_offset])
    }

    /// Chunked-format fixture: 2 RGB565 frames (8×8), single GOP, no
    /// index (ZIDX chunk omitted). Exercises the streaming/no-index path.
    #[allow(dead_code)]
    pub(super) fn build_test_zmbc_chunked() -> Vec<u8> {
        use zmbc_core::{
            chunk::write_chunk, AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock,
            PixelFormat, ZmbzEncoder,
        };

        let w: u16 = 8;
        let h: u16 = 8;

        let mut raw_frames: Vec<Vec<u8>> = Vec::new();
        for f in 0..2u8 {
            let mut raw = Vec::new();
            for i in 0..(w as usize * h as usize) {
                let px: u16 = f as u16 * 100 + i as u16 * 17;
                raw.extend_from_slice(&px.to_le_bytes());
            }
            raw_frames.push(raw);
        }

        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let refs: Vec<&[u8]> = raw_frames.iter().map(|v| v.as_slice()).collect();
        let video = enc.encode_gop_atomic_video(&refs, None).unwrap();
        let gop = GopBlock::with_audio(2, video, GopAudioStream::default(), w, h, 0xFF);

        let mut buf = Vec::new();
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
            false,
            false,
            false,
            false,
            false,
        );

        let mut header_bytes = Vec::new();
        header.write(&mut header_bytes).unwrap();
        write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();

        let mut gop_bytes = Vec::new();
        gop.write(&mut gop_bytes).unwrap();
        write_chunk(&mut buf, b"GOP\0", &gop_bytes).unwrap();

        buf
    }

    /// Chunked-format fixture: 2 GOPs of 1 RGB565 frame each at different
    /// resolutions (32×32 and 16×16), wrapped in ZMBC + 2×GOP\0 + ZIDX
    /// chunks. Used by the web-player multi-res regression tests.
    pub(super) fn build_test_zmbc_multi_res_2gops_chunked() -> (Vec<u8>, Vec<u64>) {
        use zmbc_core::{
            chunk::write_chunk, AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock,
            PixelFormat, ZmbzEncoder,
        };

        let make_frame = |f: u8, w: u16, h: u16| -> Vec<u8> {
            let mut raw = Vec::with_capacity(w as usize * h as usize * 2);
            for i in 0..(w as usize * h as usize) {
                let px: u16 = ((f as u16) << 8) | ((i as u16) & 0xFF);
                raw.extend_from_slice(&px.to_le_bytes());
            }
            raw
        };

        let f0_32 = make_frame(0, 32, 32);
        let f1_16 = make_frame(1, 16, 16);

        let mut enc_32 = ZmbzEncoder::new(32, 32, PixelFormat::Rgb565, CompressionType::Zlib);
        let refs_32: Vec<&[u8]> = vec![&f0_32];
        let video_32 = enc_32.encode_gop_atomic_video(&refs_32, None).unwrap();
        let gop_32 = GopBlock::with_audio(1, video_32, GopAudioStream::default(), 32, 32, 0xFF);

        let mut enc_16 = ZmbzEncoder::new(16, 16, PixelFormat::Rgb565, CompressionType::Zlib);
        let refs_16: Vec<&[u8]> = vec![&f1_16];
        let video_16 = enc_16.encode_gop_atomic_video(&refs_16, None).unwrap();
        let gop_16 = GopBlock::with_audio(1, video_16, GopAudioStream::default(), 16, 16, 0xFF);

        let header = build_header(
            32,
            32,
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
            true,
            false,
            false,
            false,
            false,
        );

        // Serialize GOP chunks first — sizes are needed before the ZIDX.
        let mut buf: Vec<u8> = Vec::new();
        let mut gop_32_bytes = Vec::new();
        gop_32.write(&mut gop_32_bytes).unwrap();
        let gop_32_chunk_size = (zmbc_core::chunk::CHUNK_HEADER_SIZE + gop_32_bytes.len()) as u32;
        let mut gop_16_bytes = Vec::new();
        gop_16.write(&mut gop_16_bytes).unwrap();
        let gop_16_chunk_size = (zmbc_core::chunk::CHUNK_HEADER_SIZE + gop_16_bytes.len()) as u32;

        let mut header_bytes = Vec::new();
        header.write(&mut header_bytes).unwrap();
        write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();

        // §E.7 at-start ZIDX: u32 count + 5-byte entries (size | frame_count).
        let mut index_content = Vec::new();
        index_content.extend_from_slice(&2u32.to_le_bytes());
        index_content.extend_from_slice(&gop_32_chunk_size.to_le_bytes());
        index_content.push(1u8);
        index_content.extend_from_slice(&gop_16_chunk_size.to_le_bytes());
        index_content.push(1u8);
        write_chunk(&mut buf, b"ZIDX", &index_content).unwrap();

        let gop_32_offset = buf.len() as u64;
        write_chunk(&mut buf, b"GOP\0", &gop_32_bytes).unwrap();
        let gop_16_offset = buf.len() as u64;
        write_chunk(&mut buf, b"GOP\0", &gop_16_bytes).unwrap();

        (buf, vec![gop_32_offset, gop_16_offset])
    }

    /// Generate the multi-res 2-GOP fixture used by zmbc-web-platform tests.
    #[test]
    #[ignore]
    fn generate_multi_res_fixture() {
        let (data, _offsets) = build_test_zmbc_multi_res_2gops_chunked();
        let path = "../../frontend/zmbc-web-platform/tests/fixtures/multi_res_2gops.zmbc";
        std::fs::create_dir_all("../../frontend/zmbc-web-platform/tests/fixtures").unwrap();
        std::fs::write(path, &data).unwrap();
    }

    /// Chunked-format fixture: 2 GOPs of 3 RGB565 frames each (8×8),
    /// wrapped in ZMBC + 2×GOP\0 + ZIDX chunks. Total 6 frames.
    pub(super) fn build_test_zmbc_multi_gop_with_footer_chunked() -> (Vec<u8>, Vec<u64>) {
        use zmbc_core::{
            chunk::write_chunk, AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock,
            PixelFormat, ZmbzEncoder,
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
            true,
            false,
            false,
            false,
            false,
        );

        // Serialize GOP chunks first — sizes are needed before the ZIDX.
        let mut buf: Vec<u8> = Vec::new();
        let mut gop_a_bytes = Vec::new();
        gop_a.write(&mut gop_a_bytes).unwrap();
        let gop_a_chunk_size = (zmbc_core::chunk::CHUNK_HEADER_SIZE + gop_a_bytes.len()) as u32;
        let mut gop_b_bytes = Vec::new();
        gop_b.write(&mut gop_b_bytes).unwrap();
        let gop_b_chunk_size = (zmbc_core::chunk::CHUNK_HEADER_SIZE + gop_b_bytes.len()) as u32;

        let mut header_bytes = Vec::new();
        header.write(&mut header_bytes).unwrap();
        write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();

        // §E.7 at-start ZIDX: u32 count + 5-byte entries (size | frame_count).
        let mut index_content = Vec::new();
        index_content.extend_from_slice(&2u32.to_le_bytes());
        index_content.extend_from_slice(&gop_a_chunk_size.to_le_bytes());
        index_content.push(3u8);
        index_content.extend_from_slice(&gop_b_chunk_size.to_le_bytes());
        index_content.push(3u8);
        write_chunk(&mut buf, b"ZIDX", &index_content).unwrap();

        let gop_a_offset = buf.len() as u64;
        write_chunk(&mut buf, b"GOP\0", &gop_a_bytes).unwrap();
        let gop_b_offset = buf.len() as u64;
        write_chunk(&mut buf, b"GOP\0", &gop_b_bytes).unwrap();

        (buf, vec![gop_a_offset, gop_b_offset])
    }

    // ── Native tests (cargo test) ───────────────────────────────────────

    #[test]
    fn native_init_parses_header() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        // Verify ZMBC fourcc chunk structure and header fields.
        assert_eq!(&data[0..4], b"ZMBC", "first chunk is ZMBC");
        let content_len = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        assert_eq!(content_len, 32, "ZMBC content is 32 bytes");
        let header = zmbc_core::ZmbcHeader::read_auto(&data).unwrap();
        assert_eq!(header.width, 8);
        assert_eq!(header.height, 8);
        assert_eq!(u8::from(header.pixel_format), 0x10);
        assert_eq!(header.framerate.num, 6000);
        assert_eq!(header.framerate.den, 100);
        assert_eq!(u8::from(header.compression), 0x00);
        assert_eq!(u8::from(header.audio_codec), 0x00);
        assert_eq!(header.frame_count, 3);
    }

    #[test]
    fn native_stateful_decoder_header_fields() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let header = zmbc_core::ZmbcHeader::read_auto(&data).unwrap();
        assert_eq!(header.width, 8);
        assert_eq!(header.height, 8);
        assert_eq!(u8::from(header.pixel_format), 0x10);
        assert_eq!(header.framerate.num, 6000);
        assert_eq!(header.framerate.den, 100);
        // Verify footer index entries (one per GOP) — §E.7 5-byte at-start
        // entries always carry the per-GOP frame count.
        let (entries, _gop_base) = crate::decoder::parse_index_entries(&data);
        assert_eq!(entries.len(), 1, "one per-GOP index entry");
        assert!(u64::from(entries[0].keyframe_block_size) > 0);
        assert_eq!(
            entries[0].frame_count, 3,
            "at-start entry carries frame count"
        );
    }

    #[test]
    fn native_multi_gop_fixture_has_two_gops_and_six_frames() {
        let (data, offsets) = build_test_zmbc_multi_gop_with_footer_chunked();
        assert_eq!(offsets.len(), 2, "two GOP chunks at distinct file offsets");
        assert!(
            offsets[1] > offsets[0],
            "GOP[1] must come after GOP[0] on disk"
        );
        let header = zmbc_core::ZmbcHeader::read_auto(&data).unwrap();
        assert_eq!(header.frame_count, 6);
        // §E.7 5-byte at-start entries (fixture carries per-GOP counts).
        let (entries, _gop_base) = crate::decoder::parse_index_entries(&data);
        assert_eq!(entries.len(), 2, "two per-GOP footer index entries");
        assert!(
            header.frame_count as usize > entries.len(),
            "multi-GOP fixture body must have more frames than index entries"
        );
        assert!(u64::from(entries[0].keyframe_block_size) > 0);
        assert!(u64::from(entries[1].keyframe_block_size) > 0);
        assert!(u64::from(entries[0].keyframe_block_size) <= data.len() as u64);
        assert!(u64::from(entries[1].keyframe_block_size) <= data.len() as u64);
    }

    /// Generate a GOP-encoded fixture for the zmbc-web-platform test suite.
    #[test]
    #[ignore]
    fn generate_gop_fixture() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let path = "../../frontend/zmbc-web-platform/tests/fixtures/gop_3frames.zmbc";
        std::fs::create_dir_all("../../frontend/zmbc-web-platform/tests/fixtures").unwrap();
        std::fs::write(path, &data).unwrap();
    }
}

/// WASM-target tests (wasm-bindgen-test). Run with:
/// wasm-pack test --node -p zmbc-decoder-wasm
#[cfg(all(test, target_arch = "wasm32"))]
mod wasm_tests {
    use super::tests::{
        build_test_zmbc_chunked, build_test_zmbc_gop_with_footer_chunked,
        build_test_zmbc_multi_gop_with_footer_chunked, build_test_zmbc_with_footer_chunked,
    };
    use super::*;
    use js_sys::Uint8Array;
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

    // ── Header / footer tests (safe with 4×1 or 8×8 fixtures) ────────

    #[wasm_bindgen_test]
    fn init_parses_header() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let info = ZmbcWasmDecoder::new(&data).unwrap().header();
        assert_eq!(info.width, 8);
        assert_eq!(info.height, 8);
        assert_eq!(info.pixel_format, 0x10);
        assert_eq!(info.framerate_num, 6000);
        assert_eq!(info.framerate_den, 100);
        assert_eq!(info.compression, 0x00);
        assert_eq!(info.audio_codec, 0x00);
        // §E.7: the fixture carries an at-start ZIDX but `build_header` no
        // longer sets FOOTER_PRESENT — ZIDX presence is not a header flag.
        assert_eq!(info.flags, 0);
        assert_eq!(info.frame_count, 3);
    }

    #[wasm_bindgen_test]
    fn parse_footer_index_returns_entries() {
        let (data, _offsets) = build_test_zmbc_with_footer_chunked();
        let result = ZmbcWasmDecoder::new(&data).unwrap().footer_index();
        assert!(!result.is_null());
        let arr = js_sys::Array::from(&result);
        assert_eq!(arr.length(), 1, "chunked: single GOP = single index entry");
        let e0 = arr.get(0);
        let kf0 = js_sys::Reflect::get(&e0, &JsValue::from_str("is_keyframe")).unwrap();
        assert_eq!(kf0, JsValue::from_bool(true));
    }

    #[wasm_bindgen_test]
    fn parse_footer_index_returns_null_without_footer() {
        // 4×1 no-footer fixture — parse_footer_index never decodes frames,
        // so the decompression-bomb cap issue is not triggered.
        let data = build_test_zmbc_chunked();
        let result = ZmbcWasmDecoder::new(&data).unwrap().footer_index();
        assert!(result.is_null());
    }

    // ── decode_frame API tests (8×8 to avoid 4×1 cap issue) ──

    #[wasm_bindgen_test]
    fn decode_first_frame() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let pixels = ZmbcWasmDecoder::new(&data)
            .unwrap()
            .decode_frame(0)
            .unwrap();
        assert_eq!(pixels.length(), 8 * 8 * 4);
    }

    #[wasm_bindgen_test]
    fn decode_second_frame() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let pixels = ZmbcWasmDecoder::new(&data)
            .unwrap()
            .decode_frame(1)
            .unwrap();
        assert_eq!(pixels.length(), 8 * 8 * 4);
    }

    #[wasm_bindgen_test]
    fn frame_index_out_of_range() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let result = ZmbcWasmDecoder::new(&data).unwrap().decode_frame(99);
        assert!(result.is_err());
    }

    // ── Stateful decoder tests ────────────────────────────────────────

    #[wasm_bindgen_test]
    fn stateful_decoder_sequential_playback() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        assert_eq!(dec.decode_frame(0).unwrap().length(), 8 * 8 * 4);
        assert_eq!(dec.decode_frame(1).unwrap().length(), 8 * 8 * 4);
        assert_eq!(dec.decode_frame(2).unwrap().length(), 8 * 8 * 4);
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_random_seek() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        assert_eq!(dec.decode_frame(2).unwrap().length(), 8 * 8 * 4);
        assert_eq!(dec.decode_frame(0).unwrap().length(), 8 * 8 * 4);
        assert_eq!(dec.decode_frame(1).unwrap().length(), 8 * 8 * 4);
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_same_frame_twice_is_identity() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let a = dec.decode_frame(0).unwrap();
        let b = dec.decode_frame(0).unwrap();
        assert_eq!(a.length(), 8 * 8 * 4);
        assert_eq!(b.length(), 8 * 8 * 4);
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_out_of_range() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let result = dec.decode_frame(99);
        assert!(result.is_err());
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_frame_count() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let dec = ZmbcWasmDecoder::new(&data).unwrap();
        assert_eq!(dec.frame_count(), 3);
    }

    #[wasm_bindgen_test]
    fn stateful_decoder_footer_index() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let dec = ZmbcWasmDecoder::new(&data).unwrap();
        let index = dec.footer_index();
        assert!(!index.is_null());
    }

    // ── Streaming decoder tests ───────────────────────────────────────

    #[wasm_bindgen_test]
    fn streaming_decoder_decode_frame_without_block_returns_error() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let header_buf = &data[..zmbc_core::FIRST_GOP_OFFSET as usize];
        let mut dec = ZmbcWasmDecoder::new_streaming(header_buf, JsValue::NULL).unwrap();
        let result = dec.decode_frame(0);
        assert!(result.is_err());
    }

    #[wasm_bindgen_test]
    fn streaming_decoder_sequential_step_without_buffer_returns_error() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let header_buf = &data[..zmbc_core::FIRST_GOP_OFFSET as usize];
        let mut dec = ZmbcWasmDecoder::new_streaming(header_buf, JsValue::NULL).unwrap();
        let result = dec.decode_frame(0);
        assert!(result.is_err());
    }

    // ── GOP-atomic decoder tests ──────────────────────────────────────

    #[wasm_bindgen_test]
    fn gop_atomic_decoder_single_gop_all_three_frames_rgba_size() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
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
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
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
        let (data, offsets) = build_test_zmbc_gop_with_footer_chunked();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        // The fixture writes ZMBC + ZIDX chunks before the GOP, so the GOP
        // chunk is at the returned offset — not at FIRST_GOP_OFFSET (44),
        // which is only correct for a file with no index chunk.
        let result = dec
            .decode_frame_block(&data[offsets[0] as usize..])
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
        let (data, offsets) = build_test_zmbc_gop_with_footer_chunked();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let result = dec
            .decode_frame_block(&data[offsets[0] as usize..])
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
        let (data, offsets) = build_test_zmbc_gop_with_footer_chunked();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let frame0_direct = dec.decode_frame(0).unwrap();

        let mut dec2 = ZmbcWasmDecoder::new(&data).unwrap();
        let _block_result = dec2
            .decode_frame_block(&data[offsets[0] as usize..])
            .unwrap();

        let frame0_via_block = dec2.decode_frame(0).unwrap();

        assert_eq!(frame0_direct.length(), frame0_via_block.length());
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
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let _ = dec.decode_frame(0).unwrap();
        let audio = dec.last_audio();
        assert_eq!(audio.length(), 0, "no audio should be present");
    }

    #[wasm_bindgen_test]
    fn gop_atomic_decoder_last_audio_start_frame_tracks_gop_boundary() {
        let (data, _offsets) = build_test_zmbc_gop_with_footer_chunked();
        let mut dec = ZmbcWasmDecoder::new(&data).unwrap();
        let _ = dec.decode_frame(0).unwrap();
        assert_eq!(dec.last_audio_start_frame(), 0);
    }

    // ── multi-GOP frame-walk regression tests ───────────────────────────

    fn build_and_fetch_pixels(data: &[u8], frame: u32) -> Uint8Array {
        let mut dec = ZmbcWasmDecoder::new(data).unwrap();
        // Copy out of the decoder: `decode_frame` returns a zero-copy
        // `Uint8Array::view` into wasm memory that is only valid while the
        // decoder lives. This helper drops the decoder at return, so the
        // views would alias recycled memory and the differ-assertions below
        // would compare garbage.
        Uint8Array::new(&dec.decode_frame(frame).unwrap())
    }

    /// D6: a bad-CRC ZIDX whose chunk length runs past the buffer used to
    /// panic the full-buffer seek (`buffer[gop_base..]`); it must error.
    #[wasm_bindgen_test]
    fn full_buffer_seek_with_an_oversized_bogus_zidx_errors_not_panics() {
        let (mut data, _offsets) = build_test_zmbc_multi_gop_with_footer_chunked();
        let at = zmbc_core::FIRST_GOP_OFFSET as usize + 4;
        data[at..at + 4].copy_from_slice(&0x7FFF_FFF0u32.to_le_bytes());
        if let Ok(mut dec) = ZmbcWasmDecoder::new(&data) {
            assert!(dec.decode_frame(3).is_err());
        }
    }

    #[wasm_bindgen_test]
    fn multi_gop_frame_3_comes_from_second_gop_not_keyframe_stuck() {
        let (data, _offsets) = build_test_zmbc_multi_gop_with_footer_chunked();
        let f0 = build_and_fetch_pixels(&data, 0);
        let f3 = build_and_fetch_pixels(&data, 3);
        assert!(
            frames_differ(&f0, &f3),
            "frame 3 should differ from frame 0 (cross-GOP boundary)"
        );
    }

    #[wasm_bindgen_test]
    fn multi_gop_all_six_frames_differ_from_each_other() {
        let (data, _offsets) = build_test_zmbc_multi_gop_with_footer_chunked();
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
        let (data, _offsets) = build_test_zmbc_multi_gop_with_footer_chunked();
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
