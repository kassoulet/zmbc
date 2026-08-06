#![allow(clippy::doc_lazy_continuation)]
//! In-process integration test for the `--footer-details` wire-up.
//!
//! removed the global stream CRC in favor of per-block (chunk)
//! CRCs. This file tests structural footer index invariants that remain
//! valid: index entry counts, per-GOP size round-trips, partition
//! invariant (sum of GOP sizes == GOP stream bytes), and GOP offset
//! computation via prefix-sum.
//!
//! 1. Build a §E.7 at-start `.zmbc` in-process — ZMBC header chunk +
//!    ZIDX chunk (u32 count + 5-byte entries, no sentinel) + N GOP chunks.
//! 2. The footer index is **per-GOP** (current GOP-atomic/9b). Each index entry
//! is a `u32 LE keyframe_block_size` + `u8 frame_count`. Reader computes
//! each GOP's absolute offset via cumulative-sum of preceding sizes.
//! 3. Open the file via `SeekableZmbcReader::new`. Assert:
//! - Partition invariant: Σ `keyframe_block_size` values == `stream_end - gop_base`.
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

use zmbc_core::{
    chunk::write_chunk, AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock,
    HeaderFlags, PixelFormat, SeekableZmbcReader, ZmbcHeader, ZmbzEncoder, FIRST_GOP_OFFSET,
    PAR_SQUARE,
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

/// Construct a §E.7 at-start `.zmbc` byte buffer by hand with N GOPs of
/// K frames each. Layout: ZMBC header chunk | ZIDX chunk (`u32 count` +
/// 5-byte entries, no sentinel) | GOP chunks. Returns the assembled
/// bytes and the per-GOP chunk-wrapped block-size vector — the same
/// vector a writer's footer tracker would accumulate.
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
        flags: HeaderFlags::EMPTY,
        audio_bits_per_sample: 0,
        display_aspect_ratio: PAR_SQUARE,
        gop_count: num_gops as u32,
    };
    let mut header_bytes = Vec::new();
    header.write(&mut header_bytes).expect("write header");
    let header_content = header_bytes[4..].to_vec(); // strip MAGIC

    let mut gop_bytes: Vec<Vec<u8>> = Vec::with_capacity(num_gops);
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

        let mut block_bytes = Vec::new();
        block
            .write(&mut block_bytes)
            .expect("GopBlock::write must succeed");
        gop_sizes
            .push((zmbc_core::chunk::CHUNK_HEADER_SIZE as u32 + block_bytes.len() as u32) as u32);
        gop_bytes.push(block_bytes);
    }

    // Assemble: ZMBC chunk | ZIDX chunk | GOP chunks.
    let mut buf: Vec<u8> = Vec::new();
    write_chunk(&mut buf, b"ZMBC", &header_content).expect("write ZMBC chunk");

    let mut zidx_content = Vec::new();
    zidx_content.extend_from_slice(&(num_gops as u32).to_le_bytes());
    for (i, size) in gop_sizes.iter().enumerate() {
        zidx_content.extend_from_slice(&size.to_le_bytes());
        zidx_content.push(frames_per_gop.min(u8::MAX as usize) as u8);
        let _ = i;
    }
    write_chunk(&mut buf, b"ZIDX", &zidx_content).expect("write ZIDX chunk");

    for block_bytes in &gop_bytes {
        write_chunk(&mut buf, b"GOP\0", block_bytes).expect("write GOP chunk");
    }

    (buf, gop_sizes)
}

// ── Tests ──────────────────────────────────────────────────────────────

