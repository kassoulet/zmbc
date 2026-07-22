//! WebAssembly bindings for AVI → .zmbc encoding.
//!
//! Exposes a single `encode_avi(avi_bytes, compression_mode, zstd_level)`
//! function that takes raw AVI bytes (from a file picker or drag-drop) and
//! returns the .zmbc bytes ready for download.

mod avi;
mod encoder;
mod zmbv;

use wasm_bindgen::prelude::*;

/// Compression mode constants exposed to JavaScript.
#[wasm_bindgen]
pub struct CompressionMode;

#[wasm_bindgen]
impl CompressionMode {
    /// Zlib compression (compatible, fast)
    pub fn zlib() -> u8 {
        0
    }
    /// Zstd compression (smaller files, slightly slower)
    pub fn zstd() -> u8 {
        1
    }
}

/// Encode an AVI file (containing a ZMBV video stream) to .zmbc format.
///
/// Parameters:
/// - `avi_bytes`: The raw bytes of the input AVI file.
/// - `compression_mode`: 0 = Zlib, 1 = Zstd.
/// - `zstd_level`: Zstd compression level (1–22). Ignored for Zlib. 0 = default (19).
/// - `gop_size`: Number of frames per GOP. 0 = default (256).
///
/// Returns the complete .zmbc file bytes.
#[wasm_bindgen]
pub fn encode_avi(
    avi_bytes: &[u8],
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
) -> Result<Vec<u8>, JsValue> {
    encode_avi_impl(avi_bytes, compression_mode, zstd_level, gop_size, None)
}

/// Encode an AVI file with per-GOP progress reporting.
///
/// Same parameters as `encode_avi`, plus:
/// - `progress_callback`: A JS function called after each GOP with the
///   progress fraction (0.0–1.0) as the first argument.
#[wasm_bindgen]
pub fn encode_avi_with_progress(
    avi_bytes: &[u8],
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
    progress_callback: js_sys::Function,
) -> Result<Vec<u8>, JsValue> {
    encode_avi_impl(
        avi_bytes,
        compression_mode,
        zstd_level,
        gop_size,
        Some(progress_callback),
    )
}

fn encode_avi_impl(
    avi_bytes: &[u8],
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
    progress_callback: Option<js_sys::Function>,
) -> Result<Vec<u8>, JsValue> {
    let compression = match compression_mode {
        0 => zmbc_core::CompressionType::Zlib,
        1 => zmbc_core::CompressionType::Zstd,
        other => {
            return Err(JsValue::from_str(&format!(
                "invalid compression_mode: {other}; expected 0 (Zlib) or 1 (Zstd)"
            )));
        }
    };

    let gop_size = if gop_size == 0 { 256 } else { gop_size };
    let options = encoder::EncodeOptions {
        compression,
        zstd_level,
        zlib_level: 6,
        gop_size,
    };

    // Wrap the optional JS callback into a Rust closure.
    let mut wrapped_cb = progress_callback.map(|cb| {
        move |progress: f64| {
            let _ = cb.call1(&JsValue::null(), &JsValue::from_f64(progress));
        }
    });

    let cb_ref: Option<&mut dyn FnMut(f64)> = wrapped_cb.as_mut().map(|f| f as &mut dyn FnMut(f64));

    encoder::encode_avi(avi_bytes, &options, cb_ref).map_err(|e| JsValue::from_str(&e))
}

/// Quick check whether the supplied bytes appear to be a valid
/// ZMBV-encoded AVI file. Returns `true` if the AVI header is readable
/// and the video stream uses the ZMBV fourcc.
#[wasm_bindgen]
pub fn probe_avi(avi_bytes: &[u8]) -> Result<bool, JsValue> {
    use crate::avi::AviReader;
    use std::io::Cursor;

    match AviReader::open(Cursor::new(avi_bytes)) {
        Ok((_, info, _)) => Ok(avi::is_zmbv_fourcc(&info.codec_fourcc)),
        Err(_) => Ok(false),
    }
}

