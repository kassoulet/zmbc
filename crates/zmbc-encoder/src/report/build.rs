//! Context assembly for the HTML encode report.
//!
//! The top-level entry point is [`build_context`], which reads the
//! just-written `.zmbc` file via [`SeekableZmbcReader`], derives
//! output stats (file size, GOP count, stream CRC, memory estimate),
//! selects capture points via [`build_capture_points`], decodes the
//! selected frames via [`capture_frames`], and returns a fully
//! populated [`ReportContext`].
//!
//! Sibling modules consume the returned [`ReportContext`] — the
//! [`html`](super::html) module renders it, the
//! [`types`](super::types) module defines the data structures.

use crate::estimate::estimate_peak_memory;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::path::Path;
use std::time::Duration;
use zmbc_core::{
    decompress_prefix, ContainerBlock, GopStreamDecoder, PixelFormat, SeekableZmbcReader,
    ZmbzDecoder,
};

use super::png::encode_avif_bytes;
use super::png::encode_png_base64;
use super::types::*;

/// Thumbgrid layout constants (mirror the farm's `zmbc-inspect thumbgrid`
/// defaults so cells pixel-match the browse-card grids).
const GRID_COLS: u32 = 8;
const CELL_W: u32 = 160;
const CELL_H: u32 = 120;

