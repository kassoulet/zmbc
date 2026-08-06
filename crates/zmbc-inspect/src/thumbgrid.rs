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
//! - `<output>.avif` — the grid image (contact sheet)
//! - `<output>.layout.json` — grid layout descriptor (cols/rows/cell
//!   size, per-cell GOP index + frame count) for the studio slider
//!   and moderation email compositor to place cells precisely.
//!
//! The same keyframe RGBA buffers are what PDQ screening will hash
//! (this subcommand is the reference extractor); this CLI keeps them
//! transient (grid only) and never stores raw frames.

use std::fs::File;
use std::path::Path;

use serde::Serialize;
use zmbc_core::{
    decompress_prefix, ContainerBlock, GopStreamDecoder, PixelFormat, SeekableZmbcReader,
    ZmbzDecoder,
};

/// Default grid columns.
pub(crate) const DEFAULT_COLS: u32 = 8;
/// Default cell width in pixels.
pub(crate) const DEFAULT_CELL_W: u32 = 160;
/// Default cell height in pixels.
pub(crate) const DEFAULT_CELL_H: u32 = 120;

/// One grid cell's placement + provenance.
#[derive(Serialize, serde::Deserialize)]
struct CellDescriptor {
    /// GOP index (0-based, in file order).
    gop_index: usize,
    /// Frame count of this GOP.
    frame_count: u16,
    /// This GOP's native dimensions — per-GOP dims can differ from the
    /// header's max dims in multi-res (§6.32) files, so consumers must
    /// use these to map the cell back to a real frame region.
    #[serde(default)]
    gop_width: u16,
    #[serde(default)]
    gop_height: u16,
    /// Column (0-based).
    col: u32,
    /// Row (0-based).
    row: u32,
}

/// Grid layout descriptor written next to the AVIF.
#[derive(Serialize, serde::Deserialize)]
struct GridLayout {
    cols: u32,
    rows: u32,
    cell_width: u32,
    cell_height: u32,
    /// Number of keyframes actually rendered into the grid (≤ `total_gops`
    /// when a cap is applied).
    gop_count: usize,
    /// Total GOP count in the source file — lets consumers (slider,
    /// moderation email, PDQ) know when the grid is a capped preview
    /// rather than the full set.
    total_gops: usize,
    /// Source video's header dimensions (max dims for multi-res files).
    /// `#[serde(default)]` keeps old layout.json artifacts (generated
    /// before these fields existed) deserializable.
    #[serde(default)]
    source_width: u32,
    #[serde(default)]
    source_height: u32,
    /// `source_width / source_height` — the moderation email compositor
    /// and slider use this to frame/aspect-fit real frames without
    /// re-probing the `.zmbc` header.
    #[serde(default)]
    aspect_ratio: f64,
    /// slider mapping: the exact rational source framerate, so a
    /// consumer can map a grid cell → GOP → absolute frame → timestamp
    /// without parsing the `.zmbc` footer. `#[serde(default)]` keeps old
    /// layout.json artifacts (generated before these fields existed)
    /// deserializable.
    #[serde(default)]
    framerate_num: u32,
    #[serde(default)]
    framerate_den: u32,
    source: String,
    cells: Vec<CellDescriptor>,
}

