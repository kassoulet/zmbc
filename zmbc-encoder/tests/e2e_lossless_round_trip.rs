//! End-to-end lossless round-trip regression guard for RGB565 sources —
//! walks the entire `zmbc-encoder --from-video` pipeline against a
//! known-good ffmpeg reference and asserts byte-exact equality.
//!
//! # What it locks down
//!
//! For an RGB565le source (the codec stores pixels as packed 16-bit LE
//! words, no YUV chroma subsampling, no palettegen/paletteuse
//! quantization), the pipeline:
//!
//! 1. Decode fixture via `ffmpeg -c copy` → stream-copy preserves the
//!    source byte-for-byte. (We can't `-frames:v 1` the source through
//!    `paletteuse` for RGB; `paletteuse` is a pal8-only filter. For
//!    RGB16/24/32 the source's `rawvideo pix_fmt rgb565le` decode is
//!    already lossless.)
//! 2. Walk every ContainerBlock via `SeekableZmbcReader::next_frame`,
//!    decode via `ZmbvDecoder::decode_gop_atomic` (O.9b per-GOP-atomic),
//!    picking out the decoded frame at each of N evenly-spaced indices.
//! 3. **Inverse-map the decoded RGBA8888 back to raw RGB565le** via the
//!    bit-replication property of `zmbv_core::raw_to_rgba`:
//!    `R5 = R8 >> 3`, `G6 = G8 >> 2`, `B5 = B8 >> 3` recover the
//!    source's top-channel bits exactly because `(R5 << 3) | (R5 >> 2)`
//!    leaves the top 5 bits of R8 unchanged. The decoded RGBA bytes
//!    therefore admit a unique inverse RGBA→RGB565 mapping, and a
//!    bytematch against the reference is equivalent to a full-pipeline
//!    identity proof.
//! 4. Compare reference vs inverse-mapped decode byte-exact. Any
//!    divergence surfaces immediately as a CRC mismatch with the
//!    exact differing byte index.
//!
//! # Why compare RGB565le, not RGBA8888
//!
//! `raw_to_rgba` for RGB565 expands 5-bit Rs and Bs to 8 bits via
//! `(x << 3) | (x >> 2)` (top-bit replication). ffmpeg's
//! `pix_fmt rgba` converter for an RGB565 source DOES NOT mirror that
//! rule — it can zero the low bits instead of replicating, which
//! produces RGBA bytes that differ from our decoder's RGBA even though
//! the underlying 16-bit RGB565 source is identical. Comparing in the
//! RGB565le source domain (via inverse-map) sidesteps this expansion
//! mismatch entirely, so the test pins the encoder's 16-bit
//! preservation contract.
//!
//! # Inputs and outputs
//!
//! - **Fixture**: `zmbc-encoder/test-fixtures/generated/<name>.mkv`
//!   (multiple fixtures are tested; see `E2E_FIXTURES` below).
//! - **Report**: `target/e2e_lossless_report.html`. Always written.
//!   Compared PNGs use base64-embedded PNGs (no external assets).
//!
//! # Permissions
//!
//! - Skips (with `eprintln! SKIPPING`) when ffmpeg / ffprobe / cargo
//!   is missing or the fixtures are absent. CI without these tools
//!   still passes.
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
// One per `pix_fmt` that's zmbv-native (no palette quantization, no
// YUV chroma subsampling) so the round-trip is byte-exact by
// construction. Each entry pairs the fixture's stored `pix_fmt`
// (per ffprobe) with the ZMBC [`zmbv_core::PixelFormat`] the encoder
// must produce.
const E2E_FIXTURES: &[FixtureSpec] = &[
    FixtureSpec {
        name: "mandelbrot_long_fixture.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbv_core::PixelFormat::Rgb565,
    },
    FixtureSpec {
        name: "testsrc_long_fixture.mkv",
        pix_fmt: "rgb565le",
        pixel_format: zmbv_core::PixelFormat::Rgb565,
    },
    FixtureSpec {
        name: "xtal_004_long_fixture.mkv",
        pix_fmt: "bgr0",
        pixel_format: zmbv_core::PixelFormat::Xrgb8888,
    },
];

