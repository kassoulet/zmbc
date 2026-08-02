#![allow(clippy::doc_lazy_continuation)]
//! HTML report generation for `zmbc-encoder encode --report <path>`.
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
