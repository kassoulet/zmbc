#![allow(clippy::doc_lazy_continuation)]
//! HTML report generation for `zmbc-encoder pack --report <path>`.
//!
//! Mirrors `zmbc-inspect`'s HTML output style but the report's content
//! comes from the encode-time provenance the inspector can't see:
//!
//! 1. **Input** — ffprobe-derived stats (resolution / framerate / pixel
//! format / audio params / duration / bitrate / container) sampled
//! before encode.
//! 2. **Output** — `.zmbc` header + footer-derived stats (file size,
//! GOP count, stream CRC-32C verification, mean GOP size) sampled
//! from the just-written file via `SeekableZmbcReader`.
//! 3. **Conversion** — encode-time measurements the encoder captures
//! in-process: total frames, raw vs packed bytes, compression ratio,
//! encode elapsed.
//! 4. **Embedded captures** — up to 10 representative frames evenly-
//! spaced across the video (frame 0 and the last frame are always
//! included; sources with fewer than 10 frames total include every
//! frame), decoded from the output `.zmbc`, encoded as PNG,
//! base64-embedded in the HTML as `data:image/png;base64,...` URIs.
//! The report is fully self-contained; opening it offline renders
//! identically.
//!
//! ## Module shape
//!
//! Pure data-in → HTML-string-out. No clap, no `zmbc-cli` types, no
//! subprocess calls. The `encode` pipeline is the only caller and owns
//! the assembly of [`ReportContext`] from the various in-process sources.
//!
//! Same dependency versions as `zmbc-inspect`: `png = "0.17"`, `base64 = "0.22"`.
//!
//! Run: `cargo test -p zmbc-encoder --lib report::tests::*`

use std::path::Path;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};

use zmbc_core::{CompressionType, PixelFormat, SeekableZmbcReader};

use crate::estimate::{estimate_peak_memory, MemoryReport};

/// Probe-derived stats about the input source (captured BEFORE encode).
/// All `Option<…>` fields correspond to ffprobe's `-show_entries`
/// misses for sources that simply don't carry that metadata (e.g. raw
/// `.yuv` has no container, `.wav` has no video).
#[derive(Debug, Clone)]
pub struct InputStats {
    /// Absolute or relative path of the source file (printed verbatim).
    pub source_path: String,
    /// Container family reported by ffprobe's `format_name` (e.g.
    /// `"matroska,webm"`, `"avi"`). `None` when ffprobe wasn't asked
    /// or the source has no container (raw `.yuv`, FLAC, …).
    pub container: Option<String>,
    pub width: u16,
    pub height: u16,
    /// Raw pixel-format string from ffprobe's `pix_fmt` — preserved
    /// alongside our internal [`PixelFormat`] for display ("rgba",
    /// "yuv420p", etc., including non-ZMBC formats that trigger the
    /// `from_pix_fmt` reject).
    pub pixel_format_str: Option<String>,
    /// ZMBC-compatible `PixelFormat` after our ffprobe → ZMBC
    /// mapping. `None` when the source format is rejected (the
    /// encoder would have errored before getting here in that case —
    /// recorded for the report nonetheless).
    pub pixel_format_zmbc: Option<PixelFormat>,
    pub framerate_num: u32,
    pub framerate_den: u32,
    pub has_audio: bool,
    /// Audio codec name from ffprobe (`"aac"`, `"mp3"`, `"flac"`,
    /// `"opus"`). `None` when there's no audio track.
    pub audio_codec: Option<String>,
    pub audio_sample_rate: u32,
    pub audio_channels: u8,
    pub duration_secs: f64,
    /// ffprobe's `bit_rate` for the format-level aggregate (video +
    /// audio when applicable). `None` when the container doesn't
    /// report one (e.g. live / VFR / mid-stream sources).
    pub total_bitrate: Option<u64>,
    /// Display aspect ratio (PAR) from the source video. `None` when
    /// ffprobe didn't expose a `sample_aspect_ratio` for the source
    /// (raw `.yuv`, scrubbed WebM, sources ffprobe was never asked
    /// about, etc.). The output's PAR is the authoritative value —
    /// this is the source-side provenance so an audit reader can see
    /// whether the encoder re-stretched the source's PAR.
    pub display_aspect_ratio: Option<u8>,
}

impl InputStats {
    /// Framerate in Hz (rational division; 0 when the denominator
    /// is missing).
    pub fn fps_hz(&self) -> f64 {
        if self.framerate_den == 0 {
            0.0
        } else {
            self.framerate_num as f64 / self.framerate_den as f64
        }
    }
}

/// Stats about the just-written `.zmbc`, sampled via
/// `SeekableZmbcReader::new` AFTER the writer's `finalize`.
#[derive(Debug, Clone)]
pub struct OutputStats {
    /// Absolute or relative path of the.zmbc file.
    pub output_path: String,
    /// Parsed-on-disk header (the canonical source of truth after
    /// the writer's `reconcile_written_frame_count` back-patch).
    pub width: u16,
    pub height: u16,
    pub pixel_format: PixelFormat,
    pub compression: CompressionType,
    pub framerate_num: u32,
    pub framerate_den: u32,
    pub audio_codec: String,
    pub audio_sample_rate: u32,
    pub audio_channels: u8,
    pub audio_bits_per_sample: u8,
    pub frame_count: u32,
    /// File size in bytes (post-write).
    pub file_size_bytes: u64,
    /// Number of GOPs in the per-GOP footer index. `None` when the
    /// file was written without a footer (the encoder's `--no-footer-index`
    /// opt-out path).
    pub gop_count: Option<usize>,
    /// CRC-32C value stamped in the trailer; `None` for footer-less writes.
    pub stream_crc32c: Option<u32>,
    /// `true` when the constructor verified the stamped CRC against
    /// a fresh `header + every_container_block` walk. `false` only
    /// when the constructor had to degrade to streaming-only because
    /// the footer was corrupt at open time — the report prints a
    /// warning in that case so audit readers see why the CRC isn't
    /// authoritative.
    pub stream_crc_verified: bool,
    /// Mean GOP block size in bytes (sum of `IndexEntry::keyframe_block_size`
    /// / `gop_count`). `None` when no footer was written.
    pub mean_gop_size_bytes: Option<u64>,
    /// Mean keyframe body size in bytes. The current current GOP-atomic
    /// format aggregates K frames per GOP and re-compresses with one
    /// shared zlib/zstd dictionary; the per-KF vs per-DF split within a
    /// GOP is not stored on disk and cannot be reconstructed without
    /// re-decoding every GOPBlock. Honesty in the report: this is
    /// reported as `None` ("N/A; per-GOP aggregate only") today.
    pub mean_kf_size_bytes: Option<u64>,
    pub mean_df_size_bytes: Option<u64>,
    /// Per-GOP video stats: one entry per GopBlock, derived from the
    /// on-disk lead-in (frame_count + gop_video_compressed). Empty
    /// when the encoder was run with `--no-footer-index` or when
    /// the file was written without a footer.
    pub per_gop_stats: Vec<zmbc_core::GopStat>,
    /// Display aspect ratio (PAR) stamped into the.zmbc header at
    /// write time (T.8 — closed enum: 0x00 = square 1:1, 0x01 = 4:3
    /// stretched for DOS captures). Always populated from the parsed
    /// header; the header reader rejects unknown PAR values so this
    /// is a well-defined u8.
    pub display_aspect_ratio: u8,
    /// Size of the metadata block in bytes (0 = no metadata). Used to
    /// compute the container-overhead portion of the space breakdown.
    pub metadata_size: u32,
    /// Estimated peak decode memory (§6.31). `None` when per-GOP stats or
    /// gop_count are unavailable (e.g. no footer index was written).
    pub memory_estimate: Option<MemoryReport>,
}

/// Encode-time measurements captured inside `write_zmbc_reencode`.
#[derive(Debug, Clone)]
pub struct ConversionStats {
    pub frames: u32,
    pub raw_bytes: u64,
    pub packed_bytes: u64,
    /// `raw_bytes / packed_bytes`. `0.0` when either side is zero.
    pub compression_ratio: f64,
    pub encode_elapsed: Duration,
    /// GOP count actually written (always known; the encoder
    /// parallelises GOP encoding across threads).
    pub gop_count: usize,
    /// Mean GOP size from the write-side `FooterIndexTracker` —
    /// same value as `OutputStats::mean_gop_size_bytes` when both are
    /// available; included here so the report reflects the in-flight
    /// number even if (in principle) the footer wasn't written.
    pub mean_gop_bytes: u64,
}

/// One embedded capture: a literal PNG payload + a caption the HTML
/// template renders below the image.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub caption: String,
    pub png_base64: String,
}

/// Full report context assembled by the encoder pipeline.
#[derive(Debug, Clone)]
pub struct ReportContext {
    pub input: InputStats,
    pub output: OutputStats,
    pub conversion: ConversionStats,
    pub snapshots: Vec<Snapshot>,
    /// Wall-clock time the report was generated, formatted as
    /// RFC 3339 (`chrono` not used to keep the dependency footprint
    /// minimal). `None` when the host's clock can't be read.
    pub generated_at: Option<String>,
}

/// Render the full HTML report as a single `String`.
///
/// Self-contained: no external CSS, no JS, no image references outside
/// the embedded `data:image/png;base64,…` URIs. Opening the file with
/// `file://` in any modern browser renders identically to serving it
/// from a static site.
pub fn render_report_html(ctx: &ReportContext) -> String {
    let mut out = String::new();
    out.push_str("<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\n");
    out.push_str(&format!(
        "<title>zmbc-encoder report — {}</title>\n",
        escape(&ctx.input.source_path)
    ));
    out.push_str(STYLE);
    out.push_str("</head><body>\n");

    out.push_str(&format!(
        "<h1>zmbc-encoder HTML report</h1>\n<p class=\"subtitle\">{}</p>\n",
        escape(&ctx.input.source_path)
    ));
    if let Some(ts) = &ctx.generated_at {
        out.push_str(&format!(
            "<p class=\"subtitle\">generated: {}</p>\n",
            escape(ts)
        ));
    }

    out.push_str("<nav>\n");
    out.push_str("  <a href=\"#input\">Input</a>\n");
    out.push_str("  <a href=\"#output\">Output</a>\n");
    if !ctx.output.per_gop_stats.is_empty() {
        out.push_str("  <a href=\"#per-gop\">Per-GOP</a>\n");
    }
    out.push_str("  <a href=\"#conversion\">Conversion</a>\n");
    if !ctx.snapshots.is_empty() {
        out.push_str("  <a href=\"#captures\">Captures</a>\n");
    }
    if ctx.output.memory_estimate.is_some() {
        out.push_str("  <a href=\"#memory\">Memory</a>\n");
    }
    out.push_str("</nav>\n");

    out.push_str(&render_input_section(&ctx.input));
    out.push_str(&render_output_section(&ctx.output));
    if !ctx.output.per_gop_stats.is_empty() {
        out.push_str(&render_per_gop_section(&ctx.output.per_gop_stats));
    }
    out.push_str(&render_conversion_section(&ctx.conversion));
    if !ctx.snapshots.is_empty() {
        out.push_str(&render_captures_section(&ctx.snapshots));
    }

    out.push_str("</body></html>\n");
    out
}

