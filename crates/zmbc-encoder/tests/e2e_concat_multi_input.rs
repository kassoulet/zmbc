#![allow(clippy::doc_lazy_continuation)]
//! End-to-end integration test for `encode --from-video`
//! repeated for multi-file concat.
//!
//! What this exercises:
//!
//! 1. **Happy path**: two compatible testsrc clips at the same
//!    dimensions/framerate/pixel-format encode into a single `.zmbc`
//!    whose header `frame_count` equals the sum of the inputs' frame
//!    counts. Verifies that the streaming `--from-video a b …` loop
//!    (per-input ffmpeg pipe + per-input `extract_per_frame_flac` +
//!    shared `FooterIndexTracker`) produces a byte-stable, frame-stable
//!    concatenation.
//! 2. **Framerate mismatch reject**: two clips at the same dimensions
//!    + pixel format but different framerates (`30/1` vs `60/1`). The
//!    `zmbc-encoder` CLI must exit non-zero and stderr must contain the
//!    word `framerate` (so the user gets the precise offending field).
//! 3. **Pixel format mismatch reject**: two clips at the same
//!    dimensions + framerate but different pixel formats (`rgb24` vs
//!    `rgb555le`). Same shape — non-zero exit + stderr mentions
//!    `pixel format`.
//!
//! Skips cleanly when `ffmpeg` / `ffprobe` / `cargo` are not on PATH.
//!
//! Run:
//! ```text
//! cargo test -p zmbc-encoder --test e2e_concat_multi_input -- --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

// ── Capability probes ──────────────────────────────────────────────────

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn ffprobe_available() -> bool {
    Command::new("ffprobe")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn cargo_available() -> bool {
    Command::new(env!("CARGO"))
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("zmbc-encoder manifest dir has a parent (= workspace root)")
        .to_path_buf()
}

// ── Per-test-process temp dir ──────────────────────────────────────────
//
// Same shape as `e2e_opus_audio_pipeline.rs::TestTempDir` so the
// ZMBC_KEEP_TMP escape hatch is consistent across the e2e suite.

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestTempDir {
    path: Option<PathBuf>,
    keep: bool,
}

impl TestTempDir {
    fn new(prefix: &str) -> Self {
        let pid = std::process::id();
        let counter = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("zmbc_test_{prefix}_{pid}_{counter}"));
        let keep = std::env::var_os("ZMBC_KEEP_TMP").is_some();
        std::fs::create_dir_all(&path).expect("create test temp dir");
        if keep {
            eprintln!(
                "[e2e-concat] ZMBC_KEEP_TMP=1, keeping temp dir: {}",
                path.display()
            );
        }
        Self {
            path: Some(path),
            keep,
        }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("TestTempDir dropped")
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        let Some(path) = self.path.take() else { return };
        if let Err(e) = std::fs::remove_dir_all(&path) {
            eprintln!(
                "[e2e-concat] warning: failed to clean {}: {e}",
                path.display()
            );
        }
    }
}

// ── ffmpeg helpers ─────────────────────────────────────────────────────

/// Generate a testsrc clip at a fixed (width, height, framerate,
/// pix_fmt, duration). `-an` strips audio so `has_audio=false` on
/// every probe — `--no-audio` in the encoder call below is then a
/// no-op (audio-presence uniformity isn't under test here; the
/// audio-presence branch is exercised by the unit tests).
#[allow(clippy::too_many_arguments)]
fn generate_test_clip(
    out: &Path,
    width: u32,
    height: u32,
    framerate_num: u32,
    framerate_den: u32,
    pix_fmt: &str,
    duration_secs: f64,
) {
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args([
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc=size={width}x{height}:rate={framerate_num}/{framerate_den}"),
            "-t",
            &duration_secs.to_string(),
            "-pix_fmt",
            pix_fmt,
            "-c:v",
            "rawvideo",
            "-an",
            "-allow_raw_vfw",
            "1",
        ])
        .arg(out)
        .stdin(std::process::Stdio::null())
        .status()
        .expect("ffmpeg testsrc generation spawn");
    assert!(
        status.success(),
        "ffmpeg testsrc generation failed (out={}, pix_fmt={pix_fmt}, fr={framerate_num}/{framerate_den})",
        out.display()
    );
}

/// Probe the clip's frame count via `ffprobe -count_packets`.
fn clip_frame_count(clip: &Path) -> u32 {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_packets",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=nb_read_packets",
            "-of",
            "csv=p=0",
        ])
        .arg(clip)
        .output()
        .expect("ffprobe (frame count) spawn");
    assert!(
        out.status.success(),
        "ffprobe {} failed: {}",
        clip.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("parse nb_read_packets: {e}"))
}

/// Read the header.frame_count out of the just-written `.zmbc` via
/// `SeekableZmbcReader`. This is the canonical "did the streaming
/// path back-patch frame_count correctly" check — `frame_count = 0`
/// here means the back-patch missed.
fn zmbc_frame_count(zmbc: &Path) -> u32 {
    use zmbc_core::SeekableZmbcReader;
    let f = std::fs::File::open(zmbc).expect("open .zmbc");
    let reader = SeekableZmbcReader::new(f).unwrap_or_else(|e| panic!("parse .zmbc header: {e}"));
    let header = reader.header();
    assert!(
        header.frame_count > 0,
        "{zmbc:?}: header.frame_count is still 0 (streaming sentinel leaked — \
         reconcile_written_frame_count didn't run)",
    );
    header.frame_count
}

// ── Encoder invocation ─────────────────────────────────────────────────

/// Run `cargo run --bin zmbc-encoder encode --from-video a b … -o out
/// --concat` from the workspace root. When
/// `expected_failure_in_stderr` is `Some(needle)`, asserts the binary
/// exits non-zero AND its stderr contains `needle`. When `None`,
/// asserts exit success.
fn run_encoder_concat(
    inputs: &[&Path],
    out: &Path,
    expected_failure_in_stderr: Option<&str>,
) -> Option<String> {
    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("encode")
        .arg("--concat");
    for input in inputs {
        cmd.arg("--from-video").arg(input);
    }
    cmd.args([
        "-o",
        out.to_str().expect("UTF-8 output path"),
        "--mode",
        "zlib",
        "--no-audio",
    ]);
    cmd.stdin(std::process::Stdio::null());
    let output = cmd.output().expect("spawn cargo run --bin zmbc-encoder");

    match expected_failure_in_stderr {
        Some(needle) => {
            assert!(
                !output.status.success(),
                "expected encoder to FAIL with stderr containing {needle:?}, \
                 but it exited cleanly (status={})",
                output.status
            );
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            assert!(
                stderr.contains(needle),
                "expected stderr to contain {needle:?}; full stderr:\n{stderr}",
            );
            Some(stderr)
        }
        None => {
            assert!(
                output.status.success(),
                "zmbc-encoder concat {:?} -> {} failed (status={}):\nStderr:\n{}",
                inputs,
                out.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr),
            );
            None
        }
    }
}

