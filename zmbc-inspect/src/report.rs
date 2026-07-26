#![allow(clippy::doc_lazy_continuation)]
use zmbc_core::{AudioCodec, CompressionType, PixelFormat, ZmbcHeader};

use crate::avi::AviInfo;
use crate::stats::{FrameRecord, Summary};

/// Tagged union describing what format the inspected file is in. Drives
/// the per-format header table + HTML title; `Summary` + `FrameRecord` +
/// `Snapshot` are format-agnostic and don't switch on this.
///
/// `Copy` is sound because both variants carry only shared references —
/// it lets the renderer borrow `&ComparisonSide` and pass the tag into
/// each sub-renderer without clone-allocating a borrowed value.
#[derive(Clone, Copy)]
pub enum FormatKind<'a> {
    Zmbc { header: &'a ZmbcHeader },
    Avi { info: &'a AviInfo },
}

impl<'a> FormatKind<'a> {
    pub fn label(&self) -> &'static str {
        match self {
            FormatKind::Zmbc { .. } => "ZMBC",
            FormatKind::Avi { .. } => "ZMBV-in-AVI",
        }
    }
}

/// Owned variant of [`FormatKind`] — used by `compare` and any flow that
/// needs the format info to outlive the file reader. Cheap to construct
/// because `ZmbcHeader` + `AviInfo` are small POD-ish structs.
pub enum OwnedFormatKind {
    Zmbc { header: ZmbcHeader },
    Avi { info: AviInfo },
}

impl OwnedFormatKind {
    pub fn as_borrow(&self) -> FormatKind<'_> {
        match self {
            Self::Zmbc { header } => FormatKind::Zmbc { header },
            Self::Avi { info } => FormatKind::Avi { info },
        }
    }
}

/// One side of a side-by-side comparison report.
pub struct ComparisonSide<'a> {
    /// Human-readable label (e.g. "Modern (.zmbc)" / "Legacy (ZMBV-in-AVI)").
    pub label: &'a str,
    /// Input filename (shown under the section heading).
    pub input: &'a str,
    pub fmt: FormatKind<'a>,
    pub summary: &'a Summary,
    pub records: &'a [FrameRecord],
    pub snapshots: &'a [Snapshot],
}

pub fn render_compare_html(
    title: &str,
    left: &ComparisonSide<'_>,
    right: &ComparisonSide<'_>,
) -> String {
    let mut html = String::new();

    html.push_str("<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\n");
    html.push_str(&format!("<title>{}</title>\n", escape(title)));
    html.push_str(STYLE);
    html.push_str("</head><body>\n");

    html.push_str(&format!("<h1>{}</h1>\n", escape(title)));
    html.push_str(&render_diff_table(left.summary, right.summary));

    html.push_str(&format!(
        "<h2>{} — <code>{}</code></h2>\n",
        escape(left.label),
        escape(left.input)
    ));
    html.push_str(&render_format_table(left.fmt));
    html.push_str(&render_summary_table(left.summary));
    html.push_str(&render_size_chart(left.records));
    if !left.snapshots.is_empty() {
        html.push_str(&render_snapshots(left.snapshots));
    }

    html.push_str(&format!(
        "<h2>{} — <code>{}</code></h2>\n",
        escape(right.label),
        escape(right.input)
    ));
    html.push_str(&render_format_table(right.fmt));
    html.push_str(&render_summary_table(right.summary));
    html.push_str(&render_size_chart(right.records));
    if !right.snapshots.is_empty() {
        html.push_str(&render_snapshots(right.snapshots));
    }

    html.push_str("</body></html>\n");
    html
}

