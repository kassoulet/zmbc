//! Shared `encode_one_gop` helper extracted from `zmbc-encoder/src/main.rs`
//! during the REFACTOR.md Task #4 split (2026-07-20).
//!
//! Called by `streaming::run_encode_from_video` (the only `--from-video`
//! path; see streaming-only encode-path consolidation) via its worker
//! thread pool. The `--input` deep re-encode path
//! ([`pack::write_zmbc_reencode`]) inlines the same per-GOP encoding
//! logic instead of calling this helper, so it stays in lockstep whenever
//! `ZmbzEncoder::encode_gop_atomic_video` or `splice_gop_atomic_audio`
//! change.
//!
//! Produces one [`GopBlock`] from a slice of raw pixel frames + optional
//! per-frame FLAC slices. The video side uses [`ZmbzEncoder::encode_gop_atomic_video`]
//! and the audio side uses [`crate::audio::splice_gop_atomic_audio`].
//!
//! ## Per-GOP pixel format auto-detection (Approach A)
//!
//! When the target pixel format is not PAL8, this module counts unique
//! colours across all frames in the GOP. If ≤ 256 unique colours are
//! found, the GOP is re-encoded as PAL8 (8-bit palettised) with a
//! luma-sorted palette. The resulting `GopBlock::gop_pixel_format` is
//! set to `Some(PAL8)`. When > 256 colours, the original format is
//! used and `gop_pixel_format` stays `None` (inherit from header).
//!
//! PAL8 sources are skipped — they are already palettised.
//! `--force-pal8` sources are also skipped — the encoder already
//! quantises every GOP to PAL8 via the ffmpeg palette pipeline.
//!
//! Colour counting is done inline in [`try_convert_to_pal8`] — there
//! is no separate counting pass. The HashSet short-circuits at 257
//! so the common case of a high-colour GOP exits after scanning at
//! most 257 unique pixel values.
//!
//! ## Diagnostic output
//!
//! When auto-detection triggers for a GOP, the encoder logs:
//! `[zmbc-encoder] GOP auto-detected as PAL8 (≤256 unique colours)`
//! to stderr. This helps the operator understand why a non-PAL8
//! source has the per-GOP pixel format flag set.
//!
//! This is the single shared hot-path for GOP-atomic encoding — both
//! callers should go through it so the wire bytes are byte-identical
//! (any divergence would surface as a per-GOP CRC mismatch and a
//! whole-stream CRC mismatch).
//!
//! The 14-argument signature is dictated by the streaming worker (width,
//! height, pixel_format, compression, zstd_level, zlib_level, frames,
//! audio_slices, palette, audio_codec, audio_sample_rate,
//! audio_channels, opus_bitrate, time_audio) — do not change parameter
//! ORDER without updating both call sites in lockstep.
use std::collections::HashSet;

use zmbc_core::{AudioCodec, CompressionType, GopAudioStream, GopBlock, GopTimeAudio, PixelFormat};

use crate::audio::{splice_gop_atomic_audio, OpusGopTiming, AUDIO_BITS_PER_SAMPLE};
use zmbc_encoder::header_factory::audio_codec_has_audio;

/// Extract 8-bit RGB components from a pixel key (derived from native
/// format bytes via [`count_unique_colours`]).
fn pixel_key_to_rgb(key: u32, pf: PixelFormat) -> (u8, u8, u8) {
    match pf {
        PixelFormat::Rgb565 => {
            let r5 = ((key >> 11) & 0x1F) as u8;
            let g6 = ((key >> 5) & 0x3F) as u8;
            let b5 = (key & 0x1F) as u8;
            (
                (r5 << 3) | (r5 >> 2),
                (g6 << 2) | (g6 >> 4),
                (b5 << 3) | (b5 >> 2),
            )
        }
        PixelFormat::Rgb555 => {
            let r5 = ((key >> 10) & 0x1F) as u8;
            let g5 = ((key >> 5) & 0x1F) as u8;
            let b5 = (key & 0x1F) as u8;
            (
                (r5 << 3) | (r5 >> 2),
                (g5 << 3) | (g5 >> 2),
                (b5 << 3) | (b5 >> 2),
            )
        }
        // RGB888 / XRGB8888: key = R<<16 | G<<8 | B
        _ => {
            let r = ((key >> 16) & 0xFF) as u8;
            let g = ((key >> 8) & 0xFF) as u8;
            let b = (key & 0xFF) as u8;
            (r, g, b)
        }
    }
}

