//! `info` subcommand — header inspection + footer-index diagnostics.
//!
//! Extracted from `main.rs` as part of REFACTOR.md task #4 (continue
//! the `main.rs` split). This module owns:
//!
//! - `run_info` / `run_info_with_writer` — the CLI entry points that
//!   dispatch to either the basic legend (`run_info_basic`) or the
//!   footer-index diagnostic (`run_info_footer_details`).
//! - `run_info_basic` — prints the 40-byte header summary (magic,
//!   version, resolution, pixel format, framerate, compression, audio,
//!   flags, frame count).
//! - `run_info_footer_details` — prints the parsed footer index, the
//!   trailer's stream CRC-32C, and a recomputed CRC-32C walk for
//!   cross-validation.
//! - `pick_gop_entries` — selects a subset of GOP index entries for
//!   display based on `-n`/`--select` flags.
//! - `gop_offset` — computes the cumulative byte offset of a GOP entry.
//! - `pixel_format_name` / `compression_name` — display-name helpers
//!   shared with the `verify` subcommand (which stays in `main.rs`).
//! - The `emit!` macro — a `writeln!` shorthand with `String` error
//!   mapping, exported `pub(crate)` so the `verify` subcommand in
//!   `main.rs` can use it too.

use std::fs::File;
use std::io::Write;

use zmbc_core::{
    AudioCodec, CompressionType, IndexEntry, PixelFormat, SeekableZmbcReader, FOOTER_MAGIC,
    FOOTER_MAGIC_ZSTD, PAR_4_3,
};

use crate::footer_tracker::compute_stream_crc_via_walk;

// ── Shared `emit!` macro ──────────────────────────────────────────────────
//
// Shorthand for `writeln!(w, ...)` with a `String` error mapping.
// Used by this module's `run_info_basic` and `run_info_footer_details`
// paths AND by the `verify` subcommand in `main.rs` (imported via
// `use crate::info::emit;`) so every legend / per-field / banner line
// goes through the same `&mut W: Write` writer and tests can swap in a
// `Vec<u8>` to lock the printed surface.
//
// **Why `$w:expr` and not a free `w` identifier:** `macro_rules!`
// at module scope resolves free identifiers in the macro's
// definition scope, NOT the call site's scope. If the macro body
// just used `w`, it would be looked up in module scope (where no
// `w` exists) and the build would fail with "not found in this
// scope". Passing `w` as the first argument makes the writer
// resolution happen at the call site, where the function's
// `w: &mut W` parameter is in scope.
//
// `pub(crate) use emit;` re-exports the macro so `main.rs` (and any
// other sibling module) can import it with `use crate::info::emit;`.
// **Requires Result-returning caller**: the macro body ends in `?` and
// produces a `String` error, so call sites must be inside `Result`-
// returning functions whose `Err` type accepts `String` (e.g.
// `Result<_, String>` or any type with `From<String>`).
macro_rules! emit {
    ($w:expr, $($args:tt)*) => {
        writeln!($w, $($args)*).map_err(|e| format!("write: {e}"))?
    }
}
pub(crate) use emit;
// Footnote: external consumers import via `use crate::info::emit;` (or
// copy the `macro_rules!` definition locally). Recently renamed from
// `line!` to `emit!` to disambiguate from the compiler-prelude `line!()`
// and to make its `writeln!`-with-`?` shorthand nature visually obvious
// in call sites.

/// Compute the cumulative byte offset of GOP entry `idx` in the current GOP-atomic
/// per-GOP index. Each entry stores the on-disk size of one GOP unit;
/// the absolute offset is `HEADER_SIZE + sum of preceding entry sizes`.
fn gop_offset(entries: &[IndexEntry], idx: usize) -> u64 {
    zmbc_core::header::HEADER_SIZE as u64
        + entries[..idx]
            .iter()
            .map(|e| e.keyframe_block_size as u64)
            .sum::<u64>()
}

// ── Info subcommand ────────────────────────────────────────────────────────

pub(crate) fn run_info(
    path: &str,
    frames: usize,
    select: &str,
    footer_details: bool,
) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    run_info_with_writer(path, frames, select, footer_details, &mut stdout)
}

pub(crate) fn run_info_with_writer<W: Write>(
    path: &str,
    frames: usize,
    select: &str,
    footer_details: bool,
    w: &mut W,
) -> Result<(), String> {
    if footer_details {
        run_info_footer_details(path, frames, select, w)
    } else {
        // Both paths now go through the same `&mut W: Write` surface
        // so the basic path is testable with a `Vec<u8>` writer and
        // mirrors the footer-details dispatch. The basic path emits
        // only its legend/per-field lines through `w`; the
        // `eprintln!` mismatch warning (if any) still goes to stderr
        // and is intentionally not captured by tests.
        run_info_basic(path, w)
    }
}