/// Render the top-of-page diff table that highlights where the two sides
/// agree (✓ green) and diverge (red Δ numbers). Format-agnostic — only
/// compares fields that exist in both [`Summary`] values.
fn render_diff_table(left: &Summary, right: &Summary) -> String {
    let row = |label: &str, lv: String, rv: String, equal: bool| {
        let marker = if equal { "✓" } else { "Δ" };
        format!(
            "<tr><th>{}</th><td class=\"d-l\">{}</td><td class=\"d-r\">{}</td><td class=\"d-m\">{}</td></tr>\n",
            escape(label), lv, rv, marker
        )
    };
    let eq_u64 = |a: u64, b: u64| a == b;
    let eq_u16 = |a: u16, b: u16| a == b;
    let approx = |a: f64, b: f64| (a - b).abs() < 0.01;

    let mut out = String::new();
    out.push_str("<h2>Quick comparison</h2>\n<table class=\"diff\">\n");
    out.push_str("<thead><tr><th>Field</th><th>Modern (left)</th><th>Legacy (right)</th><th></th></tr></thead>\n<tbody>\n");
    out.push_str(&row(
        "Resolution",
        format!("{}x{}", left.width, left.height),
        format!("{}x{}", right.width, right.height),
        left.width == right.width && left.height == right.height,
    ));
    out.push_str(&row(
        "Bits per pixel",
        left.bpp.to_string(),
        right.bpp.to_string(),
        eq_u16(left.bpp as u16, right.bpp as u16),
    ));
    out.push_str(&row(
        "Block size",
        format!("{}x{}", left.block_size.0, left.block_size.1),
        format!("{}x{}", right.block_size.0, right.block_size.1),
        left.block_size == right.block_size,
    ));
    out.push_str(&row(
        "Frame rate",
        format!("{:.2} fps", left.fps),
        format!("{:.2} fps", right.fps),
        approx(left.fps, right.fps),
    ));
    out.push_str(&row(
        "Frame count",
        left.frame_count.to_string(),
        right.frame_count.to_string(),
        left.frame_count == right.frame_count,
    ));
    out.push_str(&row(
        "Total compressed size (bytes)",
        left.total_compressed.to_string(),
        right.total_compressed.to_string(),
        eq_u64(left.total_compressed, right.total_compressed),
    ));
    out.push_str(&row(
        "Compression ratio",
        format!("{:.2}x", left.compression_ratio),
        format!("{:.2}x", right.compression_ratio),
        approx(left.compression_ratio, right.compression_ratio),
    ));
    out.push_str(&row(
        "Keyframe count",
        left.keyframe_count.to_string(),
        right.keyframe_count.to_string(),
        left.keyframe_count == right.keyframe_count,
    ));
    if left.motion.total_blocks > 0 || right.motion.total_blocks > 0 {
        out.push_str(&row(
            "Motion blocks (legacy only)",
            format!("{} (n/a)", left.motion.total_blocks),
            format!(
                "{} ({:.1}% static / {:.1}% diff)",
                right.motion.total_blocks,
                right.motion.pct_static(),
                right.motion.pct_diff()
            ),
            false,
        ));
    }
    out.push_str("</tbody>\n</table>\n");
    out
}

