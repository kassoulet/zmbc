#![allow(clippy::doc_lazy_continuation)]
//! Conformance vectors (O.6 / E1 / §2.3) — golden `.zmbc` files per pixel
//! format + seek case, each with expected RGBA, so an independent
//! implementation can be validated against the wire format.
//!
//! # Structure
//!
//! - `generate_conformance_vectors` (`#[ignore]`-gated) — produces the
//!   golden `.zmbc` and `.rgba` files in `tests/vectors/`. Run
//!   explicitly to regenerate after a format change.
//! - `validate_all_golden_vectors_headless` — reads each committed golden
//!   file and asserts byte-exact match against the committed `.rgba`.
//! - `validate_seek_golden_vector` — reads the seek vector and validates
//!   random-access at 5 frame positions.
//!
//! # Design
//!
//! Every vector is produced in-process using `ZmbzEncoder` directly (no
//! ffmpeg, no CLI subprocess). Pixel data is deterministic: a per-pixel
//! gradient derived from (x, y, frame_idx) so every frame content is
//! unique and reproducible. The expected RGBA is computed via
//! `raw_to_rgba` on the exact same source data — decoding an encoder's
//! output must produce byte-identical RGBA.
//!
//! Run:
//! ```text
//! # Regenerate vectors after a format change:
//! cargo test -p zmbc-core --test conformance_vectors \
//!   generate_conformance_vectors -- --ignored --nocapture
//!
//! # Validate the committed files:
//! cargo test -p zmbc-core --test conformance_vectors
//! ```

use std::io::Cursor;
use std::path::Path;

use crc32c::crc32c_append;
use zmbc_core::container_block::ContainerBlock;
use zmbc_core::{write_chunk, INDEX_ENTRY_SIZE_AT_START, ZIDX_AT_START_COUNT_SIZE};
use zmbc_core::{
    AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock, HeaderFlags, PixelFormat,
    SeekableZmbcReader, ZmbcHeader, ZmbzDecoder, ZmbzEncoder, PAR_SQUARE,
};

// ── Format descriptors ────────────────────────────────────────────────────

/// Describes one conformance vector — pixel format, dimensions, frame count,
/// and whether it needs a palette (pal8).
struct VectorFormat {
    /// File stem (without extensions).
    stem: &'static str,
    /// The pixel format for this vector.
    pixel_format: PixelFormat,
    width: u16,
    height: u16,
    /// Number of frames per vector (1 keyframe + N-1 deltas).
    frames: u16,
    /// Frames per GOP — if < frames, produces multiple GOPs.
    frames_per_gop: u16,
}

/// All single-GOP format vectors (5 pixel formats × 3 frames each).
const FORMAT_VECTORS: &[VectorFormat] = &[
    VectorFormat {
        stem: "pal8_16x16_3f",
        pixel_format: PixelFormat::Pal8,
        width: 16,
        height: 16,
        frames: 3,
        frames_per_gop: 3,
    },
    VectorFormat {
        stem: "rgb555_16x16_3f",
        pixel_format: PixelFormat::Rgb555,
        width: 16,
        height: 16,
        frames: 3,
        frames_per_gop: 3,
    },
    VectorFormat {
        stem: "rgb565_16x16_3f",
        pixel_format: PixelFormat::Rgb565,
        width: 16,
        height: 16,
        frames: 3,
        frames_per_gop: 3,
    },
    VectorFormat {
        stem: "rgb888_16x16_3f",
        pixel_format: PixelFormat::Rgb888,
        width: 16,
        height: 16,
        frames: 3,
        frames_per_gop: 3,
    },
    VectorFormat {
        stem: "xrgb8888_16x16_3f",
        pixel_format: PixelFormat::Xrgb8888,
        width: 16,
        height: 16,
        frames: 3,
        frames_per_gop: 3,
    },
];

/// Seek vector: RGB565, 16×16, 5 GOPs of 4 frames = 20 total frames.
const SEEK_VECTOR: VectorFormat = VectorFormat {
    stem: "seek_16x16_5g4f",
    pixel_format: PixelFormat::Rgb565,
    width: 16,
    height: 16,
    frames: 20,
    frames_per_gop: 4,
};