/// Render `<input>.zmbc` → `<output>.avif` + `<output>.layout.json`.
///
/// `max_gops` caps the number of GOP keyframes rendered (0 = all). This
/// bounds grid size + AVIF encode cost for server-side use on long
/// captures; the layout descriptor records `total_gops` so consumers can
/// tell a capped preview from the full set.
pub(crate) fn run_thumbgrid(
    input: &str,
    output: Option<&str>,
    cols: u32,
    cell_w: u32,
    cell_h: u32,
    max_gops: u32,
) -> Result<(), String> {
    if cols == 0 || cell_w == 0 || cell_h == 0 {
        return Err("cols, cell-width and cell-height must all be > 0".to_string());
    }

    let file = File::open(input).map_err(|e| format!("cannot open '{input}': {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();
    // Total GOP count straight from the ZIDX index (cheap — already
    // parsed by SeekableZmbcReader::new).
    let total_gops = reader.index().map(|idx| idx.gop_count()).unwrap_or(0);

    // ── Pass 1: extract one keyframe cell per GOP ────────────────────
    let mut cells: Vec<Vec<u8>> = Vec::new();
    let mut descriptors: Vec<CellDescriptor> = Vec::new();

    let mut gop_index: usize = 0;
    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read GOP #{gop_index}: {e}"))?
    {
        // ── /grid-scale cap ──────────────────────────────
        // Stop extracting once the cap is reached; the grid + AVIF
        // encode stay bounded regardless of how long the capture is.
        if max_gops > 0 && gop_index >= max_gops as usize {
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

        // stretch the keyframe to the fixed cell (default 160×120
        // = 4:3) so cells always fill the browse-card box — see render.rs.
        let cell = crate::render::stretch_to_cell(
            &df.pixels,
            df.width as u32,
            df.height as u32,
            cell_w,
            cell_h,
        );
        if cell.len() != (cell_w * cell_h * 4) as usize {
            return Err(format!(
                "GOP #{gop_index}: downscale produced {} bytes, expected {}",
                cell.len(),
                cell_w * cell_h * 4
            ));
        }

        let col = (gop_index as u32) % cols;
        let row = (gop_index as u32) / cols;
        cells.push(cell);
        descriptors.push(CellDescriptor {
            gop_index,
            frame_count: g.frame_count,
            gop_width: g.gop_width,
            gop_height: g.gop_height,
            col,
            row,
        });
        gop_index += 1;
    }

    if cells.is_empty() {
        return Err("no GOPs found — nothing to thumbnail".to_string());
    }

    // ── Pass 2: compose grid + encode AVIF ───────────────────────────
    let rows = (cells.len() as u32).div_ceil(cols);
    let grid_w = cols * cell_w;
    let grid_h = rows * cell_h;
    let mut grid = vec![0u8; (grid_w * grid_h * 4) as usize];

    for (i, cell) in cells.iter().enumerate() {
        let col = (i as u32) % cols;
        let row = (i as u32) / cols;
        for y in 0..cell_h {
            let src_row = &cell[(y * cell_w * 4) as usize..((y + 1) * cell_w * 4) as usize];
            let dst_off = ((row * cell_h + y) * grid_w + col * cell_w) as usize * 4;
            grid[dst_off..dst_off + src_row.len()].copy_from_slice(src_row);
        }
    }

    let avif = crate::render::encode_avif(&grid, grid_w, grid_h)
        .map_err(|e| format!("AVIF grid encode: {e}"))?;

    let out_avif = output
        .map(str::to_owned)
        .unwrap_or_else(|| default_output_path(input));
    let out_layout = format!("{out_avif}.layout.json");

    std::fs::write(&out_avif, &avif).map_err(|e| format!("write {out_avif}: {e}"))?;

    let layout = GridLayout {
        cols,
        rows,
        cell_width: cell_w,
        cell_height: cell_h,
        gop_count: cells.len(),
        total_gops,
        source_width: header.width as u32,
        source_height: header.height as u32,
        aspect_ratio: aspect_ratio(header.width, header.height),
        framerate_num: header.framerate.num,
        framerate_den: header.framerate.den,
        source: Path::new(input)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(input)
            .to_string(),
        cells: descriptors,
    };
    let layout_json =
        serde_json::to_string_pretty(&layout).map_err(|e| format!("serialize layout: {e}"))?;
    std::fs::write(&out_layout, &layout_json).map_err(|e| format!("write {out_layout}: {e}"))?;

    let capped_note = if max_gops > 0 && cells.len() < total_gops {
        format!(" (capped at {max_gops} of {total_gops} GOPs)")
    } else {
        String::new()
    };
    println!(
        "thumbgrid: {} GOP keyframes → {out_avif} ({}x{}, {} cols, {} rows, {}x{} cells) + layout{}",
        cells.len(),
        grid_w,
        grid_h,
        cols,
        rows,
        cell_w,
        cell_h,
        capped_note
    );
    Ok(())
}

/// `width / height` as a rounded f64 aspect ratio (4 decimal places),
/// or 0.0 when `height` is 0 (defensive — header validation rejects
/// zero dims, but a consumer shouldn't divide by zero).
fn aspect_ratio(width: u16, height: u16) -> f64 {
    if height == 0 {
        return 0.0;
    }
    let ratio = f64::from(width) / f64::from(height);
    (ratio * 10_000.0).round() / 10_000.0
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
    fn thumbgrid_writes_avif_and_layout_for_two_gops() {
        let bytes = build_two_gop_fixture();
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-src.zmbc");
        std::fs::write(&src, &bytes).unwrap();

        let out = dir.join("zmbc-thumbgrid-out.avif");
        let out_str = out.to_str().unwrap().to_string();

        let result = run_thumbgrid(src.to_str().unwrap(), Some(&out_str), 2, 32, 32, 0);
        assert!(result.is_ok(), "thumbgrid should succeed: {result:?}");

        let avif = std::fs::read(&out).unwrap();
        assert!(
            avif.windows(4).any(|w| w == b"avif"),
            "output should be an AVIF file"
        );

        let layout_path = format!("{out_str}.layout.json");
        let layout_json = std::fs::read_to_string(&layout_path).unwrap();
        let layout: GridLayout = serde_json::from_str(&layout_json).unwrap();
        assert_eq!(layout.cols, 2);
        assert_eq!(layout.rows, 1);
        assert_eq!(layout.gop_count, 2);
        assert_eq!(layout.total_gops, 2);
        assert_eq!(layout.source_width, 16);
        assert_eq!(layout.source_height, 16);
        assert_eq!(layout.aspect_ratio, 1.0);
        // the layout must carry the source framerate.
        assert_eq!(layout.framerate_num, 60);
        assert_eq!(layout.framerate_den, 1);
        assert_eq!(layout.cells.len(), 2);
        assert_eq!(layout.cells[0].gop_index, 0);
        assert_eq!(layout.cells[1].gop_index, 1);
        assert_eq!(layout.cells[0].frame_count, 4);
        assert_eq!(layout.cells[0].gop_width, 16);
        assert_eq!(layout.cells[0].gop_height, 16);

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
        std::fs::remove_file(&layout_path).ok();
    }

    #[test]
    fn thumbgrid_caps_gop_count_with_max_gops() {
        // 2-GOP fixture but capped at 1 → grid must contain only the
        // first keyframe, while total_gops still reports 2.
        let bytes = build_two_gop_fixture();
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-cap.zmbc");
        std::fs::write(&src, &bytes).unwrap();

        let out = dir.join("zmbc-thumbgrid-cap.avif");
        let out_str = out.to_str().unwrap().to_string();

        let result = run_thumbgrid(src.to_str().unwrap(), Some(&out_str), 2, 32, 32, 1);
        assert!(
            result.is_ok(),
            "capped thumbgrid should succeed: {result:?}"
        );

        let layout_path = format!("{out_str}.layout.json");
        let layout_json = std::fs::read_to_string(&layout_path).unwrap();
        let layout: GridLayout = serde_json::from_str(&layout_json).unwrap();
        assert_eq!(layout.gop_count, 1, "grid should hold 1 cell");
        assert_eq!(
            layout.total_gops, 2,
            "total_gops still reports the full file"
        );
        assert_eq!(layout.source_width, 16);
        assert_eq!(layout.source_height, 16);
        assert_eq!(layout.aspect_ratio, 1.0);
        assert_eq!(layout.framerate_num, 60);
        assert_eq!(layout.framerate_den, 1);
        assert_eq!(layout.cells.len(), 1);
        assert_eq!(layout.cells[0].gop_index, 0);
        assert_eq!(layout.cells[0].gop_width, 16);
        assert_eq!(layout.cells[0].gop_height, 16);
        assert_eq!(layout.rows, 1);

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
        std::fs::remove_file(&layout_path).ok();
    }

    #[test]
    fn layout_deserializes_legacy_json_without_new_fields() {
        // layout.json files generated before the source-dims/aspect-ratio
        // fields existed must still deserialize (serde(default)) — a
        // consumer with a newer binary parsing an older artifact.
        let legacy = r#"{
          "cols": 2,
          "rows": 1,
          "cell_width": 32,
          "cell_height": 32,
          "gop_count": 2,
          "total_gops": 2,
          "source": "legacy.zmbc",
          "cells": [
            {"gop_index": 0, "frame_count": 4, "col": 0, "row": 0},
            {"gop_index": 1, "frame_count": 4, "col": 1, "row": 0}
          ]
        }"#;
        let layout: GridLayout = serde_json::from_str(legacy).unwrap();
        assert_eq!(layout.source_width, 0);
        assert_eq!(layout.source_height, 0);
        assert_eq!(layout.aspect_ratio, 0.0);
        assert_eq!(layout.framerate_num, 0);
        assert_eq!(layout.framerate_den, 0);
        assert_eq!(layout.cells[0].gop_width, 0);
        assert_eq!(layout.cells[0].gop_height, 0);
        assert_eq!(layout.cells[0].gop_index, 0);
    }

    #[test]
    fn aspect_ratio_helper_rounds_to_4_decimals() {
        assert_eq!(aspect_ratio(16, 9), 1.7778);
        assert_eq!(aspect_ratio(320, 240), 1.3333);
        assert_eq!(aspect_ratio(384, 272), 1.4118);
        assert_eq!(aspect_ratio(1280, 720), 1.7778);
        assert_eq!(aspect_ratio(0, 16), 0.0);
        assert_eq!(
            aspect_ratio(16, 0),
            0.0,
            "zero height must not divide by zero"
        );
    }

    #[test]
    fn thumbgrid_rejects_empty_input_file() {
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-empty.zmbc");
        std::fs::write(&src, b"").unwrap();
        let out = dir.join("zmbc-thumbgrid-empty.avif");
        let out_str = out.to_str().unwrap().to_string();

        let result = run_thumbgrid(src.to_str().unwrap(), Some(&out_str), 2, 32, 32, 0);
        assert!(result.is_err(), "empty file must fail");

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
        std::fs::remove_file(format!("{out_str}.layout.json")).ok();
    }

    #[test]
    fn thumbgrid_rejects_zero_cols() {
        let bytes = build_two_gop_fixture();
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-zero.zmbc");
        std::fs::write(&src, &bytes).unwrap();

        let result = run_thumbgrid(src.to_str().unwrap(), None, 0, 32, 32, 0);
        assert!(result.is_err(), "cols=0 must fail");

        std::fs::remove_file(&src).ok();
    }
}
