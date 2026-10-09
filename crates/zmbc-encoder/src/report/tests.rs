use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use zmbc_core::{CompressionType, PixelFormat};

/// Smoke-test that a syntactically-valid HTML report is produced
/// and exercises every section's render path (input / output /
/// conversion / captures) plus the PNG-encoder round-trip.
#[test]
fn render_report_html_full_layout_round_trips() {
    let ctx = ReportContext {
        input: InputStats {
            source_path: "/tmp/source.mkv".to_string(),
            container: Some("matroska,webm".to_string()),
            width: 320,
            height: 200,
            pixel_format_str: Some("yuv420p".to_string()),
            pixel_format_zmbc: Some(PixelFormat::Rgb565),
            framerate_num: 5012,
            framerate_den: 100,
            has_audio: true,
            audio_codec: Some("aac".to_string()),
            audio_sample_rate: 44_100,
            audio_channels: 2,
            duration_secs: 12.345,
            total_bitrate: Some(500_000),
            display_aspect_ratio: None,
        },
        output: OutputStats {
            output_path: "/tmp/demo.zmbc".to_string(),
            width: 320,
            height: 200,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            framerate_num: 5012,
            framerate_den: 100,
            audio_codec: "FLAC".to_string(),
            audio_sample_rate: 44_100,
            audio_channels: 2,
            audio_bits_per_sample: 16,
            frame_count: 618,
            file_size_bytes: 1_234_567,
            gop_count: Some(2),
            stream_crc32c: Some(0xDEAD_BEEF),
            stream_crc_verified: true,
            mean_gop_size_bytes: Some(15_000),
            mean_kf_size_bytes: None,
            mean_df_size_bytes: None,
            per_gop_stats: vec![],
            display_aspect_ratio: zmbc_core::PAR_SQUARE,
            memory_estimate: None,
        },
        conversion: ConversionStats {
            frames: 618,
            raw_bytes: 123_456_789,
            packed_bytes: 1_234_567,
            compression_ratio: 100.0,
            encode_elapsed: std::time::Duration::from_millis(2500),
            gop_count: 2,
            mean_gop_bytes: 15_000,
        },
        snapshots: vec![Snapshot {
            caption: "0:00 (frame 0)".to_string(),
            png_base64: encode_png_base64(&[0u8; 4 * 4 * 4], 4, 4).unwrap(),
        }],
        thumbgrid: None,
        per_gop_zoom: vec![],
        zidx_compaction_bytes: None,
        generated_at: Some("2026-07-11T12:00:00Z".to_string()),
    };

    let html = render_report_html(&ctx);

    // Header + nav anchors.
    assert!(
        html.contains("<h2 id=\"input\">Input</h2>"),
        "input section"
    );
    assert!(
        html.contains("<h2 id=\"output\">Output</h2>"),
        "output section"
    );
    assert!(
        html.contains("<h2 id=\"conversion\">Conversion</h2>"),
        "conversion section"
    );
    assert!(
        html.contains("<h2 id=\"captures\">Captures</h2>"),
        "captures section"
    );
    // Key data points.
    assert!(html.contains("/tmp/source.mkv"));
    assert!(html.contains("320×200"));
    assert!(html.contains("5012/100"));
    assert!(html.contains("RGB565"), "rendered pixel format name");
    // Stream CRC + verified marker. The render emits uppercase hex
    // digits via `{:08X}` and a lowercase `0x` prefix, so the
    // substring is exactly `0xDEADBEEF`. (An earlier draft used
    // `"0xDEADBEEF".to_uppercase()` which silently uppercases the
    // `x` to `X` and never matched the render output.)
    assert!(html.contains("0xDEADBEEF"), "rendered stream CRC magic");
    assert!(html.contains("(verified)"), "stream CRC verified marker");
    // Index-absent path should NOT appear in this report (it has an index).
    assert!(!html.contains("(no seek index)"));
    // Mean KF/DF N/A wording is correct because the aggregate format
    // doesn't store per-KF/per-DF split on disk.
    assert!(html.contains("N/A (per-GOP aggregate"));
    // Embedded PNG marker.
    assert!(html.contains("data:image/png;base64,"));
}

/// Round-trips a 4×4 RGBA buffer through the PNG encoder + base64;
/// asserts the result is a valid PNG (magic bytes) so the test
/// could catch a regression where the encoder stops emitting one.
#[test]
fn encode_png_base64_emits_valid_png_with_magic() {
    let rgba = vec![0u8; 4 * 4 * 4];
    let b64 = encode_png_base64(&rgba, 4, 4).expect("encode");
    let decoded = STANDARD.decode(&b64).expect("base64 decodes");
    assert!(decoded.starts_with(b"\x89PNG"));
}

/// Wrong-length RGBA gets a clear error rather than a panic.
#[test]
fn encode_png_base64_rejects_wrong_length_rgba() {
    let rgba = vec![0u8; 100];
    let err = encode_png_base64(&rgba, 4, 4).unwrap_err();
    assert!(err.contains("rgba.len()=100"), "actual: {err}");
    assert!(err.contains("width*height*4=64"), "actual: {err}");
}

/// HTML escape handles the four dangerous characters.
#[test]
fn escape_html_escapes_ampersand_lt_gt_quote() {
    assert_eq!(escape("a&b<c>d\"e"), "a&amp;b&lt;c&gt;d&quot;e");
}

/// `format_timestamp` switches from `M:SS` to `H:MM:SS` at the
/// one-hour boundary, pads both digits, and floors sub-second
/// fractions to the nearest whole second.
#[test]
fn format_timestamp_handles_hours_minutes_seconds() {
    assert_eq!(format_timestamp(0.0), "0:00");
    assert_eq!(format_timestamp(0.4), "0:00");
    assert_eq!(format_timestamp(0.6), "0:01");
    assert_eq!(format_timestamp(30.0), "0:30");
    assert_eq!(format_timestamp(59.0), "0:59");
    assert_eq!(format_timestamp(59.9), "1:00");
    assert_eq!(format_timestamp(60.0), "1:00");
    assert_eq!(format_timestamp(90.0), "1:30");
    assert_eq!(format_timestamp(3599.0), "59:59");
    assert_eq!(format_timestamp(3600.0), "1:00:00");
    assert_eq!(format_timestamp(3661.0), "1:01:01");
    assert_eq!(format_timestamp(7325.0), "2:02:05");
}

/// Zero-frame sources produce no capture points so the report
/// suppresses the Captures section entirely.
#[test]
fn build_capture_points_empty_for_zero_frames() {
    let pts = build_capture_points(0, 60.0, 30, 1, MAX_CAPTURE_POINTS);
    assert!(pts.is_empty());
}

/// Single-frame sources produce a single capture at t=0.
#[test]
fn build_capture_points_single_frame() {
    let pts = build_capture_points(1, 1.0, 30, 1, MAX_CAPTURE_POINTS);
    assert_eq!(pts, vec![("0:00".to_string(), 0)]);
}

/// `framerate_den == 0` falls back to `eff_fps =
/// total_frames / duration_secs`, so the count-based 10-default
/// still fires (just with derived captions instead of
/// source-stamped captions). All 10 picks should land on
/// expected evenly-spaced indices including 0 and 99.
#[test]
fn build_capture_points_falls_back_when_framerate_unknown() {
    let pts = build_capture_points(100, 10.0, 30, 0, MAX_CAPTURE_POINTS);
    assert_eq!(pts.len(), MAX_CAPTURE_POINTS, "must hit 10-default");
    assert_eq!(pts.first().unwrap().1, 0, "first pick at idx 0");
    assert_eq!(pts.last().unwrap().1, 99, "last pick at idx total-1");
    // Indices must be strictly increasing and evenly spaced
    // (~11 apart for total=100, cap=10).
    for win in pts.windows(2) {
        let prev_idx = win[0].1;
        let next_idx = win[1].1;
        assert!(next_idx > prev_idx, "idx must strictly increase");
        let gap = next_idx - prev_idx;
        assert!(
            (10..=12).contains(&gap),
            "evenly-spaced gap should be ~11, got {gap}"
        );
    } // Captions derived from eff_fps = 100/10 = 10 should be
      // increasing M:SS values starting at 0:00. Note: `format_timestamp`
      // rounds `.round()` (away from zero) so e.g. 9.9s → 10s → "0:10"
      // rather than flooring to "0:09" — the captions below are the
      // rounded-second values, not the literal `idx/fps` values.
    assert_eq!(pts[0].0, "0:00", "first caption at t=0");
    assert_eq!(
        pts[1].0, "0:01",
        "second caption at t=1.1s → round 1 → 0:01"
    );
    // Last pick at idx 99 → t = 9.9s → round 10 → "0:10".
    assert_eq!(
        pts.last().unwrap().0,
        "0:10",
        "last caption at t=9.9s → round 10 → 0:10"
    );
}

/// `framerate_num == 0` triggers the same eff_fps fallback.
#[test]
fn build_capture_points_falls_back_when_framerate_num_zero() {
    let pts = build_capture_points(100, 10.0, 0, 1, MAX_CAPTURE_POINTS);
    assert_eq!(pts.len(), MAX_CAPTURE_POINTS);
    assert_eq!(pts.first().unwrap().1, 0);
    assert_eq!(pts.last().unwrap().1, 99);
}

