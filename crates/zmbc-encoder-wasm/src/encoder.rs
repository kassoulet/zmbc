//! AVI → .zmbc conversion pipeline.
//!
//! Takes raw AVI bytes, demuxes video + audio chunks, decodes ZMBV frames,
//! re-encodes as .zmbc with GOP-atomic video + per-frame FLAC audio.

use std::io::{Cursor, Write};
use zmbc_avi::avi::{self, AviReader};
use zmbc_avi::zoom::detect_zoom_content_from_rgba_frames;
use zmbv_decoder::Decoder;

/// Known DOS display resolutions used to validate detected zoom bases.
const DOS_RESOLUTIONS: [(u16, u16); 6] = [
    (320, 200),
    (320, 240),
    (320, 400),
    (360, 240),
    (640, 400),
    (640, 480),
];

/// Number of frames to sample for content-based zoom detection.
const ZOOM_SAMPLE_COUNT: usize = 5;

/// Progress-reporting phase windows (fractions of total work).
///
/// The encoder runs three sequential phases before the first progress
/// callback would otherwise fire:
///   1. First pass — cheap chunk count + audio collect (no decode).
///   2. Zoom probe — decodes up to ~5/6 of the stream to detect
///      pre-scaled captures. This is the long silent stretch that made
///      large files look hung (e.g. 3+ minutes on the-wild-bunch.avi).
///   3. Streaming GOP encode — the actual re-encode pass.
///
/// Progress is reported inside each phase so the bar moves continuously:
///   [0.00, START)         initial tick (first pass)
///   [START,  PROBE_END)   zoom probe
///   [PROBE_END, 1.00)     streaming GOP encode
const PROGRESS_PROBE_START: f64 = 0.02;
const PROGRESS_PROBE_END: f64 = 0.42;
use zmbc_core::chunk::write_chunk;
use zmbc_core::{
    compute_pcm_frame_offsets, AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock,
    GopVideoStream, HeaderFlags, PixelFormat, ZmbzEncoder,
};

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
            gop_size: 256,
            metadata: Vec::new(),
        }
    }
}

