#![allow(clippy::doc_lazy_continuation)]
//! zmbc-inspect — ZMBC container analyzer.
//!
//! Inspects `.zmbc` — modern ZMBC container (zmbc-core's `ZmbcReader` +
//! `ZmbzDecoder`).
//!
//! Produces a single HTML report per input (frame-size chart, decoded
//! snapshots, codec-stats table).

pub mod render;
pub mod report;
pub mod stats;
