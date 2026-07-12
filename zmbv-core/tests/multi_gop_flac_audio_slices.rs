//! Multi-GOP `.zmbc` with FLAC audio — verify every frame gets a
//! non-empty audio slice and that video frames round-trip correctly.
//!
//! Regression test for the multi-GOP audio slicing logic used by the
//! player. It constructs a synthetic `.zmbc` file with multiple GOPs,
//! each carrying a continuous FLAC stream. After reading the file back
//! via `SeekableZmbcReader`, it decompresses each GOP's audio payload,
//! decodes it with `claxon::FlacReader`, and uses the same R.8 floor
//! math (`cumulative_samples`) the player uses to split the continuous
//! stream into per-frame slices. Every slice must be non-empty.
//!
//! A second test decodes each GOP's video payload with
//! `ZmbvDecoder::decode_gop_atomic` and asserts the decoded RGBA pixels
//! match the original synthetic frames.
//!
//! Both tests run against zlib and zstd compression to ensure the
//! container round-trips correctly for either codec.

#![allow(clippy::doc_lazy_continuation)]

mod common;

use std::io::Cursor;

use claxon::FlacReader;

use common::{
    build_synthetic_zmbc, DEFAULT_BITS_PER_SAMPLE, DEFAULT_CHANNELS, DEFAULT_SAMPLE_RATE,
};

use zmbv_core::{
    header::AudioCodec, CompressionType, ContainerBlock, PixelFormat, SeekableZmbcReader,
    ZmbvDecoder,
};

// ── Config ────────────────────────────────────────────────────────────────

const W: u16 = 16;
const H: u16 = 16;
const GOP_COUNT: usize = 3;
const K: u16 = 3;
const TOTAL_FRAMES: usize = GOP_COUNT * K as usize;

// ── Helpers ─────────────────────────────────────────────────────────────-

/// Verify every frame in a multi-GOP `.zmbc` gets a non-empty audio slice.
fn run_audio_test(compression: CompressionType) {
    let (buf, _all_frames) = build_synthetic_zmbc(
        W,
        H,
        GOP_COUNT,
        K,
        compression,
        DEFAULT_SAMPLE_RATE,
        DEFAULT_CHANNELS,
        DEFAULT_BITS_PER_SAMPLE,
    );

    // Read back and verify every frame's audio slice is non-empty.
    let mut reader = SeekableZmbcReader::new(Cursor::new(&buf)).expect("open .zmbc");
    let header = reader.header().clone();
    assert_eq!(header.audio_codec, AudioCodec::Flac);

    let mut global_frame = 0usize;
    while let Some(block) = reader.next_frame().expect("walk blocks") {
        match block {
            ContainerBlock::Gop(g) => {
                let k = g.frame_count as usize;
                let gop_start_frame = global_frame;

                // Decompress the GOP's continuous FLAC stream.
                let decompressed = zmbv_core::decompress(
                    &g.audio.gop_audio_payload,
                    header.compression,
                    g.audio.gop_audio_uncompressed as usize,
                )
                .expect("decompress GOP audio");

                // Decode to interleaved PCM samples.
                let mut flac_reader =
                    FlacReader::new(Cursor::new(&decompressed)).expect("FlacReader open");
                let pcm: Vec<i32> = flac_reader
                    .samples()
                    .collect::<Result<Vec<_>, _>>()
                    .expect("decode FLAC samples");

                // Split the continuous PCM stream into per-frame slices using
                // the same R.8 floor math the player uses. `pcm` contains
                // only this GOP's audio, so offsets are relative to the
                // GOP's first sample.
                let gop_start_samples = zmbv_core::cumulative_samples(
                    gop_start_frame,
                    header.framerate,
                    DEFAULT_SAMPLE_RATE,
                );
                for f in 0..k {
                    let frame_n = gop_start_frame + f;
                    let start = zmbv_core::cumulative_samples(
                        frame_n,
                        header.framerate,
                        DEFAULT_SAMPLE_RATE,
                    )
                    .saturating_sub(gop_start_samples);
                    let end = zmbv_core::cumulative_samples(
                        frame_n + 1,
                        header.framerate,
                        DEFAULT_SAMPLE_RATE,
                    )
                    .saturating_sub(gop_start_samples)
                    .min(pcm.len() / DEFAULT_CHANNELS as usize);
                    let slice =
                        &pcm[start * DEFAULT_CHANNELS as usize..end * DEFAULT_CHANNELS as usize];
                    assert!(
                        !slice.is_empty(),
                        "frame {frame_n} (GOP {gop_start_frame}, offset {f}) has empty audio slice"
                    );
                    assert_eq!(
                        slice.len(),
                        (end - start) * DEFAULT_CHANNELS as usize,
                        "frame {frame_n} audio slice must match expected channel count"
                    );
                }

                global_frame += k;
            }
            ContainerBlock::Frame(_) => {
                panic!("expected only GOP blocks in this synthetic file");
            }
            _ => panic!("unknown ContainerBlock variant"),
        }
    }

    assert_eq!(global_frame, TOTAL_FRAMES, "walked all frames");
}

