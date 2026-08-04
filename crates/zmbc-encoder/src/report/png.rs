//! Image encoding for the HTML report's embedded captures.
//!
//! Exposes [`encode_png_base64`] for lossless PNG encoding and
//! [`encode_avif_base64`] for lossy AVIF encoding (~50% smaller files at
//! equivalent visual quality for demoscene captures).
//!
//! Both round-trip a flat RGBA buffer through the respective encoder and
//! base64-encode the result so the report's `<img src="data:image/...">`
//! URIs work offline. Mirrored on the `zmbc-inspect` side at
//! `render::encode_png_base64` / `render::encode_avif_base64`.

use base64::{engine::general_purpose::STANDARD, Engine as _};

/// Round-trip a flat RGBA buffer (length = `width × height × 4`) through
/// [`png`] → base64 → `String` for `<img src="data:image/png;base64,...">`
/// embedding. Used directly by the encode pipeline; mirrored on the
/// `zmbc-inspect` side at `render::encode_png_base64`.
pub fn encode_png_base64(rgba: &[u8], width: u32, height: u32) -> Result<String, String> {
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() != expected {
        return Err(format!(
            "encode_png_base64: rgba.len()={} != width*height*4={}",
            rgba.len(),
            expected
        ));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("PNG header: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("PNG data: {e}"))?;
    }
    Ok(STANDARD.encode(&out))
}

/// Encode a flat RGBA buffer through [`ravif`] (AVIF) → raw file bytes.
///
/// This is the file-writing variant (thumbnail sheets, card images);
/// [`encode_avif_base64`] wraps it for
/// `<img src="data:image/avif;base64,...">` embedding. AVIF provides
/// ~50% smaller files than PNG at 0.85 quality for demoscene captures
/// (solid colours, sharp edges, limited palette).
///
/// Falls back cleanly: returns `Err` if encoding fails so callers can
/// fall back to [`encode_png_base64`].
pub fn encode_avif_bytes(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    use ravif::{Encoder, Img};
    use rgb::FromSlice;

    // Validate buffer length (width × height × 4 bytes per pixel)
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() != expected {
        return Err(format!(
            "encode_avif_bytes: rgba.len()={} != width*height*4={}",
            rgba.len(),
            expected
        ));
    }

    let img = Img::new(rgba.as_rgba(), width as usize, height as usize);
    let encoded = Encoder::new()
        .with_quality(85.0)
        .with_speed(4)
        .encode_rgba(img)
        .map_err(|e| format!("AVIF encode: {e}"))?;

    Ok(encoded.avif_file)
}

/// Encode a flat RGBA buffer through [`ravif`] (AVIF) → base64 → `String`
/// for `<img src="data:image/avif;base64,...">` embedding.
///
/// AVIF provides ~50% smaller files than PNG at 0.85 quality for
/// demoscene captures (solid colours, sharp edges, limited palette).
///
/// Falls back cleanly: returns `Err` if encoding fails so callers can
/// fall back to [`encode_png_base64`].
#[allow(dead_code)]
pub fn encode_avif_base64(rgba: &[u8], width: u32, height: u32) -> Result<String, String> {
    let bytes = encode_avif_bytes(rgba, width, height)?;
    Ok(STANDARD.encode(&bytes))
}
