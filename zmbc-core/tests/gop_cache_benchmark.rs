//! GOP cache benchmark — measures decode performance with vs without the
//! GOP cache fix introduced in `884acf1`.
//!
//! **Without cache (old behavior):** each advance through a GOP decodes ALL
//! K frames via `decode_gop_atomic`, then discards K−1 of them. Total work
//! for advancing through one GOP = K × `decode_gop_atomic(K)` = O(K²).
//!
//! **With cache (new behavior):** first advance decodes all K frames and
//! caches them as RGBA pixel buffers. Subsequent K−1 advances clone a
//! single RGBA buffer from the cache (O(1) memcpy). Total work =
//! `decode_gop_atomic(K)` + (K−1) × `clone_pixels`.
//!
//! Run:
//! ```text
//! cargo test -p zmbc-core --test gop_cache_benchmark --release -- --ignored --nocapture
//! ```

#![allow(clippy::doc_lazy_continuation)]

use std::time::Instant;

use zmbc_core::{CompressionType, DecodedFrame, PixelFormat, ZmbzDecoder, ZmbzEncoder};

// ── Config ────────────────────────────────────────────────────────────────

/// GOP sizes to test (small, medium, default, large).
const GOP_SIZES: &[u16] = &[10, 100, 500, 600];

/// Resolutions to test (each is width, height, label).
const RESOLUTIONS: &[(u16, u16, &str)] = &[
    (64, 64, "64×64"),
    (320, 240, "320×240"),
    (384, 272, "384×272"),
];

/// Compression types to test.
const COMPRESSION_TYPES: &[CompressionType] = &[CompressionType::Zlib, CompressionType::Zstd];

// ── Helpers ───────────────────────────────────────────────────────────────

/// Build a gradient RGB565 frame with deterministic pixel values.
fn gradient_rgb565(w: u16, h: u16, seed: u8) -> Vec<u8> {
    let n = w as usize * h as usize;
    let mut raw = Vec::with_capacity(n * 2);
    for i in 0..n {
        let r = ((i + seed as usize) & 0x1F) as u16;
        let g = ((i.wrapping_mul(7)) & 0x3F) as u16;
        let b = ((i ^ seed as usize) & 0x1F) as u16;
        let px: u16 = (r << 11) | (g << 5) | b;
        raw.extend_from_slice(&px.to_le_bytes());
    }
    raw
}

/// Build K deterministic RGB565 frames. Each frame is a gradient shifted
/// by the frame index so frames differ (forcing delta encoding).
fn build_k_frames(w: u16, h: u16, k: u16) -> Vec<Vec<u8>> {
    (0..k).map(|i| gradient_rgb565(w, h, i as u8)).collect()
}

/// Encode K frames into a single GOP video stream using the encoder.
fn encode_gop(
    frames: &[Vec<u8>],
    w: u16,
    h: u16,
    compression: CompressionType,
) -> zmbc_core::GopVideoStream {
    let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, compression);
    let refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
    enc.encode_gop_atomic_video(&refs, None)
        .expect("encode_gop_atomic_video")
}

/// Measure time to decode a GOP via `decode_gop_atomic` (simulating a
/// cache miss: all K frames decoded, only one used).
fn time_decode_gop(
    video: &zmbc_core::GopVideoStream,
    w: u16,
    h: u16,
    compression: CompressionType,
    k: u16,
    iterations: usize,
) -> f64 {
    let mut total_ns: u128 = 0;
    for _ in 0..iterations {
        let mut dec = ZmbzDecoder::new(w, h, 16);
        let t0 = Instant::now();
        let frames = dec
            .decode_gop_atomic(
                &video.gop_video_payload,
                compression,
                video.gop_video_uncompressed,
                video.keyframe_decompressed,
                (k - 1) as u32,
            )
            .expect("decode_gop_atomic");
        total_ns += t0.elapsed().as_nanos();
        // Keep the frames alive until the timing is done (prevent
        // compiler from optimising away).
        std::hint::black_box(frames);
    }
    total_ns as f64 / iterations as f64 / 1_000_000.0 // ms per decode
}

/// Measure time to clone one RGBA pixel buffer from a decoded GOP frame
/// (simulating a cache hit: O(1) memcpy from cached RGBA vec).
fn time_clone_pixels(frames: &[DecodedFrame], iterations: usize) -> f64 {
    let mut total_ns: u128 = 0;
    // Clone the first frame's pixels `iterations` times.
    let source = &frames[0].pixels;
    for _ in 0..iterations {
        let t0 = Instant::now();
        let cloned = source.clone();
        total_ns += t0.elapsed().as_nanos();
        std::hint::black_box(cloned);
    }
    total_ns as f64 / iterations as f64 / 1_000_000.0 // ms per clone
}