/// `duration_secs <= 0` does NOT collapse captions to `0:00`
/// when the source fps is valid — the algorithm trusts source
/// fps over the duration-derived `eff_fps` fallback. `duration_secs=0`
/// only means the duration-derived fallback branch is unavailable;
/// captions still come from `idx / source_fps`, so a 100-frame
/// clip with fps=30 shows captures spanning "0:00" → "0:03"
/// even when ffprobe couldn't probe the duration (e.g. opaque
/// container).
#[test]
fn build_capture_points_duration_zero_trusts_source_fps() {
    let pts = build_capture_points(100, 0.0, 30, 1, MAX_CAPTURE_POINTS);
    assert_eq!(pts.len(), MAX_CAPTURE_POINTS);
    assert_eq!(pts.first().unwrap().1, 0);
    assert_eq!(pts.last().unwrap().1, 99);
    // Captions span "0:00" → "0:03" — proves the algo used source
    // fps=30 despite duration_secs=0.
    let captions: Vec<&str> = pts.iter().map(|(c, _)| c.as_str()).collect();
    assert!(captions.contains(&"0:00"), "first caption at t=0");
    assert!(
        captions.contains(&"0:03"),
        "idx 99 caption = 99/30 = 3.33s → round 3 → 0:03"
    );
    // NOT all zeros — source fps is trusted.
    assert!(
        !captions.iter().all(|&c| c == "0:00"),
        "captions must NOT all be 0:00 when source fps is valid"
    );
}

/// Genuinely zero fps (BOTH framerate components AND
/// `duration_secs` are missing — e.g. raw stream with no
/// probed metadata). All captions collapse to `0:00`; the
/// literal `frame N` indices in each `<figcaption>` still
/// tell captures apart for audit readers.
#[test]
fn build_capture_points_all_captions_zero_when_no_fps_no_duration() {
    let pts = build_capture_points(100, 0.0, 30, 0, MAX_CAPTURE_POINTS);
    assert_eq!(pts.len(), MAX_CAPTURE_POINTS);
    assert_eq!(pts.first().unwrap().1, 0);
    assert_eq!(pts.last().unwrap().1, 99);
    for (caption, _) in &pts {
        assert_eq!(caption, "0:00", "fps=0 → all captions are 0:00");
    }
}

/// A 90-second clip at 30 fps (2700 frames) yields exactly 10
/// evenly-spaced picks — the count-based default. Indices are
/// `i × (total-1) / (cap-1) = i × 299.888…` rounded to integers;
/// captions are M:SS timestamps derived from `idx / fps`.
#[test]
fn build_capture_points_ten_evenly_spaced_for_short_video() {
    // 90 s * 30 fps = 2700 frames
    let pts = build_capture_points(2700, 90.0, 30, 1, MAX_CAPTURE_POINTS);
    assert_eq!(pts.len(), MAX_CAPTURE_POINTS, "must hit 10-default");
    assert_eq!(pts.first().unwrap().1, 0, "frame 0 always included");
    assert_eq!(
        pts.last().unwrap().1,
        2699,
        "literal last frame always included"
    );
    // Expected index distribution for total=2700, cap=10:
    // step = 2699/9 ≈ 299.888 → [0, 300, 600, 900, 1200,
    // 1499, 1799, 2099, 2399, 2699].
    let expect_idxs = [0, 300, 600, 900, 1200, 1499, 1799, 2099, 2399, 2699];
    for (i, expected) in expect_idxs.iter().enumerate() {
        assert_eq!(
            pts[i].1, *expected,
            "pts[{i}].1 = {} != {expected}",
            pts[i].1
        );
    }
    // Captions: t = idx / 30 → exact values "0:00", "0:10", "0:20",
    // "0:30", "0:40", "0:50" for the first six (idx multiples of
    // 30 land on whole seconds). For idx 1799 / 2099 / 2399 the
    // raw t is 59.97s / 69.97s / 79.97s which `format_timestamp`'s
    // `.round()` (away from zero) lifts to next minute: "1:00",
    // "1:10", "1:20". The final idx 2699 lands on exactly 90.0s
    // → "1:30". This off-by-one drift on the rounding boundary is
    // a property of `format_timestamp`, NOT a bug in the picker —
    // the picker always produces the literal `idx` and the caption
    // is purely a derived label for the `<figcaption>` row.
    let expect_captions = [
        "0:00", "0:10", "0:20", "0:30", "0:40", "0:50", "1:00", "1:10", "1:20", "1:30",
    ];
    for (i, expected) in expect_captions.iter().enumerate() {
        assert_eq!(
            pts[i].0, *expected,
            "pts[{i}].0 = {:?} != {expected:?}",
            pts[i].0
        );
    }
}

/// A 2-hour clip (7200 s, 216_000 frames @ 30 fps) yields
/// EXACTLY 10 captures — the count-based cap doesn't depend on
/// video length, so long videos get the same coverage as short
/// ones. The "<= 10" property is locked here so a future
/// regression that re-introduces a time-interval / MAX_CAPTURE_POINTS
/// floor isn't accepted.
#[test]
fn build_capture_points_caps_at_ten_for_long_video() {
    // 2 h * 30 fps = 216_000 frames
    let pts = build_capture_points(216_000, 7200.0, 30, 1, MAX_CAPTURE_POINTS);
    assert_eq!(pts.len(), MAX_CAPTURE_POINTS, "got {:?}", pts);
    assert!(pts.len() >= 2, "need at least 2 points");
    // First and last must be at the literal frame boundaries.
    assert_eq!(pts.first().unwrap().1, 0);
    assert_eq!(pts.last().unwrap().1, 216_000 - 1);
    // Indices strictly increasing.
    for win in pts.windows(2) {
        assert!(win[1].1 > win[0].1);
    }
}

/// Caption format pin: M:SS labels come from `idx / fps`, e.g.
/// `"0:30"` corresponds to idx 900 with fps=30. The new
/// count-based picker spreads picks evenly across `[0, total-1]`,
/// so the 0:30 mark lands on idx 600 in the 60-s clip (1800
/// frames @ 30 fps) — a different idx than the old 30-s-interval
/// rule but the same `0:30` caption. The contract pinned here
/// is the caption-vs-idx pairing, not the index spacing.
#[test]
fn build_capture_points_caption_format() {
    // 60 s at 30 fps = 1800 frames → 10 evenly-spaced picks.
    // step = 1799/9 ≈ 199.888 → idxs [0, 200, 400, 600, 800,
    // 999, 1199, 1399, 1599, 1799].
    let pts = build_capture_points(1800, 60.0, 30, 1, MAX_CAPTURE_POINTS);
    assert_eq!(pts.len(), MAX_CAPTURE_POINTS);
    // The "0:30" caption corresponds to idx 600 in this layout
    // (idx 600 / 30 fps = 20.0 s → "0:20"; ids at idx 0, 200,
    // 400, 600, 800 → caps 0:00, 0:07, 0:13, 0:20, 0:27).
    let expect_first_captions = ["0:00", "0:07", "0:13", "0:20", "0:27"];
    for (i, expected) in expect_first_captions.iter().enumerate() {
        assert_eq!(
            pts[i].0, *expected,
            "pts[{i}].0 = {:?} != {expected:?}",
            pts[i].0
        );
    }
    // And the full caption<->idx map pins the contract:
    for (caption, idx) in &pts {
        let expected_t = (*idx as f64) / 30.0;
        let expected_caption = format_timestamp(expected_t);
        assert_eq!(*caption, expected_caption, "idx {idx} caption drift");
    }
}

/// When `per_gop_stats` is non-empty, the report emits the
/// Per-GOP section with aggregate stats (mean/min/max/stddev)
/// and a detail table (capped at 50 rows). When it's empty,
/// the section AND its nav link are both suppressed.
#[test]
fn render_per_gop_section_emits_when_present_and_suppresses_when_empty() {
    // Empty case: section suppressed, no nav link.
    let mut ctx = make_full_layout_ctx();
    ctx.output.per_gop_stats = vec![];
    let html = render_report_html(&ctx);
    assert!(!html.contains("Per-GOP size"), "empty: section suppressed");
    assert!(
        !html.contains("href=\"#per-gop\""),
        "empty: nav link suppressed"
    );

    // Non-empty case: 3 GOPs of varying size.
    ctx.output.per_gop_stats = vec![
        zmbc_core::GopStat::new(600, 30_000, 15_000),
        zmbc_core::GopStat::new(600, 45_000, 15_000),
        zmbc_core::GopStat::new(123, 9_000, 3_000), // trailing GOP, smaller
    ];
    let html = render_report_html(&ctx);
    assert!(html.contains("Per-GOP size"), "non-empty: section present");
    assert!(
        html.contains("href=\"#per-gop\""),
        "non-empty: nav link present"
    );
    // Aggregate stats rendered (mean/min/max/stddev labels).
    assert!(html.contains("Mean frame size"));
    assert!(html.contains("Min frame size"));
    assert!(html.contains("Max frame size"));
    assert!(html.contains("Stddev frame size"));
    // Detail table header + all 3 GOPs present.
    assert!(html.contains("GOP #"));
    assert!(html.contains("Avg frame size"));
    // Resolution + pixel format columns are part of the header.
    assert!(html.contains("Resolution"));
    assert!(html.contains("Pix fmt"));
    // Total frames = 600 + 600 + 123 = 1323.
    assert!(html.contains("1323"), "total frames in aggregates");
    // Total video bytes = 30000 + 45000 + 9000 = 84000.
    assert!(html.contains("84000"), "total video bytes in aggregates");
}

