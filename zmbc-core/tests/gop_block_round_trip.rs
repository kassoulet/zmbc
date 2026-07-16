#![allow(clippy::doc_lazy_continuation)]
//! End-to-end GopBlock round-trip test — O.9b MEDIUM #3 from.
//!
//! Exercises the full pipeline on synthetic data:
//! 1. `ZmbzEncoder::encode_gop_atomic_video` — produce `GopVideoStream`
//! 2. Build a synthetic `GopAudioStream` with stand-in audio bytes
//! 3. `GopBlock::with_audio` — combine + compute GOP CRC-32C
//! 4. `GopBlock::write` — serialise to wire bytes
//! 5. `read_gop_block` — deserialise + verify CRC-32C
//! 6. `ZmbzDecoder::decode_gop_atomic` — decode K frames
//! 7. Assert pixel-exact RGBA match against `raw_to_rgba` of source
//! 8. Assert audio payload byte-exact round-trip
//!
//! Run:
//! ```text
//! cargo test -p zmbc-core --test gop_block_round_trip
//! ```

use std::io::Cursor;
use zmbc_core::{
    raw_to_rgba, read_gop_block, CompressionType, GopAudioStream, GopBlock, PixelFormat,
    ZmbzDecoder, ZmbzEncoder,
};

// ── Helpers ───────────────────────────────────────────────────────────────

/// Build K=3 deterministic RGB565 frames: gradient f0, one-pixel-mutated
/// f1 and f2. Same pattern as `zmbc-core/src/gop_block.rs::tests`.
fn build_k3_rgb565_frames(w: u16, h: u16) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let make_pixel = |i: usize| -> u16 { ((i as u16) & 0x1F) << 11 };
    let n = w as usize * h as usize;
    let mut f0 = vec![0u8; n * 2];
    for i in 0..n {
        let px = make_pixel(i);
        f0[i * 2..i * 2 + 2].copy_from_slice(&px.to_le_bytes());
    }
    let mut f1 = f0.clone();
    // Mutate pixel (0,0) — green (R=0, G=1, B=0 in RGB565).
    f1[0..2].copy_from_slice(&0x0020u16.to_le_bytes());
    let mut f2 = f1.clone();
    // Mutate pixel (1,0) — R=2.
    f2[2..4].copy_from_slice(&(2u16 << 11).to_le_bytes());
    (f0, f1, f2)
}

/// Build the expected RGBA for each source RGB565 frame.
fn expected_rgba_set(frames: &[&[u8]]) -> Vec<Vec<u8>> {
    frames
        .iter()
        .map(|f| raw_to_rgba(f, 16, &[0u8; 768]))
        .collect()
}

/// Build synthetic audio: deterministic stand-in FLAC-like bytes.
/// The core library has no FLAC dependency, so we validate the
/// byte-exact round-trip of opaque audio data through the GopBlock
/// wire format. Real FLAC encode/decode lives in zmbc-encoder.
fn build_synthetic_audio() -> Vec<u8> {
    // Stand-in: 32 bytes of synthetic "FLAC" data with a fake fLaC header.
    let mut audio = Vec::with_capacity(42);
    audio.extend_from_slice(b"fLaC");
    audio.extend_from_slice(&[0x80, 0x00, 0x00, 0x22]); // STREAMINFO block header
                                                        // 34 bytes of STREAMINFO body (fake — minimum viable for a reader
                                                        // that only cares about byte-exact round-trip).
    audio.extend(std::iter::repeat_n(0x00u8, 34));
    assert_eq!(audio.len(), 42, "synthetic FLAC header is 42 bytes");
    audio
}

// ── Test: video pixel-exact round-trip ───────────────────────────────────

#[test]
fn gop_block_video_pixel_exact_round_trip_rgb565() {
    let (w, h) = (8u16, 8u16);
    let (f0, f1, f2) = build_k3_rgb565_frames(w, h);
    let expected = expected_rgba_set(&[&f0, &f1, &f2]);

    // 1. Encode GOP video via encoder.
    let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
    let frames: [&[u8]; 3] = [&f0, &f1, &f2];
    let video_stream = enc
        .encode_gop_atomic_video(&frames, None)
        .expect("encode_gop_atomic_video should succeed on K=3 RGB565");

    // 2. Build GopBlock with empty audio.
    let block = GopBlock::with_audio(
        3,
        video_stream.clone(),
        GopAudioStream::default(),
        8,
        8,
        0xFF,
    );

    // 3. Serialise to wire bytes.
    let mut wire = Vec::new();
    block
        .write(&mut wire)
        .expect("GopBlock::write should succeed");
    assert_eq!(wire.len(), block.on_wire_len());

    // 4. Read back via read_gop_block (verifies CRC-32C internally).
    let parsed = read_gop_block(Cursor::new(&wire), 0, false)
        .expect("read_gop_block should succeed")
        .expect("should return Some, not None");
    assert_eq!(parsed, block, "parsed block must equal original");
    assert!(parsed.is_keyframe());
    assert_eq!(parsed.frame_count, 3);

    // 5. Decode GOP video via ZmbzDecoder::decode_gop_atomic.
    let mut dec = ZmbzDecoder::new(w, h, 16);
    let decoded = dec
        .decode_gop_atomic(
            &parsed.video.gop_video_payload,
            CompressionType::Zlib,
            parsed.video.gop_video_uncompressed,
            parsed.video.keyframe_decompressed,
            parsed.frame_count as u32 - 1,
        )
        .expect("decode_gop_atomic should succeed");

    assert_eq!(decoded.len(), 3, "K=3 GOP must yield 3 decoded frames");

    // 6. Assert pixel-exact RGBA for all 3 frames.
    for (i, df) in decoded.iter().enumerate() {
        assert_eq!(
            df.pixels, expected[i],
            "frame {i} RGBA must pixel-exactly match raw_to_rgba of source RGB565"
        );
        assert_eq!(df.width, w);
        assert_eq!(df.height, h);
    }
}