// ── Tests ───────────────────────────────────────────────────────────────

/// Two compatible testsrc clips encode into one `.zmbc` whose
/// header.frame_count is the sum of inputs. Validates the streaming
/// --from-video concat loop produces a frame-stable concatenation.
#[test]
fn e2e_concat_two_compatible_inputs_sums_frames() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_concat_happy");
    let clip_a = tmp.path().join("a.mkv");
    let clip_b = tmp.path().join("b.mkv");
    let out = tmp.path().join("concat.zmbc");

    // 64×48 × 30/1 × rgb24 × 1 s ≈ 30 frames each.
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 64, 48, 30, 1, "rgb24", 1.0);

    let n_a = clip_frame_count(&clip_a);
    let n_b = clip_frame_count(&clip_b);
    assert!(n_a > 0 && n_b > 0, "ffmpeg produced empty source clips");

    run_encoder_concat(&[&clip_a, &clip_b], &out, None);

    let n_out = zmbc_frame_count(&out);
    assert_eq!(
        n_out,
        n_a + n_b,
        "concat frame_count={n_out} != {n_a} + {n_b} (sum of inputs); \
         streaming concat dropped or duplicated frames"
    );
    eprintln!(
        "[e2e-concat] happy path PASS: {n_a}+{n_b}={} frames in {out_path}",
        n_a + n_b,
        out_path = out.display()
    );
}

/// Per-GOP variants: a framerate mismatch under explicit `--concat`
/// is no longer rejected — each input keeps its own frame cadence (the old
/// ffmpeg `-r` coercion is gone) while the header states the first
/// input's rate. The binary exits 0, the total frame count is the exact
/// sum of both inputs (no drop/duplication), and the header framerate is
/// input 1's 30/1.
#[test]
fn e2e_concat_framerate_mismatch_keeps_per_gop_cadence() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_concat_fr_mismatch");
    let clip_a = tmp.path().join("a.mkv");
    let clip_b = tmp.path().join("b.mkv");
    let out = tmp.path().join("concat.zmbc");

    // 30/1 vs 60/1 — same dimensions + pix_fmt, only the framerate
    // numerator differs. Variants tolerates the mismatch.
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 64, 48, 60, 1, "rgb24", 1.0);
    let n_a = clip_frame_count(&clip_a);
    let n_b = clip_frame_count(&clip_b);
    assert!(n_a > 0 && n_b > 0, "ffmpeg produced empty source clips");

    run_encoder_concat(&[&clip_a, &clip_b], &out, None);

    use zmbc_core::SeekableZmbcReader;
    let reader = SeekableZmbcReader::new(std::fs::File::open(&out).expect("open .zmbc"))
        .unwrap_or_else(|e| panic!("parse concat header: {e}"));
    let header = reader.header().clone();
    assert_eq!(
        header.framerate.num, 30,
        "header framerate must be input 1's rate (30/1), got {}/{}",
        header.framerate.num, header.framerate.den
    );
    assert_eq!(
        header.framerate.den, 1,
        "header framerate denominator must be 1"
    );
    drop(reader);

    let n_out = zmbc_frame_count(&out);
    assert_eq!(
        n_out,
        n_a + n_b,
        "mixed-framerate concat frame_count={n_out} != {n_a}+{n_b}; variants must pass \
         both inputs through at their native cadence"
    );
    eprintln!("[e2e-concat] framerate-mismatch variants PASS: {n_a}+{n_b} frames, header 30/1");
}

/// `--loose-concat` accepts resolution mismatches and rescales every
/// subsequent input to the first input's dimensions. The header and
/// every GOP block share the first input's dimensions.
#[test]
fn e2e_concat_loose_concat_rescales_to_first_input_dimensions() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_concat_loose");
    let clip_a = tmp.path().join("a.mkv");
    let clip_b = tmp.path().join("b.mkv");
    let out = tmp.path().join("loose_concat.zmbc");

    // 64×48 and 96×72 — same framerate + pix_fmt, different resolution.
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 96, 72, 30, 1, "rgb24", 1.0);

    let n_a = clip_frame_count(&clip_a);
    let n_b = clip_frame_count(&clip_b);
    assert!(n_a > 0 && n_b > 0, "ffmpeg produced empty source clips");

    let mut cmd = std::process::Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("encode")
        .arg("--concat")
        .arg("--from-video")
        .arg(&clip_a)
        .arg("--from-video")
        .arg(&clip_b)
        .arg("-o")
        .arg(&out)
        .arg("--mode")
        .arg("zlib")
        .arg("--no-audio")
        .arg("--loose-concat");
    cmd.stdin(std::process::Stdio::null());
    let output = cmd.output().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        output.status.success(),
        "zmbc-encoder --loose-concat concat failed (status={}):\nStderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );

    let n_out = zmbc_frame_count(&out);
    assert_eq!(
        n_out,
        n_a + n_b,
        "loose-concat concat frame_count={n_out} != {n_a} + {n_b}"
    );

    use zmbc_core::{ContainerBlock, SeekableZmbcReader};
    let f = std::fs::File::open(&out).expect("open .zmbc");
    let mut reader = SeekableZmbcReader::new(f).expect("parse .zmbc header");
    let header = reader.header().clone();
    assert_eq!(
        (header.width, header.height),
        (64, 48),
        "header dimensions should match first input (64x48), got ({}x{})",
        header.width,
        header.height
    );

    let mut gop_idx = 0usize;
    while let Some(block) = reader.next_frame().expect("next_frame") {
        let ContainerBlock::Gop(gb) = &block;
        assert_eq!(
            (gb.gop_width, gb.gop_height),
            (64, 48),
            "GOP {gop_idx}: loose-concat should force all GOPs to first input dims, got ({}x{})",
            gb.gop_width,
            gb.gop_height
        );
        gop_idx += 1;
    }
    assert!(gop_idx >= 1, "expected at least 1 GOP, got {gop_idx}");

    eprintln!(
        "[e2e-concat-loose] PASS: header={}x{}, all {gop_idx} GOP(s) 64x48, total frames={n_out}",
        header.width, header.height
    );
}