/// The Per-GOP detail table renders each GOP's own resolution +
/// pixel format (from `GopStat::gop_width`/`gop_height`/`gop_pixel_format`)
/// — the per-GOP variants case where heterogeneous inputs vary per GOP.
/// Synthetic stats with unknown dims show an em-dash for both.
#[test]
fn per_gop_table_renders_resolution_and_pixel_format() {
    let mut ctx = make_full_layout_ctx();
    use zmbc_core::GopStat;
    ctx.output.per_gop_stats = vec![
        GopStat::new_with_variants(
            10,
            1_000,
            500,
            320,
            200,
            PixelFormat::Rgb888 as u8,
            60,
            1,
            0,
        ),
        GopStat::new_with_variants(10, 2_000, 500, 96, 72, PixelFormat::Rgb555 as u8, 60, 1, 0),
    ];
    let html = render_report_html(&ctx);
    // Per-GOP rows carry their own resolution + format.
    assert!(html.contains("320×200"), "row 0 resolution");
    assert!(html.contains("96×72"), "row 1 resolution (variants concat)");
    assert!(html.contains("RGB888"), "row 0 pixel format");
    assert!(html.contains("RGB555"), "row 1 pixel format");
    // Aspect ratio column mirrors each GOP's dims (gcd-reduced).
    assert!(html.contains("<th>Aspect</th>"), "Aspect column header");
    assert!(html.contains("8:5"), "row 0 aspect 320×200 → 8:5");
    assert!(html.contains("4:3"), "row 1 aspect 96×72 → 4:3");
    // A synthetic stat with unknown dims renders an em-dash, not 0x0.
    let mut ctx2 = make_full_layout_ctx();
    ctx2.output.per_gop_stats = vec![GopStat::new(10, 1_000, 500)]; // no dims/pf populated
    let html2 = render_report_html(&ctx2);
    assert!(!html2.contains("0×0"), "unknown dims must not render 0×0");
    // The unknown-dims row shows em-dashes for resolution + aspect + pix
    // fmt. Asserted at the row level, not a whole-document scan: the
    // report's generated timestamp (12:00:00Z) legitimately contains
    // "0:0" and would otherwise false-positive.
    assert!(
        html2.contains("<td>—</td><td>—</td><td>—</td>"),
        "unknown dims render em-dash resolution, aspect AND pix fmt"
    );
}

/// The terminal (non-HTML) per-GOP summary mirrors the HTML
/// detail table — each GOP's own resolution + pixel format from its
/// lead-in, in plain text for the encode stdout. Empty stats (no
/// footer index) produce an empty string so the caller can skip the
/// block entirely. Synthetic stats with unknown dims/pf show an
/// em-dash, never 0×0.
#[test]
fn render_per_gop_terminal_summary_lists_resolution_and_pixel_format() {
    use zmbc_core::GopStat;
    let stats = vec![
        GopStat::new_with_variants(
            10,
            1_000,
            500,
            320,
            200,
            PixelFormat::Rgb888 as u8,
            60,
            1,
            0,
        ),
        GopStat::new_with_variants(10, 2_000, 500, 96, 72, PixelFormat::Rgb555 as u8, 60, 1, 0),
    ];
    let s = render_per_gop_terminal_summary(&stats, &[None, Some((640, 400, 320, 200))]);
    assert!(s.contains("Per-GOP detail"), "section heading");
    assert!(s.contains("GOP #"), "column header");
    assert!(s.contains("Resolution"), "column header");
    assert!(s.contains("Zoom"), "zoom column header");
    assert!(s.contains("Aspect"), "column header");
    assert!(s.contains("Pix fmt"), "column header");
    assert!(s.contains("320×200"), "row 0 resolution");
    assert!(s.contains("96×72"), "row 1 resolution (variants concat)");
    assert!(s.contains("8:5"), "row 0 aspect 320×200 → 8:5");
    assert!(s.contains("4:3"), "row 1 aspect 96×72 → 4:3");
    assert!(s.contains("RGB888"), "row 0 pixel format");
    assert!(s.contains("RGB555"), "row 1 pixel format");
    assert!(
        s.contains("2× (640×400→320×200)"),
        "row 1 zoom note: downscaled to the DOS base"
    );
    assert!(
        s.contains("0") && s.contains("10"),
        "GOP index + frame count rows present"
    );

    // Unknown dims/pf (synthetic/legacy stats) render an em-dash,
    // never 0×0 / a bogus pf number; empty zoom notes → em-dash too.
    let s2 = render_per_gop_terminal_summary(&[GopStat::new(10, 1_000, 500)], &[]);
    assert!(!s2.contains("0×0"), "unknown dims must not render 0×0");
    assert!(
        !s2.contains("0:0"),
        "unknown dims must not render aspect 0:0"
    );
    assert!(s2.contains("—"), "unknown dims/pf render an em-dash");

    // Empty stats (no seek index) → empty string.
    assert_eq!(render_per_gop_terminal_summary(&[], &[]), "");
}

/// The Per-GOP detail table's Zoom column surfaces the encode-time
/// integer-zoom decisions — "2× (640×400 → 320×200)" for a downscaled GOP,
/// an em-dash when the GOP kept its source resolution (or no notes exist).
#[test]
fn per_gop_table_renders_zoom_notes() {
    use zmbc_core::GopStat;
    let mut ctx = make_full_layout_ctx();
    ctx.output.per_gop_stats = vec![
        GopStat::new_with_variants(
            10,
            1_000,
            500,
            640,
            400,
            PixelFormat::Rgb888 as u8,
            60,
            1,
            0,
        ),
        GopStat::new_with_variants(
            10,
            2_000,
            500,
            320,
            200,
            PixelFormat::Rgb888 as u8,
            60,
            1,
            0,
        ),
        GopStat::new_with_variants(
            10,
            3_000,
            500,
            320,
            200,
            PixelFormat::Rgb888 as u8,
            60,
            1,
            0,
        ),
    ];
    ctx.per_gop_zoom = vec![
        None,                       // GOP 0 kept 640×400 (e.g. solid intro)
        Some((640, 400, 320, 200)), // GOP 1 downscaled 2× to the DOS base
        Some((640, 400, 320, 200)), // GOP 2 downscaled 2×
    ];
    let html = render_report_html(&ctx);
    assert!(html.contains("<th>Zoom</th>"), "Zoom column header");
    assert!(
        html.contains("2× (640×400 → 320×200)"),
        "zoomed GOPs show source → base with the ratio"
    );
    assert!(
        html.contains("<td>—</td><td>8:5</td>"),
        "native GOP's zoom cell renders an em-dash before its aspect"
    );

    // No encode-time notes (e.g. a report built without the zoom vote):
    // the column still renders, every cell an em-dash — no panic.
    let mut ctx2 = make_full_layout_ctx();
    ctx2.output.per_gop_stats = vec![GopStat::new_with_variants(
        10,
        1_000,
        500,
        640,
        400,
        PixelFormat::Rgb888 as u8,
        60,
        1,
        0,
    )];
    let html2 = render_report_html(&ctx2);
    assert!(html2.contains("<th>Zoom</th>"));
    assert!(
        html2.contains("<td>640×400</td><td>—</td>"),
        "no notes → zoom cell is an em-dash"
    );
}

/// With the cap dropped, the detail table renders ALL GOPs (no
/// "Showing first 50 of N" note) and the chart is emitted above
/// in inline-SVG form. A 60-GOP fixture shows 60 detail rows AND
/// 60 chart bars — both components stay in sync.
#[test]
fn render_per_gop_section_shows_all_gops_with_chart() {
    let mut ctx = make_full_layout_ctx();
    // Generate 60 GOPs ~ten frames each, ~1 KiB each.
    ctx.output.per_gop_stats = (0..60)
        .map(|i| zmbc_core::GopStat::new(10, 1_000 + i as u32, 500))
        .collect();
    let html = render_report_html(&ctx);
    // Aggregate GOP count row still shows 60.
    assert!(html.contains("<td>60</td>"), "aggregate row");
    // The OLD cap note must NOT appear anywhere — the cap was dropped.
    assert!(
        !html.contains("Showing first 50 of 60 GOPs"),
        "old cap note must NOT appear"
    );
    assert!(
        !html.contains("keeps the table manageable"),
        "old cap note must NOT appear"
    );
    // ALL 60 GOPs in the detail table (the cap was dropped, not just raised).
    let tbody_start = html.find("<tbody>").unwrap();
    let tbody_end = html[tbody_start..].find("</tbody>").unwrap() + tbody_start;
    let tbody = &html[tbody_start..tbody_end];
    let row_count = tbody.matches("<tr>").count();
    assert_eq!(row_count, 60, "all 60 GOPs in detail table (no cap)");
    // The chart is present in inline-SVG form.
    assert!(html.contains("<svg"), "chart SVG emitted");
    assert!(
        html.contains("class=\"chart-bar\""),
        "chart-bar elements emitted"
    );
    let bar_count = html.matches("class=\"chart-bar\"").count();
    assert_eq!(bar_count, 60, "60 bars in the chart (one per GOP)");
    // Mean line overlay present.
    assert!(html.contains("class=\"chart-mean\""), "mean line emitter");
    assert!(html.contains(">mean "), "mean label in chart");
    // All 60 GOPs footnote present.
    assert!(
        html.contains("All 60 GOPs shown above"),
        "all-GOPs footnote"
    );
}