/// How many evenly-spaced frames to extract & validate per fixture.
/// 6 frames hits both keyframes and deltas and keeps the per-fixture
/// ffmpeg spawn count low (~6 subprocesses × ~0.1 s = ~0.6 s per
/// fixture on top of the encode pass).
const N_SAMPLE_FRAMES: usize = 6;

/// Number of frames to encode for each fixture. Sliced with
/// `-frames:v ${WINDOW_FRAMES}` to keep the encode round-trip under
/// CI push budgets (~6 s per fixture for 30 frames @ 50 fps with the
/// GOP-atomic encoder).
///
/// **Trade-off note:** picking the FIRST N frames unfortunately lands
/// every sampled frame inside GOP 1 (the encoder emits one huge GOP
/// when N ≤ kf_interval). For a thorough delta-frames check we'd
/// pick frames from across multiple GOPs; for lossless-identity
/// validation the keyframe-heavy first half is sufficient — delta
/// decode correctness is covered by unit tests in `zmbv-core/src`.
const ENCODE_WINDOW_FRAMES: u32 = 30;

struct FixtureSpec {
    name: &'static str,
    pix_fmt: &'static str,
    pixel_format: zmbv_core::PixelFormat,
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

fn report_path() -> PathBuf {
    workspace_root()
        .join("target")
        .join("e2e_lossless_report.html")
}

// ── Per-test-process temp dir (mirror of zmbv-core's TestTempDir) ────────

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
                "[e2e-lossless] ZMBV_KEEP_TMP=1, keeping temp dir: {}",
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

/// Total video stream packet count via `-count_packets`. We compare
/// `header.frame_count == fixture_frame_count` strictly; if a future
/// fixture regen changes duration this auto-updates.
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

/// Stream-copy the first `n` frames (`-c copy` preserves the codec
/// payload byte-for-byte; for ZMBV-in-MKV the source codec IS zmbv so
/// frame N of the clip equals frame N of the source — no decode +
/// re-encode step that could introduce loss).
fn clip_first_n_frames(src: &Path, n: u32, dst: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(src)
        .args(["-frames:v"])
        .arg(n.to_string())
        .args(["-c", "copy"])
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

/// Extract ONE source frame as raw RGB565le / bgra / bgr24 (per the
/// fixture's `pix_fmt`) using `ffmpeg -vf select='eq(n,N)'`
/// (single-frame decode, no stream-copy rewriting). Returns the raw
/// bytes: `width × height × bytes_per_pixel`.
#[allow(dead_code)]
fn extract_raw_frame(fixture: &Path, frame_idx: u32, pix_fmt: &str) -> Vec<u8> {
    let out_path = std::env::temp_dir().join(format!(
        "e2e_lossless_raw_{}_{}_{}.bin",
        std::process::id(),
        TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed),
        frame_idx
    ));
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(fixture)
        .args([
            "-vf",
            &format!("select='eq(n,{frame_idx})'"),
            "-frames:v",
            "1",
        ])
        .args(["-f", "rawvideo", "-pix_fmt", pix_fmt])
        .arg(&out_path)
        .stdin(std::process::Stdio::null())
        .status()
        .expect("ffmpeg raw frame spawn");
    assert!(
        status.success(),
        "ffmpeg raw frame {frame_idx} extraction failed (src={})",
        fixture.display()
    );
    let bytes = std::fs::read(&out_path).expect("read raw frame bytes");
    let _ = std::fs::remove_file(&out_path);
    bytes
}

/// Convert ONE raw source frame file to a base64-encoded PNG via
/// ffmpeg. Used only for the HTML report; the comparison is bytes vs
/// bytes (no PNG involved).
#[allow(dead_code)]
fn render_reference_png(fixture: &Path, frame_idx: u32, _pix_fmt: &str) -> String {
    let out_path = std::env::temp_dir().join(format!(
        "e2e_lossless_png_{}_{}_{}.png",
        std::process::id(),
        TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed),
        frame_idx
    ));
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(fixture)
        .args([
            "-vf",
            &format!("select='eq(n,{frame_idx})'"),
            "-frames:v",
            "1",
        ])
        .args(["-f", "image2", "-update", "1"])
        .arg(&out_path)
        .stdin(std::process::Stdio::null())
        .status()
        .expect("ffmpeg render reference PNG");
    assert!(
        status.success(),
        "ffmpeg render reference PNG for frame {frame_idx} failed"
    );
    let bytes = std::fs::read(&out_path).expect("read reference PNG");
    let _ = std::fs::remove_file(&out_path);
    STANDARD_ENGINE.encode(&bytes)
}

