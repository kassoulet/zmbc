use std::collections::VecDeque;
use std::fs::File;
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claxon::FlacReader;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui;
use eframe::egui::{ColorImage, Color32, TextureHandle, TextureOptions};
use zmbv_core::{AudioCodec, CompressionType, Framerate, ZmbvDecoder, ZmbzHeader, ZmbzReader};

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() -> Result<(), eframe::Error> {
    let args: Vec<String> = std::env::args().collect();

    if args.len() < 2 {
        eprintln!("Usage: zmbv-desktop <file.zmbz>");
        eprintln!("  bpp is read from the .zmbz self-describing header (no CLI override).");
        std::process::exit(1);
    }

    let path = args[1].clone();

    // Probe the header up-front so we know bpp and framerate before
    // building the egui context. The reader verifies the per-frame
    // CRC-32C as it walks.
    let probe_header = {
        let file = File::open(Path::new(&path))
            .unwrap_or_else(|e| panic!("cannot open '{path}': {e}"));
        let reader = ZmbzReader::new(file).expect("invalid .zmbz file");
        reader.header().clone()
    };
    let bpp = probe_header.pixel_format.bpp();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([960.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native(
        "zmbv-desktop — PixelPerfect Player",
        options,
        Box::new(move |cc| Ok(Box::new(PlayerApp::new(path, bpp, probe_header, cc)))),
    )
}

// ---------------------------------------------------------------------------
// Audio engine
// ---------------------------------------------------------------------------

/// Manages FLAC → PCM decoding and cpal audio output via a ring buffer.
struct AudioEngine {
    /// PCM samples per frame (interleaved stereo i16).
    frame_audio: Vec<Vec<i16>>,
    /// Shared ring buffer consumed by the cpal callback.
    buffer: Arc<Mutex<VecDeque<i16>>>,
    /// cpal output stream (held to keep the stream alive).
    _stream: cpal::Stream,
    sample_rate: u32,
    channels: u16,
}

impl AudioEngine {
    fn new(frames: &[zmbv_core::FrameBlock], audio_codec: AudioCodec) -> Option<Self> {
        if audio_codec != AudioCodec::Flac {
            return None;
        }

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

        let buffer: Arc<Mutex<VecDeque<i16>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(65536)));

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .unwrap_or_else(|| host.output_devices().unwrap().next().unwrap());

        let config = cpal::StreamConfig {
            channels: channels as cpal::ChannelCount,
            sample_rate: cpal::SampleRate(sample_rate),
            buffer_size: cpal::BufferSize::Default,
        };

        let buf_clone = Arc::clone(&buffer);
        let stream = device
            .build_output_stream(
                &config,
                move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                    let mut buf = buf_clone.lock().unwrap();
                    for sample in data.iter_mut() {
                        *sample = buf.pop_front().unwrap_or(0);
                    }
                },
                |err| eprintln!("audio stream error: {err}"),
                None,
            )
            .expect("failed to build audio output stream");

        stream.play().expect("failed to start audio stream");

        Some(Self {
            frame_audio,
            buffer,
            _stream: stream,
            sample_rate,
            channels,
        })
    }

    fn push_frame(&self, frame_idx: u64) {
        if let Some(audio) = self.frame_audio.get(frame_idx as usize) {
            if !audio.is_empty() {
                let mut buf = self.buffer.lock().unwrap();
                buf.extend(audio.iter().copied());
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
}

fn decode_flac_slice(data: &[u8]) -> Result<(Vec<i16>, u32, u16), String> {
    let mut reader =
        FlacReader::new(Cursor::new(data)).map_err(|e| format!("FLAC open: {e}"))?;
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
    framerate: Framerate,
    compression: CompressionType,
    frame_count: u64,
    current_idx: u64,
    current_rgba: Vec<u8>,
    decoder: ZmbvDecoder,
    texture: Option<TextureHandle>,

    // ── playback ──
    playing: bool,
    last_frame_time: Instant,

    // ── audio ──
    audio: Option<AudioEngine>,

    // ── debug dashboard ──
    show_debug: bool,
    decode_times: VecDeque<f64>, // millisecond per decode, most recent last
    last_decode_ms: f64,
}

impl PlayerApp {
    fn new(path: String, bpp: u8, header: ZmbzHeader, cc: &eframe::CreationContext<'_>) -> Self {
        // Walk the file to preload frames; the reader verifies CRC-32C on
        // every block and surfaces ChecksumMismatch as a hard read error
        // here. (A future build can switch to streaming ram-resident
        // decoding.)
        let file = File::open(Path::new(&path))
            .unwrap_or_else(|e| panic!("cannot open '{path}': {e}"));
        let mut reader = ZmbzReader::new(file).expect("invalid .zmbz file");

        let mut frames = Vec::new();
        loop {
            match reader.next_frame().expect("read error") {
                Some(block) => frames.push(block),
                None => break,
            }
        }

        let frame_count = frames.len() as u64;
        if frame_count == 0 {
            panic!("file contains no frames");
        }

        let audio = AudioEngine::new(&frames, header.audio_codec);
        if let Some(ref a) = audio {
            eprintln!(
                "Audio: {} Hz, {} ch, {} frames",
                a.sample_rate(),
                a.channels(),
                a.frame_audio.iter().filter(|f| !f.is_empty()).count()
            );
        }

        let compression = header.compression;
        let mut decoder = ZmbvDecoder::new(header.width, header.height, bpp);

        let t0 = Instant::now();
        let first_rgba = decoder
            .decode(&frames[0].video_payload, compression)
            .expect("failed to decode first frame");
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

        Self {
            frames,
            width: header.width,
            height: header.height,
            bpp,
            framerate: header.framerate,
            compression,
            frame_count,
            current_idx: 0,
            current_rgba: first_rgba.pixels,
            decoder,
            texture: Some(texture),
            playing: false,
            last_frame_time: Instant::now(),
            audio,
            show_debug: false,
            decode_times,
            last_decode_ms: first_ms,
        }
    }

    fn frame_interval(&self) -> Duration {
        // Exact rational frame interval via integer nanoseconds:
        //   1_000_000_000 ns/s * den / num  (zero-denominator is rejected
        // by ZmbzHeader::read, so num/den must be > 0 here).
        debug_assert!(self.framerate.num > 0 && self.framerate.den > 0);
        let nanos = (1_000_000_000u64 * self.framerate.den as u64) / self.framerate.num as u64;
        Duration::from_nanos(nanos)
    }

    fn advance(&mut self, ctx: &egui::Context) -> bool {
        if self.current_idx + 1 >= self.frame_count {
            return false;
        }
        self.current_idx += 1;

        let t0 = Instant::now();
        let frame = self
            .decoder
            .decode(
                &self.frames[self.current_idx as usize].video_payload,
                self.compression,
            )
            .expect("decode error");
        let ms = t0.elapsed().as_secs_f64() * 1000.0;

        self.current_rgba = frame.pixels;
        self.last_frame_time = Instant::now();
        self.last_decode_ms = ms;
        self.record_decode_time(ms);
        self.push_current_audio();
        self.upload(ctx);
        true
    }

    fn retreat(&mut self, ctx: &egui::Context) {
        if self.current_idx == 0 {
            return;
        }
        self.current_idx -= 1;

        let compression = self.compression;
        self.decoder = ZmbvDecoder::new(self.width, self.height, self.bpp);
        let mut final_ms = 0.0;
        for i in 0..=self.current_idx as usize {
            let t0 = Instant::now();
            let frame = self
                .decoder
                .decode(&self.frames[i].video_payload, compression)
                .expect("decode error during retreat");
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            if i == self.current_idx as usize {
                self.current_rgba = frame.pixels;
                final_ms = ms;
            }
        }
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
                    if frame.video_payload.len() > 0 {
                        let raw = self.width as usize
                            * self.height as usize
                            * match self.bpp {
                                8 => 1,
                                15 | 16 => 2,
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
                    let max = self
                        .decode_times
                        .iter()
                        .fold(0.0f64, |a, &b| a.max(b));

                    ui.label(format!("Last:             {:.2} ms", self.last_decode_ms));
                    ui.label(format!(
                        "Window ({count:.0}):  avg {avg:.2}  |  min {min:.2}  |  max {max:.2} ms"
                    ));

                    // Sparkline histogram
                    let desired = egui::vec2(ui.available_width(), 40.0);
                    let (_resp, painter) =
                        ui.allocate_painter(desired, egui::Sense::hover());
                    {
                        let rect = painter.clip_rect();
                        let w = rect.width();
                        let h = rect.height();
                        let scale = if max > 0.0 { h / max as f32 } else { 0.0 };
                        let step = w / TIMING_WINDOW as f32;

                        // Target frametime line (rational num/den → ms)
                        let target_ms = (1000.0 * self.framerate.den as f64)
                            / self.framerate.num as f64;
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
                    let (_resp, painter) =
                        ui.allocate_painter(desired, egui::Sense::hover());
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
                let total_video: usize = self
                    .frames
                    .iter()
                    .map(|f| f.video_payload.len())
                    .sum();
                let total_audio: usize = self
                    .frames
                    .iter()
                    .map(|f| f.audio_payload.len())
                    .sum();
                let total = total_video + total_audio;
                let raw_per_frame = self.width as usize
                    * self.height as usize
                    * match self.bpp {
                        8 => 1,
                        15 | 16 => 2,
                        _ => 4,
                    };
                let total_raw = raw_per_frame * self.frame_count as usize;

                ui.label(format!("Total frames:     {}", self.frame_count));
                ui.label(format!("Total bytes:      {} ({:.1} KiB)", total, total as f64 / 1024.0));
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
            if i.key_pressed(egui::Key::ArrowLeft) {
                self.playing = false;
                self.retreat(ctx);
            }
        });

        // ── auto-playback ──
        if self.playing {
            let interval = self.frame_interval();
            let elapsed = self.last_frame_time.elapsed();

            if elapsed >= interval {
                if !self.advance(ctx) {
                    self.current_idx = 0;
                    let compression = self.compression;
                    self.decoder = ZmbvDecoder::new(self.width, self.height, self.bpp);
                    let t0 = Instant::now();
                    let frame = self
                        .decoder
                        .decode(&self.frames[0].video_payload, compression)
                        .expect("decode error on loop");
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
                }
            }

            let remaining = interval.saturating_sub(elapsed);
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
                    ui.image(egui::ImageSource::Texture(
                        egui::load::SizedTexture::new(tex.id(), egui::vec2(w, h)),
                    ));
                });
            }

            ui.separator();
            ui.horizontal(|ui| {
                let play_label = if self.playing { "⏸ Pause" } else { "▶ Play" };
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

                let audio_str = if self.audio.is_some() { " +FLAC" } else { "" };
                let debug_str = if self.show_debug { "  [F1 debug ON]" } else { "" };
                ui.label(format!(
                    "Frame {}/{}  |  {}×{}  |  bpp={}  |  {} ({:.4} Hz){}  |  decode {:.1} ms{}",
                    self.current_idx.saturating_add(1),
                    self.frame_count,
                    self.width,
                    self.height,
                    self.bpp,
                    self.framerate,
                    self.framerate.hz(),
                    audio_str,
                    self.last_decode_ms,
                    debug_str,
                ));
            });
        });
    }
}
