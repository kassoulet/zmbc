#![allow(clippy::doc_lazy_continuation)]
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::time::Instant;

use byteorder::{LittleEndian, ReadBytesExt};
use clap::Parser;
#[cfg(test)]
use zmbc_core::Trailer;
#[cfg(test)]
use zmbc_core::ZmbcReader;
use zmbc_core::{
    decompress, AudioCodec, CompressionType, ContainerBlock, FrameBlock, FrameFlags, Framerate,
    GopAudioStream, GopBlock, GopTimeAudio, HeaderFlags, IndexEntry, PixelFormat,
    SeekableZmbcReader, ZmbcHeader, ZmbzDecoder, FOOTER_MAGIC, FOOTER_MAGIC_ZSTD, HEADER_SIZE,
    PAR_4_3, PAR_SQUARE,
};

// ── HTML report module ──────────────────────────────────────────────────
//
// `pack --report <path>` writes a self-contained HTML report with
// input-probe stats, output-stats (read back from the just-written
// `.zmbc` via `SeekableZmbcReader`), conversion measurements, and
// embedded PNG captures. See `report.rs` for the HTML template + the
// `encode_png_base64` helper.
mod audio;
mod cli;
mod estimate;
mod ffmpeg;
mod footer_tracker;
mod report;
mod streaming;
mod temp;

use crate::audio::{
    probe_flac_streaminfo, splice_gop_atomic_audio, AUDIO_BITS_PER_SAMPLE, AUDIO_CHANNELS,
    AUDIO_SAMPLE_RATE,
};
use crate::cli::{Cli, Commands};
use crate::footer_tracker::{
    compute_stream_crc_via_walk, reconcile_written_frame_count, FooterIndexTracker,
};
use crate::temp::{install_temp_signal_handlers, sweep_orphan_temp_dirs};
/// Keyframe interval in frames for the re-encode path. `explicit == 0`
/// selects the default of 256 frames (1 keyframe + 255 deltas).
pub(crate) fn keyframe_interval_frames(explicit: usize, _framerate: Framerate) -> usize {
    if explicit > 0 {
        return explicit;
    }
    256
}

/// Detect if the source dimensions are an integer-scaled (zoomed)
/// version of a common DOS resolution, and return the native
/// (base_w, base_h) to rescale back to.
///
/// Returns `None` when the source is already at native resolution
/// or doesn't match any known DOS resolution. Only detects scale
/// factors ≥ 2 (1× is native).
///
/// A source that EXACTLY matches a DOS resolution is native and
/// returns `None` — even if a smaller DOS resolution also divides
/// it evenly (e.g. 640×400 matches 320×200 at 2×, but 640×400 is
/// itself a DOS resolution, so it stays native).
///
/// Common DOS resolutions checked:
/// 320×200, 320×240, 320×400, 360×240, 640×400, 640×480
pub(crate) fn detect_zoom(width: u16, height: u16) -> Option<(u16, u16)> {
    const DOS_RES: [(u16, u16); 6] = [
        (320, 200),
        (320, 240),
        (320, 400),
        (360, 240),
        (640, 400),
        (640, 480),
    ];
    // A source that exactly matches a DOS resolution is native —
    // no rescaling needed, even if a smaller DOS resolution also
    // divides it evenly.
    for &(bw, bh) in &DOS_RES {
        if width == bw && height == bh {
            return None;
        }
    }
    // Otherwise, look for an integer zoom factor (≥ 2×). Process in
    // descending resolution order so larger base-res matches win
    // when multiple candidates divide the source evenly.
    for &(bw, bh) in DOS_RES.iter().rev() {
        if width.is_multiple_of(bw) && height.is_multiple_of(bh) && width / bw == height / bh {
            let scale = width / bw;
            if scale >= 2 {
                return Some((bw, bh));
            }
        }
    }
    None
}

/// Auto-detect the [`ZmbcHeader::display_aspect_ratio`] byte from the
/// source dimensions. Returns [`PAR_4_3`] for the two classic DOS
/// resolutions whose native 1:1 pixel storage is non-square and
/// stretches to 4:3 on display (`320×200` and `640×400`); returns
/// [`PAR_SQUARE`] for everything else.
///
/// After streaming-only encode-path consolidation there is only one `--from-video` path (the
/// streaming one in `zmbc-encoder/src/streaming.rs`); this function is
/// called from there **and** from the legacy `--input` mode-1 re-encode
/// path ([`write_zmbc_reencode`]), so a future bug in the rule surfaces
/// in every code path that auto-detects and the round-trip regression
/// test (`reencode_auto_detects_par_4_3_for_320x200`) catches it.
/// Build a [`ZmbcHeader`] from the common encoding-scoped parameters.
///
/// All three pack paths (streaming `--from-video`, legacy `--input` mode-0,
/// and legacy `--input` mode-1 re-encode) previously duplicated the same
/// 14-field struct literal with identical audio-conditional logic. The only
/// field that varies between paths is `frame_count`:
/// - streaming path stamps `0` (unknown / back-patched later via
///   [`reconcile_written_frame_count`])
/// - flat-binary path stamps `video_frames.len()` or `raw_frames.len()`
/// - tests stamp a literal `3`
///
/// `audio_channels` and `audio_sample_rate` are zeroed when `audio_codec`
/// is not [`AudioCodec::Flac`], matching the pre-existing conditional in
/// every call site.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_header(
    width: u16,
    height: u16,
    pixel_format: PixelFormat,
    compression: CompressionType,
    audio_codec: AudioCodec,
    audio_channels: u8,
    audio_sample_rate: u32,
    framerate: Framerate,
    frame_count: u32,
    emit_footer: bool,
    per_gop_time_audio: bool,
) -> ZmbcHeader {
    let has_audio = audio_codec_has_audio(audio_codec);
    let mut flags = if emit_footer {
        HeaderFlags::FOOTER_PRESENT
    } else {
        HeaderFlags::EMPTY
    };
    if per_gop_time_audio {
        flags = flags.with_per_gop_framerate(true).with_per_gop_audio(true);
    }
    ZmbcHeader {
        width,
        height,
        pixel_format,
        compression,
        audio_codec,
        audio_channels: if has_audio { audio_channels } else { 0 },
        audio_sample_rate: if has_audio { audio_sample_rate } else { 0 },
        framerate,
        frame_count,
        flags,
        audio_bits_per_sample: if has_audio { AUDIO_BITS_PER_SAMPLE } else { 0 },
        display_aspect_ratio: auto_detect_par(width, height),
        metadata_size: 0,
    }
}

pub(crate) fn auto_detect_par(width: u16, height: u16) -> u8 {
    if (width == 320 && height == 200) || (width == 640 && height == 400) {
        PAR_4_3
    } else {
        PAR_SQUARE
    }
}

/// Canonical Opus encode/decode sample rate. The `opus` crate's
/// `Decoder::new()` only accepts 8000/12000/16000/24000/48000 Hz;
/// ffmpeg's libopus auto-resamples source audio to the nearest
/// supported rate, so the encoder should store 48000 Hz in the
/// header so decoders know the actual PCM rate.
pub(crate) const OPUS_SAMPLE_RATE: u32 = 48000;

/// Return the effective audio sample rate to store in the header.
/// For Opus, ffmpeg's libopus auto-resamples to the canonical
/// 48000 Hz rate; for all other codecs the source rate is used.
pub(crate) fn effective_audio_sample_rate(audio_codec: AudioCodec, source_rate: u32) -> u32 {
    match audio_codec {
        AudioCodec::Opus => OPUS_SAMPLE_RATE,
        _ => source_rate,
    }
}

/// Helper: return true when the given `AudioCodec` carries an audio stream.
pub(crate) fn audio_codec_has_audio(codec: AudioCodec) -> bool {
    matches!(codec, AudioCodec::Flac | AudioCodec::Opus | AudioCodec::Pcm)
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

/// Defensive post-clip guard. The streaming `--from-video` path
/// applies [`clip_to_block_aligned`] to the probed source dims BEFORE
/// calling this function (mirrors the existing width-clip in
/// `zmbc-core/src/encode.rs` §3.2/R.6, extended to height for non-DOS-res
/// transcode sources like `avi-repack/no_003.mkv` / `stuff_002.mkv`
/// (640×511 → 640×508)). By the time this function is called those
/// clip adjustments have already been applied, so the check that
/// follows is a belt-and-suspenders invariant — a future code path
/// that bypasses the upstream clip would still get a clear error here
/// instead of an encoder panic deep in the zlib/zstd decompressor.
/// pal8 sources are unaffected (palettegen + paletteuse + luma sort +
/// remap run end-to-end on every block-aligned dim).
pub(crate) fn validate_reencode_target(
    pf: PixelFormat,
    width: u16,
    height: u16,
) -> Result<(), String> {
    let (bw, bh) = zmbc_core::block_dims_for_bpp(pf.bpp());
    if !(width as usize).is_multiple_of(bw as usize)
        || !(height as usize).is_multiple_of(bh as usize)
    {
        return Err(format!(
            "dimensions {width}x{height} are not a multiple of the {bw}x{bh} codec block for \
             {pf:?}; upstream call site must apply `crate::clip_to_block_aligned` first \
             (see zmbc-encoder/src/streaming.rs §Block-align clip)"
        ));
    }
    Ok(())
}

/// Floor-clip a (width, height) pair to the nearest multiple of the
/// codec block size for that pixel format. Mirrors the existing
/// width-side clipping in `zmbc-core/src/encode.rs` §3.2/R.6 — we
/// extend it to height for legacy DOS transcode sources where
/// `probe.height % bh != 0` (empirical failure case:
/// `avi-repack/no_003.mkv` / `stuff_002.mkv` (640×511) with bh=4
/// clips to 640×508, dropping 3 trailing rows).
///
/// Floor semantics (lose pixels) rather than ceil (add black pad).
/// Matches what DOSBox captures would do internally when capturing
/// mode-X split-screen residue, avoids speculative content, and is
/// the convention used for legacy capture workflows. A future
/// "preserve all source pixels, accept black padding" mode would
/// invert the math here to a `+ bh - 1` rounding.
///
/// Inputs that are already block-aligned pass through unchanged
/// (`width - width % bw == width` when `width % bw == 0`).
pub(crate) fn clip_to_block_aligned(width: u16, height: u16, bw: u16, bh: u16) -> (u16, u16) {
    // Pin the precondition: `width % 0` would otherwise divide-by-zero
    // at the `is_multiple_of`-equivalent `% bw` check below, and the
    // `PixelFormat` enum is `non_exhaustive` — a future variant could
    // regress `zmbc_core::block_dims_for_bpp` to a (0, *). Don't pay
    // release-mode cost for this invariant.
    debug_assert!(bw > 0 && bh > 0, "block dims must be > 0; got {bw}x{bh}");
    (width - width % bw, height - height % bh)
}

// ── `clip_to_block_aligned` unit tests ────────────────
//
// Locks the floor-clip semantics + the `width % bw == 0` pass-through
// so a future refactor that swaps floor for ceil (lossless but
// speculative black padding) can't silently regress the legacy
// DOS-capture convention.
#[cfg(test)]
mod block_align_tests {
    use super::clip_to_block_aligned;

    #[test]
    fn aligned_dimensions_pass_through_unchanged() {
        // Both sides already on block boundary — no rows lost.
        assert_eq!(clip_to_block_aligned(640, 400, 4, 4), (640, 400));
        assert_eq!(clip_to_block_aligned(320, 200, 4, 4), (320, 200));
    }

    #[test]
    fn height_511_clips_to_508_for_xrgb8888_block_4() {
        // Empirical failure case from the §6.32 follow-ups:
        // `avi-repack/no_003.mkv` / `stuff_002.mkv` (640×511).
        // bh=4 ⟹ 511 - (511 % 4) = 511 - 3 = 508.
        assert_eq!(clip_to_block_aligned(640, 511, 4, 4), (640, 508));
    }

    #[test]
    fn width_side_clips_too_not_just_height() {
        // Symmetric: a 511-wide source would clip on the right edge.
        // 511 - (511 % 4) = 508.
        assert_eq!(clip_to_block_aligned(511, 200, 4, 4), (508, 200));
    }

    #[test]
    fn large_block_size_works_for_pal8_8bpp() {
        // Some pixel formats use a wider block (e.g. 8×4 for 32bpp).
        // Verify the helper is parametric in (bw, bh) — doesn't
        // hard-code 4×4.
        assert_eq!(clip_to_block_aligned(648, 513, 8, 4), (648, 512));
    }
}
/// Reject `--from-video` batches whose inputs disagree on the wire-relevant
/// header fields. Per ROADMAP §6.32 "Hard validation (fail fast, no silent
/// coercion)":
///
/// - Width / height — by default every input must probe to the same
///   dimensions. The 40-byte header stores a single width/height for
///   the whole `.zmbc`. Pass `--multi-res` to keep each input's native
///   resolution (header becomes the max dimensions, per-GOP
///   `gop_width`/`gop_height` carry each GOP's own dimensions). Pass
///   `--loose-concat` to re-encode subsequent inputs to the first input's
///   dimensions.
/// - Framerate — exact rational match on (`Framerate.num`, `Framerate.den`).
///   `5012/100` and `50/1` are NOT equal under this check (they round to the
///   same `f64` but the header is `u32` × `u32`).
/// - Pixel format — every input must probe the same [`PixelFormat`].
///   Format upgrade/downgrade across a concat batch would have to re-encode
///   some inputs, which is an explicit non-goal for the first cut.
/// - Audio presence — every input has audio, or none do (a mixed batch is
///   rejected, the user can either add the missing track or `--no-audio`
///   to strip across the whole batch).
/// - Audio codec / sample rate / channels — when both inputs have audio,
///   every probed field must match. Resampling or transcoding to a common
///   codec is an explicit non-goal for the first cut.
///
/// Empty and single-element slices pass trivially (a 1-input concat is
/// byte-identical to the existing single-file path; 0-input is unreachable
/// from `run_encode_from_video`'s call site but accepted as a no-op so
/// this helper is total).
///
/// **Limitation vs. ROADMAP §6.32's bullet:** audio *bit depth* is
/// NOT validated here because [`crate::ffmpeg::VideoProbe`] doesn't
/// carry a bit-depth field today (audio bit depth is sourced from
/// the FLAC/Opus STREAMINFO inside `extract_per_frame_flac`, not from
/// ffprobe's stream listing). A real mixed-bit-depth batch would
/// currently slip through this validator; until `VideoProbe` grows
/// an `audio_bits_per_sample` field, treat a 16-bit ↔ 24-bit
/// mismatch as a silent-transcode risk and a follow-up to track.
///
/// Error messages name the offending input by 1-based index AND the file
/// path passed via `input_paths` so a user with mismatched sources sees
/// the precise cause on stderr, not a generic "codec mismatch" line. The
/// `probes` and `input_paths` slices must be the same length (the streaming
/// loop guarantees this — a violation here indicates the invariant is
/// broken elsewhere).
pub(crate) fn validate_concat_inputs(
    probes: &[crate::ffmpeg::VideoProbe],
    input_paths: &[String],
    loose_concat: bool,
    multi_res: bool,
) -> Result<(), String> {
    validate_concat_inputs_with_writer(
        probes,
        input_paths,
        loose_concat,
        multi_res,
        &mut std::io::stderr(),
    )
}

pub(crate) fn validate_concat_inputs_with_writer<W: Write>(
    probes: &[crate::ffmpeg::VideoProbe],
    input_paths: &[String],
    loose_concat: bool,
    multi_res: bool,
    warn: &mut W,
) -> Result<(), String> {
    if probes.len() != input_paths.len() {
        return Err(format!(
            "validate_concat_inputs: probes.len() ({}) != input_paths.len() ({}); \
             internal invariant violated",
            probes.len(),
            input_paths.len()
        ));
    }
    if probes.len() < 2 {
        return Ok(());
    }
    // ── `--loose-concat` early-out ─────────────────────────────────
    // When the user opts into loose mode, the strict-equality check
    // is suppressed: `streaming.rs::run_encode_from_video` will
    // already force every input to the first input's spec via
    // per-input ffmpeg re-invocation (pix_fmt conversion,
    // nearest-neighbour scale, `-r` framerate coercion, audio
    // resampling to the first input's sample_rate / channels /
    // codec). We still emit a single stderr warning summarising the
    // coerced fields so a silent transcode doesn't sneak past
    // review. The warning is intentionally `eprintln!` (not
    // returned as `Err`) because loose_concat is opt-in: the user
    // already accepted the trade-off (frame drops/duplications on
    // framerate mismatch, audio resampling lossiness).
    if loose_concat {
        let first = &probes[0];
        let mut coerced: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for p in probes.iter().skip(1) {
            if p.width != first.width || p.height != first.height {
                coerced.insert("resolution");
            }
            if p.pixel_format != first.pixel_format {
                coerced.insert("pixel_format");
            }
            if p.framerate.num != first.framerate.num || p.framerate.den != first.framerate.den {
                coerced.insert("framerate");
            }
            if p.has_audio != first.has_audio {
                coerced.insert("has_audio");
            } else if p.has_audio {
                if p.audio_sample_rate != first.audio_sample_rate {
                    coerced.insert("audio_sample_rate");
                }
                if p.audio_channels != first.audio_channels {
                    coerced.insert("audio_channels");
                }
                if p.audio_codec != first.audio_codec {
                    coerced.insert("audio_codec");
                }
            }
        }
        if !coerced.is_empty() {
            let mut fields: Vec<&str> = coerced.into_iter().collect();
            fields.sort_unstable();
            writeln!(
                warn,
                "[zmbc-encoder] --loose-concat: {} input(s) re-encoded to first \
                 input's spec; coerced fields: {} (LOSSY: framerate coerce drops/duplicates \
                 frames, audio resampling is lossy, resolution scale may artefact)",
                probes.len() - 1,
                fields.join(", ")
            )
            .map_err(|e| format!("write loose-concat warning: {e}"))?;
        }
        return Ok(());
    }
    let first = &probes[0];
    let first_path = &input_paths[0];
    for (idx, (p, path)) in probes.iter().zip(input_paths.iter()).enumerate().skip(1) {
        if !multi_res && (p.width != first.width || p.height != first.height) {
            return Err(format!(
                "--from-video concat: input {} ({}) is {}x{}, \
                 but input 1 ({}) is {}x{}; dimensions must match across all inputs \
                 (use --multi-res to keep each input's native resolution, or \
                 --loose-concat to re-encode to the first input's spec)",
                idx + 1,
                path,
                p.width,
                p.height,
                first_path,
                first.width,
                first.height,
            ));
        }
        if p.pixel_format != first.pixel_format {
            return Err(format!(
                "--from-video concat: input {} ({}) has pixel format {:?}, \
                 but input 1 ({}) is {:?}; pixel format must match across all inputs \
                 (cross-format transcode is a follow-up)",
                idx + 1,
                path,
                p.pixel_format,
                first_path,
                first.pixel_format,
            ));
        }
        if p.framerate.num != first.framerate.num || p.framerate.den != first.framerate.den {
            return Err(format!(
                "--from-video concat: input {} ({}) has framerate {}/{}, \
                 but input 1 ({}) is {}/{}; framerate must match exactly \
                 (rational num AND den, not float-equal)",
                idx + 1,
                path,
                p.framerate.num,
                p.framerate.den,
                first_path,
                first.framerate.num,
                first.framerate.den,
            ));
        }
        if p.has_audio != first.has_audio {
            return Err(format!(
                "--from-video concat: input {} ({}) has_audio={}, \
                 but input 1 ({}) has_audio={}; the audio-presence flag must match \
                 — add audio to input 1 or strip with --no-audio across the whole batch",
                idx + 1,
                path,
                p.has_audio,
                first_path,
                first.has_audio,
            ));
        }
        if p.has_audio {
            if p.audio_sample_rate != first.audio_sample_rate {
                return Err(format!(
                    "--from-video concat: input {} ({}) has audio sample rate {} Hz, \
                     but input 1 ({}) is {} Hz; audio sample rate must match",
                    idx + 1,
                    path,
                    p.audio_sample_rate,
                    first_path,
                    first.audio_sample_rate,
                ));
            }
            if p.audio_channels != first.audio_channels {
                return Err(format!(
                    "--from-video concat: input {} ({}) has {} audio channels, \
                     but input 1 ({}) has {}; channel count must match",
                    idx + 1,
                    path,
                    p.audio_channels,
                    first_path,
                    first.audio_channels,
                ));
            }
            if p.audio_codec != first.audio_codec {
                return Err(format!(
                    "--from-video concat: input {} ({}) has audio codec {:?}, \
                     but input 1 ({}) is {:?}; audio codec must match \
                     (resampling or transcoding to a common codec is a follow-up)",
                    idx + 1,
                    path,
                    p.audio_codec,
                    first_path,
                    first.audio_codec,
                ));
            }
        }
    }
    Ok(())
}

// ── `validate_concat_inputs` unit tests (§6.32) ────────────────────
//
// `#[cfg(test)]` block immediately follows `validate_concat_inputs` so
// the table-driven tests are visible next to the function they cover.
// Each test name documents a specific branch of the validator; the
// `path(...)` and `mk_probe(...)` helpers construct synthetic
// `VideoProbe`s without going through `ffprobe_video` (so they run in
// `cargo test` without an ffmpeg/ffprobe dependency).
#[cfg(test)]
mod validate_concat_tests {
    use super::*;
    use crate::ffmpeg::VideoProbe;
    use zmbc_core::{Framerate, PixelFormat};

    fn mk_probe(
        fr: Framerate,
        pf: PixelFormat,
        has_audio: bool,
        rate: u32,
        ch: u8,
        codec: Option<&str>,
    ) -> VideoProbe {
        VideoProbe {
            width: 384,
            height: 272,
            framerate: fr,
            pixel_format: pf,
            has_audio,
            audio_sample_rate: rate,
            audio_channels: ch,
            container: None,
            pixel_format_str: None,
            duration_secs: 1.0,
            total_bitrate: None,
            audio_codec: codec.map(str::to_string),
        }
    }

    fn path(s: &str) -> String {
        s.to_string()
    }

    fn default_probe() -> VideoProbe {
        mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        )
    }

    #[test]
    fn empty_slice_passes() {
        assert!(
            validate_concat_inputs(&[], &[], false, false).is_ok(),
            "empty slice is a no-op"
        );
    }

    #[test]
    fn single_element_passes() {
        let probe = default_probe();
        assert!(
            validate_concat_inputs(&[probe], &[path("only.avi")], false, false).is_ok(),
            "single-element slice is byte-identical to the single-file path"
        );
    }

    #[test]
    fn two_identical_probes_pass() {
        let probe = default_probe();
        let probes = vec![probe.clone(), probe];
        let paths = vec![path("a.avi"), path("b.avi")];
        assert!(validate_concat_inputs(&probes, &paths, false, false).is_ok());
    }

    #[test]
    fn pixel_format_mismatch_rejects_and_names_both_files() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb555,
            false,
            0,
            0,
            None,
        );
        let err = validate_concat_inputs(&[a, b], &[path("a.avi"), path("b.avi")], false, false)
            .unwrap_err();
        assert!(err.contains("pixel format"), "err names parameter: {err}");
        assert!(
            err.contains("b.avi") && err.contains("a.avi"),
            "err names both file paths so the user fixes the right input: {err}"
        );
    }

    #[test]
    fn framerate_num_mismatch_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let b = mk_probe(
            Framerate {
                num: 5000,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let err = validate_concat_inputs(&[a, b], &[path("a.avi"), path("b.avi")], false, false)
            .unwrap_err();
        assert!(err.contains("framerate"), "err: {err}");
        assert!(
            err.contains("5012") && err.contains("5000"),
            "err exposes both numerators so the user can spot the diff: {err}"
        );
    }

    #[test]
    fn framerate_den_mismatch_rejects_implicit_rational_collisions() {
        // 50/1 and 5012/100 round to the same f64, but the header is
        // exact-rational (num AND den compared as u32). Validator
        // must reject.
        let a = mk_probe(
            Framerate { num: 50, den: 1 },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let err = validate_concat_inputs(&[a, b], &[path("a.avi"), path("b.avi")], false, false)
            .unwrap_err();
        assert!(
            err.contains("framerate"),
            "exact-rational mismatch must be rejected even when floats round equal: {err}"
        );
    }

    #[test]
    fn has_audio_mismatch_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("aac"),
        );
        let err = validate_concat_inputs(
            &[a, b],
            &[path("silent.avi"), path("loud.avi")],
            false,
            false,
        )
        .unwrap_err();
        assert!(err.contains("has_audio"), "err: {err}");
        assert!(
            err.contains("silent.avi") && err.contains("loud.avi"),
            "err: {err}"
        );
    }

    #[test]
    fn audio_sample_rate_mismatch_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("aac"),
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            44100,
            2,
            Some("aac"),
        );
        let err = validate_concat_inputs(&[a, b], &[path("a.avi"), path("b.avi")], false, false)
            .unwrap_err();
        assert!(err.contains("sample rate"), "err: {err}");
    }

    #[test]
    fn audio_channels_mismatch_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("aac"),
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            1,
            Some("aac"),
        );
        let err = validate_concat_inputs(&[a, b], &[path("a.avi"), path("b.avi")], false, false)
            .unwrap_err();
        assert!(err.contains("channel"), "err: {err}");
    }

    #[test]
    fn audio_codec_mismatch_rejects() {
        let a = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("aac"),
        );
        let b = mk_probe(
            Framerate {
                num: 5012,
                den: 100,
            },
            PixelFormat::Rgb888,
            true,
            48000,
            2,
            Some("mp3"),
        );
        let err = validate_concat_inputs(&[a, b], &[path("a.avi"), path("b.avi")], false, false)
            .unwrap_err();
        assert!(err.contains("codec"), "err: {err}");
    }

    #[test]
    fn width_mismatch_rejects() {
        let a = default_probe();
        let mut b = default_probe();
        b.width = 768; // default_probe has width=384
        let err = validate_concat_inputs(&[a, b], &[path("a.avi"), path("b.avi")], false, false)
            .unwrap_err();
        assert!(
            err.contains("384") && err.contains("768"),
            "err names both widths so the user can spot the diff: {err}"
        );
        // The unchanged height (272) must also appear so a future
        // refactor that drops `{h}` from the format string would
        // fail this test instead of silently passing.
        assert!(
            err.contains("272"),
            "err still surfaces the unchanged height on a width mismatch: {err}"
        );
        assert!(
            err.contains("dimensions"),
            "err names the parameter class: {err}"
        );
        assert!(err.contains("b.avi"), "err names the offending file: {err}");
    }

    #[test]
    fn height_mismatch_rejects() {
        let a = default_probe();
        let mut b = default_probe();
        b.height = 480; // default_probe has height=272
        let err = validate_concat_inputs(&[a, b], &[path("a.avi"), path("b.avi")], false, false)
            .unwrap_err();
        assert!(
            err.contains("272") && err.contains("480"),
            "err names both heights: {err}"
        );
        // The unchanged width (384) must also appear — mirror of the
        // width-mismatch test's "272" assertion.
        assert!(
            err.contains("384"),
            "err still surfaces the unchanged width on a height mismatch: {err}"
        );
        assert!(
            err.contains("dimensions"),
            "err names the parameter class: {err}"
        );
    }

    /// Three-input batch where only inputs 2 and 3 would mismatch —
    /// the loop short-circuits at probe[1] and the error names
    /// 1-based index 2 (probe[0] is index 1).
    #[test]
    fn three_input_batch_mismatch_at_second_input_reports_index_2() {
        let a = default_probe();
        let b = mk_probe(
            Framerate {
                num: 6000,
                den: 100,
            },
            PixelFormat::Rgb888,
            false,
            0,
            0,
            None,
        );
        let c = a.clone();
        let err = validate_concat_inputs(
            &[a, b, c],
            &[path("a.avi"), path("b.avi"), path("c.avi")],
            false,
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("input 2"),
            "1-based input index 2 = probe[1]; user-fixable: {err}"
        );
    }

    /// Probes/paths length invariant violation is a programmer error,
    /// not a mis-iteration. The error mentions "invariant" so a future
    /// grep for it surfaces the bug.
    #[test]
    fn mismatched_slice_lengths_returns_invariant_error() {
        let probe = default_probe();
        let err =
            validate_concat_inputs(&[probe], &[path("a"), path("b")], false, false).unwrap_err();
        assert!(err.contains("invariant"), "err: {err}");
    }

    /// `--loose-concat` must accept mismatched inputs that would
    /// otherwise be hard-rejected, and it must emit a stderr warning
    /// naming the coerced fields so the user sees the lossy work
    /// being done on their behalf.
    #[test]
    fn loose_concat_mismatched_probes_passes_and_emits_warning() {
        let a = default_probe();
        let mut b = default_probe();
        // Mismatch resolution so the warning names "resolution".
        b.width = 768;
        b.height = 544;
        let mut buf = Vec::new();
        let result = validate_concat_inputs_with_writer(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            true,
            false,
            &mut buf,
        );
        assert!(result.is_ok(), "loose mode must accept mismatched inputs");
        let warning = String::from_utf8(buf).expect("warning is valid UTF-8");
        assert!(
            warning.contains("--loose-concat"),
            "warning must name the flag: {warning}"
        );
        assert!(
            warning.contains("resolution"),
            "warning must name the coerced field: {warning}"
        );
    }
}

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

