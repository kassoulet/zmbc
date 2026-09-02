//! AVI → .zmbc conversion pipeline.
//!
//! Takes raw AVI bytes, demuxes video + audio chunks, decodes ZMBV frames,
//! re-encodes as .zmbc with GOP-atomic video + per-frame FLAC audio.

use std::io::Cursor;
use zmbc_avi::avi::{self, AviReader};
use zmbc_avi::zoom::{detect_zoom, gop_integer_zoom_factor, is_dos_resolution};
use zmbc_core::chunk::write_chunk;
use zmbc_core::{
    compute_pcm_frame_offsets, AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock,
    GopVideoStream, HeaderFlags, PixelFormat, ZmbzEncoder,
};
use zmbv_decoder::Decoder;

/// Options for the AVI → .zmbc conversion.
pub struct EncodeOptions {
    pub compression: CompressionType,
    pub zstd_level: i32,
    pub zlib_level: i32,
    pub gop_size: u32,
    /// metadata entries to write into the META chunk.
    /// Each entry is a `(key, value)` pair stored as `key=value\0` in the chunk.
    pub metadata: Vec<(String, String)>,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            compression: CompressionType::Zlib,
            zstd_level: 19,
            zlib_level: 6,
            gop_size: 255,
            metadata: Vec::new(),
        }
    }
}

/// §E.7 defensive invariant: the number of GOPs actually sealed and
/// written must equal the reserved ZIDX entry count
/// (`ceil(total_frames / gop_size)`). Every one of the `total_frames`
/// frames belongs to exactly one GOP (greedy full flushes + the trailing
/// partial GOP), so a mismatch means the pass-1 count and the GOP seal
/// sites have drifted apart — a silent wrong-sized index (zero-padded or
/// truncated) would otherwise be written and only break at decode time.
/// Extracted as a pure check so it is unit-testable without running the
/// encode pipeline.
fn check_gop_count_invariant(
    written_gops: usize,
    reserved_gops: u32,
    total_frames: u32,
    gop_size: u32,
) -> Result<(), String> {
    if written_gops as u32 == reserved_gops {
        return Ok(());
    }
    Err(format!(
        "ZIDX reservation invariant violated: sealed {written_gops} GOP(s) but reserved \
         {reserved_gops} for {total_frames} frames @ gop_size {gop_size} — the pass-1 frame \
         count and the GOP seal sites must agree (encode bug)"
    ))
}

