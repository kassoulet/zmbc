//! HTML/JSON report rendering for ZMBC inspection.

use zmbc_core::{AudioCodec, CompressionType, PixelFormat, ZmbcHeader};

use crate::stats::{FrameRecord, Summary};

/// The format of the inspected file — currently only ZMBC.
#[derive(Clone, Copy)]
pub enum FormatKind<'a> {
    Zmbc { header: &'a ZmbcHeader },
}

impl<'a> FormatKind<'a> {
    pub fn label(&self) -> &'static str {
        match self {
            FormatKind::Zmbc { .. } => "ZMBC",
        }
    }
}

/// Owned variant of [`FormatKind`].
pub enum OwnedFormatKind {
    Zmbc { header: ZmbcHeader },
}

impl OwnedFormatKind {
    pub fn as_borrow(&self) -> FormatKind<'_> {
        match self {
            Self::Zmbc { header } => FormatKind::Zmbc { header },
        }
    }
}

#[derive(Clone, serde::Serialize)]
pub struct Snapshot {
    pub index: usize,
    pub compressed_size: u32,
    pub png_base64: String,
    pub static_blocks: u64,
    pub moved_blocks: u64,
    pub diff_blocks: u64,
}

pub fn render_html(
    input_name: &str,
    fmt: FormatKind<'_>,
    summary: &Summary,
    records: &[FrameRecord],
    snapshots: &[Snapshot],
) -> String {
    let mut html = String::new();

    html.push_str("<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\n");
    html.push_str(&format!(
        "<title>{} Inspection Report — {}</title>\n",
        fmt.label(),
        escape(input_name)
    ));
    html.push_str(STYLE);
    html.push_str("</head><body>\n");

    html.push_str(&format!(
        "<h1>{} Inspection Report</h1>\n<p class=\"subtitle\">{}</p>\n",
        fmt.label(),
        escape(input_name)
    ));

    html.push_str(&render_format_table(fmt));
    html.push_str(&render_summary_table(summary));
    html.push_str(&render_size_chart(records));
    if !snapshots.is_empty() {
        html.push_str(&render_snapshots(snapshots));
    }

    html.push_str("</body></html>\n");
    html
}

fn render_format_table(fmt: FormatKind<'_>) -> String {
    let mut out = String::new();
    out.push_str("<h2>Format</h2>\n<table class=\"summary\">\n");

    let row = |label: &str, value: String| {
        format!("<tr><th>{}</th><td>{}</td></tr>\n", escape(label), value)
    };

    match fmt {
        FormatKind::Zmbc { header } => {
            out.push_str(&row("Magic", "ZMBC".to_string()));
            out.push_str(&row("Version", format!("{}", zmbc_core::VERSION)));
            out.push_str(&row(
                "Resolution",
                format!("{}x{}", header.width, header.height),
            ));
            out.push_str(&row(
                "Pixel Format",
                format!(
                    "{} (0x{:02X}, {} bpp)",
                    pixel_format_name(header.pixel_format),
                    u8::from(header.pixel_format),
                    header.pixel_format.bpp()
                ),
            ));
            out.push_str(&row(
                "Framerate",
                format!("{}  ({:.4} Hz)", header.framerate, header.framerate.hz()),
            ));
            out.push_str(&row(
                "Compression",
                format!(
                    "{} (0x{:02X})",
                    compression_name(header.compression),
                    u8::from(header.compression)
                ),
            ));
            match header.audio_codec {
                AudioCodec::None => out.push_str(&row("Audio", "None (video only)".to_string())),
                AudioCodec::Flac => out.push_str(&row(
                    "Audio",
                    format!(
                        "FLAC — {} ch, {} Hz, {} bit",
                        header.audio_channels,
                        header.audio_sample_rate,
                        header.audio_bits_per_sample
                    ),
                )),
                AudioCodec::Pcm => out.push_str(&row(
                    "Audio",
                    format!(
                        "PCM — {} ch, {} Hz, {} bit",
                        header.audio_channels,
                        header.audio_sample_rate,
                        header.audio_bits_per_sample
                    ),
                )),
                AudioCodec::Opus => out.push_str(&row(
                    "Audio",
                    format!(
                        "Opus — {} ch, {} Hz",
                        header.audio_channels, header.audio_sample_rate
                    ),
                )),
            }
            out.push_str(&row(
                "Flags",
                format!(
                    "0x{:02X}{}",
                    header.flags.as_byte(),
                    if header.flags.has_footer_index() {
                        " (footer index present)"
                    } else {
                        ""
                    }
                ),
            ));
        }
    }

    out.push_str("</table>\n");
    out
}

