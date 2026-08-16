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
// The canonical `ZmbcHeader` factory lives in `zmbc-core`
// (`zmbc_core::header_factory::build_header`) so it stays wasm-safe;
// it moved here from `zmbc-encoder` because the encoder's native
// libopus dependency (audiopus_sys) cannot cross-compile to
// wasm32-unknown-unknown, which broke the `zmbc-decoder-wasm` test
// build. The encoder binary keeps its own `pub(crate)` copies in
// main.rs for the bin-target paths. See the `build_header` doc
// comment + REFACTOR.md §Task #3 for the audio-conditional logic.
