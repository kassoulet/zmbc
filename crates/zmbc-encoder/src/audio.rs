//! Per-frame audio extraction, decode, and per-GOP atomic splice.
//!
//! Handles the full audio pipeline: PCM extraction (via ffmpeg for
//! arbitrary containers, or natively from ZMBV+PCM AVI chunks), per-frame
//! slicing, continuous GOP-wide re-encode, and raw codec-stream storage
//! (§R.9 — the FLAC/Opus payload is written verbatim, no zlib/zstd
//! wrapper).
//!
//! **Per-frame intermediate format by target codec.** The extraction
//! stage slices the source PCM once per video frame. For a **FLAC**
//! target the slices are per-frame FLAC streams; for an **Opus** target
//! they are raw interleaved s16le PCM. The Opus path deliberately skips
//! the FLAC intermediate — encoding per-frame FLAC only to decode it
//! back in the GOP splice is a pure encode+decode round trip that buys
//! nothing. The invariant "Opus target ⇒ PCM slices" is derived from
//! `audio_codec` by every consumer ([`splice_gop_atomic_audio`]).

use std::path::Path;

use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::config::Encoder;
use flacenc::error::Verify;
use flacenc::source::MemSource;

use opus::{Application as OpusApplication, Bitrate as OpusBitrate, Channels as OpusChannels};

use zmbc_core::{
    compute_pcm_frame_offsets, cumulative_samples, AudioCodec, Framerate, GopAudioStream,
    GopOpusPackets,
};

use crate::audio_codec_has_audio;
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

/// Samples per channel in every Opus packet: 20 ms at 48 kHz.
///
/// Packet framing is deliberately decoupled from the video framerate.
/// Encoding one packet per *video frame* meant zero-padding each frame's
/// PCM up to a libopus-legal duration, which wasted 17–50 % of the audio
/// bitrate at real capture framerates (28.6 % at 70.086 fps, 49.8 % at
/// 49.851 fps — only exact divisors of 48000 escaped). With a fixed 20 ms
/// packet the only padding in a GOP is in its final packet.
pub(crate) const OPUS_PACKET_SAMPLES: usize = zmbc_core::OPUS_PACKET_SAMPLES_48K;

/// Where a GOP sits on the audio timeline, supplied by the caller because only
/// it knows the GOP's absolute start frame and the file's framerate.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OpusGopTiming {
    /// Source-rate audio frames (per channel) preceding this GOP. Seeds the
    /// resampler's phase so a GOP encoded in isolation matches a single
    /// file-spanning pass — see [`Resampler`].
    pub source_frames_before: u64,
    /// Samples per channel this GOP **must** carry at 48 kHz: the R.8 span of
    /// its frames. The encoded audio is padded with silence (or truncated) to
    /// exactly this.
    ///
    /// This is deliberately the frame span, not the length of the audio that
    /// happened to be available. A source whose audio is shorter than its video
    /// (trailing video-only frames are common) would otherwise produce a GOP
    /// that does not fill its slot on the player's timeline, which is a silent
    /// hole at the *next* GOP boundary — the defect class `OPUS.md`
    /// investigated. The timeline is authoritative; the audio is padded to it.
    pub target_samples: usize,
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

/// Extract per-frame audio slices from an external audio file.
///
/// This is a thin wrapper around [`extract_per_frame_audio`] that accepts
/// an audio file path (any format ffmpeg can decode) instead of a video
/// path. The underlying ffmpeg invocation uses `-vn` (no video) so
/// audio-only inputs work identically.
pub(crate) fn extract_per_frame_audio_from_file(
    audio_path: &str,
    fr: Framerate,
    out_dir: &Path,
    sample_rate: u32,
    channels: u8,
    target_codec: AudioCodec,
) -> Result<Vec<Vec<u8>>, String> {
    extract_per_frame_audio(audio_path, fr, out_dir, sample_rate, channels, target_codec)
}