/// Convert a complete AVI file buffer (containing a ZMBV video stream) to
/// a .zmbc buffer.
///
/// Uses a streaming GOP pipeline: only one GOP's worth of decoded frames
/// is held in WASM heap at any time, instead of decoding all frames before
/// re-encoding. This reduces peak memory from `N × frame_bytes` to
/// `K × frame_bytes + overhead` where K = GOP size (default 256).
///
/// `progress_callback` is called after each GOP with a fraction 0.0–1.0.
pub fn encode_avi(
    avi_bytes: &[u8],
    options: &EncodeOptions,
    mut progress_callback: Option<&mut dyn FnMut(f64)>,
) -> Result<Vec<u8>, String> {
    // Initial tick so the bar leaves 0% immediately, before the first pass.
    if let Some(ref mut cb) = progress_callback {
        cb(PROGRESS_PROBE_START * 0.5);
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

    // ── 4. Content-based integer-zoom detection ─────────────────────────
    // The AVI header dimensions may be a pre-scaled capture (e.g. 640×400
    // that is actually a 2× scaled 320×200 source). Sample decoded RGBA
    // frames and look for N×N repeating pixel blocks to decide.
    //
    // The probe decodes most of the stream, so progress is forwarded into
    // the [PROGRESS_PROBE_START, PROGRESS_PROBE_END) window — otherwise
    // large files show a frozen bar for minutes before the first GOP.
    let (header_w, header_h, zoom_factor) = {
        let mut map_probe = |f: f64| {
            if let Some(ref mut cb) = progress_callback {
                let clamped = f.clamp(0.0, 1.0);
                cb(PROGRESS_PROBE_START + (PROGRESS_PROBE_END - PROGRESS_PROBE_START) * clamped);
            }
        };
        match detect_zoom_from_avi(avi_bytes, w, h, total_frames, Some(&mut map_probe)) {
            Ok(Some((base_w, base_h))) => {
                eprintln!(
                    "[encoder-wasm] content-detect rescale: {}x{} → {}x{} ({}× zoom)",
                    w,
                    h,
                    base_w,
                    base_h,
                    w / base_w
                );
                (base_w, base_h, (w / base_w) as usize)
            }
            _ => (w, h, 1usize),
        }
    };

    // Probe phase finished — park the bar at the probe-window ceiling so the
    // GOP phase continues from here (keeps the bar strictly monotonic even
    // though the probe only decodes ~5/6 of the stream).
    if let Some(ref mut cb) = progress_callback {
        cb(PROGRESS_PROBE_END);
    }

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

    // Footer-index entries carry per-GOP frame counts (8-byte entries,
    // FLAG_INDEX_FRAME_COUNTS) so backward seeks can jump straight to the
    // containing GOP instead of decoding from block 0.
    let header_flags = HeaderFlags::EMPTY
        .with_footer_index(true)
        .with_index_frame_counts(true);
    let header = zmbc_core::ZmbcHeader {
        width: header_w,
        height: header_h,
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

    // write META chunk after header if metadata was provided.
    if !options.metadata.is_empty() {
        let meta = zmbc_core::Metadata::from_pairs(&options.metadata);
        let meta_content = zmbc_core::write_metadata(&meta);
        if !meta_content.is_empty() {
            write_chunk(&mut out, b"META", &meta_content)
                .map_err(|e| format!("write META chunk: {e}"))?;
        }
    }

    // Re-open reader for the streaming decode+encode pass.
    let (mut reader, _, _) = AviReader::open(Cursor::new(avi_bytes))?;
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
        let bpp_bytes = bytes_per_pixel_for_bpp(zmbv_decoder.bpp());
        let raw = if zoom_factor > 1 {
            nearest_neighbor_downscale_raw(
                &raw,
                w as usize,
                h as usize,
                bpp_bytes,
                header_w as usize,
                header_h as usize,
            )
        } else {
            raw
        };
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

            // Encode video
            let mut encoder =
                ZmbzEncoder::new(header_w, header_h, pixel_format, options.compression);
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
                header_w,
                header_h,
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

            // Reset for next GOP
            gop_frames.clear();

            gop_idx += 1;
            if let Some(ref mut cb) = progress_callback {
                let gop_frac = gop_idx as f64 / total_gops as f64;
                // Map GOP progress into the [PROGRESS_PROBE_END, 1.0) window
                // so the overall bar stays monotonic with the probe phase.
                cb(PROGRESS_PROBE_END + (1.0 - PROGRESS_PROBE_END) * gop_frac);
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

        let mut encoder = ZmbzEncoder::new(header_w, header_h, pixel_format, options.compression);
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
            header_w,
            header_h,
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

    // ── 6. Footer index as ZIDX fourcc chunk ────────────────────
    // Entries are the current 8-byte form (`u32 size | u16 frame_count |
    // u16 reserved`) matching the FLAG_INDEX_FRAME_COUNTS header bit set
    // above.
    let end_offset = out.len() as u32;
    let mut index_content = Vec::with_capacity(gop_offsets.len() * 8 + 4);
    for i in 0..gop_offsets.len() {
        let gop_size = if i + 1 < gop_offsets.len() {
            gop_offsets[i + 1] - gop_offsets[i]
        } else {
            end_offset - gop_offsets[i]
        };
        let frame_count = gop_frame_counts.get(i).copied().unwrap_or(0);
        index_content.extend_from_slice(&gop_size.to_le_bytes());
        index_content.extend_from_slice(&frame_count.to_le_bytes());
        index_content.extend_from_slice(&0u16.to_le_bytes()); // reserved
    }
    index_content.extend_from_slice(b"ZMBC"); // sentinel
    write_chunk(&mut out, b"ZIDX", &index_content)
        .map_err(|e| format!("write index chunk: {e}"))?;

    Ok(out)
}

/// Detect integer zoom by sampling decoded RGBA frames from the AVI.
/// Returns the base (downscaled) dimensions if a consistent zoom factor
/// is found, otherwise `None`.
fn detect_zoom_from_avi(
    avi_bytes: &[u8],
    width: u16,
    height: u16,
    total_frames: u32,
    mut progress: Option<&mut dyn FnMut(f64)>,
) -> Result<Option<(u16, u16)>, String> {
    if total_frames == 0 || width == 0 || height == 0 {
        return Ok(None);
    }

    // Sample positions spread across the stream, avoiding the very
    // first/last frames.
    let mut sample_indices: Vec<usize> = (1..=ZOOM_SAMPLE_COUNT)
        .map(|i| {
            let fraction = i as f64 / (ZOOM_SAMPLE_COUNT as f64 + 1.0);
            ((total_frames as f64 * fraction) as usize).min(total_frames as usize - 1)
        })
        .collect();
    sample_indices.sort();
    sample_indices.dedup();

    let (mut reader, _, _) = AviReader::open(Cursor::new(avi_bytes))?;
    let mut decoder = Decoder::new(width, height);
    let mut samples: Vec<Vec<u8>> = Vec::new();
    let mut frame_idx: usize = 0;

    // Throttle probe progress callbacks: ~100 ticks total regardless of file
    // size, so large files don't flood postMessage with a per-frame message.
    let total = total_frames.max(1) as usize;
    let progress_step = (total / 100).max(1);

    while let Some((tag, payload)) = reader.next_chunk()? {
        if &tag != b"00dc" && &tag != b"00db" {
            continue;
        }
        // Skip DOSBox "screen unchanged" zero-length markers.
        if payload.is_empty() {
            continue;
        }

        let frame = decoder
            .decode(&payload)
            .map_err(|e| format!("zoom probe decode error at frame {frame_idx}: {e}"))?;

        if sample_indices.contains(&frame_idx) {
            samples.push(frame.rgba);
        }

        frame_idx += 1;
        if let Some(ref mut cb) = progress {
            // Emit only on step boundaries (plus the final frame of the probe
            // window) to keep the progress stream smooth but bounded.
            if frame_idx % progress_step == 0 || frame_idx >= total.saturating_sub(1) {
                cb(frame_idx as f64 / total as f64);
            }
        }
        if frame_idx > sample_indices.last().copied().unwrap_or(0) {
            break;
        }
    }

    let zoom = detect_zoom_content_from_rgba_frames(&samples, width as usize, height as usize);
    Ok(zoom.and_then(|n| {
        let base_w = width / (n as u16);
        let base_h = height / (n as u16);
        if DOS_RESOLUTIONS
            .iter()
            .any(|&(w, h)| w == base_w && h == base_h)
        {
            Some((base_w, base_h))
        } else {
            None
        }
    }))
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
    options: &EncodeOptions,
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

    // Compress the FLAC stream with zlib or zstd
    let compressed = match options.compression {
        CompressionType::Zlib => {
            let level = if options.zlib_level == 0 {
                6
            } else {
                options.zlib_level as u32
            };
            let mut e =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(level));
            e.write_all(&flac_bytes)
                .map_err(|e| format!("zlib audio: {e}"))?;
            e.finish().map_err(|e| format!("zlib finish: {e}"))?
        }
        CompressionType::Zstd => {
            let level = if options.zstd_level == 0 {
                19
            } else {
                options.zstd_level
            };
            zstd::encode_all(&flac_bytes as &[u8], level).map_err(|e| format!("zstd audio: {e}"))?
        }
    };

    let gop_audio_compressed = compressed.len() as u32;

    Ok(GopAudioStream {
        gop_audio_compressed,
        gop_audio_uncompressed,
        gop_audio_payload: compressed,
    })
}
