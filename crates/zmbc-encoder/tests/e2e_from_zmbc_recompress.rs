//! End-to-end regression tests for the `encode --from-zmbc` subcommand.
//!
//! These tests exercise the **binary CLI** by spawning
//! `CARGO_BIN_EXE_zmbc-encoder` with the `encode --from-zmbc` subcommand.
//! They verify:
//!
//! 1. Re-compressing a `.zmbc` from zlib → zstd produces a valid output.
//! 2. The output file has the correct compression type.
//! 3. The output file passes `verify` (bit-rot-free).
//! 4. Frame count and resolution are preserved.
//!
//! The tests build a minimal valid `.zmbc` file in-process using the
//! public `zmbc_core` API, so they do not depend on ffmpeg or
//! fixture-generation scripts.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use opus::{Channels as OpusChannels, Decoder as OpusDecoder};
use zmbc_core::{
    chunk::CHUNK_HEADER_SIZE, write_chunk, AudioCodec, CompressionType, ContainerBlock, Framerate,
    GopAudioStream, GopBlock, HeaderFlags, PixelFormat, SeekableZmbcReader, ZmbcHeader,
    ZmbzEncoder, INDEX_ENTRY_SIZE_AT_START, PAR_SQUARE, ZIDX_AT_START_COUNT_SIZE,
};

// ── Per-test-process temp dir ───────────────────────────────────────────

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

#[allow(dead_code)]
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
                "[e2e-from-zmbc] ZMBC_KEEP_TMP=1, keeping temp dir: {}",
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
                "[e2e-from-zmbc] warning: failed to clean {}: {e}",
                path.display()
            );
        }
    }
}

// ── In-process `.zmbc` builder ──────────────────────────────────────────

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

/// Build a chunked `.zmbc` file with zlib compression and the given GOP schedule.
fn build_zlib_zmbc(dir: &Path, frames_per_gop: &[usize]) -> (PathBuf, u32, u16, u16, PixelFormat) {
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
        audio_codec: zmbc_core::AudioCodec::None,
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

    let path = dir.join("source.zmbc");
    std::fs::write(&path, &buf).expect("write .zmbc");
    (path, total_frames, width, height, pixel_format)
}

/// Build a minimal FLAC audio stream from i16 LE PCM samples.
fn encode_pcm_to_flac(pcm_le: &[u8], sample_rate: u32, channels: u8) -> Vec<u8> {
    use flacenc::bitsink::ByteSink;
    use flacenc::component::BitRepr;
    use flacenc::config::Encoder;
    use flacenc::error::Verify;
    use flacenc::source::MemSource;

    let samples: Vec<i32> = pcm_le
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
        .collect();
    let source = MemSource::from_samples(&samples, channels as usize, 16, sample_rate as usize);
    let verified = Encoder::default()
        .into_verified()
        .expect("flacenc verified");
    let flac_stream =
        flacenc::encode_with_fixed_block_size(&verified, source, 1024).expect("flacenc encode");
    let mut sink = ByteSink::new();
    flac_stream.write(&mut sink).expect("flacenc ByteSink");
    sink.into_inner()
}