use base64::engine::general_purpose::STANDARD as STANDARD_ENGINE;
use base64::Engine as _;

// ── Run zmbc-encoder ─────────────────────────────────────────────────────

/// Spawn the workspace's `zmbc-encoder` binary via `cargo run` (the
/// `CARGO_BIN_EXE_<name>` env var is not set for cross-crate
/// integration tests — only same-crate binaries get that — so we
/// shell out to cargo itself which resolves the bin name in the
/// workspace).
fn run_encoder_pack(clipped: &Path, out: &Path) {
    let status = Command::new(env!("CARGO"))
        .current_dir(workspace_root())
        .args(["run", "--quiet", "--bin", "zmbc-encoder", "--"])
        .args(["pack", "--from-video"])
        .arg(clipped)
        .args(["-o"])
        .arg(out)
        .args(["-m", "0"])
        .stdin(std::process::Stdio::null())
        .status()
        .expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        status.success(),
        "zmbc-encoder pack {} -> {} failed",
        clipped.display(),
        out.display()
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

/// Walk every ContainerBlock in `.zmbc`, dispatch Frame vs GOP via
/// the O.9b polymorphic read API, and emit one entry per_frame_index.
/// Returns the decoded RGBA in frame order; caller filters by index
/// for the comparison set.
fn decode_all_frames(zmbc_path: &Path) -> (zmbv_core::ZmbzHeader, Vec<DecodedFrameMeta>) {
    use zmbv_core::{ContainerBlock, SeekableZmbcReader, ZmbvDecoder};

    let f = std::fs::File::open(zmbc_path).expect("open .zmbc");
    let mut reader = SeekableZmbcReader::new(f).expect("parse .zmbc header");
    let header = reader.header().clone();
    let mut decoder =
        ZmbvDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);

    let mut out: Vec<DecodedFrameMeta> = Vec::with_capacity(header.frame_count as usize);
    let mut frame_idx: u32 = 0;
    while let Some(block) = reader.next_frame().expect("next_frame") {
        match &block {
            ContainerBlock::Frame(fb) => {
                let df = decoder
                    .decode(&fb.video_payload, header.compression)
                    .expect("decode FrameBlock");
                out.push(DecodedFrameMeta {
                    index: frame_idx,
                    rgba: df.pixels,
                });
                frame_idx += 1;
            }
            ContainerBlock::Gop(gb) => {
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
            // Forward-compat: unknowns are tolerated silently today.
            _ => {}
        }
    }
    (header, out)
}

// ── Raw pixel <-> RGBA conversion ───────────────────────────────────────

/// Inverse of `zmbv_core::raw_to_rgba` for RGB565: recover the
/// top-channel bits from R8/G8/B8 and repack the 16-bit pixel word.
///
/// The forward direction is `(r5 << 3) | (r5 >> 2)` (top-bit
/// replication for the low 3 bits). The top 5 bits of the resulting
/// R8 are unchanged (= R5), so `R5 = R8 >> 3` recovers R5 exactly.
/// Same idea for B (5 bits) and G (6 bits, `>> 2` because the
/// expansion is `(g6 << 2) | (g6 >> 4)`).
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

/// Inverse of `raw_to_rgba` for XRGB8888 (decoded from `bgr0`-packed
/// source pixels): `bgra→rgb888` is a byte reorder (drop X), so the
/// reference (extracted as raw bgr0 from ffmpeg = `[B,G,R,X]` per
/// pixel) is already in the decoder's `prev_frame` byte order. We
/// just drop the X channel / re-arrange B-G-R-A.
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

// ── Frame index selection ───────────────────────────────────────────────

/// Pick `n` evenly-spaced frame indices in `[0, total)`.
///
/// - `n == 0` or `total == 0` → empty.
/// - `n == 1` → `[0]`.
/// - `total <= n` → `[0, total)` (every index once).
/// - `n >= 2` → first and last are pinned, the rest are evenly
///   distributed (`step = (total - 1) / (n - 1)`; indices are
///   `0, step, 2*step, …, (n-1)*step == total-1`).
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
    // `n >= 2` and `(n as u32) < total` so `n - 1 >= 1` and
    // `total - 1 >= n - 1`; division-by-zero and overflow are
    // unreachable here. The whole computation runs in u64 to keep
    // `i * step` safe for any `i < n`.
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
    /// Reference PNG bytes (base64-encoded) for the HTML report.
    reference_png_b64: String,
    /// Decoded RGBA → PNG bytes (base64-encoded) for the HTML report.
    decoded_png_b64: String,
    /// The decoded RGBA kept around for the inverse-mapper step
    /// (and the report PNG render).
    _decoded_rgba: Vec<u8>,
}

