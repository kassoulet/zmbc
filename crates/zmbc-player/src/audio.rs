use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use claxon::FlacReader;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use opus::{Channels as OpusChannels, Decoder as OpusDecoder};
use zmbc_core::{AudioCodec, CompressionType};

/// A single observation of the audio engine state at a point in time.
/// Used by the stats-for-nerds time-series overlay.
/// Fields are public for the overlay to read; clippy `dead_code` is
/// suppressed because the overlay and snapshot are in separate files.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct AudioBufferSnapshot {
    pub(crate) fill_ratio: f64,
    pub(crate) fill_samples: usize,
    pub(crate) capacity_samples: usize,
    pub(crate) underrun_samples: u64,
}

/// Per-frame sample-index boundaries `(start, end)` within a GOP's
/// decoded PCM buffer of `buf_len` interleaved samples (i16 count,
/// i.e. already ×`channels`). Two modes, selected by `time_audio`:
///
/// - **`Some(ta)` (§6.35 active):** GOP-relative floor math using
///   the GOP's OWN `gop_framerate_*`/`gop_audio_sample_rate`,
///   starting fresh at frame 0 of THIS GOP (`base = 0`). Correct
///   when framerate/sample-rate can vary GOP-to-GOP — there is no
///   meaningful "global absolute" rational rate spanning a rate
///   change, so each GOP's PCM buffer is sliced independently.
/// - **`None` (v1 / §6.35 inactive, the pre-existing behaviour):**
///   `base = cur_frame`, reproducing the original global closed-form
///   exactly — `cumulative_samples(cur_frame + f) −
///   cumulative_samples(cur_frame)`. This must stay bit-for-bit
///   identical to pre-§6.35 output: floor's non-linearity means
///   `cumulative_samples(f)` alone is **not** equivalent to
///   `cumulative_samples(cur_frame + f) − cumulative_samples(cur_frame)`
///   in general (the fractional carry at the GOP's absolute position
///   matters), so this path is deliberately not "simplified" to the
///   `base = 0` form even though that form is what §6.35 uses.
///
/// The last pair's `end` is always clamped to `buf_len` so residual
/// samples (from `floor` rounding) land on the final frame, matching
/// every existing call site's convention.
fn gop_frame_sample_bounds(
    k: usize,
    buf_len: usize,
    channels: usize,
    cur_frame: u64,
    framerate: zmbc_core::Framerate,
    sample_rate: u32,
    time_audio: Option<zmbc_core::GopTimeAudio>,
) -> Vec<(usize, usize)> {
    let (fr, sr, base) = match time_audio {
        Some(ta) if ta.gop_framerate_num != 0 => (
            zmbc_core::Framerate {
                num: ta.gop_framerate_num,
                den: ta.gop_framerate_den,
            },
            ta.gop_audio_sample_rate,
            0u64,
        ),
        _ => (framerate, sample_rate, cur_frame),
    };
    let gop_start = zmbc_core::cumulative_samples(base as usize, fr, sr);
    (0..k)
        .map(|f| {
            let start = (zmbc_core::cumulative_samples(base as usize + f, fr, sr)
                .saturating_sub(gop_start)
                * channels)
                .min(buf_len);
            let end = if f == k - 1 {
                buf_len
            } else {
                (zmbc_core::cumulative_samples(base as usize + f + 1, fr, sr)
                    .saturating_sub(gop_start)
                    * channels)
                    .min(buf_len)
            };
            (start, end)
        })
        .collect()
}

// ── Audio engine ───────────────────────────────────────────────────────────

/// Canonical Opus decode sample rate. The `opus` crate's
/// `Decoder::new()` only accepts 8000/12000/16000/24000/48000 Hz.
/// ffmpeg's libopus auto-resamples source audio to the nearest
/// supported rate, so the decoder must always use 48000 Hz. The
/// header's `audio_sample_rate` carries the *source* rate and is
/// only used for R.8 per-frame floor math — not for Opus decode.
const OPUS_DECODE_RATE: u32 = 48000;

/// Manages FLAC/PCM → PCM decoding and cpal audio output via a ring buffer.
///
/// The ring buffer is bounded to ~10 seconds of audio to prevent unbounded
/// memory growth on long captures. When the buffer is full, additional
/// frame pushes are silently dropped — the decoder thread is ahead of the
/// audio clock and will refill once the device catches up.
///
/// Capacity is derived from `(final_rate × channels × 10)` in
/// [`Self::init_audio_output`], so the upper bound tracks the device's
/// actual negotiated rate (post-resampler fallback path).
pub(crate) struct AudioEngine {
    /// PCM samples per frame (interleaved).
    pub(crate) frame_audio: Vec<Vec<i16>>,
    /// Shared ring buffer consumed by the cpal callback.
    buffer: Arc<Mutex<VecDeque<i16>>>,
    /// cpal output stream (held to keep the stream alive).
    _stream: cpal::Stream,
    sample_rate: u32,
    channels: u16,
    /// Maximum ring-buffer capacity in samples (~10 s of audio).
    buffer_cap: usize,
    /// Count of samples the cpal callback replaced with zero (underrun).
    underruns: Arc<AtomicU64>,
    /// Volume multiplier: 0..1000 integer representing 0.0..1.0.
    /// Shared with the cpal callback so volume changes apply immediately.
    volume: Arc<AtomicU32>,
    /// Which audio codec was used (for status-bar display).
    codec: AudioCodec,
    /// Ring buffer of recent audio-buffer snapshots for the stats-for-nerds
    /// time-series overlay. Lock-guarded because `push_frame` runs
    /// from the decoder thread while the overlay reads from the main thread.
    pub(crate) snapshot_history: Mutex<VecDeque<AudioBufferSnapshot>>,
}

impl AudioEngine {
    pub(crate) fn new(
        frames: &[zmbc_core::ContainerBlock],
        audio_codec: AudioCodec,
        framerate: zmbc_core::Framerate,
        compression: CompressionType,
        audio_sample_rate: u32,
        audio_channels: u16,
        raw_audio: bool,
        verbose: bool,
    ) -> Option<Self> {
        match audio_codec {
            AudioCodec::Flac => Self::new_flac(frames, framerate, compression, raw_audio, verbose),
            AudioCodec::Opus => Self::new_opus(
                frames,
                framerate,
                compression,
                audio_sample_rate,
                audio_channels,
                raw_audio,
                verbose,
            ),
            AudioCodec::Pcm => Self::new_pcm(
                frames,
                framerate,
                audio_sample_rate,
                audio_channels,
                verbose,
            ),
            _ => None,
        }
    }

