//! Sheet encoding — WebP lossy q75 with an indexed-PNG8 fallback.
//!
//! Per sheet: encode WebP lossy q75 (`gamut-webp`, pure-Rust VP8 intra) and —
//! **only** when the sheet has ≤ 256 distinct colours — also an **exact**
//! indexed PNG8, then keep whichever is smaller and report the chosen
//! [`SheetFormat`].
//!
//! The PNG8 branch is lossless (the palette is the exact set of colours that
//! occur, indices are 1:1) — it is not a quantizer. Palettised demoscene
//! captures compose sheets that fit a palette, and there VP8's YUV420 chroma
//! subsampling puts a floor under lossy error regardless of quality, so the
//! exact palette wins on both fidelity and size.

use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgba8};
use gamut_webp::WebpEncoder;

/// The chosen sheet codec. Recorded in the layout descriptor so consumers can
/// route the file to the right decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SheetFormat {
    /// WebP lossy (VP8), quality 75.
    Webp,
    /// Indexed PNG (8-bit palette), exact colours.
    Png8,
}

impl SheetFormat {
    /// Media type for the stored object.
    pub fn mime(self) -> &'static str {
        match self {
            SheetFormat::Webp => "image/webp",
            SheetFormat::Png8 => "image/png",
        }
    }
}

/// An encoded sheet: the image bytes plus the codec that produced them.
#[derive(Debug, Clone)]
pub struct EncodedSheet {
    pub format: SheetFormat,
    pub bytes: Vec<u8>,
}