fn render_input_section(input: &InputStats) -> String {
    let mut out = String::new();
    out.push_str("<h2 id=\"input\">Input</h2>\n<table class=\"summary\">\n");
    let row = |label: &str, value: String| {
        format!("<tr><th>{}</th><td>{}</td></tr>\n", escape(label), value)
    };

    out.push_str(&row("Source", escape(&input.source_path)));
    out.push_str(&row(
        "Container",
        input
            .container
            .as_deref()
            .map(escape)
            .unwrap_or_else(|| "—".to_string()),
    ));
    out.push_str(&row(
        "Resolution",
        format!("{}×{}", input.width, input.height),
    ));
    out.push_str(&row(
        "Pixel aspect ratio",
        match input.display_aspect_ratio {
            Some(par) => {
                let (dw, dh, ratio) = display_dimensions(input.width, input.height, par);
                format!(
                    "{} — display ~{}×{} ({})",
                    aspect_ratio_label(par),
                    dw,
                    dh,
                    ratio
                )
            }
            None => "— (ffprobe SAR not yet parsed by the encoder)".to_string(),
        },
    ));
    out.push_str(&row(
        "Pixel format (ffprobe)",
        input
            .pixel_format_str
            .as_deref()
            .map(escape)
            .unwrap_or_else(|| "—".to_string()),
    ));
    out.push_str(&row(
        "Pixel format (ZMBC)",
        match input.pixel_format_zmbc {
            Some(pf) => format!("{} (0x{:02X})", pixel_format_name(pf), u8::from(pf)),
            None => "— (unsupported by ZMBC; encoder would have rejected)".to_string(),
        },
    ));
    out.push_str(&row(
        "Framerate (exact rational)",
        format!(
            "{}/{} = {:.4} Hz",
            input.framerate_num,
            input.framerate_den,
            input.fps_hz()
        ),
    ));
    out.push_str(&row("Duration", format!("{:.3} s", input.duration_secs)));
    out.push_str(&row(
        "Total bitrate",
        input
            .total_bitrate
            .map(|b| format!("{} bps ({:.2} Mbps)", b, b as f64 / 1_000_000.0))
            .unwrap_or_else(|| "—".to_string()),
    ));
    out.push_str(&row(
        "Audio",
        if input.has_audio {
            format!(
                "{} — {} ch, {} Hz{}",
                input
                    .audio_codec
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                input.audio_channels,
                input.audio_sample_rate,
                ""
            )
        } else {
            "none".to_string()
        },
    ));
    out.push_str("</table>\n");
    out
}

fn render_output_section(output: &OutputStats) -> String {
    let mut out = String::new();
    out.push_str("<h2 id=\"output\">Output</h2>\n<table class=\"summary\">\n");
    let row = |label: &str, value: String| {
        format!("<tr><th>{}</th><td>{}</td></tr>\n", escape(label), value)
    };

    out.push_str(&row("Path", escape(&output.output_path)));
    out.push_str(&row(
        "Resolution",
        format!("{}×{}", output.width, output.height),
    ));
    out.push_str(&row("Pixel aspect ratio", {
        let (dw, dh, ratio) =
            display_dimensions(output.width, output.height, output.display_aspect_ratio);
        format!(
            "{} — display ~{}×{} ({})",
            aspect_ratio_label(output.display_aspect_ratio),
            dw,
            dh,
            ratio
        )
    }));
    out.push_str(&row(
        "Pixel format",
        format!(
            "{} (0x{:02X})",
            pixel_format_name(output.pixel_format),
            u8::from(output.pixel_format)
        ),
    ));
    out.push_str(&row(
        "Compression",
        format!(
            "{} (0x{:02X})",
            compression_name(output.compression),
            u8::from(output.compression)
        ),
    ));
    out.push_str(&row(
        "Framerate (exact rational)",
        format!("{}/{}", output.framerate_num, output.framerate_den),
    ));
    out.push_str(&row("Frame count", format!("{}", output.frame_count)));
    out.push_str(&row(
        "Total size",
        format!(
            "{} bytes ({:.2} MiB)",
            output.file_size_bytes,
            output.file_size_bytes as f64 / (1024.0 * 1024.0)
        ),
    ));
    out.push_str(&row(
        "Audio",
        format!(
            "{} — {} ch, {} Hz, {} bps",
            output.audio_codec,
            output.audio_channels,
            output.audio_sample_rate,
            output.audio_bits_per_sample
        ),
    ));
    out.push_str(&row(
        "GOP count",
        output
            .gop_count
            .map(|n| n.to_string())
            .unwrap_or_else(|| "— (no footer index)".to_string()),
    ));
    out.push_str(&row(
        "Mean GOP block size",
        match output.mean_gop_size_bytes {
            Some(n) => format!("{} bytes", n),
            None => "—".to_string(),
        },
    ));
    out.push_str(&row(
        "Mean KF size",
        match output.mean_kf_size_bytes {
            Some(n) => format!("{} bytes", n),
            None => "N/A (per-GOP aggregate; no per-KF/per-DF split on disk)".to_string(),
        },
    ));
    out.push_str(&row(
        "Mean DF size",
        match output.mean_df_size_bytes {
            Some(n) => format!("{} bytes", n),
            None => "N/A (per-GOP aggregate; no per-KF/per-DF split on disk)".to_string(),
        },
    ));
    out.push_str(&row(
        "Footer stream CRC-32C",
        match output.stream_crc32c {
            Some(c) => format!(
                "0x{:08X}{}",
                c,
                if output.stream_crc_verified {
                    " (verified)"
                } else {
                    " (footer corrupt, unverified)"
                }
            ),
            None => "— (no footer)".to_string(),
        },
    ));
    // ── Space breakdown ────────────────────────────────────────────────────
    if let Some(gop_count) = output.gop_count {
        if gop_count > 0 && !output.per_gop_stats.is_empty() {
            out.push_str(&render_space_breakdown(
                output.file_size_bytes,
                gop_count,
                &output.per_gop_stats,
                output.metadata_size,
            ));
        }
    }

    // ── Estimated peak decode memory ───────────────────────────────────────
    if let Some(mem) = &output.memory_estimate {
        out.push_str(&render_memory_estimate(mem));
    }

    out.push_str("</table>\n");
    out
}

/// Compute and render a space-usage breakdown: how the total file size
/// is split between container overhead (header, GOP lead-ins, footer
/// index, trailer, metadata), compressed video payload, and compressed
/// audio payload — in absolute bytes and as a percentage of total.
///
/// Layout used for the calculation:
/// ```text
/// [Header: 40 B]
/// [GOPBlock 0: 27 B lead-in + video_0 + audio_0]
/// ...
/// [GOPBlock M-1: lead-in + video_M-1 + audio_M-1]
/// [Footer Index: M × 4 B]
/// [Metadata: metadata_size B]
/// [Trailer: 16 B]
/// ```
fn render_space_breakdown(
    file_size_bytes: u64,
    gop_count: usize,
    per_gop_stats: &[zmbc_core::GopStat],
    metadata_size: u32,
) -> String {
    use zmbc_core::HEADER_SIZE;
    use zmbc_core::INDEX_ENTRY_SIZE;
    use zmbc_core::TRAILER_SIZE;

    const GOP_LEAD_IN: u64 = 27;

    let gops = gop_count as u64;
    let total_video: u64 = per_gop_stats
        .iter()
        .map(|g| g.video_compressed_bytes as u64)
        .sum();

    // Container structure: header + per-GOP lead-ins + footer index entries + trailer + metadata
    let lead_in_total = gops * GOP_LEAD_IN;
    let index_total = gops * INDEX_ENTRY_SIZE as u64;
    let container_overhead = HEADER_SIZE as u64
        + lead_in_total
        + index_total
        + TRAILER_SIZE as u64
        + metadata_size as u64;

    // Audio payload = what's left after removing container overhead + video
    let known_total = container_overhead + total_video;
    let total_audio = file_size_bytes.saturating_sub(known_total);

    // Percentages (with 0-division guard)
    let pct = |bytes: u64| -> f64 {
        if file_size_bytes > 0 {
            (bytes as f64 / file_size_bytes as f64) * 100.0
        } else {
            0.0
        }
    };

    let mut out = String::new();
    out.push_str("<h3>Space breakdown</h3>\n");
    out.push_str("<table class=\"summary\">\n");
    let row = |label: &str, value: String| {
        format!("<tr><th>{}</th><td>{}</td></tr>\n", escape(label), value)
    };

    out.push_str(&row(
        "Container overhead",
        format!(
            "{} bytes ({:.2} MiB, {:.1}%) — header + {} GOP lead-ins + {} index entries + trailer + metadata",
            container_overhead,
            container_overhead as f64 / (1024.0 * 1024.0),
            pct(container_overhead),
            gop_count,
            gop_count,
        ),
    ));
    out.push_str(&row(
        "Video payload (compressed)",
        format!(
            "{} bytes ({:.2} MiB, {:.1}%)",
            total_video,
            total_video as f64 / (1024.0 * 1024.0),
            pct(total_video),
        ),
    ));
    out.push_str(&row(
        "Audio payload (compressed)",
        format!(
            "{} bytes ({:.2} MiB, {:.1}%)",
            total_audio,
            total_audio as f64 / (1024.0 * 1024.0),
            pct(total_audio),
        ),
    ));
    // Sanity row showing the sum matches file_size
    let sum = container_overhead + total_video + total_audio;
    let sanity = if sum == file_size_bytes {
        "✓".to_string()
    } else {
        format!("✗ off by {} bytes", sum.abs_diff(file_size_bytes))
    };
    out.push_str(&row(
        "Total (reconciled)",
        format!("{} bytes — {sanity}", file_size_bytes),
    ));

    out.push_str("</table>\n");
    out
}

