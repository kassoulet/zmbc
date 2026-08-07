#![allow(clippy::doc_lazy_continuation)]
//! End-to-end lossless comparison against source video (§3.3) —
//! walks the entire `zmbc-encoder --from-video` pipeline for each
//! fixture × compression mode × keyframe-interval combination and
//! asserts byte-exact pixel match against ffmpeg reference frames.
//!
//! # What it locks down
//!
//! For every pixel format supported by the codec, the pipeline:
//!
//! 1. Decodes the fixture via `ffmpeg -c copy` (stream-copy preserves
//!    the source byte-for-byte).
//! 2. Re-encodes the first N frames through `zmbc-encoder encode`.
//! 3. Decodes the resulting `.zmbc` back through the public
//!    `SeekableZmbcReader` + `ZmbzDecoder` API.
//! 4. Compares every sampled frame pixel-exact against an ffmpeg
//!    reference dump, either by inverse-mapping decoded RGBA back to
//!    the source pixel format (RGB565, RGB555, XRGB8888) or by comparing
//!    RGBA directly (pal8, where the codec's palette expansion is
//!    deterministic).
//! 5. Any divergence — even a single byte — is a hard test failure.
//!
//! # Test coverage matrix
//!
//! | Pixel format         | Modes  | Keyframe intervals | Fixture(s) |
//! |---|---|---|---|
//! | RGB565le (CFR)       | 0, 1   | default (500), 1   | mandelbrot, testsrc, squeezed_007 |
//! | RGB565le (VFR 30000/1001, 5012/100) | 0, 1 | default       | vfr-ntsc_testsrc, vfr-5012_testsrc |
//! | XRGB8888 (bgr0)      | 0, 1   | default            | dope_003 (CFR), xtal_004 (CFR) |
//! | Pal8 (CFR)           | 0, 1   | default            | pal8_testsrc, 1337 |
//! | Pal8 (VFR 5012/100)  | 0, 1   | default            | pal8_vfr_testsrc |
//! | RGB555le (CFR)       | 0, 1   | default            | rgb555_testsrc |
//! | RGB555le (VFR 5012/100) | 0, 1 | default            | rgb555_vfr_testsrc |
//! | RGB888 (bgr24 CFR)   | 0, 1   | default            | bgr24_testsrc |
//! | RGB888 (bgr24 VFR 5012/100) | 0, 1 | default       | rgb888_vfr_testsrc |
//! | K=600 long-GOP delta | 0, 1   | 600                | testsrc (reused) |
//! | §6.35 per-GOP time/audio | 0, 1   | default          | vfr-5012_testsrc (reused, `--per-gop-time-audio`) |
//! | §6.31.3 memory-estimate per-GOP | 0, 1 | default | testsrc (reused, `--per-gop-time-audio` CFR) |
//!
//! # Inputs and outputs
//!
//! - **Fixtures**: `zmbc-encoder/test-fixtures/generated/<name>.mkv`
//! - **Report**: `target/e2e_lossless_report.html`. Always written.
//!   Compared PNGs use base64-embedded PNGs (no external assets).
//!
//! # Permissions
//!
//! - Skips (with `eprintln!` explaining why) when ffmpeg / ffprobe /
//!   cargo is missing or the fixtures are absent. CI without these
//!   tools still passes.
//! - On success, prints `OK` per fixture with CRC and pixel counts.
//! - On failure, prints a clear `FAIL` with first diverging byte and
//!   keeps the report on disk for inspection.
//!
//! Run:
//! ```text
//! cargo test -p zmbc-encoder --test e2e_lossless_round_trip -- --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crc32c::crc32c;