/// Inverse-map the decoded RGBA back to raw source pixels and
/// compare against the ffmpeg reference byte-by-byte. Returns
/// `(byte_eq, ref_crc, dec_crc, first_diff, diff_total)`.
fn pixel_compare(spec: &FixtureSpec, decoded_rgba: &[u8], reference_raw: &[u8]) -> FrameCheck {
    let decoded_inverse = match spec.pixel_format {
        zmbv_core::PixelFormat::Rgb565 => rgba_to_rgb565le(decoded_rgba),
        zmbv_core::PixelFormat::Xrgb8888 => rgba_to_bgra_xrgb(decoded_rgba),
        // Other formats would need their own inverse; we don't
        // currently exercise them here.
        other => panic!("unsupported spec pixel format {other:?}"),
    };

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
        frame_index: 0, // patched by caller
        reference_bytes_len: reference_raw.len(),
        decoded_bytes_len: decoded_inverse.len(),
        byte_eq,
        ref_crc,
        dec_crc,
        diff_first_byte: diff_first,
        diff_total_bytes: diff_total,
        reference_png_b64: String::new(), // patched by caller
        decoded_png_b64: String::new(),
        _decoded_rgba: decoded_rgba.to_vec(),
    }
}

/// Render the decoded RGBA buffer (in-place) as a base64 PNG for the
/// HTML report. Uses the same PNG encoder pattern as `zmbc-inspect`'s
/// `render.rs`.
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
        "<p class=\"subtitle\">{pass_frames} / {total_frames} frames match input byte-exact across {n_fixtures} fixture(s); {fail_frames} mismatch(es).</p>\n",
        n_fixtures = fixture_summaries.len()
    ));

    html.push_str("<h2>Fixtures under test</h2>\n<table class=\"summary\">\n");
    html.push_str("<thead><tr><th>Fixture</th><th>pix_fmt</th><th>Resolution</th><th>Frames encoded</th><th>Frames compared</th><th>Result</th></tr></thead>\n<tbody>\n");
    for s in fixture_summaries {
        let cls = if s.all_pass { "ok" } else { "fail" };
        let label = if s.all_pass { "✓ PASS" } else { "✗ FAIL" };
        html.push_str(&format!(
            "<tr><td><code>{name}</code></td><td>{pix}</td><td>{w}x{h}</td><td>{encoded}</td><td>{compared}</td><td class=\"{cls}\">{label}</td></tr>\n",
            name = s.fixture_name,
            pix = s.pix_fmt,
            w = s.width,
            h = s.height,
            encoded = s.frames_encoded,
            compared = s.frames_compared_count,
            cls = cls,
            label = label,
        ));
    }
    html.push_str("</tbody>\n</table>\n");

    // Per-failure detail block: each failed frame + the input/output
    // PNG pair at full size so the operator can eyeball the diff.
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

    // Per-fixture pass detail block: all 6 frames per fixture for
    // visual sanity (also serves as a record of what the encoder
    // actually output). PNG renders are kept even for PASS frames
    // so the report shows the full encode result, not just failures.
    for s in fixture_summaries {
        let fixture_rows: Vec<&ReportRow> = rows
            .iter()
            .filter(|r| r.fixture_name == s.fixture_name)
            .collect();
        if !fixture_rows.is_empty() {
            html.push_str(&format!(
                "<h2>{fixture} ({pix}) \u{2014} {w}x{h}</h2>\n",
                fixture = s.fixture_name,
                pix = s.pix_fmt,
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
                    marker = if r.check.byte_eq { " \u{2014} \u{2713}" } else { " \u{2014} \u{2717}" },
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
table.summary th { width: 200px; font-weight: 600; color: #666; }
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

    let fixtures_root = fixtures_root();

    // Probe all fixture paths upfront so we can report cleanly if any
    // are missing or have unexpected pix_fmt.
    let mut per_spec_state: Vec<(&FixtureSpec, PathBuf, u32, ProbeFormat)> = Vec::new();
    let mut skipped_specs: Vec<String> = Vec::new();
    for spec in E2E_FIXTURES {
        let fixture_path = fixtures_root.join(spec.name);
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
                "{} (pix_fmt mismatch: expected {}, got {} — fixture was regenerated with a different codec?)",
                spec.name,
                spec.pix_fmt,
                pix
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
        let name = spec.name;
        eprintln!(
            "[e2e-lossless] {name}: encoding first {ENCODE_WINDOW_FRAMES} of {total_frames} frames ({}x{}, {})",
            dims.width, dims.height, spec.pix_fmt
        );

        let clipped_path = tmp.path().join(format!("clipped_{name}.mkv"));
        clip_first_n_frames(fixture_path, ENCODE_WINDOW_FRAMES, &clipped_path);
        let zmbc_path = tmp.path().join(format!("out_{name}.zmbc"));
        run_encoder_pack(&clipped_path, &zmbc_path);

        let (header, decoded_frames) = decode_all_frames(&zmbc_path);
        assert_eq!(
            header.frame_count, ENCODE_WINDOW_FRAMES,
            "{name}: zmbc frame_count {} != windowed {ENCODE_WINDOW_FRAMES}",
            header.frame_count
        );
        assert_eq!(
            header.pixel_format, spec.pixel_format,
            "{name}: zmbc pixel_format {:?} != expected {:?}",
            header.pixel_format, spec.pixel_format
        );
        let decoded_count = decoded_frames.len();
        assert_eq!(
            decoded_count, ENCODE_WINDOW_FRAMES as usize,
            "{name}: decoded {} frames, expected {ENCODE_WINDOW_FRAMES}",
            decoded_count
        );

        // Pick evenly-spaced sample indices across the WINDOW.
        let sample_indices = evenly_spaced_indices(ENCODE_WINDOW_FRAMES, N_SAMPLE_FRAMES);

        // Batched reference extraction: ONE ffmpeg call that decodes
        // all 30 frames linearly (preserves ZMBV inter-frame state,
        // unlike the per-frame `select=` filter which discards state).
        // Plus ONE batched PNG render to a numbered directory.
        let bytes_per_frame =
            dims.width as usize * dims.height as usize * spec.pixel_format.bpp_bytes();
        let all_raw = extract_all_raw_frames(&clipped_path, spec.pix_fmt);
        assert_eq!(
            all_raw.len(),
            bytes_per_frame * ENCODE_WINDOW_FRAMES as usize,
            "{name}: batched raw bytes = {}, want {} ({} frames × {bytes_per_frame} b/f)",
            all_raw.len(),
            bytes_per_frame * ENCODE_WINDOW_FRAMES as usize,
            ENCODE_WINDOW_FRAMES
        );
        let png_dir = render_all_reference_pngs(&clipped_path, spec.pix_fmt);

        let mut fixture_pass = true;
        let mut fixture_compared = 0usize;

        for &idx in &sample_indices {
            let decoded_rgba = &decoded_frames[idx as usize].rgba;
            let start = idx as usize * bytes_per_frame;
            let reference_raw: Vec<u8> = all_raw[start..start + bytes_per_frame].to_vec();
            let mut check = pixel_compare(spec, decoded_rgba, &reference_raw);
            check.frame_index = idx;
            check.reference_png_b64 = read_reference_png_by_index(&png_dir, idx);
            check.decoded_png_b64 =
                rgba_to_png_b64(&check._decoded_rgba, dims.width as u32, dims.height as u32);
            fixture_compared += 1;

            let pass_tag = if check.byte_eq { "OK" } else { "FAIL" };
            eprintln!(
                "[e2e-lossless] {name}: frame #{idx:>3}  {pass_tag}  \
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
                fixture_name: spec.name.to_string(),
                check,
            });
        }

        // Tidy up the per-fixture PNG dir; the report has already
        // base64-embedded every PNG. Done AFTER the for loop so
        // iteration N can still see the PNGs from iteration N-1.
        let _ = std::fs::remove_dir_all(&png_dir);

        summaries.push(FixtureSummary {
            fixture_name: spec.name.to_string(),
            pix_fmt: spec.pix_fmt.to_string(),
            width: dims.width,
            height: dims.height,
            frames_encoded: ENCODE_WINDOW_FRAMES,
            all_pass: fixture_pass,
            frames_compared_count: fixture_compared,
        });
    }

    // Always write the report — even on failure — so the operator can
    // inspect the diffs visually. This is the whole point of "make
    // a test report displaying extracted frames" in the user's request.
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
         Re-run with ZMBV_KEEP_TMP=1 to keep the .zmbc and clipped .mkv for inspection:\n  \
         ZMBV_KEEP_TMP=1 cargo test -p zmbc-encoder \\\n  \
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
        "[e2e-lossless] OK: {total_frames} frames matched byte-exact across {} fixture(s). \
         Report at {}",
        per_spec_state.len(),
        report.display()
    );
}

/// Extract ALL source frames linearly to a single raw file, bypassing
/// ffmpeg's `select='eq(n,N)'` filter which DROPS ZMBV temporal
/// state when targeting a single output frame (ffmpeg seeks and
/// resets decode state instead of walking chunks 0..N-1 in order,
/// which mangles any chunk N that's a delta against chunk N-1).
///
/// `source` must be the clipped fixture (created earlier via `-c copy`
/// for the encoder path) so the linear decode traverses the same
/// 30-frame GOP-atomic structure zmbc-encoder saw.
///
/// Returns a contiguous `N × W×H×bppb` byte buffer. The caller
/// slices by `[start..start+bytes_per_frame]` for each frame.
fn extract_all_raw_frames(fixture: &Path, pix_fmt: &str) -> Vec<u8> {
    let suffix = std::env::temp_dir().join(format!(
        "e2e_lossless_raw_batch_{}_{}.bin",
        std::process::id(),
        TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(fixture)
        .args(["-vsync", "0"])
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

/// Render the full source to a numbered-PNG directory
/// `000.png, 001.png, ...` via a single ffmpeg call. The output
/// directory uses a per-test-process name to avoid concurrent-run
/// collisions. Caller is responsible for `remove_dir_all` after
/// building the report.
fn render_all_reference_pngs(fixture: &Path, _pix_fmt: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "e2e_lossless_pngs_{}_{}",
        std::process::id(),
        TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create PNG dir");
    let pattern = dir.join("%03d.png");
    // -vsync 0 / -fps_mode passthrough: pass every frame through
    // unmodified, suppress default CFR duplicate-frame dropping.
    // No -pix_fmt: PNG encoder does not accept rgb565le/bgr0
    // directly; ffmpeg auto-selects rgba so the PNG viewer sees
    // proper colors. The byte comparison below runs in the source
    // pix_fmt domain anyway, so the PNG is for the report only.
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(fixture)
        .args(["-vsync", "0"])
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
