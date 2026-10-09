//! End-to-end: per-GOP integer-zoom detection.
//!
//! An ambiguous DOS resolution (640×400 — native, or a 2× capture of
//! 320×200?) cannot be decided from a probe-time sample: the capture may
//! open with a solid intro and only later reveal scaled content, and the
//! answer can differ per GOP. The encoder now examines EVERY frame of
//! EVERY GOP at seal time and decides per GOP — solid-intro GOPs keep
//! source dims, scaled-content GOPs are downscaled to the DOS base, and
//! the per-GOP `gop_width`/`gop_height` lead-in carries each GOP's own
//! dims (header = source/max dims + `FLAG_HAS_PER_GOP_VARIANTS`).
//!
//! These tests drive the REAL `zmbc-encoder encode` binary. Fixtures are
//! DETERMINISTIC rawvideo bgra frames (wrapped into AVI by ffmpeg) so the
//! per-frame zoom votes are guaranteed:
//!
//! - native 640×400 per-pixel noise → every 2×2 block non-uniform → all
//!   GOPs stay 640×400;
//! - a 320×200 noise base upscaled 2× (each base pixel → 2×2 block) →
//!   every 2×2 block uniform → all GOPs drop to 320×200;
//! - a concat of a solid-black intro + scaled content → GOP 0 keeps
//!   640×400 (solid frames abstain), GOP 1 drops to 320×200.
//!
//! Skipped (with an explanation) when ffmpeg is unavailable, matching the
//! other e2e suites.

use std::path::{Path, PathBuf};
use std::process::Command;

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "zmbc-e2e-per-gop-zoom-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        TestDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn encoder_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_zmbc-encoder"))
}

/// A per-pixel pattern where every 2×2 block is guaranteed non-uniform:
/// each channel changes by > 4 (the detector tolerance) between any two
/// neighbouring pixels, so native content can never vote for a zoom.
fn native_pixel(x: u32, y: u32) -> [u8; 4] {
    [
        ((x * 17 + y * 13) % 256) as u8,
        ((x * 19 + y * 29) % 256) as u8,
        ((x * 31 + y * 7) % 256) as u8,
        255,
    ]
}

/// Generate a bgra rawvideo AVI of `frames` deterministic frames (pixel
/// function evaluated per pixel; `w`×`h`), wrapped by ffmpeg.
fn make_pixel_video(
    dir: &Path,
    name: &str,
    w: u32,
    h: u32,
    frames: u32,
    pixel: impl Fn(u32, u32) -> [u8; 4],
) -> PathBuf {
    let raw_path = dir.join(format!("{name}.raw"));
    let mut raw = Vec::with_capacity((w * h * 4) as usize * frames as usize);
    for _ in 0..frames {
        for y in 0..h {
            for x in 0..w {
                raw.extend_from_slice(&pixel(x, y));
            }
        }
    }
    std::fs::write(&raw_path, &raw).expect("write raw frames");
    let out = dir.join(name);
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-s",
            &format!("{w}x{h}"),
            "-r",
            "30",
            "-i",
        ])
        .arg(&raw_path)
        .args([
            "-frames:v",
            &frames.to_string(),
            "-c:v",
            "rawvideo",
            "-pix_fmt",
            "bgra",
        ])
        .arg(&out)
        .status()
        .expect("spawn ffmpeg");
    let _ = std::fs::remove_file(&raw_path);
    assert!(status.success(), "ffmpeg rawvideo wrap failed for {name}");
    out
}

/// Run `zmbc-encoder encode` over the given inputs into one output.
/// `report` optionally requests an HTML report (written to that path).
fn encode(
    inputs: &[&Path],
    out: &Path,
    keyframe_interval: usize,
    concat: bool,
    report: Option<&Path>,
) {
    let mut cmd = Command::new(encoder_bin());
    cmd.arg("encode").arg("--from-video");
    for i in inputs {
        cmd.arg(i);
    }
    if concat {
        cmd.arg("--concat");
    }
    cmd.args(["-o"])
        .arg(out)
        .args(["--keyframe-interval", &keyframe_interval.to_string()])
        .arg("--no-audio")
        .arg("--no-per-gop-pal8-detect");
    if let Some(rp) = report {
        cmd.args(["--report"]).arg(rp);
    }
    let status = cmd.status().expect("spawn zmbc-encoder");
    assert!(
        status.success(),
        "encode failed: {} -> {}",
        inputs
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(" + "),
        out.display()
    );
}

