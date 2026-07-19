//! Multi-resolution per-GOP dimension round-trip test.
//!
//! Constructs a synthetic `.zmbc` file where two GOPs have different
//! frame resolutions. The header stores the larger dimensions; each
//! GOP's lead-in stores its own `gop_width`/`gop_height`. The test
//! verifies:
//!  1. `SeekableZmbcReader` preserves per-GOP dimensions on read.
//!  2. Decoding each GOP with a `ZmbzDecoder` sized to that GOP's own
//!     dimensions produces correctly-sized RGBA frames.
//!  3. Decoding the same GOP with the header dimensions (mismatched)
//!     would fail or produce the wrong size, confirming the player
//!     must use per-GOP dimensions.

#![allow(clippy::doc_lazy_continuation)]

use std::io::Cursor;
use zmbc_core::{
    footer::{IndexEntry, Trailer},
    header::{AudioCodec, Framerate, HeaderFlags, ZmbzHeader},
    CompressionType, ContainerBlock, GopAudioStream, GopBlock, GopVideoStream, PixelFormat,
    SeekableZmbcReader, ZmbzDecoder, ZmbzEncoder,
};

mod common;

const COMPRESSION: CompressionType = CompressionType::Zlib;

/// Encode `frame_count` identical key-only frames at `w`x`h` into a
/// `GopVideoStream`. Using only keyframes keeps the synthetic stream
/// simple and avoids delta-state carry between GOPs of different sizes.
fn encode_gop_video(w: u16, h: u16, frame_count: u16) -> GopVideoStream {
    let base = common::gradient_rgb565(w, h, 0, 0, 0);
    let refs: Vec<&[u8]> = (0..frame_count as usize).map(|_| base.as_slice()).collect();
    let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, COMPRESSION);
    enc.encode_gop_atomic_video(&refs, None)
        .expect("encode GOP video")
}

/// Build a `.zmbc` file with two GOPs at different resolutions.
/// GOP 0 is 8x8, GOP 1 is 16x16. Header dimensions are 16x16.
fn build_multi_resolution_zmbc() -> Vec<u8> {
    let mut buf = Vec::new();

    // Header: largest dimensions present in the stream.
    let header = ZmbzHeader {
        width: 16,
        height: 16,
        pixel_format: PixelFormat::Rgb565,
        compression: COMPRESSION,
        audio_codec: AudioCodec::None,
        audio_channels: 0,
        audio_sample_rate: 0,
        audio_bits_per_sample: 0,
        framerate: Framerate { num: 60, den: 1 },
        frame_count: 6,
        flags: HeaderFlags::FOOTER_PRESENT,
        display_aspect_ratio: zmbc_core::PAR_SQUARE,
        metadata_size: 0,
    };
    header.write(&mut buf).unwrap();

    let mut gop_block_sizes: Vec<u32> = Vec::new();

    // GOP 0: 8x8, 3 frames.
    let video_8x8 = encode_gop_video(8, 8, 3);
    let block_8x8 = GopBlock::with_audio(3, video_8x8, GopAudioStream::default(), 8, 8, 0xFF);
    let block_start = buf.len() as u64;
    block_8x8.write(&mut buf).unwrap();
    gop_block_sizes.push((buf.len() as u64 - block_start) as u32);

    // GOP 1: 16x16, 3 frames.
    let video_16x16 = encode_gop_video(16, 16, 3);
    let block_16x16 = GopBlock::with_audio(3, video_16x16, GopAudioStream::default(), 16, 16, 0xFF);
    let block_start = buf.len() as u64;
    block_16x16.write(&mut buf).unwrap();
    gop_block_sizes.push((buf.len() as u64 - block_start) as u32);

    // Footer index + trailer.
    let index_start = buf.len() as u64;
    let crc = crc32c::crc32c(&buf[..index_start as usize]);
    for &size in &gop_block_sizes {
        IndexEntry {
            keyframe_block_size: size,
        }
        .write(&mut buf)
        .unwrap();
    }
    Trailer::new(index_start, crc).write(&mut buf).unwrap();

    buf
}

