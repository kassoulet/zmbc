//! End-to-end regression tests for the `zmbc-inspect` subcommands.
//!
//! These tests exercise the **binary CLI** by spawning
//! `CARGO_BIN_EXE_zmbc-inspect` with the `zmbc` subcommand. They lock
//! down:
//!
//! 1. `zmbc-inspect zmbc <file>` writes a valid HTML report for a
//!    `.zmbc` container.
//! 2. `--bench` runs to completion for the `zmbc` subcommand.
//!
//! All fixtures are built in-process using the public `zmbc_core` API and
//! a minimal RIFF/AVI writer, so the tests do not depend on ffmpeg or the
//! fixture-generation scripts.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use serde::Deserialize;

use zmbc_core::{
    chunk::CHUNK_HEADER_SIZE, write_chunk, AudioCodec, CompressionType, Framerate, GopAudioStream,
    GopBlock, HeaderFlags, PixelFormat, ZmbcHeader, ZmbzEncoder, INDEX_ENTRY_SIZE_AT_START,
    PAR_SQUARE, ZIDX_AT_START_COUNT_SIZE,
};

// Expected first-pixel RGBA for the .zmbc RGB565 fixture.
// The first frame (frame_id=0) of the first GOP (gop_id=1) has first
// pixel value 0x0820. zmbc_core::raw_to_rgba converts RGB565 to
// (R=8, G=4, B=0, A=255).
const EXPECTED_ZMBC_FIRST_PIXEL: [u8; 4] = [8, 4, 0, 255];

// ── Per-test-process temp dir ───────────────────────────────────────────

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
                "[e2e-inspect] ZMBC_KEEP_TMP=1, keeping temp dir: {}",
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
                "[e2e-inspect] warning: failed to clean {}: {e}",
                path.display()
            );
        }
    }
}

// ── Minimal in-process `.zmbc` builder ────────────────────────────────────

fn rgb565_frame(frame_id: u8, gop_id: u8) -> Vec<u8> {
    const W: u16 = 16;
    const H: u16 = 16;
    let n = (W as usize) * (H as usize);
    let mut raw = Vec::with_capacity(n * 2);
    let base_r = ((gop_id as u16) & 0x1F) << 11;
    let base_g = ((gop_id as u16) & 0x3F) << 5;
    for i in 0..n {
        let frame_r = ((frame_id as u16 & 0x1F) << 11) ^ base_r;
        let px = frame_r | base_g | ((i as u16) & 0x1F);
        raw.extend_from_slice(&px.to_le_bytes());
    }
    raw
}

/// One frame in `pixel_format`. RGB888 gets a strict per-byte gradient: every
/// plane's adjacent diff is 1, so the encoder's SUB trial picks the filtered
/// body — the one case where a keyframe really is stored sub-filtered (packed
/// RGB565 has no planar body and is always raw).
fn frame_bytes(pixel_format: PixelFormat, frame_id: u8, gop_id: u8) -> Vec<u8> {
    const W: u16 = 16;
    const H: u16 = 16;
    match pixel_format {
        PixelFormat::Rgb888 => {
            let n = (W as usize) * (H as usize) * 3;
            (0..n)
                .map(|i| (i as u8).wrapping_add(frame_id).wrapping_mul(3))
                .collect()
        }
        _ => rgb565_frame(frame_id, gop_id),
    }
}

/// Build the at-start-index chunked `.zmbc` bytes for a GOP schedule.
fn build_chunked_zmbc_bytes(frames_per_gop: &[usize]) -> Vec<u8> {
    build_zmbc_bytes(PixelFormat::Rgb565, frames_per_gop)
}