/// Seek targets to validate: frame index → file suffix.
const SEEK_TARGETS: &[(u32, &str)] = &[(0, "f0"), (5, "f5"), (10, "f10"), (15, "f15"), (19, "f19")];

// ── Paths ─────────────────────────────────────────────────────────────────

/// `zmbc-core/tests/vectors/` relative to CARGO_MANIFEST_DIR.
fn vectors_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("vectors")
}

// ── Deterministic pixel generators ───────────────────────────────────────

/// Generate a deterministic frame of raw pixels (in source BPP) for the
/// given format. Each pixel gets a unique value derived from (x, y, frame_idx),
/// so the encoder produces non-trivial keyframes and deltas.
fn make_pixel_frame(fmt: &VectorFormat, frame_idx: u8) -> Vec<u8> {
    let w = fmt.width as usize;
    let h = fmt.height as usize;
    let n = w * h;
    let fi = frame_idx as usize;

    match fmt.pixel_format {
        PixelFormat::Pal8 => {
            // Pal8: 1 byte per pixel. Each pixel gets a gradient value.
            // The palette maps index i to (i, i, i) — pure grayscale.
            (0..n)
                .map(|i| {
                    let px = (i + fi * 37) % 256;
                    px as u8
                })
                .collect()
        }
        PixelFormat::Rgb555 | PixelFormat::Rgb565 => {
            let bpp = fmt.pixel_format.bpp_bytes();
            let mut out = Vec::with_capacity(n * bpp);
            for i in 0..n {
                let x = i % w;
                let y = i / w;
                // Pack RGB values that exercise both channels.
                let r = ((x + fi) & 0x1F) as u16;
                let g = ((y * 3 + fi) & 0x1F) as u16;
                let b = ((x.wrapping_add(y) + fi * 7) & 0x1F) as u16;
                let px = if fmt.pixel_format == PixelFormat::Rgb565 {
                    // RGB565: G gets 6 bits
                    let g6 = ((y * 3 + fi) & 0x3F) as u16;
                    (r << 11) | (g6 << 5) | b
                } else {
                    // RGB555: G gets 5 bits
                    (r << 10) | (g << 5) | b
                };
                out.extend_from_slice(&px.to_le_bytes());
            }
            out
        }
        PixelFormat::Rgb888 => {
            // RGB888: BGR byte order on disk. Keyframe body is planar
            // (R,G,B planes in `encode_keyframe`), but the raw pixel
            // buffer passed to the encoder is interleaved [B,G,R].
            let mut out = Vec::with_capacity(n * 3);
            for i in 0..n {
                let x = i % w;
                let y = i / w;
                let r = (x * 3 + fi) as u8;
                let g = (y * 7 + fi) as u8;
                let b = ((x.wrapping_mul(y) + fi * 11) & 0xFF) as u8;
                out.push(b); // B
                out.push(g); // G
                out.push(r); // R
            }
            out
        }
        PixelFormat::Xrgb8888 => {
            // XRGB8888: BGRA byte order on disk. X channel (byte 3) is 0.
            let mut out = Vec::with_capacity(n * 4);
            for i in 0..n {
                let x = i % w;
                let y = i / w;
                let r = (x * 3 + fi) as u8;
                let g = (y * 7 + fi) as u8;
                let b = ((x.wrapping_mul(y) + fi * 11) & 0xFF) as u8;
                out.push(b); // B
                out.push(g); // G
                out.push(r); // R
                out.push(0); // X
            }
            out
        }
    }
}

/// Build a grayscale palette for pal8: index i → RGB(i, i, i).
fn build_pal8_palette() -> [u8; 768] {
    let mut pal = [0u8; 768];
    for i in 0u8..=255 {
        let off = i as usize * 3;
        pal[off] = i;
        pal[off + 1] = i;
        pal[off + 2] = i;
    }
    pal
}

// ── In-process .zmbc builder ─────────────────────────────────────────────

