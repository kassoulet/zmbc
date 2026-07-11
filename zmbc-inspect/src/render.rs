#![allow(clippy::doc_lazy_continuation)]
use base64::{engine::general_purpose::STANDARD, Engine as _};

use crate::zmbv::BlockInfo;

const STATIC_COLOR: [u8; 4] = [90, 90, 90, 255];
const MOVED_COLOR: [u8; 4] = [255, 214, 0, 255];
const DIFF_COLOR: [u8; 4] = [255, 45, 45, 255];
const VECTOR_COLOR: [u8; 4] = [0, 220, 255, 255];
const OUTLINE_THICKNESS: i64 = 2;

/// Nearest-neighbor upscale an RGBA buffer by an integer factor, then
/// optionally draw the legacy ZMBV motion-block grid + vectors on top
/// before encoding as base64 PNG for embedding in the HTML report.
///
/// `blocks` is `Some` for the legacy ZMBV-in-AVI path (per-block motion
/// info is available) and `None` for the modern ZMBC path (no per-block
/// metadata).
pub fn render_snapshot(
    rgba: &[u8],
    width: u16,
    height: u16,
    blocks: Option<&[BlockInfo]>,
    scale: u32,
) -> Result<String, String> {
    let (mut buf, out_w, out_h) = upscale_nn(rgba, width as u32, height as u32, scale);
    if let Some(blocks) = blocks {
        draw_overlay(&mut buf, out_w, out_h, blocks, scale);
    }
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

fn draw_overlay(buf: &mut [u8], out_w: u32, out_h: u32, blocks: &[BlockInfo], scale: u32) {
    let scale = scale as i64;
    let mut canvas = Canvas {
        buf,
        w: out_w,
        h: out_h,
    };
    for b in blocks {
        let moved = b.dx != 0 || b.dy != 0;
        let color = if b.has_diff {
            DIFF_COLOR
        } else if moved {
            MOVED_COLOR
        } else {
            STATIC_COLOR
        };

        let x0 = b.x as i64 * scale;
        let y0 = b.y as i64 * scale;
        let rw = b.w as i64 * scale;
        let rh = b.h as i64 * scale;
        draw_rect_outline(&mut canvas, x0, y0, rw, rh, OUTLINE_THICKNESS, color);

        if moved {
            let cx = x0 + rw / 2;
            let cy = y0 + rh / 2;
            let ex = cx + b.dx as i64 * scale;
            let ey = cy + b.dy as i64 * scale;
            draw_line(&mut canvas, cx, cy, ex, ey, VECTOR_COLOR);
        }
    }
}

/// Pixel-buffer + dimensions context shared by every draw helper in this
/// module.
struct Canvas<'a> {
    buf: &'a mut [u8],
    w: u32,
    h: u32,
}

impl Canvas<'_> {
    fn set_px(&mut self, x: i64, y: i64, color: [u8; 4]) {
        if x < 0 || y < 0 || x as u32 >= self.w || y as u32 >= self.h {
            return;
        }
        let idx = (y as u32 * self.w + x as u32) as usize * 4;
        self.buf[idx..idx + 4].copy_from_slice(&color);
    }
}

fn draw_rect_outline(
    canvas: &mut Canvas<'_>,
    x0: i64,
    y0: i64,
    rw: i64,
    rh: i64,
    thickness: i64,
    color: [u8; 4],
) {
    if rw <= 0 || rh <= 0 {
        return;
    }
    for t in 0..thickness.min(rh) {
        for x in x0..x0 + rw {
            canvas.set_px(x, y0 + t, color);
            canvas.set_px(x, y0 + rh - 1 - t, color);
        }
    }
    for t in 0..thickness.min(rw) {
        for y in y0..y0 + rh {
            canvas.set_px(x0 + t, y, color);
            canvas.set_px(x0 + rw - 1 - t, y, color);
        }
    }
}

/// Bresenham line, used to sketch each moved block's motion vector.
fn draw_line(canvas: &mut Canvas<'_>, x0: i64, y0: i64, x1: i64, y1: i64, color: [u8; 4]) {
    let (mut x0, mut y0) = (x0, y0);
    let dx = (x1 - x0).abs();
    let dy = (y1 - y0).abs();
    let sx: i64 = if x1 >= x0 { 1 } else { -1 };
    let sy: i64 = if y1 >= y0 { 1 } else { -1 };
    let mut err = dx - dy;

    loop {
        canvas.set_px(x0, y0, color);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 > -dy {
            err -= dy;
            x0 += sx;
        }
        if e2 < dx {
            err += dx;
            y0 += sy;
        }
    }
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
    fn no_overlay_passes_when_blocks_none() {
        // 4x4 RGBA, scale=1. No overlay distraction. The PNG should be
        // 4x4 base64-encoded.
        // 4x4 RGBA → rgba.len() = 4*4*4 = 64 bytes (matches declared dims).
        let rgba = vec![0u8; 4 * 4 * 4];
        let b64 = render_snapshot(&rgba, 4, 4, None, 1).unwrap();
        // Sanity: must be non-empty base64 string and decode via STANDARD
        let bytes = STANDARD.decode(&b64).unwrap();
        assert!(bytes.starts_with(b"\x89PNG")); // PNG magic
    }

    #[test]
    fn overlay_with_blocks_does_not_panic() {
        let rgba = vec![0u8; 16 * 4]; // 4x4 black
        let blocks = vec![BlockInfo {
            x: 0,
            y: 0,
            w: 4,
            h: 4,
            dx: 1,
            dy: 1,
            has_diff: true,
        }];
        let b64 = render_snapshot(&rgba, 4, 4, Some(&blocks), 2).unwrap();
        assert!(!b64.is_empty());
    }
}
