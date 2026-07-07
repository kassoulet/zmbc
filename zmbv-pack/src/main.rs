use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use byteorder::{LittleEndian, ReadBytesExt};
use clap::{Parser, Subcommand};
use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::config::Encoder;
use flacenc::error::Verify;
use flacenc::source::MemSource;
use zmbv_core::{AudioCodec, CompressionType, FrameBlock, ZmbzHeader, ZmbzReader};

// ── CLI ────────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "zmbv-pack",
    about = "Transcoder for creating .zmbz files (consumes legacy ZMBV / AVI / mp4 / mkv via ffmpeg + flac)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Pack source captures into a .zmbz file.
    Pack {
        /// Origin video file (mp4 / mkv / avi / ...). When set, the CLI
        /// spawns `ffmpeg`, `ffprobe`, and `flac` and auto-detects
        /// width / height / framerate / audio. Mutually exclusive with
        /// --input.
        #[arg(short = 'V', long = "from-video", value_name = "VIDEO",
              conflicts_with = "input")]
        from_video: Option<String>,

        /// Flat binary of size-prefixed ZMBV zlib chunks
        /// (legacy / advanced; used by unit tests).
        /// Each chunk is `[u32 LE size][payload]`. Required unless
        /// --from-video is set.
        #[arg(short, long, value_name = "BIN",
              conflicts_with = "from_video")]
        input: Option<String>,

        /// Output .zmbz path.
        #[arg(short, long)]
        output: String,

        /// Video width in pixels. Required only with `--input`.
        #[arg(short = 'w', long)]
        width: Option<u16>,

        /// Video height in pixels. Required only with `--input`.
        #[arg(short = 'H', long)]
        height: Option<u16>,

        /// Framerate as scaled centi-Hz (e.g. 5012 = 50.12 Hz).
        /// Required only with `--input`.
        #[arg(long, value_name = "CENTI_HZ")]
        framerate: Option<u16>,

        /// Flat binary of size-prefixed FLAC audio slices, each
        /// paired one-to-one with the video frames supplied via
        /// `--input`. Mutually exclusive with --from-video.
        #[arg(short, long, conflicts_with = "from_video")]
        audio: Option<String>,

        /// Suppress audio extraction when using `--from-video`.
        /// Mutually exclusive with --from-video.
        #[arg(long, conflicts_with = "from_video")]
        no_audio: bool,

        /// Compression mode: 0 = zlib pass-through, 1 = zstd re-encode.
        #[arg(short = 'm', long, default_value = "0")]
        mode: u8,
    },

    /// Display header info for a .zmbz file.
    Info {
        /// Path to the .zmbz file.
        #[arg(short, long)]
        input: String,
    },
}

// ── Entry point ────────────────────────────────────────────────────────────

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Commands::Pack {
            from_video, input, output, width, height, framerate, audio, no_audio, mode,
        } => match run_pack_dispatch(
            from_video.as_deref(),
            input.as_deref(),
            audio.as_deref(),
            &output,
            width, height, framerate,
            no_audio,
            mode,
        ) {
            Ok((w, h, fr_c_hz, frames)) => eprintln!(
                "Wrote {} ({}x{} @ {}.{:02} Hz, {} frame(s))",
                output, w, h, fr_c_hz / 100, fr_c_hz % 100, frames
            ),
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        },
        Commands::Info { input } => {
            if let Err(e) = run_info(&input) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
    }
}

// ── Info subcommand ────────────────────────────────────────────────────────

fn run_info(path: &str) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let mut zmbz = ZmbzReader::new(file).map_err(|e| format!("invalid .zmbz: {e}"))?;

    let header = zmbz.header();

    println!("Magic:       ZMBZ");
    println!("Version:     1");
    println!("Width:       {} px", header.width);
    println!("Height:      {} px", header.height);
    println!(
        "Framerate:   {}.{:02} Hz",
        header.framerate / 100,
        header.framerate % 100
    );
    println!(
        "Compression: {} (0x{:02X})",
        compression_name(header.compression),
        u8::from(header.compression)
    );
    println!(
        "Audio:       {} (0x{:02X})",
        audio_name(header.audio_codec),
        u8::from(header.audio_codec)
    );

    let mut frames: u64 = 0;
    loop {
        match zmbz
            .next_frame()
            .map_err(|e| format!("read error at frame {frames}: {e}"))?
        {
            Some(_) => frames += 1,
            None => break,
        }
    }
    println!("Frames:      {frames}");

    Ok(())
}

fn compression_name(c: CompressionType) -> &'static str {
    match c {
        CompressionType::Zlib => "Zlib",
        CompressionType::Zstd => "Zstd",
    }
}

fn audio_name(c: AudioCodec) -> &'static str {
    match c {
        AudioCodec::None => "None",
        AudioCodec::Flac => "FLAC",
    }
}

// ── Pack dispatcher ────────────────────────────────────────────────────────

type PackResult = (u16, u16, u16, u64); // (width, height, framerate_c_hz, frames)

fn run_pack_dispatch(
    from_video: Option<&str>,
    input: Option<&str>,
    audio: Option<&str>,
    output: &str,
    width: Option<u16>,
    height: Option<u16>,
    framerate: Option<u16>,
    no_audio: bool,
    mode: u8,
) -> Result<PackResult, String> {
    if validate_mode(mode).is_err() {
        return Err(format!("invalid mode: {mode} (must be 0 or 1)"));
    }

    if let Some(video_path) = from_video {
        run_pack_from_video(video_path, output, mode, no_audio)
    } else if let Some(input_path) = input {
        let width = width.ok_or(
            "--width is required when --input is used (auto-detected with --from-video)",
        )?;
        let height = height.ok_or(
            "--height is required when --input is used (auto-detected with --from-video)",
        )?;
        let framerate = framerate.ok_or(
            "--framerate is required when --input is used (auto-detected with --from-video)",
        )?;
        let n = run_pack_from_flat(input_path, audio, output, width, height, framerate, mode)?;
        Ok((width, height, framerate, n))
    } else {
        Err("must supply either --from-video or --input".into())
    }
}

fn validate_mode(mode: u8) -> Result<(), ()> {
    match mode {
        0 | 1 => Ok(()),
        _ => Err(()),
    }
}

// ── Path A: ffmpeg-based ingest ────────────────────────────────────────────

/// Probe results for the origin video.
#[derive(Debug, Clone, Copy)]
struct VideoProbe {
    width: u16,
    height: u16,
    framerate: u16,
    has_audio: bool,
    nb_frames: Option<u64>,
}

/// Fixed audio sample rate used for the lockstep PCM → FLAC extraction.
const AUDIO_SAMPLE_RATE: u32 = 44_100;
/// Fixed channel count (stereo).
const AUDIO_CHANNELS: u16 = 2;

fn run_pack_from_video(
    video_path: &str,
    output_path: &str,
    mode: u8,
    no_audio: bool,
) -> Result<PackResult, String> {
    // 1. Probe width / height / framerate / audio presence / nb_frames.
    let probe = ffprobe_video(video_path)?;

    // 2. Decide audio codec.
    let audio_codec = if no_audio || !probe.has_audio {
        AudioCodec::None
    } else {
        AudioCodec::Flac
    };

    // 3. Stage all intermediates in one temp directory so a Drop sweeps them.
    let staging = TempDir::new("zmbv-pack-staging");

    // 4. Video-only ZMBV AVI (audio is stripped; we extract it separately).
    let avi_path = staging.path.join("video.avi");
    spawn_ffmpeg_video_only(video_path, &avi_path)?;

    // 5. Per-frame FLAC audio slices, one slice per ZMBV frame. Pure-Rust
    //    `flacenc` so no `flac` CLI subprocess is required.
    let audio_slices: Vec<Vec<u8>> = if audio_codec == AudioCodec::Flac {
        extract_per_frame_flac(video_path, probe.framerate, &staging.path)?
    } else {
        Vec::new()
    };

    // 6. Validate / normalise the slice count against `nb_frames` if we have it.
    if let Some(expected) = probe.nb_frames {
        if audio_codec == AudioCodec::Flac
            && (audio_slices.len() as u64) < expected
        {
            eprintln!(
                "[zmbv-pack] warning: audio produced {} slices, \
                 video nb_frames reports {} — trailing video frames have empty audio",
                audio_slices.len(),
                expected
            );
        }
        if audio_slices.len() as u64 > expected + 1 && audio_codec == AudioCodec::Flac {
            eprintln!(
                "[zmbv-pack] warning: audio produced {} slices, \
                 video nb_frames reports {} — trailing audio bytes will be attached to last video frame",
                audio_slices.len(),
                expected
            );
        }
    }

    // 7. Walk the AVI and write .zmbz, zipping per-frame slices onto video chunks.
    let frames = write_zmbz_from_avi(
        &avi_path,
        output_path,
        probe.width,
        probe.height,
        probe.framerate,
        mode,
        audio_codec,
        &audio_slices,
    )?;

    Ok((probe.width, probe.height, probe.framerate, frames))
}

