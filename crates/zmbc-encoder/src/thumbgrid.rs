//! Thumbnail generation for `zmbc-encoder encode --thumbgrid`.
//!
//! Generates the complete thumbnail artifact set from a freshly-written
//! `.zmbc` so the encode step alone produces all mandatory data:
//!
//! 1. **Per-GOP AVIF contact sheet** (`<stem>-thumbgrid.avif`) — one cell
//!    per GOP keyframe (the /format, matching
//!    `zmbc-inspect thumbgrid`): only the keyframe is decoded per GOP via
//!    the keyframe early-stop (`decompress_prefix` of
//!    `[0..keyframe_decompressed]` — no delta decoding), stretched to the
//!    fixed 4:3 cell (160×120) so every cell fills the browse-card box
//!    regardless of the source's aspect ratio, and composed into a grid
//!    encoded as one AVIF.
//! 2. **Layout descriptor** (`<stem>-thumbgrid.avif.layout.json`) — grid
//!    shape + per-cell GOP index / frame count / dims **plus the source
//!    framerate** (`framerate_num`/`framerate_den`), so the studio
//!    slider can map a grid cell → GOP → absolute frame without parsing
//!    the `.zmbc` footer.
//! 3. **Card thumbnail** (`<stem>.thumb.avif`) — the first keyframe
//!    stretched to the fixed 4:3 poster (320×240, ), for browse-card
//!    display (the farm's `{stem}.thumb.avif` convention).
//!
//! The encoder already depends on `ravif`/`rgb` and re-reads the output
//! via [`SeekableZmbcReader`] for the HTML report, so this module mirrors
//! `zmbc-inspect`'s `thumbgrid.rs` / `render.rs` without new toolchain
//! surface.

use std::fs::File;
use std::path::Path;

use serde::Serialize;
use zmbc_core::{
    decompress_prefix, ContainerBlock, DecodedFrame, GopStreamDecoder, PixelFormat,
    SeekableZmbcReader, ZmbzDecoder,
};

use crate::report::png::encode_avif_bytes;

/// Default grid columns (matches `zmbc-inspect thumbgrid`).
pub(crate) const DEFAULT_COLS: u32 = 8;
/// Default cell width in pixels (matches `zmbc-inspect thumbgrid`).
pub(crate) const DEFAULT_CELL_W: u32 = 160;
/// Default cell height in pixels (matches `zmbc-inspect thumbgrid`).
pub(crate) const DEFAULT_CELL_H: u32 = 120;
/// Card poster size — fixed 4:3 (320×240), matching the browse-card box
///. The poster is the first keyframe stretched to fill it.
pub(crate) const CARD_POSTER_W: u32 = 320;
pub(crate) const CARD_POSTER_H: u32 = 240;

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

/// Generate the full thumbnail artifact set for a just-written `.zmbc`:
/// the per-GOP AVIF grid + `layout.json` at `grid_path`, and the card
/// thumbnail at `card_path`. No-op when `grid_path` is `None` (thumbnails
/// not requested).
///
/// `max_gops` caps the number of GOP keyframes rendered (0 = all). This
/// bounds grid size + AVIF encode cost on long captures; the layout
/// descriptor records `total_gops` so consumers can tell a capped preview
/// from the full set.
pub(crate) fn emit_thumbnails(
    zmbc_path: &str,
    grid_path: Option<&str>,
    card_path: &str,
    max_gops: u32,
) -> Result<(), String> {
    let Some(grid_path) = grid_path else {
        return Ok(());
    };
    run_thumbgrid(
        zmbc_path,
        grid_path,
        DEFAULT_COLS,
        DEFAULT_CELL_W,
        DEFAULT_CELL_H,
        max_gops,
    )?;
    write_card_thumbnail(zmbc_path, card_path)?;
    let card_bytes = std::fs::metadata(card_path).map(|m| m.len()).unwrap_or(0);
    eprintln!(
        "Wrote {card_path} (card thumbnail, {:.1} KiB)",
        card_bytes as f64 / 1024.0
    );
    Ok(())
}

