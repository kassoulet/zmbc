#![allow(clippy::doc_lazy_continuation)]
//! End-to-end integration test for the FLAC audio pipeline.
//!
//! Regression test for the "Ill-formed FLAC stream: invalid stream header"
//! bug that surfaced at runtime when running:
//!
//! ```text
//! cargo run --release --bin zmbc-player avi-zmbc/1337-m0.zmbc
//! ```
//!
//! The error was the player feeding raw `gop_audio_payload` bytes to
//! `claxon::FlacReader::new()`. The encoder stores the per-GOP audio
//! as a **zlib/zstd-compressed** continuous FLAC stream, so FlacReader
//! saw zlib magic bytes (0x78 0x9C) instead of `fLaC` and reported
//! "invalid stream header" at every GOP boundary.
//!
//! The fix threads the file's compression codec through `AudioEngine`
//! and branches on block variant: `GopBlock` → decompress first, then
//! feed to FlacReader. `FrameBlock` → raw passthrough (legacy
//! legacy per-frame wire format).
//!
//! ## Test design
//!
//! Opens a real `.zmbc` fixture via `SeekableZmbcReader`, walks every
//! container block, and for each GopBlock exercises the full
//! pipeline:
//!
//! 1. Decompress `gop_audio_payload` using
//! `gop_audio_uncompressed` as the §3.2 bomb cap.
//! 2. Feed the decompressed bytes to `claxon::FlacReader::new`.
//! 3. Iterate all samples and assert non-empty PCM.
//! 4. Assert no error surfaces.
//!
//! If the fixture file is missing the test skips with a clear message
//! (it's a developer-machine check, not a CI gate — the unit tests in
//! `src/decode.rs` cover the `decompress` half of the contract in
//! isolation).

use std::io::Cursor;
use std::path::Path;

use claxon::FlacReader;

/// Resolve the fixture path relative to the workspace root. Cargo runs
/// integration tests from the package directory (`zmbv-core/`), so the
/// fixture lives two levels up at `avi-zmbc/1337-m0.zmbc`.
///
/// Returns `None` when the fixture is **missing *or* truncated to the
/// 40-byte header only**. The header size is `HEADER_SIZE` from
/// `zmbv-core/src/header.rs`; anything ≤ that means there is no
/// container-block payload to exercise the FLAC pipeline on. This
/// case is morally equivalent to a missing fixture — both should skip
/// cleanly — and protects developer workstations where
/// `avi-zmbc/` is gitignored and may be left half-written by a
/// mid-run encode.
fn fixture_path() -> Option<std::path::PathBuf> {
    // `CARGO_MANIFEST_DIR` points at the `zmbv-core` directory at
    // compile time. The workspace root is its parent.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let candidate = manifest_dir
        .parent() // → workspace root
        .map(|p| p.join("avi-zmbc").join("1337-m0.zmbc"));
    candidate.filter(|p| {
        // `metadata()` can fail for races (file deleted between the
        // `exists()` check earlier callers might add and here);
        // `unwrap_or(false)` collapses both missing and unreadable
        // to the same skip semantic.
        std::fs::metadata(p).map(|m| m.len() > 40).unwrap_or(false)
    })
}

/// Skip the test cleanly if the fixture is missing *or* truncated to
/// the 40-byte header only (developer machine without a properly
/// generated `.zmbc`). When the fixture is present AND has at least
/// one container-block byte past the header, the test MUST succeed —
/// the bug is a hard error at runtime, not a warning.
macro_rules! fixture_or_skip {
    () => {
        match fixture_path() {
            Some(p) => p,
            None => {
                eprintln!(
                    "skipping: fixture `avi-zmbc/1337-m0.zmbc` is missing \
                     or truncated to header-only (run `scripts/zmbc-encode.sh` \
                     to generate a full .zmbc with at least one GopBlock)"
                );
                return;
            }
        }
    };
}

