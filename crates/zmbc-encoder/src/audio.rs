//! Per-frame FLAC audio extraction, decode, and per-GOP atomic splice.
//!
//! Handles the full audio pipeline: PCM extraction via ffmpeg,
//! per-frame FLAC encoding, FLAC decode back to PCM, continuous
//! GOP-wide FLAC re-encode, and compression with zlib/zstd.

use std::io::Write;
use std::path::Path;

use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::config::Encoder;
use flacenc::error::Verify;
use flacenc::source::MemSource;

use opus::{Application as OpusApplication, Bitrate as OpusBitrate, Channels as OpusChannels};

use zmbc_core::{
    compute_pcm_frame_offsets, cumulative_samples, AudioCodec, CompressionType, Framerate,
    GopAudioStream, GopOpusPackets,
};

use crate::ffmpeg::spawn_ffmpeg_to_pcm;

pub(crate) const AUDIO_SAMPLE_RATE: u32 = 44_100;
/// Fixed channel count (stereo).
pub(crate) const AUDIO_CHANNELS: u8 = 2;
/// Fixed audio bits per sample.
pub(crate) const AUDIO_BITS_PER_SAMPLE: u8 = 16;

/// Canonical Opus encode/decode sample rate. The `opus` crate's
/// `Decoder::new()` only accepts 8000/12000/16000/24000/48000 Hz;
/// in-process encoding resamples source audio to 48000 Hz, so the
/// encoder stores 48000 Hz in the header and decoders know the
/// actual PCM rate.
pub(crate) const OPUS_SAMPLE_RATE: u32 = 48000;

/// Valid Opus frame durations at the canonical 48 kHz rate, in samples
/// per channel: 2.5 / 5 / 10 / 20 / 40 / 60 / 120 ms. libopus rejects
/// any other frame size, so each video frame's PCM is zero-padded to
/// the next valid size before encoding (decoders trim back to the
/// exact R.8 per-frame sample count).
const OPUS_FRAME_SIZES_48K: [usize; 7] = [120, 240, 480, 960, 1920, 2880, 5760];

/// Smallest valid Opus frame size (2.5 ms) at 48 kHz.
const OPUS_MIN_FRAME_48K: usize = 120;

/// Largest valid Opus frame size (120 ms) at 48 kHz — a single packet
/// can carry at most one video frame's audio.
const OPUS_MAX_FRAME_48K: usize = 5760;

/// Next valid Opus frame size ≥ `samples` at 48 kHz (padding target).
fn next_opus_frame_size(samples: usize) -> usize {
    OPUS_FRAME_SIZES_48K
        .iter()
        .copied()
        .find(|&s| s >= samples)
        .unwrap_or(OPUS_MAX_FRAME_48K)
}

#[allow(dead_code)]
pub(crate) fn samples_per_video_frame(fr: Framerate, sample_rate: u32) -> usize {
    cumulative_samples(1, fr, sample_rate)
}

pub(crate) fn encode_pcm_to_flac(
    pcm_le: &[u8],
    sample_rate: u32,
    channels: u8,
) -> Result<Vec<u8>, String> {
    let samples: Vec<i32> = pcm_le
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
        .collect();

    let source = MemSource::from_samples(
        &samples,
        channels as usize,
        AUDIO_BITS_PER_SAMPLE as usize,
        sample_rate as usize,
    );

    let verified = Encoder::default()
        .into_verified()
        .map_err(|(_, e)| format!("flacenc into_verified: {e}"))?;

    let flac_stream = flacenc::encode_with_fixed_block_size(&verified, source, 1024)
        .map_err(|e| format!("flacenc encode: {e}"))?;

    let mut sink = ByteSink::new();
    flac_stream
        .write(&mut sink)
        .map_err(|e| format!("flacenc ByteSink: {e}"))?;

    Ok(sink.into_inner())
}

/// Extract per-frame FLAC audio slices from an external audio file.
///
/// This is a thin wrapper around [`extract_per_frame_flac`] that accepts an
/// audio file path (any format ffmpeg can decode) instead of a video path.
/// The underlying ffmpeg invocation uses `-vn` (no video) so audio-only
/// inputs work identically.
pub(crate) fn extract_per_frame_audio_from_file(
    audio_path: &str,
    fr: Framerate,
    out_dir: &Path,
    sample_rate: u32,
    channels: u8,
) -> Result<Vec<Vec<u8>>, String> {
    extract_per_frame_flac(audio_path, fr, out_dir, sample_rate, channels)
}

