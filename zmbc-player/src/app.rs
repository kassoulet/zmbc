use std::collections::VecDeque;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui::{Color32, ColorImage, TextureFilter, TextureHandle, TextureOptions};
use zmbc_core::{
    decompress, CompressionType, Framerate, GopStreamDecoder, PixelFormat, SeekableZmbcReader,
    ZmbcHeader, ZmbzDecoder,
};

use crate::audio::AudioEngine;
use crate::cache::GopCache;
use crate::crt::{CrtDestruction, CrtDetails, CrtIntensities, CrtPlatform, CrtRenderer};

/// Tracks the active polished theme (Dark / Light). The current cycle
/// is two-state (`T` key); future cycles can be expanded to add a
/// "System" follow mode without changing the call sites.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    pub(crate) fn next(self) -> Self {
        match self {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        }
    }

    pub(crate) fn apply(self, ctx: &egui::Context) {
        match self {
            ThemeMode::Dark => ctx.set_visuals(egui::Visuals::dark()),
            ThemeMode::Light => ctx.set_visuals(egui::Visuals::light()),
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            ThemeMode::Dark => "DARK",
            ThemeMode::Light => "LIGHT",
        }
    }
}

// ── Application state ──────────────────────────────────────────────────────

/// Keep the last N decode times (ms) for the histogram.
pub(crate) const TIMING_WINDOW: usize = 120;

/// Granular step used by PgUp / PgDn (and Shift+←/→). Tuned for
/// 30-fps sources; visible motion at one key-tap.
const PAGE_STEP: u64 = 10;

pub(crate) struct PlayerApp {
    /// Container blocks (`Frame` or `Gop`) collected from the file.
    /// Each block contributes `block.frame_count()` frames; we index
    /// by frame number via `frame_for_idx(target)` so the player
    /// doesn't care whether the file is per-frame or per-GOP.
    pub(crate) frames: Vec<zmbc_core::ContainerBlock>,
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) bpp: u8,
    pub(crate) pixel_format: PixelFormat,
    pub(crate) framerate: Framerate,
    pub(crate) compression: CompressionType,
    /// Total number of *frames* across all container blocks —
    /// `sum(block.frame_count())`, NOT `frames.len()` (which counts
    /// container units).
    pub(crate) frame_count: u64,
    pub(crate) current_idx: u64,
    pub(crate) current_rgba: Vec<u8>,
    pub(crate) decoder: ZmbzDecoder,
    pub(crate) texture: Option<TextureHandle>,

    /// Frame texture for the **previous** frame, used by A/B compare.
    /// `None` after a retreat or seek — the previous frame is no
    /// longer recoverable without re-decoding from a keyframe, so
    /// the half-pane just collapses until the next advance.
    pub(crate) previous_texture: Option<TextureHandle>,
    pub(crate) previous_rgba: Option<Vec<u8>>,

    // ── playback ──
    pub(crate) playing: bool,
    /// Wall-clock instant when the current play-segment started
    /// (set on play / resume / seek / speed-change / loop-wrap).
    pub(crate) playback_start: Instant,
    /// PTS: expected elapsed wall-clock time for the NEXT frame to
    /// display, relative to `playback_start`.  Advances by
    /// `frame_interval()` on each decode.  When the wall clock
    /// catches up (`playback_start.elapsed() >= pts`), the
    /// auto-playback loop advances the frame.
    pub(crate) pts: Duration,

    // ── seek index (container-block keyframe starts) ──
    /// Cumulative frame indices where each keyframe-bearing unit
    /// starts. Pre-computed at preload time so `retreat()` /
    /// `seek_to()` can find the nearest keyframe in O(log N) and
    /// decode forward from there.
    pub(crate) keyframe_indices: Vec<u64>,

    // ── audio ──
    pub(crate) audio: Option<AudioEngine>,
    /// `M` toggles. While `false` we still hold the cpal stream open
    /// (no re-init cost on flip-back) but skip pushes and clear the
    /// ring buffer.
    pub(crate) audio_enabled: bool,
    /// Output volume 0.0..1.0, surfaced as a slider in the control bar.
    pub(crate) volume: f32,

    // ── debug dashboard ──
    pub(crate) show_debug: bool,
    pub(crate) decode_times: VecDeque<f64>,
    pub(crate) last_decode_ms: f64,

    // ── playback options ──
    pub(crate) speed_multiplier: f64,
    pub(crate) loop_enabled: bool,

    // ── new toggles ──
    /// `O` — small overlay panel anchored top-right of the video
    /// quad showing frame number, resolution, codec, decode time,
    /// audio state. Independent of the F1 Debug Dashboard.
    pub(crate) osd_visible: bool,
    /// `B` — split the video quad vertically; left = current,
    /// right = previous (when available). Divider is a 2-px line.
    pub(crate) ab_compare: bool,
    /// `T` — cycles Dark / Light. Applied via `ctx.set_visuals`.
    pub(crate) theme_mode: ThemeMode,
    /// `P` — opens the in-app save panel; path is editable.
    pub(crate) save_panel_open: bool,
    pub(crate) save_filename: String,

    // ── stats-for-nerds overlay ──
    /// `Ctrl+D` — toggle the YouTube-style buffer-history sparkline
    /// overlay (stats-for-nerds, ). Independent of the F1 debug
    /// dashboard; can be toggled on/off at any time.
    pub(crate) show_stats_for_nerds: bool,

    // ── CRT GPU overhead history (for stats-for-nerds sparkline) ──
    /// Estimated GPU overhead percentage (0–100). Captured after each
    /// frame advance/retreat/seek when `show_stats_for_nerds` is active.
    pub(crate) crt_overhead_history: VecDeque<f64>,

    // ── verbose diagnostics ──
    pub(crate) verbose: bool,

    // ── GOP double-buffer cache (current + next GOP pre-decoded) ──
    pub(crate) gop_cache: GopCache,

    // ── CRT shader post-processing ──
    /// CRT renderer (lazily created on first use via PaintCallback).
    /// Tuple stores `(requested_platform, Option<renderer>)` so the
    /// lazy init can use the correct platform even when the renderer
    /// hasn't been created yet.
    pub(crate) crt: Arc<Mutex<(CrtPlatform, Option<CrtRenderer>)>>,
    pub(crate) crt_platform: CrtPlatform,
    pub(crate) crt_details: CrtDetails,
    pub(crate) crt_destruction: CrtDestruction,
    /// Per-effect intensity fine-tuning sliders.
    pub(crate) crt_intensities: CrtIntensities,
    /// `V` — toggle the CRT settings panel.
    pub(crate) crt_settings_open: bool,
    /// Index into `crt::crt_presets()` of the currently applied preset.
    /// `None` = custom (manual tweaks since last preset was applied).
    pub(crate) crt_preset_index: Option<usize>,

    // ── error state ──
    pub(crate) error_message: Option<String>,
}