fn build_zmbc_bytes(pixel_format: PixelFormat, frames_per_gop: &[usize]) -> Vec<u8> {
    let width = 16u16;
    let height = 16u16;
    let compression = CompressionType::Zlib;
    let total_frames: u32 = frames_per_gop.iter().map(|&n| n as u32).sum();

    let header = ZmbcHeader {
        width,
        height,
        pixel_format,
        compression,
        audio_codec: AudioCodec::None,
        audio_channels: 0,
        audio_sample_rate: 0,
        framerate: Framerate { num: 60, den: 1 },
        frame_count: total_frames,
        flags: HeaderFlags::EMPTY,
        audio_bits_per_sample: 0,
        display_aspect_ratio: PAR_SQUARE,
        gop_count: frames_per_gop.len() as u32,
    };

    // Encode GOP blocks first — sizes are needed before the ZIDX.
    let mut gop_chunks: Vec<Vec<u8>> = Vec::with_capacity(frames_per_gop.len());
    let mut gop_chunk_sizes: Vec<u32> = Vec::with_capacity(frames_per_gop.len());
    let mut gop_frame_counts: Vec<u8> = Vec::with_capacity(frames_per_gop.len());
    for (gop_idx, &gop_frame_count) in frames_per_gop.iter().enumerate() {
        let gop_id = (gop_idx + 1) as u8;
        let mut frame_refs: Vec<Vec<u8>> = Vec::with_capacity(gop_frame_count);
        for frame_idx in 0..gop_frame_count {
            frame_refs.push(frame_bytes(pixel_format, frame_idx as u8, gop_id));
        }
        let frame_slices: Vec<&[u8]> = frame_refs.iter().map(|v| v.as_slice()).collect();

        let mut encoder = ZmbzEncoder::new(width, height, pixel_format, compression);
        let video_stream = encoder
            .encode_gop_atomic_video(&frame_slices, None)
            .expect("encode GOP video");

        let block = GopBlock::with_audio(
            gop_frame_count as u16,
            video_stream,
            GopAudioStream::default(),
            width,
            height,
            0xFF,
        );

        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).unwrap();
        gop_chunk_sizes.push((CHUNK_HEADER_SIZE + block_bytes.len()) as u32);
        gop_frame_counts.push(gop_frame_count.min(u8::MAX as usize) as u8);
        gop_chunks.push(block_bytes);
    }

    let mut buf = Vec::new();
    let mut header_bytes = Vec::new();
    header.write(&mut header_bytes).unwrap();
    write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();

    // At-start ZIDX: u32 count + 5-byte entries, no sentinel.
    let mut zidx_content = Vec::with_capacity(
        ZIDX_AT_START_COUNT_SIZE + frames_per_gop.len() * INDEX_ENTRY_SIZE_AT_START,
    );
    zidx_content.extend_from_slice(&(frames_per_gop.len() as u32).to_le_bytes());
    for (size, fc) in gop_chunk_sizes.iter().zip(gop_frame_counts.iter()) {
        zidx_content.extend_from_slice(&size.to_le_bytes());
        zidx_content.push(*fc);
    }
    write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

    for block_bytes in &gop_chunks {
        write_chunk(&mut buf, b"GOP\0", block_bytes).unwrap();
    }
    buf
}

fn build_chunked_zmbc(dir: &Path, frames_per_gop: &[usize]) -> PathBuf {
    let path = dir.join("inspect_test.zmbc");
    std::fs::write(&path, build_chunked_zmbc_bytes(frames_per_gop)).expect("write .zmbc");
    path
}

/// Build an at-start-index chunked `.zmbc` (same content as
/// `build_chunked_zmbc` but written under the `inspect_test_flat` stem).
/// An RGB888 file (planar keyframe bodies, so the SUB trial applies).
fn build_rgb888_zmbc(dir: &Path, frames_per_gop: &[usize]) -> PathBuf {
    let path = dir.join("inspect_rgb888.zmbc");
    std::fs::write(&path, build_zmbc_bytes(PixelFormat::Rgb888, frames_per_gop))
        .expect("write RGB888 .zmbc");
    path
}

