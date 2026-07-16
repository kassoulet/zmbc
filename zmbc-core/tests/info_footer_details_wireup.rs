#![allow(clippy::doc_lazy_continuation)]
//! In-process integration test for the `--footer-details` wire-up.
//!
//! What changed: `run_info_footer_details` no longer opens the file
//! a second time to recompute the whole-stream CRC-32C. It reads
//! the value `SeekableZmbcReader::new` cached when it verified the
//! trailer's stamp at construction time. This file locks down the
//! reader-side contract that the CLI relies on:
//!
//! 1. Build a footered `.zmbc` in-process — header + N GOPs + index + trailer.
//! 2. The footer index is **per-GOP** (current GOP-atomic/9b). Each index entry
//! is a `u32 LE keyframe_block_size`. Reader computes each GOP's
//! absolute offset via cumulative-sum of preceding sizes.
//! 3. Open the file via `SeekableZmbcReader::new`. Assert:
//! - The cached CRC is `Some(_)` (the construction-time walk ran).
//! - Cached CRC equals `trailer.stream_crc32c` (the constructor
//! verified equality, so this is on-disk truth — not a heuristic).
//! - Partition invariant: Σ `keyframe_block_size` values
//! == `(index_start - HEADER_SIZE)`.
//! - Per-GOP relationship: `entries.len() × K == header.frame_count`
//! holds **when GOPs are evenly sized** (the test fixture is).
//! The current GOP-atomic format permits a trailing GOP of size < K, so
//! this exact equality is not a general format invariant — only
//! a check that the test fixture's encoder call produced uniform
//! GOP blocks.
//!
//! No ffmpeg or subprocess is required. The file isn't literally
//! round-tripped through `tests/golden/1337_long_frame0.rgba` or
//! the 30-frame pal8.mkv fixture — that's covered by the companion
//! `pal8_1337_long_fixture_round_trip.rs` test (which has the
//! skip-not-fail policy on missing ffmpeg). This file's purpose is
//! `SeekableZmbcReader` invariants with zero external deps.
//!
//! Run:
//! ```text
//! cargo test -p zmbc-core --test info_footer_details_wireup
//! ```

use std::io::Cursor;

use crc32c::crc32c_append;
use zmbc_core::footer::{IndexEntry, Trailer};
use zmbc_core::{
    AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock, HeaderFlags, PixelFormat,
    SeekableZmbcReader, ZmbcHeader, ZmbzEncoder, HEADER_SIZE, PAR_SQUARE,
};

// ── Helpers ─────────────────────────────────────────────────────────────

/// Build a deterministic per-frame RGB565 framebuffer where each
/// consecutive pair differs by a single pixel shift. This guarantees
/// the encoder emits non-empty delta payloads (skip-only GOPs with
/// zero-byte deltas would exercise only the all-skip path; here we
/// always have at least one varying block).
///
/// RGB565 (a packed format) was chosen over `PixelFormat::Pal8`
/// because `pal8` requires a non-None palette at keyframe time
/// (`zmbc-core/src/encode.rs:472`), and that test fixture plumbing
/// would only distract from the wire-up invariants we want to lock
/// down. The encoder still treats each GOP's frame 0 as a fresh
/// keyframe resetting `prev_frame`, so the test doesn't depend on
/// state from any prior GOP.
fn rgb565_frame_with_id(w: u16, h: u16, frame_id: u8, gop_id: u8) -> Vec<u8> {
    let n = w as usize * h as usize;
    let mut raw = Vec::with_capacity(n * 2);
    // Base colour shifts per-GOP; frame_id mutates the high 5 bits of R.
    let base_r = ((gop_id as u16) & 0x1F) << 11;
    let base_g_shift = ((gop_id as u16) & 0x3F) << 5;
    for i in 0..n {
        let frame_r = ((frame_id as u16 & 0x1F) << 11) ^ base_r;
        let px = frame_r | base_g_shift | ((i as u16) & 0x1F);
        raw.extend_from_slice(&px.to_le_bytes());
    }
    raw
}

