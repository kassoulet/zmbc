//! End-to-end regression tests for the `zmbc-encoder info` subcommand.
//!
//! These tests exercise the **binary CLI** (not just the library) by
//! spawning `CARGO_BIN_EXE_zmbc-encoder` with the `info` subcommand.
//! They lock down:
//!
//! 1. `info -i <file>` prints the expected header legend (magic, version,
//!    resolution, pixel format, framerate, compression, audio, flags,
//!    frame count, frames seen).
//! 2. `info -i <file> --footer-details` prints the parsed footer index
//!    (ZIDX chunk offset, total indexed entries, file size, stream CRC,
//!    keyframe indices, GOP offsets).
//! 3. The `-n` / `--select` options limit the number of displayed GOP
//!    entries.
//!
//! The tests build a minimal valid `.zmbc` file in-process using the
//! public `zmbc_core` API, so they do not depend on ffmpeg or the
//! fixture-generation scripts.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use zmbc_core::{
    chunk::CHUNK_HEADER_SIZE, write_chunk, AudioCodec, CompressionType, Framerate, GopAudioStream,
    GopBlock, HeaderFlags, PixelFormat, ZmbcHeader, ZmbzEncoder, INDEX_ENTRY_SIZE_AT_START,
    PAR_SQUARE, ZIDX_AT_START_COUNT_SIZE,
};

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
                "[e2e-info] ZMBC_KEEP_TMP=1, keeping temp dir: {}",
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
                "[e2e-info] warning: failed to clean {}: {e}",
                path.display()
            );
        }
    }
}

// ── Minimal in-process `.zmbc` builder ────────────────────────────────────

/// Build a deterministic RGB565 framebuffer for a 16×16 frame.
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

/// Build a chunked `.zmbc` file with the given GOP schedule.
///
/// `frames_per_gop[i]` is the number of frames in GOP `i`.
/// Returns the path to the written file and the expected total frame count.
fn build_chunked_zmbc(dir: &Path, frames_per_gop: &[usize]) -> (PathBuf, u32) {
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
        gop_chunk_sizes.push((CHUNK_HEADER_SIZE + block_bytes.len()) as u32);
        gop_frame_counts.push(gop_frame_count.min(u8::MAX as usize) as u8);
        gop_chunks.push(block_bytes);
    }

    let mut buf = Vec::new();

    // ZMBC chunk: header content is the 36-byte header minus the 4-byte magic.
    let mut header_bytes = Vec::new();
    header.write(&mut header_bytes).unwrap();
    write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();

    // §E.7 at-start ZIDX: u32 count + 5-byte entries, no sentinel.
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

    let path = dir.join("info_test.zmbc");
    std::fs::write(&path, &buf).expect("write .zmbc");
    (path, total_frames)
}

// ── CLI runner ────────────────────────────────────────────────────────────

fn run_info(path: &Path, extra_args: &[&str]) -> (bool, String, String) {
    let bin = env!("CARGO_BIN_EXE_zmbc-encoder");
    let mut cmd = Command::new(bin);
    cmd.args(["info", "-i"]).arg(path);
    for arg in extra_args {
        cmd.arg(arg);
    }
    cmd.stdin(std::process::Stdio::null());
    let output = cmd
        .output()
        .unwrap_or_else(|e| panic!("spawn zmbc-encoder info: {e}"));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.success(), stdout, stderr)
}

// ── Tests ────────────────────────────────────────────────────────────────

#[test]
fn e2e_info_basic_shows_header_legend() {
    let tmp = TestTempDir::new("info_basic");
    let (path, total_frames) = build_chunked_zmbc(tmp.path(), &[4, 4, 4]);

    let (ok, stdout, stderr) = run_info(&path, &[]);
    assert!(ok, "info -i should exit 0; stderr:\n{stderr}");

    // Header legend fields.
    assert!(
        stdout.contains("Magic:"),
        "stdout should mention Magic\n{stdout}"
    );
    assert!(
        stdout.contains("Version:"),
        "stdout should mention Version\n{stdout}"
    );
    assert!(
        stdout.contains("Resolution:"),
        "stdout should mention Resolution\n{stdout}"
    );
    assert!(
        stdout.contains("16x16"),
        "stdout should contain the 16x16 resolution\n{stdout}"
    );
    assert!(
        stdout.contains("Pixel Format:"),
        "stdout should mention Pixel Format\n{stdout}"
    );
    assert!(
        stdout.contains("RGB565"),
        "stdout should name RGB565\n{stdout}"
    );
    assert!(
        stdout.contains("Framerate:"),
        "stdout should mention Framerate\n{stdout}"
    );
    assert!(
        stdout.contains("60/1"),
        "stdout should contain the exact rational framerate\n{stdout}"
    );
    assert!(
        stdout.contains("Compression:"),
        "stdout should mention Compression\n{stdout}"
    );
    assert!(
        stdout.contains("Zlib"),
        "stdout should name Zlib compression\n{stdout}"
    );
    assert!(
        stdout.contains("Audio:"),
        "stdout should mention Audio\n{stdout}"
    );
    assert!(
        stdout.contains("None"),
        "stdout should say audio is None\n{stdout}"
    );
    assert!(
        stdout.contains("Flags:"),
        "stdout should mention Flags\n{stdout}"
    );
    assert!(
        stdout.contains("Frame Count:"),
        "stdout should mention Frame Count\n{stdout}"
    );
    assert!(
        stdout.contains(&total_frames.to_string()),
        "stdout should contain the total frame count {total_frames}\n{stdout}"
    );
    assert!(
        stdout.contains("Frames seen:"),
        "stdout should mention Frames seen\n{stdout}"
    );
}

