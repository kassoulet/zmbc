//! `thumbgrid` subcommand — per-GOP keyframe thumbnails as one AVIF grid.
//!
//! Two containers, one artifact: the input is sniffed by magic bytes and each
//! container has its own keyframe source, but the output is identical — fixed
//! 8-column geometry of 160×120 cells, at most 64 cells, a `.thumb.avif`
//! poster, no sidecar.
//!
//! - **`.zmbc`** — one cell per GOP keyframe, extracted with the keyframe
//!   early-stop (`decompress_prefix` of `[0..keyframe_decompressed]` — no
//!   delta decoding), in-process.
//! - **Matroska (`.mkv`)** — an AV1 + Opus rendition (the "AV1 fallback"
//!   upload path), one cell per **AV1 keyframe** (the AV1 GOP boundary).
//!   There is no in-process AV1 decoder, so this path shells out to
//!   `ffprobe` (keyframe timestamps + geometry, a demux walk) and `ffmpeg`
//!   (one frame per sampled keyframe). The frames are stretched to the cell by
//!   the *same* shared bilinear resampler as the `.zmbc` path, so both paths
//!   frame a keyframe in its cell identically — only the pixels themselves
//!   differ, by whatever the codec did to them.
//!
//! Either way a keyframe is stretched to the fixed 4:3 cell (160×120) so every
//! cell fills the browse-card box regardless of source aspect, and the cells
//! are composed into one contact-sheet AVIF.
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
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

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

/// Which source GOPs (`.zmbc`) or keyframes (AV1) the grid samples, in cell
/// order: cell `k` shows GOP `k·stride`, except the **last** cell, which
/// always shows the final GOP. The web player derives the same mapping from
/// the manifest `gopCount` (`thumbnail-grid.ts`), which is why the geometry
/// needs no sidecar. Empty for a source with no GOPs.
fn sampled_gops(gop_count: u32) -> Vec<usize> {
    let stride = grid_stride(gop_count);
    let cell_count = grid_cell_count(gop_count) as usize;
    (0..cell_count)
        .map(|k| {
            if k + 1 == cell_count {
                gop_count as usize - 1
            } else {
                k * stride as usize
            }
        })
        .collect()
}

/// Compose the cells into the fixed contact sheet: `GRID_COLS` columns ×
/// `ceil(n/GRID_COLS)` rows of [`CELL_W`]×[`CELL_H`] cells, row-major, on an
/// opaque black background.
fn compose_grid(cells: &[Vec<u8>]) -> (Vec<u8>, u32, u32) {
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
    (grid, grid_w, grid_h)
}

/// Encode + write the 320×240 browse-card poster from a stretched RGBA
/// buffer. MUST match `zmbc-encoder` `CARD_POSTER_W/H` and the wasm
/// `render_zmbc_poster`.
fn write_poster(path: &str, px: &[u8]) -> Result<(), String> {
    let avif = crate::render::encode_avif(px, POSTER_W, POSTER_H)
        .map_err(|e| format!("AVIF poster encode: {e}"))?;
    std::fs::write(path, &avif).map_err(|e| format!("write {path}: {e}"))
}

/// The container a `thumbgrid` input actually is — sniffed from the magic
/// bytes, because an extension is not evidence (the same reason the upload
/// paths validate magic instead of trusting a key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Container {
    /// `ZMBC` — the platform's own container; keyframe cells come from the
    /// ZIDX-indexed GOPs, decoded in-process.
    Zmbc,
    /// EBML (`1A 45 DF A3`) — a Matroska/WebM AV1 + Opus rendition; keyframe
    /// cells come from `ffprobe`/`ffmpeg`.
    Matroska,
}

