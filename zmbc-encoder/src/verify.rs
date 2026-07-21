//! `verify` subcommand — block-level integrity + codec-shape sanity check.
//!
//! Extracted from `main.rs` as part of REFACTOR.md task #4 (slice 2;
//! slice 1 was the `info` subcommand module shipped in commit 792b5da).
//! This module owns:
//!
//! - `run_verify` / `run_verify_with_writer` — the CLI entry points
//!   that open the file via `SeekableZmbcReader`, exercise the
//!   whole-stream CRC, walk every block, and report `[OK]/[FAIL]`
//!   per GOP/Frame.
//! - `run_verify_with_writer<W: Write>` — the testable writer
//!   variant that takes any `&mut W`. The generic shape mirrors
//!   `info::run_info_with_writer` so the printed surface is
//!   byte-stable under test (existing `#[cfg(test)]` blocks in
//!   `main.rs` pin it).
//!
//! Cross-module dependency: the `emit!` macro is re-exported as
//! `pub(crate) use line;` by `info.rs`, so this module does
//! `use crate::info::{line, ...}` to share the same `writeln!`
//! shorthand used by the `info` and `verify` paths. The
//! `compression_name` / `pixel_format_name` display helpers come
//! from `info.rs` for the same reason — one canonical source.
//!
//! See the [`Verify`](crate::cli::Commands::Verify) variant in
//! `Commands` for the high-level contract. The `&mut W: Write`
//! shape pin's the wording now — locking the printed surface
//! against future regressions is what the test suite in `main.rs`
//! `#[cfg(test)]` blocks verifies.

use std::fs::File;
use std::io::Write;

use zmbc_core::{decompress, AudioCodec, ContainerBlock, SeekableZmbcReader, ZmbzDecoder};

use crate::info::{compression_name, emit, pixel_format_name};

pub(crate) fn run_verify(path: &str, verbose: bool) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    run_verify_with_writer(path, verbose, &mut stdout)
}