fn render_per_gop_section(per_gop_stats: &[zmbc_core::GopStat]) -> String {
    let mut out = String::new();
    out.push_str("<h2 id=\"per-gop\">Per-GOP size</h2>\n");
    out.push_str("<p class=\"legend\">Per-GOP video size divided by the GOP's frame count, derived from each GopBlock lead-in. The trailing GOP often has a different frame count than the rest, so the per-GOP lead-in read is used (NOT the wrong ceiling-div derivation <code>declared_frames / entries.len()</code>).</p>\n");

    // ── Aggregate stats table ──────────────────────────────────────────────
    let n = per_gop_stats.len();
    let total_frames: u64 = per_gop_stats.iter().map(|g| g.frame_count as u64).sum();
    let total_video_bytes: u64 = per_gop_stats
        .iter()
        .map(|g| g.video_compressed_bytes as u64)
        .sum();
    let total_audio_bytes: u64 = per_gop_stats
        .iter()
        .map(|g| g.audio_compressed_bytes as u64)
        .sum();
    let mean_frame_size = if total_frames > 0 {
        total_video_bytes as f64 / total_frames as f64
    } else {
        0.0
    };
    let min_frame_size = per_gop_stats
        .iter()
        .map(|g| g.avg_frame_size_bytes)
        .fold(f64::INFINITY, f64::min);
    let max_frame_size = per_gop_stats
        .iter()
        .map(|g| g.avg_frame_size_bytes)
        .fold(0.0_f64, f64::max);
    let stddev_frame_size = if n > 1 {
        let variance: f64 = per_gop_stats
            .iter()
            .map(|g| {
                let d = g.avg_frame_size_bytes - mean_frame_size;
                d * d
            })
            .sum::<f64>()
            / n as f64;
        variance.sqrt()
    } else {
        0.0
    };

    out.push_str("<table class=\"summary\">\n");
    let row = |label: &str, value: String| {
        format!("<tr><th>{}</th><td>{}</td></tr>\n", escape(label), value)
    };
    out.push_str(&row("GOP count", n.to_string()));
    out.push_str(&row(
        "Total frames (sum of per-GOP frame_count)",
        total_frames.to_string(),
    ));
    out.push_str(&row(
        "Total video bytes (sum of gop_video_compressed)",
        format!(
            "{} bytes ({:.2} MiB)",
            total_video_bytes,
            total_video_bytes as f64 / (1024.0 * 1024.0)
        ),
    ));
    out.push_str(&row(
        "Total audio bytes (sum of gop_audio_compressed)",
        format!(
            "{} bytes ({:.2} MiB)",
            total_audio_bytes,
            total_audio_bytes as f64 / (1024.0 * 1024.0)
        ),
    ));
    out.push_str(&row(
        "Mean frame size (total_video / total_frames)",
        format!("{:.2} bytes/frame", mean_frame_size),
    ));
    out.push_str(&row(
        "Min frame size (per-GOP avg)",
        if min_frame_size.is_finite() {
            format!("{:.2} bytes/frame", min_frame_size)
        } else {
            "—".to_string()
        },
    ));
    out.push_str(&row(
        "Max frame size (per-GOP avg)",
        format!("{:.2} bytes/frame", max_frame_size),
    ));
    out.push_str(&row(
        "Stddev frame size (population, per-GOP avg)",
        format!("{:.2} bytes/frame", stddev_frame_size),
    ));
    out.push_str("</table>\n");

    // ── Per-GOP detail table (capped at 50 rows) ───────────────────────────
    // ── Per-GOP chart: visualise video_bytes across all GOPs ──────────────
    // The SVG is fully self-contained (no JS, no external deps). Per-bar
    // `<title>` children give hover tooltips with the exact byte count;
    // a dashed horizontal mean line overlays the bars; X-axis labels
    // mark the GOP indices at 0% / 25% / 50% / 75% / 100% of the bar
    // count so a 720-GOP video still reads cleanly. Chart renders ALL
    // GOPs — there is no companion cap matching the dropped table cap.
    out.push_str("<h3>Per-GOP video size</h3>\n");
    out.push_str("<p class=\"legend\">Stacked columns: <span style=\"color:#4a78c8\">▊ video</span> + <span style=\"color:#3d9e6a\">▊ audio</span> = GOP payload total (Y-axis auto-scaled in B/KiB/MiB). Dashed red line = mean of total across all GOPs. Hover a segment for exact byte counts.</p>\n");
    out.push_str(&render_per_gop_chart_svg(per_gop_stats));

    // ── Per-GOP detail table: ALL GOPs visible (no 50-row cap) ────────────
    // The 50-row cap was dropped because the encode-time invariants we
    // surface (per-frame size, per-GOP totals, last-frame correspondence)
    // apply to every GOP, not just the first 50 — and ZMBC GOPs are
    // typically compact enough that even 720+ GOPs render in <50 KiB of
    // HTML. The chart above is the primary visualisation; the table
    // below is for audit readers who want exact per-cell byte counts.
    out.push_str("<h3>Per-GOP detail</h3>\n");
    out.push_str("<table class=\"gop-table\">\n");
    out.push_str("<thead><tr><th>GOP #</th><th>Frames</th><th>Video bytes</th><th>Audio bytes</th><th>Avg frame size</th></tr></thead>\n");
    out.push_str("<tbody>\n");
    for (idx, g) in per_gop_stats.iter().enumerate() {
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{:.2}</td></tr>\n",
            idx,
            g.frame_count,
            g.video_compressed_bytes,
            g.audio_compressed_bytes,
            g.avg_frame_size_bytes,
        ));
    }
    out.push_str("</tbody>\n");
    out.push_str("</table>\n");
    out.push_str(&format!(
        "<p class=\"legend\">All {n} GOPs shown above — first column is the GOP index, last column is the GOP's per-frame average compressed-video size.</p>\n"
    ));

    out
}

/// Render an inline SVG stacked-bar chart of GOP video + audio bytes
/// across all GOPs. Video is the bottom segment (blue), audio is the
/// top segment (green/teal), stacked so the bar height shows their sum.
///
/// Self-contained: no JS, no external deps. Each bar segment is a
/// `<rect>` with a `<title>` child providing a hover tooltip with the
/// exact byte count. A dashed horizontal mean-of-total line overlays
/// the bars; X-axis tick labels mark the GOP indices at 0%, 25%, 50%,
/// 75%, and 100% of the bar count; Y-axis tick labels show the
/// byte-count value in the largest fitting unit (`B` / `KiB` / `MiB` /
/// `GiB`).
///
/// Returns an empty string when there are 0 GOPs — callers check
/// `n==0` if they need to suppress the section entirely (the
/// `render_report_html` dispatch already suppresses the whole
/// per-GOP section when `per_gop_stats.is_empty()`).
///
/// Layout constants:
/// - viewBox `0 0 1000 240`, scales fluidly via CSS to whatever width
///   the report's content column permits (`width: 100%` in `.gop-chart`).
/// - Plot area `x ∈ [50, 990]`, `y ∈ [20, 210]` — leaves margin for
///   axis labels on the left (50 px) and below (30 px).
///
/// Zero-height bar segments (GOP with `video_compressed_bytes == 0`
/// or `audio_compressed_bytes == 0`) are skipped — they're invisible
/// anyway, and emitting them would clutter the SVG with zero-height
/// rectangles that confuse the hover-tooltip cursor state.
fn render_per_gop_chart_svg(per_gop_stats: &[zmbc_core::GopStat]) -> String {
    let n = per_gop_stats.len();
    if n == 0 {
        return String::new();
    }

    // ── viewBox layout ────────────────────────────────────────────────────
    const VW: f64 = 1000.0;
    const VH: f64 = 240.0;
    const PLOT_X: f64 = 50.0;
    const PLOT_Y: f64 = 20.0;
    const PLOT_W: f64 = 940.0; // VW - left (50) - right (10)
    const PLOT_H: f64 = 190.0; // VH - top (20) - bottom (30)

    // ── data ranges ───────────────────────────────────────────────────────
    // For stacked bars, each GOP's column height = video + audio, summed.
    let totals: Vec<u64> = per_gop_stats
        .iter()
        .map(|g| (g.video_compressed_bytes as u64) + (g.audio_compressed_bytes as u64))
        .collect();
    // `max()` is safe because n > 0 (early-return above).
    let max_total = totals.iter().copied().max().unwrap_or(0);
    let grand_total: u64 = totals.iter().sum();
    let mean_bytes = grand_total as f64 / n as f64;
    // Scale headroom: 110% so the tallest stacked column doesn't touch
    // the top edge of the plot area.
    let y_max = (max_total as f64 * 1.1).max(1.0);

    // ── bar geometry ──────────────────────────────────────────────────────
    // 10% gap between bars so adjacent bars are visually distinct
    // even when both are small (avoids the "filled rectangle" look).
    let bar_w = PLOT_W / n as f64;
    let inner_w = bar_w * 0.9;
    let inner_offset = (bar_w - inner_w) / 2.0;

    let mut out = String::new();
    out.push_str(&format!(
        "<svg viewBox=\"0 0 {VW} {VH}\" xmlns=\"http://www.w3.org/2000/svg\" \
         class=\"gop-chart\" preserveAspectRatio=\"xMidYMid meet\" \
         role=\"img\" aria-label=\"Stacked bar chart of per-GOP video + audio bytes, {n} bars\">\n"
    ));

    // ── Y-axis grid + ticks (5 ticks: 0 / 25 / 50 / 75 / 100 %) ──────────────────
    for i in 0..=4usize {
        let frac = i as f64 / 4.0;
        let y = PLOT_Y + PLOT_H - frac * PLOT_H;
        let label_value = (frac * y_max).round() as u64;
        // Horizontal grid line at the tick (light grey, very thin).
        out.push_str(&format!(
            "<line x1=\"{PLOT_X}\" y1=\"{y:.1}\" x2=\"{:.1}\" y2=\"{y:.1}\" \
             stroke=\"#8883\" stroke-width=\"0.5\"/>\n",
            PLOT_X + PLOT_W
        ));
        // Y-axis label (left of plot, right-aligned to the tick).
        out.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{y:.1}\" text-anchor=\"end\" \
             dominant-baseline=\"middle\" class=\"chart-label\">{lbl}</text>\n",
            PLOT_X - 4.0,
            lbl = format_bytes_short(label_value)
        ));
    }

    // ── X-axis baseline ───────────────────────────────────────────────────────
    out.push_str(&format!(
        "<line x1=\"{PLOT_X}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\" \
         stroke=\"#666\" stroke-width=\"0.5\"/>\n",
        PLOT_Y + PLOT_H,
        PLOT_X + PLOT_W,
        PLOT_Y + PLOT_H
    ));

    // ── stacked bars (video bottom, audio top) + tooltips ─────────────────────────
    for (i, g) in per_gop_stats.iter().enumerate() {
        let v = g.video_compressed_bytes as u64;
        let a = g.audio_compressed_bytes as u64;
        let t = v + a;
        let bar_x = PLOT_X + i as f64 * bar_w + inner_offset;

        // Video segment (bottom, blue). Always drawn when v > 0.
        if v > 0 {
            let v_h = (v as f64 / y_max) * PLOT_H;
            let v_y = PLOT_Y + PLOT_H - v_h;
            out.push_str(&format!(
                "<rect x=\"{bar_x:.2}\" y=\"{v_y:.2}\" width=\"{inner_w:.2}\" \
                 height=\"{v_h:.2}\" class=\"chart-bar\">\
                 <title>GOP {i} video: {v} ({v_human})</title></rect>\n",
                v_human = format_bytes_short(v)
            ));
        } // Audio segment (top, green/teal). Always drawn when a > 0.
        if a > 0 {
            let a_h = (a as f64 / y_max) * PLOT_H;
            // Audio sits on top of video (or at baseline if v == 0).
            let a_total_y = PLOT_Y + PLOT_H - a_h - (v as f64 / y_max) * PLOT_H;
            out.push_str(&format!(
                "<rect x=\"{bar_x:.2}\" y=\"{a_total_y:.2}\" width=\"{inner_w:.2}\" \
                 height=\"{a_h:.2}\" class=\"chart-audio-bar\">\
                 <title>GOP {i} audio: {a} ({a_human}) / total: {t} ({t_human})</title></rect>\n",
                a_human = format_bytes_short(a),
                t_human = format_bytes_short(t)
            ));
        }
    }

    // ── mean line (dashed) + label ──────────────────────────────────────────────────
    let mean_y = PLOT_Y + PLOT_H - (mean_bytes / y_max) * PLOT_H;
    out.push_str(&format!(
        "<line x1=\"{PLOT_X}\" y1=\"{mean_y:.2}\" x2=\"{:.1}\" y2=\"{mean_y:.2}\" \
         stroke=\"#d44\" stroke-width=\"1\" stroke-dasharray=\"4 3\" class=\"chart-mean\"/>\n",
        PLOT_X + PLOT_W
    ));
    // Mean label anchored at right end, just above the line.
    out.push_str(&format!(
        "<text x=\"{:.1}\" y=\"{:.2}\" text-anchor=\"end\" \
         class=\"chart-mean-label\">mean {}</text>\n",
        PLOT_X + PLOT_W - 2.0,
        mean_y - 4.0,
        format_bytes_short(mean_bytes.round() as u64)
    ));

    // ── X-axis tick labels at 0 / 25 / 50 / 75 / 100 % (deduped) ─────────────────────────────────
    // Dedup: when n ≤ 4 the rounding `round(frac * (n - 1))` collapses
    // multiple tick fractions to the same GOP index, which would render
    // duplicate "GOP N" labels stacked at adjacent x positions. Skip
    // duplicates so labels stay readable (n=1 → 1 label; n=2 → 2 labels;
    // n=3 → 3 labels; n=4 → 4 labels; n≥5 → 5 labels).
    let mut last_label_idx: Option<usize> = None;
    for i in 0..=4usize {
        let frac = i as f64 / 4.0;
        // Anchor to actual GOP index (not the X-fraction) so labels
        // read "GOP 0", "GOP N/4", etc., not "GOP 0.00".
        let gop_idx = (frac * (n - 1) as f64).round() as usize;
        if last_label_idx == Some(gop_idx) {
            continue;
        }
        last_label_idx = Some(gop_idx);
        let x = PLOT_X + frac * PLOT_W;
        out.push_str(&format!(
            "<text x=\"{x:.1}\" y=\"{:.1}\" text-anchor=\"middle\" \
             class=\"chart-label\">GOP {gop_idx}</text>\n",
            PLOT_Y + PLOT_H + 14.0
        ));
    }

    out.push_str("</svg>\n");
    out
}

