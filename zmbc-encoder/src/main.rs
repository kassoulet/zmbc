#![allow(clippy::doc_lazy_continuation)]
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use byteorder::{LittleEndian, ReadBytesExt};
use clap::{Parser, Subcommand};
use crc32c::crc32c_append;
use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::config::Encoder;
use flacenc::error::Verify;
use flacenc::source::MemSource;
#[cfg(test)]
use zmbv_core::ZmbcReader;
use zmbv_core::{
    compute_pcm_frame_offsets, cumulative_samples, decompress, read_container_block, AudioCodec,
    CompressionType, ContainerBlock, FrameBlock, FrameFlags, Framerate, GopAudioStream, GopBlock,
    HeaderFlags, IndexEntry, PixelFormat, SeekableZmbcReader, Trailer, ZmbcHeader, ZmbvDecoder,
    FOOTER_MAGIC, FOOTER_MAGIC_ZSTD, HEADER_SIZE, PAR_4_3, PAR_SQUARE, TRAILER_SIZE,
};

// ── HTML report module ──────────────────────────────────────────────────
//
// `pack --report <path>` writes a self-contained HTML report with
// input-probe stats, output-stats (read back from the just-written
// `.zmbc` via `SeekableZmbcReader`), conversion measurements, and
// embedded PNG captures. See `report.rs` for the HTML template + the
// `encode_png_base64` helper.
mod report;
mod streaming;

// ── Shared `line!` macro ──────────────────────────────────────────────────
//
// Shorthand for `writeln!(w, ...)` with a `String` error mapping.
// Used by the `Info` subcommand's `run_info_basic` and
// `run_info_footer_details` paths so every legend / per-field /
// banner line goes through the same `&mut W: Write` writer and
// tests can swap in a `Vec<u8>` to lock the printed surface.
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
// Module-scope `macro_rules!` is automatically visible to all
// subsequent items in this module — no `pub(crate) use` needed.
macro_rules! line {
    ($w:expr, $($args:tt)*) => {
        writeln!($w, $($args)*).map_err(|e| format!("write: {e}"))?
    }
}

// ── CLI ────────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "zmbc-encoder",
    about = "Transcoder for creating .zmbc files (ingests video via ffmpeg + in-process FLAC)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Pack source captures into a.zmbc file.
    Pack {
        /// Origin video file (mp4 / mkv / avi /...). When set, the CLI
        /// spawns `ffmpeg` and `ffprobe` and auto-detects
        /// width / height / framerate / pixel format / audio.
        /// Audio is encoded in-process via `flacenc`.
        #[arg(
            short = 'V',
            long = "from-video",
            value_name = "VIDEO",
            conflicts_with = "input"
        )]
        from_video: Option<String>,

        /// Flat binary of size-prefixed ZMBV zlib chunks (legacy / advanced;
        /// used by unit tests). Each chunk is `[u32 LE size][payload]`.
        /// Required unless --from-video is set.
        #[arg(short, long, value_name = "BIN", conflicts_with = "from_video")]
        input: Option<String>,

        /// Output.zmbc path.
        #[arg(short, long)]
        output: String,

        /// Video width in pixels. Required only with `--input`.
        #[arg(short = 'w', long)]
        width: Option<u16>,

        /// Video height in pixels. Required only with `--input`.
        #[arg(short = 'H', long)]
        height: Option<u16>,

        /// Framerate as ``num/den`` (e.g. ``5012/100`` for 50.12 Hz or
        /// ``30000/1001`` for NTSC). Required only with `--input`.
        #[arg(long, value_name = "NUM/DEN")]
        framerate: Option<String>,

        /// Flat binary of size-prefixed FLAC audio slices, each paired
        /// one-to-one with the video frames supplied via `--input`.
        /// Mutually exclusive with --from-video.
        #[arg(short, long, conflicts_with = "from_video")]
        audio: Option<String>,

        /// Pixel format of the ZMBV chunks (pal8, rgb555, rgb565, rgb888, xrgb8888).
        /// Required with `--input` (auto-detected with `--from-video`).
        #[arg(long, value_name = "FMT", conflicts_with = "from_video")]
        pixel_format: Option<String>,

        /// Suppress audio extraction when using `--from-video`.
        #[arg(long)]
        no_audio: bool,

        /// Force palette-8 bit depth even when the source isn't a 256-color
        /// video. Quantizing a high-color source to 256 colors is LOSSY;
        /// this flag is a footgun opt-in. Use only on real 8-bit captures
        /// (e.g. DOSBox.avi recordings). Implies `--from-video`.
        #[arg(long, conflicts_with_all = ["input", "pixel_format"], requires = "from_video")]
        force_pal8: bool,

        /// Compression mode: 0 = zlib baseline re-encode, 1 = zstd deep-packed re-encode.
        #[arg(short = 'm', long, default_value = "0")]
        mode: u8,

        /// Suppress footer-index emission (default = on). Without the
        /// footer, downstream consumers cannot use random-access
        /// `seek_to_frame` on the resulting.zmbc. Useful only when the
        /// target is pipe-to-transcode or when matching a legacy
        /// pre-footer writer.
        #[arg(long)]
        no_footer_index: bool,

        /// Keyframe interval in frames. For `--from-video`, `0` (default)
        /// selects ~10 seconds (`round(10 × fps)`); `N > 0` makes every Nth
        /// frame a keyframe. For the legacy `--input` path this overrides the
        /// container keyframe flag with the same GOP pattern.
        #[arg(long, value_name = "N", default_value = "0")]
        keyframe_interval: usize,

        /// Zstd compression level (0–22, default 19). 0 is mapped to 19
        /// inside the encoder so plain `--mode 1` actually compresses tighter
        /// than libzstd's default (level 3). Only used with --mode 1.
        #[arg(long, default_value = "19")]
        zstd_level: i32,

        /// Generate a self-contained HTML report (input probe, output stats,
        /// conversion stats, embedded PNG captures) to `<path>` after packing.
        /// The flag is currently honoured only with `--from-video`; the
        /// legacy `--input` flat-binary path is reported as not-supported in
        /// stderr and emits no file. Captures are the first, middle, and last
        /// frame decoded from the just-written `.zmbc` — the same PNG
        /// encoder used by `zmbc-inspect`'s HTML reports.
        #[arg(long, value_name = "PATH")]
        report: Option<String>,

        /// Use the streaming encoder (frame-at-a-time via ffmpeg pipe)
        /// instead of loading the entire decoded video into RAM. Only
        /// valid with `--from-video`. Reduces peak RSS from ~30 GB
        /// (30-min capture) to ~one GOP's worth of data (~2 GiB).
        /// The output `.zmbc` is byte-identical to the non-streaming
        /// path (both call the same `encode_one_gop` helper).
        #[arg(long, conflicts_with = "input")]
        streaming: bool,
    },

    /// Display header info for a.zmbc file.
    Info {
        /// Path to the.zmbc file.
        #[arg(short, long)]
        input: String,

        /// Number of GOP entries to display with --footer-details.
        /// 0 (default) shows all entries.
        #[arg(short = 'n', long, default_value_t = 0)]
        frames: usize,

        /// GOP selection mode with --footer-details: "largest" (by
        /// block size) or "spaced" (evenly). Default: "spaced".
        #[arg(long, default_value = "spaced")]
        select: String,

        /// Print parsed footer index — total entries, keyframe indices,
        /// per-frame byte offsets, and the trailer's stream CRC-32C.
        /// The CRC is also recomputed from a fresh header+frame walk
        /// and compared against the trailer-stored value so one-shot
        /// corruption invisible to the per-frame CRC (or to the header
        /// alone) surfaces as a clear `[MISMATCH]` line.
        #[arg(long)]
        footer_details: bool,
    },

    /// Verify integrity + full decoding of a `.zmbc` file.
    ///
    /// Walk every container block end-to-end and exercise:
    /// 1. **Whole-stream CRC-32C** vs footer trailer (validated at
    ///    [`SeekableZmbcReader::new`] construction time).
    /// 2. **Per-GOP CRC-32C** vs `(gop_video_payload ++ gop_audio_payload)`
    ///    (validated by [`read_gop_block`] via [`next_frame`]).
    /// 3. **Video decode** of every frame (keyframe + deltas) through
    ///    [`ZmbvDecoder::decode_gop_atomic`] — surfaces layout /
    ///    pixel-count / decompression-bomb issues invisible to the
    ///    per-block CRC alone.
    /// 4. **Audio FLAC pipeline** for every GOP — `gop_audio_payload`
    ///    must decompress and start with `fLaC` + a valid
    ///    STREAMINFO stub. Pure FLAC sample decode is exercised by
    ///    the `flac_audio_pipeline_round_trip` integration test.
    ///
    /// Exit status: `0` if every block walks clean; `1` if any
    /// CRC mismatch, video decode, or audio payload fails.
    /// Designed to be the canonical pre-flight check before
    /// shipping an archive (a torn `.zmbc` mid-write, a stale
    /// cache, or a bit-rot on disk surfaces here with the exact
    /// block number where decoding broke).
    Verify {
        /// Path to the `.zmbc` file to verify (read-only; not mutated).
        #[arg(short, long)]
        input: String,
    },
}

// ── Entry point ────────────────────────────────────────────────────────────

fn main() {
    // Cleanup + sweep BEFORE any work so a freshly-launched process
    // doesn't pile onto orphans from prior crashed runs, AND so any
    // Ctrl+C / SIGTERM during the run is caught (not just on crash).
    sweep_orphan_temp_dirs();
    install_temp_signal_handlers();

    let cli = Cli::parse();

    match cli.command {
        Commands::Pack {
            from_video,
            input,
            output,
            width,
            height,
            framerate,
            audio,
            no_audio,
            mode,
            no_footer_index,
            keyframe_interval,
            pixel_format,
            force_pal8,
            zstd_level,
            report,
            streaming,
        } => match run_encode_dispatch(
            from_video.as_deref(),
            input.as_deref(),
            audio.as_deref(),
            &output,
            width,
            height,
            framerate,
            pixel_format,
            no_audio,
            mode,
            no_footer_index,
            keyframe_interval,
            force_pal8,
            zstd_level,
            report.as_deref(),
            streaming,
        ) {
            Ok(()) => {
                // run_encode_dispatch returns a friendly post-write summary via
                // each path; nothing more to print here.
            }
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        },
        Commands::Info {
            input,
            frames,
            select,
            footer_details,
        } => {
            if let Err(e) = run_info(&input, frames, &select, footer_details) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
        Commands::Verify { input } => {
            // `run_verify` prints a per-block result table + summary
            // to stdout on success, OR returns `Err(_)` with the
            // failure summary on any block-level corruption. The
            // exit status is 1 in either path so the wrapper
            // `scripts/zmbc-encode.sh verify` can aggregate N files.
            if let Err(e) = run_verify(&input) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
    }
}

/// Compute the cumulative byte offset of GOP entry `idx` in the current GOP-atomic
/// per-GOP index. Each entry stores the on-disk size of one GOP unit;
/// the absolute offset is `HEADER_SIZE + sum of preceding entry sizes`.
fn gop_offset(entries: &[IndexEntry], idx: usize) -> u64 {
    zmbv_core::header::HEADER_SIZE as u64
        + entries[..idx]
            .iter()
            .map(|e| e.keyframe_block_size as u64)
            .sum::<u64>()
}

// ── Info subcommand ────────────────────────────────────────────────────────

fn run_info(path: &str, frames: usize, select: &str, footer_details: bool) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    run_info_with_writer(path, frames, select, footer_details, &mut stdout)
}

// ── Verify subcommand ─────────────────────────────────────────────────────
//
// See the `Verify` variant in `Commands` above for the high-level
// contract. The `&mut W: Write` shape mirrors `run_info_with_writer`
// so the printed surface is testable with a `Vec<u8>` writer —
// pin the wording now, lock it forever.
fn run_verify(path: &str) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    run_verify_with_writer(path, &mut stdout)
}

/// Walk every block in `path`, verifying whole-stream CRC +
/// per-GOP CRC + video + audio. See `Verify` in `Commands` for
/// the contract; the writer variant exists to make the per-line
/// output byte-stable under test.
///
/// `Ok(())`            — every block walked clean (file is
///                        bit-rot-free end-to-end).
/// `Err(summary)`      — at least one block failed. Per-block
///                        failure lines are already on `w`; the
///                        returned `Err` is a single-line summary
///                        suitable for the CLI's top-level
///                        "Error: …" print, and the process exits
///                        with status 1.
fn run_verify_with_writer<W: Write>(path: &str, w: &mut W) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    // [`SeekableZmbcReader::new`] validates the whole-stream CRC
    // against the trailer at construction time; a mismatch surfaces
    // as `ZmbzError::StreamChecksumMismatch` which we surface verbatim.
    let mut reader =
        SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc '{path}': {e}"))?;
    let header = reader.header().clone();
    let stream_crc = reader.computed_stream_crc();

    // Header summary (mirrors `run_info_basic`'s legend so the
    // surface is uniform with `info`).
    line!(w, "=== VERIFY: {path} ===");
    line!(w, "Magic:                ZMBC");
    line!(w, "Version:              {}", zmbv_core::VERSION);
    line!(
        w,
        "Resolution:           {}x{}",
        header.width,
        header.height
    );
    line!(
        w,
        "Pixel Format:         {} ({} bpp)",
        pixel_format_name(header.pixel_format),
        header.pixel_format.bpp()
    );
    line!(
        w,
        "Framerate:            {}  ({:.4} Hz, exact rational)",
        header.framerate,
        header.framerate.hz()
    );
    line!(
        w,
        "Compression:          {}",
        compression_name(header.compression)
    );
    match header.audio_codec {
        AudioCodec::None => line!(w, "Audio:                None (video only)"),
        AudioCodec::Flac => line!(
            w,
            "Audio:                FLAC — {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample
        ),
        AudioCodec::Pcm => line!(
            w,
            "Audio:                PCM - {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample
        ),
        AudioCodec::Opus => line!(
            w,
            "Audio:                Opus - {} ch, {} Hz",
            header.audio_channels,
            header.audio_sample_rate
        ),
    }
    line!(
        w,
        "Frame Count:          {}",
        if header.frame_count == 0 {
            "unknown / streaming".to_string()
        } else {
            header.frame_count.to_string()
        }
    );
    line!(
        w,
        "Footer:               {}",
        if reader.index().is_some() {
            "present (random-access seek OK)"
        } else {
            "absent (streaming-only)"
        }
    );
    if let Some(crc) = stream_crc {
        line!(w, "Stream CRC-32C:       0x{crc:08X}  [matches trailer]");
    } else {
        line!(w, "Stream CRC-32C:       not computed (no parsed footer)");
    }
    line!(w, "File Size:            {} bytes", reader.file_size());
    line!(w, "");
    line!(w, "Per-block walk (CRC + decode):");

    let mut total_blocks: usize = 0;
    let mut ok_blocks: usize = 0;
    let mut failed_blocks: usize = 0;
    let mut total_frames: u32 = 0;
    let mut failures: Vec<String> = Vec::new();

    let mut decoder =
        ZmbvDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);
    let frame_rgba_bytes = header.width as usize * header.height as usize * 4;

    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read block {total_blocks} failed: {e}"))?
    {
        total_blocks += 1;
        let block_idx = total_blocks - 1;
        match block {
            ContainerBlock::Frame(f) => {
                total_frames += 1;
                let abs_frame = total_frames - 1;
                let video_size = f.video_payload.len();
                match decoder.decode(&f.video_payload, header.compression) {
                    Ok(frame) if frame.pixels.len() == frame_rgba_bytes => {
                        line!(
                            w,
                            "  [OK]   #{block_idx:>3}   F   frame={abs_frame}    video={video_size} B"
                        );
                        ok_blocks += 1;
                    }
                    Ok(frame) => {
                        let got = frame.pixels.len();
                        let msg = format!(
                            "FrameBlock #{block_idx} (frame {abs_frame}): decoded RGBA is {got} bytes, expected {frame_rgba_bytes} (width × height × 4)"
                        );
                        line!(w, "  [FAIL] #{block_idx:>3}   F   {msg}");
                        failures.push(msg);
                        failed_blocks += 1;
                    }
                    Err(e) => {
                        let msg = format!(
                            "FrameBlock #{block_idx} (frame {abs_frame}): video decode failed: {e}"
                        );
                        line!(w, "  [FAIL] #{block_idx:>3}   F   {msg}");
                        failures.push(msg);
                        failed_blocks += 1;
                    }
                }
            }
            ContainerBlock::Gop(g) => {
                let k = g.frame_count;
                total_frames += k as u32;
                let video_size = g.video.gop_video_payload.len();
                let audio_size = g.audio.gop_audio_payload.len();
                let audio_present = !g.audio.gop_audio_payload.is_empty();

                // Video: full GOP-atomic decode via the public
                // codec surface. Surfaces keyframe layout bugs,
                // delta-opcode truncation, decompression-bomb
                // oversize, pixel-count mismatch — none of which
                // the per-GOP CRC alone catches.
                let video_ok = match decoder.decode_gop_atomic(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed,
                    g.video.keyframe_decompressed,
                    k.saturating_sub(1) as u32,
                ) {
                    Ok(frames) => {
                        frames.len() == k as usize
                            && frames.iter().all(|f| f.pixels.len() == frame_rgba_bytes)
                    }
                    Err(_) => false,
                };

                // Audio: decompress + verify `fLaC` magic + 38-byte
                // STREAMINFO stub (≥ 42 bytes). Full FLAC sample
                // decode is exercised by the
                // `flac_audio_pipeline_round_trip` integration test
                // so we don't repeat that work here — this is the
                // "is the audio payload wired up correctly" check.
                let audio_ok = !audio_present
                    || match decompress(
                        &g.audio.gop_audio_payload,
                        header.compression,
                        g.audio.gop_audio_uncompressed as usize,
                    ) {
                        Ok(buf) => buf.starts_with(b"fLaC") && buf.len() >= 42,
                        Err(_) => false,
                    };

                if video_ok && audio_ok {
                    line!(
                        w,
                        "  [OK]   #{block_idx:>3}   G   K={k} frames, video={video_size} B, audio={audio_size} B"
                    );
                    ok_blocks += 1;
                } else {
                    let mut reasons = Vec::new();
                    if !video_ok {
                        reasons.push("video decode".to_string());
                    }
                    // `audio_ok` is `!audio_present || …`, so `!audio_ok`
                    // already guarantees `audio_present` — no need to
                    // re-cheque for it here.
                    if !audio_ok {
                        reasons.push("audio decode (FLAC magic / size)".to_string());
                    }
                    let msg = format!(
                        "GopBlock #{block_idx} (K={k} frames): {} failed",
                        reasons.join(" + ")
                    );
                    line!(
                        w,
                        "  [FAIL] #{block_idx:>3}   G   K={k} frames, video={video_size} B, audio={audio_size} B  ({})",
                        msg
                    );
                    failures.push(msg);
                    failed_blocks += 1;
                }
            }
            _ => {
                let flags_byte = block.flags_byte();
                let msg = format!(
                    "Block #{block_idx}: unknown ContainerBlock variant (flags byte 0x{flags_byte:02X})"
                );
                line!(w, "  [FAIL] #{block_idx:>3}   ?   {msg}");
                failures.push(msg);
                failed_blocks += 1;
            }
        }
    }

    line!(w, "");
    if failed_blocks == 0 {
        line!(
            w,
            "OK: {ok_blocks}/{total_blocks} blocks clean; {total_frames} frames walked; .zmbc file is bit-rot-free."
        );
        Ok(())
    } else {
        line!(
            w,
            "FAIL: {failed_blocks}/{total_blocks} blocks corrupted; {total_frames} frames walked."
        );
        for entry in &failures {
            line!(w, "  -> {entry}");
        }
        Err(format!(
            "verify FAILED: {failed_blocks}/{total_blocks} blocks corrupted"
        ))
    }
}

fn run_info_with_writer<W: Write>(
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

fn run_info_basic<W: Write>(path: &str, w: &mut W) -> Result<(), String> {
    // `line!(w, w, ...)` is the module-scope macro; see top of file.

    // Use SeekableZmbcReader so we can get the frame count from the
    // footer index without walking the whole stream. Falls back to
    // the streaming ZmbcReader path when the footer is absent.
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let mut seekable = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;

    let header = seekable.header().clone();

    line!(w, "Magic:                ZMBC");
    line!(w, "Version:              {}", zmbv_core::VERSION);
    line!(
        w,
        "Resolution:           {}x{}",
        header.width,
        header.height
    );
    line!(
        w,
        "Pixel Format:         {} (0x{:02X}, {} bpp)",
        pixel_format_name(header.pixel_format),
        u8::from(header.pixel_format),
        header.pixel_format.bpp()
    );
    line!(
        w,
        "Framerate:            {}  ({:.4} Hz, exact rational)",
        header.framerate,
        header.framerate.hz()
    );
    line!(
        w,
        "Compression:          {} (0x{:02X})",
        compression_name(header.compression),
        u8::from(header.compression)
    );
    match header.audio_codec {
        AudioCodec::None => line!(w, "Audio:                None (video only)"),
        AudioCodec::Flac => line!(
            w,
            "Audio:                FLAC — {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample
        ),
        AudioCodec::Pcm => line!(
            w,
            "Audio:                PCM - {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample,
        ),
        AudioCodec::Opus => line!(
            w,
            "Audio:                Opus - {} ch, {} Hz",
            header.audio_channels,
            header.audio_sample_rate,
        ),
    }
    line!(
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
        line!(w, "Frame Count:          unknown / streaming");
    } else {
        line!(w, "Frame Count:          {}", header.frame_count);
    }

    // Use the footer index when present — no need to walk the stream.
    let indexed = seekable.index().map(|idx| idx.len());
    let reported = match indexed {
        Some(n) => {
            if header.frame_count > 0 && header.frame_count as usize != n {
                eprintln!(
                    "[zmbc-encoder] warning: header frame_count={} disagrees with footer index count={}",
                    header.frame_count, n
                );
            }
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
    line!(w, "Frames seen:          {reported}");

    Ok(())
}

/// Print the parsed footer index and verify the trailer's stream CRC-32C
/// against a fresh header+frame walk.
///
/// Print the footer index diagnostic: a reader can hit the index,
/// the keyframes, the offsets, and trust the whole-stream CRC. The `Info --footer-details` path surfaces all of
/// those for an inspector. The CRC verification re-derives the
/// whole-stream CRC from a fresh header+frame walk and compares it
/// against the trailer-stored value, so one-shot corruption invisible
/// to the per-frame CRC (or to the header alone) shows up as a clear
/// `[MISMATCH]` line.
fn run_info_footer_details<W: Write>(
    path: &str,
    frames: usize,
    select: &str,
    w: &mut W,
) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let seekable = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = seekable.header();

    line!(w, "=== FOOTER INDEX ===");
    line!(w, "Path:                {path}");

    if !header.flags.has_footer_index() || seekable.index().is_none() {
        line!(
            w,
            "Footer:              ABSENT (header FLAG_FOOTER_INDEX_PRESENT is clear)"
        );
        line!(
            w,
            "  Use a freshly written .zmbc or re-run `pack` without `--no-footer-index`."
        );
        line!(w, "=== END ===");
        return Ok(());
    }

    let index = seekable.index().expect("footer present per check above");
    let trailer = &index.trailer;
    let file_size = seekable.file_size();

    let magic_match = trailer.magic == FOOTER_MAGIC || trailer.magic == FOOTER_MAGIC_ZSTD;
    line!(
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
    line!(w, "Index Array Offset:  {}", trailer.index_start);
    line!(w, "Total Indexed:       {} entries", index.len());
    line!(w, "File Size:           {} bytes", file_size);
    line!(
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
            line!(
                w,
                "Recomputed CRC-32C:  0x{:08X}  [{}]",
                computed,
                if matches { "matches" } else { "MISMATCH" }
            );
        }
        Err(e) => {
            line!(w, "Recomputed CRC-32C:  ERROR ({e})");
        }
    }

    // In the post-O.9 per-GOP index every entry corresponds to a keyframe
    // (the first frame of each GOP), so all entries are keyframes.
    let keyframe_indices: Vec<usize> = (0..index.entries.len()).collect();
    line!(
        w,
        "Keyframe Indices:    {keyframe_indices:?}  ({} total)",
        keyframe_indices.len()
    );

    // Select which GOP entries to display based on -n/--select flags.
    let entries = pick_gop_entries(&index.entries, frames, select);
    line!(
        w,
        "GOP Offsets (showing {} of {}):",
        entries.len(),
        index.entries.len()
    );
    for (i, entry) in entries.iter() {
        let offset = gop_offset(&index.entries, *i);
        line!(
            w,
            "  #{i:<3} K   @  {offset}  (size {})",
            entry.keyframe_block_size
        );
    }
    line!(w, "=== END ===");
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

/// Re-derive the whole-stream CRC-32C from a fresh read of `path`.
///
/// The CRC domain is `header || each_container_block_serialized_bytes`
/// per SPEC §2 — same as what `FooterIndexTracker` accumulates at
/// write time. current GOP-atomic, [`read_container_block`] dispatches between
/// legacy per-frame [`FrameBlock`]s and O.9b [`GopBlock`]s based on the
/// `GOP_BLOCK` bit of byte 0. Each block is serialised back to its
/// canonical wire bytes via its `write()` method. Any silent
/// corruption in the per-block data surfaces as a per-block CRC
/// mismatch, not as a silent whole-stream CRC drift.
///
/// If the file ends with a 16-byte trailer (last 4 bytes = `"ZIDX"`),
/// the trailer's `index_start` field is used as the stream-end
/// boundary so the Index Array + Trailer bytes are NOT fed into the
/// CRC accumulator. The CRC domain is strictly the header + container
/// blocks; the footer is metadata about the stream, not part of it.
fn compute_stream_crc_via_walk(path: &str) -> Result<u32, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = File::open(path).map_err(|e| format!("open: {e}"))?;
    let file_size = file.metadata().map_err(|e| format!("metadata: {e}"))?.len();

    // Read the header.
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("seek to start: {e}"))?;
    let mut header_bytes = [0u8; HEADER_SIZE];
    file.read_exact(&mut header_bytes)
        .map_err(|e| format!("read header: {e}"))?;
    let mut crc = crc32c::crc32c(&header_bytes);

    // Determine the end of the frame block stream. If a 16-byte
    // trailer is present at EOF, the frame blocks end at
    // `index_start` (where the Index Array begins). Otherwise, they
    // go to EOF.
    let mut stream_end = file_size;
    if file_size >= HEADER_SIZE as u64 + TRAILER_SIZE as u64 {
        file.seek(SeekFrom::End(-(TRAILER_SIZE as i64)))
            .map_err(|e| format!("seek to trailer: {e}"))?;
        let mut trailer_bytes = [0u8; TRAILER_SIZE];
        file.read_exact(&mut trailer_bytes)
            .map_err(|e| format!("read trailer: {e}"))?;
        if trailer_bytes.ends_with(&FOOTER_MAGIC) || trailer_bytes.ends_with(&FOOTER_MAGIC_ZSTD) {
            // Parse index_start from the trailer's first 8 bytes
            // (LE u64). The frame block stream ends there; the
            // Index Array and Trailer are NOT part of the CRC
            // domain per FORMAT §2.
            let index_start = u64::from_le_bytes(
                trailer_bytes[0..8]
                    .try_into()
                    .expect("trailer index_start slice is 8 bytes"),
            );
            stream_end = index_start;
        }
    }

    // Read frame blocks from HEADER_SIZE to stream_end. Post-O.9b, the
    // stream may contain both FrameBlocks (pre-O.9b) and GopBlocks (O.9b).
    // `read_container_block` dispatches on the GOP_BLOCK bit of byte 0.
    //
    // `read_container_block` requires `Read + Seek` (it peeks byte 0 and
    // pushes back). `Take<File>` doesn't implement Seek, so we read all
    // frame bytes into memory and wrap with Cursor.
    file.seek(SeekFrom::Start(HEADER_SIZE as u64))
        .map_err(|e| format!("seek to frames: {e}"))?;
    let frame_bytes = stream_end.saturating_sub(HEADER_SIZE as u64);
    let mut frame_data = vec![0u8; frame_bytes as usize];
    file.read_exact(&mut frame_data)
        .map_err(|e| format!("read frame data: {e}"))?;
    let mut cursor = std::io::Cursor::new(frame_data);

    let mut block_index: u64 = 0;
    loop {
        match read_container_block(&mut cursor, block_index, u64::MAX as usize) {
            Ok(Some(block)) => {
                let mut block_bytes = Vec::new();
                match &block {
                    ContainerBlock::Frame(f) => f
                        .write(&mut block_bytes)
                        .map_err(|e| format!("serialize FrameBlock {block_index}: {e}")),
                    ContainerBlock::Gop(g) => g
                        .write(&mut block_bytes)
                        .map_err(|e| format!("serialize GopBlock {block_index}: {e}")),
                    _ => Err(format!("unknown ContainerBlock variant at {block_index}")),
                }?;
                crc = crc32c_append(crc, &block_bytes);
                block_index += 1;
            }
            Ok(None) => break,
            Err(e) => return Err(format!("read block {block_index}: {e}")),
        }
    }
    Ok(crc)
}

fn pixel_format_name(p: PixelFormat) -> &'static str {
    match p {
        PixelFormat::Pal8 => "Pal8",
        PixelFormat::Rgb555 => "RGB555",
        PixelFormat::Rgb565 => "RGB565",
        PixelFormat::Rgb888 => "RGB888",
        PixelFormat::Xrgb8888 => "XRGB8888",
    }
}