/// Chart emits one bar per non-zero GOP. Zero-byte GOPs are
/// skipped (no invisible 0-height `<rect>` pollution that would
/// confuse hover-tooltip cursor state).
#[test]
fn render_per_gop_chart_svg_skips_zero_byte_gops() {
    let stats: Vec<zmbc_core::GopStat> = vec![
        zmbc_core::GopStat::new(10, 1_000, 500),
        zmbc_core::GopStat::new(10, 0, 0), // zero-byte → skipped
        zmbc_core::GopStat::new(10, 2_000, 500),
        zmbc_core::GopStat::new(10, 0, 0), // zero-byte → skipped
        zmbc_core::GopStat::new(10, 3_000, 500),
    ];
    let svg = render_per_gop_chart_svg(&stats, None);
    let bar_count = svg.matches("class=\"chart-bar\"").count();
    assert_eq!(bar_count, 3, "only 3 actual bars, zero-byte GOPs skipped");
    assert!(svg.contains("<title>GOP 0 video:"), "first bar tooltip");
    assert!(
        svg.contains("<title>GOP 2 video:"),
        "GOP 2 tooltip (3rd non-zero)"
    );
    assert!(
        svg.contains("<title>GOP 4 video:"),
        "GOP 4 tooltip (last non-zero)"
    );
    // No bar for the zero-byte GOPs at indices 1 or 3.
    assert!(
        !svg.contains("<title>GOP 1"),
        "no tooltip for zero-byte GOP 1"
    );
    assert!(
        !svg.contains("<title>GOP 3"),
        "no tooltip for zero-byte GOP 3"
    );
}

/// Empty per_gop_stats returns an empty string — the caller's
/// `render_report_html` dispatcher already suppresses the section
/// in that case, but the helper belt-and-suspenders also returns
/// empty so it's safe to call unconditionally.
#[test]
fn render_per_gop_chart_svg_empty_when_no_gops() {
    let svg = render_per_gop_chart_svg(&[], None);
    assert_eq!(svg, "");
}

/// Single-GOP source renders exactly one full-width bar plus a
/// mean line that visually coincides with the bar top (only
/// data point, mean equals value). Tooltip must surface the
/// exact byte count.
#[test]
fn render_per_gop_chart_svg_handles_single_gop() {
    let stats = vec![zmbc_core::GopStat::new(100, 12_345, 2_500)];
    let svg = render_per_gop_chart_svg(&stats, None);
    assert!(svg.contains("<svg"), "SVG wrapper");
    assert_eq!(svg.matches("class=\"chart-bar\"").count(), 1, "one bar");
    assert!(
        svg.contains("<title>GOP 0 video: 12345"),
        "tooltip surfaces exact byte count"
    );
    assert!(svg.contains("class=\"chart-mean\""), "mean line present");
}

/// Per-GOP pixel formats: when a heterogeneous concat mixes
/// formats (≥2 distinct `gop_pixel_format` bytes), each bar's video
/// segment gets a per-format CSS class + a format tag in its tooltip,
/// and a format legend is emitted below the SVG.
#[test]
fn render_per_gop_chart_svg_colors_bars_by_pixel_format_when_mixed() {
    use zmbc_core::GopStat;
    let mut stats = vec![
        GopStat::new(10, 1_000, 500),
        GopStat::new(10, 2_000, 500),
        GopStat::new(10, 3_000, 500),
    ];
    stats[0].gop_pixel_format = PixelFormat::Pal8 as u8;
    stats[1].gop_pixel_format = PixelFormat::Rgb565 as u8;
    stats[2].gop_pixel_format = PixelFormat::Xrgb8888 as u8;
    let svg = render_per_gop_chart_svg(&stats, None);
    // Per-format bar classes present.
    assert!(
        svg.contains("class=\"chart-bar chart-bar-pf-pal8\""),
        "pal8 bar class"
    );
    assert!(
        svg.contains("class=\"chart-bar chart-bar-pf-rgb565\""),
        "rgb565 bar class"
    );
    assert!(
        svg.contains("class=\"chart-bar chart-bar-pf-xrgb8888\""),
        "xrgb8888 bar class"
    );
    // Tooltips carry the format name.
    assert!(
        svg.contains("<title>GOP 0 video (Pal8): 1000"),
        "pal8 tooltip"
    );
    assert!(
        svg.contains("<title>GOP 2 video (XRGB8888): 3000"),
        "xrgb8888 tooltip"
    );
    // Legend emitted, listing every distinct format.
    assert!(
        svg.contains("Video bars colored by GOP pixel format"),
        "format legend present"
    );
    assert!(svg.contains("</span>Pal8"), "legend names pal8");
    assert!(svg.contains("</span>RGB565"), "legend names rgb565");
    assert!(svg.contains("</span>XRGB8888"), "legend names xrgb8888");
    // Swatch colors match the per-format fills.
    assert!(svg.contains("background:#4a78c8"), "pal8 swatch color");
    assert!(svg.contains("background:#c8a04a"), "rgb565 swatch color");
    assert!(svg.contains("background:#9a6ae8"), "xrgb8888 swatch color");
}

/// Uniform pixel format (all GOPs share one format, or the stats never
/// populated the field — `0`) keeps the classic single-blue chart:
/// plain `chart-bar` classes, no per-format classes, no legend.
#[test]
fn render_per_gop_chart_svg_single_color_when_uniform_format() {
    use zmbc_core::GopStat;
    // All GOPs share the same format → no per-format coloring.
    let mut stats = vec![GopStat::new(10, 1_000, 500), GopStat::new(10, 2_000, 500)];
    stats[0].gop_pixel_format = PixelFormat::Rgb565 as u8;
    stats[1].gop_pixel_format = PixelFormat::Rgb565 as u8;
    let svg = render_per_gop_chart_svg(&stats, None);
    assert_eq!(
        svg.matches("class=\"chart-bar\"").count(),
        2,
        "two plain bars"
    );
    assert!(
        !svg.contains("chart-bar-pf-"),
        "no per-format classes when uniform"
    );
    assert!(
        !svg.contains("Video bars colored by GOP pixel format"),
        "no legend when uniform"
    );
    // Unknown formats (0) are treated as uniform too.
    let unknown = vec![GopStat::new(10, 1_000, 500)];
    let svg2 = render_per_gop_chart_svg(&unknown, None);
    assert_eq!(svg2.matches("class=\"chart-bar\"").count(), 1);
    assert!(
        !svg2.contains("chart-bar-pf-"),
        "unknown pf stays single-color"
    );
    assert!(
        !svg2.contains("Video bars colored by GOP pixel format"),
        "unknown pf: no legend"
    );
}

/// In multi-format files, a GOP whose pixel format is unknown (0,
/// synthetic/legacy stats) must NOT produce a duplicate `chart-bar
/// chart-bar` class — it falls back to the plain single class.
#[test]
fn render_per_gop_chart_svg_unknown_gop_in_multi_pf_stays_single_class() {
    use zmbc_core::GopStat;
    let mut stats = vec![GopStat::new(10, 1_000, 500), GopStat::new(10, 2_000, 500)];
    // GOP 0 carries a format; GOP 1 is unknown (0) → multi-pf is true
    // (one distinct format), but the unknown bar must keep one class.
    stats[0].gop_pixel_format = PixelFormat::Rgb565 as u8;
    let svg = render_per_gop_chart_svg(&stats, None);
    assert!(
        svg.contains("class=\"chart-bar\""),
        "plain class present for unknown-format GOP"
    );
    assert!(
        !svg.contains("chart-bar chart-bar"),
        "no duplicate chart-bar class"
    );
}

/// When a multi-res concat varies per-GOP dimensions (≥2 distinct
/// non-zero `gop_width`×`gop_height` pairs at a uniform pixel format),
/// each bar's video segment gets a per-resolution CSS class + a
/// `WxH` tag in its tooltip, and a resolution legend is emitted below
/// the SVG.
#[test]
fn render_per_gop_chart_svg_colors_bars_by_resolution_when_multi_res() {
    use zmbc_core::GopStat;
    let mut stats = vec![
        GopStat::new(10, 1_000, 500),
        GopStat::new(10, 2_000, 500),
        GopStat::new(10, 3_000, 500),
    ];
    // Same pixel format on every GOP (uniform) — only the dims vary.
    stats[0].gop_pixel_format = PixelFormat::Rgb565 as u8;
    stats[1].gop_pixel_format = PixelFormat::Rgb565 as u8;
    stats[2].gop_pixel_format = PixelFormat::Rgb565 as u8;
    stats[0].gop_width = 320;
    stats[0].gop_height = 200;
    stats[1].gop_width = 640;
    stats[1].gop_height = 400;
    stats[2].gop_width = 320; // same as GOP 0 → same class
    stats[2].gop_height = 200;
    let svg = render_per_gop_chart_svg(&stats, None);
    // Per-resolution bar classes, indexed by first-seen order.
    assert!(
        svg.contains("class=\"chart-bar chart-bar-res-0\""),
        "first-seen 320x200 → res-0"
    );
    assert!(
        svg.contains("class=\"chart-bar chart-bar-res-1\""),
        "second-seen 640x400 → res-1"
    );
    // Same resolution reuses the same class (2 bars share res-0).
    assert_eq!(
        svg.matches("chart-bar-res-0").count(),
        2,
        "two 320x200 bars share the res-0 class"
    );
    // Tooltips carry the resolution tag.
    assert!(
        svg.contains("<title>GOP 0 video (320×200): 1000"),
        "GOP 0 tooltip with resolution"
    );
    assert!(
        svg.contains("<title>GOP 1 video (640×400): 2000"),
        "GOP 1 tooltip with resolution"
    );
    // Resolution legend emitted, listing every distinct dims pair.
    assert!(
        svg.contains("Video bars colored by GOP resolution"),
        "resolution legend present"
    );
    assert!(svg.contains("</span>320×200"), "legend names 320x200");
    assert!(svg.contains("</span>640×400"), "legend names 640x400");
    // Swatch color matches the first palette entry (must equal the CSS fill).
    assert!(svg.contains("background:#d85a4a"), "first swatch color");
}