/// Convert a GOP's frames from RGB native format to PAL8 indexed format.
///
/// Returns `(indexed_frames, luma_sorted_palette)` on success, or `None`
/// if the conversion fails (e.g. no unique colours, or > 256 colours).
///
/// Algorithm:
/// 1. Count unique colours across all frames.
/// 2. If > 256: return `None`.
/// 3. Build a 768-byte palette from the unique colours.
/// 4. Sort the palette by luma (better compression).
/// 5. Build a mapping from original colour key → sorted palette index.
/// 6. Convert each frame pixel-by-pixel to indexed bytes.
fn try_convert_to_pal8(frames: &[Vec<u8>], pf: PixelFormat) -> Option<(Vec<Vec<u8>>, [u8; 768])> {
    if pf == PixelFormat::Pal8 {
        return None; // already PAL8
    }
    let bppb = pf.bpp_bytes();
    if bppb < 2 {
        return None;
    }

    // 1. Collect unique colours.
    let mut colour_keys: Vec<u32> = Vec::with_capacity(256);
    let mut seen = HashSet::with_capacity(257);
    for frame in frames {
        for chunk in frame.chunks_exact(bppb) {
            let key = match bppb {
                2 => u16::from_le_bytes([chunk[0], chunk[1]]) as u32,
                3 => u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]),
                4 => u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]),
                _ => continue,
            };
            if seen.insert(key) {
                colour_keys.push(key);
                if colour_keys.len() > 256 {
                    return None;
                }
            }
        }
    }

    if colour_keys.is_empty() {
        return None;
    }

    // 2. Build palette (encounter order).
    let n = colour_keys.len();
    let mut palette = [0u8; 768];
    for (i, &key) in colour_keys.iter().enumerate() {
        let (r, g, b) = pixel_key_to_rgb(key, pf);
        palette[i * 3] = r;
        palette[i * 3 + 1] = g;
        palette[i * 3 + 2] = b;
    }

    // 3. Sort palette by luma.
    let (sorted_palette, old_to_new) = zmbc_core::encode::sort_palette_by_luma_with_map(&palette);

    // 4. Build colour key → sorted index mapping.
    let mut key_to_idx: std::collections::HashMap<u32, u8> =
        std::collections::HashMap::with_capacity(n);
    for (old_idx, &key) in colour_keys.iter().enumerate() {
        let new_idx = old_to_new[old_idx];
        if (new_idx as usize) < 256 {
            key_to_idx.insert(key, new_idx);
        }
    }

    // 5. Convert frames.
    let mut indexed_frames: Vec<Vec<u8>> = Vec::with_capacity(frames.len());
    for frame in frames {
        let mut indexed = Vec::with_capacity(frame.len() / bppb);
        for chunk in frame.chunks_exact(bppb) {
            let key = match bppb {
                2 => u16::from_le_bytes([chunk[0], chunk[1]]) as u32,
                3 => u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]),
                4 => u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]),
                _ => continue,
            };
            if let Some(&idx) = key_to_idx.get(&key) {
                indexed.push(idx);
            } else {
                indexed.push(0); // fallback (should never happen)
            }
        }
        indexed_frames.push(indexed);
    }

    Some((indexed_frames, sorted_palette))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_one_gop(
    width: u16,
    height: u16,
    pixel_format: PixelFormat,
    header_pixel_format: PixelFormat,
    compression: CompressionType,
    zstd_level: i32,
    zlib_level: i32,
    frames: &[Vec<u8>],
    audio_slices: &[Vec<u8>],
    palette: Option<&[u8; 768]>,
    audio_codec: AudioCodec,
    audio_sample_rate: u32,
    audio_channels: u8,
    opus_bitrate: u32,
    time_audio: Option<GopTimeAudio>,
    per_gop_pal8_detect: bool,
    force_per_gop_pixel_format: bool,
    opus_timing: OpusGopTiming,
) -> Result<GopBlock, String> {
    // `opus_timing` places this GOP on the audio timeline: the resampler-phase
    // seed and the R.8 sample span the encoded audio must fill. See
    // `audio::OpusGopTiming`.
    let mut enc;
    let video_stream;
    let mut gop_pixel_format: Option<u8> = None;

    // Approach A: when the target is RGB (not PAL8) and we're not
    // already force-quantising via an external palette, try to detect
    // low-colour GOPs and re-encode as PAL8 for better compression.
    let try_pal8 = per_gop_pal8_detect && pixel_format != PixelFormat::Pal8 && palette.is_none();
    if try_pal8 {
        if let Some((pal8_frames, sorted_pal)) = try_convert_to_pal8(frames, pixel_format) {
            enc = zmbc_core::ZmbzEncoder::new(width, height, PixelFormat::Pal8, compression);
            enc.set_zstd_level(zstd_level);
            enc.set_zlib_level(zlib_level);
            let pal8_refs: Vec<&[u8]> = pal8_frames.iter().map(|v| v.as_slice()).collect();
            video_stream = enc
                .encode_gop_atomic_video(&pal8_refs, Some(&sorted_pal))
                .map_err(|e| format!("encode_gop_atomic_video (pal8 auto-detect): {e}"))?;
            gop_pixel_format = Some(PixelFormat::Pal8 as u8);
            eprintln!("[zmbc-encoder] GOP auto-detected as PAL8 (≤256 unique colours)");
        } else {
            enc = zmbc_core::ZmbzEncoder::new(width, height, pixel_format, compression);
            enc.set_zstd_level(zstd_level);
            enc.set_zlib_level(zlib_level);
            let frame_refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
            video_stream = enc
                .encode_gop_atomic_video(&frame_refs, palette)
                .map_err(|e| format!("encode_gop_atomic_video: {e}"))?;
        }
    } else {
        enc = zmbc_core::ZmbzEncoder::new(width, height, pixel_format, compression);
        enc.set_zstd_level(zstd_level);
        enc.set_zlib_level(zlib_level);
        let frame_refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        video_stream = enc
            .encode_gop_atomic_video(&frame_refs, palette)
            .map_err(|e| format!("encode_gop_atomic_video: {e}"))?;
    }
    // ── Audio: splice_gop_atomic_audio ────────────────────────────────
    // §6.35 Opus: fixed 20 ms raw packets over the GOP's continuous PCM —
    // the splice returns the packet table (pre_skip + sample count +
    // packet lengths) to stamp on the block.
    let (audio_stream, opus_packets) = if audio_codec_has_audio(audio_codec) {
        splice_gop_atomic_audio(
            audio_slices,
            audio_sample_rate,
            audio_channels,
            AUDIO_BITS_PER_SAMPLE,
            audio_codec,
            opus_bitrate,
            opus_timing,
        )?
    } else {
        (GopAudioStream::default(), None)
    };

    // ── Combine ───────────────────────────────────────────────────────
    // /per-GOP pixel format stamping. When the file-level
    // FLAG_PER_GOP_PIXEL_FORMAT is set, readers unconditionally expect the
    // 1-byte field in EVERY GOP lead-in — so when `force_per_gop_pixel_format`
    // is true (variants heterogeneous inputs, or per-GOP PAL8 detect
    // enabled), always stamp the GOP's own format. When false, stamp only if
    // this GOP's format differs from the header's global (greedy-max) format.
    // The PAL8 auto-detect above already set `gop_pixel_format` — never
    // clobber it.
    if gop_pixel_format.is_none()
        && (force_per_gop_pixel_format || pixel_format != header_pixel_format)
    {
        gop_pixel_format = Some(pixel_format as u8);
        if pixel_format != header_pixel_format {
            eprintln!(
                "[zmbc-encoder] GOP stamped per-GOP pixel format {:?} (header {:?})",
                pixel_format, header_pixel_format
            );
        }
    }
    let frame_count = u16::try_from(frames.len())
        .map_err(|_| format!("GOP frame count {} exceeds u16 max", frames.len()))?;
    Ok(
        GopBlock::with_audio(frame_count, video_stream, audio_stream, width, height, 0xFF)
            .with_time_audio(time_audio)
            .with_opus_packets(opus_packets)
            .with_per_gop_pixel_format(gop_pixel_format),
    )
}