/// Extract per-frame audio slices from a video file.
///
/// The per-frame intermediate follows the target codec (see the module
/// docs): FLAC streams for a FLAC target, raw interleaved s16le PCM for
/// an Opus target — the Opus path skips the pointless FLAC round trip.
pub(crate) fn extract_per_frame_audio(
    video_path: &str,
    fr: Framerate,
    out_dir: &Path,
    sample_rate: u32,
    channels: u8,
    target_codec: AudioCodec,
) -> Result<Vec<Vec<u8>>, String> {
    let pcm_path = out_dir.join("audio.pcm");
    spawn_ffmpeg_to_pcm(video_path, &pcm_path, sample_rate, channels)?;

    let pcm_bytes =
        std::fs::read(&pcm_path).map_err(|e| format!("read pcm {}: {e}", pcm_path.display()))?;
    slices_from_pcm(&pcm_bytes, fr, sample_rate, channels, target_codec)
}

/// Slice raw interleaved 16-bit little-endian PCM into one per-frame
/// slice and encode them (in parallel). The intermediate follows the
/// target codec: per-frame FLAC streams for a FLAC target, raw s16le PCM
/// slices for an Opus target (which skips the FLAC encode+decode round
/// trip). See the module docs. Dispatches to [`flac_slices_from_pcm`] /
/// [`pcm_slices_from_pcm`]; a `None` target (no audio) returns an empty
/// vec.
pub(crate) fn slices_from_pcm(
    pcm_bytes: &[u8],
    fr: Framerate,
    sample_rate: u32,
    channels: u8,
    target_codec: AudioCodec,
) -> Result<Vec<Vec<u8>>, String> {
    if !audio_codec_has_audio(target_codec) {
        return Ok(Vec::new());
    }
    match target_codec {
        AudioCodec::Flac => flac_slices_from_pcm(pcm_bytes, fr, sample_rate, channels),
        AudioCodec::Opus => pcm_slices_from_pcm(pcm_bytes, fr, sample_rate, channels),
        other => Err(format!(
            "unsupported audio codec for per-frame slicing: {other:?} \
             (only Flac and Opus are supported)"
        )),
    }
}

