//! `verify` subcommand — fourcc-chunked block-level integrity + codec-shape
//! sanity check.
//!
//! This module owns:
//!
//! - `run_verify` / `run_verify_with_writer` — the CLI entry points
//!   that open the file, walk fourcc chunks via `read_chunk`, verify
//!   each chunk's CRC-32C, decode video/audio payloads, and report
//!   `[OK]/[FAIL]` per GOP.
//!
//! See the [`Verify`](crate::cli::Commands::Verify) variant in
//! `Commands` for the high-level contract. The `&mut W: Write`
//! shape pins the wording — locking the printed surface against
//! future regressions is what the test suite in `main.rs`
//! `#[cfg(test)]` blocks verifies.

use std::fs::File;
use std::io::{BufReader, Cursor, Write};

use zmbc_core::{
    chunk::{read_chunk, read_chunk_header, read_chunk_payload, verify_chunk_crc},
    decompress_audio, read_container_block, AudioCodec, ContainerBlock, GopStreamDecoder,
    PixelFormat, ZmbcHeader, ZmbzDecoder, ZmbzError,
};

use crate::info::{compression_name, emit, pixel_format_name};

pub(crate) fn run_verify(path: &str, verbose: bool) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    run_verify_with_writer(path, verbose, &mut stdout)
}