/// Format the speedup table row.
fn print_header() {
    println!();
    println!("{:-^103}", "");
    println!(
        "{:<12} {:<10} {:<10} {:<8} {:<14} {:<14} {:<14} {:<14}",
        "Compression",
        "Resolution",
        "GOP K",
        "Decode",
        "No-cache (K×)",
        "Cache-hit",
        "With-cache",
        "Speedup"
    );
    println!(
        "{:<12} {:<10} {:<10} {:<8} {:<14} {:<14} {:<14} {:<14}",
        "", "", "", "(ms)", "(ms total)", "(ms ea)", "(ms total)", "×"
    );
    println!("{:-^103}", "");
}

fn print_row(compression: &str, resolution: &str, k: u16, decode_ms: f64, clone_ms: f64) {
    let no_cache = decode_ms * k as f64; // old total: K × decode_gop_atomic
    let with_cache = decode_ms + clone_ms * (k - 1) as f64; // new total: 1 decode + (K-1) clones
    let speedup = if with_cache > 0.0 {
        no_cache / with_cache
    } else {
        f64::INFINITY
    };
    println!(
        "{:<12} {:<10} {:<10} {:<8.3} {:<14.1} {:<14.6} {:<14.3} {:<14.1}×",
        compression, resolution, k, decode_ms, no_cache, clone_ms, with_cache, speedup,
    );
}

// ── Main benchmark ────────────────────────────────────────────────────────

#[test]
#[ignore]
fn gop_cache_benchmark() {
    println!("\n═══ GOP Cache Benchmark ═══");
    println!("Simulates advancing through one GOP of K frames.");
    println!("'No-cache' = old behavior: K× decode_gop_atomic (all K frames on every step)");
    println!("'With-cache' = new behavior: 1 decode + (K-1) RGBA clones from cache");
    println!();

    print_header();

    for &compression in COMPRESSION_TYPES {
        let comp_label = match compression {
            CompressionType::Zlib => "Zlib",
            CompressionType::Zstd => "Zstd",
        };

        for &(w, h, label) in RESOLUTIONS {
            for &k in GOP_SIZES {
                // Build K frames at this resolution.
                let frames = build_k_frames(w, h, k);

                // Encode into GOP video stream.
                let video = encode_gop(&frames, w, h, compression);

                // Decode once to get the RGBA frames we can clone.
                let mut dec = ZmbzDecoder::new(w, h, 16);
                let decoded_frames = dec
                    .decode_gop_atomic(
                        &video.gop_video_payload,
                        compression,
                        video.gop_video_uncompressed,
                        video.keyframe_decompressed,
                        (k - 1) as u32,
                    )
                    .expect("decode_gop_atomic for warm-up");

                // Warm-up: decode once more to warm CPU caches.
                let mut dec2 = ZmbzDecoder::new(w, h, 16);
                let _warm = dec2
                    .decode_gop_atomic(
                        &video.gop_video_payload,
                        compression,
                        video.gop_video_uncompressed,
                        video.keyframe_decompressed,
                        (k - 1) as u32,
                    )
                    .expect("warm-up decode");

                // Warm-up clones.
                let _warm_clone = decoded_frames[0].pixels.clone();

                // Measure decode_gop_atomic timing (use fewer iterations
                // for large K since each decode is expensive).
                let decode_iters = if k >= 100 { 5 } else { 20 };
                let decode_ms = time_decode_gop(&video, w, h, compression, k, decode_iters);

                // Measure clone timing (many iterations since clone is fast).
                let clone_iters = 10_000;
                let clone_ms = time_clone_pixels(&decoded_frames, clone_iters);

                print_row(comp_label, label, k, decode_ms, clone_ms);

                // Keep frames alive until measured.
                drop(decoded_frames);
                drop(video);
                drop(frames);
            }
        }
    }

    println!("{:-^103}", "");
    println!();
    println!("Notes:");
    println!("  - 'Decode (ms)' is the time for ONE decode_gop_atomic call (all K frames).");
    println!("  - 'No-cache total' = K × decode_ms (old behavior per GOP traversal).");
    println!("  - 'With-cache total' = decode_ms + (K-1) × clone_ms (new behavior).");
    println!("  - Clone time is per-pixel-buffer memcpy from cache (repeated 10_000× averaged).");
}