/// Resolution mismatch across inputs is accepted when `--multi-res`
/// is passed. The header stores the maximum dimensions, and each GOP
/// block carries its own `gop_width`/`gop_height`.
#[test]
fn e2e_concat_multi_res_keeps_per_input_dimensions() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_concat_multi_res");
    let clip_a = tmp.path().join("a.mkv");
    let clip_b = tmp.path().join("b.mkv");
    let out = tmp.path().join("multi_res.zmbc");

    // 64×48 and 96×72 — same framerate + pix_fmt, different resolution.
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 96, 72, 30, 1, "rgb24", 1.0);

    let n_a = clip_frame_count(&clip_a);
    let n_b = clip_frame_count(&clip_b);
    assert!(n_a > 0 && n_b > 0, "ffmpeg produced empty source clips");

    let mut cmd = std::process::Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("encode")
        .arg("--concat")
        .arg("--from-video")
        .arg(&clip_a)
        .arg("--from-video")
        .arg(&clip_b)
        .arg("-o")
        .arg(&out)
        .arg("--mode")
        .arg("zlib")
        .arg("--no-audio")
        .arg("--multi-res");
    cmd.stdin(std::process::Stdio::null());
    let output = cmd.output().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        output.status.success(),
        "zmbc-encoder --multi-res concat failed (status={}):\nStderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );

    let n_out = zmbc_frame_count(&out);
    assert_eq!(
        n_out,
        n_a + n_b,
        "multi-res concat frame_count={n_out} != {n_a} + {n_b}"
    );

    // Verify header dimensions are the max, and each GOP carries its
    // own per-input dimensions.
    use zmbc_core::{ContainerBlock, SeekableZmbcReader};
    let f = std::fs::File::open(&out).expect("open .zmbc");
    let mut reader = SeekableZmbcReader::new(f).expect("parse .zmbc header");
    let header = reader.header().clone();
    assert_eq!(header.width, 96, "header width should be max across inputs");
    assert_eq!(
        header.height, 72,
        "header height should be max across inputs"
    );

    let mut gop_idx = 0usize;
    while let Some(block) = reader.next_frame().expect("next_frame") {
        let ContainerBlock::Gop(gb) = &block;
        let expected = if gop_idx == 0 { (64, 48) } else { (96, 72) };
        assert_eq!(
            (gb.gop_width, gb.gop_height),
            expected,
            "GOP {gop_idx}: expected dimensions {expected:?}, got ({}, {})",
            gb.gop_width,
            gb.gop_height
        );
        gop_idx += 1;
    }
    assert!(
        gop_idx >= 2,
        "expected at least 2 GOPs for 2 inputs, got {gop_idx}"
    );

    eprintln!(
        "[e2e-concat-multi-res] PASS: header={}x{}, GOPs have per-input dimensions, total frames={n_out}",
        header.width, header.height
    );
}

/// `--multi-res --loose-concat` together accepts inputs that differ in
/// BOTH resolution and pixel format. `--multi-res` keeps each input's
/// native resolution in its own GOP, while `--loose-concat` normalizes
/// pixel format (and framerate) to the first input's spec. The header
/// stores the maximum dimensions, each GOP carries its own dimensions,
/// and the total frame count equals the sum of inputs.
#[test]
fn e2e_concat_multi_res_and_loose_concat_together() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_concat_multi_res_loose");
    let clip_a = tmp.path().join("a.mkv");
    let clip_b = tmp.path().join("b.mkv");
    let out = tmp.path().join("multi_res_loose.zmbc");

    // 64×48 rgb24 and 96×72 rgb565le — different resolution AND pixel
    // format. `--loose-concat` wins over per-GOP variants (streaming.rs
    // neutralizes variants when loose is set): the output keeps native
    // resolutions via `--multi-res` and re-encodes input 2's pixel format
    // to the first input's spec.
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 96, 72, 30, 1, "rgb565le", 1.0);

    let n_a = clip_frame_count(&clip_a);
    let n_b = clip_frame_count(&clip_b);
    assert!(n_a > 0 && n_b > 0, "ffmpeg produced empty source clips");

    let mut cmd = std::process::Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("encode")
        .arg("--concat")
        .arg("--from-video")
        .arg(&clip_a)
        .arg("--from-video")
        .arg(&clip_b)
        .arg("-o")
        .arg(&out)
        .arg("--mode")
        .arg("zlib")
        .arg("--no-audio")
        .arg("--multi-res")
        .arg("--loose-concat");
    cmd.stdin(std::process::Stdio::null());
    let output = cmd.output().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        output.status.success(),
        "zmbc-encoder --multi-res --loose-concat concat failed (status={}):\nStderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );

    let n_out = zmbc_frame_count(&out);
    assert_eq!(
        n_out,
        n_a + n_b,
        "multi-res + loose-concat concat frame_count={n_out} != {n_a} + {n_b}"
    );

    // Header dimensions are the max across inputs (multi-res), and the
    // pixel format is normalized to the first input's spec (loose-concat).
    use zmbc_core::{ContainerBlock, PixelFormat, SeekableZmbcReader};
    let f = std::fs::File::open(&out).expect("open .zmbc");
    let mut reader = SeekableZmbcReader::new(f).expect("parse .zmbc header");
    let header = reader.header().clone();
    assert_eq!(header.width, 96, "header width should be max across inputs");
    assert_eq!(
        header.height, 72,
        "header height should be max across inputs"
    );
    assert_eq!(
        header.pixel_format,
        PixelFormat::Rgb888,
        "pixel format should be normalized to first input (rgb24 / Rgb888)"
    );

    // Each GOP carries its own native dimensions; the first input's
    // pixel format is used for the whole stream.
    let mut gop_idx = 0usize;
    while let Some(block) = reader.next_frame().expect("next_frame") {
        let ContainerBlock::Gop(gb) = &block;
        let expected = if gop_idx == 0 { (64, 48) } else { (96, 72) };
        assert_eq!(
            (gb.gop_width, gb.gop_height),
            expected,
            "GOP {gop_idx}: expected dimensions {expected:?}, got ({}, {})",
            gb.gop_width,
            gb.gop_height
        );
        gop_idx += 1;
    }
    assert!(
        gop_idx >= 2,
        "expected at least 2 GOPs for 2 inputs, got {gop_idx}"
    );

    eprintln!(
        "[e2e-concat-multi-res-loose] PASS: header={}x{}, GOPs have per-input dimensions, \
         pixel format normalized to first input, total frames={n_out}",
        header.width, header.height
    );
}