    /// PCM payload: per-frame s16le bytes. Each Frame unit contributes 1
    /// frame audio. Each GOP unit contributes `frame_count` audio slices,
    /// evenly split from the per-GOP continuous PCM (last slice gets
    /// the residual samples per R.8 floor math).
    fn new_pcm(
        frames: &[zmbc_core::ContainerBlock],
        framerate: zmbc_core::Framerate,
        audio_sample_rate: u32,
        audio_channels: u16,
        verbose: bool,
    ) -> Option<Self> {
        let mut frame_audio: Vec<Vec<i16>> = Vec::new();
        let mut cur_frame: u64 = 0;
        if verbose {
            eprintln!("[audio] initialising PCM audio engine");
        }
        // ch = channels as usize, for i16-index scaling below
        // (matching the FLAC path's start_samples * ch pattern).
        let ch = audio_channels as usize;
        for block in frames {
            let payload = block.audio_payload();
            if payload.is_empty() {
                let k = block.frame_count() as usize;
                frame_audio.extend(std::iter::repeat_n(Vec::new(), k));
                cur_frame += k as u64;
                continue;
            }
            let k = block.frame_count() as usize;
            let zmbc_core::ContainerBlock::Gop(g) = block;
            // Use R.8 floor math for per-frame sample boundaries,
            // matching the FLAC decoder path.
            if payload.len() % 2 != 0 {
                eprintln!(
                    "PCM GOP at frame {cur_frame}: payload size {} not multiple of 2",
                    payload.len()
                );
                frame_audio.extend(std::iter::repeat_n(Vec::new(), k));
            } else {
                let total_samples = payload.len() / 2;
                let has_rate = framerate.num != 0 && framerate.den != 0 && audio_sample_rate > 0;
                let bounds: Vec<(usize, usize)> = if has_rate {
                    gop_frame_sample_bounds(
                        k,
                        total_samples,
                        ch,
                        cur_frame,
                        framerate,
                        audio_sample_rate,
                        g.time_audio,
                    )
                } else {
                    // No valid framerate — fall back to even-split.
                    let ppf = total_samples / k;
                    (0..k)
                        .map(|f| {
                            (
                                f * ppf,
                                if f == k - 1 {
                                    total_samples
                                } else {
                                    (f + 1) * ppf
                                },
                            )
                        })
                        .collect()
                };
                for (start, end) in bounds {
                    let samples: Vec<i16> = payload[start * 2..end * 2]
                        .chunks_exact(2)
                        .map(|c| i16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    frame_audio.push(samples);
                }
            }
            cur_frame += k as u64;
        }
        if frame_audio.iter().all(|a| a.is_empty()) {
            return None;
        }
        if verbose {
            let non_empty = frame_audio.iter().filter(|a| !a.is_empty()).count();
            eprintln!(
                "[audio] PCM: {non_empty}/{} frames with audio",
                frame_audio.len()
            );
        }
        Self::init_audio_output(
            frame_audio,
            audio_sample_rate.max(1),
            audio_channels,
            AudioCodec::Pcm,
        )
    }

    /// Opus payload: per-GOP continuous Ogg Opus stream, compressed
    /// with zlib/zstd. Decompress, parse Ogg pages manually to extract
    /// Opus packet boundaries (no `ogg` crate dependency — the Ogg
    /// page format is simple enough to parse inline), decode each
    /// packet via the `opus` crate at the canonical [`OPUS_DECODE_RATE`]
    /// (48000 Hz), and split into K per-frame audio slices for GOPs
    /// using R.8 floor math.
    fn new_opus(
        frames: &[zmbc_core::ContainerBlock],
        framerate: zmbc_core::Framerate,
        compression: CompressionType,
        audio_sample_rate: u32,
        audio_channels: u16,
        raw_audio: bool,
        verbose: bool,
    ) -> Option<Self> {
        let ch_cfg = match audio_channels {
            1 => OpusChannels::Mono,
            2 => OpusChannels::Stereo,
            _ => {
                eprintln!("[audio] Opus: unsupported channel count {audio_channels}");
                return None;
            }
        };
        // Maximum Opus frame is 120 ms.
        let max_frame_samples = (OPUS_DECODE_RATE as usize) * 120 / 1000;

        let mut frame_audio: Vec<Vec<i16>> = Vec::new();
        let mut cur_frame: u64 = 0;

        if verbose {
            eprintln!(
                "[audio] initialising Opus audio engine: {} Hz, {} ch",
                audio_sample_rate, audio_channels
            );
        }

        for block in frames {
            let payload = block.audio_payload();
            if payload.is_empty() {
                let k = block.frame_count() as usize;
                frame_audio.extend(std::iter::repeat_n(Vec::new(), k));
                cur_frame += k as u64;
                continue;
            }
            let zmbc_core::ContainerBlock::Gop(opus_gop) = block;
            let time_audio = opus_gop.time_audio;
            // §6.35 raw packets: decode per-frame directly (pre_skip discard
            // + exact R.8 per-frame trim), so per-frame slices come straight
            // out of the decoder — no Ogg page walking, no padded-duration
            // residue drifting between frames.
            let decode_result: Result<(Vec<Vec<i16>>, u32, u16), String> = {
                let cap = opus_gop.audio.gop_audio_uncompressed as usize;
                // §R.9: raw-audio files carry the raw packets / Ogg stream
                // verbatim; legacy files are zlib/zstd-wrapped.
                match zmbc_core::decompress_audio(payload, compression, raw_audio, cap) {
                    Ok(d) => match &opus_gop.opus_packets {
                        Some(op) => decode_raw_opus(
                            &d,
                            op.pre_skip as usize,
                            &op.packet_lens,
                            ch_cfg,
                            OPUS_DECODE_RATE,
                            cur_frame,
                            block.frame_count() as usize,
                            time_audio,
                            framerate,
                            verbose,
                        ),
                        None => {
                            // Legacy per-GOP Ogg stream (files encoded before
                            // the raw-packet switch).
                            decode_ogg_opus(
                                &d,
                                OPUS_DECODE_RATE,
                                ch_cfg,
                                max_frame_samples,
                                verbose,
                            )
                            .map(|(samples, sr_val, ch_val)| {
                                let k = block.frame_count() as usize;
                                let frames = if k == 1 {
                                    vec![samples]
                                } else {
                                    let bounds = gop_frame_sample_bounds(
                                        k,
                                        samples.len(),
                                        ch_val as usize,
                                        cur_frame,
                                        framerate,
                                        sr_val,
                                        time_audio,
                                    );
                                    let starts: Vec<usize> =
                                        bounds.into_iter().map(|(s, _)| s).collect();
                                    let mut gop_pcm = samples;
                                    let mut gop_frames: Vec<Vec<i16>> = Vec::with_capacity(k);
                                    for f in (0..k).rev() {
                                        let start = starts[f];
                                        let frame = if f == 0 {
                                            std::mem::take(&mut gop_pcm)
                                        } else {
                                            gop_pcm.split_off(start)
                                        };
                                        gop_frames.push(frame);
                                    }
                                    gop_frames.reverse();
                                    gop_frames
                                };
                                (frames, sr_val, ch_val)
                            })
                        }
                    },
                    Err(e) => Err(format!("decompress ({compression:?}): {e}")),
                }
            };
            match decode_result {
                Ok((frames, sr_val, ch_val)) => {
                    if verbose {
                        eprintln!(
                            "[audio] Opus GOP at frame {cur_frame}: K={}, {} frames, {} samples",
                            block.frame_count(),
                            frames.len(),
                            frames.iter().map(|f| f.len()).sum::<usize>()
                        );
                    }
                    let _ = (sr_val, ch_val);
                    frame_audio.extend(frames);
                }
                Err(e) => {
                    eprintln!("Opus decode error at frame {cur_frame}: {e}");
                    let k = block.frame_count() as usize;
                    frame_audio.extend(std::iter::repeat_n(Vec::new(), k));
                }
            }
            cur_frame += block.frame_count() as u64;
        }

        if frame_audio.iter().all(|a| a.is_empty()) {
            return None;
        }
        Self::init_audio_output(
            frame_audio,
            OPUS_DECODE_RATE,
            audio_channels,
            AudioCodec::Opus,
        )
    }

    /// FLAC payload: per-GOP continuous FLAC stream. Decode each FLAC
    /// stream independently and split into K per-frame audio slices.
    ///
    /// The GOP audio payload (`gop_audio_payload`) is the continuous
    /// FLAC stream. Since §R.9 the encoder stores it **raw** (no
    /// zlib/zstd wrapper — the header's `FLAG_AUDIO_PAYLOAD_RAW` bit is
    /// set), so it is handed straight to `claxon::FlacReader`.
    /// Legacy files (flag clear) still carry the zlib/zstd-wrapped
    /// stream and are decompressed first — otherwise FlacReader sees
    /// zlib/zstd magic bytes (0x78 0x9C or 0x28 0xB5 0x2F 0xFD)
    /// instead of `fLaC` and surfaces "Ill-formed FLAC stream:
    /// invalid stream header" (the original bug, fixed here).
    fn new_flac(
        frames: &[zmbc_core::ContainerBlock],
        framerate: zmbc_core::Framerate,
        compression: CompressionType,
        raw_audio: bool,
        verbose: bool,
    ) -> Option<Self> {
        let mut frame_audio: Vec<Vec<i16>> = Vec::new();
        let mut sample_rate: u32 = 44100;
        let mut channels: u16 = 2;
        let mut cur_frame: u64 = 0;
        let mut saw_codec: bool = false;

        for block in frames {
            let payload = block.audio_payload();
            if payload.is_empty() {
                let k = block.frame_count() as usize;
                frame_audio.extend(std::iter::repeat_n(Vec::new(), k));
                cur_frame += k as u64;
                continue;
            }
            // For GopBlock we use `gop_audio_uncompressed` (from the
            // lead-in) as the §3.2 bomb-cap for `decompress` rather
            // than `0` (unlimited). The lead-in's declared
            // uncompressed size is the authoritative target — a
            // malicious .zmbc with a tiny compressed payload that
            // decompresses to gigabytes is rejected before it can OOM
            // the player.
            let zmbc_core::ContainerBlock::Gop(flac2_gop) = block;
            let time_audio = flac2_gop.time_audio;
            let decode_result: Result<(Vec<i16>, u32, u16), String> = {
                let zmbc_core::ContainerBlock::Gop(g) = block;
                let cap = g.audio.gop_audio_uncompressed as usize;
                // §R.9: raw-audio files carry the FLAC stream verbatim;
                // legacy files are zlib/zstd-wrapped.
                match zmbc_core::decompress_audio(payload, compression, raw_audio, cap) {
                    Ok(d) => decode_flac_slice(&d),
                    Err(e) => Err(format!("decompress ({compression:?}): {e}")),
                }
            };
            match decode_result {
                Ok((samples, sr, ch)) => {
                    if !saw_codec {
                        sample_rate = sr;
                        channels = ch;
                        saw_codec = true;
                    }
                    let k = block.frame_count() as usize;
                    if k == 1 {
                        frame_audio.push(samples);
                    } else {
                        // GOP: use R.8 floor math to derive per-frame
                        // sample boundaries from the header's exact rational
                        // framerate instead of a naive even-split.
                        //
                        // IMPORTANT: `samples` is the decoded FLAC stream for
                        // *this GOP only*, so the offsets must be relative to
                        // the start of the GOP. When §6.35's per-GOP
                        // time_audio is present, `gop_frame_sample_bounds`
                        // uses THIS GOP's own framerate/rate GOP-relative
                        // (base 0); otherwise it reproduces the original
                        // global-cumulative-then-subtract math exactly.
                        let bounds = gop_frame_sample_bounds(
                            k,
                            samples.len(),
                            ch as usize,
                            cur_frame,
                            framerate,
                            sr,
                            time_audio,
                        );
                        if verbose {
                            eprintln!(
                                "[audio] GOP at frame {cur_frame}: K={k}, {} samples",
                                samples.len()
                            );
                            for (f, (start, end)) in bounds.iter().enumerate() {
                                eprintln!(
                                    "[audio]   frame {}: slice [{start}..{end}] ({} samples)",
                                    cur_frame as usize + f,
                                    end.saturating_sub(*start)
                                );
                            }
                        }
                        let starts: Vec<usize> = bounds.into_iter().map(|(s, _)| s).collect();
                        // Extract per-frame samples without cloning: use
                        // Vec::split_off in reverse order so each frame's
                        // data is moved (not copied) from the GOP PCM buffer.
                        // Total cost: O(N) element moves — one move per sample.
                        let mut gop_pcm = samples;
                        let mut gop_frames: Vec<Vec<i16>> = Vec::with_capacity(k);
                        for f in (0..k).rev() {
                            let start = starts[f];
                            let frame = if f == 0 {
                                std::mem::take(&mut gop_pcm)
                            } else {
                                gop_pcm.split_off(start)
                            };
                            gop_frames.push(frame);
                        }
                        gop_frames.reverse();
                        frame_audio.extend(gop_frames);
                    }
                }
                Err(e) => {
                    eprintln!("FLAC decode error at frame {cur_frame}: {e}");
                    let k = block.frame_count() as usize;
                    frame_audio.extend(std::iter::repeat_n(Vec::new(), k));
                }
            }
            cur_frame += block.frame_count() as u64;
        }

        if frame_audio.iter().all(|a| a.is_empty()) {
            return None;
        }

        if verbose {
            let non_empty = frame_audio.iter().filter(|a| !a.is_empty()).count();
            eprintln!(
                "[audio] FLAC: {sample_rate} Hz, {channels} ch, {non_empty}/{} frames with audio",
                frame_audio.len()
            );
        }

        Self::init_audio_output(frame_audio, sample_rate, channels, AudioCodec::Flac)
    }

    fn init_audio_output(
        mut frame_audio: Vec<Vec<i16>>,
        sample_rate: u32,
        channels: u16,
        codec: AudioCodec,
    ) -> Option<Self> {
        let host = cpal::default_host();
        let device = match host.default_output_device() {
            Some(d) => d,
            None => match host.output_devices() {
                Ok(mut devices) => match devices.next() {
                    Some(d) => d,
                    None => {
                        eprintln!("audio: no output device available; playing without audio");
                        return None;
                    }
                },
                Err(e) => {
                    eprintln!("audio: cannot enumerate devices: {e}; playing without audio");
                    return None;
                }
            },
        };

        // Query the device's default output config to determine the
        // actual sample rate the device/host will use.  If it differs
        // from the source rate, resample the PCM data to match.
        //
        // When default_output_config() fails, fall back to
        // supported_output_configs() to find the device's valid
        // sample-rate range.  The old code blindly used the source
        // rate here, which could open a stream at a rate the device
        // doesn't actually support — the classic "wrong pitch" root
        // cause when the device silently resamples or rejects it.
        let device_rate: u32 = device.default_output_config().ok().map_or_else(
            || {
                let fallback = match device.supported_output_configs() {
                    Ok(configs) => {
                        let compatible_cfg = configs
                            .into_iter()
                            .find(|c| c.channels() >= channels as cpal::ChannelCount);
                        match compatible_cfg {
                            Some(c) => {
                                let min = c.min_sample_rate();
                                let max = c.max_sample_rate();
                                // Prefer the source rate if it
                                // falls inside the device's
                                // supported range; if the
                                // source rate is above the
                                // range, prefer 44100 Hz when
                                // supported, otherwise clamp
                                // to min/max.
                                if sample_rate >= min && sample_rate <= max {
                                    sample_rate
                                } else if sample_rate < min {
                                    min
                                } else if 44100 >= min && 44100 <= max {
                                    44100
                                } else {
                                    max
                                }
                            }
                            None => 44100,
                        }
                    }
                    Err(_) => 44100,
                };
                if fallback != sample_rate {
                    eprintln!(
                        "[audio] device rate unavailable \
                             (default_output_config failed); \
                             using {fallback} Hz (source is {sample_rate} Hz)"
                    );
                }
                fallback
            },
            |cfg| cfg.sample_rate(),
        );
        let final_rate = if device_rate != sample_rate && device_rate > 0 {
            eprintln!(
                "[audio] resampling from {} Hz to {} Hz to match device",
                sample_rate, device_rate
            );
            let mut resampler = Resampler::new(sample_rate, device_rate, channels);
            for frame in frame_audio.iter_mut() {
                if !frame.is_empty() {
                    *frame = resampler.process(frame);
                }
            }
            device_rate
        } else {
            sample_rate
        };

        let buffer: Arc<Mutex<VecDeque<i16>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(65536)));
        let buffer_cap = (final_rate as usize) * (channels as usize) * 10; // ~10 s
        let underruns: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
        let volume: Arc<AtomicU32> = Arc::new(AtomicU32::new(1000)); // 1.0 = 100%

