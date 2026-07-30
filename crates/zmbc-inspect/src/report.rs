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

    let mut points = String::new();
    for r in records {
        points.push_str(&format!(
            "{:.2},{:.2} ",
            x_of(r.index),
            y_of(r.compressed_size)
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

    out.push_str(&format!(
        "<svg viewBox=\"0 0 {width} {height}\" class=\"chart\">\n\
        <line x1=\"{pad_l}\" y1=\"{pad_t}\" x2=\"{pad_l}\" y2=\"{y_axis_end}\" class=\"axis\"/>\n\
        <line x1=\"{pad_l}\" y1=\"{y_axis_end}\" x2=\"{x_axis_end}\" y2=\"{y_axis_end}\" class=\"axis\"/>\n\
        <text x=\"4\" y=\"{pad_t}\" class=\"axis-label\">{max_size:.0}B</text>\n\
        <text x=\"4\" y=\"{y_axis_end}\" class=\"axis-label\">0</text>\n\
        <text x=\"{pad_l}\" y=\"{h_minus}\" class=\"axis-label\">frame 0</text>\n\
        <text x=\"{x_axis_end}\" y=\"{h_minus}\" class=\"axis-label\" text-anchor=\"end\">frame {last}</text>\n\
        <polyline points=\"{points}\" class=\"size-line\"/>\n\
        <polyline points=\"{avg_points}\" class=\"avg-line\"/>\n\
        {markers}\n\
        </svg>\n\
        <p class=\"legend\"><span class=\"swatch size-line\"></span> per-frame size &nbsp; \
        <span class=\"swatch avg-line\"></span> rolling avg (window={window}) &nbsp; \
        <span class=\"swatch keyframe-dot\"></span> keyframe</p>\n",
        width = width,
        height = height,
        pad_l = pad_l,
        pad_t = pad_t,
        y_axis_end = y_axis_end,
        x_axis_end = x_axis_end,
        h_minus = height - 10.0,
        max_size = max_size,
        last = n - 1,
        points = points,
        avg_points = avg_points,
        markers = markers,
        window = window,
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