/// Per-GOP variants: a pixel-format mismatch under explicit `--concat`
/// is now supported — input 2 keeps its native Rgb555 while the header
/// becomes the greedy-max Rgb888, FLAG_PER_GOP_PIXEL_FORMAT is set, and
/// every GOP carries a `gop_pixel_format` stamp. `--no-per-gop-pal8-detect`
/// keeps the only per-GOP pf stamps coming from the variants path (the
/// small testsrc clips would otherwise be pal8 auto-detected).
#[test]
fn e2e_concat_pixel_format_mismatch_uses_per_gop_variants() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_concat_pf_mismatch");
    let clip_a = tmp.path().join("a.mkv");
    let clip_b = tmp.path().join("b.mkv");
    let out = tmp.path().join("concat.zmbc");

    // 30/1 vs 30/1 — same framerate + dims, different pix_fmt.
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 64, 48, 30, 1, "rgb555le", 1.0);
    let n_a = clip_frame_count(&clip_a);
    let n_b = clip_frame_count(&clip_b);
    assert!(n_a > 0 && n_b > 0, "ffmpeg produced empty source clips");

    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("encode")
        .arg("--concat")
        .arg("--from-video")
        .arg(&clip_a)
        .arg("--from-video")
        .arg(&clip_b)
        .arg("-o")
        .arg(&out)
        .arg("--mode")
        .arg("zlib")
        .arg("--no-audio")
        .arg("--no-per-gop-pal8-detect");
    cmd.stdin(std::process::Stdio::null());
    let output = cmd.output().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        output.status.success(),
        "explicit --concat with mixed pixel formats failed (status={}):\nStderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );

    use zmbc_core::{ContainerBlock, SeekableZmbcReader};
    let mut reader = SeekableZmbcReader::new(std::fs::File::open(&out).expect("open .zmbc"))
        .unwrap_or_else(|e| panic!("parse concat header: {e}"));
    let header = reader.header().clone();
    assert_eq!(
        header.pixel_format,
        zmbc_core::PixelFormat::Rgb888,
        "header pixel format must be the greedy max (rgb24 bpp=3 > rgb555le bpp=2)"
    );
    assert!(
        header.flags.has_per_gop_pixel_format(),
        "FLAG_PER_GOP_PIXEL_FORMAT must be set for a mixed-pixel-format explicit concat"
    );

    // Walk GOPs: input 1 (Rgb888) and input 2 (Rgb555) each stamp their
    // own `gop_pixel_format` byte (input 1's stamp equals the header
    // format; input 2's must be Rgb555).
    let mut gop_idx = 0usize;
    let mut saw_rgb555 = false;
    while let Some(block) = reader.next_frame().expect("next_frame") {
        let ContainerBlock::Gop(gb) = &block;
        let pf = gb
            .gop_pixel_format
            .and_then(|raw| zmbc_core::PixelFormat::try_from(raw).ok());
        eprintln!("[e2e-concat-pf] GOP #{gop_idx}: gop_pixel_format={:?}", pf);
        if gop_idx == 1 {
            saw_rgb555 = pf == Some(zmbc_core::PixelFormat::Rgb555);
        }
        gop_idx += 1;
    }
    assert!(gop_idx >= 2, "expected ≥2 GOPs for 2 inputs, got {gop_idx}");
    assert!(
        saw_rgb555,
        "input 2's GOP must stamp Rgb555 (per-GOP pixel format byte)"
    );
    drop(reader);

    assert_eq!(
        zmbc_frame_count(&out),
        n_a + n_b,
        "mixed-pixel-format concat frame_count must sum inputs"
    );

    // `verify` decodes every GOP with its own pixel format.
    let verify = Command::new(env!("CARGO"))
        .current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("verify")
        .arg("--input")
        .arg(&out)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn zmbc-encoder verify");
    assert!(
        verify.status.success(),
        "verify failed on mixed-pixel-format explicit concat (status={}):\nStderr:\n{}",
        verify.status,
        String::from_utf8_lossy(&verify.stderr),
    );

    eprintln!(
        "[e2e-concat-pf] PASS: {n_a}+{n_b} frames, greedy-max header, per-GOP pf stamps, verify clean"
    );
}

/// Bare `--report` into a folder output: `-o <dir>/ --report` must write
/// `<dir>/<input-stem>.zmbc` AND derive the HTML report path
/// `<dir>/<input-stem>.html` (one report per input in folder mode).
///
/// Uses a small testsrc clip whose low colour count may trigger the
/// encoder's per-GOP PAL8 auto-detection (pal8 GOPs under an
/// RGB24 header), the exact case the `seek_to_frame` per-GOP pixel-format
/// fix covers (see `seek_to_frame_honors_per_gop_pixel_format` in
/// zmbc-core), since the report capture decodes via `seek_to_frame`.
#[test]
fn e2e_pack_bare_report_into_folder_output() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_report_folder");
    let clip = tmp.path().join("capture.mkv");
    let out_dir = tmp.path().join("encoded");
    let out_dir_slash = format!("{}/", out_dir.display());

    generate_test_clip(&clip, 64, 48, 30, 1, "rgb24", 1.0);
    let n = clip_frame_count(&clip);
    assert!(n > 0, "ffmpeg produced an empty source clip");

    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("encode")
        .arg("--from-video")
        .arg(&clip)
        .arg("-o")
        .arg(&out_dir_slash)
        .arg("--mode")
        .arg("zlib")
        .arg("--no-audio")
        .arg("--report");
    cmd.stdin(std::process::Stdio::null());
    let output = cmd.output().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        output.status.success(),
        "zmbc-encoder encode -o <dir>/ --report failed (status={}):\nStderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );

    // Folder mode: the .zmbc lands at <dir>/<input-stem>.zmbc.
    let zmbc = out_dir.join("capture.zmbc");
    assert!(
        zmbc.exists(),
        "folder output .zmbc should exist: {}",
        zmbc.display()
    );
    assert_eq!(
        zmbc_frame_count(&zmbc),
        n,
        "folder output frame_count should match the source ({n})"
    );

    // Bare --report derives <dir>/<input-stem>.html next to the .zmbc.
    let report = out_dir.join("capture.html");
    assert!(
        report.exists(),
        "bare --report should derive the report path next to the .zmbc: {}",
        report.display()
    );
    let html = std::fs::read_to_string(&report).expect("read report html");
    assert!(
        html.contains("<html") && html.contains("</html>"),
        "report should be complete HTML; got {} bytes",
        html.len()
    );
    // Self-contained report embeds the PNG captures as base64.
    assert!(
        html.len() > 4096,
        "report should embed real capture data, got only {} bytes",
        html.len()
    );

    eprintln!(
        "[e2e-report-folder] PASS: {n} frames → {} + {} (derived report)",
        zmbc.display(),
        report.display()
    );
}