/// Build a full [`ReportContext`] from probe-provided
/// [`InputStats`] and the just-written `.zmbc` file.
///
/// Opens the file, reads the header + seek index via
/// [`SeekableZmbcReader`], computes output stats (file size,
/// GOP count, stream CRC, compression ratio, memory estimate),
/// selects evenly-spaced capture points, decodes the selected
/// frames into PNG-embedded snapshots, and returns everything
/// packed into a [`ReportContext`] ready for HTML rendering.
///
/// # Errors
///
/// Returns `Err` when the `.zmbc` file cannot be opened, its
/// header is invalid, frame seek fails, or PNG encoding of a
/// capture frame fails.
pub fn build_context(
    input: InputStats,
    zmbc_path: &Path,
    encode_elapsed: Duration,
    count: usize,
) -> Result<ReportContext, String> {
    use std::fs::File;

    let file = File::open(zmbc_path).map_err(|e| format!("open {}: {e}", zmbc_path.display()))?;
    let mut reader = SeekableZmbcReader::new(file)
        .map_err(|e| format!("invalid .zmbc ({}): {e}", zmbc_path.display()))?;

    let header = reader.header().clone();
    let file_size = reader.file_size();

    // Seek-index-derived stats. All `Option` because the encoder may
    // have been invoked with `--no-footer-index`; in that case the
    // report shows "—" for these rows rather than fabricating values.
    let gop_count = reader.index().map(|idx| idx.len());
    let stream_crc32c = reader.index().map(|idx| idx.stream_crc32c());
    let stream_crc_verified = reader.computed_stream_crc().is_some();
    let mean_gop_size_bytes: Option<u64> = reader.index().map(|idx| {
        if idx.entries.is_empty() {
            return 0;
        }
        let sum: u64 = idx
            .entries
            .iter()
            .map(|e| e.keyframe_block_size as u64)
            .sum();
        sum / idx.entries.len() as u64
    });
    let packed_bytes: u64 = reader
        .index()
        .map(|idx| {
            idx.entries
                .iter()
                .map(|e| e.keyframe_block_size as u64)
                .sum()
        })
        .unwrap_or(0);

    // Raw pixel bytes shipped in by the encoder (pre-compression). For
    // a strict measurement, attach a counter to `write_zmbc_reencode`;
    // this approximation is `frames × w × h × bpp_bytes` and matches
    // `raw_size` computed inside `write_zmbc_reencode` for the
    // flat binary inputs — for `--from-video` packed BGRA / pal8
    // streams there can be small variance from ffmpeg-derived
    // padding bytes, but the ratio stays valid for the report.
    let total_frames = header.frame_count as usize;
    let raw_bytes = (header.width as u64)
        * (header.height as u64)
        * (header.pixel_format.bpp_bytes() as u64)
        * (total_frames as u64);
    let compression_ratio = if packed_bytes > 0 {
        raw_bytes as f64 / packed_bytes as f64
    } else {
        0.0
    };

    let per_gop_stats = reader
        .gop_stats()
        .map_err(|e| format!("read per-GOP stats: {e}"))?;
    let memory_estimate = gop_count.and_then(|gc| {
        if gc > 0 && !per_gop_stats.is_empty() {
            let max_frames = per_gop_stats
                .iter()
                .map(|g| g.frame_count)
                .max()
                .unwrap_or(0);
            Some(estimate_peak_memory(
                header.width,
                header.height,
                header.pixel_format,
                gc,
                max_frames,
                &per_gop_stats,
                header.audio_channels,
                header.audio_sample_rate,
                header.audio_bits_per_sample,
            ))
        } else {
            None
        }
    });

    let output = OutputStats {
        output_path: zmbc_path.display().to_string(),
        width: header.width,
        height: header.height,
        pixel_format: header.pixel_format,
        compression: header.compression,
        framerate_num: header.framerate.num,
        framerate_den: header.framerate.den,
        audio_codec: match header.audio_codec {
            zmbc_core::AudioCodec::None => "None",
            zmbc_core::AudioCodec::Flac => "FLAC",
            zmbc_core::AudioCodec::Pcm => "PCM",
            zmbc_core::AudioCodec::Opus => "Opus",
        }
        .to_string(),
        audio_sample_rate: header.audio_sample_rate,
        audio_channels: header.audio_channels,
        audio_bits_per_sample: header.audio_bits_per_sample,
        frame_count: header.frame_count,
        file_size_bytes: file_size,
        gop_count,
        stream_crc32c,
        stream_crc_verified,
        mean_gop_size_bytes,
        // KF/DF split is not on disk in the post-O.9b per-GOP-atomic
        // format (the GOPBlock concatenates K frames and re-compresses
        // with one shared zlib/zstd dictionary). Honest report: N/A.
        mean_kf_size_bytes: None,
        mean_df_size_bytes: None,
        per_gop_stats,
        // Display aspect ratio: always populated from the parsed
        // header (T.8 closed enum, validated at header read time).
        display_aspect_ratio: header.display_aspect_ratio,
        memory_estimate,
        // Metadata size: not yet exposed through SeekableZmbcReader; 0 is
        // the correct default for files without a metadata block.
    };

    // Capture: `count` evenly-spaced captures covering the full
    // duration (frame 0 + last frame are always included; sources
    // with fewer frames than `count` include every frame, NO
    // padding). The `count` arg is plumbed from the CLI's
    // `--report-frames N` flag (default:
    // `MAX_CAPTURE_POINTS`); keeps the embedded payload
    // tractable — each PNG is base64-embedded, so uncapped long
    // videos would produce tens of MB of HTML. Empty Vec for
    // zero-frame sources (the report's <h2>Captures</h2> section is
    // suppressed by the renderer's `!snapshots.is_empty()` guard).
    let capture_points: Vec<(String, usize)> = build_capture_points(
        total_frames,
        input.duration_secs,
        input.framerate_num,
        input.framerate_den,
        count,
    );
    let snapshots = capture_frames(zmbc_path, &capture_points)?;

    // Best-effort per-GOP thumbnail sheet for chart hovers. A failure
    // degrades the report to size-only tooltips, never fails the build.
    let thumbgrid = match build_thumbgrid(zmbc_path) {
        Ok(tg) => tg,
        Err(e) => {
            eprintln!("[report] per-GOP thumbgrid skipped: {e}");
            None
        }
    };

    let conversion = ConversionStats {
        frames: header.frame_count,
        raw_bytes,
        packed_bytes,
        compression_ratio,
        encode_elapsed,
        gop_count: gop_count.unwrap_or(0),
        mean_gop_bytes: mean_gop_size_bytes.unwrap_or(0),
    };

    Ok(ReportContext {
        input,
        output,
        conversion,
        snapshots,
        thumbgrid,
        // encode-time zoom decisions are injected by the encode
        // paths that ran the per-GOP vote (streaming.rs); a report built
        // purely from the file cannot reconstruct them, so the Per-GOP
        // Zoom column shows an em-dash for every row here.
        per_gop_zoom: Vec::new(),
        // §E.7: encode-time ZIDX compaction is injected by the encode path
        // that ran the reservation (streaming.rs); a report built purely
        // from the file cannot know it, so no note is rendered.
        zidx_compaction_bytes: None,
        generated_at: Some(format_rfc3339_now()),
    })
}

