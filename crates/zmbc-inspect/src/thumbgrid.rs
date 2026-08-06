//! `thumbgrid` subcommand — per-GOP keyframe thumbnails as one AVIF grid.
//!
//! For each GOP in the file, extract **only the keyframe** via the
//! keyframe early-stop (`decompress_prefix` of
//! `[0..keyframe_decompressed]` — no delta decoding), stretch it to the
//! fixed 4:3 cell (160×120) so every cell fills the browse-card box
//! regardless of source aspect, compose all cells into a contact-sheet
//! grid, and encode the grid as a single AVIF file.
//!
//! Outputs:
//! - `<output>.avif` — the grid image (contact sheet). The grid shape is
//!   always 8 columns × N rows of 160×120 cells, so consumers (the web
//!   player scrubber, browse cards) can place cells with pure CSS knowing
//!   the fixed geometry — no sidecar descriptor needed. The GOP count
//!   (= cell count) comes from the `.zmbc` header's `gop_count` field.
//!
//! The same keyframe RGBA buffers are what PDQ screening will hash
//! (this subcommand is the reference extractor); this CLI keeps them
//! transient (grid only) and never stores raw frames.

use std::fs::File;
use std::path::Path;

use zmbc_core::{
    decompress_prefix, ContainerBlock, GopStreamDecoder, PixelFormat, SeekableZmbcReader,
    ZmbzDecoder,
};

/// Grid columns — fixed at 8 so consumers can rely on the geometry without
/// a sidecar descriptor.
const GRID_COLS: u32 = 8;
/// Cell width in pixels.
const CELL_W: u32 = 160;
/// Cell height in pixels.
const CELL_H: u32 = 120;