fn render_summary_table(s: &Summary) -> String {
    let mut out = String::new();
    out.push_str("<h2>Summary</h2>\n<table class=\"summary\">\n");

    let row = |label: &str, value: String| {
        format!("<tr><th>{}</th><td>{}</td></tr>\n", escape(label), value)
    };

    out.push_str(&row(
        "Resolution",
        format!("{}x{} @ {}bpp", s.width, s.height, s.bpp),
    ));
    out.push_str(&row(
        "Block size",
        format!("{}x{}", s.block_size.0, s.block_size.1),
    ));
    out.push_str(&row("Frame rate", format!("{:.2} fps", s.fps)));
    out.push_str(&row("Duration", format!("{:.2} s", s.duration_secs)));
    out.push_str(&row("Frame count", format!("{}", s.frame_count)));
    out.push_str(&row(
        "Total compressed size",
        format!(
            "{} ({:.2} MiB)",
            s.total_compressed,
            s.total_compressed as f64 / (1024.0 * 1024.0)
        ),
    ));
    out.push_str(&row(
        "Frame size (avg / min / max)",
        format!(
            "{:.0} / {} / {} bytes",
            s.avg_frame_size, s.min_frame_size, s.max_frame_size
        ),
    ));
    out.push_str(&row(
        "Keyframes",
        format!(
            "{} frames, {:.0} bytes avg, {} bytes total",
            s.keyframe_count,
            if s.keyframe_count > 0 {
                s.keyframe_total as f64 / s.keyframe_count as f64
            } else {
                0.0
            },
            s.keyframe_total
        ),
    ));
    out.push_str(&row(
        "Delta frames",
        format!(
            "{} frames, {:.0} bytes avg, {} bytes total",
            s.delta_count,
            if s.delta_count > 0 {
                s.delta_total as f64 / s.delta_count as f64
            } else {
                0.0
            },
            s.delta_total
        ),
    ));
    out.push_str(&row(
        "Compression ratio",
        format!("{:.2}x (raw / compressed)", s.compression_ratio),
    ));

    out.push_str("</table>\n");
    out
}

