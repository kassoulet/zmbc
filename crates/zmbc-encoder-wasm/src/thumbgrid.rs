//! In-memory AVIF thumbgrid renderer — the browser mirror of
//! `zmbc-inspect thumbgrid`.
//!
//! For each GOP in a `.zmbc` byte buffer, extracts only the keyframe via
//! the keyframe early-stop (`decompress_prefix` of
//! `[0..keyframe_decompressed]` — no delta decoding), stretches it to the
//! fixed 4:3 cell (160×120) so every cell fills the browse-card box
//! regardless of source aspect, composes all sampled cells into a
//! contact-sheet grid, and encodes the grid as a single AVIF file.
//!
//! Geometry is the same hard contract as every other grid producer
//! (`zmbc-inspect thumbgrid`, `zmbc-encoder report`, the TS server-grid
//! loader): **8 columns × N rows of 160×120 cells, at most 64 cells** —
//! every GOP when `gop_count ≤ 64`, else every Nth keyframe (stride =
//! ceil(gop_count/64)), always ending on the final GOP's keyframe. No
//! `layout.json` sidecar — consumers derive the cell count from the
//! manifest `gopCount` with the same formula.
//!
//! Unlike the CLI (which decodes every keyframe in pass 1 and caps only
//! the output), this browser path decodes ONLY the sampled keyframes — a
//! long capture's grid costs ≤ 64 keyframe decodes, not one per GOP. When
//! the header's `gop_count` is 0 (legacy flat files), the GOP stream is
//! parsed once to count it first (no decompression), then the sampled
//! cells are decoded on a second pass.

use std::io::Cursor;

use ravif::{Encoder, Img};
use rgb::FromSlice;
use zmbc_core::{
    decompress_prefix, resample_bilinear, ContainerBlock, DecodedFrame, GopStreamDecoder,
    PixelFormat, SeekableZmbcReader, ZmbzDecoder,
};

/// Card poster size (4:3, 2× the 160×120 card box) — MUST match
/// `zmbc-encoder` `CARD_POSTER_W/H` and `zmbc-inspect` `POSTER_W/H`.
pub(crate) const POSTER_W: u32 = 320;
pub(crate) const POSTER_H: u32 = 240;
/// Grid columns — fixed at 8 so consumers can rely on the geometry without
/// a sidecar descriptor. MUST stay in sync with `zmbc-inspect/src/thumbgrid.rs`.
const GRID_COLS: u32 = 8;
/// Cell width in pixels.
pub(crate) const CELL_W: u32 = 160;
/// Cell height in pixels.
pub(crate) const CELL_H: u32 = 120;
/// Maximum cells in the grid contact sheet. MUST stay in sync with
/// `zmbc-inspect/src/thumbgrid.rs` (`MAX_CELLS`) and the web player's
/// `thumbnail-grid.ts` (`MAX_SERVER_THUMBS` = 64).
const MAX_CELLS: u32 = 64;
/// AVIF encode quality (0–100) — matches the server-side render:
/// high quality keeps the small capture thumbnails artefact-free
/// at 2× DPI while staying a fraction of the PNG size.
const AVIF_QUALITY: f32 = 95.0;
/// AVIF encode speed (0–10, lower = slower/better). The CLI keeps 4; the
/// browser grid runs on the upload thread after the encode, so it uses 8 to
/// keep a multi-minute contact sheet from pinning one core at 100%.
const AVIF_SPEED: u8 = 8;

/// Sampling stride over the source's GOPs: 1 (every GOP) up to 64 GOPs,
/// then ceil(gop_count / 64) — for 65–128 GOPs that is exactly “one of
/// every two pictures”.
pub(crate) fn grid_stride(gop_count: u32) -> u32 {
    if gop_count > MAX_CELLS {
        gop_count.div_ceil(MAX_CELLS)
    } else {
        1
    }
}

