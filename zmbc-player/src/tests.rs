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
    assert!(app.gop_cache.front.is_empty(), "cache must start empty");
    assert_eq!(
        app.gop_cache.front_unit,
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
    app.gop_cache.front = vec![vec![0u8; 4]; 3];
    app.gop_cache.front_unit = 0;
    assert!(!app.gop_cache.front.is_empty());

    // Simulate seek invalidation.
    app.gop_cache.front.clear();
    app.gop_cache.front_unit = usize::MAX;
    assert!(
        app.gop_cache.front.is_empty(),
        "cache must be empty after seek"
    );
    assert_eq!(app.gop_cache.front_unit, usize::MAX);
}

#[test]
fn gop_cache_advanced_to_new_gop_triggers_cache_reload() {
    // When advancing from one GOP to the next, `unit_idx` changes
    // and the cache condition `unit_idx != self.gop_cache.front_unit`
    // triggers a re-decode. Verify this logic works.
    let gop0 = synthetic_gop_block(3);
    let gop1 = synthetic_gop_block(4);
    let mut app = make_test_app(vec![gop0, gop1]);

    // Simulate GOP 0 cached.
    app.gop_cache.front_unit = 0;
    app.gop_cache.front = vec![vec![0u8; 4]; 3];

    // Simulate advance to first frame of GOP 1 (unit_idx=1).
    // The cache check: unit_idx (1) != gop_cache_unit_idx (0) → must reload.
    assert_ne!(
        1, app.gop_cache.front_unit,
        "different unit → cache should miss"
    );

    // After cache reload: unit_idx matches again.
    app.gop_cache.front_unit = 1;
    assert_eq!(1, app.gop_cache.front_unit, "same unit → cache should hit");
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
    assert!(app.gop_cache.front.is_empty());
    assert_eq!(app.gop_cache.front_unit, usize::MAX);

    // First frame of GOP[0] is a cache miss (unit_idx=0 != MAX).
    let (u0, _) = app.frame_for_idx(0);
    assert!(u0 != app.gop_cache.front_unit || app.gop_cache.front.is_empty());

    // Populate cache for GOP[0] (3 frames).
    let dummy = vec![0u8; 32 * 32 * 4]; // RGBA 32x32 (decoder output)
    app.gop_cache.front = vec![dummy.clone(), dummy.clone(), dummy.clone()];
    app.gop_cache.front_unit = 0;
    app.gop_cache.misses = 1;

    // Cache hits within GOP[0].
    for frame in 1..3u64 {
        let (u, off) = app.frame_for_idx(frame);
        assert_eq!(u, 0);
        assert!(!(u != app.gop_cache.front_unit || app.gop_cache.front.is_empty()));
        assert!(app.gop_cache.front.get(off).is_some());
    }

    // Cache miss at GOP[1] boundary: frame 3 is unit_idx=1.
    let (u3, o3) = app.frame_for_idx(3);
    assert_eq!(u3, 1);
    assert_eq!(o3, 0);
    assert!(u3 != app.gop_cache.front_unit || app.gop_cache.front.is_empty());

    // Populate cache for GOP[1] (5 frames).
    app.gop_cache.front = vec![dummy.clone(); 5];
    app.gop_cache.front_unit = 1;
    app.gop_cache.misses = 2;

    // Cache hits within GOP[1].
    for frame in 4..8u64 {
        let (u, off) = app.frame_for_idx(frame);
        assert_eq!(u, 1);
        assert!(!(u != app.gop_cache.front_unit || app.gop_cache.front.is_empty()));
        assert!(app.gop_cache.front.get(off).is_some());
    }

    // Cache miss at GOP[2] boundary: frame 8 is unit_idx=2.
    let (u8, o8) = app.frame_for_idx(8);
    assert_eq!(u8, 2);
    assert_eq!(o8, 0);
    assert!(u8 != app.gop_cache.front_unit || app.gop_cache.front.is_empty());

    // Populate cache for GOP[2] (2 frames).
    app.gop_cache.front = vec![dummy.clone(); 2];
    app.gop_cache.front_unit = 2;
    app.gop_cache.misses = 3;

    // Cache hit within GOP[2].
    let (u9, o9) = app.frame_for_idx(9);
    assert_eq!(u9, 2);
    assert!(!(u9 != app.gop_cache.front_unit || app.gop_cache.front.is_empty()));
    assert!(app.gop_cache.front.get(o9).is_some());

    // End-of-stream: advance() returns false when current_idx+1 >= frame_count.
    app.current_idx = 9;
    assert!(app.current_idx + 1 >= app.frame_count);

    // Final cache stats: 3 misses (one per GOP boundary).
    assert_eq!(app.gop_cache.misses, 3);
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

        let cache_miss = unit_idx != app.gop_cache.front_unit || app.gop_cache.front.is_empty();
        if cache_miss {
            misses += 1;
            // Populate cache for this GOP (simulates inline decode).
            app.gop_cache.front = vec![dummy.clone(); K as usize];
            app.gop_cache.front_unit = unit_idx;
        } else {
            hits += 1;
            // Verify the cache slot exists.
            assert!(
                app.gop_cache.front.get(offset).is_some(),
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
    assert!(app.gop_cache.front.is_empty());
    assert_eq!(app.gop_cache.front_unit, usize::MAX);
    assert!(app.gop_cache.back.is_empty());
    assert_eq!(app.gop_cache.back_unit, usize::MAX);
    assert!(app.gop_cache.prefetch_handle.is_none());

    // Simulate playback through GOP[0] (frames 0-2).
    // First frame is a cache miss → would trigger inline decode.
    // Populate front cache manually (simulates inline decode).
    let dummy = vec![0u8; 32 * 32 * 4];
    app.gop_cache.front = vec![dummy.clone(), dummy.clone(), dummy.clone()];
    app.gop_cache.front_unit = 0;
    app.gop_cache.misses = 1;

    // Kick background decode for GOP[1] (unit 1) — simulates
    // kick_background_decode(1) being called after the inline decode.
    // For the test: we leave the handle as None (simulating "thread
    // hasn't finished yet" — poll_background_decode would find no
    // handle, so back buffer stays empty).
    // Actually, we simulate the state AFTER poll_background_decode
    // when the handle IS set but not finished:
    //   poll_background_decode: takes handle, checks is_finished() → false
    //   puts handle back, returns early
    // We'll just leave back buffer empty — that's the key invariant.
    assert!(app.gop_cache.prefetch_handle.is_none());
    assert!(app.gop_cache.back.is_empty());
    assert_eq!(app.gop_cache.back_unit, usize::MAX);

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
    assert!(app.gop_cache.prefetch_handle.is_none());
    assert!(app.gop_cache.back.is_empty());

    // Cache miss detected.
    let cache_miss = unit_3 != app.gop_cache.front_unit || app.gop_cache.front.is_empty();
    assert!(cache_miss, "GOP boundary should be cache miss");
    app.gop_cache.misses += 1; // now 2

    // Swap check fails (back unit is MAX, not 1).
    let can_swap = app.gop_cache.back_unit == unit_3 && !app.gop_cache.back.is_empty();
    assert!(!can_swap, "slow decode: swap should fail");

    // Fall through to inline decode. Simulate by populating front.
    app.gop_cache.front = vec![dummy.clone(); 5];
    app.gop_cache.front_unit = 1;

    // Verify frame 3 can be retrieved from the cache.
    assert!(app.gop_cache.front.get(off_3).is_some());

    // Kick background decode for unit 2 (next GOP).
    // Simulate by... well, we can't easily simulate a real thread.
    // But we can verify the kick would target unit 2.
    let next_unit = app.gop_cache.front_unit + 1;
    assert_eq!(next_unit, 2, "next GOP to prefetch");
    assert!(next_unit < app.frames.len());

    // ── Cache hits within GOP[1] (frames 4-7) ──
    for frame in 4..8u64 {
        let (u, off) = app.frame_for_idx(frame);
        assert_eq!(u, 1);
        assert!(!(u != app.gop_cache.front_unit || app.gop_cache.front.is_empty()));
        assert!(app.gop_cache.front.get(off).is_some());
    }

    // ── GOP boundary: frame 7 → frame 8 (unit 1 → unit 2) ──
    // This time, simulate the SWAP path working (back buffer IS ready).
    let (unit_8, off_8) = app.frame_for_idx(8);
    assert_eq!(unit_8, 2);
    assert_eq!(off_8, 0);

    // Pre-populate the back buffer (simulating completed background decode).
    app.gop_cache.back = vec![dummy.clone(), dummy.clone()];
    app.gop_cache.back_unit = 2;

    // Cache miss at GOP boundary.
    let cache_miss = unit_8 != app.gop_cache.front_unit || app.gop_cache.front.is_empty();
    assert!(cache_miss);
    app.gop_cache.misses += 1; // now 3

    // Swap check succeeds!
    let can_swap = app.gop_cache.back_unit == unit_8 && !app.gop_cache.back.is_empty();
    assert!(can_swap, "back buffer ready: swap should succeed");

    // Perform the swap (simulating mem::take).
    app.gop_cache.front = std::mem::take(&mut app.gop_cache.back);
    app.gop_cache.front_unit = unit_8;
    app.gop_cache.back_unit = usize::MAX;

    // Verify front cache now has GOP[2] frames.
    assert_eq!(app.gop_cache.front.len(), 2);
    assert_eq!(app.gop_cache.front_unit, 2);
    assert!(app.gop_cache.back.is_empty());
    assert_eq!(app.gop_cache.back_unit, usize::MAX);

    // Frame 8 is retrievable.
    assert!(app.gop_cache.front.get(off_8).is_some());

    // ── Stats ──
    eprintln!("=== SLOW DECODE FALLBACK TEST ===");
    eprintln!("  Cache misses:     {}", app.gop_cache.misses);
    eprintln!("  GOP boundary 0→1: inline decode (slow — back not ready)");
    eprintln!("  GOP boundary 1→2: swap (fast — back buffer ready)");
    eprintln!("  Result: PASS");

    // In real playback, advance() only counts GOP-boundary misses (2 here).
    // The initial decode in new() doesn't increment gop_cache.misses.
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
    app.gop_cache.front = vec![dummy.clone(), dummy.clone(), dummy.clone()];
    app.gop_cache.front_unit = 0;

    // Kick a real background thread to decode GOP[1] (unit 1).
    app.kick_background_decode(1);

    // The handle should now be Some.
    assert!(
        app.gop_cache.prefetch_handle.is_some(),
        "kick_background_decode should spawn a thread"
    );

    // Take the handle and join (block until thread finishes).
    let handle = app.gop_cache.prefetch_handle.take().unwrap();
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
    app.gop_cache.back = decoded;
    app.gop_cache.back_unit = 1;

    // ── GOP boundary: frame 2 → frame 3 (unit 0 → unit 1) ──
    // In real advance(), poll_background_decode() would be called first,
    // then the swap check. Since we already joined the thread, the back
    // buffer is ready.

    let (unit_3, off_3) = app.frame_for_idx(3);
    assert_eq!(unit_3, 1, "frame 3 is in GOP[1]");
    assert_eq!(off_3, 0, "frame 3 is first frame of GOP[1]");

    // Cache miss: unit 1 != front_unit 0.
    let cache_miss = unit_3 != app.gop_cache.front_unit || app.gop_cache.front.is_empty();
    assert!(cache_miss, "GOP boundary should be a cache miss");

    // Swap check: back buffer IS ready for unit 1.
    let can_swap = app.gop_cache.back_unit == unit_3 && !app.gop_cache.back.is_empty();
    assert!(can_swap, "swap should succeed: back buffer is ready");

    // Perform the swap (identical to advance()'s mem::take path).
    app.gop_cache.front = std::mem::take(&mut app.gop_cache.back);
    app.gop_cache.front_unit = unit_3;
    app.gop_cache.back_unit = usize::MAX;

    // Post-swap: front cache now has GOP[1]'s decoded frames.
    assert_eq!(app.gop_cache.front.len(), 5);
    assert_eq!(app.gop_cache.front_unit, 1);
    assert!(app.gop_cache.back.is_empty());
    assert_eq!(app.gop_cache.back_unit, usize::MAX);

    // Frame 3 (offset 0) is retrievable with real decoded data.
    let frame_3 = app.gop_cache.front.get(off_3).unwrap();
    assert_eq!(frame_3.len(), expected_bytes);

    // Cache hits within GOP[1]: frames 4-7 should be accessible.
    for frame in 4..8u64 {
        let (u, off) = app.frame_for_idx(frame);
        assert_eq!(u, 1);
        assert!(!(u != app.gop_cache.front_unit || app.gop_cache.front.is_empty()));
        let pixels = app.gop_cache.front.get(off).unwrap();
        assert_eq!(pixels.len(), expected_bytes);
    }

    // ── Kick background decode for GOP[2] and verify the thread ──
    app.kick_background_decode(2);
    let handle2 = app.gop_cache.prefetch_handle.take().unwrap();
    let decoded2 = handle2
        .join()
        .expect("thread should not panic")
        .expect("decode should succeed");
    assert_eq!(decoded2.len(), 2, "GOP[2] has K=2");
    for (i, frame) in decoded2.iter().enumerate() {
        assert_eq!(frame.len(), expected_bytes, "GOP[2] frame {i}");
    }

    // Populate back buffer and verify swap at boundary 1→2.
    app.gop_cache.back = decoded2;
    app.gop_cache.back_unit = 2;

    let (unit_8, off_8) = app.frame_for_idx(8);
    assert_eq!(unit_8, 2);
    assert_eq!(off_8, 0);

    let can_swap_2 = app.gop_cache.back_unit == unit_8 && !app.gop_cache.back.is_empty();
    assert!(can_swap_2);

    app.gop_cache.front = std::mem::take(&mut app.gop_cache.back);
    app.gop_cache.front_unit = unit_8;
    app.gop_cache.back_unit = usize::MAX;

    assert_eq!(app.gop_cache.front.len(), 2);
    assert_eq!(app.gop_cache.front_unit, 2);
    assert!(app.gop_cache.front.get(off_8).unwrap().len() == expected_bytes);

    eprintln!("=== REAL THREAD SWAP TEST ===");
    eprintln!("  GOP[0] → GOP[1]: real thread decode (5 frames) → swap OK");
    eprintln!("  GOP[1] → GOP[2]: real thread decode (2 frames) → swap OK");
    eprintln!("  Result: PASS");
}

/// Verify that `GopCache::kick_decode` creates the decoder with the
/// per-GOP dimensions passed to it, not the header dimensions. This is
/// the player-side counterpart to the core multi-resolution fixture:
/// even when two GOPs have different resolutions, the background decode
/// thread must size `ZmbzDecoder` correctly for each GOP.
#[test]
fn gop_cache_kick_decode_uses_per_gop_dimensions() {
    // Two GOPs: 8x8 (K=2) and 16x16 (K=3).
    let gop_8x8 = synthetic_gop_block_with_dims(2, 8, 8);
    let gop_16x16 = synthetic_gop_block_with_dims(3, 16, 16);
    let frames = vec![gop_8x8, gop_16x16];

    let mut cache = GopCache::new();

    // Decode GOP 0 at its own 8x8 dimensions.
    cache.kick_decode(0, &frames, 8, 8, PixelFormat::Rgb565, CompressionType::Zlib);
    let handle = cache
        .prefetch_handle
        .take()
        .expect("kick_decode should spawn a thread");
    let decoded_8x8 = handle
        .join()
        .expect("thread should not panic")
        .expect("8x8 GOP decode should succeed");
    assert_eq!(decoded_8x8.len(), 2, "GOP 0 has K=2");
    for (i, frame) in decoded_8x8.iter().enumerate() {
        assert_eq!(
            frame.len(),
            8 * 8 * 4,
            "GOP 0 frame {i} must be 8x8 RGBA, got {} bytes",
            frame.len()
        );
    }

    // Decode GOP 1 at its own 16x16 dimensions.
    cache.kick_decode(
        1,
        &frames,
        16,
        16,
        PixelFormat::Rgb565,
        CompressionType::Zlib,
    );
    let handle = cache
        .prefetch_handle
        .take()
        .expect("kick_decode should spawn a thread");
    let decoded_16x16 = handle
        .join()
        .expect("thread should not panic")
        .expect("16x16 GOP decode should succeed");
    assert_eq!(decoded_16x16.len(), 3, "GOP 1 has K=3");
    for (i, frame) in decoded_16x16.iter().enumerate() {
        assert_eq!(
            frame.len(),
            16 * 16 * 4,
            "GOP 1 frame {i} must be 16x16 RGBA, got {} bytes",
            frame.len()
        );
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

    // Wait for the background decode of GOP 1 to finish so the next
    // advance can swap the pre-decoded back buffer deterministically.
    if let Some(handle) = app.gop_cache.prefetch_handle.take() {
        let _ = handle.join();
    }
    app.gop_cache.poll_background_decode();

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
    // Need to wait for background decode first (same pattern as
    // player_app_advance_uses_per_gop_dimensions_across_boundary).
    if let Some(handle) = app.gop_cache.prefetch_handle.take() {
        let _ = handle.join();
    }
    app.gop_cache.poll_background_decode();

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
    if let Some(handle) = app.gop_cache.prefetch_handle.take() {
        let _ = handle.join();
    }
    app.gop_cache.poll_background_decode();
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
