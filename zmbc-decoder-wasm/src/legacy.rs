//! Legacy standalone WASM exports — retained for backward compatibility.
//!
//! These free functions (`init`, `parse_footer_index`, `decode_range`,
//! `decode_frame`) provide the original O(n) walk-on-every-call API.
//! New code should prefer [`ZmbcWasmDecoder`](crate::decoder::ZmbcWasmDecoder)
//! which holds persistent state for O(1) sequential decode.

use std::io::Cursor;

use js_sys::{Array, Object, Uint8Array};
use wasm_bindgen::prelude::*;

use crate::decoder::{gop_offset, parse_index_entries, HeaderInfo};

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
        display_aspect_ratio: header.display_aspect_ratio,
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
///
/// note: `byte_offset` is a caller-supplied absolute byte position.
/// For chunked files, callers should pass offsets computed from
/// `FIRST_GOP_OFFSET` (44), not `HEADER_SIZE` (36). The JS side's
/// `footer_index()` getter on `ZmbcWasmDecoder` returns chunked-aware offsets.
#[wasm_bindgen]
pub fn decode_range(
    buffer: &[u8],
    byte_offset: u32,
    max_frames: u32,
    bpp: u8,
) -> Result<Uint8Array, JsValue> {
    // auto-detect chunked format.
    let header = crate::decoder::read_header_from_buffer(buffer)?;

    let mut decoder = zmbc_core::ZmbzDecoder::try_new(header.width, header.height, bpp)
        .ok_or_else(|| format!("unsupported bpp: {bpp} (expected 8, 15, 16, 24, or 32"))?;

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
    // auto-detect chunked format.
    let header = crate::decoder::read_header_from_buffer(buffer)?;

    let mut decoder = zmbc_core::ZmbzDecoder::try_new(header.width, header.height, bpp)
        .ok_or_else(|| format!("unsupported bpp: {bpp} (expected 8, 15, 16, 24, or 32"))?;

    let video_cap = header.max_video_payload_bytes();
    let base_offset = if crate::decoder::buffer_is_chunked(buffer) {
        zmbc_core::FIRST_GOP_OFFSET as usize
    } else {
        zmbc_core::HEADER_SIZE
    };
    let mut cursor = Cursor::new(&buffer[base_offset..]);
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