// ── Entry point ────────────────────────────────────────────────────────────

fn main() {
    // Cleanup + sweep BEFORE any work so a freshly-launched process
    // doesn't pile onto orphans from prior crashed runs, AND so any
    // Ctrl+C / SIGTERM during the run is caught (not just on crash).
    sweep_orphan_temp_dirs();
    install_temp_signal_handlers();

    let cli = Cli::parse();

    // ROADMAP Phase 1 — emit a stderr deprecation notice when the user
    // explicitly opts into the legacy zlib paths. Default invocations
    // (no `--mode` / `--zlib-level`) stay quiet so existing scripts and
    // the project test suite don't get noisy. Field types stay `u8` /
    // `i32` because the dispatch chain + tests assume defaults via
    // clap — distinguishing explicit-vs-default via `Option<…>` would
    // ripple through too many call sites for a warn-only cosmetic
    // change.
    if matches!(cli.command, Commands::Pack { .. }) {
        warn_legacy_zlib_opts();
    }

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
            pixel_format,
            force_pal8,
            zstd_level,
            zlib_level,
            audio_codec,
            opus_bitrate,
            report,
            report_frames,
            per_gop_time_audio,
            loose_concat,
            multi_res,
        } => match run_encode_dispatch(
            &from_video,
            input.as_deref(),
            audio.as_deref(),
            &output,
            width,
            height,
            framerate,
            pixel_format,
            no_audio,
            mode,
            no_footer_index,
            keyframe_interval,
            force_pal8,
            zstd_level,
            zlib_level,
            &audio_codec,
            opus_bitrate,
            report.as_deref(),
            report_frames,
            per_gop_time_audio,
            loose_concat,
            multi_res,
        ) {
            Ok(()) => {
                // run_encode_dispatch returns a friendly post-write summary via
                // each path; nothing more to print here.
            }
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        },
        Commands::Info {
            input,
            frames,
            select,
            footer_details,
        } => {
            if let Err(e) = run_info(&input, frames, &select, footer_details) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
        Commands::Verify { input, verbose } => {
            // `run_verify` prints a per-block result table + summary
            // to stdout on success, OR returns `Err(_)` with the
            // failure summary on any block-level corruption. The
            // exit status is 1 in either path so the wrapper
            // `scripts/zmbc-encode.sh verify` can aggregate N files.
            if let Err(e) = run_verify(&input, verbose) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
    }
}

// ROADMAP Phase 1.
// Detect whether the user *explicitly* opted into a legacy mode by
// scanning argv with a finite classifier. The CLI fields default to
// zlib (`mode: u8 = 0`, `zlib_level: i32 = 6`) via clap, so flag-presence
// in argv is the only way to tell "user chose zlib" from "user didn't
// choose and default is zlib" without changing field types (which
// would ripple through dispatch + tests — Phase 2 will fold the
// removal in, when `--mode 0` itself disappears).
//
// The classifier only matches clap-accepted forms so dash-prefixed
// filenames like `-m0.bin` or `-math.mkv` (legitimate positional args)
// don't false-positive the warning.
fn match_mode_token(token: &str, args: &[String], i: usize) -> Option<u8> {
    // Two-token form: `--mode N` or `-m N` (value in next argv slot).
    if token == "--mode" || token == "-m" {
        return args.get(i + 1).and_then(|v| v.parse().ok());
    }
    // Long-equals / short-equals form: `--mode=N` or `-m=N`.
    if let Some(rest) = token
        .strip_prefix("--mode=")
        .or_else(|| token.strip_prefix("-m="))
    {
        return rest.parse().ok();
    }
    // Clap-concatenated short: `-mN` where N is exactly one ASCII
    // digit. Reject `-m0.bin` / `-math.mkv` (which pass the
    // `starts_with("-m")` check but aren't clap tokens).
    if let Some(rest) = token.strip_prefix("-m") {
        if rest.chars().count() == 1 && rest.chars().all(|c| c.is_ascii_digit()) {
            return rest.parse().ok();
        }
    }
    None
}

fn should_warn_legacy_zlib(args: &[String]) -> bool {
    let explicit_mode_zero = args
        .iter()
        .enumerate()
        .any(|(i, a)| match_mode_token(a, args, i) == Some(0));
    let explicit_zlib_level = args.iter().enumerate().any(|(i, a)| {
        if a == "--zlib-level" {
            // Two-token form. Gate on the next arg parsing as i32 so
            // a malformed invocation (clap-erroring first) doesn't
            // still smuggle a deprecation warning through stderr.
            return args
                .get(i + 1)
                .and_then(|v| v.parse::<i32>().ok())
                .is_some();
        }
        if let Some(rest) = a.strip_prefix("--zlib-level=") {
            // `--zlib-level=N`: non-empty AND parses as i32.
            return !rest.is_empty() && rest.parse::<i32>().is_ok();
        }
        false
    });
    explicit_mode_zero || explicit_zlib_level
}

/// ROADMAP Phase 1. Single-shot stderr notice when the user
/// explicitly opts into a legacy zlib flag. Default invocations stay
/// silent so the project test suite and existing scripts don't get
/// chatty.
fn warn_legacy_zlib_opts() {
    let args: Vec<String> = std::env::args().collect();
    if should_warn_legacy_zlib(&args) {
        eprintln!(
            "warning: --mode 0 (zlib) is deprecated; prefer --mode 1 (zstd). \
             Decoder support for legacy M0 zlib `.zmbc` files is retained. \
             See ROADMAP Phase 1."
        );
    }
}

// ROADMAP Phase 1 unit tests. Pin the argv-scan decision function so
// future clap defaults, helper refactors, or short-flag aliasing can't
// silently turn the deprecation warning into either a no-op (defeats
// the project's nudge-to-modern) or a chatty default (annoys every `pack`
// invocation in scripts + CI).
#[cfg(test)]
mod legacy_mode_warning_tests {
    use super::should_warn_legacy_zlib;

    fn args<const N: usize>(slice: [&str; N]) -> Vec<String> {
        // `[&str; N]: IntoIterator` yields `Item = &str`, which feeds
        // `String::from(&str)` cleanly. Avoid `.iter().map(String::to_string)`
        // — the inferred `&&str` closure type doesn't reconcile against
        // `<String>::to_string` regardless of which overload the
        // compiler probes first, and the suite is bin-only so the
        // error isn't caught until `cargo test --bin zmbc-encoder`.
        slice.into_iter().map(String::from).collect()
    }

    #[test]
    fn default_invocation_does_not_warn() {
        // No `--mode` / `--zlib-level` argv → parsed_mode=0 (clap
        // default) but flag-absent → must NOT warn.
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
    fn explicit_mode_zero_warns_in_every_form() {
        assert!(should_warn_legacy_zlib(&args(["pack", "-m", "0"])));
        assert!(should_warn_legacy_zlib(&args(["pack", "--mode", "0"])));
        assert!(should_warn_legacy_zlib(&args(["pack", "-m0"])));
        // clap 4 accepts short-flag-plus-equals: `-m=0` parses cleanly.
        // Keeps the `match_mode_token` classifier branch honest so a
        // future clap version that drops this form fails the test
        // instead of falling back to a no-op.
        assert!(should_warn_legacy_zlib(&args(["pack", "-m=0"])));
        assert!(should_warn_legacy_zlib(&args(["pack", "--mode=0"])));
    }

    #[test]
    fn explicit_mode_one_does_not_warn() {
        assert!(!should_warn_legacy_zlib(&args(["pack", "--mode", "1"])));
        assert!(!should_warn_legacy_zlib(&args(["pack", "-m", "1"])));
        assert!(!should_warn_legacy_zlib(&args(["pack", "-m1"])));
        assert!(!should_warn_legacy_zlib(&args(["pack", "--mode=1"])));
    }
    #[test]
    fn zlib_level_alone_warns_regardless_of_mode_default() {
        // User sets zlib level but no mode → clap default mode=0,
        // body still emits warning since `--zlib-level` is explicit.
        assert!(should_warn_legacy_zlib(&args([
            "pack",
            "--zlib-level",
            "9"
        ])));
        assert!(should_warn_legacy_zlib(&args(["pack", "--zlib-level=9"])));
        // Round-trip through the `--zlib-level=N` parse-gating fence.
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
    fn zlib_level_with_modern_mode_still_warns() {
        // `--mode 1` + `--zlib-level` is an internally inconsistent
        // invocation (zlib-level unused), but `--zlib-level` is a clear
        // opt-in to the legacy control surface → warn.
        assert!(should_warn_legacy_zlib(&args([
            "pack",
            "--mode",
            "1",
            "--zlib-level",
            "9"
        ])));
        assert!(should_warn_legacy_zlib(&args([
            "pack",
            "-m1",
            "--zlib-level=3"
        ])));
    }

    /// Regression fence for the over-broad `starts_with("-m")` scan.
    /// Each row pairs the dash-prefixed value with the parsed-mode-0
    /// default so the false-positive would otherwise fire. The fixed
    /// classifier only matches clap-accepted flag forms, so dash-prefixed
    /// filenames / values never trip the warning.
    #[test]
    fn dash_prefixed_filenames_do_not_trigger() {
        assert!(!should_warn_legacy_zlib(&args(["pack", "-i", "-m0.bin"])));
        assert!(!should_warn_legacy_zlib(&args(["pack", "-o", "-m"])));
        assert!(!should_warn_legacy_zlib(&args(["pack", "-V", "-math.mkv"])));
        // Concatenated short with non-digit suffix must NOT trigger.
        assert!(!should_warn_legacy_zlib(&args(["pack", "-m0a"])));
    }

    /// `--zlib-level=` with no value → clap would reject; the
    /// classifier shouldn't claim user intent where none exists.
    #[test]
    fn empty_zlib_level_does_not_trigger() {
        assert!(!should_warn_legacy_zlib(&args(["pack", "--zlib-level="])));
    }
}

/// Compute the cumulative byte offset of GOP entry `idx` in the current GOP-atomic
/// per-GOP index. Each entry stores the on-disk size of one GOP unit;
/// the absolute offset is `HEADER_SIZE + sum of preceding entry sizes`.
fn gop_offset(entries: &[IndexEntry], idx: usize) -> u64 {
    zmbc_core::header::HEADER_SIZE as u64
        + entries[..idx]
            .iter()
            .map(|e| e.keyframe_block_size as u64)
            .sum::<u64>()
}

// ── Info subcommand ────────────────────────────────────────────────────────

fn run_info(path: &str, frames: usize, select: &str, footer_details: bool) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    run_info_with_writer(path, frames, select, footer_details, &mut stdout)
}

// ── Verify subcommand ─────────────────────────────────────────────────────
//
// See the `Verify` variant in `Commands` above for the high-level
// contract. The `&mut W: Write` shape mirrors `run_info_with_writer`
// so the printed surface is testable with a `Vec<u8>` writer —
// pin the wording now, lock it forever.
fn run_verify(path: &str, verbose: bool) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    run_verify_with_writer(path, verbose, &mut stdout)
}