/// Pixel format + resolution combined: when a heterogeneous concat varies BOTH per-GOP
/// pixel formats AND per-GOP resolutions, bars are colored by the combined
/// (format × resolution) variant. Tooltips and the legend carry the
/// combined label (e.g. `Pal8 320×200`).
#[test]
fn render_per_gop_chart_svg_colors_bars_by_variant_when_multi_res_and_multi_pf() {
    use zmbc_core::GopStat;
    let mut stats = vec![
        GopStat::new(10, 1_000, 500),
        GopStat::new(10, 2_000, 500),
        GopStat::new(10, 3_000, 500),
    ];
    // Two formats × two dims — a genuinely heterogeneous concat.
    stats[0].gop_pixel_format = PixelFormat::Pal8 as u8;
    stats[0].gop_width = 320;
    stats[0].gop_height = 200;
    stats[1].gop_pixel_format = PixelFormat::Pal8 as u8;
    stats[1].gop_width = 640;
    stats[1].gop_height = 400;
    stats[2].gop_pixel_format = PixelFormat::Rgb565 as u8;
    stats[2].gop_width = 320;
    stats[2].gop_height = 200;
    let svg = render_per_gop_chart_svg(&stats, None);
    // Per-variant classes, first-seen order: (Pal8,320x200)=var-0,
    // (Pal8,640x400)=var-1, (Rgb565,320x200)=var-2.
    assert!(
        svg.contains("class=\"chart-bar chart-bar-var-0\""),
        "(Pal8,320x200) → var-0"
    );
    assert!(
        svg.contains("class=\"chart-bar chart-bar-var-1\""),
        "(Pal8,640x400) → var-1"
    );
    assert!(
        svg.contains("class=\"chart-bar chart-bar-var-2\""),
        "(Rgb565,320x200) → var-2"
    );
    // Tooltips carry the combined (format × resolution) tag.
    assert!(
        svg.contains("<title>GOP 0 video (Pal8 320×200): 1000"),
        "GOP 0 combined tooltip"
    );
    assert!(
        svg.contains("<title>GOP 2 video (RGB565 320×200): 3000"),
        "GOP 2 combined tooltip"
    );
    // Combined legend text + labels.
    assert!(
        svg.contains("Video bars colored by GOP variant (pixel format × resolution)"),
        "combined legend present"
    );
    assert!(
        svg.contains("</span>Pal8 320×200"),
        "legend labels Pal8 320x200"
    );
    assert!(
        svg.contains("</span>RGB565 320×200"),
        "legend labels RGB565 320x200"
    );
}

/// A multi-res file whose GOPs all share one resolution (or the stats
/// never populated dims — `0×0`) keeps the classic single-blue chart:
/// plain `chart-bar` classes, no resolution classes, no legend.
#[test]
fn render_per_gop_chart_svg_single_color_when_uniform_resolution() {
    use zmbc_core::GopStat;
    // All GOPs share one resolution → no resolution coloring.
    let mut stats = vec![GopStat::new(10, 1_000, 500), GopStat::new(10, 2_000, 500)];
    stats[0].gop_width = 320;
    stats[0].gop_height = 200;
    stats[1].gop_width = 320;
    stats[1].gop_height = 200;
    let svg = render_per_gop_chart_svg(&stats, None);
    assert_eq!(
        svg.matches("class=\"chart-bar\"").count(),
        2,
        "two plain bars"
    );
    assert!(
        !svg.contains("chart-bar-res-"),
        "no resolution classes when uniform"
    );
    assert!(
        !svg.contains("Video bars colored by GOP resolution"),
        "no resolution legend when uniform"
    );
    // Unknown dims (0×0, synthetic stats) are treated as uniform too.
    let unknown = vec![GopStat::new(10, 1_000, 500)];
    let svg2 = render_per_gop_chart_svg(&unknown, None);
    assert_eq!(svg2.matches("class=\"chart-bar\"").count(), 1);
    assert!(
        !svg2.contains("chart-bar-res-"),
        "unknown dims stays single-color"
    );
    assert!(
        !svg2.contains("Video bars colored by GOP resolution"),
        "unknown dims: no resolution legend"
    );
}

/// In a genuinely multi-res file (≥2 distinct dims pairs), a GOP whose
/// dims are unknown (0×0, synthetic / legacy stats) must NOT produce a
/// duplicate `chart-bar chart-bar` class — it falls back to the plain
/// single class while the known-dims GOPs still get `chart-bar-res-*`
/// (same guard as the multi-format unknown-GOP case).
#[test]
fn render_per_gop_chart_svg_unknown_gop_in_multi_res_stays_single_class() {
    use zmbc_core::GopStat;
    let mut stats = vec![
        GopStat::new(10, 1_000, 500),
        GopStat::new(10, 2_000, 500),
        GopStat::new(10, 3_000, 500),
    ];
    // Two distinct dims pairs (multi-res is TRUE) + one unknown-dims GOP.
    stats[0].gop_width = 320;
    stats[0].gop_height = 200;
    stats[1].gop_width = 640;
    stats[1].gop_height = 400;
    // GOP 2 keeps (0,0) — unknown dims.
    let svg = render_per_gop_chart_svg(&stats, None);
    // Known-dims GOPs get resolution classes…
    assert!(
        svg.contains("class=\"chart-bar chart-bar-res-0\""),
        "known-dims GOP gets a resolution class"
    );
    assert!(
        svg.contains("chart-bar-res-1"),
        "second resolution class present"
    );
    // …and the unknown-dims GOP keeps exactly ONE class (no duplicate).
    // NB: the known-dims bars legitimately contain the substring
    // `chart-bar chart-bar` (e.g. `chart-bar chart-bar-res-0`), so the
    // duplicate guard must match the exact `class="chart-bar chart-bar"`.
    assert!(
        svg.contains("class=\"chart-bar\""),
        "plain class present for unknown-dims GOP"
    );
    assert!(
        !svg.contains("class=\"chart-bar chart-bar\""),
        "no duplicate chart-bar class"
    );
}

/// Files with more distinct resolutions than palette entries (8) must keep
/// bars and legend swatches in sync: the bar class index and the legend
/// swatch color both cycle by the same count (`RES_VARIANT_COUNT`). A
/// 9th distinct resolution must reuse the palette's first color in BOTH
/// places — never a bar that falls back to default blue while its legend
/// swatch shows the cycled color.
#[test]
fn render_per_gop_chart_svg_cycles_palette_beyond_eight_resolutions() {
    use zmbc_core::GopStat;
    // 9 GOPs, each a distinct resolution → 9 palette cycles (0..8 → 8 = 0).
    let mut stats: Vec<zmbc_core::GopStat> = Vec::new();
    for i in 0..9usize {
        let mut g = GopStat::new(10, (i as u32 + 1) * 1_000, 500);
        g.gop_width = 100 + i as u16;
        g.gop_height = 100;
        stats.push(g);
    }
    let svg = render_per_gop_chart_svg(&stats, None);
    // The 9th bar (index 8) cycles back to the first palette color's class.
    assert!(
        svg.contains("class=\"chart-bar chart-bar-res-0\""),
        "9th resolution reuses the first class (palette cycles)"
    );
    // Legend lists all 9 resolutions; the first and 9th share a swatch color.
    let first_swatch = "background:#d85a4a"; // palette[0]
    assert_eq!(
        svg.matches(first_swatch).count(),
        2,
        "first + 9th resolution share the palette[0] swatch"
    );
}

/// The Per-GOP *section* legend flips to the resolution / variant wording
/// when the file varies per-GOP dims, and stays with the classic
/// "▊ video" wording for uniform-res files.
#[test]
fn render_per_gop_section_legend_mentions_resolution_coloring_when_multi_res() {
    use zmbc_core::GopStat;
    let mut ctx = make_full_layout_ctx();

    // Resolution-only variation → "bar color = GOP resolution".
    let mut res = vec![GopStat::new(10, 1_000, 500), GopStat::new(10, 2_000, 500)];
    res[0].gop_pixel_format = PixelFormat::Pal8 as u8;
    res[1].gop_pixel_format = PixelFormat::Pal8 as u8;
    res[0].gop_width = 320;
    res[0].gop_height = 200;
    res[1].gop_width = 640;
    res[1].gop_height = 400;
    ctx.output.per_gop_stats = res;
    let html = render_report_html(&ctx);
    assert!(
        html.contains("bar color = GOP resolution"),
        "multi-res: section legend mentions per-resolution coloring"
    );

    // Format + resolution both vary → combined variant wording.
    let mut both = vec![GopStat::new(10, 1_000, 500), GopStat::new(10, 2_000, 500)];
    both[0].gop_pixel_format = PixelFormat::Pal8 as u8;
    both[0].gop_width = 320;
    both[0].gop_height = 200;
    both[1].gop_pixel_format = PixelFormat::Rgb565 as u8;
    both[1].gop_width = 640;
    both[1].gop_height = 400;
    ctx.output.per_gop_stats = both;
    let html2 = render_report_html(&ctx);
    assert!(
        html2.contains("bar color = GOP variant — pixel format × resolution"),
        "both vary: section legend mentions combined variant coloring"
    );

    // Uniform resolution (even with varying formats) → classic wording
    // without the resolution mention.
    let mut pf_only = vec![GopStat::new(10, 1_000, 500), GopStat::new(10, 2_000, 500)];
    pf_only[0].gop_pixel_format = PixelFormat::Pal8 as u8;
    pf_only[1].gop_pixel_format = PixelFormat::Rgb565 as u8;
    // dims left (0,0) — unknown, treated as uniform-res.
    ctx.output.per_gop_stats = pf_only;
    let html3 = render_report_html(&ctx);
    assert!(
        html3.contains("bar color = GOP pixel format"),
        "pf-only: section legend mentions per-format coloring"
    );
    assert!(
        !html3.contains("bar color = GOP resolution"),
        "pf-only: no resolution mention"
    );
}