/// Convert a complete AVI file buffer (containing a ZMBV video stream) to
/// a .zmbc buffer.
///
/// Uses a streaming GOP pipeline: only one GOP's worth of decoded frames
/// is held in WASM heap at any time, instead of decoding all frames before
/// re-encoding. This reduces peak memory from `N × frame_bytes` to
/// `K × frame_bytes + overhead` where K = GOP size (default 255).
///
/// `progress_callback` is called after each GOP with a fraction 0.0–1.0.
pub fn encode_avi(
    avi_bytes: &[u8],
    options: &EncodeOptions,
    mut progress_callback: Option<&mut dyn FnMut(f64)>,
) -> Result<Vec<u8>, String> {
    // Initial tick so the bar leaves 0% immediately, before the first pass.
    if let Some(ref mut cb) = progress_callback {
        cb(0.01);
    }

    // ── 1. Parse AVI header ─────────────────────────────────────────────
    let (mut reader, avi_info, audio_info) = AviReader::open(Cursor::new(avi_bytes))?;

    if !avi::is_zmbv_fourcc(&avi_info.codec_fourcc) {
        let fourcc_str = std::str::from_utf8(&avi_info.codec_fourcc).unwrap_or("????");
        return Err(format!(
            "not a ZMBV-encoded AVI: codec fourcc = '{fourcc_str}' (expected 'ZMBV')"
        ));
    }

    // NOTE: pixel_format is derived from the AVI header's BITMAPINFO
    // (bit_count + biCompression), which can be WRONG — ffmpeg/DOSBox
    // often writes 32 bpp in the AVI header even when the ZMBV stream
    // actually uses 16 bpp or another format. The CORRECT pixel format
    // comes from the ZMBV keyframe stream's fmt byte, read by the ZMBV
    // decoder. We parse the AVI header format as a best-effort guess
    // for early validation, then overwrite it with the actual decoder
    // format after decoding the first keyframe (below, step 3).
    // detect_pixel_format returns None for unknown bit_counts so we
    // never guess — the stream's first keyframe always knows best.
    let mut pixel_format = avi_info
        .pixel_format_fmt
        .and_then(Decoder::fmt_to_pixel_format)
        .unwrap_or(PixelFormat::Xrgb8888);

    let framerate = Framerate {
        num: avi_info.fps_num,
        den: avi_info.fps_den,
    };

    let w = avi_info.width;
    let h = avi_info.height;

    // ── 2. First pass: count chunks + collect audio + save first chunk ──
    // Cheap scan: read chunk headers/lengths without decoding.
    let mut video_count: u32 = 0;
    let mut audio_chunks: Vec<Vec<u8>> = Vec::new();
    let mut first_chunk: Option<Vec<u8>> = None;

    while let Some((tag, payload)) = reader.next_chunk()? {
        if &tag == b"00dc" || &tag == b"00db" {
            // Zero-length video chunks are DOSBox "screen unchanged"
            // markers (the frame is identical to the previous one).
            // ffmpeg's AVI demuxer drops them entirely, so we must too —
            // otherwise the ZMBV decoder fails with EmptyFrame and the
            // transcode aborts (e.g. the-wild-bunch.avi, andropolis.avi).
            if payload.is_empty() {
                continue;
            }
            video_count += 1;
            if first_chunk.is_none() {
                first_chunk = Some(payload);
            }
        } else if tag[2..4] == *b"wb" || tag[2..4] == *b"bd" {
            audio_chunks.push(payload);
        }
    }

    if video_count == 0 {
        return Err("AVI contains 0 video frames".into());
    }
    let total_frames = video_count;

    // ── 3. Decode first keyframe to get real pixel format ──────────────
    // The AVI header's biBitCount often reports 32 even when the stream
    // uses 16 bpp (RGB565) or 24 bpp. We must decode the first keyframe
    // to discover the actual format before writing the .zmbc header.
    if let Some(ref chunk) = first_chunk {
        let mut decoder = Decoder::new(w, h);
        decoder
            .decode(chunk)
            .map_err(|e| format!("first frame decode: {e}"))?;

        let actual_fmt = decoder.pixel_format_fmt();
        pixel_format = Decoder::fmt_to_pixel_format(actual_fmt)
            .ok_or_else(|| format!("unsupported ZMBV pixel format from stream: {actual_fmt}"))?;
    }

    // ── 4. Per-GOP integer-zoom candidate ───────────────────────
    // The AVI header dimensions may be a pre-scaled capture (e.g. 640×400
    // that is actually a 2× scaled 320×200 source). The zoom decision is
    // NOT made from a probe-time sample — the old approach decoded ~5/6 of
    // the stream before the first GOP (a frozen progress bar on large
    // files), and a solid intro could starve the sample entirely. Instead,
    // when each GOP is sealed during the encode pass, EVERY frame of that
    // GOP votes (see `seal_gop_zoom`): solid frames abstain, the rest look
    // for N×N uniform blocks, and the GOP is downscaled nearest-neighbour
    // to the DOS candidate base only if its content confirms it. Candidate
    // sources are exact DOS resolutions that are also an integer multiple
    // ≥ 2 of a smaller DOS base (e.g. 640×400 → 320×200); non-candidates
    // (native VESA like 800×600) are never downscaled.
    let src_w = w;
    let src_h = h;
    let zoom_base: Option<(u16, u16)> = if is_dos_resolution(src_w, src_h) {
        detect_zoom(src_w, src_h, true)
    } else {
        None
    };

    // ── 5. Audio processing (if present) ────────────────────────────────
    // Use the audio chunks collected in the first pass (small, ~5 MB for
    // typical captures — negligible compared to video frame buffers).
    let audio_codec = match (&audio_info, audio_chunks.is_empty()) {
        (Some(_), false) => AudioCodec::Flac,
        _ => AudioCodec::None,
    };

    let gop_audio_params: Option<(u32, u8, u8)> = audio_info
        .as_ref()
        .map(|audio| {
            if audio.bits_per_sample != 16 {
                return Err(format!(
                    "unsupported audio bit depth: {} bps; only 16-bit PCM is supported",
                    audio.bits_per_sample
                ));
            }
            Ok((audio.sample_rate, audio.channels, audio.bits_per_sample))
        })
        .transpose()?;

    // Pre-compute PCM data + per-frame offsets once (pure floor math on
    // sample_rate/framerate — no frame-content dependency). The offsets
    // are shared across all GOPs and don't need per-GOP recalculation.
    let (pcm_data, pcm_offsets): (Vec<u8>, Vec<(usize, usize)>) =
        if let (Some(audio), false) = (&audio_info, audio_chunks.is_empty()) {
            let pcm = avi::concat_audio_chunks(&audio_chunks);
            let frame_len = 2 * (audio.channels as usize);
            if !pcm.len().is_multiple_of(frame_len) {
                return Err(format!(
                    "PCM data length {} not aligned to frame size {} ({}ch × 16-bit)",
                    pcm.len(),
                    frame_len,
                    audio.channels,
                ));
            }
            let total_samples = pcm.len() / frame_len;
            let offsets = compute_pcm_frame_offsets(total_samples, framerate, audio.sample_rate);
            (pcm, offsets)
        } else {
            (Vec::new(), Vec::new())
        };

    // ── 5. Streaming GOP encode ─────────────────────────────────────────
    // Second pass: decode frames one at a time, collect raw frames per GOP,
    // and encode each GOP immediately when full. Only one GOP's worth of
    // decoded pixel data lives in memory at any moment.
    let gop_size_usize = options.gop_size.max(1) as usize;
    let total_gops = (total_frames as usize).div_ceil(gop_size_usize) as u32;

    // Build header now that we know pixel_format and total_frames.
    let audio_channels = audio_info.as_ref().map(|a| a.channels).unwrap_or(0);
    let audio_sample_rate = audio_info.as_ref().map(|a| a.sample_rate).unwrap_or(0);
    let audio_bps = audio_info.as_ref().map(|a| a.bits_per_sample).unwrap_or(0);

    // ZIDX index entries carry per-GOP frame counts. §E.7: the ZIDX
    // chunk is reserved right after the header and rewritten in place once
    // all GOPs are written (readers find the GOP stream end from the Σ of
    // entry sizes; META is appended after the GOPs). The header `gop_count`
    // u24 is back-patched after the ZIDX rewrite.
    // §R.9: FLAC audio payloads are stored raw (no zlib/zstd wrapper), so
    // set FLAG_AUDIO_PAYLOAD_RAW whenever the file carries audio.
    let mut header_flags = HeaderFlags::EMPTY;
    if audio_codec != AudioCodec::None {
        header_flags = header_flags.with_audio_payload_raw(true);
    }
    let header = zmbc_core::ZmbcHeader {
        width: src_w,
        height: src_h,
        pixel_format,
        compression: options.compression,
        audio_codec,
        audio_channels,
        audio_sample_rate,
        framerate,
        frame_count: total_frames,
        flags: header_flags,
        audio_bits_per_sample: audio_bps,
        display_aspect_ratio: zmbc_core::header::PAR_SQUARE,
        gop_count: 0, // back-patched after the ZIDX rewrite
    };

    // wrap header content (32 bytes = 36-byte header minus 4-byte MAGIC)
    // in a ZMBC chunk. The MAGIC is now the chunk fourcc at byte 0.
    let mut out = Vec::new();
    let mut header_bytes = Vec::new();
    header
        .write(&mut header_bytes)
        .map_err(|e| format!("header write: {e}"))?;
    let header_content = &header_bytes[4..]; // strip MAGIC
    write_chunk(&mut out, b"ZMBC", header_content)
        .map_err(|e| format!("write header chunk: {e}"))?;

    // §E.7: reserve the ZIDX chunk right after the header (fixed size,
    // rewritten in place at the end). The size is EXACT and known in
    // advance: total_frames is counted in the first pass, GOPs seal only
    // when full or on the last frame, so the entry count is exactly
    // ceil(total_frames / gop_size) — the reservation is never padded and
    // the chunk is rewritten in place at its exact size (no tail move).
    let zidx_content_len =
        4 + (total_frames as usize).div_ceil(gop_size_usize) * zmbc_core::INDEX_ENTRY_SIZE_AT_START;
    let zidx_content_offset = out.len() + zmbc_core::chunk::CHUNK_HEADER_SIZE;
    {
        let header = zmbc_core::chunk::ChunkHeader {
            name: *b"ZIDX",
            length: zidx_content_len as u32,
            crc32c: 0, // placeholder — rewritten below
        };
        header
            .write(&mut out)
            .map_err(|e| format!("write ZIDX placeholder header: {e}"))?;
        out.resize(out.len() + zidx_content_len, 0);
    }

    // metadata is written AFTER the GOPs (appended), so §E.7
    // readers can find it past the GOP stream end computed from the index.
    let meta_content: Option<Vec<u8>> = if !options.metadata.is_empty() {
        let meta = zmbc_core::Metadata::from_pairs(&options.metadata);
        // `options.metadata` is arbitrary JS strings from the
        // studio/upload UI. A NUL (or an '=' in a key) would produce a META
        // chunk `read_metadata` refuses to parse, so reject it here with a
        // message the caller can surface instead of writing a broken file.
        let content = zmbc_core::write_metadata(&meta).map_err(|e| format!("write META: {e}"))?;
        if content.is_empty() {
            None
        } else {
            Some(content)
        }
    } else {
        None
    };

    // Re-open reader for the streaming decode+encode pass.
    let (mut reader, _, _) = AviReader::open(Cursor::new(avi_bytes))?;
    // set true when any GOP is downscaled → FLAG_HAS_PER_GOP_VARIANTS.
    let mut any_downscaled = false;
    let mut zmbv_decoder = Decoder::new(w, h);
    let mut gop_frames: Vec<Vec<u8>> = Vec::with_capacity(gop_size_usize);
    let mut gop_offsets: Vec<u32> = Vec::new();
    let mut gop_frame_counts: Vec<u16> = Vec::new();
    let mut global_frame_idx: usize = 0;
    let mut gop_idx: u32 = 0;

    while let Some((tag, payload)) = reader.next_chunk()? {
        if &tag != b"00dc" && &tag != b"00db" {
            continue;
        }
        // DOSBox writes zero-length video chunks as "screen unchanged"
        // markers; ffmpeg's demuxer drops them (verified: ffprobe reads
        // 17367 frames from a 17368-chunk the-wild-bunch.avi). Skipping
        // keeps the .zmbc frame count aligned with the CLI/ffmpeg path.
        if payload.is_empty() {
            continue;
        }

        zmbv_decoder
            .decode(&payload)
            .map_err(|e| format!("frame {global_frame_idx} decode error: {e}"))?;

        let raw = zmbv_decoder
            .raw_frame_ref()
            .ok_or_else(|| {
                format!("frame {global_frame_idx}: no raw frame after decode (no keyframe yet)")
            })?
            .to_vec();
        gop_frames.push(raw);
        global_frame_idx += 1;

        // When GOP is full or this is the last frame, encode and flush.
        let gop_full = gop_frames.len() >= gop_size_usize;
        let is_last = global_frame_idx >= total_frames as usize;

        if gop_full || is_last {
            let gop_frame_count = gop_frames.len() as u16;
            let frame_end = global_frame_idx;
            let frame_start = frame_end.saturating_sub(gop_frames.len());

            // Palette: borrow from decoder state (persists across GOPs).
            let palette_ref = if pixel_format == PixelFormat::Pal8 {
                Some(zmbv_decoder.palette_ref())
            } else {
                None
            };
            let palette_owned: Option<[u8; 768]> = palette_ref.copied();

            // per-GOP integer-zoom decision — vote over ALL frames
            // of this GOP (raw layout, `bpp` bytes per pixel) and downscale
            // nearest-neighbour when the content confirms the DOS base.
            let (gop_w, gop_h, sealed_frames) = seal_gop_zoom(
                std::mem::take(&mut gop_frames),
                src_w,
                src_h,
                zmbv_decoder.bpp(),
                bytes_per_pixel_for_bpp(zmbv_decoder.bpp()),
                palette_owned,
                zoom_base,
            );
            gop_frames = sealed_frames;
            if gop_w != src_w || gop_h != src_h {
                any_downscaled = true;
                eprintln!(
                    "[encoder-wasm] GOP {gop_idx} content-detect rescale: {src_w}x{src_h} \
                     → {gop_w}x{gop_h} ({}× zoom)",
                    src_w / gop_w
                );
            }

            // Encode video
            let mut encoder = ZmbzEncoder::new(gop_w, gop_h, pixel_format, options.compression);
            if options.compression == CompressionType::Zstd {
                encoder.set_zstd_level(options.zstd_level);
            } else {
                encoder.set_zlib_level(options.zlib_level);
            }

            let gop_frames_refs: Vec<&[u8]> = gop_frames.iter().map(|f| f.as_slice()).collect();
            let gop_video_stream: GopVideoStream = encoder
                .encode_gop_atomic_video(&gop_frames_refs, palette_ref)
                .map_err(|e| format!("GOP at frame {frame_start}: encode error: {e}"))?;

            // Encode audio for this GOP's frame range
            let gop_audio_stream = if let Some((sample_rate, channels, _bits)) = gop_audio_params {
                if pcm_offsets.is_empty() {
                    GopAudioStream::default()
                } else {
                    let slices = slice_audio_for_gop(
                        &pcm_data,
                        &pcm_offsets,
                        channels,
                        frame_start,
                        frame_end,
                    )?;
                    encode_gop_audio(&slices, sample_rate, channels, options)?
                }
            } else {
                GopAudioStream::default()
            };

            // Write GOP block to output and track its offset
            let gop = GopBlock::with_audio(
                gop_frame_count,
                gop_video_stream,
                gop_audio_stream,
                gop_w,
                gop_h,
                zmbc_core::header::PAR_SQUARE,
            );
            // wrap GOP in a GOP\0 chunk.
            let mut gop_bytes = Vec::new();
            gop.write(&mut gop_bytes)
                .map_err(|e| format!("GOP serialize at {frame_start}: {e}"))?;
            gop_offsets.push(out.len() as u32);
            gop_frame_counts.push(gop_frame_count);
            write_chunk(&mut out, b"GOP\0", &gop_bytes)
                .map_err(|e| format!("write GOP chunk at {frame_start}: {e}"))?;

            // Reset for next GOP (seal_gop_zoom consumed the old buffer)
            gop_frames = Vec::with_capacity(gop_size_usize);

            gop_idx += 1;
            if let Some(ref mut cb) = progress_callback {
                // No probe phase anymore: per-GOP progress spans the whole
                // bar, ending at exactly 1.0 on the last GOP.
                cb(gop_idx as f64 / total_gops as f64);
            }
        }
    }

    // Safety: flush any trailing partial GOP (shouldn't happen with the last-frame
    // check above, but guard against edge cases).
    if !gop_frames.is_empty() {
        let gop_frame_count = gop_frames.len() as u16;
        let frame_end = global_frame_idx;
        let frame_start = frame_end.saturating_sub(gop_frames.len());

        let palette_ref = if pixel_format == PixelFormat::Pal8 {
            Some(zmbv_decoder.palette_ref())
        } else {
            None
        };
        let palette_owned: Option<[u8; 768]> = palette_ref.copied();

        // per-GOP integer-zoom decision (same as the main loop).
        let (gop_w, gop_h, sealed_frames) = seal_gop_zoom(
            std::mem::take(&mut gop_frames),
            src_w,
            src_h,
            zmbv_decoder.bpp(),
            bytes_per_pixel_for_bpp(zmbv_decoder.bpp()),
            palette_owned,
            zoom_base,
        );
        gop_frames = sealed_frames;
        if gop_w != src_w || gop_h != src_h {
            any_downscaled = true;
            eprintln!(
                "[encoder-wasm] GOP {gop_idx} content-detect rescale: {src_w}x{src_h} \
                 → {gop_w}x{gop_h} ({}× zoom)",
                src_w / gop_w
            );
        }

        let mut encoder = ZmbzEncoder::new(gop_w, gop_h, pixel_format, options.compression);
        if options.compression == CompressionType::Zstd {
            encoder.set_zstd_level(options.zstd_level);
        } else {
            encoder.set_zlib_level(options.zlib_level);
        }

        let gop_frames_refs: Vec<&[u8]> = gop_frames.iter().map(|f| f.as_slice()).collect();
        let gop_video_stream = encoder
            .encode_gop_atomic_video(&gop_frames_refs, palette_ref)
            .map_err(|e| format!("trailing GOP at frame {frame_start}: encode error: {e}"))?;

        let gop_audio_stream = if let Some((sample_rate, channels, _bits)) = gop_audio_params {
            if pcm_offsets.is_empty() {
                GopAudioStream::default()
            } else {
                let slices =
                    slice_audio_for_gop(&pcm_data, &pcm_offsets, channels, frame_start, frame_end)?;
                encode_gop_audio(&slices, sample_rate, channels, options)?
            }
        } else {
            GopAudioStream::default()
        };

        let gop = GopBlock::with_audio(
            gop_frame_count,
            gop_video_stream,
            gop_audio_stream,
            gop_w,
            gop_h,
            zmbc_core::header::PAR_SQUARE,
        );
        // wrap GOP in a GOP\0 chunk.
        let mut gop_bytes = Vec::new();
        gop.write(&mut gop_bytes)
            .map_err(|e| format!("trailing GOP serialize: {e}"))?;
        gop_offsets.push(out.len() as u32);
        gop_frame_counts.push(gop_frame_count);
        write_chunk(&mut out, b"GOP\0", &gop_bytes)
            .map_err(|e| format!("write trailing GOP chunk: {e}"))?;
    }

    // §E.7 defensive invariant: the reservation above is exactly
    // ceil(total_frames / gop_size) entries and every one of the
    // total_frames frames belongs to exactly one GOP, so the sealed count
    // MUST equal the reserved one. The expected count is derived from the
    // reserved chunk bytes themselves — self-consistent even if the
    // reservation formula ever changes (the desktop encoder's +1-GOP
    // estimate margin is exactly the kind of drift this guards against).
    // Fail loudly here instead of silently writing a wrong-sized
    // (zero-padded or truncated) index that would only break at decode time.
    let reserved_gops = (zidx_content_len - 4) / zmbc_core::INDEX_ENTRY_SIZE_AT_START;
    check_gop_count_invariant(
        gop_offsets.len(),
        reserved_gops as u32,
        total_frames,
        options.gop_size,
    )?;

    // ── 6. Rewrite the reserved §E.7 ZIDX chunk in place ───────────────
    // Content: `u32 entry_count` + count × 5-byte entries (`u32 size | u8
    // frame_count`). No ZMBC sentinel. The reservation above is exactly
    // ceil(total_frames / gop_size) and GOPs are flushed only when full or
    // on the last frame, so the actual entry count always equals the
    // reserved one — the chunk is written at its exact size with **no zero
    // padding** in or after it (verified e2e), and the first GOP starts
    // immediately at the chunk's end.
    let end_offset = out.len() as u32;
    let mut index_content = vec![0u8; zidx_content_len];
    index_content[..4].copy_from_slice(&(gop_offsets.len() as u32).to_le_bytes());
    for i in 0..gop_offsets.len() {
        let gop_size = if i + 1 < gop_offsets.len() {
            gop_offsets[i + 1] - gop_offsets[i]
        } else {
            end_offset - gop_offsets[i]
        };
        let frame_count = gop_frame_counts.get(i).copied().unwrap_or(0);
        let off = 4 + i * zmbc_core::INDEX_ENTRY_SIZE_AT_START;
        index_content[off..off + 4].copy_from_slice(&gop_size.to_le_bytes());
        index_content[off + 4] = frame_count.min(u8::MAX as u16) as u8;
    }
    let crc = zmbc_core::chunk::compute_chunk_crc(&index_content);
    let header = zmbc_core::chunk::ChunkHeader {
        name: *b"ZIDX",
        length: zidx_content_len as u32,
        crc32c: crc,
    };
    let hdr_start = zidx_content_offset - zmbc_core::chunk::CHUNK_HEADER_SIZE;
    out[hdr_start..hdr_start + 12].copy_from_slice(&serialize_chunk_header(header)?);
    out[zidx_content_offset..zidx_content_offset + zidx_content_len]
        .copy_from_slice(&index_content);

    // ── 6b. Back-patch the ZMBC header's gop_count u24 ────────────────
    // Header content offset 0x1D (file offset 0x29 = 12 + 0x1D); recompute
    // the ZMBC chunk CRC (bytes 8..12) from the patched header content.
    let gop_count = gop_offsets.len() as u32;
    let mut hc = header_content.to_vec();
    // back-patch the header flags byte (content offset 0x1B = flat
    // offset 31) with FLAG_HAS_PER_GOP_VARIANTS when any GOP was
    // downscaled — the header chunk is written before the GOPs, so this is
    // patched here alongside the gop_count u24.
    let final_flags = header_flags.with_per_gop_variants(any_downscaled);
    hc[27] = final_flags.as_byte();
    hc[0x1D..0x20].copy_from_slice(&[
        (gop_count & 0xFF) as u8,
        ((gop_count >> 8) & 0xFF) as u8,
        ((gop_count >> 16) & 0xFF) as u8,
    ]);
    let header_crc = zmbc_core::chunk::compute_chunk_crc(&hc);
    out[0x29..0x2C].copy_from_slice(&hc[0x1D..0x20]);
    out[0x27] = hc[27]; // flags byte
    out[8..12].copy_from_slice(&header_crc.to_le_bytes());

    // ── 7. Append META after the GOP stream (§E.7) ─────────────────────
    if let Some(mc) = meta_content {
        if !mc.is_empty() {
            write_chunk(&mut out, b"META", &mc).map_err(|e| format!("write META chunk: {e}"))?;
        }
    }

    Ok(out)
}

