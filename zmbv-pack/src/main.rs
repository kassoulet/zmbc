use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use byteorder::{LittleEndian, ReadBytesExt};
use clap::{Parser, Subcommand};
use crc32c::crc32c_append;
use flacenc::bitsink::ByteSink;
use flacenc::component::BitRepr;
use flacenc::config::Encoder;
use flacenc::error::Verify;
use flacenc::source::MemSource;
use zmbv_core::{
    AudioCodec, CompressionType, FrameBlock, FrameFlags, Framerate, HeaderFlags, IndexEntry,
    PixelFormat, SeekableZmbzReader, Trailer, ZmbzHeader, ZmbzReader, FOOTER_MAGIC, HEADER_SIZE,
    TRAILER_SIZE,
};

// ── Shared `line!` macro ──────────────────────────────────────────────────
//
// Shorthand for `writeln!(w, ...)` with a `String` error mapping.
// Used by the `Info` subcommand's `run_info_basic` and
// `run_info_footer_details` paths so every legend / per-field /
// banner line goes through the same `&mut W: Write` writer and
// tests can swap in a `Vec<u8>` to lock the printed surface.
//
// **Why `$w:expr` and not a free `w` identifier:** `macro_rules!`
// at module scope resolves free identifiers in the macro's
// definition scope, NOT the call site's scope. If the macro body
// just used `w`, it would be looked up in module scope (where no
// `w` exists) and the build would fail with "not found in this
// scope". Passing `w` as the first argument makes the writer
// resolution happen at the call site, where the function's
// `w: &mut W` parameter is in scope.
//
// Module-scope `macro_rules!` is automatically visible to all
// subsequent items in this module — no `pub(crate) use` needed.
macro_rules! line {
    ($w:expr, $($args:tt)*) => {
        writeln!($w, $($args)*).map_err(|e| format!("write: {e}"))?
    }
}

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
        /// width / height / framerate / pixel format / audio.
        #[arg(
            short = 'V',
            long = "from-video",
            value_name = "VIDEO",
            conflicts_with = "input"
        )]
        from_video: Option<String>,

        /// Flat binary of size-prefixed ZMBV zlib chunks (legacy / advanced;
        /// used by unit tests). Each chunk is `[u32 LE size][payload]`.
        /// Required unless --from-video is set.
        #[arg(short, long, value_name = "BIN", conflicts_with = "from_video")]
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

        /// Framerate as ``num/den`` (e.g. ``5012/100`` for 50.12 Hz or
        /// ``30000/1001`` for NTSC). Required only with `--input`.
        #[arg(long, value_name = "NUM/DEN")]
        framerate: Option<String>,

        /// Flat binary of size-prefixed FLAC audio slices, each paired
        /// one-to-one with the video frames supplied via `--input`.
        /// Mutually exclusive with --from-video.
        #[arg(short, long, conflicts_with = "from_video")]
        audio: Option<String>,

        /// Suppress audio extraction when using `--from-video`.
        #[arg(long, conflicts_with = "from_video")]
        no_audio: bool,

        /// Compression mode: 0 = zlib pass-through, 1 = zstd re-encode.
        #[arg(short = 'm', long, default_value = "0")]
        mode: u8,

        /// Suppress footer-index emission (default = on). Without the
        /// footer, downstream consumers cannot use random-access
        /// `seek_to_frame` on the resulting .zmbz. Useful only when the
        /// target is pipe-to-transcode or when matching a legacy
        /// pre-footer writer.
        #[arg(long)]
        no_footer_index: bool,

        /// Override the per-frame container keyframe flag with a
        /// regular GOP pattern (every Nth frame keyframe=true at the
        /// container, in-between frames keyframe=false).
        ///
        /// **Affects `--input` only.** The legacy `--input` path
        /// supplies size-prefixed inner ZMBV payloads whose actual
        /// keyframe distribution is undefined; this flag gives the
        /// caller a deterministic seek-index layout.
        ///
        /// Ignored for `--from-video`: ffmpeg's natural GOP determines
        /// the inner keyframe distribution and arbitrarily overriding
        /// the container flag would break `SeekableZmbzReader::seek_to_frame`
        /// (seek lands on a container-K whose inner body is a delta
        /// chunk → `NoKeyframeYet`).
        ///
        /// With N > 0 the inner chunks are written **verbatim** —
        /// the decoder still uses the inner ZMBV flags byte for actual
        /// decoding, this flag controls only the container-layer
        /// keyframe bit (and therefore the seek index).
        /// Default 0 = no override.
        #[arg(long, value_name = "N", default_value = "0")]
        keyframe_interval: usize,
    },

    /// Display header info for a .zmbz file.
    Info {
        /// Path to the .zmbz file.
        #[arg(short, long)]
        input: String,

        /// Print parsed footer index — total entries, keyframe indices,
        /// per-frame byte offsets, and the trailer's stream CRC-32C.
        /// The CRC is also recomputed from a fresh header+frame walk
        /// and compared against the trailer-stored value so one-shot
        /// corruption invisible to the per-frame CRC (or to the header
        /// alone) surfaces as a clear `[MISMATCH]` line.
        #[arg(long)]
        footer_details: bool,
    },
}

// ── Entry point ────────────────────────────────────────────────────────────

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Commands::Pack {
            from_video,
            input,
            output,
            width,
            height,
            framerate,
            audio,
            no_audio,
            mode,
            no_footer_index,
            keyframe_interval,
        } => match run_pack_dispatch(
            from_video.as_deref(),
            input.as_deref(),
            audio.as_deref(),
            &output,
            width,
            height,
            framerate,
            no_audio,
            mode,
            no_footer_index,
            keyframe_interval,
        ) {
            Ok(()) => {
                // run_pack_dispatch returns a friendly post-write summary via
                // each path; nothing more to print here.
            }
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        },
        Commands::Info {
            input,
            footer_details,
        } => {
            if let Err(e) = run_info(&input, footer_details) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
    }
}

// ── Info subcommand ────────────────────────────────────────────────────────

fn run_info(path: &str, footer_details: bool) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    run_info_with_writer(path, footer_details, &mut stdout)
}

fn run_info_with_writer<W: Write>(
    path: &str,
    footer_details: bool,
    w: &mut W,
) -> Result<(), String> {
    if footer_details {
        run_info_footer_details(path, w)
    } else {
        // Both paths now go through the same `&mut W: Write` surface
        // so the basic path is testable with a `Vec<u8>` writer and
        // mirrors the footer-details dispatch. The basic path emits
        // only its legend/per-field lines through `w`; the
        // `eprintln!` mismatch warning (if any) still goes to stderr
        // and is intentionally not captured by tests.
        run_info_basic(path, w)
    }
}

fn run_info_basic<W: Write>(path: &str, w: &mut W) -> Result<(), String> {
    // `line!(w, w, ...)` is the module-scope macro; see top of file.

    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let mut zmbz = ZmbzReader::new(file).map_err(|e| format!("invalid .zmbz: {e}"))?;

    let header = zmbz.header().clone();

    line!(w, "Magic:                ZMBZ");
    line!(w, "Version:              1");
    line!(
        w,
        "Resolution:           {}x{}",
        header.width,
        header.height
    );
    line!(
        w,
        "Pixel Format:         {} (0x{:02X}, {} bpp)",
        pixel_format_name(header.pixel_format),
        u8::from(header.pixel_format),
        header.pixel_format.bpp()
    );
    line!(
        w,
        "Framerate:            {}  ({:.4} Hz, exact rational)",
        header.framerate,
        header.framerate.hz()
    );
    line!(
        w,
        "Compression:          {} (0x{:02X})",
        compression_name(header.compression),
        u8::from(header.compression)
    );
    match header.audio_codec {
        AudioCodec::None => line!(w, "Audio:                None (video only)"),
        AudioCodec::Flac => line!(
            w,
            "Audio:                FLAC — {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample
        ),
    }
    line!(
        w,
        "Flags:                0x{:02X}{}",
        header.flags.as_byte(),
        if header.flags.has_footer_index() {
            " (footer index present)"
        } else {
            ""
        }
    );
    if header.frame_count == 0 {
        line!(w, "Frame Count:          unknown / streaming");
    } else {
        line!(w, "Frame Count:          {}", header.frame_count);
    }

    // Walk the stream for any frames the header didn't pre-declare. If the
    // header says 0, this is the only source of truth for the printed count
    // below.
    let mut walked_frames: u64 = 0;
    while zmbz
        .next_frame()
        .map_err(|e| format!("read error at frame {walked_frames}: {e}"))?
        .is_some()
    {
        walked_frames += 1;
    }

    let reported = if header.frame_count == 0 {
        walked_frames
    } else if header.frame_count as u64 != walked_frames {
        // Mismatch warning stays on stderr (not the writer) so it can
        // show up in CI logs without polluting the captured output.
        eprintln!(
            "[zmbv-pack] warning: header frame_count={} disagrees with walked stream count={}",
            header.frame_count, walked_frames
        );
        walked_frames
    } else {
        walked_frames
    };
    line!(w, "Frames seen:          {reported}");

    Ok(())
}

/// Print the parsed footer index and verify the trailer's stream CRC-32C
/// against a fresh header+frame walk.
///
/// This is the FH.3 diagnostic the seekable surface assumes exists: a
/// reader can hit the index, the keyframes, the offsets, and trust the
/// whole-stream CRC. The `Info --footer-details` path surfaces all of
/// those for an inspector. The CRC verification re-derives the
/// whole-stream CRC from a fresh header+frame walk and compares it
/// against the trailer-stored value, so one-shot corruption invisible
/// to the per-frame CRC (or to the header alone) shows up as a clear
/// `[MISMATCH]` line.
fn run_info_footer_details<W: Write>(path: &str, w: &mut W) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let seekable = SeekableZmbzReader::new(file).map_err(|e| format!("invalid .zmbz: {e}"))?;
    let header = seekable.header();

    line!(w, "=== FOOTER INDEX ===");
    line!(w, "Path:                {path}");

    if !header.flags.has_footer_index() || seekable.index().is_none() {
        line!(
            w,
            "Footer:              ABSENT (header FLAG_FOOTER_INDEX_PRESENT is clear)"
        );
        line!(
            w,
            "  Use a freshly written .zmbz or re-run `pack` without `--no-footer-index`."
        );
        line!(w, "=== END ===");
        return Ok(());
    }

    let index = seekable.index().expect("footer present per check above");
    let trailer = &index.trailer;
    let file_size = seekable.file_size();

    let magic_match = trailer.magic == FOOTER_MAGIC;
    line!(
        w,
        "Footer Magic:        {} ({}FOOTER_MAGIC)",
        String::from_utf8_lossy(&trailer.magic),
        if magic_match {
            "matches "
        } else {
            "INVALID, expected "
        }
    );
    line!(w, "Index Array Offset:  {}", trailer.index_start);
    line!(w, "Total Indexed:       {} entries", index.len());
    line!(w, "File Size:           {} bytes", file_size);
    line!(
        w,
        "Stream CRC-32C:      0x{:08X}  (from trailer)",
        trailer.stream_crc32c
    );

    // Verify the trailer's CRC against a fresh header+frame walk. The
    // walk re-reads the file from byte 0 and accumulates CRC-32C over
    // [header || each_frame_block_serialized_bytes] — the same domain
    // the writer used in `FooterIndexTracker`. If the file is intact,
    // these match; if anything in the stream has been silently mutated
    // post-write, they diverge.
    match compute_stream_crc_via_walk(path) {
        Ok(computed) => {
            let matches = computed == trailer.stream_crc32c;
            line!(
                w,
                "Recomputed CRC-32C:  0x{:08X}  [{}]",
                computed,
                if matches { "matches" } else { "MISMATCH" }
            );
        }
        Err(e) => {
            line!(w, "Recomputed CRC-32C:  ERROR ({e})");
        }
    }

    // Keyframe indices.
    let keyframe_indices: Vec<usize> = index
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.is_keyframe)
        .map(|(i, _)| i)
        .collect();
    line!(
        w,
        "Keyframe Indices:    {keyframe_indices:?}  ({} total)",
        keyframe_indices.len()
    );

    // Per-frame offsets.
    line!(w, "Frame Offsets:");
    for (i, entry) in index.entries.iter().enumerate() {
        let tag = if entry.is_keyframe { "K" } else { "D" };
        line!(w, "  #{i:<3} {tag}   @  {}", entry.offset);
    }
    line!(w, "=== END ===");
    Ok(())
}