/// At-start ZIDX regression fence: an encode whose inputs carry an EXACT frame
/// count (ffprobe `nb_frames` / native chunk count) must reserve the ZIDX
/// at exactly the GOP layout — the finalize-time tail compaction (the
/// "compacted N padding byte(s)" stderr note) must NOT fire. This is the
/// property that made ZIDX padding non-mandatory: the size is knowable in
/// advance, so the chunk is rewritten in place with no tail move.
#[test]
fn exact_frame_counts_never_trigger_zidx_tail_compaction() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not available");
        return;
    }
    let dir = TestDir::new("zidx-exact");
    let src = make_pixel_video(dir.path(), "native.avi", 320, 200, 40, |x, y| {
        native_pixel(x, y)
    });
    let out = dir.path().join("native.zmbc");

    let mut cmd = Command::new(encoder_bin());
    cmd.arg("encode")
        .arg("--from-video")
        .arg(&src)
        .arg("-o")
        .arg(&out)
        .args(["--keyframe-interval", "15"]) // 40 frames @ 15 → 3 GOPs
        .arg("--no-audio")
        .arg("--no-per-gop-pal8-detect");
    let output = cmd.output().expect("spawn zmbc-encoder");
    assert!(
        output.status.success(),
        "encode failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The no-compaction assertion is only meaningful when ffprobe actually
    // reported `nb_frames` for the fixture — with no exact count the
    // reservation falls back to the estimate +1 margin, and a 1-entry gap
    // (which triggers the compaction) would be CORRECT, not a regression.
    // Guard the assertion on the fixture carrying nb_frames so a future
    // ffprobe/ffmpeg that omits it can't turn this fence flaky; the encode
    // must succeed and be structurally valid either way.
    let nb_out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=nb_frames",
            "-of",
            "default=nk=0:nw=1",
        ])
        .arg(&src)
        .output()
        .expect("spawn ffprobe");
    let nb_known = nb_out.status.success()
        && !nb_out.stdout.is_empty()
        && String::from_utf8_lossy(&nb_out.stdout)
            .trim()
            .parse::<u64>()
            .is_ok();
    if nb_known {
        assert!(
            !stderr.contains("compacted"),
            "exact-count encode must not run the ZIDX tail compaction:\n{stderr}"
        );
    }

    // And the file is still structurally valid: 3 GOPs, index parseable.
    let (w, h, dims) = gop_dims(&out);
    assert_eq!((w, h), (320, 200));
    assert_eq!(dims.len(), 3, "40 frames @ interval 15 → 3 GOPs");
}