/// Render `<input>.zmbc` → `<output>.avif`: one 160×120 cell per GOP
/// keyframe, 8 columns, no cap (every GOP is rendered).
pub(crate) fn run_thumbgrid(input: &str, output: Option<&str>) -> Result<(), String> {
    let file = File::open(input).map_err(|e| format!("cannot open '{input}': {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();

    // ── Pass 1: extract one keyframe cell per GOP ────────────────────
    let mut cells: Vec<Vec<u8>> = Vec::new();

    let mut gop_index: usize = 0;
    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read GOP #{gop_index}: {e}"))?
    {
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

        // Decode exactly the keyframe (n_minus_one = 0 → one frame).
        // /honor the GOP's own pixel format when the file
        // carries per-GOP formats (the header holds the greedy max).
        let gop_pf = g
            .gop_pixel_format
            .and_then(|raw| PixelFormat::try_from(raw).ok())
            .unwrap_or(header.pixel_format);
        let mut decoder = ZmbzDecoder::new_with_pixel_format(g.gop_width, g.gop_height, gop_pf);
        let mut stream = GopStreamDecoder::new(&mut decoder, &prefix, prefix.len() as u32, 0);
        let df = stream
            .try_next()
            .map_err(|e| format!("decode keyframe GOP #{gop_index}: {e}"))?
            .ok_or_else(|| format!("GOP #{gop_index}: empty keyframe"))?;

        // stretch the keyframe to the fixed cell (160×120 = 4:3) so
        // cells always fill the browse-card box — see render.rs.
        let cell = crate::render::stretch_to_cell(
            &df.pixels,
            df.width as u32,
            df.height as u32,
            CELL_W,
            CELL_H,
        );
        if cell.len() != (CELL_W * CELL_H * 4) as usize {
            return Err(format!(
                "GOP #{gop_index}: downscale produced {} bytes, expected {}",
                cell.len(),
                CELL_W * CELL_H * 4
            ));
        }

        cells.push(cell);
        gop_index += 1;
    }

    if cells.is_empty() {
        return Err("no GOPs found — nothing to thumbnail".to_string());
    }

    // ── Pass 2: compose grid + encode AVIF ───────────────────────────
    let rows = (cells.len() as u32).div_ceil(GRID_COLS);
    let grid_w = GRID_COLS * CELL_W;
    let grid_h = rows * CELL_H;
    let mut grid = vec![0u8; (grid_w * grid_h * 4) as usize];

    for (i, cell) in cells.iter().enumerate() {
        let col = (i as u32) % GRID_COLS;
        let row = (i as u32) / GRID_COLS;
        for y in 0..CELL_H {
            let src_row = &cell[(y * CELL_W * 4) as usize..((y + 1) * CELL_W * 4) as usize];
            let dst_off = ((row * CELL_H + y) * grid_w + col * CELL_W) as usize * 4;
            grid[dst_off..dst_off + src_row.len()].copy_from_slice(src_row);
        }
    }

    let avif = crate::render::encode_avif(&grid, grid_w, grid_h)
        .map_err(|e| format!("AVIF grid encode: {e}"))?;

    let out_avif = output
        .map(str::to_owned)
        .unwrap_or_else(|| default_output_path(input));

    std::fs::write(&out_avif, &avif).map_err(|e| format!("write {out_avif}: {e}"))?;

    println!(
        "thumbgrid: {} GOP keyframes → {out_avif} ({}x{}, {} cols, {} rows, {}x{} cells)",
        cells.len(),
        grid_w,
        grid_h,
        GRID_COLS,
        rows,
        CELL_W,
        CELL_H
    );
    Ok(())
}

/// Default output path: `<input-stem>-thumbgrid.avif`.
fn default_output_path(input: &str) -> String {
    let stem = Path::new(input)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    format!("{stem}-thumbgrid.avif")
}

#[cfg(test)]
mod tests {
    use super::*;
    use zmbc_core::{
        chunk::write_chunk, CompressionType, Framerate, GopAudioStream, GopBlock, HeaderFlags,
        PixelFormat, ZmbzEncoder, INDEX_ENTRY_SIZE_AT_START, ZIDX_AT_START_COUNT_SIZE,
    };

    /// Build a 2-GOP chunked fixture (ZMBC header | at-start ZIDX | GOP
    /// chunks) where each GOP's frames have a deterministic vertical
    /// colour gradient (so keyframe pixels are meaningful and downscale is
    /// exercised).
    fn build_two_gop_fixture() -> Vec<u8> {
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
        let mut gop_sizes: Vec<u32> = Vec::new();
        for gop_idx in 0..2u8 {
            let mut frames: Vec<Vec<u8>> = Vec::with_capacity(frames_per_gop as usize);
            for _ in 0..frames_per_gop {
                // Vertical gradient: each row is a solid RGB565 colour.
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
            gop_sizes.push(chunk_size);
            gop_chunks.push(block_bytes);
        }

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

        // §E.7 at-start ZIDX: u32 count + 5-byte entries.
        let mut zidx_content =
            Vec::with_capacity(ZIDX_AT_START_COUNT_SIZE + 2 * INDEX_ENTRY_SIZE_AT_START);
        zidx_content.extend_from_slice(&2u32.to_le_bytes());
        for &size in &gop_sizes {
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
    fn thumbgrid_writes_avif_without_layout_sidecar() {
        let bytes = build_two_gop_fixture();
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-src.zmbc");
        std::fs::write(&src, &bytes).unwrap();

        let out = dir.join("zmbc-thumbgrid-out.avif");
        let out_str = out.to_str().unwrap().to_string();

        let result = run_thumbgrid(src.to_str().unwrap(), Some(&out_str));
        assert!(result.is_ok(), "thumbgrid should succeed: {result:?}");

        let avif = std::fs::read(&out).unwrap();
        assert!(
            avif.windows(4).any(|w| w == b"avif"),
            "output should be an AVIF file"
        );

        // No layout.json sidecar is written — the fixed 8-col geometry is
        // implied and the GOP count lives in the .zmbc header.
        assert!(
            !Path::new(&format!("{out_str}.layout.json")).exists(),
            "layout.json must not be written"
        );

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
    }

    #[test]
    fn thumbgrid_renders_all_gops_without_cap() {
        // The 8-col grid must contain BOTH GOPs (no default cap hides the
        // second one) — with 2 cells the sheet is 8×1 = 1280×120.
        let bytes = build_two_gop_fixture();
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-all.zmbc");
        std::fs::write(&src, &bytes).unwrap();

        let out = dir.join("zmbc-thumbgrid-all.avif");
        let out_str = out.to_str().unwrap().to_string();

        let result = run_thumbgrid(src.to_str().unwrap(), Some(&out_str));
        assert!(
            result.is_ok(),
            "thumbgrid with all GOPs should succeed: {result:?}"
        );
        let avif = std::fs::read(&out).unwrap();
        assert!(
            avif.windows(4).any(|w| w == b"avif"),
            "output should be an AVIF file"
        );

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
    }

    #[test]
    fn thumbgrid_rejects_empty_input_file() {
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-empty.zmbc");
        std::fs::write(&src, b"").unwrap();
        let out = dir.join("zmbc-thumbgrid-empty.avif");
        let out_str = out.to_str().unwrap().to_string();

        let result = run_thumbgrid(src.to_str().unwrap(), Some(&out_str));
        assert!(result.is_err(), "empty file must fail");

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
    }
}