/// Render the estimated peak decode memory table (§6.31). Follows the
/// same `<h3>…</h3><table class="summary">` pattern as
/// [`render_space_breakdown`].
fn render_memory_estimate(est: &MemoryReport) -> String {
    let mut out = String::new();
    out.push_str("<h3 id=\"memory\">Estimated peak decode memory</h3>\n");
    out.push_str("<table class=\"summary\">\n");
    let row = |label: &str, value: String| {
        format!("<tr><th>{}</th><td>{}</td></tr>\n", escape(label), value)
    };
    for (label, bytes) in est.rows() {
        out.push_str(&row(
            label,
            format!("{} ({})", format_bytes_short(bytes), bytes),
        ));
    }
    out.push_str("</table>\n");
    if est.per_gop_piecewise {
        out.push_str("<p class=\"legend\">Worst-GOP estimate (piecewise-max over GOPs: §6.34/§6.35 per-GOP flags are set).</p>\n");
    }
    out
}

/// Format `bytes` as a short human-readable unit string. Picks the
/// largest unit (`B` / `KiB` / `MiB` / `GiB`) that keeps the value
/// >= 1, falling back to raw bytes for tiny values.
fn format_bytes_short(bytes: u64) -> String {
    const K: u64 = 1 << 10;
    const M: u64 = 1 << 20;
    const G: u64 = 1 << 30;
    if bytes >= G {
        format!("{:.1} GiB", bytes as f64 / G as f64)
    } else if bytes >= M {
        format!("{:.1} MiB", bytes as f64 / M as f64)
    } else if bytes >= K {
        format!("{:.1} KiB", bytes as f64 / K as f64)
    } else {
        format!("{bytes} B")
    }
}

fn render_conversion_section(c: &ConversionStats) -> String {
    let mut out = String::new();
    out.push_str("<h2 id=\"conversion\">Conversion</h2>\n<table class=\"summary\">\n");
    let row = |label: &str, value: String| {
        format!("<tr><th>{}</th><td>{}</td></tr>\n", escape(label), value)
    };

    out.push_str(&row("Frames encoded", c.frames.to_string()));
    out.push_str(&row("GOPs encoded", c.gop_count.to_string()));
    out.push_str(&row(
        "Raw bytes (input pixel payload)",
        format!(
            "{} bytes ({:.2} MiB)",
            c.raw_bytes,
            c.raw_bytes as f64 / (1024.0 * 1024.0)
        ),
    ));
    out.push_str(&row(
        "Packed bytes (encoded video payload)",
        format!(
            "{} bytes ({:.2} MiB)",
            c.packed_bytes,
            c.packed_bytes as f64 / (1024.0 * 1024.0)
        ),
    ));
    out.push_str(&row(
        "Compression ratio",
        format!(
            "{:.2}× (raw / packed){}",
            c.compression_ratio,
            if c.compression_ratio > 0.0 {
                ""
            } else {
                " (raw or packed is zero)"
            }
        ),
    ));
    out.push_str(&row(
        "Encode elapsed",
        format!("{:.3} s", c.encode_elapsed.as_secs_f64()),
    ));
    out.push_str(&row(
        "Throughput",
        if c.encode_elapsed.as_secs_f64() > 0.0 {
            format!(
                "{:.1} fps (encode-time frame rate)",
                c.frames as f64 / c.encode_elapsed.as_secs_f64()
            )
        } else {
            "—".to_string()
        },
    ));
    out.push_str(&row(
        "Mean GOP bytes (writer-side, live measurement)",
        format!("{} bytes", c.mean_gop_bytes),
    ));
    out.push_str("</table>\n");
    out
}

fn render_captures_section(snapshots: &[Snapshot]) -> String {
    let mut out = String::new();
    out.push_str("<h2 id=\"captures\">Captures</h2>\n");
    out.push_str("<p class=\"legend\">Decoded from the just-written .zmbc, PNG-encoded and base64-embedded. The report is self-contained — open it with <code>file://</code> in any modern browser.</p>\n");
    out.push_str("<div class=\"snapshots\">\n");
    for s in snapshots {
        out.push_str(&format!(
            "<figure class=\"snapshot\">\n  <img src=\"data:image/png;base64,{png}\" alt=\"{caption}\">\n  <figcaption>{caption}</figcaption>\n</figure>\n",
            png = s.png_base64,
            caption = escape(&s.caption),
        ));
    }
    out.push_str("</div>\n");
    out
}

// ── helpers ─────────────────────────────────────────────────────────────────

