//! Keyframe cell extraction from an in-memory `.zmbc`.
//!
//! Reuses `zmbc-core`'s `SeekableZmbcReader` over a [`std::io::Cursor`] so the
//! extraction logic is byte-for-byte the same code that `zmbc-inspect
//! thumbgrid` runs on a file — one implementation, native and Worker.
//!
//! For each GOP:
//! - decompress only `[0..keyframe_decompressed]` of the video payload via
//!   [`zmbc_core::decompress_prefix`] (no delta decoding);
//! - decode exactly the keyframe (`n_minus_one = 0`);
//! - nearest-neighbour downscale to the fixed cell size.

use std::io::Cursor;

use zmbc_core::{
    decompress_prefix, ContainerBlock, GopStreamDecoder, SeekableZmbcReader, ZmbzDecoder,
};

/// Default grid columns (matches `zmbc-inspect thumbgrid`).
pub const DEFAULT_COLS: u32 = 8;
/// Default cell width in pixels.
pub const DEFAULT_CELL_W: u32 = 160;
/// Default cell height in pixels.
pub const DEFAULT_CELL_H: u32 = 120;

/// Options controlling keyframe cell extraction.
#[derive(Debug, Clone)]
pub struct ExtractOptions {
    /// Grid columns. Defaults to [`DEFAULT_COLS`].
    pub cols: u32,
    /// Cell width after nearest-neighbour downscale. Defaults to [`DEFAULT_CELL_W`].
    pub cell_w: u32,
    /// Cell height after nearest-neighbour downscale. Defaults to [`DEFAULT_CELL_H`].
    pub cell_h: u32,
    /// Maximum number of GOP keyframes to extract (0 = all). This bounds grid
    /// size + encode cost server-side on long captures; consumers can tell a
    /// capped preview from the full set via `total_gops`.
    pub max_gops: u32,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            cols: DEFAULT_COLS,
            cell_w: DEFAULT_CELL_W,
            cell_h: DEFAULT_CELL_H,
            max_gops: 0,
        }
    }
}

/// One extracted, downscaled keyframe cell.
#[derive(Debug, Clone)]
pub struct CellData {
    /// GOP index (0-based, in file order).
    pub gop_index: usize,
    /// Frame count of this GOP.
    pub frame_count: u16,
    /// This GOP's native dimensions (per-GOP dims can differ from the header's
    /// max dims in multi-res files).
    pub gop_width: u16,
    pub gop_height: u16,
    /// Column in the sheet (0-based).
    pub col: u32,
    /// Row in the sheet (0-based).
    pub row: u32,
    /// Downscaled RGBA pixels (`cell_w * cell_h * 4` bytes).
    pub rgba: Vec<u8>,
}

/// Result of extraction: the cells plus source-level metadata a layout
/// descriptor needs.
#[derive(Debug, Clone)]
pub struct ExtractResult {
    pub cells: Vec<CellData>,
    /// Total GOP count in the source file (from the ZIDX index), independent
    /// of `max_gops`.
    pub total_gops: usize,
    /// Header dims (max dims for multi-res files).
    pub source_width: u32,
    pub source_height: u32,
    /// `source_width / source_height`, rounded to 4 decimal places.
    pub aspect_ratio: f64,
    /// Source file name (for the layout descriptor).
    pub source: String,
}