/// Render `<input>.zmbc` → `<output>.avif` + `<output>.layout.json`.
///
/// Mirrors `zmbc-inspect thumbgrid` so both tools emit the same
/// artifact format, plus the framerate fields at the layout top
/// level.
pub(crate) fn run_thumbgrid(
    input: &str,
    output: &str,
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
    // parsed by SeekableZmbcReader::new). 0 when the footer is absent
    // (--no-footer-index), in which case consumers know the grid was not
    // capped (gop_count == total_gops == 0 → treat as full set).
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
        let df = decode_keyframe(&header, &g, gop_index)?;

        // stretch every keyframe to the fixed cell (default 160×120
        // = 4:3) so cells always fill the browse-card box — non-4:3 content
        // is slightly stretched (matching the 4:3 display convention),
        // never letterboxed. Mirrors `zmbc-inspect`'s `stretch_to_cell`.
        let cell = stretch_to_cell(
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

    let avif =
        encode_avif_bytes(&grid, grid_w, grid_h).map_err(|e| format!("AVIF grid encode: {e}"))?;

    let out_layout = format!("{output}.layout.json");
    std::fs::write(output, &avif).map_err(|e| format!("write {output}: {e}"))?;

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
    eprintln!(
        "Wrote {output} (thumbnail grid: {} GOP keyframes, {}x{}, {} cols, {} rows, {}x{} cells) + {}{}",
        cells.len(),
        grid_w,
        grid_h,
        cols,
        rows,
        cell_w,
        cell_h,
        out_layout,
        capped_note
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

/// Nearest-neighbour **downscale** an RGBA buffer to `out_w` × `out_h`.
///
/// Nearest-neighbour keeps palette / flat-colour demoscene content crisp
/// (matches the codebase's upscale choice) and is trivially fast.
fn downscale_nn(rgba: &[u8], width: u32, height: u32, out_w: u32, out_h: u32) -> Vec<u8> {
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

/// Stretch a GOP keyframe into a grid cell.
///
/// (4:3 card matching): every cell is the keyframe stretched to the
/// fixed cell size (default 160×120 = 4:3), so cells always fill the
/// browse-card box regardless of the source's aspect ratio. Non-4:3
/// content appears slightly stretched (the 4:3 display convention) and is
/// never letterboxed. Mirrors `zmbc-inspect`'s `stretch_to_cell`.
fn stretch_to_cell(rgba: &[u8], width: u32, height: u32, cell_w: u32, cell_h: u32) -> Vec<u8> {
    downscale_nn(rgba, width, height, cell_w, cell_h)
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

#[cfg(test)]
mod tests {
    use super::*;
    use zmbc_core::{
        chunk::write_chunk, CompressionType, Framerate, GopAudioStream, GopBlock, HeaderFlags,
        PixelFormat, ZmbzEncoder, INDEX_ENTRY_SIZE_AT_START, ZIDX_AT_START_COUNT_SIZE,
    };

    /// Build a 2-GOP chunked fixture where each GOP's frames have a
    /// deterministic vertical colour gradient (so keyframe pixels are
    /// meaningful and downscale is exercised). `with_footer` writes the
    /// §E.7 at-start ZIDX chunk; `false` produces a footer-less file
    /// (the `--no-footer-index` layout) for the card fallback test.
    fn build_two_gop_fixture(with_footer: bool) -> Vec<u8> {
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
            gop_count: if with_footer { 2 } else { 0 },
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

        if with_footer {
            // §E.7 at-start ZIDX: u32 count + 5-byte entries.
            let mut zidx_content =
                Vec::with_capacity(ZIDX_AT_START_COUNT_SIZE + 2 * INDEX_ENTRY_SIZE_AT_START);
            zidx_content.extend_from_slice(&2u32.to_le_bytes());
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

    #[test]
    fn thumbgrid_writes_avif_and_layout_for_two_gops() {
        let src = temp_path("src.zmbc");
        std::fs::write(&src, build_two_gop_fixture(true)).unwrap();

        let out = temp_path("out.avif");
        let result = run_thumbgrid(&src, &out, 2, 32, 32, 0);
        assert!(result.is_ok(), "thumbgrid should succeed: {result:?}");

        let avif = std::fs::read(&out).unwrap();
        assert!(
            avif.windows(4).any(|w| w == b"avif"),
            "output should be an AVIF file"
        );

        let layout_path = format!("{out}.layout.json");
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
        let src = temp_path("cap.zmbc");
        std::fs::write(&src, build_two_gop_fixture(true)).unwrap();

        let out = temp_path("cap.avif");
        let result = run_thumbgrid(&src, &out, 2, 32, 32, 1);
        assert!(
            result.is_ok(),
            "capped thumbgrid should succeed: {result:?}"
        );

        let layout_path = format!("{out}.layout.json");
        let layout_json = std::fs::read_to_string(&layout_path).unwrap();
        let layout: GridLayout = serde_json::from_str(&layout_json).unwrap();
        assert_eq!(layout.gop_count, 1, "grid should hold 1 cell");
        assert_eq!(
            layout.total_gops, 2,
            "total_gops still reports the full file"
        );
        assert_eq!(layout.cells.len(), 1);
        assert_eq!(layout.cells[0].gop_index, 0);
        assert_eq!(layout.rows, 1);

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&out).ok();
        std::fs::remove_file(&layout_path).ok();
    }

    #[test]
    fn card_thumbnail_writes_4x3_avif() {
        let src = temp_path("card.zmbc");
        std::fs::write(&src, build_two_gop_fixture(true)).unwrap();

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
    fn emit_thumbnails_writes_grid_layout_and_card() {
        let src = temp_path("emit.zmbc");
        std::fs::write(&src, build_two_gop_fixture(true)).unwrap();

        let grid = temp_path("emit-thumbgrid.avif");
        let card = temp_path("emit.thumb.avif");
        let result = emit_thumbnails(&src, Some(&grid), &card, 0);
        assert!(result.is_ok(), "emit_thumbnails should succeed: {result:?}");

        assert!(std::fs::metadata(&grid).is_ok(), "grid AVIF written");
        assert!(
            std::fs::metadata(format!("{grid}.layout.json")).is_ok(),
            "layout.json written"
        );
        assert!(std::fs::metadata(&card).is_ok(), "card AVIF written");

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&grid).ok();
        std::fs::remove_file(format!("{grid}.layout.json")).ok();
        std::fs::remove_file(&card).ok();
    }

    #[test]
    fn card_thumbnail_falls_back_to_keyframe_walk_without_footer() {
        // `--no-footer-index --thumbgrid`: the grid walks chunks fine, but
        // the card's `seek_to_frame(0)` needs the footer index — it must
        // fall back to decoding the first GOP's keyframe instead of erroring.
        let src = temp_path("nofooter.zmbc");
        std::fs::write(&src, build_two_gop_fixture(false)).unwrap();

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
        std::fs::write(&src, build_two_gop_fixture(true)).unwrap();
        let card = temp_path("noop.thumb.avif");
        let result = emit_thumbnails(&src, None, &card, 0);
        assert!(result.is_ok(), "None grid path is a no-op");
        assert!(
            std::fs::metadata(&card).is_err(),
            "no card should be written when thumbnails are not requested"
        );
        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&card).ok();
    }

    #[test]
    fn layout_deserializes_legacy_json_without_new_fields() {
        // layout.json files generated before the source-dims/aspect-ratio/
        // framerate fields existed must still deserialize (serde(default)).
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
        assert_eq!(layout.cells[0].gop_index, 0);
    }

    #[test]
    fn aspect_ratio_helper_rounds_to_4_decimals() {
        assert_eq!(aspect_ratio(16, 9), 1.7778);
        assert_eq!(aspect_ratio(320, 240), 1.3333);
        assert_eq!(aspect_ratio(0, 16), 0.0);
        assert_eq!(aspect_ratio(16, 0), 0.0);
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
    /// black bars top/bottom, content reaches every row.
    #[test]
    fn cell_stretch_fills_wider_than_4_3_frame() {
        // 320×200 (8:5): stretched 1.2× vertically into the 160×120 cell.
        // Top half (y<100) red, bottom half blue → the boundary lands at
        // row 60 (src_y = y·200/120 → 100 at y = 60).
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
        // No bars: the top row is content (red), not black.
        assert_eq!(px(80, 0), vec![255, 0, 0]);
        assert_eq!(px(80, 59), vec![255, 0, 0]);
        // The stretch mapping: the red/blue boundary lands exactly at row 60.
        assert_eq!(px(80, 60), vec![0, 0, 255]);
        assert_eq!(px(80, 119), vec![0, 0, 255]);
    }

    /// A frame taller than 4:3 is stretched to fill the whole cell — no
    /// black bars left/right, content reaches every column.
    #[test]
    fn cell_stretch_fills_taller_than_4_3_frame() {
        // 200×400 (1:2): stretched 0.8× horizontally into the 160×120 cell.
        // Left half (x<100) red, right half blue → the boundary lands at
        // col 80 (src_x = x·200/160 → 100 at x = 80).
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
        // No bars: the left column is content (red), not black.
        assert_eq!(px(0, 60), vec![255, 0, 0]);
        assert_eq!(px(79, 60), vec![255, 0, 0]);
        // The stretch mapping: the red/blue boundary lands exactly at col 80.
        assert_eq!(px(80, 60), vec![0, 0, 255]);
        assert_eq!(px(159, 60), vec![0, 0, 255]);
    }

    #[test]
    fn thumbgrid_rejects_zero_cols() {
        let src = temp_path("zero.zmbc");
        std::fs::write(&src, build_two_gop_fixture(true)).unwrap();
        let out = temp_path("zero.avif");
        let result = run_thumbgrid(&src, &out, 0, 32, 32, 0);
        assert!(result.is_err(), "cols=0 must fail");
        std::fs::remove_file(&src).ok();
    }
}
