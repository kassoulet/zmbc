//! `pack` subcommand dispatch + the legacy `--input` mode encoders.
//!
//! Extracted from `zmbc-encoder/src/main.rs` during the REFACTOR.md
//! Task #4 split (2026-07-20).
//!
//! Public (bin-target) entry surfaces:
//! - [`run_encode_dispatch`] — the single entry point called from
//!   `main()`. Routes `--from-video` to `streaming::run_encode_from_video`
//!   and `--input` to [`run_encode_from_flat`].
//!
//! Private (file-local) entry surfaces:
//! - [`run_encode_from_flat`] — the surviving `--input` deep re-encode
//!   path. Uses zstd (default) or zlib (with `--zlib`) via
//!   [`write_zmbc_reencode`].
//! - [`write_zmbc_reencode`] — parallel-GOP re-encode. COULD
//!   route through `crate::encode_one_gop::encode_one_gop` but inlines
//!   the same per-GOP pipeline locally for width-key/height-key caching
//!   benefits (compounded `ZmbzEncoder::new` calls are avoided by
//!   keeping the `enc` instance across all worker assigned GOPs).
//!
//! Private helpers (no fast-changing call sites; colocated for grep):
//! - [`keyframe_interval_frames`], [`effective_audio_sample_rate`],
//!   [`parse_audio_codec`], [`parse_framerate_arg`],
//!   [`parse_pixel_format`], [`read_prefixed_frames`]
//!
//! The `--zlib` opt-in warning ([`should_warn_legacy_zlib`] +
//! [`warn_legacy_zlib_opts`] + `mod legacy_zlib_warning_tests`) is
//! colocated here because it's only ever invoked from the `Pack { .. }`
//! match arm in `main()`, and the unit tests pin the argv-scan
//! classifier so future clap defaults / helper refactors can't silently
//! change behaviour.
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::time::Instant;

use byteorder::{LittleEndian, ReadBytesExt};
use indicatif::ProgressStyle;

use zmbc_core::chunk::write_chunk;
use zmbc_core::{
    AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock, GopTimeAudio, PixelFormat,
    HEADER_SIZE,
};

use crate::audio::{
    probe_flac_streaminfo, splice_gop_atomic_audio, AUDIO_BITS_PER_SAMPLE, AUDIO_CHANNELS,
    AUDIO_SAMPLE_RATE, OPUS_SAMPLE_RATE,
};
use crate::audio_codec_has_audio;
use crate::build_header;
use crate::footer_tracker::{reconcile_written_frame_count, FooterIndexTracker};
use crate::streaming;

// ── public entry points consumed from main() ───────────────────────────────

/// Single-shot stderr notice when the user explicitly opts into
/// `--zlib` (legacy zlib compression). Default invocations (zstd)
/// stay silent so existing scripts and the project test suite don't
/// get noisy.
///
/// ROADMAP Phase 2. See [`should_warn_legacy_zlib`] for the
/// classifier.
pub(crate) fn warn_legacy_zlib_opts() {
    let args: Vec<String> = std::env::args().collect();
    if should_warn_legacy_zlib(&args) {
        eprintln!(
            "warning: --zlib uses legacy zlib compression; zstd is the default and \
             recommended (~25% smaller). Decoder support for zlib `.zmbc` files \
             is retained. See ROADMAP ."
        );
    }
}