/// Metadata about a loaded AVI file, returned by `probe_avi_details`.
#[wasm_bindgen(getter_with_clone)]
pub struct AviMetadata {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub is_zmbv: bool,
    pub frame_count: u32,
    pub has_audio: bool,
    pub audio_channels: u8,
    pub audio_sample_rate: u32,
    pub audio_bits_per_sample: u8,
}

/// Get detailed metadata from an AVI file without encoding it.
/// Returns null if the file can't be parsed as AVI.
#[wasm_bindgen]
pub fn probe_avi_details(avi_bytes: &[u8]) -> Result<Option<AviMetadata>, JsValue> {
    use crate::avi::AviReader;
    use std::io::Cursor;

    // Parse header
    let (mut reader, info, audio) =
        AviReader::open(Cursor::new(avi_bytes)).map_err(|e| JsValue::from_str(&e))?;

    let is_zmbv = avi::is_zmbv_fourcc(&info.codec_fourcc);

    // Count frames
    let mut frame_count: u32 = 0;
    while let Some((tag, _)) = reader.next_chunk().map_err(|e| JsValue::from_str(&e))? {
        if &tag == b"00dc" || &tag == b"00db" {
            frame_count += 1;
        }
    }

    Ok(Some(AviMetadata {
        width: info.width as u32,
        height: info.height as u32,
        fps_num: info.fps_num,
        fps_den: info.fps_den,
        is_zmbv,
        frame_count,
        has_audio: audio.is_some(),
        audio_channels: audio.as_ref().map(|a| a.channels).unwrap_or(0),
        audio_sample_rate: audio.as_ref().map(|a| a.sample_rate).unwrap_or(0),
        audio_bits_per_sample: audio.as_ref().map(|a| a.bits_per_sample).unwrap_or(0),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compress, Compression, FlushCompress};
    use std::io::Cursor;

    /// Build a minimal valid ZMBV-in-AVI with one keyframe (pal8, 4x1).
    fn build_minimal_avi() -> Vec<u8> {
        // Build a single ZMBV keyframe chunk
        let mut enc = Compress::new(Compression::default(), true);
        let palette = [255u8, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0];
        let mut palette_full = [0u8; 768];
        palette_full[0..12].copy_from_slice(&palette);

        let pixels = vec![0u8, 1, 2, 3];

        enc.reset();
        let mut logical = Vec::new();
        logical.extend_from_slice(&palette_full);
        logical.extend_from_slice(&pixels);

        let mut compressed = Vec::new();
        let mut scratch = vec![0u8; 4096];
        let mut consumed = 0usize;
        loop {
            let in_before = enc.total_in();
            let out_before = enc.total_out();
            let status = enc
                .compress(&logical[consumed..], &mut scratch, FlushCompress::Sync)
                .unwrap();
            let in_used = (enc.total_in() - in_before) as usize;
            let out_used = (enc.total_out() - out_before) as usize;
            compressed.extend_from_slice(&scratch[..out_used]);
            consumed += in_used;
            if consumed >= logical.len() || (in_used == 0 && out_used == 0) {
                break;
            }
            let _ = status;
        }

        // ZMBV keyframe payload: flags=0x01, ver_h=0, ver_l=1, comp=1 (zlib), fmt=4 (8bpp), bw=4, bh=4
        let zmbv_payload = {
            let mut c = vec![0x01u8, 0, 1, 1, 4, 4, 4];
            c.extend_from_slice(&compressed);
            c
        };

        // AVI header
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes());

        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"ZMBV");
        strh[20..24].copy_from_slice(&100u32.to_le_bytes());
        strh[24..28].copy_from_slice(&6000u32.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&4i32.to_le_bytes());
        strf[8..12].copy_from_slice(&1i32.to_le_bytes());
        strf[14..16].copy_from_slice(&8u16.to_le_bytes());
        strf[16..20].copy_from_slice(b"ZMBV");

        let strh_chunk = chunk(b"strh", &strh);
        let strf_chunk = chunk(b"strf", &strf);
        let strl = list(b"strl", &[strh_chunk, strf_chunk].concat());

        let avih_chunk = chunk(b"avih", &avih);
        let hdrl = list(b"hdrl", &[avih_chunk, strl].concat());

        let movi_chunk = chunk(b"00dc", &zmbv_payload);
        let movi = list(b"movi", &movi_chunk);

        let mut form = Vec::new();
        form.extend_from_slice(b"AVI ");
        form.extend_from_slice(&hdrl);
        form.extend_from_slice(&movi);

        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(form.len() as u32).to_le_bytes());
        out.extend_from_slice(&form);
        out
    }

    fn chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(tag);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn list(list_type: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(list_type);
        payload.extend_from_slice(content);
        chunk(b"LIST", &payload)
    }

    #[test]
    fn test_probe_avi_returns_true_for_zmbv() {
        let avi = build_minimal_avi();
        let result = probe_avi(&avi).unwrap();
        assert!(result);
    }

    #[test]
    fn test_probe_avi_returns_false_for_garbage() {
        let result = probe_avi(b"not an avi").unwrap();
        assert!(!result);
    }

    #[test]
    fn test_probe_avi_details_returns_metadata() {
        let avi = build_minimal_avi();
        let meta = probe_avi_details(&avi).unwrap().unwrap();
        assert_eq!(meta.width, 4);
        assert_eq!(meta.height, 1);
        assert!(meta.is_zmbv);
        assert_eq!(meta.frame_count, 1);
    }

    #[test]
    fn test_encode_avi_basic() {
        use crate::encoder::EncodeOptions;

        let avi = build_minimal_avi();
        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 1,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None).unwrap();
        assert!(!zmbc.is_empty());

        // Verify it's a valid .zmbc: starts with ZMBC magic
        assert_eq!(&zmbc[0..4], b"ZMBC");

        // Verify header fields
        let header = zmbc_core::ZmbzHeader::read(Cursor::new(&zmbc)).unwrap();
        assert_eq!(header.width, 4);
        assert_eq!(header.height, 1);
        assert_eq!(header.pixel_format, zmbc_core::PixelFormat::Pal8);
        assert_eq!(header.frame_count, 1);
        assert!(header.flags.has_footer_index());
    }

    #[test]
    fn test_encode_avi_rejects_non_zmbv() {
        // Build an AVI with XVID fourcc instead of ZMBV
        use crate::encoder::EncodeOptions;

        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes());

        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"XVID");
        strh[20..24].copy_from_slice(&100u32.to_le_bytes());
        strh[24..28].copy_from_slice(&6000u32.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&320i32.to_le_bytes());
        strf[8..12].copy_from_slice(&200i32.to_le_bytes());
        strf[14..16].copy_from_slice(&24u16.to_le_bytes());
        strf[16..20].copy_from_slice(b"XVID");

        let strl = list(
            b"strl",
            &[chunk(b"strh", &strh), chunk(b"strf", &strf)].concat(),
        );
        let hdrl = list(b"hdrl", &[chunk(b"avih", &avih), strl].concat());
        let movi = list(b"movi", &[]);

        let mut form = Vec::new();
        form.extend_from_slice(b"AVI ");
        form.extend_from_slice(&hdrl);
        form.extend_from_slice(&movi);

        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(form.len() as u32).to_le_bytes());
        out.extend_from_slice(&form);

        // Call the internal encoder directly instead of the #[wasm_bindgen] wrapper
        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            ..Default::default()
        };
        let result = crate::encoder::encode_avi(&out, &opts, None);
        assert!(result.is_err());
        let err_str = result.unwrap_err();
        assert!(
            err_str.contains("ZMBV") || err_str.contains("fourcc"),
            "error should mention ZMBV fourcc, got: {err_str}"
        );
    }
}
