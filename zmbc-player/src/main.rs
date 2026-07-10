use std::collections::VecDeque;
use std::fs::File;
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claxon::FlacReader;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui;
use eframe::egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use zmbv_core::{
    AudioCodec, CompressionType, Framerate, PixelFormat, SeekableZmbcReader, ZmbcHeader,
    ZmbcReader, ZmbzDecoder,
};

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() -> Result<(), eframe::Error> {
    let args: Vec<String> = std::env::args().collect();

    if args.len() < 2 {
        eprintln!("Usage: zmbc-player <file.zmbc>");
        eprintln!("  bpp is read from the .zmbc self-describing header (no CLI override).");
        std::process::exit(1);
    }

    let path = args[1].clone();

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
            move |cc| match PlayerApp::new(path, bpp, probe_header, cc) {
                Ok(app) => Ok(Box::new(app)),
                Err(e) => {
                    eprintln!("failed to initialise player: {e}");
                    Err(Box::new(std::io::Error::other(e)))
                }
            },
        ),
    )
}

// ---------------------------------------------------------------------------
// Audio engine
// ---------------------------------------------------------------------------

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
    fn new(frames: &[zmbv_core::FrameBlock], audio_codec: AudioCodec) -> Option<Self> {
        match audio_codec {
            AudioCodec::Flac => Self::new_flac(frames),
            AudioCodec::Pcm => Self::new_pcm(frames),
            _ => None,
        }
    }

    fn new_pcm(frames: &[zmbv_core::FrameBlock]) -> Option<Self> {
        let mut frame_audio: Vec<Vec<i16>> = Vec::with_capacity(frames.len());
        // PCM samples are stored as raw interleaved i16 LE.
        for (i, frame) in frames.iter().enumerate() {
            if frame.audio_payload.is_empty() {
                frame_audio.push(Vec::new());
                continue;
            }
            if frame.audio_payload.len() % 2 != 0 {
                eprintln!(
                    "PCM frame {i}: payload size {} not multiple of 2",
                    frame.audio_payload.len()
                );
                frame_audio.push(Vec::new());
                continue;
            }
            let samples: Vec<i16> = frame
                .audio_payload
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect();
            frame_audio.push(samples);
        }
        if frame_audio.iter().all(|a| a.is_empty()) {
            return None;
        }
        Self::init_audio_output(frame_audio, 44100, 2, AudioCodec::Pcm)
    }

    fn new_flac(frames: &[zmbv_core::FrameBlock]) -> Option<Self> {
        let mut frame_audio: Vec<Vec<i16>> = Vec::with_capacity(frames.len());
        let mut sample_rate: u32 = 44100;
        let mut channels: u16 = 2;

        for (i, frame) in frames.iter().enumerate() {
            if frame.audio_payload.is_empty() {
                frame_audio.push(Vec::new());
                continue;
            }
            match decode_flac_slice(&frame.audio_payload) {
                Ok((samples, sr, ch)) => {
                    if i == 0 {
                        sample_rate = sr;
                        channels = ch;
                    }
                    frame_audio.push(samples);
                }
                Err(e) => {
                    eprintln!("FLAC decode error at frame {i}: {e}");
                    frame_audio.push(Vec::new());
                }
            }
        }

        if frame_audio.iter().all(|a| a.is_empty()) {
            return None;
        }

        Self::init_audio_output(frame_audio, sample_rate, channels, AudioCodec::Flac)
    }

    /// Initialise cpal audio output for the given PCM frame-audio buffer.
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
                // Bounded ring buffer: if the buffer already exceeds the
                // cap (~2 s), drop the frame's audio rather than growing
                // unboundedly. The decoder thread is ahead of the audio
                // clock; it will refill once the device catches up.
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
    /// Current ring-buffer fill level as a fraction of capacity (0.0–1.0+).
    fn buffer_fill(&self) -> f64 {
        let len = self.buffer.lock().unwrap().len();
        len as f64 / self.buffer_cap.max(1) as f64
    }
    /// Lifetime underrun sample count.
    fn underrun_count(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }
    /// Human-readable codec name for status-bar display.
    fn codec_name(&self) -> &'static str {
        match self.codec {
            AudioCodec::Flac => "FLAC",
            AudioCodec::Pcm => "PCM",
            AudioCodec::Opus => "Opus",
            _ => "?",
        }
    }
}