/// At-start ZIDX regression fence (follow-up): a source that does NOT store a frame
/// count (`ffprobe stream=nb_frames` = `N/A` — MPEG-TS, NUT, cues-less
/// live captures) must get an exact count from the `ffprobe -count_frames`
/// fallback (a decode pass reporting `nb_read_frames`), so the ZIDX
/// reservation is still exact and the tail compaction — the residual
/// estimate-only path — stays a rare last resort.
#[test]
fn count_frames_fallback_keeps_zidx_exact_for_sources_without_nb_frames() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not available");
        return;
    }
    let dir = TestDir::new("zidx-count-fallback");
    // NUT + FFV1(bgra): a SUPPORTED pix_fmt (the probe gate accepts bgra)
    // whose container stores no frame count — `nb_frames=N/A`, but
    // `-count_frames` recovers the exact count (2 s @ 25 fps = 50 frames).
    let src = dir.path().join("nocount.nut");
    let gen = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x200:rate=25",
            "-t",
            "2",
            "-c:v",
            "ffv1",
            "-pix_fmt",
            "bgra",
            "-f",
            "nut",
        ])
        .arg(&src)
        .output()
        .expect("spawn ffmpeg");
    assert!(
        gen.status.success(),
        "fixture generation failed: {}",
        String::from_utf8_lossy(&gen.stderr)
    );

    // Guard: the fixture must actually lack a stored frame count (else the
    // -count_frames fallback isn't the path being exercised), and ffprobe
    // must be able to recover it (else the reservation degrades to the
    // estimate +1 margin and a compaction would be CORRECT, not a bug).
    let nb = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=nb_frames",
            "-of",
            "default=nk=0:nw=1",
        ])
        .arg(&src)
        .output()
        .expect("spawn ffprobe");
    let nb_str = String::from_utf8_lossy(&nb.stdout);
    assert!(
        !(nb.status.success() && nb_str.trim().parse::<u64>().is_ok()),
        "fixture unexpectedly reports nb_frames={nb_str}"
    );

    let out = dir.path().join("nocount.zmbc");
    let mut cmd = Command::new(encoder_bin());
    cmd.arg("encode")
        .arg("--from-video")
        .arg(&src)
        .arg("-o")
        .arg(&out)
        .args(["--keyframe-interval", "15"]) // 50 frames @ 15 → 4 GOPs
        .arg("--no-audio")
        .arg("--no-per-gop-pal8-detect");
    let output = cmd.output().expect("spawn zmbc-encoder");
    assert!(
        output.status.success(),
        "encode failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);

    // The fallback must have fired (probe note) …
    assert!(
        stderr.contains("via ffprobe -count_frames"),
        "expected the -count_frames fallback probe note:\n{stderr}"
    );
    // … and the resulting EXACT reservation must not compact the tail.
    assert!(
        !stderr.contains("compacted"),
        "estimate-only source still triggered the ZIDX tail compaction:\n{stderr}"
    );

    // Structurally valid: 4 GOPs from the exact 50-frame count.
    let (w, h, dims) = gop_dims(&out);
    assert_eq!((w, h), (320, 200));
    assert_eq!(dims.len(), 4, "50 frames @ interval 15 → 4 GOPs");
}

/// Read back the header dims + per-GOP dims from the .zmbc.
fn gop_dims(zmbc: &Path) -> (u16, u16, Vec<(u16, u16)>) {
    use zmbc_core::SeekableZmbcReader;
    let f = std::fs::File::open(zmbc).expect("open .zmbc");
    let mut reader = SeekableZmbcReader::new(f).expect("parse .zmbc header");
    let header = reader.header().clone();
    let stats = reader.gop_stats().expect("read per-GOP stats");
    let dims: Vec<(u16, u16)> = stats.iter().map(|s| (s.gop_width, s.gop_height)).collect();
    (header.width, header.height, dims)
}

/// Genuinely-native 640×400 content (per-pixel noise: every 2×2 block
/// non-uniform) must stay 640×400 in every GOP.
#[test]
fn per_gop_zoom_keeps_native_content_at_source_resolution() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not available");
        return;
    }
    let dir = TestDir::new("native");
    let src = make_pixel_video(dir.path(), "native.avi", 640, 400, 60, native_pixel);
    let out = dir.path().join("native.zmbc");
    encode(&[&src], &out, 30, false, None);

    let (w, h, dims) = gop_dims(&out);
    assert_eq!((w, h), (640, 400), "header keeps source dims");
    assert_eq!(dims.len(), 2, "60 frames @ interval 30 → 2 GOPs");
    assert!(
        dims.iter().all(|&d| d == (640, 400)),
        "native content must not be downscaled: {dims:?}"
    );
}

/// A nearest-neighbour 2× upscale of 320×200 content (every 2×2 block
/// uniform) must be downscaled to 320×200 in every GOP.
#[test]
fn per_gop_zoom_downscales_scaled_content() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not available");
        return;
    }
    let dir = TestDir::new("scaled");
    let src = make_pixel_video(dir.path(), "scaled.avi", 640, 400, 60, |x, y| {
        native_pixel(x / 2, y / 2)
    });
    let out = dir.path().join("scaled.zmbc");
    encode(&[&src], &out, 30, false, None);

    let (w, h, dims) = gop_dims(&out);
    assert_eq!((w, h), (640, 400), "header keeps the source/max dims");
    assert_eq!(dims.len(), 2, "60 frames @ interval 30 → 2 GOPs");
    assert!(
        dims.iter().all(|&d| d == (320, 200)),
        "scaled content must be downscaled per GOP: {dims:?}"
    );
}

