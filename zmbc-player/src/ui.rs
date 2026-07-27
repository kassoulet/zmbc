use std::fs::File;
use std::path::{Path, PathBuf};

use eframe::egui;
use eframe::egui::{Color32, StrokeKind};
use png::Encoder as PngEncoder;
use zmbc_core::{bpp_bytes, CompressionType};

use crate::app::{PlayerApp, TIMING_WINDOW};
use crate::crt::{crt_presets, CrtDestruction, CrtDetails, CrtIntensities, CrtPlatform};

// ── Debug dashboard rendering (F1) ────────────────────────────────────────

impl PlayerApp {
    pub(crate) fn render_debug(&self, ctx: &egui::Context) {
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
                let raw_per_frame =
                    self.width as usize * self.height as usize * bpp_bytes(self.bpp);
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

                ui.separator();
                ui.heading("GOP Cache (DOUBLE-BUFFER)");
                let gop = &self.gop_cache;
                let front_unit = if gop.front_unit == usize::MAX {
                    "INVALID".to_string()
                } else {
                    format!("#{}", gop.front_unit)
                };
                let back_unit = if gop.back_unit == usize::MAX {
                    "INVALID".to_string()
                } else {
                    format!("#{}", gop.back_unit)
                };
                let front_bytes: usize = gop.front.iter().map(Vec::len).sum();
                let back_bytes: usize = gop.back.iter().map(Vec::len).sum();
                ui.label(format!(
                    "Front:            {} ({} frames, {:.1} KiB)",
                    front_unit,
                    gop.front.len(),
                    front_bytes as f64 / 1024.0
                ));
                ui.label(format!(
                    "Back:             {} ({} frames, {:.1} KiB)",
                    back_unit,
                    gop.back.len(),
                    back_bytes as f64 / 1024.0
                ));
                ui.label(format!("Hits/misses:      {} / {}", gop.hits, gop.misses));
                ui.label(format!("Hit rate:         {:.1}%", gop.hit_rate() * 100.0));
                ui.label(format!(
                    "Prefetch in flight: {}",
                    if gop.is_prefetching() { "YES" } else { "no" }
                ));

                ui.separator();
                ui.heading("Decoder Scratch");
                let scratch_bytes = self.decoder.prev_frame_capacity();
                let scratch_kib = scratch_bytes as f64 / 1024.0;
                let per_frame = self.width as usize * self.height as usize * bpp_bytes(self.bpp);
                ui.label(format!(
                    "ZmbzDecoder.prev_frame: {} bytes ({:.1} KiB)",
                    scratch_bytes, scratch_kib
                ));
                ui.label(format!(
                    "Per-frame buffer: {} bytes ({}×{} bpp={})",
                    per_frame, self.width, self.height, self.bpp
                ));

                // ── CRT shader post-processing ──
                //
                // Uses `self.crt` which is `Arc<Mutex<(CrtPlatform, Option<CrtRenderer>)>>`.
                // Tuple stores requested platform alongside the renderer.
                // The mutex lock here is acceptable: the F1 dashboard is only
                // rendered on-demand, and access is single-threaded.
                ui.separator();
                ui.heading("CRT Shader");
                let crt_active = self.crt_platform != CrtPlatform::Off;
                if crt_active {
                    ui.colored_label(Color32::from_rgb(80, 220, 120), "🟢 ACTIVE");
                } else {
                    ui.colored_label(Color32::from_gray(120), "⚫ off (C)");
                }
                ui.label(format!("Platform:         {}", self.crt_platform.label(),));
                ui.label(format!(
                    "Details:          {}  ({:.0}%)",
                    self.crt_details.label(),
                    self.crt_details.factor() * 100.0,
                ));
                ui.label(format!(
                    "Destruction:      {}  ({:.0}%)",
                    self.crt_destruction.label(),
                    self.crt_destruction.factor() * 100.0,
                ));
                // GPU renderer initialisation status.
                let renderer_ready = self.crt.lock().ok().is_some_and(|g| g.1.is_some());
                ui.label(format!(
                    "Renderer:         {}",
                    if renderer_ready {
                        "initialised"
                    } else {
                        "lazy (first C key)"
                    }
                ));
                // Shader layers active at this details level.
                let shader_layers = match self.crt_details {
                    CrtDetails::Low => "scanlines + noise + flicker + vignette",
                    CrtDetails::Medium => "+ chromatic-aberration + bloom + phosphor-mask",
                    CrtDetails::High => "+ full mask + composite-artifacts (all 10 layers)",
                };
                ui.label(
                    egui::RichText::new(format!("Layers:           {shader_layers}"))
                        .size(10.0)
                        .color(Color32::from_gray(140)),
                );
                // Approximate GPU overhead estimate.
                // CRT is GPU-accelerated (no CPU decode overhead).
                // The effective decode budget is the target frame interval.
                let target_ms = (1000.0 * self.framerate.den as f64) / self.framerate.num as f64;
                ui.label(format!(
                    "GPU overhead:     ~{:.0}% of {:.1} ms budget  (decode {:.1} ms)",
                    if crt_active { 15.0 } else { 0.0 },
                    target_ms,
                    self.last_decode_ms,
                ));
                // Keyboard hints.
                ui.label(
                    egui::RichText::new("C=cycle platform  X=details  Z=destruction")
                        .size(9.0)
                        .color(Color32::from_gray(100)),
                );

                if let Some(ref audio) = self.audio {
                    ui.separator();
                    ui.heading("Audio Output");
                    let fill = audio.buffer_fill();
                    let fill_pct = (fill * 100.0).clamp(0.0, 999.0);
                    let underruns = audio.underrun_count();
                    let cap_samples = audio.capacity_samples();
                    let cur_samples = (fill * cap_samples as f64) as usize;
                    let sr = audio.sample_rate().max(1) as f64;
                    let ch = audio.channels().max(1) as f64;
                    let cap_sec = cap_samples as f64 / sr / ch;
                    let cur_sec = cur_samples as f64 / sr / ch;
                    ui.label(format!(
                        "Buffer fill:      {:.0}% ({} / {} samples, {:.2} / {:.2} s)",
                        fill_pct, cur_samples, cap_samples, cur_sec, cap_sec
                    ));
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
    pub(crate) fn render_osd(&self, ctx: &egui::Context) {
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
                        let vol_pct = (self.volume * 100.0).round() as u8;
                        let vol_suffix = if !self.audio_enabled {
                            " (M)"
                        } else if self.volume == 0.0 {
                            " (zero)"
                        } else {
                            ""
                        };
                        let audio_line = match &self.audio {
                            Some(a) => format!(
                                "audio={} vol={vol_pct}%{vol_suffix} {}Hz",
                                a.codec_name(),
                                a.sample_rate()
                            ),
                            None => "audio=none".to_string(),
                        };
                        ui.label(egui::RichText::new(audio_line).monospace());
                        // ── CRT status line ──
                        if self.crt_platform != CrtPlatform::Off {
                            let crt_line = format!(
                                "CRT: {}  details={}  destruction={}",
                                self.crt_platform.label(),
                                self.crt_details.label(),
                                self.crt_destruction.label(),
                            );
                            ui.label(egui::RichText::new(crt_line).monospace());
                        }
                    });
            });
    }

    /// YouTube-style "Stats for nerds" overlay — time-series
    /// sparklines showing GOP cache hit rate, audio buffer fill, and
    /// decoder scratch size over recent playback frames. Anchored
    /// bottom-right, semi-transparent, non-interactive. Toggled via
    /// `Ctrl+D`.
    pub(crate) fn render_stats_for_nerds(&self, ctx: &egui::Context) {
        egui::Area::new(egui::Id::new("stats_for_nerds"))
            .anchor(egui::Align2::RIGHT_BOTTOM, [-8.0, -8.0])
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(Color32::from_rgba_unmultiplied(0, 0, 0, 200))
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        let spark_w = 120.0;
                        let spark_h = 24.0;
                        let label_w = 140.0;

                        // ── GOP cache hit rate ──
                        let snaps = self.gop_cache.snapshot_history();
                        draw_sparkline(
                            ui,
                            "GOP cache hit",
                            snaps.iter().map(|s| s.hit_rate * 100.0),
                            100.0,
                            0.0,
                            Color32::from_rgb(80, 200, 80),
                            spark_w,
                            spark_h,
                        );

                        // ── Audio buffer fill ──
                        if let Some(ref audio) = self.audio {
                            let audio_snaps = audio.snapshot_history();
                            draw_sparkline(
                                ui,
                                "Audio fill",
                                audio_snaps.iter().map(|s| s.fill_ratio * 100.0),
                                100.0,
                                0.0,
                                Color32::from_rgb(80, 180, 240),
                                spark_w,
                                spark_h,
                            );
                        }

                        // ── CRT GPU overhead estimate ──
                        if !self.crt_overhead_history.is_empty() {
                            let max_overhead = 20.0;
                            let color = if *self.crt_overhead_history.back().unwrap_or(&0.0) > 0.0 {
                                Color32::from_rgb(240, 160, 60)
                            } else {
                                Color32::from_gray(80)
                            };
                            draw_sparkline(
                                ui,
                                "CRT GPU",
                                self.crt_overhead_history.iter().copied(),
                                max_overhead,
                                0.0,
                                color,
                                spark_w,
                                spark_h,
                            );
                        }

                        // ── Decoder scratch size ──
                        let scratch_kib = self.decoder.prev_frame_capacity() as f64 / 1024.0;
                        let label = format!(
                            "Scratch: {:.0} KiB ({}×{} bpp={})",
                            scratch_kib, self.width, self.height, self.bpp
                        );
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                egui::vec2(label_w, 16.0),
                                egui::Label::new(
                                    egui::RichText::new(&label).monospace().size(10.0),
                                ),
                            );
                        });

                        // ── FPS estimate ──
                        let target_ms =
                            (1000.0 * self.framerate.den as f64) / self.framerate.num as f64;
                        ui.horizontal(|ui| {
                            let fps = if target_ms > 0.0 {
                                1000.0 / target_ms
                            } else {
                                0.0
                            };
                            ui.add_sized(
                                egui::vec2(label_w + spark_w, 16.0),
                                egui::Label::new(
                                    egui::RichText::new(format!(
                                        "FPS: {:.2}  |  Decode: {:.1} ms",
                                        fps, self.last_decode_ms
                                    ))
                                    .monospace()
                                    .size(10.0),
                                ),
                            );
                        });
                    });
            });
    }

    /// CRT settings panel. Provides clickable platform buttons,
    /// details/destruction level selectors, per-effect toggles with grouped
    /// intensity sliders, and a master on/off. Opened via `V` key.
    pub(crate) fn render_crt_settings(&mut self, ctx: &egui::Context) {
        let mut open = self.crt_settings_open;
        let crt_active = self.crt_platform != CrtPlatform::Off;
        let mut changed = false;
        let mut from_preset = false;

        egui::Window::new("CRT Effect Settings")
            .id(egui::Id::new("crt_settings"))
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .default_width(380.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                // ── 1. Master toggle ──
                ui.horizontal(|ui| {
                    let resp_off = ui.selectable_label(!crt_active, "⚫ Off")
                        .on_hover_text("Disable all CRT effects. The video will display with nearest-neighbour pixel rendering, no post-processing.");
                    if resp_off.clicked() && crt_active {
                        self.crt_platform = CrtPlatform::Off;
                        changed = true;
                    }
                    let resp_on = ui.selectable_label(crt_active, "🟢 On")
                        .on_hover_text("Enable CRT shader post-processing. Applies scanlines, bloom, noise, and other CRT emulation effects to the video output.");
                    if resp_on.clicked() && !crt_active {
                        self.crt_platform = CrtPlatform::MsDos;
                        changed = true;
                    }
                });

                // ── 1b. Presets dropdown ──
                ui.add_space(2.0);
                ui.label(egui::RichText::new("Preset").strong().size(10.0));
                {
                    let presets = crt_presets();
                    let current_label = self
                        .crt_preset_index
                        .and_then(|i| presets.get(i))
                        .map_or("Custom…", |p| p.name);
                    egui::ComboBox::new("crt_preset", "")
                        .selected_text(current_label)
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            let custom_selected = self.crt_preset_index.is_none();
                            if ui
                                .selectable_label(custom_selected, "Custom…")
                                .clicked()
                            {
                                self.crt_preset_index = None;
                            }
                            for (i, preset) in presets.iter().enumerate() {
                                let selected = self.crt_preset_index == Some(i);
                                let label = format!(
                                    "{}  ({} · {} · {})",
                                    preset.name,
                                    preset.platform.label(),
                                    preset.details.label(),
                                    preset.destruction.label(),
                                );
                                if ui.selectable_label(selected, &label).clicked() {
                                    // Apply the preset immediately.
                                    self.crt_platform = preset.platform;
                                    self.crt_details = preset.details;
                                    self.crt_destruction = preset.destruction;
                                    self.crt_intensities = preset.intensities;
                                    self.crt_preset_index = Some(i);
                                    changed = true;
                                    from_preset = true;
                                }
                            }
                        });
                }

                ui.add_space(4.0);

                // ── 2. Platform quick-select ──
                ui.label(egui::RichText::new("Platform").strong().size(10.0));
                ui.horizontal(|ui| {
                    for &p in &[CrtPlatform::MsDos, CrtPlatform::Amiga, CrtPlatform::C64] {
                        let selected = self.crt_platform == p;
                        let color = if !crt_active {
                            Color32::from_gray(100)
                        } else if selected {
                            Color32::from_rgb(110, 190, 240)
                        } else {
                            Color32::from_gray(160)
                        };
                        let tooltip = match p {
                            CrtPlatform::MsDos =>
                                "IBM PC VGA monitor (640×480). 31 kHz horizontal scan. 0.28 mm dot triad shadow mask. Thin scanlines, sharp RGBHV signal.",
                            CrtPlatform::Amiga =>
                                "Commodore 1084S RGB monitor (320×256/640×512). 15 kHz scan. 0.4 mm slot mask. Clean lines, PAL 50 Hz, slight composite artefacts on S-Video.",
                            CrtPlatform::C64 =>
                                "Commodore 1702 composite monitor (320×200). 15 kHz scan. 0.6 mm coarse slot mask. Thick soft scanlines, strong chroma artifacts, RF noise.",
                            CrtPlatform::Off => unreachable!("Off not in platform loop"),
                        };
                        let label = format!(
                            "{} {}",
                            if selected { "●" } else { "○" },
                            p.label()
                        );
                        if ui
                            .selectable_label(selected, egui::RichText::new(&label).color(color))
                            .on_hover_text(tooltip)
                            .clicked()
                            && self.crt_platform != p
                        {
                            self.crt_platform = p;
                            changed = true;
                        }
                    }
                });

                ui.add_space(4.0);

                // ── 3. Details & Destruction level buttons ──
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Details:").strong().size(10.0));
                    for &d in &[CrtDetails::Low, CrtDetails::Medium, CrtDetails::High] {
                        let selected = self.crt_details == d;
                        let color = if !crt_active {
                            Color32::from_gray(80)
                        } else if selected {
                            Color32::from_rgb(120, 200, 120)
                        } else {
                            Color32::from_gray(140)
                        };
                        let tooltip = match d {
                            CrtDetails::Low =>
                                "Broad scanlines only — 4 active shader layers. Minimal GPU impact (~5% overhead). Best for high-FPS playback or low-power GPUs.",
                            CrtDetails::Medium =>
                                "Adds visible phosphor mask pattern, bloom, and chromatic aberration — 7 active layers. Moderate GPU impact (~10% overhead).",
                            CrtDetails::High =>
                                "Full per-subpixel shadow mask, phosphor glow, composite artifacts, and all 10 shader layers enabled. Maximum fidelity (~15% overhead).",
                        };
                        if ui
                            .selectable_label(
                                selected,
                                egui::RichText::new(d.label()).color(color),
                            )
                            .on_hover_text(tooltip)
                            .clicked()
                            && self.crt_details != d
                        {
                            self.crt_details = d;
                            changed = true;
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Wear:").strong().size(10.0));
                    for &d in
                        &[CrtDestruction::Low, CrtDestruction::Medium, CrtDestruction::High]
                    {
                        let selected = self.crt_destruction == d;
                        let color = if !crt_active {
                            Color32::from_gray(80)
                        } else if selected {
                            Color32::from_rgb(220, 160, 80)
                        } else {
                            Color32::from_gray(140)
                        };
                        let tooltip = match d {
                            CrtDestruction::Low =>
                                "Subtle noise and vignette only — 2 degradation effects. Clean vintage look with minimal visual interference.",
                            CrtDestruction::Medium =>
                                "Adds colour drift, moderate noise, flicker, and geometry warp — 5 effects. Simulates a well-used CRT with visible age.",
                            CrtDestruction::High =>
                                "Full degradation: screen burn-in, severe geometry distortion, heavy noise, chromatic aberration, colour drift, strong vignette — all 7 wear effects. Simulates a neglected CRT near end-of-life.",
                        };
                        if ui
                            .selectable_label(
                                selected,
                                egui::RichText::new(d.label()).color(color),
                            )
                            .on_hover_text(tooltip)
                            .clicked()
                            && self.crt_destruction != d
                        {
                            self.crt_destruction = d;
                            changed = true;
                        }
                    }
                });

                // ── 4. Platform info card ──
                if crt_active {
                    ui.add_space(2.0);
                    let (platform_info, platform_tooltip) = match self.crt_platform {
                        CrtPlatform::MsDos => (
                            "VGA 640×480 · 31 kHz · 0.28 mm dot triad",
                            "Standard IBM VGA monitor used with DOS PCs. 31 kHz horizontal scan rate, 0.28 mm dot pitch shadow mask. Scanlines are thin and the image is sharp.",
                        ),
                        CrtPlatform::Amiga => (
                            "1084S · 15 kHz · 0.4 mm slot mask · PAL",
                            "Commodore 1084S RGB monitor designed for the Amiga. 15 kHz horizontal scan, 0.4 mm slot mask, PAL colour encoding at 50 Hz.",
                        ),
                        CrtPlatform::C64 => (
                            "1702 · 15 kHz · 0.6 mm slot · composite",
                            "Commodore 1702 composite video monitor for the C64. 15 kHz horizontal scan, 0.6 mm coarse slot mask, composite video input with RF-style artifacts.",
                        ),
                        CrtPlatform::Off => ("", ""),
                    };
                    ui.label(
                        egui::RichText::new(platform_info)
                            .size(9.0)
                            .color(Color32::from_gray(130)),
                    )
                    .on_hover_text(platform_tooltip);
                }

                ui.separator();

                if !crt_active {
                    ui.colored_label(
                        Color32::from_rgb(200, 160, 60),
                        "CRT is off — toggle On above or press C",
                    );
                    ui.add_space(4.0);
                }

                // ── 5. Grouped effect sliders with per-effect toggles ──
                if crt_active {
                    ui.label(egui::RichText::new("Per-effect intensity").strong());
                    ui.label(
                        egui::RichText::new("Toggle ○/● then adjust slider")
                            .size(9.0)
                            .color(Color32::from_gray(130)),
                    );
                    ui.add_space(2.0);

                    // Helper: category header with tooltip
                    macro_rules! category {
                        ($label:expr, $color:expr, $tooltip:expr) => {{
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new($label)
                                    .size(10.0)
                                    .strong()
                                    .color($color),
                            )
                            .on_hover_text($tooltip);
                        }};
                    }

                    // Helper: effect row with toggle button + slider + tooltip
                    macro_rules! effect_row {
                        ($label:expr, $field:ident, $tooltip:expr) => {{
                            let on = self.crt_intensities.$field > 0.0;
                            let toggle_label = if on { "●" } else { "○" };
                            let toggle_color = if on {
                                Color32::from_rgb(80, 200, 120)
                            } else {
                                Color32::from_gray(100)
                            };
                            ui.horizontal(|ui| {
                                ui.add_space(8.0);
                                let toggle_resp = ui.selectable_label(
                                    on,
                                    egui::RichText::new(toggle_label)
                                        .size(14.0)
                                        .color(toggle_color),
                                )
                                .on_hover_text($tooltip);
                                if toggle_resp.clicked() {
                                    if on {
                                        self.crt_intensities.$field = 0.0;
                                    } else {
                                        self.crt_intensities.$field = 1.0;
                                    }
                                    changed = true;
                                }

                                let pct = (self.crt_intensities.$field * 100.0).round() as u8;
                                let slider_resp = ui.add_sized(
                                    [ui.available_width() - 8.0, 16.0],
                                    egui::Slider::new(&mut self.crt_intensities.$field, 0.0..=1.0)
                                        .text(format!("{}  {pct}%", $label))
                                        .trailing_fill(true),
                                );
                                if slider_resp.changed() {
                                    changed = true;
                                }
                            });
                        }};
                    }

                    category!("🖥 DISPLAY", Color32::from_rgb(110, 190, 240),
                        "Core display-structure effects that simulate the CRT's physical screen surface: scanline pattern, phosphor glow, and RGB shadow/slot mask.");
                    effect_row!(
                        "Scanline", scanline,
                        "Dark horizontal lines simulating CRT electron beam scan pattern. Thickness varies by platform: VGA (thin), Amiga (medium), C64 (thick)."
                    );
                    effect_row!(
                        "Bloom", bloom,
                        "Bright areas glow and spread into neighbouring pixels, simulating high-voltage electron beam scatter on bright highlights."
                    );
                    effect_row!(
                        "Phosphor Mask", phosphor,
                        "Visible RGB phosphor pattern: dot triad for VGA, slot mask for Amiga, coarse grain for C64. Most visible at close range."
                    );

                    category!("📡 SIGNAL", Color32::from_rgb(200, 160, 80),
                        "Signal-path effects that simulate the video transmission and encoding artefacts: analogue noise, refresh flicker, chroma separation errors, and composite encoding artifacts.");
                    effect_row!(
                        "Noise", noise,
                        "Analog signal noise — random grain overlay simulating RF interference, thermal noise, and tape hiss at higher destruction levels."
                    );
                    effect_row!(
                        "Flicker", flicker,
                        "Subtle brightness oscillation at the display refresh rate (50 Hz PAL, 60 Hz NTSC). Most noticeable on large bright areas."
                    );
                    effect_row!(
                        "Chromatic Aberration", chromatic,
                        "Lens-like colour fringing: red/green/blue channels misalign slightly towards edges, mimicking cheap CRT lens optics."
                    );
                    effect_row!(
                        "Artifacts (C64)", artifacts_composite,
                        "Composite video artifacts from PAL/NTSC encoding: chroma subcarrier interference, dot crawl, and colour bleeding. C64 only."
                    );

                    category!("🔧 DEGRADATION", Color32::from_rgb(180, 120, 100),
                        "Age-and-wear effects that simulate CRT component degradation over decades of use: phosphor burn, geometry drift, capacitor ageing, and electron gun misalignment.");
                    effect_row!(
                        "Vignette", vignette,
                        "Progressive darkening towards screen corners simulating CRT beam angle falloff and age-related phosphor wear at edges."
                    );
                    effect_row!(
                        "Geometry Warp", warp,
                        "Subtle barrel/pincushion distortion pushing pixels outward from centre, mimicking imperfect CRT deflection yoke alignment."
                    );
                    effect_row!(
                        "Color Drift", color_drift,
                        "Red channel shifts warm, blue shifts cold — simulating aged capacitors and electron gun misalignment in old CRTs."
                    );

                    category!("👻 GHOSTING", Color32::from_rgb(140, 160, 200),
                        "Frame-to-frame persistence effects: ghost trails from slow phosphor decay and permanent burn-in from static UI elements. Requires multi-pass GPU rendering.");
                    effect_row!(
                        "Ghost Trails", ghosting,
                        "Phosphor persistence afterimage: moving bright objects leave a fading trail for ~3-5 frames. At 100%, 30% of the previous frame is retained each frame."
                    );
                    effect_row!(
                        "Burn-In", burn_in,
                        "Permanent max-brightness accumulation: static UI elements (scores, borders, DOS prompts) leave a permanent ghost that never fades. Simulates decades of CRT phosphor wear."
                    );
                }

                // ── 6. Reset all + keyboard hints ──
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("↺ Reset all").clicked() {
                        self.crt_intensities = CrtIntensities::default();
                        changed = true;
                    }
                    if crt_active {
                        ui.separator();
                        if ui.button("⏻ Toggle Off").clicked() {
                            self.crt_platform = CrtPlatform::Off;
                            changed = true;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new("V = toggle panel · C/X/Z = cycle presets")
                                .size(9.0)
                                .color(Color32::from_gray(130)),
                        );
                    });
                });

                // ── Sync state to GPU renderer ──
                if changed {
                    if !from_preset {
                        self.crt_preset_index = None;
                    }
                    if let Ok(mut guard) = self.crt.lock() {
                        guard.0 = self.crt_platform;
                        if let Some(ref mut crt) = guard.1 {
                            crt.platform = self.crt_platform;
                            crt.details = self.crt_details;
                            crt.destruction = self.crt_destruction;
                            crt.intensities = self.crt_intensities;
                        }
                    }
                }
            });
        self.crt_settings_open = open;
    }

    /// In-app "Save Frame as PNG/AVIF" panel.
    pub(crate) fn render_save_panel(&mut self, ctx: &egui::Context) {
        let mut open = self.save_panel_open;
        egui::Window::new("Save Frame as PNG/AVIF")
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
                // Append .png (or .avif if the user typed .avif) if the user did not provide an extension.
                let target = ensure_image_ext(&self.save_filename);
                let path = PathBuf::from(&target);

                ui.horizontal(|ui| {
                    if ui.button(format!("💾 Save → {}", path.display())).clicked() {
                        let result = if path
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("avif"))
                        {
                            write_avif_rgba(&path, self.width, self.height, &self.current_rgba)
                        } else {
                            write_png_rgba(&path, self.width, self.height, &self.current_rgba)
                        };
                        match result {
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

/// Draw a small sparkline (`spark_w × spark_h` px) with a label and current
/// value. `values` is the time-series data (most recent last); `max_v` / `min_v`
/// define the vertical axis; `label` is displayed to the left. .
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_sparkline(
    ui: &mut egui::Ui,
    label: &str,
    values: impl Iterator<Item = f64>,
    max_v: f64,
    min_v: f64,
    color: Color32,
    spark_w: f32,
    spark_h: f32,
) {
    let vals: Vec<f64> = values.collect();
    let current = vals.last().copied().unwrap_or(0.0);
    let label_w = 140.0;

    ui.horizontal(|ui| {
        ui.add_sized(
            egui::vec2(label_w, spark_h),
            egui::Label::new(
                egui::RichText::new(format!("{}: {:.0}", label, current))
                    .monospace()
                    .size(10.0),
            ),
        );
        let (_resp, painter) =
            ui.allocate_painter(egui::vec2(spark_w, spark_h), egui::Sense::hover());
        let rect = painter.clip_rect();
        let h = rect.height();
        let w = rect.width();
        let range = (max_v - min_v).max(1.0);
        let n = vals.len();
        if n >= 2 {
            let step = w / (n - 1) as f32;
            let mut prev_x = rect.left();
            let mut prev_y = rect.bottom() - ((vals[0] - min_v) / range * h as f64) as f32;
            for (i, &v) in vals.iter().enumerate().skip(1) {
                let x = rect.left() + i as f32 * step;
                let y = rect.bottom() - ((v - min_v) / range * h as f64) as f32;
                painter.line_segment(
                    [egui::pos2(prev_x, prev_y), egui::pos2(x, y)],
                    egui::Stroke::new(1.5, color),
                );
                prev_x = x;
                prev_y = y;
            }
        }
        // Draw a subtle frame around the sparkline.
        painter.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(0.5, Color32::from_gray(80)),
            StrokeKind::Outside,
        );
    });
}

pub(crate) fn ensure_image_ext(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    if lower.ends_with(".png") || lower.ends_with(".avif") {
        s.to_string()
    } else {
        format!("{s}.png")
    }
}

pub(crate) fn write_avif_rgba(
    path: &Path,
    width: u16,
    height: u16,
    rgba: &[u8],
) -> Result<(), String> {
    use ravif::{Encoder, Img};
    use rgb::FromSlice;

    let img = Img::new(rgba.as_rgba(), width as usize, height as usize);
    let encoded = Encoder::new()
        .with_quality(85.0)
        .with_speed(4)
        .encode_rgba(img)
        .map_err(|e| format!("avif encode: {e}"))?;

    std::fs::write(path, &encoded.avif_file).map_err(|e| format!("write {path:?}: {e}"))?;
    Ok(())
}

pub(crate) fn write_png_rgba(
    path: &Path,
    width: u16,
    height: u16,
    rgba: &[u8],
) -> Result<(), String> {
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
