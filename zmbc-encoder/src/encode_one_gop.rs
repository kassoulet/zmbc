//! Shared `encode_one_gop` helper extracted from `zmbc-encoder/src/main.rs`
//! during the REFACTOR.md Task #4 split (2026-07-20).
//!
//! Called by `streaming::run_encode_from_video` (the only `--from-video`
//! path; see streaming-only encode-path consolidation) via its worker
//! thread pool. The legacy `--input` mode-1 deep re-encode path
//! ([`pack::write_zmbc_reencode`]) inlines the same per-GOP encoding
//! logic instead of calling this helper, so it stays in lockstep whenever
//! `ZmbzEncoder::encode_gop_atomic_video` or `splice_gop_atomic_audio`
//! change.
//!
//! Produces one [`GopBlock`] from a slice of raw pixel frames + optional
//! per-frame FLAC slices. The video side uses [`ZmbzEncoder::encode_gop_atomic_video`]
//! and the audio side uses [`crate::audio::splice_gop_atomic_audio`].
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
use zmbc_core::{AudioCodec, CompressionType, GopAudioStream, GopBlock, GopTimeAudio, PixelFormat};

use crate::audio::{splice_gop_atomic_audio, AUDIO_BITS_PER_SAMPLE};
use zmbc_encoder::header_factory::audio_codec_has_audio;

#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_one_gop(
    width: u16,
    height: u16,
    pixel_format: PixelFormat,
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
) -> Result<GopBlock, String> {
    let mut enc = zmbc_core::ZmbzEncoder::new(width, height, pixel_format, compression);
    enc.set_zstd_level(zstd_level);
    enc.set_zlib_level(zlib_level);

    let frame_refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
    let video_stream = enc
        .encode_gop_atomic_video(&frame_refs, palette)
        .map_err(|e| format!("encode_gop_atomic_video: {e}"))?;
    // ── Audio: splice_gop_atomic_audio ────────────────────────────────
    let audio_stream = if audio_codec_has_audio(audio_codec) {
        splice_gop_atomic_audio(
            audio_slices,
            audio_sample_rate,
            audio_channels,
            AUDIO_BITS_PER_SAMPLE,
            compression,
            zstd_level,
            zlib_level,
            audio_codec,
            opus_bitrate,
        )?
    } else {
        GopAudioStream::default()
    };

    // ── Combine ───────────────────────────────────────────────────────
    let frame_count = u16::try_from(frames.len())
        .map_err(|_| format!("GOP frame count {} exceeds u16 max", frames.len()))?;
    Ok(
        GopBlock::with_audio(frame_count, video_stream, audio_stream, width, height, 0xFF)
            .with_time_audio(time_audio),
    )
}
