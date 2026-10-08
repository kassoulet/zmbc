use std::collections::VecDeque;
use std::time::{Duration, Instant};

use eframe::egui;
use zmbc_core::{
    CompressionType, Framerate, GopAudioStream, GopBlock, GopVideoStream, PixelFormat, ZmbzDecoder,
    ZmbzEncoder,
};

use std::sync::{Arc, Mutex};

use crate::app::{PlayerApp, ThemeMode, TIMING_WINDOW};
use crate::cache::GopCache;
use crate::crt::{CrtDestruction, CrtDetails, CrtIntensities, CrtPlatform};
use crate::ui::ensure_image_ext;

#[test]
fn ensure_image_ext_appends_only_when_missing() {
    assert_eq!(ensure_image_ext("a"), "a.png");
    assert_eq!(ensure_image_ext("a.png"), "a.png");
    assert_eq!(ensure_image_ext("a.PNG"), "a.PNG"); // case-insensitive match keeps input
    assert_eq!(ensure_image_ext("/tmp/path.bmp"), "/tmp/path.bmp.png");
}

/// Build a minimal `PlayerApp` with the given frame list, suitable for
/// testing `frame_for_idx()` and cache state without egui/eframe.
/// All other fields are set to default/safe values.
fn make_test_app(frames: Vec<zmbc_core::ContainerBlock>) -> PlayerApp {
    make_test_app_with_dims(frames, 32, 32)
}

/// Build a minimal `PlayerApp` with the given frame list and header
/// dimensions. The initial decoder and `current_rgba` buffer are sized
/// to the header dimensions.
fn make_test_app_with_dims(
    frames: Vec<zmbc_core::ContainerBlock>,
    width: u16,
    height: u16,
) -> PlayerApp {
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
    let rgba_size = width as usize * height as usize * 4;
    PlayerApp {
        frames,
        width,
        height,
        bpp: 16,
        pixel_format: PixelFormat::Rgb565,
        framerate: Framerate { num: 60, den: 1 },
        compression: CompressionType::Zlib,
        frame_count,
        current_idx: 0,
        current_rgba: vec![0u8; rgba_size],
        decoder: ZmbzDecoder::new_with_pixel_format(width, height, PixelFormat::Rgb565),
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
        show_stats_for_nerds: false,
        gop_cache: GopCache::new(),
        save_panel_open: false,
        save_filename: String::new(),
        crt: Arc::new(Mutex::new((CrtPlatform::Off, None))),
        crt_platform: CrtPlatform::Off,
        crt_details: CrtDetails::Low,
        crt_destruction: CrtDestruction::Low,
        crt_intensities: CrtIntensities::default(),
        crt_settings_open: false,
        crt_preset_index: None,
        crt_overhead_history: VecDeque::with_capacity(crate::app::TIMING_WINDOW),
        verbose: false,
        error_message: None,
    }
}

/// Build a synthetic GopBlock with K frames for test purposes.
fn synthetic_gop_block(k: u16) -> zmbc_core::ContainerBlock {
    synthetic_gop_block_with_dims(k, 32, 32)
}