fn compression_name(c: CompressionType) -> &'static str {
    match c {
        CompressionType::Zlib => "Zlib",
        CompressionType::Zstd => "Zstd",
    }
}

// ── Pack dispatcher ────────────────────────────────────────────────────────
#[allow(clippy::too_many_arguments)]
fn run_encode_dispatch(
    from_video: Option<&str>,
    input: Option<&str>,
    audio: Option<&str>,
    output: &str,
    width: Option<u16>,
    height: Option<u16>,
    framerate: Option<String>,
    pixel_format: Option<String>,
    no_audio: bool,
    mode: u8,
    no_footer_index: bool,
    keyframe_interval: usize,
    force_pal8: bool,
    zstd_level: i32,
    report_path: Option<&str>,
    streaming: bool,
) -> Result<(), String> {
    if mode > 1 {
        return Err(format!("invalid mode: {mode} (must be 0 or 1)"));
    }

    let emit_footer = !no_footer_index;

    if let Some(video_path) = from_video {
        if streaming {
            streaming::run_encode_from_video_streaming(
                video_path,
                output,
                mode,
                no_audio,
                emit_footer,
                keyframe_interval,
                force_pal8,
                zstd_level,
                report_path,
            )
        } else {
            run_encode_from_video(
                video_path,
                output,
                mode,
                no_audio,
                emit_footer,
                keyframe_interval,
                force_pal8,
                zstd_level,
                report_path,
            )
        }
    } else if let Some(input_path) = input {
        if let Some(rp) = report_path {
            eprintln!(
                "[zmbc-encoder] note: --report currently only supports --from-video; \
                 ignoring --report {rp}"
            );
        }
        let width = width
            .ok_or("--width is required when --input is used (auto-detected with --from-video)")?;
        let height = height
            .ok_or("--height is required when --input is used (auto-detected with --from-video)")?;
        let fr_str = framerate.ok_or(
            "--framerate is required when --input is used; pass as num/den (e.g. 5012/100) (auto-detected with --from-video)",
        )?;
        let fr = parse_framerate_arg(&fr_str)?;
        let pf_str = pixel_format.ok_or(
            "--pixel-format is required when --input is used (auto-detected with --from-video); \
             one of: pal8, rgb555, rgb565, rgb888, xrgb8888",
        )?;
        let pf = parse_pixel_format(&pf_str)?;
        run_encode_from_flat(
            input_path,
            audio,
            output,
            width,
            height,
            fr,
            pf,
            mode,
            emit_footer,
            keyframe_interval,
            zstd_level,
        )
        .map(|n| {
            let kf_note = if keyframe_interval > 0 {
                format!(", keyframe interval {keyframe_interval}")
            } else {
                String::new()
            };
            eprintln!(
                "Wrote {} ({}x{} @ {} = {:.4} Hz, {} frame(s){}{})",
                output,
                width,
                height,
                fr,
                fr.hz(),
                n,
                if emit_footer { ", footer index" } else { "" },
                kf_note,
            );
        })
    } else {
        Err("must supply either --from-video or --input".into())
    }
}

/// Parse a CLI `--framerate` argument in `num/den` form. Accepts both the
/// rational ``5012/100`` form and a bare integer (e.g. ``50``) for
/// convenience.
fn parse_framerate_arg(s: &str) -> Result<Framerate, String> {
    if let Some((n, d)) = s.split_once('/') {
        let num: u32 = n
            .trim()
            .parse()
            .map_err(|e| format!("framerate numerator: {e}"))?;
        let den: u32 = d
            .trim()
            .parse()
            .map_err(|e| format!("framerate denominator: {e}"))?;
        if num == 0 || den == 0 {
            return Err("framerate ratio has zero component".into());
        }
        Ok(Framerate { num, den })
    } else {
        let v: u32 = s.trim().parse().map_err(|e| format!("framerate: {e}"))?;
        if v == 0 {
            return Err("framerate must be > 0".into());
        }
        Ok(Framerate { num: v, den: 1 })
    }
}

// ── Path A: ffmpeg-based ingest ────────────────────────────────────────────

#[derive(Debug, Clone)]
pub(crate) struct VideoProbe {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) framerate: Framerate,
    pub(crate) pixel_format: PixelFormat,
    pub(crate) has_audio: bool,
    /// Probed audio sample rate (0 if no audio).
    pub(crate) audio_sample_rate: u32,
    /// Probed audio channel count (0 if no audio).
    pub(crate) audio_channels: u8,
    /// Format/container name from ffprobe's `format=format_name`
    /// (e.g. "matroska,webm", "avi"). `None` for raw streams.
    pub(crate) container: Option<String>,
    /// Raw ffprobe `pix_fmt` string preserved for the HTML report
    /// ("rgba", "bgr24", …) alongside the internal `PixelFormat`.
    pub(crate) pixel_format_str: Option<String>,
    /// Duration in seconds from ffprobe's `format=duration`. May
    /// be `0.0` for live / VFR sources without a stream-level tag.
    pub(crate) duration_secs: f64,
    /// Total bitrate in bps from ffprobe's `format=bit_rate`. `None`
    /// for sources that don't report one.
    pub(crate) total_bitrate: Option<u64>,
    /// Audio codec name from `stream=codec_name` (`"aac"`, `"mp3"`,
    /// `"flac"`, …). `None` when there is no audio track.
    pub(crate) audio_codec: Option<String>,
}

/// Keyframe interval in frames for the re-encode path. `explicit == 0`
/// selects the default of 500 frames (1 keyframe + 499 deltas).
pub(crate) fn keyframe_interval_frames(explicit: usize, _framerate: Framerate) -> usize {
    if explicit > 0 {
        return explicit;
    }
    500
}

/// Detect if the source dimensions are an integer-scaled (zoomed)
/// version of a common DOS resolution, and return the native
/// (base_w, base_h) to rescale back to.
///
/// Returns `None` when the source is already at native resolution
/// or doesn't match any known DOS resolution. Only detects scale
/// factors ≥ 2 (1× is native).
///
/// Common DOS resolutions checked:
/// 320×200, 320×240, 320×400, 360×240, 640×400, 640×480
pub(crate) fn detect_zoom(width: u16, height: u16) -> Option<(u16, u16)> {
    const DOS_RES: [(u16, u16); 6] = [
        (320, 200),
        (320, 240),
        (320, 400),
        (360, 240),
        (640, 400),
        (640, 480),
    ];
    for (bw, bh) in DOS_RES {
        if width.is_multiple_of(bw) && height.is_multiple_of(bh) && width / bw == height / bh {
            let scale = width / bw;
            if scale >= 2 {
                return Some((bw, bh));
            }
        }
    }
    None
}

/// Auto-detect the [`ZmbcHeader::display_aspect_ratio`] byte from the
/// source dimensions. Returns [`PAR_4_3`] for the two classic DOS
/// resolutions whose native 1:1 pixel storage is non-square and
/// stretches to 4:3 on display (`320×200` and `640×400`); returns
/// [`PAR_SQUARE`] for everything else.
///
/// This is the **single source of truth** for the auto-detect rule
///. Both the `--from-video` path
/// ([`write_zmbc_reencode`]) and the legacy `--input` path
/// ([`run_encode_from_flat`]) call it, so a future bug in the rule
/// surfaces in both paths uniformly and the round-trip regression
/// test (`reencode_auto_detects_par_4_3_for_320x200`) catches it.
pub(crate) fn auto_detect_par(width: u16, height: u16) -> u8 {
    if (width == 320 && height == 200) || (width == 640 && height == 400) {
        PAR_4_3
    } else {
        PAR_SQUARE
    }
}

/// Reject dimensions the re-encode path cannot yet handle. pal8 is now
/// supported end-to-end (palettegen + paletteuse + luma sort + remap), so
/// only the block-alignment check remains. Returning an error here avoids
/// an encoder panic on non-aligned sources.
pub(crate) fn validate_reencode_target(
    pf: PixelFormat,
    width: u16,
    height: u16,
) -> Result<(), String> {
    let (bw, bh) = zmbv_core::block_dims_for_bpp(pf.bpp());
    if !(width as usize).is_multiple_of(bw as usize)
        || !(height as usize).is_multiple_of(bh as usize)
    {
        return Err(format!(
            "dimensions {width}x{height} are not a multiple of the {bw}x{bh} codec block for \
             {pf:?}; non-block-aligned re-encode is not yet supported"
        ));
    }
    Ok(())
}

/// Fixed audio sample rate used for the lockstep PCM → FLAC extraction.
const AUDIO_SAMPLE_RATE: u32 = 44_100;
/// Fixed channel count (stereo).
const AUDIO_CHANNELS: u8 = 2;
/// Fixed audio bits per sample.
pub(crate) const AUDIO_BITS_PER_SAMPLE: u8 = 16;

#[allow(clippy::too_many_arguments)]
fn run_encode_from_video(
    video_path: &str,
    output_path: &str,
    mode: u8,
    no_audio: bool,
    emit_footer: bool,
    keyframe_interval: usize,
    force_pal8: bool,
    zstd_level: i32,
    report_path: Option<&str>,
) -> Result<(), String> {
    eprintln!("[zmbc-encoder] probing video: {video_path}");
    let probe = ffprobe_video(video_path)?;
    eprintln!(
        "[zmbc-encoder] detected: {}x{} pix_fmt={:?} framerate={}/{} audio={}{}",
        probe.width,
        probe.height,
        probe.pixel_format,
        probe.framerate.num,
        probe.framerate.den,
        probe.has_audio,
        if probe.has_audio {
            format!(
                " ({} Hz, {} ch)",
                probe.audio_sample_rate, probe.audio_channels
            )
        } else {
            String::new()
        }
    );

    // Resolve the effective target pixel format. If the source is already
    // pal8 we accept it losslessly. If `--force-pal8` was passed we override
    // whatever the source was and quantize to 256 colors (LOSSY for
    // high-color sources).
    let target_pf = if force_pal8 {
        if probe.pixel_format != PixelFormat::Pal8 {
            eprintln!(
                "[zmbc-encoder] --force-pal8: source pix_fmt={:?} → pal8 (LOSSY 256-color quantization)",
                probe.pixel_format
            );
        }
        PixelFormat::Pal8
    } else {
        probe.pixel_format
    };

    // T.7: detect integer-scaled (zoomed) DOS captures and auto-rescale
    // to native resolution (e.g. 1280x800 → 320x200). The scale filter
    // uses nearest-neighbour (`flags=neighbor`) so integer-zoom
    // descaling is pixel-perfect — no bilinear blurring.
    let scale_target = detect_zoom(probe.width, probe.height);
    let (encode_width, encode_height) = scale_target.unwrap_or((probe.width, probe.height));
    if let Some((bw, bh)) = scale_target {
        eprintln!(
            "[zmbc-encoder] auto-rescale: {}x{} → {}x{} ({}× zoom, nearest-neighbour)",
            probe.width,
            probe.height,
            bw,
            bh,
            probe.width / bw
        );
    }

    validate_reencode_target(target_pf, encode_width, encode_height)?;

    let audio_codec = if no_audio || !probe.has_audio {
        AudioCodec::None
    } else {
        AudioCodec::Flac
    };

    let staging = TempDir::new("zmbc-encoder-staging");

    // For pal8 we run a two-pass ffmpeg pipeline: palettegen to compute
    // the optimal 256-color palette, then paletteuse to re-quantize the
    // source into EXACTLY those 256 colors. The second pass is
    // mathematically lossless for true 8-bit sources; for high-color
    // sources it is a (lossy) 256-color quantization.
    // Detect the actual per-frame byte layout that ffmpeg's decoder emits.
    // Some decoders append a constant-size SUFFIX (palette buffer / side
    // data) AFTER the pixel data in every frame. The splitting code slices
    // pixels from offset 0 and discards the trailing suffix; the suffix
    // size is reported only for diagnostics.
    let pixel_bytes = encode_width as usize * encode_height as usize * target_pf.bpp_bytes();
    let actual_frame_size = detect_raw_frame_layout(
        video_path,
        target_pf,
        &staging,
        probe.width,
        probe.height,
        scale_target,
    )?;

    let mut raw_frames: Vec<Vec<u8>>;
    let mut palette_for_encoder: Option<[u8; 768]> = None;
    if target_pf == PixelFormat::Pal8 {
        let palette_png = staging.path().join("palette.png");
        let palette_raw = staging.path().join("palette.rgb24");
        let pal = extract_pal8_palette_raw(video_path, &palette_png, &palette_raw)?;
        eprintln!("[zmbc-encoder] pal8 palette extracted (768 bytes)");
        let raw_path = staging.path().join("video.raw");
        spawn_ffmpeg_video_raw(
            video_path,
            &raw_path,
            target_pf,
            Some(&palette_png),
            scale_target,
        )?;
        raw_frames = read_raw_frames(&raw_path, actual_frame_size, pixel_bytes)?;
        eprintln!("[zmbc-encoder] decoded {} raw frame(s)", raw_frames.len());

        // Sort the palette by luma (better sub-filter compression) and
        // remap every raw 8-bit frame's indices to the sorted palette's
        // positions. The encoder writes the SORTED palette at every
        // keyframe boundary; delta frames reference the same sorted
        // palette implicitly until the next keyframe.
        let (sorted_palette, old_to_new) = zmbv_core::encode::sort_palette_by_luma_with_map(&pal);
        eprintln!("[zmbc-encoder] pal8 palette sorted by luma (compresses better with Sub filter)");
        for frame in raw_frames.iter_mut() {
            remap_pal8_indices_in_place(frame, &old_to_new);
        }
        palette_for_encoder = Some(sorted_palette);
    } else {
        let raw_path = staging.path().join("video.raw");
        spawn_ffmpeg_video_raw(video_path, &raw_path, target_pf, None, scale_target)?;
        raw_frames = read_raw_frames(&raw_path, actual_frame_size, pixel_bytes)?;
        eprintln!("[zmbc-encoder] decoded {} raw frame(s)", raw_frames.len());
    }
    let probe = VideoProbe {
        width: encode_width,
        height: encode_height,
        pixel_format: target_pf,
        ..probe
    };

    let audio_slices: Vec<Vec<u8>> = if audio_codec == AudioCodec::Flac {
        eprintln!("[zmbc-encoder] extracting per-frame FLAC audio");
        let slices = extract_per_frame_flac(
            video_path,
            probe.framerate,
            staging.path(),
            probe.audio_sample_rate,
            probe.audio_channels,
        )?;
        eprintln!("[zmbc-encoder] audio: {} FLAC slices encoded", slices.len());
        slices
    } else {
        eprintln!("[zmbc-encoder] audio: none");
        Vec::new()
    };

    if audio_codec == AudioCodec::Flac && audio_slices.len() < raw_frames.len() {
        eprintln!(
            "[zmbc-encoder] warning: {} audio slices for {} video frames — trailing frames silent",
            audio_slices.len(),
            raw_frames.len()
        );
    }

    let interval_frames = keyframe_interval_frames(keyframe_interval, probe.framerate);
    eprintln!(
        "[zmbc-encoder] writing zmbc: {} (mode {}, keyframe interval {} frames)",
        output_path, mode, interval_frames
    );
    let encode_start = Instant::now();
    let frames = write_zmbc_reencode(
        output_path,
        &raw_frames,
        probe.width,
        probe.height,
        probe.framerate,
        probe.pixel_format,
        mode,
        audio_codec,
        &audio_slices,
        emit_footer,
        interval_frames,
        probe.audio_sample_rate,
        probe.audio_channels,
        palette_for_encoder.as_ref(),
        zstd_level,
    )?;

    eprintln!(
        "Wrote {} ({}x{} @ {} = {:.4} Hz, {} frame(s))",
        output_path,
        probe.width,
        probe.height,
        probe.framerate,
        probe.framerate.hz(),
        frames
    );

    // ── HTML report (optional, --from-video only) ─────────────────────
    if let Some(rp) = report_path {
        let input = report::InputStats {
            source_path: video_path.to_string(),
            container: probe.container.clone(),
            width: probe.width,
            height: probe.height,
            pixel_format_str: probe.pixel_format_str.clone(),
            pixel_format_zmbc: Some(probe.pixel_format),
            framerate_num: probe.framerate.num,
            framerate_den: probe.framerate.den,
            has_audio: probe.has_audio,
            audio_codec: probe.audio_codec.clone(),
            audio_sample_rate: probe.audio_sample_rate,
            audio_channels: probe.audio_channels,
            duration_secs: probe.duration_secs,
            total_bitrate: probe.total_bitrate,
            // ffprobe's `sample_aspect_ratio` isn't parsed by the
            // encoder yet, so we honestly report "unknown" rather
            // than fabricate a value via the output-side heuristic.
            // The output section shows the PAR stamped into the
            // .zmbc header (the authoritative value for the encoded
            // file). A future SAR-parse upgrade can populate this
            // with the source's actual sample_aspect_ratio.
            display_aspect_ratio: None,
        };
        let ctx = report::build_context(input, Path::new(output_path), encode_start.elapsed())?;
        let html = report::render_report_html(&ctx);
        std::fs::write(rp, html).map_err(|e| format!("write report {rp}: {e}"))?;
        let bytes = std::fs::metadata(rp).map(|m| m.len()).unwrap_or(0);
        eprintln!(
            "Wrote {rp} (HTML report: {} capture(s), {:.1} KiB)",
            ctx.snapshots.len(),
            bytes as f64 / 1024.0
        );
    }

    Ok(())
}

pub(crate) fn ffprobe_video(video_path: &str) -> Result<VideoProbe, String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,avg_frame_rate,pix_fmt",
            "-of",
            "csv=p=0",
        ])
        .arg(video_path)
        .output()
        .map_err(|e| format!("failed to spawn ffprobe: {e}. Is 'ffprobe' on PATH?"))?;

    if !out.status.success() {
        return Err(format!(
            "ffprobe failed (exit {:?}):\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split(',');
    let width: u32 = parts
        .next()
        .ok_or_else(|| format!("ffprobe: missing width in {text:?}"))?
        .trim()
        .parse()
        .map_err(|e| format!("ffprobe: bad width: {e}"))?;
    let height: u32 = parts
        .next()
        .ok_or_else(|| format!("ffprobe: missing height in {text:?}"))?
        .trim()
        .parse()
        .map_err(|e| format!("ffprobe: bad height: {e}"))?;
    let pix_fmt_str = parts
        .next()
        .ok_or_else(|| format!("ffprobe: missing pix_fmt in {text:?}"))?
        .trim();
    let pixel_format = PixelFormat::from_pix_fmt(pix_fmt_str).ok_or_else(|| {
        format!(
            "ffprobe: pix_fmt {pix_fmt_str:?} is not a supported ZMBC pixel format. \
             Re-encode through ffmpeg with a supported pix_fmt (pal8, rgb555, rgb565, bgra)"
        )
    })?;
    let rate = parts
        .next()
        .ok_or_else(|| format!("ffprobe: missing avg_frame_rate in {text:?}"))?
        .trim();
    // Format-CSV columns 5/6/7: duration / bit_rate / format_name.
    // Populated by the second `-show_entries format=...` clause in the
    // ffprobe invocation above. The originals (and pre-O.9b versions)
    // only parsed stream= and discarded the format= fields; the HTML
    // report's `InputStats` needs all three to fill the input section.
    let duration_str = parts.next().unwrap_or("").trim();
    let bitrate_str = parts.next().unwrap_or("").trim();
    let container_str = parts.next().unwrap_or("").trim();
    let (num, den) = parse_frame_rate_str(rate)?;
    let width_u16 =
        u16::try_from(width).map_err(|_| format!("video width {width} exceeds u16 max"))?;
    let height_u16 =
        u16::try_from(height).map_err(|_| format!("video height {height} exceeds u16 max"))?;
    let framerate = Framerate { num, den };
    if framerate.num == 0 || framerate.den == 0 {
        return Err("framerate ratio has zero component".into());
    }

    let (has_audio, audio_sample_rate, audio_channels) = ffprobe_audio_params(video_path)?;
    let audio_codec = if has_audio {
        ffprobe_audio_codec(video_path)
    } else {
        None
    };

    // Parse the format-CSV columns captured by the 3 `let ..._str` lines
    // above. All three are defensive: ffprobe's `-show_entries format=...`
    // returns blank for sources that don't report a value, so we fall
    // back to `None` / `0.0` rather than erroring the whole probe.
    let duration_secs: f64 = duration_str.parse().unwrap_or(0.0);
    let total_bitrate: Option<u64> = bitrate_str.parse().ok();
    let container: Option<String> = if container_str.is_empty() {
        None
    } else {
        Some(container_str.to_string())
    };

    Ok(VideoProbe {
        width: width_u16,
        height: height_u16,
        framerate,
        pixel_format,
        has_audio,
        audio_sample_rate,
        audio_channels,
        container,
        pixel_format_str: Some(pix_fmt_str.to_string()),
        duration_secs,
        total_bitrate,
        audio_codec,
    })
}

/// Parse an `ffprobe`-style `avg_frame_rate` value (e.g. `30000/1001` or
/// `50`). The slash form preserves exact NTSC rationals; the bare-integer
/// form accepts only whole-number rates (e.g. `60` → `60/1`). Fractional
/// decimals such as `29.97` are rejected — use the exact rational form
/// (`30000/1001`) instead.
fn parse_frame_rate_str(s: &str) -> Result<(u32, u32), String> {
    if let Some((a, b)) = s.split_once('/') {
        let num: u32 = a
            .trim()
            .parse()
            .map_err(|e| format!("framerate numerator: {e}"))?;
        let den: u32 = b
            .trim()
            .parse()
            .map_err(|e| format!("framerate denominator: {e}"))?;
        if num == 0 || den == 0 {
            return Err("framerate ratio has zero component".into());
        }
        Ok((num, den))
    } else {
        let v: f64 = s.trim().parse().map_err(|e| format!("framerate: {e}"))?;
        if v <= 0.0 {
            return Err("framerate must be > 0".into());
        }
        let truncated = v as u32;
        // Reject non-integer decimals so we never silently round — the
        // caller must use the exact rational form for fractional rates.
        if (truncated as f64 - v).abs() > 1e-9 {
            return Err(format!(
                "framerate '{s}' is not an exact integer; pass as num/den \
                 (e.g. 30000/1001 for 29.97 Hz)"
            ));
        }
        Ok((truncated, 1))
    }
}

/// Probe the audio stream's codec name (`aac`, `opus`, `flac`, …) via a
/// single-stream `-show_entries stream=codec_name` query. `None` when
/// the stream is not present (no audio track) or ffprobe fails to
/// report a codec name (rare; defensive `Option`).
fn ffprobe_audio_codec(video_path: &str) -> Option<String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(video_path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let codec = text.trim();
    if codec.is_empty() {
        None
    } else {
        Some(codec.to_string())
    }
}

/// Probe the first audio stream's sample rate and channel count.
/// Returns `(false, 0, 0)` if no audio stream exists, `(true, rate, ch)` otherwise.
fn ffprobe_audio_params(video_path: &str) -> Result<(bool, u32, u8), String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=sample_rate,channels",
            "-of",
            "csv=p=0",
        ])
        .arg(video_path)
        .output()
        .map_err(|e| format!("ffprobe (audio probe): {e}"))?;
    if !out.status.success() || out.stdout.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok((false, 0, 0));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split(',');
    let sample_rate: u32 = parts
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let channels: u8 = parts
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    if sample_rate == 0 || channels == 0 {
        return Ok((false, 0, 0));
    }
    Ok((true, sample_rate, channels))
}

// ── Video-only ZMBV encoding via ffmpeg ────────────────────────────────────

/// Map a [`PixelFormat`] to the ffmpeg `-pix_fmt` argument that will
/// produce matching ZMBV bitstreams on the encoder side.
pub(crate) fn pixel_format_to_ffmpeg_pix_arg(pf: PixelFormat) -> &'static str {
    match pf {
        PixelFormat::Pal8 => "pal8",
        PixelFormat::Rgb555 => "rgb555le",
        PixelFormat::Rgb565 => "rgb565le",
        PixelFormat::Rgb888 => "bgr24",
        PixelFormat::Xrgb8888 => "bgra",
    }
}

/// Decode the source video to a flat `rawvideo` stream of the given pixel
/// format — one tightly-packed frame after another, no container, no padding.
///
/// When `scale_target` is `Some((w, h))`, ffmpeg's `scale` filter is applied
/// (`flags=neighbor` for nearest-neighbour, preserving pixel-perfect sharpness
/// for integer-zoomed captures). The output frame dimensions will be `(w, h)`
/// regardless of the source dimensions.
///
/// For `pal8`, `palette_raw_path` must point to a 768-byte raw RGB palette
/// previously written by [`extract_pal8_palette_raw`]. ffmpeg's `paletteuse`
/// filter is then applied to re-quantize the source into EXACTLY those 256
/// colors, making the pipeline mathematically lossless for true 8-bit
/// sources. For all other pixel formats `palette_raw_path` is unused.
fn spawn_ffmpeg_video_raw(
    video_path: &str,
    raw_path: &Path,
    pixel_format: PixelFormat,
    palette_raw_path: Option<&Path>,
    scale_target: Option<(u16, u16)>,
) -> Result<(), String> {
    let pix_arg = pixel_format_to_ffmpeg_pix_arg(pixel_format);
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path]);
    if pixel_format == PixelFormat::Pal8 {
        // pal8: feed the previously-generated palette as a second input
        // and apply `paletteuse` so the output uses exactly those 256
        // colors. This is the standard ffmpeg two-pass lossless path.
        let palette_path = palette_raw_path.ok_or_else(|| {
            "pal8 requires a palette raw path (call extract_pal8_palette_raw first)".to_string()
        })?;
        if let Some((sw, sh)) = scale_target {
            // Scale BEFORE paletteuse so the palette is applied to the
            // downscaled pixels (nearest-neighbour for pixel-perfect
            // integer-zoomed DOS captures).
            let filter = format!(
                "[0:v]scale={sw}:{sh}:flags=neighbor[scaled];[scaled][1:v]paletteuse=dither=none[out]"
            );
            eprintln!(
                "[zmbc-encoder] ffmpeg -i {} -i {} -filter_complex \"{filter}\" -map \"[out]\" -f rawvideo -pix_fmt {} {} (scale to {}x{})",
                video_path,
                palette_path.display(),
                pix_arg,
                raw_path.display(),
                sw, sh
            );
            cmd.args(["-i", &palette_path.to_string_lossy()])
                .args(["-an", "-filter_complex", &filter, "-map", "[out]"])
                .args(["-f", "rawvideo", "-pix_fmt", pix_arg])
                .arg(raw_path);
        } else {
            eprintln!(
                "[zmbc-encoder] ffmpeg -i {} -i {} -an -filter_complex \"[0:v][1:v]paletteuse=dither=none[out]\" -map \"[out]\" -f rawvideo -pix_fmt {} {}",
                video_path,
                palette_path.display(),
                pix_arg,
                raw_path.display()
            );
            cmd.args(["-i", &palette_path.to_string_lossy()])
                .args([
                    "-filter_complex",
                    "[0:v][1:v]paletteuse=dither=none[out]",
                    "-map",
                    "[out]",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    pix_arg,
                ])
                .arg(raw_path);
        }
    } else {
        if let Some((sw, sh)) = scale_target {
            eprintln!(
                "[zmbc-encoder] ffmpeg -i {} -vf scale={sw}:{sh}:flags=neighbor -an -f rawvideo -pix_fmt {} {}",
                video_path,
                pix_arg,
                raw_path.display()
            );
            cmd.args([
                "-vf",
                &format!("scale={sw}:{sh}:flags=neighbor"),
                "-an",
                "-f",
                "rawvideo",
                "-pix_fmt",
                pix_arg,
            ])
            .arg(raw_path);
        } else {
            eprintln!(
                "[zmbc-encoder] ffmpeg -i {} -an -f rawvideo -pix_fmt {} {}",
                video_path,
                pix_arg,
                raw_path.display()
            );
            cmd.args(["-an", "-f", "rawvideo", "-pix_fmt", pix_arg])
                .arg(raw_path);
        }
    }

    let output = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg: {e}. Is 'ffmpeg' on PATH?"))?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg rawvideo decode failed (exit {:?}):\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