pub(crate) fn extract_per_frame_flac(
    video_path: &str,
    fr: Framerate,
    out_dir: &Path,
    sample_rate: u32,
    channels: u8,
) -> Result<Vec<Vec<u8>>, String> {
    let pcm_path = out_dir.join("audio.pcm");
    spawn_ffmpeg_to_pcm(video_path, &pcm_path, sample_rate, channels)?;

    let pcm_bytes =
        std::fs::read(&pcm_path).map_err(|e| format!("read pcm {}: {e}", pcm_path.display()))?;
    let bytes_per_pair = (channels as usize) * 2;
    if pcm_bytes.len() % bytes_per_pair != 0 {
        return Err(format!(
            "pcm size {} not multiple of {} (16-bit × {channels} channels)",
            pcm_bytes.len(),
            bytes_per_pair
        ));
    }
    let total_pairs = pcm_bytes.len() / bytes_per_pair;

    let offsets = compute_pcm_frame_offsets(total_pairs, fr, sample_rate);

    let total_frames = offsets.len();
    let ncpu = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let n_workers = ncpu.min(total_frames.max(1)).max(1);
    let chunk_size = total_frames.div_ceil(n_workers).max(1);
    eprintln!(
        "[zmbc-encoder] flac-encode {} PCM frames using {} workers",
        total_frames, n_workers
    );

    type FlacWorkerResult = Result<Vec<Vec<u8>>, String>;
    let worker_results: Vec<(usize, FlacWorkerResult)> = std::thread::scope(|scope| {
        let mut lo = 0usize;
        let mut handles: Vec<(usize, std::thread::ScopedJoinHandle<'_, FlacWorkerResult>)> =
            Vec::new();
        while lo < total_frames {
            let hi = (lo + chunk_size).min(total_frames);
            let chunk_offsets = &offsets[lo..hi];
            let chunk_pcm: &[u8] = &pcm_bytes;
            handles.push((
                lo,
                scope.spawn(move || -> Result<Vec<Vec<u8>>, String> {
                    let mut out = Vec::with_capacity(chunk_offsets.len());
                    for (i, (start, end)) in chunk_offsets.iter().enumerate() {
                        let pcm_slice = &chunk_pcm[start * bytes_per_pair..end * bytes_per_pair];
                        match encode_pcm_to_flac(pcm_slice, sample_rate, channels) {
                            Ok(b) => out.push(b),
                            Err(e) => return Err(format!("flac-encode frame {}: {e}", lo + i)),
                        }
                    }
                    Ok(out)
                }),
            ));
            lo = hi;
        }
        handles
            .into_iter()
            .map(|(lo, h)| {
                (
                    lo,
                    h.join().unwrap_or_else(|_| {
                        Err(format!(
                            "flac worker thread panicked while encoding frames starting at {lo}"
                        ))
                    }),
                )
            })
            .collect()
    });

    let mut slices: Vec<Vec<u8>> = Vec::with_capacity(total_frames);
    for (_, r) in worker_results {
        slices.extend(r?);
    }
    Ok(slices)
}

/// Decode one standalone FLAC stream to a PCM `Vec<i32>` sample buffer.
///
/// Uses claxon 0.4 — the reader's `samples()` method is the
/// per-sample `Result<i32>` iterator over interleaved channels.
///
/// FLAC always encodes signed integers; for 16-bit content the samples
/// are in `[-32768, 32767]`. We preserve full `i32` precision here so the
/// downstream re-encode step (via `flacenc`) can apply dithering /
/// bias control as appropriate.
pub(crate) fn decode_flac_to_pcm(flac_stream: &[u8]) -> Result<Vec<i32>, String> {
    let mut reader =
        claxon::FlacReader::new(flac_stream).map_err(|e| format!("claxon open: {e}"))?;
    let mut samples: Vec<i32> = Vec::new();
    for sample_res in reader.samples() {
        samples.push(sample_res.map_err(|e| format!("claxon sample: {e}"))?);
    }
    Ok(samples)
}

/// Compress `raw` with the project's zlib or zstd container (same
/// [`CompressionType`] the GOP video stream uses). `zstd_level == 0` is
/// mapped to `19` per the encoder's ordinary convention so plain
/// zstd actually compresses tighter than libzstd's default level.
/// `zlib_level == 0` is mapped to `6` (flate2's default).
fn compress_zlib_or_zstd(
    raw: &[u8],
    compression: CompressionType,
    zstd_level: i32,
    zlib_level: i32,
) -> Result<Vec<u8>, String> {
    match compression {
        CompressionType::Zlib => {
            let lvl = if zlib_level == 0 {
                6
            } else {
                zlib_level as u32
            };
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(lvl));
            e.write_all(raw)
                .map_err(|e| format!("zlib write_all: {e}"))?;
            e.finish().map_err(|e| format!("zlib finish: {e}"))
        }
        CompressionType::Zstd => {
            let lvl = if zstd_level == 0 { 19 } else { zstd_level };
            zstd::encode_all(raw, lvl).map_err(|e| format!("zstd encode: {e}"))
        }
    }
}

