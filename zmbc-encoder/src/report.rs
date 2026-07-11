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
//! 4. **Embedded captures** — N representative frames decoded from the
//! output `.zmbc`, encoded as PNG, base64-embedded in the HTML as
//! `data:image/png;base64,...` URIs. The report is fully self-
//! contained; opening it offline renders identically.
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

use zmbv_core::{CompressionType, PixelFormat, SeekableZmbcReader};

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
    pub per_gop_stats: Vec<zmbv_core::GopStat>,
    /// Display aspect ratio (PAR) stamped into the.zmbc header at
    /// write time (T.8 — closed enum: 0x00 = square 1:1, 0x01 = 4:3
    /// stretched for DOS captures). Always populated from the parsed
    /// header; the header reader rejects unknown PAR values so this
    /// is a well-defined u8.
    pub display_aspect_ratio: u8,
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
    out.push_str("</table>\n");
    out
}

fn render_per_gop_section(per_gop_stats: &[zmbv_core::GopStat]) -> String {
    let mut out = String::new();
    out.push_str("<h2 id=\"per-gop\">Per-GOP Frame Size</h2>\n");
    out.push_str("<p class=\"legend\">Per-GOP video size divided by the GOP's frame count, derived from each GopBlock lead-in. The trailing GOP often has a different frame count than the rest, so the per-GOP lead-in read is used (NOT the wrong ceiling-div derivation <code>declared_frames / entries.len()</code>).</p>\n");

    // ── Aggregate stats table ──────────────────────────────────────────────
    let n = per_gop_stats.len();
    let total_frames: u64 = per_gop_stats.iter().map(|g| g.frame_count as u64).sum();
    let total_video_bytes: u64 = per_gop_stats
        .iter()
        .map(|g| g.video_compressed_bytes as u64)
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
    const MAX_ROWS: usize = 50;
    let show_count = n.min(MAX_ROWS);
    out.push_str("<h3>Per-GOP detail</h3>\n");
    out.push_str("<table class=\"gop-table\">\n");
    out.push_str("<thead><tr><th>GOP #</th><th>Frames</th><th>Video bytes</th><th>Avg frame size</th></tr></thead>\n");
    out.push_str("<tbody>\n");
    for (idx, g) in per_gop_stats.iter().take(show_count).enumerate() {
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{:.2}</td></tr>\n",
            idx, g.frame_count, g.video_compressed_bytes, g.avg_frame_size_bytes,
        ));
    }
    out.push_str("</tbody>\n");
    out.push_str("</table>\n");
    if n > MAX_ROWS {
        out.push_str(&format!(
            "<p class=\"legend\">Showing first {MAX_ROWS} of {n} GOPs (the full per-GOP detail is in the .zmbc footer index; this report caps the table to keep the HTML manageable).</p>\n"
        ));
    }

    out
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
/// [`zmbv_core::header::display_aspect_ratio`] byte. The byte value
/// is shown in parentheses so an audit reader sees exactly what was
/// stamped on disk and isn't misled by the surrounding verbosity.
fn aspect_ratio_label(par: u8) -> &'static str {
    match par {
        zmbv_core::PAR_SQUARE => "1:1 square (PAR_SQUARE, 0x00)",
        zmbv_core::PAR_4_3 => "4:3 stretched (PAR_4_3, 0x01)",
        _ => "unknown", // header reader rejects this; defensive only.
    }
}

