//! WebAssembly bindings for the zmbv.tv decoder pipeline.
//!
//! This crate exposes a minimal JS API for loading .zmbz files, parsing their
//! self-describing 32-byte header (FH.1.1), and decoding individual frames to
//! RGBA pixel data that can be blitted directly into a WebGL canvas or
//! ImageData buffer. Per-frame integrity is enforced by [`ZmbzReader`]:
//! [`decode_frame`] surfaces CRC-32C mismatches as a hard JS error.

use std::io::Cursor;

use js_sys::Uint8Array;
use wasm_bindgen::prelude::*;
use zmbv_core::{ZmbvDecoder, ZmbzReader};

// ── public API ──────────────────────────────────────────────────────────────

/// Parsed self-describing header metadata returned by [`init`].
///
/// Mirrors the 32-byte ZMBZ header laid out in SPEC §3.1. `framerate_num`
/// and `framerate_den` together form an exact rational frame interval
/// (`1000 * framerate_den / framerate_num` gives frame duration in ms).
/// `flags` is a bitfield — bit 0 is the footer-index-present flag (reserved
/// for FH.4); all other bits are currently zero.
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

/// Initialise the decoder from a `.zmbz` byte buffer.
///
/// Returns [`HeaderInfo`] so the caller can set up canvas dimensions,
/// playback timing, and call [`decode_frame`] per frame. The walk also
/// counts frames; that count is exposed as `HeaderInfo.frame_count` when
/// the header doesn't pre-declare one.
#[wasm_bindgen]
pub fn init(buffer: &[u8]) -> Result<HeaderInfo, JsValue> {
    let mut reader = ZmbzReader::new(Cursor::new(buffer)).map_err(|e| e.to_string())?;
    let header = reader.header().clone();

    let mut frame_count: u32 = 0;
    loop {
        match reader.next_frame().map_err(|e| e.to_string())? {
            Some(_) => frame_count += 1,
            None => break,
        }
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

/// Decode a single frame from a `.zmbz` byte buffer.
///
/// Returns the decoded RGBA pixel data as a `Uint8Array` (width × height × 4
/// bytes, row-major). Frame dimensions are obtained from [`init`] beforehand.
/// Per-frame CRC-32C is verified before decoding — a mismatch surfaces as
/// a JS error string.
#[wasm_bindgen]
pub fn decode_frame(
    buffer: &[u8],
    frame_index: u32,
    bpp: u8,
) -> Result<Uint8Array, JsValue> {
    let mut reader = ZmbzReader::new(Cursor::new(buffer)).map_err(|e| e.to_string())?;
    let header = reader.header().clone();

    let mut decoder = ZmbvDecoder::new(header.width, header.height, bpp);

    // Seek to the requested frame, verifying CRC on the frames we skip over.
    for _ in 0..frame_index {
        reader.next_frame().map_err(|e| e.to_string())?;
    }

    let block = reader
        .next_frame()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "frame index out of range".to_string())?;

    let decoded = decoder
        .decode(&block.video_payload, header.compression)
        .map_err(|e| e.to_string())?;

    let pixels = Uint8Array::new_with_length(decoded.pixels.len() as u32);
    pixels.copy_from(&decoded.pixels);

    Ok(pixels)
}

// ── tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_bindgen_test::wasm_bindgen_test;

    /// Build a minimal valid .zmbz in memory for testing.
    fn build_test_zmbz() -> Vec<u8> {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;
        use zmbv_core::{
            AudioCodec, CompressionType, FrameBlock, FrameFlags, Framerate, HeaderFlags,
            PixelFormat, ZmbzHeader,
        };

        let w: u16 = 4;
        let h: u16 = 1;

        let mut frames: Vec<Vec<u8>> = Vec::new();
        for f in 0..2u8 {
            let mut raw = vec![0x01u8];
            for i in 0..(w as usize * h as usize) {
                let px: u16 = ((f as u16 * 100 + i as u16 * 17) & 0xFFFF);
                raw.extend_from_slice(&px.to_le_bytes());
            }
            let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
            e.write_all(&raw).unwrap();
            frames.push(e.finish().unwrap());
        }

        let mut buf = Vec::new();
        let header = ZmbzHeader {
            width: w,
            height: h,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate { num: 6000, den: 100 },
            frame_count: 2,
            flags: HeaderFlags::EMPTY,
            audio_bits_per_sample: 0,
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

    #[wasm_bindgen_test]
    fn init_parses_header() {
        let data = build_test_zmbz();
        let info = init(&data).unwrap();
        assert_eq!(info.width, 4);
        assert_eq!(info.height, 1);
        assert_eq!(info.pixel_format, 0x10); // Rgb565
        assert_eq!(info.framerate_num, 6000);
        assert_eq!(info.framerate_den, 100);
        assert_eq!(info.compression, 0x00);
        assert_eq!(info.audio_codec, 0x00);
        assert_eq!(info.audio_channels, 0);
        assert_eq!(info.flags, 0);
        assert_eq!(info.frame_count, 2);
    }

    #[wasm_bindgen_test]
    fn decode_first_frame() {
        let data = build_test_zmbz();
        let pixels = decode_frame(&data, 0, 16).unwrap();
        assert_eq!(pixels.length(), 16); // 4 px × 4 bytes RGBA
    }

    #[wasm_bindgen_test]
    fn decode_second_frame() {
        let data = build_test_zmbz();
        let pixels = decode_frame(&data, 1, 16).unwrap();
        assert_eq!(pixels.length(), 16);
    }

    #[wasm_bindgen_test]
    fn frame_index_out_of_range() {
        let data = build_test_zmbz();
        let result = decode_frame(&data, 99, 16);
        assert!(result.is_err());
    }
}
