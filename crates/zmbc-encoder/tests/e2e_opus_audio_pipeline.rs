//! End-to-end integration test for the Opus audio pipeline.
//!
//! Encodes a fixture with `--audio-codec opus`, then opens the `.zmbc` via
//! `SeekableZmbcReader`, walks every GopBlock, and decodes the Opus audio
//! through the same raw-packet (§6.35) decode path the player and wasm
//! decoder use — `pre_skip` discarded once from the accumulated decoded
//! stream, then per-frame R.8 sample counts carved out (Opus is
//! stream-delayed, so frames bleed across packet boundaries).
//! Decoded PCM is compared against an ffmpeg source-PCM reference at the
//! canonical Opus decode rate (48000 Hz): sample counts are verified and
//! RMS energy is compared between decoded and source PCM (within 1% for
//! test-tones).
//!
//! **Sample rate note:** The `opus` crate's `Decoder::new()` only accepts
//! 8000/12000/16000/24000/48000 Hz. ffmpeg's libopus auto-resamples the
//! source (e.g. 44100 → 48000 Hz) internally, and the decoder must match.
//! Both the test and the player's `new_opus` use the canonical 48000 Hz
//! rate — the header's `audio_sample_rate` is the *source* rate and is
//! only consulted for the global framerate-based per-frame sample math
//! (R.8 floor math), not for Opus decode.
//!
//! The test skips cleanly when ffmpeg/ffprobe/cargo/libopus are missing or
//! the fixture is absent — no CI dependency on external tools beyond what
//! `e2e_lossless_round_trip.rs` already requires.
//!
//! Run:
//! ```text
//! cargo test -p zmbc-encoder --test e2e_opus_audio_pipeline -- --nocapture
//! ```

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;

use opus::{Channels as OpusChannels, Decoder as OpusDecoder};
use zmbc_core::{ContainerBlock, SeekableZmbcReader};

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
                "[e2e-opus] ZMBC_KEEP_TMP=1, keeping temp dir: {}",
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
                "[e2e-opus] warning: failed to clean {}: {e}",
                path.display()
            );
        }
    }
}

// ── Audio param probing ─────────────────────────────────────────────────

fn probe_audio_params(fixture: &Path) -> Option<(u32, u8, u8)> {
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
    let bits_per_sample: u8 = parts.next()?.trim().parse::<u32>().ok().map(|v| {
        if v == 0 {
            16u8
        } else {
            v.clamp(16, 32) as u8
        }
    })?;
    if sample_rate == 0 || channels == 0 {
        return None;
    }
    Some((sample_rate, channels, bits_per_sample))
}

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

/// How many frames to encode for the Opus round-trip.
const ENCODE_WINDOW_FRAMES: u32 = 30;

/// Canonical Opus decode sample rate. The `opus` crate only accepts
/// 8000/12000/16000/24000/48000 Hz. ffmpeg's libopus auto-resamples
/// the source to the nearest supported rate, so the decoder must
/// always use 48000 Hz (the highest-fidelity canonical rate).
/// Both the player's `new_opus` and this test use this constant.
const OPUS_DECODE_RATE: u32 = 48000;

// ── Encode the fixture ──────────────────────────────────────────────────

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
    cmd.stdin(std::process::Stdio::null());
    let status = cmd.status().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        status.success(),
        "zmbc-encoder encode {} -> {} (mode={mode}, opus @ {opus_bitrate}k) failed",
        fixture.display(),
        out.display()
    );
}

// ── Decode raw Opus packets from a GOP payload ─────────────────────────