/// The Per-GOP *section* legend flips to the "bar color = GOP pixel
/// format" wording when the file mixes formats, and stays with the
/// classic "▊ video" wording for uniform files.
#[test]
fn render_per_gop_section_legend_mentions_pixel_format_coloring_when_mixed() {
    use zmbc_core::GopStat;
    let mut ctx = make_full_layout_ctx();

    // Mixed formats → section legend calls out per-format coloring.
    let mut mixed = vec![GopStat::new(10, 1_000, 500), GopStat::new(10, 2_000, 500)];
    mixed[0].gop_pixel_format = PixelFormat::Pal8 as u8;
    mixed[1].gop_pixel_format = PixelFormat::Rgb565 as u8;
    ctx.output.per_gop_stats = mixed;
    let html = render_report_html(&ctx);
    assert!(
        html.contains("bar color = GOP pixel format"),
        "mixed: section legend mentions per-format coloring"
    );

    // Uniform format → classic wording, no per-format mention.
    let mut uniform = vec![GopStat::new(10, 1_000, 500), GopStat::new(10, 2_000, 500)];
    uniform[0].gop_pixel_format = PixelFormat::Pal8 as u8;
    uniform[1].gop_pixel_format = PixelFormat::Pal8 as u8;
    ctx.output.per_gop_stats = uniform;
    let html2 = render_report_html(&ctx);
    assert!(html2.contains("▊ video"), "uniform: classic video legend");
    assert!(
        !html2.contains("bar color = GOP pixel format"),
        "uniform: no per-format mention"
    );
}

/// `format_bytes_short` picks the largest unit that keeps the
/// value >= 1, falling back to raw bytes for tiny values. Used
/// for Y-axis tick labels, tooltips, and the mean label — getting
/// the unit boundary right keeps the chart readable across
/// orders of magnitude.
#[test]
fn format_bytes_short_picks_largest_fitting_unit() {
    assert_eq!(format_bytes_short(0), "0 B");
    assert_eq!(format_bytes_short(512), "512 B");
    assert_eq!(format_bytes_short(1023), "1023 B");
    assert_eq!(format_bytes_short(1024), "1.0 KiB");
    assert_eq!(format_bytes_short(1536), "1.5 KiB");
    assert_eq!(format_bytes_short(1024 * 1024), "1.0 MiB");
    assert_eq!(format_bytes_short(1024 * 1024 * 5 + 100 * 1024), "5.1 MiB");
    assert_eq!(format_bytes_short(1024u64 * 1024 * 1024), "1.0 GiB");
    assert_eq!(format_bytes_short(1024u64 * 1024 * 1024 * 3), "3.0 GiB");
}

/// `aspect_ratio_label` returns the human-readable label for the closed PAR enum. The label includes the byte value in parentheses so an audit reader can cross-check the on-disk stamp without leaving the report.
#[test]
fn aspect_ratio_label_pins_byte_value_per_label() {
    assert!(aspect_ratio_label(zmbc_core::PAR_SQUARE).contains("1:1"));
    assert!(aspect_ratio_label(zmbc_core::PAR_SQUARE).contains("0x00"));
    assert!(aspect_ratio_label(zmbc_core::PAR_4_3).contains("4:3"));
    assert!(aspect_ratio_label(zmbc_core::PAR_4_3).contains("0x01"));
    // Defensive branch for an unknown value (header reader
    // rejects this, but the helper shouldn't panic).
    assert_eq!(aspect_ratio_label(0x77), "unknown");
}

/// `display_dimensions` correctly applies the 4/3 stretch for PAR_4_3 (320×200 → ~427×200) and passes through unchanged for PAR_SQUARE.
#[test]
fn display_dimensions_applies_4_3_stretch_for_par_4_3() {
    let (dw, dh, ratio) = display_dimensions(320, 200, zmbc_core::PAR_SQUARE);
    assert_eq!(dw, 320);
    assert_eq!(dh, 200);
    assert_eq!(ratio, "1:1");
    let (dw, dh, ratio) = display_dimensions(320, 200, zmbc_core::PAR_4_3);
    assert_eq!(dw, 427);
    assert_eq!(dh, 200);
    assert!(ratio.contains("2.135"), "ratio = {ratio}");
    let (dw, dh, _ratio) = display_dimensions(640, 400, zmbc_core::PAR_4_3);
    assert_eq!(dw, 853);
    assert_eq!(dh, 400);
}

/// `display_dimensions` must not panic or emit a NaN/inf ratio
/// when the height is 0. The PAR_4_3 branch short-circuits the
/// `dw / dh` division and returns the literal "?" instead — both
/// `x/0 = ±inf` and `0/0 = NaN` are bad strings to surface in a
/// report. The header reader rejects height=0 today, so this is
/// defense-in-depth; the test pins the contract so a future
/// refactor can't silently drop the guard.
#[test]
fn display_dimensions_returns_question_mark_when_height_is_zero() {
    // PAR_4_3 + height=0: dw is still computable (width × 4/3),
    // but the ratio short-circuits to "?" because dw/dh = 427/0
    // would be ±inf.
    let (dw, dh, ratio) = display_dimensions(320, 0, zmbc_core::PAR_4_3);
    assert_eq!(dw, 427, "320 × 4/3 = 426.67, rounded = 427");
    assert_eq!(dh, 0);
    assert_eq!(
        ratio, "?",
        "PAR_4_3 + dh=0 must short-circuit to '?' (no NaN/inf string)"
    );

    // PAR_4_3 + both zero: same "?" short-circuit; dw is 0
    // because 0 × 4/3 = 0 (rounded). The 0/0 case is the one
    // that would have produced NaN before the guard existed.
    let (dw, dh, ratio) = display_dimensions(0, 0, zmbc_core::PAR_4_3);
    assert_eq!(dw, 0);
    assert_eq!(dh, 0);
    assert_eq!(
        ratio, "?",
        "PAR_4_3 + dw=0, dh=0 also short-circuits to '?' (no 0/0 = NaN)"
    );

    // Sanity: the non-degenerate PAR_4_3 path is unaffected by
    // the guard. If this assertion fails, the guard or the
    // rounding drifted, not just the degenerate case.
    let (_dw, _dh, ratio) = display_dimensions(320, 200, zmbc_core::PAR_4_3);
    assert_ne!(
        ratio, "?",
        "PAR_4_3 + dh>0 must produce a real ratio, got {ratio}"
    );
}

/// The Input section renders the PAR row with the human-readable label, computed display dimensions, and a fallback dash when the source had no PAR info.
#[test]
fn render_input_section_par_row_handles_all_three_cases() {
    // Case 1: source had PAR info (PAR_4_3, 320×200 DOS).
    let mut ctx = make_full_layout_ctx();
    ctx.input.display_aspect_ratio = Some(zmbc_core::PAR_4_3);
    let html = render_report_html(&ctx);
    assert!(
        html.contains("4:3 stretched (PAR_4_3, 0x01)"),
        "input section: PAR_4_3 label rendered"
    );
    assert!(
        html.contains("display ~427×200"),
        "input section: display dimensions computed for 4:3 stretch"
    );

    // Case 2: source had PAR info (PAR_SQUARE).
    ctx.input.display_aspect_ratio = Some(zmbc_core::PAR_SQUARE);
    let html = render_report_html(&ctx);
    assert!(
        html.contains("1:1 square (PAR_SQUARE, 0x00)"),
        "input section: PAR_SQUARE label rendered"
    );
    assert!(
        html.contains("display ~320×200"),
        "input section: display dimensions equal pixel dimensions for square"
    );

    // Case 3: source had no PAR info (ffprobe didn't expose it).
    ctx.input.display_aspect_ratio = None;
    let html = render_report_html(&ctx);
    assert!(
        html.contains("ffprobe SAR not yet parsed by the encoder"),
        "input section: dash fallback rendered when source PAR unknown"
    );
}

/// The Output section renders the PAR row from the header byte stamped at write time. The header reader rejects unknown PAR values, so we only need to test the two valid enum cases.
#[test]
fn render_output_section_par_row_uses_header_byte() {
    // Output with PAR_4_3 (DOS 320×200 capture, header stamped 0x01).
    let mut ctx = make_full_layout_ctx();
    ctx.output.display_aspect_ratio = zmbc_core::PAR_4_3;
    let html = render_report_html(&ctx);
    assert!(
        html.contains("4:3 stretched (PAR_4_3, 0x01)"),
        "output section: PAR_4_3 label rendered from header"
    );
    assert!(
        html.contains("display ~427×200"),
        "output section: display dimensions computed for 4:3 stretch"
    );

    // Output with PAR_SQUARE (modern 320×240 capture, header stamped 0x00).
    ctx.output.display_aspect_ratio = zmbc_core::PAR_SQUARE;
    let html = render_report_html(&ctx);
    assert!(
        html.contains("1:1 square (PAR_SQUARE, 0x00)"),
        "output section: PAR_SQUARE label rendered from header"
    );
}