/// Extract one downscaled keyframe cell per GOP from in-memory `.zmbc` bytes.
///
/// Returns `Err(reason)` if the input is not a valid seekable `.zmbc` or any
/// keyframe fails to decode.
pub fn extract_keyframe_cells(
    bytes: &[u8],
    opts: &ExtractOptions,
    source_name: &str,
) -> Result<ExtractResult, String> {
    if opts.cols == 0 || opts.cell_w == 0 || opts.cell_h == 0 {
        return Err("cols, cell-width and cell-height must all be > 0".to_string());
    }

    let mut reader =
        SeekableZmbcReader::new(Cursor::new(bytes)).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();
    let total_gops = reader.index().map(|idx| idx.gop_count()).unwrap_or(0);

    let mut cells: Vec<CellData> = Vec::new();
    let mut gop_index: usize = 0;
    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read GOP #{gop_index}: {e}"))?
    {
        if opts.max_gops > 0 && gop_index >= opts.max_gops as usize {
            break;
        }
        let ContainerBlock::Gop(g) = block;

        // keyframe early-stop: decompress only [0..keyframe_decompressed].
        let prefix = decompress_prefix(
            &g.video.gop_video_payload,
            header.compression,
            g.video.keyframe_decompressed as usize,
        )
        .map_err(|e| format!("keyframe early-stop GOP #{gop_index}: {e}"))?;
        if prefix.len() < g.video.keyframe_decompressed as usize {
            return Err(format!(
                "GOP #{gop_index}: keyframe stream shorter than declared \
                 keyframe_decompressed={} (got {})",
                g.video.keyframe_decompressed,
                prefix.len()
            ));
        }

        let mut decoder =
            ZmbzDecoder::new_with_pixel_format(g.gop_width, g.gop_height, header.pixel_format);
        let mut stream = GopStreamDecoder::new(&mut decoder, &prefix, prefix.len() as u32, 0);
        let df = stream
            .try_next()
            .map_err(|e| format!("decode keyframe GOP #{gop_index}: {e}"))?
            .ok_or_else(|| format!("GOP #{gop_index}: empty keyframe"))?;

        let rgba = downscale_nn(
            &df.pixels,
            df.width as u32,
            df.height as u32,
            opts.cell_w,
            opts.cell_h,
        );
        if rgba.len() != (opts.cell_w * opts.cell_h * 4) as usize {
            return Err(format!(
                "GOP #{gop_index}: downscale produced {} bytes, expected {}",
                rgba.len(),
                opts.cell_w * opts.cell_h * 4
            ));
        }

        cells.push(CellData {
            gop_index,
            frame_count: g.frame_count,
            gop_width: g.gop_width,
            gop_height: g.gop_height,
            col: (gop_index as u32) % opts.cols,
            row: (gop_index as u32) / opts.cols,
            rgba,
        });
        gop_index += 1;
    }

    if cells.is_empty() {
        return Err("no GOPs found — nothing to thumbnail".to_string());
    }

    Ok(ExtractResult {
        cells,
        total_gops,
        source_width: header.width as u32,
        source_height: header.height as u32,
        aspect_ratio: aspect_ratio(header.width, header.height),
        source: source_name.to_string(),
    })
}

/// Nearest-neighbour **downscale** an RGBA buffer to `out_w` × `out_h`.
///
/// Same implementation as `zmbc-inspect/src/render.rs::downscale_nn` — keeps
/// palette / flat-colour demoscene content crisp and is trivially fast. Kept
/// here so the Worker path does not need the `zmbc-inspect` binary crate.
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