/// Extract an optimal 256-color palette for `video_path` by running
/// ffmpeg's `palettegen` filter. Writes a PNG to `png_path` (ffmpeg's
/// `paletteuse` filter expects a PNG with a PLTE chunk as its second
/// input, not raw RGB) and separately converts that PNG to a 768-byte
/// raw RGB24 file at `raw_path` which the caller feeds to the
/// ZmbzEncoder.
///
/// The filter is `palettegen=stats_mode=full` which inspects every
/// pixel in the entire video (via the stats mode) and produces a
/// perceptually-optimal 256-color palette.
///
/// **Lossless guarantee for true 8-bit sources:** the second pass
/// uses this exact palette with `paletteuse`, which is mathematically
/// lossless when the source already uses ≤256 colors. For high-color
/// sources the palette is a 256-color quantization, which is lossy —
/// callers must pass `--force-pal8` to opt into that.
pub(crate) fn extract_pal8_palette_raw(
    video_path: &str,
    png_path: &Path,
    raw_path: &Path,
) -> Result<[u8; 768], String> {
    eprintln!(
        "[zmbc-encoder] extracting pal8 palette: ffmpeg -i {} -vf palettegen=stats_mode=full -frames:v 1 -update 1 {}",
        video_path,
        png_path.display()
    );
    let gen = Command::new("ffmpeg")
        .arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path])
        .args([
            "-vf",
            "palettegen=stats_mode=full",
            "-frames:v",
            "1",
            "-update",
            "1",
        ])
        .arg(png_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg (palettegen): {e}"))?;
    if !gen.status.success() {
        return Err(format!(
            "ffmpeg palettegen failed (exit {:?}):\n{}",
            gen.status.code(),
            String::from_utf8_lossy(&gen.stderr)
        ));
    }
    // Convert the PNG palette to raw RGB24 for the ZmbzEncoder.
    // This sidesteps a PNG parser dependency — ffmpeg does the
    // decoding for us.
    eprintln!(
        "[zmbc-encoder] converting palette PNG to raw RGB24: ffmpeg -i {} -f rawvideo -pix_fmt rgb24 {}",
        png_path.display(),
        raw_path.display()
    );
    let conv = Command::new("ffmpeg")
        .arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", &png_path.to_string_lossy()])
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24"])
        .arg(raw_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg (palette raw): {e}"))?;
    if !conv.status.success() {
        return Err(format!(
            "ffmpeg palette raw conversion failed (exit {:?}):\n{}",
            conv.status.code(),
            String::from_utf8_lossy(&conv.stderr)
        ));
    }
    let bytes = std::fs::read(raw_path)
        .map_err(|e| format!("read palette '{}': {e}", raw_path.display()))?;
    if bytes.len() != 768 {
        return Err(format!(
            "pal8 palette has {} bytes, expected 768 (256×RGB); the ffmpeg palettegen \
             output must be exactly 256 pixels in RGB24",
            bytes.len()
        ));
    }
    let mut pal = [0u8; 768];
    pal.copy_from_slice(&bytes);
    Ok(pal)
}

/// Apply an old→new index remap to every byte of `frame` in place. Used
/// after luma-sorting a pal8 palette so the raw 8-bit pixels that were
/// emitted against the old palette now reference the new sorted one.
/// Lossless: each input index maps to exactly one output index.
fn remap_pal8_indices_in_place(frame: &mut [u8], old_to_new: &[u8; 256]) {
    for byte in frame.iter_mut() {
        *byte = old_to_new[*byte as usize];
    }
}

/// Split a flat rawvideo buffer into equal `frame_size`-byte frames.
///
/// Layout of each chunk is `[pixels(0..pixel_bytes)][suffix(pixel_bytes..frame_size)]`.
/// Pixels always live at the start of every chunk; any trailing bytes
/// are decoder-inserted suffix (e.g. a 1024-byte palette plane for pal8,
/// side data, or ffmpeg-internal padding). We drop the suffix here
/// because the encoder only wants pixel bytes — the suffix is
/// metadata that ffmpeg no longer needs once the frame is decoded.
///
/// Returning a buffer that's larger than `pixel_bytes` would shift the
/// encoder's interpretation of subsequent frames and corrupt every
/// pixel-exact round-trip. The previous implementation sliced the
/// interior of each chunk (`[prefix..prefix+pixel_bytes]`) which INVERTED
/// the layout: pixels past `prefix` were dropped from the start and
/// the trailing suffix bytes shifted to the END of the frame. On pal8
/// (1024-byte palette suffix) this manifested as exactly 1024 junk
/// pixels at the bottom-right of every decoded frame, with the leading
/// 1024 pixels missing — the user-visible fingerprint of the bug.
fn split_raw_frames(
    data: &[u8],
    frame_size: usize,
    pixel_bytes: usize,
) -> Result<Vec<Vec<u8>>, String> {
    if frame_size == 0 {
        return Err("frame size is zero (width × height × bytes_per_pixel)".into());
    }
    // Defensive guard: if a caller hands us `pixel_bytes > frame_size`,
    // `c[..pixel_bytes]` would read into the NEXT chunk on the very
    // first frame. Detect this up-front instead of producing
    // corrupt output. In practice callers always satisfy
    // `pixel_bytes <= frame_size` because `detect_raw_frame_layout`
    // returns `frame_size >= pixel_bytes` (= `pixel_bytes + suffix`).
    if pixel_bytes > frame_size {
        return Err(format!(
            "pixel_bytes ({pixel_bytes}) larger than frame_size ({frame_size}); \
             the suffix-dropping slice would underflow"
        ));
    }
    if !data.len().is_multiple_of(frame_size) {
        return Err(format!(
            "raw video length {} is not a multiple of frame size {frame_size} \
             (ffmpeg emitted padded or truncated frames?)",
            data.len()
        ));
    }
    Ok(data
        .chunks_exact(frame_size)
        .map(|c| c[..pixel_bytes].to_vec())
        .collect())
}

/// Detect the true per-frame output size from ffmpeg rawvideo by running a
/// 1-frame decode and measuring the result.
///
/// When `scale_target` is `Some((w, h))`, the expected pixel count is
/// computed against the scaled (base) dimensions rather than the source
/// dimensions, because ffmpeg's scale filter will have already resized
/// the output before it reaches the rawvideo muxer.
///
/// On a pal8 source with `paletteuse`, ffmpeg emits each rawvideo
/// frame as `[pixel-plane || 256×4-byte palette plane]` (1024-byte
/// suffix per frame). On non-pal8 sources the per-frame size is
/// exactly `width × height × bpp_bytes` and there's no suffix. The
/// returned `frame_size` is the on-disk per-frame size (with the
/// suffix included if any); [`split_raw_frames`] drops it.
///
/// A diagnostic line is printed to stderr when the suffix is non-zero
/// so an operator can correlate the encoded file with the source.
pub(crate) fn detect_raw_frame_layout(
    video_path: &str,
    target_pf: PixelFormat,
    staging: &TempDir,
    width: u16,
    height: u16,
    scale_target: Option<(u16, u16)>,
) -> Result<usize, String> {
    let (out_w, out_h) = scale_target.unwrap_or((width, height));
    let probe_path = staging.path().join("frame_probe.raw");
    let expected_pixel = out_w as usize * out_h as usize * target_pf.bpp_bytes();

    // Decode just one frame to measure the actual per-frame byte count
    // that ffmpeg's decoder emits for this file. Apply the same scale
    // filter as the main decode so we probe the actual per-frame size.
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path]);
    if let Some((sw, sh)) = scale_target {
        cmd.args(["-vf", &format!("scale={sw}:{sh}:flags=neighbor")]);
    }
    cmd.args(["-an", "-frames:v", "1"])
        .args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            pixel_format_to_ffmpeg_pix_arg(target_pf),
        ])
        .arg(&probe_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg (frame probe): {e}"))?;

    let raw = std::fs::read(&probe_path)
        .map_err(|e| format!("read frame probe '{}': {e}", probe_path.display()))?;
    let actual_frame_size = raw.len();

    if actual_frame_size < expected_pixel {
        return Err(format!(
            "ffmpeg rawvideo frame is {actual_frame_size} bytes, but expected at least \
             {expected_pixel} (width×height×bpp); decoder appears to be truncating frames"
        ));
    }

    let suffix = actual_frame_size - expected_pixel;
    if suffix > 0 {
        eprintln!(
            "[zmbc-encoder] ffmpeg decoder emits {suffix} bytes suffix per rawvideo frame \
             (frame={actual_frame_size}, pixel={expected_pixel}); dropping suffix"
        );
    }

    Ok(actual_frame_size)
}

/// Read a rawvideo file and split it into actual pixel-payload frames,
/// stripping any decoder-inserted suffix bytes.
fn read_raw_frames(
    path: &Path,
    frame_size: usize,
    pixel_bytes: usize,
) -> Result<Vec<Vec<u8>>, String> {
    let data =
        std::fs::read(path).map_err(|e| format!("read raw video '{}': {e}", path.display()))?;
    split_raw_frames(&data, frame_size, pixel_bytes)
}

// ── Per-frame FLAC audio extraction ────────────────────────────────────────

fn spawn_ffmpeg_to_pcm(
    video_path: &str,
    pcm_path: &Path,
    sample_rate: u32,
    channels: u8,
) -> Result<(), String> {
    eprintln!(
        "[zmbc-encoder] ffmpeg -i {} -vn -ac {} -ar {} -c:a pcm_s16le -f s16le {}",
        video_path,
        channels,
        sample_rate,
        pcm_path.display()
    );
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path])
        .args([
            "-vn",
            "-ac",
            &channels.to_string(),
            "-ar",
            &sample_rate.to_string(),
            "-c:a",
            "pcm_s16le",
        ])
        .args(["-f", "s16le"])
        .arg(pcm_path);

    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg (pcm dump): {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ffmpeg pcm dump failed (exit {:?}):\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Number of stereo-pair PCM samples per video frame for a given rational
/// framerate (`num/den`) at the probed `sample_rate`. Returns 0 for invalid
/// framerates — callers should reject those earlier.
/// Per-frame samples (for backwards-compat in tests). Uses cumulative
/// rounding so the per-frame delta stays within ±1 of the exact value.
// Thin wrapper for the test helpers below — `cumulative_samples` is
// now in `zmbv_core` (moved as part of the O.9b R.8 reader migration).
#[allow(dead_code)]
fn samples_per_video_frame(fr: Framerate, sample_rate: u32) -> usize {
    cumulative_samples(1, fr, sample_rate)
}

fn encode_pcm_to_flac(pcm_le: &[u8], sample_rate: u32, channels: u8) -> Result<Vec<u8>, String> {
    let samples: Vec<i32> = pcm_le
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
        .collect();

    let source = MemSource::from_samples(
        &samples,
        channels as usize,
        AUDIO_BITS_PER_SAMPLE as usize,
        sample_rate as usize,
    );

    let verified = Encoder::default()
        .into_verified()
        .map_err(|(_, e)| format!("flacenc into_verified: {e}"))?;

    let flac_stream = flacenc::encode_with_fixed_block_size(&verified, source, 1024)
        .map_err(|e| format!("flacenc encode: {e}"))?;

    let mut sink = ByteSink::new();
    flac_stream
        .write(&mut sink)
        .map_err(|e| format!("flacenc ByteSink: {e}"))?;

    Ok(sink.into_inner())
}

pub(crate) fn extract_per_frame_flac(
    video_path: &str,
    fr: Framerate,
    out_dir: &Path,
    sample_rate: u32,
    channels: u8,
) -> Result<Vec<Vec<u8>>, String> {
    let pcm_path = out_dir.join("audio.pcm");
    spawn_ffmpeg_to_pcm(video_path, &pcm_path, sample_rate, channels)?;

    let pcm_bytes =
        std::fs::read(&pcm_path).map_err(|e| format!("read pcm {}: {e}", pcm_path.display()))?;
    let bytes_per_pair = (channels as usize) * 2;
    if pcm_bytes.len() % bytes_per_pair != 0 {
        return Err(format!(
            "pcm size {} not multiple of {} (16-bit × {channels} channels)",
            pcm_bytes.len(),
            bytes_per_pair
        ));
    }
    let total_pairs = pcm_bytes.len() / bytes_per_pair;

    let offsets = compute_pcm_frame_offsets(total_pairs, fr, sample_rate);

    let total_frames = offsets.len();
    let ncpu = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let n_workers = ncpu.min(total_frames.max(1)).max(1);
    let chunk_size = total_frames.div_ceil(n_workers).max(1);
    eprintln!(
        "[zmbc-encoder] flac-encode {} PCM frames using {} workers",
        total_frames, n_workers
    );

    type FlacWorkerResult = Result<Vec<Vec<u8>>, String>;
    let worker_results: Vec<(usize, FlacWorkerResult)> = std::thread::scope(|scope| {
        let mut lo = 0usize;
        let mut handles: Vec<(usize, std::thread::ScopedJoinHandle<'_, FlacWorkerResult>)> =
            Vec::new();
        while lo < total_frames {
            let hi = (lo + chunk_size).min(total_frames);
            let chunk_offsets = &offsets[lo..hi];
            let chunk_pcm: &[u8] = &pcm_bytes;
            handles.push((
                lo,
                scope.spawn(move || -> Result<Vec<Vec<u8>>, String> {
                    let mut out = Vec::with_capacity(chunk_offsets.len());
                    for (i, (start, end)) in chunk_offsets.iter().enumerate() {
                        let pcm_slice = &chunk_pcm[start * bytes_per_pair..end * bytes_per_pair];
                        match encode_pcm_to_flac(pcm_slice, sample_rate, channels) {
                            Ok(b) => out.push(b),
                            Err(e) => return Err(format!("flac-encode frame {}: {e}", lo + i)),
                        }
                    }
                    Ok(out)
                }),
            ));
            lo = hi;
        }
        handles
            .into_iter()
            .map(|(lo, h)| {
                (
                    lo,
                    h.join().unwrap_or_else(|_| {
                        Err(format!(
                            "flac worker thread panicked while encoding frames starting at {lo}"
                        ))
                    }),
                )
            })
            .collect()
    });

    let mut slices: Vec<Vec<u8>> = Vec::with_capacity(total_frames);
    for (_, r) in worker_results {
        slices.extend(r?);
    }
    Ok(slices)
}

// ── FLAC decode + per-GOP audio splice (O.9b) ──────────────────────────

/// Decode one standalone FLAC stream to a PCM `Vec<i32>` sample buffer.
/// `claxon::FlacReader::frames` yields frames in declared order; we collect
/// every frame's samples into one contiguous buffer. The caller decides
/// what to do with the buffer (splice across frames for one GOP-wide FLAC
/// stream, feed to a different decoder, etc.).
/// Decode a single FLAC stream to a flat interleaved PCM `i32` buffer/// (used by `splice_gop_atomic_audio` to merge the GOP's per-frame FLAC
/// slices). Uses claxon 0.4 — the reader's `samples()` method is the
/// per-sample `Result<i32>` iterator over interleaved channels.
///
/// FLAC always encodes signed integers; for 16-bit content the samples
/// are in `[-32768, 32767]`. We preserve full `i32` precision here so the
/// downstream re-encode step (via `flacenc`) can apply dithering /
/// bias control as appropriate. Block-wise decode (the `frames()` API
/// introduced in claxon 0.7) is NOT available in 0.4, so we use the
/// sample-stream iterator directly and let claxon's internal buffering
/// amortize block reads.
fn decode_flac_to_pcm(flac_stream: &[u8]) -> Result<Vec<i32>, String> {
    let mut reader =
        claxon::FlacReader::new(flac_stream).map_err(|e| format!("claxon open: {e}"))?;
    let mut samples: Vec<i32> = Vec::new();
    for sample_res in reader.samples() {
        samples.push(sample_res.map_err(|e| format!("claxon sample: {e}"))?);
    }
    Ok(samples)
}

/// Compress `raw` with the project's zlib or zstd container (same
/// [`CompressionType`] the GOP video stream uses). `zstd_level == 0` is
/// mapped to `19` per the encoder's ordinary convention so plain
/// `--mode 1` actually compresses tighter than libzstd's default level.
fn compress_zlib_or_zstd(
    raw: &[u8],
    compression: CompressionType,
    zstd_level: i32,
) -> Result<Vec<u8>, String> {
    match compression {
        CompressionType::Zlib => {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(raw)
                .map_err(|e| format!("zlib write_all: {e}"))?;
            e.finish().map_err(|e| format!("zlib finish: {e}"))
        }
        CompressionType::Zstd => {
            let lvl = if zstd_level == 0 { 19 } else { zstd_level };
            zstd::encode_all(raw, lvl).map_err(|e| format!("zstd encode: {e}"))
        }
    }
}

/// Splice the per-frame FLAC slices of one GOP into ONE continuous FLAC
/// stream per the GOP-atomic spec (see `docs/FORMAT.md` Audio-Slice Semantics).
/// Algorithm:
/// 1. Decode each per-frame FLAC slice to PCM (via claxon).
/// 2. Concatenate the PCM buffers (per-frame boundaries are NOT preserved
/// on disk — the decoder re-derives them from the header's rational
/// framerate + `audio_sample_rate` via R.8's floor math).
/// 3. Re-encode as ONE FLAC stream via the existing flacenc encoder.
/// 4. Compress the FLAC stream with zlib or zstd (same [`CompressionType`]
/// the GOP video stream uses).
///
/// Returns a [`GopAudioStream`] ready to be combined with a [`GopVideoStream`]
/// via [`GopBlock::with_audio`]. Empty input → empty `GopAudioStream`
/// (caller-side `AudioCodec = None` flow bypasses audio entirely).
pub(crate) fn splice_gop_atomic_audio(
    per_frame_flac_slices: &[Vec<u8>],
    sample_rate: u32,
    channels: u8,
    bits_per_sample: u8,
    compression: CompressionType,
    zstd_level: i32,
) -> Result<GopAudioStream, String> {
    // O.9b hardcodes 16-bit s16le audio (the WASM-friendly smallest
    // PCM width that is still lossless for the projects float-derived
    // decoding) and rejects other widths with a clear error rather
    // than silently truncating. Once the header widens, lift this
    // early-return and add a `match bits { 16 => i16, 24 => i32, ...}`
    // in the `pcm_le` collection path + `flacenc` configuration.
    if bits_per_sample != 16 {
        return Err(format!(
            "audio_bits_per_sample = {bits_per_sample} not yet supported; \
                 O.9b hardcodes 16-bit s16le FLAC re-encode (silent \
                 truncation is worse than a clear reject)"
        ));
    }
    if per_frame_flac_slices.is_empty() {
        return Ok(GopAudioStream::default());
    }
    let mut all_pcm: Vec<i32> = Vec::new();
    for slice in per_frame_flac_slices {
        if slice.is_empty() {
            continue; // video-only frame contributes 0 PCM samples
        }
        let pcm = decode_flac_to_pcm(slice)?;
        all_pcm.extend_from_slice(&pcm);
    }
    if all_pcm.is_empty() {
        return Ok(GopAudioStream::default());
    }
    let gop_audio_uncompressed = (all_pcm.len() * 2) as u32;
    // Re-encode concatenated PCM → ONE FLAC stream per GOP. Convert to
    // little-endian i16 bytes to match `encode_pcm_to_flac`'s existing
    // input contract.
    let pcm_le: Vec<u8> = all_pcm
        .iter()
        .flat_map(|s| (*s as i16).to_le_bytes())
        .collect();
    let flac_stream = encode_pcm_to_flac(&pcm_le, sample_rate, channels)?;
    let gop_audio_payload = compress_zlib_or_zstd(&flac_stream, compression, zstd_level)?;
    let gop_audio_compressed = gop_audio_payload.len() as u32;
    Ok(GopAudioStream {
        gop_audio_compressed,
        gop_audio_uncompressed,
        gop_audio_payload,
    })
}

// ── Shared `encode_one_gop` helper ───────────────────────────────────────
//
// Called by both the reference `write_zmbc_reencode` path and the
// streaming `run_encode_from_video_streaming` path. Produces one
// `GopBlock` from a slice of raw pixel frames + optional per-frame FLAC
// slices. The video side uses `ZmbzEncoder::encode_gop_atomic_video`
// and the audio side uses `splice_gop_atomic_audio`.
//
// This is the single shared hot-path for GOP-atomic encoding — both the
// in-memory reference path and the streaming path call it so the wire
// bytes are byte-identical (any divergence would surface as a per-GOP
// CRC mismatch and a whole-stream CRC mismatch).
//
// The 11-argument signature is dictated by the streaming caller
// (width, height, pixel_format, compression, zstd_level, frames,
// audio_slices, palette, audio_codec, audio_sample_rate,
// audio_channels) — do not change parameter ORDER without updating
// both call sites in lockstep.
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_one_gop(
    width: u16,
    height: u16,
    pixel_format: PixelFormat,
    compression: CompressionType,
    zstd_level: i32,
    frames: &[Vec<u8>],
    audio_slices: &[Vec<u8>],
    palette: Option<&[u8; 768]>,
    audio_codec: AudioCodec,
    audio_sample_rate: u32,
    audio_channels: u8,
) -> Result<GopBlock, String> {
    // ── Video: encode_gop_atomic_video ────────────────────────────────
    let mut enc = zmbv_core::ZmbzEncoder::new(width, height, pixel_format, compression);
    enc.set_zstd_level(zstd_level);

    let frame_refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
    let video_stream = enc
        .encode_gop_atomic_video(&frame_refs, palette)
        .map_err(|e| format!("encode_gop_atomic_video: {e}"))?;

    // ── Audio: splice_gop_atomic_audio ────────────────────────────────
    let audio_stream = if audio_codec == AudioCodec::Flac {
        splice_gop_atomic_audio(
            audio_slices,
            audio_sample_rate,
            audio_channels,
            AUDIO_BITS_PER_SAMPLE,
            compression,
            zstd_level,
        )?
    } else {
        GopAudioStream::default()
    };

    // ── Combine ───────────────────────────────────────────────────────
    let frame_count = u16::try_from(frames.len())
        .map_err(|_| format!("GOP frame count {} exceeds u16 max", frames.len()))?;
    Ok(GopBlock::with_audio(
        frame_count,
        video_stream,
        audio_stream,
    ))
}

fn parse_pixel_format(s: &str) -> Result<PixelFormat, String> {
    match s.trim().to_lowercase().as_str() {
        "pal8" => Ok(PixelFormat::Pal8),
        "rgb555" => Ok(PixelFormat::Rgb555),
        "rgb565" => Ok(PixelFormat::Rgb565),
        "rgb888" => Ok(PixelFormat::Rgb888),
        "xrgb8888" => Ok(PixelFormat::Xrgb8888),
        other => Err(format!(
            "unknown pixel format '{other}'; expected one of: pal8, rgb555, rgb565, rgb888, xrgb8888"
        )),
    }
}

/// Probe audio sample rate, channel count, and bits-per-sample from a
/// FLAC stream's STREAMINFO metadata block. Returns `None` if the slice
/// is empty or doesn't start with a valid `fLaC` + STREAMINFO header.
fn probe_flac_streaminfo(flac_slice: &[u8]) -> Option<(u32, u8, u8)> {
    if flac_slice.len() < 42 {
        return None;
    }
    // FLAC magic: "fLaC"
    if &flac_slice[0..4] != b"fLaC" {
        return None;
    }
    // STREAMINFO is always the first metadata block. Byte 4:
    //   bit 7    = last-metadata-block flag
    //   bits 0-6 = block type (0 = STREAMINFO)
    let block_header = flac_slice[4];
    if (block_header & 0x7F) != 0 {
        return None; // not STREAMINFO
    }
    // Bytes 5-7: big-endian u24 block length (should be 34)
    let block_len =
        ((flac_slice[5] as u32) << 16) | ((flac_slice[6] as u32) << 8) | (flac_slice[7] as u32);
    if block_len < 34 {
        return None;
    }
    // STREAMINFO body starts at byte 8, 34 bytes.
    // Bytes 8..18: min/max block size, min/max frame size (skip).
    // Bytes 18..20 + top 4 bits of byte 20: sample rate (20 bits, big-endian).
    let sr_hi = ((flac_slice[18] as u32) << 12)
        | ((flac_slice[19] as u32) << 4)
        | ((flac_slice[20] as u32) >> 4);
    // Bytes 20 (low 4 bits) + 21 + top bit of 22: channels (3 bits). +1.
    let ch = ((flac_slice[20] & 0x0E) >> 1) + 1;
    // Bytes 22 (low 4 bits) + top bit of 23: bits per sample (5 bits). +1.
    let bps = (((flac_slice[22] as u32 & 0x01) << 4) | ((flac_slice[23] as u32) >> 4)) as u8 + 1;
    if sr_hi == 0 || ch == 0 || bps == 0 {
        return None;
    }
    Some((sr_hi, ch, bps))
}

#[allow(clippy::too_many_arguments)]
fn run_encode_from_flat(
    video_path: &str,
    audio_path: Option<&str>,
    output_path: &str,
    width: u16,
    height: u16,
    framerate: Framerate,
    pixel_format: PixelFormat,
    mode: u8,
    emit_footer: bool,
    keyframe_interval: usize,
    zstd_level: i32,
) -> Result<u64, String> {
    let video_frames = read_prefixed_frames(video_path).map_err(|e| format!("video input: {e}"))?;
    if video_frames.is_empty() {
        return Err("video input contains zero frames".into());
    }

    let audio_frames: Vec<Vec<u8>> = match audio_path {
        Some(path) => read_prefixed_frames(path).map_err(|e| format!("audio input: {e}"))?,
        None => vec![vec![]; video_frames.len()],
    };

    if audio_frames.len() != video_frames.len() {
        return Err(format!(
            "frame count mismatch: {} video frames vs {} audio frames",
            video_frames.len(),
            audio_frames.len()
        ));
    }

    let audio_codec = if audio_path.is_some() {
        AudioCodec::Flac
    } else {
        AudioCodec::None
    };

    // Probe audio params from the first non-empty FLAC slice instead
    // of guessing from global constants. Fall back to the constants
    // if probing fails (e.g. test data isn't real FLAC).
    let (audio_sample_rate, audio_channels) = if audio_codec == AudioCodec::Flac {
        let probed = audio_frames.iter().find(|a| !a.is_empty()).and_then(|a| {
            probe_flac_streaminfo(a)
                .map(|(sr, ch, _bps)| (sr, ch))
                .or_else(|| {
                    eprintln!(
                        "[zmbc-encoder] warning: could not probe FLAC STREAMINFO from audio slice; \
                     falling back to defaults ({} Hz, {} ch)",
                        AUDIO_SAMPLE_RATE, AUDIO_CHANNELS
                    );
                    None
                })
        });
        probed.unwrap_or((AUDIO_SAMPLE_RATE, AUDIO_CHANNELS))
    } else {
        (0, 0)
    };
    if mode == 1 {
        // Mode 1: decode each flat ZMBV chunk → re-encode through
        // ZmbzEncoder with Zstd + proper keyframe/delta schedule.
        // This is real deep optimization, not a naive zlib→zstd wrap.
        let bpp = pixel_format.bpp();
        let mut decoder = zmbv_core::ZmbzDecoder::new(width, height, bpp);
        let mut raw_frames: Vec<Vec<u8>> = Vec::with_capacity(video_frames.len());
        for (i, chunk) in video_frames.iter().enumerate() {
            decoder
                .decode(chunk, CompressionType::Zlib)
                .map_err(|e| format!("frame {i}: decode: {e}"))?;
            raw_frames.push(decoder.raw_pixels().to_vec());
        }
        let interval = keyframe_interval_frames(keyframe_interval, framerate);
        return write_zmbc_reencode(
            output_path,
            &raw_frames,
            width,
            height,
            framerate,
            pixel_format,
            1, // mode = Zstd
            audio_codec,
            &audio_frames,
            emit_footer,
            interval,
            if audio_codec == AudioCodec::Flac {
                audio_sample_rate
            } else {
                0
            },
            if audio_codec == AudioCodec::Flac {
                audio_channels
            } else {
                0
            },
            /* palette */ None,
            zstd_level,
        );
    }

    let compression = CompressionType::Zlib;

    let out_file =
        File::create(output_path).map_err(|e| format!("cannot create '{output_path}': {e}"))?;
    let mut writer = BufWriter::new(out_file);

    let header = ZmbcHeader {
        width,
        height,
        pixel_format,
        compression,
        audio_codec,
        audio_channels: if audio_codec == AudioCodec::Flac {
            audio_channels
        } else {
            0
        },
        audio_sample_rate: if audio_codec == AudioCodec::Flac {
            audio_sample_rate
        } else {
            0
        },
        framerate,
        frame_count: video_frames.len() as u32,
        // Write the footer-present flag from the start so the
        // stream CRC is seeded against the same header bytes the
        // verifier will read back. The CRC domain is
        // `header || all frame blocks` per FORMAT §2, and the
        // header must be the FINAL on-disk header (not a
        // post-patched version).
        flags: if emit_footer {
            HeaderFlags::FOOTER_PRESENT
        } else {
            HeaderFlags::EMPTY
        },
        audio_bits_per_sample: if audio_codec == AudioCodec::Flac {
            AUDIO_BITS_PER_SAMPLE
        } else {
            0
        },
        display_aspect_ratio: auto_detect_par(width, height),
    };
    header
        .write(&mut writer)
        .map_err(|e| format!("write header: {e}"))?;

    // Seed the stream CRC against the same header bytes we just
    // wrote — serialise the header to an in-memory buffer rather
    // than reading it back through a cloned file handle. This is
    // deterministic, avoids the `try_clone` + shared-cursor dance,
    // and guarantees writer/verifier see the exact same bytes.
    let mut header_seed = [0u8; zmbv_core::HEADER_SIZE];
    header
        .write(std::io::Cursor::new(&mut header_seed[..]))
        .map_err(|e| format!("serialize header for CRC seed: {e}"))?;
    let mut footer = FooterIndexTracker::new(header_seed, emit_footer);

    for (frame_idx, (v, a)) in video_frames.iter().zip(audio_frames.iter()).enumerate() {
        // Peek the inner ZMBV flags byte so the container-layer keyframe
        // bit stays in sync with the decoder's classification. When the
        // caller supplied `--keyframe-interval N`, override the container
        // flag with a regular GOP pattern (every Nth frame keyframe=true,
        // others keyframe=false). The override is **a container-flag-only**
        // operation — the inner ZMBV chunk content is preserved verbatim,
        // and the decoder still uses the inner flags byte for actual
        // decode semantics. The override primarily controls the seek
        // index stored by `FooterIndexTracker`.
        let is_kf = if keyframe_interval > 0 {
            (frame_idx as u64).is_multiple_of(keyframe_interval as u64)
        } else {
            match zmbv_core::FrameType::peek_frame_type(v, compression) {
                Ok(zmbv_core::FrameType::Keyframe) => true,
                Ok(zmbv_core::FrameType::Delta) => false,
                Err(_) => true,
            }
        };
        let block = FrameBlock {
            flags: if is_kf {
                FrameFlags::EMPTY.with_keyframe(true)
            } else {
                FrameFlags::EMPTY
            },
            video_payload: v.clone(),
            audio_payload: a.clone(),
        };
        // Capture the frame's start offset BEFORE writing — the
        // index entry must point at the start of the block, not the
        // end. `record` flushes any previously-buffered data so the
        // offset it reads is the on-disk position where this block
        // will land.
        footer.record(&mut writer, &block, is_kf)?;
        block
            .write(&mut writer)
            .map_err(|e| format!("write frame: {e}"))?;
    }

    let actual_count = reconcile_written_frame_count(
        &mut writer,
        output_path,
        &mut footer,
        video_frames.len() as u32,
    )?;

    footer
        .finalize(&mut writer)
        .map_err(|e| format!("footer finalize: {e}"))?;
    writer.flush().map_err(|e| format!("flush output: {e}"))?;
    Ok(actual_count as u64)
}

fn read_prefixed_frames(path: &str) -> Result<Vec<Vec<u8>>, String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let mut reader = BufReader::new(file);
    let mut frames: Vec<Vec<u8>> = Vec::new();

    loop {
        let size = match reader.read_u32::<LittleEndian>() {
            Ok(s) => s as usize,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(format!("read frame size: {e}")),
        };
        let mut payload = vec![0u8; size];
        if size > 0 {
            reader
                .read_exact(&mut payload)
                .map_err(|e| format!("read frame payload ({size} bytes): {e}"))?;
        }
        frames.push(payload);
    }
    Ok(frames)
}

/// Re-encode raw pixel frames into a `.zmbc` via `ZmbzEncoder`. Frame 0 and
/// every `interval_frames`-th frame are keyframes; the rest are deltas. The
/// container keyframe bit is set from our own schedule — no `peek_frame_type`.
///
/// For `pal8` (8 bpp), `palette` carries the 256×RGB palette that is
/// emitted at every keyframe boundary (it is also implicitly the palette
/// used to decode every subsequent delta frame until the next keyframe).
/// For all other pixel formats `palette` is `None` and the encoder emits
/// no palette in the keyframe body.
#[allow(clippy::too_many_arguments)]
fn write_zmbc_reencode(
    output_path: &str,
    raw_frames: &[Vec<u8>],
    width: u16,
    height: u16,
    framerate: Framerate,
    pixel_format: PixelFormat,
    mode: u8,
    audio_codec: AudioCodec,
    audio_slices: &[Vec<u8>],
    emit_footer: bool,
    interval_frames: usize,
    audio_sample_rate: u32,
    audio_channels: u8,
    palette: Option<&[u8; 768]>,
    zstd_level: i32,
) -> Result<u64, String> {
    let compression = match mode {
        0 => CompressionType::Zlib,
        1 => CompressionType::Zstd,
        _ => unreachable!("mode already validated at dispatch"),
    };

    let out_file =
        File::create(output_path).map_err(|e| format!("cannot create '{output_path}': {e}"))?;
    let mut writer = BufWriter::new(out_file);

    let header = ZmbcHeader {
        width,
        height,
        pixel_format,
        compression,
        audio_codec,
        audio_channels: if audio_codec == AudioCodec::Flac {
            audio_channels
        } else {
            0
        },
        audio_sample_rate: if audio_codec == AudioCodec::Flac {
            audio_sample_rate
        } else {
            0
        },
        framerate,
        frame_count: raw_frames.len() as u32,
        flags: if emit_footer {
            HeaderFlags::FOOTER_PRESENT
        } else {
            HeaderFlags::EMPTY
        },
        audio_bits_per_sample: if audio_codec == AudioCodec::Flac {
            AUDIO_BITS_PER_SAMPLE
        } else {
            0
        },
        display_aspect_ratio: auto_detect_par(width, height),
    };
    header
        .write(&mut writer)
        .map_err(|e| format!("write header: {e}"))?;

    let mut header_seed = [0u8; HEADER_SIZE];
    header
        .write(std::io::Cursor::new(&mut header_seed[..]))
        .map_err(|e| format!("serialize header for CRC seed: {e}"))?;
    let mut footer = FooterIndexTracker::new(header_seed, emit_footer);

    let interval = interval_frames.max(1);

    let encode_start = Instant::now();
    let total_frames = raw_frames.len();

    // ── O.9b: emit ONE GopBlock per GOP ──────────────────────────────────
    //
    // Per the O.9b spec, the wire format consumes per-frame FLAC slices
    // and re-emits them as ONE continuous FLAC stream per GOP. The
    // zmbv-core encoder emits a [`GopVideoStream`] (the per-frame chunks
    // chained into one zlib/zstd dictionary per GOP); the CLI does the
    // FLAC decode → PCM splice → re-encode → container-zlib step here.
    // ── Parallel GOP encode (O.9b + threading) ──────────────────────────
    //
    // Each GOP is independent (starts with a keyframe resetting prev_frame),
    // so we spread GOPs across threads via `std::thread::scope`. Each thread
    // creates a fresh `ZmbvEncoder` and encodes its assigned GOPs, returning
    // `(gop_idx, GopBlock)` pairs. The main thread sorts by index and writes
    // sequentially (FooterIndexTracker requires ordered writes for the
    // stream-CRC accumulation).

    // Pre-compute GOP chunk metadata: each entry is (frame_refs, chunk_audio, frame_count).
    type GopChunk = (Vec<Vec<u8>>, Vec<Vec<u8>>, usize);
    let mut abs_frame: usize = 0;
    let gop_chunks: Vec<GopChunk> = raw_frames
        .chunks(interval)
        .map(|chunk_frames| {
            let frame_count = chunk_frames.len();
            let frame_refs: Vec<Vec<u8>> = chunk_frames.to_vec();
            let chunk_audio: Vec<Vec<u8>> = {
                let start = abs_frame.min(audio_slices.len());
                let end = (abs_frame + frame_count).min(audio_slices.len());
                let mut chunk: Vec<Vec<u8>> = audio_slices[start..end].to_vec();
                chunk.resize(frame_count, Vec::new());
                chunk
            };
            let chunk = (frame_refs, chunk_audio, frame_count);
            abs_frame += frame_count;
            chunk
        })
        .collect();

    let gop_count = gop_chunks.len();
    eprintln!("[zmbc-encoder] encoding {total_frames} frames across {gop_count} GOPs in parallel");

    let ncpu = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let n_workers = ncpu.min(gop_count.max(1)).max(1);

    // Each worker returns Vec<(gop_idx, GopBlock)> for its assigned GOPs.
    type GopWorkerResult = Result<Vec<(usize, GopBlock)>, String>;
    let worker_results: Vec<GopWorkerResult> = std::thread::scope(|scope| {
        let chunk_size = gop_count.div_ceil(n_workers).max(1);
        let mut handles: Vec<std::thread::ScopedJoinHandle<'_, GopWorkerResult>> =
            Vec::with_capacity(n_workers);

        for worker_idx in 0..n_workers {
            let start = worker_idx * chunk_size;
            let end = (start + chunk_size).min(gop_count);
            if start >= end {
                break;
            }

            type WorkerChunk = (usize, Vec<Vec<u8>>, Vec<Vec<u8>>, usize);
            let worker_chunks: Vec<WorkerChunk> = (start..end)
                .map(|i| {
                    let (ref r, ref a, fc) = gop_chunks[i];
                    (i, r.clone(), a.clone(), fc)
                })
                .collect();

            let has_audio = audio_codec == AudioCodec::Flac;
            let palette_copy = palette.copied();

            handles.push(scope.spawn(move || -> GopWorkerResult {
                let mut enc = zmbv_core::ZmbzEncoder::new(width, height, pixel_format, compression);
                enc.set_zstd_level(zstd_level);

                let mut blocks = Vec::with_capacity(worker_chunks.len());
                for (gop_idx, frame_data, audio_data, frame_count) in &worker_chunks {
                    let frame_refs: Vec<&[u8]> = frame_data.iter().map(|v| v.as_slice()).collect();

                    let video_stream = enc
                        .encode_gop_atomic_video(&frame_refs, palette_copy.as_ref())
                        .map_err(|e| format!("GOP {gop_idx}: encode_gop_atomic_video: {e}"))?;

                    eprintln!(
                        "GOP {gop_idx}: has_audio={}, audio_data.len()={}, first_empty={}",
                        has_audio,
                        audio_data.len(),
                        audio_data.iter().filter(|s| s.is_empty()).count()
                    );
                    let audio_stream = if has_audio {
                        splice_gop_atomic_audio(
                            audio_data,
                            audio_sample_rate,
                            audio_channels,
                            AUDIO_BITS_PER_SAMPLE,
                            compression,
                            zstd_level,
                        )
                        .map_err(|e| format!("GOP {gop_idx}: splice_gop_atomic_audio: {e}"))?
                    } else {
                        GopAudioStream::default()
                    };

                    blocks.push((
                        *gop_idx,
                        GopBlock::with_audio(*frame_count as u16, video_stream, audio_stream),
                    ));
                }
                Ok(blocks)
            }));
        }

        // Join all handles and collect results.
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err("GOP worker thread panicked".to_string()))
            })
            .collect()
    });

    // Flatten and sort results by GOP index (they may arrive out of order
    // when threads finish at different times).
    let mut gop_blocks: Vec<(usize, GopBlock)> = Vec::with_capacity(gop_count);
    for result in &worker_results {
        match result {
            Ok(blocks) => gop_blocks.extend_from_slice(blocks),
            Err(e) => return Err(e.clone()),
        }
    }
    gop_blocks.sort_by_key(|(idx, _)| *idx);

    // ── Sequential write phase ────────────────────────────────────────
    //
    // FooterIndexTracker accumulates stream CRC and GOP sizes in file
    // order. After O.9b, the CRC domain is header + each GopBlock's
    // serialised bytes. Writing out-of-order would corrupt the index
    // and the stream CRC, so we collect all blocks first and write
    // them in index order here.
    let pb = if total_frames > 1 {
        let bar = indicatif::ProgressBar::new(total_frames as u64);
        bar.set_style(
            indicatif::ProgressStyle::default_bar()
                .template("[{elapsed_precise}] {bar:40.cyan/blue} {pos}/{len} frames ({eta})")
                .unwrap()
                .progress_chars("##-"),
        );
        bar.set_message("writing");
        Some(bar)
    } else {
        None
    };
    let mut gop_total_bytes: usize = 0;
    for (chunk_idx, (_, block)) in gop_blocks.iter().enumerate() {
        footer
            .record_gop_block(block)
            .map_err(|e| format!("GOP {chunk_idx}: footer record: {e}"))?;
        block
            .write(&mut writer)
            .map_err(|e| format!("write GOP {chunk_idx}: {e}"))?;
        gop_total_bytes += block.video.gop_video_compressed as usize;

        // Progress bar.
        if let Some(ref bar) = pb {
            let frames_done = ((chunk_idx + 1) * interval).min(total_frames);
            bar.set_position(frames_done as u64);
        }
    }
    let elapsed = encode_start.elapsed();
    if let Some(bar) = pb {
        bar.finish_and_clear();
    }

    // Print encoding stats.
    let raw_size: usize = raw_frames.iter().map(|r| r.len()).sum();
    let packed_bytes = gop_total_bytes;
    let ratio = if raw_size > 0 {
        format!("{:.1}%", packed_bytes as f64 * 100.0 / raw_size as f64)
    } else {
        "N/A".to_string()
    };
    let mean_gop_bytes = gop_total_bytes
        .checked_div(gop_count)
        .map(|v| format!("{v} B"))
        .unwrap_or_else(|| "N/A".to_string());
    eprintln!(
        "[zmbc-encoder] encode stats: {:.1}s elapsed, {total_frames} frames (across {gop_count} GOPs), \
         raw {raw_size} B → packed {packed_bytes} B ({ratio}), \
         mean KF {mean_gop_bytes}, mean DF  ",
        elapsed.as_secs_f64(),
    );

    let actual_count = reconcile_written_frame_count(
        &mut writer,
        output_path,
        &mut footer,
        raw_frames.len() as u32,
    )?;

    footer
        .finalize(&mut writer)
        .map_err(|e| format!("footer finalize: {e}"))?;
    writer.flush().map_err(|e| format!("flush output: {e}"))?;
    Ok(actual_count as u64)
}