/// Splice the per-frame audio slices of one GOP into ONE continuous
/// audio stream per the GOP-atomic spec (see `docs/FORMAT.md` Audio-Slice
/// Semantics). Supports both FLAC and Opus output codecs.
///
/// Algorithm:
/// 1. Decode each per-frame audio slice to PCM (via claxon for FLAC slices;
///    Opus slices pass through as pre-decoded PCM).
/// 2. Concatenate the PCM buffers (per-frame boundaries are NOT preserved
///    on disk for FLAC — the decoder re-derives them from the header's
///    rational framerate + `audio_sample_rate` via R.8's floor math).
/// 3. Re-encode: FLAC as ONE continuous stream (via flacenc), or Opus as
///    one raw packet per video frame (via the in-process `opus` crate —
///    no ffmpeg, no Ogg container). For Opus the returned
///    [`GopOpusPackets`] carries the per-frame packet lengths + pre-skip
///    so decoders can slice raw packets and trim to exact R.8 counts.
/// 4. Compress the audio stream with zlib or zstd (same [`CompressionType`]
///    the GOP video stream uses).
///
/// Returns the compressed [`GopAudioStream`] plus, for Opus, the §6.35
/// packet table to stamp on the [`GopBlock`]. Empty input → empty
/// `GopAudioStream` + `None` (caller-side `AudioCodec = None` flow
/// bypasses audio entirely).
#[allow(clippy::too_many_arguments)]
pub(crate) fn splice_gop_atomic_audio(
    per_frame_flac_slices: &[Vec<u8>],
    sample_rate: u32,
    channels: u8,
    bits_per_sample: u8,
    compression: CompressionType,
    zstd_level: i32,
    zlib_level: i32,
    audio_codec: AudioCodec,
    opus_bitrate: u32,
) -> Result<(GopAudioStream, Option<GopOpusPackets>), String> {
    // O.9b hardcodes 16-bit s16le audio (the WASM-friendly smallest
    // PCM width that is still lossless for the projects float-derived
    // decoding) and rejects other widths with a clear error rather
    // than silently truncating. Once the header widens, lift this
    // early-return and add a `match bits { 16 => i16, 24 => i32, ...}`
    // in the `pcm_le` collection path + `flacenc` configuration.
    if bits_per_sample != 16 {
        return Err(format!(
            "audio_bits_per_sample = {bits_per_sample} not yet supported; \
                 O.9b hardcodes 16-bit s16le audio re-encode (silent \
                 truncation is worse than a clear reject)"
        ));
    }
    if per_frame_flac_slices.is_empty() {
        return Ok((GopAudioStream::default(), None));
    }

    match audio_codec {
        AudioCodec::Flac => {
            let mut all_pcm: Vec<i32> = Vec::new();
            for slice in per_frame_flac_slices {
                if slice.is_empty() {
                    continue; // video-only frame contributes 0 PCM samples
                }
                let pcm = decode_flac_to_pcm(slice)?;
                all_pcm.extend_from_slice(&pcm);
            }
            if all_pcm.is_empty() {
                return Ok((GopAudioStream::default(), None));
            }
            let gop_audio_uncompressed = (all_pcm.len() * 2) as u32;
            let pcm_le: Vec<u8> = all_pcm
                .iter()
                .flat_map(|s| (*s as i16).to_le_bytes())
                .collect();
            let flac = encode_pcm_to_flac(&pcm_le, sample_rate, channels)?;
            let compressed = compress_zlib_or_zstd(&flac, compression, zstd_level, zlib_level)?;
            Ok((
                GopAudioStream {
                    gop_audio_compressed: compressed.len() as u32,
                    gop_audio_uncompressed,
                    gop_audio_payload: compressed,
                },
                None,
            ))
        }
        AudioCodec::Opus => encode_gop_opus_raw(
            per_frame_flac_slices,
            sample_rate,
            channels,
            compression,
            zstd_level,
            zlib_level,
            opus_bitrate,
        ),
        other => Err(format!(
            "unsupported audio codec for splice_gop_atomic_audio: {other:?} \
             (only Flac and Opus are supported)"
        )),
    }
}