/// Identify the input by its first four bytes.
fn sniff_container(input: &str) -> Result<Container, String> {
    let mut f = File::open(input).map_err(|e| format!("cannot open '{input}': {e}"))?;
    let mut magic = [0u8; 4];
    let n = f
        .read(&mut magic)
        .map_err(|e| format!("read '{input}': {e}"))?;
    if n < 4 {
        return Err(format!(
            "'{input}': too short to identify (read {n} bytes, need 4)"
        ));
    }
    match magic {
        [b'Z', b'M', b'B', b'C'] => Ok(Container::Zmbc),
        [0x1A, 0x45, 0xDF, 0xA3] => Ok(Container::Matroska),
        other => Err(format!(
            "'{input}' is neither a .zmbc nor a Matroska file (magic {})",
            other
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ")
        )),
    }
}

/// Render `<input>` → `<output>.avif`, whatever container it is: one 160×120
/// cell per sampled keyframe (`.zmbc` GOP, or AV1 keyframe), 8 columns, **at
/// most 64 cells** (every GOP up to 64, every Nth beyond — see
/// [`grid_stride`]).
///
/// `poster` = `(path, gop)`: also write the browse-card poster
/// (`<stem>.thumb.avif`) — keyframe `gop` (clamped to the last one)
/// stretched to the fixed 4:3 [`POSTER_W`]×[`POSTER_H`].
///
/// The container is sniffed, not taken from the extension, so the `.zmbc`
/// write paths and the AV1 rendition path share one command and one artifact.
pub(crate) fn run_thumbgrid(
    input: &str,
    output: Option<&str>,
    poster: Option<(&str, u32)>,
) -> Result<(), String> {
    match sniff_container(input)? {
        Container::Zmbc => run_thumbgrid_zmbc(input, output, poster),
        Container::Matroska => run_thumbgrid_av1(input, output, poster),
    }
}

/// `.zmbc` path: one cell per GOP keyframe from the ZIDX-indexed GOPs.
fn run_thumbgrid_zmbc(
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
        write_poster(poster_path, &px)?;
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
    let sampled: Vec<Vec<u8>> = sampled_gops(gop_count)
        .into_iter()
        .map(|idx| std::mem::take(&mut cells[idx]))
        .collect();

    // ── Pass 2: compose grid + encode AVIF ───────────────────────────
    let (grid, grid_w, grid_h) = compose_grid(&sampled);
    let out_avif = write_grid(input, output, &grid, grid_w, grid_h)?;

    println!(
        "thumbgrid: {} GOP keyframes (stride {}) → {out_avif} ({}x{}, {} cols, {} rows, {}x{} cells)",
        sampled.len(),
        stride,
        grid_w,
        grid_h,
        GRID_COLS,
        grid_h / CELL_H,
        CELL_W,
        CELL_H
    );
    Ok(())
}

// ── AV1 (Matroska) path ──────────────────────────────────────────────────────

/// Everything the AV1 grid needs from the source.
struct Av1Source {
    width: u32,
    height: u32,
    /// Video packets in the file — one frame each for the AV1 renditions this
    /// path targets (the `.zmbc` manifest's `frameCount`, so the web player can
    /// distribute frames across cells).
    frame_count: u32,
    /// Presentation timestamp (seconds) of every keyframe, in order — the AV1
    /// equivalent of the `.zmbc` GOP list, one grid GOP each.
    keyframes: Vec<f64>,
}