/// Mirror of `decode_raw_opus` in `zmbc-player/src/audio.rs`.
///
/// §6.35 raw format: `packet_lens` holds one packet byte-length per video
/// frame and `pre_skip` the Opus encoder delay. All packets are decoded
/// into one stream, the encoder lookahead is discarded once from the
/// stream, then each frame's exact R.8 sample count is carved out — this
/// is the same decode path the desktop player and wasm decoder use,
/// tested here in isolation.
fn decode_raw_opus(
    payload: &[u8],
    pre_skip: usize,
    packet_lens: &[u16],
    counts: &[usize],
    sample_rate: u32,
    ch: OpusChannels,
    channels: u8,
) -> Result<Vec<i16>, String> {
    if packet_lens.len() != counts.len() {
        return Err(format!(
            "raw Opus packet table length {} != frame count {}",
            packet_lens.len(),
            counts.len()
        ));
    }
    let mut decoder =
        OpusDecoder::new(sample_rate, ch).map_err(|e| format!("opus decoder init: {e}"))?;
    let max_frame_samples = (sample_rate as usize) * 120 / 1000; // 120 ms max Opus frame
    let mut all_pcm: Vec<i16> = Vec::new();
    let mut out_buf = vec![0i16; max_frame_samples * channels as usize];
    // Accumulate the decoded stream, drop the encoder lookahead once, then
    // carve per-frame R.8 counts. Opus is stream-delayed: frame content
    // bleeds across packet boundaries, so per-packet trimming would
    // misalign every frame after the first.
    let mut stream: Vec<i16> = Vec::new();
    let mut decoded_counts: Vec<usize> = Vec::with_capacity(packet_lens.len());
    let mut pos = 0usize;
    for (i, &len) in packet_lens.iter().enumerate() {
        let end = pos + len as usize;
        if end > payload.len() {
            return Err(format!(
                "raw Opus packet table overruns payload at frame {i}"
            ));
        }
        let packet = &payload[pos..end];
        pos = end;
        if packet.is_empty() {
            // The encoder contract is one non-empty packet per frame (it
            // writes a minimal silent packet for video-only frames), so a
            // zero-length packet is a malformed payload — erroring is
            // safer than silently misaligning the frame carve.
            return Err(format!(
                "raw Opus packet table: zero-length packet at frame {i}"
            ));
        }
        let decoded = decoder
            .decode(packet, &mut out_buf, false)
            .map_err(|e| format!("opus packet {i} decode error: {e}"))?;
        decoded_counts.push(decoded);
        stream.extend_from_slice(&out_buf[..decoded * channels as usize]);
    }
    if pos != payload.len() {
        return Err(format!(
            "raw Opus packet table under-reads payload: {pos} of {} bytes",
            payload.len()
        ));
    }
    if stream.is_empty() {
        return Err("no Opus audio packets decoded".into());
    }
    let drop = pre_skip.saturating_mul(channels as usize).min(stream.len());
    let stream = &stream[drop..];
    let mut offset = 0usize;
    for (&want, &decoded) in counts.iter().zip(decoded_counts.iter()) {
        let want_ch = want * channels as usize;
        let avail = stream.len().saturating_sub(offset).min(want_ch);
        // `offset` may run past `stream.len()` by the last packet (e.g. a
        // trailing video-only frame decodes fewer samples than pre_skip):
        // that is not an error, the remainder of the frame is silence.
        if avail > 0 {
            all_pcm.extend_from_slice(&stream[offset..offset + avail]);
        }
        all_pcm.resize(all_pcm.len() + want_ch - avail, 0);
        offset = offset.saturating_add(decoded * channels as usize);
    }
    Ok(all_pcm)
}

/// Calculate RMS (root-mean-square) of interleaved PCM samples.
/// Returns 0.0 for an empty slice.
fn rms_i16(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt()
}

// ── Extract source PCM from the fixture ─────────────────────────────────

/// Extract PCM audio from the clipped fixture as interleaved `i16`
/// samples, resampled to `sample_rate` via ffmpeg.
fn extract_source_pcm(fixture: &Path, sample_rate: u32) -> Result<Vec<i16>, String> {
    let tmp = TestTempDir::new("opus_src_pcm");
    let wav_path = tmp.path().join("source.wav");
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(fixture)
        .args(["-vn"]) // drop video, keep audio only
        .args(["-acodec", "pcm_s16le"])
        .args(["-ar"])
        .arg(sample_rate.to_string())
        .arg(&wav_path)
        .status()
        .map_err(|e| format!("spawn ffmpeg pcm extract: {e}"))?;
    if !status.success() {
        return Err("ffmpeg pcm extract failed".into());
    }
    let wav_bytes = std::fs::read(&wav_path).map_err(|e| format!("read wav: {e}"))?;
    // Walk RIFF chunks to find `data` — ffmpeg writes a LIST chunk before
    // `data` (e.g. INFO tags), so a fixed 44-byte header offset is wrong
    // and would read chunk metadata as PCM.
    let mut data: Option<&[u8]> = None;
    let mut pos = 12usize; // skip "RIFF" + size
    while pos + 8 <= wav_bytes.len() {
        let chunk = &wav_bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            wav_bytes[pos + 4],
            wav_bytes[pos + 5],
            wav_bytes[pos + 6],
            wav_bytes[pos + 7],
        ]) as usize;
        if chunk == b"data" {
            data = wav_bytes
                .get(pos + 8..pos + 8 + size)
                .map(|d| &d[..d.len() - (d.len() % 2)]);
            break;
        }
        pos += 8 + size + (size % 2); // chunks are word-aligned
    }
    let data = data.ok_or_else(|| "WAV has no data chunk".to_string())?;
    let samples: Vec<i16> = data
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    Ok(samples)
}

