//! Library entry point for `zmbc-encoder` — provides reusable public
//! modules for integration tests. The binary target (`main.rs`)
//! declares its own `mod estimate;` etc. independently; this library
//! target re-uses the same source files so integration tests can
//! import `zmbc_encoder::estimate::estimate_peak_memory` without
//! duplicating code.
//!
//! Only modules needed by integration tests are exposed here; add
//! more `pub mod` declarations as needed.

pub mod estimate;
// Canonical `ZmbcHeader` factory — replaces the 9+ duplicated struct
// literals that previously sat at each construction site (production
// paths, WASM test fixtures, wire-conformance tests). See the
// `build_header` doc comment + REFACTOR.md §Task #3 for the audio-
// conditional logic + per-GOP flag semantics.
//
// This is the **complete** lib-target surface — `header_factory`
// is intentionally self-contained (no `crate::audio` references;
// `AUDIO_BITS_PER_SAMPLE` is declared here as the canonical
// single-source-of-truth constant, see header_factory.rs). Mirroring
// any of main.rs's other `mod` declarations here would force
// `crate::detect_zoom`, `crate::clip_to_block_aligned`,
// `crate::validate_concat_inputs`, etc. (all `pub(crate) fn`s that
// live ONLY in main.rs) to also migrate to their respective
// modules — a much bigger refactor than this Task warrants.
//
// Cross-crate `pub` consumers reach the factory as
// `zmbc_encoder::header_factory::build_header(...)`. Production
// bin-target callers use `crate::build_header(...)` via the
// `pub(crate) use` re-export at the top of `main.rs`.
pub mod header_factory;
