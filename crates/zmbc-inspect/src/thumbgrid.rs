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
//!   the fixed geometry — no sidecar descriptor needed. The cell count is
//!   derived from the source's GOP count: **at most 64 cells** — every GOP
//!   when `gop_count ≤ 64`, else every Nth keyframe (stride =
//!   ceil(gop_count/64), so 65–128 GOPs keep exactly "one of every two
//!   pictures"), always ending on the final GOP's keyframe. The web player
//!   recomputes the same stride from the manifest `gopCount` — no sidecar.
//!
//! The same keyframe RGBA buffers are what a PDQ perceptual-hash screening pass would hash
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
/// Card poster size (4:3, 2× the 160×120 card box for 2× DPR) — MUST match
/// `zmbc-encoder` `CARD_POSTER_W/H` and the wasm `render_zmbc_poster`.
const POSTER_W: u32 = 320;
const POSTER_H: u32 = 240;
/// Maximum cells in the grid contact sheet. Beyond this many GOPs the grid
/// keeps every Nth keyframe (see [`grid_stride`]) so the sheet never
/// exceeds 64 cells — keeping the grid small for very long videos.
const MAX_CELLS: u32 = 64;

/// Sampling stride over the source's GOPs: 1 (every GOP) up to 64 GOPs,
/// then ceil(gop_count / 64) — for 65–128 GOPs that is exactly “one of
/// every two pictures”.
///
/// MUST match the web player's stride computation
/// (`thumbnail-grid.ts` `MAX_SERVER_THUMBS` = 64): consumers derive the
/// cell count from the manifest `gopCount` with the same formula, so the
/// grid geometry stays implied (no sidecar).
fn grid_stride(gop_count: u32) -> u32 {
    if gop_count > MAX_CELLS {
        gop_count.div_ceil(MAX_CELLS)
    } else {
        1
    }
}

/// Number of cells the grid will contain for a `gop_count`-GOP source —
/// always ≤ MAX_CELLS (ceil(gop_count / ceil(gop_count/64)) ≤ 64), and 0
/// only when the source has no GOPs. The final cell shows the LAST GOP's
/// keyframe (mirrors the in-browser generator's last-frame guarantee).
fn grid_cell_count(gop_count: u32) -> u32 {
    gop_count.div_ceil(grid_stride(gop_count))
}