fn build_flat_zmbc(dir: &Path, frames_per_gop: &[usize]) -> PathBuf {
    let bytes = build_chunked_zmbc_bytes(frames_per_gop);
    let path = dir.join("inspect_test_flat.zmbc");
    std::fs::write(&path, &bytes).expect("write flat .zmbc");
    path
}

// ── JSON report helpers ───────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct JsonReport {
    format: String,
    summary: JsonSummary,
    /// Per-GOP detail — one entry per GOP, keyframe storage mode included.
    gops: Vec<JsonGop>,
    gop_summary: JsonGopSummary,
    snapshots: Vec<JsonSnapshot>,
}

#[derive(Debug, Deserialize)]
struct JsonGop {
    index: usize,
    first_frame: usize,
    frame_count: u16,
    width: u16,
    height: u16,
    pixel_format: u8,
    video_stored: u32,
    video_uncompressed: u32,
    keyframe_body: u32,
    keyframe_flags: u8,
    keyframe_sub_filter: bool,
    audio_stored: u32,
}

#[derive(Debug, Deserialize)]
struct JsonGopSummary {
    count: usize,
    sub_filtered: usize,
    raw: usize,
    frames: usize,
    stored_video: u64,
    uncompressed_video: u64,
    keyframe_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct JsonSummary {
    width: u16,
    height: u16,
    bpp: u8,
    fps: f64,
    frame_count: usize,
    duration_secs: f64,
    total_compressed: u64,
    keyframe_count: usize,
    delta_count: usize,
    compression_ratio: f64,
}

#[derive(Debug, Deserialize)]
struct JsonSnapshot {
    compressed_size: u32,
    png_base64: String,
}

fn load_json_report(path: &Path) -> JsonReport {
    let text = std::fs::read_to_string(path).expect("read JSON report");
    serde_json::from_str(&text).expect("parse JSON report")
}

/// Decode a base64 PNG snapshot and return (width, height, rgba pixels).
fn decode_snapshot(png_base64: &str) -> (u32, u32, Vec<u8>) {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(png_base64)
        .expect("decode base64 PNG");
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("read PNG info");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("PNG output buffer size")];
    let info = reader.next_frame(&mut buf).expect("decode PNG frame");
    (info.width, info.height, buf[..info.buffer_size()].to_vec())
}

// ── CLI runner ────────────────────────────────────────────────────────────

fn run_inspect(args: &[&str]) -> (bool, String, String) {
    run_inspect_in_dir(std::env::current_dir().unwrap_or_default().as_path(), args)
}

fn run_inspect_in_dir(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let bin = env!("CARGO_BIN_EXE_zmbc-inspect");
    let output = Command::new(bin)
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("spawn zmbc-inspect {args:?}: {e}"));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.success(), stdout, stderr)
}

// ── Tests ────────────────────────────────────────────────────────────────

#[test]
fn e2e_inspect_zmbc_writes_html_report() {
    let tmp = TestTempDir::new("inspect_zmbc");
    let zmbc_path = build_chunked_zmbc(tmp.path(), &[4, 4, 4]);

    let report_path = tmp.path().join("inspect_test.report.html");
    let (ok, _stdout, stderr) = run_inspect(&[
        "zmbc",
        zmbc_path.to_str().unwrap(),
        "--output",
        report_path.to_str().unwrap(),
    ]);
    assert!(ok, "zmbc-inspect zmbc should exit 0; stderr:\n{stderr}");
    assert!(report_path.exists(), "HTML report should be written");

    let html = std::fs::read_to_string(&report_path).expect("read report");
    assert!(
        html.contains("ZMBC Inspection Report"),
        "report should identify itself as ZMBC\n{html}"
    );
    assert!(
        html.contains("Format"),
        "report should have a Format section\n{html}"
    );
    assert!(
        html.contains("Summary"),
        "report should have a Summary section\n{html}"
    );
    assert!(
        html.contains("<h2>GOPs</h2>"),
        "report should have a per-GOP section\n{html}"
    );
    assert!(
        html.contains("0 SUB-filtered, 3 raw"),
        "the GOP roll-up should count the keyframe storage split\n{html}"
    );
    assert!(
        html.contains("<th>GOP</th>") && html.contains("<th>Keyframe body</th>"),
        "the GOP table should name what it shows\n{html}"
    );
    assert!(
        html.contains("Frame size over time"),
        "report should have a frame-size chart\n{html}"
    );
    assert!(
        html.contains("Frame snapshots"),
        "report should have snapshots\n{html}"
    );
}