/// Build a chunked `.zmbc` file with zlib compression, FLAC audio,
/// and the given GOP schedule. Audio is a 440 Hz sine wave at 44.1 kHz mono.
fn build_audio_zmbc(dir: &Path, frames_per_gop: &[usize]) -> (PathBuf, u32, u16, u16) {
    const FPS: u32 = 60;
    const SR: u32 = 44100;
    const CH: u8 = 1;
    let width = 16u16;
    let height = 16u16;
    let pixel_format = PixelFormat::Rgb565;
    let compression = CompressionType::Zstd;

    let total_frames: u32 = frames_per_gop.iter().map(|&n| n as u32).sum();

    let header = ZmbcHeader {
        width,
        height,
        pixel_format,
        compression,
        audio_codec: AudioCodec::Flac,
        audio_channels: CH,
        audio_sample_rate: SR,
        framerate: Framerate { num: FPS, den: 1 },
        frame_count: total_frames,
        flags: HeaderFlags::EMPTY,
        audio_bits_per_sample: 16,
        display_aspect_ratio: PAR_SQUARE,
        gop_count: frames_per_gop.len() as u32,
    };

    // Pre-compute per-frame sample counts using R.8 floor math.
    fn cumulative_samples(frame_n: usize, fr: Framerate, sr: u32) -> usize {
        ((sr as u128 * frame_n as u128 * fr.den as u128) / fr.num as u128) as usize
    }
    let fr = Framerate { num: FPS, den: 1 };
    let samples_per_frame: Vec<usize> = (0..total_frames as usize)
        .map(|n| {
            let start = cumulative_samples(n, fr, SR);
            let end = cumulative_samples(n + 1, fr, SR);
            end - start
        })
        .collect();

    // Build all PCM samples: a 440 Hz sine wave at 44.1 kHz / 60 fps.
    let total_pcm_samples: usize = samples_per_frame.iter().sum();
    let mut all_pcm: Vec<i16> = Vec::with_capacity(total_pcm_samples);
    for i in 0..total_pcm_samples {
        let t = i as f64 / SR as f64;
        let sample = (t * 440.0 * 2.0 * std::f64::consts::PI).sin();
        all_pcm.push((sample * 8000.0) as i16);
    }

    // Split PCM into per-frame slices and encode each as FLAC.
    let mut frame_pcm_start = 0usize;
    let mut per_frame_flac: Vec<Vec<u8>> = Vec::with_capacity(total_frames as usize);
    for &n_samples in &samples_per_frame {
        if n_samples == 0 {
            per_frame_flac.push(Vec::new());
            continue;
        }
        let pcm_bytes: Vec<u8> = all_pcm[frame_pcm_start..frame_pcm_start + n_samples]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        per_frame_flac.push(encode_pcm_to_flac(&pcm_bytes, SR, CH));
        frame_pcm_start += n_samples;
    }

    let mut gop_chunks: Vec<Vec<u8>> = Vec::with_capacity(frames_per_gop.len());
    let mut gop_chunk_sizes: Vec<u32> = Vec::with_capacity(frames_per_gop.len());
    let mut gop_frame_counts: Vec<u8> = Vec::with_capacity(frames_per_gop.len());
    let mut abs_frame: usize = 0;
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

        // Build one continuous FLAC stream for all frames in this GOP.
        let gop_pcm_bytes: Vec<u8> = per_frame_flac[abs_frame..abs_frame + gop_frame_count]
            .iter()
            .flat_map(|flac_slice| {
                // Decode each per-frame FLAC back to PCM for the continuous GOP stream.
                let mut reader = claxon::FlacReader::new(flac_slice.as_slice())
                    .expect("claxon open per-frame FLAC");
                let samples: Vec<i32> = reader.samples().map(|s| s.unwrap()).collect();
                samples
                    .iter()
                    .flat_map(|s| (*s as i16).to_le_bytes())
                    .collect::<Vec<u8>>()
            })
            .collect();
        let gop_flac = encode_pcm_to_flac(&gop_pcm_bytes, SR, CH);
        let gop_audio_uncompressed = gop_pcm_bytes.len() as u32;
        // Compress the continuous FLAC stream with zstd.
        let compressed_audio =
            zstd::encode_all(gop_flac.as_slice(), 3).expect("zstd compress GOP audio");
        let gop_audio_compressed = compressed_audio.len() as u32;

        let audio_stream = GopAudioStream {
            gop_audio_compressed,
            gop_audio_uncompressed,
            gop_audio_payload: compressed_audio,
        };

        let block = GopBlock::with_audio(
            gop_frame_count as u16,
            video_stream,
            audio_stream,
            width,
            height,
            0xFF,
        );

        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).unwrap();
        gop_chunk_sizes.push((CHUNK_HEADER_SIZE + block_bytes.len()) as u32);
        gop_frame_counts.push(gop_frame_count.min(u8::MAX as usize) as u8);
        gop_chunks.push(block_bytes);

        abs_frame += gop_frame_count;
    }

    let mut buf = Vec::new();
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

    let path = dir.join("audio_source.zmbc");
    std::fs::write(&path, &buf).expect("write .zmbc");
    (path, total_frames, width, height)
}