/// Construct a `.zmbc` byte buffer by hand with N GOPs of K frames
/// each. Returns the assembled bytes (header + GOPs + index + trailer)
/// and the per-GOP block-size vector — the same vector a writer's
/// footer tracker would accumulate.
fn build_in_process_zmbc(num_gops: usize, frames_per_gop: usize) -> (Vec<u8>, Vec<u32>) {
    let w = 16u16;
    let h = 16u16;
    let pf = PixelFormat::Rgb565;
    let compression = CompressionType::Zlib;
    let frame_count = (num_gops * frames_per_gop) as u32;

    let header = ZmbcHeader {
        width: w,
        height: h,
        pixel_format: pf,
        compression,
        audio_codec: AudioCodec::None,
        audio_channels: 0,
        audio_sample_rate: 0,
        framerate: Framerate { num: 60, den: 1 },
        frame_count,
        flags: HeaderFlags::FOOTER_PRESENT,
        audio_bits_per_sample: 0,
        display_aspect_ratio: PAR_SQUARE,
        metadata_size: 0,
    };
    let mut buf: Vec<u8> = Vec::new();
    header.write(&mut buf).expect("write header");

    // CRC seed against header bytes (mirrors FooterIndexTracker in zmbc-encoder).
    let mut crc = crc32c::crc32c(&buf);

    let mut gop_sizes: Vec<u32> = Vec::with_capacity(num_gops);
    for gop_idx in 0..num_gops {
        let gop_id = (gop_idx + 1) as u8;
        let mut frame_refs: Vec<Vec<u8>> = Vec::with_capacity(frames_per_gop);
        for frame_idx in 0..frames_per_gop {
            frame_refs.push(rgb565_frame_with_id(w, h, frame_idx as u8, gop_id));
        }
        let frame_slices: Vec<&[u8]> = frame_refs.iter().map(|v| v.as_slice()).collect();

        let mut enc = ZmbzEncoder::new(w, h, pf, compression);
        let video_stream = enc
            .encode_gop_atomic_video(&frame_slices, None)
            .expect("encode_gop_atomic_video must succeed");

        let block = GopBlock::with_audio(
            frames_per_gop as u16,
            video_stream,
            GopAudioStream::default(),
            8,
            8,
            0xFF,
        );

        // Update whole-stream CRC over what we are about to write, then
        // append the block's wire bytes. (Same domain as the writer's
        // FooterIndexTracker.)
        let mut block_bytes = Vec::new();
        block
            .write(&mut block_bytes)
            .expect("GopBlock::write must succeed");
        crc = crc32c_append(crc, &block_bytes);
        gop_sizes.push(block_bytes.len() as u32);
        buf.extend_from_slice(&block_bytes);
    }

    // Index Array (4 bytes per entry) + Trailer (16 bytes).
    let index_start = buf.len() as u64;
    for sz in &gop_sizes {
        IndexEntry {
            keyframe_block_size: *sz,
        }
        .write(&mut buf)
        .expect("IndexEntry::write must succeed");
    }
    Trailer::new(index_start, crc)
        .write(&mut buf)
        .expect("Trailer::write must succeed");

    (buf, gop_sizes)
}

// ── Tests ──────────────────────────────────────────────────────────────

/// Every seal on the wire-up:
/// - Cached CRC is exposed.
/// - Cached CRC equals trailer-stored CRC (the constructor verified it).
/// - Sum of GOP sizes equals the on-disk frame region bytes
/// (the partition validation `ZmbzIndex::parse_from_end` enforces).
/// - GOP count × implied K matches `header.frame_count` for evenly-
/// divisible inputs.
#[test]
fn footer_index_structural_invariants_for_uniform_gops() {
    let num_gops = 5usize;
    let frames_per_gop = 4usize;
    let (bytes, expected_gop_sizes) = build_in_process_zmbc(num_gops, frames_per_gop);

    // ── 1. Open via SeekableZmbcReader (parks the constructor's CRC walk). ─
    let reader = SeekableZmbcReader::new(Cursor::new(bytes.clone()))
        .expect("SeekableZmbcReader::new must succeed on a freshly assembled footered .zmbc");

    let header = reader.header().clone();
    assert_eq!(header.frame_count, (num_gops * frames_per_gop) as u32);
    assert!(
        header.flags.has_footer_index(),
        "test fixture's footer flag must be set"
    );

    // ── 2. Cached CRC must be live, and it must equal the trailer value. ──
    let computed = reader
        .computed_stream_crc()
        .expect("SeekableZmbcReader::new verified the CRC at construction; should be cached");

    let index = reader
        .index()
        .expect("footer present per header flag and explicitly assembled");

    assert_eq!(
        computed,
        index.stream_crc32c(),
        "cached CRC must equal trailer's stored CRC — the constructor verified equality \
         before caching, so this is the on-disk truth"
    );

    // ── 3. Per-entry byte-exact round-trip on the index. ────────────────
    assert_eq!(
        index.entries.len(),
        num_gops,
        "footer has one entry per GOP (per O.9a per-GOP index)"
    );
    for (i, entry) in index.entries.iter().enumerate() {
        assert_eq!(
            entry.keyframe_block_size, expected_gop_sizes[i],
            "IndexEntry::keyframe_block_size for GOP {i} must match the writer-side accumulated size"
        );
    }

    // ── 4. Partition invariant: Σ GOP sizes == frame region bytes. ─────
    let frame_region = index.index_start() - HEADER_SIZE as u64;
    let cumulative: u64 = index
        .entries
        .iter()
        .map(|e| e.keyframe_block_size as u64)
        .sum();
    assert_eq!(
        cumulative, frame_region,
        "sum of per-GOP block sizes must equal index_start - HEADER_SIZE \
         (the partition validation `ZmbzIndex::parse_from_end` rejects files that violate this)"
    );

    // ── 5. Per-GOP relationship: M × K == header.frame_count. ──────────
    //
    // The post-O.9a footer index is per-GOP (one entry per GOP), so
    // `entries.len()` is the GOP count and `header.frame_count` is
    // total frames. The implied GOP size is `K = frame_count / M`.
    //
    // We deliberately compute K inline from `header.frame_count`
    // rather than calling `index.gop_frame_count()`. The reader
    // constructor (`SeekableZmbcReader::new`) parses the footer
    // with `declared_count = 0` to support the streaming
    // `next_frame()` path that doesn't carry a frame count — that
    // zero `declared_frames` value makes `index.gop_frame_count()`
    // always return 0, so it can't be used for this assertion.
    // Using `header.frame_count / entries.len()` is exact here
    // because the test fixture is evenly divided.
    let k: usize = (header.frame_count as usize) / index.entries.len();
    assert!(k > 0, "implied GOP size must be positive");
    assert_eq!(
        index.entries.len() * k,
        header.frame_count as usize,
        "M × K must equal header.frame_count for an evenly-divided GOP schedule"
    );
}