pub(crate) fn run_info_basic<W: Write>(path: &str, w: &mut W) -> Result<(), String> {
    // `emit!(w, w, ...)` is the module-scope macro; see top of file.

    // Use SeekableZmbcReader so we can get the frame count from the
    // footer index without walking the whole stream. Falls back to
    // the streaming ZmbcReader path when the footer is absent.
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let mut seekable = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;

    let header = seekable.header().clone();

    emit!(w, "Magic:                ZMBC");
    emit!(w, "Version:              {}", zmbc_core::VERSION);
    emit!(
        w,
        "Resolution:           {}x{}",
        header.width,
        header.height
    );
    emit!(
        w,
        "Pixel Format:         {} (0x{:02X}, {} bpp)",
        pixel_format_name(header.pixel_format),
        u8::from(header.pixel_format),
        header.pixel_format.bpp()
    );
    emit!(
        w,
        "Framerate:            {}  ({:.4} Hz, exact rational)",
        header.framerate,
        header.framerate.hz()
    );
    emit!(
        w,
        "Compression:          {} (0x{:02X})",
        compression_name(header.compression),
        u8::from(header.compression)
    );
    match header.audio_codec {
        AudioCodec::None => emit!(w, "Audio:                None (video only)"),
        AudioCodec::Flac => emit!(
            w,
            "Audio:                FLAC — {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample
        ),
        AudioCodec::Pcm => emit!(
            w,
            "Audio:                PCM - {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample,
        ),
        AudioCodec::Opus => emit!(
            w,
            "Audio:                Opus - {} ch, {} Hz",
            header.audio_channels,
            header.audio_sample_rate,
        ),
    }
    emit!(
        w,
        "Flags:                0x{:02X}{}{}",
        header.flags.as_byte(),
        if header.flags.has_footer_index() {
            " (footer index present)"
        } else {
            ""
        },
        if header.display_aspect_ratio == PAR_4_3 {
            " (PAR 4:3)"
        } else {
            ""
        }
    );
    if header.frame_count == 0 {
        emit!(w, "Frame Count:          unknown / streaming");
    } else {
        emit!(w, "Frame Count:          {}", header.frame_count);
    }

    // Use the footer index when present — no need to walk the stream.
    let indexed = seekable.index().map(|idx| idx.len());
    let reported = match indexed {
        Some(n) => {
            // The footer index stores one entry per GOP, not per frame,
            // so `n` is the GOP count. Comparing it directly to the
            // header frame_count is misleading for multi-GOP files.
            n as u64
        }
        None => {
            // No footer index — walk the stream to count frames.
            let mut walked_frames: u64 = 0;
            while seekable
                .next_frame()
                .map_err(|e| format!("read error at frame {walked_frames}: {e}"))?
                .is_some()
            {
                walked_frames += 1;
            }
            if header.frame_count > 0 && header.frame_count as u64 != walked_frames {
                eprintln!(
                    "[zmbc-encoder] warning: header frame_count={} disagrees with walked stream count={}",
                    header.frame_count, walked_frames
                );
            }
            walked_frames
        }
    };
    emit!(w, "Frames seen:          {reported}");

    Ok(())
}