/// Slice raw interleaved 16-bit little-endian PCM into one FLAC stream per
/// video frame and encode them (in parallel). Shared by the ffmpeg PCM
/// extraction path ([`extract_per_frame_flac`]) and the native ZMBV+PCM
/// AVI path ([`crate::native_avi::native_audio_slices`]).
pub(crate) fn flac_slices_from_pcm(
    pcm_bytes: &[u8],
    fr: Framerate,
    sample_rate: u32,
    channels: u8,
) -> Result<Vec<Vec<u8>>, String> {
    let bytes_per_pair = (channels as usize) * 2;
    if !pcm_bytes.len().is_multiple_of(bytes_per_pair) {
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
            let chunk_pcm: &[u8] = pcm_bytes;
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

/// Slice raw interleaved 16-bit little-endian PCM into one raw s16le
/// slice per video frame (no FLAC encoding). The Opus-target per-frame
/// intermediate: the GOP splice concatenates these directly, skipping the
/// FLAC encode+decode round trip that the FLAC-target path pays.
///
/// Byte-perfect counterpart of [`flac_slices_from_pcm`]'s slicing (same
/// R.8 floor-math offsets), so a FLAC-target encode and an Opus-target
/// encode see identical per-frame sample spans.
pub(crate) fn pcm_slices_from_pcm(
    pcm_bytes: &[u8],
    fr: Framerate,
    sample_rate: u32,
    channels: u8,
) -> Result<Vec<Vec<u8>>, String> {
    let bytes_per_pair = (channels as usize) * 2;
    if !pcm_bytes.len().is_multiple_of(bytes_per_pair) {
        return Err(format!(
            "pcm size {} not multiple of {} (16-bit × {channels} channels)",
            pcm_bytes.len(),
            bytes_per_pair
        ));
    }
    let total_pairs = pcm_bytes.len() / bytes_per_pair;
    let offsets = compute_pcm_frame_offsets(total_pairs, fr, sample_rate);

    // Slicing is trivial (no encode work) — no worker pool needed.
    let mut slices = Vec::with_capacity(offsets.len());
    for (start, end) in offsets {
        slices.push(pcm_bytes[start * bytes_per_pair..end * bytes_per_pair].to_vec());
    }
    eprintln!(
        "[zmbc-encoder] sliced {} PCM frames into raw per-frame slices",
        slices.len()
    );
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
///
/// `max_samples` (interleaved) bounds the output: a few bytes of FLAC can
/// declare an arbitrarily long constant run, so untrusted input must pass
/// a physical cap; exceeding it is an error.
pub(crate) fn decode_flac_to_pcm(
    flac_stream: &[u8],
    max_samples: usize,
) -> Result<Vec<i32>, String> {
    let mut reader =
        claxon::FlacReader::new(flac_stream).map_err(|e| format!("claxon open: {e}"))?;
    let mut samples: Vec<i32> = Vec::new();
    for sample_res in reader.samples() {
        if samples.len() == max_samples {
            return Err(format!("FLAC stream exceeds {max_samples} samples"));
        }
        samples.push(sample_res.map_err(|e| format!("claxon sample: {e}"))?);
    }
    Ok(samples)
}

/// Splice the per-frame audio slices of one GOP into ONE continuous
/// audio stream per the GOP-atomic spec (see `docs/FORMAT.md` Audio-Slice
/// Semantics). Supports both FLAC and Opus output codecs.
///
/// The per-frame intermediate follows the target codec (module docs):
/// FLAC slices for a FLAC target (decoded here via claxon), raw s16le PCM
/// slices for an Opus target (concatenated directly — the FLAC round trip
/// is skipped entirely).
///
/// Algorithm (FLAC target):
/// 1. Decode each per-frame FLAC slice to PCM (via claxon).
/// 2. Concatenate the PCM buffers (per-frame boundaries are NOT preserved
///    on disk for FLAC — the decoder re-derives them from the header's
///    rational framerate + `audio_sample_rate` via R.8's floor math).
/// 3. Re-encode as ONE continuous FLAC stream (via flacenc).
///
/// Algorithm (Opus target): the per-frame slices are ALREADY raw PCM —
/// concatenate them and encode one raw Opus packet per 20 ms via the
/// in-process `opus` crate (no ffmpeg, no Ogg container). The returned
/// [`GopOpusPackets`] carries the packet lengths + pre-skip so decoders
/// can slice raw packets and trim to exact R.8 counts.
///
/// In both cases the codec stream is stored **raw** — no zlib/zstd
/// wrapper (§R.9). FLAC and Opus are already entropy-coded, so the
/// container compression bought ~1% or less while costing a decode pass;
/// the encoder sets `FLAG_AUDIO_PAYLOAD_RAW` in the header so decoders
/// skip decompression.
///
/// Returns the raw [`GopAudioStream`] plus, for Opus, the §6.35
/// packet table to stamp on the [`GopBlock`]. Empty input → empty
/// `GopAudioStream` + `None` (caller-side `AudioCodec = None` flow
/// bypasses audio entirely).
///
/// `opus_timing` places this GOP on the audio timeline — see
/// [`OpusGopTiming`]. Ignored for FLAC.
#[allow(clippy::too_many_arguments)]
pub(crate) fn splice_gop_atomic_audio(
    per_frame_slices: &[Vec<u8>],
    sample_rate: u32,
    channels: u8,
    bits_per_sample: u8,
    audio_codec: AudioCodec,
    opus_bitrate: u32,
    opus_timing: OpusGopTiming,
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
    if per_frame_slices.is_empty() {
        return Ok((GopAudioStream::default(), None));
    }

    match audio_codec {
        AudioCodec::Flac => {
            let mut all_pcm: Vec<i32> = Vec::new();
            for slice in per_frame_slices {
                if slice.is_empty() {
                    continue; // video-only frame contributes 0 PCM samples
                }
                // Our own per-frame slices, not file input.
                let pcm = decode_flac_to_pcm(slice, usize::MAX)?;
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
            // §R.9: store the FLAC stream raw — no zlib/zstd wrapper.
            Ok((
                GopAudioStream {
                    gop_audio_compressed: flac.len() as u32,
                    gop_audio_uncompressed,
                    gop_audio_payload: flac,
                },
                None,
            ))
        }
        AudioCodec::Opus => encode_gop_opus_raw(
            per_frame_slices,
            sample_rate,
            channels,
            opus_bitrate,
            opus_timing,
        ),
        other => Err(format!(
            "unsupported audio codec for splice_gop_atomic_audio: {other:?} \
             (only Flac and Opus are supported)"
        )),
    }
}

/// Encode one GOP's audio as raw Opus — fixed 20 ms packets over the
/// GOP's continuous PCM, no Ogg container (no OpusHead / OpusTags).
/// Returns the `GopAudioStream` plus the §6.35 [`GopOpusPackets`] table
/// for the caller to stamp on the [`GopBlock`].
///
/// Pipeline per GOP:
/// 1. **Concatenate the per-frame slices** — for an Opus target these are
///    raw interleaved s16le PCM (the extraction stage skips the FLAC
///    intermediate), so no decode is needed. Per-frame boundaries are not
///    preserved on disk — decoders recover them from the R.8 floor math
///    over the continuous stream, exactly as they already do for FLAC.
/// 2. Resample to the canonical 48000 Hz when the source rate differs,
///    seeding the resampler from this GOP's absolute position
///    (`source_frames_before`) so the phase matches what a single
///    file-spanning pass would have produced — see [`Resampler`].
/// 3. Encode `packets_for_span(samples, pre_skip)` packets with one
///    `opus::Encoder` kept alive across the GOP (libopus prediction state
///    spans packets). Only the trailing packets are zero-padded.
/// 4. Store the concatenated raw packets **raw** (§R.9) — no zlib/zstd
///    wrapper; the encoder sets `FLAG_AUDIO_PAYLOAD_RAW`.
///
/// Encoder pre-skip (lookahead) is captured via `get_lookahead()` and
/// stored in the table; decoders discard it once from the head of the
/// accumulated stream, then truncate to `gop_audio_samples`.
///
/// The packet count carries `pre_skip` on top of the span for exactly that
/// reason: the drop happens at the *head*, so the stream has to be that much
/// longer or the GOP's own tail is what goes missing. See
/// [`GopOpusPackets::packets_for_span`].
fn encode_gop_opus_raw(
    per_frame_slices: &[Vec<u8>],
    source_rate: u32,
    channels: u8,
    opus_bitrate: u32,
    timing: OpusGopTiming,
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

    // ── 1. Concatenate the GOP's PCM ────────────────────────────────
    // Per-frame slices for an Opus target are raw s16le PCM — no FLAC
    // decode. (The FLAC-target path keeps its own decode+re-encode.)
    let mut pcm: Vec<i16> = Vec::new();
    for slice in per_frame_slices {
        if slice.is_empty() {
            continue; // video-only frame contributes no samples
        }
        pcm.extend(
            slice
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]])),
        );
    }
    if pcm.is_empty() {
        return Ok((GopAudioStream::default(), None));
    }

    // ── 2. Resample to 48 kHz, phase-correct for this GOP's position ──
    let mut pcm = if source_rate == OPUS_SAMPLE_RATE {
        pcm
    } else {
        Resampler::at_input_offset(
            source_rate,
            OPUS_SAMPLE_RATE,
            channels,
            timing.source_frames_before,
        )
        .process(&pcm)
    };
    let chan = channels as usize;

    // The GOP's timeline slot is authoritative: pad with silence when the
    // source ran short of its video, truncate when it overshoots. Without this
    // a GOP would not fill its slot and the next GOP would start late — see
    // `OpusGopTiming::target_samples`.
    let samples = timing.target_samples;
    if samples == 0 {
        return Ok((GopAudioStream::default(), None));
    }
    pcm.resize(samples * chan, 0);
    // `gop_audio_uncompressed` is documented as the DECODED PCM byte count, so
    // measure it after the resample. Taking it before meant a 44.1 kHz source —
    // the extraction default — recorded a figure ~8.8 % under the PCM a decoder
    // actually produces, disagreeing with both FORMAT.md and the FLAC path.
    let total_uncompressed = samples * chan * 2;

    // ── 3. Fixed 20 ms packets ──────────────────────────────────────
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

    // Enough packets to push the GOP's own tail out of the encoder. libopus
    // delays its output by `pre_skip`, so the last sample of `samples` only
    // emerges once `samples + pre_skip` have been fed in — sizing the table
    // from `samples` alone left the final `pre_skip − (N×960 − samples)`
    // samples inside the encoder when it was dropped here, and every decoder
    // zero-padded the hole into an audible click at the GOP boundary.
    let packet_count = GopOpusPackets::packets_for_span(samples, pre_skip);
    // `packet_count` goes on the wire as a u16. A GOP long enough to overflow it
    // (~21.8 min of audio) would write a wrapped count that readers then reject,
    // so refuse here rather than emit a file that cannot be read back.
    if packet_count > u16::MAX as usize {
        return Err(format!(
            "GOP carries {samples} audio samples ({packet_count} Opus packets), \
             exceeding the {} the packet table can address; reduce --keyframe-interval",
            u16::MAX
        ));
    }
    let mut raw_packets: Vec<u8> = Vec::new();
    let mut packet_lens: Vec<u16> = Vec::with_capacity(packet_count);
    // Reused across packets: only the tail packet needs the zero-fill.
    let mut frame_in = vec![0i16; OPUS_PACKET_SAMPLES * chan];
    let mut out = vec![0u8; 4000];
    for p in 0..packet_count {
        // Clamped to the end: the trailing flush packet(s) begin past the PCM
        // and carry nothing but zeros — their job is to shift the encoder's
        // delay line out, not to carry samples.
        let start = (p * OPUS_PACKET_SAMPLES * chan).min(pcm.len());
        let avail = (pcm.len() - start).min(OPUS_PACKET_SAMPLES * chan);
        frame_in[..avail].copy_from_slice(&pcm[start..start + avail]);
        // Tail packet: zero the unused remainder (the only padding in a GOP).
        frame_in[avail..].fill(0);
        let n = enc
            .encode(&frame_in, &mut out)
            .map_err(|e| format!("opus encode packet {p}: {e}"))?;
        packet_lens.push(n as u16);
        raw_packets.extend_from_slice(&out[..n]);
    }

    // §R.9: store the concatenated raw packets — no zlib/zstd wrapper.
    Ok((
        GopAudioStream {
            gop_audio_compressed: raw_packets.len() as u32,
            gop_audio_uncompressed: total_uncompressed as u32,
            gop_audio_payload: raw_packets,
        },
        Some(GopOpusPackets {
            pre_skip,
            gop_audio_samples: samples as u32,
            packet_lens,
        }),
    ))
}

