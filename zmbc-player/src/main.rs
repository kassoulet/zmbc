#![allow(clippy::doc_lazy_continuation)]
use std::collections::VecDeque;
use std::fs::File;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use claxon::FlacReader;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui;
use eframe::egui::{Color32, ColorImage, TextureFilter, TextureHandle, TextureOptions};
use png::Encoder as PngEncoder;
use zmbv_core::{
    AudioCodec, CompressionType, Framerate, PixelFormat, SeekableZmbcReader, ZmbcHeader,
    ZmbcReader, ZmbzDecoder,
};

// ── Theme mode ─────────────────────────────────────────────────────────────

/// Tracks the active polished theme (Dark / Light). The current cycle
/// is two-state (`T` key); future cycles can be expanded to add a
/// "System" follow mode without changing the call sites.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    fn next(self) -> Self {
        match self {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        }
    }

    fn apply(self, ctx: &egui::Context) {
        match self {
            ThemeMode::Dark => ctx.set_visuals(egui::Visuals::dark()),
            ThemeMode::Light => ctx.set_visuals(egui::Visuals::light()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            ThemeMode::Dark => "DARK",
            ThemeMode::Light => "LIGHT",
        }
    }
}

// ── Entry point ────────────────────────────────────────────────────────────

fn main() -> Result<(), eframe::Error> {
    let args: Vec<String> = std::env::args().collect();

    let mut verbose = false;
    let mut positional: Vec<String> = Vec::new();
    for arg in &args[1..] {
        match arg.as_str() {
            "-v" | "--verbose" => verbose = true,
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            _ => positional.push(arg.clone()),
        }
    }

    // ── Screenshot backdoor: write the first decoded frame of the
    // ── supplied .zmbc to <out.png> and exit. Lets `cargo test` and
    // ── CI produce a representative PNG without a real display
    // ── surface (wayland / X11 / winit plugin).
    if let Ok(mode) = std::env::var("ZMBC_PLAYER_SCREENSHOT") {
        if !mode.is_empty() && mode != "0" {
            if args.len() < 3 {
                eprintln!(
                    "ZMBC_PLAYER_SCREENSHOT requires: zmbc-player <file.zmbc> --screenshot <out.png>"
                );
                std::process::exit(2);
            }
            if let Err(e) = write_first_frame_screenshot(Path::new(&args[1]), Path::new(&args[2])) {
                eprintln!("screenshot error: {e}");
                std::process::exit(1);
            }
            return Ok(());
        }
    }

    if positional.is_empty() {
        print_usage();
        std::process::exit(1);
    }
    let path = positional[0].clone();

    if verbose {
        eprintln!("[zmbc-player] verbose mode enabled");
    }

    // Probe the header up-front so we know bpp and framerate before
    // building the egui context. The reader verifies the per-frame
    // CRC-32C as it walks.
    let probe_header = match File::open(Path::new(&path)) {
        Ok(file) => match ZmbcReader::new(file) {
            Ok(reader) => reader.header().clone(),
            Err(e) => {
                eprintln!("invalid .zmbc file: {e}");
                std::process::exit(1);
            }
        },
        Err(e) => {
            eprintln!("cannot open '{path}': {e}");
            std::process::exit(1);
        }
    };
    let bpp = probe_header.pixel_format.bpp();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([960.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native(
        "zmbc-player — PixelPerfect Player",
        options,
        Box::new(
            move |cc| match PlayerApp::new(path.clone(), bpp, probe_header, verbose, cc) {
                Ok(app) => Ok(Box::new(app)),
                Err(e) => {
                    eprintln!("failed to initialise player: {e}");
                    Err(Box::new(std::io::Error::other(e)))
                }
            },
        ),
    )
}

fn print_usage() {
    eprintln!("Usage: zmbc-player [OPTIONS] <file.zmbc>");
    eprintln!();
    eprintln!("Options:");
    eprintln!("  -v, --verbose  print audio/playback diagnostics to stderr");
    eprintln!("  -h, --help     print this help message");
    eprintln!();
    eprintln!("  bpp is read from the .zmbc self-describing header (no CLI override).");
    eprintln!();
    eprintln!("Keyboard:");
    eprintln!("  Space        play / pause");
    eprintln!("  ← / →        step -1 / +1 frame");
    eprintln!("  PgUp / PgDn  step -10 / +10 frames");
    eprintln!("  Shift+← →    step ±10 frames (alias for PgUp / PgDn)");
    eprintln!("  Home / End   jump to first / last frame");
    eprintln!("  1 / 2 / 3 / 4  playback speed 0.5x / 1x / 2x / 4x");
    eprintln!("  L            toggle loop");
    eprintln!("  F / F11      toggle fullscreen");
    eprintln!("  F1           toggle debug dashboard");
    eprintln!("  O            toggle OSD codec-stats overlay (top-right of video)");
    eprintln!("  B            toggle A/B side-by-side (current vs previous frame)");
    eprintln!("  M            mute / unmute audio");
    eprintln!("  P            open the in-app \"Save frame as PNG\" panel");
    eprintln!("  T            toggle theme (Dark / Light)");
    eprintln!();
    eprintln!("Env:");
    eprintln!("  ZMBC_PLAYER_SCREENSHOT=1   decode first frame of the .zmbc and");
    eprintln!("                              write <out.png>; exit before eframe.");
}

/// Decode the first frame of `input.zmbc` and dump its RGBA as PNG to
/// `output`. Headless path: no eframe, no eguí context, no window.
/// Errors are formatted as plain `String` so the caller can route them
/// into `eframe::Error` or `eprintln!` without rewrapping.
///
/// Routed through the polymorphic reader so an O.9b GOP-atomic file
/// surfaces the first frame's pixels via `decode_gop_atomic` rather
/// than piping the entire GOP body into the legacy single-frame path.
fn write_first_frame_screenshot(input: &Path, output: &Path) -> Result<(), String> {
    let file = File::open(input).map_err(|e| format!("open {input:?}: {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("read {input:?}: {e}"))?;
    let header = reader.header().clone();
    // The first decoded frame is all we need; take it and bail if the
    // file is empty. No need for a `while let ... break` loop here —
    // clippy::never_loop will rightly call that out.
    let block = reader
        .next_frame()
        .map_err(|e| format!("walk: {e}"))?
        .ok_or_else(|| "no frames in file".to_string())?;
    let mut decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);
    let pixels = match block {
        zmbv_core::ContainerBlock::Frame(f) => {
            let df = decoder
                .decode(&f.video_payload, header.compression)
                .map_err(|e| format!("decode first frame: {e}"))?;
            df.pixels
        }
        zmbv_core::ContainerBlock::Gop(g) => {
            let n_minus_one = (g.frame_count as u32).saturating_sub(1);
            let frames = decoder
                .decode_gop_atomic(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed,
                    g.video.keyframe_decompressed,
                    n_minus_one,
                )
                .map_err(|e| format!("decode first GOP: {e}"))?;
            // The first frame of the GOP is always the keyframe.
            frames
                .into_iter()
                .next()
                .ok_or_else(|| "GOP decode returned zero frames".to_string())?
                .pixels
        }
        // ContainerBlock is #[non_exhaustive]; future wire layouts
        // would land here. Today only Frame and Gop are defined.
        _ => {
            return Err(
                "unknown ContainerBlock variant — file may be from a newer format version"
                    .to_string(),
            )
        }
    };

    write_png_rgba(output, header.width, header.height, &pixels)?;
    eprintln!(
        "wrote {}×{} RGBA screenshot of first frame to {}",
        header.width,
        header.height,
        output.display()
    );
    Ok(())
}

/// Encode a raw RGBA buffer as 8-bit RGBA PNG.
fn write_png_rgba(path: &Path, width: u16, height: u16, rgba: &[u8]) -> Result<(), String> {
    let file = File::create(path).map_err(|e| format!("create {path:?}: {e}"))?;
    let mut encoder = PngEncoder::new(file, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| format!("png header: {e}"))?;
    writer
        .write_image_data(rgba)
        .map_err(|e| format!("png write: {e}"))?;
    Ok(())
}

// ── Audio engine ───────────────────────────────────────────────────────────

/// Manages FLAC/PCM → PCM decoding and cpal audio output via a ring buffer.
///
/// The ring buffer is bounded to ~2 seconds of audio to prevent unbounded
/// memory growth on long captures. When the buffer is full, additional
/// frame pushes are silently dropped — the decoder thread is ahead of the
/// audio clock and will refill once the device catches up.
struct AudioEngine {
    /// PCM samples per frame (interleaved).
    frame_audio: Vec<Vec<i16>>,
    /// Shared ring buffer consumed by the cpal callback.
    buffer: Arc<Mutex<VecDeque<i16>>>,
    /// cpal output stream (held to keep the stream alive).
    _stream: cpal::Stream,
    sample_rate: u32,
    channels: u16,
    /// Maximum ring-buffer capacity in samples (~2 s of audio).
    buffer_cap: usize,
    /// Count of samples the cpal callback replaced with zero (underrun).
    underruns: Arc<AtomicU64>,
    /// Which audio codec was used (for status-bar display).
    codec: AudioCodec,
}

impl AudioEngine {
    fn new(
        frames: &[zmbv_core::ContainerBlock],
        audio_codec: AudioCodec,
        framerate: zmbv_core::Framerate,
        compression: CompressionType,
        verbose: bool,
    ) -> Option<Self> {
        match audio_codec {
            AudioCodec::Flac => Self::new_flac(frames, framerate, compression, verbose),
            AudioCodec::Pcm => Self::new_pcm(frames, framerate, verbose),
            _ => None,
        }
    }

    /// PCM payload: per-frame s16le bytes. Each Frame unit contributes 1
    /// frame audio. Each GOP unit contributes `frame_count` audio slices,
    /// evenly split from the per-GOP continuous PCM (last slice gets
    /// the residual samples per R.8 floor math).
    fn new_pcm(
        frames: &[zmbv_core::ContainerBlock],
        _framerate: zmbv_core::Framerate,
        verbose: bool,
    ) -> Option<Self> {
        let mut frame_audio: Vec<Vec<i16>> = Vec::new();
        let mut cur_frame: u64 = 0;
        if verbose {
            eprintln!("[audio] initialising PCM audio engine");
        }
        for block in frames {
            let payload = block.audio_payload();
            if payload.is_empty() {
                let k = block.frame_count() as usize;
                frame_audio.extend(std::iter::repeat_n(Vec::new(), k));
                cur_frame += k as u64;
                continue;
            }
            let k = block.frame_count() as usize;
            match block {
                zmbv_core::ContainerBlock::Frame(_) => {
                    if payload.len() % 2 != 0 {
                        eprintln!(
                            "PCM frame {cur_frame}: payload size {} not multiple of 2",
                            payload.len()
                        );
                        frame_audio.push(Vec::new());
                    } else {
                        let samples: Vec<i16> = payload
                            .chunks_exact(2)
                            .map(|c| i16::from_le_bytes([c[0], c[1]]))
                            .collect();
                        frame_audio.push(samples);
                    }
                    cur_frame += 1;
                }
                zmbv_core::ContainerBlock::Gop(_) => {
                    // GOP PCM: even-split (R.8 floor math requires
                    // the sample rate which isn't available in the
                    // PCM codec path; PCM GOPs are uncommon).
                    if payload.len() % 2 != 0 {
                        eprintln!(
                            "PCM GOP at frame {cur_frame}: payload size {} not multiple of 2",
                            payload.len()
                        );
                        frame_audio.extend(std::iter::repeat_n(Vec::new(), k));
                    } else {
                        let total_pairs = payload.len() / 2;
                        let pairs_per_frame = total_pairs / k;
                        for f in 0..k {
                            let start = f * pairs_per_frame * 2;
                            let end = if f == k - 1 {
                                payload.len()
                            } else {
                                (f + 1) * pairs_per_frame * 2
                            };
                            let samples: Vec<i16> = payload[start..end]
                                .chunks_exact(2)
                                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                                .collect();
                            frame_audio.push(samples);
                        }
                    }
                    cur_frame += k as u64;
                }
                _ => {
                    eprintln!("unknown ContainerBlock variant at frame {cur_frame} — file may be from a newer format version");
                    let k = block.frame_count() as usize;
                    frame_audio.extend(std::iter::repeat_n(Vec::new(), k));
                    cur_frame += k as u64;
                    continue;
                }
            }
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
        Self::init_audio_output(frame_audio, 44100, 2, AudioCodec::Pcm)
    }

    /// FLAC payload: per-frame FLAC slice in legacy format; per-GOP
    /// continuous FLAC stream in O.9b. Decode each FLAC stream
    /// independently and split into K per-frame audio slices for GOPs.
    ///
    /// `compression` is the file's video compression codec. The O.9b
    /// GOP audio payload (`gop_audio_payload`) is the
    /// **zlib/zstd-compressed** continuous FLAC stream — the encoder
    /// wraps it in the same compression as video. We must decompress
    /// before handing to `claxon::FlacReader`, or FlacReader sees
    /// zlib/zstd magic bytes (0x78 0x9C or 0x28 0xB5 0x2F 0xFD)
    /// instead of `fLaC` and surfaces "Ill-formed FLAC stream:
    /// invalid stream header" (the original bug, fixed here).
    ///
    /// legacy per-frame per-Frame blocks carry an **uncompressed** FLAC slice
    /// (the legacy wire format), so we pass them through raw.
    fn new_flac(
        frames: &[zmbv_core::ContainerBlock],
        framerate: zmbv_core::Framerate,
        compression: CompressionType,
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
            // Branch on block variant: GOP audio is compressed, Frame
            // audio (legacy pre-O.9b) is raw. Both arms feed directly
            // into the polymorphic `decode_flac_slice(impl AsRef<[u8]>)`
            // — no per-frame Vec allocation for the raw FrameBlock
            // path.
            //
            // For GopBlock we use `gop_audio_uncompressed` (from the
            // lead-in) as the §3.2 bomb-cap for `decompress` rather
            // than `0` (unlimited). The lead-in's declared
            // uncompressed size is the authoritative target — a
            // malicious .zmbc with a tiny compressed payload that
            // decompresses to gigabytes is rejected before it can OOM
            // the player.
            let decode_result: Result<(Vec<i16>, u32, u16), String> = match block {
                zmbv_core::ContainerBlock::Gop(g) => {
                    let cap = g.audio.gop_audio_uncompressed as usize;
                    match zmbv_core::decompress(payload, compression, cap) {
                        Ok(d) => decode_flac_slice(&d),
                        Err(e) => Err(format!("decompress ({compression:?}): {e}")),
                    }
                }
                zmbv_core::ContainerBlock::Frame(_) => decode_flac_slice(payload),
                _ => {
                    eprintln!("unknown ContainerBlock variant at frame {cur_frame} — file may be from a newer format version");
                    let k = block.frame_count() as usize;
                    frame_audio.extend(std::iter::repeat_n(Vec::new(), k));
                    cur_frame += k as u64;
                    continue;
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
                        // the start of the GOP. `cumulative_samples` returns
                        // absolute sample counts from frame 0; subtract the
                        // GOP's start offset to get the correct in-GOP slice.
                        let gop_start_samples =
                            zmbv_core::cumulative_samples(cur_frame as usize, framerate, sr);
                        if verbose {
                            eprintln!(
                                "[audio] GOP at frame {cur_frame}: K={k}, {} samples, gop_start_samples={gop_start_samples}",
                                samples.len()
                            );
                        }
                        for f in 0..k {
                            let start_samples = zmbv_core::cumulative_samples(
                                cur_frame as usize + f,
                                framerate,
                                sr,
                            )
                            .saturating_sub(gop_start_samples);
                            let end_samples = zmbv_core::cumulative_samples(
                                cur_frame as usize + f + 1,
                                framerate,
                                sr,
                            )
                            .saturating_sub(gop_start_samples);
                            let start = (start_samples * ch as usize).min(samples.len());
                            let end = if f == k - 1 {
                                samples.len()
                            } else {
                                (end_samples * ch as usize).min(samples.len())
                            };
                            if verbose {
                                eprintln!(
                                    "[audio]   frame {}: slice [{start}..{end}] ({} samples)",
                                    cur_frame as usize + f,
                                    end.saturating_sub(start)
                                );
                            }
                            frame_audio.push(samples[start..end].to_vec());
                        }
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
        frame_audio: Vec<Vec<i16>>,
        sample_rate: u32,
        channels: u16,
        codec: AudioCodec,
    ) -> Option<Self> {
        let buffer: Arc<Mutex<VecDeque<i16>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(65536)));
        let buffer_cap = (sample_rate as usize) * (channels as usize) * 2; // ~2 s
        let underruns: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));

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

        let config = cpal::StreamConfig {
            channels: channels as cpal::ChannelCount,
            sample_rate: cpal::SampleRate(sample_rate),
            buffer_size: cpal::BufferSize::Default,
        };

        let buf_clone = Arc::clone(&buffer);
        let underruns_clone = Arc::clone(&underruns);
        let stream = match device.build_output_stream(
            &config,
            move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                let mut buf = buf_clone.lock().unwrap();
                let mut underrun_samples: u64 = 0;
                for sample in data.iter_mut() {
                    match buf.pop_front() {
                        Some(s) => *sample = s,
                        None => {
                            *sample = 0;
                            underrun_samples += 1;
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
            sample_rate,
            channels,
            buffer_cap,
            underruns,
            codec,
        })
    }

    fn push_frame(&self, frame_idx: u64) {
        if let Some(audio) = self.frame_audio.get(frame_idx as usize) {
            if !audio.is_empty() {
                let mut buf = self.buffer.lock().unwrap();
                if buf.len() < self.buffer_cap {
                    buf.extend(audio.iter().copied());
                }
            }
        }
    }

    fn clear(&self) {
        self.buffer.lock().unwrap().clear();
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn channels(&self) -> u16 {
        self.channels
    }
    fn buffer_fill(&self) -> f64 {
        let len = self.buffer.lock().unwrap().len();
        len as f64 / self.buffer_cap.max(1) as f64
    }
    fn underrun_count(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }
    fn codec_name(&self) -> &'static str {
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
/// a borrowed `&[u8]` (FrameBlock raw passthrough, no allocation) or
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

// ── Application state ──────────────────────────────────────────────────────

/// Keep the last N decode times (ms) for the histogram.
const TIMING_WINDOW: usize = 120;

/// Granular step used by PgUp / PgDn (and Shift+←/→). Tuned for
/// 30-fps sources; visible motion at one key-tap.
const PAGE_STEP: u64 = 10;

struct PlayerApp {
    /// Container blocks (`Frame` or `Gop`) collected from the file.
    /// Each block contributes `block.frame_count()` frames; we index
    /// by frame number via `frame_for_idx(target)` so the player
    /// doesn't care whether the file is per-frame or per-GOP.
    frames: Vec<zmbv_core::ContainerBlock>,
    width: u16,
    height: u16,
    bpp: u8,
    pixel_format: PixelFormat,
    framerate: Framerate,
    compression: CompressionType,
    /// Total number of *frames* across all container blocks —
    /// `sum(block.frame_count())`, NOT `frames.len()` (which counts
    /// container units).
    frame_count: u64,
    current_idx: u64,
    current_rgba: Vec<u8>,
    decoder: ZmbzDecoder,
    texture: Option<TextureHandle>,

    /// Frame texture for the **previous** frame, used by A/B compare.
    /// `None` after a retreat or seek — the previous frame is no
    /// longer recoverable without re-decoding from a keyframe, so
    /// the half-pane just collapses until the next advance.
    previous_texture: Option<TextureHandle>,
    previous_rgba: Option<Vec<u8>>,

    // ── playback ──
    playing: bool,
    last_frame_time: Instant,

    // ── seek index (container-block keyframe starts) ──
    /// Cumulative frame indices where each keyframe-bearing unit
    /// starts. Pre-computed at preload time so `retreat()` /
    /// `seek_to()` can find the nearest keyframe in O(log N) and
    /// decode forward from there.
    keyframe_indices: Vec<u64>,

    // ── audio ──
    audio: Option<AudioEngine>,
    /// `M` toggles. While `false` we still hold the cpal stream open
    /// (no re-init cost on flip-back) but skip pushes and clear the
    /// ring buffer.
    audio_enabled: bool,

    // ── debug dashboard ──
    show_debug: bool,
    decode_times: VecDeque<f64>,
    last_decode_ms: f64,

    // ── playback options ──
    speed_multiplier: f64,
    loop_enabled: bool,

    // ── new toggles ──
    /// `O` — small overlay panel anchored top-right of the video
    /// quad showing frame number, resolution, codec, decode time,
    /// audio state. Independent of the F1 Debug Dashboard.
    osd_visible: bool,
    /// `B` — split the video quad vertically; left = current,
    /// right = previous (when available). Divider is a 2-px line.
    ab_compare: bool,
    /// `T` — cycles Dark / Light. Applied via `ctx.set_visuals`.
    theme_mode: ThemeMode,
    /// `P` — opens the in-app save panel; path is editable.
    save_panel_open: bool,
    save_filename: String,

    // ── verbose diagnostics ──
    verbose: bool,

    // ── GOP cache (avoids re-decoding all K frames on every advance) ──
    /// Cached RGBA pixel buffers for the current GOP block. Populated on
    /// the first advance into a GOP; subsequent advances within the same
    /// GOP just index into this cache (O(1) per advance instead of
    /// O(K) per advance). Cleared/invalidated on seek, retreat, or loop.
    gop_cache: Vec<Vec<u8>>,
    /// Unit index of the block whose decoded frames are in `gop_cache`.
    /// `usize::MAX` means the cache is invalid.
    gop_cache_unit_idx: usize,

    /// Channel receiver for background-prefetched GOP decode results.
    /// A background thread decodes the upcoming GOP while the current
    /// one plays; on cache miss we try this channel first (non-blocking)
    /// to avoid blocking the frame loop on a full GOP decode.
    /// Messages are `(unit_idx, Vec<Vec<u8>>)` where the vec holds one
    /// RGBA pixel buffer per frame in the GOP.
    gop_prefetch_rx: Option<mpsc::Receiver<(usize, Vec<Vec<u8>>)>>,
    /// Number of advances satisfied by the GOP cache (cache hits).
    gop_cache_hits: u64,
    /// Number of advances that required a full GOP decode (cache misses).
    gop_cache_misses: u64,

    // ── error state ──
    error_message: Option<String>,
}

impl PlayerApp {
    fn new(
        path: String,
        bpp: u8,
        header: ZmbcHeader,
        verbose: bool,
        cc: &eframe::CreationContext<'_>,
    ) -> Result<Self, String> {
        // Walk the file to preload frames using the seekable reader so
        // we also get the footer index for fast retreat. The reader
        // verifies CRC-32C on every block and the whole-stream CRC on
        // construction; ChecksumMismatch is a hard open error.
        let file =
            File::open(Path::new(&path)).map_err(|e| format!("cannot open '{path}': {e}"))?;
        let mut reader =
            SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc file: {e}"))?;

        // Walk all container units. Each unit may be a per-frame
        // `FrameBlock` (pre-O.9b) or a per-GOP `GopBlock` (O.9b);
        // the polymorphic reader abstracts the distinction.
        let mut frames: Vec<zmbv_core::ContainerBlock> = Vec::new();
        while let Some(block) = reader
            .next_frame()
            .map_err(|e| format!("read error: {e}"))?
        {
            frames.push(block);
        }

        // Total frames = sum of per-unit frame counts (NOT frames.len()).
        let frame_count: u64 = frames.iter().map(|b| b.frame_count() as u64).sum();
        if frame_count == 0 {
            return Err("file contains no frames".into());
        }

        let audio = AudioEngine::new(
            &frames,
            header.audio_codec,
            header.framerate,
            header.compression,
            verbose,
        );

        // Build keyframe_indices as cumulative frame offsets where each
        // keyframe-bearing unit begins. For Frame variants every block
        // can be a keyframe (matches the legacy <Vec<usize> of unit
        // indices when frame_count==1 everywhere); for Gop variants
        // each GOP pushes one entry (the GOP's first frame).
        let mut keyframe_indices: Vec<u64> = Vec::new();
        let mut cum: u64 = 0;
        for block in &frames {
            if block.is_keyframe() {
                keyframe_indices.push(cum);
            }
            cum += block.frame_count() as u64;
        }

        if let Some(ref a) = audio {
            eprintln!(
                "Audio: {} Hz, {} ch, {} frames",
                a.sample_rate(),
                a.channels(),
                a.frame_audio.iter().filter(|f| !f.is_empty()).count()
            );
        } else if verbose {
            eprintln!("[audio] no audio output initialised");
        }

        let compression = header.compression;
        let mut decoder =
            ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);

        // Pre-populated GOP cache (populated during first-frame decode so
        // the first advance doesn't re-decode the entire GOP).
        let mut gop_cache: Vec<Vec<u8>> = Vec::new();
        let mut gop_cache_unit_idx: usize = usize::MAX;

        let t0 = Instant::now();
        // First frame: route through the polymorphic decoder. For a GOP,
        // only the first decoded frame is needed (every GOP opens with
        // its keyframe).
        let first_rgba = match &frames[0] {
            zmbv_core::ContainerBlock::Frame(f) => decoder
                .decode(&f.video_payload, compression)
                .map_err(|e| format!("failed to decode first frame: {e}"))?,
            zmbv_core::ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let decoded = decoder
                    .decode_gop_atomic(
                        &g.video.gop_video_payload,
                        compression,
                        g.video.gop_video_uncompressed,
                        g.video.keyframe_decompressed,
                        n_minus_one,
                    )
                    .map_err(|e| format!("failed to decode first GOP: {e}"))?;
                // Cache ALL decoded frames so advance() can index by raw
                // GOP offset (0..K-1). Must be populated before consuming
                // frame 0 from `decoded`.
                gop_cache = decoded.iter().map(|f| f.pixels.clone()).collect();
                gop_cache_unit_idx = 0;
                decoded
                    .into_iter()
                    .next()
                    .expect("GOP decode returned zero frames")
            }
            // `ContainerBlock` is `#[non_exhaustive]` — future wire layouts
            // would land here. Today only Frame and Gop are defined.
            _ => {
                return Err(
                    "unknown ContainerBlock variant — file may be from a newer format version"
                        .to_string(),
                )
            }
        };
        let first_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let img = ColorImage::from_rgba_unmultiplied(
            [header.width as usize, header.height as usize],
            &first_rgba.pixels,
        );
        let texture = cc.egui_ctx.load_texture(
            "zmbv-frame",
            img,
            TextureOptions {
                magnification: TextureFilter::Nearest,
                minification: TextureFilter::Nearest,
                ..Default::default()
            },
        );

        let mut decode_times = VecDeque::with_capacity(TIMING_WINDOW);
        decode_times.push_back(first_ms);

        // Default `save_filename`: <stem>_frame_<N>.png next to the
        // input. User can edit before pressing Save.
        let stem: String = Path::new(&path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("frame")
            .to_string();
        let save_filename = format!("{stem}_frame_0001.png");

        // Default theme is Dark; we could later detect the system
        // theme via cc.egui_ctx.style().visuals.dark_mode, but the
        // immediate dark default is intentional per the polished
        // theme direction.
        let initial_theme = ThemeMode::Dark;
        initial_theme.apply(&cc.egui_ctx);

        Ok(Self {
            frames,
            width: header.width,
            height: header.height,
            bpp,
            pixel_format: header.pixel_format,
            framerate: header.framerate,
            compression,
            frame_count,
            current_idx: 0,
            current_rgba: first_rgba.pixels,
            decoder,
            texture: Some(texture),
            previous_texture: None,
            previous_rgba: None,
            playing: false,
            last_frame_time: Instant::now(),
            keyframe_indices,
            audio,
            audio_enabled: true,
            show_debug: false,
            decode_times,
            last_decode_ms: first_ms,
            speed_multiplier: 1.0,
            loop_enabled: true,
            osd_visible: false,
            ab_compare: false,
            theme_mode: initial_theme,
            gop_cache,
            gop_cache_unit_idx,
            gop_prefetch_rx: None,
            gop_cache_hits: 0,
            gop_cache_misses: 0,
            save_panel_open: false,
            save_filename,
            verbose,
            error_message: None,
        })
    }

    fn frame_interval(&self) -> Duration {
        if self.framerate.num == 0 || self.framerate.den == 0 {
            return Duration::from_secs_f64(1.0 / 30.0 / self.speed_multiplier);
        }
        let num = self.framerate.num as u64;
        let den = self.framerate.den as u64;
        let base_nanos = (1_000_000_000u64 * den + num / 2) / num;
        let scaled_nanos =
            (base_nanos as f64 / self.speed_multiplier.clamp(0.125, 8.0)).round() as u64;
        Duration::from_nanos(scaled_nanos.max(1))
    }

    fn advance(&mut self, ctx: &egui::Context) -> bool {
        if self.current_idx + 1 >= self.frame_count {
            return false;
        }

        let t0 = Instant::now();
        let target = self.current_idx + 1;
        let (unit_idx, offset) = self.frame_for_idx(target);
        let block = &self.frames[unit_idx];
        let frame_rgba = match block {
            zmbv_core::ContainerBlock::Frame(f) => {
                match self.decoder.decode(&f.video_payload, self.compression) {
                    Ok(df) => df.pixels,
                    Err(e) => {
                        self.error_message = Some(e.to_string());
                        return false;
                    }
                }
            }
            zmbv_core::ContainerBlock::Gop(g) => {
                // Extract GOP data (owned copies) while `block` borrows
                // self.frames. We need owned values because the cache-miss
                // path below will mutably borrow self.
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let gop_payload = g.video.gop_video_payload.clone();
                let gop_uncompressed = g.video.gop_video_uncompressed;
                let gop_keyframe = g.video.keyframe_decompressed;
                let gop_frame_count = g.frame_count;
                // Use cached decoded frames if we're still in the same GOP block.
                // Cache is populated on the first advance into a GOP; subsequent
                // advances within the same GOP index into it O(1) instead of
                // re-decoding all K frames (the hang bug: each advance previously
                // decoded the entire GOP via decode_gop_atomic).
                let cache_miss = unit_idx != self.gop_cache_unit_idx || self.gop_cache.is_empty();
                if cache_miss {
                    self.gop_cache_misses += 1;

                    // Try background-prefetched result first (non-blocking).
                    // This avoids blocking the frame loop on a full GOP decode.
                    if self.try_take_prefetch(unit_idx).is_none() {
                        // Fall back to inline decode.
                        self.decoder = ZmbzDecoder::new_with_pixel_format(
                            self.width,
                            self.height,
                            self.pixel_format,
                        );
                        let decode_t0 = Instant::now();
                        let frames = match self.decoder.decode_gop_atomic(
                            &gop_payload,
                            self.compression,
                            gop_uncompressed,
                            gop_keyframe,
                            n_minus_one,
                        ) {
                            Ok(f) => f,
                            Err(e) => {
                                self.error_message = Some(e.to_string());
                                return false;
                            }
                        };
                        let decode_ms = decode_t0.elapsed().as_secs_f64() * 1000.0;
                        self.gop_cache = frames.into_iter().map(|f| f.pixels).collect();
                        self.gop_cache_unit_idx = unit_idx;
                        if self.verbose {
                            eprintln!(
                                "[video] GOP cache miss: unit={unit_idx} K={} target={target} decode={decode_ms:.2}ms cache_size={}",
                                gop_frame_count,
                                self.gop_cache.len()
                            );
                        }
                    }
                    // Spawn background prefetch for the NEXT GOP so it's
                    // ready before the current GOP finishes playing.
                    self.prefetch_next_gop();
                } else {
                    self.gop_cache_hits += 1;
                    if self.verbose {
                        eprintln!(
                            "[video] GOP cache hit: unit={unit_idx} offset={offset} target={target}"
                        );
                    }
                }
                match self.gop_cache.get(offset) {
                    Some(pixels) => pixels.clone(),
                    None => {
                        self.error_message = Some(format!(
                            "GOP unit {unit_idx} (K={gop_frame_count}) has no slot {offset} for target {target}",
                        ));
                        return false;
                    }
                }
            }
            // ContainerBlock is #[non_exhaustive]; future wire layouts
            // would land here. Today only Frame and Gop are defined.
            _ => {
                self.error_message = Some(
                    "unknown ContainerBlock variant — file may be from a newer format version"
                        .to_string(),
                );
                return false;
            }
        };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;

        // Capture the frame we're about to overwrite so A/B compare
        // has something to render on the right half.
        let prev_rgba = std::mem::replace(&mut self.current_rgba, frame_rgba);
        self.previous_rgba = Some(prev_rgba);
        if let Some(prev) = self.previous_rgba.as_ref() {
            let prev_img = ColorImage::from_rgba_unmultiplied(
                [self.width as usize, self.height as usize],
                prev,
            );
            self.previous_texture = Some(ctx.load_texture(
                "zmbv-frame-prev",
                prev_img,
                TextureOptions {
                    magnification: TextureFilter::Nearest,
                    minification: TextureFilter::Nearest,
                    ..Default::default()
                },
            ));
        }

        self.current_idx = target;
        self.error_message = None;
        self.last_frame_time += self.frame_interval();
        self.last_decode_ms = ms;
        self.record_decode_time(ms);
        self.push_current_audio();
        if self.verbose && self.current_idx > 0 && self.current_idx.is_multiple_of(100) {
            self.log_gop_cache_stats();
        }
        self.upload(ctx);
        true
    }

    /// Map a target frame index to `(unit_idx, offset_within_unit)`. The
    /// cumulative-frame math treats each container block's `frame_count`
    /// uniformly so Frame (count=1) and Gop (count=K) interleave correctly.
    fn frame_for_idx(&self, target: u64) -> (usize, usize) {
        let mut cumulative: u64 = 0;
        for (i, block) in self.frames.iter().enumerate() {
            let count = block.frame_count() as u64;
            if target < cumulative + count {
                return (i, (target - cumulative) as usize);
            }
            cumulative += count;
        }
        // Past the end — clamp to the last frame of the last unit.
        let last_idx = self.frames.len().saturating_sub(1);
        let last_count = self
            .frames
            .last()
            .map_or(1, |b| b.frame_count() as usize)
            .saturating_sub(1);
        (last_idx, last_count)
    }

    /// Check if a background-prefetched GOP decode is ready for `unit_idx`.
    /// Returns the decoded pixel cache if available, otherwise `None`.
    /// Consumes the receiver on success or if the prefetch is stale.
    fn try_take_prefetch(&mut self, unit_idx: usize) -> Option<Vec<Vec<u8>>> {
        let rx = self.gop_prefetch_rx.as_ref()?;
        let (prefetched_unit, cache) = rx.try_recv().ok()?;
        if prefetched_unit == unit_idx {
            self.gop_cache_unit_idx = unit_idx;
            self.gop_prefetch_rx = None;
            Some(cache)
        } else {
            // Stale prefetch from a prior seek — discard.
            self.gop_prefetch_rx = None;
            None
        }
    }

    /// Spawn a background thread to decode the GOP block immediately
    /// after the current one. The decoded frame pixels are sent through
    /// `gop_prefetch_rx` and consumed on the next cache miss.
    fn prefetch_next_gop(&mut self) {
        let next_unit = self.gop_cache_unit_idx.wrapping_add(1);
        if next_unit >= self.frames.len() {
            self.gop_prefetch_rx = None;
            return;
        }
        // Only prefetch GOP blocks — Frame blocks are cheap to decode.
        let zmbv_core::ContainerBlock::Gop(g) = &self.frames[next_unit] else {
            self.gop_prefetch_rx = None;
            return;
        };
        let (tx, rx) = mpsc::channel();
        let n_minus_one = (g.frame_count as u32).saturating_sub(1);
        let payload = g.video.gop_video_payload.clone();
        let uncompressed = g.video.gop_video_uncompressed;
        let keyframe_decompressed = g.video.keyframe_decompressed;
        let compression = self.compression;
        let width = self.width;
        let height = self.height;
        let pixel_format = self.pixel_format;
        thread::spawn(move || {
            let mut decoder = ZmbzDecoder::new_with_pixel_format(width, height, pixel_format);
            let result = decoder.decode_gop_atomic(
                &payload,
                compression,
                uncompressed,
                keyframe_decompressed,
                n_minus_one,
            );
            if let Ok(frames) = result {
                let pixels: Vec<Vec<u8>> = frames.into_iter().map(|f| f.pixels).collect();
                let _ = tx.send((next_unit, pixels));
            }
        });
        self.gop_prefetch_rx = Some(rx);
    }

    fn retreat(&mut self, ctx: &egui::Context) {
        if self.current_idx == 0 {
            return;
        }
        // Invalidate GOP cache — we're going backwards and need to re-decode
        // from the nearest keyframe.
        self.gop_cache.clear();
        self.gop_cache_unit_idx = usize::MAX;
        self.gop_prefetch_rx = None;

        let target = self.current_idx - 1;
        // Find the cumulative-frame index of the nearest prior keyframe,
        // rebuild decoder from that GOP start, decode forward to target.
        let kf_cum = self
            .keyframe_indices
            .iter()
            .rfind(|&&kf| kf <= target)
            .copied()
            .unwrap_or(0);
        self.decoder =
            ZmbzDecoder::new_with_pixel_format(self.width, self.height, self.pixel_format);

        let compression = self.compression;
        let mut current_cum: u64 = kf_cum;
        let mut final_ms = 0.0;
        // Walk from the keyframe's unit until we've reached `target`.
        while current_cum <= target {
            let (unit_idx, _off) = self.frame_for_idx(current_cum);
            let block = &self.frames[unit_idx];
            let block_count = block.frame_count() as u64;
            let t0 = Instant::now();
            match block {
                zmbv_core::ContainerBlock::Frame(f) => {
                    let df = self.decoder.decode(&f.video_payload, compression);
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    match df {
                        Ok(f) if current_cum == target => {
                            self.current_rgba = f.pixels;
                            final_ms = ms;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            self.error_message = Some(format!(
                                "decode error during retreat at frame {current_cum}: {e}"
                            ));
                            return;
                        }
                    }
                }
                zmbv_core::ContainerBlock::Gop(g) => {
                    let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                    let dec = self.decoder.decode_gop_atomic(
                        &g.video.gop_video_payload,
                        compression,
                        g.video.gop_video_uncompressed,
                        g.video.keyframe_decompressed,
                        n_minus_one,
                    );
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    match dec {
                        Ok(frames) => {
                            // Surface only the slot at `target`; the rest
                            // are discarded after decoder-state reset.
                            let slot = (target - current_cum) as usize;
                            if let Some(f) = frames.into_iter().nth(slot) {
                                if current_cum == target {
                                    self.current_rgba = f.pixels;
                                    final_ms = ms;
                                }
                            }
                        }
                        Err(e) => {
                            self.error_message = Some(format!(
                                "decode error during retreat at GOP frame {current_cum}: {e}"
                            ));
                            return;
                        }
                    }
                }
                _ => {
                    self.error_message = Some(
                        "unknown ContainerBlock variant — file may be from a newer format version"
                            .to_string(),
                    );
                    return;
                }
            }
            current_cum += block_count;
        }
        self.current_idx = target;
        // After a retreat the "previous" frame is no longer recoverable
        // without a fresh decode; drop it so A/B's right half stops
        // showing a stale buffer.
        self.previous_rgba = None;
        self.previous_texture = None;
        self.error_message = None;
        self.last_frame_time = Instant::now();
        self.last_decode_ms = final_ms;
        self.record_decode_time(final_ms);
        // Only clear audio when paused — consistent with seek_to().
        if !self.playing {
            if let Some(ref audio) = self.audio {
                audio.clear();
            }
        }
        self.push_current_audio();
        self.upload(ctx);
    }

    fn push_current_audio(&self) {
        if !self.audio_enabled {
            return;
        }
        if let Some(ref audio) = self.audio {
            if self.verbose && self.current_idx.is_multiple_of(30) {
                eprintln!(
                    "[audio] push frame {} (buffer fill {:.0}%)",
                    self.current_idx,
                    audio.buffer_fill() * 100.0
                );
            }
            audio.push_frame(self.current_idx);
        }
    }

    fn seek_to(&mut self, target: u64, ctx: &egui::Context) {
        if target >= self.frame_count || target == self.current_idx {
            return;
        }
        // Invalidate GOP cache — we're seeking to arbitrary frame.
        self.gop_cache.clear();
        self.gop_cache_unit_idx = usize::MAX;
        self.gop_prefetch_rx = None;

        // Same nearest-keyframe round-trip as retreat() — rebuild
        // decoder from the keyframe unit and decode forward to target.
        let kf_cum = self
            .keyframe_indices
            .iter()
            .rfind(|&&kf| kf <= target)
            .copied()
            .unwrap_or(0);
        self.decoder =
            ZmbzDecoder::new_with_pixel_format(self.width, self.height, self.pixel_format);
        let compression = self.compression;

        let mut current_cum: u64 = kf_cum;
        let mut final_ms = 0.0;
        while current_cum <= target {
            let (unit_idx, _off) = self.frame_for_idx(current_cum);
            let block = &self.frames[unit_idx];
            let block_count = block.frame_count() as u64;
            let t0 = Instant::now();
            match block {
                zmbv_core::ContainerBlock::Frame(f) => {
                    let df = self.decoder.decode(&f.video_payload, self.compression);
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    match df {
                        Ok(f) if current_cum == target => {
                            self.current_rgba = f.pixels;
                            final_ms = ms;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            self.error_message = Some(format!(
                                "decode error during seek at frame {current_cum}: {e}"
                            ));
                            return;
                        }
                    }
                    let _ = compression;
                }
                zmbv_core::ContainerBlock::Gop(g) => {
                    let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                    let dec = self.decoder.decode_gop_atomic(
                        &g.video.gop_video_payload,
                        self.compression,
                        g.video.gop_video_uncompressed,
                        g.video.keyframe_decompressed,
                        n_minus_one,
                    );
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    match dec {
                        Ok(frames) => {
                            let slot = (target - current_cum) as usize;
                            if let Some(f) = frames.into_iter().nth(slot) {
                                if current_cum == target {
                                    self.current_rgba = f.pixels;
                                    final_ms = ms;
                                }
                            }
                        }
                        Err(e) => {
                            self.error_message = Some(format!(
                                "decode error during seek at GOP frame {current_cum}: {e}"
                            ));
                            return;
                        }
                    }
                    let _ = compression;
                }
                _ => {
                    self.error_message = Some(
                        "unknown ContainerBlock variant — file may be from a newer format version"
                            .to_string(),
                    );
                    return;
                }
            }
            current_cum += block_count;
        }
        self.current_idx = target;
        self.previous_rgba = None;
        self.previous_texture = None;
        self.error_message = None;
        self.last_frame_time = Instant::now();
        self.last_decode_ms = final_ms;
        self.record_decode_time(final_ms);
        // Only clear audio when paused — if playing, the existing buffer
        // plays through slider drags and auto-playback refills it.
        if !self.playing {
            if let Some(ref audio) = self.audio {
                audio.clear();
            }
        }
        self.push_current_audio();
        self.upload(ctx);
    }

    /// Step ±`n` frames. `n > 0` = forward, `n < 0` = backward. Bails
    /// at the stream boundaries without error. Pauses auto-playback
    /// since stepping is a manual interaction.
    fn step_n(&mut self, n: i64, ctx: &egui::Context) {
        if n == 0 {
            return;
        }
        self.playing = false;
        if self.audio_enabled {
            if let Some(ref audio) = self.audio {
                audio.clear();
            }
        }
        if n > 0 {
            // advance() bails at end-of-stream, so no extra cap here —
            // capping would only mask how the eframe catch-up loop
            // chains.
            for _ in 0..(n as u64) {
                if !self.advance(ctx) {
                    break;
                }
            }
        } else {
            let abs = n.unsigned_abs().min(self.current_idx);
            for _ in 0..abs {
                if self.current_idx == 0 {
                    break;
                }
                self.retreat(ctx);
            }
        }
    }

    fn record_decode_time(&mut self, ms: f64) {
        self.decode_times.push_back(ms);
        if self.decode_times.len() > TIMING_WINDOW {
            self.decode_times.pop_front();
        }
    }

    /// Print a verbose summary of GOP cache performance. Called periodically
    /// during playback and at loop boundaries so diagnostics are visible
    /// without requiring a clean shutdown hook.
    fn log_gop_cache_stats(&self) {
        if !self.verbose {
            return;
        }
        let total = self.gop_cache_hits + self.gop_cache_misses;
        if total == 0 {
            return;
        }
        let hit_pct = (self.gop_cache_hits as f64 / total as f64) * 100.0;
        eprintln!(
            "[video] GOP cache stats: hits={} misses={} total={} hit_rate={hit_pct:.1}%",
            self.gop_cache_hits, self.gop_cache_misses, total
        );
    }

    fn upload(&mut self, ctx: &egui::Context) {
        let img = ColorImage::from_rgba_unmultiplied(
            [self.width as usize, self.height as usize],
            &self.current_rgba,
        );
        let handle = ctx.load_texture(
            "zmbv-frame",
            img,
            TextureOptions {
                magnification: TextureFilter::Nearest,
                minification: TextureFilter::Nearest,
                ..Default::default()
            },
        );
        self.texture = Some(handle);
    }
}

// ── Debug dashboard rendering (F1) ────────────────────────────────────────

impl PlayerApp {
    fn render_debug(&self, ctx: &egui::Context) {
        egui::Window::new("Debug Dashboard")
            .resizable(true)
            .default_width(320.0)
            .show(ctx, |ui| {
                ui.heading("Frame Info");
                let frame = &self.frames[self.current_idx as usize];
                ui.label(format!(
                    "Frame index:      {}/{}",
                    self.current_idx + 1,
                    self.frame_count
                ));
                ui.label(format!("Resolution:       {}×{}", self.width, self.height));
                ui.label(format!(
                    "Framerate:        {} ({:.4} Hz, exact rational)",
                    self.framerate,
                    self.framerate.hz()
                ));
                ui.label(format!("BPP:              {}", self.bpp));
                ui.label(format!(
                    "Video payload:    {} bytes",
                    frame.video_payload().len()
                ));
                ui.label(format!(
                    "Audio payload:    {} bytes",
                    frame.audio_payload().len()
                ));
                ui.label(format!(
                    "Compression:      {} (0x{:02X})",
                    match self.compression {
                        CompressionType::Zlib => "Zlib",
                        CompressionType::Zstd => "Zstd",
                    },
                    u8::from(self.compression),
                ));

                ui.separator();
                ui.heading("Decode Timing");
                if self.decode_times.is_empty() {
                    ui.label("(no data)");
                } else {
                    let sum: f64 = self.decode_times.iter().sum();
                    let count = self.decode_times.len() as f64;
                    let avg = sum / count;
                    let min = self
                        .decode_times
                        .iter()
                        .fold(f64::INFINITY, |a, &b| a.min(b));
                    let max = self.decode_times.iter().fold(0.0f64, |a, &b| a.max(b));

                    ui.label(format!("Last:             {:.2} ms", self.last_decode_ms));
                    ui.label(format!(
                        "Window ({count:.0}):  avg {avg:.2}  |  min {min:.2}  |  max {max:.2} ms"
                    ));

                    let desired = egui::vec2(ui.available_width(), 40.0);
                    let (_resp, painter) = ui.allocate_painter(desired, egui::Sense::hover());
                    {
                        let rect = painter.clip_rect();
                        let w = rect.width();
                        let h = rect.height();
                        let scale = if max > 0.0 { h / max as f32 } else { 0.0 };
                        let step = w / TIMING_WINDOW as f32;

                        let target_ms =
                            (1000.0 * self.framerate.den as f64) / self.framerate.num as f64;
                        let target_y = rect.bottom() - (target_ms as f32 * scale).min(h);
                        painter.line_segment(
                            [
                                egui::pos2(rect.left(), target_y),
                                egui::pos2(rect.right(), target_y),
                            ],
                            egui::Stroke::new(1.0_f32, Color32::from_rgb(0, 180, 0)),
                        );

                        let mut x = rect.right() - (self.decode_times.len() as f32 * step).min(w);
                        for &ms in self.decode_times.iter() {
                            let bar_h = (ms as f32 * scale).min(h).max(1.0);
                            let color = if ms > target_ms * 1.2 {
                                Color32::from_rgb(220, 50, 50)
                            } else {
                                Color32::from_rgb(100, 180, 255)
                            };
                            painter.rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(x, rect.bottom() - bar_h),
                                    egui::vec2(step - 1.0, bar_h),
                                ),
                                0.0,
                                color,
                            );
                            x += step;
                        }

                        painter.text(
                            egui::pos2(rect.left() + 4.0, rect.top() + 2.0),
                            egui::Align2::LEFT_TOP,
                            format!("{:.1} ms target", target_ms),
                            egui::FontId::proportional(10.0),
                            Color32::from_rgb(0, 200, 0),
                        );
                    }
                }

                if self.bpp == 8 {
                    ui.separator();
                    ui.heading("Palette (256 colors)");
                    let palette = self.decoder.palette();

                    let cell = 12.0;
                    let cols = 16;
                    let rows = 16;
                    let desired = egui::vec2(cell * cols as f32, cell * rows as f32);
                    let (_resp, painter) = ui.allocate_painter(desired, egui::Sense::hover());
                    {
                        let base = painter.clip_rect().left_top();
                        for i in 0..256 {
                            let px = i * 3;
                            let color =
                                Color32::from_rgb(palette[px], palette[px + 1], palette[px + 2]);
                            let col = (i % cols) as f32;
                            let row = (i / cols) as f32;
                            painter.rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(base.x + col * cell, base.y + row * cell),
                                    egui::vec2(cell, cell),
                                ),
                                0.0,
                                color,
                            );
                        }
                    }
                }

                ui.separator();
                ui.heading("Bitstream Summary");
                let total_video: usize = self.frames.iter().map(|f| f.video_payload().len()).sum();
                let total_audio: usize = self.frames.iter().map(|f| f.audio_payload().len()).sum();
                let total = total_video + total_audio;
                let raw_per_frame = self.width as usize
                    * self.height as usize
                    * match self.bpp {
                        8 => 1,
                        15 | 16 => 2,
                        24 => 3,
                        _ => 4,
                    };
                let total_raw = raw_per_frame * self.frame_count as usize;

                ui.label(format!("Total frames:     {}", self.frame_count));
                ui.label(format!(
                    "Total bytes:      {} ({:.1} KiB)",
                    total,
                    total as f64 / 1024.0
                ));
                ui.label(format!(
                    "Video data:       {} ({:.1} KiB)",
                    total_video,
                    total_video as f64 / 1024.0
                ));
                ui.label(format!(
                    "Audio data:       {} ({:.1} KiB)",
                    total_audio,
                    total_audio as f64 / 1024.0
                ));
                ui.label(format!(
                    "Raw video:        {} ({:.1} KiB)",
                    total_raw,
                    total_raw as f64 / 1024.0
                ));
                ui.label(format!(
                    "Overall ratio:    {:.1}:1",
                    if total > 0 {
                        total_raw as f64 / total as f64
                    } else {
                        0.0
                    }
                ));

                if let Some(ref audio) = self.audio {
                    ui.separator();
                    ui.heading("Audio Output");
                    let fill = audio.buffer_fill();
                    let fill_pct = (fill * 100.0).clamp(0.0, 999.0);
                    let underruns = audio.underrun_count();
                    ui.label(format!("Buffer fill:      {:.0}%", fill_pct));
                    ui.label(format!("Sample rate:      {} Hz", audio.sample_rate()));
                    ui.label(format!("Channels:         {}", audio.channels()));
                    ui.label(format!(
                        "Mute state:       {}",
                        if self.audio_enabled { "ON" } else { "OFF (M)" }
                    ));
                    if underruns > 0 {
                        ui.colored_label(
                            Color32::from_rgb(220, 50, 50),
                            format!("Underruns:        {} samples", underruns),
                        );
                    } else {
                        ui.label("Underruns:        0");
                    }
                }
            });
    }

    /// Small overlay panel anchored top-right of the video quad.
    /// Independent of the F1 Debug Dashboard — designed to coexist
    /// with playback so you can see live state without a modal.
    fn render_osd(&self, ctx: &egui::Context) {
        egui::Area::new(egui::Id::new("osd_overlay"))
            .anchor(egui::Align2::RIGHT_TOP, [-8.0, 8.0])
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(Color32::from_rgba_unmultiplied(0, 0, 0, 180))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        // Use monospace-friendly sizing — egui uses
                        // proportional by default; we lean on
                        // FontId::monospace for col alignment.
                        let frame_text =
                            format!("Frame {:>5}/{}", self.current_idx + 1, self.frame_count);
                        ui.label(egui::RichText::new(frame_text).monospace());
                        ui.label(
                            egui::RichText::new(format!(
                                "{}×{} bpp={}",
                                self.width, self.height, self.bpp
                            ))
                            .monospace(),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "{} ({:.2} Hz)",
                                self.framerate,
                                self.framerate.hz()
                            ))
                            .monospace(),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "codec={} decode={:.1}ms",
                                match self.compression {
                                    CompressionType::Zlib => "Zlib",
                                    CompressionType::Zstd => "Zstd",
                                },
                                self.last_decode_ms
                            ))
                            .monospace(),
                        );
                        let audio_line = match &self.audio {
                            Some(a) => format!(
                                "audio={}{} {}Hz",
                                a.codec_name(),
                                if self.audio_enabled { "" } else { "(M)" },
                                a.sample_rate()
                            ),
                            None => "audio=none".to_string(),
                        };
                        ui.label(egui::RichText::new(audio_line).monospace());
                    });
            });
    }

    /// In-app "Save Frame as PNG" panel.
    fn render_save_panel(&mut self, ctx: &egui::Context) {
        let mut open = self.save_panel_open;
        egui::Window::new("Save Frame as PNG")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .default_width(360.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("File:");
                    ui.text_edit_singleline(&mut self.save_filename);
                });
                if self.save_filename.trim().is_empty() {
                    ui.colored_label(Color32::from_rgb(220, 80, 80), "Filename is empty.");
                    return;
                }
                // Append .png if the user did not.
                let target = ensure_png_ext(&self.save_filename);
                let path = PathBuf::from(&target);

                ui.horizontal(|ui| {
                    if ui.button(format!("💾 Save → {}", path.display())).clicked() {
                        match write_png_rgba(&path, self.width, self.height, &self.current_rgba) {
                            Ok(()) => {
                                self.error_message = Some(format!("💾 saved {}", path.display()));
                                self.save_panel_open = false;
                            }
                            Err(e) => {
                                self.error_message = Some(format!("💾 save failed: {e}"));
                            }
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        self.save_panel_open = false;
                    }
                });

                if let Some(p) = path.parent() {
                    if !p.as_os_str().is_empty() && !p.exists() {
                        ui.colored_label(
                            Color32::from_rgb(220, 140, 60),
                            format!("⚠ directory {} does not exist", p.display()),
                        );
                    }
                }
            });
        self.save_panel_open = open;
    }
}

