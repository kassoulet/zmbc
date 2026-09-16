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
//! 8000/12000/16000/24000/48000 Hz, so every Opus stream is resampled to
//! 48000 Hz before encoding — by ffmpeg's libopus on the `--from-video`
//! path, by `encode_gop_opus_raw`'s own `Resampler` on `--from-zmbc`.
//! An Opus header therefore records 48000 Hz, the rate of the **stored**
//! stream, never the source rate (`effective_audio_sample_rate`); the
//! source rate is a separate quantity that only the encode path sees.
//! Both the test and the player's `new_opus` decode at that canonical rate.
//! Conflating the two is — see `e2e_from_zmbc_recompress.rs`.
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

/// `keyframe_interval` forces several GOPs out of a short clip. That matters:
/// with one GOP every `gop_start_frame` is 0, so the R.8 math is only ever
/// evaluated at the origin and a decoder using GOP-*relative* frame indices
/// instead of absolute ones would pass. Multiple GOPs put real offsets in play.
fn run_encoder_pack_opus(
    fixture: &Path,
    out: &Path,
    mode: u8,
    opus_bitrate: u32,
    keyframe_interval: Option<u32>,
) {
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
    if let Some(k) = keyframe_interval {
        cmd.args(["--keyframe-interval", &k.to_string()]);
    }
    cmd.stdin(std::process::Stdio::null());
    let status = cmd.status().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        status.success(),
        "zmbc-encoder encode {} -> {} (mode={mode}, opus @ {opus_bitrate}k) failed",
        fixture.display(),
        out.display()
    );
}

/// Re-encode an existing `.zmbc` through the `--from-zmbc` path with an Opus
/// target. That path decodes the source's Opus GOPs back to per-frame PCM before
/// re-encoding, which is a *different* decoder from the one the oracle below
/// implements — `pack.rs::decode_opus_gop_frames`.
fn run_encoder_reencode_opus(input: &Path, out: &Path, opus_bitrate: u32) {
    let mut cmd = Command::new(env!("CARGO"));
    cmd.current_dir(workspace_root())
        .args(["run", "--release", "--quiet", "--bin", "zmbc-encoder", "--"])
        .args(["encode", "--from-zmbc"])
        .arg(input)
        .args(["-o"])
        .arg(out)
        .args(["--audio-codec", "opus"])
        .args(["--opus-bitrate", &opus_bitrate.to_string()])
        .stdin(std::process::Stdio::null());
    let status = cmd.status().expect("spawn cargo run --bin zmbc-encoder");
    assert!(
        status.success(),
        "zmbc-encoder encode --from-zmbc {} -> {} failed",
        input.display(),
        out.display()
    );
}

/// Decode every Opus GOP of a `.zmbc` to one interleaved PCM buffer, using the
/// independent oracle.
fn decode_all_opus_audio(path: &Path, channels: u8, ch_cfg: OpusChannels) -> Vec<i16> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let mut reader = SeekableZmbcReader::new(Cursor::new(bytes))
        .unwrap_or_else(|e| panic!("invalid .zmbc {}: {e}", path.display()));
    let header = reader.header().clone();
    let compression = header.compression;
    let raw_audio = header.flags.has_audio_payload_raw();
    let mut out: Vec<i16> = Vec::new();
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
        let d =
            zmbc_core::decompress_audio(&g.audio.gop_audio_payload, compression, raw_audio, cap)
                .unwrap_or_else(|e| panic!("decompress: {e}"));
        let op = g
            .opus_packets
            .as_ref()
            .expect("Opus GOP must carry its §6.35 table");
        out.extend(
            decode_raw_opus(&d, op, OPUS_DECODE_RATE, ch_cfg, channels)
                .unwrap_or_else(|e| panic!("oracle decode: {e}")),
        );
    }
    out
}

// ── Decode raw Opus packets from a GOP payload ─────────────────────────