fn render_size_chart(records: &[FrameRecord]) -> String {
    let mut out = String::new();
    out.push_str("<h2>Frame size over time</h2>\n");
    if records.is_empty() {
        out.push_str("<p>No frames.</p>\n");
        return out;
    }

    let width = 1100.0;
    let height = 320.0;
    let pad_l = 60.0;
    let pad_r = 20.0;
    let pad_t = 20.0;
    let pad_b = 40.0;
    let plot_w = width - pad_l - pad_r;
    let plot_h = height - pad_t - pad_b;

    let n = records.len();
    let max_size = records
        .iter()
        .map(|r| r.compressed_size)
        .max()
        .unwrap_or(1)
        .max(1) as f64;

    let x_of = |i: usize| {
        pad_l
            + if n > 1 {
                i as f64 / (n - 1) as f64 * plot_w
            } else {
                0.0
            }
    };
    let y_of = |size: u32| pad_t + (1.0 - size as f64 / max_size) * plot_h;

    // when a heterogeneous concat mixes per-GOP pixel formats
    // (≥2 distinct non-zero `gop_pixel_format` bytes), split the frame
    // line into per-format segments so the format each frame belongs to
    // is visible at a glance. Uniform/unknown files keep the single line.
    let distinct_pfs = distinct_gop_pixel_formats(records);
    let multi_pf = distinct_pfs.len() > 1;

    // ── per-format size-line segments (or one uniform line) ────────────
    let mut size_lines = String::new();
    if multi_pf {
        // Emit one polyline per contiguous run of frames sharing a pixel
        // format (GOPs from the same input are contiguous in a concat, so
        // this cleanly segments the line at format boundaries).
        let mut run_start = 0usize;
        for i in 1..=n {
            let same = i < n && records[i].gop_pixel_format == records[run_start].gop_pixel_format;
            if !same {
                let mut run_points = String::new();
                for r in &records[run_start..i] {
                    run_points.push_str(&format!(
                        "{:.2},{:.2} ",
                        x_of(r.index),
                        y_of(r.compressed_size)
                    ));
                }
                // Unknown formats (0) within a mixed file keep the default
                // class — never a duplicate `size-line size-line`.
                let cls = size_line_pf_class(records[run_start].gop_pixel_format);
                let cls = if cls == "size-line" {
                    "size-line".to_string()
                } else {
                    format!("size-line {cls}")
                };
                size_lines.push_str(&format!(
                    "<polyline points=\"{run_points}\" class=\"{cls}\"/>\n"
                ));
                run_start = i;
            }
        }
    } else {
        let mut points = String::new();
        for r in records {
            points.push_str(&format!(
                "{:.2},{:.2} ",
                x_of(r.index),
                y_of(r.compressed_size)
            ));
        }
        size_lines.push_str(&format!(
            "<polyline points=\"{points}\" class=\"size-line\"/>\n"
        ));
    }

    let window = (n / 50).clamp(5, 60);
    let mut avg_points = String::new();
    for i in 0..n {
        let lo = i.saturating_sub(window / 2);
        let hi = (i + window / 2).min(n - 1);
        let slice = &records[lo..=hi];
        let avg = slice.iter().map(|r| r.compressed_size as f64).sum::<f64>() / slice.len() as f64;
        avg_points.push_str(&format!(
            "{:.2},{:.2} ",
            x_of(i),
            pad_t + (1.0 - avg / max_size) * plot_h
        ));
    }

    let mut markers = String::new();
    for r in records.iter().filter(|r| r.is_keyframe) {
        markers.push_str(&format!(
            "<circle cx=\"{:.2}\" cy=\"{:.2}\" r=\"3\" class=\"keyframe-dot\"/>\n",
            x_of(r.index),
            y_of(r.compressed_size)
        ));
    }

    let y_axis_end = pad_t + plot_h;
    let x_axis_end = pad_l + plot_w;

    // format legend — only when the file mixes formats.
    let pf_legend = if multi_pf {
        let mut l =
            String::from("<p class=\"legend\">Frame size line colored by GOP pixel format:");
        for pf in &distinct_pfs {
            let name = match PixelFormat::try_from(*pf) {
                Ok(p) => pixel_format_name(p),
                Err(_) => "unknown",
            };
            l.push_str(&format!(
                " <span class=\"swatch\" style=\"background:{}\"></span>{}",
                size_line_pf_color(*pf),
                name
            ));
        }
        l.push_str("</p>\n");
        l
    } else {
        String::new()
    };

    out.push_str(&format!(
        "<svg viewBox=\"0 0 {width} {height}\" class=\"chart\">\n\
        <line x1=\"{pad_l}\" y1=\"{pad_t}\" x2=\"{pad_l}\" y2=\"{y_axis_end}\" class=\"axis\"/>\n\
        <line x1=\"{pad_l}\" y1=\"{y_axis_end}\" x2=\"{x_axis_end}\" y2=\"{y_axis_end}\" class=\"axis\"/>\n\
        <text x=\"4\" y=\"{pad_t}\" class=\"axis-label\">{max_size:.0}B</text>\n\
        <text x=\"4\" y=\"{y_axis_end}\" class=\"axis-label\">0</text>\n\
        <text x=\"{pad_l}\" y=\"{h_minus}\" class=\"axis-label\">frame 0</text>\n\
        <text x=\"{x_axis_end}\" y=\"{h_minus}\" class=\"axis-label\" text-anchor=\"end\">frame {last}</text>\n\
        {size_lines}\n\
        <polyline points=\"{avg_points}\" class=\"avg-line\"/>\n\
        {markers}\n\
        </svg>\n\
        <p class=\"legend\"><span class=\"swatch size-line\"></span> per-frame size &nbsp; \
        <span class=\"swatch avg-line\"></span> rolling avg (window={window}) &nbsp; \
        <span class=\"swatch keyframe-dot\"></span> keyframe</p>\n\
        {pf_legend}",
        width = width,
        height = height,
        pad_l = pad_l,
        pad_t = pad_t,
        y_axis_end = y_axis_end,
        x_axis_end = x_axis_end,
        h_minus = height - 10.0,
        max_size = max_size,
        last = n - 1,
        size_lines = size_lines,
        avg_points = avg_points,
        markers = markers,
        window = window,
        pf_legend = pf_legend,
    ));

    out
}

fn render_snapshots(snapshots: &[Snapshot]) -> String {
    let mut out = String::new();
    out.push_str("<h2>Frame snapshots</h2>\n");
    if snapshots.is_empty() {
        out.push_str("<p>No frames to show.</p>\n");
        return out;
    }
    out.push_str("<div class=\"snapshots\">\n");
    for s in snapshots {
        out.push_str(&format!(
            "<div class=\"snapshot\">\n\
            <img src=\"data:image/png;base64,{}\" alt=\"frame {}\" />\n\
            <p>Frame {} — {} bytes</p>\n\
            </div>\n",
            s.png_base64, s.index, s.index, s.compressed_size,
        ));
    }
    out.push_str("</div>\n");
    out
}