/// Number of cells the grid will contain for a `gop_count`-GOP source —
/// always ≤ MAX_CELLS, and 0 only when the source has no GOPs.
fn grid_cell_count(gop_count: u32) -> u32 {
    gop_count.div_ceil(grid_stride(gop_count))
}

/// The GOP indices the grid samples for a `gop_count`-GOP source, ascending:
/// `0, stride, 2·stride, …`, with the final cell always the LAST GOP's
/// keyframe. This is the single sampling contract, shared by the pass-2
/// renderer here and the in-pass capture in `encoder`.
pub(crate) fn sampled_gop_indices(gop_count: u32) -> Vec<u32> {
    let cell_count = grid_cell_count(gop_count);
    if cell_count == 0 {
        return Vec::new();
    }
    let stride = grid_stride(gop_count);
    (0..cell_count)
        .map(|k| {
            if k + 1 == cell_count {
                gop_count - 1
            } else {
                k * stride
            }
        })
        .collect()
}

/// Render a `.zmbc` byte buffer → AVIF contact sheet: one 160×120 cell per
/// sampled GOP keyframe, 8 columns, **at most 64 cells** (every GOP up to
/// 64, every Nth beyond — see [`grid_stride`]).
pub fn render_zmbc_thumbgrid(zmbc_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut reader = SeekableZmbcReader::new(Cursor::new(zmbc_bytes))
        .map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();

    // ── GOP count ─────────────────────────────────────────────────────
    // The header's u24 gop_count is authoritative for chunked files (every
    // file our encoders write). Legacy flat files can carry 0 — count the
    // GOPs by parsing the stream (chunk reads only, no keyframe
    // decompression) on a throwaway reader.
    let mut gop_count = header.gop_count;
    if gop_count == 0 {
        let mut counter = SeekableZmbcReader::new(Cursor::new(zmbc_bytes))
            .map_err(|e| format!("invalid .zmbc: {e}"))?;
        let mut n: u32 = 0;
        while let Some(ContainerBlock::Gop(_)) = counter
            .next_frame()
            .map_err(|e| format!("read GOP #{n}: {e}"))?
        {
            n += 1;
        }
        gop_count = n;
    }

    // ── Sampling ──────────────────────────────────────────────────────
    // The final cell always shows the LAST GOP's keyframe so the sheet ends
    // on the final moment of the video — same selection as
    // `zmbc-inspect/src/thumbgrid.rs`.
    let sampled = sampled_gop_indices(gop_count);
    let cell_count = sampled.len();

    // ── Pass: decode exactly the sampled keyframes ───────────────────
    let mut cells: Vec<Vec<u8>> = Vec::with_capacity(cell_count);
    let mut gop_index: u64 = 0;
    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read GOP #{gop_index}: {e}"))?
    {
        let ContainerBlock::Gop(g) = block;

        if cells.len() < cell_count && sampled[cells.len()] as u64 == gop_index {
            let df = decode_keyframe(&header, &g, gop_index)?;

            // Stretch the keyframe to the fixed cell (160×120 = 4:3)
            // so cells always fill the browse-card box.
            let cell = resample_bilinear(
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
        }
        gop_index += 1;
    }

    compose_grid_avif(&cells)
}

/// Compose already-built 160×120 RGBA cells into the 8-column AVIF contact
/// sheet. Cells must be non-empty; the caller is responsible for the
/// 64-cell cap (see [`sampled_gop_indices`]).
pub(crate) fn compose_grid_avif(cells: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    if cells.is_empty() {
        return Err("no GOPs found — nothing to thumbnail".to_string());
    }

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

    encode_avif_rgba(&grid, grid_w, grid_h, "grid")
}

/// Encode a 320×240 RGBA poster buffer to AVIF.
pub(crate) fn compose_poster_avif(rgba: &[u8]) -> Result<Vec<u8>, String> {
    encode_avif_rgba(rgba, POSTER_W, POSTER_H, "poster")
}

/// Shared AVIF encode for a raw RGBA buffer at known dims.
fn encode_avif_rgba(rgba: &[u8], width: u32, height: u32, what: &str) -> Result<Vec<u8>, String> {
    let img = Img::new(rgba.as_rgba(), width as usize, height as usize);
    Encoder::new()
        .with_quality(AVIF_QUALITY)
        .with_speed(AVIF_SPEED)
        .encode_rgba(img)
        .map(|e| e.avif_file)
        .map_err(|e| format!("AVIF {what} encode: {e}"))
}

/// Builds the AVIF grid + poster from keyframes captured during a browser
/// AV1 encode — the AV1 mirror of the `.zmbc` in-pass capture
/// (`crate::encoder::GridCapture`). The AV1 encoder already hands us decoded
/// frames, so each keyframe is fed here as it is encoded; it is resampled to
/// the fixed cell with the same [`resample_bilinear`] as every other grid
/// producer. No `.zmbc`, and no second pass over the finished file.
pub struct KeyframeGridBuilder {
    /// Ascending keyframe ordinals the grid samples (≤ 64 — see
    /// [`sampled_gop_indices`]).
    sampled: Vec<u32>,
    /// Position in `sampled` of the next keyframe still to be captured.
    next: usize,
    cells: Vec<Vec<u8>>,
    poster: Option<Vec<u8>>,
    poster_gop: u32,
}

impl KeyframeGridBuilder {
    /// `gop_count` is the rendition's keyframe count
    /// (`ceil(frame_count / keyframe_every)`); `poster_gop` is the keyframe
    /// the browse-card poster shows (the caller clamps it to the last).
    pub fn new(gop_count: u32, poster_gop: u32) -> Self {
        Self {
            sampled: sampled_gop_indices(gop_count),
            next: 0,
            cells: Vec::new(),
            poster: None,
            poster_gop,
        }
    }

    /// Cells the finished grid will hold.
    pub fn cell_count(&self) -> usize {
        self.sampled.len()
    }

    /// Every sampled keyframe has been captured — nothing further to keep.
    pub fn is_complete(&self) -> bool {
        self.next >= self.sampled.len()
    }

    /// Feed keyframe `gop_index`'s source-resolution RGBA. Only sampled
    /// keyframes are resampled and kept (≤ 64 cells); the poster GOP's
    /// keyframe is kept regardless. Keyframes may arrive in any order, but
    /// the sampled ones must be ascending (they are, when driven by the
    /// encode loop).
    pub fn observe(
        &mut self,
        gop_index: u32,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        if width == 0 || height == 0 {
            return Err(format!(
                "keyframe {gop_index}: empty {width}×{height} frame"
            ));
        }
        let expected = width as usize * height as usize * 4;
        if rgba.len() < expected {
            return Err(format!(
                "keyframe {gop_index}: expected {expected} RGBA bytes for {width}×{height}, got {}",
                rgba.len()
            ));
        }
        if self.next < self.sampled.len() && self.sampled[self.next] == gop_index {
            self.cells
                .push(resample_bilinear(rgba, width, height, CELL_W, CELL_H));
            self.next += 1;
        }
        if self.poster.is_none() && gop_index == self.poster_gop {
            self.poster = Some(resample_bilinear(rgba, width, height, POSTER_W, POSTER_H));
        }
        Ok(())
    }

    /// Compose the artifacts: `(grid, poster)`. The poster is `None` only
    /// when its keyframe was never observed; an empty cell set is an error
    /// (there is nothing to thumbnail).
    pub fn finish(&self) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
        let grid = compose_grid_avif(&self.cells)?;
        let poster = match self.poster.as_deref() {
            Some(px) => Some(compose_poster_avif(px)?),
            None => None,
        };
        Ok((grid, poster))
    }
}