/// Packed RGB565 keyframes have no planar body to filter, so every GOP is
/// reported raw — and the JSON carries one record per GOP, not one per frame.
#[test]
fn e2e_inspect_reports_each_gop_in_json() {
    let tmp = TestTempDir::new("inspect_gops_json");
    let zmbc_path = build_chunked_zmbc(tmp.path(), &[4, 4, 4]);
    let report_path = tmp.path().join("gops.report.json");
    let (ok, _stdout, stderr) = run_inspect(&[
        "zmbc",
        "--json",
        zmbc_path.to_str().unwrap(),
        "--output",
        report_path.to_str().unwrap(),
    ]);
    assert!(ok, "--json should exit 0; stderr:\n{stderr}");

    let report = load_json_report(&report_path);
    assert_eq!(report.gops.len(), 3, "one GOP record per GOP");
    assert_eq!(report.gop_summary.count, 3);
    assert_eq!(report.gop_summary.frames, 12);
    assert_eq!(
        report.gop_summary.raw, 3,
        "packed RGB565 keyframe bodies are never sub-filtered"
    );
    assert_eq!(report.gop_summary.sub_filtered, 0);
    assert_eq!(
        report.gop_summary.frames,
        report
            .gops
            .iter()
            .map(|g| g.frame_count as usize)
            .sum::<usize>(),
        "the roll-up's frame count is the sum over GOPs"
    );
    assert_eq!(
        report.gop_summary.keyframe_bytes,
        report
            .gops
            .iter()
            .map(|g| g.keyframe_body as u64)
            .sum::<u64>(),
        "the roll-up's keyframe bytes are the sum over GOPs"
    );
    assert_eq!(
        report.gop_summary.stored_video,
        report
            .gops
            .iter()
            .map(|g| g.video_stored as u64)
            .sum::<u64>(),
        "the roll-up's stored bytes are the sum over GOPs"
    );
    assert!(
        report.gop_summary.uncompressed_video
            == report
                .gops
                .iter()
                .map(|g| g.video_uncompressed as u64)
                .sum::<u64>(),
        "the roll-up's uncompressed bytes are the sum over GOPs"
    );
    assert!(
        report.gop_summary.uncompressed_video > report.gop_summary.stored_video,
        "the GOP streams shrink overall"
    );
    for (i, g) in report.gops.iter().enumerate() {
        assert_eq!(g.index, i);
        assert_eq!(g.first_frame, i * 4, "keyframe position in frame numbering");
        assert_eq!(g.frame_count, 4);
        assert_eq!((g.width, g.height), (16, 16));
        assert_eq!(g.pixel_format, u8::from(PixelFormat::Rgb565));
        assert!(!g.keyframe_sub_filter);
        assert_eq!(g.keyframe_flags & 0x04, 0, "SUB_FILTER_FLAG is clear");
        assert_ne!(g.keyframe_flags & 0x01, 0, "keyframe bit is set");
        assert!(g.keyframe_body > 0, "keyframe body is measured");
        assert!(g.video_stored > 0);
        assert!(
            g.video_uncompressed > g.video_stored,
            "the GOP's single stream still shrinks {} → {}",
            g.video_uncompressed,
            g.video_stored
        );
        assert_eq!(g.audio_stored, 0, "video-only fixture");
    }
}