fn decode_flac_slice(data: &[u8]) -> Result<(Vec<i16>, u32, u16), String> {
    let mut reader = FlacReader::new(Cursor::new(data)).map_err(|e| format!("FLAC open: {e}"))?;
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

// ---------------------------------------------------------------------------
// Application state
// ---------------------------------------------------------------------------

/// Keep the last N decode times (ms) for the histogram.
const TIMING_WINDOW: usize = 120;

struct PlayerApp {
    frames: Vec<zmbv_core::FrameBlock>,
    width: u16,
    height: u16,
    bpp: u8,
    pixel_format: PixelFormat,
    framerate: Framerate,
    compression: CompressionType,
    frame_count: u64,
    current_idx: u64,
    current_rgba: Vec<u8>,
    decoder: ZmbzDecoder,
    texture: Option<TextureHandle>,

    // ── playback ──
    playing: bool,
    last_frame_time: Instant,

    // ── seek index (footer) ──
    /// Indices of keyframes parsed from the footer index. Used by
    /// `retreat()` to decode from the nearest keyframe instead of
    /// always re-decoding from frame 0.
    keyframe_indices: Vec<usize>,

    // ── audio ──
    audio: Option<AudioEngine>,

    // ── debug dashboard ──
    show_debug: bool,
    decode_times: VecDeque<f64>, // millisecond per decode, most recent last
    last_decode_ms: f64,

    // ── playback options ──
    /// Playback speed multiplier (0.5, 1.0, 2.0, 4.0).
    speed_multiplier: f64,
    /// Whether the player loops back to frame 0 at end-of-stream.
    loop_enabled: bool,

    // ── error state ──
    /// Set when a decode error occurs during playback; cleared on
    /// successful decode or seek. Displayed in the status bar.
    error_message: Option<String>,
}

impl PlayerApp {
    fn new(
        path: String,
        bpp: u8,
        header: ZmbcHeader,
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

        let mut frames = Vec::new();
        while let Some(block) = reader
            .next_frame()
            .map_err(|e| format!("read error: {e}"))?
        {
            frames.push(block);
        }

        let frame_count = frames.len() as u64;
        if frame_count == 0 {
            return Err("file contains no frames".into());
        }

        let audio = AudioEngine::new(&frames, header.audio_codec);

        // Extract keyframe indices from the footer index so retreat()
        // can skip to the nearest keyframe instead of always decoding
        // from frame 0. With all-intra files (every frame a keyframe),
        // retreat() decodes only the single target frame.
        let keyframe_indices: Vec<usize> = reader
            .index()
            .map(|idx| {
                idx.entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.is_keyframe)
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default();

        if let Some(ref a) = audio {
            eprintln!(
                "Audio: {} Hz, {} ch, {} frames",
                a.sample_rate(),
                a.channels(),
                a.frame_audio.iter().filter(|f| !f.is_empty()).count()
            );
        }

        let compression = header.compression;
        let mut decoder =
            ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);

        let t0 = Instant::now();
        let first_rgba = decoder
            .decode(&frames[0].video_payload, compression)
            .map_err(|e| format!("failed to decode first frame: {e}"))?;
        let first_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let img = ColorImage::from_rgba_unmultiplied(
            [header.width as usize, header.height as usize],
            &first_rgba.pixels,
        );
        let texture = cc.egui_ctx.load_texture(
            "zmbv-frame",
            img,
            TextureOptions {
                magnification: egui::TextureFilter::Nearest,
                minification: egui::TextureFilter::Nearest,
                ..Default::default()
            },
        );

        let mut decode_times = VecDeque::with_capacity(TIMING_WINDOW);
        decode_times.push_back(first_ms);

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
            playing: false,
            last_frame_time: Instant::now(),
            keyframe_indices,
            audio,
            show_debug: false,
            decode_times,
            last_decode_ms: first_ms,
            error_message: None,
            speed_multiplier: 1.0,
            loop_enabled: true,
        })
    }

    fn frame_interval(&self) -> Duration {
        // Exact rational frame interval via integer nanoseconds
        // with rounding to nearest, scaled by playback speed.
        // num/den are already validated as nonzero by ZmbcHeader::read;
        // only programmatic construction bypassing validation could
        // produce zero here, so clamp.
        if self.framerate.num == 0 || self.framerate.den == 0 {
            return Duration::from_secs_f64(1.0 / 30.0 / self.speed_multiplier);
        }
        let num = self.framerate.num as u64;
        let den = self.framerate.den as u64;
        // Round to nearest ns: (1e9 * den + num / 2) / num.
        // 30000/1001 → 33,366,667 ns (was 33,366,666 truncated).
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
        let frame = match self.decoder.decode(
            &self.frames[self.current_idx as usize + 1].video_payload,
            self.compression,
        ) {
            Ok(f) => f,
            Err(e) => {
                self.error_message = Some(format!(
                    "decode error at frame {}: {e}",
                    self.current_idx + 1
                ));
                self.playing = false;
                // Return true so the auto-playback loop does not
                // interpret this as end-of-file and loop back to
                // frame 0.
                return true;
            }
        };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;

        self.current_idx += 1;
        self.current_rgba = frame.pixels;
        self.error_message = None;
        // Advance by the exact frame interval (not resetting to
        // Instant::now()) so decode+render latency does not
        // accumulate. The caller's elapsed-check loop will catch
        // up one frame per egui update if the system is behind.
        self.last_frame_time += self.frame_interval();
        self.last_decode_ms = ms;
        self.record_decode_time(ms);
        self.push_current_audio();
        self.upload(ctx);
        true
    }

    /// Step back one frame, decoding from the nearest prior keyframe
    /// (found via the footer index) instead of re-decoding from frame 0.
    /// This makes repeated step-back O(1) per keyframe interval instead
    /// of O(n) per step.
    fn retreat(&mut self, ctx: &egui::Context) {
        if self.current_idx == 0 {
            return;
        }
        let target = self.current_idx - 1;

        // Find the nearest keyframe at or before `target` from the
        // footer index. Walk backwards through the keyframe list.
        let start = self
            .keyframe_indices
            .iter()
            .rfind(|&&kf| kf <= target as usize)
            .copied()
            .unwrap_or(0);

        let compression = self.compression;
        self.decoder =
            ZmbzDecoder::new_with_pixel_format(self.width, self.height, self.pixel_format);
        let mut final_ms = 0.0;
        for i in start..=target as usize {
            let t0 = Instant::now();
            let frame = match self
                .decoder
                .decode(&self.frames[i].video_payload, compression)
            {
                Ok(f) => f,
                Err(e) => {
                    self.error_message =
                        Some(format!("decode error during retreat at frame {i}: {e}"));
                    return;
                }
            };
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            if i == target as usize {
                self.current_rgba = frame.pixels;
                final_ms = ms;
            }
        }
        self.current_idx = target;
        self.error_message = None;
        self.last_frame_time = Instant::now();
        self.last_decode_ms = final_ms;
        self.record_decode_time(final_ms);
        if let Some(ref audio) = self.audio {
            audio.clear();
            audio.push_frame(self.current_idx);
        }
        self.upload(ctx);
    }

    fn push_current_audio(&self) {
        if let Some(ref audio) = self.audio {
            audio.push_frame(self.current_idx);
        }
    }

    /// Seek to `target` frame, decoding from the nearest prior keyframe
    /// (via the footer index). Stops playback and clears the audio buffer
    /// so the new position plays from a clean slate.
    fn seek_to(&mut self, target: u64, ctx: &egui::Context) {
        if target >= self.frame_count || target == self.current_idx {
            return;
        }

        // Find the nearest keyframe at or before `target`.
        let start = self
            .keyframe_indices
            .iter()
            .rfind(|&&kf| kf <= target as usize)
            .copied()
            .unwrap_or(0);

        self.decoder =
            ZmbzDecoder::new_with_pixel_format(self.width, self.height, self.pixel_format);
        let mut final_ms = 0.0;
        for i in start..=target as usize {
            let t0 = Instant::now();
            let frame = match self
                .decoder
                .decode(&self.frames[i].video_payload, self.compression)
            {
                Ok(f) => f,
                Err(e) => {
                    self.error_message =
                        Some(format!("decode error during seek at frame {i}: {e}"));
                    return;
                }
            };
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            if i == target as usize {
                self.current_rgba = frame.pixels;
                final_ms = ms;
            }
        }
        self.current_idx = target;
        self.error_message = None;
        self.last_frame_time = Instant::now();
        self.last_decode_ms = final_ms;
        self.record_decode_time(final_ms);
        self.playing = false;
        if let Some(ref audio) = self.audio {
            audio.clear();
            audio.push_frame(self.current_idx);
        }
        self.upload(ctx);
    }

    fn record_decode_time(&mut self, ms: f64) {
        self.decode_times.push_back(ms);
        if self.decode_times.len() > TIMING_WINDOW {
            self.decode_times.pop_front();
        }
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
                magnification: egui::TextureFilter::Nearest,
                minification: egui::TextureFilter::Nearest,
                ..Default::default()
            },
        );
        self.texture = Some(handle);
    }
}