/// Build the embedded per-GOP thumbnail sheet: decode one keyframe per
/// GOP (every GOP — no cap), stretch it to the fixed 4:3 cell, pack all
/// cells into one grid, encode as AVIF, and base64-embed as a
/// `data:image/avif;base64,...` URL.
///
/// Uses the keyframe early-stop (`decompress_prefix` of
/// `[0..keyframe_decompressed]` — no delta decoding) so each cell is the
/// GOP's keyframe at full quality, exactly like `zmbc-inspect thumbgrid`.
/// Returns `Ok(None)` for files with no GOPs; `Err` on real failures so
/// the caller can degrade gracefully.
pub fn build_thumbgrid(zmbc_path: &Path) -> Result<Option<ReportThumbGrid>, String> {
    use std::fs::File;

    let file = File::open(zmbc_path).map_err(|e| format!("open {}: {e}", zmbc_path.display()))?;
    let mut reader = SeekableZmbcReader::new(file)
        .map_err(|e| format!("invalid .zmbc ({}): {e}", zmbc_path.display()))?;
    let header = reader.header().clone();
    let total_gops = reader.index().map(|idx| idx.gop_count()).unwrap_or(0);

    let mut cells: Vec<Vec<u8>> = Vec::new();
    let mut placements: Vec<ThumbGridCell> = Vec::new();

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

        let cell = stretch_to_cell(
            &df.pixels,
            df.width as u32,
            df.height as u32,
            CELL_W,
            CELL_H,
        );
        cells.push(cell);
        placements.push(ThumbGridCell {
            gop_index,
            col: (gop_index as u32) % GRID_COLS,
            row: (gop_index as u32) / GRID_COLS,
        });
        gop_index += 1;
    }

    if cells.is_empty() {
        return Ok(None);
    }

    // Compose the contact-sheet grid.
    let rows = (cells.len() as u32).div_ceil(GRID_COLS);
    let grid_w = GRID_COLS * CELL_W;
    let grid_h = rows * CELL_H;
    let mut grid = vec![0u8; (grid_w * grid_h * 4) as usize];
    for (i, cell) in cells.iter().enumerate() {
        let col = (i as u32) % GRID_COLS;
        let row = (i as u32) / GRID_COLS;
        for y in 0..CELL_H {
            let src = &cell[(y * CELL_W * 4) as usize..((y + 1) * CELL_W * 4) as usize];
            let dst_off = ((row * CELL_H + y) * grid_w + col * CELL_W) as usize * 4;
            grid[dst_off..dst_off + src.len()].copy_from_slice(src);
        }
    }

    let avif =
        encode_avif_bytes(&grid, grid_w, grid_h).map_err(|e| format!("AVIF grid encode: {e}"))?;
    let data_url = format!("data:image/avif;base64,{}", STANDARD.encode(&avif));

    Ok(Some(ReportThumbGrid {
        data_url,
        cols: GRID_COLS,
        rows,
        cell_w: CELL_W,
        cell_h: CELL_H,
        total_gops,
        cells: placements,
    }))
}

/// Stretch a flat RGBA buffer to `(cell_w, cell_h)` with nearest-
/// neighbour sampling (pixel-art safe), matching the browse-card grids.
fn stretch_to_cell(rgba: &[u8], width: u32, height: u32, cell_w: u32, cell_h: u32) -> Vec<u8> {
    if cell_w == width && cell_h == height {
        return rgba.to_vec();
    }
    if cell_w == 0 || cell_h == 0 || width == 0 || height == 0 {
        return Vec::new();
    }
    let mut out = vec![0u8; cell_w as usize * cell_h as usize * 4];
    for y in 0..cell_h {
        let src_y = (y * height) / cell_h;
        for x in 0..cell_w {
            let src_x = (x * width) / cell_w;
            let src_idx = (src_y * width + src_x) as usize * 4;
            let dst_idx = (y * cell_w + x) as usize * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&rgba[src_idx..src_idx + 4]);
        }
    }
    out
}