#[derive(Clone, serde::Serialize)]
pub struct Snapshot {
    pub index: usize,
    pub compressed_size: u32,
    pub png_base64: String,
    /// Per-frame motion-block classification (only meaningful for legacy
    /// ZMBV-in-AVI; zero for ZMBC).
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
        FormatKind::Avi { info } => {
            out.push_str(&row("Magic", "RIFF / AVI (legacy)".to_string()));
            out.push_str(&row("Codec fourcc", {
                let f = &info.codec_fourcc;
                format!(
                    "{}{}{}{} ({})",
                    f[0] as char,
                    f[1] as char,
                    f[2] as char,
                    f[3] as char,
                    if crate::avi::is_zmbv_fourcc(f) {
                        "DOSBox/FFmpeg ZMBV"
                    } else {
                        "non-ZMBV"
                    }
                )
            }));
            out.push_str(&row(
                "Resolution",
                format!("{}x{}", info.width, info.height),
            ));
            out.push_str(&row("Framerate", format!("{:.4} Hz", info.fps)));
            out.push_str(&row(
                "Inner codec",
                "DOSBox/FFmpeg ZMBV (one continuous zlib stream, MV + XOR-delta blocks)"
                    .to_string(),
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

    if s.motion.total_blocks > 0 {
        out.push_str(&row(
            "Motion blocks",
            format!(
                "{:.1}% static, {:.1}% moved (no diff), {:.1}% diff — avg magnitude {:.2}px",
                s.motion.pct_static(),
                s.motion.pct_moved(),
                s.motion.pct_diff(),
                s.motion.avg_magnitude()
            ),
        ));
    }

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

    out.push_str(&format!(
        "<svg viewBox=\"0 0 {width} {height}\" class=\"chart\">\n\
        <line x1=\"{pad_l}\" y1=\"{pad_t}\" x2=\"{pad_l}\" y2=\"{y_axis_end}\" class=\"axis\"/>\n\
        <line x1=\"{pad_l}\" y1=\"{y_axis_end}\" x2=\"{x_axis_end}\" y2=\"{y_axis_end}\" class=\"axis\"/>\n\
        <text x=\"4\" y=\"{pad_t}\" class=\"axis-label\">{max_size:.0}B</text>\n\
        <text x=\"4\" y=\"{y_axis_end}\" class=\"axis-label\">0</text>\n\
        <text x=\"{pad_l}\" y=\"{height_minus}\" class=\"axis-label\">frame 0</text>\n\
        <text x=\"{x_axis_end}\" y=\"{height_minus}\" class=\"axis-label\" text-anchor=\"end\">frame {last}</text>\n\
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
        y_axis_end = pad_t + plot_h,
        x_axis_end = pad_l + plot_w,
        height_minus = height - 10.0,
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
    let has_motion = snapshots
        .iter()
        .any(|s| s.static_blocks + s.moved_blocks + s.diff_blocks > 0);
    if has_motion {
        out.push_str(
            "<p class=\"legend\"><span class=\"swatch block-static\"></span> static \
            <span class=\"swatch block-moved\"></span> moved (motion-compensated copy) \
            <span class=\"swatch block-diff\"></span> diff (pixel change) \
            <span class=\"swatch block-vector\"></span> motion vector</p>\n",
        );
    }
    out.push_str("<div class=\"snapshots\">\n");
    for s in snapshots {
        let motion_caption = if has_motion {
            format!(
                " — {sb} static / {mb} moved / {db} diff blocks",
                sb = s.static_blocks,
                mb = s.moved_blocks,
                db = s.diff_blocks
            )
        } else {
            String::new()
        };
        out.push_str(&format!(
            "<figure class=\"snapshot\">\n\
            <img src=\"data:image/png;base64,{png}\" alt=\"frame {index}\">\n\
            <figcaption>frame #{index} — {size} bytes{motion}</figcaption>\n\
            </figure>\n",
            png = s.png_base64,
            index = s.index,
            size = s.compressed_size,
            motion = motion_caption,
        ));
    }
    out.push_str("</div>\n");
    out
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

const STYLE: &str = r#"<style>
:root { color-scheme: light dark; }
body { font-family: system-ui, sans-serif; margin: 2rem auto; max-width: 1160px; padding: 0 1rem;
       background: #fff; color: #111; }
@media (prefers-color-scheme: dark) { body { background: #16181d; color: #e8e8e8; } }
h1 { margin-bottom: 0.2rem; }
.subtitle { color: #888; margin-top: 0; font-family: monospace; }
h2 { margin-top: 2.2rem; border-bottom: 1px solid #8888; padding-bottom: 0.3rem; }
table.summary { border-collapse: collapse; width: 100%; }
table.summary th, table.summary td { text-align: left; padding: 0.35rem 0.8rem; border-bottom: 1px solid #8883; }
table.summary th { width: 260px; font-weight: 600; color: #666; }
@media (prefers-color-scheme: dark) { table.summary th { color: #aaa; } }
.chart { width: 100%; height: auto; }
.axis { stroke: #8888; stroke-width: 1; }
.axis-label { font-size: 11px; fill: #888; }
.size-line { fill: none; stroke: #4a90d9; stroke-width: 1.2; }
.avg-line { fill: none; stroke: #e08a2e; stroke-width: 2; opacity: 0.85; }
.keyframe-dot { fill: #d94a4a; }
.legend { font-size: 0.9rem; color: #888; }
.legend .swatch { display: inline-block; width: 12px; height: 12px; border-radius: 2px; margin: 0 4px 0 12px; vertical-align: middle; }
.swatch.size-line, .swatch.avg-line { border-radius: 0; height: 2px; width: 16px; }
.swatch.keyframe-dot { border-radius: 50%; background: #d94a4a; }
.swatch.size-line { background: #4a90d9; }
.swatch.avg-line { background: #e08a2e; }
.swatch.block-static { background: rgb(90,90,90); }
.swatch.block-moved { background: rgb(255,214,0); }
.swatch.block-diff { background: rgb(255,45,45); }
.swatch.block-vector { background: rgb(0,220,255); }
.snapshots { display: flex; flex-wrap: wrap; gap: 1.2rem; }
.snapshot { margin: 0; max-width: 100%; }
.snapshot img { max-width: 100%; height: auto; border: 1px solid #8884; image-rendering: pixelated; }
.snapshot figcaption { font-size: 0.85rem; color: #888; margin-top: 0.3rem; max-width: 480px; }
</style>
"#;