/// Encode one GOP's per-frame PCM slices as raw Opus — one packet per
/// video frame, no Ogg container (no OpusHead / OpusTags). Returns the
/// compressed `GopAudioStream` and the §6.35 [`GopOpusPackets`] table
/// (pre_skip + one packet byte-length per frame) for the caller to
/// stamp on the [`GopBlock`].
///
/// Pipeline per GOP:
/// 1. Decode each per-frame FLAC slice to PCM (kept per-frame).
/// 2. Resample to the canonical 48000 Hz when the source rate differs
///    (in-process linear interpolation, phase carried across frames).
/// 3. Zero-pad each frame to the next valid Opus frame duration and
///    encode one packet per frame with a single `opus::Encoder` kept
///    alive across the GOP (libopus prediction state spans packets,
///    exactly like the per-GOP Ogg streams it replaces).
/// 4. Concatenate the raw packets; compress with zlib/zstd.
///
/// Encoder pre-skip (lookahead) is captured via `get_lookahead()` and
/// stored in the packet table; decoders discard it from the first
/// packet's output before per-frame trimming.
#[allow(clippy::too_many_arguments)]
fn encode_gop_opus_raw(
    per_frame_flac_slices: &[Vec<u8>],
    source_rate: u32,
    channels: u8,
    compression: CompressionType,
    zstd_level: i32,
    zlib_level: i32,
    opus_bitrate: u32,
) -> Result<(GopAudioStream, Option<GopOpusPackets>), String> {
    let ch = match channels {
        1 => OpusChannels::Mono,
        2 => OpusChannels::Stereo,
        other => {
            return Err(format!(
                "unsupported Opus channel count {other} (only 1 or 2)"
            ));
        }
    };
    let mut enc = opus::Encoder::new(OPUS_SAMPLE_RATE, ch, OpusApplication::Audio)
        .map_err(|e| format!("opus encoder init: {e}"))?;
    if opus_bitrate > 0 {
        enc.set_bitrate(OpusBitrate::Bits(opus_bitrate as i32 * 1000))
            .map_err(|e| format!("opus set_bitrate: {e}"))?;
    }
    let pre_skip = enc
        .get_lookahead()
        .map_err(|e| format!("opus get_lookahead: {e}"))?
        .max(0) as u16;

    let mut resampler = Resampler::new(source_rate, OPUS_SAMPLE_RATE, channels);
    let mut raw_packets: Vec<u8> = Vec::new();
    let mut packet_lens: Vec<u16> = Vec::with_capacity(per_frame_flac_slices.len());
    let mut total_uncompressed: usize = 0;

    for (i, slice) in per_frame_flac_slices.iter().enumerate() {
        let mut pcm_i32: Vec<i32> = if slice.is_empty() {
            Vec::new()
        } else {
            decode_flac_to_pcm(slice).map_err(|e| format!("frame {i} FLAC decode: {e}"))?
        };
        if pcm_i32.is_empty() {
            // Video-only frame contributes 0 samples → encode a silent
            // minimal packet so the one-packet-per-frame contract holds.
            packet_lens.push(encode_silent_opus_packet(
                &mut enc,
                channels,
                &mut raw_packets,
            )?);
            continue;
        }
        total_uncompressed += pcm_i32.len() * 2;
        let frame_pcm: Vec<i16> = if source_rate == OPUS_SAMPLE_RATE {
            pcm_i32.iter().map(|&s| s as i16).collect()
        } else {
            // Decode to i16 then resample (resampler consumes i16).
            let pcm16: Vec<i16> = pcm_i32.iter().map(|&s| s as i16).collect();
            resampler.process(&pcm16)
        };

        let frame_samples = frame_pcm.len() / channels as usize;
        if frame_samples > OPUS_MAX_FRAME_48K {
            return Err(format!(
                "frame {i}: {frame_samples} samples/channel exceeds the 120 ms Opus \
                 packet limit ({OPUS_MAX_FRAME_48K} @ 48 kHz); reduce the video \
                 framerate or increase it above {} fps",
                OPUS_SAMPLE_RATE as f64 / OPUS_MAX_FRAME_48K as f64
            ));
        }
        let padded = next_opus_frame_size(frame_samples.max(1));
        let mut frame_in = vec![0i16; padded * channels as usize];
        frame_in[..frame_pcm.len()].copy_from_slice(&frame_pcm);

        let mut out = vec![0u8; 4000];
        let n = enc
            .encode(&frame_in, &mut out)
            .map_err(|e| format!("opus encode frame {i}: {e}"))?;
        out.truncate(n);
        let len = n as u16;
        packet_lens.push(len);
        raw_packets.extend_from_slice(&out);
    }

    if raw_packets.is_empty() {
        return Ok((GopAudioStream::default(), None));
    }
    let compressed = compress_zlib_or_zstd(&raw_packets, compression, zstd_level, zlib_level)?;
    Ok((
        GopAudioStream {
            gop_audio_compressed: compressed.len() as u32,
            gop_audio_uncompressed: total_uncompressed as u32,
            gop_audio_payload: compressed,
        },
        Some(GopOpusPackets {
            pre_skip,
            packet_lens,
        }),
    ))
}