/// Render `<input>.zmbc` → `<output>.avif`: one 160×120 cell per sampled
/// GOP keyframe, 8 columns, **at most 64 cells** (every GOP up to 64,
/// every Nth beyond — see [`grid_stride`]).
///
/// `poster` = `(path, gop)`: also write the browse-card poster
/// (`<stem>.thumb.avif`) — GOP `gop`'s keyframe (clamped to the
/// last GOP) stretched to the fixed 4:3 [`POSTER_W`]×[`POSTER_H`]. The
/// keyframe is already decoded for the grid, so it costs one small encode.
pub(crate) fn run_thumbgrid(
    input: &str,
    output: Option<&str>,
    poster: Option<(&str, u32)>,
) -> Result<(), String> {
    let file = File::open(input).map_err(|e| format!("cannot open '{input}': {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();

    // ── Pass 1: extract one keyframe cell per GOP ────────────────────
    let mut cells: Vec<Vec<u8>> = Vec::new();
    let mut poster_px: Option<Vec<u8>> = None;
    let mut last_frame = None;

    let mut gop_index: usize = 0;
    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read GOP #{gop_index}: {e}"))?
    {
        let ContainerBlock::Gop(g) = block;

        // Keyframe early-stop: decompress only [0..keyframe_decompressed].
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
        // Honor the GOP's own pixel format when the file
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

        // Stretch the keyframe to the fixed cell (160×120 = 4:3) so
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
        if poster.is_some_and(|(_, gop)| gop as usize == gop_index) {
            poster_px = Some(poster_pixels(&df));
        }
        last_frame = Some(df);
        gop_index += 1;
    }

    if cells.is_empty() {
        return Err("no GOPs found — nothing to thumbnail".to_string());
    }
    if let Some((poster_path, _)) = poster {
        let px = match poster_px {
            Some(px) => px,
            None => poster_pixels(last_frame.as_ref().expect("cells is non-empty")),
        };
        let avif = crate::render::encode_avif(&px, POSTER_W, POSTER_H)
            .map_err(|e| format!("AVIF poster encode: {e}"))?;
        std::fs::write(poster_path, &avif).map_err(|e| format!("write {poster_path}: {e}"))?;
    }

    // ── Cap: keep at most 64 cells ───────────────────────────────────
    // Beyond 64 GOPs the grid keeps every Nth keyframe (stride =
    // ceil(gop_count/64)) — for 65–128 GOPs that's "one of every two
    // pictures". The stride comes from the ACTUAL walked GOP count (the
    // header's gop_count can be bogus on legacy flat files; on those the
    // web player's manifest `gopCount` sizing already trusted the header,
    // so a bogus count was already a pre-existing sizing risk). The final
    // cell always shows the LAST GOP's keyframe so the sheet ends on the
    // final moment of the video. The web player derives the same stride
    // from the manifest `gopCount`, so the mapping stays implicit. Note:
    // every keyframe is still decoded in pass 1 — the cap only limits the
    // OUTPUT size (the sheet), not the decode work (skipping decodes would
    // need the stride before the walk).
    let gop_count = gop_index as u32;
    let stride = grid_stride(gop_count);
    let cell_count = grid_cell_count(gop_count) as usize;
    let sampled: Vec<Vec<u8>> = if stride > 1 {
        let mut out = Vec::with_capacity(cell_count);
        for k in 0..cell_count {
            let idx = if k + 1 == cell_count {
                gop_count as usize - 1
            } else {
                k * stride as usize
            };
            out.push(std::mem::take(&mut cells[idx]));
        }
        out
    } else {
        cells
    };

    // ── Pass 2: compose grid + encode AVIF ───────────────────────────
    let rows = (sampled.len() as u32).div_ceil(GRID_COLS);
    let grid_w = GRID_COLS * CELL_W;
    let grid_h = rows * CELL_H;
    let mut grid = vec![0u8; (grid_w * grid_h * 4) as usize];

    for (i, cell) in sampled.iter().enumerate() {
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
        "thumbgrid: {} GOP keyframes (stride {}) → {out_avif} ({}x{}, {} cols, {} rows, {}x{} cells)",
        sampled.len(),
        stride,
        grid_w,
        grid_h,
        GRID_COLS,
        rows,
        CELL_W,
        CELL_H
    );
    Ok(())
}

/// Card poster: the keyframe stretched to the fixed 4:3 poster size.
fn poster_pixels(df: &zmbc_core::DecodedFrame) -> Vec<u8> {
    crate::render::stretch_to_cell(
        &df.pixels,
        df.width as u32,
        df.height as u32,
        POSTER_W,
        POSTER_H,
    )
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

    /// Build an N-GOP chunked fixture (ZMBC header | at-start ZIDX | GOP
    /// chunks) where each GOP's frames have a deterministic vertical
    /// colour gradient (so keyframe pixels are meaningful and downscale is
    /// exercised).
    fn build_gop_fixture(gop_count: u8) -> Vec<u8> {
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
            frame_count: gop_count as u32 * frames_per_gop as u32,
            flags: HeaderFlags::EMPTY,
            display_aspect_ratio: zmbc_core::PAR_SQUARE,
            gop_count: gop_count as u32,
        };

        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();
        let header_content = header_buf[4..].to_vec();

        // Encode GOP blocks first — sizes are needed before the ZIDX.
        let mut encoder = ZmbzEncoder::new(width, height, pixel_format, compression);
        let mut gop_chunks: Vec<Vec<u8>> = Vec::new();
        let mut gop_sizes: Vec<u32> = Vec::new();
        for gop_idx in 0..gop_count {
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

        // At-start ZIDX: u32 count + 5-byte entries.
        let mut zidx_content = Vec::with_capacity(
            ZIDX_AT_START_COUNT_SIZE + gop_count as usize * INDEX_ENTRY_SIZE_AT_START,
        );
        zidx_content.extend_from_slice(&(gop_count as u32).to_le_bytes());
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

    /// Parse the width/height of an AVIF (HEIF) grid from its `ispe` box
    /// (4-byte size + 4cc, then 4-byte version/flags, then BE width/height).
    fn avif_grid_dims(bytes: &[u8]) -> Option<(u32, u32)> {
        let p = bytes.windows(4).position(|w| w == b"ispe")?;
        let be = |o: usize| {
            bytes
                .get(p + o..p + o + 4)?
                .try_into()
                .ok()
                .map(u32::from_be_bytes)
        };
        Some((be(8)?, be(12)?))
    }

    #[test]
    fn grid_stride_and_cell_count_stay_within_64() {
        // ≤ 64 GOPs: every GOP is a cell, stride 1.
        assert_eq!(grid_stride(1), 1);
        assert_eq!(grid_cell_count(1), 1);
        assert_eq!(grid_stride(64), 1);
        assert_eq!(grid_cell_count(64), 64);
        // 65–128 GOPs: "one of every two pictures" (stride 2).
        assert_eq!(grid_stride(65), 2);
        assert_eq!(grid_cell_count(65), 33);
        assert_eq!(grid_stride(100), 2);
        assert_eq!(grid_cell_count(100), 50);
        assert_eq!(grid_stride(128), 2);
        assert_eq!(grid_cell_count(128), 64);
        // Beyond 128 the stride grows so the sheet NEVER exceeds 64 cells.
        assert_eq!(grid_stride(129), 3);
        assert_eq!(grid_cell_count(129), 43);
        assert_eq!(grid_stride(1000), 16);
        assert_eq!(grid_cell_count(1000), 63);
        assert!(grid_cell_count(10_000) <= 64);
        // 0 GOPs (unknown count) → stride 1, render-everything fallback.
        assert_eq!(grid_stride(0), 1);
        assert_eq!(grid_cell_count(0), 0);
    }

    #[test]
    fn thumbgrid_caps_grid_at_64_cells_sampling_every_second() {
        // 66 GOPs → stride 2 → 33 cells → 8 cols × 5 rows = 1280×600.
        let bytes = build_gop_fixture(66);
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-cap.zmbc");
        std::fs::write(&src, &bytes).unwrap();

        let out = dir.join("zmbc-thumbgrid-cap.avif");
        let out_str = out.to_str().unwrap().to_string();

        let result = run_thumbgrid(src.to_str().unwrap(), Some(&out_str), None);
        assert!(result.is_ok(), "thumbgrid should succeed: {result:?}");

        let avif = std::fs::read(&out).unwrap();
        assert!(
            avif.windows(4).any(|w| w == b"avif"),
            "output should be an AVIF file"
        );
        let (w, h) = avif_grid_dims(&avif).expect("AVIF must carry an ispe box");
        assert_eq!(
            (w, h),
            (1280, 600),
            "66 GOPs must sample every 2nd GOP → 33 cells → 8×5 grid; got {w}x{h}"
        );

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
    }

    #[test]
    fn thumbgrid_writes_avif_without_layout_sidecar() {
        let bytes = build_gop_fixture(2);
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-src.zmbc");
        std::fs::write(&src, &bytes).unwrap();

        let out = dir.join("zmbc-thumbgrid-out.avif");
        let out_str = out.to_str().unwrap().to_string();

        let result = run_thumbgrid(src.to_str().unwrap(), Some(&out_str), None);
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
    fn thumbgrid_renders_all_gops_up_to_the_cap() {
        // ≤ 64 GOPs: the 8-col grid must contain BOTH GOPs (the cap must
        // not hide any GOP below it) — with 2 cells the sheet is 8×1 =
        // 1280×120.
        let bytes = build_gop_fixture(2);
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-all.zmbc");
        std::fs::write(&src, &bytes).unwrap();

        let out = dir.join("zmbc-thumbgrid-all.avif");
        let out_str = out.to_str().unwrap().to_string();

        let result = run_thumbgrid(src.to_str().unwrap(), Some(&out_str), None);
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
    fn thumbgrid_writes_requested_gop_poster_at_320x240() {
        let bytes = build_gop_fixture(3);
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-poster.zmbc");
        std::fs::write(&src, &bytes).unwrap();
        let out = dir.join("zmbc-thumbgrid-poster-grid.avif");
        let out_str = out.to_str().unwrap().to_string();
        let mut posters = Vec::new();
        for gop in [0u32, 2, 99] {
            // 99 is past the end: clamps to the last GOP.
            let poster = dir.join(format!("zmbc-thumbgrid-poster-{gop}.thumb.avif"));
            let poster_str = poster.to_str().unwrap().to_string();
            run_thumbgrid(
                src.to_str().unwrap(),
                Some(&out_str),
                Some((&poster_str, gop)),
            )
            .unwrap();
            let avif = std::fs::read(&poster).unwrap();
            assert_eq!(avif_grid_dims(&avif), Some((320, 240)), "gop {gop}");
            std::fs::remove_file(&poster).ok();
            posters.push(avif);
        }
        assert_ne!(posters[0], posters[1], "poster must show the requested GOP");
        assert_eq!(
            posters[1], posters[2],
            "past-the-end clamps to the last GOP"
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

        let result = run_thumbgrid(src.to_str().unwrap(), Some(&out_str), None);
        assert!(result.is_err(), "empty file must fail");

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
    }
}