/// Re-derive the whole-stream CRC-32C from a fresh read of `path`.
///
/// The CRC domain is `header || each_frame_block_serialized_bytes` per
/// SPEC §3.2 — same as what `FooterIndexTracker` accumulates at
/// write time. We call [`FrameBlock::read`] (which verifies the
/// per-block CRC-32C) and then re-serialise the block via
/// [`FrameBlock::write`] to feed the bytes back into the trailer's
/// CRC accumulator. Any silent corruption in the per-block data
/// surfaces as a per-block CRC mismatch here, not as a silent
/// whole-stream CRC drift.
///
/// If the file ends with a 16-byte trailer (last 4 bytes = `"ZIDX"`),
/// the trailer's `index_start` field is used as the stream-end
/// boundary so the Index Array + Trailer bytes are NOT fed into the
/// CRC accumulator. The CRC domain is strictly the header + frame
/// blocks; the footer is metadata about the stream, not part of it.
fn compute_stream_crc_via_walk(path: &str) -> Result<u32, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = File::open(path).map_err(|e| format!("open: {e}"))?;
    let file_size = file.metadata().map_err(|e| format!("metadata: {e}"))?.len();

    // Read the header.
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("seek to start: {e}"))?;
    let mut header_bytes = [0u8; HEADER_SIZE];
    file.read_exact(&mut header_bytes)
        .map_err(|e| format!("read header: {e}"))?;
    let mut crc = crc32c::crc32c(&header_bytes);

    // Determine the end of the frame block stream. If a 16-byte
    // trailer is present at EOF, the frame blocks end at
    // `index_start` (where the Index Array begins). Otherwise, they
    // go to EOF.
    let mut stream_end = file_size;
    if file_size >= HEADER_SIZE as u64 + TRAILER_SIZE as u64 {
        file.seek(SeekFrom::End(-(TRAILER_SIZE as i64)))
            .map_err(|e| format!("seek to trailer: {e}"))?;
        let mut trailer_bytes = [0u8; TRAILER_SIZE];
        file.read_exact(&mut trailer_bytes)
            .map_err(|e| format!("read trailer: {e}"))?;
        if trailer_bytes.ends_with(&FOOTER_MAGIC) {
            // Parse index_start from the trailer's first 8 bytes
            // (LE u64). The frame block stream ends there; the
            // Index Array and Trailer are NOT part of the CRC
            // domain per SPEC §3.2.
            let index_start = u64::from_le_bytes(
                trailer_bytes[0..8]
                    .try_into()
                    .expect("trailer index_start slice is 8 bytes"),
            );
            stream_end = index_start;
        }
    }

    // Read frame blocks from HEADER_SIZE to stream_end. The `Take`
    // adapter caps the total bytes pulled from the file so the
    // BufReader can't accidentally read past stream_end into the
    // Index Array / Trailer.
    file.seek(SeekFrom::Start(HEADER_SIZE as u64))
        .map_err(|e| format!("seek to frames: {e}"))?;
    let frame_bytes = stream_end.saturating_sub(HEADER_SIZE as u64);
    let mut reader = BufReader::new(file.take(frame_bytes));

    let mut frame_index: u64 = 0;
    loop {
        match FrameBlock::read(&mut reader, frame_index) {
            Ok(Some(block)) => {
                let mut block_bytes = Vec::new();
                block
                    .write(&mut block_bytes)
                    .map_err(|e| format!("serialize block {frame_index}: {e}"))?;
                crc = crc32c_append(crc, &block_bytes);
                frame_index += 1;
            }
            Ok(None) => break,
            Err(e) => return Err(format!("read frame {frame_index}: {e}")),
        }
    }
    Ok(crc)
}

fn pixel_format_name(p: PixelFormat) -> &'static str {
    match p {
        PixelFormat::Pal8 => "Pal8",
        PixelFormat::Rgb555 => "RGB555",
        PixelFormat::Rgb565 => "RGB565",
        PixelFormat::Xrgb8888 => "XRGB8888",
    }
}

fn compression_name(c: CompressionType) -> &'static str {
    match c {
        CompressionType::Zlib => "Zlib",
        CompressionType::Zstd => "Zstd",
    }
}

// ── Pack dispatcher ────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn run_pack_dispatch(
    from_video: Option<&str>,
    input: Option<&str>,
    audio: Option<&str>,
    output: &str,
    width: Option<u16>,
    height: Option<u16>,
    framerate: Option<String>,
    no_audio: bool,
    mode: u8,
    no_footer_index: bool,
    keyframe_interval: usize,
) -> Result<(), String> {
    if validate_mode(mode).is_err() {
        return Err(format!("invalid mode: {mode} (must be 0 or 1)"));
    }

    let emit_footer = !no_footer_index;

    if let Some(video_path) = from_video {
        run_pack_from_video(
            video_path,
            output,
            mode,
            no_audio,
            emit_footer,
            keyframe_interval,
        )
    } else if let Some(input_path) = input {
        let width = width
            .ok_or("--width is required when --input is used (auto-detected with --from-video)")?;
        let height = height
            .ok_or("--height is required when --input is used (auto-detected with --from-video)")?;
        let fr_str = framerate.ok_or(
            "--framerate is required when --input is used; pass as num/den (e.g. 5012/100) (auto-detected with --from-video)",
        )?;
        let fr = parse_framerate_arg(&fr_str)?;
        run_pack_from_flat(
            input_path,
            audio,
            output,
            width,
            height,
            fr,
            mode,
            emit_footer,
            keyframe_interval,
        )
        .map(|n| {
            let kf_note = if keyframe_interval > 0 {
                format!(", keyframe interval {keyframe_interval}")
            } else {
                String::new()
            };
            eprintln!(
                "Wrote {} ({}x{} @ {} = {:.4} Hz, {} frame(s){}{})",
                output,
                width,
                height,
                fr,
                fr.hz(),
                n,
                if emit_footer { ", footer index" } else { "" },
                kf_note,
            );
        })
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

/// Parse a CLI `--framerate` argument in `num/den` form. Accepts both the
/// rational ``5012/100`` form and a bare integer (e.g. ``50``) for
/// convenience.
fn parse_framerate_arg(s: &str) -> Result<Framerate, String> {
    if let Some((n, d)) = s.split_once('/') {
        let num: u32 = n
            .trim()
            .parse()
            .map_err(|e| format!("framerate numerator: {e}"))?;
        let den: u32 = d
            .trim()
            .parse()
            .map_err(|e| format!("framerate denominator: {e}"))?;
        if num == 0 || den == 0 {
            return Err("framerate ratio has zero component".into());
        }
        Ok(Framerate { num, den })
    } else {
        let v: u32 = s.trim().parse().map_err(|e| format!("framerate: {e}"))?;
        if v == 0 {
            return Err("framerate must be > 0".into());
        }
        Ok(Framerate { num: v, den: 1 })
    }
}

// ── Path A: ffmpeg-based ingest ────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
struct VideoProbe {
    width: u16,
    height: u16,
    framerate: Framerate,
    pixel_format: PixelFormat,
    has_audio: bool,
    nb_frames: Option<u64>,
}

/// Fixed audio sample rate used for the lockstep PCM → FLAC extraction.
const AUDIO_SAMPLE_RATE: u32 = 44_100;
/// Fixed channel count (stereo).
const AUDIO_CHANNELS: u8 = 2;
/// Fixed audio bits per sample.
const AUDIO_BITS_PER_SAMPLE: u8 = 16;

fn run_pack_from_video(
    video_path: &str,
    output_path: &str,
    mode: u8,
    no_audio: bool,
    emit_footer: bool,
    keyframe_interval: usize,
) -> Result<(), String> {
    eprintln!("[zmbv-pack] probing video: {video_path}");
    let probe = ffprobe_video(video_path)?;
    eprintln!(
        "[zmbv-pack] detected: {}x{} pix_fmt={:?} framerate={}/{} audio={}",
        probe.width,
        probe.height,
        probe.pixel_format,
        probe.framerate.num,
        probe.framerate.den,
        probe.has_audio
    );

    let audio_codec = if no_audio || !probe.has_audio {
        AudioCodec::None
    } else {
        AudioCodec::Flac
    };

    let staging = TempDir::new("zmbv-pack-staging");

    // The `-pix_fmt` arg MUST match the header's `pixel_format` byte so the
    // ZMBV stream and the self-describing header agree. Without this, a
    // pal8 source would be re-encoded as 32bpp BGRA but stamped as `pal8`
    // in the header — silent decoding failures downstream.
    let avi_path = staging.path.join("video.avi");
    spawn_ffmpeg_video_only(video_path, &avi_path, probe.pixel_format)?;
    eprintln!(
        "[zmbv-pack] ffmpeg video transcode done (→ {})",
        avi_path.display()
    );

    let audio_slices: Vec<Vec<u8>> = if audio_codec == AudioCodec::Flac {
        eprintln!("[zmbv-pack] extracting per-frame FLAC audio");
        let slices = extract_per_frame_flac(video_path, probe.framerate, &staging.path)?;
        eprintln!("[zmbv-pack] audio: {} FLAC slices encoded", slices.len());
        slices
    } else {
        eprintln!("[zmbv-pack] audio: none");
        Vec::new()
    };

    if let Some(expected) = probe.nb_frames {
        if audio_codec == AudioCodec::Flac && (audio_slices.len() as u64) < expected {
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

    // Use ffprobe's nb_frames at header-write time so callers that trust
    // header.frame_count don't have to walk the stream.
    let header_frame_count = probe.nb_frames.unwrap_or(0).min(u32::MAX as u64) as u32;
    eprintln!("[zmbv-pack] writing zmbz: {} (mode {})", output_path, mode);
    let frames = write_zmbz_from_avi(
        &avi_path,
        output_path,
        probe.width,
        probe.height,
        probe.framerate,
        probe.pixel_format,
        mode,
        audio_codec,
        &audio_slices,
        header_frame_count,
        emit_footer,
        keyframe_interval,
    )?;

    eprintln!(
        "Wrote {} ({}x{} @ {} = {:.4} Hz, {} frame(s))",
        output_path,
        probe.width,
        probe.height,
        probe.framerate,
        probe.framerate.hz(),
        frames
    );

    Ok(())
}

fn ffprobe_video(video_path: &str) -> Result<VideoProbe, String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate,pix_fmt,nb_frames",
            "-of",
            "csv=p=0",
        ])
        .arg(video_path)
        .output()
        .map_err(|e| format!("failed to spawn ffprobe: {e}. Is 'ffprobe' on PATH?"))?;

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
    let pix_fmt_str = parts
        .next()
        .ok_or_else(|| format!("ffprobe: missing pix_fmt in {text:?}"))?
        .trim();
    let pixel_format = PixelFormat::from_pix_fmt(pix_fmt_str).ok_or_else(|| {
        format!(
            "ffprobe: pix_fmt {pix_fmt_str:?} is not a supported ZMBZ pixel format. \
             Re-encode through ffmpeg with a supported pix_fmt (pal8, rgb555, rgb565, bgra)"
        )
    })?;
    let rate = parts
        .next()
        .ok_or_else(|| format!("ffprobe: missing r_frame_rate in {text:?}"))?
        .trim();
    let (num, den) = parse_frame_rate_str(rate)?;
    let nb_frames = match parts.next() {
        Some(s) => s.trim().parse::<u64>().ok(),
        None => None,
    };
    let width_u16 =
        u16::try_from(width).map_err(|_| format!("video width {width} exceeds u16 max"))?;
    let height_u16 =
        u16::try_from(height).map_err(|_| format!("video height {height} exceeds u16 max"))?;
    let framerate = Framerate { num, den };
    if framerate.num == 0 || framerate.den == 0 {
        return Err("framerate ratio has zero component".into());
    }

    let has_audio = ffprobe_has_audio(video_path)?;

    Ok(VideoProbe {
        width: width_u16,
        height: height_u16,
        framerate,
        pixel_format,
        has_audio,
        nb_frames,
    })
}

/// Parse an `ffprobe`-style `r_frame_rate` value (e.g. `30000/1001` or
/// `50`). The slash form preserves exact NTSC rationals; the bare-integer
/// form lumps everything into a `num/1` ratio and silently loses fractional
/// precision (e.g. `45.0005` rounds to `45/1`). Use the slash form whenever
/// the source provides it.
fn parse_frame_rate_str(s: &str) -> Result<(u32, u32), String> {
    if let Some((a, b)) = s.split_once('/') {
        let num: u32 = a
            .trim()
            .parse()
            .map_err(|e| format!("framerate numerator: {e}"))?;
        let den: u32 = b
            .trim()
            .parse()
            .map_err(|e| format!("framerate denominator: {e}"))?;
        if num == 0 || den == 0 {
            return Err("framerate ratio has zero component".into());
        }
        Ok((num, den))
    } else {
        let v: f64 = s.trim().parse().map_err(|e| format!("framerate: {e}"))?;
        if v <= 0.0 {
            return Err("framerate must be > 0".into());
        }
        Ok((v.round() as u32, 1))
    }
}

fn ffprobe_has_audio(video_path: &str) -> Result<bool, String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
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

/// Map a [`PixelFormat`] to the ffmpeg `-pix_fmt` argument that will
/// produce matching ZMBV bitstreams on the encoder side.
fn pixel_format_to_ffmpeg_pix_arg(pf: PixelFormat) -> &'static str {
    match pf {
        PixelFormat::Pal8 => "pal8",
        PixelFormat::Rgb555 => "rgb555le",
        PixelFormat::Rgb565 => "rgb565le",
        PixelFormat::Xrgb8888 => "bgra",
    }
}