// ── CLI runners ─────────────────────────────────────────────────────────

fn run_pack_from_zmbc(source: &Path, output: &Path, extra_args: &[&str]) -> (bool, String, String) {
    let bin = env!("CARGO_BIN_EXE_zmbc-encoder");
    let mut cmd = Command::new(bin);
    cmd.args(["encode", "--from-zmbc"]);
    cmd.arg(source);
    cmd.arg("-o").arg(output);
    for arg in extra_args {
        cmd.arg(arg);
    }
    cmd.stdin(std::process::Stdio::null());
    let result = cmd
        .output()
        .unwrap_or_else(|e| panic!("spawn zmbc-encoder encode --from-zmbc: {e}"));
    let stdout = String::from_utf8_lossy(&result.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    (result.status.success(), stdout, stderr)
}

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

fn run_verify(path: &Path) -> (bool, String, String) {
    let bin = env!("CARGO_BIN_EXE_zmbc-encoder");
    let mut cmd = Command::new(bin);
    cmd.args(["verify", "-i"]).arg(path);
    cmd.stdin(std::process::Stdio::null());
    let output = cmd
        .output()
        .unwrap_or_else(|e| panic!("spawn zmbc-encoder verify: {e}"));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.success(), stdout, stderr)
}

// ── Tests ───────────────────────────────────────────────────────────────

#[test]
fn e2e_from_zmbc_recompress_zlib_to_zstd() {
    let tmp = TestTempDir::new("from_zmbc_zlib_to_zstd");
    let (source, _total_frames, _width, _height, _pf) = build_zlib_zmbc(tmp.path(), &[4, 4, 4]);

    let output = tmp.path().join("recompressed.zmbc");
    let (ok, _stdout, stderr) = run_pack_from_zmbc(&source, &output, &["--mode", "zstd"]);
    assert!(
        ok,
        "encode --from-zmbc --mode zstd should exit 0; stderr:\n{stderr}"
    );

    // Verify output exists and is non-empty.
    assert!(
        output.exists(),
        "output .zmbc file should exist: {}",
        output.display()
    );
    let meta = std::fs::metadata(&output).expect("read output metadata");
    assert!(meta.len() > 0, "output .zmbc should be non-empty");
}

#[test]
fn e2e_from_zmbc_output_has_correct_compression_and_frame_count() {
    let tmp = TestTempDir::new("from_zmbc_verify_info");
    let (source, total_frames, width, height, _pf) = build_zlib_zmbc(tmp.path(), &[5, 5]);

    let output = tmp.path().join("recompressed.zmbc");
    let (ok, _stdout, stderr) = run_pack_from_zmbc(&source, &output, &["--mode", "zstd"]);
    assert!(ok, "encode --from-zmbc should exit 0; stderr:\n{stderr}");

    // Check the output with `info`.
    let (info_ok, info_stdout, info_stderr) = run_info(&output, &[]);
    assert!(
        info_ok,
        "info -i on recompressed .zmbc should exit 0; stderr:\n{info_stderr}"
    );

    // Compression should be Zstd (not Zlib).
    assert!(
        info_stdout.contains("Zstd"),
        "recompressed output should use Zstd compression\n{info_stdout}"
    );
    assert!(
        !info_stdout.contains("Zlib"),
        "recompressed output should NOT use Zlib compression\n{info_stdout}"
    );

    // Resolution should be preserved.
    assert!(
        info_stdout.contains(&format!("{}x{}", width, height)),
        "recompressed output should preserve resolution {}x{}\n{info_stdout}",
        width,
        height
    );

    // Frame count should be preserved.
    assert!(
        info_stdout.contains(&total_frames.to_string()),
        "recompressed output should preserve frame count {total_frames}\n{info_stdout}"
    );
}