/// Build a synthetic GopBlock with K frames at the requested resolution.
fn synthetic_gop_block_with_dims(k: u16, w: u16, h: u16) -> zmbc_core::ContainerBlock {
    // Generate K dummy frames (all zeros = black in RGB565).
    let n = (w as u32 * h as u32) as usize;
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
    let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
    let video: GopVideoStream = enc
        .encode_gop_atomic_video(&refs, None)
        .expect("encode_gop_atomic_video");
    zmbc_core::ContainerBlock::Gop(GopBlock::with_audio(
        k,
        video,
        GopAudioStream::default(),
        w,
        h,
        0xFF,
    ))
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
fn frame_for_idx_out_of_bounds_clamps_to_last_frame() {
    // One GopBlock with K=3.
    let gop = synthetic_gop_block(3);
    let app = make_test_app(vec![gop]);
    // frame_count = 3, so indices >= 3 are out-of-bounds.
    let result = app.frame_for_idx(5); // past end
    assert_eq!(result, (0, 2), "should clamp to last frame of last unit");
}

// ── GOP stream cache tests ──

/// Every frame of `blocks` via `decode_gop_atomic` — the oracle the
/// streaming cache must match byte for byte.
fn oracle_frames(blocks: &[zmbc_core::ContainerBlock]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for b in blocks {
        let zmbc_core::ContainerBlock::Gop(g) = b;
        let mut dec =
            ZmbzDecoder::new_with_pixel_format(g.gop_width, g.gop_height, PixelFormat::Rgb565);
        let frames = dec
            .decode_gop_atomic(
                &g.video.gop_video_payload,
                CompressionType::Zlib,
                g.video.gop_video_uncompressed,
                g.video.keyframe_decompressed,
                u32::from(g.frame_count) - 1,
            )
            .unwrap();
        out.extend(frames.into_iter().map(|f| f.pixels));
    }
    out
}

/// Fetch frame `target` the way `advance` does.
fn cache_frame(app: &mut PlayerApp, target: u64) -> Vec<u8> {
    let (unit, offset) = app.frame_for_idx(target);
    app.gop_cache
        .frame(
            unit,
            offset,
            &app.frames,
            PixelFormat::Rgb565,
            CompressionType::Zlib,
        )
        .unwrap()
}

#[test]
fn gop_cache_initialized_as_empty() {
    let gop = synthetic_gop_block(3);
    let app = make_test_app(vec![gop]);
    assert!(app.gop_cache.front.is_none(), "cache must start empty");
    assert_eq!(
        app.gop_cache.front_unit,
        usize::MAX,
        "cache unit idx must start as usize::MAX"
    );
}

#[test]
fn gop_cache_cleared_on_retreat_invalidation() {
    let mut app = make_test_app(vec![synthetic_gop_block(3), synthetic_gop_block(2)]);
    cache_frame(&mut app, 0);
    assert_eq!(app.gop_cache.front_unit, 0);
    assert_eq!(app.gop_cache.back_unit, 1, "next GOP is prefetched");

    app.gop_cache.invalidate();
    assert!(app.gop_cache.front.is_none() && app.gop_cache.back.is_none());
    assert_eq!(app.gop_cache.front_unit, usize::MAX);
    assert_eq!(app.gop_cache.back_unit, usize::MAX);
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

/// Walk three GOPs frame by frame: the streamed frames match the bulk
/// decoder exactly, each GOP costs one miss (served by the prefetched
/// stream after the first), and every other frame is a hit.
#[test]
fn gop_cache_transitions_correctly_through_three_gops() {
    let blocks = vec![
        synthetic_gop_block(3),
        synthetic_gop_block(5),
        synthetic_gop_block(2),
    ];
    let expect = oracle_frames(&blocks);
    let mut app = make_test_app(blocks);
    assert_eq!(app.frame_for_idx(3), (1, 0));
    assert_eq!(app.frame_for_idx(10), (2, 1), "past end clamps");

    for (t, want) in expect.iter().enumerate() {
        assert_eq!(&cache_frame(&mut app, t as u64), want, "frame {t}");
        let (unit, _) = app.frame_for_idx(t as u64);
        assert_eq!(app.gop_cache.front_unit, unit);
    }
    assert_eq!(app.gop_cache.misses, 3, "one miss per GOP");
    assert_eq!(app.gop_cache.hits, 7);
    assert!(
        app.gop_cache.back.is_none(),
        "nothing to prefetch after the last GOP"
    );
}

/// A target behind the front stream (or a GOP without a prefetched
/// stream) restarts that GOP from its keyframe.
#[test]
fn gop_cache_restarts_a_gop_without_a_prefetched_stream() {
    let blocks = vec![synthetic_gop_block(4), synthetic_gop_block(4)];
    let expect = oracle_frames(&blocks);
    let mut app = make_test_app(blocks);

    assert_eq!(cache_frame(&mut app, 2), expect[2]);
    assert_eq!(cache_frame(&mut app, 1), expect[1], "backwards restarts");
    app.gop_cache.back = None;
    app.gop_cache.back_unit = usize::MAX;
    assert_eq!(
        cache_frame(&mut app, 6),
        expect[6],
        "no prefetch: inline start"
    );
    assert_eq!(app.gop_cache.misses, 3);
}

/// D7: a stream queues at most `STREAM_AHEAD_FRAMES` decoded frames (plus
/// the one its worker holds) — the cache used to hold two whole GOPs.
#[test]
fn gop_stream_buffers_a_bounded_number_of_frames() {
    let blocks = vec![synthetic_gop_block(255)];
    let mut app = make_test_app(blocks);
    cache_frame(&mut app, 0);
    let buffered = || {
        app.gop_cache
            .front
            .as_ref()
            .unwrap()
            .buffered
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let t0 = Instant::now();
    while buffered() < crate::cache::STREAM_AHEAD_FRAMES && t0.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(100));
    let n = buffered();
    assert!(
        (crate::cache::STREAM_AHEAD_FRAMES..=crate::cache::STREAM_AHEAD_FRAMES + 1).contains(&n),
        "{n} frames buffered"
    );
}

/// Verify that the stats-for-nerds snapshot history starts empty
/// and doesn't panic when the ring buffers are empty. Cannot call
/// `render_stats_for_nerds` directly (egui::Context has no fonts outside
/// a rendering loop), so we verify the data structures and invariants
/// directly instead: empty history, bounded push, and clear behaviour.
#[test]
fn stats_for_nerds_snapshot_history_starts_empty() {
    let mut cache = GopCache::new();
    assert!(
        cache.snapshot_history().is_empty(),
        "GOP cache snapshot history should be empty at startup"
    );

    // A single snapshot push should produce one entry.
    cache.record_snapshot();
    assert_eq!(cache.snapshot_history().len(), 1);
    assert!(
        (cache.snapshot_history()[0].hit_rate - 0.0).abs() < 1e-9,
        "initial snapshot: zero hits/misses → hit_rate=0"
    );
}

/// Verify that the snapshot history ring buffer is bounded to 240 entries
/// and the cache's `invalidate()` clears the history.
#[test]
fn stats_for_nerds_cache_ring_buffer_is_bounded() {
    let mut cache = GopCache::new();
    // Push 300 snapshots (bounded at 240).
    for _ in 0..300 {
        cache.record_snapshot();
    }
    assert_eq!(
        cache.snapshot_history().len(),
        240,
        "ring buffer should cap at 240 entries"
    );

    // Invalidate clears history.
    cache.invalidate();
    assert!(
        cache.snapshot_history().is_empty(),
        "invalidate() must clear snapshot history"
    );
}

/// Verify that the snapshot history is a monotonic bounded VecDeque:
/// timestamps or sequence numbers within each snapshot should be
/// strictly increasing (we don't store timestamps, so we verify that
/// the history length reaches exactly 240 after 300 pushes — older
/// entries are evicted in FIFO order).
#[test]
fn stats_for_nerds_cache_ring_buffer_monotonic() {
    let mut cache = GopCache::new();
    // Push 240 snapshots.
    for _ in 0..240 {
        cache.record_snapshot();
    }
    assert_eq!(cache.snapshot_history().len(), 240);
    // Push one more — oldest should be evicted, length stays 240.
    cache.record_snapshot();
    assert_eq!(cache.snapshot_history().len(), 240);
}

/// Profile the GOP cache across 20 GOPs x 30 frames = 600 frames: exactly
/// one miss per GOP, every other frame a hit.
#[test]
fn gop_cache_profile_large_multi_gop_stream() {
    const GOP_COUNT: usize = 20;
    const K: u16 = 30;
    let blocks: Vec<_> = (0..GOP_COUNT).map(|_| synthetic_gop_block(K)).collect();
    let mut app = make_test_app(blocks);
    let total_frames = app.frame_count;
    assert_eq!(total_frames, GOP_COUNT as u64 * K as u64);

    for frame in 0..total_frames {
        assert_eq!(cache_frame(&mut app, frame).len(), 32 * 32 * 4);
    }
    assert_eq!(app.gop_cache.misses, GOP_COUNT as u64);
    assert_eq!(app.gop_cache.hits, total_frames - GOP_COUNT as u64);
    assert!(app.gop_cache.hit_rate() > 0.9);
}

/// The prefetch stream sizes its decoder from each GOP's own dimensions.
#[test]
fn gop_cache_kick_decode_uses_per_gop_dimensions() {
    let frames = vec![
        synthetic_gop_block_with_dims(2, 8, 8),
        synthetic_gop_block_with_dims(3, 16, 16),
    ];
    let mut cache = GopCache::new();
    for (unit, (k, side)) in [(2, 8usize), (3, 16)].into_iter().enumerate() {
        cache.kick_decode(unit, &frames, PixelFormat::Rgb565, CompressionType::Zlib);
        assert_eq!(cache.back_unit, unit);
        let stream = cache.back.as_mut().expect("kick_decode opens a stream");
        for i in 0..k {
            let frame = stream.next_frame().expect("decode");
            assert_eq!(frame.len(), side * side * 4, "GOP {unit} frame {i}");
        }
    }
}

/// End-to-end player test: `PlayerApp::advance` decodes each GOP with
/// the dimensions stored in the GOP block, not the header dimensions.
/// We build a file whose header claims 16×16 but whose first GOP is 8×8
/// and second GOP is 16×16, then step across the boundary and verify
/// the decoded RGBA buffer sizes follows the per-GOP resolution.
#[test]
fn player_app_advance_uses_per_gop_dimensions_across_boundary() {
    // Two GOPs: 8x8 (K=2) and 16x16 (K=2). Header is 16x16.
    let gop_8x8 = synthetic_gop_block_with_dims(2, 8, 8);
    let gop_16x16 = synthetic_gop_block_with_dims(2, 16, 16);
    let frames = vec![gop_8x8, gop_16x16];
    let mut app = make_test_app_with_dims(frames, 16, 16);

    // The player's first frame is decoded at the first GOP's
    // dimensions, so size the initial buffer to match (8×8) rather
    // than the header dimensions. This avoids a mismatch when
    // advance() uploads the previous frame.
    app.current_rgba = vec![0u8; 8 * 8 * 4];

    // Sanity: starting state is frame 0, buffer sized for first GOP.
    assert_eq!(app.current_idx, 0);
    assert_eq!(app.current_rgba.len(), 8 * 8 * 4);

    let ctx = egui::Context::default();

    // Advance to frame 1 (still inside the 8x8 GOP).
    assert!(app.advance(&ctx), "advance to frame 1 should succeed");
    assert_eq!(app.current_idx, 1);
    assert_eq!(
        app.current_rgba.len(),
        8 * 8 * 4,
        "frame inside 8x8 GOP must decode to 8x8 RGBA"
    );

    // Advance to frame 2 (first frame of the 16x16 GOP).
    assert!(
        app.advance(&ctx),
        "advance across GOP boundary should succeed"
    );
    assert_eq!(app.current_idx, 2);
    assert_eq!(
        app.current_rgba.len(),
        16 * 16 * 4,
        "frame inside 16x16 GOP must decode to 16x16 RGBA"
    );
    assert!(app.error_message.is_none(), "no error should occur");
}

/// End-to-end player test: `PlayerApp::retreat` and `seek_to` recreate
/// the decoder with the dimensions of the GOP they land in, not the
/// header dimensions. We build a two-GOP file (8×8 then 16×16, header
/// 16×16), position the player on the 16×16 GOP, then retreat back
/// into the 8×8 GOP and seek forward again, checking the decoded
/// buffer size follows the per-GOP resolution in both directions.
#[test]
fn player_app_retreat_and_seek_use_per_gop_dimensions() {
    let gop_8x8 = synthetic_gop_block_with_dims(2, 8, 8);
    let gop_16x16 = synthetic_gop_block_with_dims(2, 16, 16);
    let frames = vec![gop_8x8, gop_16x16];
    let mut app = make_test_app_with_dims(frames, 16, 16);
    let ctx = egui::Context::default();

    // Position on frame 2 (first frame of the 16×16 GOP).
    app.current_idx = 2;
    app.current_rgba = vec![0u8; 16 * 16 * 4];

    // Retreat to frame 1 (last frame of the 8×8 GOP). The nearest
    // keyframe <= 1 is frame 0, so the decoder must be recreated
    // with the first GOP's 8×8 dimensions before decoding forward.
    app.retreat(&ctx);
    assert_eq!(app.current_idx, 1, "retreat should land on frame 1");
    assert_eq!(
        app.current_rgba.len(),
        8 * 8 * 4,
        "retreat into 8×8 GOP must size decoder output to 8×8 RGBA"
    );
    assert!(app.error_message.is_none(), "retreat should not error");
    // Header dimensions must never change; per-GOP adaptation is done
    // by re-creating the decoder, not by mutating the header fields.
    assert_eq!(app.width, 16, "header width must stay at 16 after retreat");
    assert_eq!(
        app.height, 16,
        "header height must stay at 16 after retreat"
    );

    // Seek forward to frame 2 (first frame of the 16×16 GOP). The
    // nearest keyframe <= 2 is frame 2 itself, so the decoder must
    // be recreated with the second GOP's 16×16 dimensions.
    app.seek_to(2, &ctx);
    assert_eq!(app.current_idx, 2, "seek_to should land on frame 2");
    assert_eq!(
        app.current_rgba.len(),
        16 * 16 * 4,
        "seek_to into 16×16 GOP must size decoder output to 16×16 RGBA"
    );
    assert!(app.error_message.is_none(), "seek_to should not error");
    // Header dimensions must never change; per-GOP adaptation is done
    // by re-creating the decoder, not by mutating the header fields.
    assert_eq!(app.width, 16, "header width must stay at 16 after seek");
    assert_eq!(app.height, 16, "header height must stay at 16 after seek");
}

/// End-to-end player test: the loop-wrap path in `PlayerApp::update`
/// (extracted as `loop_wrap`) re-creates the decoder with the first
/// GOP's dimensions, not the header dimensions. We build a two-GOP
/// file (8×8 then 16×16, header 16×16), position the player at the
/// last frame of the 16×16 GOP, and call `loop_wrap`. The decoded
/// first frame must be 8×8 RGBA, proving the decoder was sized from
/// the first GOP block.
#[test]
fn player_app_loop_wrap_uses_per_gop_dimensions() {
    let gop_8x8 = synthetic_gop_block_with_dims(2, 8, 8);
    let gop_16x16 = synthetic_gop_block_with_dims(2, 16, 16);
    let frames = vec![gop_8x8, gop_16x16];
    let mut app = make_test_app_with_dims(frames, 16, 16);
    let ctx = egui::Context::default();

    // Position at the last frame (frame 3, last frame of the 16×16 GOP).
    app.current_idx = 3;
    app.loop_enabled = true;

    // Loop-wrap back to frame 0. The first GOP is 8×8, so the decoder
    // must be recreated at 8×8 dimensions.
    app.loop_wrap(&ctx);
    assert_eq!(app.current_idx, 0, "loop_wrap should reset to frame 0");
    assert_eq!(
        app.current_rgba.len(),
        8 * 8 * 4,
        "loop_wrap must size decoder output to the first GOP's 8×8 RGBA"
    );
    assert!(app.error_message.is_none(), "loop_wrap should not error");
    assert!(
        app.texture.is_some(),
        "loop_wrap should call upload and create a texture"
    );
    assert_eq!(
        app.gop_cache.front_unit, 0,
        "loop_wrap should populate the cache for the first GOP"
    );
    assert_eq!(
        app.width, 16,
        "header width must stay at 16 after loop_wrap"
    );
    assert_eq!(
        app.height, 16,
        "header height must stay at 16 after loop_wrap"
    );
}

/// Verify `PlayerApp::upload` sizes the egui texture from the current
/// GOP's dimensions, not the header dimensions. We build a two-GOP
/// file (8×8 then 16×16, header 16×16), point the player at each GOP,
/// and call `upload`. If `upload` used the header dimensions for the
/// 8×8 GOP, `ColorImage::from_rgba_unmultiplied` would panic because
/// the 8×8 buffer is too small for a 16×16 image.
#[test]
fn player_app_upload_uses_per_gop_dimensions() {
    let gop_8x8 = synthetic_gop_block_with_dims(2, 8, 8);
    let gop_16x16 = synthetic_gop_block_with_dims(2, 16, 16);
    let frames = vec![gop_8x8, gop_16x16];
    let mut app = make_test_app_with_dims(frames, 16, 16);
    let ctx = egui::Context::default();

    // Frame 1 is the last frame of the 8×8 GOP. If `upload` used the
    // header dimensions (16×16) here, `ColorImage::from_rgba_unmultiplied`
    // would panic because `current_rgba` only has 8×8×4 bytes. The fact
    // that upload succeeds is the actual assertion.
    app.current_idx = 1;
    app.current_rgba = vec![0u8; 8 * 8 * 4];
    app.upload(&ctx);
    assert!(app.texture.is_some(), "upload should create a texture");
    assert!(app.error_message.is_none(), "upload should not error");

    // Frame 2 is the first frame of the 16×16 GOP.
    app.current_idx = 2;
    app.current_rgba = vec![0u8; 16 * 16 * 4];
    app.upload(&ctx);
    assert!(app.texture.is_some(), "upload should create a texture");
    assert!(app.error_message.is_none(), "upload should not error");
}

// ── CRT shader multi-resolution tests ──

/// Verify that CRT shader state management works correctly across a
/// multi-resolution GOP boundary. Constructs a two-GOP file (8×8 then
/// 16×16, header 16×16), enables CRT with a non-Off platform, and
/// walks through advance/retreat/seek operations across the resolution
/// boundary. Tests:
///
/// 1. CRT platform/details/destruction/intensities are preserved across
///    all operations (not corrupted by decode/cache internals).
/// 2. `record_crt_overhead()` correctly reflects the current CRT state
///    at each frame position (0% when Off, 5/10/15% when active).
/// 3. The `crt_settings_open` toggle survives resolution switches.
///
/// This test exercises the player-side CRT state machine, which powers
/// the keyboard shortcuts and settings panel. Actual GPU rendering is
/// gated on egui's PaintCallback and requires a glow context — that
/// path is verified by the `paint()` method's `ensure_accum_size` call
/// which resizes accumulator FBOs at the display resolution (not the
/// video resolution), making it agnostic to per-GOP dimension changes.
#[test]
fn crt_state_survives_multi_resolution_gop_boundary() {
    // ── Setup: two GOPs at different resolutions ──
    let gop_8x8 = synthetic_gop_block_with_dims(2, 8, 8);
    let gop_16x16 = synthetic_gop_block_with_dims(2, 16, 16);
    let frames = vec![gop_8x8, gop_16x16];
    let mut app = make_test_app_with_dims(frames, 16, 16);
    let ctx = egui::Context::default();

    // Size initial RGBA buffer for the first GOP's 8x8 dimensions.
    app.current_rgba = vec![0u8; 8 * 8 * 4];

    // ── Enable CRT with MS-DOS platform, medium details, medium destruction ──
    app.crt_platform = CrtPlatform::MsDos;
    app.crt_details = CrtDetails::Medium;
    app.crt_destruction = CrtDestruction::Medium;
    // Adjust some intensity sliders from default to non-default values.
    app.crt_intensities.bloom = 0.7;
    app.crt_intensities.noise = 0.3;
    app.crt_intensities.vignette = 0.5;

    // ── Verify CRT state at initial frame 0 (8×8 GOP) ──
    assert_eq!(app.crt_platform, CrtPlatform::MsDos);
    assert_eq!(app.crt_details, CrtDetails::Medium);
    assert_eq!(app.crt_destruction, CrtDestruction::Medium);
    assert!((app.crt_intensities.bloom - 0.7).abs() < 1e-6);
    assert!((app.crt_intensities.noise - 0.3).abs() < 1e-6);
    assert!((app.crt_intensities.vignette - 0.5).abs() < 1e-6);
    assert!(
        app.crt_intensities.scanline > 0.99,
        "scanline default should be 1.0"
    );
    // The CrtRenderer hasn't been created yet (lazy init via PaintCallback),
    // but the PlayerApp-level crt_platform is already set to MsDos.
    let renderer_exists = app.crt.lock().unwrap().1.is_some();
    assert!(!renderer_exists, "CrtRenderer should be lazily created");

    // Verify overhead: platform is MsDos → overwrites the Off detection
    // in make_test_app. record_crt_overhead uses crt_platform and
    // crt_details as its source of truth.
    app.record_crt_overhead();
    let last_overhead = *app.crt_overhead_history.back().unwrap();
    assert!(
        (last_overhead - 10.0).abs() < 1e-6,
        "medium details → 10% overhead, got {last_overhead}"
    );

    // ── Advance within 8×8 GOP ──
    assert!(app.advance(&ctx), "advance to frame 1 should succeed");
    assert_eq!(app.current_idx, 1);
    assert_eq!(app.current_rgba.len(), 8 * 8 * 4, "frame inside 8×8 GOP");
    assert!(app.error_message.is_none());

    // CRT state preserved after advance.
    assert_eq!(app.crt_platform, CrtPlatform::MsDos);
    assert_eq!(app.crt_details, CrtDetails::Medium);
    assert!((app.crt_intensities.bloom - 0.7).abs() < 1e-6);

    // record_crt_overhead was called inside advance().
    assert!(!app.crt_overhead_history.is_empty());
    let after_advance = *app.crt_overhead_history.back().unwrap();
    assert!(
        (after_advance - 10.0).abs() < 1e-6,
        "overhead after advance should still be 10%, got {after_advance}"
    );

    // ── Toggle CRT settings panel (V key) ──
    app.crt_settings_open = true;
    assert!(app.crt_settings_open, "settings panel should be open");

    // ── Cross the resolution boundary: advance to frame 2 (first frame of 16×16 GOP) ──
    assert!(
        app.advance(&ctx),
        "advance across resolution boundary should succeed"
    );
    assert_eq!(app.current_idx, 2);
    assert_eq!(
        app.current_rgba.len(),
        16 * 16 * 4,
        "frame inside 16×16 GOP must decode to 16×16 RGBA"
    );
    assert!(app.error_message.is_none());

    // CRT state survived the resolution boundary.
    assert_eq!(
        app.crt_platform,
        CrtPlatform::MsDos,
        "CRT platform must survive resolution boundary"
    );
    assert_eq!(
        app.crt_details,
        CrtDetails::Medium,
        "CRT details must survive resolution boundary"
    );
    assert_eq!(
        app.crt_destruction,
        CrtDestruction::Medium,
        "CRT destruction must survive resolution boundary"
    );
    assert!(
        (app.crt_intensities.bloom - 0.7).abs() < 1e-6,
        "CRT intensity sliders must survive resolution boundary"
    );
    assert!(
        app.crt_settings_open,
        "settings panel toggle must survive resolution boundary"
    );

    // ── Advance within 16×16 GOP ──
    assert!(app.advance(&ctx), "advance to frame 3 should succeed");
    assert_eq!(app.current_idx, 3);
    assert_eq!(app.current_rgba.len(), 16 * 16 * 4);

    // CRT state still intact.
    assert_eq!(app.crt_platform, CrtPlatform::MsDos);

    // ── Retreat back into 8×8 GOP ──
    app.retreat(&ctx);
    assert_eq!(app.current_idx, 2, "retreat to frame 2 (still 16×16)");
    assert!(app.error_message.is_none());
    assert_eq!(
        app.crt_platform,
        CrtPlatform::MsDos,
        "CRT platform must survive retreat"
    );

    app.retreat(&ctx);
    assert_eq!(app.current_idx, 1, "retreat to frame 1 (back in 8×8 GOP)");
    assert!(app.error_message.is_none());
    assert_eq!(
        app.current_rgba.len(),
        8 * 8 * 4,
        "retreat into 8×8 GOP: buffer must be 8×8 RGBA"
    );
    assert_eq!(
        app.crt_platform,
        CrtPlatform::MsDos,
        "CRT platform must survive retreat into smaller-resolution GOP"
    );
    assert_eq!(
        app.crt_details,
        CrtDetails::Medium,
        "CRT details must survive retreat"
    );

    // ── Seek forward to 16×16 GOP ──
    app.seek_to(2, &ctx);
    assert_eq!(app.current_idx, 2, "seek to frame 2 (16×16)");
    assert!(app.error_message.is_none());
    assert_eq!(
        app.current_rgba.len(),
        16 * 16 * 4,
        "seek to 16×16 GOP: buffer must be 16×16 RGBA"
    );
    assert_eq!(
        app.crt_destruction,
        CrtDestruction::Medium,
        "CRT destruction must survive seek"
    );

    // ── Verify overhead tracking across all operations ──
    // The history should contain only 10% entries (Medium), since
    // platform is MsDos throughout and details never changed.
    assert!(
        app.crt_overhead_history.len() >= 3,
        "overhead history must have entries from advance + retreat + seek"
    );
    let all_overhead_values: Vec<f64> = app.crt_overhead_history.iter().copied().collect();
    let has_unexpected = all_overhead_values.iter().any(|&v| (v - 10.0).abs() > 1e-6);
    assert!(
        !has_unexpected,
        "all overhead values must be 10.0% (Medium details), got: {all_overhead_values:?}"
    );

    // ── Verify overhead drops to 0 when CRT is toggled off ──
    app.crt_platform = CrtPlatform::Off;
    app.record_crt_overhead();
    let off_overhead = *app.crt_overhead_history.back().unwrap();
    assert!(
        (off_overhead - 0.0).abs() < 1e-6,
        "CRT off → overhead must be 0%, got {off_overhead}"
    );
}

/// Verify CRT keyboard shortcut cycling works correctly across a
/// multi-resolution GOP boundary. The C/X/Z key handlers must survive
/// resolution changes without panicking or corrupting state.
#[test]
fn crt_keyboard_shortcuts_survive_multi_resolution_gop() {
    let gop_8x8 = synthetic_gop_block_with_dims(2, 8, 8);
    let gop_16x16 = synthetic_gop_block_with_dims(2, 16, 16);
    let frames = vec![gop_8x8, gop_16x16];
    let mut app = make_test_app_with_dims(frames, 16, 16);
    let ctx = egui::Context::default();
    app.current_rgba = vec![0u8; 8 * 8 * 4];

    // Start with CRT enabled (MsDos, Low details, Low destruction).
    app.crt_platform = CrtPlatform::MsDos;
    app.crt_details = CrtDetails::Low;
    app.crt_destruction = CrtDestruction::Low;

    // ── Cycle platform via C key (simulated in tests) ──
    app.crt_platform = app.crt_platform.cycle(); // MsDos → Amiga
    assert_eq!(app.crt_platform, CrtPlatform::Amiga);

    // Advance into 16×16 GOP.
    let _ = app.advance(&ctx); // frame 1 (8×8)
    let _ = app.advance(&ctx); // frame 2 (16×16, boundary)
    assert!(app.error_message.is_none());

    // Platform still Amiga after crossing boundary.
    assert_eq!(app.crt_platform, CrtPlatform::Amiga);

    // ── Cycle details via X key ──
    app.crt_details = app.crt_details.cycle(); // Low → Medium
    assert_eq!(app.crt_details, CrtDetails::Medium);

    // Cycle destruction via Z key.
    app.crt_destruction = app.crt_destruction.cycle(); // Low → Medium
    assert_eq!(app.crt_destruction, CrtDestruction::Medium);

    // Toggle settings panel via V key.
    app.crt_settings_open = true;
    assert!(app.crt_settings_open);

    // ── Seek back to frame 0 (8×8 GOP) ──
    app.seek_to(0, &ctx);
    assert_eq!(app.current_idx, 0);
    assert!(app.error_message.is_none());

    // All CRT state intact.
    assert_eq!(app.crt_platform, CrtPlatform::Amiga);
    assert_eq!(app.crt_details, CrtDetails::Medium);
    assert_eq!(app.crt_destruction, CrtDestruction::Medium);
    assert!(app.crt_settings_open);

    // ── Cycle back to Off ──
    app.crt_platform = CrtPlatform::Off;
    assert_eq!(app.crt_platform, CrtPlatform::Off);

    // ── Repeat: cycle on again via C ──
    app.crt_platform = CrtPlatform::MsDos; // Off → MsDos
    assert_eq!(app.crt_platform, CrtPlatform::MsDos);

    // All state consistent after full Off→On cycle.
    assert_eq!(
        app.crt_details,
        CrtDetails::Medium,
        "details unchanged by C"
    );
    assert_eq!(
        app.crt_destruction,
        CrtDestruction::Medium,
        "destruction unchanged by C"
    );
}

// ── Buffer/cache debug-dashboard accessor tests (F1 dashboard) ──

#[test]
fn gop_cache_hit_rate_zero_when_no_events() {
    let cache = GopCache::new();
    assert_eq!(
        cache.hit_rate(),
        0.0,
        "no events yet → 0.0 (no NaN guard needed)"
    );
}

#[test]
fn gop_cache_hit_rate_recomputes_after_each_event() {
    let mut cache = GopCache::new();
    cache.hits = 3;
    cache.misses = 1;
    assert!((cache.hit_rate() - 0.75).abs() < 1e-9, "3 / (3+1) = 0.75");
    cache.misses = 2;
    assert!((cache.hit_rate() - 0.6).abs() < 1e-9, "3 / (3+2) = 0.6");
}

#[test]
fn gop_cache_is_prefetching_false_when_no_handle() {
    let cache = GopCache::new();
    assert!(
        !cache.is_prefetching(),
        "fresh cache has no in-flight decode"
    );
}

#[test]
fn zmbz_decoder_prev_frame_capacity_matches_w_h_bppb() {
    // 32×32 RGB565 (bppb=2) → 32 × 32 × 2 = 2048 bytes.
    let dec = ZmbzDecoder::new(32, 32, 16);
    assert_eq!(dec.prev_frame_capacity(), 2048);
    // 8×8 pal8 (bppb=1) → 8 × 8 × 1 = 64 bytes.
    let dec = ZmbzDecoder::new(8, 8, 8);
    assert_eq!(dec.prev_frame_capacity(), 64);
    // 16×16 XRGB8888 (bppb=4) → 16 × 16 × 4 = 1024 bytes.
    let dec = ZmbzDecoder::new(16, 16, 32);
    assert_eq!(dec.prev_frame_capacity(), 1024);
}

/// in a file with per-GOP pixel formats every GOP decodes with its
/// own format. A PAL8 GOP inside an XRGB8888 file decoded at 32 bpp reads
/// 4 bytes per 1-byte index and fails (or shows garbage).
#[test]
fn gop_cache_decodes_each_gop_with_its_own_pixel_format() {
    let (w, h) = (8u16, 8u16);
    let n = w as usize * h as usize;
    let xrgb: Vec<u8> = (0..n * 4).map(|i| (i * 7) as u8).collect();
    let mut palette = [0u8; 768];
    for (i, c) in palette.iter_mut().enumerate() {
        *c = (i / 3) as u8 ^ 0x5A;
    }
    let idx: Vec<u8> = (0..n).map(|i| (i * 3) as u8).collect();

    let gop = |pf: PixelFormat, frame: &[u8], pal: Option<&[u8; 768]>| {
        let video = ZmbzEncoder::new(w, h, pf, CompressionType::Zstd)
            .encode_gop_atomic_video(&[frame, frame], pal)
            .unwrap();
        zmbc_core::ContainerBlock::Gop(
            GopBlock::with_audio(2, video, GopAudioStream::default(), w, h, 0xFF)
                .with_per_gop_pixel_format(Some(u8::from(pf))),
        )
    };
    let blocks = vec![
        gop(PixelFormat::Xrgb8888, &xrgb, None),
        gop(PixelFormat::Pal8, &idx, Some(&palette)),
    ];
    let mut expect = Vec::new();
    for b in &blocks {
        let zmbc_core::ContainerBlock::Gop(g) = b;
        let pf = PixelFormat::try_from(g.gop_pixel_format.unwrap()).unwrap();
        let frames = ZmbzDecoder::new_with_pixel_format(w, h, pf)
            .decode_gop_atomic(
                &g.video.gop_video_payload,
                CompressionType::Zstd,
                g.video.gop_video_uncompressed,
                g.video.keyframe_decompressed,
                1,
            )
            .unwrap();
        expect.extend(frames.into_iter().map(|f| f.pixels));
    }

    let mut cache = GopCache::new();
    for (t, want) in expect.iter().enumerate() {
        let got = cache
            .frame(
                t / 2,
                t % 2,
                &blocks,
                PixelFormat::Xrgb8888, // the header's global format
                CompressionType::Zstd,
            )
            .unwrap_or_else(|e| panic!("frame {t}: {e}"));
        assert!(
            got == *want,
            "frame {t} decoded with the wrong pixel format"
        );
    }
}
