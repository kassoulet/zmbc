#![allow(clippy::doc_lazy_continuation)]
//! zmbc-inspect — multiformat analyzer.
//!
//! Inspects:
//! • `.zmbc` — modern ZMBC container (zmbc-core's `ZmbcReader` + `ZmbzDecoder`).
//! • `.avi` — legacy RIFF/AVI containing a DOSBox/FFmpeg ZMBV video stream
//! (`avi::AviReader` + the self-contained `zmbv` decoder).
//!
//! Produces a single HTML report per input (frame-size chart, decoded
//! snapshots, codec-stats table) and a side-by-side `compare` report for
//! pitting a `.zmbc` against a ZMBV-in-AVI capture.

pub mod avi;
pub mod render;
pub mod report;
pub mod stats;
pub mod zmbv;
