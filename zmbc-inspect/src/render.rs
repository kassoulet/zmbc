//! Snapshot rendering — nearest-neighbor upscale + PNG base64 encoding.
//!
//! No motion-block overlay (legacy ZMBV-in-AVI support removed).

use base64::{engine::general_purpose::STANDARD, Engine as _};

/// Nearest-neighbor upscale an RGBA buffer by an integer factor, then
/// encode as base64 PNG for embedding in the HTML report.
pub fn render_snapshot(rgba: &[u8], width: u16, height: u16, scale: u32) -> Result<String, String> {
    let (buf, out_w, out_h) = upscale_nn(rgba, width as u32, height as u32, scale);
    encode_png_base64(&buf, out_w, out_h)
}

fn upscale_nn(rgba: &[u8], width: u32, height: u32, scale: u32) -> (Vec<u8>, u32, u32) {
    let out_w = width * scale;
    let out_h = height * scale;
    let mut out = vec![0u8; out_w as usize * out_h as usize * 4];

    for y in 0..height {
        for x in 0..width {
            let src_idx = (y * width + x) as usize * 4;
            let px: [u8; 4] = rgba[src_idx..src_idx + 4].try_into().unwrap();
            for sy in 0..scale {
                let dst_y = y * scale + sy;
                let row_start = (dst_y * out_w + x * scale) as usize * 4;
                for sx in 0..scale {
                    let dst_idx = row_start + sx as usize * 4;
                    out[dst_idx..dst_idx + 4].copy_from_slice(&px);
                }
            }
        }
    }
    (out, out_w, out_h)
}

fn encode_png_base64(rgba: &[u8], width: u32, height: u32) -> Result<String, String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_png_base64() {
        let rgba = vec![0u8; 4 * 4 * 4];
        let b64 = render_snapshot(&rgba, 4, 4, 1).unwrap();
        let bytes = STANDARD.decode(&b64).unwrap();
        assert!(bytes.starts_with(b"\x89PNG"));
    }
}