/// Print the parsed footer index and verify the trailer's stream CRC-32C
/// against a fresh header+frame walk. The `--footer-details` path of the
/// `info` subcommand surfaces every reader-reachable artifact (index,
/// keyframes, byte offsets, trailer CRC) for inspector-side validation.
/// The CRC re-derivation re-walks `header || frame_blocks` and compares
/// against the trailer-stored value, so one-shot corruption invisible to
/// the per-frame CRC (or to the header alone) shows up as a clear
/// `[MISMATCH]` line instead of a silent acceptance.
fn run_info_footer_details<W: Write>(
    path: &str,
    frames: usize,
    select: &str,
    w: &mut W,
) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let seekable = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = seekable.header();

    emit!(w, "=== FOOTER INDEX ===");
    emit!(w, "Path:                {path}");

    if !header.flags.has_footer_index() || seekable.index().is_none() {
        emit!(
            w,
            "Footer:              ABSENT (header FLAG_FOOTER_INDEX_PRESENT is clear)"
        );
        emit!(
            w,
            "  Use a freshly written .zmbc or re-run `pack` without `--no-footer-index`."
        );
        emit!(w, "=== END ===");
        return Ok(());
    }

    let index = seekable.index().expect("footer present per check above");
    let trailer = &index.trailer;
    let file_size = seekable.file_size();

    let magic_match = trailer.magic == FOOTER_MAGIC || trailer.magic == FOOTER_MAGIC_ZSTD;
    emit!(
        w,
        "Footer Magic:        {} ({})",
        String::from_utf8_lossy(&trailer.magic),
        if magic_match {
            if trailer.magic == FOOTER_MAGIC_ZSTD {
                "matches FOOTER_MAGIC (zstd-compressed index)"
            } else {
                "matches FOOTER_MAGIC"
            }
        } else {
            "INVALID, expected ZIDX or ZIDZ"
        }
    );
    emit!(w, "Index Array Offset:  {}", trailer.index_start);
    emit!(w, "Total Indexed:       {} entries", index.len());
    emit!(w, "File Size:           {} bytes", file_size);
    emit!(
        w,
        "Stream CRC-32C:      0x{:08X}  (from trailer)",
        trailer.stream_crc32c
    );

    // Verify the trailer's CRC against a fresh header+frame walk. The
    // walk re-reads the file from byte 0 and accumulates CRC-32C over
    // [header || each_frame_block_serialized_bytes] — the same domain
    // the writer used in `FooterIndexTracker`. If the file is intact,
    // these match; if anything in the stream has been silently mutated
    // post-write, they diverge.
    match compute_stream_crc_via_walk(path) {
        Ok(computed) => {
            let matches = computed == trailer.stream_crc32c;
            emit!(
                w,
                "Recomputed CRC-32C:  0x{:08X}  [{}]",
                computed,
                if matches { "matches" } else { "MISMATCH" }
            );
        }
        Err(e) => {
            emit!(w, "Recomputed CRC-32C:  ERROR ({e})");
        }
    }

    // In the post-O.9 per-GOP index every entry corresponds to a keyframe
    // (the first frame of each GOP), so all entries are keyframes.
    let keyframe_indices: Vec<usize> = (0..index.entries.len()).collect();
    emit!(
        w,
        "Keyframe Indices:    {keyframe_indices:?}  ({} total)",
        keyframe_indices.len()
    );

    // Select which GOP entries to display based on -n/--select flags.
    let entries = pick_gop_entries(&index.entries, frames, select);
    emit!(
        w,
        "GOP Offsets (showing {} of {}):",
        entries.len(),
        index.entries.len()
    );
    for (i, entry) in entries.iter() {
        let offset = gop_offset(&index.entries, *i);
        emit!(
            w,
            "  #{i:<3} K   @  {offset}  (size {})",
            entry.keyframe_block_size
        );
    }
    emit!(w, "=== END ===");
    Ok(())
}

/// Select a subset of GOP index entries for display based on `frames` and
/// `select` mode. When `frames == 0`, returns all entries unchanged.
/// Returns `Vec<(original_index, &IndexEntry)>` so the caller can compute
/// byte offsets from the original index.
fn pick_gop_entries<'a>(
    entries: &'a [IndexEntry],
    frames: usize,
    select: &str,
) -> Vec<(usize, &'a IndexEntry)> {
    let total = entries.len();
    if total == 0 || frames == 0 || frames >= total {
        return entries.iter().enumerate().collect();
    }

    let selected_indices: Vec<usize> = match select {
        "largest" => {
            // Pick the `frames` entries with the largest keyframe_block_size.
            let mut indexed: Vec<(usize, &IndexEntry)> = entries.iter().enumerate().collect();
            indexed.sort_by_key(|a| std::cmp::Reverse(a.1.keyframe_block_size));
            indexed.truncate(frames);
            indexed.sort_by_key(|(i, _)| *i);
            indexed.into_iter().map(|(i, _)| i).collect()
        }
        // "spaced" or any other value: pick evenly-spaced entries.
        _ => {
            let step = (total - 1) / frames.max(1);
            (0..frames).map(|i| (i * step).min(total - 1)).collect()
        }
    };

    selected_indices
        .into_iter()
        .map(|i| (i, &entries[i]))
        .collect()
}

pub(crate) fn pixel_format_name(p: PixelFormat) -> &'static str {
    match p {
        PixelFormat::Pal8 => "Pal8",
        PixelFormat::Rgb555 => "RGB555",
        PixelFormat::Rgb565 => "RGB565",
        PixelFormat::Rgb888 => "RGB888",
        PixelFormat::Xrgb8888 => "XRGB8888",
    }
}

pub(crate) fn compression_name(c: CompressionType) -> &'static str {
    match c {
        CompressionType::Zlib => "Zlib",
        CompressionType::Zstd => "Zstd",
    }
}
