//! Self-contained single-file HTML report: summary tables, an inline SVG
//! frame-size/bitrate chart, and embedded base64 PNG motion-block snapshots.

use crate::stats::{FrameRecord, Summary};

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
    summary: &Summary,
    records: &[FrameRecord],
    snapshots: &[Snapshot],
) -> String {
    let mut html = String::new();

    html.push_str("<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\n");
    html.push_str(&format!(
        "<title>ZMBV Inspection Report — {}</title>\n",
        escape(input_name)
    ));
    html.push_str(STYLE);
    html.push_str("</head><body>\n");

    html.push_str(&format!(
        "<h1>ZMBV Inspection Report</h1>\n<p class=\"subtitle\">{}</p>\n",
        escape(input_name)
    ));

    html.push_str(&render_summary_table(summary));
    html.push_str(&render_size_chart(records));
    html.push_str(&render_snapshots(snapshots));

    html.push_str("</body></html>\n");
    html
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

    // Frame-size polyline.
    let mut points = String::new();
    for r in records {
        points.push_str(&format!(
            "{:.2},{:.2} ",
            x_of(r.index),
            y_of(r.compressed_size)
        ));
    }

    // Rolling-average bitrate trend.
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

    // Keyframe markers.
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
        {markers}\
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
    out.push_str("<h2>Motion-heavy frame snapshots</h2>\n");
    if snapshots.is_empty() {
        out.push_str("<p>No delta frames to show.</p>\n");
        return out;
    }
    out.push_str(
        "<p class=\"legend\"><span class=\"swatch block-static\"></span> static \
        <span class=\"swatch block-moved\"></span> moved (motion-compensated copy) \
        <span class=\"swatch block-diff\"></span> diff (pixel change) \
        <span class=\"swatch block-vector\"></span> motion vector</p>\n",
    );
    out.push_str("<div class=\"snapshots\">\n");
    for s in snapshots {
        out.push_str(&format!(
            "<figure class=\"snapshot\">\n\
            <img src=\"data:image/png;base64,{png}\" alt=\"frame {index}\">\n\
            <figcaption>frame #{index} — {size} bytes — \
            {sb} static / {mb} moved / {db} diff blocks</figcaption>\n\
            </figure>\n",
            png = s.png_base64,
            index = s.index,
            size = s.compressed_size,
            sb = s.static_blocks,
            mb = s.moved_blocks,
            db = s.diff_blocks,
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