#[test]
fn e2e_from_zmbc_output_passes_verify() {
    let tmp = TestTempDir::new("from_zmbc_verify");
    let (source, _total_frames, _width, _height, _pf) = build_zlib_zmbc(tmp.path(), &[3, 3, 3, 3]);

    let output = tmp.path().join("recompressed.zmbc");
    let (ok, _stdout, stderr) = run_pack_from_zmbc(
        &source,
        &output,
        &["--mode", "zstd", "--keyframe-interval", "4"],
    );
    assert!(ok, "encode --from-zmbc should exit 0; stderr:\n{stderr}");

    // Verify the recompressed file is bit-rot-free.
    let (verify_ok, verify_stdout, verify_stderr) = run_verify(&output);
    assert!(
        verify_ok,
        "verify -i on recompressed .zmbc should exit 0; stderr:\n{verify_stderr}"
    );
    assert!(
        verify_stdout.contains("bit-rot-free"),
        "verify should confirm file is clean\n{verify_stdout}"
    );

    // All 4 GOPs should pass.
    assert!(
        verify_stdout.contains("4/4 chunks clean"),
        "verify should report 4/4 clean chunks\n{verify_stdout}"
    );
}

#[test]
fn e2e_from_zmbc_preserves_keyframe_interval() {
    let tmp = TestTempDir::new("from_zmbc_kf");
    // Build 3 GOPs with the last having fewer frames.
    let (source, total_frames, _width, _height, _pf) = build_zlib_zmbc(tmp.path(), &[3, 3, 2]);

    let output = tmp.path().join("kf_test.zmbc");
    // Use a small keyframe interval so every frame is a keyframe.
    let (ok, _stdout, stderr) = run_pack_from_zmbc(
        &source,
        &output,
        &["--mode", "zstd", "--keyframe-interval", "1"],
    );
    assert!(
        ok,
        "encode --from-zmbc --keyframe-interval 1 should exit 0; stderr:\n{stderr}"
    );

    // Verify frame count.
    let (info_ok, info_stdout, info_stderr) = run_info(&output, &[]);
    assert!(info_ok, "info -i should exit 0; stderr:\n{info_stderr}");
    assert!(
        info_stdout.contains(&total_frames.to_string()),
        "output should preserve frame count {total_frames}\n{info_stdout}"
    );
}

#[test]
fn e2e_from_zmbc_missing_source_exits_nonzero() {
    let tmp = TestTempDir::new("from_zmbc_missing");
    let missing = tmp.path().join("nonexistent.zmbc");
    let output = tmp.path().join("out.zmbc");
    let (ok, _stdout, stderr) = run_pack_from_zmbc(&missing, &output, &["--mode", "zstd"]);
    assert!(
        !ok,
        "encode --from-zmbc on missing file should exit non-zero"
    );
    assert!(
        stderr.contains("cannot open") || stderr.contains("Error:"),
        "stderr should report the missing file; got:\n{stderr}"
    );
}