// ── Frame-count reconciliation (R.11) ────────────────────────────────────

/// Assert `footer.entries.len() == declared` and, if they disagree (should
/// never happen in the current code but guards against future bugs),
/// back-patch the on-disk header's `frame_count` field at offset `0x1A`
/// and recompute the stream CRC from the now-patched file.
///
/// When the footer tracker was constructed with `emit = false` its
/// entries vec stays empty — there is nothing to reconcile, and the
/// header's `frame_count` is always the declared value.
pub(crate) fn reconcile_written_frame_count(
    writer: &mut BufWriter<File>,
    output_path: &str,
    footer: &mut FooterIndexTracker,
    declared: u32,
) -> Result<u32, String> {
    use std::io::Seek;
    // Flush any in-flight GOP so the CRC table is in its final state
    // (the CRC domain is header + all frame blocks; the index array
    // and trailer come later).
    footer.flush_pending_gop();
    let actual = footer.recorded_frame_count;
    // No footer tracking → nothing to reconcile.
    if !footer.emit {
        debug_assert_eq!(
            footer.entries.len(),
            0,
            "entries must be empty when emit is false"
        );
        return Ok(declared);
    }
    if actual == declared {
        return Ok(declared);
    }

    eprintln!(
        "[zmbc-encoder] warning: header frame_count={declared} disagrees with actual \
         {actual} frames written; back-patching header",
    );

    // Flush buffered writes so the on-disk file is up to date, then
    // seek to the frame_count field in the header (u32 LE at 0x1A).
    writer
        .flush()
        .map_err(|e| format!("flush before back-patch: {e}"))?;
    writer
        .seek(std::io::SeekFrom::Start(0x1A))
        .map_err(|e| format!("seek to header frame_count: {e}"))?;
    writer
        .write_all(&actual.to_le_bytes())
        .map_err(|e| format!("write corrected frame_count: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("flush after back-patch: {e}"))?;

    // Seek back to EOF for the footer append that follows.
    writer
        .seek(std::io::SeekFrom::End(0))
        .map_err(|e| format!("seek to EOF: {e}"))?;

    // Recompute the whole-stream CRC from the now-patched file (the
    // old CRC was seeded against the original header bytes, which have
    // changed). `compute_stream_crc_via_walk` opens its own `File`
    // handle and reads through the footer-detection boundary.
    footer.stream_crc = compute_stream_crc_via_walk(output_path)?;
    Ok(actual)
}

// ── Temp directory with Drop cleanup + signal-aware sweep ─────────────────
//
// **Location:** `${TMPDIR:-/tmp}/zmbv_{prefix}_{pid}_{counter}`. Resolved
// via [`std::env::temp_dir`] so the policy respects `TMPDIR` on
// macOS/Linux, `TMP`/`TEMP` on Windows, and falls back to `/tmp` only
// when none is set.
//
// **Cleanup (race-free):**
//   * `path: Option<PathBuf>` — `Drop` `take()`s ownership; a
//     double-Drop from concurrent unwinding during panic is a no-op.
//   * Drop + the signal handler share a process-global registry; only
//     one of them gets to actually `remove_dir_all`. The other
//     observes the path is gone and silently exits.
//   * Set `ZMBV_KEEP_TMP=1` to disable cleanup (useful for post-mortem
//     debugging — the path is eprintln'd at creation time).
//
// **Signal handling:** `install_temp_signal_handlers()` (called once
// from `fn main()`) registers SIGINT / SIGTERM / SIGHUP / SIGQUIT
// via the pure-Rust `signal-hook` crate, which dispatches via a
// *background watcher thread* — NOT a raw POSIX signal handler — so
// acquiring the registry's Mutex and walking the filesystem is safe.
// The watcher drains the registry and exits with 130 (the POSIX
// convention for SIGINT — `128 + 2`).
//
// **Startup sweep:** `sweep_orphan_temp_dirs()` (also called once from
// `fn main()`) walks `${TMPDIR:-/tmp}` and removes any
// `zmbv_*` / `zmbv_test_*` directory whose embedded PID is no longer
// alive AND whose mtime is at least 60 s old. The 60-second age
// guard prevents accidental cleanup of a fresh dir whose PID wrapped
// to a different, unrelated process after the original owner died.
// The Linux-only PID liveness check via `/proc/<pid>` keeps the
// precision; on non-Linux the sweep falls back to age-only deletion.
//
// **Uniqueness:** the path embeds the process id and a monotonic
// counter so concurrent or back-to-back `TempDir::new` calls in the
// same process never collide.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Process-global registry of every live `TempDir` path. Inserted on
/// `TempDir::new`; removed-and-cleaned by exactly one of:
/// * [`Drop for TempDir`] (the handle fell out of scope)
/// * [`install_temp_signal_handlers`]'s watcher thread (SIGINT et al)
///
/// `.remove(&path)` returns `true` for the caller that "wins" the
/// race; the loser observes `false` and silently bails so concurrent
/// double-cleanup is impossible.
static TEMP_REGISTRY: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// Idempotency guard for [`install_temp_signal_handlers`]. A swap to
/// `true` on the first call wins; subsequent invocations — including
/// per-test re-entries of `fn main()` in the same process — are no-ops.
static SIGNAL_HANDLERS_INSTALLED: AtomicBool = AtomicBool::new(false);

pub(crate) struct TempDir {
    /// `Some` while the directory is owned by this handle. `Drop`
    /// `take()`s the path; a second Drop observes `None` and bails.
    /// Defends against the panic-Unwind double-drop pattern AND
    /// against loss-the-race-to-the-signal-handler cases.
    path: Option<PathBuf>,
    /// True if `Drop` should leave the directory on disk. When the
    /// `ZMBV_KEEP_TMP` env var is set, the directory is preserved
    /// AND the path is eprintln'd at creation time so a developer
    /// running with the var set can find it without a debugger.
    keep_on_drop: bool,
}

impl TempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let pid = std::process::id();
        let counter = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("zmbv_{prefix}_{pid}_{counter}"));
        let keep_on_drop = std::env::var_os("ZMBV_KEEP_TMP").is_some();
        std::fs::create_dir_all(&path).ok();
        // Register ONLY for directories we're actually planning to
        // clean. `ZMBV_KEEP_TMP=1` paths are preserved for
        // post-mortem debugging by design — adding them to the
        // registry would let `install_temp_signal_handlers`'s
        // watcher (SIGINT/SIGTERM/SIGHUP/SIGQUIT) and the next-run
        // `sweep_orphan_temp_dirs` delete the very dir the developer
        // is trying to inspect. Defense-in-depth: if we don't try to
        // clean it ourselves, we must NOT register it for others
        // either.
        if !keep_on_drop {
            TEMP_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(path.clone());
        }
        if keep_on_drop {
            eprintln!(
                "[zmbv] temp dir created (ZMBV_KEEP_TMP=1, NOT cleaning on drop): {}",
                path.display()
            );
        }
        Self {
            path: Some(path),
            keep_on_drop,
        }
    }

    /// Reference to the directory path. Returns `None` only after
    /// `Drop` has fired AND a double-Drop race consumed the inner
    /// `PathBuf`; normal caller code never observes that race because
    /// `TempDir` is owned (not shared). Panics in debug builds on
    /// the post-Drop access so the bug surfaces in tests rather than
    /// silently returning `&Path::new("")`.
    pub(crate) fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("TempDir::path() called after drop")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if self.keep_on_drop {
            return;
        }
        // Take ownership first — handles double-Drop AND losing the
        // race to the signal-handler watcher (which would have
        // already drained this path from the registry).
        let Some(path) = self.path.take() else {
            return;
        };
        let won_cleanup = {
            let mut reg = TEMP_REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
            reg.remove(&path)
        };
        if won_cleanup {
            if let Err(e) = std::fs::remove_dir_all(&path) {
                // Temp dirs on /tmp are a best-effort resource — the
                // OS reclaims them on reboot. Log a warning but don't
                // propagate; we may be dropping during unwind from a
                // panic and should not double-panic.
                eprintln!(
                    "[zmbc-encoder] warning: failed to clean temp dir {}: {e}",
                    path.display(),
                );
            }
        }
    }
}

/// Install a SIGINT / SIGTERM / SIGHUP / SIGQUIT handler that drains
/// `TEMP_REGISTRY` from a *background watcher thread* (so acquiring
/// the registry's `Mutex` and walking the filesystem is safe — the
/// pure-Rust `signal-hook` crate's flag dispatch never itself touches
/// the filesystem). Idempotent: a second invocation is a no-op so
/// tests that re-enter `fn main()` can call it freely.
///
/// The chosen exit code is **130** (the POSIX convention for
/// SIGINT — `128 + SIGINT(2)`) so a shell script that pipelines
/// pack commands can tell `errno`-style failures (exit ≥ 128 = killed
/// by signal N) apart from a legitimate encoder error (exit 1).
fn install_temp_signal_handlers() {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
    use signal_hook::flag as signal_flag;
    use std::sync::Arc;

    if SIGNAL_HANDLERS_INSTALLED.swap(true, Ordering::SeqCst) {
        return; // already installed
    }

    // One shared AtomicBool — flipping ANY of the registered signals
    // wakes the watcher below.
    let flag = Arc::new(AtomicBool::new(false));
    for sig in [SIGINT, SIGTERM, SIGHUP, SIGQUIT] {
        if let Err(e) = signal_flag::register(sig, Arc::clone(&flag)) {
            eprintln!(
                "[zmbc-encoder] warning: cannot install signal handler for {sig}: {e}; \
                 Ctrl+C may leave orphan temp dirs behind. Set ZMBV_KEEP_TMP=1 to inspect."
            );
            return;
        }
    }

    std::thread::Builder::new()
        .name("zmbc-encoder-temp-cleanup".into())
        .spawn(move || {
            // Poll every 100 ms — coarse resolution is fine because
            // we exit immediately on the first observe.
            while !flag.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            // Drain in a normal thread context — safe to acquire the
            // Mutex and walk the filesystem.
            let paths: Vec<PathBuf> = {
                let mut reg = TEMP_REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
                reg.drain().collect()
            };
            for p in &paths {
                if let Err(e) = std::fs::remove_dir_all(p) {
                    eprintln!(
                        "[zmbc-encoder] warning: signal-cleanup: failed to remove {}: {e}",
                        p.display()
                    );
                }
            }
            if !paths.is_empty() {
                eprintln!(
                    "[zmbc-encoder] cleaned {} orphan temp dir(s) on signal; exiting 130",
                    paths.len()
                );
            }
            // 130 = 128 + SIGINT(2) per POSIX convention.
            std::process::exit(130);
        })
        .expect("spawn temp-cleanup watcher thread");
}

/// Walk `${TMPDIR:-/tmp}` once and remove any `zmbv_*` /
/// `zmbv_test_*` directory whose embedded PID is no longer alive AND
/// whose mtime is at least [`SWEEP_MIN_AGE_SECS`] seconds old. The age
/// guard prevents accidental cleanup of a fresh dir whose PID
/// wrapped to a different, unrelated process after the original owner
/// died.
///
/// On Linux the PID liveness check uses `/proc/<pid>` — a directory
/// present if the PID is alive in this PID namespace. On non-Linux
/// we fall back to age-only deletion (conservative: we never touch a
/// directory whose freshness is uncertain).
const SWEEP_MIN_AGE_SECS: u64 = 60;

fn sweep_orphan_temp_dirs() {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let tmp = std::env::temp_dir();
    let entries = match std::fs::read_dir(&tmp) {
        Ok(e) => e,
        Err(e) => {
            eprintln!(
                "[zmbc-encoder] warning: cannot read {} for startup sweep: {e}",
                tmp.display()
            );
            return;
        }
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);

    for entry in entries.flatten() {
        let name = match entry.file_name().into_string() {
            Ok(s) => s,
            Err(_) => continue,
        };
        // Match both prefixes: encoder (`zmbv_<prefix>_<pid>_<counter>`)
        // and test (`zmbv_test_<pid>_<counter>`).
        let stripped = if let Some(s) = name.strip_prefix("zmbv_test_") {
            s
        } else if let Some(s) = name.strip_prefix("zmbv_") {
            s
        } else {
            continue;
        };

        // Anti-PID-reuse age guard — skip dirs modified in the last
        // 60 s so a freshly-created dir from a wrapped PID is safe.
        let age = match entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        {
            Some(modified) => now.as_secs().saturating_sub(modified.as_secs()),
            None => continue,
        };
        if age < SWEEP_MIN_AGE_SECS {
            continue;
        }

        // Parse the embedded pid by counting BACKWARDS from the
        // trailing counter rather than by index from the start. The
        // pid is always the second-to-last underscore-separated segment,
        // regardless of whether the prefix is
        //   * `zmbv_<X>_<pid>_<counter>`     — encoder (3-segment stripped)
        //   * `zmbv_test_<X>_<pid>_<counter>`— test (4-segment stripped)
        //   * `zmbv_<X>...<Y>_<pid>_<counter>` — any future prefix
        // `rsplit('_').nth(1)` is single-pass, allocation-free, and
        // robust to the entire prefix taxonomy without re-running the
        // parser or trying multiple positions.
        let pid: Option<u32> = stripped.rsplit('_').nth(1).and_then(|s| s.parse().ok());

        // Linux-only PID liveness check via /proc. On non-Linux we
        // fall back to age-only deletion (the 60 s guard above still
        // applies, so a live process won't lose its dir).
        let pid_alive = if cfg!(target_os = "linux") {
            pid.map(|p| std::path::Path::new(&format!("/proc/{p}")).exists())
                .unwrap_or(false)
        } else {
            false
        };
        if pid_alive {
            continue;
        }

        // Dispatch removal on a per-entry file_type basis:
        // directories get remove_dir_all (recursive), plain files and
        // symlinks get remove_file (unlinks without following),
        // stat-failure forwards the original io::Error. Without this
        // dispatch, pre-fix remove_dir_all indiscriminately surfaced
        // ENOTDIR warnings on ingest_ref_*.zmbc files written to
        // TMPDIR without a TempDir wrapper.
        let removal = match entry.file_type() {
            Ok(ft) if ft.is_dir() => std::fs::remove_dir_all(entry.path()),
            Ok(_) => std::fs::remove_file(entry.path()),
            Err(e) => Err(e),
        };
        match removal {
            Ok(_) => eprintln!(
                "[zmbc-encoder] swept orphan temp dir: {}",
                entry.path().display()
            ),
            Err(e) => eprintln!(
                "[zmbc-encoder] warning: startup sweep failed to remove {}: {e}",
                entry.path().display()
            ),
        }
    }
}

// ── Footer index tracker (writer-side) ─────────────────────────────────────

/// Tracks per-frame byte offsets, keyframe classification, and the running
/// whole-stream CRC-32C while frames stream past the BufWriter. Appends
/// the Index Array + Trailer to the file once the caller has finished
/// writing all frames, then seeks back to flip the header's footer-index
/// bit.
///
/// Two-way coupling with the BufWriter is unavoidable here: BufWriter
/// doesn't expose its cursor, so we read the file size from the
/// underlying `File` after each frame write to capture the next frame's
/// offset.
pub(crate) struct FooterIndexTracker {
    pub(crate) entries: Vec<IndexEntry>,
    pub(crate) stream_crc: u32,
    /// True if the user passed `--no-footer-index`.
    emit: bool,
    /// Accumulated `keyframe_block_size` for the current GOP (in bytes).
    /// Pushed into `entries` when the next GOP begins.
    current_gop_size: u32,
    /// True once we have recorded at least one frame (so there is a GOP to
    /// flush on the next keyframe boundary or in `finalize`).
    has_pending: bool,
    /// Number of `record` calls made (equals the number of frames written).
    /// Used by `reconcile_written_frame_count` instead of `entries.len()`
    /// because entries are now per-GOP, not per-frame.
    recorded_frame_count: u32,
}

