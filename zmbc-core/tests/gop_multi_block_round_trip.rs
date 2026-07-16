//! End-to-end multi-GOP .zmbc file round-trip test.
//!
//! Creates a synthetic .zmbc file with multiple GopBlocks and a footer
//! index, then verifies:
//! 1. Sequential frame-by-frame walk (simulating `advance()`) produces
//!    correct RGBA for every frame
//! 2. Random-access `seek_to_frame()` produces the same RGBA as
//!    sequential decode at several positions (first, middle, last frame,
//!    and a frame in each GOP)
//! 3. The decoder dispatch correctly handles GOP blocks (not Frame blocks)
//!
//! This exercises the same decoder pipeline that the player's GOP cache
//! wraps — if the underlying decode is correct, the cache (which just
//! indexes into pre-decoded RGBA buffers) will produce correct output.

#![allow(clippy::doc_lazy_continuation)]

use std::io::Cursor;
use zmbc_core::{
    raw_to_rgba, CompressionType, GopAudioStream, GopBlock, GopVideoStream, PixelFormat,
    SeekableZmbcReader, ZmbzDecoder, ZmbzEncoder,
};

// ── Config ────────────────────────────────────────────────────────────────

/// Resolution for test frames.
const W: u16 = 16;
const H: u16 = 16;

/// Number of GOP blocks in the test file.
const GOP_COUNT: usize = 3;

/// Frames per GOP.
const K: u16 = 3;

/// Total frames = GOP_COUNT * K.
const TOTAL_FRAMES: usize = GOP_COUNT * K as usize;

/// Compression type.
const COMPRESSION: CompressionType = CompressionType::Zlib;

// ── Helpers ───────────────────────────────────────────────────────────────

/// Build a deterministic RGB565 frame with a row-major gradient pattern.
fn gradient_rgb565(w: u16, h: u16, r_offset: u8, g_offset: u8, b_offset: u8) -> Vec<u8> {
    let n = w as usize * h as usize;
    let mut raw = Vec::with_capacity(n * 2);
    for i in 0..n {
        let r = ((i + r_offset as usize) & 0x1F) as u16;
        let g = ((i.wrapping_mul(3).wrapping_add(g_offset as usize)) & 0x3F) as u16;
        let b = ((i ^ b_offset as usize) & 0x1F) as u16;
        let px: u16 = (r << 11) | (g << 5) | b;
        raw.extend_from_slice(&px.to_le_bytes());
    }
    raw
}

/// Build all source frames across all GOPs. Each GOP uses a different base
/// color so frames between GOPs are visibly different.
fn build_all_frames() -> Vec<Vec<u8>> {
    let mut all = Vec::with_capacity(TOTAL_FRAMES);
    for gop in 0..GOP_COUNT {
        let r_off = (gop * 10) as u8;
        let g_off = (gop * 7) as u8;
        let b_off = (gop * 13) as u8;
        // First frame of each GOP: gradient with GOP-specific offsets.
        let base = gradient_rgb565(W, H, r_off, g_off, b_off);
        all.push(base.clone());
        // Remaining K-1 frames: small mutations from the base.
        for i in 1..K as usize {
            let mut f = base.clone();
            // Mutate pixel (i, 0) with a unique color.
            let off = i * 2;
            if off + 1 < f.len() {
                let px = ((i as u16) << 11) | (gop as u16) << 5 | (i as u16);
                f[off..off + 2].copy_from_slice(&px.to_le_bytes());
            }
            all.push(f);
        }
    }
    assert_eq!(all.len(), TOTAL_FRAMES);
    all
}

/// Build a synthetic .zmbc file (header + GopBlocks + footer index) from
/// the supplied source frames. Each GOP of K frames is encoded via
/// `encode_gop_atomic_video`.
fn build_synthetic_zmbc(all_frames: &[Vec<u8>]) -> Vec<u8> {
    use zmbc_core::{
        footer::{IndexEntry, Trailer},
        header::{AudioCodec, Framerate, HeaderFlags, ZmbzHeader},
    };

    let mut buf = Vec::new();

    // ── 1. Header ──
    let header = ZmbzHeader {
        width: W,
        height: H,
        pixel_format: PixelFormat::Rgb565,
        compression: COMPRESSION,
        audio_codec: AudioCodec::None,
        audio_channels: 0,
        audio_sample_rate: 0,
        audio_bits_per_sample: 0,
        framerate: Framerate { num: 60, den: 1 },
        frame_count: TOTAL_FRAMES as u32,
        flags: HeaderFlags::FOOTER_PRESENT,
        display_aspect_ratio: zmbc_core::PAR_SQUARE,
        metadata_size: 0,
    };
    header.write(&mut buf).unwrap();

    // ── 2. GopBlocks ──
    let mut gop_block_sizes: Vec<u32> = Vec::with_capacity(GOP_COUNT);
    for gop_idx in 0..GOP_COUNT {
        let start = gop_idx * K as usize;
        let end = start + K as usize;
        let gop_frames = &all_frames[start..end];
        let refs: Vec<&[u8]> = gop_frames.iter().map(|f| f.as_slice()).collect();

        let mut enc = ZmbzEncoder::new(W, H, PixelFormat::Rgb565, COMPRESSION);
        let video: GopVideoStream = enc
            .encode_gop_atomic_video(&refs, None)
            .expect("encode GOP video");

        let block = GopBlock::with_audio(K, video, GopAudioStream::default(), 8, 8, 0xFF);
        let block_start = buf.len() as u64;
        block.write(&mut buf).unwrap();
        gop_block_sizes.push((buf.len() as u64 - block_start) as u32);
    }

    // ── 3. Stream CRC (over header + all GopBlock bytes, NOT the
    // index entries or trailer — the reader verifies only the span
    // from byte 0 to `index_start`). ──
    let index_start = buf.len() as u64;
    let crc = crc32c::crc32c(&buf[..index_start as usize]);

    // ── 4. Footer index ──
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

/// Decode all frames from a GOP .zmbc file by walking sequentially.
fn decode_all_frames(zmbc: &[u8]) -> Vec<Vec<u8>> {
    let mut reader = SeekableZmbcReader::new(Cursor::new(zmbc)).expect("SeekableZmbcReader open");
    let compression = reader.header().compression;
    let mut decoder = ZmbzDecoder::new_with_pixel_format(W, H, PixelFormat::Rgb565);

    let mut all_rgba: Vec<Vec<u8>> = Vec::new();
    while let Some(block) = reader.next_frame().expect("next_frame") {
        match block {
            zmbc_core::ContainerBlock::Frame(f) => {
                let df = decoder
                    .decode(&f.video_payload, compression)
                    .expect("decode Frame");
                all_rgba.push(df.pixels);
            }
            zmbc_core::ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let decoded = decoder
                    .decode_gop_atomic(
                        &g.video.gop_video_payload,
                        compression,
                        g.video.gop_video_uncompressed,
                        g.video.keyframe_decompressed,
                        n_minus_one,
                    )
                    .expect("decode GOP");
                for df in decoded {
                    all_rgba.push(df.pixels);
                }
            }
            // ContainerBlock is #[non_exhaustive]; future wire layouts
            // would land here. Today only Frame and Gop are defined.
            _ => {}
        }
    }
    all_rgba
}