/// Build a complete `.zmbc` byte buffer for the given vector format and
/// frame data. Includes header, GOP blocks, footer index, and trailer.
///
/// `all_frames` is the full sequence of raw pixel frames (one per vector frame).
/// They are grouped into GOPs of `fmt.frames_per_gop` each.
///
/// Returns `(zmbc_bytes, per_gop_sizes)`.
fn build_zmbc_vector(fmt: &VectorFormat, all_frames: &[Vec<u8>]) -> (Vec<u8>, Vec<u32>) {
    let compression = CompressionType::Zlib;
    let frame_count = all_frames.len() as u32;
    let num_gops = frame_count.div_ceil(fmt.frames_per_gop as u32) as usize;

    // Header.
    let palette = if fmt.pixel_format == PixelFormat::Pal8 {
        Some(build_pal8_palette())
    } else {
        None
    };
    let header = ZmbcHeader {
        width: fmt.width,
        height: fmt.height,
        pixel_format: fmt.pixel_format,
        compression,
        audio_codec: AudioCodec::None,
        audio_channels: 0,
        audio_sample_rate: 0,
        framerate: Framerate { num: 60, den: 1 },
        frame_count,
        flags: HeaderFlags::EMPTY,
        audio_bits_per_sample: 0,
        display_aspect_ratio: PAR_SQUARE,
        gop_count: num_gops as u32,
    };

    // ── 1. Encode GOP blocks (sizes needed before the ZIDX is written) ──
    let mut gop_bytes: Vec<Vec<u8>> = Vec::with_capacity(num_gops);
    let mut gop_chunk_sizes: Vec<u32> = Vec::with_capacity(num_gops);
    let mut gop_frame_counts: Vec<u8> = Vec::with_capacity(num_gops);
    for gop_idx in 0..num_gops {
        let start = gop_idx * fmt.frames_per_gop as usize;
        let end = (start + fmt.frames_per_gop as usize).min(all_frames.len());
        let gop_frames = &all_frames[start..end];

        let mut enc = ZmbzEncoder::new(fmt.width, fmt.height, fmt.pixel_format, compression);
        let frame_refs: Vec<&[u8]> = gop_frames.iter().map(|v| v.as_slice()).collect();
        let video_stream = enc
            .encode_gop_atomic_video(&frame_refs, palette.as_ref())
            .expect("encode_gop_atomic_video");

        let block = GopBlock::with_audio(
            gop_frames.len() as u16,
            video_stream,
            GopAudioStream::default(),
            fmt.width,
            fmt.height,
            0xFF,
        );

        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).expect("GopBlock::write");
        gop_chunk_sizes.push((zmbc_core::chunk::CHUNK_HEADER_SIZE + block_bytes.len()) as u32);
        gop_frame_counts.push(gop_frames.len().min(u8::MAX as usize) as u8);
        gop_bytes.push(block_bytes);
    }

    // ── 2. ZMBC header chunk ──
    let mut buf = Vec::new();
    let mut header_bytes = Vec::new();
    header.write(&mut header_bytes).expect("write header");
    write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).expect("write ZMBC chunk");

    // ── 3. ZIDX at start: u32 count + 5-byte entries ──
    let mut zidx_content =
        Vec::with_capacity(ZIDX_AT_START_COUNT_SIZE + num_gops * INDEX_ENTRY_SIZE_AT_START);
    zidx_content.extend_from_slice(&(num_gops as u32).to_le_bytes());
    for (chunk_size, frame_count) in gop_chunk_sizes.iter().zip(gop_frame_counts.iter()) {
        zidx_content.extend_from_slice(&chunk_size.to_le_bytes());
        zidx_content.push(*frame_count);
    }
    write_chunk(&mut buf, b"ZIDX", &zidx_content).expect("write ZIDX chunk");

    // ── 4. GopBlock chunks ──
    for block_bytes in &gop_bytes {
        write_chunk(&mut buf, b"GOP\0", block_bytes).expect("write GOP chunk");
    }

    (buf, gop_chunk_sizes)
}

/// Compute the expected RGBA for a frame at index `frame_idx` within
/// `all_frames`, using `raw_to_rgba` and the format's palette if applicable.
fn expected_rgba(fmt: &VectorFormat, all_frames: &[Vec<u8>], frame_idx: usize) -> Vec<u8> {
    let palette = if fmt.pixel_format == PixelFormat::Pal8 {
        build_pal8_palette()
    } else {
        [0u8; 768]
    };
    let bpp = fmt.pixel_format.bpp();
    zmbc_core::raw_to_rgba(&all_frames[frame_idx], bpp, &palette)
}

