use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use claxon::FlacReader;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use opus::{Channels as OpusChannels, Decoder as OpusDecoder};
use zmbc_core::AudioCodec;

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
/// decoded PCM buffer of `buf_len` interleaved samples (i16 count, i.e.
/// already ×`channels`).
///
/// Uses the **header** framerate and `base = cur_frame`, reproducing the
/// global closed form `cumulative_samples(cur_frame + f) −
/// cumulative_samples(cur_frame)`. Floor's non-linearity means
/// `cumulative_samples(f)` alone is **not** equivalent to that difference —
/// the fractional carry at the GOP's absolute position matters — so this is
/// deliberately not "simplified" to a GOP-relative form.
///
/// This previously preferred the per-GOP `gop_framerate_*` when
/// present, slicing each GOP on its own rate from `base = 0`. That
/// disagreed with the browser player, which always uses the header rate
/// (`audioTimelineSeconds`), so the same file could be sliced two different
/// ways. Both encoder paths write
/// `gop_framerate_* = header.framerate.*` verbatim, so the per-GOP value can
/// never legitimately differ.
///
/// The last pair's `end` is always clamped to `buf_len` so residual samples
/// (from `floor` rounding) land on the final frame, matching every call
/// site's convention.
fn gop_frame_sample_bounds(
    k: usize,
    buf_len: usize,
    channels: usize,
    cur_frame: u64,
    framerate: zmbc_core::Framerate,
    sample_rate: u32,
) -> Vec<(usize, usize)> {
    let (fr, sr, base) = (framerate, sample_rate, cur_frame);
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
/// only used for the per-frame rational-framerate floor math — not for Opus decode.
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
        header: &zmbc_core::ZmbcHeader,
        verbose: bool,
    ) -> Option<Self> {
        match header.audio_codec {
            AudioCodec::Flac => Self::new_flac(frames, header, verbose),
            AudioCodec::Opus => Self::new_opus(frames, header, verbose),
            AudioCodec::Pcm => Self::new_pcm(
                frames,
                header.framerate,
                header.audio_sample_rate,
                header.audio_channels.into(),
                verbose,
            ),
            _ => None,
        }
    }

    /// PCM payload: per-frame s16le bytes. Each Frame unit contributes 1
    /// frame audio. Each GOP unit contributes `frame_count` audio slices,
    /// evenly split from the per-GOP continuous PCM (last slice gets
    /// the residual samples per rational-framerate floor math).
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
            // Use rational-framerate floor math for per-frame sample boundaries,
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
    /// using rational-framerate floor math.
    fn new_opus(
        frames: &[zmbc_core::ContainerBlock],
        header: &zmbc_core::ZmbcHeader,
        verbose: bool,
    ) -> Option<Self> {
        let (framerate, compression) = (header.framerate, header.compression);
        let (audio_sample_rate, audio_channels) =
            (header.audio_sample_rate, u16::from(header.audio_channels));
        // Raw-audio files (header flag bit 6) carry FLAC/Opus payloads verbatim.
        let raw_audio = header.flags.has_audio_payload_raw();
        let ch_cfg = match audio_channels {
            1 => OpusChannels::Mono,
            2 => OpusChannels::Stereo,
            _ => {
                eprintln!("[audio] Opus: unsupported channel count {audio_channels}");
                return None;
            }
        };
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
            // One continuous Opus stream per GOP in fixed 20 ms
            // packets. Decode it whole, then split into the player's
            // per-frame slices with the same rational-framerate floor math the browser
            // player applies — packet framing carries no frame boundaries.
            let decode_result: Result<(Vec<Vec<i16>>, u32, u16), String> = {
                // Physical cap; the declared u32 is untrusted.
                let cap = header.gop_audio_cap(
                    u32::try_from(cur_frame).unwrap_or(u32::MAX),
                    opus_gop.frame_count,
                    opus_gop.audio.gop_audio_uncompressed,
                );
                // Raw-audio files carry the raw packets verbatim;
                // legacy files are zlib/zstd-wrapped.
                match zmbc_core::decompress_audio(payload, compression, raw_audio, cap) {
                    Ok(d) => match &opus_gop.opus_packets {
                        Some(op) => {
                            // The GOP's slot on the timeline, at its ABSOLUTE
                            // start frame — the same span `gop_frame_sample_bounds`
                            // slices against two lines below. Sizing the decode
                            // from it keeps this player's sequential
                            // concatenation drift-free.
                            // `frame_count()` widens the block's u16 field, so
                            // narrowing back is lossless (the ZIDX index caps a GOP at
                            // 255 frames regardless).
                            let span = zmbc_core::gop_sample_span(
                                cur_frame,
                                block.frame_count() as u16,
                                framerate,
                                OPUS_DECODE_RATE,
                            );
                            decode_raw_opus(&d, op, ch_cfg, verbose, span).map(|samples| {
                                let k = block.frame_count() as usize;
                                let ch_val = audio_channels;
                                let bounds = gop_frame_sample_bounds(
                                    k,
                                    samples.len(),
                                    ch_val as usize,
                                    cur_frame,
                                    framerate,
                                    OPUS_DECODE_RATE,
                                );
                                let starts: Vec<usize> =
                                    bounds.into_iter().map(|(st, _)| st).collect();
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
                                (gop_frames, OPUS_DECODE_RATE, ch_val)
                            })
                        }
                        None => Err(
                            "Opus GOP is missing its Opus packet table (pre-fixed-packet \
                             file; re-encode required)"
                                .to_string(),
                        ),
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
    /// FLAC stream. The encoder stores it **raw** (no
    /// zlib/zstd wrapper — the header's `FLAG_AUDIO_PAYLOAD_RAW` bit is
    /// set), so it is handed straight to `claxon::FlacReader`.
    /// Legacy files (flag clear) still carry the zlib/zstd-wrapped
    /// stream and are decompressed first — otherwise FlacReader sees
    /// zlib/zstd magic bytes (0x78 0x9C or 0x28 0xB5 0x2F 0xFD)
    /// instead of `fLaC` and surfaces "Ill-formed FLAC stream:
    /// invalid stream header" (the original bug, fixed here).
    fn new_flac(
        frames: &[zmbc_core::ContainerBlock],
        header: &zmbc_core::ZmbcHeader,
        verbose: bool,
    ) -> Option<Self> {
        let (framerate, compression) = (header.framerate, header.compression);
        let raw_audio = header.flags.has_audio_payload_raw();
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
            // The decompression-bomb cap is the GOP's physical timeline
            // bound — the lead-in's declared u32 (up to 4 GiB) only ever
            // tightens it. The same cap bounds the FLAC sample count
            // (every sample is ≥ 1 PCM byte), so a tiny stream declaring
            // hours of constant audio cannot OOM the player either.
            let decode_result: Result<(Vec<i16>, u32, u16), String> = {
                let zmbc_core::ContainerBlock::Gop(g) = block;
                let cap = header.gop_audio_cap(
                    u32::try_from(cur_frame).unwrap_or(u32::MAX),
                    g.frame_count,
                    g.audio.gop_audio_uncompressed,
                );
                // Raw-audio files carry the FLAC stream verbatim;
                // legacy files are zlib/zstd-wrapped.
                match zmbc_core::decompress_audio(payload, compression, raw_audio, cap) {
                    Ok(d) => decode_flac_slice(&d, cap),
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
                        // GOP: use rational-framerate floor math to derive per-frame
                        // sample boundaries from the header's exact rational
                        // framerate instead of a naive even-split.
                        //
                        // IMPORTANT: `samples` is the decoded FLAC stream for
                        // *this GOP only*, so the offsets are taken relative to
                        // the GOP's absolute start — the global
                        // cumulative-then-subtract form, matching the browser
                        // player's timeline exactly.
                        let bounds = gop_frame_sample_bounds(
                            k,
                            samples.len(),
                            ch as usize,
                            cur_frame,
                            framerate,
                            sr,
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
fn decode_flac_slice(
    data: impl AsRef<[u8]>,
    max_samples: usize,
) -> Result<(Vec<i16>, u32, u16), String> {
    let mut reader =
        FlacReader::new(Cursor::new(data.as_ref())).map_err(|e| format!("FLAC open: {e}"))?;
    let info = reader.streaminfo();
    let samples: Vec<i16> = reader
        .samples()
        .take(max_samples.saturating_add(1))
        .map(|s| {
            let sample = s.map_err(|e| format!("FLAC read: {e}"))?;
            Ok(sample.clamp(i16::MIN as i32, i16::MAX as i32) as i16)
        })
        .collect::<Result<Vec<i16>, String>>()?;
    if samples.len() > max_samples {
        return Err(format!("FLAC stream exceeds {max_samples} samples"));
    }
    Ok((samples, info.sample_rate, info.channels as u16))
}

/// Decode one GOP's raw Opus packets to a single continuous interleaved i16
/// buffer.
///
/// `payload` is `table.packet_lens.len()` raw Opus packets back to
/// back, each a fixed 20 ms except the last, which may be zero-padded. Opus is
/// stream-delayed, so the contract is decode-all → drop `pre_skip` **once**
/// from the stream head → fit to `expected_span`. Per-packet trimming
/// misaligns everything after the first packet.
///
/// `expected_span` (per channel) is the GOP's timeline span at its **absolute**
/// start frame, and it — not `table.gop_audio_samples` — sizes the output.
/// This matters more here than in the browser: the browser re-anchors every
/// GOP at an absolute timeline position, but this player concatenates GOPs
/// into one sequential buffer, so a per-GOP length error **accumulates**
/// (~21 ms per 1000 GOPs from a one-sample table defect). Sizing from the
/// timeline makes the drift structurally zero. The table still governs
/// *splitting*, since the packet count derives from it.
///
/// Per-frame slicing is the caller's job, via `gop_frame_sample_bounds` — the
/// same rational-framerate floor math the browser player uses. Packet framing carries no
/// frame-boundary information.
fn decode_raw_opus(
    payload: &[u8],
    table: &zmbc_core::GopOpusPackets,
    ch: OpusChannels,
    verbose: bool,
    expected_span: usize,
) -> Result<Vec<i16>, String> {
    let chan = match ch {
        OpusChannels::Mono => 1usize,
        OpusChannels::Stereo => 2usize,
    };
    // Table validation and the trim arithmetic are shared with the browser
    // decoder (`zmbc_core::opus`); only the codec call below differs, because
    // that build cannot link libopus.
    let packets = zmbc_core::split_opus_packets(payload, table)?;
    // The span sizes this GOP's PCM; hold it to the same 30 s ceiling as
    // the wasm decoder (`fit_opus_gop`) — a 255-frame GOP at 1 fps would
    // otherwise claim 255 s.
    let max_span = zmbc_core::MAX_GOP_AUDIO_SECONDS as usize * OPUS_DECODE_RATE as usize;
    if expected_span > max_span {
        return Err(format!(
            "GOP audio span {expected_span} samples exceeds the {max_span}-sample ceiling"
        ));
    }
    let fit = zmbc_core::GopSpanFit::from_span(table, expected_span);
    if !fit.is_fittable() {
        return Err(format!(
            "GOP audio sample count {} disagrees with the expected timeline span {} by {:+} \
             samples — more than one packet, so the table does not describe this GOP",
            fit.declared, fit.expected, fit.delta
        ));
    }
    let trim = fit.trim(table, chan);

    let mut dec =
        OpusDecoder::new(OPUS_DECODE_RATE, ch).map_err(|e| format!("opus decoder init: {e}"))?;
    let max_frame = (OPUS_DECODE_RATE as usize) * 120 / 1000;
    let mut scratch = vec![0i16; max_frame * chan];
    let mut stream: Vec<i16> =
        Vec::with_capacity((table.gop_audio_samples as usize + table.pre_skip as usize) * chan);

    for (i, packet) in packets.iter().enumerate() {
        let decoded = dec
            .decode(packet, &mut scratch, false)
            .map_err(|e| format!("opus decode packet {i}: {e}"))?;
        stream.extend_from_slice(&scratch[..decoded * chan]);
    }

    // Drop the encoder lookahead once from the stream head, then let the GOP's
    // timeline slot decide the length: truncate padding, pad a short tail.
    stream.drain(..trim.drop.min(stream.len()));
    stream.resize(trim.want, 0);
    if verbose {
        eprintln!(
            "[audio] Opus GOP: {} packets -> {} samples/ch{}",
            table.packet_lens.len(),
            fit.expected,
            if fit.verdict == zmbc_core::SpanVerdict::Exact {
                String::new()
            } else {
                format!(
                    " (table declared {}, {:+} vs the timeline span; fitted)",
                    fit.declared, fit.delta
                )
            }
        );
    }
    Ok(stream)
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

        let bounds = gop_frame_sample_bounds(k, buf_len, 1, cur_frame, framerate, sr);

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
    fn gop_frame_sample_bounds_always_uses_the_header_rate() {
        // This used to prefer the per-GOP rate and slice each GOP from
        // base 0. The browser player never did that — it places every GOP with
        // audioTimelineSeconds(header) — so the same file could be sliced two
        // different ways. Both encoder paths
        // write gop_framerate_* = header.framerate.*, so the header rate is
        // the only correct source and per-GOP divergence is now rejected
        // upstream in the decoders.
        let header_fr = zmbc_core::Framerate { num: 60, den: 1 };
        let sr = 48_000u32;

        // 60 fps @ 48 kHz -> exactly 800 samples/frame, and a GOP starting at
        // absolute frame 60 must be offset by the absolute cumulative form.
        let bounds = gop_frame_sample_bounds(3, usize::MAX / 2, 1, 60, header_fr, sr);
        assert_eq!(bounds[0].0, 0, "slices are GOP-relative");
        assert_eq!(bounds[0].1, 800);
        assert_eq!(bounds[1], (800, 1600));

        // Non-integer rate: spans differ frame to frame, and the absolute
        // start frame decides where the floor lands.
        let ntsc = zmbc_core::Framerate {
            num: 30_000,
            den: 1001,
        };
        let a = gop_frame_sample_bounds(2, usize::MAX / 2, 1, 0, ntsc, sr);
        let b = gop_frame_sample_bounds(2, usize::MAX / 2, 1, 1, ntsc, sr);
        assert_ne!(
            a[0].1, b[0].1,
            "the fractional carry at the GOP's absolute position must matter"
        );
    }

    /// Encode `total_samples` (per channel) as fixed 20 ms Opus packets,
    /// mirroring `encode_gop_opus_raw`. Returns the payload + packet table.
    fn encode_sine_fixed_packets(total_samples: usize) -> (Vec<u8>, zmbc_core::GopOpusPackets) {
        use opus::{Application, Channels, Encoder};
        const RATE: u32 = 48_000;
        const PKT: usize = zmbc_core::OPUS_PACKET_SAMPLES_48K;
        let mut enc = Encoder::new(RATE, Channels::Stereo, Application::Audio).expect("encoder");
        let pre_skip = enc.get_lookahead().expect("lookahead").max(0) as u16;
        let mut pcm = Vec::with_capacity(total_samples * 2);
        for n in 0..total_samples {
            let v = (2.0 * std::f64::consts::PI * 440.0 * n as f64 / RATE as f64).sin();
            let sample = (v * 12000.0) as i16;
            pcm.push(sample);
            pcm.push(sample);
        }
        let n_packets = zmbc_core::GopOpusPackets::packets_for_span(total_samples, pre_skip);
        let mut payload = Vec::new();
        let mut lens = Vec::with_capacity(n_packets);
        let mut frame_in = vec![0i16; PKT * 2];
        let mut out = vec![0u8; 4000];
        for p in 0..n_packets {
            // Clamped: the trailing flush packet(s) start past the PCM and are
            // all padding — they exist to empty the encoder's delay line.
            let start = (p * PKT * 2).min(pcm.len());
            let avail = (pcm.len() - start).min(PKT * 2);
            frame_in[..avail].copy_from_slice(&pcm[start..start + avail]);
            frame_in[avail..].fill(0);
            let n = enc.encode(&frame_in, &mut out).expect("encode");
            lens.push(n as u16);
            payload.extend_from_slice(&out[..n]);
        }
        (
            payload,
            zmbc_core::GopOpusPackets {
                pre_skip,
                gop_audio_samples: total_samples as u32,
                packet_lens: lens,
            },
        )
    }

    #[test]
    fn decode_raw_opus_discards_pre_skip_and_returns_the_gop_span() {
        // 3200 samples spans 4 packets (3×960 + 320 padded); the tail padding
        // must be truncated away by gop_audio_samples.
        let total = 3200usize;
        let (payload, table) = encode_sine_fixed_packets(total);
        assert!(table.pre_skip > 0);
        assert_eq!(table.packet_lens.len(), 4);

        let decoded = decode_raw_opus(&payload, &table, OpusChannels::Stereo, false, total)
            .expect("raw decode");
        assert_eq!(
            decoded.len(),
            total * 2,
            "output is exactly gop_audio_samples × channels"
        );

        // The stream must not begin with the encoder lookahead as silence.
        assert!(
            decoded.iter().take(200).any(|&s| s.abs() > 100),
            "pre_skip delay must be discarded, not played as leading silence"
        );

        // No interior hole: energy is present throughout, including where the
        // retired per-frame layout used to leave a padding gap.
        for window in [0usize, 700, 1500, 2500] {
            let seg = &decoded[window * 2..(window + 200) * 2];
            let rms = (seg.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>()
                / seg.len() as f64)
                .sqrt();
            assert!(rms > 500.0, "silent hole at sample {window}, rms={rms:.0}");
        }
    }

    #[test]
    fn decode_raw_opus_rejects_truncated_payload() {
        let (payload, table) = encode_sine_fixed_packets(1920);
        let err = decode_raw_opus(
            &payload[..payload.len() - 3],
            &table,
            OpusChannels::Stereo,
            false,
            1920,
        )
        .expect_err("truncated payload must error, not panic");
        assert!(err.contains("overruns payload"), "got: {err}");
    }

    #[test]
    fn decode_raw_opus_fits_an_off_by_one_table_to_the_span() {
        // A table one sample short of its slot — the relative-vs-absolute
        // encoder defect. It must be absorbed, and the output must land on the
        // span, not on the declared count.
        let total = 3200usize;
        let (payload, mut table) = encode_sine_fixed_packets(total);
        table.gop_audio_samples = (total - 1) as u32;
        let decoded = decode_raw_opus(&payload, &table, OpusChannels::Stereo, false, total)
            .expect("an off-by-one table is absorbed, not rejected");
        assert_eq!(
            decoded.len(),
            total * 2,
            "output is sized by the timeline span, not the declared count"
        );
    }

    /// A table consistent with a 31 s span is still refused — the
    /// ceiling, not the fit, bounds what one GOP may allocate.
    #[test]
    fn decode_raw_opus_rejects_a_span_above_the_ceiling() {
        let span = 31 * OPUS_DECODE_RATE as usize;
        let count = zmbc_core::GopOpusPackets::packets_for_span(span, 0);
        let table = zmbc_core::GopOpusPackets {
            pre_skip: 0,
            gop_audio_samples: span as u32,
            packet_lens: vec![1; count],
        };
        let err = decode_raw_opus(&vec![0; count], &table, OpusChannels::Stereo, false, span)
            .expect_err("a 31 s span must be rejected");
        assert!(err.contains("ceiling"), "got: {err}");
    }

    #[test]
    fn decode_raw_opus_rejects_a_gross_span_mismatch() {
        let total = 3200usize;
        let (payload, table) = encode_sine_fixed_packets(total);
        // More than one 20 ms packet away from the declared count.
        let err = decode_raw_opus(&payload, &table, OpusChannels::Stereo, false, total + 961)
            .expect_err("a gross span mismatch must be rejected");
        assert!(err.contains("expected timeline span"), "got: {err}");
    }

    /// This player concatenates GOPs into ONE sequential buffer, so unlike the
    /// browser (which re-anchors each GOP at an absolute timeline position) a
    /// per-GOP length error here **accumulates**. Sizing every GOP from its timeline
    /// span makes the total exact by construction.
    #[test]
    fn sequential_gop_concatenation_does_not_accumulate_span_error() {
        // 29.97 fps at 48 kHz — 1601.6 samples/frame, so consecutive GOPs
        // genuinely differ in length and the floor carry matters.
        let framerate = zmbc_core::Framerate {
            num: 30_000,
            den: 1001,
        };
        const GOPS: u64 = 50;
        const K: u16 = 3;

        let mut total_samples = 0usize;
        for gop in 0..GOPS {
            let start = gop * K as u64;
            let span = zmbc_core::gop_sample_span(start, K, framerate, OPUS_DECODE_RATE);
            let (payload, mut table) = encode_sine_fixed_packets(span);
            // Every GOP carries the legacy off-by-one defect.
            table.gop_audio_samples = (span - 1) as u32;
            let decoded = decode_raw_opus(&payload, &table, OpusChannels::Stereo, false, span)
                .expect("off-by-one GOPs decode");
            total_samples += decoded.len() / 2;
        }

        assert_eq!(
            total_samples,
            zmbc_core::cumulative_samples((GOPS * K as u64) as usize, framerate, OPUS_DECODE_RATE),
            "concatenated GOPs must tile the timeline exactly — no accumulated drift"
        );
    }

    #[test]
    fn decode_raw_opus_rejects_a_packet_count_inconsistent_with_the_sample_count() {
        let (payload, mut table) = encode_sine_fixed_packets(1920);
        // The mutation has to miss *both* accepted counts. Dropping one packet
        // would land on the legacy `ceil(span / 960)`, which readers accept on
        // purpose so files encoded before the tail fix keep playing.
        table.packet_lens.push(1);
        let err = decode_raw_opus(&payload, &table, OpusChannels::Stereo, false, 1920)
            .expect_err("count mismatch must be rejected");
        assert!(err.contains("expected"), "got: {err}");
    }
}