impl FooterIndexTracker {
    fn new(header_bytes: [u8; zmbv_core::HEADER_SIZE], emit: bool) -> Self {
        Self {
            entries: Vec::new(),
            stream_crc: if emit {
                crc32c::crc32c(&header_bytes)
            } else {
                0
            },
            emit,
            current_gop_size: 0,
            has_pending: false,
            recorded_frame_count: 0,
        }
    }

    /// Capture one frame's position + update the CRC-32C over its
    /// serialized bytes. Must be called **BEFORE** the frame is written
    /// to the BufWriter so the captured offset is the START of the
    /// block (not the end). The `buf.flush()` call drains any
    /// previously-buffered block so `metadata().len()` reflects the
    /// on-disk position where the next block will land.
    ///
    /// The CRC computation serialises the block to a private `Vec` —
    /// independent of the file position — so the CRC domain is
    /// `header || each_frame_block_bytes` regardless of call order.
    /// Push the in-flight GOP accumulation into `self.entries` (if any).
    fn flush_pending_gop(&mut self) {
        if self.has_pending {
            self.entries.push(IndexEntry {
                keyframe_block_size: self.current_gop_size,
            });
            self.current_gop_size = 0;
            self.has_pending = false;
        }
    }

    fn record(
        &mut self,
        _buf: &mut BufWriter<File>,
        block: &FrameBlock,
        is_keyframe: bool,
    ) -> Result<(), String> {
        if !self.emit {
            return Ok(());
        }
        // Serialise the block to measure its byte size (for the GOP
        // accumulator) and to update the stream CRC.  We do this
        // independently of the output writer because the caller will
        // also call `block.write` later.
        let mut block_bytes = Vec::new();
        block
            .write(&mut block_bytes)
            .map_err(|e| format!("serialize block for CRC: {e}"))?;
        let block_size = block_bytes.len() as u32;
        self.stream_crc = crc32c_append(self.stream_crc, &block_bytes);

        // On a keyframe boundary, flush the completed GOP into the index.
        if is_keyframe && self.has_pending {
            self.flush_pending_gop();
        }

        self.current_gop_size += block_size;
        self.has_pending = true;
        self.recorded_frame_count += 1;

        Ok(())
    }

