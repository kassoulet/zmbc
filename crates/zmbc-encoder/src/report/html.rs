//! HTML rendering engine for `zmbc-encoder encode --report <path>`.
//!
//! Contains the [`render_report_html`] entry point plus all section
//! renderers (`render_input_section`, `render_output_section`, …), the
//! inline SVG stacked-bar chart ([`render_per_gop_chart_svg`]), and the
//! embedded CSS constant [`STYLE`]. Every render function emits
//! self-contained HTML — no external CSS, JS, or image references — so
//! the report can be opened with `file://` in any browser.

use crate::estimate::MemoryReport;
use zmbc_core::{CompressionType, PixelFormat};

use super::types::*;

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

/// Render the `<h2 id="input">Input</h2>` section table from
/// probe-derived [`InputStats`]. Displays source path, container,
/// resolution, PAR, pixel format(s), exact framerate, duration,
/// bitrate, and audio parameters. Option fields produce "—" when
/// the source doesn't carry that metadata.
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

/// Render the `<h2 id="output">Output</h2>` section table from
/// [`OutputStats`] sampled from the just-written `.zmbc`.
/// Displays resolution, pixel format, compression, framerate,
/// frame count, file size, audio params, GOP count, mean GOP/KF/DF
/// sizes, stream CRC-32C verification status, space breakdown
/// ([`render_space_breakdown`]), and estimated peak decode memory
/// ([`render_memory_estimate`]).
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
                0, // metadata_size removed from header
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
    _metadata_size: u32,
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
        + _metadata_size as u64;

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

/// Render the `<h2 id="per-gop">Per-GOP size</h2>` section with
/// an aggregate stats table (GOP count, total frames, total video/
/// audio bytes, mean/min/max/stddev frame size), the inline SVG
/// stacked-bar chart ([`render_per_gop_chart_svg`]), and a full
/// per-GOP detail table (no cap on number of rows).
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
    out.push_str("<thead><tr><th>GOP #</th><th>Frames</th><th>Resolution</th><th>Pix fmt</th><th>Video bytes</th><th>Audio bytes</th><th>Avg frame size</th></tr></thead>\n");
    out.push_str("<tbody>\n");
    for (idx, g) in per_gop_stats.iter().enumerate() {
        // resolution + pixel format come from each GOP's own lead-in
        // (per-GOP variants concat: heterogeneous inputs can vary per GOP).
        // Em-dash when the stat was never populated (synthetic/legacy).
        let resolution = if g.gop_width == 0 && g.gop_height == 0 {
            "—".to_string()
        } else {
            format!("{}×{}", g.gop_width, g.gop_height)
        };
        let pf_name = match PixelFormat::try_from(g.gop_pixel_format) {
            Ok(pf) => crate::info::pixel_format_name(pf).to_string(),
            Err(_) => "—".to_string(),
        };
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{:.2}</td></tr>\n",
            idx,
            g.frame_count,
            resolution,
            pf_name,
            g.video_compressed_bytes,
            g.audio_compressed_bytes,
            g.avg_frame_size_bytes,
        ));
    }
    out.push_str("</tbody>\n");
    out.push_str("</table>\n");
    out.push_str(&format!(
        "<p class=\"legend\">All {n} GOPs shown above — Resolution/Pix fmt come from each GOP's own lead-in (per-GOP variants: heterogeneous concats can vary per GOP); the last column is each GOP's per-frame average compressed-video size.</p>\n"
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
pub(crate) fn render_per_gop_chart_svg(per_gop_stats: &[zmbc_core::GopStat]) -> String {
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
pub(crate) fn format_bytes_short(bytes: u64) -> String {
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

/// Render the `<h2 id="conversion">Conversion</h2>` section table
/// from encode-time [`ConversionStats`]. Displays frames/GOPs encoded,
/// raw vs packed bytes, compression ratio, encode elapsed, throughput
/// in fps, and mean GOP bytes.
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

/// Render the `<h2 id="captures">Captures</h2>` section with
/// base64-embedded PNG snapshots decoded from the output `.zmbc`.
/// Each snapshot is a `<figure>` with an `<img src="data:image/png;base64,…">`
/// and a `<figcaption>` timestamp caption.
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

pub(crate) fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Map a [`PixelFormat`] variant to its human-readable label
/// (as displayed in the report's Output section).
fn pixel_format_name(p: PixelFormat) -> &'static str {
    match p {
        PixelFormat::Pal8 => "Pal8",
        PixelFormat::Rgb555 => "RGB555",
        PixelFormat::Rgb565 => "RGB565",
        PixelFormat::Rgb888 => "RGB888",
        PixelFormat::Xrgb8888 => "XRGB8888",
    }
}

/// Map a [`CompressionType`] variant to its human-readable label
/// (as displayed in the report's Output section).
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
pub(crate) fn aspect_ratio_label(par: u8) -> &'static str {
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
pub(crate) fn display_dimensions(width: u16, height: u16, par: u8) -> (u32, u32, String) {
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