/// `--no-concat` mode with a bare-list `--from-video a b` (single flag,
/// multiple values — the shell-expanded-glob form) writes **one output
/// per input** inside the `--output` directory instead of concatenating:
/// `-o <dir>/ --from-video a b --no-concat` → `<dir>/a.zmbc` +
/// `<dir>/b.zmbc`, each carrying its own source frame count (not the
/// sum). `--no-concat` is the forced form of the default auto mode.
///
/// Exercises two things at once:
///   1. The `num_args = 1..` `--from-video` form, so a shell-expanded
///      glob (`encode --from-video *.avi …`) parses without an
///      "unexpected argument" error.
///   2. The `--no-concat` dispatch branch: each input is a single-input
///      encode (no concat uniformity checks), so mismatched inputs
///      encode independently.
#[test]
fn e2e_no_concat_bare_list_one_output_per_input() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_batch_list");
    let clip_a = tmp.path().join("alpha.mkv");
    let clip_b = tmp.path().join("beta.mkv");
    let out_dir = tmp.path().join("encoded");
    let out_dir_slash = format!("{}/", out_dir.display());

    // Deliberately mismatched specs (different resolution + framerate):
    // batch must encode them independently, no concat uniformity reject.
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 96, 72, 60, 1, "rgb24", 1.0);

    let n_a = clip_frame_count(&clip_a);
    let n_b = clip_frame_count(&clip_b);
    assert!(n_a > 0 && n_b > 0, "ffmpeg produced empty source clips");

    // Bare-list form: ONE --from-video flag carrying both values.
    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("encode")
        .arg("--from-video")
        .arg(&clip_a)
        .arg(&clip_b)
        .arg("-o")
        .arg(&out_dir_slash)
        .arg("--mode")
        .arg("zlib")
        .arg("--no-audio")
        .arg("--no-concat");
    cmd.stdin(std::process::Stdio::null());
    let output = cmd.output().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        output.status.success(),
        "zmbc-encoder encode --from-video a b -o <dir>/ --no-concat failed (status={}):\nStderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );

    // One .zmbc per input, each with its own (not summed) frame count.
    let zmbc_a = out_dir.join("alpha.zmbc");
    let zmbc_b = out_dir.join("beta.zmbc");
    assert!(
        zmbc_a.exists(),
        "batch output for alpha missing: {}",
        zmbc_a.display()
    );
    assert!(
        zmbc_b.exists(),
        "batch output for beta missing: {}",
        zmbc_b.display()
    );
    assert_eq!(
        zmbc_frame_count(&zmbc_a),
        n_a,
        "batch alpha.zmbc frame_count should equal alpha's own source ({n_a}), \
         not the concat sum {}",
        n_a + n_b
    );
    assert_eq!(
        zmbc_frame_count(&zmbc_b),
        n_b,
        "batch beta.zmbc frame_count should equal beta's own source ({n_b}), \
         not the concat sum {}",
        n_a + n_b
    );

    eprintln!(
        "[e2e-batch-list] PASS: {n_a}-frame alpha.mkv + {n_b}-frame beta.mkv \
         → {} ({} fr) + {} ({} fr), no concat",
        zmbc_a.display(),
        n_a,
        zmbc_b.display(),
        n_b,
    );
}

/// Default **auto** mode with a `prefix_NNN` sequence: a bare glob of
/// `astral_001.avi astral_002.avi astral_003.avi solo.avi -o <dir>/`
/// (no `--concat`/`--no-concat`) must detect the sequence and concat it
/// into `<dir>/astral.zmbc` (summed frame count) while the unrelated
/// `solo.avi` encodes independently into `<dir>/solo.zmbc` — the
/// flagship UX of the `encode` redesign.
#[test]
fn e2e_auto_mode_detects_sequence_and_encodes_solos() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_auto_seq");
    let out_dir = tmp.path().join("encoded");
    let out_dir_slash = format!("{}/", out_dir.display());

    // Three `astral_00N` sequence members + one unrelated solo, all in
    // the same directory (the shell-glob shape from the real workflow).
    let seq_files: Vec<std::path::PathBuf> = ["astral_001.avi", "astral_002.avi", "astral_003.avi"]
        .iter()
        .map(|n| tmp.path().join(n))
        .collect();
    let solo = tmp.path().join("solo.avi");
    for f in &seq_files {
        generate_test_clip(f, 64, 48, 30, 1, "rgb24", 1.0);
    }
    generate_test_clip(&solo, 64, 48, 30, 1, "rgb24", 1.0);

    let mut total_seq = 0u32;
    for f in &seq_files {
        total_seq += clip_frame_count(f);
    }
    let n_solo = clip_frame_count(&solo);
    assert!(total_seq > 0 && n_solo > 0, "ffmpeg produced empty clips");

    // Bare glob: ONE --from-video flag carrying all four values, no
    // concat/no-concat flag → auto mode.
    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("encode")
        .arg("--from-video");
    for f in &seq_files {
        cmd.arg(f);
    }
    cmd.arg(&solo)
        .arg("-o")
        .arg(&out_dir_slash)
        .arg("--mode")
        .arg("zlib")
        .arg("--no-audio");
    cmd.stdin(std::process::Stdio::null());
    let output = cmd.output().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        output.status.success(),
        "zmbc-encoder encode auto mode failed (status={}):\nStderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );

    // Sequence → <dir>/astral.zmbc with the SUMMED frame count.
    let seq_zmbc = out_dir.join("astral.zmbc");
    assert!(
        seq_zmbc.exists(),
        "detected sequence should concat into astral.zmbc: {}",
        seq_zmbc.display()
    );
    assert_eq!(
        zmbc_frame_count(&seq_zmbc),
        total_seq,
        "astral.zmbc frame_count={} != {total_seq} (sum of the sequence)",
        zmbc_frame_count(&seq_zmbc)
    );

    // Solo → <dir>/solo.zmbc with its own frame count (NOT the sum).
    let solo_zmbc = out_dir.join("solo.zmbc");
    assert!(
        solo_zmbc.exists(),
        "unrelated file should encode independently: {}",
        solo_zmbc.display()
    );
    assert_eq!(
        zmbc_frame_count(&solo_zmbc),
        n_solo,
        "solo.zmbc frame_count should be the solo's own ({n_solo})"
    );

    eprintln!(
        "[e2e-auto-seq] PASS: {total_seq} frames (astral 3-file seq) → astral.zmbc; \
         {n_solo} frames → solo.zmbc"
    );
}