fn can_copy_zmbv_to_avi(pf: PixelFormat) -> bool {
    !matches!(pf, PixelFormat::Pal8)
}

fn spawn_ffmpeg_video_only(
    video_path: &str,
    avi_path: &Path,
    pixel_format: PixelFormat,
) -> Result<(), String> {
    let pix_arg = pixel_format_to_ffmpeg_pix_arg(pixel_format);
    let use_copy = can_copy_zmbv_to_avi(pixel_format);
    if use_copy {
        eprintln!(
            "[zmbv-pack] ffmpeg -i {} -c:v copy -an -f avi {}",
            video_path,
            avi_path.display()
        );
    } else {
        eprintln!(
            "[zmbv-pack] ffmpeg -i {} -c:v zmbv -pix_fmt {} -an -f avi {}",
            video_path,
            pix_arg,
            avi_path.display()
        );
    }
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path]);
    if use_copy {
        cmd.args(["-c:v", "copy"]);
    } else {
        cmd.args(["-c:v", "zmbv", "-pix_fmt", pix_arg]);
    }
    cmd.args(["-an", "-f", "avi"]).arg(avi_path);

    let output = cmd.stdin(Stdio::null()).output().map_err(|e| {
        format!(
            "failed to spawn ffmpeg: {e}. Is 'ffmpeg' on PATH? \
             (must be built with the zmbv codec.)"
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

fn spawn_ffmpeg_to_pcm(video_path: &str, pcm_path: &Path) -> Result<(), String> {
    eprintln!(
        "[zmbv-pack] ffmpeg -i {} -vn -ac 2 -ar 44100 -c:a pcm_s16le -f s16le {}",
        video_path,
        pcm_path.display()
    );
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path])
        .args([
            "-vn",
            "-ac",
            &AUDIO_CHANNELS.to_string(),
            "-ar",
            &AUDIO_SAMPLE_RATE.to_string(),
            "-c:a",
            "pcm_s16le",
        ])
        .args(["-f", "s16le"])
        .arg(pcm_path);

    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg (pcm dump): {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ffmpeg pcm dump failed (exit {:?}):\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Number of stereo-pair PCM samples per video frame for a given rational
/// framerate (`num/den`) at [`AUDIO_SAMPLE_RATE`]. Returns 0 for invalid
/// framerates — callers should reject those earlier.
fn samples_per_video_frame(fr: Framerate) -> usize {
    if fr.num == 0 || fr.den == 0 {
        return 0;
    }
    ((AUDIO_SAMPLE_RATE as u128 * fr.den as u128 + fr.num as u128 / 2) / fr.num as u128) as usize
}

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

fn encode_pcm_to_flac(pcm_le: &[u8], sample_rate: u32) -> Result<Vec<u8>, String> {
    let samples: Vec<i32> = pcm_le
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
        .collect();

    let source = MemSource::from_samples(
        &samples,
        AUDIO_CHANNELS as usize,
        AUDIO_BITS_PER_SAMPLE as usize,
        sample_rate as usize,
    );

    let verified = Encoder::default()
        .into_verified()
        .map_err(|(_, e)| format!("flacenc into_verified: {e}"))?;

    let flac_stream = flacenc::encode_with_fixed_block_size(&verified, source, 1024)
        .map_err(|e| format!("flacenc encode: {e}"))?;

    let mut sink = ByteSink::new();
    flac_stream
        .write(&mut sink)
        .map_err(|e| format!("flacenc ByteSink: {e}"))?;

    Ok(sink.into_inner())
}

fn extract_per_frame_flac(
    video_path: &str,
    fr: Framerate,
    out_dir: &Path,
) -> Result<Vec<Vec<u8>>, String> {
    let pcm_path = out_dir.join("audio.pcm");
    spawn_ffmpeg_to_pcm(video_path, &pcm_path)?;

    let pcm_bytes =
        std::fs::read(&pcm_path).map_err(|e| format!("read pcm {}: {e}", pcm_path.display()))?;
    let bytes_per_pair = (AUDIO_CHANNELS as usize) * 2;
    if pcm_bytes.len() % bytes_per_pair != 0 {
        return Err(format!(
            "pcm size {} not multiple of {} (16-bit × {AUDIO_CHANNELS} channels)",
            pcm_bytes.len(),
            bytes_per_pair
        ));
    }
    let total_pairs = pcm_bytes.len() / bytes_per_pair;

    let spf = samples_per_video_frame(fr);
    if spf == 0 {
        return Err("framerate is invalid; refusing to slice audio".into());
    }
    let offsets = compute_pcm_frame_offsets(total_pairs, spf);

    let total_frames = offsets.len();
    let ncpu = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let n_workers = ncpu.min(total_frames.max(1)).max(1);
    let chunk_size = total_frames.div_ceil(n_workers).max(1);
    eprintln!(
        "[zmbv-pack] flac-encode {} PCM frames using {} workers",
        total_frames, n_workers
    );

    type FlacWorkerResult = Result<Vec<Vec<u8>>, String>;
    let worker_results: Vec<(usize, FlacWorkerResult)> = std::thread::scope(|scope| {
        let mut lo = 0usize;
        let mut handles: Vec<(usize, std::thread::ScopedJoinHandle<'_, FlacWorkerResult>)> =
            Vec::new();
        while lo < total_frames {
            let hi = (lo + chunk_size).min(total_frames);
            let chunk_offsets = &offsets[lo..hi];
            let chunk_pcm: &[u8] = &pcm_bytes;
            handles.push((
                lo,
                scope.spawn(move || -> Result<Vec<Vec<u8>>, String> {
                    let mut out = Vec::with_capacity(chunk_offsets.len());
                    for (i, (start, end)) in chunk_offsets.iter().enumerate() {
                        let pcm_slice = &chunk_pcm[start * bytes_per_pair..end * bytes_per_pair];
                        match encode_pcm_to_flac(pcm_slice, AUDIO_SAMPLE_RATE) {
                            Ok(b) => out.push(b),
                            Err(e) => return Err(format!("flac-encode frame {}: {e}", lo + i)),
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
                            "flac worker thread panicked while encoding frames starting at {lo}"
                        ))
                    }),
                )
            })
            .collect()
    });

    let mut slices: Vec<Vec<u8>> = Vec::with_capacity(total_frames);
    for (_, r) in worker_results {
        slices.extend(r?);
    }
    Ok(slices)
}

// ── Path B: legacy flat-binary input ──────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn run_pack_from_flat(
    video_path: &str,
    audio_path: Option<&str>,
    output_path: &str,
    width: u16,
    height: u16,
    framerate: Framerate,
    mode: u8,
    emit_footer: bool,
    keyframe_interval: usize,
) -> Result<u64, String> {
    let video_frames = read_prefixed_frames(video_path).map_err(|e| format!("video input: {e}"))?;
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

    let out_file =
        File::create(output_path).map_err(|e| format!("cannot create '{output_path}': {e}"))?;
    let mut writer = BufWriter::new(out_file);

    // Legacy `--input` path can't recover a pixel format from the flat
    // zlib stream without fully decoding it, so we default to RGB565.
    // TODO when --pixel-format CLI flag lands: callers needing palette /
    // 15-bit / 32-bit should re-encode through `--from-video`.
    let pixel_format = PixelFormat::Rgb565;

    let header = ZmbzHeader {
        width,
        height,
        pixel_format,
        compression,
        audio_codec,
        audio_channels: if audio_codec == AudioCodec::Flac {
            AUDIO_CHANNELS
        } else {
            0
        },
        audio_sample_rate: if audio_codec == AudioCodec::Flac {
            AUDIO_SAMPLE_RATE
        } else {
            0
        },
        framerate,
        frame_count: video_payloads.len() as u32,
        // Write the footer-present flag from the start so the
        // stream CRC is seeded against the same header bytes the
        // verifier will read back. The CRC domain is
        // `header || all frame blocks` per SPEC §3.2, and the
        // header must be the FINAL on-disk header (not a
        // post-patched version).
        flags: if emit_footer {
            HeaderFlags::FOOTER_PRESENT
        } else {
            HeaderFlags::EMPTY
        },
        audio_bits_per_sample: if audio_codec == AudioCodec::Flac {
            AUDIO_BITS_PER_SAMPLE
        } else {
            0
        },
    };
    header
        .write(&mut writer)
        .map_err(|e| format!("write header: {e}"))?;

    // Seed the stream CRC against the same header bytes we just
    // wrote — serialise the header to an in-memory buffer rather
    // than reading it back through a cloned file handle. This is
    // deterministic, avoids the `try_clone` + shared-cursor dance,
    // and guarantees writer/verifier see the exact same bytes.
    let mut header_seed = [0u8; zmbv_core::HEADER_SIZE];
    header
        .write(std::io::Cursor::new(&mut header_seed[..]))
        .map_err(|e| format!("serialize header for CRC seed: {e}"))?;
    let mut footer = FooterIndexTracker::new(header_seed, emit_footer);

    for (frame_idx, (v, a)) in video_payloads.iter().zip(audio_frames.iter()).enumerate() {
        // Peek the inner ZMBV flags byte so the container-layer keyframe
        // bit stays in sync with the decoder's classification. When the
        // caller supplied `--keyframe-interval N`, override the container
        // flag with a regular GOP pattern (every Nth frame keyframe=true,
        // others keyframe=false). The override is **a container-flag-only**
        // operation — the inner ZMBV chunk content is preserved verbatim,
        // and the decoder still uses the inner flags byte for actual
        // decode semantics. The override primarily controls the seek
        // index stored by `FooterIndexTracker`.
        let is_kf = if keyframe_interval > 0 {
            frame_idx as u64 % keyframe_interval as u64 == 0
        } else {
            match zmbv_core::FrameType::peek_frame_type(v, compression) {
                Ok(zmbv_core::FrameType::Keyframe) => true,
                Ok(zmbv_core::FrameType::Delta) => false,
                Err(_) => true,
            }
        };
        let block = FrameBlock {
            flags: if is_kf {
                FrameFlags::EMPTY.with_keyframe(true)
            } else {
                FrameFlags::EMPTY
            },
            video_payload: v.clone(),
            audio_payload: a.clone(),
        };
        // Capture the frame's start offset BEFORE writing — the
        // index entry must point at the start of the block, not the
        // end. `record` flushes any previously-buffered data so the
        // offset it reads is the on-disk position where this block
        // will land.
        footer.record(&mut writer, &block, is_kf)?;
        block
            .write(&mut writer)
            .map_err(|e| format!("write frame: {e}"))?;
    }

    footer
        .finalize(&mut writer)
        .map_err(|e| format!("footer finalize: {e}"))?;
    writer.flush().map_err(|e| format!("flush output: {e}"))?;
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

const MAX_CHUNK_BYTES: usize = 1 << 30;

struct AviChunk {
    fourcc: Fourcc,
    payload: Vec<u8>,
}

struct AviChunkReader<R: Read + Seek> {
    inner: R,
    movi_remaining: u64,
}

impl<R: Read + Seek> AviChunkReader<R> {
    fn new(mut inner: R) -> Result<Self, String> {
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
                Fourcc::Unknown(_) => continue,
                _ => return Ok(Some(AviChunk { fourcc, payload })),
            }
        }
    }
}

// IGNORED on --from-video: see CLI help text — the peek-driven pattern is the only safe choice.
#[allow(clippy::too_many_arguments)]
fn write_zmbz_from_avi(
    avi_path: &Path,
    output_path: &str,
    width: u16,
    height: u16,
    framerate: Framerate,
    pixel_format: PixelFormat,
    mode: u8,
    audio_codec: AudioCodec,
    audio_slices: &[Vec<u8>],
    header_frame_count: u32,
    emit_footer: bool,
    _keyframe_interval: usize,
) -> Result<u64, String> {
    // (No body for `_keyframe_interval`: the `--from-video` path
    // intentionally ignores it. See CLI help text for the rationale:
    // ffmpeg's natural GOP is the source of truth for this path and
    // any container-level override would break `seek_to_frame`.)
    let f =
        File::open(avi_path).map_err(|e| format!("open temp avi '{}': {e}", avi_path.display()))?;
    let mut avi = AviChunkReader::new(BufReader::new(f))?;

    let out_file =
        File::create(output_path).map_err(|e| format!("cannot create '{output_path}': {e}"))?;
    let mut writer = BufWriter::new(out_file);

    let compression = match mode {
        0 => CompressionType::Zlib,
        1 => CompressionType::Zstd,
        _ => return Err(format!("invalid mode: {mode} (must be 0 or 1)")),
    };

    let header = ZmbzHeader {
        width,
        height,
        pixel_format,
        compression,
        audio_codec,
        audio_channels: if audio_codec == AudioCodec::Flac {
            AUDIO_CHANNELS
        } else {
            0
        },
        audio_sample_rate: if audio_codec == AudioCodec::Flac {
            AUDIO_SAMPLE_RATE
        } else {
            0
        },
        framerate,
        frame_count: header_frame_count,
        // Write the footer-present flag from the start so the
        // stream CRC is seeded against the same header bytes the
        // verifier will read back. See `run_pack_from_flat` for
        // the full rationale.
        flags: if emit_footer {
            HeaderFlags::FOOTER_PRESENT
        } else {
            HeaderFlags::EMPTY
        },
        audio_bits_per_sample: if audio_codec == AudioCodec::Flac {
            AUDIO_BITS_PER_SAMPLE
        } else {
            0
        },
    };
    header
        .write(&mut writer)
        .map_err(|e| format!("write header: {e}"))?;

    // Seed the stream CRC against the same header bytes we just
    // wrote — see `run_pack_from_flat` for rationale.
    let mut header_seed = [0u8; zmbv_core::HEADER_SIZE];
    header
        .write(std::io::Cursor::new(&mut header_seed[..]))
        .map_err(|e| format!("serialize header for CRC seed: {e}"))?;
    let mut footer = FooterIndexTracker::new(header_seed, emit_footer);

    let mut frame_count: u64 = 0;
    let log_interval = if header_frame_count > 0 {
        (header_frame_count as u64 / 20).max(100)
    } else {
        100
    };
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
                let audio_payload = audio_slices
                    .get(frame_count as usize)
                    .cloned()
                    .unwrap_or_default();
                // `--from-video` path: ffmpeg already chose the inner
                // keyframe distribution. We propagate that to the
                // container flag via peek_frame_type — no override,
                // because the container flag needs to stay in sync with
                // the inner chunk content for `seek_to_frame` to land
                // on a reinitable keyframe. (The `--keyframe-interval`
                // CLI flag is a no-op for this path; see module docs.)
                let is_kf = match zmbv_core::FrameType::peek_frame_type(&video_payload, compression)
                {
                    Ok(zmbv_core::FrameType::Keyframe) => true,
                    Ok(zmbv_core::FrameType::Delta) => false,
                    Err(_) => true,
                };
                let block = FrameBlock {
                    flags: if is_kf {
                        FrameFlags::EMPTY.with_keyframe(true)
                    } else {
                        FrameFlags::EMPTY
                    },
                    video_payload,
                    audio_payload,
                };
                // Capture the frame's start offset BEFORE writing —
                // the index entry must point at the start of the
                // block, not the end. `record` flushes any
                // previously-buffered data so the offset it reads is
                // the on-disk position where this block will land.
                footer.record(&mut writer, &block, is_kf)?;
                block
                    .write(&mut writer)
                    .map_err(|e| format!("write frame {frame_count}: {e}"))?;
                frame_count += 1;
                if frame_count % log_interval == 0 {
                    if header_frame_count > 0 {
                        eprintln!(
                            "[zmbv-pack] wrote {}/{} frames",
                            frame_count, header_frame_count
                        );
                    } else {
                        eprintln!("[zmbv-pack] wrote {} frames", frame_count);
                    }
                }
            }
            Fourcc::Audio => {
                eprintln!("[zmbv-pack] warning: AVI contained audio chunk despite -an; ignoring");
            }
            Fourcc::Unknown(_) => {
                unreachable!("AviChunkReader::next_chunk filters Unknown fourccs before returning")
            }
        }
    }
    footer
        .finalize(&mut writer)
        .map_err(|e| format!("footer finalize: {e}"))?;
    writer.flush().map_err(|e| format!("flush: {e}"))?;
    Ok(frame_count)
}