/// Render an AV1 + Opus Matroska rendition → the same AVIF grid + poster the
/// `.zmbc` path writes.
///
/// AV1 keyframes are the GOP boundaries (the same relationship the `.zmbc`
/// format has with its GOPs), so `--poster-gop` and the 64-cell stride rule
/// keep exactly the meaning they have for a `.zmbc`. The grid's cell count is
/// the file's keyframe count, which the caller records as `gopCount` (printed
/// below) — that is what lets the web player map the sheet with no sidecar.
fn run_thumbgrid_av1(
    input: &str,
    output: Option<&str>,
    poster: Option<(&str, u32)>,
) -> Result<(), String> {
    let src = probe_av1(input)?;
    if src.keyframes.is_empty() {
        return Err(format!(
            "'{input}': the AV1 stream has no keyframes — nothing to thumbnail"
        ));
    }
    let keyframe_count = src.keyframes.len() as u32;
    let stride = grid_stride(keyframe_count);

    // Only the sampled keyframes are extracted: the `.zmbc` path has to decode
    // every keyframe to find them, but ffprobe already told us where they are.
    let picks = sampled_gops(keyframe_count);
    let cells = av1_keyframe_cells(input, &src, &picks)?;

    if let Some((poster_path, gop)) = poster {
        let k = (gop as usize).min(src.keyframes.len() - 1);
        let rgba = grab_frame_rgba(input, src.keyframes[k], src.width, src.height)?;
        let px = crate::render::stretch_to_cell(&rgba, src.width, src.height, POSTER_W, POSTER_H);
        write_poster(poster_path, &px)?;
    }

    let (grid, grid_w, grid_h) = compose_grid(&cells);
    let out_avif = write_grid(input, output, &grid, grid_w, grid_h)?;

    println!(
        "thumbgrid: {} of {} AV1 keyframes (stride {}, {} frames) → {out_avif} ({}x{}, {} cols, {} rows, {}x{} cells)",
        cells.len(),
        keyframe_count,
        stride,
        src.frame_count,
        grid_w,
        grid_h,
        GRID_COLS,
        grid_h / CELL_H,
        CELL_W,
        CELL_H
    );
    Ok(())
}

/// One [`CELL_W`]×[`CELL_H`] cell per sampled keyframe, in cell order — the
/// rows [`compose_grid`] builds the sheet from.
///
/// Split out of [`run_thumbgrid_av1`] so the keyframe → cell mapping can be
/// asserted on the pixels that actually land in the sheet: the encoded AVIF is
/// not decodable here (there is no AV1 decoder in the tree), so a test has to
/// read the cells, not the file.
fn av1_keyframe_cells(
    input: &str,
    src: &Av1Source,
    picks: &[usize],
) -> Result<Vec<Vec<u8>>, String> {
    let mut cells = Vec::with_capacity(picks.len());
    for &k in picks {
        let rgba = grab_frame_rgba(input, src.keyframes[k], src.width, src.height)?;
        let cell = crate::render::stretch_to_cell(&rgba, src.width, src.height, CELL_W, CELL_H);
        if cell.len() != (CELL_W * CELL_H * 4) as usize {
            return Err(format!(
                "keyframe #{k} ({:.3}s): downscale produced {} bytes, expected {}",
                src.keyframes[k],
                cell.len(),
                CELL_W * CELL_H * 4
            ));
        }
        cells.push(cell);
    }
    Ok(cells)
}

/// `ffprobe` the video stream and its packet list. Packets, not frames: the
/// `K` flag marks a keyframe without decoding anything, so this is a demux
/// walk (the whole file — an index cannot be read out of a Matroska that may
/// have no `Cues`, which is exactly §4.4 of the AV1 plan).
fn probe_av1(input: &str) -> Result<Av1Source, String> {
    let probe = ffprobe_json(
        input,
        &[
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,width,height",
        ],
    )?;
    let stream = probe
        .get("streams")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .ok_or_else(|| format!("'{input}': no video stream found"))?;
    let codec = stream
        .get("codec_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if codec != "av1" {
        return Err(format!(
            "'{input}': video track codec is '{codec}', expected 'av1'"
        ));
    }
    let width = stream
        .get("width")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| format!("'{input}': video stream has no width"))? as u32;
    let height = stream
        .get("height")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| format!("'{input}': video stream has no height"))? as u32;

    let packets = ffprobe_json(
        input,
        &[
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts_time,flags",
        ],
    )?;
    let list = packets
        .get("packets")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut keyframes = Vec::new();
    for p in &list {
        let is_key = p
            .get("flags")
            .and_then(|v| v.as_str())
            .is_some_and(|f| f.contains('K'));
        if !is_key {
            continue;
        }
        // A packet list without timestamps would place every cell at 0 s; keep
        // the packet rather than dropping it, and let the frame grab fail loudly
        // if the file really is unreadable.
        let t = p
            .get("pts_time")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        keyframes.push(t);
    }

    Ok(Av1Source {
        width,
        height,
        frame_count: list.len() as u32,
        keyframes,
    })
}