        let config = cpal::StreamConfig {
            channels: channels as cpal::ChannelCount,
            sample_rate: final_rate,
            buffer_size: cpal::BufferSize::Default,
        };

        let buf_clone = Arc::clone(&buffer);
        let underruns_clone = Arc::clone(&underruns);
        let volume_clone = Arc::clone(&volume);
        let stream = match device.build_output_stream(
            config,
            move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                let mut buf = buf_clone.lock().expect("audio callback mutex poisoned");
                let mut underrun_samples: u64 = 0;
                let vol_raw = volume_clone.load(Ordering::Relaxed);
                if vol_raw == 1000 {
                    // Fast path: volume at 100% — no scaling needed.
                    for sample in data.iter_mut() {
                        match buf.pop_front() {
                            Some(s) => *sample = s,
                            None => {
                                *sample = 0;
                                underrun_samples += 1;
                            }
                        }
                    }
                } else {
                    let vol = vol_raw as f32 / 1000.0;
                    for sample in data.iter_mut() {
                        match buf.pop_front() {
                            Some(s) => *sample = (s as f32 * vol).round() as i16,
                            None => {
                                *sample = 0;
                                underrun_samples += 1;
                            }
                        }
                    }
                }
                if underrun_samples > 0 {
                    underruns_clone.fetch_add(underrun_samples, Ordering::Relaxed);
                }
            },
            |err| eprintln!("audio stream error: {err}"),
            None,
        ) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("audio: failed to build output stream: {e}; playing without audio");
                return None;
            }
        };

        if let Err(e) = stream.play() {
            eprintln!("audio: failed to start stream: {e}; playing without audio");
            return None;
        }

        Some(Self {
            frame_audio,
            buffer,
            _stream: stream,
            sample_rate: final_rate,
            channels,
            buffer_cap,
            underruns,
            volume,
            codec,
            snapshot_history: Mutex::new(VecDeque::with_capacity(240)),
        })
    }

    pub(crate) fn push_frame(&self, frame_idx: u64, speed: f64) {
        if let Some(audio) = self.frame_audio.get(frame_idx as usize) {
            if !audio.is_empty() {
                let mut buf = self.buffer.lock().expect("audio push mutex poisoned");
                let available = self.buffer_cap.saturating_sub(buf.len());
                if available > 0 {
                    if speed == 1.0 {
                        buf.extend(audio.iter().copied().take(available));
                    } else {
                        let stretched = time_stretch(audio, self.channels, speed);
                        buf.extend(stretched.iter().copied().take(available));
                    }
                }
            }
        }
    }

    pub(crate) fn clear(&self) {
        self.buffer
            .lock()
            .expect("audio clear mutex poisoned")
            .clear();
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub(crate) fn channels(&self) -> u16 {
        self.channels
    }
    pub(crate) fn buffer_fill(&self) -> f64 {
        let len = self.buffer.lock().expect("audio fill mutex poisoned").len();
        len as f64 / self.buffer_cap.max(1) as f64
    }

    /// Maximum ring-buffer capacity in PCM samples (interleaved i16 across
    /// all channels). The ring buffer is bounded to ~10 s of audio —
    /// `buffer_cap = sample_rate * channels * 10` is set in the cpal
    /// stream init at audio.rs:653. Exposed so the F1 debug dashboard
    /// can render buffer fill in absolute units (`samples` + `seconds`)
    /// alongside the ratio.
    pub(crate) fn capacity_samples(&self) -> usize {
        self.buffer_cap
    }

    pub(crate) fn underrun_count(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }
    /// Set output volume. `vol` is clamped to 0.0..1.0 and stored as
    /// an integer 0..1000 for lock-free atomic access from the cpal
    /// callback. Changes take effect on the next callback tick.
    pub(crate) fn set_volume(&self, vol: f32) {
        let v = (vol.clamp(0.0, 1.0) * 1000.0).round() as u32;
        self.volume.store(v, Ordering::Relaxed);
    }

    /// Record a snapshot of the current buffer state for the stats-for-nerds
    /// overlay. Bounded to 240 samples; oldest evicted on overflow.
    pub(crate) fn record_snapshot(&self) {
        let fill = self.buffer_fill();
        let snap = AudioBufferSnapshot {
            fill_ratio: fill,
            fill_samples: (fill * self.buffer_cap as f64) as usize,
            capacity_samples: self.buffer_cap,
            underrun_samples: self.underruns.load(Ordering::Relaxed),
        };
        let mut hist = self.snapshot_history.lock().expect("snapshot lock");
        if hist.len() >= 240 {
            hist.pop_front();
        }
        hist.push_back(snap);
    }

    /// Return the snapshot history for the stats-for-nerds overlay.
    pub(crate) fn snapshot_history(&self) -> Vec<AudioBufferSnapshot> {
        self.snapshot_history
            .lock()
            .expect("snapshot lock")
            .iter()
            .copied()
            .collect()
    }

    pub(crate) fn codec_name(&self) -> &'static str {
        match self.codec {
            AudioCodec::Flac => "FLAC",
            AudioCodec::Pcm => "PCM",
            AudioCodec::Opus => "Opus",
            _ => "?",
        }
    }
}

