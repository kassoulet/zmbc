#![allow(clippy::doc_lazy_continuation)]
//! `zmbc-core` — self-describing ZMBC container + inner ZMBZ codec.
//!
//! Layers (outside → in):
//!
//! 1. **Container header** ([`header`]) — 36-byte self-describing header.
//! 2. **GOP block** ([`gop_block`]) — 28-byte lead-in (+ an optional
//! 15-byte §6.35 per-GOP framerate/audio block) + payloads
//! (one continuous zlib/zstd video stream per GOP + one continuous FLAC
//! audio stream per GOP) with per-block CRC-32C integrity.
//! 3. **Seek index** ([`footer`]) — §E.7 at-start `"ZIDX"` index (reserved
//! right after the header, rewritten in place) for `seek_to_frame`
//! random-access.
//! 4. **Inner ZMBZ codec** ([`decode`] / [`encode`]) — keyframe +
//! motion-vector / per-pixel XOR-delta / raw-block encoding with
//! FFmpeg-style bw×bh block walks for bpp 8 / 15 / 16 / 32.
//!
//! See [`docs/FORMAT.md`](../docs/FORMAT.md) for the wire layout.

pub mod chunk;
pub mod container_block;
pub mod decode;
pub mod encode;
pub mod error;
pub mod footer;
pub mod gop_block;
pub mod header;
pub mod header_factory;
pub mod metadata;
pub mod opus;
pub mod reader;
pub mod resample;
pub mod seekable;

pub use chunk::{
    compute_chunk_crc, read_chunk, read_chunk_header, read_chunk_payload, verify_chunk_crc,
    write_chunk, ChunkHeader, CHUNK_HEADER_SIZE,
};
pub use container_block::{read_container_block, ContainerBlock};
pub use decode::{
    apply_xor_record, block_dims_for_bpp, block_pixel_index, bpp_bytes, copy_block_raw,
    copy_motion_block, decompress, decompress_audio, decompress_prefix, max_gop_video_uncompressed,
    raw_to_rgba, raw_to_rgba_into, DecodedFrame, FrameType, GopStreamDecoder, ZmbzDecoder,
};
pub use encode::ZmbzEncoder;
pub use error::ZmbzError;
pub use footer::{
    zidx_gop_base_from_buffer, GopStat, IndexEntry, ZmbcIndex, FOOTER_MAGIC,
    INDEX_ENTRY_SIZE_AT_START, ZIDX_AT_START_COUNT_SIZE,
};
pub use gop_block::{
    read_gop_block, GopAudioStream, GopBlock, GopOpusPackets, GopTimeAudio, GopVideoStream,
    GOP_LEADIN_SIZE, OPUS_PACKET_SAMPLES_48K,
};
pub use header::{
    AudioCodec, CompressionType, Framerate, HeaderFlags, PixelFormat, ZmbcHeader, FIRST_GOP_OFFSET,
    FLAG_AUDIO_PAYLOAD_RAW, FLAG_HAS_PER_GOP_VARIANTS, FLAG_PER_GOP_AUDIO, FLAG_PER_GOP_FRAMERATE,
    FLAG_PER_GOP_PIXEL_FORMAT, HEADER_SIZE, MAGIC, MAX_DIMENSION, MAX_GOP_AUDIO_SECONDS, PAR_4_3,
    PAR_SQUARE, VERSION,
};
pub use header_factory::{
    audio_codec_has_audio, auto_detect_par, build_header, AUDIO_BITS_PER_SAMPLE,
};
pub use metadata::{
    read_metadata, write_metadata, Metadata, TAG_AUTHOR, TAG_DATE, TAG_DESCRIPTION, TAG_TAGS,
    TAG_THUMBNAIL, TAG_TITLE,
};
pub use opus::{
    check_gop_sample_count, fit_gop_span, gop_frame_spans, gop_sample_span, opus_trim,
    split_opus_packets, GopSpanFit, OpusTrim, SpanVerdict, SPAN_ROUNDING_TOLERANCE,
};
pub use reader::ZmbcReader;
pub use resample::resample_bilinear;
pub use seekable::SeekableZmbcReader;

// ── Backward-compat aliases ─────────────────────────────────────────────

pub use error::ZmbzError as ZmbcError;
pub use footer::ZmbcIndex as ZmbzIndex;
pub use header::ZmbcHeader as ZmbzHeader;

/// Trailer magic for zstd-compressed indexes (same value as FOOTER_MAGIC
/// in the current format; reserved for future format evolution).
pub const FOOTER_MAGIC_ZSTD: [u8; 4] = FOOTER_MAGIC;

// ── R.8 Lockstep audio math ─────────────────────────────────────────────

/// Cumulative PCM sample count after `frame_n` video frames, using exact
/// integer arithmetic to avoid rounding drift (R.8 floor math).
///
/// For the per-frame slice, callers use
/// `cumulative_samples(n+1, fr, sample_rate) - cumulative_samples(n, fr, sample_rate)`.
///
/// Returns 0 for invalid framerates (num == 0 or den == 0), and saturates at
/// `usize::MAX` rather than truncating (D6: on wasm32 the `as usize` cast
/// wrapped a large count to a small one).
pub fn cumulative_samples(frame_n: usize, fr: Framerate, sample_rate: u32) -> usize {
    if fr.num == 0 || fr.den == 0 {
        return 0;
    }
    // An overflowing product is ≥ 2^128, so even divided by a u32 `num` it
    // exceeds any usize.
    (fr.den as u128 * frame_n as u128)
        .checked_mul(sample_rate as u128)
        .and_then(|p| usize::try_from(p / fr.num as u128).ok())
        .unwrap_or(usize::MAX)
}

/// Partition `total_samples` interleaved PCM samples into per-video-frame
/// offsets using cumulative rounding. Each offset is `(start, end)`
/// in sample indices. The last offset may be shorter than the typical
/// per-frame span if the PCM stream has a trailing remainder.
///
/// Use [`cumulative_samples`] for the per-frame sample count directly.
pub fn compute_pcm_frame_offsets(
    total_samples: usize,
    fr: Framerate,
    sample_rate: u32,
) -> Vec<(usize, usize)> {
    if fr.num == 0 || fr.den == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut n: usize = 0;
    loop {
        let start = cumulative_samples(n, fr, sample_rate);
        if start >= total_samples {
            break;
        }
        let end = cumulative_samples(n + 1, fr, sample_rate).min(total_samples);
        out.push((start, end));
        n += 1;
    }
    // Attach surplus tail to the last frame (R.8).
    if let Some(last) = out.last_mut() {
        last.1 = total_samples;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cumulative_samples_saturates_instead_of_truncating() {
        let fr = Framerate {
            num: 1,
            den: u32::MAX,
        };
        // (2^32 − 1)^3 ≈ 2^96: past usize on every target.
        assert_eq!(
            cumulative_samples(u32::MAX as usize, fr, u32::MAX),
            usize::MAX
        );
        assert_eq!(cumulative_samples(usize::MAX, fr, u32::MAX), usize::MAX);
        let ntsc = Framerate {
            num: 30_000,
            den: 1001,
        };
        assert_eq!(cumulative_samples(3, ntsc, 48_000), 4804);
    }
}
