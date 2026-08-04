//! In-process AVI demuxing + content zoom detection, shared by the
//! native `zmbc-encoder` and the WASM `zmbc-web-encoder`.
//!
//! [`avi`] parses a RIFF/AVI container with a ZMBV video stream and an
//! optional PCM audio stream (chunk-level demux, no ffmpeg). [`zoom`]
//! detects integer-zoom pre-scaled captures from decoded RGBA frames.

pub mod avi;
pub mod zoom;