/// Decode `capture_points` (pre-formatted caption + frame index)
/// from the just-written `.zmbc` via
/// `SeekableZmbcReader::seek_to_frame`, PNG-encode each, and return
/// them as base64-embedded [`Snapshot`] values. Returns an empty Vec
/// when `capture_points` is empty (single-frame or zero-frame sources).
///
/// `capture_points` is a slice of `(caption, frame_index)` tuples so
/// the time-aware caption ("0:30 (frame 150)") can be built once by
/// [`build_capture_points`] without re-parsing the framerate here.
pub fn capture_frames(
    zmbc_path: &Path,
    capture_points: &[(String, usize)],
) -> Result<Vec<Snapshot>, String> {
    use std::fs::File;

    if capture_points.is_empty() {
        return Ok(Vec::new());
    }
    let file = File::open(zmbc_path).map_err(|e| format!("open {}: {e}", zmbc_path.display()))?;
    let mut reader = SeekableZmbcReader::new(file)
        .map_err(|e| format!("invalid .zmbc ({}): {e}", zmbc_path.display()))?;

    let mut snapshots = Vec::with_capacity(capture_points.len());
    for (caption, idx) in capture_points {
        let frame = reader
            .seek_to_frame(*idx as u64)
            .map_err(|e| format!("seek_to_frame({idx}) for report capture: {e}"))?;
        let png_b64 = encode_png_base64(&frame.pixels, frame.width as u32, frame.height as u32)?;
        snapshots.push(Snapshot {
            caption: caption.clone(),
            png_base64: png_b64,
        });
    }
    Ok(snapshots)
}

/// Maximum (and default) number of captures emitted in the
/// encode-report Captures section. Short clips
/// (`total_frames <= MAX_CAPTURE_POINTS`) include every frame; long
/// clips are evenly-spaced to exactly this many captures. Lifted to
/// module level so the tests in `mod tests` can pin their expectations
/// against a single source of truth.
pub const MAX_CAPTURE_POINTS: usize = 10;

/// Build the list of capture points (caption + frame index) for the
/// report. Picks up to [`MAX_CAPTURE_POINTS`] representative frames
/// evenly-spaced across the video — frame 0 and the last frame are
/// always included. Short clips (`total_frames <= MAX_CAPTURE_POINTS`)
/// include every frame so the report doesn't lose frames just because
/// the source is brief.
///
/// Why count-based (instead of "one frame every N seconds"): the
/// previous time-based rule produced wildly inconsistent capture
/// counts (3 captures for a 60 s clip, ~12 for a 360 s clip, sometimes
/// a single clamped capture for sources shorter than the 30 s target).
/// The encode-time invariants the report needs to surface (alignment,
/// last-frame correspondence, in-flight file size) don't depend on
/// wall-clock duration, so framing the count as a fixed
/// [`MAX_CAPTURE_POINTS`] selector is both simpler and predictable
/// across clip lengths.
///
/// Captions are M:SS (or H:MM:SS) timestamps computed from the
/// source's framerate (preferred) or from `duration_secs / total_frames`
/// (fallback when either framerate component is zero). When
/// `duration_secs` is also non-positive, captions degenerate to
/// `0:00` — the literal `frame N` indices in the same `<figcaption>`
/// still anchor each capture so audit readers can tell captures
/// apart even when no M:SS label is meaningful.
///
/// Dedup: if rounding collapses two adjacent picks to the same
/// `frame_index` (possible only when the integer rounding granularity
/// is coarser than the step), we skip the duplicate so back-to-back
/// identical PNGs never appear in the report.
///
/// Edge cases:
/// - `total_frames == 0` -> empty (no Captures section in the report)
/// - `total_frames == 1` -> just frame 0
/// - `count == 0` -> fall back to [`MAX_CAPTURE_POINTS`] (defensive:
///   the CLI default is 10 but a programmatic caller could still pass
///   0 — make sure that doesn't silently drop the Captures section)
/// - `count >= total_frames` -> every frame (so `--report-frames 20`
///   on a 5-frame source produces 5 captures, NOT 20 — the cap
///   clamps to `total_frames`, NO padding to N for shorter sources)
pub fn build_capture_points(
    total_frames: usize,
    duration_secs: f64,
    framerate_num: u32,
    framerate_den: u32,
    count: usize,
) -> Vec<(String, usize)> {
    if total_frames == 0 {
        return Vec::new();
    }
    if total_frames == 1 {
        return vec![(format_timestamp(0.0), 0)];
    }

    // Pick an effective fps for caption computation. Prefer the
    // source's exact rational; fall back to duration-derived fps
    // when either framerate component is zero; if `duration_secs` is
    // also non-positive, all captions collapse to `0:00` (audit
    // readers still get the literal frame index in the same row).
    let fps = if framerate_num == 0 || framerate_den == 0 {
        if duration_secs > 0.0 {
            total_frames as f64 / duration_secs
        } else {
            0.0
        }
    } else {
        framerate_num as f64 / framerate_den as f64
    };

    // Pick an effective cap from `count`. `count == 0` falls back to
    // `MAX_CAPTURE_POINTS` (defensive — see function docstring). The
    // cap is then clamped to `total_frames` so a source shorter than
    // `count` includes every frame rather than padding to `count`
    // placeholder indices. This is the regression-locked branch:
    // `--report-frames 20` on a 5-frame source MUST produce 5
    // captures (NOT 20).
    let cap = if count == 0 {
        MAX_CAPTURE_POINTS
    } else {
        count
    }
    .min(total_frames);

    // Short clip (<= cap frames): include every frame so the report
    // doesn't lose frames just because the source is brief. A 5-frame
    // source under `--report-frames 20` gets a 5-entry Captures
    // section — there are only 5 frames, the cap clamps, NO padding.
    if cap >= total_frames {
        let mut out = Vec::with_capacity(total_frames);
        for i in 0..total_frames {
            let t = if fps > 0.0 { i as f64 / fps } else { 0.0 };
            out.push((format_timestamp(t), i));
        }
        return out;
    }

    // Evenly-spaced picker across `[0, total_frames - 1]`. Final
    // iteration is anchored to exactly `total_frames - 1` regardless
    // of step rounding so the literal last frame is always in the
    // report. The internal index derivation is a single closed-form
    // `i * (total - 1) / (cap - 1)` calculation; the trailing anchor
    // absorbs any rounding loss at the tail (e.g. total=101, cap=10 →
    // step=11.111 → 8 intermediate `i*step` rounds give [0, 11, 22,
    // 33, 44, 56, 67, 78, 89], then the final iteration clamps to
    // `total-1 = 100`).
    let mut out: Vec<(String, usize)> = Vec::with_capacity(cap);
    let mut last_idx: Option<usize> = None;
    for i in 0..cap {
        let idx = if i + 1 == cap {
            total_frames - 1
        } else {
            ((i as f64) * (total_frames - 1) as f64 / (cap - 1) as f64).round() as usize
        };
        if last_idx == Some(idx) {
            continue;
        }
        last_idx = Some(idx);
        let t = if fps > 0.0 { idx as f64 / fps } else { 0.0 };
        out.push((format_timestamp(t), idx));
    }
    out
}

