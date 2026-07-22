//! AVI → .zmbc conversion pipeline.
//!
//! Takes raw AVI bytes, demuxes video + audio chunks, decodes ZMBV frames,
//! re-encodes as .zmbc with GOP-atomic video + per-frame FLAC audio.

use crate::avi::{self, AviReader};
use crate::zmbv::Decoder;
use std::io::{Cursor, Write};
use zmbc_core::{
    compute_pcm_frame_offsets, AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock,
    GopVideoStream, HeaderFlags, PixelFormat, Trailer, ZmbzEncoder,
};

/// Options for the AVI → .zmbc conversion.
pub struct EncodeOptions {
    pub compression: CompressionType,
    pub zstd_level: i32,
    pub zlib_level: i32,
    pub gop_size: u32,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            compression: CompressionType::Zlib,
            zstd_level: 19,
            zlib_level: 6,
            gop_size: 256,
        }
    }
}

/// Convert a complete AVI file buffer (containing a ZMBV video stream) to
/// a .zmbc buffer.
///
/// `progress_callback` is called after each GOP with a fraction 0.0–1.0.
pub fn encode_avi(
    avi_bytes: &[u8],
    options: &EncodeOptions,
    mut progress_callback: Option<&mut dyn FnMut(f64)>,
) -> Result<Vec<u8>, String> {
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

    // ── 2. Read ALL chunks from movi (video + audio) ───────────────────
    let mut video_chunks: Vec<Vec<u8>> = Vec::new();
    let mut audio_chunks: Vec<Vec<u8>> = Vec::new();

    while let Some((tag, payload)) = reader.next_chunk()? {
        if &tag == b"00dc" || &tag == b"00db" {
            video_chunks.push(payload);
        } else if tag[2..4] == *b"wb" || tag[2..4] == *b"bd" {
            audio_chunks.push(payload);
        }
    }

    let frame_count = video_chunks.len() as u32;
    if frame_count == 0 {
        return Err("AVI contains 0 video frames".into());
    }

    // ── 3. Decode ZMBV frames ──────────────────────────────────────────
    let mut zmbv_decoder = Decoder::new(w, h);
    let mut raw_frames: Vec<Vec<u8>> = Vec::with_capacity(video_chunks.len());

    // We need to decode ALL frames to keep the stateful decoder consistent.
    // We collect the raw pixel buffers (in source pixel format) for re-encoding.
    for (i, chunk) in video_chunks.iter().enumerate() {
        zmbv_decoder
            .decode(chunk)
            .map_err(|e| format!("frame {i} decode error: {e}"))?;

        let raw = zmbv_decoder
            .raw_frame_ref()
            .ok_or_else(|| format!("frame {i}: no raw frame after decode (no keyframe yet)"))?
            .to_vec();
        raw_frames.push(raw);
    }

    // Override the AVI-header pixel format with the ACTUAL format from the
    // ZMBV bitstream — the AVI header often reports 32 bpp even when the
    // stream uses 16 bpp, which would cause a "truncated frame" error
    // because the encoder expects width*height*4 bytes per frame but the
    // decoded raw frame is only width*height*2 bytes.
    let actual_fmt = zmbv_decoder.pixel_format_fmt();
    pixel_format = Decoder::fmt_to_pixel_format(actual_fmt)
        .ok_or_else(|| format!("unsupported ZMBV pixel format from stream: {actual_fmt}"))?;

    // Palette (8bpp only)
    let palette: Option<[u8; 768]> = if pixel_format == PixelFormat::Pal8 {
        let mut pal = [0u8; 768];
        pal.copy_from_slice(zmbv_decoder.palette_ref());
        Some(pal)
    } else {
        None
    };

    // ── 4. Audio processing (if present) ────────────────────────────────
    let audio_codec = match (&audio_info, audio_chunks.is_empty()) {
        (Some(_), false) => AudioCodec::Flac,
        _ => AudioCodec::None,
    };

    // Validate and extract audio params. Only 16-bit PCM is supported.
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

    // Pre-compute PCM data + per-frame offsets once, shared across all GOPs.
    // This avoids recomputing the O(n) floor math per GOP and avoids
    // re-concatenating audio chunks for every GOP.
    let (pcm_data, pcm_offsets): (Vec<u8>, Vec<(usize, usize)>) =
        if let (Some(audio), false) = (&audio_info, audio_chunks.is_empty()) {
            let pcm = avi::concat_audio_chunks(&audio_chunks);
            let frame_len = 2 * (audio.channels as usize); // 16-bit PCM only
            if pcm.len() % frame_len != 0 {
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

    // ── 5. Split frames into GOPs and encode ────────────────────────────
    let mut gop_blocks: Vec<GopBlock> = Vec::new();
    let gop_size = options.gop_size.max(1) as usize;

    // Pre-calculate total GOP count so the progress callback can report
    // meaningful fractions even before all GOPs are encoded.
    let total_gops = raw_frames.len().div_ceil(gop_size);

    let mut frame_idx = 0usize;
    let mut gop_idx = 0u32;
    while frame_idx < raw_frames.len() {
        let end = (frame_idx + gop_size).min(raw_frames.len());
        let gop_frames: Vec<&[u8]> = raw_frames[frame_idx..end]
            .iter()
            .map(|f| f.as_slice())
            .collect();

        let gop_frame_count = gop_frames.len() as u16;
        // Palette must be passed for EVERY GOP's keyframe (pal8 only).
        // The ZmbzEncoder creates a fresh encoder per GOP and needs the
        // palette on every encode_gop_atomic_video call.
        let palette_ref = palette.as_ref();

        // Encode video
        let mut encoder = ZmbzEncoder::new(w, h, pixel_format, options.compression);
        if options.compression == CompressionType::Zstd {
            encoder.set_zstd_level(options.zstd_level);
        } else {
            encoder.set_zlib_level(options.zlib_level);
        }

        let gop_video_stream: GopVideoStream = encoder
            .encode_gop_atomic_video(&gop_frames, palette_ref)
            .map_err(|e| format!("GOP at frame {frame_idx}: encode error: {e}"))?;

        // Encode audio (per-frame FLAC slices for this GOP)
        let gop_audio_stream = if let Some((sample_rate, channels, _bits)) = gop_audio_params {
            if pcm_offsets.is_empty() {
                GopAudioStream::default()
            } else {
                let slices =
                    slice_audio_for_gop(&pcm_data, &pcm_offsets, channels, frame_idx, end)?;
                encode_gop_audio(&slices, sample_rate, channels, options)?
            }
        } else {
            GopAudioStream::default()
        };

        // Build GOP block
        let gop = GopBlock::with_audio(
            gop_frame_count,
            gop_video_stream,
            gop_audio_stream,
            w,
            h,
            zmbc_core::header::PAR_SQUARE, // gop_par: square pixels
        );
        gop_blocks.push(gop);
        frame_idx = end;

        // Report progress after each GOP completes.
        gop_idx += 1;
        if let Some(ref mut cb) = progress_callback {
            cb(gop_idx as f64 / total_gops as f64);
        }
    }

    // ── 6. Build output .zmbc ───────────────────────────────────────────
    let total_frames = raw_frames.len() as u32;
    let audio_channels = audio_info.as_ref().map(|a| a.channels).unwrap_or(0);
    let audio_sample_rate = audio_info.as_ref().map(|a| a.sample_rate).unwrap_or(0);
    let audio_bits = audio_info.as_ref().map(|a| a.bits_per_sample).unwrap_or(0);

    let header_flags = HeaderFlags::EMPTY.with_footer_index(true);

    // Build header using the header_factory from zmbc-encoder.
    // Since we can't depend on zmbc-encoder from the web crate,
    // build the header manually.
    let header = zmbc_core::ZmbzHeader {
        width: w,
        height: h,
        pixel_format,
        compression: options.compression,
        audio_codec,
        audio_channels,
        audio_sample_rate,
        framerate,
        frame_count: total_frames,
        flags: header_flags,
        audio_bits_per_sample: audio_bits,
        display_aspect_ratio: zmbc_core::header::PAR_SQUARE,
        metadata_size: 0,
    };

    let mut out = Vec::new();
    header
        .write(&mut out)
        .map_err(|e| format!("header write: {e}"))?;

    let mut gop_offsets: Vec<u32> = Vec::with_capacity(gop_blocks.len());
    for gop in &gop_blocks {
        gop_offsets.push(out.len() as u32);
        gop.write(&mut out).map_err(|e| format!("GOP write: {e}"))?;
    }

    // Footer index (per-GOP entries)
    let index_start = out.len() as u64;
    let end_offset = out.len() as u32;
    for i in 0..gop_blocks.len() {
        let gop_size_bytes = if i + 1 < gop_offsets.len() {
            gop_offsets[i + 1] - gop_offsets[i]
        } else {
            end_offset - gop_offsets[i]
        };
        let entry = zmbc_core::IndexEntry {
            keyframe_block_size: gop_size_bytes,
        };
        entry
            .write(&mut out)
            .map_err(|e| format!("index entry write: {e}"))?;
    }

    // Trailer
    let trailer = Trailer::new(index_start, 0);
    trailer
        .write(&mut out)
        .map_err(|e| format!("trailer write: {e}"))?;

    Ok(out)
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
    for i in frame_start..frame_end {
        let (start, end) = offsets[i];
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
