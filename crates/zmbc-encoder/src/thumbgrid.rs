//! Thumbnail generation for `zmbc-encoder encode --thumbgrid`.
//!
//! Generates the complete thumbnail artifact set from a freshly-written
//! `.zmbc` so the encode step alone produces all mandatory data:
//!
//! 1. **Per-GOP AVIF contact sheet** (`<stem>-thumbgrid.avif`) — one cell
//!    per sampled GOP keyframe (the /format, matching
//!    `zmbc-inspect thumbgrid`): only the keyframe is decoded per GOP via
//!    the keyframe early-stop (`decompress_prefix` of
//!    `[0..keyframe_decompressed]` — no delta decoding), stretched to the
//!    fixed 4:3 cell (160×120) so every cell fills the browse-card box
//!    regardless of the source's aspect ratio, and composed into a grid
//!    encoded as one AVIF. The grid is always **8 columns × N rows** of
//!    160×120 cells with **at most 64 cells** — every GOP up to 64, else
//!    every Nth keyframe (stride = ceil(gop_count/64), so 65–128 GOPs
//!    keep exactly "one of every two pictures"), always ending on the
//!    final GOP's keyframe. No sidecar descriptor: consumers derive the
//!    cell count from the manifest `gopCount` with the same stride
//!    formula.
//! 2. **Card thumbnail** (`<stem>.thumb.avif`) — the first keyframe
//!    stretched to the fixed 4:3 poster (320×240, ), for browse-card
//!    display (the farm's `{stem}.thumb.avif` convention).
//!
//! The encoder already depends on `ravif`/`rgb` and re-reads the output
//! via [`SeekableZmbcReader`] for the HTML report, so this module mirrors
//! `zmbc-inspect`'s `thumbgrid.rs` / `render.rs` without new toolchain
//! surface.

use std::fs::File;

use zmbc_core::{
    decompress_prefix, ContainerBlock, DecodedFrame, GopStreamDecoder, PixelFormat,
    SeekableZmbcReader, ZmbzDecoder,
};

use crate::report::png::encode_avif_bytes;

/// Grid columns — fixed at 8 (matches `zmbc-inspect thumbgrid`) so
/// consumers can rely on the geometry without a sidecar descriptor.
const GRID_COLS: u32 = 8;
/// Cell width in pixels (matches `zmbc-inspect thumbgrid`).
const CELL_W: u32 = 160;
/// Cell height in pixels (matches `zmbc-inspect thumbgrid`).
const CELL_H: u32 = 120;
/// Maximum cells in the grid contact sheet (matches `zmbc-inspect
/// thumbgrid`). Beyond this many GOPs the grid keeps every Nth keyframe
/// (see [`grid_stride`]) so the sheet never exceeds 64 cells.
const MAX_CELLS: u32 = 64;
/// Card poster size — fixed 4:3 (320×240), matching the browse-card box
///. The poster is the first keyframe stretched to fill it.
pub(crate) const CARD_POSTER_W: u32 = 320;
pub(crate) const CARD_POSTER_H: u32 = 240;

/// Sampling stride over the source's GOPs: 1 (every GOP) up to 64 GOPs,
/// then ceil(gop_count / 64) — for 65–128 GOPs that is exactly “one of
/// every two pictures”.
///
/// MUST match `zmbc-inspect thumbgrid` and the web player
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
/// always ≤ MAX_CELLS, 0 only when the source has no GOPs. The final cell
/// shows the LAST GOP's keyframe (mirrors the in-browser generator's
/// last-frame guarantee).
fn grid_cell_count(gop_count: u32) -> u32 {
    gop_count.div_ceil(grid_stride(gop_count))
}