/// Walk every GopBlock in the fixture and exercise the
/// decompress → FlacReader → PCM pipeline. Asserts:
/// - No GopBlock errors during decompress
/// - Every GopBlock's decompressed payload starts with `fLaC` magic
/// - Every GopBlock decodes to non-empty PCM samples
#[test]
fn flac_audio_pipeline_round_trip_on_real_fixture() {
    let path = fixture_or_skip!();
    let bytes =
        std::fs::read(&path).unwrap_or_else(|e| panic!("read fixture {}: {e}", path.display()));
    let mut reader = zmbv_core::SeekableZmbcReader::new(Cursor::new(bytes))
        .unwrap_or_else(|e| panic!("invalid .zmbc {}: {e}", path.display()));
    let header = reader.header().clone();
    let compression = header.compression;
    assert_eq!(
        header.audio_codec,
        zmbv_core::AudioCodec::Flac,
        "fixture must be FLAC-encoded for this test to be meaningful"
    );

    let mut gop_count: usize = 0;
    let mut total_pcm_samples: u64 = 0;
    while let Some(block) = reader
        .next_frame()
        .expect("next_frame should not surface fixture errors")
    {
        match block {
            zmbv_core::ContainerBlock::Frame(f) => {
                // Legacy per-frame FLAC slice — should be raw (no
                // compression) per the pre-O.9b wire format. The 1337
                // fixture is O.9b, so this branch is expected to be
                // empty in practice.
                if !f.audio_payload.is_empty() {
                    // No `mut` needed: only `streaminfo()` is called
                    // (which is `&self`). The GopBlock branch below
                    // does need `mut` for `samples()`.
                    let fr = FlacReader::new(Cursor::new(&f.audio_payload))
                        .expect("legacy Frame audio must be a valid FLAC stream");
                    let _ = fr.streaminfo();
                }
            }
            zmbv_core::ContainerBlock::Gop(g) => {
                gop_count += 1;
                let cap = g.audio.gop_audio_uncompressed as usize;
                // Step 1: decompress using the lead-in's declared
                // `gop_audio_uncompressed` as the §3.2 bomb cap.
                //
                // **Semantics note:** `gop_audio_uncompressed` is the
                // size of the *decoded PCM* (per the wire format),
                // not the size of the *decompressed FLAC stream*.
                // FLAC is always ≤ its decoded PCM in size (it's a
                // lossless audio codec that compresses bytes, not
                // samples), so `gop_audio_uncompressed` is a valid
                // **upper bound** for the FLAC-stream decompress
                // even though the two values are not equal. The cap
                // exists to reject a malicious .zmbc that crafts a
                // tiny `gop_audio_payload` decompressing to
                // gigabytes — not to assert equality.
                let decompressed = zmbv_core::decompress(
                    &g.audio.gop_audio_payload,
                    compression,
                    cap,
                )
                .unwrap_or_else(|e| {
                    panic!("GOP {gop_count}: decompress failed ({compression:?}, cap={cap}): {e}")
                });
                assert!(
                    decompressed.len() <= cap,
                    "GOP {gop_count}: decompressed FLAC stream size \
                     ({}) must be ≤ gop_audio_uncompressed cap ({cap}); \
                     this would indicate an encoder bug or a swap of \
                     the FLAC-stream and PCM size fields",
                    decompressed.len()
                );
                // Sanity: a real FLAC stream is at least the 4-byte
                // `fLaC` magic + a 38-byte STREAMINFO block = 42 bytes
                // minimum. A 0-byte or near-0-byte result is
                // suspicious (likely an empty/corrupt payload).
                assert!(
                    decompressed.len() >= 42,
                    "GOP {gop_count}: decompressed FLAC stream is \
                     suspiciously small ({} bytes); expected at least \
                     the 4-byte `fLaC` magic + 38-byte STREAMINFO",
                    decompressed.len()
                );

                // Step 2: assert the magic bytes are `fLaC` (the bug
                // would surface as a different magic — e.g. 0x78 0x9C
                // for zlib).
                assert!(
                    decompressed.starts_with(b"fLaC"),
                    "GOP {gop_count}: decompressed bytes must start with \
                     `fLaC` magic; got {:02X?} (first 4 bytes)",
                    &decompressed[..4.min(decompressed.len())]
                );

                // Step 3: feed to FlacReader and assert no error and
                // non-empty PCM.
                let mut fr = FlacReader::new(Cursor::new(&decompressed))
                    .unwrap_or_else(|e| panic!("GOP {gop_count}: FlacReader::new failed: {e}"));
                let info = fr.streaminfo();
                assert!(info.sample_rate > 0, "GOP {gop_count}: zero sample rate");
                assert!(info.channels > 0, "GOP {gop_count}: zero channels");

                let pcm: Vec<i32> = fr
                    .samples()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap_or_else(|e| panic!("GOP {gop_count}: samples() failed: {e}"));
                assert!(
                    !pcm.is_empty(),
                    "GOP {gop_count}: decoded PCM must be non-empty"
                );
                total_pcm_samples += pcm.len() as u64;
            }
            // `ContainerBlock` is `#[non_exhaustive]` — future wire
            // layouts would land here. Today only Frame | Gop.
            _ => panic!("unknown ContainerBlock variant — file may be from a newer format version"),
        }
    }

    assert!(
        gop_count > 0,
        "fixture must contain at least one GopBlock to exercise the pipeline"
    );
    assert!(
        total_pcm_samples > 0,
        "total PCM samples across all GOPs must be non-zero"
    );
    eprintln!(
        "flac_audio_pipeline_round_trip_on_real_fixture: walked {gop_count} GOPs, \
         decoded {total_pcm_samples} PCM samples from {}",
        path.display()
    );
}

/// Sanity check: the fixture's `gop_audio_uncompressed` field must
/// always be a non-zero u32 when audio is FLAC. This guards against a
/// future regression where the encoder stamps `0` (the "no audio"
/// sentinel) in a file that has a non-empty `gop_audio_payload`.
#[test]
fn fixture_gop_audio_uncompressed_is_consistent() {
    let path = fixture_or_skip!();
    let bytes =
        std::fs::read(&path).unwrap_or_else(|e| panic!("read fixture {}: {e}", path.display()));
    let mut reader = zmbv_core::SeekableZmbcReader::new(Cursor::new(bytes))
        .unwrap_or_else(|e| panic!("invalid .zmbc {}: {e}", path.display()));
    while let Some(block) = reader
        .next_frame()
        .expect("next_frame should not surface fixture errors")
    {
        if let zmbv_core::ContainerBlock::Gop(g) = block {
            if !g.audio.gop_audio_payload.is_empty() {
                assert!(
                    g.audio.gop_audio_uncompressed > 0,
                    "GOP with non-empty gop_audio_payload must have \
                     non-zero gop_audio_uncompressed; got {}",
                    g.audio.gop_audio_uncompressed
                );
                assert_eq!(
                    g.audio.gop_audio_compressed as usize,
                    g.audio.gop_audio_payload.len(),
                    "gop_audio_compressed must equal gop_audio_payload.len()"
                );
            }
        }
    }
}