// ---------------------------------------------------------------------------
// Debug dashboard rendering
// ---------------------------------------------------------------------------

impl PlayerApp {
    fn render_debug(&self, ctx: &egui::Context) {
        egui::Window::new("Debug Dashboard")
            .resizable(true)
            .default_width(320.0)
            .show(ctx, |ui| {
                // ── frame info ──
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
                    "Video payload:    {} bytes ({}:1)",
                    frame.video_payload.len(),
                    if !frame.video_payload.is_empty() {
                        let raw = self.width as usize
                            * self.height as usize
                            * match self.bpp {
                                8 => 1,
                                15 | 16 => 2,
                                24 => 3,
                                _ => 4,
                            };
                        format!("{:.1}", raw as f64 / frame.video_payload.len() as f64)
                    } else {
                        "N/A".into()
                    }
                ));
                ui.label(format!(
                    "Audio payload:    {} bytes",
                    frame.audio_payload.len()
                ));
                ui.label(format!(
                    "Compression:      {} (0x{:02X})",
                    match self.compression {
                        CompressionType::Zlib => "Zlib",
                        CompressionType::Zstd => "Zstd",
                    },
                    u8::from(self.compression),
                ));

                // ── decode timing ──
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

                    // Sparkline histogram
                    let desired = egui::vec2(ui.available_width(), 40.0);
                    let (_resp, painter) = ui.allocate_painter(desired, egui::Sense::hover());
                    {
                        let rect = painter.clip_rect();
                        let w = rect.width();
                        let h = rect.height();
                        let scale = if max > 0.0 { h / max as f32 } else { 0.0 };
                        let step = w / TIMING_WINDOW as f32;

                        // Target frametime line (rational num/den → ms)
                        let target_ms =
                            (1000.0 * self.framerate.den as f64) / self.framerate.num as f64;
                        let target_y = rect.bottom() - (target_ms as f32 * scale).min(h);
                        painter.line_segment(
                            [
                                egui::pos2(rect.left(), target_y),
                                egui::pos2(rect.right(), target_y),
                            ],
                            egui::Stroke::new(1.0, Color32::from_rgb(0, 180, 0)),
                        );

                        // Draw bars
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

                        // Legend
                        painter.text(
                            egui::pos2(rect.left() + 4.0, rect.top() + 2.0),
                            egui::Align2::LEFT_TOP,
                            format!("{:.1} ms target", target_ms),
                            egui::FontId::proportional(10.0),
                            Color32::from_rgb(0, 200, 0),
                        );
                    }
                }