/// A planar (RGB888) file whose strict-gradient keyframes compress smaller
/// sub-filtered: the encoder's trial picks SUB, and the report must show that —
/// the flag comes from the keyframe's inner flags byte, not a guess.
#[test]
fn e2e_inspect_reports_sub_filtered_keyframe_bodies() {
    let tmp = TestTempDir::new("inspect_gops_sub");
    let zmbc_path = build_rgb888_zmbc(tmp.path(), &[4, 4]);
    let report_path = tmp.path().join("gops.report.json");
    let (ok, _stdout, stderr) = run_inspect(&[
        "zmbc",
        "--json",
        zmbc_path.to_str().unwrap(),
        "--output",
        report_path.to_str().unwrap(),
    ]);
    assert!(ok, "--json should exit 0; stderr:\n{stderr}");

    let report = load_json_report(&report_path);
    assert_eq!(report.gops.len(), 2);
    assert_eq!(
        report.gop_summary.sub_filtered, 2,
        "a strict-gradient RGB888 keyframe compresses smaller sub-filtered, so the trial picks it"
    );
    assert_eq!(report.gop_summary.raw, 0);
    for g in &report.gops {
        assert!(
            g.keyframe_sub_filter,
            "GOP {} keyframe body is SUB",
            g.index
        );
        assert_eq!(
            g.keyframe_flags & 0x04,
            0x04,
            "SUB_FILTER_FLAG (bit 2) set in the inner flags byte"
        );
    }
}

/// `--gops` is the quick-scan mode: a header, one aligned line per GOP, a
/// summary — on stdout, with no report file and no snapshots. Packed RGB565
/// fixtures are all raw, so every row must say so.
#[test]
fn e2e_inspect_gops_prints_a_compact_table() {
    let tmp = TestTempDir::new("inspect_gops_stdout");
    let zmbc_path = build_chunked_zmbc(tmp.path(), &[4, 4, 4]);

    let (ok, stdout, stderr) = run_inspect(&["zmbc", zmbc_path.to_str().unwrap(), "--gops"]);
    assert!(ok, "--gops should exit 0; stderr:\n{stderr}");
    assert!(
        !stderr.contains("Wrote"),
        "--gops writes no report: {stderr}"
    );
    assert!(
        !tmp.path().join("inspect_test.report.html").exists(),
        "no HTML report beside the input"
    );

    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        lines[0].contains("inspect_test.zmbc"),
        "first line names the input: {stdout}"
    );
    assert!(
        lines[1].contains("ZMBC") && lines[1].contains("16x16") && lines[1].contains("3 GOP(s)"),
        "second line is the file summary: {stdout}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.trim_start().starts_with("GOP") && l.trim_end().ends_with("body")),
        "column header present: {stdout}"
    );

    // One row per GOP, each ending in its keyframe-body label.
    let rows: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.starts_with(' ') && l.trim_start().starts_with(|c: char| c.is_ascii_digit()))
        .collect();
    assert_eq!(rows.len(), 3, "one row per GOP:\n{stdout}");
    assert!(
        rows.iter().all(|r| r.trim_end().ends_with("raw")),
        "packed RGB565 keyframes are raw: {stdout}"
    );
    assert!(
        rows[0].contains("0-3 (4)") && rows[2].contains("8-11 (4)"),
        "rows carry the frame range: {stdout}"
    );
    assert!(
        stdout.contains("3 GOP(s): 0 SUB-filtered, 3 raw"),
        "summary line counts the split: {stdout}"
    );

    // `--gops` replaces the report, so the report flags are refused with it.
    let (ok, _stdout, stderr) =
        run_inspect(&["zmbc", zmbc_path.to_str().unwrap(), "--gops", "--json"]);
    assert!(!ok, "--gops --json must be rejected");
    assert!(
        stderr.contains("cannot be used with") || stderr.contains("conflict"),
        "clap explains the conflict: {stderr}"
    );
}