/// Verify video frames round-trip correctly in a multi-GOP `.zmbc`.
fn run_video_test(compression: CompressionType) {
    let (buf, all_frames) = build_synthetic_zmbc(
        W,
        H,
        GOP_COUNT,
        K,
        compression,
        DEFAULT_SAMPLE_RATE,
        DEFAULT_CHANNELS,
        DEFAULT_BITS_PER_SAMPLE,
    );

    let mut reader = SeekableZmbcReader::new(Cursor::new(&buf)).expect("open .zmbc");
    let header = reader.header().clone();
    assert_eq!(header.pixel_format, PixelFormat::Rgb565);

    let mut global_frame = 0usize;
    while let Some(block) = reader.next_frame().expect("walk blocks") {
        match block {
            ContainerBlock::Gop(g) => {
                let k = g.frame_count as usize;

                // Decode the GOP-atomic video stream and compare each frame
                // to the original synthetic RGB565 frame.
                let mut decoder = ZmbvDecoder::new_with_pixel_format(
                    header.width,
                    header.height,
                    header.pixel_format,
                );
                let decoded = decoder
                    .decode_gop_atomic(
                        &g.video.gop_video_payload,
                        header.compression,
                        g.video.gop_video_uncompressed,
                        g.video.keyframe_decompressed,
                        g.frame_count as u32 - 1,
                    )
                    .expect("decode GOP video");

                assert_eq!(decoded.len(), k, "GOP must decode to {k} frames");

                for (f, decoded_frame) in decoded.iter().enumerate() {
                    let expected_raw = &all_frames[global_frame + f];
                    let expected_rgba = zmbv_core::raw_to_rgba(expected_raw, 16, &[0u8; 768]);
                    assert_eq!(
                        decoded_frame.pixels,
                        expected_rgba,
                        "frame {} (GOP {global_frame}, offset {f}) pixels must round-trip",
                        global_frame + f
                    );
                }

                global_frame += k;
            }
            ContainerBlock::Frame(_) => {
                panic!("expected only GOP blocks in this synthetic file");
            }
            _ => panic!("unknown ContainerBlock variant"),
        }
    }

    assert_eq!(global_frame, TOTAL_FRAMES, "walked all frames");
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[test]
fn multi_gop_flac_audio_slices_are_non_empty_zlib() {
    run_audio_test(CompressionType::Zlib);
}

#[test]
fn multi_gop_flac_audio_slices_are_non_empty_zstd() {
    run_audio_test(CompressionType::Zstd);
}

#[test]
fn multi_gop_flac_video_frames_round_trip_zlib() {
    run_video_test(CompressionType::Zlib);
}

#[test]
fn multi_gop_flac_video_frames_round_trip_zstd() {
    run_video_test(CompressionType::Zstd);
}
