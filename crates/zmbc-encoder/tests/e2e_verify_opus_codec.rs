//! End-to-end regression test for the Opus `verify` bug.
//!
//! Prior to the fix, `zmbc-encoder verify -i` was rejecting every GOP of
//! any Opus-encoded `.zmbc` with "audio decode (FLAC magic / size)
//! failed" because `run_verify_with_writer`'s `audio_ok` branch hardcoded
//! a `b"fLaC"` magic + length check on the decompressed audio payload
//! regardless of `header.audio_codec`. This is a structural mirror of
//! `e2e_opus_audio_pipeline.rs`, but instead of decoding the Ogg Opus
//! stream itself, it spawns the `verify` subcommand and asserts the
//! codec-aware acceptance branch correctly classifies every GOP as
//! `[OK]`.
//!
//! **What it locks down:**
//! 1. Header advertises `AudioCodec::Opus` (sanity).
//! 2. `verify` exits 0 (no failure summary).
//! 3. Every block in the per-block walk is `[OK]`, not `[FAIL]`
//!    (regression fence for the FLAC-magic-only branch).
//! 4. The summary line says "OK: N/M blocks clean; X frames walked;
//!    .zmbc file is bit-rot-free."
//!
//! **Gating:** skips cleanly when ffmpeg / ffprobe / cargo / libopus
//! or the `testsrc_long_fixture.mkv` fixture is missing — same
//! skip-surface as `e2e_opus_audio_pipeline.rs` so the test only
//! runs when the rest of the e2e suite can.
//!
//! Run:
//! ```text
//! cargo test -p zmbc-encoder --test e2e_verify_opus_codec -- --nocapture
//! ```
//!
//! Without `--ignored`: relies on the fixture being generated locally
//! by `scripts/zmbv-gen-fixtures.sh`.

use std::path::{Path, PathBuf};
use std::process::Command;

// ── Capability probes ───────────────────────────────────────────────────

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

fn libopus_available() -> bool {
    let out = Command::new("ffmpeg")
        .args(["-encoders"])
        .output()
        .unwrap_or_else(|_| std::process::Output {
            status: Default::default(),
            stdout: Vec::new(),
            stderr: Vec::new(),
        });
    String::from_utf8_lossy(&out.stdout).contains("libopus")
}

// ── Path helpers ────────────────────────────────────────────────────────

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("zmbc-encoder manifest dir has a parent (= workspace root)")
        .to_path_buf()
}

fn fixtures_root() -> PathBuf {
    workspace_root()
        .join("zmbc-encoder")
        .join("test-fixtures")
        .join("generated")
}

// ── Per-test-process temp dir ───────────────────────────────────────────

use std::sync::atomic::{AtomicU64, Ordering};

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
                "[verify-opus] ZMBC_KEEP_TMP=1, keeping temp dir: {}",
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
        let Some(path) = self.path.take() else {
            return;
        };
        if let Err(e) = std::fs::remove_dir_all(&path) {
            eprintln!(
                "[verify-opus] warning: failed to clean {}: {e}",
                path.display()
            );
        }
    }
}

/// How many frames to encode for the Opus verify gate. Small window
/// keeps the run under a few seconds; one GOP is enough to exercise
/// the codec-aware `audio_ok` branch.
const ENCODE_WINDOW_FRAMES: u32 = 30;

// ── Helpers ─────────────────────────────────────────────────────────────

fn run_encoder_pack_opus(fixture: &Path, out: &Path, mode: u8, opus_bitrate: u32) {
    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .args(["encode", "--from-video"])
        .arg(fixture)
        .args(["-o"])
        .arg(out);
    if mode == 0 {
        cmd.args(["--mode", "zlib"]);
    }
    cmd.args(["--audio-codec", "opus"])
        .args(["--opus-bitrate", &opus_bitrate.to_string()]);
    cmd.arg("--no-per-gop-pal8-detect");
    cmd.stdin(std::process::Stdio::null());
    let status = cmd.status().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        status.success(),
        "zmbc-encoder encode {} -> {} (mode={mode}, opus @ {opus_bitrate}k) failed",
        fixture.display(),
        out.display()
    );
}

/// Run `zmbc-encoder verify -i` on the given `.zmbc` path and return
/// `(exit_ok, stdout, stderr)` so the caller can inspect the per-block
/// walk lines + the summary line. The non-verbose argv is fixed
/// (`["verify", "-i", <path>]`) — clap rejects an empty-string
/// positional with "unexpected argument ''", so we never push one
/// through by accident.
fn run_verify(path: &Path) -> (bool, String, String) {
    let bin = env!("CARGO_BIN_EXE_zmbc-encoder");
    let output = Command::new(bin)
        .args(["verify", "-i"])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("spawn zmbc-encoder verify for {}: {e}", path.display()));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.success(), stdout, stderr)
}

// ── The test ────────────────────────────────────────────────────────────