/// Decode a FLAC stream (raw or pre-decompressed) to interleaved PCM
/// `i16` samples + the STREAMINFO sample rate + channel count.
///
/// Polymorphic over `impl AsRef<[u8]>` so the call site can pass either
/// a borrowed `&[u8]` (raw passthrough, no allocation) or
/// a `&Vec<u8>` (GopBlock after `decompress`). This avoids the per-frame
/// `payload.to_vec()` allocation that would otherwise burn 600+ Vecs
/// for a 30-fps capture.
fn decode_flac_slice(data: impl AsRef<[u8]>) -> Result<(Vec<i16>, u32, u16), String> {
    let mut reader =
        FlacReader::new(Cursor::new(data.as_ref())).map_err(|e| format!("FLAC open: {e}"))?;
    let info = reader.streaminfo();
    let samples: Vec<i16> = reader
        .samples()
        .map(|s| {
            let sample = s.map_err(|e| format!("FLAC read: {e}"))?;
            Ok(sample.clamp(i16::MIN as i32, i16::MAX as i32) as i16)
        })
        .collect::<Result<Vec<i16>, String>>()?;
    Ok((samples, info.sample_rate, info.channels as u16))
}

/// Decode an Ogg Opus stream (already decompressed from zlib/zstd) to
/// interleaved PCM `i16` samples + sample rate + channel count.
///
/// Parses Ogg pages manually (no `ogg` crate) — the Ogg page format is
/// simple: a 27-byte header, a segment table, and raw packet data.
/// Segment table entries < 255 mark packet boundaries; 255 means the
/// packet continues into the next segment.
///
/// The first two packets in an Ogg Opus stream are the ID header
/// ("OpusHead") and comment header ("OpusTags") — these are skipped.
/// Remaining packets are decoded via `opus::Decoder::decode()`.
fn decode_ogg_opus(
    ogg_data: &[u8],
    sample_rate: u32,
    ch: OpusChannels,
    max_frame_samples: usize,
    verbose: bool,
) -> Result<(Vec<i16>, u32, u16), String> {
    let mut decoder =
        OpusDecoder::new(sample_rate, ch).map_err(|e| format!("opus decoder init: {e}"))?;

    let channels = match ch {
        OpusChannels::Mono => 1u16,
        OpusChannels::Stereo => 2u16,
    };

    let mut all_pcm: Vec<i16> = Vec::new();
    let mut pos = 0usize;
    let mut packet_count = 0usize;
    let mut out_buf = vec![0i16; max_frame_samples * channels as usize];

    while pos + 27 <= ogg_data.len() {
        // Find "OggS" magic — after the first page, every page
        // starts exactly at the previous page's data_end.
        // Fall back to byte-by-byte scan only for the initial
        // page (in case there's leading garbage).
        if &ogg_data[pos..pos + 4] != b"OggS" {
            if pos > 0 {
                // Not at start — pages should be contiguous; the
                // stream is corrupt or not Ogg.
                break;
            }
            pos += 1;
            continue;
        }

        // Page header (27 bytes after magic):
        //   0:   4 bytes "OggS"
        //   4:   1 byte  version (must be 0)
        //   5:   1 byte  header type flags
        //   6:   8 bytes granule position (LE)
        //  14:   4 bytes serial number (LE)
        //  18:   4 bytes page sequence (LE)
        //  22:   4 bytes CRC32 (LE)
        //  26:   1 byte  page segments count (N)
        let page_segments = ogg_data[pos + 26] as usize;
        let seg_table_start = pos + 27;
        let data_start = seg_table_start + page_segments;

        if data_start > ogg_data.len() {
            break;
        }

        // Compute total data size from the segment table.
        let mut total_data = 0usize;
        for i in 0..page_segments {
            total_data += ogg_data[seg_table_start + i] as usize;
        }
        let data_end = data_start + total_data;
        if data_end > ogg_data.len() {
            break;
        }

        // Extract packets from the segment table.
        let mut seg_offset = 0usize;
        let mut pkt_start = data_start;
        for i in 0..page_segments {
            let seg_size = ogg_data[seg_table_start + i] as usize;
            seg_offset += seg_size;
            // A segment size < 255 (or the last segment on the page)
            // marks the end of a packet.
            if seg_size < 255 || i == page_segments - 1 {
                let packet = &ogg_data[pkt_start..data_start + seg_offset];
                pkt_start = data_start + seg_offset;
                packet_count += 1;

                // Skip the first two packets (OpusHead + OpusTags).
                if packet_count <= 2 {
                    continue;
                }

                // Decode this Opus audio packet.
                if !packet.is_empty() {
                    match decoder.decode(packet, &mut out_buf, false) {
                        Ok(n) => {
                            all_pcm.extend_from_slice(&out_buf[..n * channels as usize]);
                        }
                        Err(e) => {
                            // Log and continue — a single corrupt packet
                            // shouldn't kill the whole GOP.
                            if verbose {
                                eprintln!("[audio] Opus packet {} decode error: {e}", packet_count);
                            }
                        }
                    }
                }
            }
        }

        pos = data_end;
    }

    if packet_count == 0 {
        return Err("no Ogg pages found in Opus stream".into());
    }
    if all_pcm.is_empty() {
        return Err("no Opus audio packets decoded".into());
    }

    if verbose {
        eprintln!(
            "[audio] Opus: {} audio packets decoded, {} PCM samples ({} Hz, {} ch)",
            packet_count.saturating_sub(2),
            all_pcm.len(),
            sample_rate,
            channels,
        );
    }

    Ok((all_pcm, sample_rate, channels))
}