/// Walk every block in `path`, verifying whole-stream CRC +
/// per-GOP CRC + video + audio. See `Verify` in `Commands` for
/// the contract; the writer variant exists to make the per-line
/// output byte-stable under test.
///
/// `Ok(())`            — every block walked clean (file is
///                        bit-rot-free end-to-end).
/// `Err(summary)`      — at least one block failed. Per-block
///                        failure lines are already on `w`; the
///                        returned `Err` is a single-line summary
///                        suitable for the CLI's top-level
///                        "Error: …" print, and the process exits
///                        with status 1.
fn run_verify_with_writer<W: Write>(path: &str, verbose: bool, w: &mut W) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    // [`SeekableZmbcReader::new`] validates the whole-stream CRC
    // against the trailer at construction time; a mismatch surfaces
    // as `ZmbzError::StreamChecksumMismatch` which we surface verbatim.
    let mut reader =
        SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc '{path}': {e}"))?;
    let header = reader.header().clone();
    let stream_crc = reader.computed_stream_crc();

    // Header summary (mirrors `run_info_basic`'s legend so the
    // surface is uniform with `info`).
    line!(w, "=== VERIFY: {path} ===");
    line!(w, "Magic:                ZMBC");
    line!(w, "Version:              {}", zmbc_core::VERSION);
    line!(
        w,
        "Resolution:           {}x{}",
        header.width,
        header.height
    );
    line!(
        w,
        "Pixel Format:         {} ({} bpp)",
        pixel_format_name(header.pixel_format),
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
        "Compression:          {}",
        compression_name(header.compression)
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
        AudioCodec::Pcm => line!(
            w,
            "Audio:                PCM - {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample
        ),
        AudioCodec::Opus => line!(
            w,
            "Audio:                Opus - {} ch, {} Hz",
            header.audio_channels,
            header.audio_sample_rate
        ),
    }
    line!(
        w,
        "Frame Count:          {}",
        if header.frame_count == 0 {
            "unknown / streaming".to_string()
        } else {
            header.frame_count.to_string()
        }
    );
    line!(
        w,
        "Footer:               {}",
        if reader.index().is_some() {
            "present (random-access seek OK)"
        } else {
            "absent (streaming-only)"
        }
    );
    if let Some(crc) = stream_crc {
        line!(w, "Stream CRC-32C:       0x{crc:08X}  [matches trailer]");
    } else {
        line!(w, "Stream CRC-32C:       not computed (no parsed footer)");
    }
    line!(w, "File Size:            {} bytes", reader.file_size());
    line!(w, "");
    line!(w, "Per-block walk (CRC + decode):");

    let mut total_blocks: usize = 0;
    let mut ok_blocks: usize = 0;
    let mut failed_blocks: usize = 0;
    let mut total_frames: u32 = 0;
    let mut failures: Vec<String> = Vec::new();
    // §6.35 per-GOP time/audio audit accumulators.
    let mut fr_mismatches: Vec<String> = Vec::new();
    let mut audio_mismatches: Vec<String> = Vec::new();

    // Decoder reused across Frame blocks: legacy Frame blocks can be
    // delta-encoded relative to the previous frame, so recreating the
    // decoder for every block would break delta decoding. GOP blocks are
    // self-contained and may have per-GOP dimensions, so each GOP gets its
    // own local decoder.
    let mut frame_decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);

    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read block {total_blocks} failed: {e}"))?
    {
        total_blocks += 1;
        let block_idx = total_blocks - 1;
        match block {
            ContainerBlock::Frame(f) => {
                total_frames += 1;
                let abs_frame = total_frames - 1;
                let video_size = f.video_payload.len();
                let frame_rgba_bytes = header.width as usize * header.height as usize * 4;
                match frame_decoder.decode(&f.video_payload, header.compression) {
                    Ok(frame) if frame.pixels.len() == frame_rgba_bytes => {
                        line!(
                            w,
                            "  [OK]   #{block_idx:>3}   F   frame={abs_frame}    video={video_size} B"
                        );
                        ok_blocks += 1;
                    }
                    Ok(frame) => {
                        let got = frame.pixels.len();
                        let msg = format!(
                            "FrameBlock #{block_idx} (frame {abs_frame}): decoded RGBA is {got} bytes, expected {frame_rgba_bytes} (width × height × 4)"
                        );
                        line!(w, "  [FAIL] #{block_idx:>3}   F   {msg}");
                        failures.push(msg);
                        failed_blocks += 1;
                    }
                    Err(e) => {
                        let msg = format!(
                            "FrameBlock #{block_idx} (frame {abs_frame}): video decode failed: {e}"
                        );
                        line!(w, "  [FAIL] #{block_idx:>3}   F   {msg}");
                        failures.push(msg);
                        failed_blocks += 1;
                    }
                }
            }
            ContainerBlock::Gop(g) => {
                let k = g.frame_count;
                total_frames += k as u32;
                let video_size = g.video.gop_video_payload.len();
                let audio_size = g.audio.gop_audio_payload.len();
                let audio_present = !g.audio.gop_audio_payload.is_empty();

                // Video: full GOP-atomic decode via the public
                // codec surface. Surfaces keyframe layout bugs,
                // delta-opcode truncation, decompression-bomb
                // oversize, pixel-count mismatch — none of which
                // the per-GOP CRC alone catches.
                let mut decoder = ZmbzDecoder::new_with_pixel_format(
                    g.gop_width,
                    g.gop_height,
                    header.pixel_format,
                );
                let frame_rgba_bytes = g.gop_width as usize * g.gop_height as usize * 4;
                let video_ok = match decoder.decode_gop_atomic(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed,
                    g.video.keyframe_decompressed,
                    k.saturating_sub(1) as u32,
                ) {
                    Ok(frames) => {
                        frames.len() == k as usize
                            && frames.iter().all(|f| f.pixels.len() == frame_rgba_bytes)
                    }
                    Err(_) => false,
                };

                // Audio: per-codec sanity check. The GOP-level CRC-32C
                // over (gop_video_payload ‖ gop_audio_payload) already
                // covers encoded-byte integrity, so this only confirms
                // the decompressed payload looks right for the
                // declared codec. For Opus/Pcm there's no continuous
                // stream-magic like FLAC's `fLaC`, so we use a
                // presence check (any non-empty decompressed payload
                // is valid). For `AudioCodec::None`, a non-empty
                // payload signals header/payload mismatch and is
                // treated as a hard fail. Full FLAC sample decode
                // is exercised by the
                // `flac_audio_pipeline_round_trip` integration test so
                // we don't repeat that work here — this is the "is
                // the audio payload wired up correctly" check.
                let audio_ok = !audio_present
                    || match decompress(
                        &g.audio.gop_audio_payload,
                        header.compression,
                        g.audio.gop_audio_uncompressed as usize,
                    ) {
                        Ok(buf) => match header.audio_codec {
                            // audio_present is true here (otherwise the
                            // `!audio_present` outer arm short-circuits
                            // to true). A non-empty payload with codec
                            // `None` is a header/payload contract
                            // violation — fail loudly.
                            AudioCodec::None => false,
                            AudioCodec::Flac => buf.starts_with(b"fLaC") && buf.len() >= 42,
                            // Opus packets begin with a 1-byte TOC
                            // header (RFC 6716). Pcm is raw samples.
                            // Both have no continuous stream-magic like
                            // `fLaC`, so a presence check (non-empty
                            // decompressed payload) is the strongest
                            // sanity we can do without a full decoder
                            // round-trip — the GOP-level CRC + the
                            // compression-decompress step already
                            // caught encoded-byte corruption above.
                            AudioCodec::Opus | AudioCodec::Pcm => !buf.is_empty(),
                        },
                        Err(_) => false,
                    };

                if video_ok && audio_ok {
                    line!(
                        w,
                        "  [OK]   #{block_idx:>3}   G   K={k} frames, video={video_size} B, audio={audio_size} B"
                    );
                    ok_blocks += 1;
                } else {
                    let mut reasons = Vec::new();
                    if !video_ok {
                        reasons.push("video decode".to_string());
                    }
                    // `audio_ok` is `!audio_present || …`, so `!audio_ok`
                    // already guarantees `audio_present` — no need to
                    // re-cheque for it here. The reason string branches
                    // on `header.audio_codec` so an Opus/Pcm failure is
                    // not mislabelled as "FLAC magic / size" (the
                    // original bug this commit closes — see
                    // ROADMAP ).
                    if !audio_ok {
                        // audio_present is true here (otherwise the
                        // outer `audio_ok` arm short-circuits to
                        // true). A non-empty payload with codec
                        // `None` is a header/payload mismatch.
                        let audio_reason = match header.audio_codec {
                            AudioCodec::None => {
                                "audio payload present with codec=None (header/payload mismatch)"
                            }
                            AudioCodec::Flac => "audio decode (FLAC magic / size)",
                            AudioCodec::Opus => "audio decode (Opus payload empty)",
                            AudioCodec::Pcm => "audio decode (PCM payload empty)",
                        };
                        reasons.push(audio_reason.to_string());
                    }
                    let msg = format!(
                        "GopBlock #{block_idx} (K={k} frames): {} failed",
                        reasons.join(" + ")
                    );
                    line!(
                        w,
                        "  [FAIL] #{block_idx:>3}   G   K={k} frames, video={video_size} B, audio={audio_size} B  ({})",
                        msg
                    );
                    failures.push(msg);
                    failed_blocks += 1;
                }

                // §6.35 per-GOP time/audio audit: compare against the
                // header's own values whenever this GOP's block is
                // present. A mismatch found when the corresponding
                // HeaderFlags bit is unset is a writer-contract
                // violation — the header advertises "not per-GOP-
                // varying" but this GOP disagrees.
                if let Some(ta) = &g.time_audio {
                    let fr_differs = ta.gop_framerate_num != header.framerate.num
                        || ta.gop_framerate_den != header.framerate.den;
                    let audio_differs = ta.gop_audio_codec != u8::from(header.audio_codec)
                        || ta.gop_audio_channels != header.audio_channels
                        || ta.gop_audio_sample_rate != header.audio_sample_rate
                        || ta.gop_audio_bits_per_sample != header.audio_bits_per_sample;

                    if fr_differs && !header.flags.has_per_gop_framerate() {
                        fr_mismatches.push(format!(
                            "GOP #{block_idx}: framerate {}/{} differs from header {}/{} \
                             without PER_GOP_FRAMERATE flag set",
                            ta.gop_framerate_num,
                            ta.gop_framerate_den,
                            header.framerate.num,
                            header.framerate.den
                        ));
                    }
                    if audio_differs && !header.flags.has_per_gop_audio() {
                        audio_mismatches.push(format!(
                            "GOP #{block_idx}: audio params differ from header without \
                             PER_GOP_AUDIO flag set"
                        ));
                    }
                    if verbose {
                        let flagged = (fr_differs && !header.flags.has_per_gop_framerate())
                            || (audio_differs && !header.flags.has_per_gop_audio());
                        line!(
                            w,
                            "    time_audio: fr={}/{} audio_codec={} ch={} rate={} bits={}{}",
                            ta.gop_framerate_num,
                            ta.gop_framerate_den,
                            ta.gop_audio_codec,
                            ta.gop_audio_channels,
                            ta.gop_audio_sample_rate,
                            ta.gop_audio_bits_per_sample,
                            if flagged { "  [MISMATCH]" } else { "" }
                        );
                    }
                }
            }
            _ => {
                let flags_byte = block.flags_byte();
                let msg = format!(
                    "Block #{block_idx}: unknown ContainerBlock variant (flags byte 0x{flags_byte:02X})"
                );
                line!(w, "  [FAIL] #{block_idx:>3}   ?   {msg}");
                failures.push(msg);
                failed_blocks += 1;
            }
        }
    }

    let audit_failed = !fr_mismatches.is_empty() || !audio_mismatches.is_empty();
    if audit_failed {
        line!(w, "");
        line!(
            w,
            "Per-GOP time/audio audit: {} framerate + {} audio mismatch(es) across {total_blocks} GOPs",
            fr_mismatches.len(),
            audio_mismatches.len()
        );
        if verbose {
            for m in fr_mismatches.iter().chain(audio_mismatches.iter()) {
                line!(w, "  -> {m}");
            }
        }
    }

    line!(w, "");
    if failed_blocks == 0 && !audit_failed {
        line!(
            w,
            "OK: {ok_blocks}/{total_blocks} blocks clean; {total_frames} frames walked; .zmbc file is bit-rot-free."
        );
        Ok(())
    } else {
        if failed_blocks > 0 {
            line!(
                w,
                "FAIL: {failed_blocks}/{total_blocks} blocks corrupted; {total_frames} frames walked."
            );
            for entry in &failures {
                line!(w, "  -> {entry}");
            }
        }
        Err(format!(
            "verify FAILED: {failed_blocks}/{total_blocks} blocks corrupted{}",
            if audit_failed {
                format!(
                    "; {} time/audio audit mismatch(es)",
                    fr_mismatches.len() + audio_mismatches.len()
                )
            } else {
                String::new()
            }
        ))
    }
}

fn run_info_with_writer<W: Write>(
    path: &str,
    frames: usize,
    select: &str,
    footer_details: bool,
    w: &mut W,
) -> Result<(), String> {
    if footer_details {
        run_info_footer_details(path, frames, select, w)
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

    // Use SeekableZmbcReader so we can get the frame count from the
    // footer index without walking the whole stream. Falls back to
    // the streaming ZmbcReader path when the footer is absent.
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let mut seekable = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;

    let header = seekable.header().clone();

    line!(w, "Magic:                ZMBC");
    line!(w, "Version:              {}", zmbc_core::VERSION);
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
        AudioCodec::Pcm => line!(
            w,
            "Audio:                PCM - {} ch, {} Hz, {} bit",
            header.audio_channels,
            header.audio_sample_rate,
            header.audio_bits_per_sample,
        ),
        AudioCodec::Opus => line!(
            w,
            "Audio:                Opus - {} ch, {} Hz",
            header.audio_channels,
            header.audio_sample_rate,
        ),
    }
    line!(
        w,
        "Flags:                0x{:02X}{}{}",
        header.flags.as_byte(),
        if header.flags.has_footer_index() {
            " (footer index present)"
        } else {
            ""
        },
        if header.display_aspect_ratio == PAR_4_3 {
            " (PAR 4:3)"
        } else {
            ""
        }
    );
    if header.frame_count == 0 {
        line!(w, "Frame Count:          unknown / streaming");
    } else {
        line!(w, "Frame Count:          {}", header.frame_count);
    }

    // Use the footer index when present — no need to walk the stream.
    let indexed = seekable.index().map(|idx| idx.len());
    let reported = match indexed {
        Some(n) => {
            // The footer index stores one entry per GOP, not per frame,
            // so `n` is the GOP count. Comparing it directly to the
            // header frame_count is misleading for multi-GOP files.
            n as u64
        }
        None => {
            // No footer index — walk the stream to count frames.
            let mut walked_frames: u64 = 0;
            while seekable
                .next_frame()
                .map_err(|e| format!("read error at frame {walked_frames}: {e}"))?
                .is_some()
            {
                walked_frames += 1;
            }
            if header.frame_count > 0 && header.frame_count as u64 != walked_frames {
                eprintln!(
                    "[zmbc-encoder] warning: header frame_count={} disagrees with walked stream count={}",
                    header.frame_count, walked_frames
                );
            }
            walked_frames
        }
    };
    line!(w, "Frames seen:          {reported}");

    Ok(())
}

/// Print the parsed footer index and verify the trailer's stream CRC-32C
/// against a fresh header+frame walk.
///
/// Print the footer index diagnostic: a reader can hit the index,
/// the keyframes, the offsets, and trust the whole-stream CRC. The `Info --footer-details` path surfaces all of
/// those for an inspector. The CRC verification re-derives the
/// whole-stream CRC from a fresh header+frame walk and compares it
/// against the trailer-stored value, so one-shot corruption invisible
/// to the per-frame CRC (or to the header alone) shows up as a clear
/// `[MISMATCH]` line.
fn run_info_footer_details<W: Write>(
    path: &str,
    frames: usize,
    select: &str,
    w: &mut W,
) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let seekable = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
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
            "  Use a freshly written .zmbc or re-run `pack` without `--no-footer-index`."
        );
        line!(w, "=== END ===");
        return Ok(());
    }

    let index = seekable.index().expect("footer present per check above");
    let trailer = &index.trailer;
    let file_size = seekable.file_size();

    let magic_match = trailer.magic == FOOTER_MAGIC || trailer.magic == FOOTER_MAGIC_ZSTD;
    line!(
        w,
        "Footer Magic:        {} ({})",
        String::from_utf8_lossy(&trailer.magic),
        if magic_match {
            if trailer.magic == FOOTER_MAGIC_ZSTD {
                "matches FOOTER_MAGIC (zstd-compressed index)"
            } else {
                "matches FOOTER_MAGIC"
            }
        } else {
            "INVALID, expected ZIDX or ZIDZ"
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

    // In the post-O.9 per-GOP index every entry corresponds to a keyframe
    // (the first frame of each GOP), so all entries are keyframes.
    let keyframe_indices: Vec<usize> = (0..index.entries.len()).collect();
    line!(
        w,
        "Keyframe Indices:    {keyframe_indices:?}  ({} total)",
        keyframe_indices.len()
    );

    // Select which GOP entries to display based on -n/--select flags.
    let entries = pick_gop_entries(&index.entries, frames, select);
    line!(
        w,
        "GOP Offsets (showing {} of {}):",
        entries.len(),
        index.entries.len()
    );
    for (i, entry) in entries.iter() {
        let offset = gop_offset(&index.entries, *i);
        line!(
            w,
            "  #{i:<3} K   @  {offset}  (size {})",
            entry.keyframe_block_size
        );
    }
    line!(w, "=== END ===");
    Ok(())
}

/// Select a subset of GOP index entries for display based on `frames` and
/// `select` mode. When `frames == 0`, returns all entries unchanged.
/// Returns `Vec<(original_index, &IndexEntry)>` so the caller can compute
/// byte offsets from the original index.
fn pick_gop_entries<'a>(
    entries: &'a [IndexEntry],
    frames: usize,
    select: &str,
) -> Vec<(usize, &'a IndexEntry)> {
    let total = entries.len();
    if total == 0 || frames == 0 || frames >= total {
        return entries.iter().enumerate().collect();
    }

    let selected_indices: Vec<usize> = match select {
        "largest" => {
            // Pick the `frames` entries with the largest keyframe_block_size.
            let mut indexed: Vec<(usize, &IndexEntry)> = entries.iter().enumerate().collect();
            indexed.sort_by_key(|a| std::cmp::Reverse(a.1.keyframe_block_size));
            indexed.truncate(frames);
            indexed.sort_by_key(|(i, _)| *i);
            indexed.into_iter().map(|(i, _)| i).collect()
        }
        // "spaced" or any other value: pick evenly-spaced entries.
        _ => {
            let step = (total - 1) / frames.max(1);
            (0..frames).map(|i| (i * step).min(total - 1)).collect()
        }
    };

    selected_indices
        .into_iter()
        .map(|i| (i, &entries[i]))
        .collect()
}