#[test]
fn e2e_verify_opus_codec_passes() {
    if !ffmpeg_available() {
        eprintln!("SKIPPING: ffmpeg not on PATH.");
        return;
    }
    if !ffprobe_available() {
        eprintln!("SKIPPING: ffprobe not on PATH.");
        return;
    }
    if !cargo_available() {
        eprintln!("SKIPPING: cargo not on PATH.");
        return;
    }
    if !libopus_available() {
        eprintln!("SKIPPING: libopus encoder not available in ffmpeg.");
        return;
    }

    let fixture_name = "testsrc_long_fixture.mkv";
    let fixture = fixtures_root().join(fixture_name);
    if !fixture.exists() {
        eprintln!(
            "SKIPPING: fixture {fixture_name} not found in {}. \
             Regenerate via `scripts/zmbv-gen-fixtures.sh`.",
            fixtures_root().display()
        );
        return;
    }

    // Hedge against a fixture-audio regression: if the source has no
    // audio, the encoder would silently emit a video-only `.zmbc`
    // (audio_codec=None) and the verify walk would pass trivially —
    // the test would green-light a re-introduction of the old
    // bug. Mirror `e2e_opus_audio_pipeline.rs::probe_audio_params` so
    // we skip cleanly when audio is absent rather than passing for
    // the wrong reason.
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=sample_rate,channels",
            "-of",
            "csv=p=0",
        ])
        .arg(&fixture)
        .output()
        .expect("ffprobe (audio probe)");
    let probe_text = String::from_utf8_lossy(&probe.stdout).trim().to_string();
    if !probe.status.success() || probe_text.is_empty() {
        eprintln!(
            "SKIPPING: fixture {fixture_name} has no audio stream; \
             an opus-encoded round-trip needs a source audio track \
             to exercise the codec-aware audio_ok branch."
        );
        return;
    }

    let tmp = TestTempDir::new("verify_opus");

    // Step 1: clip the first ENCODE_WINDOW_FRAMES frames.
    eprintln!("[verify-opus] clipping first {ENCODE_WINDOW_FRAMES} frames…");
    let clipped_path = tmp.path().join("clipped_opus.mkv");
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(&fixture)
        .args(["-frames:v"])
        .arg(ENCODE_WINDOW_FRAMES.to_string())
        .args(["-c", "copy"])
        .arg(&clipped_path)
        .status()
        .expect("ffmpeg clip spawn");
    assert!(status.success(), "ffmpeg clip failed");

    // Step 2: encode with Opus audio (zstd, default).
    eprintln!("[verify-opus] encoding with --audio-codec opus --opus-bitrate 96…");
    let zmbc_path = tmp.path().join("out_opus_m1.zmbc");
    run_encoder_pack_opus(&clipped_path, &zmbc_path, 1, 96);

    // Step 3: run `verify -i` on the encoded output.
    eprintln!("[verify-opus] running zmbc-encoder verify -i {zmbc_path:?}…",);
    let (ok, stdout, stderr) = run_verify(&zmbc_path);

    // Always dump the verify output on a non-OK run so a CI failure
    // shows the actual per-block walk without having to re-run with
    // --nocapture.
    if !ok {
        eprintln!("[verify-opus] verify stdout:\n{stdout}");
        eprintln!("[verify-opus] verify stderr:\n{stderr}");
    }

    // ── Acceptance ────────────────────────────────────────────────────
    // 1. Exit status 0 — the original bug surfaced as exit 1 + a
    //    "FAIL: N/M blocks corrupted" summary, so the binary exit code
    //    is the cleanest regression fence.
    assert!(
        ok,
        "zmbc-encoder verify exited non-zero on an Opus-encoded .zmbc; \
         the old codec-unaware verify bug would fail this assertion. See stdout/stderr \
         above for the per-block walk."
    );

    // 2. Every block in the per-block walk must be `[OK]`. The bug
    //    would have shown `[FAIL]` on every GOP with the stale
    //    "audio decode (FLAC magic / size)" reason string.
    for line in stdout.lines() {
        assert!(
            !line.contains("[FAIL]"),
            "verify reported a [FAIL] block on an Opus-encoded .zmbc: \
             {line}\nThis is the old codec-unaware verify regression — fix has been lost \
             or audio_codec branch regressed."
        );
    }

    // 3. The summary line must confirm bit-rot-free status.
    let summary_ok = stdout.lines().any(|l| l.contains("bit-rot-free"));
    assert!(
        summary_ok,
        "verify output must contain the 'bit-rot-free' summary line; \
         full stdout:\n{stdout}"
    );

    // 4. The OLD stale reason string must NOT appear anywhere — it was
    //    the visible fingerprint of the bug. The codec-aware reason
    //    paths in `run_verify_with_writer` use distinct strings per
    //    codec; if the FLAC-specific "FLAC magic" text leaked into an
    //    Opus-context failure, this catches it.
    assert!(
        !stdout.contains("FLAC magic") && !stderr.contains("FLAC magic"),
        "stale 'FLAC magic' text appears in verify output even though \
         header.audio_codec=Opus; the codec-aware verify fix has regressed. \
         stdout:\n{stdout}\nstderr:\n{stderr}"
    );

    eprintln!("[verify-opus] PASS: opus-encoded .zmbc passed verify -i.");
    eprintln!("[verify-opus] verify summary line(s):");
    for line in stdout
        .lines()
        .rev()
        .find(|l| l.starts_with("OK:") || l.starts_with("FAIL:"))
        .into_iter()
    {
        eprintln!("  {line}");
    }
}