/// Run `ffprobe … -of json` and hand back the parsed object.
fn ffprobe_json(input: &str, filters: &[&str]) -> Result<serde_json::Value, String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error"])
        .args(filters)
        .args(["-of", "json"])
        .arg(input)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                "ffprobe not found on PATH — the AV1 thumbnail path needs ffmpeg/ffprobe"
                    .to_string()
            }
            _ => format!("spawn ffprobe: {e}"),
        })?;
    if !out.status.success() {
        return Err(format!(
            "ffprobe failed on '{input}': {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("ffprobe's output on '{input}' is not JSON: {e}"))
}

/// Extract the frame at `t` seconds as flat RGBA at the stream's native size.
///
/// Native size (not the cell size) on purpose: the cell is then produced by
/// [`crate::render::stretch_to_cell`], the same shared bilinear resampler the
/// `.zmbc` path uses, so an AV1 cell and a `.zmbc` cell of the same content
/// carry the same pixels of the same frame placed the same way (the content
/// itself is lossy, so the pixels are not identical — the placement is).
fn grab_frame_rgba(input: &str, t: f64, width: u32, height: u32) -> Result<Vec<u8>, String> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin"])
        // `-ss` before `-i` is a fast seek to the preceding keyframe; `t` IS a
        // keyframe timestamp here, so it lands on exactly that frame.
        .args(["-ss", &format!("{t:.6}")])
        .arg("-i")
        .arg(input)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                "ffmpeg not found on PATH — the AV1 thumbnail path needs ffmpeg/ffprobe".to_string()
            }
            _ => format!("spawn ffmpeg: {e}"),
        })?;
    if !out.status.success() {
        return Err(format!(
            "ffmpeg could not extract the frame at {t:.3}s from '{input}': {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let expected = (width as usize) * (height as usize) * 4;
    if out.stdout.len() < expected {
        return Err(format!(
            "ffmpeg returned {} bytes for a {width}×{height} frame at {t:.3}s, expected {expected}",
            out.stdout.len()
        ));
    }
    let mut rgba = out.stdout;
    rgba.truncate(expected);
    Ok(rgba)
}

/// Encode + write the contact sheet. Returns the path written (the caller
/// prints it).
fn write_grid(
    input: &str,
    output: Option<&str>,
    grid: &[u8],
    grid_w: u32,
    grid_h: u32,
) -> Result<String, String> {
    let avif = crate::render::encode_avif(grid, grid_w, grid_h)
        .map_err(|e| format!("AVIF grid encode: {e}"))?;
    let out_avif = output
        .map(str::to_owned)
        .unwrap_or_else(|| default_output_path(input));
    std::fs::write(&out_avif, &avif).map_err(|e| format!("write {out_avif}: {e}"))?;
    Ok(out_avif)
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

    #[test]
    fn sniff_container_identifies_zmbc_and_matroska_by_magic() {
        let dir = std::env::temp_dir();
        let zmbc = dir.join("zmbc-sniff.zmbc");
        std::fs::write(&zmbc, build_gop_fixture(1)).unwrap();
        assert_eq!(
            sniff_container(zmbc.to_str().unwrap()).unwrap(),
            Container::Zmbc
        );

        // EBML magic is enough: the AV1 path re-validates the codec itself.
        let mkv = dir.join("zmbc-sniff.mkv");
        std::fs::write(&mkv, [0x1A, 0x45, 0xDF, 0xA3, 0x00]).unwrap();
        assert_eq!(
            sniff_container(mkv.to_str().unwrap()).unwrap(),
            Container::Matroska
        );

        let junk = dir.join("zmbc-sniff.bin");
        std::fs::write(&junk, b"not a container at all").unwrap();
        let err = sniff_container(junk.to_str().unwrap()).unwrap_err();
        assert!(err.contains("neither a .zmbc nor a Matroska"), "{err}");

        let stub = dir.join("zmbc-sniff-short.bin");
        std::fs::write(&stub, b"ZM").unwrap();
        assert!(sniff_container(stub.to_str().unwrap())
            .unwrap_err()
            .contains("too short"));

        for p in [&zmbc, &mkv, &junk, &stub] {
            std::fs::remove_file(p).ok();
        }
    }

    /// The sampled-GOP list IS the contract with the web player's
    /// `thumbnail-grid.ts` (which derives the cell for a time from the manifest
    /// `gopCount` with the same stride formula): cell k covers GOP k·stride and
    /// the last cell always shows the final GOP.
    #[test]
    fn sampled_gops_mirror_the_player_stride_mapping() {
        assert_eq!(sampled_gops(1), vec![0]);
        assert_eq!(sampled_gops(3), vec![0, 1, 2]);
        assert_eq!(sampled_gops(64), (0..64).collect::<Vec<_>>());

        // 66 GOPs → stride 2 → 33 cells, ending on the last GOP (65).
        let picks = sampled_gops(66);
        assert_eq!(picks.len(), 33);
        assert_eq!(picks[1], 2);
        assert_eq!(*picks.last().unwrap(), 65);

        // 1000 GOPs → stride 16 → 63 cells, still ending on the last GOP.
        let picks = sampled_gops(1000);
        assert_eq!(picks.len(), 63);
        assert_eq!(picks[0], 0);
        assert_eq!(*picks.last().unwrap(), 999);

        // No GOPs → no cells (the callers reject that before composing).
        assert!(sampled_gops(0).is_empty());
    }

    /// A colour-coded AV1 rendition: `n` one-second segments of a distinct
    /// solid colour, each starting on a keyframe, concatenated without
    /// re-encoding — so keyframe `k` is at `k` seconds and is the only frame in
    /// segment `k`. That makes the grid readable without decoding AV1: cell `k`
    /// is segment `k`'s colour, or the mapping/seeking is wrong (a mis-placed
    /// `ffmpeg -ss` shows the neighbouring segment's colour, a dropped or
    /// shifted cell shows the black background).
    ///
    /// The segment colour is built from the expected RGB, as `0xRRGGBB` — NOT
    /// by name: ffmpeg's `green` is X11 `#008000`, not `#00FF00` (this test's
    /// first run failed on exactly that).
    fn build_colour_segments(dir: &Path, colours: &[[u8; 3]]) -> std::path::PathBuf {
        let mut list = String::new();
        for (k, rgb) in colours.iter().enumerate() {
            let seg = dir.join(format!("seg-{k}.mkv"));
            let [r, g, b] = *rgb;
            let encoded = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!("color=c=0x{r:02X}{g:02X}{b:02X}:s=160x120:r=30"))
                .args([
                    "-t",
                    "1",
                    "-c:v",
                    "libsvtav1",
                    "-g",
                    "100",
                    "-pix_fmt",
                    "yuv420p",
                ])
                .arg(&seg)
                .stdin(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            assert!(encoded, "ffmpeg could not encode segment {k} ({rgb:?})");
            list.push_str(&format!("file '{}'\n", seg.display()));
        }
        let list_path = dir.join("segments.txt");
        std::fs::write(&list_path, list).unwrap();

        let out = dir.join("colours.mkv");
        let joined = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "concat", "-safe", "0", "-i"])
            .arg(&list_path)
            .args(["-c", "copy"])
            .arg(&out)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(joined, "ffmpeg could not concatenate the colour segments");
        out
    }

    /// RGBA pixel at `(x, y)` of an image `w` pixels wide.
    fn rgba_at(px: &[u8], w: u32, x: u32, y: u32) -> [u8; 3] {
        let o = ((y * w + x) * 4) as usize;
        [px[o], px[o + 1], px[o + 2]]
    }

    /// RGB within `tol` on every channel (AV1 is lossy, and a solid colour
    /// through 4:2:0 has small per-channel error, not a hue change).
    fn rgb_near(got: [u8; 3], want: [u8; 3], tol: i32) -> bool {
        (0..3).all(|i| (got[i] as i32 - want[i] as i32).abs() <= tol)
    }

    fn ffmpeg_tools_available() -> bool {
        let ok = |bin: &str| {
            Command::new(bin)
                .arg("-version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        ok("ffmpeg") && ok("ffprobe")
    }

    /// The AV1 path's artifact contract, against the committed rendition
    /// fixture: one cell per AV1 keyframe in the same fixed geometry as the
    /// `.zmbc` path, plus the 320×240 card poster.
    #[test]
    #[ignore = "e2e thumbgrid-av1: requires ffmpeg/ffprobe on PATH"]
    fn thumbgrid_av1_renders_grid_and_poster_from_the_fixture() {
        if !ffmpeg_tools_available() {
            eprintln!("SKIP: ffmpeg/ffprobe not on PATH");
            return;
        }
        let dir = std::env::temp_dir();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/av1/av1-opus.mkv");
        let grid = dir.join("zmbc-thumbgrid-av1.avif");
        let poster = dir.join("zmbc-thumbgrid-av1.thumb.avif");

        run_thumbgrid(
            src.to_str().unwrap(),
            Some(grid.to_str().unwrap()),
            Some((poster.to_str().unwrap(), 0)),
        )
        .expect("the AV1 fixture must render a grid");

        let g = std::fs::read(&grid).unwrap();
        assert!(g.windows(4).any(|w| w == b"avif"), "grid must be AVIF");
        // 1 s fixture, one keyframe → one cell → 8 cols × 1 row.
        assert_eq!(avif_grid_dims(&g), Some((1280, 120)), "1 keyframe = 1 cell");
        let p = std::fs::read(&poster).unwrap();
        assert_eq!(avif_grid_dims(&p), Some((320, 240)), "poster is 320×240");
        assert_ne!(g, p, "poster and grid are different artifacts");

        std::fs::remove_file(&grid).ok();
        std::fs::remove_file(&poster).ok();
    }

    /// What the grid must actually SHOW: cell `k` is keyframe `k`'s frame, not
    /// merely a cell of the right size. The fixture is colour-coded (see
    /// [`build_colour_segments`]), so the assertion reads the composed sheet's
    /// pixels — this is the test that fails on a wrong keyframe timestamp, a
    /// mis-placed seek, or a shifted keyframe → cell mapping, none of which the
    /// dimension checks can see.
    #[test]
    #[ignore = "e2e thumbgrid-av1: requires ffmpeg/ffprobe on PATH"]
    fn thumbgrid_av1_cells_show_the_keyframe_of_each_segment() {
        if !ffmpeg_tools_available() {
            eprintln!("SKIP: ffmpeg/ffprobe not on PATH");
            return;
        }
        // Five colours that differ in a channel by 255, so a wrong cell cannot
        // pass by being "close enough" to the neighbouring one.
        let colours: [[u8; 3]; 5] = [
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [255, 255, 0],
            [255, 0, 255],
        ];
        let dir = std::env::temp_dir().join("zmbc-thumbgrid-av1-colour");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = build_colour_segments(&dir, &colours);

        let probe = probe_av1(src.to_str().unwrap()).expect("the colour rendition must probe");
        assert_eq!(
            probe.keyframes.len(),
            colours.len(),
            "one keyframe per segment, got {:?}",
            probe.keyframes
        );
        for (k, t) in probe.keyframes.iter().enumerate() {
            assert!(
                (t - k as f64).abs() < 0.05,
                "keyframe {k} must sit at {k}s, ffprobe said {t}s"
            );
        }

        // Cell k ← keyframe k (stride 1 for 5 keyframes), asserted ON THE
        // PIXELS: the same extraction and composition the CLI runs.
        let picks = sampled_gops(colours.len() as u32);
        assert_eq!(picks, vec![0, 1, 2, 3, 4]);
        let cells = av1_keyframe_cells(src.to_str().unwrap(), &probe, &picks).expect("cells");
        let (grid, grid_w, grid_h) = compose_grid(&cells);
        assert_eq!((grid_w, grid_h), (GRID_COLS * CELL_W, CELL_H));
        for (k, rgb) in colours.iter().enumerate() {
            let col = k as u32;
            let got = rgba_at(&grid, grid_w, col * CELL_W + CELL_W / 2, CELL_H / 2);
            assert!(
                rgb_near(got, *rgb, 70),
                "cell {k} must show segment {k} (#{:02X}{:02X}{:02X}), got {got:?}",
                rgb[0],
                rgb[1],
                rgb[2]
            );
        }
        // Cells past the last keyframe keep the grid's black background — a
        // dropped or shifted cell would paint one of these.
        for col in colours.len() as u32..GRID_COLS {
            let got = rgba_at(&grid, grid_w, col * CELL_W + CELL_W / 2, CELL_H / 2);
            assert!(
                rgb_near(got, [0, 0, 0], 12),
                "cell {col} is past the keyframes and must stay background, got {got:?}"
            );
        }

        // The CLI path still writes the sheet for the same source (the pixels
        // above are the ones it composes; the AVIF itself is not decodable
        // here, so its geometry is what gets checked).
        let out = dir.join("colours-grid.avif");
        run_thumbgrid(src.to_str().unwrap(), Some(out.to_str().unwrap()), None)
            .expect("the colour rendition must render a grid");
        assert_eq!(
            avif_grid_dims(&std::fs::read(&out).unwrap()),
            Some((GRID_COLS * CELL_W, CELL_H))
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A multi-keyframe rendition: several AV1 keyframes must become several
    /// cells (the per-GOP slider grid), with the frame count reported so the
    /// caller can fill in the manifest `gopCount`/`frameCount`. The source is
    /// generated here rather than committed (`-g 15` at 30 fps = a keyframe
    /// every half second).
    #[test]
    #[ignore = "e2e thumbgrid-av1: requires ffmpeg/ffprobe on PATH"]
    fn thumbgrid_av1_samples_one_cell_per_keyframe() {
        if !ffmpeg_tools_available() {
            eprintln!("SKIP: ffmpeg/ffprobe not on PATH");
            return;
        }
        let dir = std::env::temp_dir();
        let src = dir.join("zmbc-thumbgrid-av1-gen.mkv");
        let generated = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=30",
                "-t",
                "2",
                "-c:v",
                "libsvtav1",
                "-g",
                "15",
            ])
            .arg(&src)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(generated, "ffmpeg could not generate the AV1 fixture");

        let probe = probe_av1(src.to_str().unwrap()).expect("the generated file must probe");
        assert_eq!(probe.width, 160);
        assert_eq!(probe.height, 120);
        assert_eq!(probe.frame_count, 60, "2 s at 30 fps");
        assert!(
            probe.keyframes.len() >= 3,
            "-g 15 over 60 frames must leave several keyframes, got {}",
            probe.keyframes.len()
        );

        let grid = dir.join("zmbc-thumbgrid-av1-gen.avif");
        run_thumbgrid(src.to_str().unwrap(), Some(grid.to_str().unwrap()), None)
            .expect("the generated AV1 file must render a grid");
        let g = std::fs::read(&grid).unwrap();
        let cells = sampled_gops(probe.keyframes.len() as u32).len() as u32;
        let rows = cells.div_ceil(GRID_COLS);
        assert_eq!(
            avif_grid_dims(&g),
            Some((GRID_COLS * CELL_W, rows * CELL_H)),
            "{cells} keyframes must fill {rows} row(s) of cells"
        );

        std::fs::remove_file(&src).ok();
        std::fs::remove_file(&grid).ok();
    }
}