/// Per-GOP variants: auto mode must concat a heterogeneous
/// `prefix_NNN` sequence (different dimensions + pixel formats) into ONE
/// `.zmbc` where each GOP keeps its own resolution + pixel format — instead
/// of hard-rejecting on the spec mismatch like explicit `--concat` does
/// (the user's real-world `astral_001..006.avi` capture set).
///
/// Asserts end-to-end through the real binary:
///   1. `seq_001.avi` (64×48 rgb24) + `seq_002.avi` (96×72 rgb555le) under
///      the same `seq_` prefix encode into `<dir>/seq.zmbc` with the summed
///      frame count.
///   2. The header's global pixel format is the greedy maximum (rgb24 /
///      Rgb888) and FLAG_PER_GOP_PIXEL_FORMAT is set.
///   3. Seeking to input 2's first frame decodes at 96×72 (its own per-GOP
///      dims + bpp), proving the per-GOP pixel-format decode path works
///      (SeekableZmbcReader honors `gop_pixel_format`).
///   4. `verify` decodes every GOP cleanly (it recreates the inner decoder
///      with each GOP's own pixel format).
#[test]
fn e2e_auto_mode_concats_heterogeneous_sequence_per_gop_variants() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_auto_variants");
    let out_dir = tmp.path().join("encoded");
    let out_dir_slash = format!("{}/", out_dir.display());
    let clip_a = tmp.path().join("seq_001.avi");
    let clip_b = tmp.path().join("seq_002.avi");

    // Deliberately heterogeneous sequence: different dims AND pixel formats.
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 96, 72, 30, 1, "rgb555le", 1.0);
    let n_a = clip_frame_count(&clip_a);
    let n_b = clip_frame_count(&clip_b);
    assert!(n_a > 0 && n_b > 0, "ffmpeg produced empty clips");

    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("encode")
        .arg("--from-video")
        .arg(&clip_a)
        .arg(&clip_b)
        .arg("-o")
        .arg(&out_dir_slash)
        .arg("--mode")
        .arg("zlib")
        .arg("--no-audio")
        // Deterministic: disable the per-GOP PAL8 auto-detect so the
        // only per-GOP pixel-format stamps come from the variants path.
        .arg("--no-per-gop-pal8-detect");
    cmd.stdin(std::process::Stdio::null());
    let output = cmd.output().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        output.status.success(),
        "zmbc-encoder encode auto heterogeneous failed (status={}):\nStderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );

    let zmbc = out_dir.join("seq.zmbc");
    assert!(
        zmbc.exists(),
        "heterogeneous sequence should concat into seq.zmbc: {}",
        zmbc.display()
    );

    // Header: greedy-max pixel format + per-GOP pixel-format flag + summed
    // frame count, then per-GOP dims/pf decode on both inputs' GOPs.
    use zmbc_core::SeekableZmbcReader;
    let mut reader = SeekableZmbcReader::new(std::fs::File::open(&zmbc).expect("open seq.zmbc"))
        .unwrap_or_else(|e| panic!("parse seq.zmbc header: {e}"));
    let header = reader.header();
    assert_eq!(
        header.frame_count,
        n_a + n_b,
        "seq.zmbc frame_count should sum both inputs ({n_a}+{n_b})"
    );
    assert_eq!(
        header.pixel_format,
        zmbc_core::PixelFormat::Rgb888,
        "header pixel format must be the greedy max (rgb24 bpp=3 > rgb555 bpp=2)"
    );
    assert!(
        header.flags.has_per_gop_pixel_format(),
        "FLAG_PER_GOP_PIXEL_FORMAT must be set for a heterogeneous sequence"
    );

    let frame_a = reader.seek_to_frame(0).unwrap();
    assert_eq!(
        (frame_a.width, frame_a.height),
        (64, 48),
        "input 1's GOP keeps its own dims"
    );
    assert_eq!(frame_a.pixels.len(), 64 * 48 * 4);
    let frame_b = reader.seek_to_frame(n_a as u64).unwrap();
    assert_eq!(
        (frame_b.width, frame_b.height),
        (96, 72),
        "input 2's GOP keeps its own dims (per-GOP variants)"
    );
    assert_eq!(
        frame_b.pixels.len(),
        96 * 72 * 4,
        "input 2 decodes at its own bpp (Rgb555, not the header's Rgb888)"
    );
    drop(reader);

    // `verify` decodes every GOP with its own pixel format.
    let verify = Command::new(env!("CARGO"))
        .current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("verify")
        .arg("--input")
        .arg(&zmbc)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn zmbc-encoder verify");
    assert!(
        verify.status.success(),
        "verify failed on heterogeneous variants file (status={}):\nStderr:\n{}",
        verify.status,
        String::from_utf8_lossy(&verify.stderr),
    );

    eprintln!(
        "[e2e-auto-variants] PASS: {n_a}+{n_b} frames, header pf = greedy max, \
         per-GOP dims/pf decode + verify clean"
    );
}

/// The `pack` subcommand was renamed `encode` with NO hidden alias — this
/// regression fence asserts `pack` is hard-rejected (clap exits non-zero
/// with "unrecognized subcommand") and the top-level help lists `encode`
/// as the encode entry point. Catches a future accidental alias or
/// re-registration.
#[test]
fn e2e_encode_rename_pack_is_rejected_and_help_lists_encode() {
    // Pure CLI-surface test: spawn the compiled test binary directly
    // (no ffmpeg/ffprobe/cargo needed — nothing is encoded here).
    let bin = env!("CARGO_BIN_EXE_zmbc-encoder");

    // 1. `pack` must be rejected with a clear error.
    let pack = Command::new(bin)
        .arg("pack")
        .arg("--help")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn zmbc-encoder pack --help");
    assert!(
        !pack.status.success(),
        "pack must be rejected, but the binary exited 0"
    );
    let pack_stderr = String::from_utf8_lossy(&pack.stderr);
    assert!(
        pack_stderr.contains("unrecognized subcommand") && pack_stderr.contains("pack"),
        "pack rejection should name the subcommand; got: {pack_stderr}"
    );

    // 2. Top-level help must list `encode` (and not list `pack` as a
    //    subcommand — the rename must not leave a visible alias).
    let help = Command::new(bin)
        .arg("--help")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn zmbc-encoder --help");
    assert!(help.status.success(), "zmbc-encoder --help should exit 0");
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_stdout.contains("encode"),
        "top-level help should list the encode subcommand; got:\n{help_stdout}"
    );
    // `pack` may legitimately appear in prose (e.g. "deep-pack"), so
    // scope the no-alias check to the Commands block.
    let commands_block = help_stdout
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("Commands:"))
        .take_while(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !commands_block.contains("pack"),
        "pack must not appear as a subcommand; Commands block:\n{commands_block}"
    );

    eprintln!(
        "[e2e-encode-rename] PASS: `pack` rejected ({:?}), help lists `encode`",
        pack_stderr.lines().next().unwrap_or(""),
    );
}

// ── Streaming-decoder byte-parity across the concat GOP boundary ────────
//
// Audit follow-up to the streaming GOP decoder coverage matrix: the
// bulk decoder (`decode_gop_atomic`) is exercised end-to-end on
// concatenated .zmbc content via `e2e_concat_two_compatible_inputs_sums_frames`
// above, but `GopStreamDecoder::try_next` is only ever tested on
// single-input encodes at the unit level (the 8 synthetic parity
// fixtures in `zmbc-core/src/decode.rs::tests` + the recently-added
// `e2e_streaming_decoder_byte_parity_for_matrix` over E2E_FIXTURES).
//
// The concat code path is interesting because each `encode --from-video a b …`
// iterates produces a sequence of GOPs in the same .zmbc where:
//   - GOP #0 → input A's frames (entire content; first GOP is a keyframe)
//   - GOP #1 → input B's frames (full content again — encoder emits a
//     fresh keyframe at each new input via `is_multiple_of` logic)
//
// The user-visible audit concern: at the GOP #0 → GOP #1 boundary,
// bulk decoder resets `prev_frame` via `apply_inner_keyframe_body`
// on the new keyframe; streaming decoder's per-GOP state machine
// (`GopStreamDecoder::new`) starts fresh on each new GOP block too.
// Asserting both paths produce byte-equal `.pixels` for every yielded
// frame at the boundary (and across the entire concat sequence) is
// the regression fence against any future divergence.
//
// Key design points vs the prior `e2e_streaming_decoder_byte_parity_for_matrix`:
//   - **Reuses the file-local helpers**: `TestTempDir`, `generate_test_clip`,
//     `clip_frame_count`, `run_encoder_concat` (same as the existing 3
//     tests).
//   - **Same triple gating** (ffmpeg/ffprobe/cargo), not `#[ignore]`gated.
//   - **Same doc-comment framing**: catch any future divergence between
//     the bulk and streaming decoder paths on real-world-style
//     concatenated content (not just single-input encodes).