fn pixel_format_name(pf: PixelFormat) -> &'static str {
    match pf {
        PixelFormat::Pal8 => "Pal8",
        PixelFormat::Rgb555 => "RGB555",
        PixelFormat::Rgb565 => "RGB565",
        PixelFormat::Rgb888 => "RGB888",
        PixelFormat::Xrgb8888 => "XRGB8888",
    }
}

/// Distinct non-zero per-GOP pixel-format bytes present in the records,
/// in first-seen order. `0` (unknown / synthetic records) is skipped.
/// Returns an empty vec when the file is uniform or the records never
/// populated the field — callers keep the single-color line in that case.
fn distinct_gop_pixel_formats(records: &[FrameRecord]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for r in records {
        let pf = r.gop_pixel_format;
        if pf != 0 && !out.contains(&pf) {
            out.push(pf);
        }
    }
    out
}

/// Chart-line CSS class for a per-GOP pixel-format byte.
/// Unknown formats fall back to the default `size-line` class.
fn size_line_pf_class(pf: u8) -> &'static str {
    match PixelFormat::try_from(pf) {
        Ok(PixelFormat::Pal8) => "size-line-pf-pal8",
        Ok(PixelFormat::Rgb555) => "size-line-pf-rgb555",
        Ok(PixelFormat::Rgb565) => "size-line-pf-rgb565",
        Ok(PixelFormat::Rgb888) => "size-line-pf-rgb888",
        Ok(PixelFormat::Xrgb8888) => "size-line-pf-xrgb8888",
        Err(_) => "size-line",
    }
}

/// Stroke color for a per-GOP pixel-format byte, used for legend swatches
/// (must match the `size-line-pf-*` CSS strokes).
fn size_line_pf_color(pf: u8) -> &'static str {
    match PixelFormat::try_from(pf) {
        Ok(PixelFormat::Pal8) => "#6ab0f8",
        Ok(PixelFormat::Rgb555) => "#d878e8",
        Ok(PixelFormat::Rgb565) => "#e8b85a",
        Ok(PixelFormat::Rgb888) => "#5ae0e0",
        Ok(PixelFormat::Xrgb8888) => "#b088f8",
        Err(_) => "#5af",
    }
}