/// Generate the full thumbnail artifact set for a just-written `.zmbc`:
/// the per-GOP AVIF grid at `grid_path`, and the card thumbnail at
/// `card_path`. No-op when `grid_path` is `None` (thumbnails not
/// requested). At most 64 cells — see [`grid_stride`].
pub(crate) fn emit_thumbnails(
    zmbc_path: &str,
    grid_path: Option<&str>,
    card_path: &str,
) -> Result<(), String> {
    let Some(grid_path) = grid_path else {
        return Ok(());
    };
    run_thumbgrid(zmbc_path, grid_path)?;
    write_card_thumbnail(zmbc_path, card_path)?;
    let card_bytes = std::fs::metadata(card_path).map(|m| m.len()).unwrap_or(0);
    eprintln!(
        "Wrote {card_path} (card thumbnail, {:.1} KiB)",
        card_bytes as f64 / 1024.0
    );
    Ok(())
}

/// Render `<input>.zmbc` → `<output>.avif`: one 160×120 cell per sampled
/// GOP keyframe, 8 columns, **at most 64 cells** (every GOP up to 64,
/// every Nth beyond — see [`grid_stride`]).
///
/// Mirrors `zmbc-inspect thumbgrid` so both tools emit the same
/// artifact format.
pub(crate) fn run_thumbgrid(input: &str, output: &str) -> Result<(), String> {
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
        let df = decode_keyframe(&header, &g, gop_index)?;

        // stretch every keyframe to the fixed cell (160×120 = 4:3)
        // so cells always fill the browse-card box — non-4:3 content is
        // slightly stretched (matching the 4:3 display convention), never
        // letterboxed. Mirrors `zmbc-inspect`'s `stretch_to_cell`.
        let cell = stretch_to_cell(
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

    // ── Cap: keep at most 64 cells ───────────────────────────────────
    // Beyond 64 GOPs the grid keeps every Nth keyframe (stride =
    // ceil(gop_count/64)) — for 65–128 GOPs that's "one of every two
    // pictures". The stride comes from the ACTUAL walked GOP count, and
    // the final cell always shows the LAST GOP's keyframe so the sheet
    // ends on the final moment of the video. The web player derives the
    // same stride from the manifest `gopCount`, so the mapping stays
    // implicit. Note: every keyframe is still decoded first — the cap
    // only limits the OUTPUT size, not the decode work. Mirrors
    // `zmbc-inspect thumbgrid`.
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

    let avif =
        encode_avif_bytes(&grid, grid_w, grid_h).map_err(|e| format!("AVIF grid encode: {e}"))?;

    std::fs::write(output, &avif).map_err(|e| format!("write {output}: {e}"))?;

    eprintln!(
        "Wrote {output} (thumbnail grid: {} GOP keyframes, stride {}, {}x{}, {} cols, {} rows, {}x{} cells)",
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

/// Write a card thumbnail for `<input>.zmbc` at `<output>`: the first
/// keyframe (frame 0) downscaled aspect-preserving so the long edge is
/// ≤ `max_edge` px, encoded as AVIF.
///
/// Uses `SeekableZmbcReader::seek_to_frame(0)` (which honors per-GOP
/// pixel formats) so the poster frame is byte-exact regardless of
/// per-GOP PAL8 auto-detection. When the file has no footer index
/// (`--no-footer-index`), falls back to walking to the first GOP and
/// decoding its keyframe — so `--no-footer-index --thumbgrid` still
/// produces the full artifact set.
pub(crate) fn write_card_thumbnail(input: &str, output: &str) -> Result<(), String> {
    let file = File::open(input).map_err(|e| format!("cannot open '{input}': {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();

    let frame = match reader.seek_to_frame(0) {
        Ok(f) => f,
        Err(zmbc_core::ZmbzError::NoFooterIndex) => {
            // Footer-less file: walk to the first GOP and decode its
            // keyframe (same early-stop as the grid cells). The walk
            // skips non-GOP chunks, so the first block is the first GOP.
            match reader
                .next_frame()
                .map_err(|e| format!("read GOP for card thumbnail: {e}"))?
            {
                Some(ContainerBlock::Gop(g)) => decode_keyframe(&header, &g, 0)?,
                _ => return Err("no GOPs found — nothing to thumbnail".to_string()),
            }
        }
        Err(e) => return Err(format!("seek_to_frame(0) for card thumbnail: {e}")),
    };
    let (buf, out_w, out_h) = stretch_to_poster(&frame);
    let avif =
        encode_avif_bytes(&buf, out_w, out_h).map_err(|e| format!("card AVIF encode: {e}"))?;
    std::fs::write(output, &avif).map_err(|e| format!("write {output}: {e}"))?;
    Ok(())
}

/// Decode exactly a GOP's keyframe — the early-stop over
/// `[0..keyframe_decompressed]` (no delta decoding) honoring the GOP's
/// own pixel format / dims. Shared by the grid cells and
/// the footer-less card fallback.
fn decode_keyframe(
    header: &zmbc_core::ZmbcHeader,
    g: &zmbc_core::GopBlock,
    gop_index: usize,
) -> Result<DecodedFrame, String> {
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
    stream
        .try_next()
        .map_err(|e| format!("decode keyframe GOP #{gop_index}: {e}"))?
        .ok_or_else(|| format!("GOP #{gop_index}: empty keyframe"))
}

/// Stretch a GOP keyframe into a grid cell.
///
/// (4:3 card matching): every cell is the keyframe stretched to the
/// fixed cell size (160×120 = 4:3), so cells always fill the browse-card
/// box regardless of the source's aspect ratio. Non-4:3 content appears
/// slightly stretched (the 4:3 display convention) and is never
/// letterboxed. Mirrors `zmbc-inspect`'s `stretch_to_cell`. The shared
/// bilinear resampler replaces the old
/// nearest-neighbour downscale: it blends instead of dropping source
/// rows, so fine detail no longer aliases.
fn stretch_to_cell(rgba: &[u8], width: u32, height: u32, cell_w: u32, cell_h: u32) -> Vec<u8> {
    zmbc_core::resample_bilinear(rgba, width, height, cell_w, cell_h)
}

/// Stretch a decoded frame into the fixed 4:3 card poster (320×240).
///
/// (4:3 card matching): the poster is the first keyframe stretched
/// to the fixed 4:3 size so it fills the browse-card box like a grid cell,
/// regardless of the source's aspect ratio. Non-4:3 content appears
/// slightly stretched (the 4:3 display convention), never letterboxed.
fn stretch_to_poster(frame: &DecodedFrame) -> (Vec<u8>, u32, u32) {
    let w = frame.width as u32;
    let h = frame.height as u32;
    (
        stretch_to_cell(&frame.pixels, w, h, CARD_POSTER_W, CARD_POSTER_H),
        CARD_POSTER_W,
        CARD_POSTER_H,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use zmbc_core::{
        chunk::write_chunk, CompressionType, Framerate, GopAudioStream, GopBlock, HeaderFlags,
        PixelFormat, ZmbzEncoder, INDEX_ENTRY_SIZE_AT_START, ZIDX_AT_START_COUNT_SIZE,
    };

    /// Build an N-GOP chunked fixture where each GOP's frames have a
    /// deterministic vertical colour gradient (so keyframe pixels are
    /// meaningful and downscale is exercised). `with_footer` writes the
    /// §E.7 at-start ZIDX chunk; `false` produces an index-less file
    /// (the `--no-footer-index` layout) for the card fallback test.
    fn build_gop_fixture(gop_count: u8, with_footer: bool) -> Vec<u8> {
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
            gop_count: if with_footer { gop_count as u32 } else { 0 },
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

        if with_footer {
            // §E.7 at-start ZIDX: u32 count + 5-byte entries.
            let mut zidx_content = Vec::with_capacity(
                ZIDX_AT_START_COUNT_SIZE + gop_count as usize * INDEX_ENTRY_SIZE_AT_START,
            );
            zidx_content.extend_from_slice(&(gop_count as u32).to_le_bytes());
            for &size in &gop_sizes {
                zidx_content.extend_from_slice(&size.to_le_bytes());
                zidx_content.push(frames_per_gop.min(u8::MAX as u16) as u8);
            }
            write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();
        }

        for block_bytes in &gop_chunks {
            write_chunk(&mut buf, b"GOP\0", block_bytes).unwrap();
        }
        buf
    }

    fn temp_path(name: &str) -> String {
        std::env::temp_dir()
            .join(format!("zmbc_enc_thumb_{}_{}", name, std::process::id()))
            .to_string_lossy()
            .into_owned()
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
        assert_eq!(grid_stride(64), 1);
        assert_eq!(grid_cell_count(64), 64);
        assert_eq!(grid_stride(65), 2);
        assert_eq!(grid_cell_count(65), 33);
        assert_eq!(grid_stride(100), 2);
        assert_eq!(grid_cell_count(100), 50);
        assert_eq!(grid_stride(128), 2);
        assert_eq!(grid_cell_count(128), 64);
        assert_eq!(grid_stride(129), 3);
        assert_eq!(grid_cell_count(129), 43);
        assert_eq!(grid_stride(1000), 16);
        assert_eq!(grid_cell_count(1000), 63);
        assert!(grid_cell_count(10_000) <= 64);
        assert_eq!(grid_stride(0), 1);
        assert_eq!(grid_cell_count(0), 0);
    }

    #[test]
    fn thumbgrid_caps_grid_at_64_cells_sampling_every_second() {
        // 66 GOPs → stride 2 → 33 cells → 8 cols × 5 rows = 1280×600.
        let src = temp_path("cap.zmbc");
        std::fs::write(&src, build_gop_fixture(66, true)).unwrap();

        let out = temp_path("cap.avif");
        let result = run_thumbgrid(&src, &out);
        assert!(result.is_ok(), "thumbgrid should succeed: {result:?}");

        let avif = std::fs::read(&out).unwrap();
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
        let src = temp_path("src.zmbc");
        std::fs::write(&src, build_gop_fixture(2, true)).unwrap();

        let out = temp_path("out.avif");
        let result = run_thumbgrid(&src, &out);
        assert!(result.is_ok(), "thumbgrid should succeed: {result:?}");

        let avif = std::fs::read(&out).unwrap();
        assert!(
            avif.windows(4).any(|w| w == b"avif"),
            "output should be an AVIF file"
        );
        assert!(
            !Path::new(&format!("{out}.layout.json")).exists(),
            "layout.json must not be written"
        );

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
    }

    #[test]
    fn card_thumbnail_writes_4x3_avif() {
        let src = temp_path("card.zmbc");
        std::fs::write(&src, build_gop_fixture(2, true)).unwrap();

        let out = temp_path("card.avif");
        let result = write_card_thumbnail(&src, &out);
        assert!(result.is_ok(), "card thumbnail should succeed: {result:?}");

        let avif = std::fs::read(&out).unwrap();
        assert!(
            avif.windows(4).any(|w| w == b"avif"),
            "card output should be an AVIF file"
        );

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
    }

    #[test]
    fn emit_thumbnails_writes_grid_and_card() {
        let src = temp_path("emit.zmbc");
        std::fs::write(&src, build_gop_fixture(2, true)).unwrap();

        let grid = temp_path("emit-thumbgrid.avif");
        let card = temp_path("emit.thumb.avif");
        let result = emit_thumbnails(&src, Some(&grid), &card);
        assert!(result.is_ok(), "emit_thumbnails should succeed: {result:?}");

        assert!(std::fs::metadata(&grid).is_ok(), "grid AVIF written");
        assert!(
            std::fs::metadata(format!("{grid}.layout.json")).is_err(),
            "no layout.json sidecar"
        );
        assert!(std::fs::metadata(&card).is_ok(), "card AVIF written");

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&grid).ok();
        std::fs::remove_file(&card).ok();
    }

    #[test]
    fn card_thumbnail_falls_back_to_keyframe_walk_without_footer() {
        // `--no-footer-index --thumbgrid`: the grid walks chunks fine, but
        // the card's `seek_to_frame(0)` needs the footer index — it must
        // fall back to decoding the first GOP's keyframe instead of erroring.
        let src = temp_path("nofooter.zmbc");
        std::fs::write(&src, build_gop_fixture(2, false)).unwrap();

        let out = temp_path("nofooter.avif");
        let result = write_card_thumbnail(&src, &out);
        assert!(
            result.is_ok(),
            "footer-less card thumbnail should fall back to the keyframe walk: {result:?}"
        );

        let avif = std::fs::read(&out).unwrap();
        assert!(
            avif.windows(4).any(|w| w == b"avif"),
            "footer-less card output should be an AVIF file"
        );

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
    }

    #[test]
    fn emit_thumbnails_is_noop_without_grid_path() {
        let src = temp_path("noop.zmbc");
        std::fs::write(&src, build_gop_fixture(2, true)).unwrap();
        let card = temp_path("noop.thumb.avif");
        let result = emit_thumbnails(&src, None, &card);
        assert!(result.is_ok(), "None grid path is a no-op");
        assert!(
            std::fs::metadata(&card).is_err(),
            "no card should be written when thumbnails are not requested"
        );
        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&card).ok();
    }

    #[test]
    fn card_poster_is_always_4x3_full_bleed() {
        // 4:3 source (320×240) → poster 320×240: uniform stretch, no bars.
        let frame = DecodedFrame {
            pixels: (0..320 * 240).flat_map(|_| [10u8, 20, 30, 255]).collect(),
            width: 320,
            height: 240,
        };
        let (buf, w, h) = stretch_to_poster(&frame);
        assert_eq!((w, h), (320, 240));
        assert_eq!(buf.len(), 320 * 240 * 4);
        // Every pixel is the frame colour — full-bleed, no bars anywhere.
        assert!(buf
            .chunks(4)
            .all(|p| p[0] == 10 && p[1] == 20 && p[2] == 30));
    }

    #[test]
    fn card_poster_stretches_wider_source_to_4x3() {
        // 320×200 (16:10) → poster 320×240: stretched to fill the 4:3
        // poster — no letterbox bars (the 4:3 display convention).
        let frame = DecodedFrame {
            pixels: (0..320 * 200).flat_map(|_| [10u8, 20, 30, 255]).collect(),
            width: 320,
            height: 200,
        };
        let (buf, w, h) = stretch_to_poster(&frame);
        assert_eq!((w, h), (320, 240));
        assert_eq!(buf.len(), 320 * 240 * 4);
        // Content reaches every row — no black bars top/bottom.
        assert!(buf
            .chunks(4)
            .all(|p| p[0] == 10 && p[1] == 20 && p[2] == 30));
    }

    // ── `stretch_to_cell` (4:3 cell composition) ─────────────────────────

    /// A 4:3 frame stretched into a 4:3 cell fills it exactly — no
    /// distortion, no bars (the common 4:3 DOS case).
    #[test]
    fn cell_stretch_fills_when_aspect_already_4_3() {
        // 640×480 (4:3) → 160×120 (4:3): uniform 4× downscale.
        let frame = (0..640 * 480)
            .flat_map(|_| [10u8, 20, 30, 255])
            .collect::<Vec<_>>();
        let cell = stretch_to_cell(&frame, 640, 480, 160, 120);
        assert_eq!(cell.len(), 160 * 120 * 4);
        // Every pixel is the frame colour — no letterbox bars anywhere.
        assert!(cell
            .chunks(4)
            .all(|p| p[0] == 10 && p[1] == 20 && p[2] == 30));
    }

    /// A frame wider than 4:3 is stretched to fill the whole cell — no
    /// black bars top/bottom, content reaches every row. The red/blue
    /// boundary (src row 100) lands around dst row 60; bilinear
    /// blends only the two nearest rows, so the step stays sharp (the
    /// blend zone is at most one output row wide) and rows far from the
    /// boundary stay pure.
    #[test]
    fn cell_stretch_fills_wider_than_4_3_frame() {
        // 320×200 (8:5): stretched 1.2× vertically into the 160×120 cell.
        // Top half (y<100) red, bottom half blue → the boundary lands at
        // row 60 (src_y ≈ y·200/120 → 100 at y ≈ 60).
        let mut frame = vec![0u8; 320 * 200 * 4];
        for y in 0..200 {
            let c: [u8; 4] = if y < 100 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            for x in 0..320 {
                frame[(y * 320 + x) * 4..(y * 320 + x) * 4 + 4].copy_from_slice(&c);
            }
        }
        let cell = stretch_to_cell(&frame, 320, 200, 160, 120);
        assert_eq!(cell.len(), 160 * 120 * 4);
        let px = |x: usize, y: usize| cell[(y * 160 + x) * 4..(y * 160 + x) * 4 + 3].to_vec();
        let red = |p: &[u8]| p[0] > 200 && p[2] < 100;
        let blue = |p: &[u8]| p[2] > 200 && p[0] < 100;
        // No bars: the top row is content (red), the bottom row content (blue).
        assert!(red(&px(80, 0)), "top row must be red, got {:?}", px(80, 0));
        assert!(
            blue(&px(80, 119)),
            "bottom row must be blue, got {:?}",
            px(80, 119)
        );
        // The stretch mapping: pure halves either side of the boundary.
        assert!(
            red(&px(80, 40)),
            "row 40 must still be red, got {:?}",
            px(80, 40)
        );
        assert!(
            blue(&px(80, 80)),
            "row 80 must already be blue, got {:?}",
            px(80, 80)
        );
        // Bilinear keeps the step edge at the same row NN put it (geometry
        // preservation, ) — the anti-aliasing win shows on periodic
        // content instead (covered in `zmbc-core` resample tests).
        let first_blue = (0..120)
            .find(|&y| blue(&px(80, y)))
            .expect("bottom half must be blue");
        assert!(
            (56..=63).contains(&first_blue),
            "boundary must land near row 60, got {first_blue}"
        );
    }

    /// A frame taller than 4:3 is stretched to fill the whole cell — no
    /// black bars left/right, content reaches every column. The red/blue
    /// boundary (src col 100) lands around dst col 80; bilinear
    /// keeps the step edge sharp (blend zone at most one output column
    /// wide).
    #[test]
    fn cell_stretch_fills_taller_than_4_3_frame() {
        // 200×400 (1:2): stretched 0.8× horizontally into the 160×120 cell.
        // Left half (x<100) red, right half blue → the boundary lands at
        // col 80 (src_x ≈ x·200/160 → 100 at x = 80).
        let mut frame = vec![0u8; 200 * 400 * 4];
        for y in 0..400 {
            for x in 0..200 {
                let c: [u8; 4] = if x < 100 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                };
                frame[(y * 200 + x) * 4..(y * 200 + x) * 4 + 4].copy_from_slice(&c);
            }
        }
        let cell = stretch_to_cell(&frame, 200, 400, 160, 120);
        assert_eq!(cell.len(), 160 * 120 * 4);
        let px = |x: usize, y: usize| cell[(y * 160 + x) * 4..(y * 160 + x) * 4 + 3].to_vec();
        let red = |p: &[u8]| p[0] > 200 && p[2] < 100;
        let blue = |p: &[u8]| p[2] > 200 && p[0] < 100;
        // No bars: the left column is content (red), the right column content (blue).
        assert!(
            red(&px(0, 60)),
            "left column must be red, got {:?}",
            px(0, 60)
        );
        assert!(
            blue(&px(159, 60)),
            "right column must be blue, got {:?}",
            px(159, 60)
        );
        // The stretch mapping: pure halves either side of the boundary.
        assert!(
            red(&px(40, 60)),
            "col 40 must still be red, got {:?}",
            px(40, 60)
        );
        assert!(
            blue(&px(120, 60)),
            "col 120 must already be blue, got {:?}",
            px(120, 60)
        );
        // Bilinear keeps the step edge at the same column NN put it
        // (geometry preservation, ).
        let first_blue = (0..160)
            .find(|&x| blue(&px(x, 60)))
            .expect("right half must be blue");
        assert!(
            (76..=83).contains(&first_blue),
            "boundary must land near col 80, got {first_blue}"
        );
    }
}