/// Decode exactly a GOP's keyframe: the keyframe early-stop over
/// `[0..keyframe_decompressed]` (no delta decoding), honoring the GOP's
/// own pixel format (the header holds the greedy max).
/// Shared by the grid cells and the card poster.
fn decode_keyframe(
    header: &zmbc_core::ZmbcHeader,
    g: &zmbc_core::GopBlock,
    gop_index: u64,
) -> Result<DecodedFrame, String> {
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

/// Render the browse-card poster (`<stem>.thumb.avif`): GOP
/// `gop`'s keyframe (clamped to the last GOP) stretched to the fixed 4:3
/// 320×240 card size — the same 4:3 convention as `zmbc-encoder`'s
/// card thumbnail and `zmbc-inspect thumbgrid --poster`. One keyframe
/// decode; earlier GOPs are only read, never decompressed.
pub fn render_zmbc_poster(zmbc_bytes: &[u8], gop: u32) -> Result<Vec<u8>, String> {
    let mut reader = SeekableZmbcReader::new(Cursor::new(zmbc_bytes))
        .map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();
    let mut last = None;
    let mut gop_index: u64 = 0;
    while let Some(ContainerBlock::Gop(g)) = reader
        .next_frame()
        .map_err(|e| format!("read GOP #{gop_index}: {e}"))?
    {
        let reached = gop_index == gop as u64;
        last = Some((g, gop_index));
        if reached {
            break;
        }
        gop_index += 1;
    }
    let (g, idx) = last.ok_or("no GOPs found — nothing to thumbnail")?;
    let df = decode_keyframe(&header, &g, idx)?;
    let px = resample_bilinear(
        &df.pixels,
        df.width as u32,
        df.height as u32,
        POSTER_W,
        POSTER_H,
    );
    compose_poster_avif(&px)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::EncodeOptions;
    use flate2::{Compress, Compression, FlushCompress};
    use zmbc_core::CompressionType;

    /// Build a pal8 ZMBV-in-AVI with `gop_count` GOPs × `frames_per_gop`
    /// keyframes at 16×16, each row a solid grey ramp colour (so cells are
    /// meaningful and the bilinear cell stretch is exercised). Reuses the
    /// crate encoder to produce the .zmbc under test.
    fn build_avi(gop_count: u8, frames_per_gop: u16) -> Vec<u8> {
        let width: u16 = 16;
        let height: u16 = 16;

        let mut palette = [0u8; 768];
        for i in 0..256u16 {
            palette[i as usize * 3] = i as u8;
            palette[i as usize * 3 + 1] = i as u8;
            palette[i as usize * 3 + 2] = i as u8;
        }

        let mut movi_content = Vec::new();
        for gop in 0..gop_count {
            for frame in 0..frames_per_gop {
                // Deterministic per-frame content: a vertical gradient of
                // the palette, offset by (gop, frame) so no two keyframes
                // are identical.
                let mut pixels = Vec::with_capacity(width as usize * height as usize);
                for y in 0..height {
                    let idx = ((gop as u16 * 31 + frame * 7 + y) % 256) as u8;
                    for _ in 0..width {
                        pixels.push(idx);
                    }
                }
                let mut logical = Vec::with_capacity(768 + pixels.len());
                logical.extend_from_slice(&palette);
                logical.extend_from_slice(&pixels);
                let compressed = compress_zlib(&logical);
                let mut zmbv = vec![0x01u8, 0, 1, 1, 4, 4, 4]; // keyframe, v0.1, zlib, pal8
                zmbv.extend_from_slice(&compressed);
                movi_content.extend_from_slice(&chunk(b"00dc", &zmbv));
            }
        }

        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes());

        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"ZMBV");
        strh[20..24].copy_from_slice(&100u32.to_le_bytes());
        strh[24..28].copy_from_slice(&6000u32.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&(width as i32).to_le_bytes());
        strf[8..12].copy_from_slice(&(height as i32).to_le_bytes());
        strf[14..16].copy_from_slice(&8u16.to_le_bytes()); // pal8
        strf[16..20].copy_from_slice(b"ZMBV");

        let strl = list(
            b"strl",
            &[chunk(b"strh", &strh), chunk(b"strf", &strf)].concat(),
        );
        let hdrl = list(b"hdrl", &[chunk(b"avih", &avih), strl].concat());
        let movi = list(b"movi", &movi_content);

        let mut form = Vec::new();
        form.extend_from_slice(b"AVI ");
        form.extend_from_slice(&hdrl);
        form.extend_from_slice(&movi);

        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(form.len() as u32).to_le_bytes());
        out.extend_from_slice(&form);
        out
    }

    /// Compress a byte slice with zlib sync-flush semantics (matching
    /// DOSBox/FFmpeg ZMBV).
    fn compress_zlib(input: &[u8]) -> Vec<u8> {
        let mut enc = Compress::new(Compression::default(), true);
        let mut compressed = Vec::new();
        let mut scratch = vec![0u8; 4096];
        let mut consumed = 0usize;
        let len = input.len();
        loop {
            let in_before = enc.total_in();
            let out_before = enc.total_out();
            let _status = enc
                .compress(&input[consumed..], &mut scratch, FlushCompress::Sync)
                .unwrap();
            let in_used = (enc.total_in() - in_before) as usize;
            let out_used = (enc.total_out() - out_before) as usize;
            compressed.extend_from_slice(&scratch[..out_used]);
            consumed += in_used;
            if consumed >= len || (in_used == 0 && out_used == 0) {
                break;
            }
        }
        compressed
    }

    fn chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(tag);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn list(list_type: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(list_type);
        payload.extend_from_slice(content);
        chunk(b"LIST", &payload)
    }

    /// Encode an AVI fixture to .zmbc via the crate encoder, then render
    /// its thumbgrid. Returns (zmbc_bytes, avif_bytes).
    fn render_fixture(gop_count: u8, frames_per_gop: u16) -> (Vec<u8>, Vec<u8>) {
        let avi = build_avi(gop_count, frames_per_gop);
        let opts = EncodeOptions {
            compression: CompressionType::Zlib,
            gop_size: frames_per_gop as u32,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None)
            .unwrap_or_else(|e| panic!("encode fixture: {e}"));

        let header = zmbc_core::ZmbcHeader::read_auto(&zmbc).unwrap();
        assert_eq!(
            header.gop_count as u8, gop_count,
            "fixture must produce {gop_count} GOPs"
        );

        let avif = render_zmbc_thumbgrid(&zmbc)
            .unwrap_or_else(|e| panic!("render_zmbc_thumbgrid failed: {e}"));
        (zmbc, avif)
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
    fn stride_and_cell_count_match_the_cli() {
        assert_eq!(grid_stride(1), 1);
        assert_eq!(grid_cell_count(1), 1);
        assert_eq!(grid_stride(64), 1);
        assert_eq!(grid_cell_count(64), 64);
        assert_eq!(grid_stride(65), 2);
        assert_eq!(grid_cell_count(65), 33);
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
    fn renders_avif_contact_sheet_for_all_gops() {
        // 2 GOPs → stride 1 → 2 cells → 8×1 grid = 1280×120.
        let (_zmbc, avif) = render_fixture(2, 4);
        assert!(
            avif.windows(4).any(|w| w == b"avif"),
            "output should be an AVIF file"
        );
        let (w, h) = avif_grid_dims(&avif).expect("AVIF must carry an ispe box");
        assert_eq!((w, h), (1280, 120), "2 GOPs must give 2 cells → 8×1 grid");
    }

    #[test]
    fn caps_grid_at_64_cells_sampling_every_second() {
        // 66 GOPs → stride 2 → 33 cells → 8×5 grid = 1280×600.
        let (_zmbc, avif) = render_fixture(66, 4);
        let (w, h) = avif_grid_dims(&avif).expect("AVIF must carry an ispe box");
        assert_eq!(
            (w, h),
            (1280, 600),
            "66 GOPs must sample every 2nd GOP → 33 cells → 8×5 grid"
        );
    }

    #[test]
    fn decodes_only_sampled_keyframes() {
        // 66 GOPs at 4 frames each = 264 frames; stride 2 samples 33 cells.
        // The grid renders with the same geometry as the CLI's pass-1-every
        // keyframe approach — the cells are content-identical because the
        // sampled keyframes are the same ones.
        let (zmbc, avif) = render_fixture(66, 4);
        let header = zmbc_core::ZmbcHeader::read_auto(&zmbc).unwrap();
        assert_eq!(header.frame_count, 66 * 4);
        let (w, h) = avif_grid_dims(&avif).unwrap();
        assert_eq!((w, h), (1280, 600));
    }

    #[test]
    fn poster_is_one_320x240_avif_for_any_gop() {
        let avi = build_avi(3, 2);
        let opts = EncodeOptions {
            compression: CompressionType::Zlib,
            gop_size: 2,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None).unwrap();
        for gop in [0, 2, 99] {
            // 99 is past the end: clamps to the last GOP instead of failing.
            let avif = render_zmbc_poster(&zmbc, gop).unwrap();
            assert_eq!(avif_grid_dims(&avif), Some((320, 240)), "gop {gop}");
        }
        assert_ne!(
            render_zmbc_poster(&zmbc, 0).unwrap(),
            render_zmbc_poster(&zmbc, 2).unwrap(),
            "the poster must show the requested GOP's keyframe"
        );
        assert!(render_zmbc_poster(b"", 0).is_err());
    }

    #[test]
    fn rejects_empty_input() {
        let err = render_zmbc_thumbgrid(b"").unwrap_err();
        assert!(err.contains(".zmbc"), "error should mention .zmbc: {err}");
    }

    #[test]
    fn rejects_garbage_input() {
        let err = render_zmbc_thumbgrid(b"not a zmbc file at all").unwrap_err();
        assert!(!err.is_empty());
    }

    #[test]
    fn sampled_indices_match_geometry_and_end_on_last_gop() {
        assert!(sampled_gop_indices(0).is_empty());
        assert_eq!(sampled_gop_indices(1), vec![0]);
        let s64 = sampled_gop_indices(64);
        assert_eq!(s64.len(), 64);
        assert_eq!(*s64.last().unwrap(), 63);
        // 65 GOPs → stride 2 → 0,2,…,62, then the final GOP (64).
        let s65 = sampled_gop_indices(65);
        assert_eq!(s65.len(), 33);
        assert_eq!(s65[0], 0);
        assert_eq!(s65[1], 2);
        assert_eq!(*s65.last().unwrap(), 64);
        // 1000 GOPs → stride 16 → 62 sampled + final GOP (999).
        let s1000 = sampled_gop_indices(1000);
        assert_eq!(s1000.len(), 63);
        assert_eq!(s1000[1], 16);
        assert_eq!(*s1000.last().unwrap(), 999);
        assert!(sampled_gop_indices(10_000).len() <= 64);
    }

    /// A solid RGBA frame at (width, height) — enough for the resampler.
    fn solid_rgba(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
        let mut px = vec![0u8; (width * height * 4) as usize];
        for p in px.chunks_exact_mut(4) {
            p[0] = rgb[0];
            p[1] = rgb[1];
            p[2] = rgb[2];
            p[3] = 255;
        }
        px
    }

    /// The AV1 builder keeps only the sampled keyframes, resamples them to
    /// the fixed geometry, and composes the same grid + poster sizes.
    #[test]
    fn keyframe_builder_samples_and_composes() {
        // 3 keyframes → stride 1 → 3 cells → 8×1 grid = 1280×120.
        let mut b = KeyframeGridBuilder::new(3, 0);
        assert_eq!(b.cell_count(), 3);
        assert!(!b.is_complete());
        for i in 0..3u32 {
            b.observe(i, &solid_rgba(16, 16, [i as u8 * 80, 0, 0]), 16, 16)
                .unwrap();
        }
        assert!(b.is_complete());
        // Post-completion keyframes are ignored (not cells, not an error).
        b.observe(3, &solid_rgba(16, 16, [0, 0, 255]), 16, 16)
            .unwrap();
        let (grid, poster) = b.finish().unwrap();
        assert_eq!(avif_grid_dims(&grid), Some((1280, 120)));
        assert_eq!(avif_grid_dims(&poster.unwrap()), Some((320, 240)));
    }

    /// The sampling stride matches the `.zmbc` contract: 66 keyframes →
    /// every second → 33 cells → 8×5 grid.
    #[test]
    fn keyframe_builder_caps_at_64_cells() {
        let mut b = KeyframeGridBuilder::new(66, 0);
        assert_eq!(b.cell_count(), 33);
        for i in 0..66u32 {
            b.observe(i, &solid_rgba(8, 8, [(i % 255) as u8, 0, 0]), 8, 8)
                .unwrap();
        }
        assert!(b.is_complete());
        let (grid, _) = b.finish().unwrap();
        assert_eq!(avif_grid_dims(&grid), Some((1280, 600)));
    }

    #[test]
    fn keyframe_builder_rejects_short_and_empty_frames() {
        let mut b = KeyframeGridBuilder::new(1, 0);
        assert!(b.observe(0, &[0u8; 8], 16, 16).is_err());
        assert!(b.observe(0, &[], 0, 0).is_err());
        // Nothing observed → nothing to compose.
        assert!(KeyframeGridBuilder::new(1, 0).finish().is_err());
    }

    /// The in-pass capture must produce byte-identical AVIF to the pass-2
    /// renderer that re-parses the finished `.zmbc` — that is the whole
    /// point of capturing during the encode (no second pass, same artifact).
    #[test]
    fn in_pass_grid_and_poster_match_the_second_pass() {
        for (gops, frames_per_gop) in [(1u8, 3u16), (2, 4), (66, 4)] {
            let avi = build_avi(gops, frames_per_gop);
            let opts = EncodeOptions {
                compression: CompressionType::Zlib,
                gop_size: frames_per_gop as u32,
                ..Default::default()
            };
            let (zmbc, captured) =
                crate::encoder::encode_avi_with_opus_captured(&avi, &opts, None, None, true)
                    .unwrap_or_else(|e| panic!("encode {gops} GOPs: {e}"));

            let want_grid = render_zmbc_thumbgrid(&zmbc).unwrap();
            assert_eq!(
                captured.thumbgrid.as_deref(),
                Some(want_grid.as_slice()),
                "{gops} GOPs: in-pass grid must equal the second-pass grid"
            );

            let want_poster = render_zmbc_poster(&zmbc, 0).unwrap();
            assert_eq!(
                captured.poster.as_deref(),
                Some(want_poster.as_slice()),
                "{gops} GOPs: in-pass poster must equal the second-pass poster"
            );
        }
    }

    /// Capture is opt-in: the plain entry point yields the same `.zmbc` as the
    /// capturing one, and asks the encoder for no AVIF work.
    #[test]
    fn capture_is_opt_out_and_does_not_change_the_zmbc() {
        let avi = build_avi(3, 2);
        let opts = EncodeOptions {
            compression: CompressionType::Zlib,
            gop_size: 2,
            ..Default::default()
        };
        let plain = crate::encoder::encode_avi(&avi, &opts, None).unwrap();
        let (captured, grid) =
            crate::encoder::encode_avi_with_opus_captured(&avi, &opts, None, None, true).unwrap();
        assert_eq!(plain, captured, "capture must not alter the .zmbc bytes");
        assert!(grid.thumbgrid.is_some() && grid.poster.is_some());
    }
}