// ── Write golden files to disk ────────────────────────────────────────────

/// Generate all golden `.zmbc` + `.rgba` files for the format vectors and
/// the seek vector. Called by the `#[ignore]` generator test.
fn write_all_vectors(vectors_dir: &Path) {
    // Format vectors (one GOP, validate frame 0).
    for fmt in FORMAT_VECTORS {
        let all_frames: Vec<Vec<u8>> = (0..fmt.frames as u8)
            .map(|fi| make_pixel_frame(fmt, fi))
            .collect();

        let (zmbc_bytes, _gop_sizes) = build_zmbc_vector(fmt, &all_frames);

        // Write .zmbc
        let zmbc_path = vectors_dir.join(format!("{}.zmbc", fmt.stem));
        std::fs::write(&zmbc_path, &zmbc_bytes)
            .unwrap_or_else(|e| panic!("write {}: {e}", zmbc_path.display()));

        // Write frame 0 RGBA
        let rgba = expected_rgba(fmt, &all_frames, 0);
        let rgba_path = vectors_dir.join(format!("{}_f0.rgba", fmt.stem));
        std::fs::write(&rgba_path, &rgba)
            .unwrap_or_else(|e| panic!("write {}: {e}", rgba_path.display()));

        eprintln!(
            "[vectors] wrote {} ({} B) + f0.rgba ({} B)",
            zmbc_path.display(),
            zmbc_bytes.len(),
            rgba.len(),
        );
    }

    // Seek vector (5 GOPs × 4 frames, validate at 5 seek targets).
    let seek = &SEEK_VECTOR;
    let all_frames: Vec<Vec<u8>> = (0..seek.frames as u8)
        .map(|fi| make_pixel_frame(seek, fi))
        .collect();

    let (zmbc_bytes, _gop_sizes) = build_zmbc_vector(seek, &all_frames);

    // Write .zmbc
    let zmbc_path = vectors_dir.join(format!("{}.zmbc", seek.stem));
    std::fs::write(&zmbc_path, &zmbc_bytes)
        .unwrap_or_else(|e| panic!("write {}: {e}", zmbc_path.display()));

    // Write RGBA for each seek target
    for &(frame_idx, suffix) in SEEK_TARGETS {
        let rgba = expected_rgba(seek, &all_frames, frame_idx as usize);
        let rgba_path = vectors_dir.join(format!("{}_{}.rgba", seek.stem, suffix));
        std::fs::write(&rgba_path, &rgba)
            .unwrap_or_else(|e| panic!("write {}: {e}", rgba_path.display()));
    }

    eprintln!(
        "[vectors] wrote {} ({} B) + {} RGBA targets for seek validation",
        zmbc_path.display(),
        zmbc_bytes.len(),
        SEEK_TARGETS.len(),
    );
}

// ── Golden-file validation ────────────────────────────────────────────────

/// Decode frame 0 from a `.zmbc` buffer and return the RGBA bytes.
fn decode_frame0_from_zmbc(fmt: &VectorFormat, zmbc_bytes: &[u8]) -> Vec<u8> {
    // Clone header before mutably borrowing reader.
    let mut reader = SeekableZmbcReader::new(Cursor::new(zmbc_bytes)).expect("parse .zmbc header");
    let h = reader.header().clone();
    assert_eq!(h.width, fmt.width, "width mismatch");
    assert_eq!(h.height, fmt.height, "height mismatch");
    assert_eq!(h.pixel_format, fmt.pixel_format, "pixel_format mismatch");
    assert_eq!(h.frame_count, fmt.frames as u32, "frame_count mismatch");
    let expected_gops = (fmt.frames as u32).div_ceil(fmt.frames_per_gop as u32);
    assert_eq!(h.gop_count, expected_gops, "gop_count mismatch");

    // whole-stream CRC was removed in favor of per-block (chunk)
    // CRCs. The SeekableZmbcReader constructor still verifies integrity
    // via whatever mechanism is present (chunk CRCs or flat trailer).

    // Read first block.
    let block = reader
        .next_frame()
        .expect("next_frame")
        .expect("frame 0 present");

    let ContainerBlock::Gop(gb) = &block;
    let mut decoder = ZmbzDecoder::new_with_pixel_format(fmt.width, fmt.height, fmt.pixel_format);

    let n_minus_one = (gb.frame_count as u32).saturating_sub(1);
    let frames = decoder
        .decode_gop_atomic(
            &gb.video.gop_video_payload,
            h.compression,
            gb.video.gop_video_uncompressed,
            gb.video.keyframe_decompressed,
            n_minus_one,
        )
        .expect("decode GopBlock");
    frames[0].pixels.clone()
}