/// Reference Opus GOP decode, written independently of the shipping decoders
/// on purpose: an oracle that shares their code cannot disagree with them.
///
/// §6.35 fixed-packet layout: concatenate every packet's output with one
/// decoder, drop `pre_skip` **once** from the stream head (Opus is
/// stream-delayed), then truncate to the table's `gop_audio_samples`.
fn decode_raw_opus(
    payload: &[u8],
    table: &zmbc_core::GopOpusPackets,
    sample_rate: u32,
    ch_cfg: OpusChannels,
    channels: u8,
) -> Result<Vec<i16>, String> {
    // Spelled out rather than calling `packets_for_span`, to keep this oracle
    // independent of the code it checks: the stream must cover the span *plus*
    // the pre_skip that is about to be dropped from its head, or the GOP's own
    // tail is what goes missing.
    const PKT: usize = 960;
    let expected = (table.gop_audio_samples as usize + table.pre_skip as usize).div_ceil(PKT);
    if table.packet_lens.len() != expected {
        return Err(format!(
            "packet table: {} packets for {} samples (expected {expected})",
            table.packet_lens.len(),
            table.gop_audio_samples
        ));
    }
    let chan = channels as usize;
    let mut dec =
        OpusDecoder::new(sample_rate, ch_cfg).map_err(|e| format!("opus decoder init: {e}"))?;
    let max_frame = (sample_rate as usize) * 120 / 1000;
    let mut scratch = vec![0i16; max_frame * chan];
    let mut stream: Vec<i16> = Vec::new();
    let mut pos = 0usize;
    for (i, &len) in table.packet_lens.iter().enumerate() {
        let end = pos + len as usize;
        if end > payload.len() {
            return Err(format!(
                "packet {i} overruns payload ({end} > {})",
                payload.len()
            ));
        }
        let n = dec
            .decode(&payload[pos..end], &mut scratch, false)
            .map_err(|e| format!("opus decode packet {i}: {e}"))?;
        pos = end;
        stream.extend_from_slice(&scratch[..n * chan]);
    }
    if pos != payload.len() {
        return Err(format!("under-read: {pos} of {} bytes", payload.len()));
    }
    let drop = (table.pre_skip as usize * chan).min(stream.len());
    stream.drain(..drop);
    stream.resize(table.gop_audio_samples as usize * chan, 0);
    Ok(stream)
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

/// The fixture is 50 fps, where 48000/50 = 960 samples per frame — exactly one
/// Opus packet. Packets then align 1:1 with video frames, which makes this test
/// **blind** to the entire misalignment class: advancing a carve per packet and
/// per frame are indistinguishable, and `packet_count == frame_count` so a
/// count mismatch cannot show up either.
///
/// That blindness is not theoretical. It is why the `pack.rs` `--from-zmbc`
/// carve stayed broken through the fixed-packet switch: every assertion here
/// passed while a 40-frame GOP came back with 29 slices at a real capture
/// framerate. So the round trip runs at two rates — the fixture's own, and one
/// deliberately coprime to the packet size.
#[test]
fn e2e_opus_audio_encode_decode_round_trip() {
    // 70.086 fps: ~684.9 samples/frame against a 960-sample packet, so frame
    // and packet boundaries never coincide.
    round_trip_at(None);
    round_trip_at(Some("1095103/15625"));
}

fn round_trip_at(force_framerate: Option<&str>) {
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
    let mut clip = Command::new("ffmpeg");
    clip.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i"])
        .arg(&fixture)
        .args(["-frames:v"])
        .arg(ENCODE_WINDOW_FRAMES.to_string());
    // Scale off the fixture's 320×200. That is a DOS resolution, which turns on
    // per-GOP PAL8 auto-detection; the `--from-zmbc` leg below then picks a
    // Pal8 target and quantises every GOP against the palette captured from the
    // first one. The writer takes a single global palette, so a multi-GOP source
    // whose palettes differ fails — correctly, but it would block this test on a
    // limitation that has nothing to do with audio. 640×480 keeps the source
    // XRGB8888 end to end.
    clip.args(["-vf", "scale=640:480"]);
    // Re-time the clip when asked: `-r` on the output changes the container
    // framerate, so the R.8 samples-per-frame stops being a whole packet.
    if let Some(rate) = force_framerate {
        clip.args(["-r", rate]);
    }
    clip.args(["-c:v", "ffv1", "-c:a", "copy"]);
    let status = clip.arg(&clipped_path).status().expect("ffmpeg clip spawn");
    assert!(status.success(), "ffmpeg clip failed");

    // Step 2: encode with Opus audio.
    eprintln!("[e2e-opus] encoding with --audio-codec opus --opus-bitrate 160…");
    let zmbc_path = tmp.path().join("out_opus_m1.zmbc");
    run_encoder_pack_opus(&clipped_path, &zmbc_path, 1, 160, Some(11));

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

        // §6.35: every Opus GOP must carry the packet table.
        let op = g
            .opus_packets
            .as_ref()
            .unwrap_or_else(|| panic!("GOP {gop_count}: Opus audio without §6.35 packet table"));
        // Packets are a fixed 20 ms, so the count follows from the sample count
        // and the pre_skip the decoder drops — deliberately unrelated to
        // frame_count. Stated as arithmetic, not as a call to the helper the
        // encoder used, so this cannot agree with a wrong encoder by sharing
        // its formula.
        assert_eq!(
            op.packet_lens.len(),
            (op.gop_audio_samples as usize + op.pre_skip as usize).div_ceil(960),
            "GOP {gop_count}: packet count must cover the declared span plus pre_skip"
        );
        // The declared span must be the R.8 window for this GOP's frames at the
        // header framerate — that is the slot the player schedules for it, so a
        // mismatch is a gap or overlap at this boundary.
        let expected_span = zmbc_core::cumulative_samples(
            gop_start_frame + g.frame_count as usize,
            header.framerate,
            OPUS_DECODE_RATE,
        )
        .saturating_sub(zmbc_core::cumulative_samples(
            gop_start_frame,
            header.framerate,
            OPUS_DECODE_RATE,
        ));
        assert_eq!(
            op.gop_audio_samples as usize, expected_span,
            "GOP {gop_count}: declared {} samples but its frame span is {expected_span}",
            op.gop_audio_samples
        );

        // Decode at the canonical Opus rate (48000 Hz).
        let samples = decode_raw_opus(&decompressed, op, OPUS_DECODE_RATE, ch_cfg, channels)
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

    assert!(
        gop_count > 1,
        "the clip must split into several GOPs ({gop_count} found) — with one GOP \
         every gop_start_frame is 0 and the absolute-frame R.8 math is untested"
    );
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

    // Step 6: re-encode through `--from-zmbc` and check the audio survives.
    //
    // That path decodes the source's Opus GOPs with `pack.rs`'s own decoder,
    // which the oracle above does not touch. It carved per video frame while
    // advancing the read offset by each PACKET's decoded length — invisible at
    // 50 fps, where the two are the same step, and at a real capture framerate a
    // 40-frame GOP came back with 29 slices. Comparing the re-encode's audio
    // against the original's catches that regardless of framerate.
    eprintln!("[e2e-opus] re-encoding via --from-zmbc…");
    let reencoded_path = tmp.path().join("out_opus_reencode.zmbc");
    run_encoder_reencode_opus(&zmbc_path, &reencoded_path, 160);

    let original_audio = decode_all_opus_audio(&zmbc_path, channels, ch_cfg);
    let reencoded_audio = decode_all_opus_audio(&reencoded_path, channels, ch_cfg);
    assert_eq!(
        reencoded_audio.len(),
        original_audio.len(),
        "re-encode must preserve the sample count: a per-packet carve truncates \
         the output to the packet count and drops the GOP's tail audio"
    );
    let re_rms = rms_i16(&reencoded_audio);
    let orig_rms = rms_i16(&original_audio);
    let re_ratio = if orig_rms > 0.0 {
        re_rms / orig_rms
    } else {
        1.0
    };
    assert!(
        re_ratio > 0.95 && re_ratio < 1.05,
        "re-encoded RMS ({re_rms:.1}) / original ({orig_rms:.1}) = {re_ratio:.3}; \
         a misaligned carve reads each frame from the wrong offset"
    );

    eprintln!(
        "[e2e-opus] PASS @ {}/{}: {gop_count} GOP(s), {total_decoded_samples} samples, \
         RMS ratio = {ratio:.4}, re-encode ratio = {re_ratio:.4}",
        header.framerate.num, header.framerate.den
    );
}