fn ffprobe_video(video_path: &str) -> Result<VideoProbe, String> {
    let out = Command::new("ffprobe")
        .args([
            "-v", "error",
            "-select_streams", "v:0",
            "-show_entries", "stream=width,height,r_frame_rate,nb_frames",
            "-of", "csv=p=0",
        ])
        .arg(video_path)
        .output()
        .map_err(|e| {
            format!("failed to spawn ffprobe: {e}. Is 'ffprobe' on PATH?")
        })?;

    if !out.status.success() {
        return Err(format!(
            "ffprobe failed (exit {:?}):\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split(',');
    let width: u32 = parts
        .next()
        .ok_or_else(|| format!("ffprobe: missing width in {text:?}"))?
        .trim()
        .parse()
        .map_err(|e| format!("ffprobe: bad width: {e}"))?;
    let height: u32 = parts
        .next()
        .ok_or_else(|| format!("ffprobe: missing height in {text:?}"))?
        .trim()
        .parse()
        .map_err(|e| format!("ffprobe: bad height: {e}"))?;
    let rate = parts
        .next()
        .ok_or_else(|| format!("ffprobe: missing r_frame_rate in {text:?}"))?
        .trim();
    let (num, den) = parse_frame_rate_str(rate)?;
    let nb_frames = match parts.next() {
        Some(s) => match s.trim().parse::<u64>() {
            Ok(n) => Some(n),
            Err(_) => None, // "N/A" or empty is fine
        },
        None => None,
    };
    let width_u16 = u16::try_from(width).map_err(|_| {
        format!("video width {width} exceeds u16 max (ZMBZ header is u16)")
    })?;
    let height_u16 = u16::try_from(height).map_err(|_| {
        format!("video height {height} exceeds u16 max (ZMBZ header is u16)")
    })?;
    let framerate = framerate_ratio_to_centi_hz(num, den)?;

    let has_audio = ffprobe_has_audio(video_path)?;

    Ok(VideoProbe {
        width: width_u16,
        height: height_u16,
        framerate,
        has_audio,
        nb_frames,
    })
}

fn parse_frame_rate_str(s: &str) -> Result<(u64, u64), String> {
    if let Some((a, b)) = s.split_once('/') {
        let num: u64 = a.trim().parse().map_err(|e| format!("framerate numerator: {e}"))?;
        let den: u64 = b.trim().parse().map_err(|e| format!("framerate denominator: {e}"))?;
        if num == 0 || den == 0 {
            return Err("framerate ratio has zero component".into());
        }
        Ok((num, den))
    } else {
        let v: f64 = s.trim().parse().map_err(|e| format!("framerate: {e}"))?;
        if v <= 0.0 {
            return Err("framerate must be > 0".into());
        }
        Ok((v.round() as u64, 1))
    }
}

fn framerate_ratio_to_centi_hz(num: u64, den: u64) -> Result<u16, String> {
    if num == 0 || den == 0 {
        return Err("framerate ratio has zero component".into());
    }
    let c_hz = (num as u128 * 100 + den as u128 / 2) / den as u128;
    if c_hz > u16::MAX as u128 {
        return Err(format!(
            "centi-Hz {c_hz} exceeds u16 max (ZMBZ caps at 655.35 Hz; was the source 1000+ Hz?)"
        ));
    }
    Ok(c_hz as u16)
}

fn ffprobe_has_audio(video_path: &str) -> Result<bool, String> {
    let out = Command::new("ffprobe")
        .args([
            "-v", "error",
            "-select_streams", "a",
            "-show_entries", "stream=index",
            "-of", "csv=p=0",
        ])
        .arg(video_path)
        .output()
        .map_err(|e| format!("ffprobe (audio probe): {e}"))?;
    if !out.status.success() {
        return Ok(false);
    }
    Ok(!out.stdout.iter().all(|b| b.is_ascii_whitespace()))
}

// ── Video-only ZMBV encoding via ffmpeg ────────────────────────────────────

/// Spawn `ffmpeg` to re-encode `video_path` into a ZMBV-codec AVI without
/// audio. The output is consumed by [`AviChunkReader`].
fn spawn_ffmpeg_video_only(video_path: &str, avi_path: &Path) -> Result<(), String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path])
        .args(["-c:v", "zmbv", "-pix_fmt", "bgra", "-an"])
        .args(["-f", "avi"])
        .arg(avi_path);

    let output = cmd.stdin(Stdio::null()).output().map_err(|e| {
        format!(
            "failed to spawn ffmpeg: {e}. Is 'ffmpeg' on PATH? \
             (ffmpeg must be built with the zmbv codec.)"
        )
    })?;

    if !output.status.success() {
        return Err(format!(
            "ffmpeg failed (exit {:?}):\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

// ── Per-frame FLAC audio extraction ────────────────────────────────────────

/// Spawn `ffmpeg` to dump a continuous PCM S16LE stream.
fn spawn_ffmpeg_to_pcm(video_path: &str, pcm_path: &Path) -> Result<(), String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path])
        .args([
            "-vn",
            "-ac", &AUDIO_CHANNELS.to_string(),
            "-ar", &AUDIO_SAMPLE_RATE.to_string(),
            "-c:a", "pcm_s16le",
        ])
        .args(["-f", "s16le"])
        .arg(pcm_path);

    let out = cmd.stdin(Stdio::null()).output().map_err(|e| {
        format!("failed to spawn ffmpeg (pcm dump): {e}")
    })?;
    if !out.status.success() {
        return Err(format!(
            "ffmpeg pcm dump failed (exit {:?}):\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Number of stereo-pair PCM samples per video frame, given centi-Hz
/// framerate at [`AUDIO_SAMPLE_RATE`]. Round-half-up:
/// `(44_100 * 100 + c_hz / 2) / c_hz`. Panics on `c_hz == 0` in both
/// debug and release — `framerate_ratio_to_centi_hz` already rejects zero
/// denominators, so this should be unreachable in practice.
fn samples_per_video_frame(c_hz: u16) -> usize {
    assert!(c_hz > 0, "samples_per_video_frame: c_hz must be > 0");
    ((AUDIO_SAMPLE_RATE as u128 * 100 + c_hz as u128 / 2) / c_hz as u128) as usize
}

/// Compute the (start, end) PCM-sample-pair offsets for `n` sequential
/// video frames, capped by the total available sample-pair count.
fn compute_pcm_frame_offsets(total_pairs: usize, spf: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut cumulative: usize = 0;
    while cumulative < total_pairs {
        let next = (cumulative + spf).min(total_pairs);
        out.push((cumulative, next));
        cumulative = next;
    }
    out
}

/// Encode a single PCM S16LE stereo slice (`pcm_le`) into a complete
/// FLAC byte stream via the pure-Rust `flacenc` 0.5.1 crate. No
/// subprocess is spawned — this replaces the previous `flac --best -c -`
/// CLI bridge and removes the ~20-30 ms per-frame spawn + pipe cost.
///
/// Performance: a typical 1471-pair (~5.9 KB) per-frame slice encodes
/// in roughly 4-7 ms on a modern x86_64 core (lower 9-bit/sample tail of
/// the FLAC constant subframe is the hot path). Output is ~3-5 KB of
/// FLAC bytes per slice at the crate's default compression level.
///
/// Threading: `encode_with_fixed_block_size` is purely functional over
/// its `&Encoder` + `MemSource` inputs and writes its FLAC stream into
/// a caller-supplied `ByteSink`. Multiple workers can call this
/// concurrently under `std::thread::scope` without any sharing —
/// each frame is an independent encode unit.
fn encode_pcm_to_flac(pcm_le: &[u8], sample_rate: u32) -> Result<Vec<u8>, String> {
    // S16LE bytes → Vec<i32>. `chunks_exact(2)` walks pair-by-pair with no
    // alignment risk; the allocation is ≤ ~6 KB per slice (well under L1).
    let samples: Vec<i32> = pcm_le
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
        .collect();

    let source = MemSource::from_samples(
        &samples,
        AUDIO_CHANNELS as usize,
        /* bps */ 16,
        sample_rate as usize,
    );

    // `into_verified()` (not `verify()` — that's an in-place check
    // returning `Result<(), _>`) consumes the encoder, validates the
    // configuration, and hands back a `Verified<Encoder>` wrapper
    // that the encode entry points accept by reference.
    let verified = Encoder::default()
        .into_verified()
        .map_err(|(_, e)| format!("flacenc into_verified: {e}"))?;

    // Fixed-block-size encoding keeps the FLAC frame headers uniform
    // across slices — useful for tooling that walks the bitstream frame
    // by frame. 1024 samples/block covers both common framerates well:
    // 50.12 Hz slices are 880 pairs (one block), NTSC 29.97 Hz slices
    // are 1471 pairs (two blocks). 1024 is also the FLAC reference
    // encoder's "default" block size; bigger values (e.g. 4096) only
    // help for very long stationary signals, which per-frame demuxed
    // audio is not.
    let flac_stream = flacenc::encode_with_fixed_block_size(
        &verified,
        source,
        /* block_size */ 1024,
    )
    .map_err(|e| format!("flacenc encode: {e}"))?;

    // `ByteSink` is an in-memory `MemSink<u8>` (no destination Vec on
    // construction); the encode writes into it and we extract the bytes
    // via `into_inner()` at the end. The `BitRepr` trait import is what
    // brings `Stream::write` into scope.
    let mut sink = ByteSink::new();
    flac_stream
        .write(&mut sink)
        .map_err(|e| format!("flacenc ByteSink: {e}"))?;

    Ok(sink.into_inner())
}

/// Extract per-frame FLAC audio slices from a video whose framerate is
/// given in centi-Hz. Stages the intermediate PCM file in `out_dir`.
///
/// **Wall-clock budget.** Encoding is pure in-process `flacenc`, so
/// there is no subprocess spawn overhead — only the per-frame CPU
/// work. Back-of-envelope: a typical 1471-pair (~5.9 KB) per-frame
/// slice encodes in roughly 4-7 ms on a modern x86_64 core, putting
/// a 30 fps × 5 min capture (~9 000 frames) at ~45 s sequentially
/// and ~6 s on an 8-core box via `ncpu` workers under
/// `std::thread::scope`. **These are rough estimates — confirm with
/// `cargo bench` once a benchmark lands**; the qualitative point is
/// that the per-frame cost dropped from ~25 ms (subprocess) to a few
/// ms (pure-Rust).
///
/// **No FD/pipe contention.** Pure-Rust FLAC means there are no child
/// processes, no stdin/stdout pipes, and no per-frame process spawn.
/// The historic `min(ncpu, 8)` cap was a defence against unbounded
/// pipe-buffer / file-descriptor contention under the subprocess
/// implementation; that concern has evaporated, so the cap is removed
/// and we now run exactly `ncpu` workers (clamped to the number of
/// frames so we never spawn more workers than work items).
///
/// **Error model.** We propagate the first error encountered in any
/// worker. `std::thread::scope` guarantees all spawned threads have
/// finished before this function returns, so any workers still in flight
/// when the first error occurs will complete naturally (their `Vec<u8>`
/// allocations drop when their stack frame unwinds).
fn extract_per_frame_flac(
    video_path: &str,
    framerate_c_hz: u16,
    out_dir: &Path,
) -> Result<Vec<Vec<u8>>, String> {
    // 1. ffmpeg → continuous PCM S16LE stream on disk.
    let pcm_path = out_dir.join("audio.pcm");
    spawn_ffmpeg_to_pcm(video_path, &pcm_path)?;

    // 2. Read the whole stream into memory.
    let pcm_bytes = std::fs::read(&pcm_path)
        .map_err(|e| format!("read pcm {}: {e}", pcm_path.display()))?;
    let bytes_per_pair = (AUDIO_CHANNELS as usize) * 2; // 16-bit × 2 channels = 4
    if pcm_bytes.len() % bytes_per_pair != 0 {
        return Err(format!(
            "pcm size {} not multiple of {} (16-bit × {AUDIO_CHANNELS} channels)",
            pcm_bytes.len(),
            bytes_per_pair
        ));
    }
    let total_pairs = pcm_bytes.len() / bytes_per_pair;

    // 3. Slice into per-frame PCM windows.
    let spf = samples_per_video_frame(framerate_c_hz);
    let offsets = compute_pcm_frame_offsets(total_pairs, spf);

    // 4. Encode each slice via `flac` CLI in parallel across
    //    `min(ncpu, 8)` workers under `std::thread::scope`. See the
    //    fn-level doc comment for the wall-clock + FD-budget reasoning.
    let total_frames = offsets.len();

    // Run exactly `ncpu` workers (no historic `8` upper clamp — see the
    // fn-level doc comment for the FD/pipe-contention reasoning that no
    // longer applies under pure-Rust FLAC). Fall back to 4 if
    // `available_parallelism()` is unavailable (rare on sandboxed runners),
    // clamp to `total_frames.max(1)` so we never spawn more workers than
    // work items, and floor at 1 to avoid a degenerate N=0 configuration.
    let ncpu = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let n_workers = ncpu.min(total_frames.max(1)).max(1);
    let chunk_size = total_frames.div_ceil(n_workers).max(1);

    // Each worker is spawned inside `std::thread::scope`, whose lifetime
    // bound forbids `ScopedJoinHandle`s from escaping the closure. So we
    // spawn all workers, then *inside* the same closure join them into a
    // plain owned `Vec<(usize, Result<…>)>`. After `scope` returns, all
    // `ScopedJoinHandle`s have already been consumed by `.join()`, so the
    // outer `Vec` has no leftover `'scope` borrows. The handles were
    // pushed in ascending `lo` order, so the join iteration preserves the
    // original frame-index order.
    let worker_results: Vec<(usize, Result<Vec<Vec<u8>>, String>)> =
        std::thread::scope(|scope| {
            let mut lo = 0usize;
            let mut handles: Vec<(
                usize,
                std::thread::ScopedJoinHandle<'_, Result<Vec<Vec<u8>>, String>>,
            )> = Vec::new();
            while lo < total_frames {
                let hi = (lo + chunk_size).min(total_frames);
                let chunk_offsets = &offsets[lo..hi];
                // Each per-frame slice is a borrowed sub-range of
                // `pcm_bytes`. We rebind the borrow inside the worker
                // capture; `scope` outlives both `pcm_bytes` and
                // `offsets`, so the lifetime is sound.
                let chunk_pcm: &[u8] = &pcm_bytes;
                handles.push((
                    lo,
                    scope.spawn(move || -> Result<Vec<Vec<u8>>, String> {
                        let mut out = Vec::with_capacity(chunk_offsets.len());
                        for (i, (start, end)) in chunk_offsets.iter().enumerate() {
                            let pcm_slice = &chunk_pcm
                                [start * bytes_per_pair..end * bytes_per_pair];
                            match encode_pcm_to_flac(pcm_slice, AUDIO_SAMPLE_RATE) {
                                Ok(b) => out.push(b),
                                Err(e) => {
                                    return Err(format!(
                                        "flac-encode frame {}: {e}",
                                        lo + i
                                    ));
                                }
                            }
                        }
                        Ok(out)
                    }),
                ));
                lo = hi;
            }
            handles
                .into_iter()
                .map(|(lo, h)| {
                    (
                        lo,
                        h.join().unwrap_or_else(|_| {
                            Err(format!(
                                "flac worker thread panicked while encoding frames \
                                 starting at {lo}"
                            ))
                        }),
                    )
                })
                .collect()
        });

    // 5. Re-merge worker results in ascending `lo` order; propagate the
    //    first error from any worker (cleaner message than unwrapping
    //    every match by hand).
    let mut slices: Vec<Vec<u8>> = Vec::with_capacity(total_frames);
    for (_, r) in worker_results {
        slices.extend(r?);
    }
    Ok(slices)
}

// ── Path B: legacy flat-binary input ──────────────────────────────────────

fn run_pack_from_flat(
    video_path: &str,
    audio_path: Option<&str>,
    output_path: &str,
    width: u16,
    height: u16,
    framerate: u16,
    mode: u8,
) -> Result<u64, String> {
    let video_frames = read_prefixed_frames(video_path)
        .map_err(|e| format!("video input: {e}"))?;
    if video_frames.is_empty() {
        return Err("video input contains zero frames".into());
    }

    let audio_frames: Vec<Vec<u8>> = match audio_path {
        Some(path) => read_prefixed_frames(path).map_err(|e| format!("audio input: {e}"))?,
        None => vec![vec![]; video_frames.len()],
    };

    if audio_frames.len() != video_frames.len() {
        return Err(format!(
            "frame count mismatch: {} video frames vs {} audio frames",
            video_frames.len(),
            audio_frames.len()
        ));
    }

    let audio_codec = if audio_path.is_some() {
        AudioCodec::Flac
    } else {
        AudioCodec::None
    };

    let (compression, video_payloads): (CompressionType, Vec<Vec<u8>>) = match mode {
        0 => (CompressionType::Zlib, video_frames),
        1 => {
            let recompressed = video_frames
                .iter()
                .enumerate()
                .map(|(i, zlib_payload)| {
                    recompress_zstd(zlib_payload)
                        .map_err(|e| format!("frame {i}: zstd re-encode: {e}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            (CompressionType::Zstd, recompressed)
        }
        _ => return Err(format!("invalid mode: {mode} (must be 0 or 1)")),
    };

    let out_file = File::create(output_path)
        .map_err(|e| format!("cannot create '{output_path}': {e}"))?;
    let mut writer = BufWriter::new(out_file);

    let header = ZmbzHeader {
        width,
        height,
        framerate,
        compression,
        audio_codec,
    };
    header
        .write(&mut writer)
        .map_err(|e| format!("write header: {e}"))?;

    for (v, a) in video_payloads.iter().zip(audio_frames.iter()) {
        let block = FrameBlock {
            video_payload: v.clone(),
            audio_payload: a.clone(),
        };
        block
            .write(&mut writer)
            .map_err(|e| format!("write frame: {e}"))?;
    }

    writer
        .flush()
        .map_err(|e| format!("flush output: {e}"))?;

    Ok(video_payloads.len() as u64)
}

fn recompress_zstd(zlib_payload: &[u8]) -> Result<Vec<u8>, String> {
    let mut z = flate2::read::ZlibDecoder::new(zlib_payload);
    let mut raw = Vec::new();
    z.read_to_end(&mut raw)
        .map_err(|e| format!("zlib decompress: {e}"))?;

    zstd::encode_all(raw.as_slice(), 19).map_err(|e| format!("zstd compress: {e}"))
}

fn read_prefixed_frames(path: &str) -> Result<Vec<Vec<u8>>, String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let mut reader = BufReader::new(file);
    let mut frames: Vec<Vec<u8>> = Vec::new();

    loop {
        let size = match reader.read_u32::<LittleEndian>() {
            Ok(s) => s as usize,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(format!("read frame size: {e}")),
        };

        let mut payload = vec![0u8; size];
        if size > 0 {
            reader
                .read_exact(&mut payload)
                .map_err(|e| format!("read frame payload ({size} bytes): {e}"))?;
        }

        frames.push(payload);
    }

    Ok(frames)
}

// ── Temp directory with Drop cleanup ──────────────────────────────────────

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("{prefix}_{pid}_{nanos}"));
        std::fs::create_dir_all(&path).ok();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

// ── AVI RIFF chunk reader (LIST movi walker) ──────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fourcc {
    Video,
    Audio,
    Unknown(u32),
}

impl Fourcc {
    fn from_bytes(b: &[u8; 4]) -> Self {
        match b {
            b"00dc" | b"00db" => Fourcc::Video,
            b"01wb" | b"01dc" => Fourcc::Audio,
            _ => Fourcc::Unknown(u32::from_le_bytes(*b)),
        }
    }
}

/// Hard cap on a single AVI chunk payload. 1 GiB comfortably covers the
/// largest realistic single-frame 8K raw payload with margin to spare,
/// and rejects malformed / hostile `size` fields before we allocate.
const MAX_CHUNK_BYTES: usize = 1 << 30;

struct AviChunk {
    fourcc: Fourcc,
    payload: Vec<u8>,
}

/// Streaming reader for a single `LIST movi` inside an AVI/RIFF file.
///
/// Skips non-video chunks transparently. Honors 2-byte chunk alignment.
/// Stops cleanly at the end of `movi` (the trailing `idx1` index chunk
/// is therefore ignored).
struct AviChunkReader<R: Read + Seek> {
    inner: R,
    /// Bytes remaining in this LIST movi (LIST's payload size is the count of
    /// bytes after the LIST type fourcc).
    movi_remaining: u64,
}

impl<R: Read + Seek> AviChunkReader<R> {
    fn new(mut inner: R) -> Result<Self, String> {
        // RIFF <size> AVI
        let mut hdr = [0u8; 12];
        inner
            .read_exact(&mut hdr)
            .map_err(|e| format!("not an AVI: read header: {e}"))?;
        if &hdr[0..4] != b"RIFF" {
            return Err(format!(
                "not an AVI: missing RIFF magic, got {:?}",
                &hdr[0..4]
            ));
        }
        if &hdr[8..12] != b"AVI " {
            return Err(format!(
                "not an AVI: missing AVI magic, got {:?}",
                &hdr[8..12]
            ));
        }
        let form_size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;

        // Walk top-level chunks until we find LIST movi.
        let mut absolute: u64 = 12;
        let form_end = absolute
            .checked_add(form_size.saturating_sub(4))
            .ok_or_else(|| "AVI form_size overflow".to_string())?;

        while absolute < form_end {
            let mut tag = [0u8; 4];
            inner
                .read_exact(&mut tag)
                .map_err(|e| format!("AVI: read top-level tag: {e}"))?;
            let mut szb = [0u8; 4];
            inner
                .read_exact(&mut szb)
                .map_err(|e| format!("AVI: read top-level size: {e}"))?;
            let size = u32::from_le_bytes(szb) as u64;
            let padded = size + (size & 1);
            let chunk_total = 8 + padded;
            absolute += chunk_total;

            if &tag[..] == b"LIST" {
                let mut list_type = [0u8; 4];
                inner
                    .read_exact(&mut list_type)
                    .map_err(|e| format!("AVI: read list type: {e}"))?;
                if &list_type[..] == b"movi" {
                    let movi_remaining = padded.saturating_sub(4);
                    return Ok(Self {
                        inner,
                        movi_remaining,
                    });
                }
                let remaining = chunk_total - 12;
                inner
                    .seek(SeekFrom::Current(remaining as i64))
                    .map_err(|e| format!("AVI: seek past LIST tail: {e}"))?;
            } else {
                inner
                    .seek(SeekFrom::Current(padded as i64))
                    .map_err(|e| format!("AVI: skip past {tag:?}: {e}"))?;
            }
        }
        Err("AVI: no 'LIST movi' found".into())
    }

    fn next_chunk(&mut self) -> Result<Option<AviChunk>, String> {
        loop {
            if self.movi_remaining == 0 {
                return Ok(None);
            }

            let mut tag = [0u8; 4];
            match self.inner.read_exact(&mut tag) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(e) => return Err(format!("AVI: read chunk tag: {e}")),
            }
            let mut szb = [0u8; 4];
            self.inner
                .read_exact(&mut szb)
                .map_err(|e| format!("AVI: read chunk size: {e}"))?;
            let size = u32::from_le_bytes(szb) as usize;
            if size > MAX_CHUNK_BYTES {
                return Err(format!(
                    "AVI: chunk size {size} exceeds {MAX_CHUNK_BYTES}-byte safety cap (likely malformed)"
                ));
            }
            let padded = size + (size & 1);
            let fourcc = Fourcc::from_bytes(&tag);

            let mut payload = vec![0u8; size];
            if size > 0 {
                self.inner
                    .read_exact(&mut payload)
                    .map_err(|e| format!("AVI: read chunk payload ({size} bytes): {e}"))?;
            }
            if padded > size {
                let mut pad = [0u8; 1];
                let _ = self.inner.read_exact(&mut pad);
            }
            let consumed = 8u64 + padded as u64;
            self.movi_remaining = self.movi_remaining.saturating_sub(consumed);

            match fourcc {
                Fourcc::Unknown(_) => continue, // transparently skip
                _ => return Ok(Some(AviChunk { fourcc, payload })),
            }
        }
    }
}

fn write_zmbz_from_avi(
    avi_path: &Path,
    output_path: &str,
    width: u16,
    height: u16,
    framerate: u16,
    mode: u8,
    audio_codec: AudioCodec,
    audio_slices: &[Vec<u8>],
) -> Result<u64, String> {
    let f = File::open(avi_path)
        .map_err(|e| format!("open temp avi '{}': {e}", avi_path.display()))?;
    let mut avi = AviChunkReader::new(BufReader::new(f))?;

    let out_file = File::create(output_path)
        .map_err(|e| format!("cannot create '{output_path}': {e}"))?;
    let mut writer = BufWriter::new(out_file);

    let compression = match mode {
        0 => CompressionType::Zlib,
        1 => CompressionType::Zstd,
        _ => return Err(format!("invalid mode: {mode} (must be 0 or 1)")),
    };

    ZmbzHeader {
        width,
        height,
        framerate,
        compression,
        audio_codec,
    }
    .write(&mut writer)
    .map_err(|e| format!("write header: {e}"))?;

    let mut frame_count: u64 = 0;

    loop {
        let chunk = match avi.next_chunk() {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(e) => return Err(format!("avi parse: {e}")),
        };
        match chunk.fourcc {
            Fourcc::Video => {
                let video_payload = match mode {
                    0 => chunk.payload,
                    1 => recompress_zstd(&chunk.payload)
                        .map_err(|e| format!("frame {frame_count}: zstd re-encode: {e}"))?,
                    _ => unreachable!(),
                };
                // Strict per-frame pairing: index-keyed lookup, NOT a
                // pending-buffer accumulator. If audio_slices is shorter
                // than video frames, the trailing video chunks get empty
                // audio. The matching warnings surface from
                // run_pack_from_video before we get here.
                let audio_payload = audio_slices
                    .get(frame_count as usize)
                    .cloned()
                    .unwrap_or_default();
                FrameBlock {
                    video_payload,
                    audio_payload,
                }
                .write(&mut writer)
                .map_err(|e| format!("write frame {frame_count}: {e}"))?;
                frame_count += 1;
            }
            Fourcc::Audio => {
                // The ZMBV video ffmpeg pipeline always passes -an, so
                // reaching this branch means ffmpeg emitted an audio chunk
                // anyway (very rare; some muxers force a stream header).
                // We treat that header as a no-op signal and discard it.
                eprintln!(
                    "[zmbv-pack] warning: AVI contained audio chunk despite -an; \
                     ignoring (audio came from per-frame FLAC slices)"
                );
            }
            Fourcc::Unknown(_) => unreachable!(
                "AviChunkReader::next_chunk filters Unknown fourccs before returning"
            ),
        }
    }

    writer.flush().map_err(|e| format!("flush: {e}"))?;
    Ok(frame_count)
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp_path(prefix: &str) -> PathBuf {
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "zmbv_pack_test_{prefix}_{pid}_{nanos}"
        ))
    }

    // ── framerate math ────────────────────────────────────────────────────

    #[test]
    fn framerate_integer() {
        assert_eq!(framerate_ratio_to_centi_hz(50, 1).unwrap(), 5000);
        assert_eq!(framerate_ratio_to_centi_hz(60, 1).unwrap(), 6000);
        assert_eq!(framerate_ratio_to_centi_hz(25, 1).unwrap(), 2500);
    }

    #[test]
    fn framerate_ntsc_round_half_up() {
        assert_eq!(framerate_ratio_to_centi_hz(30000, 1001).unwrap(), 2997);
        assert_eq!(framerate_ratio_to_centi_hz(24000, 1001).unwrap(), 2398);
    }

    #[test]
    fn framerate_rejects_zero() {
        assert!(framerate_ratio_to_centi_hz(0, 1).is_err());
        assert!(framerate_ratio_to_centi_hz(50, 0).is_err());
    }

    #[test]
    fn framerate_rejects_overflow() {
        assert!(framerate_ratio_to_centi_hz(1_000_000, 1).is_err());
    }

    #[test]
    fn parse_frame_rate_string() {
        assert_eq!(parse_frame_rate_str("50/1").unwrap(), (50, 1));
        assert_eq!(parse_frame_rate_str("30000/1001").unwrap(), (30000, 1001));
        assert_eq!(parse_frame_rate_str("60").unwrap(), (60, 1));
        assert!(parse_frame_rate_str("0/1").is_err());
        assert!(parse_frame_rate_str("-5").is_err());
    }

    #[test]
    fn parse_frame_rate_rejects_zero_components() {
        assert!(parse_frame_rate_str("0/50").is_err());
        assert!(parse_frame_rate_str("50/0").is_err());
    }

    // ── samples-per-video-frame math ──────────────────────────────────────

    #[test]
    fn spf_5012c_hz_is_880() {
        // 50.12 Hz → 44100 * 100 / 5012 round-half-up = 880
        // (43100 * 100 + 5012/2) / 5012 = 4410000 + 2506 / 5012 ≈ 879.5
        // round-half-up = 880
        assert_eq!(samples_per_video_frame(5012), 880);
    }

    #[test]
    fn spf_6000c_hz_is_735() {
        // 60 Hz exact: 4410000 / 6000 = 735 exactly
        assert_eq!(samples_per_video_frame(6000), 735);
    }

    #[test]
    fn spf_2997c_hz_is_1471() {
        // NTSC 29.97 Hz → 44_100 * 100 / 2997 round-half-up:
        //   numerator  = 4_411_498; denominator = 2997
        //   floor       = 1471 (residual 2_911)
        //   ceiling     = 1472 (overshoot by 86)
        // round-half-up: 4_411_498 ÷ 2997 = 1471.something < 1471.5 → 1471
        assert_eq!(samples_per_video_frame(2997), 1471);
    }

    // ── pure-Rust FLAC encoder (encode_pcm_to_flac) ──────────────────────

    /// Build a known PCM S16LE stereo slice: a sine wave at `freq_hz`
    /// for `stereo_pairs` sample-frames, at the given `sample_rate`.
    /// Both channels carry the same sample (mono source material) so
    /// inter-channel prediction collapses the bitstream nicely.
    fn build_sine_s16le(stereo_pairs: usize, freq_hz: f32, sample_rate: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(stereo_pairs * 4);
        for i in 0..stereo_pairs {
            let t = i as f32 / sample_rate as f32;
            let s = (f32::sin(2.0 * std::f32::consts::PI * freq_hz * t) * 16_384.0) as i16;
            out.extend_from_slice(&s.to_le_bytes());
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    /// Round-trip the pure-Rust FLAC encoder on a known PCM input. This
    /// is the safety net for the subprocess-removal change: if a future
    /// refactor silently breaks the audio path, this test fails.
    #[test]
    fn encode_pcm_to_flac_produces_valid_flac_stream() {
        // 100 ms × 44.1 kHz = 4 410 stereo pairs = 17 640 PCM bytes.
        let pcm = build_sine_s16le(4_410, 440.0, AUDIO_SAMPLE_RATE);
        assert_eq!(pcm.len(), 4_410 * 4);

        let flac = encode_pcm_to_flac(&pcm, AUDIO_SAMPLE_RATE)
            .expect("encode_pcm_to_flac should succeed on a non-empty PCM slice");

        assert!(!flac.is_empty(), "FLAC stream is empty");
        // FLAC streams always begin with the "fLaC" magic bytes.
        assert_eq!(&flac[0..4], b"fLaC", "missing FLAC magic in encoder output");
        // A 17.6 KB PCM sine should compress to well under half its size;
        // the floor of 100 bytes is a sanity check that we actually
        // produced some output (rather than an empty success path).
        assert!(
            flac.len() < pcm.len(),
            "FLAC output {} bytes >= PCM input {} bytes (no compression!)",
            flac.len(),
            pcm.len()
        );
        assert!(flac.len() > 100, "FLAC output suspiciously small: {} bytes", flac.len());
    }

    // ── PCM frame-offset slicing math ──────────────────────────────────────

    #[test]
    fn pcm_offsets_exact_multiple() {
        // 2640 pairs / 880 spf  →  3 contiguous frames
        let r = compute_pcm_frame_offsets(2640, 880);
        assert_eq!(r, vec![(0, 880), (880, 1760), (1760, 2640)]);
    }

    #[test]
    fn pcm_offsets_with_short_tail() {
        // 1000 pairs / 880 spf  → 2 frames; the last shares leftover
        let r = compute_pcm_frame_offsets(1000, 880);
        assert_eq!(r, vec![(0, 880), (880, 1000)]);
    }

    #[test]
    fn pcm_offsets_empty_input() {
        assert!(compute_pcm_frame_offsets(0, 880).is_empty());
    }

    #[test]
    fn pcm_offsets_no_overlap_no_gap() {
        // Verify offsets are monotonic and non-overlapping.
        let r = compute_pcm_frame_offsets(5000, 880);
        assert!(!r.is_empty());
        let mut prev = 0usize;
        for (s, e) in &r {
            assert_eq!(*s, prev, "offsets must be contiguous");
            assert!(e > s, "offsets must be non-empty");
            prev = *e;
        }
    }

    // ── AVI chunk reader (synthetic fixture) ──────────────────────────────

    /// Build a minimal valid AVI in memory: RIFF header → LIST hdrl (empty)
    /// → LIST movi containing the supplied (fourcc, payload) chunks.
    fn build_avi(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut movi_content: Vec<u8> = Vec::new();
        for (fourcc, payload) in chunks {
            movi_content.extend_from_slice(*fourcc);
            movi_content.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            movi_content.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                movi_content.push(0);
            }
        }
        let mut movi_list: Vec<u8> = Vec::new();
        movi_list.extend_from_slice(b"LIST");
        movi_list.extend_from_slice(&((movi_content.len() + 4) as u32).to_le_bytes());
        movi_list.extend_from_slice(b"movi");
        movi_list.extend_from_slice(&movi_content);

        let mut hdrl_list: Vec<u8> = Vec::new();
        hdrl_list.extend_from_slice(b"LIST");
        hdrl_list.extend_from_slice(&4u32.to_le_bytes());
        hdrl_list.extend_from_slice(b"hdrl");

        let body: Vec<u8> = {
            let mut v = Vec::new();
            v.extend_from_slice(&hdrl_list);
            v.extend_from_slice(&movi_list);
            v
        };
        let mut avi: Vec<u8> = Vec::new();
        avi.extend_from_slice(b"RIFF");
        avi.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        avi.extend_from_slice(b"AVI ");
        avi.extend_from_slice(&body);
        avi
    }

    fn parse_all_chunks(input: &[u8]) -> Vec<AviChunk> {
        let cursor = std::io::Cursor::new(input);
        let mut reader = AviChunkReader::new(cursor).unwrap();
        let mut out = Vec::new();
        while let Some(c) = reader.next_chunk().unwrap() {
            out.push(c);
        }
        out
    }

    #[test]
    fn avi_reader_videos_only() {
        let avi = build_avi(&[
            (b"00dc", &[0xDE, 0xAD, 0xBE, 0xEF]),
            (b"00dc", &[0x01, 0x02, 0x03, 0x04]),
            (b"00dc", &[0xCA, 0xFE]),
        ]);
        let chunks = parse_all_chunks(&avi);
        assert_eq!(chunks.len(), 3);
        for c in &chunks {
            assert_eq!(c.fourcc, Fourcc::Video);
        }
        assert_eq!(chunks[0].payload, vec![0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(chunks[1].payload, vec![0x01, 0x02, 0x03, 0x04]);
        assert_eq!(chunks[2].payload, vec![0xCA, 0xFE]);
    }

    #[test]
    fn avi_reader_skips_unknown_chunks() {
        let avi = build_avi(&[
            (b"JUNK", &[1, 2, 3]),
            (b"00dc", &[0xAA]),
            (b"00db", &[0xBB, 0xCC]),
            (b"NONE", &[7, 8, 9, 10]),
            (b"00dc", &[0xDD]),
        ]);
        let chunks = parse_all_chunks(&avi);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].payload, vec![0xAA]);
        assert_eq!(chunks[1].payload, vec![0xBB, 0xCC]);
        assert_eq!(chunks[2].payload, vec![0xDD]);
    }

    #[test]
    fn avi_reader_pads_odd_payloads() {
        let avi = build_avi(&[(b"00dc", &[0x42]), (b"00dc", &[0x43])]);
        let chunks = parse_all_chunks(&avi);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].payload, vec![0x42]);
        assert_eq!(chunks[1].payload, vec![0x43]);
    }

    #[test]
    fn avi_reader_video_and_audio() {
        let avi = build_avi(&[
            (b"00dc", &[1, 2]),
            (b"01wb", &[3, 4]),
            (b"00dc", &[5, 6]),
            (b"01wb", &[7, 8]),
        ]);
        let chunks = parse_all_chunks(&avi);
        assert_eq!(chunks.len(), 4);
        assert_eq!(chunks[0].fourcc, Fourcc::Video);
        assert_eq!(chunks[1].fourcc, Fourcc::Audio);
        assert_eq!(chunks[2].fourcc, Fourcc::Video);
        assert_eq!(chunks[3].fourcc, Fourcc::Audio);
    }

    #[test]
    fn avi_reader_rejects_non_avi() {
        let mut bad = Vec::new();
        bad.extend_from_slice(b"XXXX");
        bad.extend_from_slice(&100u32.to_le_bytes());
        bad.extend_from_slice(b"AVI ");
        let cursor = std::io::Cursor::new(bad);
        assert!(AviChunkReader::new(cursor).is_err());
    }

    // ── dispatch: mutual exclusion ────────────────────────────────────────

    #[test]
    fn dispatch_rejects_no_input_at_all() {
        let r = run_pack_dispatch(None, None, None, "ignored.zmbz", None, None, None, false, 0);
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("must supply"));
    }

    #[test]
    fn dispatch_rejects_bad_mode() {
        let r = run_pack_dispatch(
            None, Some("unused"), None, "ignored.zmbz",
            Some(320), Some(200), Some(5000), false, 2,
        );
        assert!(r.is_err());
    }

    // ── legacy flat-binary path: round-trip & resolution validation ────────

    fn write_prefixed_chunks(chunks: &[&[u8]]) -> Vec<u8> {
        let mut buf = Vec::new();
        for chunk in chunks {
            buf.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            buf.extend_from_slice(chunk);
        }
        buf
    }

    #[test]
    fn pack_and_verify_round_trip() {
        let video_frames: Vec<&[u8]> = vec![&[0xAA; 16], &[0xBB; 32], &[0xCC; 8]];
        let audio_frames: Vec<&[u8]> = vec![&[0x01; 4], &[0x02; 4], &[0x03; 4]];

        let video_bin = write_prefixed_chunks(&video_frames);
        let audio_bin = write_prefixed_chunks(&audio_frames);

        let video_path = tmp_path("video").to_string_lossy().into_owned();
        let audio_path = tmp_path("audio").to_string_lossy().into_owned();
        let output_path = tmp_path("out").to_string_lossy().into_owned();

        std::fs::write(&video_path, &video_bin).unwrap();
        std::fs::write(&audio_path, &audio_bin).unwrap();

        let r = run_pack_dispatch(
            None,
            Some(&video_path),
            Some(&audio_path),
            &output_path,
            Some(320), Some(200), Some(6000),
            false, 0,
        )
        .unwrap();
        assert_eq!(r.0, 320);
        assert_eq!(r.1, 200);
        assert_eq!(r.2, 6000);
        assert_eq!(r.3, 3);

        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbzReader::new(file).unwrap();

        assert_eq!(reader.header().width, 320);
        assert_eq!(reader.header().height, 200);
        assert_eq!(reader.header().framerate, 6000);
        assert_eq!(reader.header().compression, CompressionType::Zlib);
        assert_eq!(reader.header().audio_codec, AudioCodec::Flac);

        for (i, expected_video) in video_frames.iter().enumerate() {
            let frame = reader.next_frame().unwrap().unwrap();
            assert_eq!(&frame.video_payload, expected_video);
            assert_eq!(&frame.audio_payload, audio_frames[i]);
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn pack_video_only() {
        let video_frames: Vec<&[u8]> = vec![&[0x11; 10], &[0x22; 20]];
        let video_bin = write_prefixed_chunks(&video_frames);
        let video_path = tmp_path("video_only").to_string_lossy().into_owned();
        let output_path = tmp_path("out_only").to_string_lossy().into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();

        let r = run_pack_dispatch(
            None,
            Some(&video_path),
            None,
            &output_path,
            Some(640), Some(480), Some(3000),
            false, 0,
        )
        .unwrap();
        assert_eq!(r.3, 2);

        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbzReader::new(file).unwrap();
        assert_eq!(reader.header().audio_codec, AudioCodec::None);
        for expected in &video_frames {
            let frame = reader.next_frame().unwrap().unwrap();
            assert_eq!(&frame.video_payload, expected);
            assert!(frame.audio_payload.is_empty());
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn mismatched_frame_counts() {
        let video_path = tmp_path("mv").to_string_lossy().into_owned();
        let audio_path = tmp_path("ma").to_string_lossy().into_owned();
        std::fs::write(&video_path, &write_prefixed_chunks(&[&[1u8; 4], &[2u8; 4]])).unwrap();
        std::fs::write(&audio_path, &write_prefixed_chunks(&[&[3u8; 4]])).unwrap();
        let r = run_pack_dispatch(
            None,
            Some(&video_path),
            Some(&audio_path),
            "/tmp/should_not_exist.zmbz",
            Some(100), Some(100), Some(1000),
            false, 0,
        );
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("frame count mismatch"));
    }

    #[test]
    fn read_empty_flat_binary() {
        let empty_path = tmp_path("empty").to_string_lossy().into_owned();
        std::fs::write(&empty_path, &[]).unwrap();
        let frames = read_prefixed_frames(&empty_path).unwrap();
        assert!(frames.is_empty());
    }

    // ── validate 320×200 / 320×240 / 384×272 round-trip ──────────────────

    fn build_16bpp_test_frames(count: u8, w: u16, h: u16) -> Vec<Vec<u8>> {
        let pixel_count = w as usize * h as usize;
        (0..count)
            .map(|f| {
                let mut raw = vec![0x01u8];
                for pi in 0..pixel_count {
                    let v = (f as usize * 17 + pi) & 0xFF;
                    let px: u16 = ((v as u16) << 8) | (v as u16);
                    raw.extend_from_slice(&px.to_le_bytes());
                }
                let mut e =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(&raw).unwrap();
                e.finish().unwrap()
            })
            .collect()
    }

    fn validate_resolution(name: &str, w: u16, h: u16) {
        let frame_count: u8 = 5;
        let video_frames = build_16bpp_test_frames(frame_count, w, h);

        let video_bin = {
            let mut buf = Vec::new();
            for f in &video_frames {
                buf.extend_from_slice(&(f.len() as u32).to_le_bytes());
                buf.extend_from_slice(f);
            }
            buf
        };

        let video_path = tmp_path(&format!("validate_{name}")).to_string_lossy().into_owned();
        let output_path = tmp_path(&format!("validate_{name}_out"))
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();

        let count = run_pack_from_flat(&video_path, None, &output_path, w, h, 6000, 0).unwrap();
        assert_eq!(count, frame_count as u64, "{name}: frame count");

        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbzReader::new(file).unwrap();
        assert_eq!(reader.header().width, w, "{name}: width");
        assert_eq!(reader.header().height, h, "{name}: height");

        let mut decoder = zmbv_core::ZmbvDecoder::new(w, h, 16);
        for fi in 0..frame_count as usize {
            let block = reader.next_frame().unwrap().unwrap();
            assert_eq!(&block.video_payload, &video_frames[fi]);
            let decoded = decoder
                .decode(&block.video_payload, CompressionType::Zlib)
                .unwrap();
            assert_eq!(decoded.width, w);
            assert_eq!(decoded.height, h);
            assert_eq!(decoded.pixels.len(), w as usize * h as usize * 4);
        }
        assert!(reader.next_frame().unwrap().is_none(), "{name}: EOF");
    }

    #[test]
    fn validate_320x200() {
        validate_resolution("320x200", 320, 200);
    }

    #[test]
    fn validate_320x240() {
        validate_resolution("320x240", 320, 240);
    }

    #[test]
    fn validate_384x272() {
        validate_resolution("384x272", 384, 272);
    }

    // ── decode consistency: idempotent ────────────────────────────────────

    #[test]
    fn decode_consistency() {
        let frames = build_16bpp_test_frames(3, 64, 48);

        let mut decoder = zmbv_core::ZmbvDecoder::new(64, 48, 16);
        let pass1: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| decoder.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();

        let mut decoder2 = zmbv_core::ZmbvDecoder::new(64, 48, 16);
        let pass2: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| decoder2.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();

        assert_eq!(pass1, pass2);

        let mut decoder3 = zmbv_core::ZmbvDecoder::new(64, 48, 16);
        let pass3: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| decoder3.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();
        assert_eq!(pass1, pass3, "third pass must equal first pass");
    }

    // ── Optional integration: reference AVI (skips if file missing) ───────

    // --- Optional integration: reference AVIs (no-op if file missing) ---

    /// Recognised reference-capture paths. Tests that depend on real
    /// demoscene fixtures walk this list; missing entries cause an early
    /// `[skip]` rather than a hard failure so the suite stays green on
    /// fresh checkouts / CI machines without fixtures.
    const REFERENCE_AVIS: &[&str] = &[
        "/path/to/checkout",
        "/path/to/checkout",
        "/path/to/checkout",
    ];

    /// Returns true if `ffmpeg` AND `ffprobe` are both invocable on PATH.
    fn ffmpeg_probe_available() -> bool {
        let ok_ffmpeg = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-version"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let ok_ffprobe = Command::new("ffprobe")
            .args(["-hide_banner", "-loglevel", "error", "-version"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        ok_ffmpeg && ok_ffprobe
    }

    /// Read `nb_read_frames` from the first video stream via `ffprobe`.
    /// Using `-count_frames` forces an actual demux pass so the value
    /// reflects real frame count rather than a possibly-missing container
    /// index entry.
    fn ffprobe_nb_frames(avi: &Path) -> Option<u64> {
        let out = Command::new("ffprobe")
            .args([
                "-v", "error",
                "-select_streams", "v:0",
                "-count_frames",
                "-show_entries", "stream=nb_read_frames",
                "-of", "csv=p=0",
            ])
            .arg(avi)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }

    /// Heuristic ZMBV bits-per-pixel picker for fixtures that don't carry
    /// the codec info in their filename. Legacy DOSBox captures default
    /// to 16 bpp; synth-generated AVIs from `-pix_fmt bgra` are 32 bpp.
    fn infer_bpp_for(avi_path: &str) -> u8 {
        let lower = avi_path.to_lowercase();
        if lower.contains("synth") {
            32
        } else {
            16
        }
    }

    /// Common pack -> info round-trip -> ZMBV decode -> drift-check
    /// assertions that any input AVI path must pass. When the input is
    /// missing, or ffmpeg/ffprobe/flac aren't on PATH, the function
    /// prints a `[skip]` line and returns silently so this can run in CI
    /// without fixtures.
    fn common_ingest_round_trip(avi_path: &str, expect_audio: bool) {
        if !Path::new(avi_path).exists() {
            eprintln!("[skip] input AVI not present at {avi_path}");
            return;
        }
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not available on PATH");
            return;
        }
        // `flac` CLI is no longer required at runtime — the per-frame FLAC
        // audio extraction uses the pure-Rust `flacenc` crate directly.
        // The `expect_audio` flag therefore only affects the dispatch
        // behaviour (audio on vs off), not any external tool invocation.

        // Step 1: pack ingests the AVI via --from-video (Mode 0).
        let zmbz_path = tmp_path("ingest").to_string_lossy().into_owned() + ".zmbz";
        let pack_res = run_pack_from_video(
            avi_path,
            &zmbz_path,
            /* mode */ 0,
            /* no_audio */ !expect_audio,
        );
        pack_res.expect("ingest of reference AVI failed");

        // Step 2: same-machine round-trip via the `info`-equivalent path:
        //         open with ZmbzReader and dump header fields.
        let f = File::open(&zmbz_path).expect("open .zmbz");
        let mut reader = ZmbzReader::new(f).expect("parse .zmbz header");
        let h = reader.header().clone();
        assert!(h.width > 0, "width came back as 0 -- metadata corrupted");
        assert!(h.height > 0, "height came back as 0 -- metadata corrupted");
        assert!(h.framerate > 0, "framerate came back as 0 -- metadata corrupted");
        assert_eq!(
            h.compression,
            CompressionType::Zlib,
            "Mode 0 should leave Zlib passthrough"
        );
        assert_eq!(
            h.audio_codec,
            if expect_audio {
                AudioCodec::Flac
            } else {
                AudioCodec::None
            },
            "audio codec byte should reflect --no-audio"
        );

        // Step 3: full decode round-trip -- every AviChunk's ZMBV payload
        //         must decode cleanly into a (width x height x RGBA) frame.
        //         A failure here is a real correctness bug in either the
        //         pack ingest, the AVI reader, or the ZMBV decoder.
        //
        //         NOTE: we deliberately do NOT compare consecutive frames'
        //         pixels to each other. Real demoscene captures have
        //         motion, so frame N != frame N+1 in general. The "no
        //         drift" guarantee is enforced by the cross-reference
        //         against `ffprobe nb_read_frames` below, plus the per-
        //         frame decode-success check here.
        let bpp = infer_bpp_for(avi_path);
        let mut decoder = zmbv_core::ZmbvDecoder::new(h.width, h.height, bpp);
        let mut decoded_count: u64 = 0;
        let mut saw_nonzero = false;
        while let Some(frame) = reader.next_frame().expect("next_frame read") {
            let decoded = decoder
                .decode(&frame.video_payload, h.compression)
                .unwrap_or_else(|e| {
                    panic!(
                        "frame {decoded_count} decode failed (bpp={bpp}, src={avi_path}): {e:?}; \
                         consider tweaking `infer_bpp_for` for this fixture or \
                         investigating the ZMBV ingest pipeline"
                    )
                });
            assert_eq!(decoded.width, h.width);
            assert_eq!(decoded.height, h.height);
            assert_eq!(
                decoded.pixels.len(),
                h.width as usize * h.height as usize * 4
            );
            if decoded.pixels.iter().any(|p| *p != 0) {
                saw_nonzero = true;
            }
            decoded_count += 1;
        }

        // Step 4: cross-reference against ffprobe's actual frame count.
        //         THIS is the canonical "no drift" assertion: the count
        //         of ZMBV chunks we packed must match ffprobe's view of
        //         the source AVI frame count.
        let avi_nb = ffprobe_nb_frames(Path::new(avi_path))
            .unwrap_or_else(|| panic!("ffprobe nb_frames failed for {avi_path}"));
        assert_eq!(
            decoded_count, avi_nb,
            ".zmbz frame count ({decoded_count}) != ffprobe nb_read_frames ({avi_nb}) -- DRIFT"
        );
        assert!(saw_nonzero, "decoded pixels were all zero -- ingest corrupt");
        assert!(
            decoded_count > 0,
            "ingest produced 0 frames for {avi_path}"
        );
    }

    #[test]
    #[ignore]
    fn ingest_reference_dope_003_avi() {
        common_ingest_round_trip(REFERENCE_AVIS[0], /* expect_audio */ true);
    }

    #[test]
    #[ignore]
    fn ingest_reference_squeezed_007_avi() {
        common_ingest_round_trip(REFERENCE_AVIS[1], /* expect_audio */ true);
    }

    #[test]
    #[ignore]
    fn ingest_reference_xtal_004_avi() {
        common_ingest_round_trip(REFERENCE_AVIS[2], /* expect_audio */ true);
    }

    // --- End-to-end integration: synthetic AVI via ffmpeg lavfi -----------
    //
    // Generates a 5-frame solid-blue 320x200@50 Hz AVI in a TempDir, then
    // runs the same pack -> info -> decode -> drift-check pipeline we use
    // on reference captures. Crucial: this test runs WITHOUT needing any
    // reference .avi on disk, so `cargo test -p zmbv-pack -- --ignored`
    // exercises the real ffmpeg ingest path even on fresh CI machines.

    #[test]
    #[ignore]
    fn synth_avi_pack_round_trip_no_drift() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbv-pack-synth");
        let avi_in = staging.path.join("synth.avi");
        // Also write the .zmbz beside the synth .avi so the helper's
        // (avi_in, output.zmbz) naming works.
        let zmbz_out = avi_in.with_extension("zmbz");

        // 0.1 s * 50 Hz = 5 frames of solid blue (bgra 32-bpp).
        let synth = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostats",
                "-f", "lavfi",
                "-i", "color=c=blue:s=320x200:r=50:d=0.1",
                "-c:v", "zmbv",
                "-pix_fmt", "bgra",
                "-an",
                "-f", "avi",
            ])
            .arg(&avi_in)
            .output();
        match synth {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                eprintln!(
                    "[skip] synth ffmpeg failed:\n{}",
                    String::from_utf8_lossy(&o.stderr)
                );
                return;
            }
            Err(e) => {
                eprintln!("[skip] synth ffmpeg: {e}");
                return;
            }
        }

        // Drive the helper against the synth fixture. `infer_bpp_for` keys
        // off the substring "synth" in the path, picking 32 bpp at decode.
        let avi_str = avi_in.to_str().expect("ascii path");
        common_ingest_round_trip(avi_str, /* expect_audio */ false);

        // Pixel-level sanity: synth is solid blue in RGBA pixel layout.
        run_pack_from_video(avi_str, zmbz_out.to_str().unwrap(), 0, true)
            .expect("re-pack synth");
        let f = File::open(&zmbz_out).unwrap();
        let mut reader = ZmbzReader::new(f).unwrap();
        let h = reader.header().clone();
        let mut decoder = zmbv_core::ZmbvDecoder::new(h.width, h.height, 32);
        while let Some(frame) = reader.next_frame().unwrap() {
            let decoded = decoder
                .decode(&frame.video_payload, h.compression)
                .unwrap();
            let p = &decoded.pixels;
            assert!(p.len() >= 4);
            assert_eq!(p[2], 255, "blue B channel must be 255, got {}", p[2]);
            assert!(p[0] < 5, "blue R should be ~0, got {}", p[0]);
            assert!(p[1] < 5, "blue G should be ~0, got {}", p[1]);
            assert_eq!(p[3], 255, "alpha must be 255, got {}", p[3]);
        }
    }
}
