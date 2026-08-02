//! Shared helpers for `zmbc-core` integration tests.
//!
//! Exposes FLAC audio generation/compression helpers and synthetic video
//! frame / multi-GOP `.zmbc` construction helpers used when building
//! synthetic files with real payloads.
//!
//! Different integration tests use different subsets of these helpers, so
//! dead-code warnings are not useful here.
#![allow(clippy::doc_lazy_continuation)]
#![allow(dead_code)]

use std::io::Write;

use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::config::Encoder;
use flacenc::error::Verify;
use flacenc::source::MemSource;

use zmbc_core::{
    footer::{IndexEntry, Trailer},
    header::{AudioCodec, Framerate, HeaderFlags, ZmbcHeader},
    CompressionType, GopAudioStream, GopBlock, GopVideoStream, PixelFormat, ZmbzEncoder,
};

/// Default audio parameters used by the existing multi-GOP tests.
pub const DEFAULT_SAMPLE_RATE: u32 = 44_100;
pub const DEFAULT_CHANNELS: u8 = 2;
pub const DEFAULT_BITS_PER_SAMPLE: u8 = 16;

/// Encode interleaved little-endian i16 PCM to a standalone FLAC stream.
pub fn encode_pcm_to_flac(
    pcm_le: &[u8],
    sample_rate: u32,
    channels: u8,
    bits_per_sample: u8,
) -> Vec<u8> {
    let samples: Vec<i32> = pcm_le
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
        .collect();

    let source = MemSource::from_samples(
        &samples,
        channels as usize,
        bits_per_sample as usize,
        sample_rate as usize,
    );

    let verified = Encoder::default().into_verified().unwrap();
    let flac_stream = flacenc::encode_with_fixed_block_size(&verified, source, 1024).unwrap();

    let mut sink = ByteSink::new();
    flac_stream.write(&mut sink).unwrap();
    sink.into_inner()
}

/// Generate enough interleaved s16le PCM for `frame_count` frames at the
/// given framerate. Returns the raw bytes.
pub fn generate_gop_pcm(
    frame_count: u16,
    framerate: Framerate,
    sample_rate: u32,
    channels: u8,
) -> Vec<u8> {
    let total_pairs = zmbc_core::cumulative_samples(frame_count as usize, framerate, sample_rate);
    // Generate a non-silent signal so the FLAC encoder produces real frames.
    let mut pcm_le = Vec::with_capacity(total_pairs * 2 * channels as usize);
    for i in 0..total_pairs {
        let sample = ((i as i32) * 50).wrapping_add(1000) as i16;
        let left = sample;
        let right = sample.wrapping_neg();
        pcm_le.extend_from_slice(&left.to_le_bytes());
        pcm_le.extend_from_slice(&right.to_le_bytes());
    }
    pcm_le
}

/// Build a `GopAudioStream` for one GOP by encoding the PCM to FLAC and
/// compressing the result with the requested compression codec.
pub fn build_gop_audio(
    pcm_le: &[u8],
    compression: CompressionType,
    sample_rate: u32,
    channels: u8,
    bits_per_sample: u8,
) -> GopAudioStream {
    let flac_stream = encode_pcm_to_flac(pcm_le, sample_rate, channels, bits_per_sample);
    let uncompressed = flac_stream.len() as u32;

    let payload = match compression {
        CompressionType::Zlib => {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&flac_stream).unwrap();
            e.finish().unwrap()
        }
        CompressionType::Zstd => zstd::encode_all(&*flac_stream, 3).expect("zstd encode GOP audio"),
    };

    GopAudioStream {
        gop_audio_compressed: payload.len() as u32,
        gop_audio_uncompressed: uncompressed,
        gop_audio_payload: payload,
    }
}

/// Build a deterministic RGB565 frame.
pub fn gradient_rgb565(w: u16, h: u16, r_offset: u8, g_offset: u8, b_offset: u8) -> Vec<u8> {
    let n = w as usize * h as usize;
    let mut raw = Vec::with_capacity(n * 2);
    for i in 0..n {
        let r = ((i + r_offset as usize) & 0x1F) as u16;
        let g = ((i.wrapping_mul(3).wrapping_add(g_offset as usize)) & 0x3F) as u16;
        let b = ((i ^ b_offset as usize) & 0x1F) as u16;
        let px: u16 = (r << 11) | (g << 5) | b;
        raw.extend_from_slice(&px.to_le_bytes());
    }
    raw
}