/// Decode a specific frame by seeking via `SeekableZmbcReader::seek_to_frame`.
/// This API already decodes and returns the frame's RGBA directly.
fn seek_and_decode_frame(_fmt: &VectorFormat, zmbc_bytes: &[u8], target_frame: u32) -> Vec<u8> {
    let mut reader = SeekableZmbcReader::new(Cursor::new(zmbc_bytes)).expect("parse .zmbc header");
    let frame = reader
        .seek_to_frame(target_frame as u64)
        .unwrap_or_else(|_| panic!("seek_to_frame({target_frame})"));
    frame.pixels
}

/// Validate a single golden vector: read .zmbc + .rgba, assert byte-exact match.
fn validate_format_vector(fmt: &VectorFormat, vectors_dir: &Path) {
    let zmbc_path = vectors_dir.join(format!("{}.zmbc", fmt.stem));
    let rgba_path = vectors_dir.join(format!("{}_f0.rgba", fmt.stem));

    assert!(
        zmbc_path.exists(),
        "missing {zmbc} — regenerate with `generate_conformance_vectors`",
        zmbc = zmbc_path.display()
    );
    assert!(
        rgba_path.exists(),
        "missing {rgba} — regenerate with `generate_conformance_vectors`",
        rgba = rgba_path.display()
    );

    let zmbc_bytes =
        std::fs::read(&zmbc_path).unwrap_or_else(|e| panic!("read {}: {e}", zmbc_path.display()));
    let expected_rgba =
        std::fs::read(&rgba_path).unwrap_or_else(|e| panic!("read {}: {e}", rgba_path.display()));

    let decoded_rgba = decode_frame0_from_zmbc(fmt, &zmbc_bytes);

    let expected_len = fmt.width as usize * fmt.height as usize * 4;
    assert_eq!(
        expected_rgba.len(),
        expected_len,
        "expected RGBA file size for {stem}",
        stem = fmt.stem
    );
    assert_eq!(
        decoded_rgba.len(),
        expected_len,
        "decoded RGBA size for {stem}",
        stem = fmt.stem
    );

    if decoded_rgba != expected_rgba {
        // Find first differing byte.
        let first_diff = decoded_rgba
            .iter()
            .zip(expected_rgba.iter())
            .position(|(a, b)| a != b)
            .unwrap_or(0);
        panic!(
            "{stem}: decoded RGBA does not match golden! First differing byte at {first_diff}. \
             Decoded CRC=0x{dec_crc:08x}, Golden CRC=0x{gold_crc:08x}. \
             Regenerate with `generate_conformance_vectors`.",
            stem = fmt.stem,
            first_diff = first_diff,
            dec_crc = crc32c::crc32c(&decoded_rgba),
            gold_crc = crc32c::crc32c(&expected_rgba),
        );
    }

    eprintln!(
        "[vectors] OK: {stem} — frame 0 RGBA matches golden ({} B, CRC=0x{crc:08x})",
        expected_rgba.len(),
        stem = fmt.stem,
        crc = crc32c::crc32c(&decoded_rgba),
    );
}

