#![allow(clippy::doc_lazy_continuation)]
//! End-to-end `GopBlock` + §6.35 `GopTimeAudio` round-trip test.
//!
//! Mirrors `gop_block_round_trip.rs`'s structure but exercises the
//! optional 15-byte per-GOP framerate/audio block specifically:
//! 1. `GopBlock::with_audio(...).with_time_audio(Some(...))` — attach
//!    the block.
//! 2. `GopBlock::write` — serialise to wire bytes (47-byte lead-in).
//! 3. `read_gop_block(..., true)` — deserialise + verify CRC-32C.
//! 4. Assert round-trip equality and the 47-byte total.
//! 5. A second case with `time_audio: None` + `read_gop_block(..., false)`
//!    pinning the 32-byte case explicitly in this file too
//!    (belt-and-suspenders alongside `gop_block.rs`'s own unit tests).
//!
//! Run:
//! ```text
//! cargo test -p zmbc-core --test gop_block_time_audio_round_trip
//! ```

use std::io::Cursor;
use zmbc_core::{
    read_gop_block, CompressionType, GopAudioStream, GopBlock, GopTimeAudio, GopVideoStream,
    PixelFormat, ZmbzEncoder,
};

/// Build a trivial K=1 synthetic GOP video stream (single keyframe,
/// no deltas) — sufficient for pinning the wire-format byte counts
/// and CRC behaviour; pixel content is irrelevant to this file's
/// concern (that's covered by `gop_block_round_trip.rs`).
fn build_k1_rgb565_video() -> GopVideoStream {
    let frame = vec![0u8; 8 * 8 * 2];
    let mut enc = ZmbzEncoder::new(8, 8, PixelFormat::Rgb565, CompressionType::Zlib);
    enc.encode_gop_atomic_video(&[&frame], None)
        .expect("encode_gop_atomic_video should succeed")
}

fn sample_time_audio() -> GopTimeAudio {
    GopTimeAudio {
        gop_framerate_num: 5012,
        gop_framerate_den: 100,
        gop_audio_codec: 1,
        gop_audio_channels: 2,
        gop_audio_sample_rate: 48_000,
        gop_audio_bits_per_sample: 16,
    }
}

#[test]
fn gop_block_with_time_audio_round_trips_at_47_bytes() {
    let video = build_k1_rgb565_video();
    let block = GopBlock::with_audio(1, video, GopAudioStream::default(), 8, 8, 0xFF)
        .with_time_audio(Some(sample_time_audio()));

    let mut wire = Vec::new();
    block
        .write(&mut wire)
        .expect("GopBlock::write should succeed");
    assert_eq!(wire.len(), block.on_wire_len());
    assert_eq!(
        wire.len(),
        47 + block.video.gop_video_payload.len(),
        "lead-in must be 32 (base) + 15 (§6.35 block) = 47 bytes when \
         time_audio is present"
    );

    let parsed = read_gop_block(Cursor::new(&wire), 0, true)
        .expect("read_gop_block should succeed")
        .expect("should return Some, not None");
    assert_eq!(parsed, block, "full GopBlock must round-trip byte-exact");
    assert_eq!(parsed.time_audio, Some(sample_time_audio()));
}

#[test]
fn gop_block_without_time_audio_round_trips_at_32_bytes() {
    let video = build_k1_rgb565_video();
    let block =
        GopBlock::with_audio(1, video, GopAudioStream::default(), 8, 8, 0xFF).with_time_audio(None);

    let mut wire = Vec::new();
    block
        .write(&mut wire)
        .expect("GopBlock::write should succeed");
    assert_eq!(
        wire.len(),
        32 + block.video.gop_video_payload.len(),
        "lead-in must stay 32 bytes when time_audio is absent"
    );

    let parsed = read_gop_block(Cursor::new(&wire), 0, false)
        .expect("read_gop_block should succeed")
        .expect("should return Some, not None");
    assert_eq!(parsed, block);
    assert_eq!(parsed.time_audio, None);
}
