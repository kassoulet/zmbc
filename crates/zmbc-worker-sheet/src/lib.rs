//! `zmbc-worker-sheet` — server-side per-GOP thumbnail sheet encoder.
//!
//! The Cloudflare Worker (`workers-rs`) runs this crate on
//! `wasm32-unknown-unknown` to produce one thumbnail per GOP at upload time —
//! the **server-side trust path** that supersedes the client-side grid.
//! The same crate builds natively so the algorithm is unit-testable without a
//! Worker runtime, and reusable by the CLI/farm.
//!
//! Pipeline per file (mirrors `zmbc-inspect thumbgrid`, but **WebP/PNG8**
//! instead of AVIF and **in-memory** instead of file-based):
//!
//! 1. **Extract** — for each GOP, decompress only `[0..keyframe_decompressed]`
//!    of the video payload ([`zmbc_core::decompress_prefix`] keyframe
//!    early-stop — no delta decoding), decode the keyframe, Lanczos3-resample
//!    to a fixed cell size (shared filter in `zmbc-core`).
//! 2. **Shard** — compose cells into sheets of ≤ `max_cells_per_sheet` (64).
//!    A 64-cell shard is O(1) regardless of input length, keeping the grid
//!    buffer under the Worker's 128 MB memory limit for 500 MB uploads.
//!    Each sheet carries a `sheet_index`.
//! 3. **Encode** — WebP lossy q75 ([`gamut_webp`]); when the sheet has
//!    ≤ 256 distinct colours also encode indexed PNG8, keep whichever is
//!    smaller, and record the chosen [`SheetFormat`] in the layout.
//!
//! Layout descriptor per sheet (`<name>-thumbgrid-<i>.layout.json`) grows the
//! CLI layout's fields with `sheet_index` and `format`.
//!
//! The codec crates (`png`, `gamut-webp`) are unconditional dependencies —
//! verified to compile for both the native test target and
//! `wasm32-unknown-unknown` (the Worker), so no feature gating is needed.
//! The encoding entry points are the `Sheet`-building API in
//! [`sheet::generate_sheets`].
//!
//! **Pre-ship gate (from the audit):** `gamut-webp` is v0.3.0. Output is
//! validated interoperable (decoded under libwebp/PIL + bit-exact PNG8) but a
//! full conformance + browser-decode run across the corpus is required before
//! this sits on a live upload path.

#![forbid(unsafe_code)]

pub mod encode;
pub mod extract;
pub mod sheet;
pub mod validate;

pub use extract::{extract_keyframe_cells, CellData, ExtractOptions};
pub use sheet::{generate_sheets, Sheet, SheetFormat, SheetOptions, SheetValidateOutcome};
pub use validate::{validate_zmbc, ValidateOutcome};