// ── Fixtures under test ──────────────────────────────────────────────────
//
// Each entry specifies the fixture file name, the ffprobe pix_fmt string,
// the ZMBC [`zmbc_core::PixelFormat`], compression modes to test, and
// the keyframe interval (0 = default 500).
//
// `source_root` determines which directory the fixture is looked up in:
// - `FixtureRoot::Generated` → `zmbc-encoder/test-fixtures/generated/`
// - `FixtureRoot::AviRepack` → `avi-repack/` (real-world DOSBox captures)
//
// For pal8 sources, the reference comparison is done in RGBA space
// (the decoded RGBA is compared directly against ffmpeg-extracted RGBA
// reference frames). For all other formats, the decoded RGBA is
// inverse-mapped back to the source pixel format using bit-replication
// properties of `raw_to_rgba`.
const E2E_FIXTURES: &[FixtureSpec] = &[
    // ── Synthetic lavfi fixtures (RGB565le) ───────────────────────────
    FixtureSpec {
        name: "mandelbrot_long_fixture.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbc_core::PixelFormat::Rgb565,
        modes: &[0, 1],
        keyframe_interval: 0, // default (500)
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    FixtureSpec {
        name: "testsrc_long_fixture.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbc_core::PixelFormat::Rgb565,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    // RGB565le K=1 (all-intra) — every frame is a keyframe
    FixtureSpec {
        name: "testsrc_long_fixture.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbc_core::PixelFormat::Rgb565,
        modes: &[0, 1],
        keyframe_interval: 1,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    // ── Real-world avi-repack: RGB565le ───────────────────────────────
    // squeezed_007 is a real DOSBox capture at native 320×200 (no zoom).
    FixtureSpec {
        name: "squeezed_007.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbc_core::PixelFormat::Rgb565,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::AviRepack,
        per_gop_time_audio: false,
    },
    // ── XRGB8888 (bgr0) — real-world avi-repack ───────────────────────
    // dope_003 is a real DOSBox capture at native 320×200 (no zoom),
    // so detect_zoom does NOT rescale it — reference dimensions match
    // the encoded .zmbc exactly.
    FixtureSpec {
        name: "dope_003.mkv",
        pix_fmt: "bgr0",
        pixel_format: zmbc_core::PixelFormat::Xrgb8888,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::AviRepack,
        per_gop_time_audio: false,
    },
    // ── Pal8 — synthetic + real-world ─────────────────────────────────
    // Synthetic pal8 fixture (deterministic, always available)
    FixtureSpec {
        name: "pal8_testsrc_long_fixture.mkv",
        pix_fmt: "pal8",
        pixel_format: zmbc_core::PixelFormat::Pal8,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    // Real-world pal8 ZMBV **in AVI** — the only fixture that reaches the
    // native ZMBV decode path (`native_avi.rs`), which is what the encoder
    // uses by default for DOSBox captures. Every other pal8 fixture is an
    // .mkv and therefore routes through ffmpeg, so the native path had no
    // end-to-end losslessness coverage at all; a delta-palette misparse
    // there corrupted every delta frame while all 19 .mkv cases stayed
    // green. Cut by `scripts/zmbv-cut-avi.py` from a deliberately
    // high-motion window whose 29 delta frames all carry DELTAPAL — where
    // the source is static, a broken delta decode copies blocks through
    // unchanged and still lands on the right pixels.
    FixtureSpec {
        name: "pal8_zmbv_native_fixture.avi",
        pix_fmt: "pal8",
        pixel_format: zmbc_core::PixelFormat::Pal8,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    // Real-world pal8 capture (exercises palette extraction on actual
    // content with varied color distributions).
    FixtureSpec {
        name: "1337.mkv",
        pix_fmt: "pal8",
        pixel_format: zmbc_core::PixelFormat::Pal8,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::AviRepack,
        per_gop_time_audio: false,
    },
    // ── RGB555le fixture (15 bpp, 5 bits per channel) ─────────────────
    FixtureSpec {
        name: "rgb555_testsrc_long_fixture.mkv",
        pix_fmt: "rgb555le",
        pixel_format: zmbc_core::PixelFormat::Rgb555,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    // ── VFR fixtures (variable framerate) ─────────────────────────────
    FixtureSpec {
        name: "vfr-ntsc_testsrc_long_fixture.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbc_core::PixelFormat::Rgb565,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    FixtureSpec {
        name: "vfr-5012_testsrc_long_fixture.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbc_core::PixelFormat::Rgb565,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    // ── RGB888 fixture (24-bit, planar R+G+B keyframes) ───────────────
    // bgr24 byte order on disk matches the encoder's wire layout
    // (planarize_pixels extracts R,G,B from BGR interleaved bytes).
    // Closes the §3.3 RGB888 row of the matrix (deferred after the
    // RGB555le row landed in commit f194982).
    FixtureSpec {
        name: "bgr24_testsrc_long_fixture.mkv",
        pix_fmt: "bgr24",
        pixel_format: zmbc_core::PixelFormat::Rgb888,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    // ── K=600 fixture (long-GOP delta-chain code path) ────────────────
    // Reuses `testsrc_long_fixture.mkv` (already in CUSTOM_SOURCES
    // for the K=1 all-intra and default K=500 rows). The fixture
    // file itself is unchanged — the only thing this row varies is
    // the encoder's `--keyframe-interval 600` argument, which forces
    // the encoder's `is_multiple_of` keyframe-placement logic to
    // emit one I-frame at frame 0 followed by a chain of P-frame
    // deltas for the rest of the 30-frame encode window.
    //
    // Closes ROADMAP §3.3 K=600 row: the e2e test only needs to
    // verify that the long-K CLI argument is plumbed through and
    // doesn't crash — it doesn't need to encode 601 actual frames
    // per round-trip (the existing `ENCODE_WINDOW_FRAMES = 30`
    // hard-clip keeps CI time bounded).
    FixtureSpec {
        name: "testsrc_long_fixture.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbc_core::PixelFormat::Rgb565,
        modes: &[0, 1],
        keyframe_interval: 600,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    // ── XRGB8888 (bgr0) fixture (real-world avi-repack) ───────────────
    // xtal_004 is a real DOSBox capture at 640 × 400. The content-
    // based zoom probe detects whether it is a 2× integer
    // zoom of 320×200 and rescales accordingly. The e2e test reads
    // the encoded .zmbc header dimensions and scales reference
    // frames to match, so both the native and downscaled outcomes
    // are validated byte-for-byte. The fixture is auto-extended to
    // ≥30 frames at fixture-generation time by
    // `scripts/zmbv-gen-fixtures.sh` (tpad=clone re-encode) so the
    // e2e matrix's `ENCODE_WINDOW_FRAMES = 30` clip-cap no longer
    // skips this row.
    FixtureSpec {
        name: "xtal_004_long_fixture.mkv",
        pix_fmt: "bgr0",
        pixel_format: zmbc_core::PixelFormat::Xrgb8888,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    // ── Per-pixel VFR coverage (§3.3 — closes H.1+# in the matrix) ────
    // Each row uses a 0.6 s × 5012/100 fps = ~30-frame SHORT-mode
    // fixture generated by `scripts/zmbv-gen-fixtures.sh`. The
    // 5012/100 fps choice matches the existing `vfr-5012_testsrc`
    // RFC-style arithmetic-rate VFR sample. bgr24 VFR (RGB888 row,
    // pix_fmt=bgr24 via rawvideo + -allow_raw_vfw 1) exercises the
    // same planar R+G+B keyframe body + PNG-Sub filter + inverse
    // `rgba_to_bgr24` round-trip as the existing CFR bgr24 row.
    FixtureSpec {
        name: "pal8_vfr_testsrc_long_fixture.mkv",
        pix_fmt: "pal8",
        pixel_format: zmbc_core::PixelFormat::Pal8,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    FixtureSpec {
        name: "rgb555_vfr_testsrc_long_fixture.mkv",
        pix_fmt: "rgb555le",
        pixel_format: zmbc_core::PixelFormat::Rgb555,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    FixtureSpec {
        name: "rgb888_vfr_testsrc_long_fixture.mkv",
        pix_fmt: "bgr24",
        pixel_format: zmbc_core::PixelFormat::Rgb888,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: false,
    },
    // ── §6.35 per-GOP framerate/audio block coverage ──────────────────
    // Reuses the existing vfr-5012_testsrc fixture (already exercised
    // CFR-style above without the flag) with `--per-gop-time-audio`
    // turned on. Milestone-1 writer contract: every GOP's block is a
    // verbatim copy of the header's own values (see ROADMAP §6.35) —
    // this row asserts that contract holds end-to-end through the
    // CLI, not just the unit-level round-trip tests in
    // `zmbc-core/tests/gop_block_time_audio_round_trip.rs`.
    FixtureSpec {
        name: "vfr-5012_testsrc_long_fixture.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbc_core::PixelFormat::Rgb565,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: true,
    },
    // ── M-bM-^BM-^Q6.31.3 memory estimator per-GOP-flag path ──────────────
    // Reuses the existing testsrc_long_fixture (CFR RGB565le) with
    // `--per-gop-time-audio` to exercise the piecewise estimator path
    // through the full encode pipeline. The encoder's milestone-1
    // writer emits uniform per-GOP blocks (all matching the header),
    // so the piecewise-max matches the header-only estimate — this
    // row verifies that the per-GOP-flag encode path does not regress
    // byte-for-byte round-trip stability and that the memory estimator
    // correctly activates the piecewise path (per_gop_piecewise=true).
    FixtureSpec {
        name: "testsrc_long_fixture.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbc_core::PixelFormat::Rgb565,
        modes: &[0, 1],
        keyframe_interval: 0,
        source_root: FixtureRoot::Generated,
        per_gop_time_audio: true,
    },
];

/// Determines which directory a fixture is looked up in.
///
/// - `Generated`: `zmbc-encoder/test-fixtures/generated/` — synthetic lavfi
///   fixtures created by `scripts/zmbv-gen-fixtures.sh`.
/// - `AviRepack`: `avi-repack/` at the workspace root — real-world DOSBox
///   captures repacked by `scripts/zmbv-repack.sh`.
#[derive(Clone, Copy)]
enum FixtureRoot {
    Generated,
    AviRepack,
}

/// How many evenly-spaced frames to extract & validate per fixture × mode.
/// 6 frames hits both keyframes and deltas and keeps the per-fixture
/// ffmpeg spawn count low.
const N_SAMPLE_FRAMES: usize = 6;

/// Number of frames to encode for each fixture. Sliced with
/// `-frames:v ${WINDOW_FRAMES}` to keep the encode round-trip under
/// CI push budgets (~6 s per fixture for 30 frames @ 50 fps with the
/// GOP-atomic encoder).
const ENCODE_WINDOW_FRAMES: u32 = 30;

struct FixtureSpec {
    name: &'static str,
    /// ffprobe pix_fmt string used for fixture probing.
    pix_fmt: &'static str,
    pixel_format: zmbc_core::PixelFormat,
    /// Compression modes to test (0 = zlib, 1 = zstd).
    modes: &'static [u8],
    /// Keyframe interval in frames. `0` = default (500).
    keyframe_interval: usize,
    /// Which root directory to look up the fixture in.
    source_root: FixtureRoot,
    /// When true, pack with `--per-gop-time-audio` and assert the
    /// round-tripped file's GOPs all carry a `time_audio` matching
    /// the header (§6.35 milestone-1 uniform-writer contract).
    per_gop_time_audio: bool,
}

impl FixtureSpec {
    /// Resolve the full path to this fixture.
    fn resolve_path(&self) -> PathBuf {
        match self.source_root {
            FixtureRoot::Generated => fixtures_root().join(self.name),
            FixtureRoot::AviRepack => avi_repack_root().join(self.name),
        }
    }

    /// The pix_fmt to use when extracting reference frames via ffmpeg.
    /// For pal8 sources we extract RGBA directly (the decoded codec
    /// output is RGBA and the palette expansion is deterministic).
    /// For all other formats we extract in the source pix_fmt and
    /// inverse-map the decoded RGBA back for comparison.
    fn reference_pix_fmt(&self) -> &'static str {
        match self.pixel_format {
            zmbc_core::PixelFormat::Pal8 => "rgba",
            _ => self.pix_fmt,
        }
    }

    /// Number of bytes per reference frame (after ffmpeg extraction).
    fn reference_bytes_per_frame(&self, width: u16, height: u16) -> usize {
        match self.pixel_format {
            zmbc_core::PixelFormat::Pal8 => width as usize * height as usize * 4, // RGBA
            _ => width as usize * height as usize * self.pixel_format.bpp_bytes(),
        }
    }

    /// True when this fixture must be handed to the encoder as-is instead of
    /// being stream-copy clipped.
    ///
    /// ffmpeg's AVI muxer refuses ZMBV pal8 ("PAL8 with 24 bps is not
    /// allowed"), so [`clip_first_n_frames`] cannot produce a short `.avi`;
    /// clipping to `.mkv` instead would send the encoder down the ffmpeg
    /// decode path and defeat the point of the fixture. These are committed
    /// pre-trimmed to exactly [`ENCODE_WINDOW_FRAMES`] frames.
    fn use_verbatim(&self) -> bool {
        self.name.ends_with(".avi")
    }

    /// Unique key for this spec + mode combination for labelling.
    fn mode_label(&self, mode: u8) -> String {
        let stem = self.name.trim_end_matches(".mkv").trim_end_matches(".avi");
        let kf = if self.keyframe_interval == 0 {
            String::new()
        } else {
            format!("_K{}", self.keyframe_interval)
        };
        let ta = if self.per_gop_time_audio { "_ta" } else { "" };
        format!("{stem}_m{mode}{kf}{ta}")
    }
}

// ── layout ───────────────────────────────────────────────────────────────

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

/// Real-world DOSBox captures repacked by `scripts/zmbv-repack.sh`.
fn avi_repack_root() -> PathBuf {
    workspace_root().join("avi-repack")
}

fn report_path() -> PathBuf {
    workspace_root()
        .join("target")
        .join("e2e_lossless_report.html")
}

// ── Per-test-process temp dir (mirror of zmbc-core's TestTempDir) ────────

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
                "[e2e-lossless] ZMBC_KEEP_TMP=1, keeping temp dir: {}",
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
                "[e2e-lossless] warning: failed to clean {}: {e}",
                path.display()
            );
        }
    }
}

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

// ── ffmpeg helpers ───────────────────────────────────────────────────────

/// Total video stream packet count via `-count_packets`.
fn fixture_frame_count(fixture: &Path) -> u32 {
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
        .arg(fixture)
        .output()
        .expect("ffprobe (frame count)");
    assert!(
        out.status.success(),
        "ffprobe {} failed: {}",
        fixture.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("parse nb_read_packets: {e}"))
}

/// Stream-copy the first `n` frames.
///
/// `-allow_raw_vfw 1` is set so stream-copying a rawvideo-in-mkv source
/// (e.g. the bgr24 RGB888 fixture) succeeds — ffmpeg's matroska muxer
/// rejects raw RGB bitstream packets by default unless the
/// allow_raw_vfw flag flips the muxer into VFW-compatible raw RGB
/// mode. The flag is harmless when the source uses a non-rawvideo
/// codec (zmbv, libx264, etc.) since mux_raw_rgb is only consulted
/// when the actual packet bits are raw RGB.
fn clip_first_n_frames(src: &Path, n: u32, dst: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(src)
        .args(["-frames:v"])
        .arg(n.to_string())
        .args(["-c", "copy", "-allow_raw_vfw", "1"])
        .arg(dst)
        .stdin(std::process::Stdio::null())
        .status()
        .expect("ffmpeg clip spawn");
    assert!(
        status.success(),
        "ffmpeg clip to {n} frames failed (src={})",
        src.display()
    );
}

#[derive(Clone, Copy)]
struct ProbeFormat {
    width: u16,
    height: u16,
}

fn probe_pix_fmt_and_dims(fixture: &Path) -> Option<(String, ProbeFormat)> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,pix_fmt",
            "-of",
            "csv=p=0",
        ])
        .arg(fixture)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split(',');
    let w: u32 = parts.next()?.trim().parse().ok()?;
    let h: u32 = parts.next()?.trim().parse().ok()?;
    let pix = parts.next()?.trim().to_string();
    if pix.is_empty() {
        return None;
    }
    Some((
        pix,
        ProbeFormat {
            width: w.try_into().ok()?,
            height: h.try_into().ok()?,
        },
    ))
}

use base64::engine::general_purpose::STANDARD as STANDARD_ENGINE;
use base64::Engine as _;

// ── Audio param probing ──────────────────────────────────────────────────

/// Probe audio sample rate and channel count from the first audio stream.
/// Returns `None` when the fixture has no audio track.
fn probe_audio_params(fixture: &Path) -> Option<(u32, u8, u8)> {
    // Returns (sample_rate, channels, bits_per_sample). The
    // `bits_per_sample` column from ffprobe reflects the FLAC
    // stream's actual sample size for FLAC-in-MKV sources; for other
    // container/codec pairings we treat it as the sample_fmt cast
    // (e.g. pcm_s24le injects 24 bits, pcm_s32le injects 32 bits).
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=sample_rate,channels,bits_per_sample",
            "-of",
            "csv=p=0",
        ])
        .arg(fixture)
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.iter().all(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split(',');
    let sample_rate: u32 = parts.next()?.trim().parse().ok()?;
    let channels: u8 = parts.next()?.trim().parse().ok()?;
    let bits_per_sample_raw: u32 = parts.next()?.trim().parse().ok()?;
    let bits_per_sample = match bits_per_sample_raw {
        16..=32 => bits_per_sample_raw as u8,
        _ => {
            // Some FLAC streams report `0` for bits_per_sample when
            // the value is unhandled; treat as 16 (lavfi default).
            if bits_per_sample_raw == 0 {
                16
            } else {
                return None;
            }
        }
    };
    if sample_rate == 0 || channels == 0 {
        return None;
    }
    Some((sample_rate, channels, bits_per_sample))
}

// ── Run zmbc-encoder ─────────────────────────────────────────────────────

/// Spawn the workspace's `zmbc-encoder` binary via `cargo run`.
fn run_encoder_pack(
    clipped: &Path,
    out: &Path,
    mode: u8,
    keyframe_interval: usize,
    per_gop_time_audio: bool,
) {
    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .args(["encode", "--from-video"])
        .arg(clipped)
        .args(["-o"])
        .arg(out);
    if mode == 0 {
        cmd.args(["--mode", "zlib"]);
    }
    if keyframe_interval > 0 {
        cmd.args(["--keyframe-interval", &keyframe_interval.to_string()]);
    }
    if per_gop_time_audio {
        cmd.arg("--per-gop-time-audio");
    }
    // disable per-GOP PAL8 auto-detection for lossless round-trip
    // tests — auto-detection would re-encode low-colour GOPs as PAL8,
    // breaking the byte-exact comparison against the source pixel format.
    cmd.arg("--no-per-gop-pal8-detect");
    // disable per-GOP integer-zoom for lossless round-trip tests —
    // a 640×400 fixture like xtal_004 would otherwise be downscaled to
    // 320×200 per GOP, breaking the byte-exact comparison at source dims.
    cmd.arg("--no-per-gop-zoom");
    cmd.stdin(std::process::Stdio::null());
    let status = cmd.status().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        status.success(),
        "zmbc-encoder encode {} -> {} (mode={mode}, kf={keyframe_interval}, \
         per_gop_time_audio={per_gop_time_audio}) failed",
        clipped.display(),
        out.display()
    );
}

/// §6.35 milestone-1 writer contract check: the header advertises the
/// per-GOP time/audio block (either `HeaderFlags` bit set) and every
/// GOP's `time_audio` is `Some` and matches the header's own
/// framerate/audio fields verbatim (the encoder is CFR/single-rate
/// only today, so nothing else should ever appear here).
fn assert_time_audio_uniform_contract(zmbc_path: &Path, label: &str) {
    use zmbc_core::SeekableZmbcReader;

    let file = std::fs::File::open(zmbc_path).expect("open packed .zmbc");
    let mut reader = SeekableZmbcReader::new(file).expect("valid .zmbc");
    let header = reader.header().clone();
    assert!(
        header.flags.has_per_gop_time_audio_block(),
        "{label}: --per-gop-time-audio was passed but neither HeaderFlags \
         bit is set"
    );

    let mut gop_count = 0usize;
    while let Some(block) = reader.next_frame().expect("read block") {
        let zmbc_core::ContainerBlock::Gop(g) = block;
        gop_count += 1;
        let ta = g.time_audio.unwrap_or_else(|| {
            panic!(
                "{label}: GOP #{gop_count} has no time_audio block despite \
                 the header flag being set"
            )
        });
        assert_eq!(
            (ta.gop_framerate_num, ta.gop_framerate_den),
            (header.framerate.num, header.framerate.den),
            "{label}: GOP #{gop_count} framerate diverges from the header \
             (milestone-1 writer must emit uniform values)"
        );
        assert_eq!(
            (
                ta.gop_audio_codec,
                ta.gop_audio_channels,
                ta.gop_audio_sample_rate,
                ta.gop_audio_bits_per_sample
            ),
            (
                u8::from(header.audio_codec),
                header.audio_channels,
                header.audio_sample_rate,
                header.audio_bits_per_sample
            ),
            "{label}: GOP #{gop_count} audio params diverge from the header \
             (milestone-1 writer must emit uniform values)"
        );
    }
    assert!(gop_count > 0, "{label}: no GOPs found in packed file");
}

/// M-bM-^BM-^Q6.31.3 memory estimator piecewise-path assertion: open the
/// packed .zmbc, walk gop_stats, feed them into
/// `zmbc_encoder::estimate::estimate_peak_memory`, and verify that
/// the piecewise path is active (per_gop_piecewise=true) and the
/// byte-count components are internally consistent (worst_gop_total
/// M-bM-^RM-% frame_rgba, peak M-bM-^RM-% worst_gop_total + footer_index).
///
/// The encoder's milestone-1 writer emits uniform per-GOP blocks
/// (all matching the header), so the piecewise-max necessarily matches
/// the header-only estimate. This assertion locks the invariant that
/// the piecewise path correctly activates (non-empty stats) and does
/// not regress on arithmetic (no overflow, no zero estimates).
fn assert_memory_estimate_piecewise(zmbc_path: &Path, label: &str) {
    use zmbc_core::SeekableZmbcReader;
    use zmbc_encoder::estimate::estimate_peak_memory;

    let file = std::fs::File::open(zmbc_path).expect("open packed .zmbc");
    let mut reader = SeekableZmbcReader::new(file).expect("valid .zmbc");
    let header = reader.header().clone();
    let gop_count = reader.index().map(|idx| idx.len()).unwrap_or(0);
    let stats = reader.gop_stats().expect("gop_stats");

    // Must have stats for the piecewise path to activate.
    assert!(
        !stats.is_empty(),
        "{label}: gop_stats is empty; piecewise path cannot activate"
    );

    let max_frames = stats.iter().map(|g| g.frame_count).max().unwrap_or(0);

    let report = estimate_peak_memory(
        header.width,
        header.height,
        header.pixel_format,
        gop_count,
        max_frames,
        &stats,
        header.audio_channels,
        header.audio_sample_rate,
        header.audio_bits_per_sample,
    );

    assert!(
        report.per_gop_piecewise,
        "{label}: estimate_peak_memory returned per_gop_piecewise=false "
    );
    assert!(
        report.peak_bytes > 0,
        "{label}: peak_bytes is 0; estimate is degenerate"
    );
    assert!(
        report.worst_gop_total_bytes >= report.frame_rgba_bytes,
        "{label}: worst_gop_total ({}) < frame_rgba ({})",
        report.worst_gop_total_bytes,
        report.frame_rgba_bytes
    );
    assert_eq!(
        report.peak_bytes,
        report.worst_gop_total_bytes + report.footer_index_bytes,
        "{label}: peak = worst_gop_total + footer_index invariant broken"
    );

    eprintln!(
        "[e2e-lossless] {label}: memory estimate piecewise=ok (peak={} B, gops={}, max_frames={}, footer={} B)",
        report.peak_bytes,
        gop_count,
        max_frames,
        report.footer_index_bytes,
    );
}

// ── Frame decoding from .zmbc ────────────────────────────────────────────

/// Frame metadata per fixture result.
#[derive(Clone)]
struct DecodedFrameMeta {
    #[allow(dead_code)]
    index: u32,
    rgba: Vec<u8>,
}

/// Walk every ContainerBlock in `.zmbc` and decode the audio to bytes
/// at the source's native bit depth. For GopBlocks, decompress
/// `gop_audio_payload` and decode the FLAC stream via claxon. For
/// the pre-GOP-atomic format, the audio payload is already raw FLAC (not
/// wrapped in zlib/zstd). Returns an empty Vec when the file has no
/// audio.
///
/// `bits_per_sample` selects the byte-per-sample width (`16 → s16le`,
/// `24 → s24le`, `32 → s32le`). claxon sign-extends FLAC's 24-bit
/// samples into i32, and the lower 3 LE bytes verbatim are exactly
/// the canonical s24le byte representation that ffmpeg's `pcm_s24le`
/// codec produces — so the source and decoded streams can be
/// compared byte-exact without any on-disk conversion.
fn decode_zmbc_audio_pcm(zmbc_path: &Path, bits_per_sample: u8) -> Vec<u8> {
    use claxon::FlacReader;
    use std::io::Cursor;
    use zmbc_core::{ContainerBlock, SeekableZmbcReader, ZmbcReader};

    let header_and_blocks: (zmbc_core::ZmbcHeader, Vec<zmbc_core::ContainerBlock>) =
        match std::fs::File::open(zmbc_path) {
            Ok(f) => match SeekableZmbcReader::new(f) {
                Ok(mut reader) => {
                    let hdr = reader.header().clone();
                    let mut blocks: Vec<zmbc_core::ContainerBlock> = Vec::new();
                    while let Ok(Some(block)) = reader.next_frame() {
                        blocks.push(block);
                    }
                    (hdr, blocks)
                }
                Err(_) => match std::fs::File::open(zmbc_path) {
                    Ok(f2) => match ZmbcReader::new(f2) {
                        Ok(mut reader) => {
                            let hdr = reader.header().clone();
                            let mut blocks: Vec<zmbc_core::ContainerBlock> = Vec::new();
                            while let Ok(Some(block)) = reader.next_frame() {
                                blocks.push(block);
                            }
                            (hdr, blocks)
                        }
                        Err(e) => panic!(
                            "decode_zmbc_audio: both SeekableZmbcReader and \
                             ZmbcReader failed: {e}"
                        ),
                    },
                    Err(e) => panic!("open {zmbc_path:?}: {e}"),
                },
            },
            Err(e) => panic!("open {zmbc_path:?}: {e}"),
        };

    let compression = header_and_blocks.0.compression;
    let mut all_samples: Vec<i32> = Vec::new();
    let mut gop_count: usize = 0;
    let mut audio_gop_count: usize = 0;

    for block in &header_and_blocks.1 {
        let ContainerBlock::Gop(g) = block;
        gop_count += 1;
        if !g.audio.gop_audio_payload.is_empty() {
            audio_gop_count += 1;
            let cap = g.audio.gop_audio_uncompressed as usize;
            // §R.9: encoder output stores FLAC raw (FLAG_AUDIO_PAYLOAD_RAW
            // set) — `decompress_audio` passes it through; legacy files
            // decompress.
            match zmbc_core::decompress_audio(
                &g.audio.gop_audio_payload,
                compression,
                header_and_blocks.0.flags.has_audio_payload_raw(),
                cap,
            ) {
                Ok(decompressed) => match FlacReader::new(Cursor::new(&decompressed)) {
                    Ok(mut flac_reader) => {
                        let _info = flac_reader.streaminfo();
                        let samples: Vec<i32> = flac_reader
                            .samples()
                            .map(|s| s.expect("claxon sample"))
                            .collect();
                        all_samples.extend(samples);
                    }
                    Err(e) => eprintln!(
                        "[zmbc_audio] claxon failed on {} B decompressed: {e}",
                        decompressed.len()
                    ),
                },
                Err(e) => eprintln!(
                    "[zmbc_audio] decompress failed on {} B payload \
                             (cap={cap}): {e}",
                    g.audio.gop_audio_payload.len()
                ),
            }
        }
    }

    eprintln!(
        "[zmbc_audio] {path:?}: {gop_count} GOPs, {audio_gop_count} with audio, decoded {} \
         PCM samples ({bits_per_sample}-bit)",
        all_samples.len(),
        path = zmbc_path
    );

    // Convert each interleaved i32 sample to bytes at native bit depth.
    // s24: claxon sign-extends FLAC's 24-bit sample to i32; the lower
    // 3 LE bytes verbatim are the canonical s24le representation (the
    // same bytes ffmpeg's pcm_s24le codec writes). s16: cast + clamp
    // to i16 then to_le_bytes. s32: full i32 to_le_bytes.
    let bytes_per_sample = (bits_per_sample / 8) as usize;
    let mut bytes = Vec::with_capacity(all_samples.len() * bytes_per_sample);
    for &s in &all_samples {
        match bits_per_sample {
            16 => {
                let s16 = s.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                bytes.extend_from_slice(&s16.to_le_bytes());
            }
            24 => {
                let raw = s.to_le_bytes();
                bytes.extend_from_slice(&raw[..3]);
            }
            32 => {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
            other => panic!("unsupported bits_per_sample: {other}"),
        }
    }
    bytes
}

/// Walk every ContainerBlock in `.zmbc` and decode to RGBA in frame order.
fn decode_all_frames(zmbc_path: &Path) -> (zmbc_core::ZmbcHeader, Vec<DecodedFrameMeta>) {
    use zmbc_core::{ContainerBlock, SeekableZmbcReader, ZmbzDecoder};

    let f = std::fs::File::open(zmbc_path).expect("open .zmbc");
    let mut reader = SeekableZmbcReader::new(f).expect("parse .zmbc header");
    let header = reader.header().clone();
    let mut decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);

    let mut out: Vec<DecodedFrameMeta> = Vec::with_capacity(header.frame_count as usize);
    let mut frame_idx: u32 = 0;
    while let Some(block) = reader.next_frame().expect("next_frame") {
        let ContainerBlock::Gop(gb) = &block;
        let n_minus_one = (gb.frame_count as u32).saturating_sub(1);
        let frames = decoder
            .decode_gop_atomic(
                &gb.video.gop_video_payload,
                header.compression,
                gb.video.gop_video_uncompressed,
                gb.video.keyframe_decompressed,
                n_minus_one,
            )
            .expect("decode GopBlock");
        for df in frames {
            out.push(DecodedFrameMeta {
                index: frame_idx,
                rgba: df.pixels,
            });
            frame_idx += 1;
        }
    }
    (header, out)
}

// ── Raw pixel <-> RGBA conversion ───────────────────────────────────────

/// Inverse of `raw_to_rgba` for RGB565: recover the top-channel bits from
/// R8/G8/B8 and repack the 16-bit pixel word.
fn rgba_to_rgb565le(rgba: &[u8]) -> Vec<u8> {
    debug_assert_eq!(rgba.len() % 4, 0, "RGBA buffer must be 4-byte aligned");
    let pixels = rgba.len() / 4;
    let mut out = Vec::with_capacity(pixels * 2);
    for pair in rgba.chunks_exact(4) {
        let r8 = pair[0];
        let g8 = pair[1];
        let b8 = pair[2];
        let r5 = (r8 >> 3) as u16 & 0x1F;
        let g6 = (g8 >> 2) as u16 & 0x3F;
        let b5 = (b8 >> 3) as u16 & 0x1F;
        let px: u16 = (r5 << 11) | (g6 << 5) | b5;
        out.extend_from_slice(&px.to_le_bytes());
    }
    out
}

/// Inverse of `raw_to_rgba` for RGB555: recover the top-channel bits and
/// repack the 16-bit pixel word. RGB555 has 5 bits per channel (1 bit
/// unused in the 16-bit word). The forward direction replicates the top
/// 3 bits: `(x << 3) | (x >> 2)` for R and B (same as RGB565), and
/// `(x << 3) | (x >> 2)` for G (also 5-bit, unlike RGB565's 6-bit G).
fn rgba_to_rgb555le(rgba: &[u8]) -> Vec<u8> {
    debug_assert_eq!(rgba.len() % 4, 0, "RGBA buffer must be 4-byte aligned");
    let pixels = rgba.len() / 4;
    let mut out = Vec::with_capacity(pixels * 2);
    for pair in rgba.chunks_exact(4) {
        let r8 = pair[0];
        let g8 = pair[1];
        let b8 = pair[2];
        let r5 = (r8 >> 3) as u16 & 0x1F;
        let g5 = (g8 >> 3) as u16 & 0x1F;
        let b5 = (b8 >> 3) as u16 & 0x1F;
        let px: u16 = (r5 << 10) | (g5 << 5) | b5;
        out.extend_from_slice(&px.to_le_bytes());
    }
    out
}

/// Inverse of `raw_to_rgba` for XRGB8888 (decoded from `bgr0`-packed
/// source pixels): `bgra→rgb888` is a byte reorder (drop X).
fn rgba_to_bgra_xrgb(rgba: &[u8]) -> Vec<u8> {
    debug_assert_eq!(rgba.len() % 4, 0, "RGBA buffer must be 4-byte aligned");
    let pixels = rgba.len() / 4;
    let mut out = Vec::with_capacity(pixels * 4);
    for px in rgba.chunks_exact(4) {
        let r = px[0];
        let g = px[1];
        let b = px[2];
        out.push(b); // B
        out.push(g); // G
        out.push(r); // R
        out.push(0); // X (discarded — always 0 in our encoder)
    }
    out
}

/// Inverse of `raw_to_rgba` for RGB888 (decoded from `bgr24`-packed
/// source pixels, byte order B,G,R on disk). The RGBA buffer's alpha
/// byte (always 0xFF from the forward conversion) is dropped on the
/// repack. Byte-symmetric with the encoder wire layout:
/// `planarize_pixels` reads R=src[2], G=src[1], B=src[0] from the BGR
/// interleaved source, and `deplanarize_pixels` writes
/// `dest[off+2]=R, dest[off+1]=G, dest[off+0]=B` back to BGR. This
/// inverse map mirrors that — RGBA-as-R8G8B8A8 → BGR888.
fn rgba_to_bgr24(rgba: &[u8]) -> Vec<u8> {
    debug_assert_eq!(rgba.len() % 4, 0, "RGBA buffer must be 4-byte aligned");
    let pixels = rgba.len() / 4;
    let mut out = Vec::with_capacity(pixels * 3);
    for px in rgba.chunks_exact(4) {
        let r = px[0];
        let g = px[1];
        let b = px[2];
        out.push(b); // B
        out.push(g); // G
        out.push(r); // R
    }
    out
}

/// Inverse-map the decoded RGBA back to the source pixel domain for
/// comparison against the reference. For pal8, the decoded RGBA is
/// already in the comparison domain (RGBA direct compare).
///
/// Exhaustive over [`zmbc_core::PixelFormat`] (Pal8 / Rgb555 / Rgb565 /
/// Rgb888 / Xrgb8888): adding a new pixel-format variant will fail
/// to compile here, which is the right enforcement (better than a
/// runtime panic in the e2e test). All five current variants are
/// covered.
fn inverse_map_rgba(rgba: &[u8], pixel_format: zmbc_core::PixelFormat) -> Vec<u8> {
    match pixel_format {
        zmbc_core::PixelFormat::Rgb565 => rgba_to_rgb565le(rgba),
        zmbc_core::PixelFormat::Rgb555 => rgba_to_rgb555le(rgba),
        zmbc_core::PixelFormat::Xrgb8888 => rgba_to_bgra_xrgb(rgba),
        zmbc_core::PixelFormat::Rgb888 => rgba_to_bgr24(rgba),
        // Pal8: compare RGBA directly — no inverse mapping needed.
        zmbc_core::PixelFormat::Pal8 => rgba.to_vec(),
    }
}

// ── Frame index selection ───────────────────────────────────────────────

/// Pick `n` evenly-spaced frame indices in `[0, total)`.
fn evenly_spaced_indices(total: u32, n: usize) -> Vec<u32> {
    if total == 0 || n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![0];
    }
    if (n as u32) >= total {
        return (0..total).collect();
    }
    let total_m1 = (total - 1) as u64;
    let n_m1 = (n - 1) as u64;
    let step = total_m1 / n_m1;
    (0..n).map(|i| (i as u64 * step) as u32).collect()
}

// ── Per-fixture check ───────────────────────────────────────────────────

struct FrameCheck {
    frame_index: u32,
    reference_bytes_len: usize,
    decoded_bytes_len: usize,
    byte_eq: bool,
    ref_crc: u32,
    dec_crc: u32,
    diff_first_byte: Option<usize>,
    diff_total_bytes: usize,
    reference_png_b64: String,
    decoded_png_b64: String,
    _decoded_rgba: Vec<u8>,
}

/// Compare the decoded RGBA against the ffmpeg reference. For non-pal8
/// formats, inverse-map decoded RGBA back to the source pixel format
/// first. For pal8, compare RGBA directly.
fn pixel_compare(
    pixel_format: zmbc_core::PixelFormat,
    decoded_rgba: &[u8],
    reference_raw: &[u8],
) -> FrameCheck {
    let decoded_inverse = inverse_map_rgba(decoded_rgba, pixel_format);

    let ref_crc = crc32c(reference_raw);
    let dec_crc = crc32c(&decoded_inverse);
    let byte_eq = reference_raw == decoded_inverse;
    let (diff_first, diff_total) = if byte_eq {
        (None, 0)
    } else {
        let min_len = reference_raw.len().min(decoded_inverse.len());
        let mut first: Option<usize> = None;
        let mut total: usize = 0;
        for i in 0..min_len {
            if reference_raw[i] != decoded_inverse[i] {
                if first.is_none() {
                    first = Some(i);
                }
                total += 1;
            }
        }
        total += reference_raw.len().max(decoded_inverse.len()) - min_len;
        (first, total)
    };

    FrameCheck {
        frame_index: 0,
        reference_bytes_len: reference_raw.len(),
        decoded_bytes_len: decoded_inverse.len(),
        byte_eq,
        ref_crc,
        dec_crc,
        diff_first_byte: diff_first,
        diff_total_bytes: diff_total,
        reference_png_b64: String::new(),
        decoded_png_b64: String::new(),
        _decoded_rgba: decoded_rgba.to_vec(),
    }
}

/// Render the decoded RGBA buffer to a base64 PNG for the HTML report.
fn rgba_to_png_b64(rgba: &[u8], width: u32, height: u32) -> String {
    use png::ColorType;
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header");
        writer.write_image_data(rgba).expect("PNG data");
    }
    STANDARD_ENGINE.encode(&out)
}