// ── Footer index tracker (writer-side) ─────────────────────────────────────

/// Tracks per-frame byte offsets, keyframe classification, and the running
/// whole-stream CRC-32C while frames stream past the BufWriter. Appends
/// the Index Array + Trailer to the file once the caller has finished
/// writing all frames, then seeks back to flip the header's footer-index
/// bit.
///
/// Two-way coupling with the BufWriter is unavoidable here: BufWriter
/// doesn't expose its cursor, so we read the file size from the
/// underlying `File` after each frame write to capture the next frame's
/// offset.
struct FooterIndexTracker {
    entries: Vec<IndexEntry>,
    stream_crc: u32,
    /// True iff the user passed `--no-footer-index`.
    emit: bool,
}

impl FooterIndexTracker {
    fn new(header_bytes: [u8; zmbv_core::HEADER_SIZE], emit: bool) -> Self {
        Self {
            entries: Vec::new(),
            stream_crc: if emit {
                crc32c::crc32c(&header_bytes)
            } else {
                0
            },
            emit,
        }
    }

    /// Capture one frame's position + update the CRC-32C over its
    /// serialized bytes. Must be called **BEFORE** the frame is written
    /// to the BufWriter so the captured offset is the START of the
    /// block (not the end). The `buf.flush()` call drains any
    /// previously-buffered block so `metadata().len()` reflects the
    /// on-disk position where the next block will land.
    ///
    /// The CRC computation serialises the block to a private `Vec` —
    /// independent of the file position — so the CRC domain is
    /// `header || each_frame_block_bytes` regardless of call order.
    fn record(
        &mut self,
        buf: &mut BufWriter<File>,
        block: &FrameBlock,
        is_keyframe: bool,
    ) -> Result<(), String> {
        if !self.emit {
            return Ok(());
        }
        buf.flush()
            .map_err(|e| format!("flush before footer record: {e}"))?;
        let pos = buf
            .get_ref()
            .metadata()
            .map_err(|e| format!("metadata: {e}"))?
            .len();
        // pos is the file-absolute offset where the next frame block
        // will be written. For the first frame after the header this
        // is HEADER_SIZE; for subsequent frames it's the previous
        // block's end. This is the offset the index entry must record.
        let entry = IndexEntry {
            offset: pos,
            is_keyframe,
        };
        // CRC domain: header || serialized frame block bytes.
        let mut block_bytes = Vec::new();
        block
            .write(&mut block_bytes)
            .map_err(|e| format!("serialize block for CRC: {e}"))?;
        self.stream_crc = crc32c_append(self.stream_crc, &block_bytes);
        self.entries.push(entry);
        Ok(())
    }