// ── Test: audio byte-exact round-trip ────────────────────────────────────

#[test]
fn gop_block_audio_byte_exact_round_trip() {
    let (w, h) = (8u16, 8u16);
    let (f0, f1, f2) = build_k3_rgb565_frames(w, h);

    let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
    let video_stream = enc
        .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
        .expect("encode_gop_atomic_video should succeed");

    // Synthetic audio: stand-in FLAC-like bytes.
    let audio_payload = build_synthetic_audio();
    let audio = GopAudioStream {
        gop_audio_compressed: audio_payload.len() as u32,
        gop_audio_uncompressed: 0,
        gop_audio_payload: audio_payload.clone(),
    };

    let block = GopBlock::with_audio(3, video_stream, audio, 8, 8, 0xFF);

    // Serialise → deserialise.
    let mut wire = Vec::new();
    block
        .write(&mut wire)
        .expect("GopBlock::write should succeed");

    let parsed = read_gop_block(Cursor::new(&wire), 0, false)
        .expect("read_gop_block should succeed")
        .expect("should return Some");

    assert_eq!(parsed, block, "full GopBlock must round-trip byte-exact");
    assert_eq!(
        parsed.audio.gop_audio_payload, audio_payload,
        "audio payload must be byte-exact after round-trip"
    );
    assert_eq!(
        parsed.audio.gop_audio_compressed,
        audio_payload.len() as u32
    );
}

// ── Test: CRC-32C verification on read-back ──────────────────────────────

#[test]
fn gop_block_crc_mismatch_surfaces_as_error_in_round_trip() {
    let (w, h) = (8u16, 8u16);
    let (f0, f1, f2) = build_k3_rgb565_frames(w, h);

    let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
    let video_stream = enc
        .encode_gop_atomic_video(&[&f0, &f1, &f2], None)
        .expect("encode_gop_atomic_video should succeed");

    let block = GopBlock::with_audio(3, video_stream, GopAudioStream::default(), 8, 8, 0xFF);

    let mut wire = Vec::new();
    block.write(&mut wire).expect("write");

    // Corrupt byte 7 of the on-disk gop_video_payload (after the
    // 32-byte lead-in). The CRC-32C was computed over the original
    // bytes — post-write mutation forces read_gop_block to detect it.
    wire[32 + 7] ^= 0xFF;

    let result = read_gop_block(Cursor::new(&wire), 0, false);
    assert!(
        matches!(
            result,
            Err(zmbc_core::ZmbzError::GopChecksumMismatch { .. })
        ),
        "corrupted wire must surface GopChecksumMismatch, got {result:?}"
    );
}

// ── Test: double-length GOP (K=6) with larger frame set ──────────────────

#[test]
fn gop_block_k6_video_pixel_exact_round_trip_rgb565() {
    let (w, h) = (16u16, 16u16);
    let n = w as usize * h as usize;

    // Build 6 frames: gradient base, then 5 single-pixel mutations.
    let mut frames: Vec<Vec<u8>> = Vec::with_capacity(6);
    let mut base = vec![0u8; n * 2];
    for i in 0..n {
        let px: u16 = ((i as u16) & 0x1F) << 11;
        base[i * 2..i * 2 + 2].copy_from_slice(&px.to_le_bytes());
    }
    frames.push(base.clone());
    for fi in 1..6 {
        let mut mutated = frames[fi - 1].clone();
        // Mutate pixel at position (fi, 0).
        let off = fi * 2;
        if off + 1 < mutated.len() {
            let r = fi as u16 & 0x1F;
            let px: u16 = (r << 11) | 0x0020;
            mutated[off..off + 2].copy_from_slice(&px.to_le_bytes());
        }
        frames.push(mutated);
    }
    assert_eq!(frames.len(), 6);

    let expected = expected_rgba_set(&frames.iter().map(|v| v.as_slice()).collect::<Vec<_>>());

    let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
    let frame_refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
    let video_stream = enc
        .encode_gop_atomic_video(&frame_refs, None)
        .expect("encode_gop_atomic_video should succeed on K=6 RGB565");

    let block = GopBlock::with_audio(6, video_stream, GopAudioStream::default(), 8, 8, 0xFF);

    // Round-trip through wire.
    let mut wire = Vec::new();
    block.write(&mut wire).expect("write");
    let parsed = read_gop_block(Cursor::new(&wire), 0, false)
        .expect("read")
        .expect("Some");
    assert_eq!(parsed, block);

    // Decode.
    let mut dec = ZmbzDecoder::new(w, h, 16);
    let decoded = dec
        .decode_gop_atomic(
            &parsed.video.gop_video_payload,
            CompressionType::Zlib,
            parsed.video.gop_video_uncompressed,
            parsed.video.keyframe_decompressed,
            parsed.frame_count as u32 - 1,
        )
        .expect("decode_gop_atomic should succeed");

    assert_eq!(decoded.len(), 6, "K=6 GOP must yield 6 decoded frames");
    for (i, df) in decoded.iter().enumerate() {
        assert_eq!(
            df.pixels, expected[i],
            "frame {i} RGBA must pixel-exactly match raw_to_rgba of source"
        );
    }
}