impl PlayerApp {
    pub(crate) fn new(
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
        let mut frames: Vec<zmbc_core::ContainerBlock> = Vec::new();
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
            header.audio_sample_rate,
            header.audio_channels.into(),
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
        // The decoder is sized from the first container block's
        // dimensions, not the header. In multi-resolution files the
        // header stores the maximum dimensions across all GOPs, while
        // the first GOP may be smaller (or equal). Using the header
        // here would try to decode a smaller GOP at the larger header
        // resolution and fail.
        let (first_w, first_h) = match &frames[0] {
            zmbc_core::ContainerBlock::Gop(g) => (g.gop_width, g.gop_height),
            _ => (header.width, header.height),
        };
        let mut decoder = ZmbzDecoder::new_with_pixel_format(first_w, first_h, header.pixel_format);

        // Pre-populated GOP cache (populated during first-frame decode so
        // the first advance doesn't re-decode the entire GOP).
        let mut gop_cache = GopCache::new();

        let t0 = Instant::now();
        // First frame: route through the polymorphic decoder. For a GOP,
        // only the first decoded frame is needed (every GOP opens with
        // its keyframe).
        let first_rgba = match &frames[0] {
            zmbc_core::ContainerBlock::Frame(f) => decoder
                .decode(&f.video_payload, compression)
                .map_err(|e| format!("failed to decode first frame: {e}"))?,
            zmbc_core::ContainerBlock::Gop(g) => {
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
                gop_cache.front = decoded.iter().map(|f| f.pixels.clone()).collect();
                gop_cache.front_unit = 0;
                decoded
                    .into_iter()
                    .next()
                    .ok_or_else(|| "GOP decode returned zero frames".to_string())?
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
            [first_w as usize, first_h as usize],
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

        // CRT shader renderer — lazily created on first use.
        // Tuple: (requested_platform, Option<renderer>). The platform is
        // always synced by the keyboard handler so lazy init can pick it up.
        let crt = Arc::new(Mutex::new((CrtPlatform::Off, None)));

        let mut app = Self {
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
            playback_start: Instant::now(),
            pts: Duration::ZERO,
            keyframe_indices,
            audio,
            audio_enabled: true,
            volume: 1.0,
            show_debug: false,
            decode_times,
            last_decode_ms: first_ms,
            speed_multiplier: 1.0,
            loop_enabled: true,
            show_stats_for_nerds: false,
            osd_visible: false,
            ab_compare: false,
            theme_mode: initial_theme,
            gop_cache,
            save_panel_open: false,
            save_filename,
            crt,
            crt_platform: CrtPlatform::Off,
            crt_details: CrtDetails::Low,
            crt_destruction: CrtDestruction::Low,
            crt_intensities: CrtIntensities::default(),
            crt_settings_open: false,
            crt_preset_index: None,
            crt_overhead_history: VecDeque::with_capacity(TIMING_WINDOW),
            verbose,
            error_message: None,
        };
        // record initial stats-for-nerds snapshot after first frame.
        app.gop_cache.record_snapshot();
        if let Some(ref a) = app.audio {
            a.record_snapshot();
        }
        app.kick_background_decode(1);
        Ok(app)
    }

    pub(crate) fn frame_interval(&self) -> Duration {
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

    pub(crate) fn advance(&mut self, ctx: &egui::Context) -> bool {
        if self.current_idx + 1 >= self.frame_count {
            return false;
        }

        let t0 = Instant::now();
        let target = self.current_idx + 1;
        let (unit_idx, offset) = self.frame_for_idx(target);
        let block = &self.frames[unit_idx];
        let frame_rgba = match block {
            zmbc_core::ContainerBlock::Frame(f) => {
                match self.decoder.decode(&f.video_payload, self.compression) {
                    Ok(df) => df.pixels,
                    Err(e) => {
                        self.error_message = Some(e.to_string());
                        return false;
                    }
                }
            }
            zmbc_core::ContainerBlock::Gop(g) => {
                // Read per-GOP dimensions — fall back to header values
                // for backward compat (gop_par == 0xFF means inherit).
                let gop_w = g.gop_width;
                let gop_h = g.gop_height;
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
                let cache_miss =
                    unit_idx != self.gop_cache.front_unit || self.gop_cache.front.is_empty();
                if cache_miss {
                    self.gop_cache.misses += 1;

                    // Poll any completed background decode so the back
                    // buffer is ready before we check for a swap.
                    self.poll_background_decode();

                    // Double-buffer: try swapping the back buffer (pre-decoded
                    // next GOP) into the front. If the back buffer is ready
                    // for this unit, we avoid blocking inline decode entirely.
                    if self.gop_cache.back_unit == unit_idx && !self.gop_cache.back.is_empty() {
                        // Swap front ↔ back atomically.
                        self.gop_cache.front = std::mem::take(&mut self.gop_cache.back);
                        self.gop_cache.front_unit = unit_idx;
                        self.gop_cache.back_unit = usize::MAX;
                        if self.verbose {
                            eprintln!(
                                "[video] GOP double-buffer swap: unit={unit_idx} K={} target={target}",
                                gop_frame_count
                            );
                        }
                    } else {
                        // Back buffer not ready — inline decode (only for
                        // the very first GOP or if the background thread
                        // hasn't finished yet).
                        self.decoder =
                            ZmbzDecoder::new_with_pixel_format(gop_w, gop_h, self.pixel_format);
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
                        self.gop_cache.front = frames.into_iter().map(|f| f.pixels).collect();
                        self.gop_cache.front_unit = unit_idx;
                        if self.verbose {
                            eprintln!(
                                "[video] GOP cache inline decode: unit={unit_idx} K={} target={target} decode={decode_ms:.2}ms cache_size={}",
                                gop_frame_count,
                                self.gop_cache.front.len()
                            );
                        }
                    }
                    // Kick background decode for the next GOP so it's
                    // ready in the back buffer before the next boundary.
                    self.kick_background_decode(unit_idx + 1);
                } else {
                    self.gop_cache.hits += 1;
                    if self.verbose {
                        eprintln!(
                            "[video] GOP cache hit: unit={unit_idx} offset={offset} target={target}"
                        );
                    }
                }
                match self.gop_cache.front.get(offset) {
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
            let (w, h) = match &self.frames[self.frame_for_idx(self.current_idx).0] {
                zmbc_core::ContainerBlock::Gop(g) => (g.gop_width as usize, g.gop_height as usize),
                _ => (self.width as usize, self.height as usize),
            };
            let prev_img = ColorImage::from_rgba_unmultiplied([w, h], prev);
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
        // Reset timing to "now" instead of accumulating interval offsets.
        // Accumulation causes drift when a frame decode (e.g. GOP boundary
        // and audio/video desync.
        self.last_decode_ms = ms;
        self.record_decode_time(ms);
        // record stats-for-nerds snapshots after each frame advance.
        self.gop_cache.record_snapshot();
        if let Some(ref audio) = self.audio {
            audio.record_snapshot();
        }
        self.record_crt_overhead();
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
    pub(crate) fn frame_for_idx(&self, target: u64) -> (usize, usize) {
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

    /// Spawn a background thread to decode the GOP block at `next_unit`
    /// into the back buffer. Delegates to `GopCache::kick_decode`.
    /// Per-GOP dimensions are read from the GopBlock; falls back to
    /// header dimensions for Frame blocks (which are decoded inline).
    pub(crate) fn kick_background_decode(&mut self, next_unit: usize) {
        let (gop_w, gop_h) = match self.frames.get(next_unit) {
            Some(zmbc_core::ContainerBlock::Gop(g)) => (g.gop_width, g.gop_height),
            _ => (self.width, self.height),
        };
        self.gop_cache.kick_decode(
            next_unit,
            &self.frames,
            gop_w,
            gop_h,
            self.pixel_format,
            self.compression,
        );
    }

    /// Check if the background decode has completed and move its result
    /// into the back buffer. Delegates to `GopCache::poll_background_decode`.
    pub(crate) fn poll_background_decode(&mut self) {
        self.gop_cache.poll_background_decode();
    }

    /// Invalidate both front and back GOP caches and cancel any in-flight
    /// background decode. Delegates to `GopCache::invalidate`.
    pub(crate) fn invalidate_gop_cache(&mut self) {
        self.gop_cache.invalidate();
    }

    pub(crate) fn retreat(&mut self, ctx: &egui::Context) {
        if self.current_idx == 0 {
            return;
        }
        // Invalidate GOP double-buffer — we're going backwards and need to
        // re-decode from the nearest keyframe.
        self.invalidate_gop_cache();

        let target = self.current_idx - 1;
        // Find the cumulative-frame index of the nearest prior keyframe,
        // rebuild decoder from that GOP start, decode forward to target.
        let kf_cum = self
            .keyframe_indices
            .iter()
            .rfind(|&&kf| kf <= target)
            .copied()
            .unwrap_or(0);
        // Read per-GOP dimensions from the keyframe's block so the
        // decoder is created with the correct resolution for this GOP
        // (in v1 all GOPs share the same dimensions as the header, but
        // the wire format stores them per-GOP for future multi-res files).
        let (kf_w, kf_h) = {
            let (kf_unit, _) = self.frame_for_idx(kf_cum);
            match &self.frames[kf_unit] {
                zmbc_core::ContainerBlock::Gop(g) => (g.gop_width, g.gop_height),
                _ => (self.width, self.height),
            }
        };
        self.decoder = ZmbzDecoder::new_with_pixel_format(kf_w, kf_h, self.pixel_format);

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
                zmbc_core::ContainerBlock::Frame(f) => {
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
                zmbc_core::ContainerBlock::Gop(g) => {
                    let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                    let dec = decompress(
                        &g.video.gop_video_payload,
                        compression,
                        g.video.gop_video_uncompressed as usize,
                    );
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    match dec {
                        Ok(data) => {
                            let mut stream = GopStreamDecoder::new(
                                &mut self.decoder,
                                &data,
                                g.video.keyframe_decompressed,
                                n_minus_one,
                            );
                            // Stream to the slot at `target`; decoder state
                            // is advanced in-place, no full-Vec allocation.
                            let slot = (target - current_cum) as usize;
                            let mut idx = 0usize;
                            let mut found = false;
                            loop {
                                match stream.try_next() {
                                    Ok(Some(df)) => {
                                        if idx == slot {
                                            self.current_rgba = df.pixels;
                                            final_ms = ms;
                                            found = true;
                                            break;
                                        }
                                        idx += 1;
                                    }
                                    Ok(None) => break,
                                    Err(e) => {
                                        self.error_message = Some(format!(
                                            "decode error during retreat at GOP frame {current_cum}: {e}"
                                        ));
                                        return;
                                    }
                                }
                            }
                            if !found {
                                self.error_message = Some(format!(
                                    "GOP at frame {current_cum}: offset {slot} out of range (K={})",
                                    g.frame_count
                                ));
                                return;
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
        self.playback_start = Instant::now();
        self.pts = Duration::ZERO;
        self.last_decode_ms = final_ms;
        self.record_decode_time(final_ms);
        // record stats-for-nerds snapshots after retreat.
        self.gop_cache.record_snapshot();
        if let Some(ref audio) = self.audio {
            audio.record_snapshot();
        }
        self.record_crt_overhead();
        // Only clear audio when paused — consistent with seek_to().
        if !self.playing {
            if let Some(ref audio) = self.audio {
                audio.clear();
            }
        }
        self.push_current_audio();
        self.upload(ctx);
    }

    pub(crate) fn push_current_audio(&self) {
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
            audio.push_frame(self.current_idx, self.speed_multiplier);
        }
    }

    pub(crate) fn seek_to(&mut self, target: u64, ctx: &egui::Context) {
        if target >= self.frame_count || target == self.current_idx {
            return;
        }
        // Invalidate GOP double-buffer — we're seeking to arbitrary frame.
        self.invalidate_gop_cache();

        // Same nearest-keyframe round-trip as retreat() — rebuild
        // decoder from the keyframe unit and decode forward to target.
        let kf_cum = self
            .keyframe_indices
            .iter()
            .rfind(|&&kf| kf <= target)
            .copied()
            .unwrap_or(0);
        // Per-GOP dimensions from the keyframe's block (v1: all GOPs
        // share header dimensions; stored per-GOP for future multi-res).
        let (kf_w, kf_h) = {
            let (kf_unit, _) = self.frame_for_idx(kf_cum);
            match &self.frames[kf_unit] {
                zmbc_core::ContainerBlock::Gop(g) => (g.gop_width, g.gop_height),
                _ => (self.width, self.height),
            }
        };
        self.decoder = ZmbzDecoder::new_with_pixel_format(kf_w, kf_h, self.pixel_format);
        let compression = self.compression;

        let mut current_cum: u64 = kf_cum;
        let mut final_ms = 0.0;
        while current_cum <= target {
            let (unit_idx, _off) = self.frame_for_idx(current_cum);
            let block = &self.frames[unit_idx];
            let block_count = block.frame_count() as u64;
            let t0 = Instant::now();
            match block {
                zmbc_core::ContainerBlock::Frame(f) => {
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
                zmbc_core::ContainerBlock::Gop(g) => {
                    let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                    let dec = decompress(
                        &g.video.gop_video_payload,
                        self.compression,
                        g.video.gop_video_uncompressed as usize,
                    );
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    match dec {
                        Ok(data) => {
                            let mut stream = GopStreamDecoder::new(
                                &mut self.decoder,
                                &data,
                                g.video.keyframe_decompressed,
                                n_minus_one,
                            );
                            let slot = (target - current_cum) as usize;
                            let mut idx = 0usize;
                            let mut found = false;
                            loop {
                                match stream.try_next() {
                                    Ok(Some(df)) => {
                                        if idx == slot {
                                            self.current_rgba = df.pixels;
                                            final_ms = ms;
                                            found = true;
                                            break;
                                        }
                                        idx += 1;
                                    }
                                    Ok(None) => break,
                                    Err(e) => {
                                        self.error_message = Some(format!(
                                            "decode error during seek at GOP frame {current_cum}: {e}"
                                        ));
                                        return;
                                    }
                                }
                            }
                            if !found {
                                self.error_message = Some(format!(
                                    "GOP at frame {current_cum}: offset {slot} out of range (K={})",
                                    g.frame_count
                                ));
                                return;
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
        self.playback_start = Instant::now();
        self.pts = Duration::ZERO;
        self.last_decode_ms = final_ms;
        self.record_decode_time(final_ms);
        // record stats-for-nerds snapshots after seek.
        self.gop_cache.record_snapshot();
        if let Some(ref audio) = self.audio {
            audio.record_snapshot();
        }
        self.record_crt_overhead();
        // Always clear the audio ring buffer on seek — stale
        // samples from the previous position would play at the
        // wrong time, especially when seeking while playing.
        if let Some(ref audio) = self.audio {
            audio.clear();
        }
        self.push_current_audio();
        self.upload(ctx);
    }

    /// Adjust the output volume by `delta` (clamped to [0.0, 1.0]).
    /// Auto-enables audio so the change is audible — `M` remains the
    /// explicit mute toggle, separate from "raise from silence"
    /// semantics. Touches both `self.volume` (drives the slider + OSD
    /// readout) and the cpal-callback's lock-free `AtomicU32`.
    pub(crate) fn adjust_volume(&mut self, delta: f32) {
        self.volume = (self.volume + delta).clamp(0.0, 1.0);
        self.audio_enabled = true;
        if let Some(ref audio) = self.audio {
            audio.set_volume(self.volume);
        }
    }

    /// Step ±`n` frames. `n > 0` = forward, `n < 0` = backward. Bails
    /// at the stream boundaries without error. Pauses auto-playback
    /// since stepping is a manual interaction.
    pub(crate) fn step_n(&mut self, n: i64, ctx: &egui::Context) {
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

    pub(crate) fn record_decode_time(&mut self, ms: f64) {
        self.decode_times.push_back(ms);
        if self.decode_times.len() > TIMING_WINDOW {
            self.decode_times.pop_front();
        }
    }

    /// Record an estimated CRT GPU overhead snapshot for the
    /// stats-for-nerds sparkline. Estimate based on details level:
    /// 0% (off), 5% (low), 10% (medium), 15% (high).
    pub(crate) fn record_crt_overhead(&mut self) {
        let overhead = if self.crt_platform == CrtPlatform::Off {
            0.0
        } else {
            // Rough estimate: 5% per details tier, acknowledging that
            // most effects are gateable per-slider.
            match self.crt_details {
                CrtDetails::Low => 5.0,
                CrtDetails::Medium => 10.0,
                CrtDetails::High => 15.0,
            }
        };
        self.crt_overhead_history.push_back(overhead);
        if self.crt_overhead_history.len() > TIMING_WINDOW {
            self.crt_overhead_history.pop_front();
        }
    }

    /// Print a verbose summary of GOP cache performance. Delegates to
    /// `GopCache::log_stats`.
    pub(crate) fn log_gop_cache_stats(&self) {
        self.gop_cache.log_stats(self.verbose);
    }

    pub(crate) fn upload(&mut self, ctx: &egui::Context) {
        // Use the current frame's GOP dimensions for the texture so the
        // upload matches the actual frame buffer size (in v1 all GOPs
        // share header dimensions; stored per-GOP for future multi-res).
        let (upload_w, upload_h) = {
            let (unit_idx, _) = self.frame_for_idx(self.current_idx);
            match &self.frames[unit_idx] {
                zmbc_core::ContainerBlock::Gop(g) => (g.gop_width as usize, g.gop_height as usize),
                _ => (self.width as usize, self.height as usize),
            }
        };
        let img = ColorImage::from_rgba_unmultiplied([upload_w, upload_h], &self.current_rgba);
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

    /// Loop-wrap playback back to frame 0. Resets state, invalidates
    /// the GOP cache, re-creates the decoder with the first unit's
    /// dimensions, and decodes the first frame. Extracted from
    /// `update()` so the loop-wrap path can be unit-tested without
    /// constructing a full `eframe::Frame`.
    pub(crate) fn loop_wrap(&mut self, ctx: &egui::Context) {
        self.current_idx = 0;
        // After a loop-wrap, drop the "previous" —
        // it referred to the tail of the prior pass.
        self.previous_rgba = None;
        self.previous_texture = None;
        // Invalidate GOP double-buffer — restarting from frame 0.
        self.log_gop_cache_stats();
        self.invalidate_gop_cache();
        let compression = self.compression;
        // Read per-GOP dimensions from the first unit's GopBlock
        // (or fall back to header dimensions for Frame blocks).
        let (fw, fh) = match &self.frames[0] {
            zmbc_core::ContainerBlock::Gop(g) => (g.gop_width, g.gop_height),
            _ => (self.width, self.height),
        };
        self.decoder = ZmbzDecoder::new_with_pixel_format(fw, fh, self.pixel_format);
        let t0 = Instant::now();
        // Dispatch correctly for GOP vs Frame (the polymorphic
        // video_payload() + single-frame decode() path doesn't
        // work for GOP blocks — it would feed the entire GOP's
        // compressed stream to decode(), hitting the §3.2 bomb
        // cap or producing garbled pixels).
        let frame = match &self.frames[0] {
            zmbc_core::ContainerBlock::Frame(f) => self
                .decoder
                .decode(&f.video_payload, compression)
                .map_err(|e| format!("decode error on loop: {e}")),
            zmbc_core::ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let frames = self.decoder.decode_gop_atomic(
                    &g.video.gop_video_payload,
                    compression,
                    g.video.gop_video_uncompressed,
                    g.video.keyframe_decompressed,
                    n_minus_one,
                );
                // Cache the decoded frames for subsequent advances.
                if let Ok(f) = &frames {
                    let rgbs: Vec<Vec<u8>> = f.iter().map(|df| df.pixels.clone()).collect();
                    self.gop_cache.front = rgbs;
                    self.gop_cache.front_unit = 0;
                }
                frames
                    .map_err(|e| format!("decode error on loop: {e}"))
                    .and_then(|f| {
                        f.into_iter()
                            .next()
                            .ok_or_else(|| "GOP decode returned zero frames".to_string())
                    })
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
        self.playback_start = Instant::now();
        self.pts = Duration::ZERO;
        self.last_decode_ms = ms;
        self.record_decode_time(ms);
        // record stats-for-nerds snapshots on loop wrap.
        self.gop_cache.record_snapshot();
        if let Some(ref audio) = self.audio {
            audio.record_snapshot();
        }
        self.record_crt_overhead();
        if self.audio_enabled {
            if let Some(ref audio) = self.audio {
                audio.clear();
                audio.push_frame(0, 1.0);
            }
        }
        self.upload(ctx);
    }
}

// ── egui integration ───────────────────────────────────────────────────────

impl eframe::App for PlayerApp {
    fn on_exit(&mut self) {
        // CRT GL resources are freed automatically when the context is destroyed.
    }

    fn ui(&mut self, window_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // eframe 0.35 `App::ui(&mut self, ui: &mut Ui, _frame: &mut Frame)`
        // replaces `App::update(ctx, frame)` (see `eframe::App` doc
        // comment for the trait method signature). `window_ui` is renamed
        // to avoid shadowing the `|ui|` closure param in
        // `CentralPanel::default().show(window_ui, |ui| ...)` below; `ctx` is
        // a cheap `&Context` borrow of a clone so the body (which expects
        // `&Context` arg types throughout) compiles unchanged.
        let ctx = &window_ui.ctx().clone();
        // ctx is a reborrowed &Context over an owned clone — do NOT replace with window_ui.ctx() (different borrow split below).
        // ── keyboard ──
        ctx.input(|i| {
            // Mutually-exclusive modifiers handled per key. Holding
            // Shift makes ←/→ step ±PAGE_STEP instead of ±1;
            // Ctrl+↑/↓ adjusts the output volume by ±10%.
            let shift = i.modifiers.shift;
            let ctrl = i.modifiers.ctrl;

            // ── Volume keyboard shortcuts (Ctrl+↑ / Ctrl+↓ → ±10%) ──
            // Runs BEFORE F1/F/M/etc to avoid collision with whatever
            // an ArrowUp/Down handler decides to do in future. Vol
            // deltas accumulate into the existing `self.volume` field;
            // 11 keystrokes cover 0% → 100%. We auto-enable audio so
            // the user hears the change — `M` remains the explicit
            // mute toggle, separate from "raise from silence".
            if ctrl && i.key_pressed(egui::Key::ArrowUp) {
                self.adjust_volume(0.10);
            }
            if ctrl && i.key_pressed(egui::Key::ArrowDown) {
                self.adjust_volume(-0.10);
            }

            if i.key_pressed(egui::Key::F1) {
                self.show_debug = !self.show_debug;
            }
            if i.key_pressed(egui::Key::F11) || i.key_pressed(egui::Key::F) {
                let fs = ctx.input(|inp| inp.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
            }
            if i.key_pressed(egui::Key::Space) {
                self.playing = !self.playing;
                self.playback_start = Instant::now();
                self.pts = Duration::ZERO;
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
                self.playback_start = Instant::now();
                self.pts = Duration::ZERO;
                if let Some(ref audio) = self.audio {
                    audio.clear();
                }
            }
            if i.key_pressed(egui::Key::Num2) {
                self.speed_multiplier = 1.0;
                self.playback_start = Instant::now();
                self.pts = Duration::ZERO;
                if let Some(ref audio) = self.audio {
                    audio.clear();
                }
            }
            if i.key_pressed(egui::Key::Num3) {
                self.speed_multiplier = 2.0;
                self.playback_start = Instant::now();
                self.pts = Duration::ZERO;
                if let Some(ref audio) = self.audio {
                    audio.clear();
                }
            }
            if i.key_pressed(egui::Key::Num4) {
                self.speed_multiplier = 4.0;
                self.playback_start = Instant::now();
                self.pts = Duration::ZERO;
                if let Some(ref audio) = self.audio {
                    audio.clear();
                }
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
            if ctrl && i.key_pressed(egui::Key::D) {
                self.show_stats_for_nerds = !self.show_stats_for_nerds;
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

            // ── CRT shader shortcuts ──
            if i.key_pressed(egui::Key::C) {
                self.crt_platform = self.crt_platform.cycle();
                self.crt_preset_index = None; // manual change → custom
                if let Ok(mut guard) = self.crt.lock() {
                    guard.0 = self.crt_platform; // Always sync requested platform
                    if let Some(ref mut crt) = guard.1 {
                        crt.platform = self.crt_platform;
                        // Sync any custom intensities set via the
                        // settings panel while CRT was off.
                        crt.intensities = self.crt_intensities;
                    }
                }
            }
            if self.crt_platform != CrtPlatform::Off && i.key_pressed(egui::Key::X) {
                self.crt_details = self.crt_details.cycle();
                self.crt_preset_index = None; // manual change → custom
                if let Ok(mut guard) = self.crt.lock() {
                    if let Some(ref mut crt) = guard.1 {
                        crt.details = self.crt_details;
                    }
                }
            }
            if self.crt_platform != CrtPlatform::Off && i.key_pressed(egui::Key::Z) {
                self.crt_destruction = self.crt_destruction.cycle();
                self.crt_preset_index = None; // manual change → custom
                if let Ok(mut guard) = self.crt.lock() {
                    if let Some(ref mut crt) = guard.1 {
                        crt.destruction = self.crt_destruction;
                    }
                }
            }
            // V — toggle CRT intensity settings panel
            if i.key_pressed(egui::Key::V) {
                self.crt_settings_open = !self.crt_settings_open;
            }
        });

        // ── auto-playback ──
        if self.playing {
            let interval = self.frame_interval();

            while self.playing && self.playback_start.elapsed() >= self.pts {
                if self.advance(ctx) {
                    self.pts += interval;
                } else {
                    if self.loop_enabled {
                        self.loop_wrap(ctx);
                    } else {
                        self.playing = false;
                    }
                    break;
                }
            }

            let next_due = self
                .playback_start
                .checked_add(self.pts)
                .unwrap_or(Instant::now());
            let remaining = next_due
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            ctx.request_repaint_after(remaining);
        }

        // ── overlays ──
        if self.show_debug {
            self.render_debug(ctx);
        }
        if self.osd_visible {
            self.render_osd(ctx);
        }
        if self.show_stats_for_nerds {
            self.render_stats_for_nerds(ctx);
        }
        if self.save_panel_open {
            self.render_save_panel(ctx);
        }
        if self.crt_settings_open {
            self.render_crt_settings(ctx);
        }

        // ── main UI ──
        egui::CentralPanel::default().show(window_ui, |ui| {
            // ── video quad (optionally split A/B) ──
            match (self.ab_compare, self.texture.as_ref(), self.previous_texture.as_ref()) {
                (true, Some(cur), Some(prev)) => {
                    let available = ui.available_size_before_wrap();
                    let total_w = available.x;
                    let total_h = available.y - 32.0 - 44.0; // reserve status + scrub rows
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
                        let total_h = available.y - 32.0 - 44.0 - reserve_h;
                        let scale = (available.x / self.width as f32)
                            .min(total_h / self.height as f32)
                            .floor()
                            .max(1.0);
                        let w = self.width as f32 * scale;
                        let h = self.height as f32 * scale;
                        ui.vertical_centered(|ui| {
                            ui.add_space(((total_h - h) / 2.0).max(0.0));
                            let resp = ui.image(egui::ImageSource::Texture(
                                egui::load::SizedTexture::new(tex.id(), egui::vec2(w, h)),
                            ));
                            // CRT shader overlay — only when active
                            if self.crt_platform != CrtPlatform::Off {
                                if let Some(callback) =
                                    crate::crt::build_crt_callback(
                                        resp.rect,
                                        &self.crt,
                                        tex.id(),
                                    )
                                {
                                    ui.painter().add(egui::Shape::Callback(callback));
                                }
                            }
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
                    ui.add_sized([ui.available_width() - 80.0, 40.0], slider)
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
                    self.playback_start = Instant::now();
                    self.pts = Duration::ZERO;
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
                // Audio button: 3-state icon (🔇 muted / 🔈 on-but-silent /
                // 🔊 normal). The middle state uses a dim grey to visually
                // telegraph "audio is enabled, output is at 0%". Muting is
                // still toggled, but the icon maps to the player's full
                // audio_enabled × self.volume truth table rather than just
                // the mute flag.
                let audio_icon_text = if !self.audio_enabled {
                    egui::RichText::new("🔇")
                } else if self.volume == 0.0 {
                    egui::RichText::new("🔈").color(Color32::from_rgb(120, 120, 130))
                } else {
                    egui::RichText::new("🔊")
                };
                if ui.button(audio_icon_text).clicked() {
                    self.audio_enabled = !self.audio_enabled;
                    if !self.audio_enabled {
                        if let Some(ref audio) = self.audio {
                            audio.clear();
                        }
                    }
                }
                if self.audio.is_some() {
                    let mut vol = self.volume;
                    let pct = (vol * 100.0).round() as u8;
                    let slider = egui::Slider::new(&mut vol, 0.0..=1.0)
                        .text(format!("Vol {pct}%"))
                        .trailing_fill(true);
                    if ui.add_sized([96.0, 20.0], slider).changed() {
                        self.volume = vol;
                        if let Some(ref audio) = self.audio {
                            audio.set_volume(vol);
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
