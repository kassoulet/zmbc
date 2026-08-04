//! Snapshot rendering — nearest-neighbor upscale + image encoding.
//!
//! Supports both PNG (lossless) and AVIF (lossy, ~50% smaller for
//! demoscene content). AVIF encoding is exposed via [`encode_avif_base64`].
//!
//! No motion-block overlay (ZMBV-in-AVI support removed).

use base64::{engine::general_purpose::STANDARD, Engine as _};

/// Nearest-neighbor upscale an RGBA buffer by an integer factor, then
/// encode as base64 PNG for embedding in the HTML report.
pub fn render_snapshot(rgba: &[u8], width: u16, height: u16, scale: u32) -> Result<String, String> {
    let (buf, out_w, out_h) = upscale_nn(rgba, width as u32, height as u32, scale);
    encode_png_base64(&buf, out_w, out_h)
}

/// Same as [`render_snapshot`] but encodes as AVIF instead of PNG.
/// ~50% smaller files at 0.85 quality for palette / flat-colour content.
#[allow(dead_code)]
pub fn render_snapshot_avif(
    rgba: &[u8],
    width: u16,
    height: u16,
    scale: u32,
) -> Result<String, String> {
    let (buf, out_w, out_h) = upscale_nn(rgba, width as u32, height as u32, scale);
    encode_avif_base64(&buf, out_w, out_h)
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

/// Encode a flat RGBA buffer through [`ravif`] (AVIF) → raw file bytes.
///
/// This is the file-writing variant; [`encode_avif_base64`] wraps it for
/// `<img src="data:image/avif;base64,...">` embedding.
pub fn encode_avif(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    use ravif::{Encoder, Img};
    use rgb::FromSlice;

    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() != expected {
        return Err(format!(
            "encode_avif: rgba.len()={} != width*height*4={}",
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
#[allow(dead_code)]
fn encode_avif_base64(rgba: &[u8], width: u32, height: u32) -> Result<String, String> {
    let bytes = encode_avif(rgba, width, height)?;
    Ok(STANDARD.encode(&bytes))
}

/// Nearest-neighbour **downscale** an RGBA buffer to `out_w` × `out_h`.
///
/// thumbgrid cells: each GOP keyframe is downscaled to a fixed
/// cell size before grid composition. Nearest-neighbour keeps palette /
/// flat-colour demoscene content crisp (matches the codebase's
/// [`upscale_nn`] choice) and is trivially fast.
pub fn downscale_nn(rgba: &[u8], width: u32, height: u32, out_w: u32, out_h: u32) -> Vec<u8> {
    if out_w == width && out_h == height {
        return rgba.to_vec();
    }
    if out_w == 0 || out_h == 0 || width == 0 || height == 0 {
        return Vec::new();
    }
    let mut out = vec![0u8; out_w as usize * out_h as usize * 4];
    for y in 0..out_h {
        let src_y = (y * height) / out_h;
        for x in 0..out_w {
            let src_x = (x * width) / out_w;
            let src_idx = (src_y * width + src_x) as usize * 4;
            let dst_idx = (y * out_w + x) as usize * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&rgba[src_idx..src_idx + 4]);
        }
    }
    out
}

/// Stretch a frame into a thumbnail grid cell.
///
/// Every cell is the frame stretched to the fixed cell size (default
/// 160×120 = 4:3), so cells always fill the browse-card box regardless of
/// the source's aspect ratio — non-4:3 content appears slightly stretched
/// (the 4:3 display convention), never letterboxed. Mirrors
/// `zmbc-encoder`'s `stretch_to_cell`.
pub fn stretch_to_cell(rgba: &[u8], width: u32, height: u32, cell_w: u32, cell_h: u32) -> Vec<u8> {
    downscale_nn(rgba, width, height, cell_w, cell_h)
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

    #[test]
    fn renders_avif_base64() {
        let rgba = vec![0u8; 4 * 4 * 4];
        let b64 = render_snapshot_avif(&rgba, 4, 4, 1).unwrap();
        let bytes = STANDARD.decode(&b64).unwrap();
        // AVIF files start with the `ftyp` box containing "avif"
        assert!(
            bytes.windows(4).any(|w| w == b"avif"),
            "AVIF output should contain the avif brand"
        );
    }
}