/// Byte-equality check used by the streaming parity e2e. Reports only
/// the first-diverging-byte offset and total count — dumping the
/// full pixel Vec via default `assert_eq!` would flood stderr and
/// burn tens of seconds per failed compare on real-world fixtures.
fn assert_frames_byte_equal_concat(
    a: &zmbc_core::DecodedFrame,
    s: &zmbc_core::DecodedFrame,
    frame_idx: u32,
    gop_idx: usize,
) {
    assert_eq!(
        a.pixels.len(),
        s.pixels.len(),
        "GOP #{gop_idx}, frame #{frame_idx} pixel buffer length differs: \
         atomic={} streaming={}",
        a.pixels.len(),
        s.pixels.len()
    );
    if a.pixels == s.pixels {
        return;
    }
    let first_diff = a
        .pixels
        .iter()
        .zip(s.pixels.iter())
        .position(|(x, y)| x != y);
    let total_diff = a
        .pixels
        .iter()
        .zip(s.pixels.iter())
        .filter(|(x, y)| x != y)
        .count();
    panic!(
        "GOP #{gop_idx}, frame #{frame_idx} pixel parity FAIL: \
         first diverging byte = {first_diff:?}, total differing bytes = {total_diff}, \
         buffer length = {}",
        a.pixels.len()
    );
}

/// Two compatible testsrc clips (same dims/fps/pix_fmt) encode via
/// `encode --from-video a b …` into a single `.zmbc`. The test walks
/// every GOP with BOTH decoders (bulk `decode_gop_atomic` + streaming
/// `GopStreamDecoder::try_next`), asserting byte-equality of every
/// yielded `DecodedFrame.pixels` — including at the GOP #0 → GOP #1
/// boundary where input A's last frame meets input B's first keyframe.
///
/// Uses `rgb24` (RGB888, planar keyframes, byte-per-channel) so the
/// keyframe body's `deplanarize_pixels` path is also exercised —
/// catches any future divergence between the bulk decoder's
/// `apply_inner_keyframe_body` and a streaming decoder that bypasses
/// or inlines the keyframe body loader differently.
#[test]
fn e2e_concat_streaming_decoder_byte_parity_across_gop_boundary() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    use zmbc_core::{
        decompress, ContainerBlock, DecodedFrame, GopStreamDecoder, SeekableZmbcReader, ZmbzDecoder,
    };

    let tmp = TestTempDir::new("e2e_concat_streaming");
    let clip_a = tmp.path().join("a.mkv");
    let clip_b = tmp.path().join("b.mkv");
    let out = tmp.path().join("concat.zmbc");

    // Two 1-second testsrc clips at the same params (deterministic
    // identical content). The parity check is decoder-vs-decoder on
    // the SAME concat-emitted .zmbc, so identical source content is
    // fine — we just need both decoders to agree on every yielded
    // frame including the input-A → input-B GOP boundary.
    //
    // RGB888 (bgr24) was deliberately chosen because:
    //   1. It exercises `deplanarize_pixels` in both paths.
    //   2. RGB888 keyframes are planar (R/G/B planes), a stricter
    //      parity check than packed formats — any subtle byte-order
    //      divergence surfaces here first.
    //   3. It also runs the SKIP-frame path mid-GOP when consecutive
    //      identical delta content is produced (encode ran at default
    //      GOP size — only one GOP per input on a 30-frame source).
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 64, 48, 30, 1, "rgb24", 1.0);

    let n_a = clip_frame_count(&clip_a);
    let n_b = clip_frame_count(&clip_b);
    assert!(n_a > 0 && n_b > 0, "ffmpeg produced empty source clips");

    eprintln!(
        "[e2e-concat-streaming] encoding concat of {n_a}-frame clip_a + \
         {n_b}-frame clip_b → {out_path}",
        out_path = out.display(),
    );

    run_encoder_concat(&[&clip_a, &clip_b], &out, None);

    let n_out = zmbc_frame_count(&out);
    assert_eq!(
        n_out,
        n_a + n_b,
        "concat frame_count={n_out} != {n_a} + {n_b} (sum of inputs); \
         streaming concat dropped or duplicated frames"
    );

    // Walk every GOP. For each, decode via both bulk (`decode_gop_atomic`)
    // and streaming (`GopStreamDecoder::try_next`) against fresh
    // `ZmbzDecoder` instances, then assert byte-equality.
    let file = std::fs::File::open(&out).expect("open .zmbc");
    let mut reader = SeekableZmbcReader::new(file).expect("parse .zmbc header");
    let header = reader.header().clone();
    let compression = header.compression;

    let mut atomic_decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);
    let mut streaming_decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);

    let mut gop_count: usize = 0;
    let mut frame_idx: u32 = 0;
    while let Some(block) = reader.next_frame().expect("next_frame") {
        let ContainerBlock::Gop(gb) = &block;
        gop_count += 1;
        let n_minus_one = (gb.frame_count as u32).saturating_sub(1);
        let label = if gop_count == 1 {
            "input-A".to_string()
        } else {
            format!("input-{}", (b'A' + (gop_count - 1) as u8) as char)
        };

        eprintln!(
            "[e2e-concat-streaming] GOP #{gop_count} ({label}, \
                 frame_count={}, keyframe_decompressed={})",
            gb.frame_count, gb.video.keyframe_decompressed,
        );

        // ── Bulk path ────────────────────────────────────────────
        let atomic_frames = atomic_decoder
            .decode_gop_atomic(
                &gb.video.gop_video_payload,
                compression,
                gb.video.gop_video_uncompressed,
                gb.video.keyframe_decompressed,
                n_minus_one,
            )
            .unwrap_or_else(|e| panic!("GOP #{gop_count} ({label}) decode_gop_atomic failed: {e}"));

        // ── Streaming path ───────────────────────────────────────
        // Deliberately no pre-flight `len() == gop_video_uncompressed`
        // check mirroring `decode_gop_atomic`'s internal pre-flight —
        // we want `GopStreamDecoder::try_next`'s own trailing-bytes
        // cursor check to be independently validated.
        let decompressed = decompress(
            &gb.video.gop_video_payload,
            compression,
            gb.video.gop_video_uncompressed as usize,
        )
        .unwrap_or_else(|e| panic!("GOP #{gop_count} ({label}) decompress failed: {e}"));
        let mut stream = GopStreamDecoder::new(
            &mut streaming_decoder,
            &decompressed,
            gb.video.keyframe_decompressed,
            n_minus_one,
        );
        let mut streaming_frames: Vec<DecodedFrame> = Vec::new();
        loop {
            match stream.try_next() {
                Ok(Some(f)) => streaming_frames.push(f),
                Ok(None) => break,
                Err(e) => panic!("GOP #{gop_count} ({label}) GopStreamDecoder::try_next: {e}"),
            }
        }

        // ── Assert frame count + byte-equality ───────────────────
        assert_eq!(
            atomic_frames.len(),
            streaming_frames.len(),
            "GOP #{gop_count} ({label}) yield count mismatch: \
                 decode_gop_atomic returned {}, streaming returned {} \
                 (expected equal; n_minus_one={n_minus_one}). This is the \
                 cross-input transition surface when input {prev_label}'s \
                 last frame meets input {label}'s first keyframe.",
            atomic_frames.len(),
            streaming_frames.len(),
            prev_label = if gop_count > 1 {
                (b'A' + (gop_count - 2) as u8) as char
            } else {
                '-'
            },
        );
        for (i, (a, s)) in atomic_frames
            .iter()
            .zip(streaming_frames.iter())
            .enumerate()
        {
            assert_frames_byte_equal_concat(a, s, frame_idx + i as u32, gop_count);
        }

        frame_idx += gb.frame_count as u32;
    }

    // Sanity: ensure frame counter matches header.frame_count so the
    // walk is provably complete (a forgotten ContainerBlock match
    // arm would silently skip it).
    assert_eq!(
        frame_idx, header.frame_count,
        "concat walk counted {frame_idx} frames, but header.frame_count = {}; \
         the GOP walk skipped something — every ContainerBlock variant \
         must be either decoded or explicitly surfaced via assert",
        header.frame_count,
    );

    eprintln!(
        "[e2e-concat-streaming] PASS: {gop_count} concat GOPs, \
         {frame_idx} total frames ({n_a}+{n_b}); every decode_gop_atomic ↔ \
         GopStreamDecoder::try_next frame byte-equal across the input-A → \
         input-B GOP boundary",
    );
}