// ── HTML report ──────────────────────────────────────────────────────────

fn write_html_report(
    rows: &[ReportRow],
    report_path: &Path,
    fixture_summaries: &[FixtureSummary],
) -> Result<(), String> {
    let mut html = String::new();
    html.push_str("<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\n");
    html.push_str("<title>ZMBC e2e lossless round-trip report</title>\n");
    html.push_str(REPORT_CSS);
    html.push_str("</head><body>\n");

    let total_frames: usize = rows.len();
    let pass_frames: usize = rows.iter().filter(|r| r.check.byte_eq).count();
    let fail_frames = total_frames - pass_frames;
    let overall_pass = fail_frames == 0;

    html.push_str(&format!(
        "<h1>ZMBC e2e lossless round-trip <span class=\"badge {}\">{}</span></h1>\n",
        if overall_pass { "ok" } else { "fail" },
        if overall_pass { "PASS" } else { "FAIL" }
    ));
    html.push_str(&format!(
        "<p class=\"subtitle\">{pass_frames} / {total_frames} frames match input byte-exact across {n_fixtures} row(s); {fail_frames} mismatch(es).</p>\n",
        n_fixtures = fixture_summaries.len()
    ));

    html.push_str("<h2>Fixtures under test</h2>\n<table class=\"summary\">\n");
    html.push_str("<thead><tr><th>Fixture</th><th>pix_fmt</th><th>Mode</th><th>KF</th><th>Resolution</th><th>Frames encoded</th><th>Frames compared</th><th>Result</th></tr></thead>\n<tbody>\n");
    for s in fixture_summaries {
        let cls = if s.all_pass { "ok" } else { "fail" };
        let label = if s.all_pass { "✓ PASS" } else { "✗ FAIL" };
        html.push_str(&format!(
            "<tr><td><code>{name}</code></td><td>{pix}</td><td>{mode}</td><td>{kf}</td><td>{w}x{h}</td><td>{encoded}</td><td>{compared}</td><td class=\"{cls}\">{label}</td></tr>\n",
            name = s.fixture_name,
            pix = s.pix_fmt,
            mode = s.mode_label,
            kf = s.keyframe_interval_label,
            w = s.width,
            h = s.height,
            encoded = s.frames_encoded,
            compared = s.frames_compared_count,
            cls = cls,
            label = label,
        ));
    }
    html.push_str("</tbody>\n</table>\n");

    // Per-failure detail block
    let failures: Vec<&ReportRow> = rows.iter().filter(|r| !r.check.byte_eq).collect();
    if !failures.is_empty() {
        html.push_str("<h2 class=\"fail\">Failures</h2>\n");
        for f in &failures {
            html.push_str(&format!(
                "<div class=\"failure\">\n\
                 <h3>frame #{idx} — {fixture} — {diff} of {total} bytes differ (first at byte {first:?})</h3>\n\
                 <p>crc32c: ref 0x{ref:08x} vs decoded 0x{dec:08x}</p>\n\
                 <div class=\"pair\">\n\
                   <figure><img src=\"data:image/png;base64,{ref_png}\" alt=\"reference frame {idx}\"><figcaption>input (ffmpeg reference)</figcaption></figure>\n\
                   <figure><img src=\"data:image/png;base64,{dec_png}\" alt=\"decoded frame {idx}\"><figcaption>decoded (.zmbc round-trip)</figcaption></figure>\n\
                 </div>\n\
                 </div>\n",
                idx = f.check.frame_index,
                fixture = f.fixture_name,
                diff = f.check.diff_total_bytes,
                total = f.check.reference_bytes_len.max(f.check.decoded_bytes_len),
                first = f.check.diff_first_byte,
                ref = f.check.ref_crc,
                dec = f.check.dec_crc,
                ref_png = f.check.reference_png_b64,
                dec_png = f.check.decoded_png_b64,
            ));
        }
    }

    // Per-fixture pass detail block
    for s in fixture_summaries {
        let fixture_rows: Vec<&ReportRow> = rows
            .iter()
            .filter(|r| r.fixture_name == s.fixture_name)
            .collect();
        if !fixture_rows.is_empty() {
            html.push_str(&format!(
                "<h2>{fixture} ({pix}) — mode {mode} KF={kf} — {w}x{h}</h2>\n",
                fixture = s.fixture_name,
                pix = s.pix_fmt,
                mode = s.mode_label,
                kf = s.keyframe_interval_label,
                w = s.width,
                h = s.height,
            ));
            html.push_str("<div class=\"snapshots\">\n");
            for r in fixture_rows {
                let cls = if r.check.byte_eq { "ok" } else { "fail" };
                html.push_str(&format!(
                    "<figure class=\"snapshot {cls}\">\n\
                     <img src=\"data:image/png;base64,{ref_png}\" alt=\"ref frame {idx}\">\n\
                     <img src=\"data:image/png;base64,{dec_png}\" alt=\"decoded frame {idx}\">\n\
                     <figcaption>frame #{idx}: ref 0x{ref:08x} / dec 0x{dec:08x}{marker}</figcaption>\n\
                     </figure>\n",
                    cls = cls,
                    ref_png = r.check.reference_png_b64,
                    dec_png = r.check.decoded_png_b64,
                    idx = r.check.frame_index,
                    ref = r.check.ref_crc,
                    dec = r.check.dec_crc,
                    marker = if r.check.byte_eq { " — ✓" } else { " — ✗" },
                ));
            }
            html.push_str("</div>\n");
        }
    }

    html.push_str("</body></html>\n");
    std::fs::write(report_path, html).map_err(|e| format!("write report: {e}"))?;
    Ok(())
}