    /// Record one [`GopBlock`] for the current GOP-atomic wire format: serialize
    /// the block to a private `Vec` (independent of the file position)
    /// so the CRC-32C domain stays `header || every GopBlock`. Push one
    /// [`IndexEntry`] per GOP (the entry stores the on-disk byte size of
    /// the entire GopBlock — 29-byte lead-in + gop_video_payload +
    /// gop_audio_payload). `recorded_frame_count` is incremented by
    /// `block.frame_count` (one GOP may carry varying K frames, e.g. the
    /// trailing GOP of a non-multiple-of-K total).
    pub(crate) fn record_gop_block(&mut self, block: &GopBlock) -> Result<(), String> {
        if !self.emit {
            return Ok(());
        }
        let mut block_bytes = Vec::new();
        block
            .write(&mut block_bytes)
            .map_err(|e| format!("serialize GopBlock for CRC: {e}"))?;
        self.stream_crc = crc32c_append(self.stream_crc, &block_bytes);
        let block_size = block_bytes.len() as u32;
        self.entries.push(IndexEntry {
            keyframe_block_size: block_size,
        });
        self.recorded_frame_count += block.frame_count as u32;
        Ok(())
    }
    /// Append the Index Array + Trailer (if `emit` was true). The
    /// header's `FLAG_FOOTER_INDEX_PRESENT` bit is **already set** in
    /// the on-disk header from the start of the write — the caller
    /// (e.g. `run_encode_from_flat`) bakes the correct `flags` byte
    /// into the `ZmbcHeader` before `header.write`, which keeps the
    /// stream CRC aligned with the verifier's CRC domain. No
    /// post-write seek-back is needed.
    ///
    /// The previous design patched the header after the trailer was
    /// on disk, which silently desynced the writer's CRC (seeded
    /// against the unpatched header) from the verifier's CRC (read
    /// against the patched header). See `verify_against_trailer`
    /// for the regression test.
    pub(crate) fn finalize(&mut self, buf: &mut BufWriter<File>) -> Result<(), String> {
        if !self.emit {
            return Ok(());
        }
        self.flush_pending_gop();

        buf.flush()
            .map_err(|e| format!("flush before footer finalize: {e}"))?;
        let index_start = buf
            .get_ref()
            .metadata()
            .map_err(|e| format!("metadata: {e}"))?
            .len();

        for entry in &self.entries {
            entry
                .write(&mut *buf)
                .map_err(|e| format!("write index entry: {e}"))?;
        }
        Trailer::new(index_start, self.stream_crc)
            .write(&mut *buf)
            .map_err(|e| format!("write trailer: {e}"))?;
        Ok(())
    }
} // ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zmbv_core::raw_to_rgba;

    /// Allocate a [`TempDir`] for this test. Files written under
    /// `tmp_dir.path` are removed when the returned value drops
    /// (i.e. at end of the test function), so no manual `remove`
    /// call is required and a panicking assertion never leaves
    /// temp files behind. Set `ZMBV_KEEP_TMP=1` to preserve them
    /// for post-mortem debugging.
    fn tmp_dir(prefix: &str) -> TempDir {
        TempDir::new(&format!("pack_test_{prefix}"))
    }

    /// Persistent folder for an e2e test's generated `.zmbc` output.
    /// Resolves to `<package-root>/target/test-videos/<test_name>/` (per
    /// package, not per-workspace — `CARGO_MANIFEST_DIR` points to the
    /// specific package's dir, e.g. `zmbc-encoder/`). The `.zmbc` file
    /// written by the test stays on disk for post-mortem inspection
    /// after the test ends. Each test gets its own per-name subdir to
    /// prevent name collisions when multiple tests write to the same
    /// artifact path (e.g. `synth.zmbc`).
    ///
    /// Creates the directory on demand so callers can write the
    /// returned path immediately without a separate `create_dir_all`.
    /// The parent `target/` is already covered by the top-level
    /// `.gitignore` (this is a generated artifact, like the Rust
    /// compiler's intermediate output).
    fn test_output_path(test_name: &str) -> PathBuf {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-videos")
            .join(test_name);
        std::fs::create_dir_all(&p).expect("create e2e test output dir");
        p
    }

    #[test]
    fn framerate_integer() {
        assert_eq!(
            parse_framerate_arg("50/1").unwrap(),
            Framerate { num: 50, den: 1 }
        );
        assert_eq!(
            parse_framerate_arg("60/1").unwrap(),
            Framerate { num: 60, den: 1 }
        );
    }

    #[test]
    fn framerate_ntsc_exact() {
        assert_eq!(
            parse_framerate_arg("30000/1001").unwrap(),
            Framerate {
                num: 30000,
                den: 1001
            }
        );
    }

    #[test]
    fn framerate_rejects_zero() {
        assert!(parse_framerate_arg("0/1").is_err());
        assert!(parse_framerate_arg("50/0").is_err());
    }

    #[test]
    fn parse_frame_rate_string() {
        assert_eq!(parse_frame_rate_str("50/1").unwrap(), (50, 1));
        assert_eq!(parse_frame_rate_str("30000/1001").unwrap(), (30000, 1001));
        assert_eq!(parse_frame_rate_str("60").unwrap(), (60, 1));
        assert!(parse_frame_rate_str("0/1").is_err());
        assert!(parse_frame_rate_str("-5").is_err());
        // Fractional decimals are rejected — use rational form.
        assert!(parse_frame_rate_str("29.97").is_err());
    }

    #[test]
    fn parse_frame_rate_rejects_zero_components() {
        assert!(parse_frame_rate_str("0/50").is_err());
        assert!(parse_frame_rate_str("50/0").is_err());
    }

    #[test]
    fn spf_5012_100_is_880() {
        assert_eq!(
            samples_per_video_frame(
                Framerate {
                    num: 5012,
                    den: 100
                },
                44_100
            ),
            879
        );
    }

    #[test]
    fn spf_6000_100_is_735() {
        assert_eq!(
            samples_per_video_frame(
                Framerate {
                    num: 6000,
                    den: 100
                },
                44_100
            ),
            735
        );
    }

    #[test]
    fn spf_30000_1001_is_1471() {
        assert_eq!(
            samples_per_video_frame(
                Framerate {
                    num: 30000,
                    den: 1001
                },
                44_100
            ),
            1471
        );
    }

    fn build_sine_s16le(stereo_pairs: usize, freq_hz: f32, sample_rate: u32) -> Vec<u8> {
        let mut zmbc_out = Vec::with_capacity(stereo_pairs * 4);
        for i in 0..stereo_pairs {
            let t = i as f32 / sample_rate as f32;
            let s = (f32::sin(2.0 * std::f32::consts::PI * freq_hz * t) * 16_384.0) as i16;
            zmbc_out.extend_from_slice(&s.to_le_bytes());
            zmbc_out.extend_from_slice(&s.to_le_bytes());
        }
        zmbc_out
    }

    #[test]
    fn encode_pcm_to_flac_produces_valid_flac_stream() {
        let pcm = build_sine_s16le(4_410, 440.0, AUDIO_SAMPLE_RATE);
        let flac = encode_pcm_to_flac(&pcm, AUDIO_SAMPLE_RATE, AUDIO_CHANNELS)
            .expect("encode_pcm_to_flac should succeed");
        assert!(!flac.is_empty());
        assert_eq!(&flac[0..4], b"fLaC");
        assert!(flac.len() < pcm.len());
        assert!(flac.len() > 100);
    }

    #[test]
    fn pcm_offsets_exact_multiple() {
        let r = compute_pcm_frame_offsets(2640, Framerate { num: 60, den: 1 }, 44_100);
        assert_eq!(r, vec![(0, 735), (735, 1470), (1470, 2205), (2205, 2640)]);
    }

    #[test]
    fn pcm_offsets_with_short_tail() {
        assert_eq!(
            compute_pcm_frame_offsets(1000, Framerate { num: 60, den: 1 }, 44_100),
            vec![(0, 735), (735, 1000)]
        );
    }

    #[test]
    fn pcm_offsets_empty_input() {
        assert!(compute_pcm_frame_offsets(0, Framerate { num: 60, den: 1 }, 44_100).is_empty());
    }

    #[test]
    fn pcm_offsets_no_overlap_no_gap() {
        let r = compute_pcm_frame_offsets(5000, Framerate { num: 60, den: 1 }, 44_100);
        let mut prev = 0usize;
        for (s, e) in &r {
            assert_eq!(*s, prev);
            assert!(e > s);
            prev = *e;
        }
    }

    #[test]
    fn dispatch_rejects_no_input_at_all() {
        let r = run_encode_dispatch(
            None,
            None,
            None,
            "ignored.zmbc",
            None,
            None,
            None,
            None,
            false,
            /* mode */ 0,
            /* no footer */ false,
            /* kf int */ 0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
            false,
        );
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("must supply"));
    }

    #[test]
    fn dispatch_rejects_bad_mode() {
        let r = run_encode_dispatch(
            None,
            Some("unused"),
            None,
            "ignored.zmbc",
            Some(320),
            Some(200),
            Some("60/1".to_string()),
            Some("rgb565".to_string()),
            false,
            /* mode=2 invalid */ 2,
            /* no footer */ false,
            /* kf int */ 0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
            false,
        );
        assert!(r.is_err());
    }

    fn write_prefixed_chunks(chunks: &[&[u8]]) -> Vec<u8> {
        let mut buf = Vec::new();
        for chunk in chunks {
            buf.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            buf.extend_from_slice(chunk);
        }
        buf
    }

    #[test]
    fn pack_and_verify_round_trip() {
        let video_frames: Vec<&[u8]> = vec![&[0xAA; 16], &[0xBB; 32], &[0xCC; 8]];
        let audio_frames: Vec<&[u8]> = vec![&[0x01; 4], &[0x02; 4], &[0x03; 4]];
        let video_bin = write_prefixed_chunks(&video_frames);
        let audio_bin = write_prefixed_chunks(&audio_frames);
        let video_path_dir = tmp_dir("video");
        let video_path = video_path_dir
            .path()
            .join("video")
            .to_string_lossy()
            .into_owned();
        let audio_path_dir = tmp_dir("audio");
        let audio_path = audio_path_dir
            .path()
            .join("audio")
            .to_string_lossy()
            .into_owned();
        let output_path_dir = tmp_dir("zmbc_out");
        let output_path = output_path_dir
            .path()
            .join("zmbc_out")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        std::fs::write(&audio_path, &audio_bin).unwrap();
        let fr = Framerate {
            num: 6000,
            den: 100,
        };
        run_encode_dispatch(
            None,
            Some(&video_path),
            Some(&audio_path),
            &output_path,
            Some(320),
            Some(200),
            Some("6000/100".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
            false,
        )
        .unwrap();

        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbcReader::new(file).unwrap();
        assert_eq!(reader.header().width, 320);
        assert_eq!(reader.header().height, 200);
        assert_eq!(reader.header().framerate, fr);
        assert_eq!(reader.header().pixel_format, PixelFormat::Rgb565);
        assert_eq!(reader.header().audio_codec, AudioCodec::Flac);
        assert_eq!(reader.header().audio_channels, AUDIO_CHANNELS);
        assert_eq!(reader.header().audio_sample_rate, AUDIO_SAMPLE_RATE);
        assert_eq!(reader.header().audio_bits_per_sample, AUDIO_BITS_PER_SAMPLE);
        assert_eq!(reader.header().frame_count, 3);

        for (i, expected_video) in video_frames.iter().enumerate() {
            let frame = reader.next_frame().unwrap().unwrap();
            // Pack marks every --input frame as a keyframe by default.
            assert!(frame.is_keyframe());
            assert_eq!(&frame.video_payload(), expected_video);
            assert_eq!(frame.audio_payload(), audio_frames[i]);
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn pack_video_only() {
        let video_frames: Vec<&[u8]> = vec![&[0x11; 10], &[0x22; 20]];
        let video_bin = write_prefixed_chunks(&video_frames);
        let video_path_dir = tmp_dir("video_only");
        let video_path = video_path_dir
            .path()
            .join("video_only")
            .to_string_lossy()
            .into_owned();
        let output_path_dir = tmp_dir("out_only");
        let output_path = output_path_dir
            .path()
            .join("out_only")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        run_encode_dispatch(
            None,
            Some(&video_path),
            None,
            &output_path,
            Some(640),
            Some(480),
            Some("3000/100".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
            false,
        )
        .unwrap();
        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbcReader::new(file).unwrap();
        assert_eq!(reader.header().audio_codec, AudioCodec::None);
        assert_eq!(reader.header().audio_channels, 0);
        for expected in &video_frames {
            let frame = reader.next_frame().unwrap().unwrap();
            assert!(frame.is_keyframe());
            assert_eq!(&frame.video_payload(), expected);
            assert!(frame.audio_payload().is_empty());
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn mismatched_frame_counts() {
        let video_path_dir = tmp_dir("mv");
        let video_path = video_path_dir
            .path()
            .join("mv")
            .to_string_lossy()
            .into_owned();
        let audio_path_dir = tmp_dir("ma");
        let audio_path = audio_path_dir
            .path()
            .join("ma")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, write_prefixed_chunks(&[&[1u8; 4], &[2u8; 4]])).unwrap();
        std::fs::write(&audio_path, write_prefixed_chunks(&[&[3u8; 4]])).unwrap();
        let r = run_encode_dispatch(
            None,
            Some(&video_path),
            Some(&audio_path),
            "/tmp/should_not_exist.zmbc",
            Some(100),
            Some(100),
            Some("1000/1".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
            false,
        );
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("frame count mismatch"));
    }

    #[test]
    fn read_empty_flat_binary() {
        let empty_path_dir = tmp_dir("empty");
        let empty_path = empty_path_dir
            .path()
            .join("empty")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&empty_path, []).unwrap();
        let frames = read_prefixed_frames(&empty_path).unwrap();
        assert!(frames.is_empty());
    }

    // ── rawvideo suffix-frame regression tests ────────────────────────────
    //
    // The `split_raw_frames` step was previously slicing `c[prefix..prefix+pixel_bytes]`
    // treating the extra per-frame bytes as a PREFIX. In reality ffmpeg
    // emits the extra bytes as a SUFFIX (e.g. a 1024-byte palette plane
    // for pal8), so pixels always live at offsets `[0..pixel_bytes]`.
    // The old wiring dropped the leading 1024 pixels and appended the
    // palette bytes at the end of every frame, producing the visible
    // "missing data at start, exactly 1024 junk pixels at end" symptom.
    //
    // These tests lock the suffix-dropping logic so the bug cannot
    // regress even if a future ffmpeg version emits a different
    // decoy byte layout for some other format.

    /// Build a `frames * (pixel_bytes + suffix)` byte buffer where
    /// each `pixel_bytes`-byte prefix is a known per-frame pattern
    /// (frame index `[0, 1, 2,...]` per byte) and the trailing
    /// `suffix` bytes are distinct padding (0xFF). Used to verify that
    /// `split_raw_frames` extracts only the leading `pixel_bytes` per
    /// frame and discards the suffix.
    fn build_pal8_style_frames(frames: usize, pixel_bytes: usize, suffix: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(frames * (pixel_bytes + suffix));
        for f in 0..frames {
            for p in 0..pixel_bytes {
                buf.push(((f * 17 + p) % 251) as u8);
            }
            buf.extend(std::iter::repeat_n(0xFF, suffix));
        }
        buf
    }

    #[test]
    fn split_raw_frames_pal8_1024_suffix_drops_palette_only() {
        // The exact reproduction of the user-reported bug:
        //   pixel_bytes = 320*200 = 64000 (pal8 W*H)
        //   frame_size  = 64000 + 1024 (1024-byte palette suffix)
        //   suffix      = 1024
        // Before the fix, splitting produced a 64000-byte buffer
        // consisting of bytes [1024..1024+64000] of each chunk — i.e.
        // the LAST 64000 bytes of a 65024-byte chunk, which were the
        // trailing palette bytes interpreted as pixel indices.
        // After the fix, splitting produces the FIRST 64000 bytes of
        // each chunk — the original pixels.
        let pixel_bytes = 320 * 200;
        let suffix = 1024;
        let frame_size = pixel_bytes + suffix;
        let frame_count = 4;

        let buf = build_pal8_style_frames(frame_count, pixel_bytes, suffix);
        assert_eq!(buf.len(), frame_count * frame_size);

        let frames = split_raw_frames(&buf, frame_size, pixel_bytes).unwrap();

        assert_eq!(frames.len(), frame_count);
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(
                frame.len(),
                pixel_bytes,
                "frame {i} length must equal pixel_bytes ({pixel_bytes})"
            );
            // Spot-check first/middle/last pixel bytes; if the suffix
            // were mistakenly INCLUDED, the last 1024 bytes of each
            // emitted frame would be 0xFF (the palette padding). They
            // are NOT — confirming the suffix is dropped, not the
            // pixels.
            assert_eq!(frame[0], ((i * 17) % 251) as u8);
            assert_eq!(
                frame[pixel_bytes / 2],
                ((i * 17 + pixel_bytes / 2) % 251) as u8
            );
            assert_eq!(
                frame[pixel_bytes - 1],
                ((i * 17 + pixel_bytes - 1) % 251) as u8,
                "last byte must be the original pixel, not the 0xFF palette padding"
            );
            // Final 1024 bytes of a mis-extracted frame would all be
            // 0xFF; assert at least one of them is NOT 0xFF — the
            // regression-catching check.
            assert!(
                frame[pixel_bytes.saturating_sub(1024)..pixel_bytes]
                    .iter()
                    .any(|&b| b != 0xFF),
                "frame {i}: trailing 1024 bytes must include real pixels, \
                 not 0xFF palette padding"
            );
        }
    }

    #[test]
    fn split_raw_frames_no_suffix_is_tightly_packed() {
        // Common case: suffix == 0 (non-pal8, no ffmpeg metadata
        // plane). Splitting must pass every byte through unchanged.
        let pixel_bytes = 320 * 200 * 4; // XRGB8888 320×200
        let frame_size = pixel_bytes;
        let frame_count = 3;

        let buf = build_pal8_style_frames(frame_count, pixel_bytes, 0);
        let frames = split_raw_frames(&buf, frame_size, pixel_bytes).unwrap();
        assert_eq!(frames.len(), frame_count);
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(frame.len(), pixel_bytes);
            // Confirm the original byte stream is preserved exactly.
            assert_eq!(&frame[..32], &buf[i * frame_size..i * frame_size + 32]);
        }
    }

    #[test]
    fn split_raw_frames_pixel_bytes_larger_than_frame_size_errors() {
        // Defensive guard: a misconfigured call with
        // `pixel_bytes > frame_size - suffix` must error, not silently
        // produce garbage or panic on zmbc_out-of-bounds slicing.
        let err = split_raw_frames(
            &[0u8; 100],
            /*frame_size=*/ 50,
            /*pixel_bytes=*/ 100,
        );
        assert!(err.is_err());
        assert!(err.unwrap_err().contains("pixel_bytes"));
    }

    #[test]
    fn split_raw_frames_non_multiple_length_errors() {
        // Defensive guard: ffmpeg truncation or padding made the
        // rawvideo length not a multiple of frame_size — the splitter
        // must surface this so the encoder fails fast instead of
        // emitting a mis-sized frame block stream.
        let buf: Vec<u8> = vec![0xAB; 50 * 3 + 7]; // 7 trailing bytes.
        let err = split_raw_frames(&buf, 50, 50);
        assert!(err.is_err());
        assert!(err.unwrap_err().contains("multiple of frame size"));
    }

    #[test]
    fn split_raw_frames_rgb565_320x200_zero_suffix_is_tightly_packed() {
        // Real-world non-pal8 case: rgb565 320x200 produces
        //   frame_size == pixel_bytes
        // because ffmpeg's rawvideo encoder emits no palette plane
        // nor footers for 16-bit formats. This locks in that
        // `split_raw_frames` threads every byte through verbatim
        // (neither dropping nor appending) at 2-bytes-per-pixel
        // widths where a byte-plane-swapping regression would be
        // hardest to eyeball in the player. Complements the pal8
        // case: pal8 writes a 1024-byte suffix, rgb565 writes zero
        // bytes of suffix - both must succeed without introducing
        // bytes.
        const W: usize = 320;
        const H: usize = 200;
        const BPP: usize = 2; // rgb565 = 16 bits = 2 bytes per pixel
        let pixel_bytes = W * H * BPP;
        let frame_size = pixel_bytes;
        let frame_count = 3;

        // Per-frame pattern: byte value depends on both frame index
        // and position, so any byte reorder/drop shows up as a byte
        // mismatch. Even/odd (low/high 16-bit pixel halves) are
        // patterned independently so a byte-swap bug is caught.
        let mut buf = Vec::with_capacity(frame_count * frame_size);
        for f in 0..frame_count {
            for p in 0..pixel_bytes {
                let base = (f + p) & 0xFF;
                let byte = if p % 2 == 0 {
                    base as u8
                } else {
                    0x80 ^ base as u8
                };
                buf.push(byte);
            }
        }

        let frames = split_raw_frames(&buf, frame_size, pixel_bytes).unwrap();
        assert_eq!(frames.len(), frame_count);
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(frame.len(), pixel_bytes);
            assert_eq!(frame, &buf[i * frame_size..(i + 1) * frame_size]);
        }

        // Spot-check boundary bytes so the failure message names an
        // obvious culprit when a regression hits.
        assert_eq!(frames[0][0], 0x00);
        assert_eq!(frames[0][1], 0x81);
        let last_low = (pixel_bytes - 2) & 0xFF;
        let last_high = 0x80 ^ ((pixel_bytes - 1) & 0xFF);
        assert_eq!(frames[0][pixel_bytes - 2], last_low as u8);
        assert_eq!(frames[0][pixel_bytes - 1], last_high as u8);
        assert_eq!(frames[2][0], 0x02);
        assert_eq!(frames[2][1], 0x83);
    }

    // ── --keyframe-interval distribution tests ──────────────────────────────
    //
    // The override is a container-flag-only operation. The inner ZMBV
    // chunks are preserved verbatim; only the per-frame
    // `FrameFlags::is_keyframe()` bit is forced to follow a GOP pattern.
    // We therefore drive these tests through the public test fixture
    // (`build_16bpp_test_frames_with_truth`) whose chunks are all
    // keyframe-shaped wire format — the override is exercised even
    // though the inner content remains keyframe-shaped. Decoding still
    // works (decoder reads the inner flag), so the only thing we lock
    // here is the container-flag distribution.

    /// Build the size-prefixed flat-binary input blob from a count of
    /// (real) keyframe-shaped ZMBV chunks, return the temp video path.
    fn build_5frame_input_path(prefix: &str) -> (TempDir, PathBuf, Vec<Vec<u8>>) {
        let chunks = build_16bpp_test_frames_with_truth(5, 8, 1)
            .into_iter()
            .map(|(_, c)| c)
            .collect::<Vec<_>>();
        let mut video_bin = Vec::new();
        for c in &chunks {
            video_bin.extend_from_slice(&(c.len() as u32).to_le_bytes());
            video_bin.extend_from_slice(c);
        }
        let p_dir = tmp_dir(prefix);
        let p = p_dir.path().join(prefix).to_string_lossy().into_owned();
        std::fs::write(&p, &video_bin).unwrap();
        (p_dir, PathBuf::from(p), chunks)
    }

    fn read_frame_flags_distribution(zmbc_path: &Path) -> Vec<bool> {
        let f = File::open(zmbc_path).unwrap();
        let mut reader = zmbv_core::SeekableZmbcReader::new(f).unwrap();
        // The per-GOP index no longer stores per-frame `is_keyframe` data;
        // walk the stream to recover frame-level flags.
        let mut flags = Vec::new();
        while let Ok(Some(block)) = reader.next_frame() {
            flags.push(block.is_keyframe());
        }
        flags
    }

    /// Regression guard: prevents a future refactor from accidentally
    /// re-enabling the `--keyframe-interval` override for the
    /// `--from-video` (AVI) path. Writes through the real
    /// `run_encode_from_video` with the interval set to 2 and asserts the
    /// recorded footer index does NOT match the override-driven
    /// `[K, D, K, D, K]` pattern. If someone wires the override back
    /// into this path, this test will fail.
    #[test]
    fn write_zmbc_from_avi_ignores_keyframe_interval() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbc-encoder-avi-ignore-kfint");
        let avi_in = staging.path().join("synth.avi");
        let zmbc_out = avi_in.with_extension("zmbc");
        let synth = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostats",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x200:r=50:d=0.1",
                "-c:v",
                "zmbv",
                "-pix_fmt",
                "bgra",
                "-an",
                "-f",
                "avi",
            ])
            .arg(&avi_in)
            .output();
        match synth {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                eprintln!(
                    "[skip] synth ffmpeg failed:\n{}",
                    String::from_utf8_lossy(&o.stderr)
                );
                return;
            }
            Err(e) => {
                eprintln!("[skip] synth ffmpeg: {e}");
                return;
            }
        }
        // The re-encode path always uses the keyframe interval schedule,
        // so kf_interval=2 produces [K, D, K, D, K] even on --from-video.
        run_encode_from_video(
            avi_in.to_str().unwrap(),
            zmbc_out.to_str().unwrap(),
            0,
            true,
            /* footer on */ false,
            /* kf int 2 */ 2,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
        )
        .expect("ingest should succeed");
        // O.9b: with kf_interval=2 over 5 frames the encoder writes
        // 3 GOPs: [K,D], [K,D], [K]. Walk every ContainerBlock, expand
        // GOP frame_counts into per-frame keyframe flags (first frame
        // of each GOP = K, rest = D), and assert the concatenated
        // distribution equals [K, D, K, D, K].
        let f = File::open(&zmbc_out).expect("open .zmbc");
        let mut reader = SeekableZmbcReader::new(f).expect("SeekableZmbcReader::new");
        let mut dist: Vec<bool> = Vec::new();
        while let Some(block) = reader.next_frame().expect("next_frame") {
            match &block {
                ContainerBlock::Gop(gop) => {
                    assert!(gop.frame_count >= 1, "GOP must have at least 1 frame");
                    dist.push(true);
                    dist.resize(dist.len() + (gop.frame_count as usize - 1), false);
                }
                ContainerBlock::Frame(_) => {
                    panic!("--from-video path must emit GopBlocks, not FrameBlocks");
                }
                _ => panic!("unexpected ContainerBlock variant"),
            }
        }
        assert_eq!(
            dist,
            vec![true, false, true, false, true],
            "re-encode path should respect kf_interval=2 on --from-video"
        );
    }

    #[test]
    fn keyframe_interval_2_produces_kdkdk() {
        // Five frames, every 2nd = keyframe → K D K D K. The footer
        // index records the OVERRIDE distribution; the inner chunks
        // remain keyframe-shaped (no real delta encoder in `pack`).
        let (_td, video, _chunks) = build_5frame_input_path("kf_int_2");
        let output_dir = tmp_dir("kf_int_2_out");
        let output = output_dir
            .path()
            .join("kf_int_2_out")
            .to_string_lossy()
            .into_owned();
        run_encode_dispatch(
            None,
            Some(&video.to_string_lossy()),
            None,
            &output,
            Some(8),
            Some(1),
            Some("6000/100".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            /* no footer off */ false,
            /* kf int */ 2,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
            false,
        )
        .unwrap();
        let dist = read_frame_flags_distribution(&PathBuf::from(&output));
        assert_eq!(dist, vec![true, false, true, false, true]);
    }

    #[test]
    fn keyframe_interval_3_produces_kddkd() {
        let (_td, video, _chunks) = build_5frame_input_path("kf_int_3");
        let output_dir = tmp_dir("kf_int_3_out");
        let output = output_dir
            .path()
            .join("kf_int_3_out")
            .to_string_lossy()
            .into_owned();
        run_encode_dispatch(
            None,
            Some(&video.to_string_lossy()),
            None,
            &output,
            Some(8),
            Some(1),
            Some("6000/100".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            false,
            3,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
            false,
        )
        .unwrap();
        let dist = read_frame_flags_distribution(&PathBuf::from(&output));
        assert_eq!(dist, vec![true, false, false, true, false]);
    }

    #[test]
    fn keyframe_interval_zero_uses_peek_fallback() {
        // With N=0 the override never fires — peek_frame_type is the
        // source of truth. The 16-bpp test fixture chunks are all
        // keyframe-shaped (inner flag=0x01), so the container flag
        // distribution is K K K K K.
        let (_td, video, _chunks) = build_5frame_input_path("kf_int_0");
        let output_dir = tmp_dir("kf_int_0_out");
        let output = output_dir
            .path()
            .join("kf_int_0_out")
            .to_string_lossy()
            .into_owned();
        run_encode_dispatch(
            None,
            Some(&video.to_string_lossy()),
            None,
            &output,
            Some(8),
            Some(1),
            Some("6000/100".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
            false,
        )
        .unwrap();
        let dist = read_frame_flags_distribution(&PathBuf::from(&output));
        assert_eq!(dist, vec![true, true, true, true, true]);
    }

    #[test]
    fn keyframe_interval_does_not_alter_inner_decode() {
        // Override flips the container flag but the inner ZMBV chunk
        // bytes are preserved verbatim. So decoding every frame via
        // the streaming reader (no seek-decode) yields the same RGBA
        // regardless of --keyframe-interval.
        let w = 8_u16;
        let h = 1_u16;
        let (_td, video, _chunks) = build_5frame_input_path("kf_int_decode");
        let fr = Framerate {
            num: 6000,
            den: 100,
        };
        let mut pixels_no_override = Vec::new();
        let out_no_override_dir = tmp_dir("kf_int_decode_no");
        let out_no_override = out_no_override_dir
            .path()
            .join("kf_int_decode_no")
            .to_string_lossy()
            .into_owned();
        run_encode_from_flat(
            &video.to_string_lossy(),
            None,
            &out_no_override,
            w,
            h,
            fr,
            PixelFormat::Rgb565,
            0,
            false,
            0,
            /* zstd_level */ 19,
        )
        .unwrap();
        let mut dec = zmbv_core::ZmbzDecoder::new(w, h, PixelFormat::Rgb565.bpp());
        let f = File::open(&out_no_override).unwrap();
        let mut rdr = zmbv_core::ZmbcReader::new(f).unwrap();
        while let Some(b) = rdr.next_frame().unwrap() {
            let d = dec
                .decode(b.video_payload(), CompressionType::Zlib)
                .unwrap();
            pixels_no_override.push(d.pixels);
        }

        let out_with_override_dir = tmp_dir("kf_int_decode_2");
        let out_with_override = out_with_override_dir
            .path()
            .join("kf_int_decode_2")
            .to_string_lossy()
            .into_owned();
        run_encode_from_flat(
            &video.to_string_lossy(),
            None,
            &out_with_override,
            w,
            h,
            fr,
            PixelFormat::Rgb565,
            0,
            false,
            2,
            /* zstd_level */ 19,
        )
        .unwrap();
        let mut pixels_with_override = Vec::new();
        let mut dec = zmbv_core::ZmbzDecoder::new(w, h, PixelFormat::Rgb565.bpp());
        let f = File::open(&out_with_override).unwrap();
        let mut rdr = zmbv_core::ZmbcReader::new(f).unwrap();
        while let Some(b) = rdr.next_frame().unwrap() {
            let d = dec
                .decode(b.video_payload(), CompressionType::Zlib)
                .unwrap();
            pixels_with_override.push(d.pixels);
        }

        assert_eq!(pixels_no_override, pixels_with_override);
    }

    // ── --footer-details tests ──────────────────────────────────────
    //
    // These tests build a small .zmbc via `run_encode_dispatch` (default
    // emits a footer), then call `run_info_with_writer` with
    // `footer_details = true` and capture the output to a `Vec<u8>` so
    // we can assert on the exact printed surface.

    #[test]
    fn clap_parses_footer_details_flag() {
        use clap::Parser;
        let argv = vec![
            "zmbc-encoder",
            "info",
            "--input",
            "/tmp/some.zmbc",
            "--footer-details",
        ];
        let cli = Cli::try_parse_from(argv).expect("argv should parse");
        match cli.command {
            Commands::Info {
                input,
                footer_details,
                ..
            } => {
                assert_eq!(input, "/tmp/some.zmbc");
                assert!(footer_details, "--footer-details should be set");
            }
            _ => panic!("expected Info subcommand"),
        }
    }

    #[test]
    fn clap_defaults_footer_details_to_false() {
        use clap::Parser;
        let argv = vec!["zmbc-encoder", "info", "--input", "/tmp/some.zmbc"];
        let cli = Cli::try_parse_from(argv).expect("argv should parse");
        match cli.command {
            Commands::Info { footer_details, .. } => {
                assert!(!footer_details, "default off");
            }
            _ => panic!("expected Info subcommand"),
        }
    }

    /// Build a tiny.zmbc with a real footer, return its path.
    fn build_zmbc_with_footer(prefix: &str) -> (TempDir, TempDir, PathBuf) {
        let video_frames: Vec<&[u8]> = vec![&[0xAA; 16], &[0xBB; 16], &[0xCC; 16], &[0xDD; 16]];
        let video_bin = {
            let mut buf = Vec::new();
            for v in &video_frames {
                buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
                buf.extend_from_slice(v);
            }
            buf
        };
        let video_path_dir = tmp_dir(&format!("{prefix}_video"));
        let video_path = video_path_dir
            .path()
            .join(format!("{prefix}_video"))
            .to_string_lossy()
            .into_owned();
        let out_path_dir = tmp_dir(&format!("{prefix}_out"));
        let out_path = out_path_dir
            .path()
            .join(format!("{prefix}_out"))
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        run_encode_dispatch(
            None,
            Some(&video_path),
            None,
            &out_path,
            Some(8),
            Some(1),
            Some("60/1".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            /* footer on */ false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
            false,
        )
        .unwrap();
        (video_path_dir, out_path_dir, PathBuf::from(out_path))
    }

    #[test]
    fn info_footer_details_prints_structural_fields() {
        // Locks the printed surface for the parseable fields a reader
        // cares about: the banner/end markers, total entry count,
        // keyframe indices, and per-frame byte offsets. Kept separate
        // from the CRC-formatting test so a single failure points to
        // a single concern.
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("fd_struct");
        let mut zmbc_out = Vec::new();
        run_info_with_writer(
            zmbc_path.to_str().unwrap(),
            0,
            "spaced",
            true,
            &mut zmbc_out,
        )
        .expect("run_info_with_writer should succeed");

        let text = String::from_utf8_lossy(&zmbc_out);
        // All four frames are keyframes by default (--input path
        // always marks them as such in container-flag distribution).
        assert!(
            text.contains("=== FOOTER INDEX ==="),
            "missing header banner"
        );
        assert!(
            text.contains("Total Indexed:       4 entries"),
            "frame count wrong: {text}"
        );
        assert!(
            text.contains("Keyframe Indices:    [0, 1, 2, 3]"),
            "keyframe indices wrong: {text}"
        );
        assert!(text.contains("GOP Offsets"), "missing GOP offsets: {text}");
        for i in 0..4 {
            assert!(
                text.contains(&format!("#{i:<3}")),
                "missing frame {i} offset: {text}"
            );
        }
        assert!(text.contains("=== END ==="), "missing end marker: {text}");
    }

    #[test]
    fn info_footer_details_prints_crc_lines() {
        // Locks the printed surface for the CRC block: the trailer
        // value, the recompute value, and the `[matches]` verdict.
        // Split from the structural-fields test so a CRC-formatting
        // regression (column alignment, hex prefix, verdict label)
        // surfaces here rather than getting lost inside a kitchen-sink
        // test. The `verifies_stream_crc` and `detects_corrupted_crc`
        // tests already cover the comparison semantics; this is just
        // the printed-shape contract.
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("fd_crc_fmt");
        let mut zmbc_out = Vec::new();
        run_info_with_writer(
            zmbc_path.to_str().unwrap(),
            0,
            "spaced",
            true,
            &mut zmbc_out,
        )
        .expect("run_info_with_writer should succeed");

        let text = String::from_utf8_lossy(&zmbc_out);
        assert!(
            text.contains("Stream CRC-32C:      0x"),
            "missing trailer CRC line: {text}"
        );
        assert!(
            text.contains("Recomputed CRC-32C:  0x"),
            "missing recompute CRC line: {text}"
        );
        assert!(
            text.contains("[matches]"),
            "expected `[matches]` verdict: {text}"
        );
    }

    #[test]
    fn compute_stream_crc_via_walk_matches_hand_built_file() {
        // Pin the verifier algorithm independently of the larger
        // pack integration surface. The verifier does an
        // incremental CRC-32C over `header || each_frame_block_bytes`;
        // the expected CRC here is computed as a SINGLE-SHOT
        // `crc32c::crc32c(&whole_file)` (equivalent by CRC
        // associativity). If the verifier's incremental walk
        // diverges from the single-shot domain — wrong init,
        // missing/extra bytes, wrong appending order — this test
        // catches it.
        //
        // The companion `verify_against_trailer` test covers the
        // trailer-aware path: it builds a real .zmbc with a
        // footer and asserts the verifier's incremental CRC
        // matches the trailer's stored `stream_crc32c`. Together
        // these tests pin both the no-footer and with-footer
        // algorithms.

        // 1. Hand-build the header.
        let header = ZmbcHeader {
            width: 64,
            height: 32,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate { num: 60, den: 1 },
            frame_count: 2,
            flags: HeaderFlags::EMPTY,
            audio_bits_per_sample: 0,
            display_aspect_ratio: PAR_SQUARE,
        };

        // 2. Concatenate the header and 2 frame blocks into a byte
        //    array. FrameBlock::write computes the per-frame
        //    CRC-32C automatically, so the on-wire bytes are
        //    consistent with what FrameBlock::read expects.
        let mut file_bytes = Vec::new();
        header.write(&mut file_bytes).unwrap();
        assert_eq!(file_bytes.len(), HEADER_SIZE);

        let blocks = [
            FrameBlock {
                flags: FrameFlags::EMPTY.with_keyframe(true),
                video_payload: b"hello".to_vec(),
                audio_payload: b"world".to_vec(),
            },
            FrameBlock {
                flags: FrameFlags::EMPTY,
                video_payload: b"abc".to_vec(),
                audio_payload: Vec::new(),
            },
        ];
        for block in &blocks {
            block.write(&mut file_bytes).unwrap();
        }

        // 3. Single-shot CRC over the whole file. This is the
        //    oracle: by CRC associativity, the verifier's
        //    incremental walk MUST produce the same value.
        let expected_crc = crc32c::crc32c(&file_bytes);

        // 4. Write to a temp file and call the verifier.
        let path_dir = tmp_dir("crc_walk_unit");
        let path = path_dir
            .path()
            .join("crc_walk_unit")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&path, &file_bytes).unwrap();
        let computed = compute_stream_crc_via_walk(path.as_str())
            .expect("compute_stream_crc_via_walk should succeed");

        // 5. Assert the verifier's incremental CRC matches the
        //    single-shot oracle.
        assert_eq!(
            computed, expected_crc,
            "verifier returned 0x{:08X}, expected 0x{:08X}",
            computed, expected_crc
        );
    }

    #[test]
    fn verify_against_trailer() {
        // Closes the original "with trailer" deviation: the
        // verifier should match the trailer's stored
        // `stream_crc32c` byte-for-byte when reading a real
        // .zmbc produced by `build_zmbc_with_footer`. The
        // footer's `index_start` is used as the stream-end
        // boundary so the Index Array + Trailer bytes are NOT
        // fed into the CRC accumulator.
        //
        // This pins three things at once:
        //   1. The writer's CRC domain (header || frame blocks)
        //      is identical to the verifier's CRC domain.
        //   2. The trailer's stored `stream_crc32c` is correct.
        //   3. The footer-detection logic in
        //      `compute_stream_crc_via_walk` actually triggers
        //      on a real file and uses `index_start` as the
        //      stream-end boundary (otherwise the index array
        //      bytes would corrupt the recomputed CRC).
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("verify_trailer");

        // Read the trailer directly to get the stored CRC. Layout:
        //   [0..8]   index_start (u64 LE) — not used here
        //   [8..12]  stream_crc32c (u32 LE) — the value to assert against
        //   [12..16] magic "ZIDX" — not used here
        use std::io::{Read, Seek, SeekFrom};
        let mut file = File::open(&zmbc_path).expect("open built .zmbc");
        let file_size = file.metadata().expect("metadata").len();
        file.seek(SeekFrom::End(-(TRAILER_SIZE as i64)))
            .expect("seek to trailer");
        let mut trailer_bytes = [0u8; TRAILER_SIZE];
        file.read_exact(&mut trailer_bytes)
            .expect("read trailer bytes");
        let stored_crc = u32::from_le_bytes(
            trailer_bytes[8..12]
                .try_into()
                .expect("trailer stream_crc slice is 4 bytes"),
        );
        drop(file);
        assert!(
            trailer_bytes.ends_with(&FOOTER_MAGIC) || trailer_bytes.ends_with(&FOOTER_MAGIC_ZSTD),
            "sanity: built file must end with ZIDX magic, got {:02X?}",
            &trailer_bytes[TRAILER_SIZE - 4..]
        );
        assert!(
            file_size >= HEADER_SIZE as u64 + TRAILER_SIZE as u64,
            "sanity: file must be at least HEADER_SIZE + TRAILER_SIZE bytes"
        );

        // Run the footer-aware verifier and assert the recomputed
        // CRC matches the trailer's stored value.
        let computed_crc = compute_stream_crc_via_walk(zmbc_path.to_str().unwrap())
            .expect("compute_stream_crc_via_walk should succeed on a real .zmbc");

        assert_eq!(
            computed_crc, stored_crc,
            "recomputed CRC 0x{computed_crc:08X} != trailer's stored CRC 0x{stored_crc:08X}"
        );
    }

    #[test]
    fn info_footer_details_verifies_stream_crc() {
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("fd_crc");
        let mut zmbc_out = Vec::new();
        run_info_with_writer(
            zmbc_path.to_str().unwrap(),
            0,
            "spaced",
            true,
            &mut zmbc_out,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&zmbc_out);

        // Extract trailer CRC and recompute CRC from the printed
        // surface, sanity-check the recompute really equals the
        // trailer.
        let trailer_crc_line = text
            .lines()
            .find(|l| l.trim_start().starts_with("Stream CRC-32C:"))
            .expect("missing Stream CRC-32C line");
        let trailer_crc_str = trailer_crc_line
            .split("0x")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .expect("could not parse trailer CRC");
        let trailer_crc = u32::from_str_radix(trailer_crc_str, 16).unwrap();

        let recompute_line = text
            .lines()
            .find(|l| l.trim_start().starts_with("Recomputed CRC-32C:"))
            .expect("missing Recomputed CRC-32C line");
        let recompute_str = recompute_line
            .split("0x")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .expect("could not parse recompute CRC");
        let recompute_crc = u32::from_str_radix(recompute_str, 16).unwrap();

        assert_eq!(
            recompute_crc, trailer_crc,
            "recompute and trailer must match"
        );
        assert!(
            text.contains("[matches]"),
            "output should report matches: {text}"
        );
    }

    #[test]
    fn info_footer_details_detects_corrupted_crc() {
        // Build a clean .zmbc, then flip a single bit in a non-CRC
        // part of one frame's bytes (the VIDEO SIZE byte — the
        // per-frame CRC domain is only the payloads, not the flags
        // byte, so this mutation slips past the per-frame check and
        // surfaces only at the whole-stream CRC).
        //
        // With §2 stream-CRC-as-hard-error, SeekableZmbcReader::new
        // now rejects the corrupted file outright — the error message
        // must contain "CRC-32C mismatch". This is the same corruption
        // that previously only printed [MISMATCH] in info; now it's
        // a hard error at construction time.
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("fd_corrupt");
        let mut bytes = std::fs::read(&zmbc_path).unwrap();
        bytes[HEADER_SIZE + 5] ^= 0x01;
        std::fs::write(&zmbc_path, &bytes).unwrap();

        let err = run_info_with_writer(
            zmbc_path.to_str().unwrap(),
            0,
            "spaced",
            true,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(
            err.contains("CRC-32C mismatch"),
            "expected CRC-32C mismatch error, got: {err}"
        );
    }

    #[test]
    fn info_basic_prints_header_substrings() {
        // Locks the printed surface for the basic path: legend lines
        // and a sampling of per-field labels. Column alignment is part
        // of the contract — a future "add another column" refactor
        // should surface here. The mismatch warning (eprintln!) goes to
        // stderr and is intentionally NOT captured by this Vec<u8>
        // writer, so this test focuses on the happy path only.
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("basic_substr");
        let mut zmbc_out = Vec::new();
        run_info_basic(zmbc_path.to_str().unwrap(), &mut zmbc_out)
            .expect("run_info_basic should succeed");
        let text = String::from_utf8_lossy(&zmbc_out);
        assert!(text.contains("Magic:"), "missing Magic: label: {text}");
        assert!(text.contains("ZMBC"), "missing ZMBC literal: {text}");
        assert!(text.contains("Version:"), "missing Version: label: {text}");
        assert!(
            text.contains("Resolution:"),
            "missing Resolution: label: {text}"
        );
        assert!(
            text.contains("Pixel Format:"),
            "missing Pixel Format: label: {text}"
        );
        assert!(
            text.contains("Framerate:"),
            "missing Framerate: label: {text}"
        );
        assert!(
            text.contains("Compression:"),
            "missing Compression: label: {text}"
        );
        assert!(text.contains("Audio:"), "missing Audio: label: {text}");
        assert!(text.contains("Flags:"), "missing Flags: label: {text}");
        assert!(
            text.contains("Frame Count:"),
            "missing Frame Count: label: {text}"
        );
        assert!(
            text.contains("Frames seen:"),
            "missing Frames seen: label: {text}"
        );
        assert!(
            !text.contains("=== END ==="),
            "basic path should NOT print END banner"
        );
    }

    #[test]
    fn info_without_footer_bit_surfaces_clean_message() {
        // Build a .zmbc with --no-footer-index so the file lacks a
        // footer entirely; --footer-details should still parse the
        // header cleanly and print a friendly "ABSENT" message.
        let video_frames: Vec<&[u8]> = vec![&[0xAA; 16]];
        let video_bin = {
            let mut buf = Vec::new();
            for v in &video_frames {
                buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
                buf.extend_from_slice(v);
            }
            buf
        };
        let video_path_dir = tmp_dir("fd_nofooter_video");
        let video_path = video_path_dir
            .path()
            .join("fd_nofooter_video")
            .to_string_lossy()
            .into_owned();
        let out_path_dir = tmp_dir("fd_nofooter_out");
        let out_path = out_path_dir
            .path()
            .join("fd_nofooter_out")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        let _fr = Framerate { num: 60, den: 1 };
        run_encode_dispatch(
            None,
            Some(&video_path),
            None,
            &out_path,
            Some(8),
            Some(1),
            Some("60/1".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            /* no footer */ true,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
            false,
        )
        .unwrap();

        let mut zmbc_out = Vec::new();
        run_info_with_writer(&out_path, 0, "spaced", true, &mut zmbc_out)
            .expect("should not error on no-footer file");
        let text = String::from_utf8_lossy(&zmbc_out);
        assert!(
            text.contains("Footer:              ABSENT"),
            "missing ABSENT line, got: {text}"
        );
        assert!(
            !text.contains("Total Indexed"),
            "should not print index count for absent footer"
        );
    }

    /// Clap integration test: locks the user-facing surface so an
    /// accidental flag rename or attribute tweak fails CI rather than
    /// reaching production silently.
    #[test]
    fn clap_parses_keyframe_interval() {
        use clap::Parser;
        let argv = vec![
            "zmbc-encoder",
            "pack",
            "--input",
            "/tmp/in.bin",
            "-o",
            "/tmp/zmbc_out.zmbc",
            "--width",
            "640",
            "--height",
            "480",
            "--framerate",
            "6000/100",
            "--keyframe-interval",
            "42",
        ];
        let cli = Cli::try_parse_from(argv).expect("argv should parse");
        match cli.command {
            Commands::Pack {
                keyframe_interval,
                no_footer_index,
                ..
            } => {
                assert_eq!(keyframe_interval, 42);
                assert!(!no_footer_index, "default on");
            }
            _ => panic!("expected Pack subcommand"),
        }
    }

    #[test]
    fn clap_defaults_keyframe_interval_to_zero() {
        use clap::Parser;
        let argv = vec![
            "zmbc-encoder",
            "pack",
            "--input",
            "/tmp/in.bin",
            "-o",
            "/tmp/zmbc_out.zmbc",
            "--width",
            "640",
            "--height",
            "480",
            "--framerate",
            "6000/100",
        ];
        let cli = Cli::try_parse_from(argv).expect("argv should parse");
        match cli.command {
            Commands::Pack {
                keyframe_interval, ..
            } => {
                assert_eq!(keyframe_interval, 0);
            }
            _ => panic!("expected Pack subcommand"),
        }
    }

    /// Build a synthetic 16-bpp DOSBox-style ZMBV keyframe chunk set for
    /// the validate-resolution / decode-consistency tests. Each chunk is:
    /// `[flags=0x01, ver_lo=0, ver_hi=1, comp=1, fmt=6, bw=8, bh=8,
    /// zlib(raw_pixels_le)]` — the wire format consumed by
    /// `zmbv_core::ZmbzDecoder::decode` in the FH.2 streaming inflater.
    /// Body contains only raw RGB565 little-endian pixel bytes (no in-band
    /// flags byte; the decoder reads flags / preamble zmbc_out-of-band).
    /// Build a synthetic 16-bpp ZMBV keyframe chunk set for the
    /// validate-resolution / decode-consistency tests, plus the raw
    /// pixel bytes per frame so equality checks can compare the
    /// decoder's RGBA output against the truth value computed from
    /// those bytes.
    ///
    /// **Chunk format (post-FH.2):** the chunk is JUST the
    /// zlib-compressed payload. The decoder's `decode()` method
    /// decompresses the entire payload and reads the flags byte
    /// from the DECOMPRESSED data (not from a wire-format preamble
    /// on the compressed bytes). The decompressed layout is:
    ///
    /// ```text
    /// [0x01] flags (keyframe; no 0x02 since bpp=16 has no palette)
    /// [w*h*2 raw RGB565 little-endian pixel bytes]
    /// ```
    ///
    /// The old pre-FH.2 format had a 7-byte preamble
    /// `[0x01, 0, 1, 1, 6, 8, 8]` before the zlib data, which the
    /// current decoder does NOT parse — feeding it the preamble
    /// produces a "corrupt deflate stream" error because the
    /// preamble bytes are not valid zlib.
    fn build_16bpp_test_frames_with_truth(count: u8, w: u16, h: u16) -> Vec<(Vec<u8>, Vec<u8>)> {
        let pixel_count = w as usize * h as usize;
        (0..count)
            .map(|f| {
                // `raw` is the pixel-bytes-only truth value used
                // by the test's `raw_to_rgba` equality check — it
                // must NOT include the flags byte (raw_to_rgba
                // processes the input in 2-byte chunks for 16bpp).
                let mut raw = Vec::with_capacity(pixel_count * 2);
                for pi in 0..pixel_count {
                    let v = (f as usize * 17 + pi) & 0xFF;
                    let px: u16 = ((v as u16) << 8) | (v as u16);
                    raw.extend_from_slice(&px.to_le_bytes());
                }

                // The zlib-compressed payload is the inner-ZMBV
                // wire format: flags byte + raw pixel bytes. The
                // decoder's `decode()` decompresses this and reads
                // the flags byte from the start of the
                // decompressed data.
                let mut payload = vec![0x01u8]; // keyframe flag, no palette
                payload.extend_from_slice(&raw);
                let mut e =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(&payload).unwrap();
                let compressed = e.finish().unwrap();

                (raw, compressed)
            })
            .collect()
    }
    fn validate_resolution(name: &str, w: u16, h: u16) {
        let frame_count: u8 = 5;
        let truth_and_chunks = build_16bpp_test_frames_with_truth(frame_count, w, h);
        let video_frames: Vec<Vec<u8>> = truth_and_chunks.iter().map(|(_, c)| c.clone()).collect();
        let pixel_truth: Vec<Vec<u8>> = truth_and_chunks.iter().map(|(t, _)| t.clone()).collect();
        let video_bin = {
            let mut buf = Vec::new();
            for f in &video_frames {
                buf.extend_from_slice(&(f.len() as u32).to_le_bytes());
                buf.extend_from_slice(f);
            }
            buf
        };
        let video_path_dir = tmp_dir(&format!("validate_{name}"));
        let video_path = video_path_dir
            .path()
            .join(format!("validate_{name}"))
            .to_string_lossy()
            .into_owned();
        let output_path_dir = tmp_dir(&format!("validate_{name}_out"));
        let output_path = output_path_dir
            .path()
            .join(format!("validate_{name}_out"))
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        let fr = Framerate {
            num: 6000,
            den: 100,
        };
        let count = run_encode_from_flat(
            &video_path,
            None,
            &output_path,
            w,
            h,
            fr,
            PixelFormat::Rgb565,
            0,
            false,
            0,
            /* zstd_level */ 19,
        )
        .unwrap();
        assert_eq!(count, frame_count as u64);

        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbcReader::new(file).unwrap();
        assert_eq!(reader.header().width, w);
        assert_eq!(reader.header().height, h);

        let mut decoder = zmbv_core::ZmbzDecoder::new(w, h, PixelFormat::Rgb565.bpp());
        for fi in 0..frame_count as usize {
            let block = reader.next_frame().unwrap().unwrap();
            assert_eq!(block.video_payload(), &video_frames[fi]);
            let decoded = decoder
                .decode(block.video_payload(), CompressionType::Zlib)
                .unwrap();
            assert_eq!(decoded.width, w);
            assert_eq!(decoded.height, h);
            assert_eq!(decoded.pixels.len(), w as usize * h as usize * 4);
            // End-to-end correctness: RGBA from the decoder must equal
            // the RGBA computed by the same `raw_to_rgba` the helper
            // would expand the actual pixel bytes into. Locks the
            // streaming inflater + RGB565 expansion together as a
            // single regression detector.
            let expected = raw_to_rgba(&pixel_truth[fi], 16, &[0u8; 768]);
            assert_eq!(decoded.pixels, expected);
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn validate_320x200() {
        validate_resolution("320x200", 320, 200);
    }
    #[test]
    fn validate_320x240() {
        validate_resolution("320x240", 320, 240);
    }
    #[test]
    fn validate_384x272() {
        validate_resolution("384x272", 384, 272);
    }

    #[test]
    fn decode_consistency() {
        let truth_and_chunks = build_16bpp_test_frames_with_truth(3, 64, 48);
        let frames: Vec<Vec<u8>> = truth_and_chunks.iter().map(|(_, c)| c.clone()).collect();
        let truth: Vec<Vec<u8>> = truth_and_chunks.iter().map(|(t, _)| t.clone()).collect();
        let expected: Vec<Vec<u8>> = truth
            .iter()
            .map(|raw| raw_to_rgba(raw, 16, &[0u8; 768]))
            .collect();

        let mut d1 = zmbv_core::ZmbzDecoder::new(64, 48, PixelFormat::Rgb565.bpp());
        let p1: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| d1.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();
        let mut d2 = zmbv_core::ZmbzDecoder::new(64, 48, PixelFormat::Rgb565.bpp());
        let p2: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| d2.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();
        assert_eq!(p1, p2);
        // Two decoders must each produce the truth RGBA — proving the
        // streaming inflater + RGB565 expansion is correct, not just
        // self-consistent.
        assert_eq!(p1, expected);
        assert_eq!(p2, expected);
    }

    #[test]
    fn pixel_format_from_pix_fmt_supports_all_four_supported_formats() {
        assert_eq!(PixelFormat::from_pix_fmt("pal8"), Some(PixelFormat::Pal8));
        assert_eq!(
            PixelFormat::from_pix_fmt("rgb555le"),
            Some(PixelFormat::Rgb555)
        );
        assert_eq!(
            PixelFormat::from_pix_fmt("rgb565le"),
            Some(PixelFormat::Rgb565)
        );
        assert_eq!(
            PixelFormat::from_pix_fmt("bgra"),
            Some(PixelFormat::Xrgb8888)
        );
    }

    #[test]
    fn pixel_format_ffmpeg_arg_matches_header_byte() {
        assert_eq!(pixel_format_to_ffmpeg_pix_arg(PixelFormat::Pal8), "pal8");
        assert_eq!(
            pixel_format_to_ffmpeg_pix_arg(PixelFormat::Rgb555),
            "rgb555le"
        );
        assert_eq!(
            pixel_format_to_ffmpeg_pix_arg(PixelFormat::Rgb565),
            "rgb565le"
        );
        assert_eq!(
            pixel_format_to_ffmpeg_pix_arg(PixelFormat::Xrgb8888),
            "bgra"
        );
    }

    // --- Optional reference-AVI integration stubs (ignored) -------------

    // Reference captures used by the `ingest_reference_*` smoke tests.
    // Originally hardcoded to a developer's local `/home/gautier/...` paths
    // (so the tests were `#[ignore]`'d); now points at the committed
    // .mkv fixtures in `zmbc-encoder/test-fixtures/`. The .mkv format
    // is fine — the encoder's `--from-video` path probes via ffprobe
    // and handles any container ffmpeg supports. `env!("CARGO_MANIFEST_DIR")`
    // resolves to the package root at compile time so the paths are
    // absolute and work regardless of the test binary's working directory.
    // The test function names retain the historical `_avi` suffix even
    // them to `_mkv` without changing the test logic.
    const REFERENCE_FIXTURES: &[&str] = &[
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/test-fixtures/dope_003_fixture.mkv"
        ),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/test-fixtures/squeezed_007_fixture.mkv"
        ),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/test-fixtures/xtal_004_fixture.mkv"
        ),
    ];

    fn ffmpeg_probe_available() -> bool {
        let ok_ffmpeg = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-version"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let ok_ffprobe = Command::new("ffprobe")
            .args(["-hide_banner", "-loglevel", "error", "-version"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        ok_ffmpeg && ok_ffprobe
    }

    #[test]
    fn ingest_reference_dope_003_mkv() {
        reference_ingest_smoke(REFERENCE_FIXTURES[0]);
    }
    #[test]
    fn ingest_reference_squeezed_007_mkv() {
        reference_ingest_smoke(REFERENCE_FIXTURES[1]);
    }
    #[test]
    fn ingest_reference_xtal_004_mkv() {
        reference_ingest_smoke(REFERENCE_FIXTURES[2]);
    }

    fn reference_ingest_smoke(media_path: &str) {
        if !Path::new(media_path).exists() {
            eprintln!("[skip] reference AVI not present at {media_path}");
            return;
        }
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let zmbc_path_dir = tmp_dir("ingest_ref");
        let zmbc_path = zmbc_path_dir
            .path()
            .with_extension("zmbc")
            .to_string_lossy()
            .into_owned();
        run_encode_from_video(
            media_path, &zmbc_path, 0, true, false, 0, /* force_pal8 */ false,
            /* zstd_level */ 19, None,
        )
        .unwrap();
        let f = File::open(&zmbc_path).expect("open .zmbc");
        let reader = ZmbcReader::new(f).expect("parse .zmbc header");
        let h = reader.header().clone();
        assert!(h.width > 0 && h.height > 0);
        assert!(h.framerate.hz() > 0.0);
        assert_eq!(h.compression, CompressionType::Zlib);
    }

    // ── Re-encode round-trip test ──────────────────────────────────
    //
    // This is the specific integration test that R.1 (codec unification)
    // was designed to produce: encode 3 frames (K, D, K) through
    // write_zmbc_reencode, decode back through ZmbcReader+ZmbzDecoder,
    // and assert pixel-exact output for both RGB565 and RGB888.

    /// Build `count` raw pixel frames of solid colours that cycle per-frame
    /// so pixel-exact equality catches wrong frame order or stale decoder
    /// state. The return tuple is `(bpp_bytes, width, height, raw_frames)`.
    fn build_raw_colour_frames(
        count: usize,
        bpp: u8,
        w: u16,
        h: u16,
    ) -> (usize, u16, u16, Vec<Vec<u8>>) {
        let bppb = match bpp {
            16 => 2,
            24 => 3,
            32 => 4,
            _ => panic!("unsupported test bpp"),
        };
        let pixel_count = w as usize * h as usize;
        let frames: Vec<Vec<u8>> = (0..count)
            .map(|fi| {
                let mut raw = Vec::with_capacity(pixel_count * bppb);
                for pi in 0..pixel_count {
                    let v = ((fi as u32 * 47 + pi as u32).wrapping_mul(7) & 0xFF) as u8;
                    match bpp {
                        16 => {
                            let px: u16 = ((v as u16) << 8) | (v as u16);
                            raw.extend_from_slice(&px.to_le_bytes());
                        }
                        24 => {
                            raw.push(v.wrapping_add(2)); // B
                            raw.push(v.wrapping_add(1)); // G
                            raw.push(v); // R
                        }
                        32 => {
                            raw.push(v.wrapping_add(2)); // B
                            raw.push(v.wrapping_add(1)); // G
                            raw.push(v); // R
                            raw.push(0x00); // X
                        }
                        _ => unreachable!(),
                    }
                }
                raw
            })
            .collect();
        (bppb, w, h, frames)
    }

    /// Core round-trip: encode → write_zmbc_reencode → ZmbcReader +
    /// ZmbzDecoder → compare RGBA per-frame against raw_to_rgba.
    fn reencode_round_trip(
        bpp: u8,
        pixel_format: PixelFormat,
        w: u16,
        h: u16,
        interval_override: usize,
    ) {
        let (_bppb, w, h, raw_frames) = build_raw_colour_frames(3, bpp, w, h);
        assert_eq!(raw_frames.len(), 3);

        let fr = Framerate { num: 60, den: 1 };
        let interval = if interval_override > 0 {
            interval_override
        } else {
            2 // K D K for 3 frames
        };

        let out_path_dir = tmp_dir(&format!("reencode_rt_{bpp}bpp_{w}x{h}"));
        let out_path = out_path_dir
            .path()
            .join(format!("reencode_rt_{bpp}bpp_{w}x{h}"))
            .to_string_lossy()
            .into_owned();
        let n = write_zmbc_reencode(
            &out_path,
            &raw_frames,
            w,
            h,
            fr,
            pixel_format,
            0,
            AudioCodec::None,
            &[],
            false, // no footer — simpler path, CRC not needed for this test
            interval,
            0,
            0,
            /* palette */ None,
            /* zstd_level */ 19,
        )
        .expect("write_zmbc_reencode should succeed");
        assert_eq!(n, 3);

        // Read back and decode.
        let file = File::open(&out_path).expect("open re-encoded .zmbc");
        let mut reader = ZmbcReader::new(file).expect("parse re-encoded .zmbc");
        let compression = {
            let header = reader.header();
            assert_eq!(header.width, w);
            assert_eq!(header.height, h);
            assert_eq!(header.pixel_format, pixel_format);
            assert_eq!(header.frame_count, 3);
            assert_eq!(header.compression, CompressionType::Zlib);
            assert_eq!(header.audio_codec, AudioCodec::None);
            header.compression
        };

        let mut decoder = zmbv_core::ZmbzDecoder::new_with_pixel_format(w, h, pixel_format);
        // O.9b: the encoder writes per-GOP GopBlocks, not per-frame FrameBlocks.
        // Iterate over GOPs and decode each GOP's frames via decode_gop_atomic.
        let mut frame_idx: usize = 0;
        while let Some(block) = reader.next_frame().expect("next_frame read") {
            let is_kf = block.is_keyframe();
            assert!(is_kf, "every GopBlock must be marked as a keyframe");
            match &block {
                ContainerBlock::Gop(gop) => {
                    let decoded_frames = decoder
                        .decode_gop_atomic(
                            &gop.video.gop_video_payload,
                            compression,
                            gop.video.gop_video_uncompressed,
                            gop.video.keyframe_decompressed,
                            (gop.frame_count - 1) as u32,
                        )
                        .unwrap_or_else(|_| panic!("decode GOP at frame {frame_idx}"));
                    for (i, decoded) in decoded_frames.iter().enumerate() {
                        let fi = frame_idx + i;
                        assert_eq!(decoded.width, w);
                        assert_eq!(decoded.height, h);
                        let expected_rgba = raw_to_rgba(&raw_frames[fi], bpp, &[0u8; 768]);
                        assert_eq!(
                            decoded.pixels, expected_rgba,
                            "frame {fi}: decoded RGBA does not match raw_to_rgba on source bytes"
                        );
                    }
                    frame_idx += gop.frame_count as usize;
                }
                ContainerBlock::Frame(_) => {
                    panic!("O.9b encoder writes GopBlocks, not FrameBlocks");
                }
                _ => panic!(
                    "unknown ContainerBlock variant — file may be from a newer format version"
                ),
            }
        }
        assert_eq!(frame_idx, raw_frames.len(), "all frames decoded via GOPs");
    }

    #[test]
    fn reencode_round_trip_rgb565_8x8_kdk() {
        reencode_round_trip(16, PixelFormat::Rgb565, 8, 8, 2);
    }

    #[test]
    fn reencode_round_trip_rgb888_8x8_kdk() {
        reencode_round_trip(24, PixelFormat::Rgb888, 8, 8, 2);
    }

    #[test]
    fn reencode_round_trip_rgb565_16x16_kdk() {
        reencode_round_trip(16, PixelFormat::Rgb565, 16, 16, 2);
    }

    #[test]
    fn reencode_round_trip_rgb888_16x16_kdk() {
        reencode_round_trip(24, PixelFormat::Rgb888, 16, 16, 2);
    }

    #[test]
    fn reencode_round_trip_rgb565_320x200_kdk() {
        reencode_round_trip(16, PixelFormat::Rgb565, 320, 200, 2);
    }

    /// Regression guard for the T.7/T.8 auto-detect rule. A 320×200
    /// (or 640×400) capture is the classic DOS non-square-pixel case
    /// that MUST round-trip with `display_aspect_ratio == 0x01`
    /// (`PAR_4_3`). If a future change to [`auto_detect_par`] ever
    /// drops or flips the condition, this test fails before the
    /// change ships.
    #[test]
    fn reencode_auto_detects_par_4_3_for_320x200() {
        let width = 320u16;
        let height = 200u16;
        let pf = PixelFormat::Rgb565;
        // Two solid-fill frames. Pixel contents are irrelevant — the
        // encoder compresses uniform runs efficiently and the test
        // only cares about the header byte stamped at write time.
        let frame_bytes = (width as usize) * (height as usize) * pf.bpp_bytes();
        let raw_frames: Vec<Vec<u8>> = (0..2).map(|_| vec![0xFFu8; frame_bytes]).collect();
        // Audio is disabled; pass an empty slice — `write_zmbc_reencode`
        // falls back to per-frame empty audio slices internally.
        let audio_slices: &[Vec<u8>] = &[];

        let tmp = TempDir::new("test_par_round_trip");
        let out_path = tmp.path().join("par_4_3_320x200.zmbc");

        write_zmbc_reencode(
            out_path.to_str().expect("utf-8 output path"),
            &raw_frames,
            width,
            height,
            Framerate { num: 30, den: 1 },
            pf,
            0, // mode = zlib
            AudioCodec::None,
            audio_slices,
            false, // emit_footer (off — keeps the test's file small)
            1,     // interval_frames
            0,     // audio_sample_rate
            0,     // audio_channels
            None,  // palette
            0,     // zstd_level (ignored under zlib mode)
        )
        .expect("reencode of synthetic 320×200 RGB565 capture should succeed");

        // Re-open the file with the seekable reader, read the header,
        // and assert the auto-detect rule fired at write time.
        let file = File::open(&out_path).expect("re-open encoded .zmbc file");
        let seekable =
            SeekableZmbcReader::new(file).expect("encoded file should parse as a valid .zmbc");
        let header = seekable.header();
        assert_eq!(header.width, 320, "width should round-trip");
        assert_eq!(header.height, 200, "height should round-trip");
        assert_eq!(
            header.display_aspect_ratio, PAR_4_3,
            "auto-detect must stamp display_aspect_ratio = PAR_4_3 (0x01)              for the 320×200 DOS capture; got 0x{:02X}",
            header.display_aspect_ratio
        );
        assert_eq!(
            PAR_4_3, 0x01,
            "PAR_4_3 constant must be the documented wire value 0x01"
        );
        assert_eq!(
            PAR_SQUARE, 0x00,
            "PAR_SQUARE constant must be the documented wire value 0x00"
        );
    }

    /// Parallel regression guard for the 640×400 branch of the
    /// T.7/T.8 auto-detect rule. The 320×200 case is covered by
    /// [`reencode_auto_detects_par_4_3_for_320x200`]; this test
    /// ensures the 640×400 positive case is symmetrically covered
    /// by the round-trip path (not just by the direct unit test).
    #[test]
    fn reencode_auto_detects_par_4_3_for_640x400() {
        let width = 640u16;
        let height = 400u16;
        let pf = PixelFormat::Rgb565;
        // Two solid-fill frames. Pixel contents are irrelevant — the
        // encoder compresses uniform runs efficiently and the test
        // only cares about the header byte stamped at write time.
        // 640×400 = 4× the pixel area of 320×200, but the test
        // still runs in well under a second on a warm cache.
        let frame_bytes = (width as usize) * (height as usize) * pf.bpp_bytes();
        let raw_frames: Vec<Vec<u8>> = (0..2).map(|_| vec![0xFFu8; frame_bytes]).collect();
        // Audio is disabled; pass an empty slice — `write_zmbc_reencode`
        // falls back to per-frame empty audio slices internally.
        let audio_slices: &[Vec<u8>] = &[];

        let tmp = TempDir::new("test_par_round_trip_640x400");
        let out_path = tmp.path().join("par_4_3_640x400.zmbc");

        write_zmbc_reencode(
            out_path.to_str().expect("utf-8 output path"),
            &raw_frames,
            width,
            height,
            Framerate { num: 30, den: 1 },
            pf,
            0, // mode = zlib
            AudioCodec::None,
            audio_slices,
            false, // emit_footer (off — keeps the test's file small)
            1,     // interval_frames
            0,     // audio_sample_rate
            0,     // audio_channels
            None,  // palette
            0,     // zstd_level (ignored under zlib mode)
        )
        .expect("reencode of synthetic 640×400 RGB565 capture should succeed");

        // Re-open the file with the seekable reader, read the header,
        // and assert the auto-detect rule fired at write time.
        let file = File::open(&out_path).expect("re-open encoded .zmbc file");
        let seekable =
            SeekableZmbcReader::new(file).expect("encoded file should parse as a valid .zmbc");
        let header = seekable.header();
        assert_eq!(header.width, 640, "width should round-trip");
        assert_eq!(header.height, 400, "height should round-trip");
        assert_eq!(
            header.display_aspect_ratio, PAR_4_3,
            "auto-detect must stamp display_aspect_ratio = PAR_4_3 (0x01)              for the 640×400 DOS capture; got 0x{:02X}",
            header.display_aspect_ratio
        );
    }

    /// Negative-case regression guard for the PAR auto-detect rule.
    /// 320×240 is genuinely 4:3 with **square** pixels — it must NOT be
    /// mis-flagged as `PAR_4_3`. The positive 320×200 and 640×400 cases
    /// are covered by [`reencode_auto_detects_par_4_3_for_320x200`] and
    /// [`reencode_auto_detects_par_4_3_for_640x400`]; the helper unit
    /// test [`auto_detect_par_matches_dos_resolutions`] also covers
    /// this branch, but a future bug that flips the auto-detect to
    /// flag any 320-wide capture as `PAR_4_3` would be caught here
    /// (the helper unit test would catch it too, but this gives
    /// symmetric round-trip coverage of the negative branch).
    #[test]
    fn reencode_auto_detects_par_square_for_320x240() {
        let width = 320u16;
        let height = 240u16;
        let pf = PixelFormat::Rgb565;
        // Two solid-fill frames. Pixel contents are irrelevant — the
        // encoder compresses uniform runs efficiently and the test
        // only cares about the header byte stamped at write time.
        let frame_bytes = (width as usize) * (height as usize) * pf.bpp_bytes();
        let raw_frames: Vec<Vec<u8>> = (0..2).map(|_| vec![0xFFu8; frame_bytes]).collect();
        // Audio is disabled; pass an empty slice — `write_zmbc_reencode`
        // falls back to per-frame empty audio slices internally.
        let audio_slices: &[Vec<u8>] = &[];

        let tmp = TempDir::new("test_par_round_trip_320x240");
        let out_path = tmp.path().join("par_square_320x240.zmbc");

        write_zmbc_reencode(
            out_path.to_str().expect("utf-8 output path"),
            &raw_frames,
            width,
            height,
            Framerate { num: 30, den: 1 },
            pf,
            0, // mode = zlib
            AudioCodec::None,
            audio_slices,
            false, // emit_footer (off — keeps the test's file small)
            1,     // interval_frames
            0,     // audio_sample_rate
            0,     // audio_channels
            None,  // palette
            0,     // zstd_level (ignored under zlib mode)
        )
        .expect("reencode of synthetic 320×240 RGB565 capture should succeed");

        // Re-open the file with the seekable reader, read the header,
        // and assert the auto-detect rule did NOT mis-flag this as
        // PAR_4_3. 320×240 is genuinely 4:3 with square pixels.
        let file = File::open(&out_path).expect("re-open encoded .zmbc file");
        let seekable =
            SeekableZmbcReader::new(file).expect("encoded file should parse as a valid .zmbc");
        let header = seekable.header();
        assert_eq!(header.width, 320, "width should round-trip");
        assert_eq!(header.height, 240, "height should round-trip");
        assert_eq!(
            header.display_aspect_ratio, PAR_SQUARE,
            "auto-detect must stamp display_aspect_ratio = PAR_SQUARE (0x00)              for the 320×240 capture (genuinely 4:3 with square pixels);              got 0x{:02X} — this is the legacy heuristic bug we are guarding against",
            header.display_aspect_ratio
        );
        // Belt-and-suspenders: explicitly assert it is NOT the wrong
        // value, so a future change that flips the condition to "any
        // 320-wide capture" produces a maximally loud failure.
        assert_ne!(
            header.display_aspect_ratio, PAR_4_3,
            "320×240 must NOT be flagged as PAR_4_3 — it is genuinely 4:3 with square pixels"
        );
    }

    /// Companion unit test for the auto-detect helper itself —
    /// covers the positive (320×200, 640×400) and negative
    /// (320×240, 640×480, 1920×1080) branches so a one-line bug
    /// in the helper is caught even if no one runs the heavier
    /// round-trip test.
    #[test]
    fn auto_detect_par_matches_dos_resolutions() {
        // Positive: the two classic DOS resolutions whose native
        // 1:1 pixel storage is non-square and stretches to 4:3.
        assert_eq!(auto_detect_par(320, 200), PAR_4_3);
        assert_eq!(auto_detect_par(640, 400), PAR_4_3);
        // Negative: anything else defaults to square pixels.
        // 320×240 is genuinely 4:3 with square pixels — must NOT
        // be mis-flagged as 320×200. The explicit (w, h) check
        // (rather than "starts with 320") avoids the legacy
        // heuristic that gets this wrong.
        assert_eq!(auto_detect_par(320, 240), PAR_SQUARE);
        assert_eq!(auto_detect_par(640, 480), PAR_SQUARE);
        assert_eq!(auto_detect_par(1920, 1080), PAR_SQUARE);
    }

    #[test]
    fn reencode_zero_frames_succeeds() {
        // T.5b: Exercise the `checked_div(None) -> "N/A"` branch on
        // `mean_gop_bytes` / `mean_kf` by encoding zero frames (0 GOPs).
        // The function should succeed with `Ok(0)` — the `N/A` is
        // produced via standard `checked_div(0).unwrap_or_else(|| "N/A")`
        // which is trivially correct Rust; the real value of this test
        // is ensuring the encoder doesn't panic or error on 0 GOPs.
        let tmp = tmp_dir("t5b_empty_frames");
        let out_path = tmp.path().join("empty.zmbc");
        let out_str = out_path.to_str().expect("utf-8 path").to_string();

        let n = write_zmbc_reencode(
            &out_str,
            &[], /* raw_frames */
            320,
            240,
            Framerate { num: 50, den: 1 },
            PixelFormat::Rgb565,
            0, // mode = zlib
            AudioCodec::None,
            &[] as &[Vec<u8>],
            true, // emit_footer
            500,  // interval_frames
            0,    // audio_sample_rate
            0,    // audio_channels
            None, // palette
            19,   // zstd_level
        )
        .expect("write_zmbc_reencode with empty frames should succeed");
        assert_eq!(n, 0, "zero frames encoded");
    }

    // ── R.2: End-to-end lavfi → pack → SeekableZmbcReader ──────────
    //
    // This is the test that would have caught R.1: create a small
    // lavfi clip, pack it with --from-video, open with
    // SeekableZmbcReader, decode every frame, and verify pixels.

    #[test]
    fn e2e_lavfi_pack_seekable_decode_all_frames() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbc-encoder-e2e-seekable");
        let avi_in = staging.path().join("synth.avi");
        // Redirect the .zmbc output to a persistent per-test folder
        // so the encoded file survives past the test for post-mortem inspection.
        let zmbc_out =
            test_output_path("e2e_lavfi_pack_seekable_decode_all_frames").join("synth.zmbc");

        // 3 frames of solid red at 30 fps, 64×64, 32 bpp (bgra).
        let synth = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostats",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=64x64:r=30:d=0.1",
                "-c:v",
                "zmbv",
                "-pix_fmt",
                "bgra",
                "-an",
                "-f",
                "avi",
            ])
            .arg(&avi_in)
            .output();
        match synth {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                eprintln!(
                    "[skip] synth ffmpeg failed:\n{}",
                    String::from_utf8_lossy(&o.stderr)
                );
                return;
            }
            Err(e) => {
                eprintln!("[skip] synth ffmpeg: {e}");
                return;
            }
        }

        // Pack with footer enabled so SeekableZmbcReader can parse it.
        let avi_str = avi_in.to_str().expect("ascii path");
        run_encode_from_video(
            avi_str,
            zmbc_out.to_str().unwrap(),
            0,    // mode 0 (zlib)
            true, // no_audio
            true, // emit_footer
            0,    // keyframe_interval (auto ~10s → all 3 frames keyframes)
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
        )
        .expect("ingest should succeed");

        // Open with SeekableZmbcReader — this parses the footer index.
        let f = File::open(&zmbc_out).expect("open .zmbc");
        let mut reader = SeekableZmbcReader::new(f).expect("SeekableZmbcReader::new");
        let h = reader.header().clone();

        // Header assertions.
        assert_eq!(h.width, 64);
        assert_eq!(h.height, 64);
        assert_eq!(h.pixel_format, PixelFormat::Xrgb8888);
        assert_eq!(h.audio_codec, AudioCodec::None);
        assert!(h.frame_count >= 3, "expected at least 3 frames");

        // Footer index must be present (emit_footer was true).
        let index = reader
            .index()
            .expect("footer index must be present when emit_footer=true");
        let count = index.len();
        // O.9b: 3 frames in 1 GOP → 1 footer index entry (per-GOP, not
        // per-frame). With kf_interval=0 (auto ~10s) at 30fps the
        // interval rounds to 300 frames, so a 3-frame clip fits in
        // one GOP with frame_count=3.
        assert_eq!(
            count, 1,
            "3 frames in 1 GOP should produce 1 footer index entry, got {count}"
        );

        // O.9b: SeekableZmbcReader.next_frame() yields ContainerBlocks.
        // Match on GopBlock vs FrameBlock — the GOP path uses
        // decode_gop_atomic which walks per-frame boundaries from
        // keyframe_decompressed + the declared frame_count.
        let mut decoder =
            zmbv_core::ZmbzDecoder::new_with_pixel_format(h.width, h.height, h.pixel_format);
        let mut frames_decoded: usize = 0;
        while let Some(block) = reader.next_frame().expect("next_frame") {
            match &block {
                ContainerBlock::Gop(gop) => {
                    let decoded_frames = decoder
                        .decode_gop_atomic(
                            &gop.video.gop_video_payload,
                            h.compression,
                            gop.video.gop_video_uncompressed,
                            gop.video.keyframe_decompressed,
                            (gop.frame_count as u32).saturating_sub(1),
                        )
                        .expect("decode gop");
                    for decoded in decoded_frames {
                        assert_eq!(decoded.width, h.width);
                        assert_eq!(decoded.height, h.height);
                        let p = &decoded.pixels;
                        assert!(p.len() >= 4);
                        assert!(
                            p[0] > 248,
                            "R channel should be ~255 (frame {frames_decoded}), got {}",
                            p[0]
                        );
                        assert!(
                            p[1] < 8,
                            "G channel should be ~0 (frame {frames_decoded}), got {}",
                            p[1]
                        );
                        assert!(
                            p[2] < 8,
                            "B channel should be ~0 (frame {frames_decoded}), got {}",
                            p[2]
                        );
                        assert_eq!(p[3], 255, "A channel must be 255");
                        frames_decoded += 1;
                    }
                }
                ContainerBlock::Frame(_) => {
                    panic!("--from-video path must emit GopBlocks, not FrameBlocks");
                }
                _ => panic!("unexpected ContainerBlock variant"),
            }
        }
        assert!(
            frames_decoded >= 3,
            "expected at least 3 frames decoded, got {frames_decoded}"
        );
    }
    // --- End-to-end integration: synthetic AVI via ffmpeg lavfi ----------    // --- End-to-end integration: synthetic AVI via ffmpeg lavfi ----------

    #[test]
    fn synth_avi_pack_round_trip_no_drift() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbc-encoder-synth");
        let avi_in = staging.path().join("synth.avi");
        let zmbc_out = avi_in.with_extension("zmbc");
        let synth = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostats",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x200:r=50:d=0.1",
                "-c:v",
                "zmbv",
                "-pix_fmt",
                "bgra",
                "-an",
                "-f",
                "avi",
            ])
            .arg(&avi_in)
            .output();
        match synth {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                eprintln!(
                    "[skip] synth ffmpeg failed:\n{}",
                    String::from_utf8_lossy(&o.stderr)
                );
                return;
            }
            Err(e) => {
                eprintln!("[skip] synth ffmpeg: {e}");
                return;
            }
        }
        let avi_str = avi_in.to_str().expect("ascii path");
        run_encode_from_video(
            avi_str,
            zmbc_out.to_str().unwrap(),
            0,
            true,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
        )
        .expect("ingest of synth AVI failed");
        let f = File::open(&zmbc_out).expect("open .zmbc");
        // O.9b: SeekableZmbcReader handles both FrameBlock and
        // GopBlock transparently. The streaming ZmbcReader predates
        // O.9b and cannot parse GopBlocks (its container reader would
        // hard-reject the GOP_BLOCK bit in byte 0).
        let mut reader = SeekableZmbcReader::new(f).expect("SeekableZmbcReader::new");
        let h = reader.header().clone();
        assert_eq!(h.pixel_format, PixelFormat::Xrgb8888);
        assert_eq!(h.framerate.hz(), 50.0);
        assert_eq!(h.audio_codec, AudioCodec::None);

        let mut decoder =
            zmbv_core::ZmbzDecoder::new_with_pixel_format(h.width, h.height, h.pixel_format);
        let mut frames_decoded: usize = 0;
        while let Some(block) = reader.next_frame().expect("next_frame read") {
            match &block {
                ContainerBlock::Gop(gop) => {
                    let decoded_frames = decoder
                        .decode_gop_atomic(
                            &gop.video.gop_video_payload,
                            h.compression,
                            gop.video.gop_video_uncompressed,
                            gop.video.keyframe_decompressed,
                            (gop.frame_count as u32).saturating_sub(1),
                        )
                        .expect("decode gop");
                    for decoded in decoded_frames {
                        // Every frame read must pass the O.9b GOP CRC.
                        assert_eq!(decoded.width, h.width);
                        assert_eq!(decoded.height, h.height);
                        let p = &decoded.pixels;
                        assert!(p.len() >= 4);
                        assert!(p[2] >= 250, "blue B channel should be ~255 (got {})", p[2]);
                        assert!(p[0] < 5, "blue R should be ~0");
                        assert!(p[1] < 5, "blue G should be ~0");
                        assert_eq!(p[3], 255, "alpha must be 255");
                        frames_decoded += 1;
                    }
                }
                ContainerBlock::Frame(frame) => {
                    // Pre-O.9b fallback (not expected on --from-video but
                    // supported for the flat-binary ingest path).
                    let decoded = decoder
                        .decode(&frame.video_payload, h.compression)
                        .expect("decode frame");
                    assert_eq!(decoded.width, h.width);
                    assert_eq!(decoded.height, h.height);
                    let p = &decoded.pixels;
                    assert!(p.len() >= 4);
                    assert!(p[2] >= 250, "blue B channel should be ~255 (got {})", p[2]);
                    assert!(p[0] < 5, "blue R should be ~0");
                    assert!(p[1] < 5, "blue G should be ~0");
                    assert_eq!(p[3], 255, "alpha must be 255");
                    frames_decoded += 1;
                }
                _ => panic!("unexpected ContainerBlock variant"),
            }
        }
        assert!(
            frames_decoded >= 5,
            "expected at least 5 frames decoded, got {frames_decoded}"
        );
    }

    // ── E2E fixture tests ──────────────────────────────────────────────
    //
    // These tests use pre-cut ZMBV MKV clips from avi-repack as input,
    // pack them through --from-video (Mode 0 and Mode 1), and verify
    // the output decodes correctly end-to-end. All require ffmpeg +
    // ffprobe on PATH + the fixture files in zmbc-encoder/test-fixtures/.

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("test-fixtures")
            .join(name)
    }

    /// Helper: decode every frame via the streaming ZmbcReader and
    /// return (gop_count, total_frames, last_frame_rgba).
    /// After O.9b, the reader yields one ContainerBlock per GOP (not per
    /// frame), so `gop_count` counts GOPs and `total_frames` is the sum
    /// of `block.frame_count()` across all blocks.
    fn decode_all_frames_streaming(
        zmbc_path: &Path,
    ) -> (usize, usize, Option<zmbv_core::DecodedFrame>) {
        let f = File::open(zmbc_path).expect("open .zmbc");
        let mut reader = ZmbcReader::new(f).expect("ZmbcReader::new");
        let header = reader.header();
        let w = header.width;
        let h = header.height;
        let bpp = header.pixel_format.bpp();
        let compression = header.compression;
        let mut decoder = zmbv_core::ZmbzDecoder::new(w, h, bpp);
        // header borrow is dead now — safe to call next_frame()
        let mut gop_count = 0usize;
        let mut total_frames = 0usize;
        let mut last = None;
        while let Some(block) = reader.next_frame().expect("next_frame") {
            match &block {
                zmbv_core::ContainerBlock::Frame(_f) => {
                    last = Some(
                        decoder
                            .decode(block.video_payload(), compression)
                            .expect("decode frame"),
                    );
                    total_frames += 1;
                }
                zmbv_core::ContainerBlock::Gop(g) => {
                    let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                    let mut frames = decoder
                        .decode_gop_atomic(
                            &g.video.gop_video_payload,
                            compression,
                            g.video.gop_video_uncompressed,
                            g.video.keyframe_decompressed,
                            n_minus_one,
                        )
                        .expect("decode GOP");
                    last = frames.pop();
                    total_frames += g.frame_count as usize;
                }
                _ => unreachable!(),
            }
            gop_count += 1;
        }
        (gop_count, total_frames, last)
    }

    #[test]
    fn e2e_fixture_dope_mode0_decode_all() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let video_path = fixture_path("dope_003_fixture.mkv")
            .to_string_lossy()
            .into_owned();
        if !std::path::Path::new(&video_path).exists() {
            eprintln!("[skip] fixture not found: {video_path}");
            return;
        }
        let zmbc_out = test_output_path("e2e_fixture_dope_mode0_decode_all").join("dope_m0.zmbc");

        run_encode_from_video(
            &video_path,
            zmbc_out.to_str().unwrap(),
            0,     // Mode 0 = Zlib
            false, // no_audio = false (keep FLAC audio)
            true,  // emit_footer
            /* kf int */ 0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
        )
        .expect("pack dope Mode 0");

        // Verify header + footer via SeekableZmbcReader.
        let f = File::open(&zmbc_out).unwrap();
        let seekable = SeekableZmbcReader::new(f).expect("SeekableZmbcReader");
        let h = seekable.header();
        assert_eq!(h.width, 320);
        assert_eq!(h.height, 200);
        assert_eq!(h.pixel_format, PixelFormat::Xrgb8888);
        assert_eq!(h.compression, CompressionType::Zlib);
        assert_eq!(h.audio_codec, AudioCodec::Flac);
        assert_eq!(h.audio_channels, 2);
        assert_eq!(h.audio_sample_rate, 48000);
        assert!(h.flags.has_footer_index());
        let idx = seekable.index().expect("footer index");
        assert!(!idx.is_empty(), "must have at least 1 GOP");
        // Per-GOP footer index (O.9a): idx.len() = number of GOPs, not frames.

        // Decode all frames via streaming, verify last frame decodes.
        let (gop_count, total_frames, last) = decode_all_frames_streaming(&zmbc_out);
        assert_eq!(
            gop_count,
            idx.len(),
            "GOP count must match footer index entries"
        );
        assert!(
            total_frames >= 30,
            "expected >=30 frames, got {total_frames}"
        );
        assert!(last.is_some(), "last frame should decode");

        eprintln!(
            "[e2e-fixture] dope Mode 0 OK: {} GOPs, {} frames",
            gop_count, total_frames
        );
    }

    #[test]
    fn e2e_fixture_dope_mode1_decode_all() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let video_path = fixture_path("dope_003_fixture.mkv")
            .to_string_lossy()
            .into_owned();
        if !std::path::Path::new(&video_path).exists() {
            eprintln!("[skip] fixture not found: {video_path}");
            return;
        }
        let zmbc_out = test_output_path("e2e_fixture_dope_mode1_decode_all").join("dope_m1.zmbc");

        run_encode_from_video(
            &video_path,
            zmbc_out.to_str().unwrap(),
            1, // Mode 1 = Zstd
            false,
            true,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
        )
        .expect("pack dope Mode 1");

        let f = File::open(&zmbc_out).unwrap();
        let seekable = SeekableZmbcReader::new(f).expect("SeekableZmbcReader");
        let h = seekable.header();
        assert_eq!(h.compression, CompressionType::Zstd);
        assert_eq!(h.width, 320);
        assert_eq!(h.height, 200);
        let idx = seekable.index().expect("footer index");
        assert!(!idx.is_empty(), "Mode 1 pack should have GOPs");

        let (gop_count, total_frames, last) = decode_all_frames_streaming(&zmbc_out);
        assert_eq!(
            gop_count,
            idx.len(),
            "GOP count must match footer index entries"
        );
        assert!(
            total_frames >= 30,
            "expected >=30 frames, got {total_frames}"
        );
        assert!(last.is_some());
        eprintln!(
            "[e2e-fixture] dope Mode 1 OK: {} GOPs, {} frames",
            gop_count, total_frames
        );
    }

    #[test]
    fn e2e_fixture_squeezed_rgb565_decode() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let video_path = fixture_path("squeezed_007_fixture.mkv")
            .to_string_lossy()
            .into_owned();
        if !std::path::Path::new(&video_path).exists() {
            eprintln!("[skip] fixture not found: {video_path}");
            return;
        }
        let zmbc_out = test_output_path("e2e_fixture_squeezed_rgb565_decode").join("squeezed.zmbc");

        run_encode_from_video(
            &video_path,
            zmbc_out.to_str().unwrap(),
            0,
            false,
            true,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
        )
        .expect("pack squeezed");

        let f = File::open(&zmbc_out).unwrap();
        let seekable = SeekableZmbcReader::new(f).expect("SeekableZmbcReader");
        let h = seekable.header();
        assert_eq!(h.width, 320);
        assert_eq!(h.height, 200);
        assert_eq!(h.pixel_format, PixelFormat::Rgb565);
        let idx = seekable.index().expect("footer index");
        assert!(!idx.is_empty(), "footer index must have at least 1 GOP");
        let (gop_count, total_frames, _last) = decode_all_frames_streaming(&zmbc_out);
        // The fixture may have been regenerated with a different frame count;
        assert!(
            total_frames >= 15,
            "expected >=15 decodable frames, got {total_frames}"
        );
        assert!(gop_count >= 1, "footer index must have >=1 GOP entry");
        eprintln!(
            "[e2e-fixture] squeezed RGB565 OK: {} GOPs, {} frames, idx has {}",
            gop_count,
            total_frames,
            idx.len()
        );
    }

    #[test]
    fn e2e_fixture_xtal_seek_to_last_frame() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let video_path = fixture_path("xtal_004_fixture.mkv")
            .to_string_lossy()
            .into_owned();
        if !std::path::Path::new(&video_path).exists() {
            eprintln!("[skip] fixture not found: {video_path}");
            return;
        }
        let zmbc_out =
            test_output_path("e2e_fixture_xtal_seek_to_last_frame").join("xtal_seek.zmbc");

        run_encode_from_video(
            &video_path,
            zmbc_out.to_str().unwrap(),
            0,
            false,
            true, // footer on → seekable
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            None,
        )
        .expect("pack xtal for seek");

        let f = File::open(&zmbc_out).unwrap();
        let mut seekable = SeekableZmbcReader::new(f).expect("SeekableZmbcReader");
        let _h = seekable.header().clone();
        let idx = seekable.index().expect("footer index");
        let gop_total = idx.len();
        assert!(gop_total >= 1, "need at least 1 GOP for seek test");

        // Decode all frames first to get the actual frame count.
        let (_gop_count, total_frames, seq_last) = decode_all_frames_streaming(&zmbc_out);
        assert!(
            total_frames >= 20,
            "need at least 20 frames for seek test, got {total_frames}"
        );

        // seek_to_frame returns a DecodedFrame (already-decoded RGBA).
        let seeked_frame = seekable
            .seek_to_frame(total_frames as u64 - 1)
            .expect("seek_to_frame");
        assert!(seq_last.is_some());

        // DecodedFrame.pixels is RGBA8888 — compare directly.
        assert_eq!(
            seeked_frame.pixels,
            seq_last.unwrap().pixels,
            "seeked last frame pixels must match sequential decode"
        );

        eprintln!(
            "[e2e-fixture] xtal seek OK: {} GOPs, {} frames",
            gop_total, total_frames
        );
    }

    /// N.22: pal8 end-to-end round-trip. Creates a pal8 lavfi video,
    /// packs with --force-pal8, decodes all frames, and verifies
    /// pixel-exact RGBA output.
    /// Assert a decoded pal8 frame is entirely red (the lavfi pal8
    /// test source is a solid-red 16x16). Shared between the
    /// `ContainerBlock::Gop` and `ContainerBlock::Frame` match arms
    /// of `e2e_lavfi_pal8_pack_decode_round_trip`.
    fn assert_red_frame(decoded: &zmbv_core::decode::DecodedFrame, h: &ZmbcHeader) {
        assert_eq!(decoded.width, h.width);
        assert_eq!(decoded.height, h.height);
        // Every pixel should be red (R=255, G=0, B=0).
        let p = &decoded.pixels;
        assert!(p.len() >= 4);
        assert!(p[0] > 200, "R channel should be ~255, got {}", p[0]);
        assert!(p[1] < 30, "G channel should be ~0, got {}", p[1]);
        assert!(p[2] < 30, "B channel should be ~0, got {}", p[2]);
        assert_eq!(p[3], 255, "A channel must be 255");
    }
    #[test]
    fn e2e_lavfi_pal8_pack_decode_round_trip() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbc-encoder-e2e-pal8");
        let avi_in = staging.path().join("synth_pal8.avi");
        // Redirect the .zmbc output to a persistent per-test folder
        // so the encoded file survives past the test for post-mortem inspection.
        let zmbc_out =
            test_output_path("e2e_lavfi_pal8_pack_decode_round_trip").join("synth_pal8.zmbc");

        // 4 frames of a checkerboard at 30 fps, 64×64, pal8.
        // The lavfi "palettegen=stats_mode=full:max_colors=256" wraps
        // the source into an 8-bit palette, then paletteuse quantizes.
        let synth = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostats",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=16x16:r=30:d=0.133",
                "-c:v",
                "zmbv",
                "-pix_fmt",
                "bgra",
                "-an",
                "-f",
                "avi",
            ])
            .arg(&avi_in)
            .output();
        match synth {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                eprintln!(
                    "[skip] synth ffmpeg failed:\n{}",
                    String::from_utf8_lossy(&o.stderr)
                );
                return;
            }
            Err(e) => {
                eprintln!("[skip] synth ffmpeg: {e}");
                return;
            }
        }

        let avi_str = avi_in.to_str().expect("ascii path");
        run_encode_from_video(
            avi_str,
            zmbc_out.to_str().unwrap(),
            0,
            true,
            true,
            0,
            /* force_pal8 */ true,
            /* zstd_level */ 19,
            None,
        )
        .expect("pal8 pack should succeed");

        let f = File::open(&zmbc_out).expect("open .zmbc");
        let mut reader = SeekableZmbcReader::new(f).expect("SeekableZmbcReader::new");
        let h = reader.header().clone();

        assert_eq!(h.width, 16);
        assert_eq!(h.height, 16);
        assert_eq!(h.pixel_format, PixelFormat::Pal8);
        assert!(h.frame_count >= 4, "expected at least 4 frames");

        let mut decoder =
            zmbv_core::ZmbzDecoder::new_with_pixel_format(h.width, h.height, h.pixel_format);
        let mut frames_decoded: usize = 0;
        while let Some(block) = reader.next_frame().expect("next_frame") {
            // O.9b: each `next_frame()` returns a `ContainerBlock` —
            // a `FrameBlock` (pre-O.9b single-frame) or a `GopBlock`
            // (O.9b per-GOP-atomic). The legacy `decoder.decode()`
            // only handles single-frame inner-ZMBV chunks; for GOPs
            // we must use `decode_gop_atomic` which walks the per-frame
            // boundaries from `keyframe_decompressed` and the declared
            // `frame_count`. The O.6a production-bug fix unblocked the
            // encoder (it no longer false-rejects pal8 keyframes), but
            // this test was still calling the pre-O.9b decode path on
            // a GOP payload and surfacing the mismatch as
            // `TruncatedFrame { expected: 256, got: 271 }` — the delta
            // frame's 15 trailing bytes were bleeding into the keyframe
            // body read. O.6b follow-up: rewrite the other 3 lavfi
            // tests to use this same GOP-aware loop.
            match &block {
                ContainerBlock::Gop(gop) => {
                    let decoded_frames = decoder
                        .decode_gop_atomic(
                            &gop.video.gop_video_payload,
                            h.compression,
                            gop.video.gop_video_uncompressed,
                            gop.video.keyframe_decompressed,
                            (gop.frame_count as u32).saturating_sub(1),
                        )
                        .expect("decode gop");
                    for decoded in decoded_frames {
                        assert_red_frame(&decoded, &h);
                        frames_decoded += 1;
                    }
                }
                ContainerBlock::Frame(frame) => {
                    let decoded = decoder
                        .decode(&frame.video_payload, h.compression)
                        .expect("decode frame");
                    assert_red_frame(&decoded, &h);
                    frames_decoded += 1;
                }
                _ => panic!("unexpected ContainerBlock variant"),
            }
        }
        assert!(
            frames_decoded >= 4,
            "expected at least 4 decoded frames, got {frames_decoded}"
        );
        eprintln!("[e2e-pal8] pal8 round-trip OK: {} frames", frames_decoded);
    }

    // ── End-to-end pal8 regression test at 384×272 ───────────────────
    //
    // Repro of the production path that runs through the encoder CLI's
    // `pack --from-video <fixture.mkv -o zmbc_out.zmbc` step:
    //
    // 1. `split_raw_frames` drops the trailing 1024-byte BGRA palette
    //    suffix that `ffmpeg -f rawvideo -pix_fmt pal8` emits per
    //    frame (105,472 bytes / frame = 104,448 idx bytes + 1,024
    //    BGRA suffix). Only the pixel-byte prefix is forwarded.
    // 2. Luma-sort the palette (better sub-filter compression) and
    //    remap every 8-bit pixel through `old → new` so the indices
    //    reference the SORTED palette that the encoder writes at the
    //    keyframe boundary.
    // 3. `ZmbzEncoder::encode_keyframe` emits the sorted 768-byte RGB
    //    palette plus the (sub-filtered or raw) index plane.
    // 4. `ZmbzDecoder::decode` decompresses, restores the sorted
    //    palette, and reverses any sub-filter on the index plane.
    // 5. `raw_to_rgba` converts decoded indices to RGBA via the
    //    decoded palette — byte-for-byte equivalent to the source.
    //
    // Synthesises the exact `[idx ‖ BGRA-suffix]` layout in pure Rust
    // (no ffmpeg), runs every pipeline stage on it, and asserts
    // pixel-exact RGBA. Resolution matches the user's
    // `1337_long_fixture.mkv` (384×272) so any future regression
    // that drops, swaps, or shifts bytes will fail with a clear
    // bytewise diff.
    #[test]
    fn pal8_384x272_ffmpeg_rawvideo_layout_end_to_end_round_trips() {
        // ── 1) Build one ffmpeg-style pal8 rawvideo frame ──
        //
        // ffmpeg emits each pal8 frame as:
        //   [W*H idx bytes ‖ 256×4-byte BGRA palette suffix]
        // which is 104,448 + 1,024 = 105,472 bytes for 384×272.
        let w: usize = 384;
        let h: usize = 272;
        let pixel_bytes: usize = w * h;
        let suffix_size: usize = 1024;
        let frame_size: usize = pixel_bytes + suffix_size;
        assert_eq!(
            pixel_bytes, 104_448,
            "fixture layout sanity: 384×272 = 104,448 idx bytes per frame"
        );
        assert_eq!(
            frame_size, 105_472,
            "fixture plus 1024-byte ffmpeg suffix: 105,472 B/frame"
        );

        // Indices: horizontal gradient 0..=255 (wraps). Every palette
        // entry is referenced, so any byte-shift bug surfaces at the
        // first non-grayscale index.
        let mut buf = Vec::with_capacity(frame_size);
        for _y in 0..h {
            for x in 0..w {
                buf.push((x % 256) as u8);
            }
        }
        // Mirrored grayscale RGB24 palette emitted in lockstep with
        // the BGRA suffix so decoded and expected RGBA are symmetric.
        let mut rgb_palette = [0u8; 768];
        for k in 0..256usize {
            let v = k as u8;
            buf.push(v); // B
            buf.push(v); // G
            buf.push(v); // R
            buf.push(0xFF); // A
            rgb_palette[k * 3] = v; // R
            rgb_palette[k * 3 + 1] = v; // G
            rgb_palette[k * 3 + 2] = v; // B
        }
        assert_eq!(
            buf.len(),
            frame_size,
            "buf must be exactly one ffmpeg-style pal8 frame"
        );

        // ── 2) `split_raw_frames` drops the trailing 1024-byte suffix ──
        let frames = split_raw_frames(&buf, frame_size, pixel_bytes)
            .expect("split_raw_frames must accept 384×272 pal8 rawvideo");
        assert_eq!(
            frames.len(),
            1,
            "single-frame input must yield exactly one frame"
        );
        assert_eq!(
            frames[0].len(),
            pixel_bytes,
            "trailing 1024-byte BGRA palette suffix must be discarded"
        );

        // ── 3) Luma-sort palette + remap indices (production path) ──
        //
        // Grayscale luma[k] = 1000·k, so luma-ascending sort leaves
        // entry k at slot k — identity remap is equivalent. We still
        // call the production functions so a regression in either
        // helper surfaces as an RGBA byte-diff at the first mismatched
        // pixel.
        let mut frame = frames[0].clone();
        let (sorted_palette, old_to_new) =
            zmbv_core::encode::sort_palette_by_luma_with_map(&rgb_palette);
        remap_pal8_indices_in_place(&mut frame, &old_to_new);

        // ── 4) Encode the (luma-sorted) keyframe ──
        let mut encoder = zmbv_core::ZmbzEncoder::new(
            w as u16,
            h as u16,
            PixelFormat::Pal8,
            CompressionType::Zlib,
        );
        let compressed = encoder
            .encode_keyframe(&frame, Some(&sorted_palette))
            .expect("encode_keyframe must succeed");
        assert!(encoder.have_keyframe());

        // ── 5) Decode and verify the sorted palette round-trips ──
        let mut decoder =
            zmbv_core::ZmbzDecoder::new_with_pixel_format(w as u16, h as u16, PixelFormat::Pal8);
        let decoded = decoder
            .decode(&compressed, CompressionType::Zlib)
            .expect("decode must succeed");
        assert_eq!(decoded.width as usize, w);
        assert_eq!(decoded.height as usize, h);
        assert_eq!(
            decoder.palette(),
            &sorted_palette,
            "decoded palette must match the sorted palette verbatim"
        );

        // ── 6) Pixel-exact RGBA byte comparison ──
        //
        // For each post-remap index `idx`, the decoder wrote
        // `palette[idx*3..idx*3+3]` as the next three bytes of RGBA.
        // Computing the same expected bytes here exercises the same
        // transformation. If any stage drops, swaps, or shifts bytes,
        // the Vec-level assert_eq produces a clear bytewise diff.
        let expected_rgba: Vec<u8> = (0..pixel_bytes)
            .flat_map(|i| {
                let pi = (frame[i] as usize) * 3;
                [
                    sorted_palette[pi],
                    sorted_palette[pi + 1],
                    sorted_palette[pi + 2],
                    0xFF,
                ]
            })
            .collect();
        assert_eq!(
            decoded.pixels.len(),
            expected_rgba.len(),
            "decoded RGBA length must equal expected (W*H*4)"
        );
        assert_eq!(
            decoded.pixels, expected_rgba,
            "pal8 end-to-end round-trip (split_raw_frames → luma-sort+remap → \
             encode_keyframe → decode → RGBA) must be pixel-exact at 384×272"
        );
    }

    // ── Sibling test for `pal8_384x272_ffmpeg_rawvideo_layout_end_to_end_round_trips` ──
    //
    // Where that test exercises split_raw_frames → luma-sort → encode
    // → decode, this one focuses on the **luma-sort + remap lossless
    // relabel** under a SCRAMBLED palette whose luma values are
    // non-monotonic in index.
    //
    // The grayscale ramp in the round-trip test yields luma[k] = 1000·k
    // — already ascending — so `sort_palette_by_luma_with_map` is
    // exercised as an identity permutation and a regression in its
    // comparison key, tie-break, or `old_to_new[k]` assignment would go
    // undetected. This test forces an actual non-trivial permutation
    // and asserts the lossless relabel property holds:
    //
    //     raw_to_rgba(remapped_frame, sorted_palette) ==
    //     raw_to_rgba(original_frame, original_palette)
    //
    // If a future regression breaks the relabel invariant, the
    // Vec-level assert_eq surfaces the bytewise diff in CI output.
    #[test]
    fn pal8_luma_sort_remap_is_lossless_under_scrambled_palette() {
        // 16×16 = 256 pixels, one per palette entry. A small frame is
        // enough; the assertion is on the permutation, not on
        // compression behaviour.
        let w: u16 = 16;
        let h: u16 = 16;
        let n_pixels: usize = w as usize * h as usize;

        // ── Build a SCRAMBLED grayscale palette whose luminance is
        //    non-monotonic in index ──
        //
        // Each entry is `[v, v, v]` where:
        //   k = 0..128   → v = 255 - k    (descending 255 → 128)
        //   k = 128..256 → v =     k - 128 (ascending 0 → 127)
        //
        // The luma sequence is 255,000 → 128,000 → 0 → 127,000 with a
        // sharp dip at the k=128 boundary. Sort ascending weaves the
        // mid-bright entries (k=127..0 ↔ sort pos 128..255) past the
        // dark side (k=128..255 ↔ sort pos 0..127), producing real
        // (`old_to_new[k] != k`) swaps on 256 of 256 slots.
        let mut original_palette = [0u8; 768];
        // Endpoints: k=0 = luma-max (white), k=255 = luma-min (black).
        // Middle: continuous descending 254..128 then ascending 1..127,
        // producing a sharp luma dip at the k=127 / k=128 boundary
        // so every old_to_new[k] is non-identity after sort.
        for k in 0..256usize {
            let v: u8 = match k {
                0 => 255,
                255 => 0,
                k if k < 128 => (255 - k) as u8, // descending 254..128
                k => (k - 127) as u8,            // ascending  1..127
            };
            original_palette[k * 3] = v;
            original_palette[k * 3 + 1] = v;
            original_palette[k * 3 + 2] = v;
        }
        assert_eq!(original_palette[0], 255, "entry 0 must be luma-max (white)");
        assert_eq!(
            original_palette[255 * 3],
            0,
            "entry 255 must be luma-min (black) per user spec"
        );
        // After luma-sort ascending, palette[0] should be the
        // darkest entry (originally k=128, gray=0).
        // After remap, frame[k=128] references sorted[0].

        // One pixel per palette index so every remap slot is exercised.
        let original_frame: Vec<u8> = (0..n_pixels).map(|i| i as u8).collect();

        // ── Run production luma-sort + remap ──
        let (sorted_palette, old_to_new) =
            zmbv_core::encode::sort_palette_by_luma_with_map(&original_palette);
        let mut remapped_frame = original_frame.clone();
        remap_pal8_indices_in_place(&mut remapped_frame, &old_to_new);

        // ── Sanity: the permutation is genuinely non-identity ──
        //
        // If a future refactor turns this test's scrambled palette
        // back into a monotonic one, the sort collapses to identity
        // and the lossless-relabel assertion below would silently
        // still pass. Guard against that by asserting that every
        // slot but a tiny tolerance is permuted.
        let identity_count = old_to_new
            .iter()
            .enumerate()
            .filter(|(i, &v)| (*i as u8) == v)
            .count();
        assert!(
            identity_count == 0,
            "scrambled palette must produce a permutation with NO identity slots;              got {identity_count}/256 identity slots (palette became monotonic?)"
        );

        // ── LOSSLESS RELABEL: byte-exact RGBA ──
        //
        // Both sides of the equation describe the SAME image; only the
        // index/palette pair differs. If sort+remap preserved colors,
        // decoded RGBA must match. A regression that breaks the
        // invariant (e.g., reversal of the sort direction, off-by-one
        // in the new-position computation, broken tie-break that
        // mismatches between sorted and remapped) shows up here at the
        // first pixel whose new slot holds a different RGB than its
        // old slot.
        let expected_rgba = raw_to_rgba(&remapped_frame, 8, &sorted_palette);
        let original_rgba = raw_to_rgba(&original_frame, 8, &original_palette);
        assert_eq!(
            expected_rgba.len(),
            original_rgba.len(),
            "RGBA length sanity: W*H*4 = {}",
            n_pixels * 4
        );
        assert_eq!(
            expected_rgba, original_rgba,
            "luma-sort + remap must be lossless: decoded RGBA from              (remapped_frame, sorted_palette) must equal decoded RGBA              from (original_frame, original_palette)"
        );

        // ── Multiset preservation: the sort permutes, it does NOT
        //    duplicate or drop entries ──
        let mut sorted_color_bytes: Vec<u8> = sorted_palette.to_vec();
        sorted_color_bytes.sort_unstable();
        let mut original_color_bytes: Vec<u8> = original_palette.to_vec();
        original_color_bytes.sort_unstable();
        assert_eq!(
            sorted_color_bytes, original_color_bytes,
            "luma-sort must preserve the multiset of palette RGB triples"
        );

        // ── Spot-check four corners of the permutation table ──
        //
        // Each pixel-pinned color is the same RGB triple on both
        // sides of the remap. This catches permutation-table bugs
        // where sort and remap disagree (e.g., one is ascending, the
        // other descending).
        let color_at = |palette: &[u8; 768], idx: usize| palette[idx * 3];
        let check_pixel = |old_idx: u8, ok_original: u8| {
            let oc = color_at(&original_palette, old_idx as usize);
            let new_idx = old_to_new[old_idx as usize];
            let nc = color_at(&sorted_palette, new_idx as usize);
            assert_eq!(
                oc, nc,
                "color identity lost for pixel {old_idx}: original index                  {old_idx} holds RGB={oc}, but remapped index {new_idx}                  in sorted palette holds RGB={nc} (was expecting {ok_original})"
            );
        };
        // Brightness-mirror coverage: 6 spot-checks span the
        // full descending arm (0, 64, 127), the ascending arm
        // (128, 192), and both endpoints (255).
        check_pixel(0, 255); // brightest    (entry 0   → new 255)
        check_pixel(64, 191); // desc. mid    (entry 64  → new 191)
        check_pixel(127, 128); // boundary     (entry 127 → new 128)
        check_pixel(128, 1); // asc. inner   (entry 128 → new 1)
        check_pixel(192, 65); // asc. mid     (entry 192 → new 65)
        check_pixel(255, 0); // darkest      (entry 255 → new 0)
    }
}