/// Report surface: `encode --report` writes an HTML report whose
/// Per-GOP table's Zoom column carries the ENCODE-TIME zoom decisions
/// (the on-disk stats alone can't distinguish a zoomed GOP from a
/// natively-smaller one). The scaled fixture's two GOPs must both show
/// "2× (640×400 → 320×200)"; the terminal per-GOP summary mirrors it.
#[test]
fn per_gop_zoom_report_surfaces_zoom_decisions() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not available");
        return;
    }
    let dir = TestDir::new("report");
    let src = make_pixel_video(dir.path(), "scaled.avi", 640, 400, 60, |x, y| {
        native_pixel(x / 2, y / 2)
    });
    let out = dir.path().join("scaled.zmbc");
    let report = dir.path().join("scaled-report.html");

    encode(&[&src], &out, 30, false, Some(&report));

    let html = std::fs::read_to_string(&report).expect("report file written");
    assert!(
        html.contains("<th>Zoom</th>"),
        "Per-GOP table has a Zoom column"
    );
    assert!(
        html.contains("2× (640×400 → 320×200)"),
        "report shows which GOPs were downscaled and to what base"
    );
    // Count the row CELLS (the legend also mentions the format once).
    assert_eq!(
        html.matches("<td>2× (640×400 → 320×200)</td>").count(),
        2,
        "both scaled GOPs carry the zoom note (one per table row)"
    );
}

/// The xtal_004 profile: a concat of a solid-black intro (30 frames) and
/// 2×-scaled content (30 frames) must yield a MIXED file — GOP 0 keeps
/// 640×400 (solid → abstains), GOP 1 drops to 320×200.
#[test]
fn per_gop_zoom_mixed_solid_intro_and_scaled_content() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not available");
        return;
    }
    let dir = TestDir::new("mixed");
    let intro = make_pixel_video(dir.path(), "intro.avi", 640, 400, 30, |_, _| [0, 0, 0, 255]);
    let content = make_pixel_video(dir.path(), "content.avi", 640, 400, 30, |x, y| {
        native_pixel(x / 2, y / 2)
    });
    let out = dir.path().join("mixed.zmbc");
    let report = dir.path().join("mixed-report.html");
    encode(&[&intro, &content], &out, 30, true, Some(&report));

    let (w, h, dims) = gop_dims(&out);
    assert_eq!((w, h), (640, 400), "header keeps the source/max dims");
    assert_eq!(dims, vec![(640, 400), (320, 200)]);

    // Report surface: the Zoom column distinguishes the solid GOP
    // (kept 640×400 → "—") from the scaled GOP (dropped to 320×200 → "2×").
    let html = std::fs::read_to_string(&report).expect("report file written");
    assert!(
        html.contains("<td>—</td><td>8:5</td>"),
        "GOP 0 (solid intro, kept 640×400) zoom cell is an em-dash"
    );
    assert!(
        html.contains("<td>2× (640×400 → 320×200)</td>"),
        "GOP 1 (scaled content) shows the downscale note"
    );
    // The header must advertise per-GOP variants (dimensions may differ
    // from the header), or `verify`'s per-GOP audit would flag the
    // mixed-dim file. Belt-and-suspenders: run the real verify binary.
    use zmbc_core::SeekableZmbcReader;
    let f = std::fs::File::open(&out).expect("open .zmbc");
    let reader = SeekableZmbcReader::new(f).expect("parse .zmbc header");
    assert!(
        reader.header().flags.has_per_gop_variants(),
        "mixed per-GOP dims require FLAG_HAS_PER_GOP_VARIANTS"
    );
    let status = Command::new(encoder_bin())
        .arg("verify")
        .args(["--input"])
        .arg(&out)
        .status()
        .expect("spawn zmbc-encoder verify");
    assert!(
        status.success(),
        "verify must pass on a per-GOP-zoom file with mixed dims"
    );
}