#[test]
fn e2e_from_zmbc_recompress_flac_to_opus_with_bitrate() {
    let tmp = TestTempDir::new("from_zmbc_flac_to_opus");
    let (source, total_frames, _width, _height) = build_audio_zmbc(tmp.path(), &[4]);

    // Re-encode with Opus at 96 kbps.
    let output = tmp.path().join("recompressed_opus.zmbc");
    let (ok, _stdout, stderr) = run_pack_from_zmbc(
        &source,
        &output,
        &[
            "--mode",
            "zstd",
            "--audio-codec",
            "opus",
            "--opus-bitrate",
            "96",
        ],
    );
    assert!(
        ok,
        "encode --from-zmbc --audio-codec opus --opus-bitrate 96 should exit 0; stderr:\n{stderr}"
    );

    // Verify output exists and is non-empty.
    assert!(
        output.exists(),
        "output .zmbc should exist: {}",
        output.display()
    );
    let meta = std::fs::metadata(&output).expect("read output metadata");
    assert!(meta.len() > 0, "output .zmbc should be non-empty");

    // Info should show Opus audio codec.
    let (info_ok, info_stdout, info_stderr) = run_info(&output, &[]);
    assert!(info_ok, "info -i should exit 0; stderr:\n{info_stderr}");
    assert!(
        info_stdout.contains("Opus"),
        "output should use Opus audio codec\n{info_stdout}"
    );

    // Frame count should be preserved.
    assert!(
        info_stdout.contains(&total_frames.to_string()),
        "output should preserve frame count {total_frames}\n{info_stdout}"
    );

    // Verify the recompressed file passes integrity check.
    let (verify_ok, verify_stdout, verify_stderr) = run_verify(&output);
    assert!(
        verify_ok,
        "verify -i should exit 0; stderr:\n{verify_stderr}"
    );
    assert!(
        verify_stdout.contains("bit-rot-free"),
        "verify should confirm file is clean\n{verify_stdout}"
    );
}

/// Decode every Opus GOP in `path` into interleaved i16 PCM, one `Vec` per
/// GOP. Written independently of the shipping decoders on purpose — an oracle
/// that shares their code cannot disagree with them.
///
/// §6.35 fixed-packet layout: concatenate every packet's output through one
/// decoder, drop `pre_skip` **once** from the stream head (Opus is
/// stream-delayed), then truncate to the table's `gop_audio_samples`.
fn decode_opus_gops(path: &Path, channels: u8) -> Vec<Vec<i16>> {
    const DECODE_RATE: u32 = 48_000;
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let mut reader = SeekableZmbcReader::new(Cursor::new(bytes))
        .unwrap_or_else(|e| panic!("invalid .zmbc {}: {e}", path.display()));
    let header = reader.header().clone();
    let ch_cfg = match channels {
        1 => OpusChannels::Mono,
        2 => OpusChannels::Stereo,
        other => panic!("unsupported channel count {other}"),
    };
    let chan = channels as usize;

    let mut gops: Vec<Vec<i16>> = Vec::new();
    while let Some(block) = reader.next_frame().expect("next_frame") {
        let ContainerBlock::Gop(g) = block;
        if g.audio.gop_audio_payload.is_empty() {
            continue;
        }
        let cap = if g.audio.gop_audio_uncompressed > 0 {
            g.audio.gop_audio_uncompressed as usize
        } else {
            header.max_audio_payload_bytes()
        };
        let payload = zmbc_core::decompress_audio(
            &g.audio.gop_audio_payload,
            header.compression,
            header.flags.has_audio_payload_raw(),
            cap,
        )
        .unwrap_or_else(|e| panic!("decompress GOP audio: {e}"));
        let table = g
            .opus_packets
            .as_ref()
            .expect("Opus GOP must carry its §6.35 packet table");

        let mut dec = OpusDecoder::new(DECODE_RATE, ch_cfg).expect("opus decoder init");
        // Maximum Opus frame is 120 ms.
        let mut scratch = vec![0i16; (DECODE_RATE as usize) * 120 / 1000 * chan];
        let mut stream: Vec<i16> = Vec::new();
        let mut pos = 0usize;
        for (i, &len) in table.packet_lens.iter().enumerate() {
            let end = pos + len as usize;
            assert!(
                end <= payload.len(),
                "packet {i} overruns payload ({end} > {})",
                payload.len()
            );
            let n = dec
                .decode(&payload[pos..end], &mut scratch, false)
                .unwrap_or_else(|e| panic!("opus decode packet {i}: {e}"));
            pos = end;
            stream.extend_from_slice(&scratch[..n * chan]);
        }
        assert_eq!(pos, payload.len(), "under-read of the GOP payload");
        let drop = (table.pre_skip as usize * chan).min(stream.len());
        stream.drain(..drop);
        stream.resize(table.gop_audio_samples as usize * chan, 0);
        gops.push(stream);
    }
    gops
}

