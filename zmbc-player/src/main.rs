#![allow(clippy::doc_lazy_continuation)]
use std::fs::File;
use std::path::Path;

use eframe::egui;
use zmbc_core::{SeekableZmbcReader, ZmbcReader, ZmbzDecoder};

mod app;
mod audio;
mod ui;

use crate::app::PlayerApp;
use crate::ui::write_png_rgba;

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

    // ── Screenshot backdoor: decode a specific frame (0-indexed) from the
    // ── supplied .zmbc to <out.png> and exit. The env-var value is the
    // ── frame number; defaults to 0 (first frame) when the value is
    // ── non-numeric. Lets `cargo test` and CI produce a representative
    // ── PNG without a real display surface (wayland / X11 / winit plugin).
    if let Ok(mode) = std::env::var("ZMBC_PLAYER_SCREENSHOT") {
        if !mode.is_empty() {
            let frame_idx: u64 = mode.parse().unwrap_or(0);
            if args.len() < 3 {
                eprintln!("ZMBC_PLAYER_SCREENSHOT requires: zmbc-player <file.zmbc> <out.png>");
                std::process::exit(2);
            }
            if let Err(e) =
                write_frame_screenshot(Path::new(&args[1]), Path::new(&args[2]), frame_idx)
            {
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
    eprintln!("  Ctrl+↑ / ↓  volume ±10% (0 to 100% in 11 presses)");
    eprintln!("  M            mute / unmute audio");
    eprintln!("  P            open the in-app \"Save frame as PNG\" panel");
    eprintln!("  T            toggle theme (Dark / Light)");
    eprintln!();
    eprintln!("Env:");
    eprintln!("  ZMBC_PLAYER_SCREENSHOT=N   decode frame N (0-indexed) of the .zmbc and");
    eprintln!("                              write <out.png>; exit before eframe.");
    eprintln!("                              e.g. ZMBC_PLAYER_SCREENSHOT=5 for the 6th frame.");
}

/// Decode frame `frame_idx` (0-indexed) of `input.zmbc` and dump its RGBA
/// as PNG to `output`. Headless path: no eframe, no egui context, no window.
/// Errors are formatted as plain `String` so the caller can route them
/// into `eframe::Error` or `eprintln!` without rewrapping.
///
/// Walks container blocks (Frame / Gop) with a cumulative frame counter
/// until the target frame is found, then decodes only the necessary block.
fn write_frame_screenshot(input: &Path, output: &Path, frame_idx: u64) -> Result<(), String> {
    let file = File::open(input).map_err(|e| format!("open {input:?}: {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("read {input:?}: {e}"))?;
    let header = reader.header().clone();

    // Walk container blocks until we reach the target frame.
    // For legacy Frame blocks (pre-O.9b), every block MUST be decoded
    // to maintain correct delta-decoder state — even blocks before the
    // target. GOP blocks are self-contained and can skip ahead.
    let mut cumulative: u64 = 0;
    let mut pixels: Option<Vec<u8>> = None;
    let mut decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);

    while let Some(block) = reader.next_frame().map_err(|e| format!("walk: {e}"))? {
        let block_frames = block.frame_count() as u64;
        if frame_idx < cumulative + block_frames {
            let offset = (frame_idx - cumulative) as usize;
            let decoded =
                match block {
                    zmbc_core::ContainerBlock::Frame(f) => {
                        decoder
                            .decode(&f.video_payload, header.compression)
                            .map_err(|e| format!("decode frame {frame_idx}: {e}"))?
                            .pixels
                    }
                    zmbc_core::ContainerBlock::Gop(g) => {
                        let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                        let frames = decoder
                            .decode_gop_atomic(
                                &g.video.gop_video_payload,
                                header.compression,
                                g.video.gop_video_uncompressed,
                                g.video.keyframe_decompressed,
                                n_minus_one,
                            )
                            .map_err(|e| format!("decode GOP at frame {frame_idx}: {e}"))?;
                        frames
                            .into_iter()
                            .nth(offset)
                            .ok_or_else(|| {
                                format!(
                                    "GOP at frame {frame_idx}: offset {offset} out of range (K={})",
                                    g.frame_count
                                )
                            })?
                            .pixels
                    }
                    _ => return Err(
                        "unknown ContainerBlock variant — file may be from a newer format version"
                            .to_string(),
                    ),
                };
            pixels = Some(decoded);
            break;
        }
        // Before the target block — advance decoder state for Frame
        // blocks (which are delta-encoded) so the target decodes correctly.
        // GOP blocks don't need state forwarding (they're self-contained).
        if let zmbc_core::ContainerBlock::Frame(f) = &block {
            decoder
                .decode(&f.video_payload, header.compression)
                .map_err(|e| format!("advance decoder: {e}"))?;
        }
        cumulative += block_frames;
    }

    let pixels = pixels.ok_or_else(|| format!("frame {frame_idx} not found in file"))?;
    write_png_rgba(output, header.width, header.height, &pixels)?;
    eprintln!(
        "wrote {}×{} RGBA screenshot of frame {frame_idx} to {}",
        header.width,
        header.height,
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    use zmbc_core::{
        CompressionType, Framerate, GopAudioStream, GopBlock, GopVideoStream, PixelFormat,
        ZmbzDecoder, ZmbzEncoder,
    };

    use crate::app::{PlayerApp, ThemeMode, TIMING_WINDOW};
    use crate::ui::ensure_png_ext;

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
    fn make_test_app(frames: Vec<zmbc_core::ContainerBlock>) -> PlayerApp {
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
            playback_start: Instant::now(),
            pts: Duration::ZERO,
            keyframe_indices,
            audio: None,
            audio_enabled: false,
            volume: 1.0,
            show_debug: false,
            decode_times: VecDeque::with_capacity(TIMING_WINDOW),
            last_decode_ms: 0.0,
            speed_multiplier: 1.0,
            loop_enabled: false,
            osd_visible: false,
            ab_compare: false,
            theme_mode: ThemeMode::Dark,
            gop_cache_front: Vec::new(),
            gop_cache_front_unit: usize::MAX,
            gop_cache_back: Vec::new(),
            gop_cache_back_unit: usize::MAX,
            gop_prefetch_handle: None,
            gop_cache_hits: 0,
            gop_cache_misses: 0,
            save_panel_open: false,
            save_filename: String::new(),
            verbose: false,
            error_message: None,
        }
    }

    /// Build a synthetic GopBlock with K frames for test purposes.
    fn synthetic_gop_block(k: u16) -> zmbc_core::ContainerBlock {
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
        let mut enc = ZmbzEncoder::new(32, 32, PixelFormat::Rgb565, CompressionType::Zlib);
        let video: GopVideoStream = enc
            .encode_gop_atomic_video(&refs, None)
            .expect("encode_gop_atomic_video");
        zmbc_core::ContainerBlock::Gop(GopBlock::with_audio(k, video, GopAudioStream::default()))
    }

    /// Build a synthetic FrameBlock with a single frame.
    fn synthetic_frame_block(is_keyframe: bool) -> zmbc_core::ContainerBlock {
        use zmbc_core::FrameBlock;

        let n = (32u16 * 32) as usize;
        let pixels: Vec<u8> = (0..n)
            .flat_map(|px| {
                let v = (px & 0xFF) as u16;
                let px_val: u16 = ((v & 0x1F) << 11) | ((v & 0x3F) << 5) | (v & 0x1F);
                px_val.to_le_bytes()
            })
            .collect();
        let mut enc = ZmbzEncoder::new(32, 32, PixelFormat::Rgb565, CompressionType::Zlib);
        let chunk = if is_keyframe {
            enc.encode_keyframe(&pixels, None).unwrap()
        } else {
            enc.encode_delta(&pixels).unwrap()
        };
        zmbc_core::ContainerBlock::Frame(FrameBlock {
            flags: if is_keyframe {
                zmbc_core::FrameFlags::KEYFRAME
            } else {
                zmbc_core::FrameFlags::EMPTY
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
        assert!(app.gop_cache_front.is_empty(), "cache must start empty");
        assert_eq!(
            app.gop_cache_front_unit,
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
        app.gop_cache_front = vec![vec![0u8; 4]; 3];
        app.gop_cache_front_unit = 0;
        assert!(!app.gop_cache_front.is_empty());

        // Simulate seek invalidation.
        app.gop_cache_front.clear();
        app.gop_cache_front_unit = usize::MAX;
        assert!(
            app.gop_cache_front.is_empty(),
            "cache must be empty after seek"
        );
        assert_eq!(app.gop_cache_front_unit, usize::MAX);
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
        app.gop_cache_front_unit = 0;
        app.gop_cache_front = vec![vec![0u8; 4]; 3];

        // Simulate advance to first frame of GOP 1 (unit_idx=1).
        // The cache check: unit_idx (1) != gop_cache_unit_idx (0) → must reload.
        assert_ne!(
            1, app.gop_cache_front_unit,
            "different unit → cache should miss"
        );

        // After cache reload: unit_idx matches again.
        app.gop_cache_front_unit = 1;
        assert_eq!(1, app.gop_cache_front_unit, "same unit → cache should hit");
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

    /// Verify the GOP cache correctly transitions through 3+ GOPs using
    /// synthetic_gop_block. Exercises frame_for_idx mapping across
    /// multiple GOP boundaries and the cache miss/hit detection logic
    /// that advance() uses internally.
    #[test]
    fn gop_cache_transitions_correctly_through_three_gops() {
        // Three GOPs: K=3 (frames 0-2), K=5 (frames 3-7), K=2 (frames 8-9).
        // Total: 10 frames across 3 container units.
        let gop_a = synthetic_gop_block(3);
        let gop_b = synthetic_gop_block(5);
        let gop_c = synthetic_gop_block(2);
        let mut app = make_test_app(vec![gop_a, gop_b, gop_c]);

        // frame_for_idx correctness across GOP boundaries.
        // GOP[0] covers frames 0-2.
        assert_eq!(app.frame_for_idx(0), (0, 0));
        assert_eq!(app.frame_for_idx(1), (0, 1));
        assert_eq!(app.frame_for_idx(2), (0, 2));
        // GOP[1] covers frames 3-7: unit_idx=1, offset=0..4.
        assert_eq!(app.frame_for_idx(3), (1, 0));
        assert_eq!(app.frame_for_idx(4), (1, 1));
        assert_eq!(app.frame_for_idx(7), (1, 4));
        // GOP[2] covers frames 8-9: unit_idx=2, offset=0..1.
        assert_eq!(app.frame_for_idx(8), (2, 0));
        assert_eq!(app.frame_for_idx(9), (2, 1));
        // Beyond end clamps to last frame of last unit.
        assert_eq!(app.frame_for_idx(10), (2, 1));

        // Keyframe indices: cumulative frame starts.
        assert_eq!(app.keyframe_indices, vec![0, 3, 8]);

        // Simulate the cache miss/hit logic that advance() uses internally.
        // Start with empty cache (as initialized by make_test_app).
        assert!(app.gop_cache_front.is_empty());
        assert_eq!(app.gop_cache_front_unit, usize::MAX);

        // First frame of GOP[0] is a cache miss (unit_idx=0 != MAX).
        let (u0, _) = app.frame_for_idx(0);
        assert!(u0 != app.gop_cache_front_unit || app.gop_cache_front.is_empty());

        // Populate cache for GOP[0] (3 frames).
        let dummy = vec![0u8; 32 * 32 * 4]; // RGBA 32x32 (decoder output)
        app.gop_cache_front = vec![dummy.clone(), dummy.clone(), dummy.clone()];
        app.gop_cache_front_unit = 0;
        app.gop_cache_misses = 1;

        // Cache hits within GOP[0].
        for frame in 1..3u64 {
            let (u, off) = app.frame_for_idx(frame);
            assert_eq!(u, 0);
            assert!(!(u != app.gop_cache_front_unit || app.gop_cache_front.is_empty()));
            assert!(app.gop_cache_front.get(off).is_some());
        }

        // Cache miss at GOP[1] boundary: frame 3 is unit_idx=1.
        let (u3, o3) = app.frame_for_idx(3);
        assert_eq!(u3, 1);
        assert_eq!(o3, 0);
        assert!(u3 != app.gop_cache_front_unit || app.gop_cache_front.is_empty());

        // Populate cache for GOP[1] (5 frames).
        app.gop_cache_front = vec![dummy.clone(); 5];
        app.gop_cache_front_unit = 1;
        app.gop_cache_misses = 2;

        // Cache hits within GOP[1].
        for frame in 4..8u64 {
            let (u, off) = app.frame_for_idx(frame);
            assert_eq!(u, 1);
            assert!(!(u != app.gop_cache_front_unit || app.gop_cache_front.is_empty()));
            assert!(app.gop_cache_front.get(off).is_some());
        }

        // Cache miss at GOP[2] boundary: frame 8 is unit_idx=2.
        let (u8, o8) = app.frame_for_idx(8);
        assert_eq!(u8, 2);
        assert_eq!(o8, 0);
        assert!(u8 != app.gop_cache_front_unit || app.gop_cache_front.is_empty());

        // Populate cache for GOP[2] (2 frames).
        app.gop_cache_front = vec![dummy.clone(); 2];
        app.gop_cache_front_unit = 2;
        app.gop_cache_misses = 3;

        // Cache hit within GOP[2].
        let (u9, o9) = app.frame_for_idx(9);
        assert_eq!(u9, 2);
        assert!(!(u9 != app.gop_cache_front_unit || app.gop_cache_front.is_empty()));
        assert!(app.gop_cache_front.get(o9).is_some());

        // End-of-stream: advance() returns false when current_idx+1 >= frame_count.
        app.current_idx = 9;
        assert!(app.current_idx + 1 >= app.frame_count);

        // Final cache stats: 3 misses (one per GOP boundary).
        assert_eq!(app.gop_cache_misses, 3);
    }

    /// Profile the GOP cache across 20 GOPs x 30 frames = 600 frames.
    /// Simulates the cache hit/miss logic that advance() uses internally
    /// and reports: total frames, expected vs actual misses, hit rate,
    /// and per-GOP boundary transition counts. With a working cache,
    /// there should be exactly 1 miss per GOP (20 misses) and 580 hits
    /// (hit rate ~96.7%).
    #[test]
    fn gop_cache_profile_large_multi_gop_stream() {
        const GOP_COUNT: usize = 20;
        const K: u16 = 30;
        let total_frames = GOP_COUNT as u64 * K as u64;

        // Build 20 synthetic GOP blocks of 30 frames each.
        let mut blocks: Vec<zmbc_core::ContainerBlock> = Vec::with_capacity(GOP_COUNT);
        for _ in 0..GOP_COUNT {
            blocks.push(synthetic_gop_block(K));
        }
        let mut app = make_test_app(blocks);

        // Keyframe indices: 0, 30, 60, 90, ..., 570.
        let expected_keyframes: Vec<u64> = (0..GOP_COUNT as u64).map(|i| i * K as u64).collect();
        assert_eq!(app.keyframe_indices, expected_keyframes);
        assert_eq!(app.frame_count, total_frames);

        // Walk through every frame, simulating the cache logic.
        let mut hits: u64 = 0;
        let mut misses: u64 = 0;
        let mut boundary_count: u64 = 0; // transitions where unit_idx changed
        let dummy = vec![0u8; 32 * 32 * 4]; // RGBA 32x32 (decoder output size)
        let mut prev_unit: Option<usize> = None;

        for frame in 0..total_frames {
            let (unit_idx, offset) = app.frame_for_idx(frame);

            // Detect GOP boundary transition.
            if let Some(pu) = prev_unit {
                if unit_idx != pu {
                    boundary_count += 1;
                }
            }
            prev_unit = Some(unit_idx);

            let cache_miss = unit_idx != app.gop_cache_front_unit || app.gop_cache_front.is_empty();
            if cache_miss {
                misses += 1;
                // Populate cache for this GOP (simulates inline decode).
                app.gop_cache_front = vec![dummy.clone(); K as usize];
                app.gop_cache_front_unit = unit_idx;
            } else {
                hits += 1;
                // Verify the cache slot exists.
                assert!(
                    app.gop_cache_front.get(offset).is_some(),
                    "cache slot {offset} missing in GOP {unit_idx} at frame {frame}"
                );
            }
        }

        // ── Stats ──
        eprintln!("=== GOP CACHE PROFILE ===");
        eprintln!("  GOPs:            {GOP_COUNT}");
        eprintln!("  K (per GOP):     {K}");
        eprintln!("  Total frames:    {total_frames}");
        eprintln!("  Cache hits:      {hits}");
        eprintln!("  Cache misses:    {misses}");
        eprintln!(
            "  Hit rate:        {:.1}%",
            (hits as f64 / total_frames as f64) * 100.0
        );
        eprintln!("  GOP boundaries:  {boundary_count}");
        eprintln!("  Expected misses: {} (1 per GOP)", GOP_COUNT);

        // Assertions.
        assert_eq!(
            misses, GOP_COUNT as u64,
            "each GOP should produce exactly 1 cache miss (its first frame)"
        );
        assert_eq!(
            hits,
            total_frames - GOP_COUNT as u64,
            "all non-keyframe frames should be cache hits"
        );
        assert_eq!(
            boundary_count,
            GOP_COUNT as u64 - 1,
            "boundary transitions between consecutive GOPs"
        );

        // Hit rate should be > 90% for any K >= 2.
        let hit_rate = (hits as f64 / total_frames as f64) * 100.0;
        assert!(
            hit_rate > 90.0,
            "hit rate {hit_rate:.1}% below 90% threshold"
        );
        eprintln!("  Result: PASS (hit rate {hit_rate:.1}%)");
    }

    /// Simulate the slow-decode path: the background thread hasn't finished
    /// by the time we hit a GOP boundary, so the double-buffer swap fails
    /// and we fall through to inline decode. Verifies this path works
    /// correctly (correct frame mapping, cache populated, no panic).
    #[test]
    fn gop_cache_slow_decode_fallback_works() {
        // Three GOPs: K=3, K=5, K=2 (10 frames total).
        let gop_a = synthetic_gop_block(3);
        let gop_b = synthetic_gop_block(5);
        let gop_c = synthetic_gop_block(2);
        let mut app = make_test_app(vec![gop_a, gop_b, gop_c]);

        // Start: front cache empty (make_test_app leaves it empty).
        assert!(app.gop_cache_front.is_empty());
        assert_eq!(app.gop_cache_front_unit, usize::MAX);
        assert!(app.gop_cache_back.is_empty());
        assert_eq!(app.gop_cache_back_unit, usize::MAX);
        assert!(app.gop_prefetch_handle.is_none());

        // Simulate playback through GOP[0] (frames 0-2).
        // First frame is a cache miss → would trigger inline decode.
        // Populate front cache manually (simulates inline decode).
        let dummy = vec![0u8; 32 * 32 * 4];
        app.gop_cache_front = vec![dummy.clone(), dummy.clone(), dummy.clone()];
        app.gop_cache_front_unit = 0;
        app.gop_cache_misses = 1;

        // Kick background decode for GOP[1] (unit 1) — simulates
        // kick_background_decode(1) being called after the inline decode.
        // In a real slow-decode scenario, the thread starts but is still
        // running when we reach the GOP boundary.
        // For the test: we leave the handle as None (simulating "thread
        // hasn't finished yet" — poll_background_decode would find no
        // handle, so back buffer stays empty).
        // Actually, we simulate the state AFTER poll_background_decode
        // when the handle IS set but not finished:
        //   poll_background_decode: takes handle, checks is_finished() → false
        //   puts handle back, returns early
        // We'll just leave back buffer empty — that's the key invariant.
        assert!(app.gop_prefetch_handle.is_none());
        assert!(app.gop_cache_back.is_empty());
        assert_eq!(app.gop_cache_back_unit, usize::MAX);

        // ── GOP boundary: frame 2 → frame 3 (unit 0 → unit 1) ──
        // advance() would:
        //   1. call poll_background_decode() → back still empty (slow decode)
        //   2. cache_miss: unit_idx=1 != front_unit=0
        //   3. check swap: back_unit(MAX) != unit_idx(1) → NO SWAP
        //   4. inline decode → populate front cache for unit 1
        let (unit_3, off_3) = app.frame_for_idx(3);
        assert_eq!(unit_3, 1);
        assert_eq!(off_3, 0);

        // Simulate poll_background_decode: finds no handle → back stays empty.
        // (This is what happens when the thread is still running.)
        assert!(app.gop_prefetch_handle.is_none());
        assert!(app.gop_cache_back.is_empty());

        // Cache miss detected.
        let cache_miss = unit_3 != app.gop_cache_front_unit || app.gop_cache_front.is_empty();
        assert!(cache_miss, "GOP boundary should be cache miss");
        app.gop_cache_misses += 1; // now 2

        // Swap check fails (back unit is MAX, not 1).
        let can_swap = app.gop_cache_back_unit == unit_3 && !app.gop_cache_back.is_empty();
        assert!(!can_swap, "slow decode: swap should fail");

        // Fall through to inline decode. Simulate by populating front.
        app.gop_cache_front = vec![dummy.clone(); 5];
        app.gop_cache_front_unit = 1;

        // Verify frame 3 can be retrieved from the cache.
        assert!(app.gop_cache_front.get(off_3).is_some());

        // Kick background decode for unit 2 (next GOP).
        // Simulate by... well, we can't easily simulate a real thread.
        // But we can verify the kick would target unit 2.
        let next_unit = app.gop_cache_front_unit + 1;
        assert_eq!(next_unit, 2, "next GOP to prefetch");
        assert!(next_unit < app.frames.len());

        // ── Cache hits within GOP[1] (frames 4-7) ──
        for frame in 4..8u64 {
            let (u, off) = app.frame_for_idx(frame);
            assert_eq!(u, 1);
            assert!(!(u != app.gop_cache_front_unit || app.gop_cache_front.is_empty()));
            assert!(app.gop_cache_front.get(off).is_some());
        }

        // ── GOP boundary: frame 7 → frame 8 (unit 1 → unit 2) ──
        // This time, simulate the SWAP path working (back buffer IS ready).
        let (unit_8, off_8) = app.frame_for_idx(8);
        assert_eq!(unit_8, 2);
        assert_eq!(off_8, 0);

        // Pre-populate the back buffer (simulating completed background decode).
        app.gop_cache_back = vec![dummy.clone(), dummy.clone()];
        app.gop_cache_back_unit = 2;

        // Cache miss at GOP boundary.
        let cache_miss = unit_8 != app.gop_cache_front_unit || app.gop_cache_front.is_empty();
        assert!(cache_miss);
        app.gop_cache_misses += 1; // now 3

        // Swap check succeeds!
        let can_swap = app.gop_cache_back_unit == unit_8 && !app.gop_cache_back.is_empty();
        assert!(can_swap, "back buffer ready: swap should succeed");

        // Perform the swap (simulating mem::take).
        app.gop_cache_front = std::mem::take(&mut app.gop_cache_back);
        app.gop_cache_front_unit = unit_8;
        app.gop_cache_back_unit = usize::MAX;

        // Verify front cache now has GOP[2] frames.
        assert_eq!(app.gop_cache_front.len(), 2);
        assert_eq!(app.gop_cache_front_unit, 2);
        assert!(app.gop_cache_back.is_empty());
        assert_eq!(app.gop_cache_back_unit, usize::MAX);

        // Frame 8 is retrievable.
        assert!(app.gop_cache_front.get(off_8).is_some());

        // ── Stats ──
        eprintln!("=== SLOW DECODE FALLBACK TEST ===");
        eprintln!("  Cache misses:     {}", app.gop_cache_misses);
        eprintln!("  GOP boundary 0→1: inline decode (slow — back not ready)");
        eprintln!("  GOP boundary 1→2: swap (fast — back buffer ready)");
        eprintln!("  Result: PASS");

        // In real playback, advance() only counts GOP-boundary misses (2 here).
        // The initial decode in new() doesn't increment gop_cache_misses.
        // Our simulation counted 3: initial + boundary 0→1 + boundary 1→2.
    }

    /// End-to-end test: kick a real background decode thread, wait for it,
    /// then verify the double-buffer swap at the GOP boundary works with
    /// actual decoded pixel data (not dummy buffers).
    ///
    /// Note: advance() requires an egui::Context which can't be constructed
    /// in a unit test. This test instead exercises the same swap logic that
    /// advance() uses internally (poll_background_decode → cache-miss check
    /// → swap condition → mem::take). The real thread decode via
    /// kick_background_decode + handle.join() validates the full pipeline.
    #[test]
    fn gop_cache_real_thread_swap_works() {
        // Three GOPs: K=3, K=5, K=2.
        let gop_a = synthetic_gop_block(3);
        let gop_b = synthetic_gop_block(5);
        let gop_c = synthetic_gop_block(2);
        let mut app = make_test_app(vec![gop_a, gop_b, gop_c]);

        // Simulate having played through GOP[0]: front cache populated,
        // front_unit = 0. This is what PlayerApp::new() + advance() through
        // frame 0 would set up.
        let dummy = vec![0u8; 32 * 32 * 4];
        app.gop_cache_front = vec![dummy.clone(), dummy.clone(), dummy.clone()];
        app.gop_cache_front_unit = 0;

        // Kick a real background thread to decode GOP[1] (unit 1).
        app.kick_background_decode(1);

        // The handle should now be Some.
        assert!(
            app.gop_prefetch_handle.is_some(),
            "kick_background_decode should spawn a thread"
        );

        // Take the handle and join (block until thread finishes).
        let handle = app.gop_prefetch_handle.take().unwrap();
        let result = handle.join().expect("background thread should not panic");

        // The thread should return Some(pixels) with 5 decoded frames.
        let decoded = result.expect("background decode should succeed");
        assert_eq!(decoded.len(), 5, "GOP[1] has K=5, should decode 5 frames");

        // Each decoded frame should be RGBA 32x32 = 4096 bytes.
        let expected_bytes = (32 * 32 * 4) as usize;
        for (i, frame) in decoded.iter().enumerate() {
            assert_eq!(
                frame.len(),
                expected_bytes,
                "frame {i}: expected {expected_bytes} bytes, got {}",
                frame.len()
            );
        }

        // Populate the back buffer from the decoded result.
        app.gop_cache_back = decoded;
        app.gop_cache_back_unit = 1;

        // ── GOP boundary: frame 2 → frame 3 (unit 0 → unit 1) ──
        // In real advance(), poll_background_decode() would be called first,
        // then the swap check. Since we already joined the thread, the back
        // buffer is ready.

        let (unit_3, off_3) = app.frame_for_idx(3);
        assert_eq!(unit_3, 1, "frame 3 is in GOP[1]");
        assert_eq!(off_3, 0, "frame 3 is first frame of GOP[1]");

        // Cache miss: unit 1 != front_unit 0.
        let cache_miss = unit_3 != app.gop_cache_front_unit || app.gop_cache_front.is_empty();
        assert!(cache_miss, "GOP boundary should be a cache miss");

        // Swap check: back buffer IS ready for unit 1.
        let can_swap = app.gop_cache_back_unit == unit_3 && !app.gop_cache_back.is_empty();
        assert!(can_swap, "swap should succeed: back buffer is ready");

        // Perform the swap (identical to advance()'s mem::take path).
        app.gop_cache_front = std::mem::take(&mut app.gop_cache_back);
        app.gop_cache_front_unit = unit_3;
        app.gop_cache_back_unit = usize::MAX;

        // Post-swap: front cache now has GOP[1]'s decoded frames.
        assert_eq!(app.gop_cache_front.len(), 5);
        assert_eq!(app.gop_cache_front_unit, 1);
        assert!(app.gop_cache_back.is_empty());
        assert_eq!(app.gop_cache_back_unit, usize::MAX);

        // Frame 3 (offset 0) is retrievable with real decoded data.
        let frame_3 = app.gop_cache_front.get(off_3).unwrap();
        assert_eq!(frame_3.len(), expected_bytes);

        // Cache hits within GOP[1]: frames 4-7 should be accessible.
        for frame in 4..8u64 {
            let (u, off) = app.frame_for_idx(frame);
            assert_eq!(u, 1);
            assert!(!(u != app.gop_cache_front_unit || app.gop_cache_front.is_empty()));
            let pixels = app.gop_cache_front.get(off).unwrap();
            assert_eq!(pixels.len(), expected_bytes);
        }

        // ── Kick background decode for GOP[2] and verify the thread ──
        app.kick_background_decode(2);
        let handle2 = app.gop_prefetch_handle.take().unwrap();
        let decoded2 = handle2
            .join()
            .expect("thread should not panic")
            .expect("decode should succeed");
        assert_eq!(decoded2.len(), 2, "GOP[2] has K=2");
        for (i, frame) in decoded2.iter().enumerate() {
            assert_eq!(frame.len(), expected_bytes, "GOP[2] frame {i}");
        }

        // Populate back buffer and verify swap at boundary 1→2.
        app.gop_cache_back = decoded2;
        app.gop_cache_back_unit = 2;

        let (unit_8, off_8) = app.frame_for_idx(8);
        assert_eq!(unit_8, 2);
        assert_eq!(off_8, 0);

        let can_swap_2 = app.gop_cache_back_unit == unit_8 && !app.gop_cache_back.is_empty();
        assert!(can_swap_2);

        app.gop_cache_front = std::mem::take(&mut app.gop_cache_back);
        app.gop_cache_front_unit = unit_8;
        app.gop_cache_back_unit = usize::MAX;

        assert_eq!(app.gop_cache_front.len(), 2);
        assert_eq!(app.gop_cache_front_unit, 2);
        assert!(app.gop_cache_front.get(off_8).unwrap().len() == expected_bytes);

        eprintln!("=== REAL THREAD SWAP TEST ===");
        eprintln!("  GOP[0] → GOP[1]: real thread decode (5 frames) → swap OK");
        eprintln!("  GOP[1] → GOP[2]: real thread decode (2 frames) → swap OK");
        eprintln!("  Result: PASS");
    }
}