// Concat frame-count drift regression: non-integer-fps concat must keep n_out = sum(nb).
//
// Closes the 2-frame drift bug seen on opus-concat artifacts
// (`avi-zmbc/stuff-concat-opus160.zmbc`: header.frame_count = 3838 vs
// sum(nb_read_packets) = 3836 = +2). Root cause: `spawn_ffmpeg_video_pipe`
// invoked ffmpeg's rawvideo pipe with the default CFR sync mode;
// ffmpeg duplicated the last video frame whenever the MKV container's
// `duration` field slightly exceeded the video track's last-decoded-PTS.
//
// The fix is in `zmbc-encoder/src/streaming.rs`:
//   1. `cmd.args(["-vsync", "0"])` is now passed BEFORE the first
//      `-i` so ffmpeg passes through each input's exact
//      `nb_read_packets` decoded frames without any CFR duplication.
//      (`-vsync 0` is the previous spelling of `-fps_mode passthrough`;
//      former supported by ffmpeg >= 4.x per DEPS.md, latter is an
//      alias in ffmpeg 5+. `-vsync 0` is the safer cross-version
//      spelling here.)
//   2. The input-boundary GOP flush in the per-video loop is no
//      longer gated on `--multi-res`. Every input transition now
//      flushes any accumulated `gop_frames` as a sealed trailing GOP
//      whose first frame is a fresh keyframe, so input N+1's frames
// Concat frame-count drift regression: non-integer-fps concat must keep n_out = sum(nb).
//
// Closes the 2-frame drift bug seen on opus-concat artifacts
// (`avi-zmbc/stuff-concat-opus160.zmbc`: header.frame_count = 3838 vs
// sum(nb_read_packets) = 3836 = +2). Root cause: `spawn_ffmpeg_video_pipe`
// invoked ffmpeg's rawvideo pipe with the default CFR sync mode;
// ffmpeg duplicated the last video frame whenever the MKV container's
// `duration` field slightly exceeded the video track's last-decoded-PTS.
//
// The fix is in `zmbc-encoder/src/streaming.rs`:
//   1. `cmd.args(["-vsync", "0"])` is now passed BEFORE the first
//      `-i` so ffmpeg passes through each input's exact
//      `nb_read_packets` decoded frames without any CFR duplication.
//      (`-vsync 0` is the previous spelling of `-fps_mode passthrough`;
//      former supported by ffmpeg >= 4.x per DEPS.md, latter is an
//      alias in ffmpeg 5+. `-vsync 0` is the safer cross-version
//      spelling here.)
//   2. The input-boundary GOP flush in the per-video loop is no
//      longer gated on `--multi-res`. Every input transition now
//      flushes any accumulated `gop_frames` as a sealed trailing GOP
//      whose first frame is a fresh keyframe, so input N+1's frames
//      are decoded against input N+1's own keyframe — not as a
//      delta against input N's last-frame state.
//
// This test generates two 30000/1001 (NTSC ~29.97 fps) testsrc clips
// — same family as the `stuff-concat-opus160.zmbc` artifact in
// `avi-zmbc/`, where the chunked-muxed-audio MKV container drift
// triggered the +2 frame duplication — and asserts the canonical
// `header.frame_count == sum(nb_read_packets)` invariant on the
// concat-emitted `.zmbc`. The framerate is deliberately non-integer so
// any `MKV duration vs last-decoded-PTS` mismatch amplifies the CFR
// duplication risk — the canonical reproducer of the old drift bug.
#[test]
fn e2e_concat_non_integer_fps_avoids_frame_drift() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_concat_a7_vsync");
    let clip_a = tmp.path().join("a.mkv");
    let clip_b = tmp.path().join("b.mkv");
    let out = tmp.path().join("concat_vsync.zmbc");

    // 64x48 x 30000/1001 (NTSC ~29.97 fps) x rgb24 x 1 s.
    generate_test_clip(&clip_a, 64, 48, 30000, 1001, "rgb24", 1.0);
    generate_test_clip(&clip_b, 64, 48, 30000, 1001, "rgb24", 1.0);

    let n_a = clip_frame_count(&clip_a);
    let n_b = clip_frame_count(&clip_b);
    assert!(n_a > 0 && n_b > 0, "ffmpeg produced empty source clips");

    run_encoder_concat(&[&clip_a, &clip_b], &out, None);

    let n_out = zmbc_frame_count(&out);
    assert_eq!(
        n_out,
        n_a + n_b,
        "concat frame-count drift regression: non-integer-fps concat frame_count={n_out} \
         != {n_a} + {n_b} (sum of inputs); ffmpeg's rawvideo pipe \
         duplicated the last video frame due to missing -vsync 0 / \
         -fps_mode passthrough (or the input-boundary GOP flush \
         leaked delta frames into the next input's stream)"
    );

    eprintln!(
        "[e2e-concat-a7] PASS: {n_a}+{n_b}={} frames at 30000/1001 fps in {out_path}",
        n_a + n_b,
        out_path = out.display()
    );
}