/// Encode a single silent minimal Opus packet (for video-only frames)
/// and append it to `raw_packets`. Returns the packet byte length.
fn encode_silent_opus_packet(
    enc: &mut opus::Encoder,
    channels: u8,
    raw_packets: &mut Vec<u8>,
) -> Result<u16, String> {
    let mut silence = vec![0i16; OPUS_MIN_FRAME_48K * channels as usize];
    let mut out = vec![0u8; 4000];
    let n = enc
        .encode(&mut silence, &mut out)
        .map_err(|e| format!("opus encode silent frame: {e}"))?;
    out.truncate(n);
    let len = n as u16;
    raw_packets.extend_from_slice(&out);
    Ok(len)
}

/// Stateful linear-interpolation resampler for interleaved s16le PCM.
/// Carries the fractional phase across calls so per-frame processing
/// keeps the total output count exactly proportional to the input
/// (no per-frame floor drift) — mirrors the player's device-rate
/// resampler.
struct Resampler {
    channels: usize,
    ratio: f64, // src_rate / dst_rate
    phase: f64,
}

impl Resampler {
    fn new(src_rate: u32, dst_rate: u32, channels: u8) -> Self {
        Self {
            channels: channels as usize,
            ratio: src_rate as f64 / dst_rate as f64,
            phase: 0.0,
        }
    }

    fn process(&mut self, input: &[i16]) -> Vec<i16> {
        let src_frames = input.len() / self.channels;
        if src_frames == 0 {
            return Vec::new();
        }
        let ch = self.channels;
        let est = src_frames.saturating_mul(ch);
        let mut output = Vec::with_capacity(est);
        while (self.phase as usize) < src_frames {
            let floor = self.phase as usize;
            let frac = self.phase - floor as f64;
            let ceil = (floor + 1).min(src_frames - 1);
            for c in 0..ch {
                let a = input[floor * ch + c] as f64;
                let b = input[ceil * ch + c] as f64;
                output.push((a + (b - a) * frac).round() as i16);
            }
            self.phase += self.ratio;
        }
        self.phase -= src_frames as f64;
        self.phase = self.phase.max(0.0);
        output
    }
}

pub(crate) fn probe_flac_streaminfo(flac_slice: &[u8]) -> Option<(u32, u8, u8)> {
    if flac_slice.len() < 42 {
        return None;
    }
    // FLAC magic: "fLaC"
    if &flac_slice[0..4] != b"fLaC" {
        return None;
    }
    // STREAMINFO is always the first metadata block. Byte 4:
    //   bit 7    = last-metadata-block flag
    //   bits 0-6 = block type (0 = STREAMINFO)
    let block_header = flac_slice[4];
    if (block_header & 0x7F) != 0 {
        return None; // not STREAMINFO
    }
    // Bytes 5-7: big-endian u24 block length (should be 34)
    let block_len =
        ((flac_slice[5] as u32) << 16) | ((flac_slice[6] as u32) << 8) | (flac_slice[7] as u32);
    if block_len < 34 {
        return None;
    }
    // STREAMINFO body starts at byte 8, 34 bytes.
    // Bytes 8..18: min/max block size, min/max frame size (skip).
    // Bytes 18..20 + top 4 bits of byte 20: sample rate (20 bits, big-endian).
    let sr_hi = ((flac_slice[18] as u32) << 12)
        | ((flac_slice[19] as u32) << 4)
        | ((flac_slice[20] as u32) >> 4);
    // Bytes 20 (low 4 bits) + 21 + top bit of 22: channels (3 bits). +1.
    let ch = ((flac_slice[20] & 0x0E) >> 1) + 1;
    // Bytes 22 (low 4 bits) + top bit of 23: bits per sample (5 bits). +1.
    let bps = (((flac_slice[22] as u32 & 0x01) << 4) | ((flac_slice[23] as u32) >> 4)) as u8 + 1;
    if sr_hi == 0 || ch == 0 || bps == 0 {
        return None;
    }
    Some((sr_hi, ch, bps))
}