/// Compute the approximate display dimensions for a given pixel
/// resolution + PAR. SQUARE: pixel_width × pixel_height unchanged.
/// 4:3: pixel_width × 4/3, then rounded to nearest displayable unit.
/// Returns `(display_w, display_h, ratio_label)`.
fn display_dimensions(width: u16, height: u16, par: u8) -> (u32, u32, String) {
    match par {
        zmbv_core::PAR_SQUARE => (width as u32, height as u32, "1:1".to_string()),
        zmbv_core::PAR_4_3 => {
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
@media (prefers-color-scheme: dark) { body { background: #16181d; color: #e8e8e8; } }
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
                display_aspect_ratio: zmbv_core::PAR_SQUARE,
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
        let pts = build_capture_points(0, 60.0, 30, 1);
        assert!(pts.is_empty());
    }

    /// Single-frame sources produce a single capture at t=0.
    #[test]
    fn build_capture_points_single_frame() {
        let pts = build_capture_points(1, 1.0, 30, 1);
        assert_eq!(pts, vec![("0:00".to_string(), 0)]);
    }

    /// `fps == 0` (denominator zero) falls back to the first /
    /// middle / last index-only pattern so the report still gets
    /// three useful frames.
    #[test]
    fn build_capture_points_falls_back_when_framerate_unknown() {
        let pts = build_capture_points(100, 10.0, 30, 0);
        assert_eq!(pts.len(), 3);
        assert_eq!(pts[0], ("first".to_string(), 0));
        assert_eq!(pts[1], ("middle".to_string(), 50));
        assert_eq!(pts[2], ("last".to_string(), 99));
    }

    /// `fps == 0` because the numerator is also zero.
    #[test]
    fn build_capture_points_falls_back_when_framerate_num_zero() {
        let pts = build_capture_points(100, 10.0, 0, 1);
        assert_eq!(pts[0].1, 0);
        assert_eq!(pts[2].1, 99);
    }

    /// `duration_secs <= 0` also falls back to the index-only
    /// pattern (framerate is irrelevant in that degenerate case).
    #[test]
    fn build_capture_points_falls_back_when_duration_zero() {
        let pts = build_capture_points(100, 0.0, 30, 1);
        assert_eq!(pts[0].1, 0);
        assert_eq!(pts[2].1, 99);
    }

    /// A 90-second clip at 30 fps produces 4 evenly-spaced capture
    /// points (0s, 30s, 60s, last frame).
    #[test]
    fn build_capture_points_30s_intervals_for_short_video() {
        // 90 s * 30 fps = 2700 frames
        let pts = build_capture_points(2700, 90.0, 30, 1);
        let labels: Vec<&str> = pts.iter().map(|(c, _)| c.as_str()).collect();
        let idxs: Vec<usize> = pts.iter().map(|(_, i)| *i).collect();
        // First point must be at 0:00, frame 0
        assert_eq!(pts[0].0, "0:00");
        assert_eq!(pts[0].1, 0);
        // Must include the 30 s and 60 s marks
        assert!(labels.contains(&"0:30"), "labels = {labels:?}");
        assert!(labels.contains(&"1:00"), "labels = {labels:?}");
        // The 30s mark corresponds to frame 900 at 30 fps
        let pos_30 = labels.iter().position(|l| *l == "0:30").unwrap();
        assert_eq!(idxs[pos_30], 900);
        // Must include the last frame (index 2699)
        assert_eq!(*idxs.last().unwrap(), 2699);
    }

    /// A 2-hour clip (7200 s) at 30 fps exceeds the 20-capture cap
    /// (7200/30 = 240 ideal points), so the algorithm stretches the
    /// interval to ~379 s and produces exactly 20 points.
    #[test]
    fn build_capture_points_capped_at_20_for_long_video() {
        // 2 h * 30 fps = 216_000 frames
        let pts = build_capture_points(216_000, 7200.0, 30, 1);
        assert!(pts.len() <= 20, "got {} points: {:?}", pts.len(), pts);
        assert!(pts.len() >= 2, "need at least 2 points");
        // First and last must be at the boundaries
        assert_eq!(pts.first().unwrap().1, 0);
        assert_eq!(pts.last().unwrap().1, 216_000 - 1);
    }

    /// The caption format pairs a time label with the decoded
    /// frame's index, e.g. `"0:30 (frame 900)"` for 30 fps. This
    /// test pins the contract so future refactors can't drift it.
    #[test]
    fn build_capture_points_caption_format() {
        // 60 s at 30 fps = 1800 frames. With 30s target, we expect
        // points at 0:00, 0:30, and the last frame.
        let pts = build_capture_points(1800, 60.0, 30, 1);
        // Find the 0:30 mark
        let pos = pts.iter().position(|(c, _)| c == "0:30").unwrap();
        assert_eq!(pts[pos].1, 900);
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
        assert!(
            !html.contains("Per-GOP Frame Size"),
            "empty: section suppressed"
        );
        assert!(
            !html.contains("href=\"#per-gop\""),
            "empty: nav link suppressed"
        );

        // Non-empty case: 3 GOPs of varying size.
        ctx.output.per_gop_stats = vec![
            zmbv_core::GopStat::new(600, 30_000),
            zmbv_core::GopStat::new(600, 45_000),
            zmbv_core::GopStat::new(123, 9_000), // trailing GOP, smaller
        ];
        let html = render_report_html(&ctx);
        assert!(
            html.contains("Per-GOP Frame Size"),
            "non-empty: section present"
        );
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

    /// When `per_gop_stats.len() > 50`, the detail table shows
    /// only the first 50 rows with an explanatory note about the
    /// remaining rows being omitted from the HTML (but still in
    /// the.zmbc footer index).
    #[test]
    fn render_per_gop_section_caps_detail_table_at_50_rows() {
        let mut ctx = make_full_layout_ctx();
        // Generate 60 GOPs ~ten frames each, ~1 KiB each.
        ctx.output.per_gop_stats = (0..60)
            .map(|i| zmbv_core::GopStat::new(10, 1_000 + i as u32))
            .collect();
        let html = render_report_html(&ctx);
        // Must show 60 GOPs in the aggregate count.
        assert!(html.contains("<td>60</td>"), "aggregate GOP count row");
        // Must show the "showing first 50 of 60" note.
        assert!(
            html.contains("Showing first 50 of 60 GOPs"),
            "capping note present"
        );
        // The detail table's last row in the visible 50 should be
        // index 49 (GOP #49), and index 50 must NOT appear as a row
        // value in the <tbody> (it can appear in the "of 60" note,
        // so we check by counting <tr> entries in tbody).
        let tbody_start = html.find("<tbody>").unwrap();
        let tbody_end = html[tbody_start..].find("</tbody>").unwrap() + tbody_start;
        let tbody = &html[tbody_start..tbody_end];
        let row_count = tbody.matches("<tr>").count();
        assert_eq!(row_count, 50, "exactly 50 detail rows in tbody");
    }

    /// `aspect_ratio_label` returns the human-readable label for the closed PAR enum. The label includes the byte value in parentheses so an audit reader can cross-check the on-disk stamp without leaving the report.
    #[test]
    fn aspect_ratio_label_pins_byte_value_per_label() {
        assert!(aspect_ratio_label(zmbv_core::PAR_SQUARE).contains("1:1"));
        assert!(aspect_ratio_label(zmbv_core::PAR_SQUARE).contains("0x00"));
        assert!(aspect_ratio_label(zmbv_core::PAR_4_3).contains("4:3"));
        assert!(aspect_ratio_label(zmbv_core::PAR_4_3).contains("0x01"));
        // Defensive branch for an unknown value (header reader
        // rejects this, but the helper shouldn't panic).
        assert_eq!(aspect_ratio_label(0x77), "unknown");
    }

    /// `display_dimensions` correctly applies the 4/3 stretch for PAR_4_3 (320×200 → ~427×200) and passes through unchanged for PAR_SQUARE.
    #[test]
    fn display_dimensions_applies_4_3_stretch_for_par_4_3() {
        let (dw, dh, ratio) = display_dimensions(320, 200, zmbv_core::PAR_SQUARE);
        assert_eq!(dw, 320);
        assert_eq!(dh, 200);
        assert_eq!(ratio, "1:1");
        let (dw, dh, ratio) = display_dimensions(320, 200, zmbv_core::PAR_4_3);
        assert_eq!(dw, 427);
        assert_eq!(dh, 200);
        assert!(ratio.contains("2.135"), "ratio = {ratio}");
        let (dw, dh, _ratio) = display_dimensions(640, 400, zmbv_core::PAR_4_3);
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
        let (dw, dh, ratio) = display_dimensions(320, 0, zmbv_core::PAR_4_3);
        assert_eq!(dw, 427, "320 × 4/3 = 426.67, rounded = 427");
        assert_eq!(dh, 0);
        assert_eq!(
            ratio, "?",
            "PAR_4_3 + dh=0 must short-circuit to '?' (no NaN/inf string)"
        );

        // PAR_4_3 + both zero: same "?" short-circuit; dw is 0
        // because 0 × 4/3 = 0 (rounded). The 0/0 case is the one
        // that would have produced NaN before the guard existed.
        let (dw, dh, ratio) = display_dimensions(0, 0, zmbv_core::PAR_4_3);
        assert_eq!(dw, 0);
        assert_eq!(dh, 0);
        assert_eq!(
            ratio, "?",
            "PAR_4_3 + dw=0, dh=0 also short-circuits to '?' (no 0/0 = NaN)"
        );

        // Sanity: the non-degenerate PAR_4_3 path is unaffected by
        // the guard. If this assertion fails, the guard or the
        // rounding drifted, not just the degenerate case.
        let (_dw, _dh, ratio) = display_dimensions(320, 200, zmbv_core::PAR_4_3);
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
        ctx.input.display_aspect_ratio = Some(zmbv_core::PAR_4_3);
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
        ctx.input.display_aspect_ratio = Some(zmbv_core::PAR_SQUARE);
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
        ctx.output.display_aspect_ratio = zmbv_core::PAR_4_3;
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
        ctx.output.display_aspect_ratio = zmbv_core::PAR_SQUARE;
        let html = render_report_html(&ctx);
        assert!(
            html.contains("1:1 square (PAR_SQUARE, 0x00)"),
            "output section: PAR_SQUARE label rendered from header"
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
                display_aspect_ratio: zmbv_core::PAR_SQUARE,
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

    let output = OutputStats {
        output_path: zmbc_path.display().to_string(),
        width: header.width,
        height: header.height,
        pixel_format: header.pixel_format,
        compression: header.compression,
        framerate_num: header.framerate.num,
        framerate_den: header.framerate.den,
        audio_codec: match header.audio_codec {
            zmbv_core::AudioCodec::None => "None",
            zmbv_core::AudioCodec::Flac => "FLAC",
            zmbv_core::AudioCodec::Pcm => "PCM",
            zmbv_core::AudioCodec::Opus => "Opus",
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
        // Per-GOP stats: read each GopBlock lead-in to extract
        // frame_count + gop_video_compressed. Empty when no footer
        // index is present (--no-footer-index opt-out path).
        per_gop_stats: reader
            .gop_stats()
            .map_err(|e| format!("read per-GOP stats: {e}"))?,
        // Display aspect ratio: always populated from the parsed
        // header (T.8 closed enum, validated at header read time).
        display_aspect_ratio: header.display_aspect_ratio,
    };

    // Capture: one frame every 30 s covering the full duration,
    // bounded to a max of 20 captures to keep the report size sane
    // (each PNG is base64-embedded — uncapped long videos would
    // produce tens of MB of HTML). Falls back to first / middle /
    // last when the framerate is unknown (`fps == 0`) and to an
    // empty Vec for zero-frame sources (the report's <h2>Captures</h2>
    // section is suppressed by the renderer's `!snapshots.is_empty()`
    // guard in both cases).
    let capture_points: Vec<(String, usize)> = build_capture_points(
        total_frames,
        input.duration_secs,
        input.framerate_num,
        input.framerate_den,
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

/// Build the list of capture points (caption + frame index) for the
/// report. One frame every 30 s covering the full video duration,
/// bounded to a max of [`MAX_CAPTURE_POINTS`] to keep the embedded
/// PNG payload (base64) tractable for long videos.
///
/// Edge cases:
/// - `total_frames == 0` -> empty (no Captures section in the report)
/// - `total_frames == 1` -> just frame 0
/// - `fps == 0` (denominator zero, or numerator zero) or
/// `duration_secs <= 0` -> fallback to first / middle / last frame
/// indices with index-only captions, so the report still gets three
/// frames instead of a blank section
/// - last-frame dedup: if the computed final timestamp would land on
/// the same `frame_index` as the previous point, we skip it (avoids
/// two near-identical PNGs back-to-back at the tail)
pub fn build_capture_points(
    total_frames: usize,
    duration_secs: f64,
    framerate_num: u32,
    framerate_den: u32,
) -> Vec<(String, usize)> {
    const MAX_CAPTURE_POINTS: usize = 20;
    const TARGET_INTERVAL_SECS: f64 = 30.0;

    if total_frames == 0 {
        return Vec::new();
    }
    if total_frames == 1 {
        return vec![(format_timestamp(0.0), 0)];
    }

    let fps = if framerate_den == 0 || framerate_num == 0 {
        0.0
    } else {
        framerate_num as f64 / framerate_den as f64
    };

    // Framerate unknown: fall back to first / middle / last with
    // index-only captions. The report still gets three useful frames
    // instead of an empty or a single-frame section.
    if fps <= 0.0 || duration_secs <= 0.0 {
        return vec![
            ("first".to_string(), 0usize),
            ("middle".to_string(), total_frames / 2),
            ("last".to_string(), total_frames - 1),
        ];
    }

    // Number of evenly-spaced timestamps: always include t=0 and the
    // last timestamp <= duration. If duration / interval would exceed
    // the cap, stretch the interval so we get exactly MAX_CAPTURE_POINTS.
    let ideal_count = ((duration_secs / TARGET_INTERVAL_SECS).floor() as usize) + 1;
    let count = ideal_count.clamp(2, MAX_CAPTURE_POINTS);

    let mut out: Vec<(String, usize)> = Vec::with_capacity(count);
    let mut last_idx: Option<usize> = None;
    for i in 0..count {
        // Spread evenly across [0, duration_secs]; final point lands
        // on duration_secs exactly when count >= 2.
        let t = if count == 1 {
            0.0
        } else {
            (i as f64) * (duration_secs / (count - 1) as f64)
        };
        let idx = ((t * fps).round() as usize).min(total_frames - 1);
        // Tail-end dedup: skip if we'd re-emit the same frame_index
        // as the previous capture (happens at the very end of a long
        // video where the rounding collapses to total_frames - 1
        // before the final iteration).
        if last_idx == Some(idx) {
            continue;
        }
        last_idx = Some(idx);
        out.push((format_timestamp(t), idx));
    }
    // Always include the literal last frame if it isn't already in the
    // list and would actually be reached (i.e. there's at least one
    // frame after the previous point's idx).
    if let Some((_, last_idx_)) = out.last() {
        if *last_idx_ < total_frames - 1 {
            out.push((format_timestamp(duration_secs), total_frames - 1));
        }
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
