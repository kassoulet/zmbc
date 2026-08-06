//! Single-GOP FLAC audio round-trip.
//!
//! Verifies that the audio payload of a single-GOP `.zmbc` file can be
//! decompressed and decoded back to the exact PCM samples that were
//! originally generated. This is a stricter check than the multi-GOP test,
//! which only asserts slices are non-empty.

#![allow(clippy::doc_lazy_continuation)]

mod common;

use std::io::Cursor;

use claxon::FlacReader;

use common::{
    build_synthetic_zmbc, DEFAULT_BITS_PER_SAMPLE, DEFAULT_CHANNELS, DEFAULT_SAMPLE_RATE,
};

use zmbc_core::{header::AudioCodec, CompressionType, ContainerBlock, SeekableZmbcReader};

// ── Config ────────────────────────────────────────────────────────────────

const W: u16 = 16;
const H: u16 = 16;
const FRAMES_PER_GOP: u16 = 3;

// ── Helpers ─────────────────────────────────────────────────────────────-

/// Verify the single GOP's audio decodes back to the original PCM samples.
fn run_single_gop_audio_round_trip(compression: CompressionType) {
    let (buf, _all_frames) = build_synthetic_zmbc(
        W,
        H,
        /*gop_count=*/ 1,
        FRAMES_PER_GOP,
        compression,
        DEFAULT_SAMPLE_RATE,
        DEFAULT_CHANNELS,
        DEFAULT_BITS_PER_SAMPLE,
    );

    let mut reader = SeekableZmbcReader::new(Cursor::new(&buf)).expect("open .zmbc");
    let header = reader.header().clone();
    assert_eq!(header.audio_codec, AudioCodec::Flac);

    let block = reader
        .next_frame()
        .expect("read block")
        .expect("file contains one GOP block");

    let ContainerBlock::Gop(g) = block;

    // Decompress the GOP's continuous FLAC stream. §R.9: the synthetic
    // fixture stores the FLAC stream raw (FLAG_AUDIO_PAYLOAD_RAW set), so
    // `decompress_audio` passes it through; legacy files decompress.
    let decompressed = zmbc_core::decompress_audio(
        &g.audio.gop_audio_payload,
        header.compression,
        header.flags.has_audio_payload_raw(),
        g.audio.gop_audio_uncompressed as usize,
    )
    .expect("decompress GOP audio");

    // Decode to interleaved PCM samples.
    let mut flac_reader = FlacReader::new(Cursor::new(&decompressed)).expect("FlacReader open");
    let decoded_samples: Vec<i32> = flac_reader
        .samples()
        .collect::<Result<Vec<_>, _>>()
        .expect("decode FLAC samples");

    // Re-generate the original PCM samples that were fed into the encoder.
    let framerate = zmbc_core::Framerate { num: 60, den: 1 };
    let original_pcm_bytes = common::generate_gop_pcm(
        FRAMES_PER_GOP,
        framerate,
        DEFAULT_SAMPLE_RATE,
        DEFAULT_CHANNELS,
    );
    let expected_samples: Vec<i32> = original_pcm_bytes
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
        .collect();

    assert_eq!(
        decoded_samples, expected_samples,
        "decoded FLAC samples must match the original PCM samples for {compression:?}"
    );

    // There should be no more blocks after the single GOP.
    assert!(reader.next_frame().expect("walk blocks").is_none());
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[test]
fn single_gop_flac_audio_round_trip_zlib() {
    run_single_gop_audio_round_trip(CompressionType::Zlib);
}

#[test]
fn single_gop_flac_audio_round_trip_zstd() {
    run_single_gop_audio_round_trip(CompressionType::Zstd);
}