/// CLI dispatcher for `pack` subcommand.
///
/// See `zmbc-encoder/src/cli.rs` for the full clap arg types.
/// Routing logic:
/// - `from_video` non-empty → [`streaming::run_encode_from_video`]
///   (the streaming `--from-video` path is the only one).
/// - `input` Some → [`run_encode_from_flat`] (legacy `--input`
///   deep re-encode path).
/// - both empty → `Err("must supply either --from-video or --input")`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_encode_dispatch(
    from_video: &[String],
    input: Option<&str>,
    audio: Option<&str>,
    external_audio: Option<&str>,
    output: &str,
    width: Option<u16>,
    height: Option<u16>,
    framerate: Option<String>,
    pixel_format: Option<String>,
    no_audio: bool,
    compression: CompressionType,
    no_footer_index: bool,
    keyframe_interval: usize,
    force_pal8: bool,
    zstd_level: i32,
    zlib_level: i32,
    audio_codec_name: &str,
    opus_bitrate: u32,
    report_path: Option<&str>,
    report_frames: usize,
    per_gop_time_audio: bool,
    loose_concat: bool,
    multi_res: bool,
    force_integer_zoom: bool,
) -> Result<(), String> {
    let audio_codec = parse_audio_codec(audio_codec_name)?;
    let emit_footer = !no_footer_index;

    if !from_video.is_empty() {
        if let Some(ea) = external_audio {
            eprintln!(
                "[zmbc-encoder] --external-audio {} will replace all per-video audio tracks",
                ea
            );
        }
        streaming::run_encode_from_video(
            from_video,
            external_audio,
            output,
            compression,
            no_audio,
            emit_footer,
            keyframe_interval,
            force_pal8,
            force_integer_zoom,
            zstd_level,
            zlib_level,
            audio_codec,
            opus_bitrate,
            report_path,
            report_frames,
            per_gop_time_audio,
            loose_concat,
            multi_res,
        )
    } else if let Some(input_path) = input {
        if let Some(rp) = report_path {
            eprintln!(
                "[zmbc-encoder] note: --report currently only supports --from-video; \
                 ignoring --report {rp}"
            );
        }
        let width = width
            .ok_or("--width is required when --input is used (auto-detected with --from-video)")?;
        let height = height
            .ok_or("--height is required when --input is used (auto-detected with --from-video)")?;
        let fr_str = framerate.ok_or(
            "--framerate is required when --input is used; pass as num/den (e.g. 5012/100) (auto-detected with --from-video)",
        )?;
        let fr = parse_framerate_arg(&fr_str)?;
        let pf_str = pixel_format.ok_or(
            "--pixel-format is required when --input is used (auto-detected with --from-video); \
             one of: pal8, rgb555, rgb565, rgb888, xrgb8888",
        )?;
        let pf = parse_pixel_format(&pf_str)?;
        run_encode_from_flat(
            input_path,
            audio,
            output,
            width,
            height,
            fr,
            pf,
            compression,
            emit_footer,
            keyframe_interval,
            zstd_level,
            zlib_level,
            per_gop_time_audio,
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

// ── private helpers ───────────────────────────────────────────────────────

/// Keyframe interval in frames for the re-encode path. `explicit == 0`
/// selects the default of 256 frames (1 keyframe + 255 deltas).
pub(crate) fn keyframe_interval_frames(explicit: usize, _framerate: Framerate) -> usize {
    if explicit > 0 {
        return explicit;
    }
    256
}

/// Return the effective audio sample rate to store in the header.
/// For Opus, ffmpeg's libopus auto-resamples to the canonical
/// 48000 Hz rate; for all other codecs the source rate is used.
pub(crate) fn effective_audio_sample_rate(audio_codec: AudioCodec, source_rate: u32) -> u32 {
    match audio_codec {
        AudioCodec::Opus => OPUS_SAMPLE_RATE,
        _ => source_rate,
    }
}

/// Parse an audio codec name string into an `AudioCodec` enum value.
/// Accepts "flac" (default) and "opus".
pub(crate) fn parse_audio_codec(s: &str) -> Result<AudioCodec, String> {
    match s.trim().to_lowercase().as_str() {
        "flac" => Ok(AudioCodec::Flac),
        "opus" => Ok(AudioCodec::Opus),
        other => Err(format!(
            "unknown audio codec '{other}'; expected one of: flac, opus"
        )),
    }
}

/// Parse a CLI `--framerate` argument in `num/den` form. Accepts both
/// the rational `5012/100` form and a bare integer (e.g. `50`) for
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

fn parse_pixel_format(s: &str) -> Result<PixelFormat, String> {
    match s.trim().to_lowercase().as_str() {
        "pal8" => Ok(PixelFormat::Pal8),
        "rgb555" => Ok(PixelFormat::Rgb555),
        "rgb565" => Ok(PixelFormat::Rgb565),
        "rgb888" => Ok(PixelFormat::Rgb888),
        "xrgb8888" => Ok(PixelFormat::Xrgb8888),
        other => Err(format!(
            "unknown pixel format '{other}'; expected one of: pal8, rgb555, rgb565, rgb888, xrgb8888"
        )),
    }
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

// ── `run_encode_from_flat` (legacy `--input` dispatch) ────────────────────
//
// Deep re-encode all frames through ZmbzEncoder with the chosen
// compression (zlib or zstd). The legacy mode-0 FrameBlock
// pass-through path is removed; `--input` always goes through the
// deep re-encode path for consistency with `--from-video`.
#[allow(clippy::too_many_arguments)]
fn run_encode_from_flat(
    video_path: &str,
    audio_path: Option<&str>,
    output_path: &str,
    width: u16,
    height: u16,
    framerate: Framerate,
    pixel_format: PixelFormat,
    compression: CompressionType,
    emit_footer: bool,
    keyframe_interval: usize,
    zstd_level: i32,
    zlib_level: i32,
    per_gop_time_audio: bool,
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

    // Probe audio params from the first non-empty FLAC slice instead
    // of guessing from global constants. Fall back to the constants
    // if probing fails (e.g. test data isn't real FLAC).
    let (audio_sample_rate, audio_channels) = if audio_codec == AudioCodec::Flac {
        let probed = audio_frames.iter().find(|a| !a.is_empty()).and_then(|a| {
            probe_flac_streaminfo(a)
                .map(|(sr, ch, _bps)| (sr, ch))
                .or_else(|| {
                    eprintln!(
                        "[zmbc-encoder] warning: could not probe FLAC STREAMINFO from audio slice; \
                     falling back to defaults ({} Hz, {} ch)",
                        AUDIO_SAMPLE_RATE, AUDIO_CHANNELS
                    );
                    None
                })
        });
        probed.unwrap_or((AUDIO_SAMPLE_RATE, AUDIO_CHANNELS))
    } else {
        (0, 0)
    };

    // Deep re-encode all frames through ZmbzEncoder with the
    // chosen compression (zlib or zstd). The legacy mode-0
    // FrameBlock pass-through path is removed.
    let bpp = pixel_format.bpp();
    let mut decoder = zmbc_core::ZmbzDecoder::new(width, height, bpp);
    let mut raw_frames: Vec<Vec<u8>> = Vec::with_capacity(video_frames.len());
    for (i, chunk) in video_frames.iter().enumerate() {
        decoder
            .decode(chunk, CompressionType::Zlib)
            .map_err(|e| format!("frame {i}: decode: {e}"))?;
        raw_frames.push(decoder.raw_pixels().to_vec());
    }
    let interval = keyframe_interval_frames(keyframe_interval, framerate);
    write_zmbc_reencode(
        output_path,
        &raw_frames,
        width,
        height,
        framerate,
        pixel_format,
        compression,
        audio_codec,
        &audio_frames,
        emit_footer,
        interval,
        if audio_codec == AudioCodec::Flac {
            audio_sample_rate
        } else {
            0
        },
        if audio_codec == AudioCodec::Flac {
            audio_channels
        } else {
            0
        },
        /* palette */ None,
        zstd_level,
        zlib_level,
        per_gop_time_audio,
    )
}

// ── `write_zmbc_reencode` (deep re-encode) ────────────────────────────────
//
// Re-encode raw pixel frames into a `.zmbc` via `ZmbzEncoder`. Frame
// 0 and every `interval_frames`-th frame are keyframes; the rest are
// deltas. The container keyframe bit is set from our own schedule —
// no `peek_frame_type`.
//
// For `pal8` (8 bpp), `palette` carries the 256×RGB palette that is
// emitted at every keyframe boundary (it is also implicitly the
// palette used to decode every subsequent delta frame until the next
// keyframe).  For all other pixel formats `palette` is `None` and
// the encoder emits no palette in the keyframe body.
//
// Could route through `crate::encode_one_gop::encode_one_gop` but
// inlines the same per-GOP logic locally: the parallel worker pool
// keeps one `ZmbzEncoder` alive across all worker assigned GOPs (no
// per-GOP `ZmbzEncoder::new`), and the audio/frame pairing math is
// baked into the worker scope to avoid a separate `splice_gop_atomic_audio`
// call per GOP (which `encode_one_gop` would do).
#[allow(clippy::too_many_arguments)]
fn write_zmbc_reencode(
    output_path: &str,
    raw_frames: &[Vec<u8>],
    width: u16,
    height: u16,
    framerate: Framerate,
    pixel_format: PixelFormat,
    compression: CompressionType,
    audio_codec: AudioCodec,
    audio_slices: &[Vec<u8>],
    emit_footer: bool,
    interval_frames: usize,
    audio_sample_rate: u32,
    audio_channels: u8,
    palette: Option<&[u8; 768]>,
    zstd_level: i32,
    zlib_level: i32,
    per_gop_time_audio: bool,
) -> Result<u64, String> {
    let out_file =
        File::create(output_path).map_err(|e| format!("cannot create '{output_path}': {e}"))?;
    let mut writer = BufWriter::new(out_file);

    let header = build_header(
        width,
        height,
        pixel_format,
        compression,
        audio_codec,
        audio_channels,
        audio_sample_rate,
        framerate,
        raw_frames.len() as u32,
        emit_footer,
        per_gop_time_audio,
        per_gop_time_audio,
    );
    // wrap header content (36 bytes = 40-byte header minus 4-byte MAGIC)
    // in a ZMBC chunk. The MAGIC is now the chunk fourcc at byte 0.
    let mut header_bytes = Vec::new();
    header
        .write(&mut header_bytes)
        .map_err(|e| format!("serialize header: {e}"))?;
    let header_content = &header_bytes[4..]; // strip 4-byte MAGIC
    write_chunk(&mut writer, b"ZMBC", header_content)
        .map_err(|e| format!("write header chunk: {e}"))?;

    let time_audio: Option<GopTimeAudio> = per_gop_time_audio.then(|| GopTimeAudio {
        gop_framerate_num: header.framerate.num,
        gop_framerate_den: header.framerate.den,
        gop_audio_codec: u8::from(header.audio_codec),
        gop_audio_channels: header.audio_channels,
        gop_audio_sample_rate: header.audio_sample_rate,
        gop_audio_bits_per_sample: header.audio_bits_per_sample,
    });

    let mut header_seed = [0u8; HEADER_SIZE];
    header
        .write(std::io::Cursor::new(&mut header_seed[..]))
        .map_err(|e| format!("serialize header for CRC seed: {e}"))?;
    let mut footer = FooterIndexTracker::new(header_seed, emit_footer);

    let interval = interval_frames.max(1);

    let encode_start = Instant::now();
    let total_frames = raw_frames.len();

    type GopChunk = (Vec<Vec<u8>>, Vec<Vec<u8>>, usize);
    let mut abs_frame: usize = 0;
    let gop_chunks: Vec<GopChunk> = raw_frames
        .chunks(interval)
        .map(|chunk_frames| {
            let frame_count = chunk_frames.len();
            let frame_refs: Vec<Vec<u8>> = chunk_frames.to_vec();
            let chunk_audio: Vec<Vec<u8>> = {
                let start = abs_frame.min(audio_slices.len());
                let end = (abs_frame + frame_count).min(audio_slices.len());
                let mut chunk: Vec<Vec<u8>> = audio_slices[start..end].to_vec();
                chunk.resize(frame_count, Vec::new());
                chunk
            };
            let chunk = (frame_refs, chunk_audio, frame_count);
            abs_frame += frame_count;
            chunk
        })
        .collect();

    let gop_count = gop_chunks.len();
    eprintln!("[zmbc-encoder] encoding {total_frames} frames across {gop_count} GOPs in parallel");

    let ncpu = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let n_workers = ncpu.min(gop_count.max(1)).max(1);

    type GopWorkerResult = Result<Vec<(usize, GopBlock)>, String>;
    let worker_results: Vec<GopWorkerResult> = std::thread::scope(|scope| {
        let chunk_size = gop_count.div_ceil(n_workers).max(1);
        let mut handles: Vec<std::thread::ScopedJoinHandle<'_, GopWorkerResult>> =
            Vec::with_capacity(n_workers);

        for worker_idx in 0..n_workers {
            let start = worker_idx * chunk_size;
            let end = (start + chunk_size).min(gop_count);
            if start >= end {
                break;
            }

            type WorkerChunk = (usize, Vec<Vec<u8>>, Vec<Vec<u8>>, usize);
            let worker_chunks: Vec<WorkerChunk> = (start..end)
                .map(|i| {
                    let (ref r, ref a, fc) = gop_chunks[i];
                    (i, r.clone(), a.clone(), fc)
                })
                .collect();

            let has_audio = audio_codec_has_audio(audio_codec);
            let palette_copy = palette.copied();
            let w_zlib = zlib_level;

            handles.push(scope.spawn(move || -> GopWorkerResult {
                let mut enc = zmbc_core::ZmbzEncoder::new(width, height, pixel_format, compression);
                enc.set_zstd_level(zstd_level);
                enc.set_zlib_level(w_zlib);

                let mut blocks = Vec::with_capacity(worker_chunks.len());
                for (gop_idx, frame_data, audio_data, frame_count) in &worker_chunks {
                    let frame_refs: Vec<&[u8]> = frame_data.iter().map(|v| v.as_slice()).collect();

                    let video_stream = enc
                        .encode_gop_atomic_video(&frame_refs, palette_copy.as_ref())
                        .map_err(|e| format!("GOP {gop_idx}: encode_gop_atomic_video: {e}"))?;

                    let audio_stream = if has_audio {
                        splice_gop_atomic_audio(
                            audio_data,
                            audio_sample_rate,
                            audio_channels,
                            AUDIO_BITS_PER_SAMPLE,
                            compression,
                            zstd_level,
                            w_zlib,
                            audio_codec,
                            160,
                        )
                        .map_err(|e| format!("GOP {gop_idx}: splice_gop_atomic_audio: {e}"))?
                    } else {
                        GopAudioStream::default()
                    };

                    blocks.push((
                        *gop_idx,
                        GopBlock::with_audio(
                            *frame_count as u16,
                            video_stream,
                            audio_stream,
                            width,
                            height,
                            0xFF,
                        )
                        .with_time_audio(time_audio),
                    ));
                }
                Ok(blocks)
            }));
        }

        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err("GOP worker thread panicked".to_string()))
            })
            .collect()
    });

    let mut gop_blocks: Vec<(usize, GopBlock)> = Vec::with_capacity(gop_count);
    for result in &worker_results {
        match result {
            Ok(blocks) => gop_blocks.extend_from_slice(blocks),
            Err(e) => return Err(e.clone()),
        }
    }
    gop_blocks.sort_by_key(|(idx, _)| *idx);

    let pb = if total_frames > 1 {
        let bar = indicatif::ProgressBar::new(total_frames as u64);
        bar.set_style(
            ProgressStyle::default_bar()
                .template("[{elapsed_precise}] {bar:40.cyan/blue} {pos}/{len} frames ({eta})")
                .unwrap()
                .progress_chars("##-"),
        );
        bar.set_message("writing");
        Some(bar)
    } else {
        None
    };
    let mut gop_total_bytes: usize = 0;
    for (chunk_idx, (_, block)) in gop_blocks.iter().enumerate() {
        footer
            .record_gop_block(block)
            .map_err(|e| format!("GOP {chunk_idx}: footer record: {e}"))?;
        // wrap GOP in a GOP\0 chunk.
        let mut gop_bytes = Vec::new();
        block
            .write(&mut gop_bytes)
            .map_err(|e| format!("serialize GOP {chunk_idx}: {e}"))?;
        write_chunk(&mut writer, b"GOP\0", &gop_bytes)
            .map_err(|e| format!("write GOP {chunk_idx} chunk: {e}"))?;
        gop_total_bytes += block.video.gop_video_compressed as usize;

        if let Some(ref bar) = pb {
            let frames_done = ((chunk_idx + 1) * interval).min(total_frames);
            bar.set_position(frames_done as u64);
        }
    }
    let elapsed = encode_start.elapsed();
    if let Some(bar) = pb {
        bar.finish_and_clear();
    }

    let raw_size: usize = raw_frames.iter().map(|r| r.len()).sum();
    let packed_bytes = gop_total_bytes;
    let ratio = if raw_size > 0 {
        format!("{:.1}%", packed_bytes as f64 * 100.0 / raw_size as f64)
    } else {
        "N/A".to_string()
    };
    let mean_gop_bytes = gop_total_bytes
        .checked_div(gop_count)
        .map(|v| format!("{v} B"))
        .unwrap_or_else(|| "N/A".to_string());
    eprintln!(
        "[zmbc-encoder] encode stats: {:.1}s elapsed, {total_frames} frames (across {gop_count} GOPs), \
         raw {raw_size} B → packed {packed_bytes} B ({ratio}), \
         mean KF {mean_gop_bytes}, mean DF  ",
        elapsed.as_secs_f64(),
    );

    let actual_count =
        reconcile_written_frame_count(&mut writer, &mut footer, raw_frames.len() as u32)?;

    footer
        .finalize(&mut writer)
        .map_err(|e| format!("footer finalize: {e}"))?;
    writer.flush().map_err(|e| format!("flush output: {e}"))?;
    Ok(actual_count as u64)
}

// ═════════════════════════════════════════════════════════════════════════
// ROADMAP — `--zlib` opt-in warning machinery
// ═════════════════════════════════════════════════════════════════════════

/// Detect whether the user explicitly opted into `--zlib` (legacy zlib
/// compression) by scanning argv. The CLI defaults to zstd, so only
/// explicit `--zlib` triggers the warning.
///
/// Also detects `--zlib-level` as an ancillary legacy flag.
fn should_warn_legacy_zlib(args: &[String]) -> bool {
    let explicit_zlib = args.windows(2).any(|w| w[0] == "--mode" && w[1] == "zlib")
        || args.iter().any(|a| a == "--mode=zlib");
    let explicit_zlib_level = args.iter().enumerate().any(|(i, a)| {
        if a == "--zlib-level" {
            return args
                .get(i + 1)
                .and_then(|v| v.parse::<i32>().ok())
                .is_some();
        }
        if let Some(rest) = a.strip_prefix("--zlib-level=") {
            return !rest.is_empty() && rest.parse::<i32>().is_ok();
        }
        false
    });
    explicit_zlib || explicit_zlib_level
}

// ═════════════════════════════════════════════════════════════════════════
// unit tests — pin the argv-scan decision function
// ═════════════════════════════════════════════════════════════════════════
#[cfg(test)]
mod legacy_zlib_warning_tests {
    use super::should_warn_legacy_zlib;

    fn args<const N: usize>(slice: [&str; N]) -> Vec<String> {
        slice.into_iter().map(String::from).collect()
    }

    #[test]
    fn default_invocation_does_not_warn() {
        assert!(!should_warn_legacy_zlib(&[]));
        assert!(!should_warn_legacy_zlib(&args([
            "pack",
            "--from-video",
            "a.mkv",
            "-o",
            "out.zmbc"
        ])));
    }

    #[test]
    fn explicit_zlib_warns() {
        assert!(should_warn_legacy_zlib(&args(["pack", "--mode", "zlib"])));
        assert!(should_warn_legacy_zlib(&args([
            "pack",
            "--from-video",
            "a.mkv",
            "--mode",
            "zlib",
            "-o",
            "out.zmbc"
        ])));
    }

    #[test]
    fn default_zstd_does_not_warn() {
        assert!(!should_warn_legacy_zlib(&args([
            "pack",
            "--from-video",
            "a.mkv",
            "-o",
            "out.zmbc"
        ])));
        assert!(!should_warn_legacy_zlib(&args([
            "pack", "--input", "x.bin", "-o", "x.zmbc"
        ])));
    }

    #[test]
    fn zlib_level_alone_warns() {
        assert!(should_warn_legacy_zlib(&args([
            "pack",
            "--zlib-level",
            "9"
        ])));
        assert!(should_warn_legacy_zlib(&args(["pack", "--zlib-level=9"])));
        assert!(!should_warn_legacy_zlib(&args([
            "pack",
            "--zlib-level",
            "abc"
        ])));
        assert!(!should_warn_legacy_zlib(&args([
            "pack",
            "--zlib-level=abc"
        ])));
    }

    #[test]
    fn zlib_flag_and_zlib_level_both_warn() {
        assert!(should_warn_legacy_zlib(&args([
            "pack",
            "--zlib",
            "--zlib-level",
            "9"
        ])));
        assert!(should_warn_legacy_zlib(&args([
            "pack",
            "--zlib",
            "--zlib-level=3"
        ])));
    }

    #[test]
    fn empty_zlib_level_does_not_trigger() {
        assert!(!should_warn_legacy_zlib(&args(["pack", "--zlib-level="])));
    }
}