/// Round-trip a flat RGBA buffer (length = `width × height × 4`) through
/// [`png`] → base64 → `String` for `<img src="data:image/png;base64,...">`
/// embedding. Used directly by the encode pipeline; mirrored on the
/// `zmbc-inspect` side at `render::encode_png_base64`.
pub fn encode_png_base64(rgba: &[u8], width: u32, height: u32) -> Result<String, String> {
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() != expected {
        return Err(format!(
            "encode_png_base64: rgba.len()={} != width*height*4={}",
            rgba.len(),
            expected
        ));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("PNG header: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("PNG data: {e}"))?;
    }
    Ok(STANDARD.encode(&out))
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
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

/// Human-readable label for the closed enum
/// [`zmbc_core::header::display_aspect_ratio`] byte. The byte value
/// is shown in parentheses so an audit reader sees exactly what was
/// stamped on disk and isn't misled by the surrounding verbosity.
fn aspect_ratio_label(par: u8) -> &'static str {
    match par {
        zmbc_core::PAR_SQUARE => "1:1 square (PAR_SQUARE, 0x00)",
        zmbc_core::PAR_4_3 => "4:3 stretched (PAR_4_3, 0x01)",
        _ => "unknown", // header reader rejects this; defensive only.
    }
}

/// Compute the approximate display dimensions for a given pixel
/// resolution + PAR. SQUARE: pixel_width × pixel_height unchanged.
/// 4:3: pixel_width × 4/3, then rounded to nearest displayable unit.
/// Returns `(display_w, display_h, ratio_label)`.
fn display_dimensions(width: u16, height: u16, par: u8) -> (u32, u32, String) {
    match par {
        zmbc_core::PAR_SQUARE => (width as u32, height as u32, "1:1".to_string()),
        zmbc_core::PAR_4_3 => {
            // 4/3 stretch — multiply pixel width by 4/3, pixel height
            // by 3/3 (i.e., unchanged). For 320×200 → ~427×200 (~2.13:1
            // display), for 640×400 → ~853×400. The ratio is the
            // pixel_dim ratio adjusted by PAR.
            let dw = ((width as f64) * (4.0 / 3.0)).round() as u32;
            let dh = height as u32;
            let ratio = if dh == 0 {
                "?".to_string()
            } else {
                format!("{:.3}:1", dw as f64 / dh as f64)
            };
            (dw, dh, ratio)
        }
        _ => (width as u32, height as u32, "?".to_string()),
    }
}

// ── CSS (inline so the report is fully self-contained) ─────────────────────

const STYLE: &str = r#"<style>
:root { color-scheme: light dark; }
body { font-family: system-ui, sans-serif; margin: 2rem auto; max-width: 1160px; padding: 0 1rem;
       background: #fff; color: #111; }
h1 { margin-bottom: 0.2rem; }
.subtitle { color: #888; margin-top: 0; font-family: monospace; }
nav { margin: 1rem 0; }
nav a { color: #4a78c8; margin-right: 1rem; text-decoration: none; }
nav a:hover { text-decoration: underline; }
h2 { margin-top: 2.2rem; border-bottom: 1px solid #8888; padding-bottom: 0.3rem; }
table.summary { border-collapse: collapse; width: 100%; }
table.summary th, table.summary td { text-align: left; padding: 0.35rem 0.8rem; border-bottom: 1px solid #8883; }
table.summary th { width: 260px; font-weight: 600; color: #666; }
@media (prefers-color-scheme: dark) { table.summary th { color: #aaa; } }
table.gop-table { border-collapse: collapse; width: 100%; margin-top: 0.5rem; }
table.gop-table th, table.gop-table td { text-align: right; padding: 0.25rem 0.8rem; border-bottom: 1px solid #8883; font-family: monospace; font-size: 0.85rem; }
table.gop-table th { text-align: right; font-weight: 600; color: #666; background: #8881; }
table.gop-table td:first-child, table.gop-table th:first-child { text-align: left; }
@media (prefers-color-scheme: dark) { table.gop-table th { color: #aaa; } }
h3 { margin-top: 1.6rem; border-bottom: 1px solid #8884; padding-bottom: 0.2rem; font-size: 1.05rem; }
.legend { font-size: 0.9rem; color: #888; }
.snapshots { display: flex; flex-wrap: wrap; gap: 1.2rem; margin-top: 1rem; }
.snapshot { margin: 0; max-width: 100%; }
.snapshot img { max-width: 100%; height: auto; border: 1px solid #8884; image-rendering: pixelated; }
.snapshot figcaption { font-size: 0.85rem; color: #888; margin-top: 0.3rem; max-width: 480px; font-family: monospace; }
code { background: #8882; padding: 0.05rem 0.25rem; border-radius: 2px; font-family: monospace; }
.gop-chart { display: block; width: 100%; height: auto; max-width: 100%;
             background: #8881; border: 1px solid #8884; border-radius: 4px;
             margin: 0.5rem 0 1.5rem 0; padding: 4px;
             image-rendering: optimizeQuality; }
.chart-label { font-family: ui-monospace, "JetBrains Mono", Consolas, monospace;
               font-size: 10px; fill: #666; }
.chart-bar { fill: #4a78c8; transition: fill 0.15s linear; }
.chart-bar:hover { fill: #6a98e8; stroke: #4a78c8; stroke-width: 0.3; }
.chart-audio-bar { fill: #3d9e6a; transition: fill 0.15s linear; }
.chart-audio-bar:hover { fill: #5dbe8a; stroke: #3d9e6a; stroke-width: 0.3; }
.chart-mean { stroke: #d44; }
.chart-mean-label { font-family: ui-monospace, "JetBrains Mono", Consolas, monospace;
                    font-size: 10px; fill: #d44; }
@media (prefers-color-scheme: dark) {
  body { background: #16181d; color: #e8e8e8; }
  table.gop-table th { color: #aaa; background: #2224; }
  .chart-bar { fill: #6a98e8; }
  .chart-bar:hover { fill: #8ab8ff; stroke: #6a98e8; }
  .chart-audio-bar { fill: #4db87a; }
  .chart-audio-bar:hover { fill: #6dd89a; stroke: #4db87a; }
  .chart-label { fill: #aaa; }
  .chart-mean-label { fill: #f88; }
  .gop-chart { background: #ffffff08; }
}
</style>
"#;

// ── tests ───────────────────────────────────────────────────────────────────

// Items (build_context, capture_frames, format_rfc3339_now, epoch_days_to_ymd,
// is_leap) live AFTER this point intentionally: the encoder-side
// assembly helpers are the public surface that main.rs drives, and the
// tests would have to be physically relocated to the very end of the
// file to satisfy the lint. The cost of moving them is higher than the
// value of the convention. Suppress the lint on the test module itself.
#[allow(clippy::items_after_test_module)]
#[cfg(test)]
mod tests {
    use super::*;

    /// Smoke-test that a syntactically-valid HTML report is produced
    /// and exercises every section's render path (input / output /
    /// conversion / captures) plus the PNG-encoder round-trip.
    #[test]
    fn render_report_html_full_layout_round_trips() {
        let ctx = ReportContext {
            input: InputStats {
                source_path: "/tmp/source.mkv".to_string(),
                container: Some("matroska,webm".to_string()),
                width: 320,
                height: 200,
                pixel_format_str: Some("yuv420p".to_string()),
                pixel_format_zmbc: Some(PixelFormat::Rgb565),
                framerate_num: 5012,
                framerate_den: 100,
                has_audio: true,
                audio_codec: Some("aac".to_string()),
                audio_sample_rate: 44_100,
                audio_channels: 2,
                duration_secs: 12.345,
                total_bitrate: Some(500_000),
                display_aspect_ratio: None,
            },
            output: OutputStats {
                output_path: "/tmp/demo.zmbc".to_string(),
                width: 320,
                height: 200,
                pixel_format: PixelFormat::Rgb565,
                compression: CompressionType::Zlib,
                framerate_num: 5012,
                framerate_den: 100,
                audio_codec: "FLAC".to_string(),
                audio_sample_rate: 44_100,
                audio_channels: 2,
                audio_bits_per_sample: 16,
                frame_count: 618,
                file_size_bytes: 1_234_567,
                gop_count: Some(2),
                stream_crc32c: Some(0xDEAD_BEEF),
                stream_crc_verified: true,
                mean_gop_size_bytes: Some(15_000),
                mean_kf_size_bytes: None,
                mean_df_size_bytes: None,
                per_gop_stats: vec![],
                display_aspect_ratio: zmbc_core::PAR_SQUARE,
                metadata_size: 0,
                memory_estimate: None,
            },
            conversion: ConversionStats {
                frames: 618,
                raw_bytes: 123_456_789,
                packed_bytes: 1_234_567,
                compression_ratio: 100.0,
                encode_elapsed: std::time::Duration::from_millis(2500),
                gop_count: 2,
                mean_gop_bytes: 15_000,
            },
            snapshots: vec![Snapshot {
                caption: "0:00 (frame 0)".to_string(),
                png_base64: encode_png_base64(&[0u8; 4 * 4 * 4], 4, 4).unwrap(),
            }],
            generated_at: Some("2026-07-11T12:00:00Z".to_string()),
        };

        let html = render_report_html(&ctx);

        // Header + nav anchors.
        assert!(
            html.contains("<h2 id=\"input\">Input</h2>"),
            "input section"
        );
        assert!(
            html.contains("<h2 id=\"output\">Output</h2>"),
            "output section"
        );
        assert!(
            html.contains("<h2 id=\"conversion\">Conversion</h2>"),
            "conversion section"
        );
        assert!(
            html.contains("<h2 id=\"captures\">Captures</h2>"),
            "captures section"
        );
        // Key data points.
        assert!(html.contains("/tmp/source.mkv"));
        assert!(html.contains("320×200"));
        assert!(html.contains("5012/100"));
        assert!(html.contains("RGB565"), "rendered pixel format name");
        // Stream CRC + verified marker. The render emits uppercase hex
        // digits via `{:08X}` and a lowercase `0x` prefix, so the
        // substring is exactly `0xDEADBEEF`. (An earlier draft used
        // `"0xDEADBEEF".to_uppercase()` which silently uppercases the
        // `x` to `X` and never matched the render output.)
        assert!(html.contains("0xDEADBEEF"), "rendered stream CRC magic");
        assert!(html.contains("(verified)"), "stream CRC verified marker");
        // Footer-absent path should NOT appear in this report (it has a footer).
        assert!(!html.contains("(no footer index)"));
        // Mean KF/DF N/A wording is correct because the aggregate format
        // doesn't store per-KF/per-DF split on disk.
        assert!(html.contains("N/A (per-GOP aggregate"));
        // Embedded PNG marker.
        assert!(html.contains("data:image/png;base64,"));
    }

    /// Round-trips a 4×4 RGBA buffer through the PNG encoder + base64;
    /// asserts the result is a valid PNG (magic bytes) so the test
    /// could catch a regression where the encoder stops emitting one.
    #[test]
    fn encode_png_base64_emits_valid_png_with_magic() {
        let rgba = vec![0u8; 4 * 4 * 4];
        let b64 = encode_png_base64(&rgba, 4, 4).expect("encode");
        let decoded = STANDARD.decode(&b64).expect("base64 decodes");
        assert!(decoded.starts_with(b"\x89PNG"));
    }

    /// Wrong-length RGBA gets a clear error rather than a panic.
    #[test]
    fn encode_png_base64_rejects_wrong_length_rgba() {
        let rgba = vec![0u8; 100];
        let err = encode_png_base64(&rgba, 4, 4).unwrap_err();
        assert!(err.contains("rgba.len()=100"), "actual: {err}");
        assert!(err.contains("width*height*4=64"), "actual: {err}");
    }

    /// HTML escape handles the four dangerous characters.
    #[test]
    fn escape_html_escapes_ampersand_lt_gt_quote() {
        assert_eq!(escape("a&b<c>d\"e"), "a&amp;b&lt;c&gt;d&quot;e");
    }

    /// `format_timestamp` switches from `M:SS` to `H:MM:SS` at the
    /// one-hour boundary, pads both digits, and floors sub-second
    /// fractions to the nearest whole second.
    #[test]
    fn format_timestamp_handles_hours_minutes_seconds() {
        assert_eq!(format_timestamp(0.0), "0:00");
        assert_eq!(format_timestamp(0.4), "0:00");
        assert_eq!(format_timestamp(0.6), "0:01");
        assert_eq!(format_timestamp(30.0), "0:30");
        assert_eq!(format_timestamp(59.0), "0:59");
        assert_eq!(format_timestamp(59.9), "1:00");
        assert_eq!(format_timestamp(60.0), "1:00");
        assert_eq!(format_timestamp(90.0), "1:30");
        assert_eq!(format_timestamp(3599.0), "59:59");
        assert_eq!(format_timestamp(3600.0), "1:00:00");
        assert_eq!(format_timestamp(3661.0), "1:01:01");
        assert_eq!(format_timestamp(7325.0), "2:02:05");
    }

    /// Zero-frame sources produce no capture points so the report
    /// suppresses the Captures section entirely.
    #[test]
    fn build_capture_points_empty_for_zero_frames() {
        let pts = build_capture_points(0, 60.0, 30, 1, MAX_CAPTURE_POINTS);
        assert!(pts.is_empty());
    }

    /// Single-frame sources produce a single capture at t=0.
    #[test]
    fn build_capture_points_single_frame() {
        let pts = build_capture_points(1, 1.0, 30, 1, MAX_CAPTURE_POINTS);
        assert_eq!(pts, vec![("0:00".to_string(), 0)]);
    }

    /// `framerate_den == 0` falls back to `eff_fps =
    /// total_frames / duration_secs`, so the count-based 10-default
    /// still fires (just with derived captions instead of
    /// source-stamped captions). All 10 picks should land on
    /// expected evenly-spaced indices including 0 and 99.
    #[test]
    fn build_capture_points_falls_back_when_framerate_unknown() {
        let pts = build_capture_points(100, 10.0, 30, 0, MAX_CAPTURE_POINTS);
        assert_eq!(pts.len(), MAX_CAPTURE_POINTS, "must hit 10-default");
        assert_eq!(pts.first().unwrap().1, 0, "first pick at idx 0");
        assert_eq!(pts.last().unwrap().1, 99, "last pick at idx total-1");
        // Indices must be strictly increasing and evenly spaced
        // (~11 apart for total=100, cap=10).
        for win in pts.windows(2) {
            let prev_idx = win[0].1;
            let next_idx = win[1].1;
            assert!(next_idx > prev_idx, "idx must strictly increase");
            let gap = next_idx - prev_idx;
            assert!(
                (10..=12).contains(&gap),
                "evenly-spaced gap should be ~11, got {gap}"
            );
        } // Captions derived from eff_fps = 100/10 = 10 should be
          // increasing M:SS values starting at 0:00. Note: `format_timestamp`
          // rounds `.round()` (away from zero) so e.g. 9.9s → 10s → "0:10"
          // rather than flooring to "0:09" — the captions below are the
          // rounded-second values, not the literal `idx/fps` values.
        assert_eq!(pts[0].0, "0:00", "first caption at t=0");
        assert_eq!(
            pts[1].0, "0:01",
            "second caption at t=1.1s → round 1 → 0:01"
        );
        // Last pick at idx 99 → t = 9.9s → round 10 → "0:10".
        assert_eq!(
            pts.last().unwrap().0,
            "0:10",
            "last caption at t=9.9s → round 10 → 0:10"
        );
    }

    /// `framerate_num == 0` triggers the same eff_fps fallback.
    #[test]
    fn build_capture_points_falls_back_when_framerate_num_zero() {
        let pts = build_capture_points(100, 10.0, 0, 1, MAX_CAPTURE_POINTS);
        assert_eq!(pts.len(), MAX_CAPTURE_POINTS);
        assert_eq!(pts.first().unwrap().1, 0);
        assert_eq!(pts.last().unwrap().1, 99);
    }

    /// `duration_secs <= 0` does NOT collapse captions to `0:00`
    /// when the source fps is valid — the algorithm trusts source
    /// fps over the duration-derived `eff_fps` fallback. `duration_secs=0`
    /// only means the duration-derived fallback branch is unavailable;
    /// captions still come from `idx / source_fps`, so a 100-frame
    /// clip with fps=30 shows captures spanning "0:00" → "0:03"
    /// even when ffprobe couldn't probe the duration (e.g. opaque
    /// container).
    #[test]
    fn build_capture_points_duration_zero_trusts_source_fps() {
        let pts = build_capture_points(100, 0.0, 30, 1, MAX_CAPTURE_POINTS);
        assert_eq!(pts.len(), MAX_CAPTURE_POINTS);
        assert_eq!(pts.first().unwrap().1, 0);
        assert_eq!(pts.last().unwrap().1, 99);
        // Captions span "0:00" → "0:03" — proves the algo used source
        // fps=30 despite duration_secs=0.
        let captions: Vec<&str> = pts.iter().map(|(c, _)| c.as_str()).collect();
        assert!(captions.contains(&"0:00"), "first caption at t=0");
        assert!(
            captions.contains(&"0:03"),
            "idx 99 caption = 99/30 = 3.33s → round 3 → 0:03"
        );
        // NOT all zeros — source fps is trusted.
        assert!(
            !captions.iter().all(|&c| c == "0:00"),
            "captions must NOT all be 0:00 when source fps is valid"
        );
    }

    /// Genuinely zero fps (BOTH framerate components AND
    /// `duration_secs` are missing — e.g. raw stream with no
    /// probed metadata). All captions collapse to `0:00`; the
    /// literal `frame N` indices in each `<figcaption>` still
    /// tell captures apart for audit readers.
    #[test]
    fn build_capture_points_all_captions_zero_when_no_fps_no_duration() {
        let pts = build_capture_points(100, 0.0, 30, 0, MAX_CAPTURE_POINTS);
        assert_eq!(pts.len(), MAX_CAPTURE_POINTS);
        assert_eq!(pts.first().unwrap().1, 0);
        assert_eq!(pts.last().unwrap().1, 99);
        for (caption, _) in &pts {
            assert_eq!(caption, "0:00", "fps=0 → all captions are 0:00");
        }
    }

    /// A 90-second clip at 30 fps (2700 frames) yields exactly 10
    /// evenly-spaced picks — the count-based default. Indices are
    /// `i × (total-1) / (cap-1) = i × 299.888…` rounded to integers;
    /// captions are M:SS timestamps derived from `idx / fps`.
    #[test]
    fn build_capture_points_ten_evenly_spaced_for_short_video() {
        // 90 s * 30 fps = 2700 frames
        let pts = build_capture_points(2700, 90.0, 30, 1, MAX_CAPTURE_POINTS);
        assert_eq!(pts.len(), MAX_CAPTURE_POINTS, "must hit 10-default");
        assert_eq!(pts.first().unwrap().1, 0, "frame 0 always included");
        assert_eq!(
            pts.last().unwrap().1,
            2699,
            "literal last frame always included"
        );
        // Expected index distribution for total=2700, cap=10:
        // step = 2699/9 ≈ 299.888 → [0, 300, 600, 900, 1200,
        // 1499, 1799, 2099, 2399, 2699].
        let expect_idxs = [0, 300, 600, 900, 1200, 1499, 1799, 2099, 2399, 2699];
        for (i, expected) in expect_idxs.iter().enumerate() {
            assert_eq!(
                pts[i].1, *expected,
                "pts[{i}].1 = {} != {expected}",
                pts[i].1
            );
        }
        // Captions: t = idx / 30 → exact values "0:00", "0:10", "0:20",
        // "0:30", "0:40", "0:50" for the first six (idx multiples of
        // 30 land on whole seconds). For idx 1799 / 2099 / 2399 the
        // raw t is 59.97s / 69.97s / 79.97s which `format_timestamp`'s
        // `.round()` (away from zero) lifts to next minute: "1:00",
        // "1:10", "1:20". The final idx 2699 lands on exactly 90.0s
        // → "1:30". This off-by-one drift on the rounding boundary is
        // a property of `format_timestamp`, NOT a bug in the picker —
        // the picker always produces the literal `idx` and the caption
        // is purely a derived label for the `<figcaption>` row.
        let expect_captions = [
            "0:00", "0:10", "0:20", "0:30", "0:40", "0:50", "1:00", "1:10", "1:20", "1:30",
        ];
        for (i, expected) in expect_captions.iter().enumerate() {
            assert_eq!(
                pts[i].0, *expected,
                "pts[{i}].0 = {:?} != {expected:?}",
                pts[i].0
            );
        }
    }

    /// A 2-hour clip (7200 s, 216_000 frames @ 30 fps) yields
    /// EXACTLY 10 captures — the count-based cap doesn't depend on
    /// video length, so long videos get the same coverage as short
    /// ones. The "<= 10" property is locked here so a future
    /// regression that re-introduces a time-interval / MAX_CAPTURE_POINTS
    /// floor isn't accepted.
    #[test]
    fn build_capture_points_caps_at_ten_for_long_video() {
        // 2 h * 30 fps = 216_000 frames
        let pts = build_capture_points(216_000, 7200.0, 30, 1, MAX_CAPTURE_POINTS);
        assert_eq!(pts.len(), MAX_CAPTURE_POINTS, "got {:?}", pts);
        assert!(pts.len() >= 2, "need at least 2 points");
        // First and last must be at the literal frame boundaries.
        assert_eq!(pts.first().unwrap().1, 0);
        assert_eq!(pts.last().unwrap().1, 216_000 - 1);
        // Indices strictly increasing.
        for win in pts.windows(2) {
            assert!(win[1].1 > win[0].1);
        }
    }

    /// Caption format pin: M:SS labels come from `idx / fps`, e.g.
    /// `"0:30"` corresponds to idx 900 with fps=30. The new
    /// count-based picker spreads picks evenly across `[0, total-1]`,
    /// so the 0:30 mark lands on idx 600 in the 60-s clip (1800
    /// frames @ 30 fps) — a different idx than the old 30-s-interval
    /// rule but the same `0:30` caption. The contract pinned here
    /// is the caption-vs-idx pairing, not the index spacing.
    #[test]
    fn build_capture_points_caption_format() {
        // 60 s at 30 fps = 1800 frames → 10 evenly-spaced picks.
        // step = 1799/9 ≈ 199.888 → idxs [0, 200, 400, 600, 800,
        // 999, 1199, 1399, 1599, 1799].
        let pts = build_capture_points(1800, 60.0, 30, 1, MAX_CAPTURE_POINTS);
        assert_eq!(pts.len(), MAX_CAPTURE_POINTS);
        // The "0:30" caption corresponds to idx 600 in this layout
        // (idx 600 / 30 fps = 20.0 s → "0:20"; ids at idx 0, 200,
        // 400, 600, 800 → caps 0:00, 0:07, 0:13, 0:20, 0:27).
        let expect_first_captions = ["0:00", "0:07", "0:13", "0:20", "0:27"];
        for (i, expected) in expect_first_captions.iter().enumerate() {
            assert_eq!(
                pts[i].0, *expected,
                "pts[{i}].0 = {:?} != {expected:?}",
                pts[i].0
            );
        }
        // And the full caption<->idx map pins the contract:
        for (caption, idx) in &pts {
            let expected_t = (*idx as f64) / 30.0;
            let expected_caption = format_timestamp(expected_t);
            assert_eq!(*caption, expected_caption, "idx {idx} caption drift");
        }
    }

    /// When `per_gop_stats` is non-empty, the report emits the
    /// Per-GOP section with aggregate stats (mean/min/max/stddev)
    /// and a detail table (capped at 50 rows). When it's empty,
    /// the section AND its nav link are both suppressed.
    #[test]
    fn render_per_gop_section_emits_when_present_and_suppresses_when_empty() {
        // Empty case: section suppressed, no nav link.
        let mut ctx = make_full_layout_ctx();
        ctx.output.per_gop_stats = vec![];
        let html = render_report_html(&ctx);
        assert!(!html.contains("Per-GOP size"), "empty: section suppressed");
        assert!(
            !html.contains("href=\"#per-gop\""),
            "empty: nav link suppressed"
        );

        // Non-empty case: 3 GOPs of varying size.
        ctx.output.per_gop_stats = vec![
            zmbc_core::GopStat::new(600, 30_000, 15_000),
            zmbc_core::GopStat::new(600, 45_000, 15_000),
            zmbc_core::GopStat::new(123, 9_000, 3_000), // trailing GOP, smaller
        ];
        let html = render_report_html(&ctx);
        assert!(html.contains("Per-GOP size"), "non-empty: section present");
        assert!(
            html.contains("href=\"#per-gop\""),
            "non-empty: nav link present"
        );
        // Aggregate stats rendered (mean/min/max/stddev labels).
        assert!(html.contains("Mean frame size"));
        assert!(html.contains("Min frame size"));
        assert!(html.contains("Max frame size"));
        assert!(html.contains("Stddev frame size"));
        // Detail table header + all 3 GOPs present.
        assert!(html.contains("GOP #"));
        assert!(html.contains("Avg frame size"));
        // Total frames = 600 + 600 + 123 = 1323.
        assert!(html.contains("1323"), "total frames in aggregates");
        // Total video bytes = 30000 + 45000 + 9000 = 84000.
        assert!(html.contains("84000"), "total video bytes in aggregates");
    }

    /// With the cap dropped, the detail table renders ALL GOPs (no
    /// "Showing first 50 of N" note) and the chart is emitted above
    /// in inline-SVG form. A 60-GOP fixture shows 60 detail rows AND
    /// 60 chart bars — both components stay in sync.
    #[test]
    fn render_per_gop_section_shows_all_gops_with_chart() {
        let mut ctx = make_full_layout_ctx();
        // Generate 60 GOPs ~ten frames each, ~1 KiB each.
        ctx.output.per_gop_stats = (0..60)
            .map(|i| zmbc_core::GopStat::new(10, 1_000 + i as u32, 500))
            .collect();
        let html = render_report_html(&ctx);
        // Aggregate GOP count row still shows 60.
        assert!(html.contains("<td>60</td>"), "aggregate row");
        // The OLD cap note must NOT appear anywhere — the cap was dropped.
        assert!(
            !html.contains("Showing first 50 of 60 GOPs"),
            "old cap note must NOT appear"
        );
        assert!(
            !html.contains("keeps the table manageable"),
            "old cap note must NOT appear"
        );
        // ALL 60 GOPs in the detail table (the cap was dropped, not just raised).
        let tbody_start = html.find("<tbody>").unwrap();
        let tbody_end = html[tbody_start..].find("</tbody>").unwrap() + tbody_start;
        let tbody = &html[tbody_start..tbody_end];
        let row_count = tbody.matches("<tr>").count();
        assert_eq!(row_count, 60, "all 60 GOPs in detail table (no cap)");
        // The chart is present in inline-SVG form.
        assert!(html.contains("<svg"), "chart SVG emitted");
        assert!(
            html.contains("class=\"chart-bar\""),
            "chart-bar elements emitted"
        );
        let bar_count = html.matches("class=\"chart-bar\"").count();
        assert_eq!(bar_count, 60, "60 bars in the chart (one per GOP)");
        // Mean line overlay present.
        assert!(html.contains("class=\"chart-mean\""), "mean line emitter");
        assert!(html.contains(">mean "), "mean label in chart");
        // All 60 GOPs footnote present.
        assert!(
            html.contains("All 60 GOPs shown above"),
            "all-GOPs footnote"
        );
    }

    /// Chart emits one bar per non-zero GOP. Zero-byte GOPs are
    /// skipped (no invisible 0-height `<rect>` pollution that would
    /// confuse hover-tooltip cursor state).
    #[test]
    fn render_per_gop_chart_svg_skips_zero_byte_gops() {
        let stats: Vec<zmbc_core::GopStat> = vec![
            zmbc_core::GopStat::new(10, 1_000, 500),
            zmbc_core::GopStat::new(10, 0, 0), // zero-byte → skipped
            zmbc_core::GopStat::new(10, 2_000, 500),
            zmbc_core::GopStat::new(10, 0, 0), // zero-byte → skipped
            zmbc_core::GopStat::new(10, 3_000, 500),
        ];
        let svg = render_per_gop_chart_svg(&stats);
        let bar_count = svg.matches("class=\"chart-bar\"").count();
        assert_eq!(bar_count, 3, "only 3 actual bars, zero-byte GOPs skipped");
        assert!(svg.contains("<title>GOP 0 video:"), "first bar tooltip");
        assert!(
            svg.contains("<title>GOP 2 video:"),
            "GOP 2 tooltip (3rd non-zero)"
        );
        assert!(
            svg.contains("<title>GOP 4 video:"),
            "GOP 4 tooltip (last non-zero)"
        );
        // No bar for the zero-byte GOPs at indices 1 or 3.
        assert!(
            !svg.contains("<title>GOP 1"),
            "no tooltip for zero-byte GOP 1"
        );
        assert!(
            !svg.contains("<title>GOP 3"),
            "no tooltip for zero-byte GOP 3"
        );
    }

    /// Empty per_gop_stats returns an empty string — the caller's
    /// `render_report_html` dispatcher already suppresses the section
    /// in that case, but the helper belt-and-suspenders also returns
    /// empty so it's safe to call unconditionally.
    #[test]
    fn render_per_gop_chart_svg_empty_when_no_gops() {
        let svg = render_per_gop_chart_svg(&[]);
        assert_eq!(svg, "");
    }

    /// Single-GOP source renders exactly one full-width bar plus a
    /// mean line that visually coincides with the bar top (only
    /// data point, mean equals value). Tooltip must surface the
    /// exact byte count.
    #[test]
    fn render_per_gop_chart_svg_handles_single_gop() {
        let stats = vec![zmbc_core::GopStat::new(100, 12_345, 2_500)];
        let svg = render_per_gop_chart_svg(&stats);
        assert!(svg.contains("<svg"), "SVG wrapper");
        assert_eq!(svg.matches("class=\"chart-bar\"").count(), 1, "one bar");
        assert!(
            svg.contains("<title>GOP 0 video: 12345"),
            "tooltip surfaces exact byte count"
        );
        assert!(svg.contains("class=\"chart-mean\""), "mean line present");
    }

    /// `format_bytes_short` picks the largest unit that keeps the
    /// value >= 1, falling back to raw bytes for tiny values. Used
    /// for Y-axis tick labels, tooltips, and the mean label — getting
    /// the unit boundary right keeps the chart readable across
    /// orders of magnitude.
    #[test]
    fn format_bytes_short_picks_largest_fitting_unit() {
        assert_eq!(format_bytes_short(0), "0 B");
        assert_eq!(format_bytes_short(512), "512 B");
        assert_eq!(format_bytes_short(1023), "1023 B");
        assert_eq!(format_bytes_short(1024), "1.0 KiB");
        assert_eq!(format_bytes_short(1536), "1.5 KiB");
        assert_eq!(format_bytes_short(1024 * 1024), "1.0 MiB");
        assert_eq!(format_bytes_short(1024 * 1024 * 5 + 100 * 1024), "5.1 MiB");
        assert_eq!(format_bytes_short(1024u64 * 1024 * 1024), "1.0 GiB");
        assert_eq!(format_bytes_short(1024u64 * 1024 * 1024 * 3), "3.0 GiB");
    }

    /// `aspect_ratio_label` returns the human-readable label for the closed PAR enum. The label includes the byte value in parentheses so an audit reader can cross-check the on-disk stamp without leaving the report.
    #[test]
    fn aspect_ratio_label_pins_byte_value_per_label() {
        assert!(aspect_ratio_label(zmbc_core::PAR_SQUARE).contains("1:1"));
        assert!(aspect_ratio_label(zmbc_core::PAR_SQUARE).contains("0x00"));
        assert!(aspect_ratio_label(zmbc_core::PAR_4_3).contains("4:3"));
        assert!(aspect_ratio_label(zmbc_core::PAR_4_3).contains("0x01"));
        // Defensive branch for an unknown value (header reader
        // rejects this, but the helper shouldn't panic).
        assert_eq!(aspect_ratio_label(0x77), "unknown");
    }

    /// `display_dimensions` correctly applies the 4/3 stretch for PAR_4_3 (320×200 → ~427×200) and passes through unchanged for PAR_SQUARE.
    #[test]
    fn display_dimensions_applies_4_3_stretch_for_par_4_3() {
        let (dw, dh, ratio) = display_dimensions(320, 200, zmbc_core::PAR_SQUARE);
        assert_eq!(dw, 320);
        assert_eq!(dh, 200);
        assert_eq!(ratio, "1:1");
        let (dw, dh, ratio) = display_dimensions(320, 200, zmbc_core::PAR_4_3);
        assert_eq!(dw, 427);
        assert_eq!(dh, 200);
        assert!(ratio.contains("2.135"), "ratio = {ratio}");
        let (dw, dh, _ratio) = display_dimensions(640, 400, zmbc_core::PAR_4_3);
        assert_eq!(dw, 853);
        assert_eq!(dh, 400);
    }

    /// `display_dimensions` must not panic or emit a NaN/inf ratio
    /// when the height is 0. The PAR_4_3 branch short-circuits the
    /// `dw / dh` division and returns the literal "?" instead — both
    /// `x/0 = ±inf` and `0/0 = NaN` are bad strings to surface in a
    /// report. The header reader rejects height=0 today, so this is
    /// defense-in-depth; the test pins the contract so a future
    /// refactor can't silently drop the guard.
    #[test]
    fn display_dimensions_returns_question_mark_when_height_is_zero() {
        // PAR_4_3 + height=0: dw is still computable (width × 4/3),
        // but the ratio short-circuits to "?" because dw/dh = 427/0
        // would be ±inf.
        let (dw, dh, ratio) = display_dimensions(320, 0, zmbc_core::PAR_4_3);
        assert_eq!(dw, 427, "320 × 4/3 = 426.67, rounded = 427");
        assert_eq!(dh, 0);
        assert_eq!(
            ratio, "?",
            "PAR_4_3 + dh=0 must short-circuit to '?' (no NaN/inf string)"
        );

        // PAR_4_3 + both zero: same "?" short-circuit; dw is 0
        // because 0 × 4/3 = 0 (rounded). The 0/0 case is the one
        // that would have produced NaN before the guard existed.
        let (dw, dh, ratio) = display_dimensions(0, 0, zmbc_core::PAR_4_3);
        assert_eq!(dw, 0);
        assert_eq!(dh, 0);
        assert_eq!(
            ratio, "?",
            "PAR_4_3 + dw=0, dh=0 also short-circuits to '?' (no 0/0 = NaN)"
        );

        // Sanity: the non-degenerate PAR_4_3 path is unaffected by
        // the guard. If this assertion fails, the guard or the
        // rounding drifted, not just the degenerate case.
        let (_dw, _dh, ratio) = display_dimensions(320, 200, zmbc_core::PAR_4_3);
        assert_ne!(
            ratio, "?",
            "PAR_4_3 + dh>0 must produce a real ratio, got {ratio}"
        );
    }

    /// The Input section renders the PAR row with the human-readable label, computed display dimensions, and a fallback dash when the source had no PAR info.
    #[test]
    fn render_input_section_par_row_handles_all_three_cases() {
        // Case 1: source had PAR info (PAR_4_3, 320×200 DOS).
        let mut ctx = make_full_layout_ctx();
        ctx.input.display_aspect_ratio = Some(zmbc_core::PAR_4_3);
        let html = render_report_html(&ctx);
        assert!(
            html.contains("4:3 stretched (PAR_4_3, 0x01)"),
            "input section: PAR_4_3 label rendered"
        );
        assert!(
            html.contains("display ~427×200"),
            "input section: display dimensions computed for 4:3 stretch"
        );

        // Case 2: source had PAR info (PAR_SQUARE).
        ctx.input.display_aspect_ratio = Some(zmbc_core::PAR_SQUARE);
        let html = render_report_html(&ctx);
        assert!(
            html.contains("1:1 square (PAR_SQUARE, 0x00)"),
            "input section: PAR_SQUARE label rendered"
        );
        assert!(
            html.contains("display ~320×200"),
            "input section: display dimensions equal pixel dimensions for square"
        );

        // Case 3: source had no PAR info (ffprobe didn't expose it).
        ctx.input.display_aspect_ratio = None;
        let html = render_report_html(&ctx);
        assert!(
            html.contains("ffprobe SAR not yet parsed by the encoder"),
            "input section: dash fallback rendered when source PAR unknown"
        );
    }

    /// The Output section renders the PAR row from the header byte stamped at write time. The header reader rejects unknown PAR values, so we only need to test the two valid enum cases.
    #[test]
    fn render_output_section_par_row_uses_header_byte() {
        // Output with PAR_4_3 (DOS 320×200 capture, header stamped 0x01).
        let mut ctx = make_full_layout_ctx();
        ctx.output.display_aspect_ratio = zmbc_core::PAR_4_3;
        let html = render_report_html(&ctx);
        assert!(
            html.contains("4:3 stretched (PAR_4_3, 0x01)"),
            "output section: PAR_4_3 label rendered from header"
        );
        assert!(
            html.contains("display ~427×200"),
            "output section: display dimensions computed for 4:3 stretch"
        );

        // Output with PAR_SQUARE (modern 320×240 capture, header stamped 0x00).
        ctx.output.display_aspect_ratio = zmbc_core::PAR_SQUARE;
        let html = render_report_html(&ctx);
        assert!(
            html.contains("1:1 square (PAR_SQUARE, 0x00)"),
            "output section: PAR_SQUARE label rendered from header"
        );
    }

    /// Pin the count-based default: a 100-frame source yields
    /// exactly 10 evenly-spaced captures, indexed [0, 11, 22, ...,
    /// 99] (step = `(total-1) / (cap-1) = 99/9 = 11` is exact for
    /// this size). The count must match `MAX_CAPTURE_POINTS` so a
    /// regression that bumps (or accidentally drops) the cap
    /// surfaces here rather than in a downstream HTML diff.
    #[test]
    fn build_capture_points_picks_ten_evenly_spaced_by_default() {
        // 100 frames @ 30 fps over ~3.333 s — exercises the "known
        // fps" path. duration chosen so source fps == derivable fps,
        // so captions come out at whole-second boundaries from idx.
        let pts = build_capture_points(100, 100.0 / 30.0, 30, 1, MAX_CAPTURE_POINTS);
        assert_eq!(pts.len(), MAX_CAPTURE_POINTS, "must hit 10-default");
        let idxs: Vec<usize> = pts.iter().map(|(_, i)| *i).collect();
        assert_eq!(idxs, vec![0, 11, 22, 33, 44, 55, 66, 77, 88, 99]);
    }

    /// Short clip (`total_frames <= MAX_CAPTURE_POINTS`) includes
    /// every frame so the Captures section doesn't lose frames just
    /// because the source is brief. A 5-frame source → 5 captures;
    /// a 10-frame source → 10 captures (== the cap, exactly).
    #[test]
    fn build_capture_points_short_clip_includes_every_frame() {
        let pts = build_capture_points(5, 5.0 / 30.0, 30, 1, MAX_CAPTURE_POINTS);
        assert_eq!(pts.len(), 5, "≤ cap: every frame included");
        let idxs: Vec<usize> = pts.iter().map(|(_, i)| *i).collect();
        assert_eq!(idxs, vec![0, 1, 2, 3, 4]);
    }

    /// `--report-frames N` regression: when `count > total_frames`,
    /// the picker MUST clamp to `total_frames` and include every
    /// frame, NOT pad to N placeholder indices. The user explicitly
    /// requested: `--report-frames 20` on a 5-frame source clamps
    /// to 5 captures (one per frame), no padding to 20. This locks
    /// the `cap.min(total_frames)` clamp in `build_capture_points`
    /// so a future refactor can't silently reintroduce padding.
    ///
    /// Note the contrast with `build_capture_points_short_clip_includes_every_frame`
    /// (above): that test pins `count = MAX_CAPTURE_POINTS` with
    /// `total_frames = 5`, so the "every frame" branch fires via
    /// `count >= total_frames` regardless of the placeholder-pad
    /// regression. THIS test pins the SAME behavior under a
    /// `count > MAX_CAPTURE_POINTS` (10-default) scenario, where a
    /// naive padding implementation would either panic (out-of-bounds
    /// index) or repeat indices — the regression the user asked for.
    #[test]
    fn build_capture_points_clamps_to_total_when_count_exceeds_total() {
        let pts = build_capture_points(5, 5.0 / 30.0, 30, 1, 20);
        let idxs: Vec<usize> = pts.iter().map(|(_, i)| *i).collect();
        assert_eq!(
            idxs,
            vec![0, 1, 2, 3, 4],
            "20-requested on 5-frame source clamps to 5 picks (no padding)"
        );
        assert_eq!(pts.len(), 5, "len() matches total_frames, not count");
        // Captions still derived from source fps=30 — idx 0..4 / 30
        // ≈ 0s each → format_timestamp(0.0) = "0:00" for all 5.
        // (1/30 = 0.0333… rounds to 0; this pins the rounding drift so
        // a future `format_timestamp` change surfaces here.)
        for (caption, idx) in &pts {
            assert_eq!(*caption, "0:00", "idx {idx} caption at fps=30");
        }

        // Companion case: count == total_frames shouldn't be padded
        // either (count=5, total=5 → 5 picks; the cap is exactly the
        // total). Locks the `<=` vs `<` boundary around the
        // `cap >= total_frames` short-circuit.
        let pts = build_capture_points(5, 5.0 / 30.0, 30, 1, 5);
        assert_eq!(pts.len(), 5, "count == total still every frame");

        // Sanity: count = MAX_CAPTURE_POINTS + 1 on a much-larger
        // source DOES produce N picks (the clamp is just
        // `count.min(total_frames)`); verifies the plumbing direction
        // correctly: more captures, not fewer, when the source is
        // long enough.
        let pts = build_capture_points(500, 50.0, 30, 1, 20);
        assert_eq!(
            pts.len(),
            20,
            "20 > 10-default on a 500-frame source produces 20 picks"
        );
    }

    /// `count == 0` defensive fallback: when a programmatic caller
    /// (or a misconfigured CLI passing `--report-frames 0`) supplies
    /// `count = 0`, the picker MUST fall back to
    /// [`MAX_CAPTURE_POINTS`]. Without this fallback, a `count = 0`
    /// call would emit an empty `Captures` section and silently drop
    /// the audit-only per-frame PNGs from the report. Equivalent to
    /// the CLI default documented in `cli.rs`'s `--report-frames`
    /// flag — both paths arrive at the same 10-pick effective cap.
    ///
    /// [`MAX_CAPTURE_POINTS`]: MAX_CAPTURE_POINTS
    #[test]
    fn build_capture_points_count_zero_falls_back_to_max_capture_points() {
        let pts = build_capture_points(100, 10.0, 30, 1, 0);
        assert_eq!(
            pts.len(),
            MAX_CAPTURE_POINTS,
            "count=0 must fall back to MAX_CAPTURE_POINTS, NOT 0 picks"
        );
        // Sample edge cases (frame 0 + last frame always included).
        assert_eq!(pts.first().unwrap().1, 0);
        assert_eq!(pts.last().unwrap().1, 99);

        // Sanity: the fallback applies to other total_frames too —
        // a 5-frame source with count=0 falls back to MAX, but
        // cap.min(total_frames) still clamps to 5 picks (the
        // "every frame" short-circuit fires, same as the
        // user-requested `--report-frames 20` regression).
        let pts_short = build_capture_points(5, 5.0 / 30.0, 30, 1, 0);
        assert_eq!(
            pts_short.len(),
            5,
            "count=0 fallback still clamps to total_frames for short sources"
        );
    }

    /// Boundary case: exactly `MAX_CAPTURE_POINTS` frames (no
    /// clipping, no interpolation needed). Should still produce 10
    /// captures with index 0 through 9 — locks the boundary so a
    /// future off-by-one in the `<` vs `<=` comparison surfaces.
    #[test]
    fn build_capture_points_at_max_boundary_includes_every_frame() {
        let pts = build_capture_points(MAX_CAPTURE_POINTS, 10.0 / 30.0, 30, 1, MAX_CAPTURE_POINTS);
        assert_eq!(pts.len(), MAX_CAPTURE_POINTS);
        let idxs: Vec<usize> = pts.iter().map(|(_, i)| *i).collect();
        assert_eq!(
            idxs,
            (0..MAX_CAPTURE_POINTS).collect::<Vec<_>>(),
            "every frame included"
        );
    }

    /// Helper: build a minimal-but-complete [`ReportContext`] for the
    /// per-GOP rendering tests. Other sections get their normal data;
    /// `per_gop_stats` is left empty so the per-GOP test can set it.
    fn make_full_layout_ctx() -> ReportContext {
        ReportContext {
            input: InputStats {
                source_path: "/tmp/source.mkv".to_string(),
                container: Some("matroska,webm".to_string()),
                width: 320,
                height: 200,
                pixel_format_str: Some("yuv420p".to_string()),
                pixel_format_zmbc: Some(PixelFormat::Rgb565),
                framerate_num: 5012,
                framerate_den: 100,
                has_audio: true,
                audio_codec: Some("aac".to_string()),
                audio_sample_rate: 44_100,
                audio_channels: 2,
                duration_secs: 12.345,
                total_bitrate: Some(500_000),
                display_aspect_ratio: None,
            },
            output: OutputStats {
                output_path: "/tmp/demo.zmbc".to_string(),
                width: 320,
                height: 200,
                pixel_format: PixelFormat::Rgb565,
                compression: CompressionType::Zlib,
                framerate_num: 5012,
                framerate_den: 100,
                audio_codec: "FLAC".to_string(),
                audio_sample_rate: 44_100,
                audio_channels: 2,
                audio_bits_per_sample: 16,
                frame_count: 1323,
                file_size_bytes: 84_000,
                gop_count: Some(3),
                stream_crc32c: Some(0xDEAD_BEEF),
                stream_crc_verified: true,
                mean_gop_size_bytes: Some(28_000),
                mean_kf_size_bytes: None,
                mean_df_size_bytes: None,
                per_gop_stats: vec![],
                display_aspect_ratio: zmbc_core::PAR_SQUARE,
                metadata_size: 0,
                memory_estimate: None,
            },
            conversion: ConversionStats {
                frames: 1323,
                raw_bytes: 264_600_000,
                packed_bytes: 84_000,
                compression_ratio: 3150.0,
                encode_elapsed: std::time::Duration::from_millis(2500),
                gop_count: 3,
                mean_gop_bytes: 28_000,
            },
            snapshots: vec![],
            generated_at: Some("2026-07-11T12:00:00Z".to_string()),
        }
    }
}

// ── encoder-side assembly helpers ─────────────────────────────────────────
//
// These functions are `pub` so the encoder's main.rs can drive the
// pipeline: probe → encode → `build_context(input, ...)` → render.
// They live here (not in main.rs) so the report module owns the full
// data → HTML surface, and so they can be unit-tested without a
// stub CLI.

/// Assemble a full [`ReportContext`] from the input probe (already
/// collected by `ffprobe_video`) + the just-written `.zmbc` (read back
/// via `SeekableZmbcReader` — same path the `info --footer-details`
/// subcommand uses). Captures first / middle / last frame from the
/// output and PNG-embeds them.
///
/// Caller is responsible for atomically: write the `.zmbc` first,
/// then call this. The seekable reader does **not** require the
/// footer to be present (graceful degradation to streaming-only),
/// but the report's `OutputStats` will reflect that the CRC is
/// unverified in that case.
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

    // Footer-derived stats. All `Option` because the encoder may have
    // been invoked with `--no-footer-index`; in that case the report
    // shows "—" for these rows rather than fabricating values.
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
        metadata_size: 0,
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
        generated_at: Some(format_rfc3339_now()),
    })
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
fn format_timestamp(t_secs: f64) -> String {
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

fn is_leap(year: u64) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}
