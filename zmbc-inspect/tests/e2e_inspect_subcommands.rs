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
    GopBlock, HeaderFlags, IndexEntry, PixelFormat, Trailer, ZmbcHeader, ZmbzEncoder, PAR_SQUARE,
    ZIDX_SENTINEL,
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

fn build_chunked_zmbc(dir: &Path, frames_per_gop: &[usize]) -> PathBuf {
    let width = 16u16;
    let height = 16u16;
    let pixel_format = PixelFormat::Rgb565;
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
        flags: HeaderFlags::FOOTER_PRESENT,
        audio_bits_per_sample: 0,
        display_aspect_ratio: PAR_SQUARE,
    };

    let mut buf = Vec::new();
    let mut header_bytes = Vec::new();
    header.write(&mut header_bytes).unwrap();
    write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();

    let mut gop_chunk_sizes: Vec<u32> = Vec::with_capacity(frames_per_gop.len());
    for (gop_idx, &gop_frame_count) in frames_per_gop.iter().enumerate() {
        let gop_id = (gop_idx + 1) as u8;
        let mut frame_refs: Vec<Vec<u8>> = Vec::with_capacity(gop_frame_count);
        for frame_idx in 0..gop_frame_count {
            frame_refs.push(rgb565_frame(frame_idx as u8, gop_id));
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

        write_chunk(&mut buf, b"GOP\0", &block_bytes).unwrap();
        gop_chunk_sizes.push((CHUNK_HEADER_SIZE + block_bytes.len()) as u32);
    }

    let mut zidx_content = Vec::new();
    for size in &gop_chunk_sizes {
        zidx_content.extend_from_slice(&size.to_le_bytes());
    }
    zidx_content.extend_from_slice(&ZIDX_SENTINEL);
    write_chunk(&mut buf, b"ZIDX", &zidx_content).unwrap();

    let path = dir.join("inspect_test.zmbc");
    std::fs::write(&path, &buf).expect("write .zmbc");
    path
}

/// Build a legacy flat-format `.zmbc` (pre-) with the same GOP
/// payload layout but no fourcc-chunked envelope.
fn build_flat_zmbc(dir: &Path, frames_per_gop: &[usize]) -> PathBuf {
    let width = 16u16;
    let height = 16u16;
    let pixel_format = PixelFormat::Rgb565;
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
        flags: HeaderFlags::FOOTER_PRESENT,
        audio_bits_per_sample: 0,
        display_aspect_ratio: PAR_SQUARE,
    };

    let mut buf = Vec::new();
    header.write(&mut buf).unwrap();

    let mut gop_sizes: Vec<u32> = Vec::with_capacity(frames_per_gop.len());
    for (gop_idx, &gop_frame_count) in frames_per_gop.iter().enumerate() {
        let gop_id = (gop_idx + 1) as u8;
        let mut frame_refs: Vec<Vec<u8>> = Vec::with_capacity(gop_frame_count);
        for frame_idx in 0..gop_frame_count {
            frame_refs.push(rgb565_frame(frame_idx as u8, gop_id));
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
        gop_sizes.push(block_bytes.len() as u32);
        buf.extend_from_slice(&block_bytes);
    }

    let index_start = buf.len() as u64;
    for size in &gop_sizes {
        IndexEntry {
            keyframe_block_size: *size,
        }
        .write(&mut buf)
        .unwrap();
    }
    Trailer::new(index_start, 0).write(&mut buf).unwrap();

    let path = dir.join("inspect_test_flat.zmbc");
    std::fs::write(&path, &buf).expect("write flat .zmbc");
    path
}

// ── JSON report helpers ───────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct JsonReport {
    format: String,
    summary: JsonSummary,
    snapshots: Vec<JsonSnapshot>,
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
        html.contains("Frame size over time"),
        "report should have a frame-size chart\n{html}"
    );
    assert!(
        html.contains("Frame snapshots"),
        "report should have snapshots\n{html}"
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
fn e2e_inspect_zmbc_legacy_flat_writes_html_report() {
    let tmp = TestTempDir::new("inspect_zmbc_legacy_flat");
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
        "zmbc-inspect zmbc should exit 0 on legacy flat file; stderr:\n{stderr}"
    );
    assert!(
        report_path.exists(),
        "HTML report should be written for legacy flat file"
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
fn e2e_inspect_zmbc_legacy_flat_json_summary_and_snapshots() {
    let tmp = TestTempDir::new("inspect_zmbc_legacy_flat_json");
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
        "zmbc-inspect zmbc --json should exit 0 on legacy flat file; stderr:\n{stderr}"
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