/// Stateful linear-interpolation resampler for interleaved s16le PCM.
/// Carries the fractional phase across calls so chunked processing keeps
/// the total output count exactly proportional to the input (no per-chunk
/// floor drift) — mirrors the player's device-rate resampler.
///
/// **Phase is a pure function of absolute input position**, which is what
/// makes per-GOP resampling correct *and* parallel-safe. Output sample `j`
/// is drawn from input position `j·ratio`, so a chunk starting at input
/// frame `I` begins at output `j0 = ceil(I / ratio)` with phase
/// `j0·ratio − I`. [`Resampler::at_input_offset`] seeds exactly that, so a
/// GOP encoded in isolation lands on the same phase a single file-spanning
/// pass would have produced. Constructing with phase 0 per GOP (as this
/// did before) reset the fractional phase at every GOP boundary, putting a
/// phase step there for any non-48 kHz source.
///
/// Threading one resampler sequentially across GOPs would have been the
/// obvious fix and is *not* viable: `write_zmbc_reencode` encodes GOPs in a
/// worker pool, so there is no sequential thread to carry.
struct Resampler {
    channels: usize,
    ratio: f64, // src_rate / dst_rate
    phase: f64,
}

impl Resampler {
    #[cfg(test)]
    fn new(src_rate: u32, dst_rate: u32, channels: u8) -> Self {
        Self::at_input_offset(src_rate, dst_rate, channels, 0)
    }