    /// Append the Index Array + Trailer (if `emit` was true). The
    /// header's `FLAG_FOOTER_INDEX_PRESENT` bit is **already set** in
    /// the on-disk header from the start of the write — the caller
    /// (e.g. `run_pack_from_flat`) bakes the correct `flags` byte
    /// into the `ZmbzHeader` before `header.write`, which keeps the
    /// stream CRC aligned with the verifier's CRC domain. No
    /// post-write seek-back is needed.
    ///
    /// The previous design patched the header after the trailer was
    /// on disk, which silently desynced the writer's CRC (seeded
    /// against the unpatched header) from the verifier's CRC (read
    /// against the patched header). See `verify_against_trailer`
    /// for the regression test.
    fn finalize(&self, buf: &mut BufWriter<File>) -> Result<(), String> {
        if !self.emit {
            return Ok(());
        }
        buf.flush()
            .map_err(|e| format!("flush before footer finalize: {e}"))?;
        let index_start = buf
            .get_ref()
            .metadata()
            .map_err(|e| format!("metadata: {e}"))?
            .len();
        for entry in &self.entries {
            entry
                .write(&mut *buf)
                .map_err(|e| format!("write index entry: {e}"))?;
        }
        Trailer::new(index_start, self.stream_crc)
            .write(&mut *buf)
            .map_err(|e| format!("write trailer: {e}"))?;
        Ok(())
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zmbv_core::raw_to_rgba;

    fn tmp_path(prefix: &str) -> PathBuf {
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("zmbv_pack_test_{prefix}_{pid}_{nanos}"))
    }

    #[test]
    fn framerate_integer() {
        assert_eq!(
            parse_framerate_arg("50/1").unwrap(),
            Framerate { num: 50, den: 1 }
        );
        assert_eq!(
            parse_framerate_arg("60/1").unwrap(),
            Framerate { num: 60, den: 1 }
        );
    }

    #[test]
    fn framerate_ntsc_exact() {
        assert_eq!(
            parse_framerate_arg("30000/1001").unwrap(),
            Framerate {
                num: 30000,
                den: 1001
            }
        );
    }