                // ── palette dump (8 bpp only) ──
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

                // ── bitstream stats ──
                ui.separator();
                ui.heading("Bitstream Summary");
                let total_video: usize = self.frames.iter().map(|f| f.video_payload.len()).sum();
                let total_audio: usize = self.frames.iter().map(|f| f.audio_payload.len()).sum();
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

                // ── audio stats ──
                if let Some(ref audio) = self.audio {
                    ui.separator();
                    ui.heading("Audio Output");
                    let fill = audio.buffer_fill();
                    let fill_pct = (fill * 100.0).clamp(0.0, 999.0);
                    let underruns = audio.underrun_count();
                    ui.label(format!("Buffer fill:      {:.0}%", fill_pct));
                    ui.label(format!("Sample rate:      {} Hz", audio.sample_rate()));
                    ui.label(format!("Channels:         {}", audio.channels()));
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
}

// ---------------------------------------------------------------------------
// egui integration
// ---------------------------------------------------------------------------

impl eframe::App for PlayerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // ── keyboard ──
        ctx.input(|i| {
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
                if !self.playing {
                    if let Some(ref audio) = self.audio {
                        audio.clear();
                    }
                }
            }
            if i.key_pressed(egui::Key::ArrowRight) {
                self.playing = false;
                if let Some(ref audio) = self.audio {
                    audio.clear();
                }
                self.advance(ctx);
            }
            if i.key_pressed(egui::Key::ArrowLeft) && !self.keyframe_indices.is_empty() {
                self.playing = false;
                self.retreat(ctx);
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
        });