/// Decode a §6.35 raw Opus packet GOP payload into per-frame interleaved
/// i16 PCM slices.
///
/// Raw format: `packet_lens` holds one packet byte-length per video frame
/// and `pre_skip` the Opus encoder delay (samples at the audio sample
/// rate) to discard from the first packet's decoded output, carried
/// across packets when a short initial packet cannot absorb it all.
///
/// Each packet's output is then trimmed to the exact R.8 sample count of
/// its video frame (absolute-frame cumulative math, matching the encoder's
/// slice boundaries and the wasm decoder). The encoder zero-pads each
/// frame to a valid Opus duration before encoding, so without this trim
/// every packet's padded tail would bleed into the next frame and shift
/// A/V alignment by the padding per frame.
///
/// The decoder is kept alive across the whole GOP (prediction state spans
/// packets, like the per-GOP Ogg streams this format replaces).
#[allow(clippy::too_many_arguments)]
fn decode_raw_opus(
    payload: &[u8],
    pre_skip: usize,
    packet_lens: &[u16],
    ch: OpusChannels,
    sample_rate: u32,
    cur_frame: u64,
    frame_count: usize,
    time_audio: Option<zmbc_core::GopTimeAudio>,
    framerate: zmbc_core::Framerate,
    verbose: bool,
) -> Result<(Vec<Vec<i16>>, u32, u16), String> {
    if packet_lens.len() != frame_count {
        return Err(format!(
            "raw Opus packet table length {} != frame count {frame_count}",
            packet_lens.len()
        ));
    }
    let (fr, sr) = match time_audio {
        Some(ta) if ta.gop_framerate_num != 0 => (
            zmbc_core::Framerate {
                num: ta.gop_framerate_num,
                den: ta.gop_framerate_den,
            },
            ta.gop_audio_sample_rate,
        ),
        _ => (framerate, sample_rate),
    };
    // Exact per-frame R.8 sample counts at the GOP's absolute start frame
    // (floor((n+1)·R) − floor(n·R)) — same math the encoder uses to slice
    // the source audio and the wasm decoder uses to trim packets.
    let counts: Vec<usize> = (0..frame_count)
        .map(|f| {
            zmbc_core::cumulative_samples(cur_frame as usize + f + 1, fr, sr).saturating_sub(
                zmbc_core::cumulative_samples(cur_frame as usize + f, fr, sr),
            )
        })
        .collect();

    let channels = match ch {
        OpusChannels::Mono => 1usize,
        OpusChannels::Stereo => 2usize,
    };
    let mut decoder =
        OpusDecoder::new(sample_rate, ch).map_err(|e| format!("opus decoder init: {e}"))?;
    // Maximum Opus frame is 120 ms.
    let max_frame_samples = (sample_rate as usize) * 120 / 1000;
    let mut out_buf = vec![0i16; max_frame_samples * channels];

    // Accumulate the decoded stream (interleaved i16), tracking each
    // packet's decoded length. Opus is stream-delayed: frame content bleeds
    // across packet boundaries, so per-packet trimming would misalign every
    // frame after the first. Instead we drop the encoder lookahead once from
    // the accumulated stream and carve per-frame R.8 counts, advancing by
    // each packet's actual decoded (padded) length.
    let mut stream: Vec<i16> = Vec::new();
    let mut decoded_counts: Vec<usize> = Vec::with_capacity(frame_count);
    let mut pos = 0usize;
    for (i, &len) in packet_lens.iter().enumerate() {
        let end = pos + len as usize;
        if end > payload.len() {
            return Err(format!(
                "raw Opus packet table overruns payload at frame {i} ({end} > {})",
                payload.len()
            ));
        }
        let packet = &payload[pos..end];
        pos = end;
        if packet.is_empty() {
            // The encoder contract is one non-empty packet per frame (it
            // writes a minimal silent packet for video-only frames), so a
            // zero-length packet is a malformed payload — erroring is
            // safer than silently misaligning the frame carve.
            return Err(format!(
                "raw Opus packet table: zero-length packet at frame {i}"
            ));
        }
        let decoded = decoder
            .decode(packet, &mut out_buf, false)
            .map_err(|e| format!("opus packet {i}: {e}"))?;
        decoded_counts.push(decoded);
        stream.extend_from_slice(&out_buf[..decoded * channels]);
    }
    if pos != payload.len() {
        return Err(format!(
            "raw Opus packet table under-reads payload: {pos} of {} bytes",
            payload.len()
        ));
    }
    if stream.is_empty() {
        return Err("no Opus audio packets decoded".into());
    }

    // Drop the encoder lookahead once from the accumulated stream.
    let drop = pre_skip.saturating_mul(channels).min(stream.len());
    let stream = &stream[drop..];

    // Carve each frame's exact R.8 count, advancing by the packet's decoded
    // (padded) length so inter-frame padding is skipped and every frame's
    // audio sits at its true position.
    let mut frames: Vec<Vec<i16>> = Vec::with_capacity(frame_count);
    let mut offset = 0usize;
    for (&want, &decoded) in counts.iter().zip(decoded_counts.iter()) {
        let want_ch = want * channels;
        let avail = stream.len().saturating_sub(offset).min(want_ch);
        // `offset` may run past `stream.len()` by the last packet (e.g. a
        // trailing video-only frame decodes fewer samples than pre_skip):
        // that is not an error, the remainder of the frame is silence.
        let mut frame: Vec<i16> = if avail > 0 {
            stream[offset..offset + avail].to_vec()
        } else {
            Vec::new()
        };
        // Pad short frames to the frame's exact R.8 count (short GOP tail).
        frame.resize(want_ch, 0);
        frames.push(frame);
        offset = offset.saturating_add(decoded * channels);
    }
    if frames.iter().all(|f| f.is_empty()) {
        return Err("no Opus audio packets decoded".into());
    }
    if verbose {
        eprintln!("[audio] Opus raw: {frame_count} packets decoded");
    }
    Ok((frames, sample_rate, channels as u16))
}