#[test]
fn per_gop_dimensions_round_trip() {
    let zmbc = build_multi_resolution_zmbc();
    let mut reader =
        SeekableZmbcReader::new(Cursor::new(&zmbc)).expect("open multi-resolution .zmbc");

    let blocks: Vec<ContainerBlock> = std::iter::from_fn(|| reader.next_frame().unwrap()).collect();
    assert_eq!(blocks.len(), 2, "expected two GOP blocks");

    match &blocks[0] {
        ContainerBlock::Gop(g) => {
            assert_eq!(g.gop_width, 8, "GOP 0 width must be 8");
            assert_eq!(g.gop_height, 8, "GOP 0 height must be 8");
        }
        _ => panic!("block 0 must be a GOP"),
    }

    match &blocks[1] {
        ContainerBlock::Gop(g) => {
            assert_eq!(g.gop_width, 16, "GOP 1 width must be 16");
            assert_eq!(g.gop_height, 16, "GOP 1 height must be 16");
        }
        _ => panic!("block 1 must be a GOP"),
    }
}

#[test]
fn decode_each_gop_with_its_own_dimensions() {
    let zmbc = build_multi_resolution_zmbc();
    let mut reader =
        SeekableZmbcReader::new(Cursor::new(&zmbc)).expect("open multi-resolution .zmbc");
    let compression = reader.header().compression;

    let blocks: Vec<ContainerBlock> = std::iter::from_fn(|| reader.next_frame().unwrap()).collect();

    // GOP 0: 8x8
    match &blocks[0] {
        ContainerBlock::Gop(g) => {
            let mut decoder = ZmbzDecoder::new_with_pixel_format(8, 8, PixelFormat::Rgb565);
            let frames = decoder
                .decode_gop_atomic(
                    &g.video.gop_video_payload,
                    compression,
                    g.video.gop_video_uncompressed,
                    g.video.keyframe_decompressed,
                    g.frame_count as u32 - 1,
                )
                .expect("decode GOP 0");
            assert_eq!(frames.len(), 3);
            for f in &frames {
                assert_eq!(f.pixels.len(), 8 * 8 * 4, "GOP 0 frame must be 8x8 RGBA");
            }
        }
        _ => panic!("block 0 must be a GOP"),
    }

    // GOP 1: 16x16
    match &blocks[1] {
        ContainerBlock::Gop(g) => {
            let mut decoder = ZmbzDecoder::new_with_pixel_format(16, 16, PixelFormat::Rgb565);
            let frames = decoder
                .decode_gop_atomic(
                    &g.video.gop_video_payload,
                    compression,
                    g.video.gop_video_uncompressed,
                    g.video.keyframe_decompressed,
                    g.frame_count as u32 - 1,
                )
                .expect("decode GOP 1");
            assert_eq!(frames.len(), 3);
            for f in &frames {
                assert_eq!(
                    f.pixels.len(),
                    16 * 16 * 4,
                    "GOP 1 frame must be 16x16 RGBA"
                );
            }
        }
        _ => panic!("block 1 must be a GOP"),
    }
}

#[test]
fn decode_gop_with_wrong_dimensions_fails_or_mismatches() {
    // This test documents why the player cannot simply use the header
    // dimensions for every GOP: a decoder sized to 16x16 will produce
    // 16*16*4 RGBA bytes for an 8x8 GOP, which is the wrong frame size.
    let zmbc = build_multi_resolution_zmbc();
    let mut reader =
        SeekableZmbcReader::new(Cursor::new(&zmbc)).expect("open multi-resolution .zmbc");
    let compression = reader.header().compression;

    let blocks: Vec<ContainerBlock> = std::iter::from_fn(|| reader.next_frame().unwrap()).collect();

    match &blocks[0] {
        ContainerBlock::Gop(g) => {
            // Decoder sized to header dimensions (16x16), not GOP dimensions (8x8).
            let mut decoder = ZmbzDecoder::new_with_pixel_format(16, 16, PixelFormat::Rgb565);
            let result = decoder.decode_gop_atomic(
                &g.video.gop_video_payload,
                compression,
                g.video.gop_video_uncompressed,
                g.video.keyframe_decompressed,
                g.frame_count as u32 - 1,
            );
            // The decoder may either error or return frames with the wrong
            // pixel count. Either outcome proves the header dimensions are
            // insufficient for this GOP.
            match result {
                Ok(frames) => {
                    for f in &frames {
                        // A decoder sized to the header dimensions (16x16)
                        // must produce 16x16 RGBA, not the GOP's native
                        // 8x8 size, documenting why the player cannot use
                        // header dimensions for every GOP.
                        assert_eq!(
                            f.pixels.len(),
                            16 * 16 * 4,
                            "mismatched decoder must produce 16x16 RGBA for an 8x8 GOP"
                        );
                    }
                }
                Err(_) => {
                    // Error is also acceptable for mismatched dimensions.
                }
            }
        }
        _ => panic!("block 0 must be a GOP"),
    }
}