        // ── auto-playback ──
        if self.playing {
            let interval = self.frame_interval();

            // Catch-up loop: if rendering falls behind (e.g. system
            // sleep, heavy CPU), advance multiple frames in one egui
            // update rather than drifting one frame per cycle.
            // advance() already does += interval on last_frame_time,
            // so each iteration moves the clock forward by exactly
            // one frame interval.
            while self.playing && self.last_frame_time.elapsed() >= interval {
                if !self.advance(ctx) {
                    if self.loop_enabled {
                        self.current_idx = 0;
                        let compression = self.compression;
                        self.decoder = ZmbzDecoder::new_with_pixel_format(
                            self.width,
                            self.height,
                            self.pixel_format,
                        );
                        let t0 = Instant::now();
                        let frame = match self
                            .decoder
                            .decode(&self.frames[0].video_payload, compression)
                        {
                            Ok(f) => f,
                            Err(e) => {
                                self.error_message = Some(format!("decode error on loop: {e}"));
                                self.playing = false;
                                return;
                            }
                        };
                        let ms = t0.elapsed().as_secs_f64() * 1000.0;
                        self.current_rgba = frame.pixels;
                        self.last_frame_time = Instant::now();
                        self.last_decode_ms = ms;
                        self.record_decode_time(ms);
                        if let Some(ref audio) = self.audio {
                            audio.clear();
                            audio.push_frame(0);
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

        // ── debug overlay ──
        if self.show_debug {
            self.render_debug(ctx);
        }

        // ── UI ──
        egui::CentralPanel::default().show(ctx, |ui| {
            if let Some(ref tex) = self.texture {
                let available = ui.available_size();
                let scale = (available.x / self.width as f32)
                    .min(available.y / self.height as f32)
                    .floor()
                    .max(1.0);

                let w = self.width as f32 * scale;
                let h = self.height as f32 * scale;

                ui.vertical_centered(|ui| {
                    ui.add_space(((available.y - h) / 2.0).max(0.0));
                    ui.image(egui::ImageSource::Texture(egui::load::SizedTexture::new(
                        tex.id(),
                        egui::vec2(w, h),
                    )));
                });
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
                    ui.add(slider)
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

            ui.horizontal(|ui| {
                let play_label = if self.playing {
                    "⏸ Pause"
                } else {
                    "▶ Play"
                };
                if ui.button(play_label).clicked() {
                    self.playing = !self.playing;
                    self.last_frame_time = Instant::now();
                    if !self.playing {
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
                    if let Some(ref audio) = self.audio {
                        audio.clear();
                    }
                    self.advance(ctx);
                }

                ui.separator();

                let audio_str = if let Some(ref a) = self.audio {
                    format!(" +{}", a.codec_name())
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
                    .map(|e| format!("  ⚠ {e}"))
                    .unwrap_or_default();
                let loop_str = if self.loop_enabled {
                    " 🔁"
                } else {
                    ""
                };
                let speed_str = if (self.speed_multiplier - 1.0).abs() > 0.01 {
                    format!(" {:.1}x", self.speed_multiplier)
                } else {
                    String::new()
                };
                ui.label(format!(
                    "Frame {}/{}  |  {}×{}  |  bpp={}  |  {} ({:.4} Hz){}  |  decode {:.1} ms{}{}{}{}",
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
                ));
            });
        });
    }
}