/// Property: each index entry's derived GOP offset lines up with
/// where a `next_frame()` walk would position itself for that GOP.
/// Verifies that `gop_offset(idx) == HEADER_SIZE + prefix_sum(idx-1)`
/// — the only invariant the current GOP-atomic reader actually uses for
/// random-access, since per-frame offsets are no longer on disk.
#[test]
fn footer_index_gop_offset_matches_prefix_sum() {
    let (num_gops, frames_per_gop) = (3usize, 6usize);
    let (bytes, gop_sizes) = build_in_process_zmbc(num_gops, frames_per_gop);

    let reader =
        SeekableZmbcReader::new(Cursor::new(bytes)).expect("SeekableZmbcReader::new must succeed");
    let index = reader.index().expect("footer present");

    let mut running: u64 = 0;
    for (i, &gop_size) in gop_sizes.iter().enumerate() {
        let expected_offset = HEADER_SIZE as u64 + running;
        let actual_offset = index
            .gop_offset(i)
            .expect("gop_offset must return Some for in-range index");
        assert_eq!(
            actual_offset, expected_offset,
            "GOP {i} derived offset must equal HEADER_SIZE + cumulative previous block sizes"
        );
        running += gop_size as u64;
    }
    // After the loop, `running` is exactly `index_start - HEADER_SIZE`
    // (the partition invariant); re-reading it directly:
    assert_eq!(
        running,
        index.index_start() - HEADER_SIZE as u64,
        "cumulative walk covers the whole frame region"
    );
}

/// Wire-up-level stability: the cached CRC must be a deterministic
/// function of the on-disk bytes — independent opens of the same
/// bytes must yield the same value, and it must equal an independent
/// same-domain recomputation.
///
/// This is the property `info --footer-details` (and any audit
/// tooling) relies on: "I asked for the cached CRC; I will trust its
/// value" needs that the cache never disagrees with the bytes it
/// was sourced from.
#[test]
fn computed_stream_crc_is_deterministic_across_reopens() {
    let (bytes, gop_sizes) = build_in_process_zmbc(4, 8);
    let crc_a = SeekableZmbcReader::new(Cursor::new(bytes.clone()))
        .expect("open #1")
        .computed_stream_crc()
        .expect("crc on #1");
    let crc_b = SeekableZmbcReader::new(Cursor::new(bytes.clone()))
        .expect("open #2")
        .computed_stream_crc()
        .expect("crc on #2");
    assert_eq!(
        crc_a, crc_b,
        "cached CRC must be a deterministic function of the on-disk bytes \
         — `info --footer-details` now prints this directly without re-walking"
    );
    // Independent recompute from raw bytes. The CRC domain is
    // `header || every (container block bytes)` — i.e. just the
    // frame region. The Index Array + 16-byte Trailer are NOT in
    // the domain. The constructor enforces this via
    // `(idx.index_start() - HEADER_SIZE)` as the upper bound; we
    // mirror that bound here by summing the GOP sizes the writer
    // produced (the same vector the FooterIndexTracker accumulates).
    // A previous version of this assertion walked `bytes.len()`
    // from `HEADER_SIZE` onward and CRC'd index+trailer bytes too,
    // causing the assertion to fail.
    let frame_region_bytes: usize = gop_sizes.iter().map(|&s| s as usize).sum();
    let frame_region_end = HEADER_SIZE + frame_region_bytes;
    let mut crc = crc32c::crc32c(&bytes[..HEADER_SIZE]);
    for chunk in bytes[HEADER_SIZE..frame_region_end].chunks(64 * 1024) {
        crc = crc32c_append(crc, chunk);
    }
    assert_eq!(
        crc_a, crc,
        "cached CRC must equal an independent recomputation over the same CRC domain \
         (header + frame region only; Index Array + Trailer are excluded — mirroring the \
         constructor's walk in `seekable.rs`)"
    );
}