/// Pin the count-based default: a 100-frame source yields
/// exactly 10 evenly-spaced captures, indexed [0, 11, 22, ...,
/// 99] (step = `(total-1) / (cap-1) = 99/9 = 11` is exact for
/// this size). The count must match `MAX_CAPTURE_POINTS` so a
/// regression that bumps (or accidentally drops) the cap
/// surfaces here rather than in a downstream HTML diff.
#[test]
fn build_capture_points_picks_ten_evenly_spaced_by_default() {
    // 100 frames @ 30 fps over ~3.333 s — exercises the "known
    // fps" path. duration chosen so source fps == derivable fps,
    // so captions come out at whole-second boundaries from idx.
    let pts = build_capture_points(100, 100.0 / 30.0, 30, 1, MAX_CAPTURE_POINTS);
    assert_eq!(pts.len(), MAX_CAPTURE_POINTS, "must hit 10-default");
    let idxs: Vec<usize> = pts.iter().map(|(_, i)| *i).collect();
    assert_eq!(idxs, vec![0, 11, 22, 33, 44, 55, 66, 77, 88, 99]);
}

/// Short clip (`total_frames <= MAX_CAPTURE_POINTS`) includes
/// every frame so the Captures section doesn't lose frames just
/// because the source is brief. A 5-frame source → 5 captures;
/// a 10-frame source → 10 captures (== the cap, exactly).
#[test]
fn build_capture_points_short_clip_includes_every_frame() {
    let pts = build_capture_points(5, 5.0 / 30.0, 30, 1, MAX_CAPTURE_POINTS);
    assert_eq!(pts.len(), 5, "≤ cap: every frame included");
    let idxs: Vec<usize> = pts.iter().map(|(_, i)| *i).collect();
    assert_eq!(idxs, vec![0, 1, 2, 3, 4]);
}

/// `--report-frames N` regression: when `count > total_frames`,
/// the picker MUST clamp to `total_frames` and include every
/// frame, NOT pad to N placeholder indices. The user explicitly
/// requested: `--report-frames 20` on a 5-frame source clamps
/// to 5 captures (one per frame), no padding to 20. This locks
/// the `cap.min(total_frames)` clamp in `build_capture_points`
/// so a future refactor can't silently reintroduce padding.
///
/// Note the contrast with `build_capture_points_short_clip_includes_every_frame`
/// (above): that test pins `count = MAX_CAPTURE_POINTS` with
/// `total_frames = 5`, so the "every frame" branch fires via
/// `count >= total_frames` regardless of the placeholder-pad
/// regression. THIS test pins the SAME behavior under a
/// `count > MAX_CAPTURE_POINTS` (10-default) scenario, where a
/// naive padding implementation would either panic (out-of-bounds
/// index) or repeat indices — the regression the user asked for.
#[test]
fn build_capture_points_clamps_to_total_when_count_exceeds_total() {
    let pts = build_capture_points(5, 5.0 / 30.0, 30, 1, 20);
    let idxs: Vec<usize> = pts.iter().map(|(_, i)| *i).collect();
    assert_eq!(
        idxs,
        vec![0, 1, 2, 3, 4],
        "20-requested on 5-frame source clamps to 5 picks (no padding)"
    );
    assert_eq!(pts.len(), 5, "len() matches total_frames, not count");
    // Captions still derived from source fps=30 — idx 0..4 / 30
    // ≈ 0s each → format_timestamp(0.0) = "0:00" for all 5.
    // (1/30 = 0.0333… rounds to 0; this pins the rounding drift so
    // a future `format_timestamp` change surfaces here.)
    for (caption, idx) in &pts {
        assert_eq!(*caption, "0:00", "idx {idx} caption at fps=30");
    }

    // Companion case: count == total_frames shouldn't be padded
    // either (count=5, total=5 → 5 picks; the cap is exactly the
    // total). Locks the `<=` vs `<` boundary around the
    // `cap >= total_frames` short-circuit.
    let pts = build_capture_points(5, 5.0 / 30.0, 30, 1, 5);
    assert_eq!(pts.len(), 5, "count == total still every frame");

    // Sanity: count = MAX_CAPTURE_POINTS + 1 on a much-larger
    // source DOES produce N picks (the clamp is just
    // `count.min(total_frames)`); verifies the plumbing direction
    // correctly: more captures, not fewer, when the source is
    // long enough.
    let pts = build_capture_points(500, 50.0, 30, 1, 20);
    assert_eq!(
        pts.len(),
        20,
        "20 > 10-default on a 500-frame source produces 20 picks"
    );
}

/// `count == 0` defensive fallback: when a programmatic caller
/// (or a misconfigured CLI passing `--report-frames 0`) supplies
/// `count = 0`, the picker MUST fall back to
/// [`MAX_CAPTURE_POINTS`]. Without this fallback, a `count = 0`
/// call would emit an empty `Captures` section and silently drop
/// the audit-only per-frame PNGs from the report. Equivalent to
/// the CLI default documented in `cli.rs`'s `--report-frames`
/// flag — both paths arrive at the same 10-pick effective cap.
///
/// [`MAX_CAPTURE_POINTS`]: MAX_CAPTURE_POINTS
#[test]
fn build_capture_points_count_zero_falls_back_to_max_capture_points() {
    let pts = build_capture_points(100, 10.0, 30, 1, 0);
    assert_eq!(
        pts.len(),
        MAX_CAPTURE_POINTS,
        "count=0 must fall back to MAX_CAPTURE_POINTS, NOT 0 picks"
    );
    // Sample edge cases (frame 0 + last frame always included).
    assert_eq!(pts.first().unwrap().1, 0);
    assert_eq!(pts.last().unwrap().1, 99);

    // Sanity: the fallback applies to other total_frames too —
    // a 5-frame source with count=0 falls back to MAX, but
    // cap.min(total_frames) still clamps to 5 picks (the
    // "every frame" short-circuit fires, same as the
    // user-requested `--report-frames 20` regression).
    let pts_short = build_capture_points(5, 5.0 / 30.0, 30, 1, 0);
    assert_eq!(
        pts_short.len(),
        5,
        "count=0 fallback still clamps to total_frames for short sources"
    );
}

/// Boundary case: exactly `MAX_CAPTURE_POINTS` frames (no
/// clipping, no interpolation needed). Should still produce 10
/// captures with index 0 through 9 — locks the boundary so a
/// future off-by-one in the `<` vs `<=` comparison surfaces.
#[test]
fn build_capture_points_at_max_boundary_includes_every_frame() {
    let pts = build_capture_points(MAX_CAPTURE_POINTS, 10.0 / 30.0, 30, 1, MAX_CAPTURE_POINTS);
    assert_eq!(pts.len(), MAX_CAPTURE_POINTS);
    let idxs: Vec<usize> = pts.iter().map(|(_, i)| *i).collect();
    assert_eq!(
        idxs,
        (0..MAX_CAPTURE_POINTS).collect::<Vec<_>>(),
        "every frame included"
    );
}

/// Helper: build a minimal-but-complete [`ReportContext`] for the
/// per-GOP rendering tests. Other sections get their normal data;
/// `per_gop_stats` is left empty so the per-GOP test can set it.
fn make_full_layout_ctx() -> ReportContext {
    ReportContext {
        input: InputStats {
            source_path: "/tmp/source.mkv".to_string(),
            container: Some("matroska,webm".to_string()),
            width: 320,
            height: 200,
            pixel_format_str: Some("yuv420p".to_string()),
            pixel_format_zmbc: Some(PixelFormat::Rgb565),
            framerate_num: 5012,
            framerate_den: 100,
            has_audio: true,
            audio_codec: Some("aac".to_string()),
            audio_sample_rate: 44_100,
            audio_channels: 2,
            duration_secs: 12.345,
            total_bitrate: Some(500_000),
            display_aspect_ratio: None,
        },
        output: OutputStats {
            output_path: "/tmp/demo.zmbc".to_string(),
            width: 320,
            height: 200,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            framerate_num: 5012,
            framerate_den: 100,
            audio_codec: "FLAC".to_string(),
            audio_sample_rate: 44_100,
            audio_channels: 2,
            audio_bits_per_sample: 16,
            frame_count: 1323,
            file_size_bytes: 84_000,
            gop_count: Some(3),
            stream_crc32c: Some(0xDEAD_BEEF),
            stream_crc_verified: true,
            mean_gop_size_bytes: Some(28_000),
            mean_kf_size_bytes: None,
            mean_df_size_bytes: None,
            per_gop_stats: vec![],
            display_aspect_ratio: zmbc_core::PAR_SQUARE,
            memory_estimate: None,
        },
        conversion: ConversionStats {
            frames: 1323,
            raw_bytes: 264_600_000,
            packed_bytes: 84_000,
            compression_ratio: 3150.0,
            encode_elapsed: std::time::Duration::from_millis(2500),
            gop_count: 3,
            mean_gop_bytes: 28_000,
        },
        snapshots: vec![],
        thumbgrid: None,
        per_gop_zoom: vec![],
        zidx_compaction_bytes: None,
        generated_at: Some("2026-07-11T12:00:00Z".to_string()),
    }
}
// ── ZIDX reservation note tests ──────────────────────────────────────────