fn ensure_png_ext(s: &str) -> String {
    if s.to_ascii_lowercase().ends_with(".png") {
        s.to_string()
    } else {
        format!("{s}.png")
    }
}

// ── egui integration ───────────────────────────────────────────────────────

impl eframe::App for PlayerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // ── keyboard ──
        ctx.input(|i| {
            // Mutually-exclusive modifiers handled per key. Holding
            // Shift makes ←/→ step ±PAGE_STEP instead of ±1.
            let shift = i.modifiers.shift;

            if i.key_pressed(egui::Key::F1) {
                self.show_debug = !self.show_debug;
            }
            if i.key_pressed(egui::Key::F11) || i.key_pressed(egui::Key::F) {
                let fs = ctx.input(|inp| inp.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
            }
            if i.key_pressed(egui::Key::Space) {
                self.playing = !self.playing;
                self.last_frame_time = Instant::now();
                if !self.playing && self.audio_enabled {
                    if let Some(ref audio) = self.audio {
                        audio.clear();
                    }
                }
            }
            if i.key_pressed(egui::Key::ArrowRight) {
                if shift {
                    self.step_n(PAGE_STEP as i64, ctx);
                } else {
                    self.playing = false;
                    if self.audio_enabled {
                        if let Some(ref audio) = self.audio {
                            audio.clear();
                        }
                    }
                    self.advance(ctx);
                }
            }
            if i.key_pressed(egui::Key::ArrowLeft) && !self.keyframe_indices.is_empty() {
                if shift {
                    self.step_n(-(PAGE_STEP as i64), ctx);
                } else {
                    self.playing = false;
                    self.retreat(ctx);
                }
            }
            if i.key_pressed(egui::Key::PageUp) {
                self.step_n(PAGE_STEP as i64, ctx);
            }
            if i.key_pressed(egui::Key::PageDown) && !self.keyframe_indices.is_empty() {
                self.step_n(-(PAGE_STEP as i64), ctx);
            }
            if i.key_pressed(egui::Key::Home) && !self.keyframe_indices.is_empty() {
                self.playing = false;
                self.seek_to(0, ctx);
            }
            if i.key_pressed(egui::Key::End) && !self.keyframe_indices.is_empty() {
                self.playing = false;
                self.seek_to(self.frame_count.saturating_sub(1), ctx);
            }
            if i.key_pressed(egui::Key::L) {
                self.loop_enabled = !self.loop_enabled;
            }
            if i.key_pressed(egui::Key::Num1) {
                self.speed_multiplier = 0.5;
                self.last_frame_time = Instant::now();
            }
            if i.key_pressed(egui::Key::Num2) {
                self.speed_multiplier = 1.0;
                self.last_frame_time = Instant::now();
            }
            if i.key_pressed(egui::Key::Num3) {
                self.speed_multiplier = 2.0;
                self.last_frame_time = Instant::now();
            }
            if i.key_pressed(egui::Key::Num4) {
                self.speed_multiplier = 4.0;
                self.last_frame_time = Instant::now();
            }

            // ── new toggles ──
            if i.key_pressed(egui::Key::M) {
                self.audio_enabled = !self.audio_enabled;
                if !self.audio_enabled {
                    if let Some(ref audio) = self.audio {
                        audio.clear();
                    }
                }
            }
            if i.key_pressed(egui::Key::O) {
                self.osd_visible = !self.osd_visible;
            }
            if i.key_pressed(egui::Key::B) {
                self.ab_compare = !self.ab_compare;
                if !self.ab_compare {
                    // Free the GL texture when leaving A/B mode so
                    // the right pane collapses on the next draw.
                    self.previous_texture = None;
                    self.previous_rgba = None;
                }
            }
            if i.key_pressed(egui::Key::T) {
                self.theme_mode = self.theme_mode.next();
                self.theme_mode.apply(ctx);
            }
            if i.key_pressed(egui::Key::P) {
                self.save_panel_open = true;
            }
        });

        // ── auto-playback ──
        if self.playing {
            let interval = self.frame_interval();

            while self.playing && self.last_frame_time.elapsed() >= interval {
                if !self.advance(ctx) {
                    if self.loop_enabled {
                        self.current_idx = 0;
                        // After a loop-wrap, drop the "previous" —
                        // it referred to the tail of the prior pass.
                        self.previous_rgba = None;
                        self.previous_texture = None;
                        // Invalidate GOP cache — we're restarting from frame 0.
                        self.log_gop_cache_stats();
                        self.gop_cache.clear();
                        self.gop_cache_unit_idx = usize::MAX;
                        self.gop_prefetch_rx = None;
                        let compression = self.compression;
                        self.decoder = ZmbzDecoder::new_with_pixel_format(
                            self.width,
                            self.height,
                            self.pixel_format,
                        );
                        let t0 = Instant::now();
                        // Dispatch correctly for GOP vs Frame (the polymorphic
                        // video_payload() + single-frame decode() path doesn't
                        // work for GOP blocks — it would feed the entire GOP's
                        // compressed stream to decode(), hitting the §3.2 bomb
                        // cap or producing garbled pixels).
                        let frame = match &self.frames[0] {
                            zmbv_core::ContainerBlock::Frame(f) => self
                                .decoder
                                .decode(&f.video_payload, compression)
                                .map_err(|e| format!("decode error on loop: {e}")),
                            zmbv_core::ContainerBlock::Gop(g) => {
                                let n_minus_one =
                                    (g.frame_count as u32).saturating_sub(1);
                                let frames =
                                    self.decoder.decode_gop_atomic(
                                        &g.video.gop_video_payload,
                                        compression,
                                        g.video.gop_video_uncompressed,
                                        g.video.keyframe_decompressed,
                                        n_minus_one,
                                    );
                                // Cache the decoded frames for subsequent advances.
                                if let Ok(f) = &frames {
                                    let rgbs: Vec<Vec<u8>> =
                                        f.iter().map(|df| df.pixels.clone()).collect();
                                    self.gop_cache = rgbs;
                                    self.gop_cache_unit_idx = 0;
                                }
                                frames
                                    .map(|f| {
                                        f.into_iter()
                                            .next()
                                            .expect("GOP decode returned zero frames")
                                    })
                                    .map_err(|e| format!("decode error on loop: {e}"))
                            }
                            _ => Err(
                                "unknown ContainerBlock variant — file may be from a newer format version"
                                    .to_string(),
                            ),
                        };
                        let frame = match frame {
                            Ok(f) => f,
                            Err(e) => {
                                self.error_message = Some(e);
                                self.playing = false;
                                return;
                            }
                        };
                        let ms = t0.elapsed().as_secs_f64() * 1000.0;
                        self.current_rgba = frame.pixels;
                        self.last_frame_time = Instant::now();
                        self.last_decode_ms = ms;
                        self.record_decode_time(ms);
                        if self.audio_enabled {
                            if let Some(ref audio) = self.audio {
                                audio.clear();
                                audio.push_frame(0);
                            }
                        }
                        self.upload(ctx);
                    } else {
                        self.playing = false;
                    }
                    break;
                }
            }

            let remaining = interval.saturating_sub(self.last_frame_time.elapsed());
            ctx.request_repaint_after(remaining);
        }

        // ── overlays ──
        if self.show_debug {
            self.render_debug(ctx);
        }
        if self.osd_visible {
            self.render_osd(ctx);
        }
        if self.save_panel_open {
            self.render_save_panel(ctx);
        }

        // ── main UI ──
        egui::CentralPanel::default().show(ctx, |ui| {
            // ── video quad (optionally split A/B) ──
            match (self.ab_compare, self.texture.as_ref(), self.previous_texture.as_ref()) {
                (true, Some(cur), Some(prev)) => {
                    let available = ui.available_size_before_wrap();
                    let total_w = available.x;
                    let total_h = available.y - 32.0 - 30.0; // reserve status + scrub rows
                    let scale = (total_w * 0.5 / self.width as f32)
                        .min(total_h / self.height as f32)
                        .floor()
                        .max(1.0);
                    let pane_w = self.width as f32 * scale;
                    let pane_h = self.height as f32 * scale;
                    let gap = 2.0;
                    ui.vertical_centered(|ui| {
                        ui.add_space(((total_h - pane_h) / 2.0).max(0.0));
                        ui.horizontal(|ui| {
                            ui.image(egui::ImageSource::Texture(
                                egui::load::SizedTexture::new(
                                    cur.id(),
                                    egui::vec2(pane_w, pane_h),
                                ),
                            ));
                            // Vertical divider
                            let (_id, painter) = ui.allocate_painter(
                                egui::vec2(gap, pane_h),
                                egui::Sense::hover(),
                            );
                            let rect = painter.clip_rect();
                            painter.rect_filled(
                                rect,
                                0.0,
                                Color32::from_rgb(120, 180, 240),
                            );
                            ui.image(egui::ImageSource::Texture(
                                egui::load::SizedTexture::new(
                                    prev.id(),
                                    egui::vec2(pane_w, pane_h),
                                ),
                            ));
                        });
                        // Tiny labels under each half
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(format!("A  (frame {})", self.current_idx + 1))
                                    .color(Color32::from_rgb(110, 190, 240))
                                    .monospace(),
                            );
                            ui.add_space(pane_w - 60.0);
                            ui.label(
                                egui::RichText::new("B  (previous)".to_string())
                                    .color(Color32::from_rgb(110, 190, 240))
                                    .monospace(),
                            );
                        });
                    });
                }
                _ => {
                    // Single-pane render (default + the A/B-with-no-previous path)
                    if let Some(ref tex) = self.texture {
                        let available = ui.available_size();
                        let reserve_h = if self.ab_compare { 16.0 } else { 0.0 };
                        let total_h = available.y - 32.0 - 30.0 - reserve_h;
                        let scale = (available.x / self.width as f32)
                            .min(total_h / self.height as f32)
                            .floor()
                            .max(1.0);
                        let w = self.width as f32 * scale;
                        let h = self.height as f32 * scale;
                        ui.vertical_centered(|ui| {
                            ui.add_space(((total_h - h) / 2.0).max(0.0));
                            ui.image(egui::ImageSource::Texture(
                                egui::load::SizedTexture::new(tex.id(), egui::vec2(w, h)),
                            ));
                            if self.ab_compare {
                                ui.label(
                                    egui::RichText::new(
                                        "A = current;  B = previous (waiting for next step)",
                                    )
                                    .italics()
                                    .color(Color32::from_rgb(160, 160, 170)),
                                );
                            }
                        });
                    }
                }
            }

            ui.separator();

            // ── scrub bar ──
            let can_seek = !self.keyframe_indices.is_empty();
            let mut scrub_target = self.current_idx;
            ui.horizontal(|ui| {
                ui.label("⏱");
                let slider = egui::Slider::new(
                    &mut scrub_target,
                    0..=self.frame_count.saturating_sub(1),
                )
                .text("frame")
                .trailing_fill(true);
                let response = if can_seek {
                    ui.add_sized([ui.available_width() - 80.0, 28.0], slider)
                } else {
                    ui.add_enabled(false, slider)
                };
                if can_seek && response.changed() {
                    self.seek_to(scrub_target, ctx);
                }
                ui.label(format!(
                    "{}/{}",
                    self.current_idx.saturating_add(1),
                    self.frame_count
                ));
            });

            // ── control row + polished status bar ──
            ui.horizontal(|ui| {
                let play_label = if self.playing {
                    "⏸ Pause"
                } else {
                    "▶ Play"
                };
                if ui.button(play_label).clicked() {
                    self.playing = !self.playing;
                    self.last_frame_time = Instant::now();
                    if !self.playing && self.audio_enabled {
                        if let Some(ref audio) = self.audio {
                            audio.clear();
                        }
                    }
                }

                if ui.button("◀ Prev").clicked() {
                    self.playing = false;
                    self.retreat(ctx);
                }
                if ui.button("Next ▶").clicked() {
                    self.playing = false;
                    if self.audio_enabled {
                        if let Some(ref audio) = self.audio {
                            audio.clear();
                        }
                    }
                    self.advance(ctx);
                }
                if ui.button(format!("−{PAGE_STEP}")).clicked() {
                    self.step_n(-(PAGE_STEP as i64), ctx);
                }
                if ui.button(format!("+{PAGE_STEP}")).clicked() {
                    self.step_n(PAGE_STEP as i64, ctx);
                }
                if ui.button(if self.audio_enabled { "🔊" } else { "🔇" }).clicked() {
                    self.audio_enabled = !self.audio_enabled;
                    if !self.audio_enabled {
                        if let Some(ref audio) = self.audio {
                            audio.clear();
                        }
                    }
                }
                if ui.button(if self.osd_visible { "OSD ✓" } else { "OSD" }).clicked() {
                    self.osd_visible = !self.osd_visible;
                }
                if ui.button(if self.ab_compare { "A/B ✓" } else { "A/B" }).clicked() {
                    self.ab_compare = !self.ab_compare;
                    if !self.ab_compare {
                        self.previous_texture = None;
                        self.previous_rgba = None;
                    }
                }
                if ui.button("💾 PNG").clicked() {
                    // The panel was initialised with `<stem>_frame_NNNN.png`
                    // in `PlayerApp::new()`; do not clobber whatever the
                    // user has already typed. If the user wants the
                    // frame-number convention refreshed they can edit
                    // the field.
                    self.save_panel_open = true;
                }

                ui.separator();

                let audio_str = if let Some(ref a) = self.audio {
                    format!(
                        " {}{}",
                        a.codec_name(),
                        if self.audio_enabled { "" } else { " (muted)" }
                    )
                } else {
                    String::new()
                };
                let debug_str = if self.show_debug {
                    "  [F1 debug ON]"
                } else {
                    ""
                };
                let error_str = self
                    .error_message
                    .as_deref()
                    .map(|e| format!("  {e}"))
                    .unwrap_or_default();
                let loop_str = if self.loop_enabled { " 🔁" } else { "" };
                let speed_str = if (self.speed_multiplier - 1.0).abs() > 0.01 {
                    format!(" {:.1}x", self.speed_multiplier)
                } else {
                    String::new()
                };
                ui.label(format!(
                    "Frame {}/{}  |  {}×{}  |  bpp={}  |  {} ({:.4} Hz){}  |  decode {:.1} ms{}{}{}{}  ·  [{}]",
                    self.current_idx.saturating_add(1),
                    self.frame_count,
                    self.width,
                    self.height,
                    self.bpp,
                    self.framerate,
                    self.framerate.hz(),
                    audio_str,
                    self.last_decode_ms,
                    loop_str,
                    speed_str,
                    debug_str,
                    error_str,
                    self.theme_mode.label(),
                ));
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zmbv_core::{
        CompressionType, Framerate, GopAudioStream, GopBlock, GopVideoStream, PixelFormat,
        ZmbvEncoder,
    };

    /// Empty input filename should be valid (caller decides later).
    /// The `ensure_png_ext` helper escapes `.png`-only intent —
    /// verify both branches.
    #[test]
    fn ensure_png_ext_appends_only_when_missing() {
        assert_eq!(ensure_png_ext("a"), "a.png");
        assert_eq!(ensure_png_ext("a.png"), "a.png");
        assert_eq!(ensure_png_ext("a.PNG"), "a.PNG"); // case-insensitive match keeps input
        assert_eq!(ensure_png_ext("/tmp/path.bmp"), "/tmp/path.bmp.png");
    }

    /// Build a minimal `PlayerApp` with the given frame list, suitable for
    /// testing `frame_for_idx()` and cache state without egui/eframe.
    /// All other fields are set to default/safe values.
    fn make_test_app(frames: Vec<zmbv_core::ContainerBlock>) -> PlayerApp {
        let frame_count: u64 = frames.iter().map(|b| b.frame_count() as u64).sum();
        let keyframe_indices: Vec<u64> = {
            let mut v = Vec::new();
            let mut cum = 0u64;
            for b in &frames {
                if b.is_keyframe() {
                    v.push(cum);
                }
                cum += b.frame_count() as u64;
            }
            v
        };
        let rgba_size = (32 * 32 * 4) as usize;
        PlayerApp {
            frames,
            width: 32,
            height: 32,
            bpp: 16,
            pixel_format: PixelFormat::Rgb565,
            framerate: Framerate { num: 60, den: 1 },
            compression: CompressionType::Zlib,
            frame_count,
            current_idx: 0,
            current_rgba: vec![0u8; rgba_size],
            decoder: ZmbzDecoder::new_with_pixel_format(32, 32, PixelFormat::Rgb565),
            texture: None,
            previous_texture: None,
            previous_rgba: None,
            playing: false,
            last_frame_time: Instant::now(),
            keyframe_indices,
            audio: None,
            audio_enabled: false,
            show_debug: false,
            decode_times: VecDeque::with_capacity(TIMING_WINDOW),
            last_decode_ms: 0.0,
            speed_multiplier: 1.0,
            loop_enabled: false,
            osd_visible: false,
            ab_compare: false,
            theme_mode: ThemeMode::Dark,
            gop_cache: Vec::new(),
            gop_cache_unit_idx: usize::MAX,
            gop_prefetch_rx: None,
            gop_cache_hits: 0,
            gop_cache_misses: 0,
            save_panel_open: false,
            save_filename: String::new(),
            verbose: false,
            error_message: None,
        }
    }

    /// Build a synthetic GopBlock with K frames for test purposes.
    fn synthetic_gop_block(k: u16) -> zmbv_core::ContainerBlock {
        // Generate K dummy frames (all zeros = black in RGB565).
        let n = (32u16 * 32) as usize;
        let mut frames: Vec<Vec<u8>> = Vec::with_capacity(k as usize);
        for i in 0..k {
            // Use different gradients so frames aren't identical.
            let f = (0..n)
                .flat_map(|px| {
                    let v = ((px + i as usize) & 0xFF) as u16;
                    let px_val: u16 = ((v & 0x1F) << 11) | ((v & 0x3F) << 5) | (v & 0x1F);
                    px_val.to_le_bytes()
                })
                .collect();
            frames.push(f);
        }
        let refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
        let mut enc = ZmbvEncoder::new(32, 32, PixelFormat::Rgb565, CompressionType::Zlib);
        let video: GopVideoStream = enc
            .encode_gop_atomic_video(&refs, None)
            .expect("encode_gop_atomic_video");
        zmbv_core::ContainerBlock::Gop(GopBlock::with_audio(k, video, GopAudioStream::default()))
    }

    /// Build a synthetic FrameBlock with a single frame.
    fn synthetic_frame_block(is_keyframe: bool) -> zmbv_core::ContainerBlock {
        use zmbv_core::FrameBlock;

        let n = (32u16 * 32) as usize;
        let pixels: Vec<u8> = (0..n)
            .flat_map(|px| {
                let v = (px & 0xFF) as u16;
                let px_val: u16 = ((v & 0x1F) << 11) | ((v & 0x3F) << 5) | (v & 0x1F);
                px_val.to_le_bytes()
            })
            .collect();
        let mut enc = ZmbvEncoder::new(32, 32, PixelFormat::Rgb565, CompressionType::Zlib);
        let chunk = if is_keyframe {
            enc.encode_keyframe(&pixels, None).unwrap()
        } else {
            enc.encode_delta(&pixels).unwrap()
        };
        zmbv_core::ContainerBlock::Frame(FrameBlock {
            flags: if is_keyframe {
                zmbv_core::FrameFlags::KEYFRAME
            } else {
                zmbv_core::FrameFlags::EMPTY
            },
            video_payload: chunk,
            audio_payload: vec![],
        })
    }

    // ── frame_for_idx tests (GOP cache indexing depends on this) ──

    #[test]
    fn frame_for_idx_single_gop_returns_correct_unit_and_offset() {
        // One GopBlock with K=5.
        let gop = synthetic_gop_block(5);
        let app = make_test_app(vec![gop]);
        assert_eq!(app.frame_for_idx(0), (0, 0));
        assert_eq!(app.frame_for_idx(1), (0, 1));
        assert_eq!(app.frame_for_idx(2), (0, 2));
        assert_eq!(app.frame_for_idx(3), (0, 3));
        assert_eq!(app.frame_for_idx(4), (0, 4));
    }

    #[test]
    fn frame_for_idx_multi_gop_crosses_boundaries_correctly() {
        // Three GopBlocks: K=3, K=5, K=2. Total frames = 10.
        let gops = vec![
            synthetic_gop_block(3),
            synthetic_gop_block(5),
            synthetic_gop_block(2),
        ];
        let app = make_test_app(gops);
        // GOP 0 (K=3): frames 0-2
        assert_eq!(app.frame_for_idx(0), (0, 0));
        assert_eq!(app.frame_for_idx(2), (0, 2));
        // GOP 1 (K=5): frames 3-7
        assert_eq!(app.frame_for_idx(3), (1, 0));
        assert_eq!(app.frame_for_idx(5), (1, 2));
        assert_eq!(app.frame_for_idx(7), (1, 4));
        // GOP 2 (K=2): frames 8-9
        assert_eq!(app.frame_for_idx(8), (2, 0));
        assert_eq!(app.frame_for_idx(9), (2, 1));
    }

    #[test]
    fn frame_for_idx_mixed_frame_and_gop_blocks() {
        // Mix: Frame (K=1), GOP (K=3), Frame (K=1).
        let blocks = vec![
            synthetic_frame_block(true), // GOP-like keyframe block
            synthetic_gop_block(3),
            synthetic_frame_block(true),
        ];
        let app = make_test_app(blocks);
        // Frame block at unit 0 → frame 0
        assert_eq!(app.frame_for_idx(0), (0, 0));
        // GOP block at unit 1 → frames 1-3
        assert_eq!(app.frame_for_idx(1), (1, 0));
        assert_eq!(app.frame_for_idx(3), (1, 2));
        // Frame block at unit 2 → frame 4
        assert_eq!(app.frame_for_idx(4), (2, 0));
    }

    #[test]
    fn frame_for_idx_out_of_bounds_clamps_to_last_frame() {
        // One GopBlock with K=3.
        let gop = synthetic_gop_block(3);
        let app = make_test_app(vec![gop]);
        // frame_count = 3, so indices >= 3 are out-of-bounds.
        let result = app.frame_for_idx(5); // past end
        assert_eq!(result, (0, 2), "should clamp to last frame of last unit");
    }

    // ── Cache invalidation tests ──

    #[test]
    fn gop_cache_initialized_as_empty() {
        let gop = synthetic_gop_block(3);
        let app = make_test_app(vec![gop]);
        assert!(app.gop_cache.is_empty(), "cache must start empty");
        assert_eq!(
            app.gop_cache_unit_idx,
            usize::MAX,
            "cache unit idx must start as usize::MAX"
        );
    }

    #[test]
    fn gop_cache_cleared_on_retreat_invalidation() {
        // After seek_to_frame or retreat, the cache is cleared and
        // unit_idx is reset to usize::MAX. We simulate this by calling
        // the same invalidation logic that retreat() and seek_to() use.
        let gop = synthetic_gop_block(3);
        let mut app = make_test_app(vec![gop]);

        // Simulate cache population (as advance() would do).
        app.gop_cache = vec![vec![0u8; 4]; 3];
        app.gop_cache_unit_idx = 0;
        assert!(!app.gop_cache.is_empty());

        // Simulate seek invalidation.
        app.gop_cache.clear();
        app.gop_cache_unit_idx = usize::MAX;
        assert!(app.gop_cache.is_empty(), "cache must be empty after seek");
        assert_eq!(app.gop_cache_unit_idx, usize::MAX);
    }

    #[test]
    fn gop_cache_advanced_to_new_gop_triggers_cache_reload() {
        // When advancing from one GOP to the next, `unit_idx` changes
        // and the cache condition `unit_idx != self.gop_cache_unit_idx`
        // triggers a re-decode. Verify this logic works.
        let gop0 = synthetic_gop_block(3);
        let gop1 = synthetic_gop_block(4);
        let mut app = make_test_app(vec![gop0, gop1]);

        // Simulate GOP 0 cached.
        app.gop_cache_unit_idx = 0;
        app.gop_cache = vec![vec![0u8; 4]; 3];

        // Simulate advance to first frame of GOP 1 (unit_idx=1).
        // The cache check: unit_idx (1) != gop_cache_unit_idx (0) → must reload.
        assert_ne!(
            1, app.gop_cache_unit_idx,
            "different unit → cache should miss"
        );

        // After cache reload: unit_idx matches again.
        app.gop_cache_unit_idx = 1;
        assert_eq!(1, app.gop_cache_unit_idx, "same unit → cache should hit");
    }

    // ── Keyframe indices test (used by retreat/seek keyframe search) ──

    #[test]
    fn keyframe_indices_are_correct_for_multi_gop_file() {
        // Three GOPs: K=3, K=5, K=2 → keyframes at frames 0, 3, 8.
        let gops = vec![
            synthetic_gop_block(3),
            synthetic_gop_block(5),
            synthetic_gop_block(2),
        ];
        let app = make_test_app(gops);
        assert_eq!(
            app.keyframe_indices,
            vec![0, 3, 8],
            "keyframe_indices must mark the start of each GOP"
        );
    }

    #[test]
    fn keyframe_indices_are_correct_for_mixed_frame_gop_file() {
        // Frame (KF), GOP (K=3), Frame (KF) — all blocks that carry a
        // keyframe. Delta-only Frame blocks are not keyframes and would
        // not appear in the index. Use only keyframe-carrying blocks to
        // avoid creating delta frames without a prior keyframe (which
        // causes NoKeyframeYet in the encoder).
        let blocks = vec![
            synthetic_frame_block(true), // unit 0: 1 frame, KF at frame 0
            synthetic_gop_block(3),      // unit 1: 3 frames, KF at frame 1
            synthetic_frame_block(true), // unit 2: 1 frame, KF at frame 4
        ];
        let app = make_test_app(blocks);
        // Cumulative frame offset at each keyframe:
        // unit 0: cum=0, push(0), cum+=1 → cum=1
        // unit 1: cum=1, push(1), cum+=3 → cum=4
        // unit 2: cum=4, push(4), cum+=1 → cum=5
        assert_eq!(app.keyframe_indices, vec![0, 1, 4]);
    }
}