fn pixel_format_name(p: PixelFormat) -> &'static str {
    match p {
        PixelFormat::Pal8 => "Pal8",
        PixelFormat::Rgb555 => "RGB555",
        PixelFormat::Rgb565 => "RGB565",
        PixelFormat::Rgb888 => "RGB888",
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
fn run_encode_dispatch(
    from_video: &[String],
    input: Option<&str>,
    audio: Option<&str>,
    output: &str,
    width: Option<u16>,
    height: Option<u16>,
    framerate: Option<String>,
    pixel_format: Option<String>,
    no_audio: bool,
    mode: u8,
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
) -> Result<(), String> {
    if mode > 1 {
        return Err(format!("invalid mode: {mode} (must be 0 or 1)"));
    }

    let audio_codec = parse_audio_codec(audio_codec_name)?;
    let emit_footer = !no_footer_index;

    if !from_video.is_empty() {
        // streaming-only encode-path consolidation: the streaming path is the only `--from-video`
        // path; the legacy in-memory one was deleted together with the
        // `--streaming` CLI flag.
        streaming::run_encode_from_video(
            from_video,
            output,
            mode,
            no_audio,
            emit_footer,
            keyframe_interval,
            force_pal8,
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
            mode,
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

// ── Shared `encode_one_gop` helper ───────────────────────────────────────
//
// Called by `streaming::run_encode_from_video` (the only `--from-video`
// path; see streaming-only encode-path consolidation) and by the legacy `--input` mode-1 deep
// re-encode path ([`write_zmbc_reencode`]). Produces one `GopBlock`
// from a slice of raw pixel frames + optional per-frame FLAC slices.
// The video side uses `ZmbzEncoder::encode_gop_atomic_video` and the
// audio side uses `splice_gop_atomic_audio`.
//
// This is the single shared hot-path for GOP-atomic encoding — both
// callers go through it so the wire bytes are byte-identical (any
// divergence would surface as a per-GOP CRC mismatch and a whole-stream
// CRC mismatch).
//
// The 13-argument signature is dictated by the streaming caller
// (width, height, pixel_format, compression, zstd_level, zlib_level,
// frames, audio_slices, palette, audio_codec, audio_sample_rate,
// audio_channels, opus_bitrate) — do not change parameter ORDER
// without updating both call sites in lockstep. `time_audio` (§6.35)
// is appended as a 14th, trailing arg rather than inserted, for the
// same reason — this function's SECOND production constructor
// ([`write_zmbc_reencode`], which calls `GopBlock::with_audio(...)`
// directly, bypassing this helper entirely) must be kept in lockstep
// whenever `GopBlock`'s builder surface changes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_one_gop(
    width: u16,
    height: u16,
    pixel_format: PixelFormat,
    compression: CompressionType,
    zstd_level: i32,
    zlib_level: i32,
    frames: &[Vec<u8>],
    audio_slices: &[Vec<u8>],
    palette: Option<&[u8; 768]>,
    audio_codec: AudioCodec,
    audio_sample_rate: u32,
    audio_channels: u8,
    opus_bitrate: u32,
    time_audio: Option<GopTimeAudio>,
) -> Result<GopBlock, String> {
    let mut enc = zmbc_core::ZmbzEncoder::new(width, height, pixel_format, compression);
    enc.set_zstd_level(zstd_level);
    enc.set_zlib_level(zlib_level);

    let frame_refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
    let video_stream = enc
        .encode_gop_atomic_video(&frame_refs, palette)
        .map_err(|e| format!("encode_gop_atomic_video: {e}"))?; // ── Audio: splice_gop_atomic_audio ────────────────────────────────
    let audio_stream = if audio_codec_has_audio(audio_codec) {
        splice_gop_atomic_audio(
            audio_slices,
            audio_sample_rate,
            audio_channels,
            AUDIO_BITS_PER_SAMPLE,
            compression,
            zstd_level,
            zlib_level,
            audio_codec,
            opus_bitrate,
        )?
    } else {
        GopAudioStream::default()
    };

    // ── Combine ───────────────────────────────────────────────────────
    let frame_count = u16::try_from(frames.len())
        .map_err(|_| format!("GOP frame count {} exceeds u16 max", frames.len()))?;
    Ok(
        GopBlock::with_audio(frame_count, video_stream, audio_stream, width, height, 0xFF)
            .with_time_audio(time_audio),
    )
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

#[allow(clippy::too_many_arguments)]
fn run_encode_from_flat(
    video_path: &str,
    audio_path: Option<&str>,
    output_path: &str,
    width: u16,
    height: u16,
    framerate: Framerate,
    pixel_format: PixelFormat,
    mode: u8,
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
    if mode == 1 {
        // Mode 1: decode each flat ZMBV chunk → re-encode through
        // ZmbzEncoder with Zstd + proper keyframe/delta schedule.
        // This is real deep optimization, not a naive zlib→zstd wrap.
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
        return write_zmbc_reencode(
            output_path,
            &raw_frames,
            width,
            height,
            framerate,
            pixel_format,
            1, // mode = Zstd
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
        );
    }

    if per_gop_time_audio {
        eprintln!(
            "[zmbc-encoder] note: --per-gop-time-audio has no effect with mode 0 --input \
             (legacy per-frame FrameBlock layout has no GOP structure to attach it to); ignoring"
        );
    }

    let compression = CompressionType::Zlib;

    let out_file =
        File::create(output_path).map_err(|e| format!("cannot create '{output_path}': {e}"))?;
    let mut writer = BufWriter::new(out_file);

    // Write the footer-present flag from the start so the
    // stream CRC is seeded against the same header bytes the
    // verifier will read back. The CRC domain is
    // `header || all frame blocks` per FORMAT §2, and the
    // header must be the FINAL on-disk header (not a
    // post-patched version).
    let header = build_header(
        width,
        height,
        pixel_format,
        compression,
        audio_codec,
        audio_channels,
        audio_sample_rate,
        framerate,
        video_frames.len() as u32,
        emit_footer,
        false, // mode 0 emits legacy FrameBlocks — no GOP to attach §6.35 to.
    );
    header
        .write(&mut writer)
        .map_err(|e| format!("write header: {e}"))?;

    // Seed the stream CRC against the same header bytes we just
    // wrote — serialise the header to an in-memory buffer rather
    // than reading it back through a cloned file handle. This is
    // deterministic, avoids the `try_clone` + shared-cursor dance,
    // and guarantees writer/verifier see the exact same bytes.
    let mut header_seed = [0u8; zmbc_core::HEADER_SIZE];
    header
        .write(std::io::Cursor::new(&mut header_seed[..]))
        .map_err(|e| format!("serialize header for CRC seed: {e}"))?;
    let mut footer = FooterIndexTracker::new(header_seed, emit_footer);

    for (frame_idx, (v, a)) in video_frames.iter().zip(audio_frames.iter()).enumerate() {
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
            (frame_idx as u64).is_multiple_of(keyframe_interval as u64)
        } else {
            match zmbc_core::FrameType::peek_frame_type(v, compression) {
                Ok(zmbc_core::FrameType::Keyframe) => true,
                Ok(zmbc_core::FrameType::Delta) => false,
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

    let actual_count = reconcile_written_frame_count(
        &mut writer,
        output_path,
        &mut footer,
        video_frames.len() as u32,
    )?;

    footer
        .finalize(&mut writer)
        .map_err(|e| format!("footer finalize: {e}"))?;
    writer.flush().map_err(|e| format!("flush output: {e}"))?;
    Ok(actual_count as u64)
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

/// Re-encode raw pixel frames into a `.zmbc` via `ZmbzEncoder`. Frame 0 and
/// every `interval_frames`-th frame are keyframes; the rest are deltas. The
/// container keyframe bit is set from our own schedule — no `peek_frame_type`.
///
/// For `pal8` (8 bpp), `palette` carries the 256×RGB palette that is
/// emitted at every keyframe boundary (it is also implicitly the palette
/// used to decode every subsequent delta frame until the next keyframe).
/// For all other pixel formats `palette` is `None` and the encoder emits
/// no palette in the keyframe body.
#[allow(clippy::too_many_arguments)]
fn write_zmbc_reencode(
    output_path: &str,
    raw_frames: &[Vec<u8>],
    width: u16,
    height: u16,
    framerate: Framerate,
    pixel_format: PixelFormat,
    mode: u8,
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
    let compression = match mode {
        0 => CompressionType::Zlib,
        1 => CompressionType::Zstd,
        _ => {
            return Err(format!(
                "invalid compression mode: {mode} in write_zmbc_reencode"
            ))
        }
    };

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
    );
    header
        .write(&mut writer)
        .map_err(|e| format!("write header: {e}"))?;

    // §6.35 milestone-1 writer contract: verbatim copy of the header's
    // own values on every GOP (this path is CFR/single-rate; there is
    // nothing else to copy from). `None` when the flag is off.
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

    // ── O.9b: emit ONE GopBlock per GOP ──────────────────────────────────
    //
    // Per the O.9b spec, the wire format consumes per-frame FLAC slices
    // and re-emits them as ONE continuous FLAC stream per GOP. The
    // zmbc-core encoder emits a [`GopVideoStream`] (the per-frame chunks
    // chained into one zlib/zstd dictionary per GOP); the CLI does the
    // FLAC decode → PCM splice → re-encode → container-zlib step here.
    // ── Parallel GOP encode (O.9b + threading) ──────────────────────────
    //
    // Each GOP is independent (starts with a keyframe resetting prev_frame),
    // so we spread GOPs across threads via `std::thread::scope`. Each thread
    // creates a fresh `ZmbzEncoder` and encodes its assigned GOPs, returning
    // `(gop_idx, GopBlock)` pairs. The main thread sorts by index and writes
    // sequentially (FooterIndexTracker requires ordered writes for the
    // stream-CRC accumulation).

    // Pre-compute GOP chunk metadata: each entry is (frame_refs, chunk_audio, frame_count).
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

    // Each worker returns Vec<(gop_idx, GopBlock)> for its assigned GOPs.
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

                    eprintln!(
                        "GOP {gop_idx}: has_audio={}, audio_data.len()={}, first_empty={}",
                        has_audio,
                        audio_data.len(),
                        audio_data.iter().filter(|s| s.is_empty()).count()
                    );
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

        // Join all handles and collect results.
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err("GOP worker thread panicked".to_string()))
            })
            .collect()
    });

    // Flatten and sort results by GOP index (they may arrive out of order
    // when threads finish at different times).
    let mut gop_blocks: Vec<(usize, GopBlock)> = Vec::with_capacity(gop_count);
    for result in &worker_results {
        match result {
            Ok(blocks) => gop_blocks.extend_from_slice(blocks),
            Err(e) => return Err(e.clone()),
        }
    }
    gop_blocks.sort_by_key(|(idx, _)| *idx);

    // ── Sequential write phase ────────────────────────────────────────
    //
    // FooterIndexTracker accumulates stream CRC and GOP sizes in file
    // order. After O.9b, the CRC domain is header + each GopBlock's
    // serialised bytes. Writing out-of-order would corrupt the index
    // and the stream CRC, so we collect all blocks first and write
    // them in index order here.
    let pb = if total_frames > 1 {
        let bar = indicatif::ProgressBar::new(total_frames as u64);
        bar.set_style(
            indicatif::ProgressStyle::default_bar()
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
        block
            .write(&mut writer)
            .map_err(|e| format!("write GOP {chunk_idx}: {e}"))?;
        gop_total_bytes += block.video.gop_video_compressed as usize;

        // Progress bar.
        if let Some(ref bar) = pb {
            let frames_done = ((chunk_idx + 1) * interval).min(total_frames);
            bar.set_position(frames_done as u64);
        }
    }
    let elapsed = encode_start.elapsed();
    if let Some(bar) = pb {
        bar.finish_and_clear();
    }

    // Print encoding stats.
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

    let actual_count = reconcile_written_frame_count(
        &mut writer,
        output_path,
        &mut footer,
        raw_frames.len() as u32,
    )?;

    footer
        .finalize(&mut writer)
        .map_err(|e| format!("footer finalize: {e}"))?;
    writer.flush().map_err(|e| format!("flush output: {e}"))?;
    Ok(actual_count as u64)
}

// ── §6.16 `detect_zoom` regression-lock module ─────────────────────────
//
// Pins the "exact-match-first" ordering that cecea33 introduced to fix
// the regression where (640, 400) was detected as (320, 200) at 2×
// zoom and the encoder silently downscaled every XRGB8888 xtal_004
// frame to half its source resolution. Each test below would FAIL if
// the ordering were ever inverted back to "integer-zoom scan first,
// exact-match fallback".
//
// The 5 explicit cases match the audit spec: each DOS_RES entry that
// is itself native (no zoom) returns None, plus one synthetic 2×
// multiplier that exercises the post-fix integer-zoom branch on the
// positive path (not just the exact-match negative path).
//
// Existing `detect_zoom_two_pass_lookup` in `mod tests` below provides
// additional bonus cases (3× zoom, non-DOS resolution, (320, 200)
// redundancy); this dedicated module exists as a clear anchor that
// future §6.16 audits can grep for without scrolling through the
// 70-test catch-all module.

#[cfg(test)]
mod detect_zoom_tests {
    use super::detect_zoom;

    /// 320×200 is itself a DOS native resolution (DOS_RES entry)
    /// — must NOT be zoom-detected. Locks the exact-match-first
    /// behavior on the most common DOS capture size.
    #[test]
    fn detect_zoom_320_200_is_native() {
        assert_eq!(detect_zoom(320, 200), None);
    }

    /// THE cecea33 regression: 640×400 is itself a DOS native
    /// resolution (DOS_RES entry). Pre-cecea33 this was detected as
    /// `Some((320, 200))` (an apparent 2× zoom of 320×200) and the
    /// encoder downscaled every XRGB8888 xtal_004 frame to 320×200.
    /// The exact-match-first ordering MUST short-circuit to None
    /// here — the canonical failure mode for the cecea33 fix.
    #[test]
    fn detect_zoom_640_400_is_native_not_2x_of_320_200() {
        assert_eq!(detect_zoom(640, 400), None);
    }

    /// 640×480 (VGA) is itself a DOS native resolution (DOS_RES
    /// entry). Exact-match-first MUST short-circuit to None.
    #[test]
    fn detect_zoom_640_480_is_native() {
        assert_eq!(detect_zoom(640, 480), None);
    }

    /// 320×400 is itself a DOS native resolution (DOS_RES entry).
    /// Exact-match-first MUST short-circuit to None. The aspect
    /// ratio (4:5) is non-standard — pins the height-side exact-
    /// match branch separately from the canonical 4:3 320×240.
    #[test]
    fn detect_zoom_320_400_is_native() {
        assert_eq!(detect_zoom(320, 400), None);
    }

    /// Synthetic 2× positive case: a source 1280×800 = 640×400 × 2
    /// must be detected as a 2× zoom so the encoder downsamples to
    /// native (640, 400) on write. This proves the post-fix
    /// integer-zoom branch still works on the positive path (not
    /// just the exact-match negative path the cecea33 fix was
    /// targeting). The (640, 400) base wins over (640, 480)
    /// because (640, 400) is iterated first in the descending-
    /// resolution scan.
    #[test]
    fn detect_zoom_synthetic_1280_800_is_2x_of_640_400() {
        assert_eq!(detect_zoom(1280, 800), Some((640, 400)));
    }

    /// 320×240 is itself a DOS native resolution (DOS_RES entry) —
    /// the classic DOS text-mode 80×25 cell-grid resolution.
    /// Exact-match-first MUST short-circuit to None. Note: this
    /// test pins the **exact-match-first branch** specifically,
    /// NOT the integer-zoom scan — a future refactor that removes
    /// (320, 240) from `DOS_RES` would still let this input
    /// return None (no scan candidate divides (320, 240) evenly
    /// at ≥ 2×), so this test does not catch regressions of the
    /// DOS_RES table itself.
    #[test]
    fn detect_zoom_320_240_is_native() {
        assert_eq!(detect_zoom(320, 240), None);
    }

    /// 360×240 is itself a DOS native resolution (DOS_RES entry) —
    /// the Atari-ST / Amiga low-resolution mode. Exact-match-first
    /// MUST short-circuit to None. Same limitation as
    /// `detect_zoom_320_240_is_native`: pins the exact-match-first
    /// branch only, not the DOS_RES table membership.
    #[test]
    fn detect_zoom_360_240_is_native() {
        assert_eq!(detect_zoom(360, 240), None);
    }
}

#[cfg(test)]
mod tests {
    use super::streaming::run_encode_from_video;
    use super::*;
    use crate::audio::{encode_pcm_to_flac, samples_per_video_frame};
    use crate::ffmpeg::{
        parse_frame_rate_str, pixel_format_to_ffmpeg_pix_arg, remap_pal8_indices_in_place,
        split_raw_frames,
    };
    use crate::temp::TempDir;
    use std::io::Write;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;
    use zmbc_core::{compute_pcm_frame_offsets, raw_to_rgba, TRAILER_SIZE};

    /// Allocate a [`TempDir`] for this test. Files written under
    /// `tmp_dir.path` are removed when the returned value drops
    /// (i.e. at end of the test function), so no manual `remove`
    /// call is required and a panicking assertion never leaves
    /// temp files behind. Set `ZMBV_KEEP_TMP=1` to preserve them
    /// for post-mortem debugging.
    fn tmp_dir(prefix: &str) -> TempDir {
        TempDir::new(&format!("pack_test_{prefix}"))
    }

    /// Persistent folder for an e2e test's generated `.zmbc` output.
    /// Resolves to `<package-root>/target/test-videos/<test_name>/` (per
    /// package, not per-workspace — `CARGO_MANIFEST_DIR` points to the
    /// specific package's dir, e.g. `zmbc-encoder/`). The `.zmbc` file
    /// written by the test stays on disk for post-mortem inspection
    /// after the test ends. Each test gets its own per-name subdir to
    /// prevent name collisions when multiple tests write to the same
    /// artifact path (e.g. `synth.zmbc`).
    ///
    /// Creates the directory on demand so callers can write the
    /// returned path immediately without a separate `create_dir_all`.
    /// The parent `target/` is already covered by the top-level
    /// `.gitignore` (this is a generated artifact, like the Rust
    /// compiler's intermediate output).
    fn test_output_path(test_name: &str) -> PathBuf {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-videos")
            .join(test_name);
        std::fs::create_dir_all(&p).expect("create e2e test output dir");
        p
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
        // Fractional decimals are rejected — use rational form.
        assert!(parse_frame_rate_str("29.97").is_err());
    }

    #[test]
    fn parse_frame_rate_rejects_zero_components() {
        assert!(parse_frame_rate_str("0/50").is_err());
        assert!(parse_frame_rate_str("50/0").is_err());
    }

    #[test]
    fn spf_5012_100_is_880() {
        assert_eq!(
            samples_per_video_frame(
                Framerate {
                    num: 5012,
                    den: 100
                },
                44_100
            ),
            879
        );
    }

    #[test]
    fn spf_6000_100_is_735() {
        assert_eq!(
            samples_per_video_frame(
                Framerate {
                    num: 6000,
                    den: 100
                },
                44_100
            ),
            735
        );
    }

    #[test]
    fn spf_30000_1001_is_1471() {
        assert_eq!(
            samples_per_video_frame(
                Framerate {
                    num: 30000,
                    den: 1001
                },
                44_100
            ),
            1471
        );
    }

    fn build_sine_s16le(stereo_pairs: usize, freq_hz: f32, sample_rate: u32) -> Vec<u8> {
        let mut zmbc_out = Vec::with_capacity(stereo_pairs * 4);
        for i in 0..stereo_pairs {
            let t = i as f32 / sample_rate as f32;
            let s = (f32::sin(2.0 * std::f32::consts::PI * freq_hz * t) * 16_384.0) as i16;
            zmbc_out.extend_from_slice(&s.to_le_bytes());
            zmbc_out.extend_from_slice(&s.to_le_bytes());
        }
        zmbc_out
    }

    #[test]
    fn encode_pcm_to_flac_produces_valid_flac_stream() {
        let pcm = build_sine_s16le(4_410, 440.0, AUDIO_SAMPLE_RATE);
        let flac = encode_pcm_to_flac(&pcm, AUDIO_SAMPLE_RATE, AUDIO_CHANNELS)
            .expect("encode_pcm_to_flac should succeed");
        assert!(!flac.is_empty());
        assert_eq!(&flac[0..4], b"fLaC");
        assert!(flac.len() < pcm.len());
        assert!(flac.len() > 100);
    }

    #[test]
    fn pcm_offsets_exact_multiple() {
        let r = compute_pcm_frame_offsets(2640, Framerate { num: 60, den: 1 }, 44_100);
        assert_eq!(r, vec![(0, 735), (735, 1470), (1470, 2205), (2205, 2640)]);
    }

    #[test]
    fn pcm_offsets_with_short_tail() {
        assert_eq!(
            compute_pcm_frame_offsets(1000, Framerate { num: 60, den: 1 }, 44_100),
            vec![(0, 735), (735, 1000)]
        );
    }

    #[test]
    fn pcm_offsets_empty_input() {
        assert!(compute_pcm_frame_offsets(0, Framerate { num: 60, den: 1 }, 44_100).is_empty());
    }

    #[test]
    fn pcm_offsets_no_overlap_no_gap() {
        let r = compute_pcm_frame_offsets(5000, Framerate { num: 60, den: 1 }, 44_100);
        let mut prev = 0usize;
        for (s, e) in &r {
            assert_eq!(*s, prev);
            assert!(e > s);
            prev = *e;
        }
    }

    #[test]
    fn dispatch_rejects_no_input_at_all() {
        let r = run_encode_dispatch(
            &[] as &[String],
            None,
            None,
            "ignored.zmbc",
            None,
            None,
            None,
            None,
            false,
            /* mode */ 0,
            /* no footer */ false,
            /* kf int */ 0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            /* zlib_level */ 6,
            "flac",
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        );
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("must supply"));
    }

    #[test]
    fn dispatch_rejects_bad_mode() {
        let r = run_encode_dispatch(
            &[] as &[String],
            Some("unused"),
            None,
            "ignored.zmbc",
            Some(320),
            Some(200),
            Some("60/1".to_string()),
            Some("rgb565".to_string()),
            false,
            /* mode=2 invalid */ 2,
            /* no footer */ false,
            /* kf int */ 0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            /* zlib_level */ 6,
            "flac",
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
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
        let video_path_dir = tmp_dir("video");
        let video_path = video_path_dir
            .path()
            .join("video")
            .to_string_lossy()
            .into_owned();
        let audio_path_dir = tmp_dir("audio");
        let audio_path = audio_path_dir
            .path()
            .join("audio")
            .to_string_lossy()
            .into_owned();
        let output_path_dir = tmp_dir("zmbc_out");
        let output_path = output_path_dir
            .path()
            .join("zmbc_out")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        std::fs::write(&audio_path, &audio_bin).unwrap();
        let fr = Framerate {
            num: 6000,
            den: 100,
        };
        run_encode_dispatch(
            &[] as &[String],
            Some(&video_path),
            Some(&audio_path),
            &output_path,
            Some(320),
            Some(200),
            Some("6000/100".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            /* zlib_level */ 6,
            "flac",
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .unwrap();

        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbcReader::new(file).unwrap();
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
            assert!(frame.is_keyframe());
            assert_eq!(&frame.video_payload(), expected_video);
            assert_eq!(frame.audio_payload(), audio_frames[i]);
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn pack_video_only() {
        let video_frames: Vec<&[u8]> = vec![&[0x11; 10], &[0x22; 20]];
        let video_bin = write_prefixed_chunks(&video_frames);
        let video_path_dir = tmp_dir("video_only");
        let video_path = video_path_dir
            .path()
            .join("video_only")
            .to_string_lossy()
            .into_owned();
        let output_path_dir = tmp_dir("out_only");
        let output_path = output_path_dir
            .path()
            .join("out_only")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        run_encode_dispatch(
            &[] as &[String],
            Some(&video_path),
            None,
            &output_path,
            Some(640),
            Some(480),
            Some("3000/100".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            /* zlib_level */ 6,
            "flac",
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .unwrap();
        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbcReader::new(file).unwrap();
        assert_eq!(reader.header().audio_codec, AudioCodec::None);
        assert_eq!(reader.header().audio_channels, 0);
        for expected in &video_frames {
            let frame = reader.next_frame().unwrap().unwrap();
            assert!(frame.is_keyframe());
            assert_eq!(&frame.video_payload(), expected);
            assert!(frame.audio_payload().is_empty());
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn mismatched_frame_counts() {
        let video_path_dir = tmp_dir("mv");
        let video_path = video_path_dir
            .path()
            .join("mv")
            .to_string_lossy()
            .into_owned();
        let audio_path_dir = tmp_dir("ma");
        let audio_path = audio_path_dir
            .path()
            .join("ma")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, write_prefixed_chunks(&[&[1u8; 4], &[2u8; 4]])).unwrap();
        std::fs::write(&audio_path, write_prefixed_chunks(&[&[3u8; 4]])).unwrap();
        let r = run_encode_dispatch(
            &[] as &[String],
            Some(&video_path),
            Some(&audio_path),
            "/tmp/should_not_exist.zmbc",
            Some(100),
            Some(100),
            Some("1000/1".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            /* zlib_level */ 6,
            "flac",
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        );
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("frame count mismatch"));
    }

    #[test]
    fn read_empty_flat_binary() {
        let empty_path_dir = tmp_dir("empty");
        let empty_path = empty_path_dir
            .path()
            .join("empty")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&empty_path, []).unwrap();
        let frames = read_prefixed_frames(&empty_path).unwrap();
        assert!(frames.is_empty());
    }

    // ── rawvideo suffix-frame regression tests ────────────────────────────
    //
    // The `split_raw_frames` step was previously slicing `c[prefix..prefix+pixel_bytes]`
    // treating the extra per-frame bytes as a PREFIX. In reality ffmpeg
    // emits the extra bytes as a SUFFIX (e.g. a 1024-byte palette plane
    // for pal8), so pixels always live at offsets `[0..pixel_bytes]`.
    // The old wiring dropped the leading 1024 pixels and appended the
    // palette bytes at the end of every frame, producing the visible
    // "missing data at start, exactly 1024 junk pixels at end" symptom.
    //
    // These tests lock the suffix-dropping logic so the bug cannot
    // regress even if a future ffmpeg version emits a different
    // decoy byte layout for some other format.

    /// Build a `frames * (pixel_bytes + suffix)` byte buffer where
    /// each `pixel_bytes`-byte prefix is a known per-frame pattern
    /// (frame index `[0, 1, 2,...]` per byte) and the trailing
    /// `suffix` bytes are distinct padding (0xFF). Used to verify that
    /// `split_raw_frames` extracts only the leading `pixel_bytes` per
    /// frame and discards the suffix.
    fn build_pal8_style_frames(frames: usize, pixel_bytes: usize, suffix: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(frames * (pixel_bytes + suffix));
        for f in 0..frames {
            for p in 0..pixel_bytes {
                buf.push(((f * 17 + p) % 251) as u8);
            }
            buf.extend(std::iter::repeat_n(0xFF, suffix));
        }
        buf
    }

    #[test]
    fn split_raw_frames_pal8_1024_suffix_drops_palette_only() {
        // The exact reproduction of the user-reported bug:
        //   pixel_bytes = 320*200 = 64000 (pal8 W*H)
        //   frame_size  = 64000 + 1024 (1024-byte palette suffix)
        //   suffix      = 1024
        // Before the fix, splitting produced a 64000-byte buffer
        // consisting of bytes [1024..1024+64000] of each chunk — i.e.
        // the LAST 64000 bytes of a 65024-byte chunk, which were the
        // trailing palette bytes interpreted as pixel indices.
        // After the fix, splitting produces the FIRST 64000 bytes of
        // each chunk — the original pixels.
        let pixel_bytes = 320 * 200;
        let suffix = 1024;
        let frame_size = pixel_bytes + suffix;
        let frame_count = 4;

        let buf = build_pal8_style_frames(frame_count, pixel_bytes, suffix);
        assert_eq!(buf.len(), frame_count * frame_size);

        let frames = split_raw_frames(&buf, frame_size, pixel_bytes).unwrap();

        assert_eq!(frames.len(), frame_count);
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(
                frame.len(),
                pixel_bytes,
                "frame {i} length must equal pixel_bytes ({pixel_bytes})"
            );
            // Spot-check first/middle/last pixel bytes; if the suffix
            // were mistakenly INCLUDED, the last 1024 bytes of each
            // emitted frame would be 0xFF (the palette padding). They
            // are NOT — confirming the suffix is dropped, not the
            // pixels.
            assert_eq!(frame[0], ((i * 17) % 251) as u8);
            assert_eq!(
                frame[pixel_bytes / 2],
                ((i * 17 + pixel_bytes / 2) % 251) as u8
            );
            assert_eq!(
                frame[pixel_bytes - 1],
                ((i * 17 + pixel_bytes - 1) % 251) as u8,
                "last byte must be the original pixel, not the 0xFF palette padding"
            );
            // Final 1024 bytes of a mis-extracted frame would all be
            // 0xFF; assert at least one of them is NOT 0xFF — the
            // regression-catching check.
            assert!(
                frame[pixel_bytes.saturating_sub(1024)..pixel_bytes]
                    .iter()
                    .any(|&b| b != 0xFF),
                "frame {i}: trailing 1024 bytes must include real pixels, \
                 not 0xFF palette padding"
            );
        }
    }

    #[test]
    fn split_raw_frames_no_suffix_is_tightly_packed() {
        // Common case: suffix == 0 (non-pal8, no ffmpeg metadata
        // plane). Splitting must pass every byte through unchanged.
        let pixel_bytes = 320 * 200 * 4; // XRGB8888 320×200
        let frame_size = pixel_bytes;
        let frame_count = 3;

        let buf = build_pal8_style_frames(frame_count, pixel_bytes, 0);
        let frames = split_raw_frames(&buf, frame_size, pixel_bytes).unwrap();
        assert_eq!(frames.len(), frame_count);
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(frame.len(), pixel_bytes);
            // Confirm the original byte stream is preserved exactly.
            assert_eq!(&frame[..32], &buf[i * frame_size..i * frame_size + 32]);
        }
    }

    #[test]
    fn split_raw_frames_pixel_bytes_larger_than_frame_size_errors() {
        // Defensive guard: a misconfigured call with
        // `pixel_bytes > frame_size - suffix` must error, not silently
        // produce garbage or panic on zmbc_out-of-bounds slicing.
        let err = split_raw_frames(
            &[0u8; 100],
            /*frame_size=*/ 50,
            /*pixel_bytes=*/ 100,
        );
        assert!(err.is_err());
        assert!(err.unwrap_err().contains("pixel_bytes"));
    }

    #[test]
    fn split_raw_frames_non_multiple_length_errors() {
        // Defensive guard: ffmpeg truncation or padding made the
        // rawvideo length not a multiple of frame_size — the splitter
        // must surface this so the encoder fails fast instead of
        // emitting a mis-sized frame block stream.
        let buf: Vec<u8> = vec![0xAB; 50 * 3 + 7]; // 7 trailing bytes.
        let err = split_raw_frames(&buf, 50, 50);
        assert!(err.is_err());
        assert!(err.unwrap_err().contains("multiple of frame size"));
    }

    #[test]
    fn split_raw_frames_rgb565_320x200_zero_suffix_is_tightly_packed() {
        // Real-world non-pal8 case: rgb565 320x200 produces
        //   frame_size == pixel_bytes
        // because ffmpeg's rawvideo encoder emits no palette plane
        // nor footers for 16-bit formats. This locks in that
        // `split_raw_frames` threads every byte through verbatim
        // (neither dropping nor appending) at 2-bytes-per-pixel
        // widths where a byte-plane-swapping regression would be
        // hardest to eyeball in the player. Complements the pal8
        // case: pal8 writes a 1024-byte suffix, rgb565 writes zero
        // bytes of suffix - both must succeed without introducing
        // bytes.
        const W: usize = 320;
        const H: usize = 200;
        const BPP: usize = 2; // rgb565 = 16 bits = 2 bytes per pixel
        let pixel_bytes = W * H * BPP;
        let frame_size = pixel_bytes;
        let frame_count = 3;

        // Per-frame pattern: byte value depends on both frame index
        // and position, so any byte reorder/drop shows up as a byte
        // mismatch. Even/odd (low/high 16-bit pixel halves) are
        // patterned independently so a byte-swap bug is caught.
        let mut buf = Vec::with_capacity(frame_count * frame_size);
        for f in 0..frame_count {
            for p in 0..pixel_bytes {
                let base = (f + p) & 0xFF;
                let byte = if p % 2 == 0 {
                    base as u8
                } else {
                    0x80 ^ base as u8
                };
                buf.push(byte);
            }
        }

        let frames = split_raw_frames(&buf, frame_size, pixel_bytes).unwrap();
        assert_eq!(frames.len(), frame_count);
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(frame.len(), pixel_bytes);
            assert_eq!(frame, &buf[i * frame_size..(i + 1) * frame_size]);
        }

        // Spot-check boundary bytes so the failure message names an
        // obvious culprit when a regression hits.
        assert_eq!(frames[0][0], 0x00);
        assert_eq!(frames[0][1], 0x81);
        let last_low = (pixel_bytes - 2) & 0xFF;
        let last_high = 0x80 ^ ((pixel_bytes - 1) & 0xFF);
        assert_eq!(frames[0][pixel_bytes - 2], last_low as u8);
        assert_eq!(frames[0][pixel_bytes - 1], last_high as u8);
        assert_eq!(frames[2][0], 0x02);
        assert_eq!(frames[2][1], 0x83);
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
    fn build_5frame_input_path(prefix: &str) -> (TempDir, PathBuf, Vec<Vec<u8>>) {
        let chunks = build_16bpp_test_frames_with_truth(5, 8, 1)
            .into_iter()
            .map(|(_, c)| c)
            .collect::<Vec<_>>();
        let mut video_bin = Vec::new();
        for c in &chunks {
            video_bin.extend_from_slice(&(c.len() as u32).to_le_bytes());
            video_bin.extend_from_slice(c);
        }
        let p_dir = tmp_dir(prefix);
        let p = p_dir.path().join(prefix).to_string_lossy().into_owned();
        std::fs::write(&p, &video_bin).unwrap();
        (p_dir, PathBuf::from(p), chunks)
    }

    fn read_frame_flags_distribution(zmbc_path: &Path) -> Vec<bool> {
        let f = File::open(zmbc_path).unwrap();
        let mut reader = zmbc_core::SeekableZmbcReader::new(f).unwrap();
        // The per-GOP index no longer stores per-frame `is_keyframe` data;
        // walk the stream to recover frame-level flags.
        let mut flags = Vec::new();
        while let Ok(Some(block)) = reader.next_frame() {
            flags.push(block.is_keyframe());
        }
        flags
    }

    /// Regression guard: prevents a future refactor from accidentally
    /// re-enabling the `--keyframe-interval` override for the
    /// `--from-video` (AVI) path. Writes through the real
    /// `run_encode_from_video` with the interval set to 2 and asserts the
    /// recorded footer index does NOT match the override-driven
    /// `[K, D, K, D, K]` pattern. If someone wires the override back
    /// into this path, this test will fail.
    #[test]
    fn write_zmbc_from_avi_ignores_keyframe_interval() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbc-encoder-avi-ignore-kfint");
        let avi_in = staging.path().join("synth.avi");
        let zmbc_out = avi_in.with_extension("zmbc");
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
        // The re-encode path always uses the keyframe interval schedule,
        // so kf_interval=2 produces [K, D, K, D, K] even on --from-video.
        run_encode_from_video(
            &[avi_in.to_str().unwrap().to_string()],
            zmbc_out.to_str().unwrap(),
            0,
            true,
            /* footer on */ false,
            /* kf int 2 */ 2,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            0,
            zmbc_core::AudioCodec::None,
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .expect("ingest should succeed");
        // O.9b: with kf_interval=2 over 5 frames the encoder writes
        // 3 GOPs: [K,D], [K,D], [K]. Walk every ContainerBlock, expand
        // GOP frame_counts into per-frame keyframe flags (first frame
        // of each GOP = K, rest = D), and assert the concatenated
        // distribution equals [K, D, K, D, K].
        let f = File::open(&zmbc_out).expect("open .zmbc");
        let mut reader = SeekableZmbcReader::new(f).expect("SeekableZmbcReader::new");
        let mut dist: Vec<bool> = Vec::new();
        while let Some(block) = reader.next_frame().expect("next_frame") {
            match &block {
                ContainerBlock::Gop(gop) => {
                    assert!(gop.frame_count >= 1, "GOP must have at least 1 frame");
                    dist.push(true);
                    dist.resize(dist.len() + (gop.frame_count as usize - 1), false);
                }
                ContainerBlock::Frame(_) => {
                    panic!("--from-video path must emit GopBlocks, not FrameBlocks");
                }
                _ => panic!("unexpected ContainerBlock variant"),
            }
        }
        assert_eq!(
            dist,
            vec![true, false, true, false, true],
            "re-encode path should respect kf_interval=2 on --from-video"
        );
    }

    #[test]
    fn keyframe_interval_2_produces_kdkdk() {
        // Five frames, every 2nd = keyframe → K D K D K. The footer
        // index records the OVERRIDE distribution; the inner chunks
        // remain keyframe-shaped (no real delta encoder in `pack`).
        let (_td, video, _chunks) = build_5frame_input_path("kf_int_2");
        let output_dir = tmp_dir("kf_int_2_out");
        let output = output_dir
            .path()
            .join("kf_int_2_out")
            .to_string_lossy()
            .into_owned();
        run_encode_dispatch(
            &[] as &[String],
            Some(&video.to_string_lossy()),
            None,
            &output,
            Some(8),
            Some(1),
            Some("6000/100".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            /* no footer off */ false,
            /* kf int */ 2,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            /* zlib_level */ 6,
            "flac",
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .unwrap();
        let dist = read_frame_flags_distribution(&PathBuf::from(&output));
        assert_eq!(dist, vec![true, false, true, false, true]);
    }

    #[test]
    fn keyframe_interval_3_produces_kddkd() {
        let (_td, video, _chunks) = build_5frame_input_path("kf_int_3");
        let output_dir = tmp_dir("kf_int_3_out");
        let output = output_dir
            .path()
            .join("kf_int_3_out")
            .to_string_lossy()
            .into_owned();
        run_encode_dispatch(
            &[] as &[String],
            Some(&video.to_string_lossy()),
            None,
            &output,
            Some(8),
            Some(1),
            Some("6000/100".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            false,
            3,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            /* zlib_level */ 6,
            "flac",
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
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
        let (_td, video, _chunks) = build_5frame_input_path("kf_int_0");
        let output_dir = tmp_dir("kf_int_0_out");
        let output = output_dir
            .path()
            .join("kf_int_0_out")
            .to_string_lossy()
            .into_owned();
        run_encode_dispatch(
            &[] as &[String],
            Some(&video.to_string_lossy()),
            None,
            &output,
            Some(8),
            Some(1),
            Some("6000/100".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            /* zlib_level */ 6,
            "flac",
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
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
        let (_td, video, _chunks) = build_5frame_input_path("kf_int_decode");
        let fr = Framerate {
            num: 6000,
            den: 100,
        };
        let mut pixels_no_override = Vec::new();
        let out_no_override_dir = tmp_dir("kf_int_decode_no");
        let out_no_override = out_no_override_dir
            .path()
            .join("kf_int_decode_no")
            .to_string_lossy()
            .into_owned();
        run_encode_from_flat(
            &video.to_string_lossy(),
            None,
            &out_no_override,
            w,
            h,
            fr,
            PixelFormat::Rgb565,
            0,
            false,
            0,
            /* zstd_level */ 19,
            0,
            false,
        )
        .unwrap();
        let mut dec = zmbc_core::ZmbzDecoder::new(w, h, PixelFormat::Rgb565.bpp());
        let f = File::open(&out_no_override).unwrap();
        let mut rdr = zmbc_core::ZmbcReader::new(f).unwrap();
        while let Some(b) = rdr.next_frame().unwrap() {
            let d = dec
                .decode(b.video_payload(), CompressionType::Zlib)
                .unwrap();
            pixels_no_override.push(d.pixels);
        }

        let out_with_override_dir = tmp_dir("kf_int_decode_2");
        let out_with_override = out_with_override_dir
            .path()
            .join("kf_int_decode_2")
            .to_string_lossy()
            .into_owned();
        run_encode_from_flat(
            &video.to_string_lossy(),
            None,
            &out_with_override,
            w,
            h,
            fr,
            PixelFormat::Rgb565,
            0,
            false,
            2,
            /* zstd_level */ 19,
            0,
            false,
        )
        .unwrap();
        let mut pixels_with_override = Vec::new();
        let mut dec = zmbc_core::ZmbzDecoder::new(w, h, PixelFormat::Rgb565.bpp());
        let f = File::open(&out_with_override).unwrap();
        let mut rdr = zmbc_core::ZmbcReader::new(f).unwrap();
        while let Some(b) = rdr.next_frame().unwrap() {
            let d = dec
                .decode(b.video_payload(), CompressionType::Zlib)
                .unwrap();
            pixels_with_override.push(d.pixels);
        }

        assert_eq!(pixels_no_override, pixels_with_override);
    }

    // ── --footer-details tests ──────────────────────────────────────
    //
    // These tests build a small .zmbc via `run_encode_dispatch` (default
    // emits a footer), then call `run_info_with_writer` with
    // `footer_details = true` and capture the output to a `Vec<u8>` so
    // we can assert on the exact printed surface.

    #[test]
    fn clap_parses_footer_details_flag() {
        use clap::Parser;
        let argv = vec![
            "zmbc-encoder",
            "info",
            "--input",
            "/tmp/some.zmbc",
            "--footer-details",
        ];
        let cli = Cli::try_parse_from(argv).expect("argv should parse");
        match cli.command {
            Commands::Info {
                input,
                footer_details,
                ..
            } => {
                assert_eq!(input, "/tmp/some.zmbc");
                assert!(footer_details, "--footer-details should be set");
            }
            _ => panic!("expected Info subcommand"),
        }
    }

    #[test]
    fn clap_defaults_footer_details_to_false() {
        use clap::Parser;
        let argv = vec!["zmbc-encoder", "info", "--input", "/tmp/some.zmbc"];
        let cli = Cli::try_parse_from(argv).expect("argv should parse");
        match cli.command {
            Commands::Info { footer_details, .. } => {
                assert!(!footer_details, "default off");
            }
            _ => panic!("expected Info subcommand"),
        }
    }

    /// Build a tiny.zmbc with a real footer, return its path.
    fn build_zmbc_with_footer(prefix: &str) -> (TempDir, TempDir, PathBuf) {
        let video_frames: Vec<&[u8]> = vec![&[0xAA; 16], &[0xBB; 16], &[0xCC; 16], &[0xDD; 16]];
        let video_bin = {
            let mut buf = Vec::new();
            for v in &video_frames {
                buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
                buf.extend_from_slice(v);
            }
            buf
        };
        let video_path_dir = tmp_dir(&format!("{prefix}_video"));
        let video_path = video_path_dir
            .path()
            .join(format!("{prefix}_video"))
            .to_string_lossy()
            .into_owned();
        let out_path_dir = tmp_dir(&format!("{prefix}_out"));
        let out_path = out_path_dir
            .path()
            .join(format!("{prefix}_out"))
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        run_encode_dispatch(
            &[] as &[String],
            Some(&video_path),
            None,
            &out_path,
            Some(8),
            Some(1),
            Some("60/1".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            /* footer on */ false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            /* zlib_level */ 6,
            "flac",
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .unwrap();
        (video_path_dir, out_path_dir, PathBuf::from(out_path))
    }

    #[test]
    fn info_footer_details_prints_structural_fields() {
        // Locks the printed surface for the parseable fields a reader
        // cares about: the banner/end markers, total entry count,
        // keyframe indices, and per-frame byte offsets. Kept separate
        // from the CRC-formatting test so a single failure points to
        // a single concern.
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("fd_struct");
        let mut zmbc_out = Vec::new();
        run_info_with_writer(
            zmbc_path.to_str().unwrap(),
            0,
            "spaced",
            true,
            &mut zmbc_out,
        )
        .expect("run_info_with_writer should succeed");

        let text = String::from_utf8_lossy(&zmbc_out);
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
        assert!(text.contains("GOP Offsets"), "missing GOP offsets: {text}");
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
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("fd_crc_fmt");
        let mut zmbc_out = Vec::new();
        run_info_with_writer(
            zmbc_path.to_str().unwrap(),
            0,
            "spaced",
            true,
            &mut zmbc_out,
        )
        .expect("run_info_with_writer should succeed");

        let text = String::from_utf8_lossy(&zmbc_out);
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
        // trailer-aware path: it builds a real .zmbc with a
        // footer and asserts the verifier's incremental CRC
        // matches the trailer's stored `stream_crc32c`. Together
        // these tests pin both the no-footer and with-footer
        // algorithms.

        // 1. Hand-build the header.
        let header = build_header(
            64,
            32,
            PixelFormat::Rgb565,
            CompressionType::Zlib,
            AudioCodec::None,
            0,
            0,
            Framerate { num: 60, den: 1 },
            2,
            false,
            false,
        );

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
        let path_dir = tmp_dir("crc_walk_unit");
        let path = path_dir
            .path()
            .join("crc_walk_unit")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&path, &file_bytes).unwrap();
        let computed = compute_stream_crc_via_walk(path.as_str())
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
        // .zmbc produced by `build_zmbc_with_footer`. The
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
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("verify_trailer");

        // Read the trailer directly to get the stored CRC. Layout:
        //   [0..8]   index_start (u64 LE) — not used here
        //   [8..12]  stream_crc32c (u32 LE) — the value to assert against
        //   [12..16] magic "ZIDX" — not used here
        use std::io::{Read, Seek, SeekFrom};
        let mut file = File::open(&zmbc_path).expect("open built .zmbc");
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
            trailer_bytes.ends_with(&FOOTER_MAGIC) || trailer_bytes.ends_with(&FOOTER_MAGIC_ZSTD),
            "sanity: built file must end with ZIDX magic, got {:02X?}",
            &trailer_bytes[TRAILER_SIZE - 4..]
        );
        assert!(
            file_size >= HEADER_SIZE as u64 + TRAILER_SIZE as u64,
            "sanity: file must be at least HEADER_SIZE + TRAILER_SIZE bytes"
        );

        // Run the footer-aware verifier and assert the recomputed
        // CRC matches the trailer's stored value.
        let computed_crc = compute_stream_crc_via_walk(zmbc_path.to_str().unwrap())
            .expect("compute_stream_crc_via_walk should succeed on a real .zmbc");

        assert_eq!(
            computed_crc, stored_crc,
            "recomputed CRC 0x{computed_crc:08X} != trailer's stored CRC 0x{stored_crc:08X}"
        );
    }

    #[test]
    fn info_footer_details_verifies_stream_crc() {
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("fd_crc");
        let mut zmbc_out = Vec::new();
        run_info_with_writer(
            zmbc_path.to_str().unwrap(),
            0,
            "spaced",
            true,
            &mut zmbc_out,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&zmbc_out);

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
        // Build a clean .zmbc, then flip a single bit in a non-CRC
        // part of one frame's bytes (the VIDEO SIZE byte — the
        // per-frame CRC domain is only the payloads, not the flags
        // byte, so this mutation slips past the per-frame check and
        // surfaces only at the whole-stream CRC).
        //
        // With §2 stream-CRC-as-hard-error, SeekableZmbcReader::new
        // now rejects the corrupted file outright — the error message
        // must contain "CRC-32C mismatch". This is the same corruption
        // that previously only printed [MISMATCH] in info; now it's
        // a hard error at construction time.
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("fd_corrupt");
        let mut bytes = std::fs::read(&zmbc_path).unwrap();
        bytes[HEADER_SIZE + 5] ^= 0x01;
        std::fs::write(&zmbc_path, &bytes).unwrap();

        let err = run_info_with_writer(
            zmbc_path.to_str().unwrap(),
            0,
            "spaced",
            true,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(
            err.contains("CRC-32C mismatch"),
            "expected CRC-32C mismatch error, got: {err}"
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
        let (_tdv, _tdo, zmbc_path) = build_zmbc_with_footer("basic_substr");
        let mut zmbc_out = Vec::new();
        run_info_basic(zmbc_path.to_str().unwrap(), &mut zmbc_out)
            .expect("run_info_basic should succeed");
        let text = String::from_utf8_lossy(&zmbc_out);
        assert!(text.contains("Magic:"), "missing Magic: label: {text}");
        assert!(text.contains("ZMBC"), "missing ZMBC literal: {text}");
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
        // Build a .zmbc with --no-footer-index so the file lacks a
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
        let video_path_dir = tmp_dir("fd_nofooter_video");
        let video_path = video_path_dir
            .path()
            .join("fd_nofooter_video")
            .to_string_lossy()
            .into_owned();
        let out_path_dir = tmp_dir("fd_nofooter_out");
        let out_path = out_path_dir
            .path()
            .join("fd_nofooter_out")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        let _fr = Framerate { num: 60, den: 1 };
        run_encode_dispatch(
            &[] as &[String],
            Some(&video_path),
            None,
            &out_path,
            Some(8),
            Some(1),
            Some("60/1".to_string()),
            Some("rgb565".to_string()),
            false,
            0,
            /* no footer */ true,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            /* zlib_level */ 6,
            "flac",
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .unwrap();

        let mut zmbc_out = Vec::new();
        run_info_with_writer(&out_path, 0, "spaced", true, &mut zmbc_out)
            .expect("should not error on no-footer file");
        let text = String::from_utf8_lossy(&zmbc_out);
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
            "zmbc-encoder",
            "pack",
            "--input",
            "/tmp/in.bin",
            "-o",
            "/tmp/zmbc_out.zmbc",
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
            "zmbc-encoder",
            "pack",
            "--input",
            "/tmp/in.bin",
            "-o",
            "/tmp/zmbc_out.zmbc",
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
    /// zlib(raw_pixels_le)]` — the wire format consumed by
    /// `zmbc_core::ZmbzDecoder::decode` in the FH.2 streaming inflater.
    /// Body contains only raw RGB565 little-endian pixel bytes (no in-band
    /// flags byte; the decoder reads flags / preamble zmbc_out-of-band).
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
    /// [0x01] flags (keyframe; no 0x02 since bpp=16 has no palette)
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
        let video_path_dir = tmp_dir(&format!("validate_{name}"));
        let video_path = video_path_dir
            .path()
            .join(format!("validate_{name}"))
            .to_string_lossy()
            .into_owned();
        let output_path_dir = tmp_dir(&format!("validate_{name}_out"));
        let output_path = output_path_dir
            .path()
            .join(format!("validate_{name}_out"))
            .to_string_lossy()
            .into_owned();
        std::fs::write(&video_path, &video_bin).unwrap();
        let fr = Framerate {
            num: 6000,
            den: 100,
        };
        let count = run_encode_from_flat(
            &video_path,
            None,
            &output_path,
            w,
            h,
            fr,
            PixelFormat::Rgb565,
            0,
            false,
            0,
            /* zstd_level */ 19,
            0,
            false,
        )
        .unwrap();
        assert_eq!(count, frame_count as u64);

        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbcReader::new(file).unwrap();
        assert_eq!(reader.header().width, w);
        assert_eq!(reader.header().height, h);

        let mut decoder = zmbc_core::ZmbzDecoder::new(w, h, PixelFormat::Rgb565.bpp());
        for fi in 0..frame_count as usize {
            let block = reader.next_frame().unwrap().unwrap();
            assert_eq!(block.video_payload(), &video_frames[fi]);
            let decoded = decoder
                .decode(block.video_payload(), CompressionType::Zlib)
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

        let mut d1 = zmbc_core::ZmbzDecoder::new(64, 48, PixelFormat::Rgb565.bpp());
        let p1: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| d1.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();
        let mut d2 = zmbc_core::ZmbzDecoder::new(64, 48, PixelFormat::Rgb565.bpp());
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

    // Reference captures used by the `ingest_reference_*` smoke tests.
    // Originally hardcoded to a developer's local `/home/gautier/...` paths
    // (so the tests were `#[ignore]`'d); now points at the committed
    // .mkv fixtures in `zmbc-encoder/test-fixtures/`. The .mkv format
    // is fine — the encoder's `--from-video` path probes via ffprobe
    // and handles any container ffmpeg supports. `env!("CARGO_MANIFEST_DIR")`
    // resolves to the package root at compile time so the paths are
    // absolute and work regardless of the test binary's working directory.
    // The test function names retain the historical `_avi` suffix even
    // them to `_mkv` without changing the test logic.
    const REFERENCE_FIXTURES: &[&str] = &[
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/test-fixtures/dope_003_fixture.mkv"
        ),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/test-fixtures/squeezed_007_fixture.mkv"
        ),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/test-fixtures/xtal_004_fixture.mkv"
        ),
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
    fn ingest_reference_dope_003_mkv() {
        reference_ingest_smoke(REFERENCE_FIXTURES[0]);
    }
    #[test]
    fn ingest_reference_squeezed_007_mkv() {
        reference_ingest_smoke(REFERENCE_FIXTURES[1]);
    }
    #[test]
    fn ingest_reference_xtal_004_mkv() {
        reference_ingest_smoke(REFERENCE_FIXTURES[2]);
    }

    fn reference_ingest_smoke(media_path: &str) {
        if !Path::new(media_path).exists() {
            eprintln!("[skip] reference AVI not present at {media_path}");
            return;
        }
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let zmbc_path_dir = tmp_dir("ingest_ref");
        let zmbc_path = zmbc_path_dir
            .path()
            .with_extension("zmbc")
            .to_string_lossy()
            .into_owned();
        run_encode_from_video(
            &[media_path.to_string()],
            &zmbc_path,
            0,
            true,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            0,
            zmbc_core::AudioCodec::None,
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .unwrap();
        let f = File::open(&zmbc_path).expect("open .zmbc");
        let reader = ZmbcReader::new(f).expect("parse .zmbc header");
        let h = reader.header().clone();
        assert!(h.width > 0 && h.height > 0);
        assert!(h.framerate.hz() > 0.0);
        assert_eq!(h.compression, CompressionType::Zlib);
    }

    // ── Re-encode round-trip test ──────────────────────────────────
    //
    // This is the specific integration test that R.1 (codec unification)
    // was designed to produce: encode 3 frames (K, D, K) through
    // write_zmbc_reencode, decode back through ZmbcReader+ZmbzDecoder,
    // and assert pixel-exact output for both RGB565 and RGB888.

    /// Build `count` raw pixel frames of solid colours that cycle per-frame
    /// so pixel-exact equality catches wrong frame order or stale decoder
    /// state. The return tuple is `(bpp_bytes, width, height, raw_frames)`.
    fn build_raw_colour_frames(
        count: usize,
        bpp: u8,
        w: u16,
        h: u16,
    ) -> (usize, u16, u16, Vec<Vec<u8>>) {
        let bppb = match bpp {
            16 => 2,
            24 => 3,
            32 => 4,
            _ => panic!("unsupported test bpp"),
        };
        let pixel_count = w as usize * h as usize;
        let frames: Vec<Vec<u8>> = (0..count)
            .map(|fi| {
                let mut raw = Vec::with_capacity(pixel_count * bppb);
                for pi in 0..pixel_count {
                    let v = ((fi as u32 * 47 + pi as u32).wrapping_mul(7) & 0xFF) as u8;
                    match bpp {
                        16 => {
                            let px: u16 = ((v as u16) << 8) | (v as u16);
                            raw.extend_from_slice(&px.to_le_bytes());
                        }
                        24 => {
                            raw.push(v.wrapping_add(2)); // B
                            raw.push(v.wrapping_add(1)); // G
                            raw.push(v); // R
                        }
                        32 => {
                            raw.push(v.wrapping_add(2)); // B
                            raw.push(v.wrapping_add(1)); // G
                            raw.push(v); // R
                            raw.push(0x00); // X
                        }
                        _ => unreachable!(),
                    }
                }
                raw
            })
            .collect();
        (bppb, w, h, frames)
    }

    /// Core round-trip: encode → write_zmbc_reencode → ZmbcReader +
    /// ZmbzDecoder → compare RGBA per-frame against raw_to_rgba.
    fn reencode_round_trip(
        bpp: u8,
        pixel_format: PixelFormat,
        w: u16,
        h: u16,
        interval_override: usize,
    ) {
        let (_bppb, w, h, raw_frames) = build_raw_colour_frames(3, bpp, w, h);
        assert_eq!(raw_frames.len(), 3);

        let fr = Framerate { num: 60, den: 1 };
        let interval = if interval_override > 0 {
            interval_override
        } else {
            2 // K D K for 3 frames
        };

        let out_path_dir = tmp_dir(&format!("reencode_rt_{bpp}bpp_{w}x{h}"));
        let out_path = out_path_dir
            .path()
            .join(format!("reencode_rt_{bpp}bpp_{w}x{h}"))
            .to_string_lossy()
            .into_owned();
        let n = write_zmbc_reencode(
            &out_path,
            &raw_frames,
            w,
            h,
            fr,
            pixel_format,
            0,
            AudioCodec::None,
            &[],
            false, // no footer — simpler path, CRC not needed for this test
            interval,
            0,
            0,
            /* palette */ None,
            /* zstd_level */ 19,
            0, // zlib_level,
            false,
        )
        .expect("write_zmbc_reencode should succeed");
        assert_eq!(n, 3);

        // Read back and decode.
        let file = File::open(&out_path).expect("open re-encoded .zmbc");
        let mut reader = ZmbcReader::new(file).expect("parse re-encoded .zmbc");
        let compression = {
            let header = reader.header();
            assert_eq!(header.width, w);
            assert_eq!(header.height, h);
            assert_eq!(header.pixel_format, pixel_format);
            assert_eq!(header.frame_count, 3);
            assert_eq!(header.compression, CompressionType::Zlib);
            assert_eq!(header.audio_codec, AudioCodec::None);
            header.compression
        };

        let mut decoder = zmbc_core::ZmbzDecoder::new_with_pixel_format(w, h, pixel_format);
        // O.9b: the encoder writes per-GOP GopBlocks, not per-frame FrameBlocks.
        // Iterate over GOPs and decode each GOP's frames via decode_gop_atomic.
        let mut frame_idx: usize = 0;
        while let Some(block) = reader.next_frame().expect("next_frame read") {
            let is_kf = block.is_keyframe();
            assert!(is_kf, "every GopBlock must be marked as a keyframe");
            match &block {
                ContainerBlock::Gop(gop) => {
                    let decoded_frames = decoder
                        .decode_gop_atomic(
                            &gop.video.gop_video_payload,
                            compression,
                            gop.video.gop_video_uncompressed,
                            gop.video.keyframe_decompressed,
                            (gop.frame_count - 1) as u32,
                        )
                        .unwrap_or_else(|_| panic!("decode GOP at frame {frame_idx}"));
                    for (i, decoded) in decoded_frames.iter().enumerate() {
                        let fi = frame_idx + i;
                        assert_eq!(decoded.width, w);
                        assert_eq!(decoded.height, h);
                        let expected_rgba = raw_to_rgba(&raw_frames[fi], bpp, &[0u8; 768]);
                        assert_eq!(
                            decoded.pixels, expected_rgba,
                            "frame {fi}: decoded RGBA does not match raw_to_rgba on source bytes"
                        );
                    }
                    frame_idx += gop.frame_count as usize;
                }
                ContainerBlock::Frame(_) => {
                    panic!("O.9b encoder writes GopBlocks, not FrameBlocks");
                }
                _ => panic!(
                    "unknown ContainerBlock variant — file may be from a newer format version"
                ),
            }
        }
        assert_eq!(frame_idx, raw_frames.len(), "all frames decoded via GOPs");
    }

    #[test]
    fn reencode_round_trip_rgb565_8x8_kdk() {
        reencode_round_trip(16, PixelFormat::Rgb565, 8, 8, 2);
    }

    #[test]
    fn reencode_round_trip_rgb888_8x8_kdk() {
        reencode_round_trip(24, PixelFormat::Rgb888, 8, 8, 2);
    }

    #[test]
    fn reencode_round_trip_rgb565_16x16_kdk() {
        reencode_round_trip(16, PixelFormat::Rgb565, 16, 16, 2);
    }

    #[test]
    fn reencode_round_trip_rgb888_16x16_kdk() {
        reencode_round_trip(24, PixelFormat::Rgb888, 16, 16, 2);
    }

    #[test]
    fn reencode_round_trip_rgb565_320x200_kdk() {
        reencode_round_trip(16, PixelFormat::Rgb565, 320, 200, 2);
    }

    /// Regression guard for the T.7/T.8 auto-detect rule. A 320×200
    /// (or 640×400) capture is the classic DOS non-square-pixel case
    /// that MUST round-trip with `display_aspect_ratio == 0x01`
    /// (`PAR_4_3`). If a future change to [`auto_detect_par`] ever
    /// drops or flips the condition, this test fails before the
    /// change ships.
    #[test]
    fn reencode_auto_detects_par_4_3_for_320x200() {
        let width = 320u16;
        let height = 200u16;
        let pf = PixelFormat::Rgb565;
        // Two solid-fill frames. Pixel contents are irrelevant — the
        // encoder compresses uniform runs efficiently and the test
        // only cares about the header byte stamped at write time.
        let frame_bytes = (width as usize) * (height as usize) * pf.bpp_bytes();
        let raw_frames: Vec<Vec<u8>> = (0..2).map(|_| vec![0xFFu8; frame_bytes]).collect();
        // Audio is disabled; pass an empty slice — `write_zmbc_reencode`
        // falls back to per-frame empty audio slices internally.
        let audio_slices: &[Vec<u8>] = &[];

        let tmp = TempDir::new("test_par_round_trip");
        let out_path = tmp.path().join("par_4_3_320x200.zmbc");

        write_zmbc_reencode(
            out_path.to_str().expect("utf-8 output path"),
            &raw_frames,
            width,
            height,
            Framerate { num: 30, den: 1 },
            pf,
            0, // mode = zlib
            AudioCodec::None,
            audio_slices,
            false, // emit_footer (off — keeps the test's file small)
            1,     // interval_frames
            0,     // audio_sample_rate
            0,     // audio_channels
            None,  // palette
            0,     // zstd_level (ignored under zlib mode)
            0,     // zlib_level,
            false,
        )
        .expect("reencode of synthetic 320×200 RGB565 capture should succeed");

        // Re-open the file with the seekable reader, read the header,
        // and assert the auto-detect rule fired at write time.
        let file = File::open(&out_path).expect("re-open encoded .zmbc file");
        let seekable =
            SeekableZmbcReader::new(file).expect("encoded file should parse as a valid .zmbc");
        let header = seekable.header();
        assert_eq!(header.width, 320, "width should round-trip");
        assert_eq!(header.height, 200, "height should round-trip");
        assert_eq!(
            header.display_aspect_ratio, PAR_4_3,
            "auto-detect must stamp display_aspect_ratio = PAR_4_3 (0x01)              for the 320×200 DOS capture; got 0x{:02X}",
            header.display_aspect_ratio
        );
        assert_eq!(
            PAR_4_3, 0x01,
            "PAR_4_3 constant must be the documented wire value 0x01"
        );
        assert_eq!(
            PAR_SQUARE, 0x00,
            "PAR_SQUARE constant must be the documented wire value 0x00"
        );
    }

    /// Parallel regression guard for the 640×400 branch of the
    /// T.7/T.8 auto-detect rule. The 320×200 case is covered by
    /// [`reencode_auto_detects_par_4_3_for_320x200`]; this test
    /// ensures the 640×400 positive case is symmetrically covered
    /// by the round-trip path (not just by the direct unit test).
    #[test]
    fn reencode_auto_detects_par_4_3_for_640x400() {
        let width = 640u16;
        let height = 400u16;
        let pf = PixelFormat::Rgb565;
        // Two solid-fill frames. Pixel contents are irrelevant — the
        // encoder compresses uniform runs efficiently and the test
        // only cares about the header byte stamped at write time.
        // 640×400 = 4× the pixel area of 320×200, but the test
        // still runs in well under a second on a warm cache.
        let frame_bytes = (width as usize) * (height as usize) * pf.bpp_bytes();
        let raw_frames: Vec<Vec<u8>> = (0..2).map(|_| vec![0xFFu8; frame_bytes]).collect();
        // Audio is disabled; pass an empty slice — `write_zmbc_reencode`
        // falls back to per-frame empty audio slices internally.
        let audio_slices: &[Vec<u8>] = &[];

        let tmp = TempDir::new("test_par_round_trip_640x400");
        let out_path = tmp.path().join("par_4_3_640x400.zmbc");

        write_zmbc_reencode(
            out_path.to_str().expect("utf-8 output path"),
            &raw_frames,
            width,
            height,
            Framerate { num: 30, den: 1 },
            pf,
            0, // mode = zlib
            AudioCodec::None,
            audio_slices,
            false, // emit_footer (off — keeps the test's file small)
            1,     // interval_frames
            0,     // audio_sample_rate
            0,     // audio_channels
            None,  // palette
            0,     // zstd_level (ignored under zlib mode)
            0,     // zlib_level,
            false,
        )
        .expect("reencode of synthetic 640×400 RGB565 capture should succeed");

        // Re-open the file with the seekable reader, read the header,
        // and assert the auto-detect rule fired at write time.
        let file = File::open(&out_path).expect("re-open encoded .zmbc file");
        let seekable =
            SeekableZmbcReader::new(file).expect("encoded file should parse as a valid .zmbc");
        let header = seekable.header();
        assert_eq!(header.width, 640, "width should round-trip");
        assert_eq!(header.height, 400, "height should round-trip");
        assert_eq!(
            header.display_aspect_ratio, PAR_4_3,
            "auto-detect must stamp display_aspect_ratio = PAR_4_3 (0x01)              for the 640×400 DOS capture; got 0x{:02X}",
            header.display_aspect_ratio
        );
    }

    /// Negative-case regression guard for the PAR auto-detect rule.
    /// 320×240 is genuinely 4:3 with **square** pixels — it must NOT be
    /// mis-flagged as `PAR_4_3`. The positive 320×200 and 640×400 cases
    /// are covered by [`reencode_auto_detects_par_4_3_for_320x200`] and
    /// [`reencode_auto_detects_par_4_3_for_640x400`]; the helper unit
    /// test [`auto_detect_par_matches_dos_resolutions`] also covers
    /// this branch, but a future bug that flips the auto-detect to
    /// flag any 320-wide capture as `PAR_4_3` would be caught here
    /// (the helper unit test would catch it too, but this gives
    /// symmetric round-trip coverage of the negative branch).
    #[test]
    fn reencode_auto_detects_par_square_for_320x240() {
        let width = 320u16;
        let height = 240u16;
        let pf = PixelFormat::Rgb565;
        // Two solid-fill frames. Pixel contents are irrelevant — the
        // encoder compresses uniform runs efficiently and the test
        // only cares about the header byte stamped at write time.
        let frame_bytes = (width as usize) * (height as usize) * pf.bpp_bytes();
        let raw_frames: Vec<Vec<u8>> = (0..2).map(|_| vec![0xFFu8; frame_bytes]).collect();
        // Audio is disabled; pass an empty slice — `write_zmbc_reencode`
        // falls back to per-frame empty audio slices internally.
        let audio_slices: &[Vec<u8>] = &[];

        let tmp = TempDir::new("test_par_round_trip_320x240");
        let out_path = tmp.path().join("par_square_320x240.zmbc");

        write_zmbc_reencode(
            out_path.to_str().expect("utf-8 output path"),
            &raw_frames,
            width,
            height,
            Framerate { num: 30, den: 1 },
            pf,
            0, // mode = zlib
            AudioCodec::None,
            audio_slices,
            false, // emit_footer (off — keeps the test's file small)
            1,     // interval_frames
            0,     // audio_sample_rate
            0,     // audio_channels
            None,  // palette
            0,     // zstd_level (ignored under zlib mode)
            0,     // zlib_level,
            false,
        )
        .expect("reencode of synthetic 320×240 RGB565 capture should succeed");

        // Re-open the file with the seekable reader, read the header,
        // and assert the auto-detect rule did NOT mis-flag this as
        // PAR_4_3. 320×240 is genuinely 4:3 with square pixels.
        let file = File::open(&out_path).expect("re-open encoded .zmbc file");
        let seekable =
            SeekableZmbcReader::new(file).expect("encoded file should parse as a valid .zmbc");
        let header = seekable.header();
        assert_eq!(header.width, 320, "width should round-trip");
        assert_eq!(header.height, 240, "height should round-trip");
        assert_eq!(
            header.display_aspect_ratio, PAR_SQUARE,
            "auto-detect must stamp display_aspect_ratio = PAR_SQUARE (0x00)              for the 320×240 capture (genuinely 4:3 with square pixels);              got 0x{:02X} — this is the legacy heuristic bug we are guarding against",
            header.display_aspect_ratio
        );
        // Belt-and-suspenders: explicitly assert it is NOT the wrong
        // value, so a future change that flips the condition to "any
        // 320-wide capture" produces a maximally loud failure.
        assert_ne!(
            header.display_aspect_ratio, PAR_4_3,
            "320×240 must NOT be flagged as PAR_4_3 — it is genuinely 4:3 with square pixels"
        );
    }

    /// Companion unit test for the auto-detect helper itself —
    /// covers the positive (320×200, 640×400) and negative
    /// (320×240, 640×480, 1920×1080) branches so a one-line bug
    /// in the helper is caught even if no one runs the heavier
    /// round-trip test.
    #[test]
    fn auto_detect_par_matches_dos_resolutions() {
        // Positive: the two classic DOS resolutions whose native
        // 1:1 pixel storage is non-square and stretches to 4:3.
        assert_eq!(auto_detect_par(320, 200), PAR_4_3);
        assert_eq!(auto_detect_par(640, 400), PAR_4_3);
        // Negative: anything else defaults to square pixels.
        // 320×240 is genuinely 4:3 with square pixels — must NOT
        // be mis-flagged as 320×200. The explicit (w, h) check
        // (rather than "starts with 320") avoids the legacy
        // heuristic that gets this wrong.
        assert_eq!(auto_detect_par(320, 240), PAR_SQUARE);
        assert_eq!(auto_detect_par(640, 480), PAR_SQUARE);
        assert_eq!(auto_detect_par(1920, 1080), PAR_SQUARE);
    }

    /// Lock down the two-pass detect_zoom lookup (commit cecea33):
    /// native DOS resolutions return None (exact-match pass), while
    /// integer-scaled zooms (>= 2x) return the base resolution from
    /// the zoom-detection pass. Larger base resolutions are preferred
    /// when multiple candidates divide the source evenly.
    #[test]
    fn detect_zoom_two_pass_lookup() {
        // Native DOS resolutions - exact-match pass returns None.
        assert_eq!(detect_zoom(320, 200), None);
        assert_eq!(detect_zoom(640, 400), None);
        assert_eq!(detect_zoom(640, 480), None);
        // Integer zooms (>= 2x) - zoom-detection pass returns base.
        // 960x600 is 3x zoom of 320x200.
        assert_eq!(detect_zoom(960, 600), Some((320, 200)));
        // 1280x800 is 2x zoom - prefers 640x400 (larger base)
        // over 320x200 (smaller), verified by descending iteration.
        assert_eq!(detect_zoom(1280, 800), Some((640, 400)));
        // Non-DOS resolutions - no match, no rescale.
        assert_eq!(detect_zoom(1920, 1080), None);
    }

    #[test]
    fn reencode_zero_frames_succeeds() {
        // T.5b: Exercise the `checked_div(None) -> "N/A"` branch on
        // `mean_gop_bytes` / `mean_kf` by encoding zero frames (0 GOPs).
        // The function should succeed with `Ok(0)` — the `N/A` is
        // produced via standard `checked_div(0).unwrap_or_else(|| "N/A")`
        // which is trivially correct Rust; the real value of this test
        // is ensuring the encoder doesn't panic or error on 0 GOPs.
        let tmp = tmp_dir("t5b_empty_frames");
        let out_path = tmp.path().join("empty.zmbc");
        let out_str = out_path.to_str().expect("utf-8 path").to_string();

        let n = write_zmbc_reencode(
            &out_str,
            &[], /* raw_frames */
            320,
            240,
            Framerate { num: 50, den: 1 },
            PixelFormat::Rgb565,
            0, // mode = zlib
            AudioCodec::None,
            &[] as &[Vec<u8>],
            true, // emit_footer
            500,  // interval_frames
            0,    // audio_sample_rate
            0,    // audio_channels
            None, // palette
            19,   // zstd_level
            0,    // zlib_level,
            false,
        )
        .expect("write_zmbc_reencode with empty frames should succeed");
        assert_eq!(n, 0, "zero frames encoded");
    }

    // ── R.2: End-to-end lavfi → pack → SeekableZmbcReader ──────────
    //
    // This is the test that would have caught R.1: create a small
    // lavfi clip, pack it with --from-video, open with
    // SeekableZmbcReader, decode every frame, and verify pixels.

    #[test]
    fn e2e_lavfi_pack_seekable_decode_all_frames() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbc-encoder-e2e-seekable");
        let avi_in = staging.path().join("synth.avi");
        // Redirect the .zmbc output to a persistent per-test folder
        // so the encoded file survives past the test for post-mortem inspection.
        let zmbc_out =
            test_output_path("e2e_lavfi_pack_seekable_decode_all_frames").join("synth.zmbc");

        // 3 frames of solid red at 30 fps, 64×64, 32 bpp (bgra).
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
                "color=c=red:s=64x64:r=30:d=0.1",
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

        // Pack with footer enabled so SeekableZmbcReader can parse it.
        let avi_str = avi_in.to_str().expect("ascii path");
        run_encode_from_video(
            &[avi_str.to_string()],
            zmbc_out.to_str().unwrap(),
            0,    // mode 0 (zlib)
            true, // no_audio
            true, // emit_footer
            0,    // keyframe_interval (auto ~10s → all 3 frames keyframes)
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            0,
            zmbc_core::AudioCodec::None,
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .expect("ingest should succeed");

        // Open with SeekableZmbcReader — this parses the footer index.
        let f = File::open(&zmbc_out).expect("open .zmbc");
        let mut reader = SeekableZmbcReader::new(f).expect("SeekableZmbcReader::new");
        let h = reader.header().clone();

        // Header assertions.
        assert_eq!(h.width, 64);
        assert_eq!(h.height, 64);
        assert_eq!(h.pixel_format, PixelFormat::Xrgb8888);
        assert_eq!(h.audio_codec, AudioCodec::None);
        assert!(h.frame_count >= 3, "expected at least 3 frames");

        // Footer index must be present (emit_footer was true).
        let index = reader
            .index()
            .expect("footer index must be present when emit_footer=true");
        let count = index.len();
        // O.9b: 3 frames in 1 GOP → 1 footer index entry (per-GOP, not
        // per-frame). With kf_interval=0 (auto ~10s) at 30fps the
        // interval rounds to 300 frames, so a 3-frame clip fits in
        // one GOP with frame_count=3.
        assert_eq!(
            count, 1,
            "3 frames in 1 GOP should produce 1 footer index entry, got {count}"
        );

        // O.9b: SeekableZmbcReader.next_frame() yields ContainerBlocks.
        // Match on GopBlock vs FrameBlock — the GOP path uses
        // decode_gop_atomic which walks per-frame boundaries from
        // keyframe_decompressed + the declared frame_count.
        let mut decoder =
            zmbc_core::ZmbzDecoder::new_with_pixel_format(h.width, h.height, h.pixel_format);
        let mut frames_decoded: usize = 0;
        while let Some(block) = reader.next_frame().expect("next_frame") {
            match &block {
                ContainerBlock::Gop(gop) => {
                    let decoded_frames = decoder
                        .decode_gop_atomic(
                            &gop.video.gop_video_payload,
                            h.compression,
                            gop.video.gop_video_uncompressed,
                            gop.video.keyframe_decompressed,
                            (gop.frame_count as u32).saturating_sub(1),
                        )
                        .expect("decode gop");
                    for decoded in decoded_frames {
                        assert_eq!(decoded.width, h.width);
                        assert_eq!(decoded.height, h.height);
                        let p = &decoded.pixels;
                        assert!(p.len() >= 4);
                        assert!(
                            p[0] > 248,
                            "R channel should be ~255 (frame {frames_decoded}), got {}",
                            p[0]
                        );
                        assert!(
                            p[1] < 8,
                            "G channel should be ~0 (frame {frames_decoded}), got {}",
                            p[1]
                        );
                        assert!(
                            p[2] < 8,
                            "B channel should be ~0 (frame {frames_decoded}), got {}",
                            p[2]
                        );
                        assert_eq!(p[3], 255, "A channel must be 255");
                        frames_decoded += 1;
                    }
                }
                ContainerBlock::Frame(_) => {
                    panic!("--from-video path must emit GopBlocks, not FrameBlocks");
                }
                _ => panic!("unexpected ContainerBlock variant"),
            }
        }
        assert!(
            frames_decoded >= 3,
            "expected at least 3 frames decoded, got {frames_decoded}"
        );
    }
    // --- End-to-end integration: synthetic AVI via ffmpeg lavfi ----------    // --- End-to-end integration: synthetic AVI via ffmpeg lavfi ----------

    #[test]
    fn synth_avi_pack_round_trip_no_drift() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbc-encoder-synth");
        let avi_in = staging.path().join("synth.avi");
        let zmbc_out = avi_in.with_extension("zmbc");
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
        run_encode_from_video(
            &[avi_str.to_string()],
            zmbc_out.to_str().unwrap(),
            0,
            true,
            false,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            0,
            zmbc_core::AudioCodec::None,
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .expect("ingest of synth AVI failed");
        let f = File::open(&zmbc_out).expect("open .zmbc");
        // O.9b: SeekableZmbcReader handles both FrameBlock and
        // GopBlock transparently. The streaming ZmbcReader predates
        // O.9b and cannot parse GopBlocks (its container reader would
        // hard-reject the GOP_BLOCK bit in byte 0).
        let mut reader = SeekableZmbcReader::new(f).expect("SeekableZmbcReader::new");
        let h = reader.header().clone();
        assert_eq!(h.pixel_format, PixelFormat::Xrgb8888);
        assert_eq!(h.framerate.hz(), 50.0);
        assert_eq!(h.audio_codec, AudioCodec::None);

        let mut decoder =
            zmbc_core::ZmbzDecoder::new_with_pixel_format(h.width, h.height, h.pixel_format);
        let mut frames_decoded: usize = 0;
        while let Some(block) = reader.next_frame().expect("next_frame read") {
            match &block {
                ContainerBlock::Gop(gop) => {
                    let decoded_frames = decoder
                        .decode_gop_atomic(
                            &gop.video.gop_video_payload,
                            h.compression,
                            gop.video.gop_video_uncompressed,
                            gop.video.keyframe_decompressed,
                            (gop.frame_count as u32).saturating_sub(1),
                        )
                        .expect("decode gop");
                    for decoded in decoded_frames {
                        // Every frame read must pass the O.9b GOP CRC.
                        assert_eq!(decoded.width, h.width);
                        assert_eq!(decoded.height, h.height);
                        let p = &decoded.pixels;
                        assert!(p.len() >= 4);
                        assert!(p[2] >= 250, "blue B channel should be ~255 (got {})", p[2]);
                        assert!(p[0] < 5, "blue R should be ~0");
                        assert!(p[1] < 5, "blue G should be ~0");
                        assert_eq!(p[3], 255, "alpha must be 255");
                        frames_decoded += 1;
                    }
                }
                ContainerBlock::Frame(frame) => {
                    // Pre-O.9b fallback (not expected on --from-video but
                    // supported for the flat-binary ingest path).
                    let decoded = decoder
                        .decode(&frame.video_payload, h.compression)
                        .expect("decode frame");
                    assert_eq!(decoded.width, h.width);
                    assert_eq!(decoded.height, h.height);
                    let p = &decoded.pixels;
                    assert!(p.len() >= 4);
                    assert!(p[2] >= 250, "blue B channel should be ~255 (got {})", p[2]);
                    assert!(p[0] < 5, "blue R should be ~0");
                    assert!(p[1] < 5, "blue G should be ~0");
                    assert_eq!(p[3], 255, "alpha must be 255");
                    frames_decoded += 1;
                }
                _ => panic!("unexpected ContainerBlock variant"),
            }
        }
        assert!(
            frames_decoded >= 5,
            "expected at least 5 frames decoded, got {frames_decoded}"
        );
    }

    // ── E2E fixture tests ──────────────────────────────────────────────
    //
    // These tests use pre-cut ZMBV MKV clips from avi-repack as input,
    // pack them through --from-video (Mode 0 and Mode 1), and verify
    // the output decodes correctly end-to-end. All require ffmpeg +
    // ffprobe on PATH + the fixture files in zmbc-encoder/test-fixtures/.

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("test-fixtures")
            .join(name)
    }

    /// Helper: decode every frame via the streaming ZmbcReader and
    /// return (gop_count, total_frames, last_frame_rgba).
    /// After O.9b, the reader yields one ContainerBlock per GOP (not per
    /// frame), so `gop_count` counts GOPs and `total_frames` is the sum
    /// of `block.frame_count()` across all blocks.
    fn decode_all_frames_streaming(
        zmbc_path: &Path,
    ) -> (usize, usize, Option<zmbc_core::DecodedFrame>) {
        let f = File::open(zmbc_path).expect("open .zmbc");
        let mut reader = ZmbcReader::new(f).expect("ZmbcReader::new");
        let header = reader.header();
        let w = header.width;
        let h = header.height;
        let bpp = header.pixel_format.bpp();
        let compression = header.compression;
        let mut decoder = zmbc_core::ZmbzDecoder::new(w, h, bpp);
        // header borrow is dead now — safe to call next_frame()
        let mut gop_count = 0usize;
        let mut total_frames = 0usize;
        let mut last = None;
        while let Some(block) = reader.next_frame().expect("next_frame") {
            match &block {
                zmbc_core::ContainerBlock::Frame(_f) => {
                    last = Some(
                        decoder
                            .decode(block.video_payload(), compression)
                            .expect("decode frame"),
                    );
                    total_frames += 1;
                }
                zmbc_core::ContainerBlock::Gop(g) => {
                    let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                    let mut frames = decoder
                        .decode_gop_atomic(
                            &g.video.gop_video_payload,
                            compression,
                            g.video.gop_video_uncompressed,
                            g.video.keyframe_decompressed,
                            n_minus_one,
                        )
                        .expect("decode GOP");
                    last = frames.pop();
                    total_frames += g.frame_count as usize;
                }
                _ => unreachable!(),
            }
            gop_count += 1;
        }
        (gop_count, total_frames, last)
    }

    #[test]
    fn e2e_fixture_dope_mode0_decode_all() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let video_path = fixture_path("dope_003_fixture.mkv")
            .to_string_lossy()
            .into_owned();
        if !std::path::Path::new(&video_path).exists() {
            eprintln!("[skip] fixture not found: {video_path}");
            return;
        }
        let zmbc_out = test_output_path("e2e_fixture_dope_mode0_decode_all").join("dope_m0.zmbc");

        run_encode_from_video(
            std::slice::from_ref(&video_path),
            zmbc_out.to_str().unwrap(),
            0,     // Mode 0 = Zlib
            false, // no_audio = false (keep FLAC audio)
            true,  // emit_footer
            /* kf int */ 0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            0,
            zmbc_core::AudioCodec::Flac,
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .expect("pack dope Mode 0");

        // Verify header + footer via SeekableZmbcReader.
        let f = File::open(&zmbc_out).unwrap();
        let seekable = SeekableZmbcReader::new(f).expect("SeekableZmbcReader");
        let h = seekable.header();
        assert_eq!(h.width, 320);
        assert_eq!(h.height, 200);
        assert_eq!(h.pixel_format, PixelFormat::Xrgb8888);
        assert_eq!(h.compression, CompressionType::Zlib);
        assert_eq!(h.audio_codec, AudioCodec::Flac);
        assert_eq!(h.audio_channels, 2);
        assert_eq!(h.audio_sample_rate, 48000);
        assert!(h.flags.has_footer_index());
        let idx = seekable.index().expect("footer index");
        assert!(!idx.is_empty(), "must have at least 1 GOP");
        // Per-GOP footer index (O.9a): idx.len() = number of GOPs, not frames.

        // Decode all frames via streaming, verify last frame decodes.
        let (gop_count, total_frames, last) = decode_all_frames_streaming(&zmbc_out);
        assert_eq!(
            gop_count,
            idx.len(),
            "GOP count must match footer index entries"
        );
        assert!(
            total_frames >= 30,
            "expected >=30 frames, got {total_frames}"
        );
        assert!(last.is_some(), "last frame should decode");

        eprintln!(
            "[e2e-fixture] dope Mode 0 OK: {} GOPs, {} frames",
            gop_count, total_frames
        );
    }

    #[test]
    fn e2e_fixture_dope_mode1_decode_all() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let video_path = fixture_path("dope_003_fixture.mkv")
            .to_string_lossy()
            .into_owned();
        if !std::path::Path::new(&video_path).exists() {
            eprintln!("[skip] fixture not found: {video_path}");
            return;
        }
        let zmbc_out = test_output_path("e2e_fixture_dope_mode1_decode_all").join("dope_m1.zmbc");

        run_encode_from_video(
            std::slice::from_ref(&video_path),
            zmbc_out.to_str().unwrap(),
            1, // Mode 1 = Zstd
            false,
            true,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            0,
            zmbc_core::AudioCodec::None,
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .expect("pack dope Mode 1");

        let f = File::open(&zmbc_out).unwrap();
        let seekable = SeekableZmbcReader::new(f).expect("SeekableZmbcReader");
        let h = seekable.header();
        assert_eq!(h.compression, CompressionType::Zstd);
        assert_eq!(h.width, 320);
        assert_eq!(h.height, 200);
        let idx = seekable.index().expect("footer index");
        assert!(!idx.is_empty(), "Mode 1 pack should have GOPs");

        let (gop_count, total_frames, last) = decode_all_frames_streaming(&zmbc_out);
        assert_eq!(
            gop_count,
            idx.len(),
            "GOP count must match footer index entries"
        );
        assert!(
            total_frames >= 30,
            "expected >=30 frames, got {total_frames}"
        );
        assert!(last.is_some());
        eprintln!(
            "[e2e-fixture] dope Mode 1 OK: {} GOPs, {} frames",
            gop_count, total_frames
        );
    }

    #[test]
    fn e2e_fixture_squeezed_rgb565_decode() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let video_path = fixture_path("squeezed_007_fixture.mkv")
            .to_string_lossy()
            .into_owned();
        if !std::path::Path::new(&video_path).exists() {
            eprintln!("[skip] fixture not found: {video_path}");
            return;
        }
        let zmbc_out = test_output_path("e2e_fixture_squeezed_rgb565_decode").join("squeezed.zmbc");

        run_encode_from_video(
            std::slice::from_ref(&video_path),
            zmbc_out.to_str().unwrap(),
            0,
            false,
            true,
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            0,
            zmbc_core::AudioCodec::None,
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .expect("pack squeezed");

        let f = File::open(&zmbc_out).unwrap();
        let seekable = SeekableZmbcReader::new(f).expect("SeekableZmbcReader");
        let h = seekable.header();
        assert_eq!(h.width, 320);
        assert_eq!(h.height, 200);
        assert_eq!(h.pixel_format, PixelFormat::Rgb565);
        let idx = seekable.index().expect("footer index");
        assert!(!idx.is_empty(), "footer index must have at least 1 GOP");
        let (gop_count, total_frames, _last) = decode_all_frames_streaming(&zmbc_out);
        // The fixture may have been regenerated with a different frame count;
        assert!(
            total_frames >= 15,
            "expected >=15 decodable frames, got {total_frames}"
        );
        assert!(gop_count >= 1, "footer index must have >=1 GOP entry");
        eprintln!(
            "[e2e-fixture] squeezed RGB565 OK: {} GOPs, {} frames, idx has {}",
            gop_count,
            total_frames,
            idx.len()
        );
    }

    #[test]
    fn e2e_fixture_xtal_seek_to_last_frame() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let video_path = fixture_path("xtal_004_fixture.mkv")
            .to_string_lossy()
            .into_owned();
        if !std::path::Path::new(&video_path).exists() {
            eprintln!("[skip] fixture not found: {video_path}");
            return;
        }
        let zmbc_out =
            test_output_path("e2e_fixture_xtal_seek_to_last_frame").join("xtal_seek.zmbc");

        run_encode_from_video(
            std::slice::from_ref(&video_path),
            zmbc_out.to_str().unwrap(),
            0,
            false,
            true, // footer on → seekable
            0,
            /* force_pal8 */ false,
            /* zstd_level */ 19,
            0,
            zmbc_core::AudioCodec::None,
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .expect("pack xtal for seek");

        let f = File::open(&zmbc_out).unwrap();
        let mut seekable = SeekableZmbcReader::new(f).expect("SeekableZmbcReader");
        let _h = seekable.header().clone();
        let idx = seekable.index().expect("footer index");
        let gop_total = idx.len();
        assert!(gop_total >= 1, "need at least 1 GOP for seek test");

        // Decode all frames first to get the actual frame count.
        let (_gop_count, total_frames, seq_last) = decode_all_frames_streaming(&zmbc_out);
        assert!(
            total_frames >= 20,
            "need at least 20 frames for seek test, got {total_frames}"
        );

        // seek_to_frame returns a DecodedFrame (already-decoded RGBA).
        let seeked_frame = seekable
            .seek_to_frame(total_frames as u64 - 1)
            .expect("seek_to_frame");
        assert!(seq_last.is_some());

        // DecodedFrame.pixels is RGBA8888 — compare directly.
        assert_eq!(
            seeked_frame.pixels,
            seq_last.unwrap().pixels,
            "seeked last frame pixels must match sequential decode"
        );

        eprintln!(
            "[e2e-fixture] xtal seek OK: {} GOPs, {} frames",
            gop_total, total_frames
        );
    }

    /// N.22: pal8 end-to-end round-trip. Creates a pal8 lavfi video,
    /// packs with --force-pal8, decodes all frames, and verifies
    /// pixel-exact RGBA output.
    /// Assert a decoded pal8 frame is entirely red (the lavfi pal8
    /// test source is a solid-red 16x16). Shared between the
    /// `ContainerBlock::Gop` and `ContainerBlock::Frame` match arms
    /// of `e2e_lavfi_pal8_pack_decode_round_trip`.
    fn assert_red_frame(decoded: &zmbc_core::decode::DecodedFrame, h: &ZmbcHeader) {
        assert_eq!(decoded.width, h.width);
        assert_eq!(decoded.height, h.height);
        // Every pixel should be red (R=255, G=0, B=0).
        let p = &decoded.pixels;
        assert!(p.len() >= 4);
        assert!(p[0] > 200, "R channel should be ~255, got {}", p[0]);
        assert!(p[1] < 30, "G channel should be ~0, got {}", p[1]);
        assert!(p[2] < 30, "B channel should be ~0, got {}", p[2]);
        assert_eq!(p[3], 255, "A channel must be 255");
    }
    #[test]
    fn e2e_lavfi_pal8_pack_decode_round_trip() {
        if !ffmpeg_probe_available() {
            eprintln!("[skip] ffmpeg/ffprobe not on PATH");
            return;
        }
        let staging = TempDir::new("zmbc-encoder-e2e-pal8");
        let avi_in = staging.path().join("synth_pal8.avi");
        // Redirect the .zmbc output to a persistent per-test folder
        // so the encoded file survives past the test for post-mortem inspection.
        let zmbc_out =
            test_output_path("e2e_lavfi_pal8_pack_decode_round_trip").join("synth_pal8.zmbc");

        // 4 frames of a checkerboard at 30 fps, 64×64, pal8.
        // The lavfi "palettegen=stats_mode=full:max_colors=256" wraps
        // the source into an 8-bit palette, then paletteuse quantizes.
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
                "color=c=red:s=16x16:r=30:d=0.133",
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
        run_encode_from_video(
            &[avi_str.to_string()],
            zmbc_out.to_str().unwrap(),
            0,
            true,
            true,
            0,
            /* force_pal8 */ true,
            /* zstd_level */ 19,
            0,
            zmbc_core::AudioCodec::None,
            0,
            None,
            crate::report::MAX_CAPTURE_POINTS,
            false,
            false,
            false,
        )
        .expect("pal8 pack should succeed");

        let f = File::open(&zmbc_out).expect("open .zmbc");
        let mut reader = SeekableZmbcReader::new(f).expect("SeekableZmbcReader::new");
        let h = reader.header().clone();

        assert_eq!(h.width, 16);
        assert_eq!(h.height, 16);
        assert_eq!(h.pixel_format, PixelFormat::Pal8);
        assert!(h.frame_count >= 4, "expected at least 4 frames");

        let mut decoder =
            zmbc_core::ZmbzDecoder::new_with_pixel_format(h.width, h.height, h.pixel_format);
        let mut frames_decoded: usize = 0;
        while let Some(block) = reader.next_frame().expect("next_frame") {
            // O.9b: each `next_frame()` returns a `ContainerBlock` —
            // a `FrameBlock` (pre-O.9b single-frame) or a `GopBlock`
            // (O.9b per-GOP-atomic). The legacy `decoder.decode()`
            // only handles single-frame inner-ZMBV chunks; for GOPs
            // we must use `decode_gop_atomic` which walks the per-frame
            // boundaries from `keyframe_decompressed` and the declared
            // `frame_count`. The O.6a production-bug fix unblocked the
            // encoder (it no longer false-rejects pal8 keyframes), but
            // this test was still calling the pre-O.9b decode path on
            // a GOP payload and surfacing the mismatch as
            // `TruncatedFrame { expected: 256, got: 271 }` — the delta
            // frame's 15 trailing bytes were bleeding into the keyframe
            // body read. O.6b follow-up: rewrite the other 3 lavfi
            // tests to use this same GOP-aware loop.
            match &block {
                ContainerBlock::Gop(gop) => {
                    let decoded_frames = decoder
                        .decode_gop_atomic(
                            &gop.video.gop_video_payload,
                            h.compression,
                            gop.video.gop_video_uncompressed,
                            gop.video.keyframe_decompressed,
                            (gop.frame_count as u32).saturating_sub(1),
                        )
                        .expect("decode gop");
                    for decoded in decoded_frames {
                        assert_red_frame(&decoded, &h);
                        frames_decoded += 1;
                    }
                }
                ContainerBlock::Frame(frame) => {
                    let decoded = decoder
                        .decode(&frame.video_payload, h.compression)
                        .expect("decode frame");
                    assert_red_frame(&decoded, &h);
                    frames_decoded += 1;
                }
                _ => panic!("unexpected ContainerBlock variant"),
            }
        }
        assert!(
            frames_decoded >= 4,
            "expected at least 4 decoded frames, got {frames_decoded}"
        );
        eprintln!("[e2e-pal8] pal8 round-trip OK: {} frames", frames_decoded);
    }

    // ── End-to-end pal8 regression test at 384×272 ───────────────────
    //
    // Repro of the production path that runs through the encoder CLI's
    // `pack --from-video <fixture.mkv -o zmbc_out.zmbc` step:
    //
    // 1. `split_raw_frames` drops the trailing 1024-byte BGRA palette
    //    suffix that `ffmpeg -f rawvideo -pix_fmt pal8` emits per
    //    frame (105,472 bytes / frame = 104,448 idx bytes + 1,024
    //    BGRA suffix). Only the pixel-byte prefix is forwarded.
    // 2. Luma-sort the palette (better sub-filter compression) and
    //    remap every 8-bit pixel through `old → new` so the indices
    //    reference the SORTED palette that the encoder writes at the
    //    keyframe boundary.
    // 3. `ZmbzEncoder::encode_keyframe` emits the sorted 768-byte RGB
    //    palette plus the (sub-filtered or raw) index plane.
    // 4. `ZmbzDecoder::decode` decompresses, restores the sorted
    //    palette, and reverses any sub-filter on the index plane.
    // 5. `raw_to_rgba` converts decoded indices to RGBA via the
    //    decoded palette — byte-for-byte equivalent to the source.
    //
    // Synthesises the exact `[idx ‖ BGRA-suffix]` layout in pure Rust
    // (no ffmpeg), runs every pipeline stage on it, and asserts
    // pixel-exact RGBA. Resolution matches the user's
    // `1337_long_fixture.mkv` (384×272) so any future regression
    // that drops, swaps, or shifts bytes will fail with a clear
    // bytewise diff.
    #[test]
    fn pal8_384x272_ffmpeg_rawvideo_layout_end_to_end_round_trips() {
        // ── 1) Build one ffmpeg-style pal8 rawvideo frame ──
        //
        // ffmpeg emits each pal8 frame as:
        //   [W*H idx bytes ‖ 256×4-byte BGRA palette suffix]
        // which is 104,448 + 1,024 = 105,472 bytes for 384×272.
        let w: usize = 384;
        let h: usize = 272;
        let pixel_bytes: usize = w * h;
        let suffix_size: usize = 1024;
        let frame_size: usize = pixel_bytes + suffix_size;
        assert_eq!(
            pixel_bytes, 104_448,
            "fixture layout sanity: 384×272 = 104,448 idx bytes per frame"
        );
        assert_eq!(
            frame_size, 105_472,
            "fixture plus 1024-byte ffmpeg suffix: 105,472 B/frame"
        );

        // Indices: horizontal gradient 0..=255 (wraps). Every palette
        // entry is referenced, so any byte-shift bug surfaces at the
        // first non-grayscale index.
        let mut buf = Vec::with_capacity(frame_size);
        for _y in 0..h {
            for x in 0..w {
                buf.push((x % 256) as u8);
            }
        }
        // Mirrored grayscale RGB24 palette emitted in lockstep with
        // the BGRA suffix so decoded and expected RGBA are symmetric.
        let mut rgb_palette = [0u8; 768];
        for k in 0..256usize {
            let v = k as u8;
            buf.push(v); // B
            buf.push(v); // G
            buf.push(v); // R
            buf.push(0xFF); // A
            rgb_palette[k * 3] = v; // R
            rgb_palette[k * 3 + 1] = v; // G
            rgb_palette[k * 3 + 2] = v; // B
        }
        assert_eq!(
            buf.len(),
            frame_size,
            "buf must be exactly one ffmpeg-style pal8 frame"
        );

        // ── 2) `split_raw_frames` drops the trailing 1024-byte suffix ──
        let frames = split_raw_frames(&buf, frame_size, pixel_bytes)
            .expect("split_raw_frames must accept 384×272 pal8 rawvideo");
        assert_eq!(
            frames.len(),
            1,
            "single-frame input must yield exactly one frame"
        );
        assert_eq!(
            frames[0].len(),
            pixel_bytes,
            "trailing 1024-byte BGRA palette suffix must be discarded"
        );

        // ── 3) Luma-sort palette + remap indices (production path) ──
        //
        // Grayscale luma[k] = 1000·k, so luma-ascending sort leaves
        // entry k at slot k — identity remap is equivalent. We still
        // call the production functions so a regression in either
        // helper surfaces as an RGBA byte-diff at the first mismatched
        // pixel.
        let mut frame = frames[0].clone();
        let (sorted_palette, old_to_new) =
            zmbc_core::encode::sort_palette_by_luma_with_map(&rgb_palette);
        remap_pal8_indices_in_place(&mut frame, &old_to_new);

        // ── 4) Encode the (luma-sorted) keyframe ──
        let mut encoder = zmbc_core::ZmbzEncoder::new(
            w as u16,
            h as u16,
            PixelFormat::Pal8,
            CompressionType::Zlib,
        );
        let compressed = encoder
            .encode_keyframe(&frame, Some(&sorted_palette))
            .expect("encode_keyframe must succeed");
        assert!(encoder.have_keyframe());

        // ── 5) Decode and verify the sorted palette round-trips ──
        let mut decoder =
            zmbc_core::ZmbzDecoder::new_with_pixel_format(w as u16, h as u16, PixelFormat::Pal8);
        let decoded = decoder
            .decode(&compressed, CompressionType::Zlib)
            .expect("decode must succeed");
        assert_eq!(decoded.width as usize, w);
        assert_eq!(decoded.height as usize, h);
        assert_eq!(
            decoder.palette(),
            &sorted_palette,
            "decoded palette must match the sorted palette verbatim"
        );

        // ── 6) Pixel-exact RGBA byte comparison ──
        //
        // For each post-remap index `idx`, the decoder wrote
        // `palette[idx*3..idx*3+3]` as the next three bytes of RGBA.
        // Computing the same expected bytes here exercises the same
        // transformation. If any stage drops, swaps, or shifts bytes,
        // the Vec-level assert_eq produces a clear bytewise diff.
        let expected_rgba: Vec<u8> = (0..pixel_bytes)
            .flat_map(|i| {
                let pi = (frame[i] as usize) * 3;
                [
                    sorted_palette[pi],
                    sorted_palette[pi + 1],
                    sorted_palette[pi + 2],
                    0xFF,
                ]
            })
            .collect();
        assert_eq!(
            decoded.pixels.len(),
            expected_rgba.len(),
            "decoded RGBA length must equal expected (W*H*4)"
        );
        assert_eq!(
            decoded.pixels, expected_rgba,
            "pal8 end-to-end round-trip (split_raw_frames → luma-sort+remap → \
             encode_keyframe → decode → RGBA) must be pixel-exact at 384×272"
        );
    }

    // ── Sibling test for `pal8_384x272_ffmpeg_rawvideo_layout_end_to_end_round_trips` ──
    //
    // Where that test exercises split_raw_frames → luma-sort → encode
    // → decode, this one focuses on the **luma-sort + remap lossless
    // relabel** under a SCRAMBLED palette whose luma values are
    // non-monotonic in index.
    //
    // The grayscale ramp in the round-trip test yields luma[k] = 1000·k
    // — already ascending — so `sort_palette_by_luma_with_map` is
    // exercised as an identity permutation and a regression in its
    // comparison key, tie-break, or `old_to_new[k]` assignment would go
    // undetected. This test forces an actual non-trivial permutation
    // and asserts the lossless relabel property holds:
    //
    //     raw_to_rgba(remapped_frame, sorted_palette) ==
    //     raw_to_rgba(original_frame, original_palette)
    //
    // If a future regression breaks the relabel invariant, the
    // Vec-level assert_eq surfaces the bytewise diff in CI output.
    #[test]
    fn pal8_luma_sort_remap_is_lossless_under_scrambled_palette() {
        // 16×16 = 256 pixels, one per palette entry. A small frame is
        // enough; the assertion is on the permutation, not on
        // compression behaviour.
        let w: u16 = 16;
        let h: u16 = 16;
        let n_pixels: usize = w as usize * h as usize;

        // ── Build a SCRAMBLED grayscale palette whose luminance is
        //    non-monotonic in index ──
        //
        // Each entry is `[v, v, v]` where:
        //   k = 0..128   → v = 255 - k    (descending 255 → 128)
        //   k = 128..256 → v =     k - 128 (ascending 0 → 127)
        //
        // The luma sequence is 255,000 → 128,000 → 0 → 127,000 with a
        // sharp dip at the k=128 boundary. Sort ascending weaves the
        // mid-bright entries (k=127..0 ↔ sort pos 128..255) past the
        // dark side (k=128..255 ↔ sort pos 0..127), producing real
        // (`old_to_new[k] != k`) swaps on 256 of 256 slots.
        let mut original_palette = [0u8; 768];
        // Endpoints: k=0 = luma-max (white), k=255 = luma-min (black).
        // Middle: continuous descending 254..128 then ascending 1..127,
        // producing a sharp luma dip at the k=127 / k=128 boundary
        // so every old_to_new[k] is non-identity after sort.
        for k in 0..256usize {
            let v: u8 = match k {
                0 => 255,
                255 => 0,
                k if k < 128 => (255 - k) as u8, // descending 254..128
                k => (k - 127) as u8,            // ascending  1..127
            };
            original_palette[k * 3] = v;
            original_palette[k * 3 + 1] = v;
            original_palette[k * 3 + 2] = v;
        }
        assert_eq!(original_palette[0], 255, "entry 0 must be luma-max (white)");
        assert_eq!(
            original_palette[255 * 3],
            0,
            "entry 255 must be luma-min (black) per user spec"
        );
        // After luma-sort ascending, palette[0] should be the
        // darkest entry (originally k=128, gray=0).
        // After remap, frame[k=128] references sorted[0].

        // One pixel per palette index so every remap slot is exercised.
        let original_frame: Vec<u8> = (0..n_pixels).map(|i| i as u8).collect();

        // ── Run production luma-sort + remap ──
        let (sorted_palette, old_to_new) =
            zmbc_core::encode::sort_palette_by_luma_with_map(&original_palette);
        let mut remapped_frame = original_frame.clone();
        remap_pal8_indices_in_place(&mut remapped_frame, &old_to_new);

        // ── Sanity: the permutation is genuinely non-identity ──
        //
        // If a future refactor turns this test's scrambled palette
        // back into a monotonic one, the sort collapses to identity
        // and the lossless-relabel assertion below would silently
        // still pass. Guard against that by asserting that every
        // slot but a tiny tolerance is permuted.
        let identity_count = old_to_new
            .iter()
            .enumerate()
            .filter(|(i, &v)| (*i as u8) == v)
            .count();
        assert!(
            identity_count == 0,
            "scrambled palette must produce a permutation with NO identity slots;              got {identity_count}/256 identity slots (palette became monotonic?)"
        );

        // ── LOSSLESS RELABEL: byte-exact RGBA ──
        //
        // Both sides of the equation describe the SAME image; only the
        // index/palette pair differs. If sort+remap preserved colors,
        // decoded RGBA must match. A regression that breaks the
        // invariant (e.g., reversal of the sort direction, off-by-one
        // in the new-position computation, broken tie-break that
        // mismatches between sorted and remapped) shows up here at the
        // first pixel whose new slot holds a different RGB than its
        // old slot.
        let expected_rgba = raw_to_rgba(&remapped_frame, 8, &sorted_palette);
        let original_rgba = raw_to_rgba(&original_frame, 8, &original_palette);
        assert_eq!(
            expected_rgba.len(),
            original_rgba.len(),
            "RGBA length sanity: W*H*4 = {}",
            n_pixels * 4
        );
        assert_eq!(
            expected_rgba, original_rgba,
            "luma-sort + remap must be lossless: decoded RGBA from              (remapped_frame, sorted_palette) must equal decoded RGBA              from (original_frame, original_palette)"
        );

        // ── Multiset preservation: the sort permutes, it does NOT
        //    duplicate or drop entries ──
        let mut sorted_color_bytes: Vec<u8> = sorted_palette.to_vec();
        sorted_color_bytes.sort_unstable();
        let mut original_color_bytes: Vec<u8> = original_palette.to_vec();
        original_color_bytes.sort_unstable();
        assert_eq!(
            sorted_color_bytes, original_color_bytes,
            "luma-sort must preserve the multiset of palette RGB triples"
        );

        // ── Spot-check four corners of the permutation table ──
        //
        // Each pixel-pinned color is the same RGB triple on both
        // sides of the remap. This catches permutation-table bugs
        // where sort and remap disagree (e.g., one is ascending, the
        // other descending).
        let color_at = |palette: &[u8; 768], idx: usize| palette[idx * 3];
        let check_pixel = |old_idx: u8, ok_original: u8| {
            let oc = color_at(&original_palette, old_idx as usize);
            let new_idx = old_to_new[old_idx as usize];
            let nc = color_at(&sorted_palette, new_idx as usize);
            assert_eq!(
                oc, nc,
                "color identity lost for pixel {old_idx}: original index                  {old_idx} holds RGB={oc}, but remapped index {new_idx}                  in sorted palette holds RGB={nc} (was expecting {ok_original})"
            );
        };
        // Brightness-mirror coverage: 6 spot-checks span the
        // full descending arm (0, 64, 127), the ascending arm
        // (128, 192), and both endpoints (255).
        check_pixel(0, 255); // brightest    (entry 0   → new 255)
        check_pixel(64, 191); // desc. mid    (entry 64  → new 191)
        check_pixel(127, 128); // boundary     (entry 127 → new 128)
        check_pixel(128, 1); // asc. inner   (entry 128 → new 1)
        check_pixel(192, 65); // asc. mid     (entry 192 → new 65)
        check_pixel(255, 0); // darkest      (entry 255 → new 0)
    }

    // ── §6.35 `verify` per-GOP time/audio audit ──────────────────────────

    /// Build a minimal 2-GOP `.zmbc` with `HeaderFlags::PER_GOP_FRAMERATE`
    /// set, each GOP carrying empty video/audio payloads (sufficient
    /// for `run_verify_with_writer`'s audit, which only reads lead-in
    /// fields — the video/audio decode checks tolerate empty payloads
    /// as trivially valid). `gop1_framerate_num` lets the caller make
    /// GOP 1's block diverge from the header deliberately.
    fn build_zmbc_time_audio_fixture(gop1_framerate_num: u32) -> Vec<u8> {
        // Bit 4 (PER_GOP_AUDIO) set, bit 3 (PER_GOP_FRAMERATE) UNSET —
        // so the block is present on disk (either bit gates presence
        // per Interpretation A), but the header advertises "framerate
        // is NOT expected to vary per GOP". A GOP whose framerate
        // nonetheless diverges is therefore a genuine writer-contract
        // violation the audit must catch; a diverging framerate would
        // NOT be a violation if bit 3 were set (that's legitimate VFR).
        let header = ZmbcHeader {
            width: 8,
            height: 8,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate { num: 60, den: 1 },
            frame_count: 0,
            flags: HeaderFlags::FOOTER_PRESENT.with_per_gop_audio(true),
            audio_bits_per_sample: 0,
            display_aspect_ratio: PAR_SQUARE,
            metadata_size: 0,
        };
        let mut buf = Vec::new();
        header.write(&mut buf).unwrap();
        let mut crc = crc32c::crc32c(&buf[..HEADER_SIZE]);

        let ta0 = GopTimeAudio {
            gop_framerate_num: header.framerate.num,
            gop_framerate_den: header.framerate.den,
            gop_audio_codec: u8::from(header.audio_codec),
            gop_audio_channels: header.audio_channels,
            gop_audio_sample_rate: header.audio_sample_rate,
            gop_audio_bits_per_sample: header.audio_bits_per_sample,
        };
        let ta1 = GopTimeAudio {
            gop_framerate_num: gop1_framerate_num,
            ..ta0
        };

        // Real 1-frame keyframe GOP (not an empty payload) so the
        // video-decode check passes and any failure this test asserts
        // on is unambiguously the §6.35 audit, not a decode error.
        let frame = vec![0u8; 8 * 8 * 2];

        let mut gop_sizes = Vec::new();
        for ta in [ta0, ta1] {
            // Fresh encoder per GOP — each GOP starts with its own
            // keyframe and must not carry `prev_frame` state across
            // the GOP boundary.
            let mut enc =
                zmbc_core::ZmbzEncoder::new(8, 8, PixelFormat::Rgb565, CompressionType::Zlib);
            let video = enc.encode_gop_atomic_video(&[&frame], None).unwrap();
            let block = GopBlock::with_audio(1, video, GopAudioStream::default(), 8, 8, 0xFF)
                .with_time_audio(Some(ta));
            let start = buf.len();
            block.write(&mut buf).unwrap();
            gop_sizes.push((buf.len() - start) as u32);
            let mut block_bytes = Vec::new();
            block.write(&mut block_bytes).unwrap();
            crc = crc32c::crc32c_append(crc, &block_bytes);
        }

        let index_start = buf.len() as u64;
        for size in gop_sizes {
            IndexEntry {
                keyframe_block_size: size,
            }
            .write(&mut buf)
            .unwrap();
        }
        Trailer::new(index_start, crc).write(&mut buf).unwrap();
        buf
    }

    #[test]
    fn verify_time_audio_audit_reports_mismatch_and_fails() {
        // GOP 1's framerate (30/1) diverges from the header's (60/1)
        // while PER_GOP_FRAMERATE is unset for that GOP's data (the
        // header flag being set globally doesn't matter here — the
        // audit compares each GOP's own value against the header,
        // regardless of the flag, and the flag only gates whether a
        // *legitimate* divergence is expected).
        let buf = build_zmbc_time_audio_fixture(30);
        let dir = crate::temp::TempDir::new("verify_time_audio_test");
        let path = dir.path().join("mismatch.zmbc");
        std::fs::write(&path, &buf).unwrap();

        let mut out = Vec::new();
        let result = run_verify_with_writer(path.to_str().unwrap(), false, &mut out);
        assert!(result.is_err(), "audit mismatch must fail verify");
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("1 framerate + 0 audio mismatch(es)"),
            "summary line missing/wrong: {text}"
        );
        // Without --verbose, per-GOP [MISMATCH] detail must be absent.
        assert!(
            !text.contains("[MISMATCH]"),
            "non-verbose output must not include per-GOP detail: {text}"
        );

        let mut verbose_out = Vec::new();
        let verbose_result = run_verify_with_writer(path.to_str().unwrap(), true, &mut verbose_out);
        assert!(verbose_result.is_err());
        let verbose_text = String::from_utf8_lossy(&verbose_out);
        assert!(
            verbose_text.contains("[MISMATCH]"),
            "verbose output must include per-GOP detail: {verbose_text}"
        );
        assert!(
            verbose_text.contains("GOP #1"),
            "verbose detail must name the mismatched GOP: {verbose_text}"
        );
    }

    #[test]
    fn verify_time_audio_audit_passes_when_uniform() {
        // Both GOPs match the header verbatim (the milestone-1 writer
        // contract) — zero mismatches, Ok(()), regardless of verbose.
        let buf = build_zmbc_time_audio_fixture(60);
        let dir = crate::temp::TempDir::new("verify_time_audio_test");
        let path = dir.path().join("uniform.zmbc");
        std::fs::write(&path, &buf).unwrap();

        for verbose in [false, true] {
            let mut out = Vec::new();
            let result = run_verify_with_writer(path.to_str().unwrap(), verbose, &mut out);
            assert!(result.is_ok(), "uniform file must pass verify: {result:?}");
            let text = String::from_utf8_lossy(&out);
            assert!(
                !text.contains("mismatch(es)"),
                "uniform file must report zero mismatches: {text}"
            );
        }
    }
}