/// Walk every fourcc chunk in `path`, verifying per-chunk CRC-32C +
/// per-GOP video + audio decode. See `Verify` in `Commands` for
/// the contract; the writer variant exists to make the per-line
/// output byte-stable under test.
///
/// `Ok(())`            — every chunk walked clean (file is
///                        bit-rot-free end-to-end).
/// `Err(summary)`      — at least one chunk failed. Per-chunk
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
    let mut reader = BufReader::new(file);

    // ── 1. Read ZMBC header chunk ─────────────────────────────────────
    let (hdr_name, hdr_content) =
        read_chunk(&mut reader).map_err(|e| format!("read header chunk: {e}"))?;
    if &hdr_name != b"ZMBC" {
        return Err(format!(
            "first chunk is '{}', expected 'ZMBC'",
            String::from_utf8_lossy(&hdr_name)
        ));
    }
    if hdr_content.len() < (zmbc_core::HEADER_SIZE - 4) {
        return Err(format!(
            "header content too short: {} bytes (expected {})",
            hdr_content.len(),
            zmbc_core::HEADER_SIZE - 4
        ));
    }

    // Parse header: prepend MAGIC to the content so
    // ZmbcHeader::read (which expects HEADER_SIZE bytes starting with MAGIC)
    // works unchanged.
    let mut full_hdr = Vec::with_capacity(zmbc_core::HEADER_SIZE);
    full_hdr.extend_from_slice(b"ZMBC");
    full_hdr.extend_from_slice(&hdr_content[..zmbc_core::HEADER_SIZE - 4]);
    let header =
        ZmbcHeader::read(&mut Cursor::new(&full_hdr)).map_err(|e| format!("bad header: {e}"))?;

    // ── 2. Header summary ────────────────────────────────────────────
    let file_size = reader.get_ref().metadata().map(|m| m.len()).unwrap_or(0);
    let at_start_index = true; // §E.7: at-start ZIDX is the only layout

    emit!(w, "=== VERIFY: {path} ===");
    emit!(w, "Magic:                ZMBC (fourcc-chunked)");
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
        "Index:                fourcc-chunked (ZIDX at start §E.7)"
    );
    emit!(
        w,
        "Integrity:            per-chunk CRC-32C (no global stream CRC)"
    );
    emit!(w, "File Size:            {} bytes", file_size);
    emit!(w, "");
    emit!(w, "Per-chunk walk (CRC + decode):");

    // ── 3. Per-chunk walk ────────────────────────────────────────────
    let mut total_blocks: usize = 0;
    let mut ok_blocks: usize = 0;
    let mut failed_blocks: usize = 0;
    let mut total_frames: u32 = 0;
    let mut failures: Vec<String> = Vec::new();
    let mut fr_mismatches: Vec<String> = Vec::new();
    let mut audio_mismatches: Vec<String> = Vec::new();
    let mut dim_mismatches: Vec<String> = Vec::new();
    // §6.35 Opus span audit: DIAGNOSTIC ONLY, deliberately never folded into
    // `audit_failed`. The decoders now fit a GOP's PCM to its R.8 span, so an
    // off-by-one table (the relative-vs-absolute encoder defect) plays
    // correctly — the file is not broken, only stale. This is how you find
    // that stale bucket from the CLI instead of by playing every file.
    let mut opus_span_mismatches: Vec<String> = Vec::new();

    // Time/audio block expectation from header flags.
    let expect_time_audio = header.flags.has_per_gop_time_audio_block();

    loop {
        // Peek at the next chunk header name without consuming the payload.
        let chunk_hdr = match read_chunk_header(&mut reader) {
            Ok(h) => h,
            Err(ZmbzError::Io(ref e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                break; // clean EOF
            }
            Err(e) => return Err(format!("read chunk header at block {total_blocks}: {e}")),
        };

        match &chunk_hdr.name {
            b"GOP\0" => {
                total_blocks += 1;
                let block_idx = total_blocks - 1;

                // Read payload + verify CRC.
                let gop_content = match read_chunk_payload(&mut reader, chunk_hdr.length) {
                    Ok(c) => c,
                    Err(e) => {
                        let msg = format!("GOP #{block_idx}: read payload: {e}");
                        emit!(w, "  [FAIL] #{block_idx:>3}   G   {msg}");
                        failures.push(msg);
                        failed_blocks += 1;
                        break;
                    }
                };
                let mut crc_failed = false;
                if let Err(e) = verify_chunk_crc(&chunk_hdr, &gop_content) {
                    let msg = format!("GOP #{block_idx}: {e}");
                    emit!(w, "  [FAIL] #{block_idx:>3}   G   {msg}");
                    failures.push(msg);
                    failed_blocks += 1;
                    crc_failed = true;
                }

                // Parse GopBlock from content via read_container_block.
                let g = match read_container_block(
                    &mut Cursor::new(&gop_content),
                    block_idx as u64,
                    header.flags.has_per_gop_pixel_format(),
                    expect_time_audio,
                ) {
                    Ok(Some(block)) => match block {
                        ContainerBlock::Gop(g) => g,
                    },
                    Ok(None) => {
                        let msg = format!("GOP #{block_idx}: empty payload");
                        emit!(w, "  [FAIL] #{block_idx:>3}   G   {msg}");
                        failures.push(msg);
                        failed_blocks += 1;
                        continue;
                    }
                    Err(e) => {
                        let msg = format!("GOP #{block_idx}: parse: {e}");
                        emit!(w, "  [FAIL] #{block_idx:>3}   G   {msg}");
                        failures.push(msg);
                        failed_blocks += 1;
                        continue;
                    }
                };

                let k = g.frame_count;
                // Captured BEFORE the increment: R.8 spans are computed at a
                // GOP's absolute start frame, and `floor` is non-linear, so the
                // position in the file is part of the answer.
                let gop_start_frame = total_frames;
                total_frames += k as u32;
                let video_size = g.video.gop_video_payload.len();
                let audio_size = g.audio.gop_audio_payload.len();
                let audio_present = !g.audio.gop_audio_payload.is_empty();

                // Video decode.  When the file has per-GOP pixel formats
                //, each GOP was
                // potentially encoded with a different pixel format
                // (e.g. PAL8 for low-colour GOPs inside an XRGB8888
                // file).  Respect the per-GOP field; fall back to the
                // header's global pixel format otherwise.
                let gop_pf = if let Some(fmt_byte) = g.gop_pixel_format {
                    PixelFormat::try_from(fmt_byte).unwrap_or(header.pixel_format)
                } else {
                    header.pixel_format
                };
                let mut decoder =
                    ZmbzDecoder::new_with_pixel_format(g.gop_width, g.gop_height, gop_pf);
                let frame_rgba_bytes = g.gop_width as usize * g.gop_height as usize * 4;
                // D7: walk the GOP one frame at a time — peak memory is one
                // RGBA frame, not the whole GOP (~2 GiB at 4K 32bpp).
                let n_minus_one = k.saturating_sub(1) as u32;
                let video_ok = match decoder.decompress_gop(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed,
                    g.video.keyframe_decompressed,
                    n_minus_one,
                ) {
                    Ok(body) => {
                        let mut stream = GopStreamDecoder::new(
                            &mut decoder,
                            &body,
                            g.video.keyframe_decompressed,
                            n_minus_one,
                        );
                        let mut n = 0usize;
                        loop {
                            match stream.try_next() {
                                Ok(Some(f)) if f.pixels.len() == frame_rgba_bytes => n += 1,
                                Ok(None) => break n == k as usize,
                                _ => break false,
                            }
                        }
                    }
                    Err(_) => false,
                };

                // Audio sanity check (per codec). §R.9: raw-audio files
                // (FLAG_AUDIO_PAYLOAD_RAW) carry the native FLAC/Opus
                // stream verbatim — no zlib/zstd decompress; legacy files
                // decompress as before.
                let audio_ok = !audio_present
                    || match decompress_audio(
                        &g.audio.gop_audio_payload,
                        header.compression,
                        header.flags.has_audio_payload_raw(),
                        // D2: the declared u32 is untrusted.
                        header.gop_audio_cap(
                            gop_start_frame,
                            g.frame_count,
                            g.audio.gop_audio_uncompressed,
                        ),
                    ) {
                        Ok(buf) => match header.audio_codec {
                            AudioCodec::None => false,
                            AudioCodec::Flac => buf.starts_with(b"fLaC") && buf.len() >= 42,
                            AudioCodec::Opus | AudioCodec::Pcm => !buf.is_empty(),
                        },
                        Err(_) => false,
                    };

                if video_ok && audio_ok {
                    if !crc_failed {
                        let dim_flag =
                            if g.gop_width != header.width || g.gop_height != header.height {
                                "  [MULTI-RES]"
                            } else {
                                ""
                            };
                        emit!(
                            w,
                            "  [OK]   #{block_idx:>3}   G   K={k} frames  {}x{}  video={video_size} B  audio={audio_size} B{}",
                            g.gop_width, g.gop_height, dim_flag
                        );
                        ok_blocks += 1;
                    }
                } else if !crc_failed {
                    let mut reasons = Vec::new();
                    if !video_ok {
                        reasons.push("video decode".to_string());
                    }
                    if !audio_ok {
                        let audio_reason = match header.audio_codec {
                            AudioCodec::None => "audio payload present with codec=None",
                            AudioCodec::Flac => "audio decode (FLAC magic / size)",
                            AudioCodec::Opus => "audio decode (Opus payload empty)",
                            AudioCodec::Pcm => "audio decode (PCM payload empty)",
                        };
                        reasons.push(audio_reason.to_string());
                    }
                    let msg = format!(
                        "GOP #{block_idx} (K={k} frames): {} failed",
                        reasons.join(" + ")
                    );
                    emit!(
                        w,
                        "  [FAIL] #{block_idx:>3}   G   K={k} frames  {}x{}  video={video_size} B  audio={audio_size} B  ({msg})",
                        g.gop_width, g.gop_height
                    );
                    failures.push(msg);
                    failed_blocks += 1;
                }

                // FORMAT.md: `gop_width` / `gop_height` MUST be <= the
                // header's. Only the `!=` audit below existed, so a GOP
                // *larger* than the header was labelled `[MULTI-RES]` and
                // passed — the one direction that is never legal, because a
                // `--multi-res` header stores `max(widths)`/`max(heights)`.
                // Oversize dims size a framebuffer the header gave no warning
                // of, so this is a hard failure, not an audit warning.
                if g.gop_width > header.width || g.gop_height > header.height {
                    let msg = format!(
                        "GOP #{block_idx}: dimensions {}x{} exceed header {}x{} \
                         (a GOP must never be larger than the header)",
                        g.gop_width, g.gop_height, header.width, header.height
                    );
                    emit!(w, "  [FAIL] #{block_idx:>3}   G   {msg}");
                    failures.push(msg);
                    failed_blocks += 1;
                }

                // per-GOP dimension audit.
                if (g.gop_width != header.width || g.gop_height != header.height)
                    && !header.flags.has_per_gop_variants()
                {
                    dim_mismatches.push(format!(
                        "GOP #{block_idx}: dimensions {}x{} differ from header {}x{}",
                        g.gop_width, g.gop_height, header.width, header.height
                    ));
                }

                // §6.35 per-GOP time/audio audit.
                if let Some(ta) = &g.time_audio {
                    let fr_differs = ta.gop_framerate_num != header.framerate.num
                        || ta.gop_framerate_den != header.framerate.den;
                    let audio_differs = ta.gop_audio_codec != u8::from(header.audio_codec)
                        || ta.gop_audio_channels != header.audio_channels
                        || ta.gop_audio_sample_rate != header.audio_sample_rate
                        || ta.gop_audio_bits_per_sample != header.audio_bits_per_sample;

                    if fr_differs && !header.flags.has_per_gop_framerate() {
                        fr_mismatches.push(format!(
                            "GOP #{block_idx}: framerate differs from header without PER_GOP_FRAMERATE flag"
                        ));
                    }
                    if audio_differs && !header.flags.has_per_gop_audio() {
                        audio_mismatches.push(format!(
                            "GOP #{block_idx}: audio params differ from header without PER_GOP_AUDIO flag"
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

                // §6.35 Opus span audit (diagnostic — see the accumulator).
                // `gop_audio_samples` must be the R.8 floor span at this GOP's
                // ABSOLUTE start frame, which is the slot a player schedules
                // for it. An encoder that sized the GOP relative to its own
                // first frame is off by one; anything wider is a different bug.
                if let Some(op) = &g.opus_packets {
                    let fit = zmbc_core::fit_gop_span(
                        op,
                        gop_start_frame as u64,
                        k,
                        header.framerate,
                        header.audio_sample_rate,
                    );
                    if fit.verdict != zmbc_core::SpanVerdict::Exact {
                        opus_span_mismatches.push(format!(
                            "GOP #{block_idx} (frames {}..{}): gop_audio_samples={} vs \
                             R.8 span {} ({:+}, {:?})",
                            gop_start_frame,
                            gop_start_frame + k as u32,
                            fit.declared,
                            fit.expected,
                            fit.delta,
                            fit.verdict,
                        ));
                    }
                }
            }
            b"ZIDX" => {
                // Read index content + verify CRC.
                let idx_content = read_chunk_payload(&mut reader, chunk_hdr.length)
                    .map_err(|e| format!("read ZIDX payload: {e}"))?;
                if let Err(e) = verify_chunk_crc(&chunk_hdr, &idx_content) {
                    let msg = format!("ZIDX index: {e}");
                    emit!(w, "  [FAIL] IDX   {msg}");
                    failures.push(msg);
                    failed_blocks += 1;
                }

                if at_start_index {
                    // §E.7: `u32 entry_count` + 5-byte entries, no sentinel.
                    if idx_content.len() < 4 {
                        emit!(
                            w,
                            "  [FAIL] IDX   index content too short ({} bytes)",
                            idx_content.len()
                        );
                        failed_blocks += 1;
                    } else {
                        let count =
                            u32::from_le_bytes(idx_content[0..4].try_into().unwrap()) as usize;
                        let expected = 4 + count * 5;
                        if expected <= idx_content.len() {
                            emit!(w, "  [OK]   IDX   {count} entries (5-byte §E.7 at-start)");
                            ok_blocks += 1;
                        } else {
                            emit!(
                                w,
                                "  [FAIL] IDX   {count} entries × 5B need {expected} bytes, have {}",
                                idx_content.len()
                            );
                            failed_blocks += 1;
                        }
                    }
                    total_blocks += 1;
                    // §E.7: ZIDX sits at the START — GOPs and META follow.
                    continue;
                } else {
                    // Legacy at-EOF ZIDX with ZMBC sentinel.
                    if idx_content.len() < 4 {
                        emit!(
                            w,
                            "  [FAIL] IDX   index content too short ({} bytes)",
                            idx_content.len()
                        );
                        failed_blocks += 1;
                    } else {
                        let sentinel = &idx_content[idx_content.len() - 4..];
                        let m = (idx_content.len() - 4) / 4;
                        if sentinel == b"ZMBC" {
                            emit!(w, "  [OK]   IDX   {m} entries + ZMBC sentinel");
                            ok_blocks += 1;
                        } else {
                            emit!(
                                w,
                                "  [FAIL] IDX   bad sentinel: {:02X?} (expected ZMBC)",
                                sentinel
                            );
                            failed_blocks += 1;
                        }
                        total_blocks += 1;
                    }
                    break; // legacy ZIDX is always last
                }
            }
            b"META" => {
                // Metadata chunk: verify CRC, skip content.
                let meta_content = read_chunk_payload(&mut reader, chunk_hdr.length)
                    .map_err(|e| format!("read META payload: {e}"))?;
                if let Err(e) = verify_chunk_crc(&chunk_hdr, &meta_content) {
                    emit!(w, "  [FAIL] META  {e}");
                    failed_blocks += 1;
                } else {
                    emit!(w, "  [OK]   META  {} bytes", meta_content.len());
                    ok_blocks += 1;
                }
                total_blocks += 1;
            }
            _ => {
                // Unknown chunk: skip by length (forward-compatible).
                let _ = read_chunk_payload(&mut reader, chunk_hdr.length);
            }
        }
    }

    // ── 4. Audit summary ─────────────────────────────────────────────
    let audit_failed =
        !fr_mismatches.is_empty() || !audio_mismatches.is_empty() || !dim_mismatches.is_empty();
    if audit_failed {
        emit!(w, "");
        emit!(
            w,
            "Per-GOP audit: {} dimension + {} framerate + {} audio mismatch(es) across {total_blocks} GOPs",
            dim_mismatches.len(), fr_mismatches.len(), audio_mismatches.len()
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

    // Diagnostic only. `[WARN]`, never `[FAIL]`, and deliberately NOT folded
    // into `audit_failed`: the decoders fit these GOPs to their span, so the
    // file plays correctly and must keep verifying clean. Re-encoding merely
    // clears the warning.
    if !opus_span_mismatches.is_empty() {
        emit!(w, "");
        emit!(
            w,
            "  [WARN] Opus span audit: {} of {total_blocks} GOP(s) declare a §6.35 sample \
             count that is not the R.8 span (decoders fit to the span; re-encode to clear)",
            opus_span_mismatches.len()
        );
        if verbose {
            for m in &opus_span_mismatches {
                emit!(w, "  -> {m}");
            }
        }
    }

    emit!(w, "");
    if failed_blocks == 0 && !audit_failed {
        emit!(
            w,
            "OK: {ok_blocks}/{total_blocks} chunks clean; {total_frames} frames walked; .zmbc file is bit-rot-free."
        );
        Ok(())
    } else {
        if failed_blocks > 0 {
            emit!(
                w,
                "FAIL: {failed_blocks}/{total_blocks} chunks corrupted; {total_frames} frames walked."
            );
            for entry in &failures {
                emit!(w, "  -> {entry}");
            }
        }
        Err(format!(
            "verify FAILED: {failed_blocks}/{total_blocks} chunks corrupted{}",
            if audit_failed {
                format!(
                    "; {} dim + {} time/audio audit mismatch(es)",
                    dim_mismatches.len(),
                    fr_mismatches.len() + audio_mismatches.len()
                )
            } else {
                String::new()
            }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zmbc_core::{
        chunk::write_chunk, CompressionType, Framerate, GopAudioStream, GopBlock, GopOpusPackets,
        GopTimeAudio, HeaderFlags, PixelFormat, ZmbzEncoder,
    };

    /// Build a one-GOP Opus `.zmbc` whose §6.35 table declares
    /// `declared_samples` for a GOP whose R.8 span is something else.
    ///
    /// `verify` never decodes Opus (its audio check is "payload non-empty"),
    /// so the payload bytes need only be present and consistent with the
    /// table's packet count — it is the ARITHMETIC under audit here.
    fn build_opus_zmbc(frame_count: u16, framerate: Framerate, declared_samples: u32) -> Vec<u8> {
        let (width, height) = (16u16, 16u16);
        let pixel_format = PixelFormat::Rgb565;
        let compression = CompressionType::Zstd;

        let header = zmbc_core::ZmbcHeader {
            width,
            height,
            pixel_format,
            compression,
            audio_codec: zmbc_core::AudioCodec::Opus,
            audio_channels: 2,
            audio_sample_rate: 48_000,
            audio_bits_per_sample: 16,
            framerate,
            frame_count: frame_count as u32,
            // PER_GOP_AUDIO is what makes the reader expect the §6.35
            // time/audio block — and the Opus packet table is only parsed
            // when that block declares Opus, so it is required here.
            flags: HeaderFlags::EMPTY
                .with_audio_payload_raw(true)
                .with_per_gop_audio(true),
            display_aspect_ratio: zmbc_core::PAR_SQUARE,
            gop_count: 0,
        };
        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();
        let header_content = header_buf[4..].to_vec();

        let mut encoder = ZmbzEncoder::new(width, height, pixel_format, compression);
        let frames: Vec<Vec<u8>> = (0..frame_count)
            .map(|f| {
                let c: u16 = (f << 5) | 0x1F;
                c.to_le_bytes()
                    .iter()
                    .cycle()
                    .take(width as usize * height as usize * 2)
                    .copied()
                    .collect()
            })
            .collect();
        let slices: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        let video = encoder.encode_gop_atomic_video(&slices, None).unwrap();

        // One byte per packet — enough to be non-empty and self-consistent.
        let packet_count = GopOpusPackets::packets_for_samples(declared_samples as usize);
        let audio = GopAudioStream {
            gop_audio_compressed: packet_count as u32,
            gop_audio_uncompressed: declared_samples * 2 * 2,
            gop_audio_payload: vec![0xAA; packet_count],
        };
        let block = GopBlock::with_audio(frame_count, video, audio, width, height, 0xFF)
            .with_time_audio(Some(GopTimeAudio {
                gop_framerate_num: framerate.num,
                gop_framerate_den: framerate.den,
                gop_audio_codec: u8::from(zmbc_core::AudioCodec::Opus),
                gop_audio_channels: 2,
                gop_audio_sample_rate: 48_000,
                gop_audio_bits_per_sample: 16,
            }))
            .with_opus_packets(Some(GopOpusPackets {
                pre_skip: 312,
                gop_audio_samples: declared_samples,
                packet_lens: vec![1u16; packet_count],
            }));
        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).unwrap();

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();
        write_chunk(&mut buf, b"GOP\0", &block_bytes).unwrap();
        buf
    }

    fn verify_to_string(bytes: &[u8], verbose: bool) -> (Result<(), String>, String) {
        let dir = std::env::temp_dir().join(format!(
            "zmbc_verify_span_{}_{:p}",
            std::process::id(),
            bytes
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.zmbc");
        std::fs::write(&path, bytes).unwrap();
        let mut out: Vec<u8> = Vec::new();
        let r = run_verify_with_writer(path.to_str().unwrap(), verbose, &mut out);
        let _ = std::fs::remove_dir_all(&dir);
        (r, String::from_utf8_lossy(&out).into_owned())
    }

    /// 30 fps at 48 kHz = 1600 samples/frame, so 3 frames span exactly 4800.
    const FR30: Framerate = Framerate { num: 30, den: 1 };

    /// A one-GOP video-only `.zmbc` whose header declares `hdr_w` x `hdr_h`
    /// but whose GOP lead-in stamps `gop_w` x `gop_h`.
    ///
    /// Bit 2 (`FLAG_HAS_PER_GOP_VARIANTS`) is set, since the dims differ from
    /// the header's — that is the contract the existing audit checks,
    /// and leaving it clear would make both cases fail for that reason
    /// instead of the one under test.
    fn build_zmbc_with_gop_dims(hdr_w: u16, hdr_h: u16, gop_w: u16, gop_h: u16) -> Vec<u8> {
        let pixel_format = PixelFormat::Rgb565;
        let compression = CompressionType::Zstd;
        let header = zmbc_core::ZmbcHeader {
            width: hdr_w,
            height: hdr_h,
            pixel_format,
            compression,
            audio_codec: zmbc_core::AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            audio_bits_per_sample: 0,
            framerate: FR30,
            frame_count: 1,
            flags: HeaderFlags::EMPTY.with_per_gop_variants(true),
            display_aspect_ratio: zmbc_core::PAR_SQUARE,
            gop_count: 1,
        };
        let mut header_buf = Vec::new();
        header.write(&mut header_buf).unwrap();

        // The payload is encoded at the GOP's own dims, so `verify`'s decode
        // step succeeds and the dimension audit is what is under test.
        let mut encoder = ZmbzEncoder::new(gop_w, gop_h, pixel_format, compression);
        let frame = vec![0u8; gop_w as usize * gop_h as usize * 2];
        let video = encoder
            .encode_gop_atomic_video(&[&frame[..]], None)
            .unwrap();
        let block = GopBlock::with_audio(1, video, GopAudioStream::default(), gop_w, gop_h, 0xFF);
        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).unwrap();

        let mut buf = Vec::new();
        write_chunk(&mut buf, b"ZMBC", &header_buf[4..]).unwrap();
        let mut zidx = Vec::new();
        zidx.extend_from_slice(&1u32.to_le_bytes());
        zidx.extend_from_slice(&((12 + block_bytes.len()) as u32).to_le_bytes());
        zidx.push(1u8);
        write_chunk(&mut buf, b"ZIDX", &zidx).unwrap();
        write_chunk(&mut buf, b"GOP\0", &block_bytes).unwrap();
        buf
    }

    /// FORMAT.md: `gop_width` MUST be <= the header's `width`. `verify` only
    /// compared the two for inequality, so a GOP *larger* than the header was
    /// labelled `[MULTI-RES]` and passed — the one direction that is never
    /// legal, since a `--multi-res` header stores `max(widths)`.
    #[test]
    fn verify_fails_a_gop_larger_than_the_header() {
        let (r, out) = verify_to_string(&build_zmbc_with_gop_dims(16, 16, 64, 64), true);
        assert!(
            r.is_err(),
            "a GOP larger than the header must fail verification: {out}"
        );
        assert!(
            out.contains("exceed") || out.contains("larger than"),
            "the report must name the violation: {out}"
        );
    }

    /// The legal direction must keep verifying clean: that is exactly what
    /// `--multi-res` produces for every input but the largest.
    #[test]
    fn verify_accepts_a_gop_smaller_than_the_header() {
        let (r, out) = verify_to_string(&build_zmbc_with_gop_dims(64, 64, 16, 16), true);
        assert!(
            r.is_ok(),
            "a GOP smaller than the header is legal (--multi-res): {out}"
        );
    }

    #[test]
    fn exact_opus_span_produces_no_warning() {
        let (r, out) = verify_to_string(&build_opus_zmbc(3, FR30, 4800), true);
        assert!(r.is_ok(), "a consistent file must verify clean: {out}");
        assert!(!out.contains("Opus span audit"), "got: {out}");
        assert!(out.contains("bit-rot-free"), "got: {out}");
    }

    /// The whole point of the diagnostic: a stale off-by-one file is FOUND,
    /// but still verifies clean — the decoders fit it to its span, so it
    /// plays correctly and must not be reported as corrupt.
    #[test]
    fn off_by_one_opus_span_warns_without_failing() {
        let (r, out) = verify_to_string(&build_opus_zmbc(3, FR30, 4801), true);
        assert!(
            r.is_ok(),
            "an off-by-one span is a stale-encoder warning, not a failure: {out}"
        );
        assert!(out.contains("[WARN] Opus span audit"), "got: {out}");
        assert!(
            !out.contains("[FAIL]"),
            "the span audit must never emit [FAIL]: {out}"
        );
        assert!(
            out.contains("bit-rot-free"),
            "the clean summary must survive the warning: {out}"
        );
        // --verbose names the offending GOP and the exact divergence.
        assert!(out.contains("frames 0..3"), "got: {out}");
        assert!(out.contains("4801"), "got: {out}");
        assert!(out.contains("Rounding"), "got: {out}");
    }

    #[test]
    fn span_audit_detail_is_verbose_only() {
        let (_, quiet) = verify_to_string(&build_opus_zmbc(3, FR30, 4801), false);
        assert!(quiet.contains("[WARN] Opus span audit"), "got: {quiet}");
        assert!(
            !quiet.contains("gop_audio_samples="),
            "per-GOP detail belongs behind --verbose: {quiet}"
        );
    }
}
