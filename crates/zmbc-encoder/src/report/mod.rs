#![allow(clippy::doc_lazy_continuation)]
//! HTML report generation for `zmbc-encoder encode --report <path>`.
//!
//! Mirrors `zmbc-inspect`'s HTML output style but the report's content
//! comes from the encode-time provenance the inspector can't see:
//!
//! 1. **Input** — ffprobe-derived stats (resolution / framerate / pixel
//! format / audio params / duration / bitrate / container) sampled
//! before encode.
//! 2. **Output** — `.zmbc` header + seek-index-derived stats (file size,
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
//! Split into five source files:
//!
//! - [`types`] — `InputStats`, `OutputStats`, `ConversionStats`,
//!   `Snapshot`, `ReportContext`
//! - [`html`] — `render_report_html` and all rendering helper functions
//! - [`png`] — `encode_png_base64`
//! - [`build`] — `build_context`, `capture_frames`, `build_capture_points`
//! - **`tests.rs`** — inline test module
//!
//! Same dependency versions as `zmbc-inspect`: `png = "0.17"`, `base64 = "0.22"`.
//!
//! Run: `cargo test -p zmbc-encoder --lib report::*`

use zmbc_core::PixelFormat;

pub mod build;
pub mod html;
pub mod png;
#[cfg(test)]
mod tests;
pub mod types;

// ── Public API re-exports ──────────────────────────────────────────────────
//
// These items are consumed by other modules (streaming.rs, cli.rs). Items that
// are only used internally by the report module itself are NOT re-exported —
// sibling modules access them directly via `super::*` or their own `use` path.

pub use build::{build_context, MAX_CAPTURE_POINTS};
pub use html::render_report_html;
pub use types::InputStats;

/// Render the per-GOP detail section as a plain-text terminal summary
/// (the non-HTML counterpart of the report's HTML Per-GOP table).
///
/// Each line shows the GOP index, frame count, and per-GOP
/// resolution + pixel format from the GOP's own lead-in (heterogeneous
/// variants concat: inputs can vary per GOP), plus the encode-time
/// zoom decision (`per_gop_zoom`: `Some((src_w, src_h, base_w, base_h))`
/// when the GOP was downscaled to a DOS base). Unknown dims/pf render as
/// an em-dash. Returns an empty string when there are no stats (e.g. a
/// file written without a seek index).
pub(crate) fn render_per_gop_terminal_summary(
    per_gop_stats: &[zmbc_core::GopStat],
    per_gop_zoom: &[Option<(u16, u16, u16, u16)>],
) -> String {
    if per_gop_stats.is_empty() {
        return String::new();
    }
    let mut out = String::from("Per-GOP detail (resolution + zoom + aspect + pixel format):\n");
    out.push_str(&format!(
        "  {:<8} {:<8} {:<12} {:<24} {:<10} {}\n",
        "GOP #", "Frames", "Resolution", "Zoom", "Aspect", "Pix fmt"
    ));
    for (idx, g) in per_gop_stats.iter().enumerate() {
        let resolution = if g.gop_width == 0 && g.gop_height == 0 {
            "—".to_string()
        } else {
            format!("{}×{}", g.gop_width, g.gop_height)
        };
        let zoom = match per_gop_zoom.get(idx) {
            Some(Some((sw, sh, bw, bh))) => format!("{}× ({sw}×{sh}→{bw}×{bh})", sw / bw),
            _ => "—".to_string(),
        };
        let aspect = gop_aspect_ratio(g.gop_width, g.gop_height);
        let pf_name = match PixelFormat::try_from(g.gop_pixel_format) {
            Ok(pf) => crate::info::pixel_format_name(pf).to_string(),
            Err(_) => "—".to_string(),
        };
        out.push_str(&format!(
            "  {:<8} {:<8} {:<12} {:<24} {:<10} {}\n",
            idx, g.frame_count, resolution, zoom, aspect, pf_name
        ));
    }
    out
}

/// Reduced pixel aspect ratio for the given dimensions — e.g. `320×200`
/// → `8:5`, `96×72` → `4:3`. Rendered as an em-dash when the dims were
/// never populated (synthetic/legacy stats) so the report never shows a
/// bogus `0:0`.
pub(crate) fn gop_aspect_ratio(width: u16, height: u16) -> String {
    if width == 0 || height == 0 {
        return "—".to_string();
    }
    let gcd = gcd_u64(width as u64, height as u64);
    format!("{}:{}", width as u64 / gcd, height as u64 / gcd)
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a.max(1)
}

// Test-only re-exports — needed by the #[cfg(test)] test module via use super::*;
#[cfg(test)]
pub(crate) use build::build_capture_points;
#[cfg(test)]
pub(crate) use png::encode_png_base64;
#[cfg(test)]
pub(crate) use types::{ConversionStats, OutputStats, ReportContext, Snapshot};
// Test-only re-exports — only compiled in test builds so clippy
// doesn't flag them as unused imports in release builds.
#[cfg(test)]
pub(crate) use build::format_timestamp;
#[cfg(test)]
pub(crate) use html::aspect_ratio_label;
#[cfg(test)]
pub(crate) use html::display_dimensions;
#[cfg(test)]
pub(crate) use html::escape;
#[cfg(test)]
pub(crate) use html::format_bytes_short;
#[cfg(test)]
pub(crate) use html::render_per_gop_chart_svg;