/// Validate the seek vector at all 5 seek targets.
fn validate_seek_vector(vectors_dir: &Path) {
    let seek = &SEEK_VECTOR;
    let zmbc_path = vectors_dir.join(format!("{}.zmbc", seek.stem));
    assert!(
        zmbc_path.exists(),
        "missing {zmbc}",
        zmbc = zmbc_path.display()
    );

    let zmbc_bytes =
        std::fs::read(&zmbc_path).unwrap_or_else(|e| panic!("read {}: {e}", zmbc_path.display()));

    // First, validate frame 0 directly (same as format vectors).
    let frame0_rgba_path = vectors_dir.join(format!("{}_f0.rgba", seek.stem));
    let expected_f0 = std::fs::read(&frame0_rgba_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", frame0_rgba_path.display()));
    let decoded_f0 = decode_frame0_from_zmbc(seek, &zmbc_bytes);
    assert_eq!(
        decoded_f0, expected_f0,
        "seek vector frame 0 mismatch (pre-seek path)"
    );

    // Now validate each seek target.
    for &(frame_idx, suffix) in SEEK_TARGETS {
        if frame_idx == 0 {
            continue; // already validated above
        }
        let rgba_path = vectors_dir.join(format!("{}_{}.rgba", seek.stem, suffix));
        let expected = std::fs::read(&rgba_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", rgba_path.display()));

        let decoded = seek_and_decode_frame(seek, &zmbc_bytes, frame_idx);

        if decoded != expected {
            let first_diff = decoded
                .iter()
                .zip(expected.iter())
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            panic!(
                "seek {stem} frame {frame_idx}: decoded RGBA does not match golden at byte {first_diff}! \
                 Decoded CRC=0x{dec_crc:08x}, Golden CRC=0x{gold_crc:08x}.",
                stem = seek.stem,
                first_diff = first_diff,
                dec_crc = crc32c::crc32c(&decoded),
                gold_crc = crc32c::crc32c(&expected),
            );
        }

        eprintln!(
            "[vectors] OK: {stem} seek frame#{idx} — RGBA matches golden (CRC=0x{crc:08x})",
            stem = seek.stem,
            idx = frame_idx,
            crc = crc32c::crc32c(&decoded),
        );
    }
}

// ── Generator test (ignored by default) ────────────────────────────────────

/// Regenerate all golden conformance vectors. Run explicitly with --ignored
/// after any intentional format change or codec bugfix that alters output.
#[test]
#[ignore = "run explicitly to regenerate golden conformance vectors in tests/vectors/"]
fn generate_conformance_vectors() {
    let dir = vectors_dir();
    if !dir.exists() {
        std::fs::create_dir_all(&dir).expect("create vectors dir");
    }
    write_all_vectors(&dir);
    eprintln!(
        "[vectors] All conformance vectors written to {}",
        dir.display()
    );
}

// ── Validation tests (run by default) ──────────────────────────────────────

/// Validate every single-GOP format vector (pal8, rgb555, rgb565, rgb888,
/// xrgb8888). Each is checked for header correctness + frame 0 RGBA match.
#[test]
fn validate_all_golden_vectors_headless() {
    let dir = vectors_dir();
    if !dir.exists() {
        panic!(
            "vectors directory not found at {}. \
             Run `generate_conformance_vectors` (--ignored) first.",
            dir.display()
        );
    }

    // Check that at least the first vector file exists (quick smoke test
    // before iterating).
    let first = &FORMAT_VECTORS[0];
    let first_path = dir.join(format!("{}.zmbc", first.stem));
    if !first_path.exists() {
        panic!(
            "missing {} — run `cargo test -p zmbc-core --test conformance_vectors \
             generate_conformance_vectors -- --ignored --nocapture` to regenerate",
            first_path.display()
        );
    }

    for fmt in FORMAT_VECTORS {
        validate_format_vector(fmt, &dir);
    }
}

/// Validate the seek vector at all 5 seek targets.
#[test]
fn validate_seek_golden_vector() {
    let dir = vectors_dir();
    if !dir.exists() {
        panic!("vectors directory not found at {}", dir.display());
    }

    let seek_path = dir.join(format!("{}.zmbc", SEEK_VECTOR.stem));
    if !seek_path.exists() {
        panic!(
            "missing {} — run `cargo test -p zmbc-core --test conformance_vectors \
             generate_conformance_vectors -- --ignored --nocapture` to regenerate",
            seek_path.display()
        );
    }

    validate_seek_vector(&dir);
}