/// RMS of interleaved PCM. Returns 0.0 for an empty slice.
fn rms_i16(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt()
}

/// regression: a non-48 kHz source re-encoded to Opus must be
/// **resampled**, not relabelled.
///
/// `build_audio_zmbc` writes a 440 Hz sine at 44.1 kHz, 60 fps, mono. With
/// `--keyframe-interval 4` each output GOP holds 4 frames, so it carries
/// 44100·4/60 = 2940 source samples and owns a 48000·4/60 = 3200-sample slot
/// on the player's timeline (R.8). Resampled, those 2940 samples fill the slot
/// exactly. Handed to the 48 kHz Opus encoder unresampled they cover only 2940
/// of the 3200 and `encode_gop_opus_raw` silence-pads the remaining 260 — 8.1%
/// of every GOP, which is both the audible periodic gap and the ~8.8% speed-up.
///
/// The sample-count assertion alone cannot catch this (the silence pad keeps
/// the slot full, which is why `verify` stayed green); the tail energy is what
/// separates the two.
#[test]
fn e2e_from_zmbc_opus_resamples_non_48k_source() {
    const GOP_FRAMES: usize = 4;
    const SLOT_SAMPLES: usize = 3200; // 48000 · 4/60
    const SOURCE_SAMPLES: usize = 2940; // 44100 · 4/60

    let tmp = TestTempDir::new("from_zmbc_opus_resample");
    let (source, _total_frames, _width, _height) =
        build_audio_zmbc(tmp.path(), &[GOP_FRAMES, GOP_FRAMES]);

    let output = tmp.path().join("resampled_opus.zmbc");
    let (ok, _stdout, stderr) = run_pack_from_zmbc(
        &source,
        &output,
        &[
            "--mode",
            "zstd",
            "--audio-codec",
            "opus",
            "--opus-bitrate",
            "128",
            "--keyframe-interval",
            "4",
        ],
    );
    assert!(
        ok,
        "encode --from-zmbc --audio-codec opus should exit 0; stderr:\n{stderr}"
    );

    // The stored Opus stream is always 48 kHz whatever the source rate — the
    // header field and the encode-path source rate are different quantities.
    let bytes = std::fs::read(&output).expect("read output");
    let reader = SeekableZmbcReader::new(Cursor::new(bytes)).expect("open output");
    assert_eq!(
        reader.header().audio_sample_rate,
        48_000,
        "Opus header must record the canonical 48 kHz stream rate"
    );

    let gops = decode_opus_gops(&output, 1);
    assert_eq!(
        gops.len(),
        2,
        "--keyframe-interval 4 over 8 frames should produce 2 GOPs"
    );

    for (i, pcm) in gops.iter().enumerate() {
        assert_eq!(
            pcm.len(),
            SLOT_SAMPLES,
            "GOP {i}: must fill its R.8 timeline slot"
        );
        let overall = rms_i16(pcm);
        assert!(
            overall > 1000.0,
            "GOP {i}: decoded audio is silent (rms {overall:.0}) — the fixture tone is missing"
        );
        // The last 5 ms. Unresampled this window sits entirely inside the
        // 260-sample silence pad (3200 − 240 = 2960 > 2940); resampled it is
        // still the sine.
        let tail = &pcm[SLOT_SAMPLES - 240..];
        let tail_rms = rms_i16(tail);
        assert!(
            tail_rms > overall * 0.4,
            "GOP {i}: the last 5 ms is near-silent (rms {tail_rms:.0} vs {overall:.0} over the \
             whole GOP) — the {SOURCE_SAMPLES}-sample 44.1 kHz source was stored as if it were \
             already 48 kHz and silence-padded to {SLOT_SAMPLES}"
        );
    }
}