/// Decode a single frame at `target_frame` via seek_to_frame.
fn decode_frame_at(zmbc: &[u8], target_frame: u64) -> Vec<u8> {
    let mut reader = SeekableZmbcReader::new(Cursor::new(zmbc)).expect("SeekableZmbcReader open");
    let df = reader.seek_to_frame(target_frame).expect("seek_to_frame");
    df.pixels
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[test]
fn multi_gop_sequential_walk_all_frames_correct() {
    let all_frames = build_all_frames();
    let zmbc = build_synthetic_zmbc(&all_frames);

    // Build expected RGBA for each source frame.
    let expected: Vec<Vec<u8>> = all_frames
        .iter()
        .map(|f| raw_to_rgba(f, 16, &[0u8; 768]))
        .collect();

    // Walk all frames sequentially (simulates player's advance loop).
    let decoded = decode_all_frames(&zmbc);

    assert_eq!(
        decoded.len(),
        TOTAL_FRAMES,
        "must decode exactly {} frames",
        TOTAL_FRAMES
    );

    for (i, (rgba, exp)) in decoded.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            rgba, exp,
            "frame {i} must match expected RGBA (sequential decode)"
        );
    }
}

#[test]
fn multi_gop_seek_to_frame_matches_sequential_decode() {
    let all_frames = build_all_frames();
    let zmbc = build_synthetic_zmbc(&all_frames);

    let expected: Vec<Vec<u8>> = all_frames
        .iter()
        .map(|f| raw_to_rgba(f, 16, &[0u8; 768]))
        .collect();

    // Test seek at key positions.
    let seek_targets = [
        0usize,               // first frame (GOP 0, offset 0)
        K as usize,           // first frame of GOP 1
        TOTAL_FRAMES - 1,     // last frame
        1,                    // middle of GOP 0
        (K as usize * 2) + 1, // middle of GOP 2
    ];

    for &target in &seek_targets {
        let seeked = decode_frame_at(&zmbc, target as u64);
        assert_eq!(
            seeked, expected[target],
            "seek_to_frame({target}) must produce same RGBA as sequential decode"
        );
    }
}

#[test]
fn multi_gop_seek_all_frames_match_sequential() {
    // Exhaustive check: seek every frame individually and compare
    // against the sequential walk.
    let all_frames = build_all_frames();
    let zmbc = build_synthetic_zmbc(&all_frames);

    let expected: Vec<Vec<u8>> = all_frames
        .iter()
        .map(|f| raw_to_rgba(f, 16, &[0u8; 768]))
        .collect();

    for (target, exp) in expected.iter().enumerate() {
        let seeked = decode_frame_at(&zmbc, target as u64);
        assert_eq!(seeked, *exp, "seek_to_frame({target}) must match expected");
    }
}

#[test]
fn multi_gop_seek_cross_gop_boundary_returns_correct_frame() {
    // Seek to a frame in a different GOP than the current reader position.
    // The first call to seek_to_frame(0) establishes reader position in GOP 0.
    // A second seek to a frame in GOP 2 should cross the GOP boundary and
    // still return correct pixels.
    let all_frames = build_all_frames();
    let zmbc = build_synthetic_zmbc(&all_frames);

    let expected: Vec<Vec<u8>> = all_frames
        .iter()
        .map(|f| raw_to_rgba(f, 16, &[0u8; 768]))
        .collect();

    let mut reader = SeekableZmbcReader::new(Cursor::new(&zmbc)).expect("SeekableZmbcReader open");

    // Seek to frame 0 (GOP 0).
    let f0 = reader.seek_to_frame(0).expect("seek 0").pixels;
    assert_eq!(f0, expected[0], "frame 0 must match");

    // Seek to frame 4 (GOP 1, offset 1) — crosses GOP boundary.
    let f4 = reader.seek_to_frame(4).expect("seek 4").pixels;
    assert_eq!(f4, expected[4], "frame 4 must match after cross-GOP seek");

    // Seek to frame 7 (GOP 2, offset 1) — crosses another boundary.
    let f7 = reader.seek_to_frame(7).expect("seek 7").pixels;
    assert_eq!(f7, expected[7], "frame 7 must match after cross-GOP seek");
}