/// The rows carry the keyframe storage mode, so a planar file whose trial
/// picked SUB shows it per GOP (one line each, greppable).
#[test]
fn e2e_inspect_gops_marks_sub_filtered_keyframes() {
    let tmp = TestTempDir::new("inspect_gops_stdout_sub");
    let zmbc_path = build_rgb888_zmbc(tmp.path(), &[4, 4]);

    let (ok, stdout, stderr) = run_inspect(&["zmbc", zmbc_path.to_str().unwrap(), "--gops"]);
    assert!(ok, "--gops should exit 0; stderr:\n{stderr}");
    let rows: Vec<&str> = stdout
        .lines()
        .filter(|l| l.starts_with(' ') && l.trim_start().starts_with(|c: char| c.is_ascii_digit()))
        .collect();
    assert_eq!(rows.len(), 2, "one row per GOP:\n{stdout}");
    assert!(
        rows.iter().all(|r| r.trim_end().ends_with("SUB")),
        "gradient RGB888 keyframes are stored sub-filtered: {stdout}"
    );
    assert!(
        stdout.contains("2 GOP(s): 2 SUB-filtered, 0 raw"),
        "summary counts both SUB GOPs: {stdout}"
    );
    assert!(
        stdout.contains("RGB888 16x16"),
        "rows name the GOP's pixel format: {stdout}"
    );
}

#[test]
fn e2e_inspect_zmbc_bench_runs() {
    let tmp = TestTempDir::new("inspect_zmbc_bench");
    let zmbc_path = build_chunked_zmbc(tmp.path(), &[4, 4, 4]);

    let (ok, _stdout, stderr) = run_inspect(&["zmbc", zmbc_path.to_str().unwrap(), "--bench"]);
    assert!(
        ok,
        "zmbc-inspect zmbc --bench should exit 0; stderr:\n{stderr}"
    );
}

#[test]
fn e2e_inspect_zmbc_flat_writes_html_report() {
    let tmp = TestTempDir::new("inspect_zmbc_flat");
    let zmbc_path = build_flat_zmbc(tmp.path(), &[4, 4, 4]);

    let report_path = tmp.path().join("inspect_test_flat.report.html");
    let (ok, _stdout, stderr) = run_inspect(&[
        "zmbc",
        zmbc_path.to_str().unwrap(),
        "--output",
        report_path.to_str().unwrap(),
    ]);
    assert!(
        ok,
        "zmbc-inspect zmbc should exit 0 on flat file; stderr:\n{stderr}"
    );
    assert!(
        report_path.exists(),
        "HTML report should be written for flat file"
    );

    let html = std::fs::read_to_string(&report_path).expect("read report");
    assert!(
        html.contains("ZMBC Inspection Report"),
        "report should identify itself as ZMBC\n{html}"
    );
    assert!(
        html.contains("Summary"),
        "report should have a Summary section\n{html}"
    );
    assert!(
        html.contains("Frame size over time"),
        "report should have a frame-size chart\n{html}"
    );
    assert!(
        html.contains("Frame snapshots"),
        "report should have snapshots\n{html}"
    );
}

#[test]
fn e2e_inspect_missing_file_exits_nonzero() {
    let tmp = TestTempDir::new("inspect_missing");
    let missing = tmp.path().join("not_here.zmbc");
    let (ok, _stdout, stderr) = run_inspect(&["zmbc", missing.to_str().unwrap()]);
    assert!(
        !ok,
        "zmbc-inspect zmbc on a missing file should exit non-zero"
    );
    assert!(
        stderr.contains("Error:") || stderr.contains("open"),
        "stderr should report the missing file; got:\n{stderr}"
    );
}