/// Stateful linear-interpolation resampler for interleaved i16 PCM.
/// Carries fractional phase across frame boundaries so the total
/// output sample count across all frames matches the ideal ratio
/// (no per-frame floor-truncation drift).
struct Resampler {
    channels: usize,
    ratio: f64, // src_rate / dst_rate
    phase: f64, // current fractional source position
}

impl Resampler {
    fn new(src_rate: u32, dst_rate: u32, channels: u16) -> Self {
        Self {
            channels: channels as usize,
            ratio: src_rate as f64 / dst_rate as f64,
            phase: 0.0,
        }
    }

    /// Process one frame of interleaved i16 PCM, carrying phase
    /// across calls.  Returns the resampled output; an empty input
    /// returns an empty output (phase unchanged).
    fn process(&mut self, input: &[i16]) -> Vec<i16> {
        let src_frames = input.len() / self.channels;
        if src_frames == 0 {
            return Vec::new();
        }
        let ch = self.channels;
        // Estimate output size and pre-allocate to avoid reallocation
        // during the push loop.  For downsampling (ratio > 1) this is a
        // slight over-estimate; for upsampling it's a slight under-estimate.
        // Either way the vector amortises to the right size quickly.
        let est = src_frames.saturating_mul(ch);
        let mut output = Vec::with_capacity(est);
        // `phase as usize` truncates — this is intentional: the loop
        // condition checks the floor of the source position so we stop
        // before sampling past the last available source sample.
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
        // Floating-point edge cases could push phase just below zero
        // (e.g. when the subtraction and accumulation drift); the
        // `as usize` cast would be UB on a negative float.
        self.phase = self.phase.max(0.0);
        output
    }
}

