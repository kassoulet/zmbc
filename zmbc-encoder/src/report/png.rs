//! PNG encoding for the HTML report's embedded captures.
//!
//! Exposes a single function [`encode_png_base64`] that round-trips a
//! flat RGBA buffer through the `png` crate and base64-encodes the
//! result so the report's `<img src="data:image/png;base64,...">` URIs
//! work offline. Mirrored on the `zmbc-inspect` side at
//! `render::encode_png_base64`.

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