/// The HTML report surfaces an encode-time ZIDX compaction note only when
/// the reservation actually had to be compacted (estimate-only input frame
/// count): `Some(n>0)` renders the legend line, `None` / `Some(0)` render
/// nothing.
#[test]
fn zidx_compaction_note_renders_only_when_compaction_ran() {
    // None (report built without encoder-side knowledge) → no note.
    let ctx = make_full_layout_ctx();
    let html = render_report_html(&ctx);
    assert!(
        !html.contains("ZIDX seek index: reservation compacted"),
        "no compaction knowledge → no note"
    );

    // Some(0) (exact reservation — the common case) → no note.
    let mut ctx = make_full_layout_ctx();
    ctx.zidx_compaction_bytes = Some(0);
    let html = render_report_html(&ctx);
    assert!(
        !html.contains("ZIDX seek index: reservation compacted"),
        "exact reservation → no note"
    );

    // Some(n>0) (estimate-only input, reservation compacted) → note with
    // the byte count.
    ctx.zidx_compaction_bytes = Some(5);
    let html = render_report_html(&ctx);
    assert!(
        html.contains("ZIDX seek index: reservation compacted by 5 padding byte(s)"),
        "compacted reservation → note with the byte count"
    );
}
// ── Thumbgrid tests ─────────────────────────────────────────────────────

/// Build a real 2-GOP chunked .zmbc fixture (vertical gradient keyframes
/// so the downscale path is exercised), mirroring the inspect-side fixture.
fn build_two_gop_fixture() -> Vec<u8> {
    use zmbc_core::{
        chunk::write_chunk, Framerate, GopAudioStream, GopBlock, HeaderFlags, ZmbzEncoder,
        INDEX_ENTRY_SIZE_AT_START, ZIDX_AT_START_COUNT_SIZE,
    };
    let width: u16 = 16;
    let height: u16 = 16;
    let pixel_format = PixelFormat::Rgb565;
    let compression = CompressionType::Zlib;
    let frames_per_gop: u16 = 4;

    let header = zmbc_core::ZmbcHeader {
        width,
        height,
        pixel_format,
        compression,
        audio_codec: zmbc_core::AudioCodec::None,
        audio_channels: 0,
        audio_sample_rate: 0,
        audio_bits_per_sample: 0,
        framerate: Framerate { num: 60, den: 1 },
        frame_count: 2 * frames_per_gop as u32,
        flags: HeaderFlags::EMPTY,
        display_aspect_ratio: zmbc_core::PAR_SQUARE,
        gop_count: 2,
    };

    let mut header_buf = Vec::new();
    header.write(&mut header_buf).unwrap();
    let header_content = header_buf[4..].to_vec();

    // Encode GOP blocks first — sizes are needed before the ZIDX.
    let mut encoder = ZmbzEncoder::new(width, height, pixel_format, compression);
    let mut gop_chunks: Vec<Vec<u8>> = Vec::new();
    let mut gop_sizes: Vec<u32> = Vec::new();
    for gop_idx in 0..2u8 {
        let mut frames: Vec<Vec<u8>> = Vec::with_capacity(frames_per_gop as usize);
        for _ in 0..frames_per_gop {
            let mut frame = Vec::with_capacity(width as usize * height as usize * 2);
            for y in 0..height {
                let c: u16 = (y << 11) | ((gop_idx as u16) << 5) | 0x1F;
                let bytes = c.to_le_bytes();
                for _ in 0..width {
                    frame.extend_from_slice(&bytes);
                }
            }
            frames.push(frame);
        }
        let slices: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        let video = encoder.encode_gop_atomic_video(&slices, None).unwrap();
        let block = GopBlock::with_audio(
            frames_per_gop,
            video,
            GopAudioStream::default(),
            width,
            height,
            0xFF,
        );
        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).unwrap();
        let chunk_size = (zmbc_core::chunk::CHUNK_HEADER_SIZE + block_bytes.len()) as u32;
        gop_sizes.push(chunk_size);
        gop_chunks.push(block_bytes);
    }

    let mut buf = Vec::new();
    write_chunk(&mut buf, b"ZMBC", &header_content).unwrap();

    // At-start ZIDX: u32 count + 5-byte entries.
    let mut zidx_content =
        Vec::with_capacity(ZIDX_AT_START_COUNT_SIZE + 2 * INDEX_ENTRY_SIZE_AT_START);
    zidx_content.extend_from_slice(&2u32.to_le_bytes());
    for &size in &gop_sizes {
        zidx_content.extend_from_slice(&size.to_le_bytes());
        zidx_content.push(frames_per_gop.min(u8::MAX as u16) as u8);
    }
    write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

    for block_bytes in &gop_chunks {
        write_chunk(&mut buf, b"GOP\0", block_bytes).unwrap();
    }
    buf
}

#[test]
fn build_thumbgrid_produces_avif_grid_with_cell_layout() {
    let bytes = build_two_gop_fixture();
    let dir = std::env::temp_dir();
    let src = dir.join("zmbc-report-thumbgrid-src.zmbc");
    std::fs::write(&src, &bytes).unwrap();

    let tg = super::build::build_thumbgrid(&src)
        .expect("thumbgrid build should succeed")
        .expect("2-GOP fixture must produce a grid");
    assert!(
        tg.data_url.starts_with("data:image/avif;base64,"),
        "{}",
        &tg.data_url[..40.min(tg.data_url.len())]
    );
    // Base64 payload decodes to a real AVIF (ftyp).
    let b64 = tg.data_url.split(',').nth(1).unwrap();
    let raw = STANDARD.decode(b64).unwrap();
    assert!(
        raw.windows(4).any(|w| w == b"avif"),
        "output should be AVIF"
    );
    assert_eq!(tg.total_gops, 2);
    assert_eq!(tg.cells.len(), 2);
    assert_eq!(tg.cells[0].gop_index, 0);
    assert_eq!(tg.cells[1].gop_index, 1);
    assert_eq!((tg.cells[0].col, tg.cells[0].row), (0, 0));
    assert_eq!((tg.cells[1].col, tg.cells[1].row), (1, 0));
    assert!(tg.cols >= 2 && tg.rows >= 1);
    assert!(tg.cell_w > 0 && tg.cell_h > 0);

    std::fs::remove_file(&src).ok();
}

#[test]
fn build_thumbgrid_returns_none_for_gopless_file() {
    // Header-only file: no GOP blocks → Ok(None).
    use zmbc_core::{chunk::write_chunk, Framerate, HeaderFlags, ZmbcHeader};
    let header = ZmbcHeader {
        width: 16,
        height: 16,
        pixel_format: PixelFormat::Rgb565,
        compression: CompressionType::Zlib,
        audio_codec: zmbc_core::AudioCodec::None,
        audio_channels: 0,
        audio_sample_rate: 0,
        audio_bits_per_sample: 0,
        framerate: Framerate { num: 60, den: 1 },
        frame_count: 0,
        flags: HeaderFlags::EMPTY,
        display_aspect_ratio: zmbc_core::PAR_SQUARE,
        gop_count: 0,
    };
    let mut header_buf = Vec::new();
    header.write(&mut header_buf).unwrap();
    let mut buf = Vec::new();
    write_chunk(&mut buf, b"ZMBC", &header_buf[4..]).unwrap();
    // At-start ZIDX with zero entries.
    let mut zidx_content = Vec::new();
    zidx_content.extend_from_slice(&0u32.to_le_bytes());
    write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

    let dir = std::env::temp_dir();
    let src = dir.join("zmbc-report-thumbgrid-empty.zmbc");
    std::fs::write(&src, &buf).unwrap();

    let tg = super::build::build_thumbgrid(&src).unwrap();
    assert!(tg.is_none(), "gopless file must yield Ok(None)");

    std::fs::remove_file(&src).ok();
}

#[test]
fn chart_embeds_thumbgrid_hover_dom() {
    // A chart rendered WITH a thumbgrid must carry data-gop attrs, the
    // JSON layout script, and the tooltip DOM; without one it must not.
    let stats = vec![
        zmbc_core::GopStat {
            frame_count: 4,
            video_compressed_bytes: 100,
            audio_compressed_bytes: 0,
            avg_frame_size_bytes: 25.0,
            gop_framerate_num: 60,
            gop_framerate_den: 1,
            gop_audio_sample_rate: 0,
            gop_width: 16,
            gop_height: 16,
            gop_pixel_format: 0x10,
        },
        zmbc_core::GopStat {
            frame_count: 4,
            video_compressed_bytes: 200,
            audio_compressed_bytes: 0,
            avg_frame_size_bytes: 50.0,
            gop_framerate_num: 60,
            gop_framerate_den: 1,
            gop_audio_sample_rate: 0,
            gop_width: 16,
            gop_height: 16,
            gop_pixel_format: 0x10,
        },
    ];
    let tg = super::types::ReportThumbGrid {
        data_url: "data:image/avif;base64,QUJD".to_string(),
        cols: 8,
        rows: 1,
        cell_w: 160,
        cell_h: 120,
        total_gops: 2,
        cells: vec![
            super::types::ThumbGridCell {
                gop_index: 0,
                col: 0,
                row: 0,
            },
            super::types::ThumbGridCell {
                gop_index: 1,
                col: 1,
                row: 0,
            },
        ],
    };

    let with = render_per_gop_chart_svg(&stats, Some(&tg));
    assert!(with.contains("data-gop=\"0\""), "bars must carry data-gop");
    assert!(
        with.contains("gop-thumbgrid-json"),
        "JSON layout must be embedded"
    );
    assert!(with.contains("QUJD"), "base64 data URL must be embedded");
    assert!(with.contains("gop-thumb-tooltip"), "tooltip DOM must exist");
    assert!(with.contains("gop-chart-wrap"), "chart wrapper must exist");

    let without = render_per_gop_chart_svg(&stats, None);
    assert!(
        !without.contains("gop-thumbgrid-json"),
        "no JSON without thumbgrid"
    );
    assert!(
        !without.contains("gop-thumb-tooltip"),
        "no tooltip without thumbgrid"
    );
}