    /// Seed the phase for a chunk beginning `input_frames_before` input
    /// frames (per channel) into the stream. See the type docs.
    fn at_input_offset(
        src_rate: u32,
        dst_rate: u32,
        channels: u8,
        input_frames_before: u64,
    ) -> Self {
        let ratio = src_rate as f64 / dst_rate as f64;
        let phase = if input_frames_before == 0 || ratio <= 0.0 {
            0.0
        } else {
            let i = input_frames_before as f64;
            // First output index at or past this chunk's start, then the
            // sub-sample remainder within the chunk.
            let j0 = (i / ratio).ceil();
            (j0 * ratio - i).max(0.0)
        };
        Self {
            channels: channels as usize,
            ratio,
            phase,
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
        // Output `j`'s read position is computed as `phase + j·ratio`, not by
        // accumulating `phase += ratio`. `ratio` is generally not exactly
        // representable (44100/48000 = 147/160), so accumulation drifts: over
        // ~48 000 iterations the error grew enough to emit one spurious extra
        // sample per pass, and the drift differed between one long pass and the
        // same input processed per GOP — which would have made the phase
        // seeding in `at_input_offset` unverifiable. A single multiply keeps the
        // error at one rounding regardless of length.
        let mut j = 0usize;
        loop {
            let pos = self.phase + j as f64 * self.ratio;
            if pos >= src_frames as f64 {
                break;
            }
            let floor = pos as usize;
            let frac = pos - floor as f64;
            let ceil = (floor + 1).min(src_frames - 1);
            for c in 0..ch {
                let a = input[floor * ch + c] as f64;
                let b = input[ceil * ch + c] as f64;
                output.push((a + (b - a) * frac).round() as i16);
            }
            j += 1;
        }
        // Carry the sub-frame remainder into the next chunk.
        self.phase = (self.phase + j as f64 * self.ratio - src_frames as f64).max(0.0);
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

#[cfg(test)]
mod opus_tail_tests {
    use super::{encode_gop_opus_raw, OpusGopTiming, OPUS_PACKET_SAMPLES, OPUS_SAMPLE_RATE};
    use zmbc_core::GopOpusPackets;

    /// A GOP span that is an exact multiple of the packet size — the worst
    /// case, and a common one: the final packet has no room at all, so the
    /// legacy `ceil(span / 960)` count left the whole `pre_skip` tail inside
    /// the encoder.
    const SPAN: usize = 10 * OPUS_PACKET_SAMPLES;
    const CHAN: usize = 2;

    /// Loud 440 Hz sine, interleaved s16le — one GOP-sized slice.
    fn sine_slice(frames: usize) -> Vec<Vec<u8>> {
        let mut bytes = Vec::with_capacity(frames * CHAN * 2);
        for n in 0..frames {
            let v = (2.0 * std::f64::consts::PI * 440.0 * n as f64 / OPUS_SAMPLE_RATE as f64).sin();
            let s = (v * 12000.0) as i16;
            for _ in 0..CHAN {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
        }
        vec![bytes]
    }

    /// Decode a GOP the way every decoder does: concatenate all packets, drop
    /// `pre_skip` once from the head. Returns the interleaved stream *before*
    /// any fit-to-span padding, so a shortfall is visible instead of hidden.
    fn decode_after_pre_skip(payload: &[u8], table: &GopOpusPackets) -> Vec<f32> {
        let packets = zmbc_core::split_opus_packets(payload, table).expect("split");
        let mut dec = opus::Decoder::new(OPUS_SAMPLE_RATE, opus::Channels::Stereo).expect("dec");
        let mut scratch = vec![0.0f32; OPUS_PACKET_SAMPLES * CHAN * 6];
        let mut stream = Vec::new();
        for p in packets {
            let n = dec.decode_float(p, &mut scratch, false).expect("decode");
            stream.extend_from_slice(&scratch[..n * CHAN]);
        }
        stream.drain(..(table.pre_skip as usize * CHAN).min(stream.len()));
        stream
    }

    /// The GOP-boundary click: the encoder must emit enough packets that its
    /// own tail has left the delay line by the time the stream ends.
    ///
    /// Before the fix this GOP decoded to 9600 − 312 usable samples for a 9600
    /// sample slot, and the decoders zero-padded the missing 6.5 ms — a silent
    /// notch spliced in at every boundary.
    #[test]
    fn a_gop_decodes_to_at_least_its_whole_span() {
        let (stream, table) = encode_gop_opus_raw(
            &sine_slice(SPAN),
            OPUS_SAMPLE_RATE,
            CHAN as u8,
            96,
            OpusGopTiming {
                source_frames_before: 0,
                target_samples: SPAN,
            },
        )
        .expect("encode");
        let table = table.expect("Opus table");

        let decoded = decode_after_pre_skip(&stream.gop_audio_payload, &table);
        assert!(
            decoded.len() >= SPAN * CHAN,
            "GOP decodes to {} interleaved samples but owes {} — the last {} \
             would be zero-padded silence at the boundary",
            decoded.len(),
            SPAN * CHAN,
            SPAN * CHAN - decoded.len().min(SPAN * CHAN),
        );
    }

    /// Length alone would be satisfied by trailing silence. The tail has to be
    /// the *signal*, which is what makes the boundary inaudible.
    #[test]
    fn the_last_milliseconds_of_a_gop_carry_signal() {
        let (stream, table) = encode_gop_opus_raw(
            &sine_slice(SPAN),
            OPUS_SAMPLE_RATE,
            CHAN as u8,
            96,
            OpusGopTiming {
                source_frames_before: 0,
                target_samples: SPAN,
            },
        )
        .expect("encode");
        let table = table.expect("Opus table");

        let decoded = decode_after_pre_skip(&stream.gop_audio_payload, &table);
        // The window the legacy count used to lose: the last `pre_skip` frames
        // of the span.
        let tail_start = (SPAN - table.pre_skip as usize) * CHAN;
        let tail = &decoded[tail_start..SPAN * CHAN];
        let rms = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
        // The source sine is ±12000/32768 ≈ 0.366 peak, so ≈0.26 RMS. Anything
        // near zero means the tail is padding, not audio.
        assert!(
            rms > 0.1,
            "GOP tail RMS {rms} — the last {} frames are not the \
                 encoded signal",
            table.pre_skip
        );
    }

    /// Spans whose flush packet starts *past* the end of the PCM, which is
    /// most of them — only an exact multiple of the packet size lands the
    /// trailing packet flush on the boundary. Encoding must not index off the
    /// end to build a packet that is all padding anyway.
    #[test]
    fn a_flush_packet_beyond_the_pcm_is_still_encoded() {
        for span in [SPAN - 100, SPAN - 1, SPAN - 959, SPAN + 1, 1] {
            let (stream, table) = encode_gop_opus_raw(
                &sine_slice(span),
                OPUS_SAMPLE_RATE,
                CHAN as u8,
                96,
                OpusGopTiming {
                    source_frames_before: 0,
                    target_samples: span,
                },
            )
            .unwrap_or_else(|e| panic!("span {span}: {e}"));
            let table = table.expect("Opus table");
            let decoded = decode_after_pre_skip(&stream.gop_audio_payload, &table);
            assert!(
                decoded.len() >= span * CHAN,
                "span {span}: decoded {} of {} interleaved samples",
                decoded.len(),
                span * CHAN,
            );
        }
    }

    /// The packet count is what the readers derive, so it must match what the
    /// table implies — otherwise a file this encoder writes fails its own
    /// validation.
    #[test]
    fn the_table_declares_the_packets_it_carries() {
        let (_, table) = encode_gop_opus_raw(
            &sine_slice(SPAN),
            OPUS_SAMPLE_RATE,
            CHAN as u8,
            96,
            OpusGopTiming {
                source_frames_before: 0,
                target_samples: SPAN,
            },
        )
        .expect("encode");
        let table = table.expect("Opus table");
        assert_eq!(
            table.packet_lens.len(),
            GopOpusPackets::packets_for_span(SPAN, table.pre_skip),
        );
        assert!(GopOpusPackets::accepts_packet_count(
            table.packet_lens.len(),
            table.gop_audio_samples as usize,
            table.pre_skip,
        ));
    }
}

#[cfg(test)]
mod resampler_tests {
    use super::{Resampler, OPUS_PACKET_SAMPLES, OPUS_SAMPLE_RATE};

    /// Interleaved stereo ramp, distinct per sample so a phase slip shows up.
    fn ramp(frames: usize, offset: usize) -> Vec<i16> {
        (0..frames)
            .flat_map(|f| {
                let v = (((offset + f) % 4000) as i16) - 2000;
                [v, v]
            })
            .collect()
    }

    /// F8: resampling a GOP in isolation must land on the same phase a single
    /// file-spanning pass would have reached.
    ///
    /// This is what makes per-GOP resampling correct despite the encoder's
    /// worker pool — there is no sequential thread to carry a resampler along,
    /// so the phase has to be derivable from the GOP's absolute position.
    /// Before this, every GOP restarted at phase 0, putting a phase
    /// discontinuity at each boundary for any non-48 kHz source.
    #[test]
    fn chunked_resampling_matches_a_single_sequential_pass() {
        const SRC: u32 = 44_100; // the encoder's extraction rate
        let total = 44_100usize; // one second of source
        let chunk = 4_410usize; // ten "GOPs"

        // One pass over the whole stream.
        let mut whole = Resampler::new(SRC, OPUS_SAMPLE_RATE, 2);
        let full = whole.process(&ramp(total, 0));

        // Independently seeded per-chunk passes, concatenated.
        let mut pieced: Vec<i16> = Vec::with_capacity(full.len());
        let mut consumed = 0usize;
        while consumed < total {
            let n = chunk.min(total - consumed);
            let mut r = Resampler::at_input_offset(SRC, OPUS_SAMPLE_RATE, 2, consumed as u64);
            pieced.extend(r.process(&ramp(n, consumed)));
            consumed += n;
        }

        // Lengths must match EXACTLY: the seeded phase reproduces the
        // sequential carry, so no chunk gains or loses a sample. (This only
        // holds because `process` computes positions analytically — with the
        // old `phase += ratio` accumulation the two diverged by 18 samples.)
        assert_eq!(
            pieced.len(),
            full.len(),
            "chunked output length must equal the single-pass length"
        );
        // And a whole second of 44.1 kHz must yield exactly a second at 48 kHz.
        assert_eq!(full.len(), OPUS_SAMPLE_RATE as usize * 2);

        // And the samples themselves must track. Interpolation at a chunk's
        // final sample clamps against the chunk end rather than the true next
        // input sample, so allow a small deviation there while requiring the
        // bulk to match exactly.
        let n = full.len().min(pieced.len());
        let mismatches = (0..n).filter(|&i| full[i] != pieced[i]).count();
        assert!(
            mismatches * 200 < n,
            "{mismatches} of {n} samples diverged — phase seeding is wrong, \
             not just a chunk-edge interpolation artifact"
        );
    }

    /// A GOP starting at a whole number of output packets keeps phase 0, and
    /// the seed is always inside one input frame.
    #[test]
    fn seeded_phase_stays_within_one_input_frame() {
        for offset in [0u64, 1, 7, 4409, 44_100, 1_234_567] {
            let r = Resampler::at_input_offset(44_100, OPUS_SAMPLE_RATE, 2, offset);
            assert!(
                r.phase >= 0.0 && r.phase < 1.0,
                "offset {offset}: phase {} out of range",
                r.phase
            );
        }
        // Identity ratio: no resampling, phase must be exactly 0.
        let r = Resampler::at_input_offset(OPUS_SAMPLE_RATE, OPUS_SAMPLE_RATE, 2, 12_345);
        assert_eq!(r.phase, 0.0);
    }

    #[test]
    fn packet_size_is_twenty_milliseconds() {
        assert_eq!(OPUS_PACKET_SAMPLES, 960);
        assert_eq!(OPUS_PACKET_SAMPLES * 50, OPUS_SAMPLE_RATE as usize);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D10: the FLAC decode is bounded by the caller's physical cap — a
    /// stream declaring more samples than the GOP span is refused.
    #[test]
    fn decode_flac_to_pcm_refuses_output_past_the_cap() {
        let pcm = vec![0u8; 1000 * 2 * 2]; // 1000 stereo s16 samples
        let flac = encode_pcm_to_flac(&pcm, 44_100, 2).expect("encode");
        assert_eq!(decode_flac_to_pcm(&flac, 2000).expect("fits").len(), 2000);
        assert!(decode_flac_to_pcm(&flac, 1999).is_err());
    }
}