/// Walk every block in `path`, verifying whole-stream CRC +
/// per-GOP CRC + video + audio. See `Verify` in `Commands` for
/// the contract; the writer variant exists to make the per-line
/// output byte-stable under test.
///
/// `Ok(())`            — every block walked clean (file is
///                        bit-rot-free end-to-end).
/// `Err(summary)`      — at least one block failed. Per-block
///                        failure lines are already on `w`; the
///                        returned `Err` is a single-line summary
///                        suitable for the CLI's top-level
///                        "Error: …" print, and the process exits
///                        with status 1.
pub(crate) fn run_verify_with_writer<W: Write>(
    path: &str,
    verbose: bool,
    w: &mut W,
) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    // [`SeekableZmbcReader::new`] validates the whole-stream CRC
    // against the trailer at construction time; a mismatch surfaces
    // as `ZmbzError::StreamChecksumMismatch` which we surface verbatim.
    let mut reader =
        SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc '{path}': {e}"))?;
    let header = reader.header().clone();
    let stream_crc = reader.computed_stream_crc();

    // Header summary (mirrors `run_info_basic`'s legend so the
    // surface is uniform with `info`).
    emit!(w, "=== VERIFY: {path} ===");
    emit!(w, "Magic:                ZMBC");
    emit!(w, "Version:              {}", zmbc_core::VERSION);
    emit!(
        w,
        "Resolution:           {}x{}",
        header.width,
        header.height
    );
    emit!(
        w,
        "Pixel Format:         {} ({} bpp)",
        pixel_format_name(header.pixel_format),
        header.pixel_format.bpp()
    );
    emit!(
        w,
        "Framerate:            {}  ({:.4} Hz, exact rational)",
        header.framerate,
        header.framerate.hz()
    );
    emit!(
        w,
        "Compression:          {}",
        compression_name(header.compression)
    );
    match header.audio_codec {
        AudioCodec::None => emit!(w, "Audio:                None (video only)"),
        AudioCodec::Flac => emit!(
            w,
            "Audio:                FLAC — {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample
        ),
        AudioCodec::Pcm => emit!(
            w,
            "Audio:                PCM - {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample,
        ),
        AudioCodec::Opus => emit!(
            w,
            "Audio:                Opus - {} ch, {} Hz",
            header.audio_channels,
            header.audio_sample_rate,
        ),
    }
    emit!(
        w,
        "Frame Count:          {}",
        if header.frame_count == 0 {
            "unknown / streaming".to_string()
        } else {
            header.frame_count.to_string()
        }
    );
    emit!(
        w,
        "Footer:               {}",
        if reader.index().is_some() {
            "present (random-access seek OK)"
        } else {
            "absent (streaming-only)"
        }
    );
    if let Some(crc) = stream_crc {
        emit!(w, "Stream CRC-32C:       0x{crc:08X}  [matches trailer]");
    } else {
        emit!(w, "Stream CRC-32C:       not computed (no parsed footer)");
    }
    emit!(w, "File Size:            {} bytes", reader.file_size());
    emit!(w, "");
    emit!(w, "Per-block walk (CRC + decode):");

    let mut total_blocks: usize = 0;
    let mut ok_blocks: usize = 0;
    let mut failed_blocks: usize = 0;
    let mut total_frames: u32 = 0;
    let mut failures: Vec<String> = Vec::new();
    // §6.35 per-GOP time/audio audit accumulators.
    let mut fr_mismatches: Vec<String> = Vec::new();
    let mut audio_mismatches: Vec<String> = Vec::new();
    // per-GOP dimension variant accumulator.
    let mut dim_mismatches: Vec<String> = Vec::new();

    // Decoder reused across Frame blocks: legacy Frame blocks can be
    // delta-encoded relative to the previous frame, so recreating the
    // decoder for every block would break delta decoding. GOP blocks are
    // self-contained and may have per-GOP dimensions, so each GOP gets its
    // own local decoder.
    let mut frame_decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);

    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read block {total_blocks} failed: {e}"))?
    {
        total_blocks += 1;
        let block_idx = total_blocks - 1;
        match block {
            ContainerBlock::Frame(f) => {
                total_frames += 1;
                let abs_frame = total_frames - 1;
                let video_size = f.video_payload.len();
                let frame_rgba_bytes = header.width as usize * header.height as usize * 4;
                match frame_decoder.decode(&f.video_payload, header.compression) {
                    Ok(frame) if frame.pixels.len() == frame_rgba_bytes => {
                        emit!(
                            w,
                            "  [OK]   #{block_idx:>3}   F   frame={abs_frame}    video={video_size} B"
                        );
                        ok_blocks += 1;
                    }
                    Ok(frame) => {
                        let got = frame.pixels.len();
                        let msg = format!(
                            "FrameBlock #{block_idx} (frame {abs_frame}): decoded RGBA is {got} bytes, expected {frame_rgba_bytes} (width × height × 4)"
                        );
                        emit!(w, "  [FAIL] #{block_idx:>3}   F   {msg}");
                        failures.push(msg);
                        failed_blocks += 1;
                    }
                    Err(e) => {
                        let msg = format!(
                            "FrameBlock #{block_idx} (frame {abs_frame}): video decode failed: {e}"
                        );
                        emit!(w, "  [FAIL] #{block_idx:>3}   F   {msg}");
                        failures.push(msg);
                        failed_blocks += 1;
                    }
                }
            }
            ContainerBlock::Gop(g) => {
                let k = g.frame_count;
                total_frames += k as u32;
                let video_size = g.video.gop_video_payload.len();
                let audio_size = g.audio.gop_audio_payload.len();
                let audio_present = !g.audio.gop_audio_payload.is_empty();

                // Video: full GOP-atomic decode via the public
                // codec surface. Surfaces keyframe layout bugs,
                // delta-opcode truncation, decompression-bomb
                // oversize, pixel-count mismatch — none of which
                // the per-GOP CRC alone catches.
                let mut decoder = ZmbzDecoder::new_with_pixel_format(
                    g.gop_width,
                    g.gop_height,
                    header.pixel_format,
                );
                let frame_rgba_bytes = g.gop_width as usize * g.gop_height as usize * 4;
                let video_ok = match decoder.decode_gop_atomic(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed,
                    g.video.keyframe_decompressed,
                    k.saturating_sub(1) as u32,
                ) {
                    Ok(frames) => {
                        frames.len() == k as usize
                            && frames.iter().all(|f| f.pixels.len() == frame_rgba_bytes)
                    }
                    Err(_) => false,
                };

                // Audio: per-codec sanity check. The GOP-level CRC-32C
                // over (gop_video_payload ‖ gop_audio_payload) already
                // covers encoded-byte integrity, so this only confirms
                // the decompressed payload looks right for the
                // declared codec. For Opus/Pcm there's no continuous
                // stream-magic like FLAC's `fLaC`, so we use a
                // presence check (any non-empty decompressed payload
                // is valid). For `AudioCodec::None`, a non-empty
                // payload signals header/payload mismatch and is
                // treated as a hard fail. Full FLAC sample decode
                // is exercised by the
                // `flac_audio_pipeline_round_trip` integration test so
                // we don't repeat that work here — this is the "is
                // the audio payload wired up correctly" check.
                let audio_ok = !audio_present
                    || match decompress(
                        &g.audio.gop_audio_payload,
                        header.compression,
                        g.audio.gop_audio_uncompressed as usize,
                    ) {
                        Ok(buf) => match header.audio_codec {
                            // audio_present is true here (otherwise the
                            // `!audio_present` outer arm short-circuits
                            // to true). A non-empty payload with codec
                            // `None` is a header/payload contract
                            // violation — fail loudly.
                            AudioCodec::None => false,
                            AudioCodec::Flac => buf.starts_with(b"fLaC") && buf.len() >= 42,
                            // Opus packets begin with a 1-byte TOC
                            // header (RFC 6716). Pcm is raw samples.
                            // Both have no continuous stream-magic like
                            // `fLaC`, so a presence check (non-empty
                            // decompressed payload) is the strongest
                            // sanity we can do without a full decoder
                            // round-trip — the GOP-level CRC + the
                            // compression-decompress step already
                            // caught encoded-byte corruption above.
                            AudioCodec::Opus | AudioCodec::Pcm => !buf.is_empty(),
                        },
                        Err(_) => false,
                    };

                if video_ok && audio_ok {
                    emit!(
                        w,
                        "  [OK]   #{block_idx:>3}   G   K={k} frames, video={video_size} B, audio={audio_size} B"
                    );
                    ok_blocks += 1;
                } else {
                    let mut reasons = Vec::new();
                    if !video_ok {
                        reasons.push("video decode".to_string());
                    }
                    // `audio_ok` is `!audio_present || …`, so `!audio_ok`
                    // already guarantees `audio_present` — no need to
                    // re-cheque for it here. The reason string branches
                    // on `header.audio_codec` so an Opus/Pcm failure is
                    // not mislabelled as "FLAC magic / size" (the
                    // original bug this commit closes — see
                    // ROADMAP ).
                    if !audio_ok {
                        // audio_present is true here (otherwise the
                        // outer `audio_ok` arm short-circuits to
                        // true). A non-empty payload with codec
                        // `None` is a header/payload mismatch.
                        let audio_reason = match header.audio_codec {
                            AudioCodec::None => {
                                "audio payload present with codec=None (header/payload mismatch)"
                            }
                            AudioCodec::Flac => "audio decode (FLAC magic / size)",
                            AudioCodec::Opus => "audio decode (Opus payload empty)",
                            AudioCodec::Pcm => "audio decode (PCM payload empty)",
                        };
                        reasons.push(audio_reason.to_string());
                    }
                    let msg = format!(
                        "GopBlock #{block_idx} (K={k} frames): {} failed",
                        reasons.join(" + ")
                    );
                    emit!(
                        w,
                        "  [FAIL] #{block_idx:>3}   G   K={k} frames, video={video_size} B, audio={audio_size} B  ({})",
                        msg
                    );
                    failures.push(msg);
                    failed_blocks += 1;
                }

                // per-GOP dimension variant audit: if this GOP's
                // dimensions differ from the header, the
                // `FLAG_HAS_PER_GOP_VARIANTS` header bit (or one of the
                // §6.35 bits that also trigger `has_per_gop_variants()`)
                // MUST be set. A mismatch is a writer-contract violation.
                if (g.gop_width != header.width || g.gop_height != header.height)
                    && !header.flags.has_per_gop_variants()
                {
                    dim_mismatches.push(format!(
                        "GOP #{block_idx}: dimensions {}x{} differ from header {}x{} without \
                         FLAG_HAS_PER_GOP_VARIANTS (0x04) or §6.35 per-GOP bits set",
                        g.gop_width, g.gop_height, header.width, header.height
                    ));
                }

                // §6.35 per-GOP time/audio audit: compare against the
                // header's own values whenever this GOP's block is
                // present. A mismatch found when the corresponding
                // HeaderFlags bit is unset is a writer-contract
                // violation — the header advertises "not per-GOP-
                // varying" but this GOP disagrees.
                if let Some(ta) = &g.time_audio {
                    let fr_differs = ta.gop_framerate_num != header.framerate.num
                        || ta.gop_framerate_den != header.framerate.den;
                    let audio_differs = ta.gop_audio_codec != u8::from(header.audio_codec)
                        || ta.gop_audio_channels != header.audio_channels
                        || ta.gop_audio_sample_rate != header.audio_sample_rate
                        || ta.gop_audio_bits_per_sample != header.audio_bits_per_sample;

                    if fr_differs && !header.flags.has_per_gop_framerate() {
                        fr_mismatches.push(format!(
                            "GOP #{block_idx}: framerate {}/{} differs from header {}/{} \
                             without PER_GOP_FRAMERATE flag set",
                            ta.gop_framerate_num,
                            ta.gop_framerate_den,
                            header.framerate.num,
                            header.framerate.den
                        ));
                    }
                    if audio_differs && !header.flags.has_per_gop_audio() {
                        audio_mismatches.push(format!(
                            "GOP #{block_idx}: audio params differ from header without \
                             PER_GOP_AUDIO flag set"
                        ));
                    }
                    if verbose {
                        let flagged = (fr_differs && !header.flags.has_per_gop_framerate())
                            || (audio_differs && !header.flags.has_per_gop_audio());
                        emit!(
                            w,
                            "    time_audio: fr={}/{} audio_codec={} ch={} rate={} bits={}{}",
                            ta.gop_framerate_num,
                            ta.gop_framerate_den,
                            ta.gop_audio_codec,
                            ta.gop_audio_channels,
                            ta.gop_audio_sample_rate,
                            ta.gop_audio_bits_per_sample,
                            if flagged { "  [MISMATCH]" } else { "" }
                        );
                    }
                }
            }
            _ => {
                let flags_byte = block.flags_byte();
                let msg = format!(
                    "Block #{block_idx}: unknown ContainerBlock variant (flags byte 0x{flags_byte:02X})"
                );
                emit!(w, "  [FAIL] #{block_idx:>3}   ?   {msg}");
                failures.push(msg);
                failed_blocks += 1;
            }
        }
    }

    let audit_failed =
        !fr_mismatches.is_empty() || !audio_mismatches.is_empty() || !dim_mismatches.is_empty();
    if audit_failed {
        emit!(w, "");
        emit!(
            w,
            "Per-GOP audit: {} dimension + {} framerate + {} audio mismatch(es) across {total_blocks} GOPs",
            dim_mismatches.len(),
            fr_mismatches.len(),
            audio_mismatches.len()
        );
        if verbose {
            for m in dim_mismatches
                .iter()
                .chain(fr_mismatches.iter())
                .chain(audio_mismatches.iter())
            {
                emit!(w, "  -> {m}");
            }
        }
    }

    emit!(w, "");
    if failed_blocks == 0 && !audit_failed {
        emit!(
            w,
            "OK: {ok_blocks}/{total_blocks} blocks clean; {total_frames} frames walked; .zmbc file is bit-rot-free."
        );
        Ok(())
    } else {
        if failed_blocks > 0 {
            emit!(
                w,
                "FAIL: {failed_blocks}/{total_blocks} blocks corrupted; {total_frames} frames walked."
            );
            for entry in &failures {
                emit!(w, "  -> {entry}");
            }
        }
        Err(format!(
            "verify FAILED: {failed_blocks}/{total_blocks} blocks corrupted{}",
            if audit_failed {
                format!(
                    "; {} time/audio audit mismatch(es)",
                    fr_mismatches.len() + audio_mismatches.len()
                )
            } else {
                String::new()
            }
        ))
    }
}
