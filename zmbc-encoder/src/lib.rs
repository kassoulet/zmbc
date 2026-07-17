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