    #[test]
    fn framerate_rejects_zero() {
        assert!(parse_framerate_arg("0/1").is_err());
        assert!(parse_framerate_arg("50/0").is_err());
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

    #[test]
    fn spf_5012_100_is_880() {
        assert_eq!(
            samples_per_video_frame(Framerate {
                num: 5012,
                den: 100
            }),
            880
        );
    }

    #[test]
    fn spf_6000_100_is_735() {
        assert_eq!(
            samples_per_video_frame(Framerate {
                num: 6000,
                den: 100
            }),
            735
        );
    }

    #[test]
    fn spf_30000_1001_is_1471() {
        assert_eq!(
            samples_per_video_frame(Framerate {
                num: 30000,
                den: 1001
            }),
            1471
        );
    }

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

    #[test]
    fn encode_pcm_to_flac_produces_valid_flac_stream() {
        let pcm = build_sine_s16le(4_410, 440.0, AUDIO_SAMPLE_RATE);
        let flac =
            encode_pcm_to_flac(&pcm, AUDIO_SAMPLE_RATE).expect("encode_pcm_to_flac should succeed");
        assert!(!flac.is_empty());
        assert_eq!(&flac[0..4], b"fLaC");
        assert!(flac.len() < pcm.len());
        assert!(flac.len() > 100);
    }

    #[test]
    fn pcm_offsets_exact_multiple() {
        let r = compute_pcm_frame_offsets(2640, 880);
        assert_eq!(r, vec![(0, 880), (880, 1760), (1760, 2640)]);
    }

    #[test]
    fn pcm_offsets_with_short_tail() {
        assert_eq!(
            compute_pcm_frame_offsets(1000, 880),
            vec![(0, 880), (880, 1000)]
        );
    }

    #[test]
    fn pcm_offsets_empty_input() {
        assert!(compute_pcm_frame_offsets(0, 880).is_empty());
    }

    #[test]
    fn pcm_offsets_no_overlap_no_gap() {
        let r = compute_pcm_frame_offsets(5000, 880);
        let mut prev = 0usize;
        for (s, e) in &r {
            assert_eq!(*s, prev);
            assert!(e > s);
            prev = *e;
        }
    }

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
        ]);
        let chunks = parse_all_chunks(&avi);
        assert_eq!(chunks.len(), 2);
        for c in &chunks {
            assert_eq!(c.fourcc, Fourcc::Video);
        }
    }

    #[test]
    fn avi_reader_skips_unknown_chunks() {
        let avi = build_avi(&[(b"JUNK", &[1, 2, 3]), (b"00dc", &[0xAA])]);
        let chunks = parse_all_chunks(&avi);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].payload, vec![0xAA]);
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
    fn avi_reader_rejects_non_avi() {
        let mut bad = Vec::new();
        bad.extend_from_slice(b"XXXX");
        bad.extend_from_slice(&100u32.to_le_bytes());
        bad.extend_from_slice(b"AVI ");
        assert!(AviChunkReader::new(std::io::Cursor::new(bad)).is_err());
    }

    #[test]
    fn dispatch_rejects_no_input_at_all() {
        let r = run_pack_dispatch(
            None,
            None,
            None,
            "ignored.zmbz",
            None,
            None,
            None,
            false,
            /* mode */ 0,
            /* no footer */ false,
            /* kf int */ 0,
        );
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("must supply"));
    }

    #[test]
    fn dispatch_rejects_bad_mode() {
        let r = run_pack_dispatch(
            None,
            Some("unused"),
            None,
            "ignored.zmbz",
            Some(320),
            Some(200),
            Some("60/1".to_string()),
            false,
            /* mode=2 invalid */ 2,
            /* no footer */ false,
            /* kf int */ 0,
        );
        assert!(r.is_err());
    }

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
        let fr = Framerate {
            num: 6000,
            den: 100,
        };
        run_pack_dispatch(
            None,
            Some(&video_path),
            Some(&audio_path),
            &output_path,
            Some(320),
            Some(200),
            Some("6000/100".to_string()),
            false,
            0,
            false,
            0,
        )
        .unwrap();

        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbzReader::new(file).unwrap();
        assert_eq!(reader.header().width, 320);
        assert_eq!(reader.header().height, 200);
        assert_eq!(reader.header().framerate, fr);
        assert_eq!(reader.header().pixel_format, PixelFormat::Rgb565);
        assert_eq!(reader.header().audio_codec, AudioCodec::Flac);
        assert_eq!(reader.header().audio_channels, AUDIO_CHANNELS);
        assert_eq!(reader.header().audio_sample_rate, AUDIO_SAMPLE_RATE);
        assert_eq!(reader.header().audio_bits_per_sample, AUDIO_BITS_PER_SAMPLE);
        assert_eq!(reader.header().frame_count, 3);

        for (i, expected_video) in video_frames.iter().enumerate() {
            let frame = reader.next_frame().unwrap().unwrap();
            // Pack marks every --input frame as a keyframe by default.
            assert!(frame.flags.is_keyframe());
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
        run_pack_dispatch(
            None,
            Some(&video_path),
            None,
            &output_path,
            Some(640),
            Some(480),
            Some("3000/100".to_string()),
            false,
            0,
            false,
            0,
        )
        .unwrap();
        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbzReader::new(file).unwrap();
        assert_eq!(reader.header().audio_codec, AudioCodec::None);
        assert_eq!(reader.header().audio_channels, 0);
        for expected in &video_frames {
            let frame = reader.next_frame().unwrap().unwrap();
            assert!(frame.flags.is_keyframe());
            assert_eq!(&frame.video_payload, expected);
            assert!(frame.audio_payload.is_empty());
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn mismatched_frame_counts() {
        let video_path = tmp_path("mv").to_string_lossy().into_owned();
        let audio_path = tmp_path("ma").to_string_lossy().into_owned();
        std::fs::write(&video_path, write_prefixed_chunks(&[&[1u8; 4], &[2u8; 4]])).unwrap();
        std::fs::write(&audio_path, write_prefixed_chunks(&[&[3u8; 4]])).unwrap();
        let r = run_pack_dispatch(
            None,
            Some(&video_path),
            Some(&audio_path),
            "/tmp/should_not_exist.zmbz",
            Some(100),
            Some(100),
            Some("1000/1".to_string()),
            false,
            0,
            false,
            0,
        );
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("frame count mismatch"));
    }

    #[test]
    fn read_empty_flat_binary() {
        let empty_path = tmp_path("empty").to_string_lossy().into_owned();
        std::fs::write(&empty_path, []).unwrap();
        let frames = read_prefixed_frames(&empty_path).unwrap();
        assert!(frames.is_empty());
    }

    // ── --keyframe-interval distribution tests ──────────────────────────────
    //
    // The override is a container-flag-only operation. The inner ZMBV
    // chunks are preserved verbatim; only the per-frame
    // `FrameFlags::is_keyframe()` bit is forced to follow a GOP pattern.
    // We therefore drive these tests through the public test fixture
    // (`build_16bpp_test_frames_with_truth`) whose chunks are all
    // keyframe-shaped wire format — the override is exercised even
    // though the inner content remains keyframe-shaped. Decoding still
    // works (decoder reads the inner flag), so the only thing we lock
    // here is the container-flag distribution.

    /// Build the size-prefixed flat-binary input blob from a count of
    /// (real) keyframe-shaped ZMBV chunks, return the temp video path.
    fn build_5frame_input_path(prefix: &str) -> (PathBuf, Vec<Vec<u8>>) {
        let chunks = build_16bpp_test_frames_with_truth(5, 8, 1)
            .into_iter()
            .map(|(_, c)| c)
            .collect::<Vec<_>>();
        let mut video_bin = Vec::new();
        for c in &chunks {
            video_bin.extend_from_slice(&(c.len() as u32).to_le_bytes());
            video_bin.extend_from_slice(c);
        }
        let p = tmp_path(prefix).to_string_lossy().into_owned();
        std::fs::write(&p, &video_bin).unwrap();
        (PathBuf::from(p), chunks)
    }

    fn read_frame_flags_distribution(zmbz_path: &Path) -> Vec<bool> {
        let f = File::open(zmbz_path).unwrap();
        zmbv_core::SeekableZmbzReader::new(f)
            .unwrap()
            .index()
            .unwrap()
            .entries
            .iter()
            .map(|e| e.is_keyframe)
            .collect()
    }

    /// Regression guard: prevents a future refactor from accidentally
    /// re-enabling the `--keyframe-interval` override for the
    /// `--from-video` (AVI) path. Writes through the real
    /// `run_pack_from_video` with the interval set to 2 and asserts the
    /// recorded footer index does NOT match the override-driven
    /// `[K, D, K, D, K]` pattern. If someone wires the override back
    /// into this path, this test will fail.
    #[test]
    #[ignore = "needs ffmpeg + lavfi; see synth_avi_pack_round_trip_no_drift for synthesis prep"]
    fn write_zmbz_from_avi_ignores_keyframe_interval() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbv-pack-avi-ignore-kfint");
        let avi_in = staging.path.join("synth.avi");
        let zmbz_out = avi_in.with_extension("zmbz");
        let synth = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostats",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x200:r=50:d=0.1",
                "-c:v",
                "zmbv",
                "-pix_fmt",
                "bgra",
                "-an",
                "-f",
                "avi",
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
        // kf int 2 is set; if the override fires on --from-video
        // (regression), the recorded index will be [K, D, K, D, K].
        // With the override correctly ignored, the natural peek-driven
        // pattern is observed (typically [K, D, D, D, D] for a 5-frame
        // lavfi zmbv clip with default GOP).
        run_pack_from_video(
            avi_in.to_str().unwrap(),
            zmbz_out.to_str().unwrap(),
            0,
            true,
            /* footer on */ false,
            /* kf int 2 */ 2,
        )
        .expect("ingest should succeed");
        let dist = read_frame_flags_distribution(&PathBuf::from(&zmbz_out));
        assert_ne!(
            dist,
            vec![true, false, true, false, true],
            "override must NOT fire on --from-video; \
             observed [K, D, K, D, K] means kf_interval=2 leaked through write_zmbz_from_avi"
        );
    }

    #[test]
    fn keyframe_interval_2_produces_kdkdk() {
        // Five frames, every 2nd = keyframe → K D K D K. The footer
        // index records the OVERRIDE distribution; the inner chunks
        // remain keyframe-shaped (no real delta encoder in `pack`).
        let (video, _chunks) = build_5frame_input_path("kf_int_2");
        let output = tmp_path("kf_int_2_out").to_string_lossy().into_owned();
        run_pack_dispatch(
            None,
            Some(&video.to_string_lossy()),
            None,
            &output,
            Some(8),
            Some(1),
            Some("6000/100".to_string()),
            false,
            0,
            /* no footer off */ false,
            /* kf int */ 2,
        )
        .unwrap();
        let dist = read_frame_flags_distribution(&PathBuf::from(&output));
        assert_eq!(dist, vec![true, false, true, false, true]);
    }

    #[test]
    fn keyframe_interval_3_produces_kddkd() {
        let (video, _chunks) = build_5frame_input_path("kf_int_3");
        let output = tmp_path("kf_int_3_out").to_string_lossy().into_owned();
        run_pack_dispatch(
            None,
            Some(&video.to_string_lossy()),
            None,
            &output,
            Some(8),
            Some(1),
            Some("6000/100".to_string()),
            false,
            0,
            false,
            3,
        )
        .unwrap();
        let dist = read_frame_flags_distribution(&PathBuf::from(&output));
        assert_eq!(dist, vec![true, false, false, true, false]);
    }

    #[test]
    fn keyframe_interval_zero_uses_peek_fallback() {
        // With N=0 the override never fires — peek_frame_type is the
        // source of truth. The 16-bpp test fixture chunks are all
        // keyframe-shaped (inner flag=0x01), so the container flag
        // distribution is K K K K K.
        let (video, _chunks) = build_5frame_input_path("kf_int_0");
        let output = tmp_path("kf_int_0_out").to_string_lossy().into_owned();
        run_pack_dispatch(
            None,
            Some(&video.to_string_lossy()),
            None,
            &output,
            Some(8),
            Some(1),
            Some("6000/100".to_string()),
            false,
            0,
            false,
            0,
        )
        .unwrap();
        let dist = read_frame_flags_distribution(&PathBuf::from(&output));
        assert_eq!(dist, vec![true, true, true, true, true]);
    }

    #[test]
    fn keyframe_interval_does_not_alter_inner_decode() {
        // Override flips the container flag but the inner ZMBV chunk
        // bytes are preserved verbatim. So decoding every frame via
        // the streaming reader (no seek-decode) yields the same RGBA
        // regardless of --keyframe-interval.
        let w = 8_u16;
        let h = 1_u16;
        let (video, _chunks) = build_5frame_input_path("kf_int_decode");
        let fr = Framerate {
            num: 6000,
            den: 100,
        };
        let mut pixels_no_override = Vec::new();
        let out_no_override = tmp_path("kf_int_decode_no").to_string_lossy().into_owned();
        run_pack_from_flat(
            &video.to_string_lossy(),
            None,
            &out_no_override,
            w,
            h,
            fr,
            0,
            false,
            0,
        )
        .unwrap();
        let mut dec = zmbv_core::ZmbvDecoder::new(w, h, PixelFormat::Rgb565.bpp());
        let f = File::open(&out_no_override).unwrap();
        let mut rdr = zmbv_core::ZmbzReader::new(f).unwrap();
        while let Some(b) = rdr.next_frame().unwrap() {
            let d = dec.decode(&b.video_payload, CompressionType::Zlib).unwrap();
            pixels_no_override.push(d.pixels);
        }

        let out_with_override = tmp_path("kf_int_decode_2").to_string_lossy().into_owned();
        run_pack_from_flat(
            &video.to_string_lossy(),
            None,
            &out_with_override,
            w,
            h,
            fr,
            0,
            false,
            2,
        )
        .unwrap();
        let mut pixels_with_override = Vec::new();
        let mut dec = zmbv_core::ZmbvDecoder::new(w, h, PixelFormat::Rgb565.bpp());
        let f = File::open(&out_with_override).unwrap();
        let mut rdr = zmbv_core::ZmbzReader::new(f).unwrap();
        while let Some(b) = rdr.next_frame().unwrap() {
            let d = dec.decode(&b.video_payload, CompressionType::Zlib).unwrap();
            pixels_with_override.push(d.pixels);
        }

        assert_eq!(pixels_no_override, pixels_with_override);
    }

    // ── --footer-details tests ──────────────────────────────────────
    //
    // These tests build a small .zmbz via `run_pack_dispatch` (default
    // emits a footer), then call `run_info_with_writer` with
    // `footer_details = true` and capture the output to a `Vec<u8>` so
    // we can assert on the exact printed surface.

    #[test]
    fn clap_parses_footer_details_flag() {
        use clap::Parser;
        let argv = vec![
            "zmbv-pack",
            "info",
            "--input",
            "/tmp/some.zmbz",
            "--footer-details",
        ];
        let cli = Cli::try_parse_from(argv).expect("argv should parse");
        match cli.command {
            Commands::Info {
                input,
                footer_details,
            } => {
                assert_eq!(input, "/tmp/some.zmbz");
                assert!(footer_details, "--footer-details should be set");
            }
            _ => panic!("expected Info subcommand"),
        }
    }

    #[test]
    fn clap_defaults_footer_details_to_false() {
        use clap::Parser;
        let argv = vec!["zmbv-pack", "info", "--input", "/tmp/some.zmbz"];
        let cli = Cli::try_parse_from(argv).expect("argv should parse");
        match cli.command {
            Commands::Info { footer_details, .. } => {
                assert!(!footer_details, "default off");
            }
            _ => panic!("expected Info subcommand"),
        }
    }

    /// Build a tiny .zmbz with a real footer, return its path.
    #[test]
    fn debug_inspect_zmbz_bytes() {
        let zmbz_path = build_zmbz_with_footer("debug_inspect");
        let bytes = std::fs::read(&zmbz_path).unwrap();
        eprintln!("=== DEBUG INSPECT ===");
        eprintln!("File size: {} bytes", bytes.len());
        eprintln!("Expected: 32 (header) + 4*29 (frames) + 4*9 (index) + 16 (trailer) = 200 bytes");
        eprintln!(
            "Last 32 bytes (offset {}..{}):",
            bytes.len().saturating_sub(32),
            bytes.len()
        );
        let tail_start = bytes.len().saturating_sub(32);
        eprintln!("  {:02X?}", &bytes[tail_start..]);
        eprintln!("Bytes at offset 148..end:");
        if bytes.len() >= 148 {
            eprintln!("  {:02X?}", &bytes[148..]);
        } else {
            eprintln!("  FILE TOO SHORT — only {} bytes", bytes.len());
        }
        if bytes.len() > 30 {
            eprintln!(
                "Flag byte at offset 30: 0x{:02X} (expected 0x01 if footer present)",
                bytes[30]
            );
        }
        eprintln!("=== END DEBUG ===");
    }

    fn build_zmbz_with_footer(prefix: &str) -> PathBuf {
        let video_frames: Vec<&[u8]> = vec![&[0xAA; 16], &[0xBB; 16], &[0xCC; 16], &[0xDD; 16]];
        let video_bin = {
            let mut buf = Vec::new();
            for v in &video_frames {
                buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
                buf.extend_from_slice(v);
            }
            buf
        };
        let video_path = tmp_path(&format!("{prefix}_video"))
            .to_string_lossy()
            .into_owned();
        let out_path = tmp_path(&format!("{prefix}_out"))
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        run_pack_dispatch(
            None,
            Some(&video_path),
            None,
            &out_path,
            Some(8),
            Some(1),
            Some("60/1".to_string()),
            false,
            0,
            /* footer on */ false,
            0,
        )
        .unwrap();
        PathBuf::from(out_path)
    }

    #[test]
    fn info_footer_details_prints_structural_fields() {
        // Locks the printed surface for the parseable fields a reader
        // cares about: the banner/end markers, total entry count,
        // keyframe indices, and per-frame byte offsets. Kept separate
        // from the CRC-formatting test so a single failure points to
        // a single concern.
        let zmbz_path = build_zmbz_with_footer("fd_struct");
        let mut out = Vec::new();
        run_info_with_writer(zmbz_path.to_str().unwrap(), true, &mut out)
            .expect("run_info_with_writer should succeed");

        let text = String::from_utf8_lossy(&out);
        // All four frames are keyframes by default (--input path
        // always marks them as such in container-flag distribution).
        assert!(
            text.contains("=== FOOTER INDEX ==="),
            "missing header banner"
        );
        assert!(
            text.contains("Total Indexed:       4 entries"),
            "frame count wrong: {text}"
        );
        assert!(
            text.contains("Keyframe Indices:    [0, 1, 2, 3]"),
            "keyframe indices wrong: {text}"
        );
        assert!(
            text.contains("Frame Offsets:"),
            "missing per-frame offsets: {text}"
        );
        for i in 0..4 {
            assert!(
                text.contains(&format!("#{i:<3}")),
                "missing frame {i} offset: {text}"
            );
        }
        assert!(text.contains("=== END ==="), "missing end marker: {text}");
    }

    #[test]
    fn info_footer_details_prints_crc_lines() {
        // Locks the printed surface for the CRC block: the trailer
        // value, the recompute value, and the `[matches]` verdict.
        // Split from the structural-fields test so a CRC-formatting
        // regression (column alignment, hex prefix, verdict label)
        // surfaces here rather than getting lost inside a kitchen-sink
        // test. The `verifies_stream_crc` and `detects_corrupted_crc`
        // tests already cover the comparison semantics; this is just
        // the printed-shape contract.
        let zmbz_path = build_zmbz_with_footer("fd_crc_fmt");
        let mut out = Vec::new();
        run_info_with_writer(zmbz_path.to_str().unwrap(), true, &mut out)
            .expect("run_info_with_writer should succeed");

        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("Stream CRC-32C:      0x"),
            "missing trailer CRC line: {text}"
        );
        assert!(
            text.contains("Recomputed CRC-32C:  0x"),
            "missing recompute CRC line: {text}"
        );
        assert!(
            text.contains("[matches]"),
            "expected `[matches]` verdict: {text}"
        );
    }

    #[test]
    fn compute_stream_crc_via_walk_matches_hand_built_file() {
        // Pin the verifier algorithm independently of the larger
        // pack integration surface. The verifier does an
        // incremental CRC-32C over `header || each_frame_block_bytes`;
        // the expected CRC here is computed as a SINGLE-SHOT
        // `crc32c::crc32c(&whole_file)` (equivalent by CRC
        // associativity). If the verifier's incremental walk
        // diverges from the single-shot domain — wrong init,
        // missing/extra bytes, wrong appending order — this test
        // catches it.
        //
        // The companion `verify_against_trailer` test covers the
        // trailer-aware path: it builds a real .zmbz with a
        // footer and asserts the verifier's incremental CRC
        // matches the trailer's stored `stream_crc32c`. Together
        // these tests pin both the no-footer and with-footer
        // algorithms.

        // 1. Hand-build the header.
        let header = ZmbzHeader {
            width: 64,
            height: 32,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate { num: 60, den: 1 },
            frame_count: 2,
            flags: HeaderFlags::EMPTY,
            audio_bits_per_sample: 0,
        };

        // 2. Concatenate the header and 2 frame blocks into a byte
        //    array. FrameBlock::write computes the per-frame
        //    CRC-32C automatically, so the on-wire bytes are
        //    consistent with what FrameBlock::read expects.
        let mut file_bytes = Vec::new();
        header.write(&mut file_bytes).unwrap();
        assert_eq!(file_bytes.len(), HEADER_SIZE);

        let blocks = [
            FrameBlock {
                flags: FrameFlags::EMPTY.with_keyframe(true),
                video_payload: b"hello".to_vec(),
                audio_payload: b"world".to_vec(),
            },
            FrameBlock {
                flags: FrameFlags::EMPTY,
                video_payload: b"abc".to_vec(),
                audio_payload: Vec::new(),
            },
        ];
        for block in &blocks {
            block.write(&mut file_bytes).unwrap();
        }

        // 3. Single-shot CRC over the whole file. This is the
        //    oracle: by CRC associativity, the verifier's
        //    incremental walk MUST produce the same value.
        let expected_crc = crc32c::crc32c(&file_bytes);

        // 4. Write to a temp file and call the verifier.
        let path = tmp_path("crc_walk_unit");
        std::fs::write(&path, &file_bytes).unwrap();
        let computed = compute_stream_crc_via_walk(path.to_str().unwrap())
            .expect("compute_stream_crc_via_walk should succeed");

        // 5. Assert the verifier's incremental CRC matches the
        //    single-shot oracle.
        assert_eq!(
            computed, expected_crc,
            "verifier returned 0x{:08X}, expected 0x{:08X}",
            computed, expected_crc
        );
    }

    #[test]
    fn verify_against_trailer() {
        // Closes the original "with trailer" deviation: the
        // verifier should match the trailer's stored
        // `stream_crc32c` byte-for-byte when reading a real
        // .zmbz produced by `build_zmbz_with_footer`. The
        // footer's `index_start` is used as the stream-end
        // boundary so the Index Array + Trailer bytes are NOT
        // fed into the CRC accumulator.
        //
        // This pins three things at once:
        //   1. The writer's CRC domain (header || frame blocks)
        //      is identical to the verifier's CRC domain.
        //   2. The trailer's stored `stream_crc32c` is correct.
        //   3. The footer-detection logic in
        //      `compute_stream_crc_via_walk` actually triggers
        //      on a real file and uses `index_start` as the
        //      stream-end boundary (otherwise the index array
        //      bytes would corrupt the recomputed CRC).
        let zmbz_path = build_zmbz_with_footer("verify_trailer");

        // Read the trailer directly to get the stored CRC. Layout:
        //   [0..8]   index_start (u64 LE) — not used here
        //   [8..12]  stream_crc32c (u32 LE) — the value to assert against
        //   [12..16] magic "ZIDX" — not used here
        use std::io::{Read, Seek, SeekFrom};
        let mut file = File::open(&zmbz_path).expect("open built .zmbz");
        let file_size = file.metadata().expect("metadata").len();
        file.seek(SeekFrom::End(-(TRAILER_SIZE as i64)))
            .expect("seek to trailer");
        let mut trailer_bytes = [0u8; TRAILER_SIZE];
        file.read_exact(&mut trailer_bytes)
            .expect("read trailer bytes");
        let stored_crc = u32::from_le_bytes(
            trailer_bytes[8..12]
                .try_into()
                .expect("trailer stream_crc slice is 4 bytes"),
        );
        drop(file);
        assert!(
            trailer_bytes.ends_with(&FOOTER_MAGIC),
            "sanity: built file must end with ZIDX magic, got {:02X?}",
            &trailer_bytes[TRAILER_SIZE - 4..]
        );
        assert!(
            file_size >= HEADER_SIZE as u64 + TRAILER_SIZE as u64,
            "sanity: file must be at least HEADER_SIZE + TRAILER_SIZE bytes"
        );

        // Run the footer-aware verifier and assert the recomputed
        // CRC matches the trailer's stored value.
        let computed_crc = compute_stream_crc_via_walk(zmbz_path.to_str().unwrap())
            .expect("compute_stream_crc_via_walk should succeed on a real .zmbz");

        assert_eq!(
            computed_crc, stored_crc,
            "recomputed CRC 0x{computed_crc:08X} != trailer's stored CRC 0x{stored_crc:08X}"
        );
    }

    #[test]
    fn info_footer_details_verifies_stream_crc() {
        let zmbz_path = build_zmbz_with_footer("fd_crc");
        let mut out = Vec::new();
        run_info_with_writer(zmbz_path.to_str().unwrap(), true, &mut out).unwrap();
        let text = String::from_utf8_lossy(&out);

        // Extract trailer CRC and recompute CRC from the printed
        // surface, sanity-check the recompute really equals the
        // trailer.
        let trailer_crc_line = text
            .lines()
            .find(|l| l.trim_start().starts_with("Stream CRC-32C:"))
            .expect("missing Stream CRC-32C line");
        let trailer_crc_str = trailer_crc_line
            .split("0x")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .expect("could not parse trailer CRC");
        let trailer_crc = u32::from_str_radix(trailer_crc_str, 16).unwrap();

        let recompute_line = text
            .lines()
            .find(|l| l.trim_start().starts_with("Recomputed CRC-32C:"))
            .expect("missing Recomputed CRC-32C line");
        let recompute_str = recompute_line
            .split("0x")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .expect("could not parse recompute CRC");
        let recompute_crc = u32::from_str_radix(recompute_str, 16).unwrap();

        assert_eq!(
            recompute_crc, trailer_crc,
            "recompute and trailer must match"
        );
        assert!(
            text.contains("[matches]"),
            "output should report matches: {text}"
        );
    }

    #[test]
    fn info_footer_details_detects_corrupted_crc() {
        // Build a clean .zmbz, then flip a single bit in a non-CRC
        // part of one frame's bytes (the FRAME FLAGS byte — the
        // per-frame CRC domain is only the payloads, not the flags
        // byte, so this mutation slips past the per-frame check and
        // surfaces only at the whole-stream CRC). The recompute
        // walk should now see a different byte stream than the
        // writer's CRC accumulator saw.
        let zmbz_path = build_zmbz_with_footer("fd_corrupt");
        let mut bytes = std::fs::read(&zmbz_path).unwrap();
        // Header is 32 bytes; first frame's lead-in starts at offset 32.
        // Flip a bit in the FRAME FLAGS byte (offset 32) — leaves
        // per-frame CRC intact but mutates the on-wire byte the
        // recompute walk passes to crc32c_append.
        bytes[HEADER_SIZE] ^= 0x80;
        std::fs::write(&zmbz_path, &bytes).unwrap();

        // The recompute should now flag MISMATCH.
        let mut out = Vec::new();
        run_info_with_writer(zmbz_path.to_str().unwrap(), true, &mut out).unwrap();
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("[MISMATCH]"),
            "expected MISMATCH, got: {text}"
        );
    }

    #[test]
    fn info_basic_prints_header_substrings() {
        // Locks the printed surface for the basic path: legend lines
        // and a sampling of per-field labels. Column alignment is part
        // of the contract — a future "add another column" refactor
        // should surface here. The mismatch warning (eprintln!) goes to
        // stderr and is intentionally NOT captured by this Vec<u8>
        // writer, so this test focuses on the happy path only.
        let zmbz_path = build_zmbz_with_footer("basic_substr");
        let mut out = Vec::new();
        run_info_basic(zmbz_path.to_str().unwrap(), &mut out)
            .expect("run_info_basic should succeed");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("Magic:"), "missing Magic: label: {text}");
        assert!(text.contains("ZMBZ"), "missing ZMBZ literal: {text}");
        assert!(text.contains("Version:"), "missing Version: label: {text}");
        assert!(
            text.contains("Resolution:"),
            "missing Resolution: label: {text}"
        );
        assert!(
            text.contains("Pixel Format:"),
            "missing Pixel Format: label: {text}"
        );
        assert!(
            text.contains("Framerate:"),
            "missing Framerate: label: {text}"
        );
        assert!(
            text.contains("Compression:"),
            "missing Compression: label: {text}"
        );
        assert!(text.contains("Audio:"), "missing Audio: label: {text}");
        assert!(text.contains("Flags:"), "missing Flags: label: {text}");
        assert!(
            text.contains("Frame Count:"),
            "missing Frame Count: label: {text}"
        );
        assert!(
            text.contains("Frames seen:"),
            "missing Frames seen: label: {text}"
        );
        assert!(
            !text.contains("=== END ==="),
            "basic path should NOT print END banner"
        );
    }

    #[test]
    fn info_without_footer_bit_surfaces_clean_message() {
        // Build a .zmbz with --no-footer-index so the file lacks a
        // footer entirely; --footer-details should still parse the
        // header cleanly and print a friendly "ABSENT" message.
        let video_frames: Vec<&[u8]> = vec![&[0xAA; 16]];
        let video_bin = {
            let mut buf = Vec::new();
            for v in &video_frames {
                buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
                buf.extend_from_slice(v);
            }
            buf
        };
        let video_path = tmp_path("fd_nofooter_video").to_string_lossy().into_owned();
        let out_path = tmp_path("fd_nofooter_out").to_string_lossy().into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        let _fr = Framerate { num: 60, den: 1 };
        run_pack_dispatch(
            None,
            Some(&video_path),
            None,
            &out_path,
            Some(8),
            Some(1),
            Some("60/1".to_string()),
            false,
            0,
            /* no footer */ true,
            0,
        )
        .unwrap();

        let mut out = Vec::new();
        run_info_with_writer(&out_path, true, &mut out)
            .expect("should not error on no-footer file");
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("Footer:              ABSENT"),
            "missing ABSENT line, got: {text}"
        );
        assert!(
            !text.contains("Total Indexed"),
            "should not print index count for absent footer"
        );
    }

    /// Clap integration test: locks the user-facing surface so an
    /// accidental flag rename or attribute tweak fails CI rather than
    /// reaching production silently.
    #[test]
    fn clap_parses_keyframe_interval() {
        use clap::Parser;
        let argv = vec![
            "zmbv-pack",
            "pack",
            "--input",
            "/tmp/in.bin",
            "-o",
            "/tmp/out.zmbz",
            "--width",
            "640",
            "--height",
            "480",
            "--framerate",
            "6000/100",
            "--keyframe-interval",
            "42",
        ];
        let cli = Cli::try_parse_from(argv).expect("argv should parse");
        match cli.command {
            Commands::Pack {
                keyframe_interval,
                no_footer_index,
                ..
            } => {
                assert_eq!(keyframe_interval, 42);
                assert!(!no_footer_index, "default on");
            }
            _ => panic!("expected Pack subcommand"),
        }
    }

    #[test]
    fn clap_defaults_keyframe_interval_to_zero() {
        use clap::Parser;
        let argv = vec![
            "zmbv-pack",
            "pack",
            "--input",
            "/tmp/in.bin",
            "-o",
            "/tmp/out.zmbz",
            "--width",
            "640",
            "--height",
            "480",
            "--framerate",
            "6000/100",
        ];
        let cli = Cli::try_parse_from(argv).expect("argv should parse");
        match cli.command {
            Commands::Pack {
                keyframe_interval, ..
            } => {
                assert_eq!(keyframe_interval, 0);
            }
            _ => panic!("expected Pack subcommand"),
        }
    }

    /// Build a synthetic 16-bpp DOSBox-style ZMBV keyframe chunk set for
    /// the validate-resolution / decode-consistency tests. Each chunk is:
    /// `[flags=0x01, ver_lo=0, ver_hi=1, comp=1, fmt=6, bw=8, bh=8,
    ///  zlib(raw_pixels_le)]` — the wire format consumed by
    /// `zmbv_core::ZmbvDecoder::decode` in the FH.2 streaming inflater.
    /// Body contains only raw RGB565 little-endian pixel bytes (no in-band
    /// flags byte; the decoder reads flags / preamble out-of-band).
    /// Build a synthetic 16-bpp ZMBV keyframe chunk set for the
    /// validate-resolution / decode-consistency tests, plus the raw
    /// pixel bytes per frame so equality checks can compare the
    /// decoder's RGBA output against the truth value computed from
    /// those bytes.
    ///
    /// **Chunk format (post-FH.2):** the chunk is JUST the
    /// zlib-compressed payload. The decoder's `decode()` method
    /// decompresses the entire payload and reads the flags byte
    /// from the DECOMPRESSED data (not from a wire-format preamble
    /// on the compressed bytes). The decompressed layout is:
    ///
    /// ```text
    /// [0x01] flags        (keyframe; no 0x02 since bpp=16 has no palette)
    /// [w*h*2 raw RGB565 little-endian pixel bytes]
    /// ```
    ///
    /// The old pre-FH.2 format had a 7-byte preamble
    /// `[0x01, 0, 1, 1, 6, 8, 8]` before the zlib data, which the
    /// current decoder does NOT parse — feeding it the preamble
    /// produces a "corrupt deflate stream" error because the
    /// preamble bytes are not valid zlib.
    fn build_16bpp_test_frames_with_truth(count: u8, w: u16, h: u16) -> Vec<(Vec<u8>, Vec<u8>)> {
        let pixel_count = w as usize * h as usize;
        (0..count)
            .map(|f| {
                // `raw` is the pixel-bytes-only truth value used
                // by the test's `raw_to_rgba` equality check — it
                // must NOT include the flags byte (raw_to_rgba
                // processes the input in 2-byte chunks for 16bpp).
                let mut raw = Vec::with_capacity(pixel_count * 2);
                for pi in 0..pixel_count {
                    let v = (f as usize * 17 + pi) & 0xFF;
                    let px: u16 = ((v as u16) << 8) | (v as u16);
                    raw.extend_from_slice(&px.to_le_bytes());
                }

                // The zlib-compressed payload is the inner-ZMBV
                // wire format: flags byte + raw pixel bytes. The
                // decoder's `decode()` decompresses this and reads
                // the flags byte from the start of the
                // decompressed data.
                let mut payload = vec![0x01u8]; // keyframe flag, no palette
                payload.extend_from_slice(&raw);
                let mut e =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(&payload).unwrap();
                let compressed = e.finish().unwrap();

                (raw, compressed)
            })
            .collect()
    }
    fn validate_resolution(name: &str, w: u16, h: u16) {
        let frame_count: u8 = 5;
        let truth_and_chunks = build_16bpp_test_frames_with_truth(frame_count, w, h);
        let video_frames: Vec<Vec<u8>> = truth_and_chunks.iter().map(|(_, c)| c.clone()).collect();
        let pixel_truth: Vec<Vec<u8>> = truth_and_chunks.iter().map(|(t, _)| t.clone()).collect();
        let video_bin = {
            let mut buf = Vec::new();
            for f in &video_frames {
                buf.extend_from_slice(&(f.len() as u32).to_le_bytes());
                buf.extend_from_slice(f);
            }
            buf
        };
        let video_path = tmp_path(&format!("validate_{name}"))
            .to_string_lossy()
            .into_owned();
        let output_path = tmp_path(&format!("validate_{name}_out"))
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        let fr = Framerate {
            num: 6000,
            den: 100,
        };
        let count =
            run_pack_from_flat(&video_path, None, &output_path, w, h, fr, 0, false, 0).unwrap();
        assert_eq!(count, frame_count as u64);

        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbzReader::new(file).unwrap();
        assert_eq!(reader.header().width, w);
        assert_eq!(reader.header().height, h);

        let mut decoder = zmbv_core::ZmbvDecoder::new(w, h, PixelFormat::Rgb565.bpp());
        for fi in 0..frame_count as usize {
            let block = reader.next_frame().unwrap().unwrap();
            assert_eq!(&block.video_payload, &video_frames[fi]);
            let decoded = decoder
                .decode(&block.video_payload, CompressionType::Zlib)
                .unwrap();
            assert_eq!(decoded.width, w);
            assert_eq!(decoded.height, h);
            assert_eq!(decoded.pixels.len(), w as usize * h as usize * 4);
            // End-to-end correctness: RGBA from the decoder must equal
            // the RGBA computed by the same `raw_to_rgba` the helper
            // would expand the actual pixel bytes into. Locks the
            // streaming inflater + RGB565 expansion together as a
            // single regression detector.
            let expected = raw_to_rgba(&pixel_truth[fi], 16, &[0u8; 768]);
            assert_eq!(decoded.pixels, expected);
        }
        assert!(reader.next_frame().unwrap().is_none());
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

    #[test]
    fn decode_consistency() {
        let truth_and_chunks = build_16bpp_test_frames_with_truth(3, 64, 48);
        let frames: Vec<Vec<u8>> = truth_and_chunks.iter().map(|(_, c)| c.clone()).collect();
        let truth: Vec<Vec<u8>> = truth_and_chunks.iter().map(|(t, _)| t.clone()).collect();
        let expected: Vec<Vec<u8>> = truth
            .iter()
            .map(|raw| raw_to_rgba(raw, 16, &[0u8; 768]))
            .collect();

        let mut d1 = zmbv_core::ZmbvDecoder::new(64, 48, PixelFormat::Rgb565.bpp());
        let p1: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| d1.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();
        let mut d2 = zmbv_core::ZmbvDecoder::new(64, 48, PixelFormat::Rgb565.bpp());
        let p2: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| d2.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();
        assert_eq!(p1, p2);
        // Two decoders must each produce the truth RGBA — proving the
        // streaming inflater + RGB565 expansion is correct, not just
        // self-consistent.
        assert_eq!(p1, expected);
        assert_eq!(p2, expected);
    }

    #[test]
    fn pixel_format_from_pix_fmt_supports_all_four_supported_formats() {
        assert_eq!(PixelFormat::from_pix_fmt("pal8"), Some(PixelFormat::Pal8));
        assert_eq!(
            PixelFormat::from_pix_fmt("rgb555le"),
            Some(PixelFormat::Rgb555)
        );
        assert_eq!(
            PixelFormat::from_pix_fmt("rgb565le"),
            Some(PixelFormat::Rgb565)
        );
        assert_eq!(
            PixelFormat::from_pix_fmt("bgra"),
            Some(PixelFormat::Xrgb8888)
        );
    }

    #[test]
    fn pixel_format_ffmpeg_arg_matches_header_byte() {
        assert_eq!(pixel_format_to_ffmpeg_pix_arg(PixelFormat::Pal8), "pal8");
        assert_eq!(
            pixel_format_to_ffmpeg_pix_arg(PixelFormat::Rgb555),
            "rgb555le"
        );
        assert_eq!(
            pixel_format_to_ffmpeg_pix_arg(PixelFormat::Rgb565),
            "rgb565le"
        );
        assert_eq!(
            pixel_format_to_ffmpeg_pix_arg(PixelFormat::Xrgb8888),
            "bgra"
        );
    }

    // --- Optional reference-AVI integration stubs (ignored) -------------

    const REFERENCE_AVIS: &[&str] = &[
        "/path/to/checkout",
        "/path/to/checkout",
        "/path/to/checkout",
    ];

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

    #[test]
    #[ignore]
    fn ingest_reference_dope_003_avi() {
        reference_ingest_smoke(REFERENCE_AVIS[0]);
    }
    #[test]
    #[ignore]
    fn ingest_reference_squeezed_007_avi() {
        reference_ingest_smoke(REFERENCE_AVIS[1]);
    }
    #[test]
    #[ignore]
    fn ingest_reference_xtal_004_avi() {
        reference_ingest_smoke(REFERENCE_AVIS[2]);
    }

    fn reference_ingest_smoke(avi_path: &str) {
        if !Path::new(avi_path).exists() {
            eprintln!("[skip] reference AVI not present at {avi_path}");
            return;
        }
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let zmbz_path = tmp_path("ingest_ref").to_string_lossy().into_owned() + ".zmbz";
        run_pack_from_video(avi_path, &zmbz_path, 0, true, false, 0).unwrap();
        let f = File::open(&zmbz_path).expect("open .zmbz");
        let reader = ZmbzReader::new(f).expect("parse .zmbz header");
        let h = reader.header().clone();
        assert!(h.width > 0 && h.height > 0);
        assert!(h.framerate.hz() > 0.0);
        assert_eq!(h.compression, CompressionType::Zlib);
    }

    // --- End-to-end integration: synthetic AVI via ffmpeg lavfi ----------

    #[test]
    #[ignore]
    fn synth_avi_pack_round_trip_no_drift() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbv-pack-synth");
        let avi_in = staging.path.join("synth.avi");
        let zmbz_out = avi_in.with_extension("zmbz");
        let synth = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostats",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x200:r=50:d=0.1",
                "-c:v",
                "zmbv",
                "-pix_fmt",
                "bgra",
                "-an",
                "-f",
                "avi",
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
        let avi_str = avi_in.to_str().expect("ascii path");
        run_pack_from_video(avi_str, zmbz_out.to_str().unwrap(), 0, true, false, 0)
            .expect("ingest of synth AVI failed");
        let f = File::open(&zmbz_out).expect("open .zmbz");
        let mut reader = ZmbzReader::new(f).expect("parse .zmbz header");
        let h = reader.header().clone();
        assert_eq!(h.pixel_format, PixelFormat::Xrgb8888);
        assert_eq!(h.framerate.hz(), 50.0);
        assert_eq!(h.audio_codec, AudioCodec::None);

        let bpp = h.pixel_format.bpp();
        let mut decoder = zmbv_core::ZmbvDecoder::new(h.width, h.height, bpp);
        while let Some(frame) = reader.next_frame().expect("next_frame read") {
            // Every frame read must pass the mandatory CRC-32C check.
            let decoded = decoder.decode(&frame.video_payload, h.compression).unwrap();
            assert_eq!(decoded.width, h.width);
            assert_eq!(decoded.height, h.height);
            let p = &decoded.pixels;
            assert!(p.len() >= 4);
            assert_eq!(p[2], 255, "blue B channel must be 255");
            assert!(p[0] < 5, "blue R should be ~0");
            assert!(p[1] < 5, "blue G should be ~0");
            assert_eq!(p[3], 255, "alpha must be 255");
        }
    }
}