fn compression_name(c: CompressionType) -> &'static str {
    match c {
        CompressionType::Zlib => "Zlib",
        CompressionType::Zstd => "Zstd",
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const STYLE: &str = r#"
<style>
body{font-family:sans-serif;margin:24px;background:#0e0e0e;color:#ddd;}
h1{color:#fff;}
h2{color:#ccc;border-bottom:1px solid #333;padding-bottom:4px;margin-top:28px;}
a{color:#5af;}
.subtitle{color:#888;font-size:14px;margin-top:-8px;margin-bottom:20px;}
table{border-collapse:collapse;margin:12px 0;}
th{text-align:left;color:#888;padding:4px 16px 4px 0;white-space:nowrap;vertical-align:top;}
td{color:#ddd;padding:4px 0;}
table.summary td{font-variant-numeric:tabular-nums;}
.chart{width:100%;max-width:1100px;background:#141414;border-radius:4px;}
.axis{stroke:#444;stroke-width:1;}
.axis-label{fill:#888;font-size:11px;}
.size-line{fill:none;stroke:#5af;stroke-width:1;opacity:0.6;}
/* per-GOP pixel-format line segments — colors must match
   size_line_pf_color() in Rust. */
.size-line-pf-pal8{fill:none;stroke:#6ab0f8;stroke-width:1;opacity:0.8;}
.size-line-pf-rgb555{fill:none;stroke:#d878e8;stroke-width:1;opacity:0.8;}
.size-line-pf-rgb565{fill:none;stroke:#e8b85a;stroke-width:1;opacity:0.8;}
.size-line-pf-rgb888{fill:none;stroke:#5ae0e0;stroke-width:1;opacity:0.8;}
.size-line-pf-xrgb8888{fill:none;stroke:#b088f8;stroke-width:1;opacity:0.8;}
.avg-line{fill:none;stroke:#fa5;stroke-width:2;}
.keyframe-dot{fill:#f55;}
.legend{font-size:12px;color:#888;margin-top:6px;}
.swatch{display:inline-block;width:14px;height:4px;border-radius:2px;vertical-align:middle;margin-right:4px;}
.swatch.size-line{background:#5af;}
.swatch.avg-line{background:#fa5;}
.swatch.keyframe-dot{width:8px;height:8px;background:#f55;border-radius:50%;}
.snapshots{display:flex;flex-wrap:wrap;gap:12px;margin-top:12px;}
.snapshot{background:#1a1a1a;border-radius:4px;padding:8px;text-align:center;}
.snapshot img{max-width:200px;border-radius:2px;image-rendering:pixelated;}
.snapshot p{font-size:11px;color:#888;margin:4px 0 0;}
</style>
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::FrameRecord;

    fn rec(index: usize, size: u32, is_keyframe: bool, gop_pixel_format: u8) -> FrameRecord {
        FrameRecord {
            index,
            compressed_size: size,
            is_keyframe,
            gop_pixel_format,
        }
    }

    /// when a heterogeneous concat mixes per-GOP pixel formats, the
    /// frame-size line splits into per-format segments (`size-line-pf-*`)
    /// and a format legend is emitted below the chart.
    #[test]
    fn render_size_chart_colors_line_by_pixel_format_when_mixed() {
        // Two formats, contiguous runs (GOP 0-1 Pal8, GOP 2-3 RGB565).
        let records = vec![
            rec(0, 1_000, true, PixelFormat::Pal8 as u8),
            rec(1, 1_200, false, PixelFormat::Pal8 as u8),
            rec(2, 900, true, PixelFormat::Rgb565 as u8),
            rec(3, 1_100, false, PixelFormat::Rgb565 as u8),
        ];
        let html = render_size_chart(&records);
        // Per-format line classes present.
        assert!(
            html.contains("class=\"size-line size-line-pf-pal8\""),
            "pal8 line segment"
        );
        assert!(
            html.contains("class=\"size-line size-line-pf-rgb565\""),
            "rgb565 line segment"
        );
        // Legend emitted, listing every distinct format with swatches.
        assert!(
            html.contains("Frame size line colored by GOP pixel format"),
            "format legend present"
        );
        assert!(html.contains("</span>Pal8"), "legend names pal8");
        assert!(html.contains("</span>RGB565"), "legend names rgb565");
        // Swatch colors match the per-format strokes.
        assert!(html.contains("background:#6ab0f8"), "pal8 swatch color");
        assert!(html.contains("background:#e8b85a"), "rgb565 swatch color");
    }

    /// Uniform pixel format (all frames share one format, or the records
    /// never populated the field — `0`) keeps the classic single line:
    /// one `size-line` polyline, no per-format classes, no legend.
    #[test]
    fn render_size_chart_single_color_when_uniform_format() {
        // All frames share one format → no per-format coloring.
        let records = vec![
            rec(0, 1_000, true, PixelFormat::Rgb565 as u8),
            rec(1, 1_200, false, PixelFormat::Rgb565 as u8),
        ];
        let html = render_size_chart(&records);
        assert_eq!(
            html.matches("class=\"size-line\"").count(),
            1,
            "one plain size-line polyline"
        );
        assert!(
            !html.contains("size-line-pf-"),
            "no per-format classes when uniform"
        );
        assert!(
            !html.contains("Frame size line colored by GOP pixel format"),
            "no legend when uniform"
        );
        // Unknown formats (0) are treated as uniform too.
        let unknown = vec![rec(0, 1_000, true, 0)];
        let html2 = render_size_chart(&unknown);
        assert_eq!(html2.matches("class=\"size-line\"").count(), 1);
        assert!(
            !html2.contains("size-line-pf-"),
            "unknown pf stays single-color"
        );
        assert!(
            !html2.contains("Frame size line colored by GOP pixel format"),
            "unknown pf: no legend"
        );
    }

    /// in a mixed-format file, a run whose pixel format is unknown
    /// (0, synthetic/legacy records) must NOT produce a duplicate
    /// `size-line size-line` class — it falls back to the plain class.
    #[test]
    fn render_size_chart_unknown_gop_in_mixed_format_stays_single_class() {
        let records = vec![
            rec(0, 1_000, true, PixelFormat::Pal8 as u8),
            rec(1, 1_200, false, 0), // unknown format run
        ];
        let html = render_size_chart(&records);
        assert!(
            html.contains("class=\"size-line\""),
            "plain class present for unknown-format run"
        );
        assert!(
            !html.contains("size-line size-line"),
            "no duplicate size-line class"
        );
    }

    /// Empty records produce a "No frames." note, not a chart.
    #[test]
    fn render_size_chart_empty_handles_no_frames() {
        let html = render_size_chart(&[]);
        assert!(html.contains("No frames."));
        assert!(!html.contains("<svg"), "no SVG for empty records");
    }
}