#[test]
fn e2e_inspect_zmbc_json_summary_and_snapshots() {
    let tmp = TestTempDir::new("inspect_zmbc_json");
    let zmbc_path = build_chunked_zmbc(tmp.path(), &[4, 4, 4]);

    let report_path = tmp.path().join("inspect_test.report.json");
    let (ok, _stdout, stderr) = run_inspect(&[
        "zmbc",
        "--json",
        zmbc_path.to_str().unwrap(),
        "--output",
        report_path.to_str().unwrap(),
    ]);
    assert!(
        ok,
        "zmbc-inspect zmbc --json should exit 0; stderr:\n{stderr}"
    );
    assert!(report_path.exists(), "JSON report should be written");

    let report = load_json_report(&report_path);
    assert_eq!(report.format, "zmbc");
    assert_eq!(report.summary.width, 16);
    assert_eq!(report.summary.height, 16);
    assert_eq!(report.summary.bpp, 16);
    assert!((report.summary.fps - 60.0).abs() < 0.01);
    assert_eq!(report.summary.frame_count, 12);
    assert!((report.summary.duration_secs - 0.2).abs() < 0.01);
    assert!(report.summary.total_compressed > 0);
    assert_eq!(report.summary.keyframe_count, 3);
    assert_eq!(report.summary.delta_count, 9);
    assert!(report.summary.compression_ratio > 0.0);

    assert_eq!(report.snapshots.len(), 12);
    for (idx, snapshot) in report.snapshots.iter().enumerate() {
        assert!(snapshot.compressed_size > 0);
        let (w, h, pixels) = decode_snapshot(&snapshot.png_base64);
        assert_eq!(w, 64, "snapshot width should be 16*4 after upscale");
        assert_eq!(h, 64, "snapshot height should be 16*4 after upscale");
        assert_eq!(pixels.len(), (64 * 64 * 4) as usize);
        if idx == 0 {
            assert_eq!(&pixels[0..4], &EXPECTED_ZMBC_FIRST_PIXEL);
        }
    }
}

#[test]
fn e2e_inspect_zmbc_json_default_output_path() {
    let tmp = TestTempDir::new("inspect_zmbc_json_default");
    let zmbc_path = build_chunked_zmbc(tmp.path(), &[4, 4, 4]);
    let stem = zmbc_path.file_stem().unwrap().to_string_lossy();
    let expected = tmp.path().join(format!("{stem}.report.json"));

    let (ok, _stdout, stderr) =
        run_inspect_in_dir(tmp.path(), &["zmbc", "--json", zmbc_path.to_str().unwrap()]);
    assert!(
        ok,
        "zmbc-inspect zmbc --json should exit 0 without --output; stderr:\n{stderr}"
    );
    assert!(
        expected.exists(),
        "default JSON report should be written at {expected:?}"
    );

    let report = load_json_report(&expected);
    assert_eq!(report.format, "zmbc");
    assert_eq!(report.summary.frame_count, 12);
}

#[test]
fn e2e_inspect_zmbc_flat_json_summary_and_snapshots() {
    let tmp = TestTempDir::new("inspect_zmbc_flat_json");
    let zmbc_path = build_flat_zmbc(tmp.path(), &[4, 4, 4]);

    let report_path = tmp.path().join("inspect_test_flat.report.json");
    let (ok, _stdout, stderr) = run_inspect(&[
        "zmbc",
        "--json",
        zmbc_path.to_str().unwrap(),
        "--output",
        report_path.to_str().unwrap(),
    ]);
    assert!(
        ok,
        "zmbc-inspect zmbc --json should exit 0 on flat file; stderr:\n{stderr}"
    );
    assert!(report_path.exists(), "JSON report should be written");

    let report = load_json_report(&report_path);
    assert_eq!(report.format, "zmbc");
    assert_eq!(report.summary.frame_count, 12);
    assert_eq!(report.summary.keyframe_count, 3);
    assert!(!report.snapshots.is_empty());
    let first = &report.snapshots[0];
    let (_w, _h, pixels) = decode_snapshot(&first.png_base64);
    assert_eq!(&pixels[0..4], &EXPECTED_ZMBC_FIRST_PIXEL);
}