#[test]
fn e2e_from_zmbc_recompress_flac_to_opus_uses_bitrate_flag() {
    // Verify that different --opus-bitrate values produce different
    // file sizes (the bitrate flag actually affects encoding).
    let tmp = TestTempDir::new("from_zmbc_opus_bitrate");
    let (source, _total_frames, _width, _height) = build_audio_zmbc(tmp.path(), &[4]);

    // Encode at low bitrate.
    let low = tmp.path().join("low.zmbc");
    let (ok_low, _, _) = run_pack_from_zmbc(
        &source,
        &low,
        &[
            "--mode",
            "zstd",
            "--audio-codec",
            "opus",
            "--opus-bitrate",
            "6",
        ],
    );
    assert!(ok_low, "--opus-bitrate 6 should succeed");

    // Encode at high bitrate.
    let high = tmp.path().join("high.zmbc");
    let (ok_high, _, _) = run_pack_from_zmbc(
        &source,
        &high,
        &[
            "--mode",
            "zstd",
            "--audio-codec",
            "opus",
            "--opus-bitrate",
            "256",
        ],
    );
    assert!(ok_high, "--opus-bitrate 256 should succeed");

    // High bitrate should produce a larger file.
    let low_size = std::fs::metadata(&low).expect("read low metadata").len();
    let high_size = std::fs::metadata(&high).expect("read high metadata").len();
    assert!(
        high_size > low_size,
        "high bitrate file ({} B) should be larger than low bitrate file ({} B)",
        high_size,
        low_size
    );

    // Both should pass verify.
    let (vok_low, vout_low, _) = run_verify(&low);
    assert!(vok_low, "low bitrate verify: {vout_low}");
    let (vok_high, vout_high, _) = run_verify(&high);
    assert!(vok_high, "high bitrate verify: {vout_high}");
}

#[test]
fn e2e_from_zmbc_output_accepts_directory() {
    let tmp = TestTempDir::new("from_zmbc_output_dir");
    let (source, total_frames, _width, _height, _pf) = build_zlib_zmbc(tmp.path(), &[4, 4]);

    // `-o <dir>/` (trailing slash) selects folder mode: the directory is
    // auto-created and the output file is `<dir>/<source-stem>.zmbc`.
    let out_dir = tmp.path().join("encoded");
    let out_dir_slash = format!("{}/", out_dir.display());
    let (ok, _stdout, stderr) =
        run_pack_from_zmbc(&source, Path::new(&out_dir_slash), &["--mode", "zstd"]);
    assert!(
        ok,
        "encode --from-zmbc -o <dir>/ should exit 0; stderr:\n{stderr}"
    );

    // The output file is derived from the source stem.
    let expected = out_dir.join("source.zmbc");
    assert!(
        expected.exists(),
        "folder output should be derived from the input stem: {}",
        expected.display()
    );

    // The derived output is a valid re-encode: frame count is preserved.
    let (info_ok, info_stdout, info_stderr) = run_info(&expected, &[]);
    assert!(info_ok, "info -i should exit 0; stderr:\n{info_stderr}");
    assert!(
        info_stdout.contains(&total_frames.to_string()),
        "output should preserve frame count {total_frames}\n{info_stdout}"
    );

    // And it passes integrity verification.
    let (verify_ok, verify_stdout, verify_stderr) = run_verify(&expected);
    assert!(
        verify_ok,
        "verify -i should exit 0; stderr:\n{verify_stderr}"
    );
    assert!(
        verify_stdout.contains("bit-rot-free"),
        "verify should confirm file is clean\n{verify_stdout}"
    );
}