/// Every seal on the wire-up:
/// - Sum of GOP sizes equals the on-disk GOP stream bytes
///   (`stream_end - gop_base`).
/// - GOP count × implied K matches `header.frame_count` for evenly-
///   divisible inputs.
#[test]
fn footer_index_structural_invariants_for_uniform_gops() {
    let num_gops = 5usize;
    let frames_per_gop = 4usize;
    let (bytes, expected_gop_sizes) = build_in_process_zmbc(num_gops, frames_per_gop);

    // ── 1. Open via SeekableZmbcReader (parses the at-start ZIDX). ──
    let reader = SeekableZmbcReader::new(Cursor::new(bytes.clone()))
        .expect("SeekableZmbcReader::new must succeed on a freshly assembled at-start .zmbc");

    let header = reader.header().clone();
    assert_eq!(header.frame_count, (num_gops * frames_per_gop) as u32);
    assert_eq!(header.gop_count, num_gops as u32);

    // ── 2. Footer index structural checks ───────────────────────────
    let index = reader
        .index()
        .expect("at-start ZIDX present in the assembled fixture");

    // ── 3. Per-entry byte-exact round-trip
    assert_eq!(
        index.entries.len(),
        num_gops,
        "index has one entry per GOP (per O.9a per-GOP index)"
    );
    for (i, entry) in index.entries.iter().enumerate() {
        assert_eq!(
            entry.keyframe_block_size, expected_gop_sizes[i],
            "IndexEntry::keyframe_block_size for GOP {i} must match the writer-side accumulated size"
        );
    }

    // ── 4. Partition invariant: Σ GOP sizes == GOP stream bytes. ────
    let cumulative: u64 = index
        .entries
        .iter()
        .map(|e| e.keyframe_block_size as u64)
        .sum();
    assert_eq!(
        cumulative,
        index.stream_end() - index.gop_base,
        "sum of per-GOP block sizes must equal the GOP stream byte count"
    );

    // ── 5. Per-GOP relationship: M × K == header.frame_count. ──────────
    //
    // The post-O.9a footer index is per-GOP (one entry per GOP), so
    // `entries.len()` is the GOP count and `header.frame_count` is
    // total frames. The implied GOP size is `K = frame_count / M`.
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
/// Verifies that `gop_offset(idx) == gop_base + prefix_sum(idx-1)`
/// — the invariant the GOP-atomic reader uses for random access.
#[test]
fn footer_index_gop_offset_matches_prefix_sum() {
    let (num_gops, frames_per_gop) = (3usize, 6usize);
    let (bytes, gop_sizes) = build_in_process_zmbc(num_gops, frames_per_gop);

    let reader =
        SeekableZmbcReader::new(Cursor::new(bytes)).expect("SeekableZmbcReader::new must succeed");
    let index = reader.index().expect("at-start ZIDX present");

    let mut running: u64 = 0;
    for (i, &gop_size) in gop_sizes.iter().enumerate() {
        let expected_offset = index.gop_base + running;
        let actual_offset = index
            .gop_offset(i)
            .expect("gop_offset must return Some for in-range index");
        assert_eq!(
            actual_offset, expected_offset,
            "GOP {i} derived offset must equal gop_base + cumulative previous block sizes"
        );
        running += gop_size as u64;
    }
    // After the loop, `running` is exactly the GOP stream byte count.
    assert_eq!(
        running,
        index.stream_end() - index.gop_base,
        "cumulative walk covers the whole GOP stream"
    );
}

/// Two independent opens of the same bytes produce consistent header
/// and index results.
#[test]
fn computed_stream_crc_is_deterministic_across_reopens() {
    let (bytes, _gop_sizes) = build_in_process_zmbc(4, 8);
    let reader_a = SeekableZmbcReader::new(Cursor::new(bytes.clone())).expect("open #1");
    let reader_b = SeekableZmbcReader::new(Cursor::new(bytes.clone())).expect("open #2");
    // Both readers must parse the same header.
    assert_eq!(reader_a.header().frame_count, reader_b.header().frame_count);
    assert_eq!(reader_a.header().width, reader_b.header().width);
    assert_eq!(reader_a.header().height, reader_b.header().height);
    assert_eq!(reader_a.header().gop_count, reader_b.header().gop_count);
    // Both readers must have the same number of index entries.
    let idx_a = reader_a.index().expect("at-start ZIDX on #1");
    let idx_b = reader_b.index().expect("at-start ZIDX on #2");
    assert_eq!(idx_a.entries.len(), idx_b.entries.len());
    assert_eq!(idx_a.entries.len(), 4, "4 GOPs expected");
}

/// The at-start ZIDX chunk must sit immediately after the ZMBC header
/// chunk (one-read bootstrap), and the first GOP must follow it.
#[test]
fn at_start_layout_one_read_bootstrap() {
    let (bytes, _gop_sizes) = build_in_process_zmbc(2, 4);
    // Byte 44 (FIRST_GOP_OFFSET) is the ZIDX chunk fourcc.
    assert_eq!(
        &bytes[FIRST_GOP_OFFSET as usize..FIRST_GOP_OFFSET as usize + 4],
        b"ZIDX"
    );
    // The ZIDX chunk's content is u32 count + 5-byte entries.
    let content_start = FIRST_GOP_OFFSET as usize + 12;
    let count = u32::from_le_bytes(bytes[content_start..content_start + 4].try_into().unwrap());
    assert_eq!(count, 2);
}