/// Build a synthetic `.zmbc` with real FLAC audio and deterministic RGB565
/// video using the requested compression codec. Returns the serialized file
/// bytes and the original raw frames.
#[allow(clippy::too_many_arguments)]
pub fn build_synthetic_zmbc(
    width: u16,
    height: u16,
    gop_count: usize,
    frames_per_gop: u16,
    compression: CompressionType,
    sample_rate: u32,
    channels: u8,
    bits_per_sample: u8,
) -> (Vec<u8>, Vec<Vec<u8>>) {
    let framerate = Framerate { num: 60, den: 1 };
    let total_frames = gop_count * frames_per_gop as usize;

    // Build source video frames.
    let mut all_frames: Vec<Vec<u8>> = Vec::with_capacity(total_frames);
    for gop in 0..gop_count {
        let r_off = (gop * 10) as u8;
        let g_off = (gop * 7) as u8;
        let b_off = (gop * 13) as u8;
        let base = gradient_rgb565(width, height, r_off, g_off, b_off);
        all_frames.push(base.clone());
        for i in 1..frames_per_gop as usize {
            let mut f = base.clone();
            let off = i * 2;
            if off + 1 < f.len() {
                let px = ((i as u16) << 11) | (gop as u16) << 5 | (i as u16);
                f[off..off + 2].copy_from_slice(&px.to_le_bytes());
            }
            all_frames.push(f);
        }
    }

    // Build GOP blocks with real FLAC audio.
    let mut gop_blocks: Vec<GopBlock> = Vec::with_capacity(gop_count);
    let mut gop_block_sizes: Vec<u32> = Vec::with_capacity(gop_count);
    for gop_idx in 0..gop_count {
        let start = gop_idx * frames_per_gop as usize;
        let end = start + frames_per_gop as usize;
        let gop_frames = &all_frames[start..end];
        let refs: Vec<&[u8]> = gop_frames.iter().map(|f| f.as_slice()).collect();

        let mut enc = ZmbzEncoder::new(width, height, PixelFormat::Rgb565, compression);
        let video: GopVideoStream = enc
            .encode_gop_atomic_video(&refs, None)
            .expect("encode GOP video");
        let pcm_le = generate_gop_pcm(frames_per_gop, framerate, sample_rate, channels);
        let audio = build_gop_audio(&pcm_le, compression, sample_rate, channels, bits_per_sample);

        gop_blocks.push(GopBlock::with_audio(
            frames_per_gop,
            video,
            audio,
            8,
            8,
            0xFF,
        ));
    }

    // Serialize header + GOP blocks + footer index.
    let mut buf = Vec::new();
    let header = ZmbcHeader {
        width,
        height,
        pixel_format: PixelFormat::Rgb565,
        compression,
        audio_codec: AudioCodec::Flac,
        audio_channels: channels,
        audio_sample_rate: sample_rate,
        audio_bits_per_sample: bits_per_sample,
        framerate,
        frame_count: total_frames as u32,
        flags: HeaderFlags::FOOTER_PRESENT,
        display_aspect_ratio: zmbc_core::PAR_SQUARE,
    };
    header.write(&mut buf).unwrap();

    for block in &gop_blocks {
        let block_start = buf.len() as u64;
        block.write(&mut buf).unwrap();
        gop_block_sizes.push((buf.len() as u64 - block_start) as u32);
    }

    let index_start = buf.len() as u64;
    let crc = crc32c::crc32c(&buf[..index_start as usize]);
    // Flat trailer: legacy 4-byte entries (no frame-counts flag set).
    for &size in &gop_block_sizes {
        IndexEntry {
            keyframe_block_size: size,
            frame_count: 0,
        }
        .write_legacy(&mut buf)
        .unwrap();
    }
    Trailer::new(index_start, crc).write(&mut buf).unwrap();

    (buf, all_frames)
}