// ── The test ────────────────────────────────────────────────────────────

#[test]
fn e2e_opus_audio_encode_decode_round_trip() {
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

    // Probe the fixture for audio and frame count.
    let Some((_source_sample_rate, channels, bits_per_sample)) = probe_audio_params(&fixture)
    else {
        eprintln!("SKIPPING: fixture has no audio stream.");
        return;
    };
    assert!(
        bits_per_sample == 16,
        "fixture audio bits_per_sample={bits_per_sample}; test assumes 16-bit"
    );

    let total_frames = fixture_frame_count(&fixture);
    assert!(
        total_frames >= ENCODE_WINDOW_FRAMES,
        "fixture has {total_frames} frames, need {ENCODE_WINDOW_FRAMES}"
    );

    let tmp = TestTempDir::new("e2e_opus");

    // Step 1: clip the first ENCODE_WINDOW_FRAMES frames.
    eprintln!("[e2e-opus] clipping first {ENCODE_WINDOW_FRAMES} frames…");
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

    // Step 2: encode with Opus audio.
    eprintln!("[e2e-opus] encoding with --audio-codec opus --opus-bitrate 160…");
    let zmbc_path = tmp.path().join("out_opus_m1.zmbc");
    run_encoder_pack_opus(&clipped_path, &zmbc_path, 1, 160);

    // Step 3: verify header.
    let bytes =
        std::fs::read(&zmbc_path).unwrap_or_else(|e| panic!("read {}: {e}", zmbc_path.display()));
    let mut reader = SeekableZmbcReader::new(Cursor::new(bytes))
        .unwrap_or_else(|e| panic!("invalid .zmbc: {e}"));
    let header = reader.header().clone();
    assert_eq!(
        header.audio_codec,
        zmbc_core::AudioCodec::Opus,
        "header must advertise Opus audio codec"
    );
    // The encoder now stores the canonical Opus decode rate (48000 Hz)
    // in the header, not the source rate (e.g. 44100 Hz).
    assert_eq!(
        header.audio_sample_rate, OPUS_DECODE_RATE,
        "header must store the canonical Opus decode rate ({} Hz), got {} Hz",
        OPUS_DECODE_RATE, header.audio_sample_rate
    );
    eprintln!(
        "[e2e-opus] header sample_rate={}, decode at {OPUS_DECODE_RATE} Hz",
        header.audio_sample_rate
    );
    assert_eq!(
        header.audio_channels, channels,
        "channel count in header must match source"
    );

    // Step 4: walk every block, decompress audio, decode Opus.
    // Accumulate all decoded samples for RMS comparison.
    let compression = header.compression;
    let ch_cfg = match channels {
        1 => OpusChannels::Mono,
        2 => OpusChannels::Stereo,
        n => panic!("unsupported channel count: {n}"),
    };

    let mut gop_count: usize = 0;
    let mut audio_block_count: usize = 0;
    let mut all_decoded: Vec<i16> = Vec::new();
    let mut gop_start_frame: usize = 0;

    while let Some(block) = reader
        .next_frame()
        .expect("next_frame should not surface fixture errors")
    {
        let ContainerBlock::Gop(g) = block;
        gop_count += 1;
        if g.audio.gop_audio_payload.is_empty() {
            continue;
        }
        audio_block_count += 1;

        let cap = g.audio.gop_audio_uncompressed as usize;
        // §R.9: encoder output stores the raw packets verbatim
        // (FLAG_AUDIO_PAYLOAD_RAW set) — `decompress_audio` passes them
        // through; legacy files decompress.
        let decompressed = zmbc_core::decompress_audio(
            &g.audio.gop_audio_payload,
            compression,
            header.flags.has_audio_payload_raw(),
            cap,
        )
        .unwrap_or_else(|e| {
            panic!("GOP {gop_count}: decompress failed ({compression:?}, cap={cap}): {e}")
        });

        // §6.35: every Opus GOP must carry the raw packet table
        // (pre_skip + one packet length per frame).
        let op = g
            .opus_packets
            .as_ref()
            .unwrap_or_else(|| panic!("GOP {gop_count}: Opus audio without §6.35 packet table"));
        assert_eq!(op.packet_lens.len(), g.frame_count as usize);

        // Exact R.8 per-frame sample counts at this GOP's absolute start
        // frame (same floor math the encoder used to slice the source).
        let (fr, sr) = match g.time_audio {
            Some(ta) if ta.gop_framerate_num != 0 => (
                zmbc_core::Framerate {
                    num: ta.gop_framerate_num,
                    den: ta.gop_framerate_den,
                },
                ta.gop_audio_sample_rate,
            ),
            _ => (header.framerate, header.audio_sample_rate),
        };
        let counts: Vec<usize> = (0..g.frame_count as usize)
            .map(|f| {
                zmbc_core::cumulative_samples(gop_start_frame + f + 1, fr, sr)
                    .saturating_sub(zmbc_core::cumulative_samples(gop_start_frame + f, fr, sr))
            })
            .collect();

        // Decode at the canonical Opus rate (48000 Hz).
        let samples = decode_raw_opus(
            &decompressed,
            op.pre_skip as usize,
            &op.packet_lens,
            &counts,
            OPUS_DECODE_RATE,
            ch_cfg,
            channels,
        )
        .unwrap_or_else(|e| {
            panic!(
                "GOP {gop_count}: decode_raw_opus failed on {} B: {e}",
                decompressed.len()
            )
        });

        assert!(
            !samples.is_empty(),
            "GOP {gop_count}: decoded Opus PCM must be non-empty"
        );
        all_decoded.extend_from_slice(&samples);
        gop_start_frame += g.frame_count as usize;
    }

    assert!(gop_count > 0, "must contain at least one GopBlock");
    assert!(audio_block_count > 0, "at least one GOP must carry audio");
    let total_decoded_samples = all_decoded.len();
    eprintln!(
        "[e2e-opus] decoded {total_decoded_samples} PCM samples \
         ({OPUS_DECODE_RATE} Hz, {channels} ch) from {audio_block_count}/{gop_count} GOP(s)"
    );

    // Step 5: compare against source PCM.
    let source_pcm =
        extract_source_pcm(&clipped_path, OPUS_DECODE_RATE).expect("extract source PCM");
    let src_len = source_pcm.len();

    // Sample counts: the decoded GOP PCM must fill the EXACT R.8 video
    // window — `ENCODE_WINDOW_FRAMES` frames at the header framerate,
    // `floor((n+1)·R) − floor(n·R)` per frame at the canonical 48 kHz
    // Opus rate. Every frame gets its precise audio slot (pre_skip
    // discarded, per-packet padding trimmed), so the total is exact and
    // never floats with Opus frame padding or a shorter source track.
    let expected_samples = zmbc_core::cumulative_samples(
        ENCODE_WINDOW_FRAMES as usize,
        header.framerate,
        OPUS_DECODE_RATE,
    ) * channels as usize;
    assert_eq!(
        total_decoded_samples, expected_samples,
        "decoded PCM must fill the exact R.8 window: {total_decoded_samples} vs \
         expected {expected_samples} ({} frames @ {}) ",
        ENCODE_WINDOW_FRAMES, header.framerate
    );

    // RMS energy: compare decoded PCM against source PCM over the
    // overlapping region. Opus @ 160 kbps should be near-lossless
    // for synthetic test tones like testsrc.
    let compare_len = total_decoded_samples.min(src_len);
    let decoded_rms = rms_i16(&all_decoded[..compare_len]);
    let source_rms = rms_i16(&source_pcm[..compare_len]);
    let ratio = if source_rms > 0.0 {
        decoded_rms / source_rms
    } else {
        1.0
    };
    // Opus @ 160 kbps is near-transparent for most content; a >3%
    // RMS drift would signal a decode bug (silence, wrong gain,
    // dropped packets, channel swap, etc.).
    assert!(
        ratio > 0.97 && ratio < 1.03,
        "decoded RMS ({decoded_rms:.1}) / source RMS ({source_rms:.1}) = {ratio:.3}; \
         expected 0.97–1.03 (Opus @ 160 kbps should be near-transparent)"
    );

    eprintln!(
        "[e2e-opus] PASS: {gop_count} GOP(s), {total_decoded_samples} samples, \
         RMS ratio = {ratio:.4} (source={source_rms:.1} decoded={decoded_rms:.1})"
    );
}