/// Time-stretch interleaved i16 PCM by `speed` factor.
/// speed 2.0 → half the samples (plays 2× faster).
/// speed 0.5 → double the samples (plays half speed).
/// speed 1.0 is a no-op (pass-through).
/// Uses simple linear interpolation — good enough for preview
/// speed changes; a production time-stretcher would use a phase
/// vocoder or WSOLA.
fn time_stretch(samples: &[i16], channels: u16, speed: f64) -> Vec<i16> {
    let ch = channels as usize;
    let src_frames = samples.len() / ch;
    if src_frames == 0 || speed <= 0.0 {
        return Vec::new();
    }
    let dst_frames = ((src_frames as f64) / speed).round() as usize;
    if dst_frames == 0 {
        return Vec::new();
    }
    let ratio = 1.0 / speed;
    let mut out = Vec::with_capacity(dst_frames * ch);
    for df in 0..dst_frames {
        let src_pos = df as f64 * ratio;
        let floor = src_pos as usize;
        let frac = src_pos - floor as f64;
        let ceil = (floor + 1).min(src_frames - 1);
        for c in 0..ch {
            let a = samples[floor * ch + c] as f64;
            let b = samples[ceil * ch + c] as f64;
            out.push((a + (b - a) * frac).round() as i16);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gop_frame_sample_bounds_matches_global_closed_form_when_time_audio_absent() {
        // A deliberately non-GOP-aligned cur_frame (37, not a multiple
        // of any tidy K) so the fractional carry at the GOP's absolute
        // position is nonzero — this is exactly the case the doc
        // comment warns must NOT be "simplified" to base=0 math.
        let framerate = zmbc_core::Framerate {
            num: 30000,
            den: 1001,
        }; // NTSC ~29.97fps
        let sr = 48_000u32;
        let cur_frame = 37u64;
        let k = 5usize;
        let buf_len = 100_000usize; // large enough that nothing clamps

        let bounds = gop_frame_sample_bounds(k, buf_len, 1, cur_frame, framerate, sr, None);

        let gop_start = zmbc_core::cumulative_samples(cur_frame as usize, framerate, sr);
        for (f, (start, end)) in bounds.iter().enumerate() {
            let expected_start =
                zmbc_core::cumulative_samples(cur_frame as usize + f, framerate, sr)
                    .saturating_sub(gop_start);
            assert_eq!(*start, expected_start, "frame {f} start mismatch");
            if f < k - 1 {
                let expected_end =
                    zmbc_core::cumulative_samples(cur_frame as usize + f + 1, framerate, sr)
                        .saturating_sub(gop_start);
                assert_eq!(*end, expected_end, "frame {f} end mismatch");
            } else {
                assert_eq!(*end, buf_len, "last frame must absorb the residual");
            }
        }
    }

    #[test]
    fn gop_frame_sample_bounds_uses_this_gops_own_rate_when_time_audio_present() {
        // Two GOPs at different framerate/sample-rate. Each GOP's
        // bounds must be computed GOP-relative from ITS OWN rate, not
        // the global fallback passed in (50/1, 44_100) — proving a
        // later GOP with a different rate doesn't inherit an earlier
        // GOP's rate or absolute frame position.
        let global_fallback_fr = zmbc_core::Framerate { num: 50, den: 1 };
        let global_fallback_sr = 44_100u32;

        let ta_gop0 = zmbc_core::GopTimeAudio {
            gop_framerate_num: 60,
            gop_framerate_den: 1,
            gop_audio_codec: 1,
            gop_audio_channels: 2,
            gop_audio_sample_rate: 48_000,
            gop_audio_bits_per_sample: 16,
        };
        let ta_gop1 = zmbc_core::GopTimeAudio {
            gop_framerate_num: 25,
            gop_framerate_den: 1,
            gop_audio_codec: 1,
            gop_audio_channels: 2,
            gop_audio_sample_rate: 32_000,
            gop_audio_bits_per_sample: 16,
        };

        // GOP 0: 60fps @ 48kHz, K=60 -> exactly 800 samples/frame.
        let bounds0 = gop_frame_sample_bounds(
            60,
            usize::MAX / 2,
            1,
            0,
            global_fallback_fr,
            global_fallback_sr,
            Some(ta_gop0),
        );
        assert_eq!(bounds0[0], (0, 800));
        assert_eq!(bounds0[1], (800, 1600));

        // GOP 1: 25fps @ 32kHz, K=25 -> exactly 1280 samples/frame.
        // cur_frame is nonzero (simulating GOP 1 starting at absolute
        // frame 60) — must be ignored since time_audio is Some.
        let bounds1 = gop_frame_sample_bounds(
            25,
            usize::MAX / 2,
            1,
            60,
            global_fallback_fr,
            global_fallback_sr,
            Some(ta_gop1),
        );
        assert_eq!(bounds1[0], (0, 1280));
        assert_eq!(bounds1[1], (1280, 2560));
    }

    /// Encode `frames` sine frames (48 kHz stereo) as raw Opus packets,
    /// zero-padded to valid Opus durations, mirroring the encoder's
    /// §6.35 raw path. Returns `(payload, pre_skip, packet_lens)`.
    fn encode_sine_raw_opus(frames: usize, samples_per_frame: usize) -> (Vec<u8>, u16, Vec<u16>) {
        use opus::{Application, Channels, Encoder};
        const RATE: u32 = 48_000;
        let mut enc = Encoder::new(RATE, Channels::Stereo, Application::Audio).expect("encoder");
        let pre_skip = enc.get_lookahead().expect("lookahead").max(0) as u16;
        let padded = samples_per_frame.div_ceil(960).max(1) * 960;
        let mut payload = Vec::new();
        let mut lens = Vec::with_capacity(frames);
        for f in 0..frames {
            let mut frame_in = vec![0i16; padded * 2];
            for s in 0..samples_per_frame {
                let v = (2.0 * std::f64::consts::PI * 440.0 * (f * samples_per_frame + s) as f64
                    / RATE as f64)
                    .sin();
                let sample = (v * 12000.0) as i16;
                frame_in[s * 2] = sample;
                frame_in[s * 2 + 1] = sample;
            }
            let mut out = vec![0u8; 4000];
            let n = enc.encode(&frame_in, &mut out).expect("encode");
            out.truncate(n);
            lens.push(n as u16);
            payload.extend_from_slice(&out);
        }
        (payload, pre_skip, lens)
    }

    #[test]
    fn decode_raw_opus_discards_pre_skip_and_trims_per_frame() {
        // 60 fps @ 48 kHz → 800 samples/frame, padded to 960 (20 ms).
        let frames = 4usize;
        let per_frame = 800usize;
        let (payload, pre_skip, lens) = encode_sine_raw_opus(frames, per_frame);
        assert!(pre_skip > 0);

        let ch = OpusChannels::Stereo;
        let (decoded, rate, channels) = decode_raw_opus(
            &payload,
            pre_skip as usize,
            &lens,
            ch,
            48_000,
            0, // cur_frame
            frames,
            None, // time_audio → uses passed framerate/sample rate
            zmbc_core::Framerate { num: 60, den: 1 },
            false,
        )
        .expect("raw decode");

        assert_eq!(rate, 48_000);
        assert_eq!(channels, 2);
        assert_eq!(decoded.len(), frames, "one slice per frame");
        // Each frame's slice is exactly its R.8 sample count × channels —
        // the 960−800 packet padding must be trimmed away.
        for (f, slice) in decoded.iter().enumerate() {
            assert_eq!(
                slice.len(),
                per_frame * 2,
                "frame {f}: padding must be trimmed to the exact R.8 count"
            );
        }
        // The first frame must not start with the encoder lookahead: its
        // leading samples are the sine (non-zero), not pre_skip silence.
        let first = &decoded[0];
        assert!(
            first.iter().take(200).any(|&s| s.abs() > 100),
            "pre_skip delay must be discarded, not played as leading silence"
        );
        // Alignment: frame 0's tail (samples 648..800, inside the 960−800
        // padding zone) must carry the sine. The old per-packet trim left a
        // 152-sample silent hole here, misaligning every later frame.
        let tail_rms: f64 = (first[648 * 2..800 * 2]
            .iter()
            .map(|&s| (s as f64) * (s as f64))
            .sum::<f64>()
            / 152.0)
            .sqrt();
        assert!(
            tail_rms > 500.0,
            "frame 0 tail must carry sine energy (no padding hole), rms={tail_rms:.0}"
        );
        // Sanity: the audio is not flat — a 440 Hz sine carries signal.
        let rms: f64 = decoded
            .iter()
            .flat_map(|s| s.iter())
            .map(|&s| (s as f64) * (s as f64))
            .sum::<f64>()
            / (frames * per_frame * 2) as f64;
        assert!(
            rms > 1e6,
            "decoded sine must carry energy, got rms={rms:.0}"
        );
    }

    #[test]
    fn decode_raw_opus_rejects_truncated_payload() {
        let (payload, pre_skip, lens) = encode_sine_raw_opus(2, 800);
        let err = decode_raw_opus(
            &payload[..payload.len() - 3],
            pre_skip as usize,
            &lens,
            OpusChannels::Stereo,
            48_000,
            0,
            2,
            None,
            zmbc_core::Framerate { num: 60, den: 1 },
            false,
        )
        .expect_err("truncated payload must error, not panic");
        assert!(err.contains("overruns payload"));
    }
}
