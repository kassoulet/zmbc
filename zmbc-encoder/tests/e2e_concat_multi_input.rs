#![allow(clippy::doc_lazy_continuation)]
//! End-to-end integration test for ROADMAP §6.32 — `pack --from-video`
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
// ZMBV_KEEP_TMP escape hatch is consistent across the e2e suite.

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestTempDir {
    path: Option<PathBuf>,
    keep: bool,
}

impl TestTempDir {
    fn new(prefix: &str) -> Self {
        let pid = std::process::id();
        let counter = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("zmbv_test_{prefix}_{pid}_{counter}"));
        let keep = std::env::var_os("ZMBV_KEEP_TMP").is_some();
        std::fs::create_dir_all(&path).expect("create test temp dir");
        if keep {
            eprintln!(
                "[e2e-concat] ZMBV_KEEP_TMP=1, keeping temp dir: {}",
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

/// Run `cargo run --bin zmbc-encoder pack --from-video a b … -o out -m 0`
/// from the workspace root. When `expected_failure_in_stderr` is
/// `Some(needle)`, asserts the binary exits non-zero AND its stderr
/// contains `needle`. When `None`, asserts exit success.
fn run_encoder_concat(
    inputs: &[&Path],
    out: &Path,
    expected_failure_in_stderr: Option<&str>,
) -> Option<String> {
    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .arg("pack");
    for input in inputs {
        cmd.arg("--from-video").arg(input);
    }
    cmd.args([
        "-o",
        out.to_str().expect("UTF-8 output path"),
        "-m",
        "0",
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

/// Framerate mismatch across inputs is hard-rejected by
/// `validate_concat_inputs` before any ffmpeg pipe is spawned —
/// the binary exits non-zero and stderr names the framerate as the
/// offending field.
#[test]
fn e2e_concat_framerate_mismatch_is_rejected() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_concat_fr_mismatch");
    let clip_a = tmp.path().join("a.mkv");
    let clip_b = tmp.path().join("b.mkv");
    let out = tmp.path().join("concat.zmbc");

    // 30/1 vs 60/1 — same dimensions + pix_fmt, only the framerate
    // numerator differs (the validator compares both num AND den).
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 64, 48, 60, 1, "rgb24", 1.0);

    run_encoder_concat(&[&clip_a, &clip_b], &out, Some("framerate"));
    eprintln!("[e2e-concat] framerate-mismatch reject PASS");
}

/// Pixel-format mismatch across inputs is hard-rejected. Same shape
/// as the framerate-mismatch test — ffmpeg never gets a second pipe
/// started because the upfront probe loop catches the diff.
#[test]
fn e2e_concat_pixel_format_mismatch_is_rejected() {
    if !ffmpeg_available() || !ffprobe_available() || !cargo_available() {
        eprintln!("SKIPPING: ffmpeg/ffprobe/cargo not on PATH.");
        return;
    }

    let tmp = TestTempDir::new("e2e_concat_pf_mismatch");
    let clip_a = tmp.path().join("a.mkv");
    let clip_b = tmp.path().join("b.mkv");
    let out = tmp.path().join("concat.zmbc");

    // 30/1 vs 30/1 — same framerate, different pix_fmt.
    generate_test_clip(&clip_a, 64, 48, 30, 1, "rgb24", 1.0);
    generate_test_clip(&clip_b, 64, 48, 30, 1, "rgb555le", 1.0);

    run_encoder_concat(&[&clip_a, &clip_b], &out, Some("pixel format"));
    eprintln!("[e2e-concat] pixel-format-mismatch reject PASS");
}