/// Format `t_secs` as `M:SS` (under one hour) or `H:MM:SS` (one
/// hour or more). Rounds to the nearest second.
pub(crate) fn format_timestamp(t_secs: f64) -> String {
    let total = t_secs.round().max(0.0) as u64;
    let h = total / 3600;
    let m = (total / 60) % 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Format the current wall-clock time as RFC 3339
/// (`YYYY-MM-DDTHH:MM:SSZ`). Hand-rolled rather than pulling in
/// `chrono` so the report module's dependency footprint stays at
/// `png + base64`. Accuracy: 1 second; timezone: UTC. Sufficient
/// for an audit row.
fn format_rfc3339_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86400;
    let day_secs = secs % 86400;
    let hh = day_secs / 3600;
    let mm = (day_secs / 60) % 60;
    let ss = day_secs % 60;
    let (year, month, day_of_month) = epoch_days_to_ymd(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, month, day_of_month, hh, mm, ss
    )
}

/// Convert days since UNIX epoch (1970-01-01) to a
/// `(year, month, day_of_month)` triple. Handles leap years.
/// Used by [`format_rfc3339_now`] for the date portion of the
/// RFC 3339 timestamp.
fn epoch_days_to_ymd(mut days: u64) -> (u64, u64, u64) {
    let mut year = 1970u64;
    loop {
        let year_days = if is_leap(year) { 366 } else { 365 };
        if days < year_days {
            break;
        }
        days -= year_days;
        year += 1;
    }
    let month_lens: [u64; 12] = if is_leap(year) {
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };
    let mut month = 0usize;
    while month < 12 && days >= month_lens[month] {
        days -= month_lens[month];
        month += 1;
    }
    (year, month as u64 + 1, days + 1)
}

/// Return `true` when `year` is a leap year in the Gregorian
/// calendar (divisible by 4, except centuries not divisible by
/// 400). Used by [`epoch_days_to_ymd`] to determine the correct
/// month lengths for the date calculation.
fn is_leap(year: u64) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}