struct ReportRow {
    fixture_name: String,
    check: FrameCheck,
}

struct FixtureSummary {
    fixture_name: String,
    pix_fmt: String,
    mode_label: String,
    keyframe_interval_label: String,
    width: u16,
    height: u16,
    frames_encoded: u32,
    all_pass: bool,
    frames_compared_count: usize,
}

const REPORT_CSS: &str = r#"<style>
:root { color-scheme: light dark; }
body { font-family: system-ui, sans-serif; margin: 2rem auto; max-width: 1480px; padding: 0 1rem;
       background: #fff; color: #111; }
@media (prefers-color-scheme: dark) { body { background: #16181d; color: #e8e8e8; } }
h1 { margin-bottom: 0.2rem; }
.subtitle { color: #888; margin-top: 0.2rem; }
.badge { display: inline-block; padding: 0.15rem 0.6rem; border-radius: 0.4rem;
         font-size: 0.8rem; font-weight: 600; vertical-align: middle; margin-left: 0.5rem; }
.badge.ok { background: #19875433; color: #198754; }
.badge.fail { background: #dc354533; color: #dc3545; }
h2 { margin-top: 2rem; border-bottom: 1px solid #8885; padding-bottom: 0.3rem; }
h2.fail { color: #dc3545; }
table.summary { border-collapse: collapse; width: 100%; }
table.summary th, table.summary td { text-align: left; padding: 0.5rem 0.8rem; border-bottom: 1px solid #8883; }
table.summary th { font-weight: 600; color: #666; }
table.summary td.ok { color: #198754; font-weight: 600; }
table.summary td.fail { color: #dc3545; font-weight: 600; }
.snapshots { display: grid; grid-template-columns: repeat(2, 1fr); gap: 1.2rem; }
.snapshot { margin: 0; padding: 0.6rem; border-radius: 0.4rem;
            border: 2px solid transparent; background: #8881; }
.snapshot.ok { border-color: #198754; }
.snapshot.fail { border-color: #dc3545; }
.snapshot img { max-width: 100%; height: auto; image-rendering: pixelated; display: block;
                border: 1px solid #8884; margin-bottom: 0.3rem; }
.snapshot figcaption { font-size: 0.85rem; color: #888; font-family: monospace; }
.failure { border: 2px solid #dc3545; border-radius: 0.4rem; padding: 1rem; margin: 1rem 0;
           background: #dc354511; }
.failure .pair { display: grid; grid-template-columns: 1fr 1fr; gap: 1rem; }
.failure img { max-width: 100%; height: auto; image-rendering: pixelated; border: 1px solid #8884; }
.failure figcaption { font-size: 0.85rem; color: #888; }
code { background: #8882; padding: 0.05rem 0.3rem; border-radius: 0.3rem; }
</style>
"#;

// ── The test ─────────────────────────────────────────────────────────────

/// DoD gap 1 — the native ZMBV AVI path must never shell out to
/// ffmpeg/ffprobe. Runs the full `encode --from-video` pipeline on the
/// pal8 ZMBV-in-AVI fixture (the only fixture that reaches `native_avi.rs`)
/// with fake `ffmpeg`/`ffprobe` shims prepended to PATH: the shims record
/// every invocation to a log and exit non-zero, so any genuine subprocess
/// use would both be recorded and abort the encode. The encode must succeed
/// and the log must stay empty; the packed output is then decoded fully
/// in-process (no ffmpeg involved) to prove it is a complete 30-frame pal8
/// file. Stronger than the DoD's bare "no ffmpeg on PATH": a missing binary
/// only fails when actually used, while the shim deterministically detects
/// (and fails on) any attempted spawn.
///
/// `#[cfg(unix)]`: the shim mechanism relies on executable `#!/bin/sh`
/// scripts (0o755 via `PermissionsExt`) — the file's first unix-only API.
#[cfg(unix)]
#[test]
fn native_zmbv_avi_never_spawns_ffmpeg_or_ffprobe() {
    use std::os::unix::fs::PermissionsExt;

    if !cargo_available() {
        eprintln!(
            "SKIPPING: cargo not on PATH at CARGO={CARGO:?}. The test spawns \
             `cargo run --bin zmbc-encoder`; cargo must be present.",
            CARGO = env!("CARGO")
        );
        return;
    }
    let fixture = fixtures_root().join("pal8_zmbv_native_fixture.avi");
    if !fixture.exists() {
        eprintln!(
            "SKIPPING: pal8_zmbv_native_fixture.avi missing — regenerate via \
             `scripts/zmbv-gen-fixtures.sh` / `scripts/zmbv-cut-avi.py`."
        );
        return;
    }

    // Fake ffmpeg/ffprobe: append every invocation to $ZMBC_E2E_SPAWN_LOG,
    // then exit 1 so any real subprocess use aborts the encode loudly.
    let tmp = TestTempDir::new("e2e_no_ffmpeg");
    let shim_dir = tmp.path().join("shim");
    std::fs::create_dir_all(&shim_dir).expect("create shim dir");
    let spawn_log = tmp.path().join("spawns.log");
    for tool in ["ffmpeg", "ffprobe"] {
        let shim = shim_dir.join(tool);
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nprintf '%s %s\\n' \"$0\" \"$*\" >> \"$ZMBC_E2E_SPAWN_LOG\"\nexit 1\n"
            ),
        )
        .expect("write shim");
        let mut perms = std::fs::metadata(&shim)
            .expect("shim metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&shim, perms).expect("chmod shim");
    }

    let out = tmp.path().join("out_native_noffmpeg.zmbc");
    let shimmed_path = format!(
        "{}:{}",
        shim_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .env("PATH", &shimmed_path)
        .env("ZMBC_E2E_SPAWN_LOG", &spawn_log)
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .args(["encode", "--from-video"])
        .arg(&fixture)
        .args(["-o"])
        .arg(&out)
        .args(["--mode", "zlib"])
        // Same flags as the round-trip runner; mode 0 of the fixture's
        // modes (the decode path is shared, so one mode suffices).
        .arg("--no-per-gop-pal8-detect")
        .stdin(std::process::Stdio::null());
    let status = cmd.status().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        status.success(),
        "native ZMBV AVI encode FAILED with fake ffmpeg/ffprobe on PATH — \
         the native path likely needs one of them (see spawn log: {})",
        spawn_log.display()
    );

    // The DoD assertion: not a single ffmpeg/ffprobe spawn.
    let log = std::fs::read_to_string(&spawn_log).unwrap_or_default();
    assert!(
        log.is_empty(),
        "native ZMBV AVI encode spawned ffmpeg/ffprobe ({} line(s)):\n{log}",
        log.lines().count()
    );

    // Light in-process validation (no ffmpeg): the encode produced a real,
    // complete pal8 file with all ENCODE_WINDOW_FRAMES frames.
    let (header, frames) = decode_all_frames(&out);
    assert_eq!(header.frame_count, ENCODE_WINDOW_FRAMES);
    assert_eq!(header.pixel_format, zmbc_core::PixelFormat::Pal8);
    assert_eq!(frames.len(), ENCODE_WINDOW_FRAMES as usize);
}

#[test]
fn e2e_lossless_rgb_round_trip_for_multiple_fixtures() {
    if !ffmpeg_available() {
        eprintln!(
            "SKIPPING: ffmpeg not on PATH. The e2e lossless round-trip test shells out \
             to ffmpeg for raw-pixel reference extraction; install ffmpeg to enable."
        );
        return;
    }
    if !ffprobe_available() {
        eprintln!(
            "SKIPPING: ffprobe not on PATH. The test reads the fixture's frame count \
             via ffprobe; install ffprobe to enable."
        );
        return;
    }
    if !cargo_available() {
        eprintln!(
            "SKIPPING: cargo not on PATH at CARGO={CARGO:?}. The test spawns \
             `cargo run --bin zmbc-encoder`; cargo must be present.",
            CARGO = env!("CARGO")
        );
        return;
    }

    // Probe all fixture paths upfront.
    let mut per_spec_state: Vec<(&FixtureSpec, PathBuf, u32, ProbeFormat)> = Vec::new();
    let mut skipped_specs: Vec<String> = Vec::new();
    for spec in E2E_FIXTURES {
        let fixture_path = spec.resolve_path();
        if !fixture_path.exists() {
            skipped_specs.push(format!(
                "{} (missing — regenerate via `scripts/zmbv-gen-fixtures.sh`)",
                spec.name
            ));
            continue;
        }
        let Some((pix, dims)) = probe_pix_fmt_and_dims(&fixture_path) else {
            skipped_specs.push(format!(
                "{} (ffprobe failed to probe width/height/pix_fmt)",
                spec.name
            ));
            continue;
        };
        if pix != spec.pix_fmt {
            skipped_specs.push(format!(
                "{} (pix_fmt mismatch: expected {}, got {})",
                spec.name, spec.pix_fmt, pix
            ));
            continue;
        }
        let frame_count = fixture_frame_count(&fixture_path);
        if frame_count < ENCODE_WINDOW_FRAMES {
            skipped_specs.push(format!(
                "{} (only {frame_count} frames, need at least {ENCODE_WINDOW_FRAMES})",
                spec.name
            ));
            continue;
        }
        // Known ffmpeg ZMBV decoder bug with pal8 content (N packets
        // decode to N+2 rawvideo frames when the output pix_fmt is
        // pal8; reference extraction uses RGBA which does not trigger
        // the bug, so encoder and reference frame counts can never
        // agree). Skip until the fixture is re-encoded to a non-ZMBV
        // codec or ffmpeg's decoder is fixed.
        if spec.name == "1337.mkv" {
            skipped_specs.push(format!(
                "{} (skipped: ffmpeg ZMBV decoder bug with pal8 content \
                 — N packets decode to N+2 frames; re-encode fixture \
                 to a non-ZMBV codec to re-enable)",
                spec.name
            ));
            continue;
        }
        per_spec_state.push((spec, fixture_path, frame_count, dims));
    }
    if !skipped_specs.is_empty() {
        eprintln!("[e2e-lossless] {} spec(s) skipped:", skipped_specs.len());
        for s in &skipped_specs {
            eprintln!("    - {s}");
        }
    }

    let tmp = TestTempDir::new("e2e_lossless");
    let report = report_path();
    if let Some(parent) = report.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut all_rows: Vec<ReportRow> = Vec::new();
    let mut summaries: Vec<FixtureSummary> = Vec::new();

    for (spec, fixture_path, total_frames, dims) in &per_spec_state {
        for &mode in spec.modes {
            let kf_label = if spec.keyframe_interval == 0 {
                "default".to_string()
            } else {
                format!("{}", spec.keyframe_interval)
            };
            let label = spec.mode_label(mode);
            eprintln!(
                "[e2e-lossless] {label}: encoding first {ENCODE_WINDOW_FRAMES} of {total_frames} frames \
                 ({}x{}, {}, mode {mode}, KF={})",
                dims.width, dims.height, spec.pix_fmt, kf_label
            );

            let clipped_path = if spec.use_verbatim() {
                assert_eq!(
                    *total_frames, ENCODE_WINDOW_FRAMES,
                    "{label}: verbatim fixture must be pre-trimmed to exactly \
                     {ENCODE_WINDOW_FRAMES} frames, has {total_frames} \
                     (regenerate with scripts/zmbv-cut-avi.py)"
                );
                fixture_path.clone()
            } else {
                let p = tmp.path().join(format!("clipped_{label}.mkv"));
                clip_first_n_frames(fixture_path, ENCODE_WINDOW_FRAMES, &p);
                p
            };
            let zmbc_path = tmp.path().join(format!("out_{label}.zmbc"));
            run_encoder_pack(
                &clipped_path,
                &zmbc_path,
                mode,
                spec.keyframe_interval,
                spec.per_gop_time_audio,
            );

            if spec.per_gop_time_audio {
                assert_time_audio_uniform_contract(&zmbc_path, &label);
                assert_memory_estimate_piecewise(&zmbc_path, &label);
            }

            let (header, decoded_frames) = decode_all_frames(&zmbc_path);
            assert_eq!(
                header.frame_count, ENCODE_WINDOW_FRAMES,
                "{label}: zmbc frame_count {} != windowed {ENCODE_WINDOW_FRAMES}",
                header.frame_count
            );
            assert_eq!(
                header.pixel_format, spec.pixel_format,
                "{label}: zmbc pixel_format {:?} != expected {:?}",
                header.pixel_format, spec.pixel_format
            );
            let decoded_count = decoded_frames.len();
            assert_eq!(
                decoded_count, ENCODE_WINDOW_FRAMES as usize,
                "{label}: decoded {} frames, expected {ENCODE_WINDOW_FRAMES}",
                decoded_count
            );

            // Pick evenly-spaced sample indices across the WINDOW.
            let sample_indices = evenly_spaced_indices(ENCODE_WINDOW_FRAMES, N_SAMPLE_FRAMES);

            // Reference extraction uses the spec's reference_pix_fmt.
            // For pal8, this is "rgba" (direct RGBA comparison); for
            // others it's the source pix_fmt.
            //
            // Use the ENCODED dimensions (from the .zmbc header), not
            // the source fixture dimensions, because the encoder's
            // content-based zoom detection may downscale integer-zoomed
            // captures (e.g. 640×400 → 320×200). Reference frames are
            // nearest-neighbour-scaled to the encoded size so the
            // byte-exact comparison remains meaningful.
            let ref_pix_fmt = spec.reference_pix_fmt();
            let ref_bytes_per_frame = spec.reference_bytes_per_frame(header.width, header.height);
            let all_raw = extract_all_raw_frames(
                &clipped_path,
                ref_pix_fmt,
                tmp.path(),
                header.width,
                header.height,
            );
            let raw_expected_len = ref_bytes_per_frame * ENCODE_WINDOW_FRAMES as usize;
            assert_eq!(
                all_raw.len(),
                raw_expected_len,
                "{label}: batched raw bytes = {}, want {} ({} frames × {ref_bytes_per_frame} b/f)",
                all_raw.len(),
                raw_expected_len,
                ENCODE_WINDOW_FRAMES
            );
            let png_dir = render_all_reference_pngs(
                &clipped_path,
                ref_pix_fmt,
                tmp.path(),
                header.width,
                header.height,
            );

            let mut fixture_pass = true;
            let mut fixture_compared = 0usize;

            for &idx in &sample_indices {
                let decoded_rgba = &decoded_frames[idx as usize].rgba;
                let start = idx as usize * ref_bytes_per_frame;
                let reference_raw: Vec<u8> = all_raw[start..start + ref_bytes_per_frame].to_vec();
                let mut check = pixel_compare(spec.pixel_format, decoded_rgba, &reference_raw);
                check.frame_index = idx;
                check.reference_png_b64 = read_reference_png_by_index(&png_dir, idx);
                check.decoded_png_b64 = rgba_to_png_b64(
                    &check._decoded_rgba,
                    header.width as u32,
                    header.height as u32,
                );
                fixture_compared += 1;

                let pass_tag = if check.byte_eq { "OK" } else { "FAIL" };
                eprintln!(
                    "[e2e-lossless] {label}: frame #{idx:>3}  {pass_tag}  \
                     ref_len={ref_len} dec_len={dec_len} \
                     crc(ref)=0x{ref_crc:08x} crc(dec)=0x{dec_crc:08x} \
                     diff={diff}/{total}",
                    pass_tag = pass_tag,
                    ref_len = check.reference_bytes_len,
                    dec_len = check.decoded_bytes_len,
                    ref_crc = check.ref_crc,
                    dec_crc = check.dec_crc,
                    diff = check.diff_total_bytes,
                    total = check.reference_bytes_len.max(check.decoded_bytes_len),
                );
                if !check.byte_eq {
                    fixture_pass = false;
                }
                all_rows.push(ReportRow {
                    fixture_name: label.clone(),
                    check,
                });
            }

            // ── Audio PCM comparison (per-frame byte-exact, §3.3) ────────
            // For fixtures with an audio track: extract source PCM at
            // native bit depth, decode the .zmbc's audio via the FLAC
            // pipeline, then compare each video frame's PCM slice
            // byte-exact using R.8 floor math (`cumulative_samples`).
            // FLAC is lossless, so end-to-end must round-trip
            // byte-identical PCM at the source's native bits.
            if header.audio_codec != zmbc_core::AudioCodec::None {
                if let Some((sr, ch, bits)) = probe_audio_params(&clipped_path) {
                    let bytes_per_sample = (bits / 8) as usize;
                    let channels = ch as usize;
                    eprintln!(
                        "[e2e-lossless] {label}: audio PCM comparison ({} Hz, {} ch, {}-bit, {} B/sample)",
                        sr, ch, bits, bytes_per_sample
                    );
                    let source_pcm = extract_source_pcm(&clipped_path, sr, ch, bits, tmp.path());
                    let decoded_pcm = decode_zmbc_audio_pcm(&zmbc_path, bits);

                    let src_total_samples = source_pcm.len() / (bytes_per_sample * channels);
                    let dec_total_samples = decoded_pcm.len() / (bytes_per_sample * channels);
                    if src_total_samples != dec_total_samples {
                        eprintln!(
                            "[e2e-lossless] {label}: audio FAIL — stream-length mismatch: \
                             source has {src_total_samples} samples, decoded has {dec_total_samples} samples; \
                             bit-exact comparison requires equal sample counts \
                             (R.8 lockstep broken)"
                        );
                        fixture_pass = false;
                    } else {
                        let mut audio_pass = true;
                        let fr = header.framerate;
                        for frame_n in 0..ENCODE_WINDOW_FRAMES as usize {
                            let sample_start = zmbc_core::cumulative_samples(frame_n, fr, sr);
                            // ffmpeg's `-frames:v 30` clips source audio at
                            // FLAC-frame boundaries, so src_total_samples
                            // may be < cumulative_samples(N+1) for higher N.
                            // When the current frame's start sits at or
                            // beyond the source PCM end, there is no source
                            // slice to compare against — stop here. The
                            // encoder's R.8 envelope is the same math; if it
                            // also drops those samples (typical with
                            // FLAC-frame-aligned truncation), per-frame
                            // lockstep is preserved.
                            if sample_start >= src_total_samples {
                                eprintln!(
                                    "[e2e-lossless] {label}: audio — frame #{frame_n} \
                                     sample_start ({sample_start}) >= src_total_samples \
                                     ({src_total_samples}); stopping per-frame compare here"
                                );
                                break;
                            }
                            let sample_end = zmbc_core::cumulative_samples(frame_n + 1, fr, sr)
                                .min(src_total_samples);
                            let byte_start = sample_start * channels * bytes_per_sample;
                            let byte_end = sample_end * channels * bytes_per_sample;
                            // byte_end is at most source_pcm.len() now
                            // (sample_end min-clamped above; byte multiplication
                            // is monotonic). No additional guard needed.
                            let src_slice = &source_pcm[byte_start..byte_end];
                            let dec_slice = &decoded_pcm[byte_start..byte_end];
                            if src_slice != dec_slice {
                                let first_diff = src_slice
                                    .iter()
                                    .zip(dec_slice.iter())
                                    .position(|(a, b)| a != b);
                                eprintln!(
                                    "[e2e-lossless] {label}: audio FAIL — frame #{frame_n} \
                                     (samples {sample_start}..{sample_end}, {} B slice per stream): \
                                     {} of {} B differ (first at offset {:?})",
                                    src_slice.len(),
                                    src_slice
                                        .iter()
                                        .zip(dec_slice.iter())
                                        .filter(|(a, b)| a != b)
                                        .count(),
                                    src_slice.len().max(dec_slice.len()),
                                    first_diff,
                                );
                                audio_pass = false;
                            }
                        }
                        if audio_pass {
                            eprintln!(
                                "[e2e-lossless] {label}: audio OK — {src_total_samples} PCM samples \
                                 across {ENCODE_WINDOW_FRAMES} frames, per-frame byte-exact at {bits}-bit"
                            );
                        } else {
                            fixture_pass = false;
                        }
                    }
                } else {
                    eprintln!(
                        "[e2e-lossless] {label}: audio header says {:?} but ffprobe \
                         found no audio stream on clipped fixture; skipping audio comparison",
                        header.audio_codec
                    );
                }
            } else {
                // No audio in header — verify the .zmbc contains no audio
                // payloads. The bits arg is unused because no audio means
                // decode_zmbc_audio_pcm produces an empty Vec regardless.
                let decoded_pcm = decode_zmbc_audio_pcm(&zmbc_path, 16);
                if !decoded_pcm.is_empty() {
                    fixture_pass = false;
                    eprintln!(
                        "[e2e-lossless] {label}: audio FAIL — header says AudioCodec=None \
                         but .zmbc contains {} bytes of audio PCM",
                        decoded_pcm.len()
                    );
                }
            }

            summaries.push(FixtureSummary {
                fixture_name: label.clone(),
                pix_fmt: spec.pix_fmt.to_string(),
                mode_label: format!("{mode}"),
                keyframe_interval_label: kf_label,
                // Report the encoded dimensions, which may differ from the
                // source dimensions after integer-zoom downscaling.
                width: header.width,
                height: header.height,
                frames_encoded: ENCODE_WINDOW_FRAMES,
                all_pass: fixture_pass,
                frames_compared_count: fixture_compared,
            });
        }
    }

    // Always write the report.
    if let Err(e) = write_html_report(&all_rows, &report, &summaries) {
        eprintln!("[e2e-lossless] warning: failed to write report: {e}");
    } else {
        let bytes = std::fs::metadata(&report).map(|m| m.len()).unwrap_or(0);
        eprintln!(
            "[e2e-lossless] wrote report: {} ({:.1} KiB)",
            report.display(),
            bytes as f64 / 1024.0
        );
    }

    let total_frames = all_rows.len();
    let failed: Vec<&ReportRow> = all_rows.iter().filter(|r| !r.check.byte_eq).collect();
    assert!(
        failed.is_empty(),
        "{}/{} frames failed the lossless round-trip:\n{}\n\n\
         Report (always written, even on failure): {}\n\
         Re-run with ZMBC_KEEP_TMP=1 to keep the .zmbc and clipped .mkv for inspection:\n  \
         ZMBC_KEEP_TMP=1 cargo test -p zmbc-encoder \\\n  \
         --test e2e_lossless_round_trip -- --nocapture",
        failed.len(),
        total_frames,
        failed
            .iter()
            .map(|r| format!(
                "  - {} frame #{}: {}/{} bytes differ (first at byte {:?}); \
                 crc(ref)=0x{:08x} crc(dec)=0x{:08x}",
                r.fixture_name,
                r.check.frame_index,
                r.check.diff_total_bytes,
                r.check.reference_bytes_len.max(r.check.decoded_bytes_len),
                r.check.diff_first_byte,
                r.check.ref_crc,
                r.check.dec_crc,
            ))
            .collect::<Vec<_>>()
            .join("\n"),
        report.display()
    );

    eprintln!(
        "[e2e-lossless] OK: {total_frames} frames matched byte-exact across {} row(s). \
         Report at {}",
        summaries.len(),
        report.display()
    );
}

/// Extract ALL source audio to a flat little-endian PCM file at the
/// source's native bit depth. ffmpeg's pcm_s{16,24,32}le codecs are
/// little-endian on x86 / aarch64; the 24-bit variant stores each
/// sample in 3 LE bytes (matching claxon's internal i32 layout,
/// which sign-extends to the lower 3 LE bytes verbatim).
fn extract_source_pcm(
    fixture: &Path,
    sample_rate: u32,
    channels: u8,
    bits_per_sample: u8,
    temp_dir: &Path,
) -> Vec<u8> {
    let suffix = temp_dir.join(format!(
        "e2e_lossless_pcm_{}.bin",
        TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let (codec, format) = match bits_per_sample {
        16 => ("pcm_s16le", "s16le"),
        24 => ("pcm_s24le", "s24le"),
        32 => ("pcm_s32le", "s32le"),
        other => panic!("unsupported bits_per_sample: {other} (only 16/24/32 are tested)"),
    };
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(fixture)
        .args([
            "-vn",
            "-ac",
            &channels.to_string(),
            "-ar",
            &sample_rate.to_string(),
            "-c:a",
            codec,
        ])
        .args(["-f", format])
        .arg(&suffix)
        .stdin(std::process::Stdio::null());
    let status = cmd.status().expect("ffmpeg pcm extraction spawn");
    assert!(
        status.success(),
        "ffmpeg pcm extraction failed (src={}, codec={codec})",
        fixture.display()
    );
    let bytes = std::fs::read(&suffix).expect("read pcm bytes");
    let _ = std::fs::remove_file(&suffix);
    bytes
}

/// Extract ALL source frames linearly to a single raw file, bypassing
/// ffmpeg's `select='eq(n,N)'` filter which DROPS ZMBV temporal state.
///
/// If `out_width`/`out_height` differ from the source dimensions, the
/// frames are scaled with nearest-neighbour interpolation to match the
/// encoder's own integer-zoom downscale path.
fn extract_all_raw_frames(
    fixture: &Path,
    pix_fmt: &str,
    temp_dir: &Path,
    out_width: u16,
    out_height: u16,
) -> Vec<u8> {
    let suffix = temp_dir.join(format!(
        "e2e_lossless_raw_batch_{}.bin",
        TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(fixture)
        .args(["-vsync", "0"])
        .args(["-sws_flags", "neighbor+bitexact"])
        .args(["-s", &format!("{out_width}x{out_height}")])
        .args(["-f", "rawvideo", "-pix_fmt", pix_fmt])
        .arg(&suffix)
        .stdin(std::process::Stdio::null());
    let status = cmd.status().expect("ffmpeg batch raw spawn");
    assert!(
        status.success(),
        "ffmpeg batch raw extraction failed (src={})",
        fixture.display()
    );
    let bytes = std::fs::read(&suffix).expect("read raw frames bytes");
    let _ = std::fs::remove_file(&suffix);
    bytes
}

/// Render the full source to a numbered-PNG directory via a single ffmpeg call.
///
/// If `out_width`/`out_height` differ from the source dimensions, the
/// frames are scaled with nearest-neighbour interpolation to match the
/// encoded output dimensions used in the HTML report.
fn render_all_reference_pngs(
    fixture: &Path,
    _pix_fmt: &str,
    temp_dir: &Path,
    out_width: u16,
    out_height: u16,
) -> PathBuf {
    let dir = temp_dir.join(format!(
        "e2e_lossless_pngs_{}",
        TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create PNG dir");
    let pattern = dir.join("%03d.png");
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(fixture)
        .args(["-vsync", "0"])
        .args(["-sws_flags", "neighbor+bitexact"])
        .args(["-s", &format!("{out_width}x{out_height}")])
        .args(["-f", "image2", "-start_number", "0"])
        .arg(&pattern)
        .stdin(std::process::Stdio::null());
    let status = cmd.status().expect("ffmpeg batch PNG render");
    assert!(
        status.success(),
        "ffmpeg batch PNG render failed (src={}, dst={})",
        fixture.display(),
        dir.display()
    );
    dir
}

/// Read `idx.png` from a directory produced by [`render_all_reference_pngs`]
/// and return its base64 encoding for HTML embedding.
fn read_reference_png_by_index(dir: &Path, idx: u32) -> String {
    let path = dir.join(format!("{idx:03}.png"));
    let bytes = std::fs::read(&path).unwrap_or_else(|e| {
        panic!(
            "read reference PNG `{}` (did batch render produce {idx:03}.png?): {e}",
            path.display()
        )
    });
    STANDARD_ENGINE.encode(&bytes)
}

// ── Streaming decoder byte-parity e2e ────────────────────────────────────
//
// `e2e_lossless_rgb_round_trip_for_multiple_fixtures` covers the
// public `SeekableZmbcReader` + `decode_gop_atomic` pipeline against
// every fixture × mode × keyframe-interval × per-gop-time-audio
// combination — 44 encode passes total. But the bulk decoder
// `decode_gop_atomic` is implemented as a thin wrapper around
// `GopStreamDecoder::new` + `try_next` loop + Vec collector
// (`zmbc-core/src/decode.rs::ZmbzDecoder::decode_gop_atomic`).
// Strictly speaking, asserting equality between the two public
// surfaces on well-formed encoder round-trips is tautological at the
// bytecode level — they share implementation.
//
// The test is still valuable as a **post-hoc divergence fence**: if a
// future refactor decouples the bulk decoder from the streaming
// decoder (e.g. diverges the inner-keyframe body loaders, swaps the
// per-block opcode walker, replaces `try_next` with a different
// state machine, or adds a length-check short-circuit in only one
// path), this test catches the divergence against the real-world
// fixture content that the 8 synthetic 8×8 parity tests in
// `decode.rs::tests` cannot reach.
//
// Key design choices vs the synthetic parity tests:
//   - **Skips pre-flight length check** intentionally. `decode_gop_atomic`
//     explicitly errors with `TruncatedFrame` if
//     `decompressed.len() != gop_video_uncompressed` before
//     constructing the streaming decoder. The streaming path lets
//     `GopStreamDecoder::try_next`'s internal cursor equality check
//     surface that case itself. We deliberately do NOT mirror the
//     pre-flight assertion here — keeping the streaming path's
//     outcomes driven by `GopStreamDecoder`'s own error envelope
//     preserves its identity as a regression fence for that exact
//     boundary.
//   - **Only deals with `GopBlock` streams.** `run_encoder_pack` only emits
//     current-version `GopBlock` streams; parity coverage is already provided
//     by the synthetic parity tests.
//
// See ROADMAP and the audit note on multi-video streaming
// decoder coverage for context.

/// Byte-equality check used by the streaming parity e2e. Reports only
/// the first-diverging-byte offset and total count — dumping the
/// full pixel Vec via default `assert_eq!` would flood stderr and
/// burn tens of seconds per failed compare on real-world fixtures.
fn assert_frames_byte_equal(
    a: &zmbc_core::DecodedFrame,
    s: &zmbc_core::DecodedFrame,
    label: &str,
    frame_idx: u32,
    gop_idx: usize,
) {
    assert_eq!(
        a.pixels.len(),
        s.pixels.len(),
        "{label}: frame #{frame_idx} (GOP #{gop_idx}) pixel buffer length differs: \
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
        "{label}: frame #{frame_idx} (GOP #{gop_idx}) pixel parity FAIL: \
         first diverging byte = {first_diff:?}, total differing bytes = {total_diff}, \
         buffer length = {}",
        a.pixels.len()
    );
}

#[test]
fn e2e_streaming_decoder_byte_parity_for_matrix() {
    // Function-level imports mirror the style used by the existing
    // `decode_all_frames` / `decode_zmbc_audio_pcm` helpers in this
    // file: each top-level test/helper scopes its own `zmbc_core::*`
    // imports so the top of the file stays uncluttered.
    use zmbc_core::{
        decompress, ContainerBlock, DecodedFrame, GopStreamDecoder, SeekableZmbcReader, ZmbzDecoder,
    };

    // Same triple gating as the existing e2e round-trip — see the
    // `ffmpeg_available` / `ffprobe_available` / `cargo_available`
    // notes at the top of `e2e_lossless_rgb_round_trip_for_multiple_fixtures`.
    if !ffmpeg_available() {
        eprintln!(
            "SKIPPING: ffmpeg not on PATH. The streaming e2e parity test shells \
             out to ffmpeg for fixture encoding; install ffmpeg to enable."
        );
        return;
    }
    if !ffprobe_available() {
        eprintln!(
            "SKIPPING: ffprobe not on PATH. The streaming e2e parity test probes \
             the fixture's frame count via ffprobe; install ffprobe to enable."
        );
        return;
    }
    if !cargo_available() {
        eprintln!(
            "SKIPPING: cargo not on PATH at CARGO={CARGO:?}. The streaming e2e \
             parity test spawns `cargo run --bin zmbc-encoder`; cargo must be present.",
            CARGO = env!("CARGO")
        );
        return;
    }

    // Probe all fixture paths upfront; skip missing / probe-failed /
    // short / mismatched-pix_fmt fixtures identically to the existing
    // round-trip test.
    let mut per_spec_state: Vec<(&FixtureSpec, PathBuf, u32, ProbeFormat)> = Vec::new();
    let mut skipped_specs: Vec<String> = Vec::new();
    for spec in E2E_FIXTURES {
        let fixture_path = spec.resolve_path();
        if !fixture_path.exists() {
            skipped_specs.push(format!("{} (missing)", spec.name));
            continue;
        }
        let Some((pix, dims)) = probe_pix_fmt_and_dims(&fixture_path) else {
            skipped_specs.push(format!(
                "{} (ffprobe failed to probe width/height/pix_fmt)",
                spec.name
            ));
            continue;
        };
        if pix != spec.pix_fmt {
            skipped_specs.push(format!(
                "{} (expected pix_fmt={}, got {pix})",
                spec.name, spec.pix_fmt
            ));
            continue;
        }
        let frame_count = fixture_frame_count(&fixture_path);
        if frame_count < ENCODE_WINDOW_FRAMES {
            skipped_specs.push(format!(
                "{} (only {frame_count} frames, need >= {ENCODE_WINDOW_FRAMES})",
                spec.name
            ));
            continue;
        }
        per_spec_state.push((spec, fixture_path, frame_count, dims));
    }

    if per_spec_state.is_empty() {
        eprintln!(
            "SKIPPING: no fixtures available (skipped: {}). \
             Run `scripts/zmbv-gen-fixtures.sh` to generate them.",
            skipped_specs.join(", ")
        );
        return;
    }

    let temp_dir = TestTempDir::new("streaming_e2e");
    let mut total_gops: usize = 0;
    let mut total_frames: usize = 0;
    let mut results: Vec<String> = Vec::new();

    for (spec, fixture_path, _fixture_frames, _dims) in &per_spec_state {
        for &mode in spec.modes {
            let label = spec.mode_label(mode);
            let packed = temp_dir.path().join(format!("{label}.zmbc"));
            let clipped = if spec.use_verbatim() {
                fixture_path.clone()
            } else {
                let p = temp_dir.path().join(format!("{label}_in.mkv"));
                clip_first_n_frames(fixture_path, ENCODE_WINDOW_FRAMES, &p);
                p
            };
            run_encoder_pack(
                &clipped,
                &packed,
                mode,
                spec.keyframe_interval,
                spec.per_gop_time_audio,
            );

            // Walk every ContainerBlock; for each GopBlock, decode via
            // both `decode_gop_atomic` and `GopStreamDecoder::try_next`
            // against fresh `ZmbzDecoder` instances, asserting
            // byte-equality of every yielded `DecodedFrame.pixels`.
            let file = std::fs::File::open(&packed).expect("open packed .zmbc");
            let mut reader = SeekableZmbcReader::new(file).expect("parse packed .zmbc header");
            let header = reader.header().clone();
            let compression = header.compression;

            let mut atomic_decoder = ZmbzDecoder::new_with_pixel_format(
                header.width,
                header.height,
                header.pixel_format,
            );
            let mut streaming_decoder = ZmbzDecoder::new_with_pixel_format(
                header.width,
                header.height,
                header.pixel_format,
            );

            let mut frame_idx: u32 = 0;
            let mut gop_count: usize = 0;
            while let Some(block) = reader.next_frame().expect("next_frame") {
                let ContainerBlock::Gop(gb) = &block;
                gop_count += 1;
                let n_minus_one = (gb.frame_count as u32).saturating_sub(1);

                // Bulk path: collect all K frames via the public
                // Vec-returning API.
                let atomic_frames = atomic_decoder
                    .decode_gop_atomic(
                        &gb.video.gop_video_payload,
                        compression,
                        gb.video.gop_video_uncompressed,
                        gb.video.keyframe_decompressed,
                        n_minus_one,
                    )
                    .unwrap_or_else(|e| panic!("{label}: GOP #{gop_count} decode_gop_atomic: {e}"));

                // Streaming path: decompress + construct
                // GopStreamDecoder + loop `try_next()` until `None`.
                // Deliberately no pre-flight `len() == gop_video_uncompressed`
                // assertion — that check lives inside `decode_gop_atomic`
                // and we want the streaming path's error envelope to
                // be exercised independently by `GopStreamDecoder`'s
                // own trailing-bytes cursor check.
                let decompressed = decompress(
                    &gb.video.gop_video_payload,
                    compression,
                    gb.video.gop_video_uncompressed as usize,
                )
                .unwrap_or_else(|e| panic!("{label}: GOP #{gop_count} decompress: {e}"));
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
                        Err(e) => {
                            panic!("{label}: GOP #{gop_count} GopStreamDecoder::try_next: {e}")
                        }
                    }
                }

                assert_eq!(
                    atomic_frames.len(),
                    streaming_frames.len(),
                    "{label}: GOP #{gop_count} yield count mismatch: \
                         decode_gop_atomic returned {}, streaming returned {} \
                         (expected equal; n_minus_one={n_minus_one})",
                    atomic_frames.len(),
                    streaming_frames.len()
                );
                for (i, (a, s)) in atomic_frames
                    .iter()
                    .zip(streaming_frames.iter())
                    .enumerate()
                {
                    assert_frames_byte_equal(a, s, &label, frame_idx + i as u32, gop_count);
                }
                frame_idx += gb.frame_count as u32;
            }

            total_gops += gop_count;
            total_frames += frame_idx as usize;
            results.push(format!(
                "{label}: OK ({gop_count} GOPs, {frame_idx} frames, byte-equal)"
            ));
            eprintln!(
                "[streaming-e2e] {}",
                results.last().expect("pushed one result above")
            );
        }
    }

    let round_trips = results.len();
    eprintln!(
        "[streaming-e2e] ALL OK: {} fixture(spec)×mode combinations \
         = {round_trips} round-trips, {} GOPs, {} frames — all \
         decode_gop_atomic ↔ GopStreamDecoder::try_next frame \
         `.pixels` byte-equal. Skipped: {}.",
        per_spec_state.len(),
        total_gops,
        total_frames,
        if skipped_specs.is_empty() {
            "none".to_string()
        } else {
            skipped_specs.join(", ")
        }
    );
}