#[test]
fn e2e_info_footer_details_shows_index() {
    let tmp = TestTempDir::new("info_footer");
    let (path, _total_frames) = build_chunked_zmbc(tmp.path(), &[4, 4, 4]);

    let (ok, stdout, stderr) = run_info(&path, &["--footer-details"]);
    assert!(
        ok,
        "info -i --footer-details should exit 0; stderr:\n{stderr}"
    );

    // Footer banner and high-level fields.
    assert!(
        stdout.contains("=== FOOTER INDEX ==="),
        "stdout should open footer section\n{stdout}"
    );
    assert!(
        stdout.contains("ZIDX chunk offset:"),
        "stdout should mention ZIDX chunk offset\n{stdout}"
    );
    assert!(
        stdout.contains("Total Indexed:"),
        "stdout should mention Total Indexed\n{stdout}"
    );
    assert!(
        stdout.contains("3 entries"),
        "stdout should report 3 indexed GOPs\n{stdout}"
    );
    assert!(
        stdout.contains("File Size:"),
        "stdout should mention File Size\n{stdout}"
    );
    assert!(
        stdout.contains("Stream CRC-32C:"),
        "stdout should mention Stream CRC-32C\n{stdout}"
    );
    assert!(
        stdout.contains("Keyframe Indices:"),
        "stdout should mention Keyframe Indices\n{stdout}"
    );
    assert!(
        stdout.contains("GOP Offsets"),
        "stdout should list GOP Offsets\n{stdout}"
    );
    // Each of the 3 GOPs should have an offset line.
    for i in 0..3 {
        assert!(
            stdout.contains(&format!("#{i}")),
            "stdout should contain GOP entry #{i}\n{stdout}"
        );
    }
    assert!(
        stdout.contains("=== END ==="),
        "stdout should close footer section\n{stdout}"
    );
}

#[test]
fn e2e_info_footer_details_select_largest_limits_displayed_entries() {
    let tmp = TestTempDir::new("info_select");
    // Use 5 GOPs of varying sizes by giving each GOP a different
    // number of frames (and therefore different compressed size).
    let (path, _total_frames) = build_chunked_zmbc(tmp.path(), &[2, 3, 4, 2, 3]);

    let (ok, stdout, stderr) = run_info(
        &path,
        &["--footer-details", "-n", "2", "--select", "largest"],
    );
    assert!(
        ok,
        "info -i --footer-details -n 2 --select largest should exit 0; stderr:\n{stderr}"
    );

    // The summary line should say "showing 2 of 5".
    assert!(
        stdout.contains("showing 2 of 5"),
        "stdout should report showing 2 of 5 GOP entries\n{stdout}"
    );
    // Exactly two GOP offset lines should appear. We do not hard-code
    // which GOPs are largest because the compressed sizes depend on the
    // encoder; we only need to confirm the limit is respected.
    let offset_lines: Vec<&str> = stdout
        .lines()
        .filter(|l| l.trim().starts_with("#") && l.contains("@"))
        .collect();
    assert_eq!(
        offset_lines.len(),
        2,
        "should display exactly 2 GOP offset lines\n{stdout}"
    );
}

#[test]
fn e2e_info_missing_file_exits_nonzero() {
    let tmp = TestTempDir::new("info_missing");
    // Build a path inside the temp dir that does not exist.
    let missing = tmp.path().join("definitely_not_there.zmbc");
    let (ok, _stdout, stderr) = run_info(&missing, &[]);
    assert!(!ok, "info -i on a missing file should exit non-zero");
    assert!(
        stderr.contains("cannot open") || stderr.contains("Error:"),
        "stderr should report the missing file; got:\n{stderr}"
    );
}