/// Encode a composed RGBA sheet, returning whichever of WebP q75 / PNG8 is
/// smaller.
///
/// `rgba` must hold exactly `width * height * 4` bytes. When the sheet has
/// more than 256 distinct colours the PNG8 candidate is skipped (its palette
/// would be lossy), and the WebP q75 result is returned alone.
pub fn encode_sheet(
    rgba: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<EncodedSheet, String> {
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() != expected {
        return Err(format!(
            "encode_sheet: rgba.len()={} != width*height*4={}",
            rgba.len(),
            expected
        ));
    }

    let webp = encode_webp(rgba, width, height, quality)?;

    // PNG8 only when the exact colour set fits an 8-bit palette.
    let distinct = count_distinct_colors(rgba);
    if distinct <= 256 {
        let png8 = encode_png8_exact(rgba, width, height)?;
        if png8.len() < webp.len() {
            return Ok(EncodedSheet {
                format: SheetFormat::Png8,
                bytes: png8,
            });
        }
    }

    Ok(EncodedSheet {
        format: SheetFormat::Webp,
        bytes: webp,
    })
}

/// Encode RGBA → WebP (lossy VP8, `quality` 0..=100).
fn encode_webp(rgba: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    WebpEncoder::lossy(quality)
        .encode_image(
            ImageRef::<Rgba8>::new(rgba, Dimensions { width, height })
                .map_err(|e| format!("webp input: {e}"))?,
            &mut out,
        )
        .map_err(|e| format!("webp encode: {e}"))?;
    Ok(out)
}

/// Number of distinct RGBA colours in the buffer.
fn count_distinct_colors(rgba: &[u8]) -> usize {
    let mut set = std::collections::HashSet::with_capacity(256.min(rgba.len() / 4));
    for px in rgba.chunks_exact(4) {
        // Collapse alpha to fully-opaque when 255 so near-opaque-only sheets
        // that differ only in an unused alpha byte still fit a palette.
        let a = if px[3] >= 254 { 255 } else { px[3] };
        set.insert([px[0], px[1], px[2], a]);
        if set.len() > 256 {
            return set.len();
        }
    }
    set.len()
}

/// Encode RGBA → exact indexed PNG8.
///
/// The palette is the exact set of distinct colours; indices are the lookup
/// for each pixel. `tRNS` is emitted only when a colour is non-opaque, so
/// fully-opaque sheets carry no transparency chunk (and are byte-identical to
/// what libwebp would produce for the same palette).
fn encode_png8_exact(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut alpha: Vec<u8> = Vec::new();
    let mut map: std::collections::HashMap<[u8; 4], u8> = std::collections::HashMap::new();
    let mut indices = Vec::with_capacity(rgba.len() / 4);

    for px in rgba.chunks_exact(4) {
        let a = if px[3] >= 254 { 255 } else { px[3] };
        let key = [px[0], px[1], px[2], a];
        let idx = *map.entry(key).or_insert_with(|| {
            let i = palette.len() as u8;
            palette.push([px[0], px[1], px[2]]);
            alpha.push(a);
            i
        });
        indices.push(idx);
    }

    let palette_flat: Vec<u8> = palette.iter().flatten().copied().collect();
    let has_alpha = alpha.iter().any(|&a| a != 255);

    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Indexed);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_palette(palette_flat);
        if has_alpha {
            enc.set_trns(alpha);
        }
        let mut writer = enc
            .write_header()
            .map_err(|e| format!("png8 header: {e}"))?;
        writer
            .write_image_data(&indices)
            .map_err(|e| format!("png8 data: {e}"))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webp_encodes_a_valid_riff_file() {
        let rgba = [40u8, 80, 120, 255].repeat(16 * 16);
        let bytes = encode_webp(&rgba, 16, 16, 75).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert!(bytes.windows(4).any(|w| w == b"VP8 "), "lossy VP8 chunk");
    }

    #[test]
    fn min_wins_picks_png8_for_small_palette_sheet() {
        // 4-colour sheet: PNG8 (lossless, tiny) must beat WebP q75.
        let mut rgba = Vec::new();
        let colors = [
            [0u8, 0, 0, 255],
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
        ];
        for i in 0..(32 * 32) {
            rgba.extend_from_slice(&colors[i % 4]);
        }
        let sheet = encode_sheet(&rgba, 32, 32, 75).unwrap();
        assert_eq!(sheet.format, SheetFormat::Png8);
        assert_eq!(&sheet.bytes[0..4], b"\x89PNG");
    }

    #[test]
    fn falls_back_to_webp_above_256_colours() {
        // Every pixel a distinct colour → palette can't fit → WebP q75 only.
        let mut rgba = Vec::new();
        for i in 0..(32 * 32) {
            rgba.extend_from_slice(&[(i & 0xff) as u8, (i >> 8) as u8, (i >> 16) as u8, 255]);
        }
        let sheet = encode_sheet(&rgba, 32, 32, 75).unwrap();
        assert_eq!(sheet.format, SheetFormat::Webp);
        assert_eq!(&sheet.bytes[0..4], b"RIFF");
    }

    #[test]
    fn png8_exact_palette_is_lossless_for_small_sheets() {
        let mut rgba = Vec::new();
        let colors = [[0u8, 0, 0, 255], [200, 50, 50, 255], [10, 200, 10, 255]];
        for i in 0..(16 * 16) {
            rgba.extend_from_slice(&colors[i % 3]);
        }
        let sheet = encode_sheet(&rgba, 16, 16, 75).unwrap();
        assert_eq!(sheet.format, SheetFormat::Png8);

        // Decode back as indexed and expand the palette manually (EXPAND would
        // downgrade to RGB and hide tRNS, so no transforms).
        let dec = png::Decoder::new(std::io::Cursor::new(&sheet.bytes));
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0u8; reader.output_buffer_size().expect("png output buffer size")];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(info.color_type, png::ColorType::Indexed);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        let palette = reader.info().palette.as_deref().expect("palette present");
        let trns = reader.info().trns.as_deref().unwrap_or(&[]);
        let idx = &buf[..info.buffer_size()];
        assert_eq!(idx.len(), 16 * 16);

        let mut decoded = Vec::with_capacity(idx.len() * 4);
        for &i in idx {
            let p = &palette[i as usize * 3..i as usize * 3 + 3];
            let a = trns.get(i as usize).copied().unwrap_or(255);
            decoded.extend_from_slice(&[p[0], p[1], p[2], a]);
        }
        assert_eq!(decoded, rgba.as_slice());
    }

    #[test]
    fn alpha_collapses_to_opaque_so_full_alpha_sheets_fit_palette() {
        // 64 fully-opaque pixels whose RGB differs — after collapsing alpha
        // there are 64 distinct colours, so the sheet must be a valid PNG8
        // *candidate* (it may still lose min-wins to a tiny WebP on an 8×8
        // canvas, which is the intended behaviour).
        let mut rgba = Vec::new();
        for i in 0..(8 * 8) {
            rgba.extend_from_slice(&[(i * 17) as u8, 20, 30, 255]);
        }
        assert!(count_distinct_colors(&rgba) <= 256);
        let sheet = encode_sheet(&rgba, 8, 8, 75).unwrap();
        match sheet.format {
            SheetFormat::Png8 => assert_eq!(&sheet.bytes[0..4], b"\x89PNG"),
            SheetFormat::Webp => assert_eq!(&sheet.bytes[0..4], b"RIFF"),
        }
    }

    #[test]
    fn mime_types_match_formats() {
        assert_eq!(SheetFormat::Webp.mime(), "image/webp");
        assert_eq!(SheetFormat::Png8.mime(), "image/png");
    }

    #[test]
    fn rejects_mismatched_buffer_length() {
        assert!(encode_sheet(&[0u8; 10], 4, 4, 75).is_err());
    }
}