/// Serialize a [`ChunkHeader`] to its 12 canonical bytes.
fn serialize_chunk_header(h: zmbc_core::chunk::ChunkHeader) -> Result<[u8; 12], String> {
    let mut buf = [0u8; 12];
    buf[..4].copy_from_slice(&h.name);
    buf[4..8].copy_from_slice(&h.length.to_le_bytes());
    buf[8..12].copy_from_slice(&h.crc32c.to_le_bytes());
    Ok(buf)
}

/// Bytes per pixel for the ZMBV decoder's `bpp` value.
fn bytes_per_pixel_for_bpp(bpp: u8) -> usize {
    match bpp {
        8 => 1,
        15 | 16 => 2,
        24 => 3,
        32 => 4,
        _ => 4,
    }
}

/// Nearest-neighbour downscale of a raw pixel buffer. `src_w`/`src_h`
/// are the source dimensions, `dst_w`/`dst_h` the desired output
/// dimensions. `bpp_bytes` is the size of one pixel in bytes.
fn nearest_neighbor_downscale_raw(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    bpp_bytes: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<u8> {
    if dst_w == src_w && dst_h == src_h {
        return src.to_vec();
    }
    let mut dst = Vec::with_capacity(dst_w * dst_h * bpp_bytes);
    for y in 0..dst_h {
        let src_y = (y * src_h / dst_h).min(src_h - 1);
        for x in 0..dst_w {
            let src_x = (x * src_w / dst_w).min(src_w - 1);
            let src_off = (src_y * src_w + src_x) * bpp_bytes;
            dst.extend_from_slice(&src[src_off..src_off + bpp_bytes]);
        }
    }
    dst
}

/// per-GOP integer-zoom decision, shared by both GOP-seal sites.
///
/// Votes over ALL raw frames of the GOP (solid frames abstain) via the
/// shared detector in `zmbc-avi`; when a strict majority confirms the DOS
/// candidate base, every frame is downscaled nearest-neighbour to
/// (base_w, base_h). Returns the GOP dims + the (possibly downscaled)
/// frames. A 4× vote on flat 640×400 content can't rescale to a nonsense
/// 160×100 because the factor must land exactly on the candidate base.
#[allow(clippy::too_many_arguments)]
fn seal_gop_zoom(
    frames: Vec<Vec<u8>>,
    src_w: u16,
    src_h: u16,
    bpp: u8,
    bpp_bytes: usize,
    palette: Option<[u8; 768]>,
    zoom_base: Option<(u16, u16)>,
) -> (u16, u16, Vec<Vec<u8>>) {
    let Some((base_w, base_h)) = zoom_base else {
        return (src_w, src_h, frames);
    };
    let Some(n) = gop_integer_zoom_factor(
        &frames,
        src_w as usize,
        src_h as usize,
        bpp,
        palette.as_ref(),
    ) else {
        return (src_w, src_h, frames);
    };
    let n = n as u16;
    if n < 2 || !src_w.is_multiple_of(n) || !src_h.is_multiple_of(n) {
        return (src_w, src_h, frames);
    }
    let (bw, bh) = (src_w / n, src_h / n);
    if (bw, bh) != (base_w, base_h) || !is_dos_resolution(bw, bh) {
        return (src_w, src_h, frames);
    }
    let scaled = frames
        .into_iter()
        .map(|f| {
            nearest_neighbor_downscale_raw(
                &f,
                src_w as usize,
                src_h as usize,
                bpp_bytes,
                bw as usize,
                bh as usize,
            )
        })
        .collect();
    (bw, bh, scaled)
}

/// Slice PCM data into per-frame byte ranges for a specific GOP.
/// Uses pre-computed `offsets` (shared across all GOPs, computed once).
/// `frame_start` and `frame_end` are indices into the full video.
fn slice_audio_for_gop(
    pcm_data: &[u8],
    offsets: &[(usize, usize)],
    channels: u8,
    frame_start: usize,
    frame_end: usize,
) -> Result<Vec<Vec<u8>>, String> {
    let frame_len = 2 * (channels as usize); // 16-bit PCM only

    if frame_end > offsets.len() {
        return Err(format!(
            "frame range [{frame_start}, {frame_end}) exceeds PCM offset count {}",
            offsets.len()
        ));
    }

    let mut slices = Vec::with_capacity(frame_end - frame_start);
    for (start, end) in &offsets[frame_start..frame_end] {
        let byte_start = start * frame_len;
        let byte_end = end * frame_len;
        let slice = pcm_data[byte_start..byte_end].to_vec();
        slices.push(slice);
    }

    Ok(slices)
}

/// Encode per-frame PCM slices as FLAC, then produce a compressed
/// `GopAudioStream`.
fn encode_gop_audio(
    per_frame_pcm: &[Vec<u8>],
    sample_rate: u32,
    channels: u8,
    _options: &EncodeOptions,
) -> Result<GopAudioStream, String> {
    use flacenc::bitsink::ByteSink;
    use flacenc::component::BitRepr;
    use flacenc::config::Encoder;
    use flacenc::error::Verify;
    use flacenc::source::MemSource;

    let mut all_pcm: Vec<i32> = Vec::new();
    for (i, slice) in per_frame_pcm.iter().enumerate() {
        if slice.is_empty() {
            continue;
        }
        // Expect 16-bit LE PCM
        let samples: Vec<i32> = slice
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
            .collect();
        // Validate that the slice length is consistent with 16-bit stereo
        if slice.len() % (2 * channels as usize) != 0 {
            return Err(format!(
                "audio slice {i}: {} bytes not aligned to {}ch × 16-bit",
                slice.len(),
                channels
            ));
        }
        all_pcm.extend_from_slice(&samples);
    }

    if all_pcm.is_empty() {
        return Ok(GopAudioStream::default());
    }

    let gop_audio_uncompressed = (all_pcm.len() * 2) as u32;

    let source = MemSource::from_samples(
        &all_pcm,
        channels as usize,
        16, // bits per sample
        sample_rate as usize,
    );

    // Disable multithreading — flacenc's default `multithread: true` mode
    // uses `std::thread::available_parallelism()` which panics / returns
    // an I/O error on the wasm32-unknown-unknown target because the
    // number of hardware threads is not known in that environment.
    let mut enc_cfg = Encoder::default();
    enc_cfg.multithread = false;
    let verified = enc_cfg
        .into_verified()
        .map_err(|(_, e)| format!("flacenc config: {e}"))?;

    let flac_stream = flacenc::encode_with_fixed_block_size(&verified, source, 1024)
        .map_err(|e| format!("flacenc encode: {e}"))?;

    let mut sink = ByteSink::new();
    flac_stream
        .write(&mut sink)
        .map_err(|e| format!("flacenc ByteSink: {e}"))?;

    let flac_bytes = sink.into_inner();

    // §R.9: store the FLAC stream raw — no zlib/zstd wrapper. FLAC is
    // already entropy-coded, so the container compression bought ~1% or
    // less while costing a decode pass; the header's
    // FLAG_AUDIO_PAYLOAD_RAW flag tells decoders to skip decompression.
    let gop_audio_compressed = flac_bytes.len() as u32;

    Ok(GopAudioStream {
        gop_audio_compressed,
        gop_audio_uncompressed,
        gop_audio_payload: flac_bytes,
    })
}

#[cfg(test)]
mod zidx_invariant_tests {
    use super::check_gop_count_invariant;

    #[test]
    fn matching_gop_count_is_accepted() {
        assert!(check_gop_count_invariant(46, 46, 682, 15).is_ok());
        // gop_size 1 → every frame its own GOP.
        assert!(check_gop_count_invariant(682, 682, 682, 1).is_ok());
        // Empty-ish edge: 0 frames is rejected earlier; exact math still holds.
        assert!(check_gop_count_invariant(0, 0, 0, 15).is_ok());
    }

    #[test]
    fn under_written_gop_count_fails_loudly() {
        let err = check_gop_count_invariant(45, 46, 682, 15).unwrap_err();
        assert!(err.contains("ZIDX reservation invariant violated"), "{err}");
        assert!(err.contains("sealed 45 GOP(s)"), "{err}");
        assert!(err.contains("reserved 46"), "{err}");
    }

    #[test]
    fn over_written_gop_count_also_fails() {
        // More GOPs than reserved would panic the index write (out of
        // bounds) — the check must catch it before that.
        let err = check_gop_count_invariant(47, 46, 682, 15).unwrap_err();
        assert!(err.contains("sealed 47 GOP(s)"), "{err}");
        assert!(err.contains("reserved 46"), "{err}");
    }
}
