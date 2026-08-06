//! End-to-end tests for the `zmbc-player` headless smoke backdoor.
//!
//! These tests build tiny `.zmbc` files on the fly, invoke the release
//! binary via `CARGO_BIN_EXE_zmbc-player`, and assert that the
//! `ZMBC_PLAYER_HEADLESS_FRAMES` env var path decodes the expected
//! number of frames without opening a window.

use std::process::Command;
use tempfile::NamedTempFile;

use zmbc_core::{
    chunk::{write_chunk, CHUNK_HEADER_SIZE},
    AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock, GopVideoStream, HeaderFlags,
    PixelFormat, ZmbcHeader, ZmbzEncoder,
};

/// Encode a synthetic GOP of `k` frames at `w×h` in RGB565 / zlib.
fn encode_gop(k: u16, w: u16, h: u16) -> GopBlock {
    let n = (w as u32 * h as u32) as usize;
    let mut frames = Vec::with_capacity(k as usize);
    for i in 0..k {
        let frame: Vec<u8> = (0..n)
            .flat_map(|px| {
                let v = ((px + i as usize) & 0xFF) as u16;
                let px_val: u16 = ((v & 0x1F) << 11) | ((v & 0x3F) << 5) | (v & 0x1F);
                px_val.to_le_bytes()
            })
            .collect();
        frames.push(frame);
    }
    let refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
    let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
    let video: GopVideoStream = enc.encode_gop_atomic_video(&refs, None).unwrap();
    GopBlock::with_audio(k, video, GopAudioStream::default(), w, h, 0xFF)
}

/// Write a minimal chunked `.zmbc` file containing the provided GOPs.
fn write_test_zmbc(path: &std::path::Path, width: u16, height: u16, gops: &[GopBlock]) {
    let total_frames: u32 = gops.iter().map(|g| g.frame_count as u32).sum();
    let header = ZmbcHeader {
        width,
        height,
        pixel_format: PixelFormat::Rgb565,
        compression: CompressionType::Zlib,
        audio_codec: AudioCodec::None,
        audio_channels: 0,
        audio_sample_rate: 0,
        framerate: Framerate { num: 60, den: 1 },
        frame_count: total_frames,
        flags: HeaderFlags::EMPTY,
        audio_bits_per_sample: 0,
        display_aspect_ratio: 0x00,
        gop_count: gops.len() as u32,
    };

    let mut buf = Vec::new();

    // ZMBC chunk: the chunk content is the 36-byte header minus the
    // 4-byte magic (the reader prepends the magic itself).
    let mut full_header = Vec::new();
    header.write(&mut full_header).unwrap();
    write_chunk(&mut buf, b"ZMBC", &full_header[4..]).unwrap();

    // GOP chunks.
    let mut gop_bytes = Vec::with_capacity(gops.len());
    for g in gops {
        let mut gb = Vec::new();
        g.write(&mut gb).unwrap();
        gop_bytes.push(gb);
    }

    // §E.7 at-start ZIDX: u32 count + 5-byte entries, no sentinel.
    let mut index_content = Vec::new();
    index_content.extend_from_slice(&(gops.len() as u32).to_le_bytes());
    for (gb, g) in gop_bytes.iter().zip(gops.iter()) {
        let size = (CHUNK_HEADER_SIZE + gb.len()) as u32;
        index_content.extend_from_slice(&size.to_le_bytes());
        index_content.push(g.frame_count.min(u8::MAX as u16) as u8);
    }
    write_chunk(&mut buf, b"ZIDX", &index_content).unwrap();

    for gb in &gop_bytes {
        write_chunk(&mut buf, b"GOP\0", gb).unwrap();
    }

    std::fs::write(path, &buf).unwrap();
}

fn run_smoke(input: &std::path::Path, frames: &str) -> (std::process::Output, String) {
    let bin = env!("CARGO_BIN_EXE_zmbc-player");
    let output = Command::new(bin)
        .arg(input)
        .env("ZMBC_PLAYER_HEADLESS_FRAMES", frames)
        .output()
        .expect("failed to run zmbc-player");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    (output, stdout)
}

#[test]
fn headless_smoke_decodes_all_frames_when_n_is_zero() {
    let file = NamedTempFile::new().unwrap();
    let gops = vec![encode_gop(3, 8, 8), encode_gop(4, 8, 8)];
    write_test_zmbc(file.path(), 8, 8, &gops);

    let (output, stdout) = run_smoke(file.path(), "0");
    assert!(output.status.success(), "smoke should exit 0: {stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("decoded 7/7 frames OK"),
        "unexpected summary: {stderr}"
    );
}

#[test]
fn headless_smoke_decodes_requested_n_frames() {
    let file = NamedTempFile::new().unwrap();
    let gops = vec![encode_gop(3, 8, 8), encode_gop(4, 8, 8)];
    write_test_zmbc(file.path(), 8, 8, &gops);

    let (output, _stdout) = run_smoke(file.path(), "5");
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("decoded 5/7 frames OK"));
}

#[test]
fn headless_smoke_handles_multi_resolution_file() {
    let file = NamedTempFile::new().unwrap();
    let gops = vec![encode_gop(2, 8, 8), encode_gop(3, 16, 16)];
    write_test_zmbc(file.path(), 16, 16, &gops);

    let (output, _stdout) = run_smoke(file.path(), "0");
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("decoded 5/5 frames OK"));
}

#[test]
fn headless_smoke_fails_on_missing_file() {
    let missing = std::path::PathBuf::from("/nonexistent/path/file.zmbc");
    let (output, _stdout) = run_smoke(&missing, "0");
    assert!(
        !output.status.success(),
        "expected failure for missing file"
    );
}