/// `width / height` rounded to 4 decimal places, or 0.0 when `height == 0`.
fn aspect_ratio(width: u16, height: u16) -> f64 {
    if height == 0 {
        return 0.0;
    }
    let ratio = f64::from(width) / f64::from(height);
    (ratio * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use zmbc_core::{
        chunk::write_chunk, CompressionType, Framerate, GopAudioStream, GopBlock, HeaderFlags,
        PixelFormat, ZmbzEncoder, INDEX_ENTRY_SIZE_AT_START, ZIDX_AT_START_COUNT_SIZE,
    };

    /// 2-GOP chunked fixture (ZMBC header | at-start ZIDX | GOP chunks),
    /// each GOP's frames a deterministic vertical gradient so keyframe
    /// pixels are meaningful and downscale is exercised.
    pub(crate) fn build_two_gop_fixture() -> Vec<u8> {
        let width: u16 = 16;
        let height: u16 = 16;
        let pixel_format = PixelFormat::Rgb565;
        let compression = CompressionType::Zlib;
        let frames_per_gop: u16 = 4;

        let header = zmbc_core::ZmbcHeader {
            width,
            height,
            pixel_format,
            compression,
            audio_codec: zmbc_core::AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            audio_bits_per_sample: 0,
            framerate: Framerate { num: 60, den: 1 },
            frame_count: 2 * frames_per_gop as u32,
            flags: HeaderFlags::EMPTY,
            display_aspect_ratio: zmbc_core::PAR_SQUARE,
            gop_count: 2,
        };

        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();
        let header_content = header_buf[4..].to_vec();

        // Encode GOP blocks first — sizes are needed before the ZIDX.
        let mut encoder = ZmbzEncoder::new(width, height, pixel_format, compression);
        let mut gop_chunks: Vec<Vec<u8>> = Vec::new();
        let mut gop_chunk_sizes: Vec<u32> = Vec::new();
        for gop_idx in 0..2u8 {
            let mut frames: Vec<Vec<u8>> = Vec::with_capacity(frames_per_gop as usize);
            for _ in 0..frames_per_gop {
                let mut frame = Vec::with_capacity(width as usize * height as usize * 2);
                for y in 0..height {
                    let c: u16 = (y << 11) | ((gop_idx as u16) << 5) | 0x1F;
                    let bytes = c.to_le_bytes();
                    for _ in 0..width {
                        frame.extend_from_slice(&bytes);
                    }
                }
                frames.push(frame);
            }
            let slices: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
            let video = encoder.encode_gop_atomic_video(&slices, None).unwrap();
            let block = GopBlock::with_audio(
                frames_per_gop,
                video,
                GopAudioStream::default(),
                width,
                height,
                0xFF,
            );
            let mut block_bytes = Vec::new();
            block.write(&mut block_bytes).unwrap();
            let chunk_size = (zmbc_core::chunk::CHUNK_HEADER_SIZE + block_bytes.len()) as u32;
            gop_chunk_sizes.push(chunk_size);
            gop_chunks.push(block_bytes);
        }

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

        // §E.7 at-start ZIDX: u32 count + 5-byte entries.
        let mut zidx_content =
            Vec::with_capacity(ZIDX_AT_START_COUNT_SIZE + 2 * INDEX_ENTRY_SIZE_AT_START);
        zidx_content.extend_from_slice(&2u32.to_le_bytes());
        for &size in &gop_chunk_sizes {
            zidx_content.extend_from_slice(&size.to_le_bytes());
            zidx_content.push(frames_per_gop.min(u8::MAX as u16) as u8);
        }
        write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

        for block_bytes in &gop_chunks {
            write_chunk(&mut buf, b"GOP\0", block_bytes).unwrap();
        }
        buf
    }

    #[test]
    fn extracts_two_cells_with_source_metadata() {
        let bytes = build_two_gop_fixture();
        let opts = ExtractOptions {
            cols: 2,
            cell_w: 32,
            cell_h: 32,
            max_gops: 0,
        };
        let res = extract_keyframe_cells(&bytes, &opts, "fixture.zmbc").unwrap();
        assert_eq!(res.cells.len(), 2);
        assert_eq!(res.total_gops, 2);
        assert_eq!(res.source_width, 16);
        assert_eq!(res.source_height, 16);
        assert_eq!(res.aspect_ratio, 1.0);
        assert_eq!(res.source, "fixture.zmbc");
        assert_eq!(res.cells[0].gop_index, 0);
        assert_eq!(res.cells[1].gop_index, 1);
        assert_eq!(res.cells[0].frame_count, 4);
        assert_eq!(res.cells[0].gop_width, 16);
        assert_eq!(res.cells[0].gop_height, 16);
        assert_eq!(res.cells[0].col, 0);
        assert_eq!(res.cells[0].row, 0);
        assert_eq!(res.cells[1].col, 1);
        assert_eq!(res.cells[0].rgba.len(), 32 * 32 * 4);
    }

    #[test]
    fn caps_extraction_with_max_gops() {
        let bytes = build_two_gop_fixture();
        let opts = ExtractOptions {
            cols: 2,
            cell_w: 32,
            cell_h: 32,
            max_gops: 1,
        };
        let res = extract_keyframe_cells(&bytes, &opts, "cap.zmbc").unwrap();
        assert_eq!(res.cells.len(), 1);
        assert_eq!(res.total_gops, 2, "total_gops still reports the full file");
        assert_eq!(res.cells[0].gop_index, 0);
    }

    #[test]
    fn rejects_empty_input() {
        let err = extract_keyframe_cells(&[], &ExtractOptions::default(), "e.zmbc").unwrap_err();
        assert!(!err.is_empty());
    }

    #[test]
    fn rejects_zero_cols() {
        let bytes = build_two_gop_fixture();
        let opts = ExtractOptions {
            cols: 0,
            ..ExtractOptions::default()
        };
        assert!(extract_keyframe_cells(&bytes, &opts, "z.zmbc").is_err());
    }

    #[test]
    fn downscale_nn_matches_reference_shapes() {
        // Identity when sizes match.
        let rgba = vec![0u8; 8 * 8 * 4];
        let out = downscale_nn(&rgba, 8, 8, 8, 8);
        assert_eq!(out.len(), 8 * 8 * 4);
        // Half resolution.
        let out = downscale_nn(&rgba, 8, 8, 4, 4);
        assert_eq!(out.len(), 4 * 4 * 4);
        // Zero-guard.
        assert!(downscale_nn(&rgba, 8, 8, 0, 4).is_empty());
    }

    #[test]
    fn aspect_ratio_helper_rounds_to_4_decimals() {
        assert_eq!(aspect_ratio(16, 9), 1.7778);
        assert_eq!(aspect_ratio(320, 240), 1.3333);
        assert_eq!(aspect_ratio(0, 16), 0.0);
        assert_eq!(aspect_ratio(16, 0), 0.0);
    }
}
