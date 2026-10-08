//! `encode` subcommand dispatch + the `--input` mode encoder path.
//!
//! Extracted from `zmbc-encoder/src/main.rs` during the REFACTOR.md
//! Task #4 split (2026-07-20).
//!
//! Public (bin-target) entry surfaces:
//! - [`run_encode_dispatch`] — the single entry point called from
//!   `main()`. Routes `--from-video` (concat/no-concat/auto) and
//!   `--input` to [`run_encode_from_flat`].
//!
//! Private (file-local) entry surfaces:
//! - [`run_encode_from_flat`] — the surviving `--input` deep re-encode
//!   path. Uses zstd (default) or zlib (with `--zlib`) via
//!   [`write_zmbc_reencode`].
//! - [`write_zmbc_reencode`] / [`ReencodeWriter`] — streaming re-encode
//!   (D7): frames are delta-encoded as they arrive and each sealed GOP is
//!   compressed on a worker pool, so `--from-zmbc` never holds the whole
//!   file. Inlines the per-GOP pipeline of
//!   `crate::encode_one_gop::encode_one_gop` rather than calling it, since
//!   that helper takes a GOP of raw frames.
//!
//! Private helpers (no fast-changing call sites; colocated for grep):
//! - [`keyframe_interval_frames`], [`effective_audio_sample_rate`],
//!   [`parse_audio_codec`], [`parse_framerate_arg`],
//!   [`parse_pixel_format`], [`read_prefixed_frames`]
//!
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::time::Instant;

use byteorder::{LittleEndian, ReadBytesExt};
use indicatif::ProgressStyle;

use zmbc_core::chunk::write_chunk;
use zmbc_core::{
    compute_pcm_frame_offsets, cumulative_samples, decompress_audio, AudioCodec, CompressionType,
    ContainerBlock, Framerate, GopAudioStream, GopBlock, GopOpusPackets, GopStreamDecoder,
    GopTimeAudio, PixelFormat, SeekableZmbcReader, ZmbzDecoder, HEADER_SIZE,
};

/// Which pal8 palette each re-encoded frame belongs to.
///
/// A ZMBC keyframe carries the palette that every delta frame after it
/// decodes against, so a palette is a property of a GOP, not of the file.
/// A `--from-zmbc` re-encode re-chunks frames into output GOPs on its own
/// keyframe interval, which need not line up with the source's, so the
/// writer needs per-frame palette identity to know both which palette to
/// emit and where an output GOP *must* end.
///
/// Palettes are deduplicated: the common case (one palette for the whole
/// file) collapses to a single table entry and the writer's GOP layout is
/// then identical to a plain interval chunking.
#[derive(Default)]
struct Pal8PaletteMap {
    /// Distinct palettes, in first-seen order.
    table: Vec<[u8; 768]>,
    /// One entry per frame: index into `table`.
    per_frame: Vec<usize>,
}

impl Pal8PaletteMap {
    /// Record one frame as using `palette`, interning it.
    fn push_frame(&mut self, palette: &[u8; 768]) {
        let idx = match self.table.iter().position(|p| p == palette) {
            Some(i) => i,
            None => {
                self.table.push(*palette);
                self.table.len() - 1
            }
        };
        self.per_frame.push(idx);
    }

    fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// Number of distinct palettes seen.
    fn distinct(&self) -> usize {
        self.table.len()
    }

    /// The palette for frame `i`, or `None` when no palettes were recorded
    /// (a non-pal8 re-encode).
    fn for_frame(&self, i: usize) -> Option<&[u8; 768]> {
        self.per_frame.get(i).map(|&t| &self.table[t])
    }

    /// True when frames `a` and `b` must not share an output GOP because
    /// they decode against different palettes. Frames with no recorded
    /// palette never force a split.
    fn splits_between(&self, a: usize, b: usize) -> bool {
        match (self.per_frame.get(a), self.per_frame.get(b)) {
            (Some(x), Some(y)) => x != y,
            _ => false,
        }
    }
}

/// Output GOP boundaries as `[start, end)` frame ranges: a cut every
/// `interval` frames, plus a cut wherever the pal8 palette changes, plus a
/// cut at every `--force-keyframe` frame index (the hybrid layout).
///
/// A GOP's palette lives in its opening keyframe and governs every delta
/// frame in it, so a GOP must not straddle a palette change — frames after
/// the change would decode against the wrong palette. With one palette (or
/// none, i.e. any non-pal8 target) and no forced keyframes this returns
/// exactly the ranges of `frames.chunks(interval)`, so nothing about
/// existing output moves.
///
/// `forced_keyframes` must be sorted ascending and duplicate-free (the
/// `binary_search` cut silently misses on unsorted input) — callers should
/// pass the output of [`normalize_forced_keyframes`].
fn pal8_aware_gop_bounds(
    total_frames: usize,
    interval: usize,
    palettes: &Pal8PaletteMap,
    forced_keyframes: &[usize],
) -> Vec<(usize, usize)> {
    let interval = interval.max(1);
    let mut bounds = Vec::new();
    let mut start = 0usize;
    for i in 1..total_frames {
        if i - start == interval
            || palettes.splits_between(i - 1, i)
            || forced_keyframes.binary_search(&i).is_ok()
        {
            bounds.push((start, i));
            start = i;
        }
    }
    if start < total_frames {
        bounds.push((start, total_frames));
    }
    bounds
}

/// Quantize RGBA pixels (from `DecodedFrame.pixels`) back to pal8 indexed
/// format (1 byte per pixel) using a linear scan of the 256-entry palette.
///
/// Each 4-byte RGBA pixel is mapped to its palette index. This is
/// lossless because the RGBA data was originally generated from the
/// same palette — every RGBA value is an exact match for one entry.
fn quantize_rgba_to_pal8(rgba: &[u8], palette: &[u8; 768]) -> Result<Vec<u8>, String> {
    debug_assert!(
        rgba.len().is_multiple_of(4),
        "RGBA data must be 4-byte aligned"
    );
    let n = rgba.len() / 4;
    let mut out = Vec::with_capacity(n);
    for px in rgba.chunks_exact(4) {
        let r = px[0];
        let g = px[1];
        let b = px[2];
        let mut found = None;
        // Linear scan over 256 palette entries — fast for any
        // realistic frame size (16×16 = 256 px × 256 = 65K cmps).
        for i in 0..256u16 {
            let idx = i as usize * 3;
            if palette[idx] == r && palette[idx + 1] == g && palette[idx + 2] == b {
                found = Some(i as u8);
                break;
            }
        }
        match found {
            Some(idx) => out.push(idx),
            None => {
                return Err(format!(
                    "RGBA pixel (R={r}, G={g}, B={b}) not found in 256-color palette; \
                     file may have mid-stream palette changes that are not yet supported"
                ));
            }
        }
    }
    Ok(out)
}

/// Convert RGBA pixels (4 bytes/pixel from `DecodedFrame`) back to the
/// native pixel format expected by `ZmbzEncoder`.
fn rgba_to_native(rgba: &[u8], pf: PixelFormat) -> Result<Vec<u8>, String> {
    debug_assert!(
        rgba.len().is_multiple_of(4),
        "RGBA data must be 4-byte aligned"
    );
    let n = rgba.len() / 4;
    match pf {
        PixelFormat::Pal8 => {
            Err("pal8 re-encode uses quantize_rgba_to_pal8, not rgba_to_native".into())
        }
        PixelFormat::Rgb555 => {
            let mut out = Vec::with_capacity(n * 2);
            for px in rgba.chunks_exact(4) {
                let r = (px[0] >> 3) as u16;
                let g = (px[1] >> 3) as u16;
                let b = (px[2] >> 3) as u16;
                let v = (r << 10) | (g << 5) | b;
                out.extend_from_slice(&v.to_le_bytes());
            }
            Ok(out)
        }
        PixelFormat::Rgb565 => {
            let mut out = Vec::with_capacity(n * 2);
            for px in rgba.chunks_exact(4) {
                let r = (px[0] >> 3) as u16;
                let g = (px[1] >> 2) as u16;
                let b = (px[2] >> 3) as u16;
                let v = (r << 11) | (g << 5) | b;
                out.extend_from_slice(&v.to_le_bytes());
            }
            Ok(out)
        }
        PixelFormat::Rgb888 => {
            // Encoder expects BGR (native on-disk byte order).
            let mut out = Vec::with_capacity(n * 3);
            for px in rgba.chunks_exact(4) {
                out.push(px[2]); // B
                out.push(px[1]); // G
                out.push(px[0]); // R
            }
            Ok(out)
        }
        PixelFormat::Xrgb8888 => {
            // Encoder expects BGRA (native on-disk byte order).
            // Raw decoded output is RGBA; swap R↔B for encoder.
            let mut out = Vec::with_capacity(n * 4);
            for px in rgba.chunks_exact(4) {
                out.push(px[2]); // B
                out.push(px[1]); // G
                out.push(px[0]); // R
                out.push(px[3]); // A
            }
            Ok(out)
        }
    }
}

/// a decoder matching this GOP's format + dims, and the GOP's
/// decompressed video body. Each GOP block is self-contained (starts with a
/// keyframe), so a fresh decoder is safe — and required when formats vary.
fn decompress_gop_video(
    g: &GopBlock,
    gop_pf: PixelFormat,
    compression: CompressionType,
) -> Result<(ZmbzDecoder, Vec<u8>), String> {
    let decoder = ZmbzDecoder::try_new(g.gop_width, g.gop_height, gop_pf.bpp())
        .ok_or_else(|| format!("unsupported pixel format bpp {}", gop_pf.bpp()))?;
    let body = decoder
        .decompress_gop(
            &g.video.gop_video_payload,
            compression,
            g.video.gop_video_uncompressed,
            g.video.keyframe_decompressed,
            (g.frame_count as u32).saturating_sub(1),
        )
        .map_err(|e| e.to_string())?;
    Ok((decoder, body))
}

use crate::audio::{
    probe_flac_streaminfo, splice_gop_atomic_audio, OpusGopTiming, AUDIO_BITS_PER_SAMPLE,
    AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, OPUS_SAMPLE_RATE,
};
use crate::audio_codec_has_audio;
use crate::build_header;
use crate::footer_tracker::{reconcile_written_frame_count, FooterIndexTracker};
use crate::info::{compression_name, pixel_format_name};
use crate::streaming;

// ── public entry points consumed from main() ───────────────────────────────

/// CLI dispatcher for `encode` subcommand.
///
/// See `zmbc-encoder/src/cli.rs` for the full clap arg types.
/// Routing logic:
/// - `from_video` non-empty → [`run_encode_from_video_dispatch`]
///   (`--concat` / `--no-concat` / auto sequence detection).
/// - `from_zmbc` Some → [`run_encode_from_zmbc`] (re-encode existing
///   `.zmbc` with new compression/audio codec).
/// - `input` Some → [`run_encode_from_flat`] (the `--input`
///   deep re-encode path).
/// - all empty → `Err("must supply --from-video, --from-zmbc, or --input")`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_encode_dispatch(
    from_video: &[String],
    from_zmbc: Option<&str>,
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
    force_keyframes: &[usize],
    force_pal8: bool,
    force_rgb888: bool,
    zstd_level: i32,
    zlib_level: i32,
    audio_codec_name: &str,
    opus_bitrate: u32,
    report_path: Option<&str>,
    report_frames: usize,
    thumbgrid_path: Option<&str>,
    per_gop_time_audio: bool,
    loose_concat: bool,
    multi_res: bool,
    force_integer_zoom: bool,
    per_gop_pal8_detect: bool,
    per_gop_zoom: bool,
    meta_pairs: &[(String, String)],
    concat: bool,
    no_concat: bool,
) -> Result<(), String> {
    let audio_codec = parse_audio_codec(audio_codec_name)?;
    let emit_footer = !no_footer_index;

    if from_video.is_empty() && from_zmbc.is_none() && input.is_none() {
        return Err("must supply --from-video, --from-zmbc, or --input".into());
    }
    if !from_video.is_empty() {
        if !force_keyframes.is_empty() {
            return Err(
                "--force-keyframe is only supported with --from-zmbc or --input \
                 (the re-encode paths); --from-video GOPs are cut by \
                 --keyframe-interval or per-input concat boundaries"
                    .into(),
            );
        }
        // --from-video: concat / no-concat / auto (sequence detection).
        let mode = if no_concat {
            ConcatMode::NoConcat
        } else if concat {
            ConcatMode::Concat
        } else {
            ConcatMode::Auto
        };
        return run_encode_from_video_dispatch(
            from_video,
            external_audio,
            output,
            mode,
            compression,
            no_audio,
            emit_footer,
            keyframe_interval,
            force_pal8,
            force_rgb888,
            force_integer_zoom,
            zstd_level,
            zlib_level,
            audio_codec,
            opus_bitrate,
            report_path,
            report_frames,
            thumbgrid_path,
            per_gop_time_audio,
            loose_concat,
            multi_res,
            per_gop_pal8_detect,
            per_gop_zoom,
            meta_pairs,
        );
    }
    let output = resolve_output_path(output, from_video, from_zmbc, input)?;
    // Bare `--report` (no path) derives the report path from the resolved
    // output: `<output-stem>.html` — in a folder output that's
    // `<dir>/<input-stem>.html`, one report per encoded input.
    let report_path: Option<String> = match report_path {
        Some("") => Some(derive_report_path(&output)),
        other => other.map(str::to_owned),
    };
    // Bare `--thumbgrid` (no path) derives the grid path from the resolved
    // output: `<output-stem>-thumbgrid.avif`.
    let thumbgrid_path: Option<String> = match thumbgrid_path {
        Some("") => Some(derive_thumbgrid_path(&output)),
        other => other.map(str::to_owned),
    };

    if let Some(zmbc_path) = from_zmbc {
        run_encode_from_zmbc(
            zmbc_path,
            &output,
            compression,
            emit_footer,
            keyframe_interval,
            force_keyframes,
            audio_codec,
            opus_bitrate,
            zstd_level,
            zlib_level,
            per_gop_time_audio,
            thumbgrid_path.as_deref(),
        )
        .map(|n| {
            eprintln!(
                "Wrote {} (re-encoded from {}) — {} frame(s){}",
                output,
                zmbc_path,
                n,
                if emit_footer { ", at-start index" } else { "" },
            );
        })
    } else if let Some(input_path) = input {
        if let Some(rp) = report_path.as_deref() {
            if !rp.is_empty() {
                eprintln!(
                    "[zmbc-encoder] note: --report currently only supports --from-video; \
                     ignoring --report {rp}"
                );
            }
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
            &output,
            width,
            height,
            fr,
            pf,
            compression,
            emit_footer,
            keyframe_interval,
            force_keyframes,
            zstd_level,
            zlib_level,
            per_gop_time_audio,
            thumbgrid_path.as_deref(),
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
                if emit_footer { ", at-start index" } else { "" },
                kf_note,
            );
        })
    } else {
        // Unreachable: the no-input check is hoisted to the top of this
        // function. Kept as a defensive fallback.
        Err("must supply --from-video, --from-zmbc, or --input".into())
    }
}

// ── `--from-video` concat-mode dispatch ────────────────────────────────────

/// How multiple `--from-video` inputs are combined.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConcatMode {
    /// Auto: detect `prefix_NNN.ext` sequences and concat each detected
    /// group; unrelated files encode individually.
    Auto,
    /// Force concat: every input becomes one `.zmbc`.
    Concat,
    /// Force no concat: every input becomes its own `.zmbc`.
    NoConcat,
}

/// Batch progress bar shown above the per-file encode bars when the
/// `encode` subcommand processes several independent outputs in one run
/// (`--no-concat` with N inputs, or auto mode with N detected units).
///
/// A [`indicatif::MultiProgress`] hosts the batch bar and adopts each
/// file's own spinner (created in `streaming.rs`), so every bar draws
/// cooperatively on the same terminal instead of fighting over the
/// cursor line. Bars are hidden automatically when the terminal is not
/// a tty, keeping piped/non-interactive output clean.
pub(crate) struct BatchProgress {
    /// Multi-line host — each file's spinner is added to this so the
    /// batch bar stays on its own row.
    pub(crate) mp: indicatif::MultiProgress,
    bar: indicatif::ProgressBar,
}

impl BatchProgress {
    pub(crate) fn new(total: usize) -> Self {
        let mp = indicatif::MultiProgress::new();
        let bar = mp.add(indicatif::ProgressBar::new(total as u64));
        bar.set_style(
            ProgressStyle::default_bar()
                .template("[{elapsed_precise}] {bar:28.cyan/blue} [{pos}/{len}] {msg}")
                .expect("invalid indicatif template")
                .progress_chars("##-"),
        );
        Self { mp, bar }
    }

    /// Announce the output file currently being encoded (`index` 0-based).
    pub(crate) fn start_file(&self, index: usize, name: &str) {
        let total = self.bar.length().unwrap_or(0);
        self.bar
            .set_message(format!("{}/{} {name}", index + 1, total));
    }

    pub(crate) fn finish_file(&self) {
        self.bar.inc(1);
    }

    /// Clear the batch bar and wipe the shared multi-bar display.
    pub(crate) fn finish(&self) {
        self.bar.finish_and_clear();
        let _ = self.mp.clear();
    }
}

/// Route a `--from-video` encode by [`ConcatMode`].
#[allow(clippy::too_many_arguments)]
fn run_encode_from_video_dispatch(
    from_video: &[String],
    external_audio: Option<&str>,
    output: &str,
    mode: ConcatMode,
    compression: CompressionType,
    no_audio: bool,
    emit_footer: bool,
    keyframe_interval: usize,
    force_pal8: bool,
    force_rgb888: bool,
    force_integer_zoom: bool,
    zstd_level: i32,
    zlib_level: i32,
    audio_codec: AudioCodec,
    opus_bitrate: u32,
    report_path: Option<&str>,
    report_frames: usize,
    thumbgrid_path: Option<&str>,
    per_gop_time_audio: bool,
    loose_concat: bool,
    multi_res: bool,
    per_gop_pal8_detect: bool,
    per_gop_zoom: bool,
    meta_pairs: &[(String, String)],
) -> Result<(), String> {
    // per-GOP variants: BOTH concat entry points — auto-detected
    // `prefix_NNN` sequences AND explicit `--concat` — may concat
    // heterogeneous inputs by keeping each GOP's native resolution +
    // pixel format (per-GOP `gop_width`/`gop_height` + FLAG_PER_GOP_PIXEL_FORMAT)
    // instead of hard-rejecting on spec mismatches. `--no-concat` encodes
    // each input independently.
    // Note: streaming.rs neutralizes variants when `loose_concat` is set
    // (`per_input_pf` uses `!loose_concat`), so `--loose-concat` + concat
    // behaves as loose (everything coerced to the first input's spec).
    let per_gop_variants = matches!(mode, ConcatMode::Auto | ConcatMode::Concat);
    // `--loose-concat` neutralizes variants AND multi-res: every input is
    // re-encoded to the first input's spec, so the header must carry the
    // first input's dims (not the max across inputs).
    let effective_multi_res = multi_res || (per_gop_variants && !loose_concat);

    match mode {
        ConcatMode::NoConcat => run_encode_no_concat(
            from_video,
            external_audio,
            output,
            compression,
            no_audio,
            emit_footer,
            keyframe_interval,
            force_pal8,
            force_rgb888,
            force_integer_zoom,
            zstd_level,
            zlib_level,
            audio_codec,
            opus_bitrate,
            report_path,
            report_frames,
            thumbgrid_path,
            per_gop_time_audio,
            per_gop_pal8_detect,
            per_gop_zoom,
            meta_pairs,
        ),
        ConcatMode::Concat => {
            // Force concat: one output for all inputs, named after the
            // first input's stem (or the explicit -o file).
            let output = resolve_output_path(output, from_video, None, None)?;
            let report_path = match report_path {
                Some("") => Some(derive_report_path(&output)),
                other => other.map(str::to_owned),
            };
            let thumbgrid_path = match thumbgrid_path {
                Some("") => Some(derive_thumbgrid_path(&output)),
                other => other.map(str::to_owned),
            };
            if let Some(ea) = external_audio {
                eprintln!(
                    "[zmbc-encoder] --external-audio {} will replace all per-video audio tracks",
                    ea
                );
            }
            streaming::run_encode_from_video(
                from_video,
                external_audio,
                &output,
                compression,
                no_audio,
                emit_footer,
                keyframe_interval,
                force_pal8,
                force_rgb888,
                force_integer_zoom,
                zstd_level,
                zlib_level,
                audio_codec,
                opus_bitrate,
                report_path.as_deref(),
                report_frames,
                thumbgrid_path.as_deref(),
                per_gop_time_audio,
                loose_concat,
                effective_multi_res,
                per_gop_variants, // explicit --concat uses per-GOP variants too
                per_gop_pal8_detect,
                per_gop_zoom,
                meta_pairs,
                None, // single output — no batch bar
            )
        }
        ConcatMode::Auto => {
            let groups = detect_sequences(from_video);
            if groups.len() <= 1 {
                // Single logical unit: encode (or concat the detected
                // sequence) into one output. A detected sequence is named
                // by its prefix (astral_001..006 → astral.zmbc); a single
                // unrelated file by its own stem.
                let unit = groups.first().cloned().unwrap_or_default();
                let stem = unit_output_stem(&unit);
                let output = resolve_output_path_with_stem(output, &stem)?;
                let report_path = match report_path {
                    Some("") => Some(derive_report_path(&output)),
                    other => other.map(str::to_owned),
                };
                let thumbgrid_path = match thumbgrid_path {
                    Some("") => Some(derive_thumbgrid_path(&output)),
                    other => other.map(str::to_owned),
                };
                if let Some(ea) = external_audio {
                    eprintln!(
                        "[zmbc-encoder] --external-audio {} will replace all per-video audio tracks",
                        ea
                    );
                }
                streaming::run_encode_from_video(
                    &unit,
                    external_audio,
                    &output,
                    compression,
                    no_audio,
                    emit_footer,
                    keyframe_interval,
                    force_pal8,
                    force_rgb888,
                    force_integer_zoom,
                    zstd_level,
                    zlib_level,
                    audio_codec,
                    opus_bitrate,
                    report_path.as_deref(),
                    report_frames,
                    thumbgrid_path.as_deref(),
                    per_gop_time_audio,
                    loose_concat,
                    effective_multi_res,
                    per_gop_variants,
                    per_gop_pal8_detect,
                    per_gop_zoom,
                    meta_pairs,
                    None, // single output — no batch bar
                )
            } else {
                // Multiple independent units: one <dir>/<stem>.zmbc per
                // unit (detected sequences concat within the unit).
                run_encode_auto_groups(
                    &groups,
                    external_audio,
                    output,
                    compression,
                    no_audio,
                    emit_footer,
                    keyframe_interval,
                    force_pal8,
                    force_rgb888,
                    force_integer_zoom,
                    zstd_level,
                    zlib_level,
                    audio_codec,
                    opus_bitrate,
                    report_path,
                    report_frames,
                    thumbgrid_path,
                    per_gop_time_audio,
                    loose_concat,
                    effective_multi_res,
                    per_gop_variants,
                    per_gop_pal8_detect,
                    per_gop_zoom,
                    meta_pairs,
                )
            }
        }
    }
}

/// `--no-concat`: encode every input into its own output file inside the
/// `--output` directory (`<dir>/<input-stem>.zmbc` each), even detected
/// sequences whose members would otherwise concat. Each input is a
/// single-input encode, so a mixed-resolution/framerate set encodes
/// independently (no concat uniformity checks apply).
///
/// A bare `--report` (no path) derives `<dir>/<input-stem>.html` per
/// input; an explicit `--report PATH` is rejected because a single path
/// cannot hold N reports.
#[allow(clippy::too_many_arguments)]
fn run_encode_no_concat(
    from_video: &[String],
    external_audio: Option<&str>,
    output: &str,
    compression: CompressionType,
    no_audio: bool,
    emit_footer: bool,
    keyframe_interval: usize,
    force_pal8: bool,
    force_rgb888: bool,
    force_integer_zoom: bool,
    zstd_level: i32,
    zlib_level: i32,
    audio_codec: AudioCodec,
    opus_bitrate: u32,
    report_path: Option<&str>,
    report_frames: usize,
    thumbgrid_path: Option<&str>,
    per_gop_time_audio: bool,
    per_gop_pal8_detect: bool,
    per_gop_zoom: bool,
    meta_pairs: &[(String, String)],
) -> Result<(), String> {
    if from_video.is_empty() {
        // The dispatch's no-input check fires only when ALL sources are
        // empty, so a `--no-concat --from-zmbc x` / `--no-concat --input x`
        // would otherwise reach here with an empty list and silently do
        // nothing.
        return Err("--no-concat requires --from-video inputs".into());
    }
    if !output_is_directory(output) {
        return Err(format!(
            "--no-concat requires --output to be a directory (existing directory or trailing '/'); \
             got '{output}'"
        ));
    }
    if let Some(rp) = report_path {
        if !rp.is_empty() {
            return Err(format!(
                "--no-concat with --report {rp}: an explicit report path cannot hold N reports; \
                 use bare --report to write one <dir>/<input-stem>.html per input"
            ));
        }
    }
    if let Some(tg) = thumbgrid_path {
        if !tg.is_empty() {
            return Err(format!(
                "--no-concat with --thumbgrid {tg}: an explicit thumbgrid path cannot hold N grids; \
                 use bare --thumbgrid to write one <dir>/<input-stem>-thumbgrid.avif per input"
            ));
        }
    }
    std::fs::create_dir_all(output)
        .map_err(|e| format!("cannot create output directory '{output}': {e}"))?;

    if let Some(ea) = external_audio {
        eprintln!(
            "[zmbc-encoder] --external-audio {} will replace all per-video audio tracks",
            ea
        );
    }

    // Batch progress bar above the per-file spinners (hidden for a
    // single input — one bar is enough then).
    let batch = (from_video.len() > 1).then(|| BatchProgress::new(from_video.len()));

    for (i, input) in from_video.iter().enumerate() {
        let single: &[String] = std::slice::from_ref(input);
        let out_path =
            resolve_output_path(output, single, None, None).map_err(|e| format!("{input}: {e}"))?;
        let report = report_path.map(|_| derive_report_path(&out_path));
        let thumbgrid = thumbgrid_path.map(|_| derive_thumbgrid_path(&out_path));
        if let Some(b) = &batch {
            let name = Path::new(input)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(input);
            b.start_file(i, name);
        }
        let res = streaming::run_encode_from_video(
            single,
            external_audio,
            &out_path,
            compression,
            no_audio,
            emit_footer,
            keyframe_interval,
            force_pal8,
            force_rgb888,
            force_integer_zoom,
            zstd_level,
            zlib_level,
            audio_codec,
            opus_bitrate,
            report.as_deref(),
            report_frames,
            thumbgrid.as_deref(),
            per_gop_time_audio,
            false, // loose_concat: irrelevant for single-input encodes
            false, // multi_res: irrelevant for single-input encodes
            false, // per_gop_variants: single-input encodes have one format
            per_gop_pal8_detect,
            per_gop_zoom,
            meta_pairs,
            batch.as_ref(),
        );
        match res {
            Ok(()) => {
                if let Some(b) = &batch {
                    b.finish_file();
                }
            }
            Err(e) => {
                // Don't leave a stale batch bar on the terminal when a
                // unit aborts the batch (streaming.rs already cleared
                // its own spinner).
                if let Some(b) = &batch {
                    b.finish();
                }
                return Err(format!("{input}: {e}"));
            }
        }
    }
    if let Some(b) = &batch {
        b.finish();
    }
    Ok(())
}

/// Auto mode with multiple independent units: encode each detected
/// sequence (≥2 members) into `<dir>/<prefix>.zmbc`, and each unrelated
/// file into `<dir>/<stem>.zmbc`. Requires `--output` to be a directory.
#[allow(clippy::too_many_arguments)]
fn run_encode_auto_groups(
    groups: &[Vec<String>],
    external_audio: Option<&str>,
    output: &str,
    compression: CompressionType,
    no_audio: bool,
    emit_footer: bool,
    keyframe_interval: usize,
    force_pal8: bool,
    force_rgb888: bool,
    force_integer_zoom: bool,
    zstd_level: i32,
    zlib_level: i32,
    audio_codec: AudioCodec,
    opus_bitrate: u32,
    report_path: Option<&str>,
    report_frames: usize,
    thumbgrid_path: Option<&str>,
    per_gop_time_audio: bool,
    loose_concat: bool,
    multi_res: bool,
    per_gop_variants: bool,
    per_gop_pal8_detect: bool,
    per_gop_zoom: bool,
    meta_pairs: &[(String, String)],
) -> Result<(), String> {
    if !output_is_directory(output) {
        return Err(format!(
            "multiple videos encode to one .zmbc each; --output must be a directory \
             (existing directory or trailing '/'), or pass --concat for a single file. \
             Got '{output}'"
        ));
    }
    if let Some(rp) = report_path {
        if !rp.is_empty() {
            return Err(format!(
                "explicit --report path cannot hold N reports for {group_count} outputs; \
                 use bare --report to write one <dir>/<stem>.html per output",
                group_count = groups.len(),
            ));
        }
    }
    if let Some(tg) = thumbgrid_path {
        if !tg.is_empty() {
            return Err(format!(
                "explicit --thumbgrid path cannot hold N grids for {group_count} outputs; \
                 use bare --thumbgrid to write one <dir>/<stem>-thumbgrid.avif per output",
                group_count = groups.len(),
            ));
        }
    }
    std::fs::create_dir_all(output)
        .map_err(|e| format!("cannot create output directory '{output}': {e}"))?;

    if let Some(ea) = external_audio {
        eprintln!(
            "[zmbc-encoder] --external-audio {} will replace all per-video audio tracks",
            ea
        );
    }

    // Batch progress bar above the per-file spinners (only when the
    // auto-detection produced more than one output unit).
    let batch = (groups.len() > 1).then(|| BatchProgress::new(groups.len()));

    for (i, unit) in groups.iter().enumerate() {
        let stem = unit_output_stem(unit);
        let out_path =
            resolve_output_path_with_stem(output, &stem).map_err(|e| format!("{stem}: {e}"))?;
        let report = report_path.map(|_| derive_report_path(&out_path));
        let thumbgrid = thumbgrid_path.map(|_| derive_thumbgrid_path(&out_path));
        if let Some(b) = &batch {
            b.start_file(i, &stem);
        }
        let res = streaming::run_encode_from_video(
            unit,
            external_audio,
            &out_path,
            compression,
            no_audio,
            emit_footer,
            keyframe_interval,
            force_pal8,
            force_rgb888,
            force_integer_zoom,
            zstd_level,
            zlib_level,
            audio_codec,
            opus_bitrate,
            report.as_deref(),
            report_frames,
            thumbgrid.as_deref(),
            per_gop_time_audio,
            loose_concat,
            multi_res || per_gop_variants,
            per_gop_variants,
            per_gop_pal8_detect,
            per_gop_zoom,
            meta_pairs,
            batch.as_ref(),
        );
        match res {
            Ok(()) => {
                if let Some(b) = &batch {
                    b.finish_file();
                }
            }
            Err(e) => {
                if let Some(b) = &batch {
                    b.finish();
                }
                return Err(format!(
                    "{}: {e}",
                    unit.first().map(String::as_str).unwrap_or("?")
                ));
            }
        }
    }
    if let Some(b) = &batch {
        b.finish();
    }
    Ok(())
}

// ── Sequence auto-detection ────────────────────────────────────────────────

/// Split a file name like `astral_003.avi` into its prefix (`astral`) and
/// numeric suffix (`3`). Returns `None` when the file name has no
/// `_<digits>` suffix (e.g. `andropolis.avi`, `13:37.avi`).
fn split_sequence_name(file_name: &str) -> Option<(&str, u64)> {
    let stem = Path::new(file_name).file_stem()?.to_str()?;
    let (prefix, num) = stem.rsplit_once('_')?;
    if prefix.is_empty() {
        return None;
    }
    let num: u64 = num.parse().ok()?;
    Some((prefix, num))
}

/// Group `--from-video` inputs into concat units. Files sharing a
/// `prefix_NNN.ext` stem **in the same directory** form one unit (the
/// detected sequence, numerically sorted); all other files are their own
/// single-file unit. Order is input order; each unit's members are sorted
/// by the numeric suffix.
fn detect_sequences(inputs: &[String]) -> Vec<Vec<String>> {
    // Sequence key (`directory/prefix`) → members, in first-seen order.
    // The directory is part of the key so `dir1/astral_001.avi` and
    // `dir2/astral_002.avi` are NOT merged into one concat unit.
    let mut units: Vec<(String, Vec<String>)> = Vec::new();
    for input in inputs {
        let file_name = input.rsplit('/').next().unwrap_or(input);
        if let Some((prefix, _)) = split_sequence_name(file_name) {
            let dir = Path::new(input)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let key = format!("seq:{dir}/{prefix}");
            match units.iter_mut().find(|(k, _)| k == &key) {
                Some((_, members)) => members.push(input.clone()),
                None => units.push((key, vec![input.clone()])),
            }
        } else {
            units.push((format!("solo:{}", units.len()), vec![input.clone()]));
        }
    }
    // Sort sequence members numerically by their numeric suffix (all
    // members of a seq group share directory + prefix by construction).
    for (key, members) in &mut units {
        if key.starts_with("seq:") {
            members.sort_by_key(|m| {
                split_sequence_name(m.rsplit('/').next().unwrap_or(m))
                    .map(|(_, n)| n)
                    .unwrap_or(0)
            });
        }
    }
    units.into_iter().map(|(_, members)| members).collect()
}

// ── `--output` directory resolution ────────────────────────────────────────

/// True when `--output` names a directory: either an existing directory,
/// or a path ending in a separator (in which case the directory may not
/// exist yet and is auto-created). Any other path is treated as a plain
/// output file (previous behaviour).
fn output_is_directory(output: &str) -> bool {
    if output.ends_with('/') || output.ends_with('\\') {
        return true;
    }
    std::fs::metadata(output)
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

/// Resolve the effective output path for the `encode` subcommand.
///
/// When `--output` names a directory (see [`output_is_directory`]), the
/// real output file is `<dir>/<stem>.zmbc` and the directory is created
/// if missing. The stem comes from the first `--from-video` input, else
/// `--from-zmbc`, else `--input` — so a multi-input `--from-video a b
/// -o dir/` concat lands in `dir/a.zmbc`. Non-directory `--output`
/// values are returned unchanged.
fn resolve_output_path(
    output: &str,
    from_video: &[String],
    from_zmbc: Option<&str>,
    input: Option<&str>,
) -> Result<String, String> {
    if !output_is_directory(output) {
        return Ok(output.to_string());
    }
    std::fs::create_dir_all(output)
        .map_err(|e| format!("cannot create output directory '{output}': {e}"))?;
    let source = from_video
        .first()
        .map(String::as_str)
        .or(from_zmbc)
        .or(input)
        .ok_or_else(|| {
            // Defensive: the dispatch checks for at least one input before
            // calling this, so this only fires for direct callers/tests.
            "output is a directory but no input is available to derive the filename \
             (pass --from-video, --from-zmbc, or --input)"
                .to_string()
        })?;
    let stem = Path::new(source)
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("cannot derive an output filename from input '{source}'"))?;
    resolve_output_path_with_stem(output, stem)
}

/// Like [`resolve_output_path`] but with an explicit output stem, used
/// by auto mode where a detected sequence is named by its prefix
/// (`astral_001..006` → `<dir>/astral.zmbc`) rather than the first
/// member's full stem.
fn resolve_output_path_with_stem(output: &str, stem: &str) -> Result<String, String> {
    if !output_is_directory(output) {
        return Ok(output.to_string());
    }
    std::fs::create_dir_all(output)
        .map_err(|e| format!("cannot create output directory '{output}': {e}"))?;
    let dir = Path::new(output);
    Ok(dir
        .join(format!("{stem}.zmbc"))
        .to_string_lossy()
        .into_owned())
}

/// Output stem for a concat unit in auto mode. A detected sequence
/// (≥2 members sharing a `prefix_NNN.ext` pattern) is named by its
/// prefix (`astral_001..006` → `astral`); a single unrelated file is
/// named by its own stem. Falls back to the first member's stem for
/// an empty/non-matching unit.
fn unit_output_stem(unit: &[String]) -> String {
    if let Some(first) = unit.first() {
        let file_name = first.rsplit('/').next().unwrap_or(first);
        if unit.len() >= 2 {
            if let Some((prefix, _)) = split_sequence_name(file_name) {
                return prefix.to_string();
            }
        }
        if let Some(stem) = Path::new(first).file_stem().and_then(|s| s.to_str()) {
            return stem.to_string();
        }
    }
    "output".to_string()
}

/// Derive the HTML report path from a resolved `.zmbc` output by swapping
/// the extension: `outdir/capture.zmbc` → `outdir/capture.html`. Used by
/// the bare `--report` form (no explicit path given), so a folder output
/// produces one report per input next to its `.zmbc`.
fn derive_report_path(zmbc_output: &str) -> String {
    Path::new(zmbc_output)
        .with_extension("html")
        .to_string_lossy()
        .into_owned()
}

/// Derive the thumbnail-grid AVIF path from a resolved `.zmbc` output:
/// `outdir/capture.zmbc` → `outdir/capture-thumbgrid.avif` (
/// naming). Used by the bare `--thumbgrid` form (no explicit path), so a
/// folder output produces one grid per input next to its `.zmbc`.
pub(crate) fn derive_thumbgrid_path(zmbc_output: &str) -> String {
    let p = Path::new(zmbc_output);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("output");
    p.with_file_name(format!("{stem}-thumbgrid.avif"))
        .to_string_lossy()
        .into_owned()
}

/// Derive the card-thumbnail path from a resolved `.zmbc` output:
/// `outdir/capture.zmbc` → `outdir/capture.thumb.avif` (the farm's
/// `{stem}.thumb.avif` convention).
pub(crate) fn derive_card_thumbnail_path(zmbc_output: &str) -> String {
    let p = Path::new(zmbc_output);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("output");
    p.with_file_name(format!("{stem}.thumb.avif"))
        .to_string_lossy()
        .into_owned()
}

// ── private helpers ───────────────────────────────────────────────────────

/// Keyframe interval in frames for the re-encode path. `explicit == 0`
/// selects the default of 255 frames (1 keyframe + 254 deltas).
///
/// §E.7 caps GOP size at 255 frames because the at-start index entry stores
/// the per-GOP frame count as a single byte. Explicit values above 255 are
/// clamped (with a warning) rather than rejected, keeping existing CLI
/// invocations with larger intervals working.
pub(crate) fn keyframe_interval_frames(explicit: usize, _framerate: Framerate) -> usize {
    if explicit > 0 {
        if explicit > u8::MAX as usize {
            eprintln!(
                "[zmbc-encoder] warning: keyframe interval {explicit} exceeds the §E.7 max of \
                 {max} frames per GOP — clamping to {max}",
                max = u8::MAX
            );
            return u8::MAX as usize;
        }
        return explicit;
    }
    u8::MAX as usize
}

/// Normalize the `--force-keyframe` list: sort + dedupe and drop values at
/// or past the last frame (those can never start a GOP), with a warning.
fn normalize_forced_keyframes(forced: &[usize], total_frames: usize) -> Vec<usize> {
    let mut out: Vec<usize> = forced
        .iter()
        .copied()
        .filter(|&f| {
            if f == 0 {
                eprintln!(
                    "[zmbc-encoder] warning: forced keyframe at frame 0 is a no-op \
                     (frame 0 is already the first keyframe) — ignored"
                );
                false
            } else if f < total_frames {
                true
            } else {
                eprintln!(
                    "[zmbc-encoder] warning: forced keyframe at frame {f} is past the end \
                     ({total_frames} frames) — ignored"
                );
                false
            }
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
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

// ── `run_encode_from_flat` (the `--input` dispatch) ───────────────────────────
//
// Deep re-encode all frames through ZmbzEncoder with the chosen
// compression (zlib or zstd). The old mode-0 pass-through path is
// removed; `--input` always goes through the deep re-encode path
// for consistency with `--from-video`.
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
    force_keyframes: &[usize],
    zstd_level: i32,
    zlib_level: i32,
    per_gop_time_audio: bool,
    thumbgrid_path: Option<&str>,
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
    // chosen compression (zlib or zstd).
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
    let n = write_zmbc_reencode(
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
        force_keyframes,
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
        /* palettes */ &Pal8PaletteMap::default(),
        zstd_level,
        zlib_level,
        per_gop_time_audio,
        128, // opus_bitrate: FLAC-only path, value is unused
    )?;
    // thumbnails (per-GOP grid + layout.json + card) from the output.
    let card_path = derive_card_thumbnail_path(output_path);
    crate::thumbgrid::emit_thumbnails(output_path, thumbgrid_path, &card_path)?;
    Ok(n)
}

// ── `run_encode_from_zmbc` (the `--from-zmbc` dispatch) ────────────────────
//
// Open an existing `.zmbc` file, decode all frames + audio, and
// re-encode with the chosen compression and audio codec.
#[allow(clippy::too_many_arguments)]
fn run_encode_from_zmbc(
    input_path: &str,
    output_path: &str,
    compression: CompressionType,
    emit_footer: bool,
    keyframe_interval: usize,
    force_keyframes: &[usize],
    audio_codec: AudioCodec,
    opus_bitrate: u32,
    zstd_level: i32,
    zlib_level: i32,
    per_gop_time_audio: bool,
    thumbgrid_path: Option<&str>,
) -> Result<u64, String> {
    let open = || -> Result<SeekableZmbcReader<BufReader<File>>, String> {
        let file =
            File::open(input_path).map_err(|e| format!("cannot open '{input_path}': {e}"))?;
        SeekableZmbcReader::new(BufReader::new(file))
            .map_err(|e| format!("read '{input_path}': {e}"))
    };

    let header = open()?.header().clone();

    let width = header.width;
    let height = header.height;
    let pixel_format = header.pixel_format;
    let framerate = header.framerate;
    let src_compression = header.compression;
    let src_audio_has_audio = header.audio_codec != AudioCodec::None;
    let src_sample_rate = header.audio_sample_rate;
    let src_channels = header.audio_channels;
    let _src_bits_per_sample = header.audio_bits_per_sample;

    eprintln!(
        "[zmbc-encoder] reading .zmbc source: {}x{} {} @ {}/{}, {} frame(s)",
        width,
        height,
        pixel_format_name(pixel_format),
        framerate.num,
        framerate.den,
        header.frame_count,
    );

    // Pass 1 — the output GOP layout. D7: frames are re-encoded as they are
    // decoded (pass 2) and never held for the whole file, but §E.7 reserves
    // the at-start ZIDX at its exact size before the first GOP is written,
    // and the layout depends on the frame count and, for pal8, on every
    // frame's palette. Only a pal8 target needs a decode here.
    //
    // For pal8 sources, capture each source GOP's palette. A ZMBC GOP
    // carries its palette in its opening keyframe and every delta frame in
    // the GOP decodes against it, so the palette is constant within a GOP
    // but may change between them (farm concat, or a capture whose palette
    // animates across keyframes). Each frame is therefore quantized against
    // its OWN GOP's palette, and `Pal8PaletteMap` carries the per-frame
    // mapping into the writer so output GOPs split at palette changes.
    let mut palettes = Pal8PaletteMap::default();

    // / §6.34: the re-encode output carries ONE header pixel format.
    // Source files may stamp a per-GOP format (farm concat with per-GOP
    // PAL8 auto-detect): each GOP is decoded with its OWN format (fresh
    // decoder sized to `gop_width` × `gop_height`, exactly like the wasm
    // streaming decoder), then every frame is converted to the re-encode
    // target — the first GOP's effective format (the farm's common case:
    // all GOPs share it), falling back to the header format.
    let mut target_pf: Option<PixelFormat> = None;
    let mut total_frames: usize = 0;
    let mut scan = open()?;
    let mut gop_idx: usize = 0;
    loop {
        let block = match scan.next_frame() {
            Ok(Some(b)) => b,
            Ok(None) => break,
            Err(e) => return Err(format!("read GOP #{gop_idx}: {e}")),
        };
        let ContainerBlock::Gop(g) = &block;
        let gop_pf = g.pixel_format(pixel_format);
        let target = *target_pf.get_or_insert(gop_pf);

        // §6.34: per-GOP dimension variants (multi-res concat) are not
        // re-encodable by this path — every frame re-encodes to the
        // header's single width/height. Reject clearly rather than
        // producing a corrupt output.
        if g.gop_width != width || g.gop_height != height {
            return Err(format!(
                "GOP #{gop_idx}: per-GOP dimensions {}x{} differ from the header's \
                 {}x{} (multi-res concat variants are not re-encodable); re-encode \
                 the original source instead",
                g.gop_width, g.gop_height, width, height,
            ));
        }
        if target == PixelFormat::Pal8 {
            if gop_pf != PixelFormat::Pal8 {
                return Err(format!(
                    "GOP #{gop_idx}: pal8 re-encode target but this GOP is \
                     {gop_pf:?}, which carries no palette"
                ));
            }
            let (mut gop_decoder, body) = decompress_gop_video(g, gop_pf, src_compression)
                .map_err(|e| format!("decode GOP #{gop_idx}: {e}"))?;
            let k = g.frame_count as u32;
            let mut stream = GopStreamDecoder::new(
                &mut gop_decoder,
                &body,
                g.video.keyframe_decompressed,
                k.saturating_sub(1),
            );
            while stream
                .try_next()
                .map_err(|e| format!("decode GOP #{gop_idx}: {e}"))?
                .is_some()
            {
                palettes.push_frame(stream.palette());
            }
        }
        total_frames += g.frame_count as usize;
        gop_idx += 1;
    }
    drop(scan);

    eprintln!(
        "[zmbc-encoder] re-encoding {total_frames} frames from {input_path} with {}/{}",
        compression_name(compression),
        audio_codec_name(audio_codec),
    );

    let interval = keyframe_interval_frames(keyframe_interval, framerate);
    let has_audio = audio_codec_has_audio(audio_codec) && src_audio_has_audio;
    // Output format: the first GOP's effective format when the source
    // carried per-GOP formats (farm files), else the header format. When
    // the source GOPs are all pal8 under an Xrgb8888 header (farm 
    // concat), this keeps the tighter format — re-compression must never
    // balloon a pal8 capture to 32 bpp.
    let out_pixel_format = target_pf.unwrap_or(pixel_format);
    if !palettes.is_empty() && palettes.distinct() > 1 {
        eprintln!(
            "[zmbc-encoder] pal8 re-encode: {} distinct palettes across {} frame(s) \
             — output GOPs split at each palette change",
            palettes.distinct(),
            total_frames
        );
    }
    let mut out = ReencodeWriter::new(
        output_path,
        total_frames,
        width,
        height,
        framerate,
        out_pixel_format,
        compression,
        if has_audio {
            audio_codec
        } else {
            AudioCodec::None
        },
        emit_footer,
        interval,
        force_keyframes,
        if has_audio { src_sample_rate } else { 0 },
        if has_audio { src_channels } else { 0 },
        &palettes,
        zstd_level,
        zlib_level,
        per_gop_time_audio,
        opus_bitrate,
    )?;

    // Pass 2 — decode each GOP and feed its frames straight to the writer.
    let mut reader = open()?;
    let target = out_pixel_format;
    let mut gop_idx: usize = 0;
    let mut abs_frame: u32 = 0;
    loop {
        let block = match reader.next_frame() {
            Ok(Some(b)) => b,
            Ok(None) => break,
            Err(e) => return Err(format!("read GOP #{gop_idx}: {e}")),
        };
        let ContainerBlock::Gop(g) = &block;
        let k = g.frame_count as u32;
        let gop_pf = g.pixel_format(pixel_format);

        // One audio slice per frame of this GOP.
        let mut gop_audio: Vec<Vec<u8>> = Vec::with_capacity(k as usize);

        // Decode audio: decompress GOP audio → decode by SOURCE codec
        // (FLAC via claxon, Opus via raw §6.35 packets) → split into
        // per-frame PCM segments → re-encode each as per-frame FLAC.
        // §R.9: raw-audio sources (FLAG_AUDIO_PAYLOAD_RAW) carry the
        // native FLAC/Opus stream verbatim; legacy sources decompress.
        if src_audio_has_audio && !g.audio.gop_audio_payload.is_empty() {
            // D2: cap by the GOP's physical timeline span, not the
            // lead-in's untrusted u32.
            let audio_cap =
                header.gop_audio_cap(abs_frame, g.frame_count, g.audio.gop_audio_uncompressed);
            let decompressed = decompress_audio(
                &g.audio.gop_audio_payload,
                src_compression,
                header.flags.has_audio_payload_raw(),
                audio_cap,
            )
            .map_err(|e| format!("decompress audio GOP #{gop_idx}: {e}"))?;

            match header.audio_codec {
                AudioCodec::Flac => {
                    // Decode FLAC → PCM. D10: a FLAC stream can declare far
                    // more samples than its bytes; every sample is ≥ 1 PCM
                    // byte, so the byte cap also caps the sample count.
                    let pcm = crate::audio::decode_flac_to_pcm(&decompressed, audio_cap)
                        .map_err(|e| format!("decode audio GOP #{gop_idx}: {e}"))?;

                    // Split into per-frame PCM segments using R.8 floor math.
                    let total_samples = pcm.len(); // number of i32 interleaved samples
                    let offsets = compute_pcm_frame_offsets(
                        total_samples / src_channels as usize,
                        framerate,
                        src_sample_rate,
                    );

                    let mut frame_start = 0usize;
                    for _ in 0..k as usize {
                        if frame_start < offsets.len() {
                            let (s, e) = offsets[frame_start];
                            frame_start += 1;
                            let sample_count = e - s;
                            let pcm_bytes: Vec<u8> = pcm[s * src_channels as usize..]
                                .iter()
                                .take(sample_count * src_channels as usize)
                                .flat_map(|&s| (s as i16).to_le_bytes())
                                .collect();
                            // §opus-slices: an Opus target keeps raw s16le
                            // PCM slices (the splice encodes them directly —
                            // no FLAC intermediate round trip).
                            if audio_codec == AudioCodec::Opus {
                                gop_audio.push(pcm_bytes);
                            } else {
                                let flac = crate::audio::encode_pcm_to_flac(
                                    &pcm_bytes,
                                    src_sample_rate,
                                    src_channels,
                                )
                                .map_err(|e| format!("FLAC encode audio GOP #{gop_idx}: {e}"))?;
                                gop_audio.push(flac);
                            }
                        } else {
                            gop_audio.push(Vec::new());
                        }
                    }
                }
                AudioCodec::Opus => {
                    // Decode raw §6.35 packets via the stream-accumulate
                    // model (drop pre_skip once, then carve each frame's
                    // exact R.8 count advancing by the packet's padded
                    // length) — the same model the player and wasm
                    // decoders use, so a re-encode of an Opus-source file
                    // aligns exactly with playback. Files encoded before
                    // the raw-packet switch carry a per-GOP Ogg stream
                    // instead (no packet table); decode that and slice by
                    // R.8 to match.
                    let frames = match &g.opus_packets {
                        Some(op) => decode_opus_gop_frames(
                            &decompressed,
                            op,
                            src_channels,
                            src_sample_rate,
                            abs_frame,
                            g.frame_count,
                            framerate,
                        )
                        .map_err(|e| format!("decode audio GOP #{gop_idx}: {e}"))?,
                        None => decode_ogg_opus_gop_frames(
                            &decompressed,
                            src_channels,
                            src_sample_rate,
                            framerate,
                            g.frame_count,
                        )
                        .map_err(|e| format!("decode audio GOP #{gop_idx}: {e}"))?,
                    };
                    for frame in frames {
                        if frame.is_empty() {
                            gop_audio.push(Vec::new());
                            continue;
                        }
                        let pcm_bytes: Vec<u8> =
                            frame.iter().flat_map(|&s| s.to_le_bytes()).collect();
                        // §opus-slices: an Opus target keeps raw s16le PCM
                        // slices (no FLAC intermediate round trip).
                        if audio_codec == AudioCodec::Opus {
                            gop_audio.push(pcm_bytes);
                        } else {
                            let flac = crate::audio::encode_pcm_to_flac(
                                &pcm_bytes,
                                src_sample_rate,
                                src_channels,
                            )
                            .map_err(|e| format!("FLAC encode audio GOP #{gop_idx}: {e}"))?;
                            gop_audio.push(flac);
                        }
                    }
                }
                other => {
                    // AudioCodec::None / Pcm: not encodable by this path.
                    // Pcm is never produced by this encoder (only read by
                    // legacy decoders), so treat it as no audio rather
                    // than failing the re-encode.
                    eprintln!(
                        "[zmbc-encoder] warning: source audio codec {:?} is not \
                         re-encodable — dropping audio for GOP #{gop_idx}",
                        other
                    );
                    for _ in 0..k {
                        gop_audio.push(Vec::new());
                    }
                }
            }
        } else {
            for _ in 0..k {
                gop_audio.push(Vec::new());
            }
        }

        let (mut gop_decoder, body) = decompress_gop_video(g, gop_pf, src_compression)
            .map_err(|e| format!("decode GOP #{gop_idx}: {e}"))?;
        // D7: stream the GOP one frame at a time and convert each frame to
        // the target format as it comes out, so the decode never holds a
        // whole GOP of RGBA (~2 GiB for 255 frames of 4K 32bpp).
        let mut stream = GopStreamDecoder::new(
            &mut gop_decoder,
            &body,
            g.video.keyframe_decompressed,
            k.saturating_sub(1),
        );

        // Convert every frame's RGBA to the re-encode target format.
        // pal8 targets quantize against the palette the frame was decoded
        // with (the GOP's, set by its keyframe) — the RGBA came out of it,
        // so every pixel is an exact match; quantizing a later GOP against
        // the first GOP's palette is what used to fail (or silently remap)
        // on multi-palette sources. All other targets use the native
        // byte-order conversion.
        let mut gop_audio = gop_audio.into_iter();
        while let Some(frame) = stream
            .try_next()
            .map_err(|e| format!("decode GOP #{gop_idx}: {e}"))?
        {
            let native = if target == PixelFormat::Pal8 {
                quantize_rgba_to_pal8(&frame.pixels, stream.palette())
                    .map_err(|e| format!("quantize GOP #{gop_idx}: {e}"))?
            } else {
                rgba_to_native(&frame.pixels, target)
                    .map_err(|e| format!("convert frame GOP #{gop_idx}: {e}"))?
            };
            out.push_frame(&native, gop_audio.next().unwrap_or_default())?;
        }

        abs_frame += k;
        gop_idx += 1;
    }
    let n = out.finish()?;
    // thumbnails (per-GOP grid + layout.json + card) from the output.
    let card_path = derive_card_thumbnail_path(output_path);
    crate::thumbgrid::emit_thumbnails(output_path, thumbgrid_path, &card_path)?;
    Ok(n)
}

/// Decode one GOP's §6.35 Opus packet stream into per-frame interleaved i16 PCM.
///
/// Table validation and the pre-skip/trim arithmetic come from
/// `zmbc_core::opus`, shared with the browser and desktop decoders; only the
/// libopus call is local. Per-frame boundaries are `gop_frame_spans` — R.8 floor
/// math over the continuous stream — because packets are a fixed 20 ms and carry
/// no frame-boundary information.
fn decode_opus_gop_frames(
    payload: &[u8],
    op: &GopOpusPackets,
    channels: u8,
    sample_rate: u32,
    gop_start_frame: u32,
    frame_count: u16,
    framerate: Framerate,
) -> Result<Vec<Vec<i16>>, String> {
    let ch = match channels {
        1 => opus::Channels::Mono,
        2 => opus::Channels::Stereo,
        other => {
            return Err(format!(
                "unsupported Opus channel count {other} (only 1 or 2)"
            ));
        }
    };
    let chan = channels as usize;
    let packets = zmbc_core::split_opus_packets(payload, op)?;
    let trim = zmbc_core::opus_trim(op, chan);

    let mut decoder =
        opus::Decoder::new(sample_rate, ch).map_err(|e| format!("opus decoder init: {e}"))?;
    // Maximum Opus frame is 120 ms.
    let mut out_buf = vec![0i16; (sample_rate as usize) * 120 / 1000 * chan];
    let mut stream: Vec<i16> = Vec::with_capacity(trim.want + trim.drop);
    for (i, packet) in packets.iter().enumerate() {
        let decoded = decoder
            .decode(packet, &mut out_buf, false)
            .map_err(|e| format!("opus packet {i}: {e}"))?;
        stream.extend_from_slice(&out_buf[..decoded * chan]);
    }
    if stream.is_empty() {
        return Err("no Opus audio packets decoded".to_string());
    }

    // Drop the encoder lookahead once, then let the table's count fix the length.
    stream.drain(..trim.drop.min(stream.len()));
    stream.resize(trim.want, 0);

    // Slice per video frame by R.8 offsets over the continuous stream.
    //
    // The offset advances by each FRAME's own count. Advancing by the packet's
    // decoded length was correct only while packets were frames: at 70.086 fps a
    // frame spans ~685 samples against a 960-sample packet, so doing it per
    // packet read every frame progressively later AND truncated the result to
    // the packet count, silently dropping the tail frames' audio. Regression
    // tests: `opus_reencode_tests`.
    let spans = zmbc_core::gop_frame_spans(
        gop_start_frame as u64,
        frame_count,
        framerate,
        sample_rate,
        chan,
    );
    let mut frames: Vec<Vec<i16>> = Vec::with_capacity(frame_count as usize);
    for (lo, hi) in spans {
        let avail = stream.len().saturating_sub(lo).min(hi - lo);
        let mut frame: Vec<i16> = if avail > 0 {
            stream[lo..lo + avail].to_vec()
        } else {
            Vec::new()
        };
        // Pad a short tail (trailing video-only frames) to the frame's exact
        // R.8 count, so every frame still fills its slot.
        frame.resize(hi - lo, 0);
        frames.push(frame);
    }
    Ok(frames)
}

/// Decode one legacy per-GOP Ogg Opus stream into per-frame interleaved
/// i16 PCM slices (files encoded before the §6.35 raw-packet switch).
///
/// Ogg pages are walked directly (OpusHead + OpusTags skipped, the
/// remaining audio packets decoded through a single `opus::Decoder` kept
/// alive across the GOP), then the continuous PCM is sliced per frame by
/// R.8 floor math — the same model the FLAC path uses, so both source
/// codecs produce identical per-frame slices for the re-encode.
fn decode_ogg_opus_gop_frames(
    ogg_data: &[u8],
    channels: u8,
    sample_rate: u32,
    framerate: Framerate,
    frame_count: u16,
) -> Result<Vec<Vec<i16>>, String> {
    let ch = match channels {
        1 => opus::Channels::Mono,
        2 => opus::Channels::Stereo,
        other => {
            return Err(format!(
                "unsupported Opus channel count {other} (only 1 or 2)"
            ));
        }
    };
    let mut decoder =
        opus::Decoder::new(sample_rate, ch).map_err(|e| format!("opus decoder init: {e}"))?;
    let max_frame_samples = (sample_rate as usize) * 120 / 1000;
    let mut out_buf = vec![0i16; max_frame_samples * channels as usize];
    let ch_usize = channels as usize;

    let mut all_pcm: Vec<i16> = Vec::new();
    let mut pos = 0usize;
    let mut packet_count = 0usize;
    while pos + 27 <= ogg_data.len() {
        if &ogg_data[pos..pos + 4] != b"OggS" {
            if pos > 0 {
                break;
            }
            pos += 1;
            continue;
        }
        let page_segments = ogg_data[pos + 26] as usize;
        let seg_table_start = pos + 27;
        let data_start = seg_table_start + page_segments;
        if data_start > ogg_data.len() {
            break;
        }
        let mut total_data = 0usize;
        for i in 0..page_segments {
            total_data += ogg_data[seg_table_start + i] as usize;
        }
        let data_end = data_start + total_data;
        if data_end > ogg_data.len() {
            break;
        }
        let mut seg_offset = 0usize;
        let mut pkt_start = data_start;
        for i in 0..page_segments {
            let seg_size = ogg_data[seg_table_start + i] as usize;
            seg_offset += seg_size;
            if seg_size < 255 || i == page_segments - 1 {
                let packet = &ogg_data[pkt_start..data_start + seg_offset];
                pkt_start = data_start + seg_offset;
                packet_count += 1;
                // Skip OpusHead + OpusTags.
                if packet_count <= 2 {
                    continue;
                }
                if !packet.is_empty() {
                    if let Ok(n) = decoder.decode(packet, &mut out_buf, false) {
                        all_pcm.extend_from_slice(&out_buf[..n * ch_usize]);
                    }
                }
            }
        }
        pos = data_end;
    }
    if all_pcm.is_empty() {
        return Err("no Opus audio packets decoded".to_string());
    }

    // Slice the continuous PCM per frame using R.8 floor math (same as
    // the FLAC path).
    let total_per_channel = all_pcm.len() / ch_usize;
    let offsets = compute_pcm_frame_offsets(total_per_channel, framerate, sample_rate);
    let mut frames: Vec<Vec<i16>> = Vec::with_capacity(frame_count as usize);
    for f in 0..frame_count as usize {
        if let Some(&(s, e)) = offsets.get(f) {
            let start = s * ch_usize;
            let end = (e * ch_usize).min(all_pcm.len());
            let mut frame: Vec<i16> = if end > start {
                all_pcm[start..end].to_vec()
            } else {
                Vec::new()
            };
            // Zero-pad a short tail to the frame's R.8 count.
            let want = (e - s) * ch_usize;
            frame.resize(want, 0);
            frames.push(frame);
        } else {
            frames.push(Vec::new());
        }
    }
    Ok(frames)
}

/// Human-readable name for an [`AudioCodec`].
fn audio_codec_name(c: AudioCodec) -> &'static str {
    match c {
        AudioCodec::None => "no audio",
        AudioCodec::Flac => "flac",
        AudioCodec::Pcm => "pcm",
        AudioCodec::Opus => "opus",
    }
}

// ── `write_zmbc_reencode` (deep re-encode) ────────────────────────────────
//
// Re-encode raw pixel frames into a `.zmbc` via `ZmbzEncoder`. Frame
// 0 and every `interval_frames`-th frame are keyframes; the rest are
// deltas. The container keyframe bit is set from our own schedule —
// no `peek_frame_type`.
//
// For `pal8` (8 bpp), `palettes` carries each frame's 256×RGB palette;
// the GOP's is emitted in its keyframe (and governs every delta frame
// after it). For all other pixel formats `palettes` is empty and the
// encoder emits no palette in the keyframe body.
//
// A thin whole-slice wrapper over [`ReencodeWriter`], which `--from-zmbc`
// feeds one decoded frame at a time.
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
    forced_keyframes: &[usize],
    source_audio_sample_rate: u32,
    audio_channels: u8,
    palettes: &Pal8PaletteMap,
    zstd_level: i32,
    zlib_level: i32,
    per_gop_time_audio: bool,
    opus_bitrate: u32,
) -> Result<u64, String> {
    let mut w = ReencodeWriter::new(
        output_path,
        raw_frames.len(),
        width,
        height,
        framerate,
        pixel_format,
        compression,
        audio_codec,
        emit_footer,
        interval_frames,
        forced_keyframes,
        source_audio_sample_rate,
        audio_channels,
        palettes,
        zstd_level,
        zlib_level,
        per_gop_time_audio,
        opus_bitrate,
    )?;
    for (i, frame) in raw_frames.iter().enumerate() {
        w.push_frame(frame, audio_slices.get(i).cloned().unwrap_or_default())?;
    }
    w.finish()
}

/// One sealed output GOP handed to an encode worker: (GOP index, its
/// uncompressed inner-ZMBV stream, `keyframe_decompressed`, per-frame audio
/// slices, absolute start frame).
type ReencodeJob = (usize, Vec<u8>, u32, Vec<Vec<u8>>, usize);

/// Streaming `.zmbc` re-encode writer (D7).
///
/// Frames arrive one at a time ([`Self::push_frame`]) and are delta-encoded
/// on the spot into the current output GOP's uncompressed stream
/// ([`ZmbzEncoder::push_gop_frame`]), so no raw frame outlives its push. A
/// sealed GOP goes to a worker pool for the expensive part — the GOP-wide
/// zstd/zlib pass and the audio splice — and blocks are written in file
/// order as they come back. Peak memory is O(GOP × workers), not O(file).
///
/// The output GOP layout must be known up front: §E.7 reserves the
/// at-start ZIDX at its exact size before the first GOP is written, the
/// same as the `--from-video` path.
struct ReencodeWriter {
    writer: BufWriter<File>,
    footer: FooterIndexTracker,
    total_frames: usize,
    /// `[start, end)` frame range of every output GOP.
    gop_bounds: Vec<(usize, usize)>,
    /// The pal8 palette each output GOP's keyframe carries.
    gop_palettes: Vec<Option<[u8; 768]>>,
    /// Delta encoder for the GOP being filled (a keyframe resets it).
    enc: zmbc_core::ZmbzEncoder,
    raw_gop: Vec<u8>,
    keyframe_decompressed: u32,
    gop_audio: Vec<Vec<u8>>,
    next_frame: usize,
    job_tx: Option<std::sync::mpsc::SyncSender<ReencodeJob>>,
    result_rx: std::sync::mpsc::Receiver<(usize, Result<GopBlock, String>)>,
    workers: Vec<std::thread::JoinHandle<()>>,
    /// Encoded blocks waiting for their predecessors to be written.
    done: std::collections::BTreeMap<usize, GopBlock>,
    next_write: usize,
    raw_size: usize,
    gop_total_bytes: usize,
    encode_start: Instant,
    pb: Option<indicatif::ProgressBar>,
}

impl ReencodeWriter {
    #[allow(clippy::too_many_arguments)]
    fn new(
        output_path: &str,
        total_frames: usize,
        width: u16,
        height: u16,
        framerate: Framerate,
        pixel_format: PixelFormat,
        compression: CompressionType,
        audio_codec: AudioCodec,
        emit_footer: bool,
        interval_frames: usize,
        forced_keyframes: &[usize],
        // The rate the audio slices' PCM is actually at — NOT the rate that
        // goes in the header. For Opus the stored stream is always 48 kHz
        // (`effective_audio_sample_rate`, applied below) while the slices
        // stay at the source rate and `encode_gop_opus_raw` resamples them;
        // conflating the two handed 44.1 kHz PCM to a 48 kHz encoder as if it
        // were already resampled, and the audio played ~8.8% fast.
        source_audio_sample_rate: u32,
        audio_channels: u8,
        palettes: &Pal8PaletteMap,
        zstd_level: i32,
        zlib_level: i32,
        per_gop_time_audio: bool,
        opus_bitrate: u32,
    ) -> Result<Self, String> {
        let out_file =
            File::create(output_path).map_err(|e| format!("cannot create '{output_path}': {e}"))?;
        let mut writer = BufWriter::new(out_file);

        // §6.35 Opus: raw per-frame packets live in the per-GOP time-audio
        // block, so Opus files ALWAYS carry it (regardless of the CLI flag).
        let emit_time_audio = per_gop_time_audio || audio_codec == AudioCodec::Opus;
        let header = build_header(
            width,
            height,
            pixel_format,
            compression,
            audio_codec,
            audio_channels,
            effective_audio_sample_rate(audio_codec, source_audio_sample_rate),
            framerate,
            total_frames as u32,
            emit_footer,
            emit_time_audio,
            emit_time_audio,
        );
        // wrap header content (36 bytes = 40-byte header minus 4-byte
        // MAGIC) in a ZMBC chunk. The MAGIC is now the chunk fourcc at byte 0.
        // The header `gop_count` u24 is back-patched at finalize.
        let mut header_bytes = Vec::new();
        header
            .write(&mut header_bytes)
            .map_err(|e| format!("serialize header: {e}"))?;
        let header_content = &header_bytes[4..]; // strip 4-byte MAGIC
        write_chunk(&mut writer, b"ZMBC", header_content)
            .map_err(|e| format!("write header chunk: {e}"))?;

        let time_audio: Option<GopTimeAudio> = emit_time_audio.then(|| GopTimeAudio {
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
        let mut footer = FooterIndexTracker::new(header_seed, emit_footer, output_path);
        let interval = interval_frames.max(1);
        let forced = normalize_forced_keyframes(forced_keyframes, total_frames);

        let gop_bounds = pal8_aware_gop_bounds(total_frames, interval, palettes, &forced);
        // Every frame in a GOP shares a palette by construction above.
        let gop_palettes = gop_bounds
            .iter()
            .map(|&(start, _)| palettes.for_frame(start).copied())
            .collect();

        // §E.7: reserve the ZIDX chunk, sized from the layout just computed —
        // palette splits can push the GOP count above ceil(total/interval), so
        // deriving the reservation from the interval alone would under-reserve.
        // The layout is exact, so `finalize` must find
        // `entries.len() == gop_bounds.len()`.
        if emit_footer {
            footer
                .reserve_index_at_start(&mut writer, gop_bounds.len() as u32, true)
                .map_err(|e| format!("reserve index: {e}"))?;
        }

        let gop_count = gop_bounds.len();
        let align_note = if forced.is_empty() {
            String::new()
        } else {
            let list = forced
                .iter()
                .map(|f| f.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            format!(" (keyframes aligned at {list})")
        };
        eprintln!(
            "[zmbc-encoder] encoding {total_frames} frames across {gop_count} GOPs in parallel{align_note}"
        );

        let ncpu = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let n_workers = ncpu.min(gop_count.max(1)).max(1);
        // Rendezvous: a sealed GOP is handed over only when a worker is free,
        // so at most `n_workers` GOP streams wait on the pool.
        let (job_tx, job_rx) = std::sync::mpsc::sync_channel::<ReencodeJob>(0);
        let job_rx = std::sync::Arc::new(std::sync::Mutex::new(job_rx));
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let has_audio = audio_codec_has_audio(audio_codec);
        let workers = (0..n_workers)
            .map(|_| {
                let job_rx = job_rx.clone();
                let result_tx = result_tx.clone();
                std::thread::spawn(move || {
                    let mut enc =
                        zmbc_core::ZmbzEncoder::new(width, height, pixel_format, compression);
                    enc.set_zstd_level(zstd_level);
                    enc.set_zlib_level(zlib_level);
                    loop {
                        let job = job_rx.lock().expect("worker mutex poisoned").recv();
                        let Ok((gop_idx, raw_gop, keyframe_decompressed, audio, start)) = job
                        else {
                            break; // writer finished or dropped
                        };
                        let frame_count = audio.len();
                        let block = (|| -> Result<GopBlock, String> {
                            let video_stream = enc
                                .compress_gop(&raw_gop, keyframe_decompressed)
                                .map_err(|e| format!("GOP {gop_idx}: compress_gop: {e}"))?;
                            drop(raw_gop);
                            let (audio_stream, opus_packets) = if has_audio {
                                // Source-rate samples preceding this GOP: seeds
                                // the Opus resampler so a GOP encoded on any
                                // worker matches a single file-spanning pass.
                                let opus_timing = OpusGopTiming {
                                    source_frames_before: cumulative_samples(
                                        start,
                                        framerate,
                                        source_audio_sample_rate,
                                    )
                                        as u64,
                                    // R.8 span of this GOP's frames at 48 kHz —
                                    // the slot the player will schedule for it.
                                    target_samples: cumulative_samples(
                                        start + frame_count,
                                        framerate,
                                        OPUS_SAMPLE_RATE,
                                    )
                                    .saturating_sub(cumulative_samples(
                                        start,
                                        framerate,
                                        OPUS_SAMPLE_RATE,
                                    )),
                                };
                                splice_gop_atomic_audio(
                                    &audio,
                                    source_audio_sample_rate,
                                    audio_channels,
                                    AUDIO_BITS_PER_SAMPLE,
                                    audio_codec,
                                    opus_bitrate,
                                    opus_timing,
                                )
                                .map_err(|e| {
                                    format!("GOP {gop_idx}: splice_gop_atomic_audio: {e}")
                                })?
                            } else {
                                (GopAudioStream::default(), None)
                            };
                            Ok(GopBlock::with_audio(
                                frame_count as u16,
                                video_stream,
                                audio_stream,
                                width,
                                height,
                                0xFF,
                            )
                            .with_time_audio(time_audio)
                            .with_opus_packets(opus_packets))
                        })();
                        if result_tx.send((gop_idx, block)).is_err() {
                            break;
                        }
                    }
                })
            })
            .collect();

        let pb = (total_frames > 1).then(|| {
            let bar = indicatif::ProgressBar::new(total_frames as u64);
            bar.set_style(
                ProgressStyle::default_bar()
                    .template("[{elapsed_precise}] {bar:40.cyan/blue} {pos}/{len} frames ({eta})")
                    .unwrap()
                    .progress_chars("##-"),
            );
            bar
        });

        let mut enc = zmbc_core::ZmbzEncoder::new(width, height, pixel_format, compression);
        enc.set_zstd_level(zstd_level);
        enc.set_zlib_level(zlib_level);
        Ok(Self {
            writer,
            footer,
            total_frames,
            gop_bounds,
            gop_palettes,
            enc,
            raw_gop: Vec::new(),
            keyframe_decompressed: 0,
            gop_audio: Vec::new(),
            next_frame: 0,
            job_tx: Some(job_tx),
            result_rx,
            workers,
            done: std::collections::BTreeMap::new(),
            next_write: 0,
            raw_size: 0,
            gop_total_bytes: 0,
            encode_start: Instant::now(),
            pb,
        })
    }

    /// Delta-encode the next frame (native pixel format) into the current
    /// output GOP, with its audio slice; hands the GOP to the pool once it
    /// is complete.
    fn push_frame(&mut self, frame: &[u8], audio: Vec<u8>) -> Result<(), String> {
        let gop = self
            .gop_bounds
            .partition_point(|&(_, end)| end <= self.next_frame);
        let Some(&(start, end)) = self.gop_bounds.get(gop) else {
            return Err(format!(
                "re-encode received more than the {} frames it was laid out for",
                self.total_frames
            ));
        };
        self.enc
            .push_gop_frame(&mut self.raw_gop, frame, self.gop_palettes[gop].as_ref())
            .map_err(|e| format!("GOP {gop}: encode frame {}: {e}", self.next_frame))?;
        if self.next_frame == start {
            self.keyframe_decompressed = self.raw_gop.len() as u32;
        }
        self.gop_audio.push(audio);
        self.raw_size += frame.len();
        self.next_frame += 1;
        if let Some(bar) = &self.pb {
            bar.set_position(self.next_frame as u64);
        }
        if self.next_frame == end {
            let job = (
                gop,
                std::mem::take(&mut self.raw_gop),
                self.keyframe_decompressed,
                std::mem::take(&mut self.gop_audio),
                start,
            );
            self.job_tx
                .as_ref()
                .expect("job channel open until finish")
                .send(job)
                .map_err(|_| "GOP worker thread panicked".to_string())?;
            while let Ok((idx, block)) = self.result_rx.try_recv() {
                self.done.insert(idx, block?);
            }
            self.write_ready()?;
        }
        Ok(())
    }

    /// Write every encoded block whose predecessors are all on disk.
    fn write_ready(&mut self) -> Result<(), String> {
        while let Some(block) = self.done.remove(&self.next_write) {
            let chunk_idx = self.next_write;
            self.footer
                .record_gop_block(&block)
                .map_err(|e| format!("GOP {chunk_idx}: footer record: {e}"))?;
            // wrap GOP in a GOP\0 chunk.
            let mut gop_bytes = Vec::new();
            block
                .write(&mut gop_bytes)
                .map_err(|e| format!("serialize GOP {chunk_idx}: {e}"))?;
            write_chunk(&mut self.writer, b"GOP\0", &gop_bytes)
                .map_err(|e| format!("write GOP {chunk_idx} chunk: {e}"))?;
            self.gop_total_bytes += block.video.gop_video_compressed as usize;
            self.next_write += 1;
        }
        Ok(())
    }

    /// Drain the pool, then reconcile the header and finalize the index.
    fn finish(mut self) -> Result<u64, String> {
        if self.next_frame != self.total_frames {
            return Err(format!(
                "re-encode received {} of the {} frames it was laid out for",
                self.next_frame, self.total_frames
            ));
        }
        drop(self.job_tx.take());
        while let Ok((idx, block)) = self.result_rx.recv() {
            self.done.insert(idx, block?);
            self.write_ready()?;
        }
        for w in std::mem::take(&mut self.workers) {
            let _ = w.join();
        }
        let gop_count = self.gop_bounds.len();
        if self.next_write != gop_count {
            return Err("GOP worker thread panicked".to_string());
        }
        let elapsed = self.encode_start.elapsed();
        if let Some(bar) = self.pb.take() {
            bar.finish_and_clear();
        }

        let total_frames = self.total_frames;
        let raw_size = self.raw_size;
        let packed_bytes = self.gop_total_bytes;
        let ratio = if raw_size > 0 {
            format!("{:.1}%", packed_bytes as f64 * 100.0 / raw_size as f64)
        } else {
            "N/A".to_string()
        };
        let mean_gop_bytes = packed_bytes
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
            &mut self.writer,
            &mut self.footer,
            total_frames as u32,
            false, // no per-GOP pixel format auto-detection in re-encode path
        )?;

        // The return value (compacted padding bytes) is 0 here: the layout
        // is known up front, so the reservation is always exact.
        self.footer
            .finalize(&mut self.writer)
            .map_err(|e| format!("footer finalize: {e}"))?;
        self.writer
            .flush()
            .map_err(|e| format!("flush output: {e}"))?;
        Ok(actual_count as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        derive_card_thumbnail_path, derive_report_path, derive_thumbgrid_path, output_is_directory,
        resolve_output_path, resolve_output_path_with_stem,
    };
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Unique per-test temp dir (tests run in parallel within the process).
    fn unique_dir(name: &str) -> std::path::PathBuf {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("zmbc_pack_{name}_{}_{n}", std::process::id()))
    }

    #[test]
    fn output_is_directory_detects_existing_dir_and_trailing_slash() {
        let dir = unique_dir("dir_detect");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(output_is_directory(dir.to_str().unwrap()));
        assert!(output_is_directory(&format!("{}/", dir.display())));
        // Non-existent path with a trailing separator is treated as a dir.
        assert!(output_is_directory("/nonexistent-zmbc-outdir/"));
        // Plain paths are not directories.
        assert!(!output_is_directory("out.zmbc"));
        assert!(!output_is_directory(dir.join("out.zmbc").to_str().unwrap()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_path_keeps_plain_file_unchanged() {
        assert_eq!(
            resolve_output_path("out.zmbc", &["a.avi".to_string()], None, None).unwrap(),
            "out.zmbc"
        );
    }

    #[test]
    fn resolve_output_path_trailing_slash_creates_dir_and_derives_stem() {
        let dir = unique_dir("trailing");
        let out = format!("{}/", dir.display());
        let resolved = resolve_output_path(&out, &["capture.avi".to_string()], None, None).unwrap();
        assert_eq!(Path::new(&resolved), dir.join("capture.zmbc"));
        assert!(dir.is_dir(), "directory should be auto-created");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_path_existing_dir_without_slash() {
        let dir = unique_dir("existing");
        std::fs::create_dir_all(&dir).unwrap();
        let resolved = resolve_output_path(
            dir.to_str().unwrap(),
            &["capture.mkv".to_string()],
            None,
            None,
        )
        .unwrap();
        assert_eq!(Path::new(&resolved), dir.join("capture.zmbc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_path_multi_input_uses_first_stem() {
        let dir = unique_dir("multi");
        std::fs::create_dir_all(&dir).unwrap();
        let resolved = resolve_output_path(
            dir.to_str().unwrap(),
            &["clip1.avi".to_string(), "clip2.avi".to_string()],
            None,
            None,
        )
        .unwrap();
        assert_eq!(Path::new(&resolved), dir.join("clip1.zmbc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_path_uses_from_zmbc_and_input_stems() {
        let dir = unique_dir("zmbc");
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        assert_eq!(
            Path::new(&resolve_output_path(d, &[], Some("in.zmbc"), None).unwrap()),
            dir.join("in.zmbc")
        );
        assert_eq!(
            Path::new(&resolve_output_path(d, &[], None, Some("flat.bin")).unwrap()),
            dir.join("flat.zmbc")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_path_directory_with_no_input_errors() {
        let dir = unique_dir("noinput");
        assert!(resolve_output_path(&format!("{}/", dir.display()), &[], None, None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn derive_report_path_swaps_extension() {
        // Folder output: report next to the derived .zmbc, per input.
        assert_eq!(
            derive_report_path("outdir/capture.zmbc"),
            "outdir/capture.html"
        );
        // Plain file output.
        assert_eq!(derive_report_path("capture.zmbc"), "capture.html");
        // Extension-less output gains .html.
        assert_eq!(derive_report_path("outdir/nodot"), "outdir/nodot.html");
    }

    #[test]
    fn derive_thumbgrid_path_and_card_path() {
        // grid naming: <stem>-thumbgrid.avif next to the .zmbc.
        assert_eq!(
            derive_thumbgrid_path("outdir/capture.zmbc"),
            "outdir/capture-thumbgrid.avif"
        );
        assert_eq!(
            derive_thumbgrid_path("capture.zmbc"),
            "capture-thumbgrid.avif"
        );
        // Farm-style card thumbnail: <stem>.thumb.avif next to the .zmbc.
        assert_eq!(
            derive_card_thumbnail_path("outdir/capture.zmbc"),
            "outdir/capture.thumb.avif"
        );
        assert_eq!(
            derive_card_thumbnail_path("capture.zmbc"),
            "capture.thumb.avif"
        );
    }

    // ── --no-concat mode ───────────────────────────────────────────────

    use super::{detect_sequences, run_encode_no_concat, split_sequence_name, unit_output_stem};
    use zmbc_core::{AudioCodec, CompressionType};

    /// --no-concat requires the --output to be a directory — a plain-file
    /// output cannot hold N per-input outputs.
    #[test]
    fn no_concat_requires_directory_output() {
        let err = run_encode_no_concat(
            &["a.avi".to_string()],
            None,
            "out.zmbc", // plain file → must error before any encode
            CompressionType::Zstd,
            false,
            true,
            0,
            false,
            false,
            false,
            19,
            6,
            AudioCodec::None,
            128,
            None,
            3,
            None, // thumbgrid_path: no thumbnails in these dispatch tests
            false,
            true,
            true,
            &[],
        )
        .unwrap_err();
        assert!(
            err.contains("--no-concat requires --output to be a directory"),
            "unexpected error: {err}"
        );
    }

    /// --no-concat with no --from-video inputs must error — a
    /// `--no-concat --from-zmbc x` / `--no-concat --input x` combo would
    /// otherwise reach the branch with an empty list and silently encode
    /// nothing.
    #[test]
    fn no_concat_without_from_video_inputs_errors() {
        let err = run_encode_no_concat(
            &[],
            None,
            "outdir/",
            CompressionType::Zstd,
            false,
            true,
            0,
            false,
            false,
            false,
            19,
            6,
            AudioCodec::None,
            128,
            None,
            3,
            None, // thumbgrid_path: no thumbnails in these dispatch tests
            false,
            true,
            true,
            &[],
        )
        .unwrap_err();
        assert!(
            err.contains("--no-concat requires --from-video inputs"),
            "unexpected error: {err}"
        );
    }

    /// --no-concat with an explicit --report PATH is rejected (one path
    /// cannot hold N reports); only bare --report is allowed.
    #[test]
    fn no_concat_rejects_explicit_report_path() {
        let dir = unique_dir("no_concat_report");
        let err = run_encode_no_concat(
            &["a.avi".to_string()],
            None,
            &format!("{}/", dir.display()),
            CompressionType::Zstd,
            false,
            true,
            0,
            false,
            false,
            false,
            19,
            6,
            AudioCodec::None,
            128,
            Some("out.html"), // explicit path → must error
            3,
            None, // thumbgrid_path: no thumbnails in these dispatch tests
            false,
            true,
            true,
            &[],
        )
        .unwrap_err();
        assert!(
            err.contains("explicit report path cannot hold N reports"),
            "unexpected error: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// --no-concat with an explicit --thumbgrid PATH is rejected (one path
    /// cannot hold N grids); only bare --thumbgrid is allowed.
    #[test]
    fn no_concat_rejects_explicit_thumbgrid_path() {
        let dir = unique_dir("no_concat_thumbgrid");
        let err = run_encode_no_concat(
            &["a.avi".to_string()],
            None,
            &format!("{}/", dir.display()),
            CompressionType::Zstd,
            false,
            true,
            0,
            false,
            false,
            false,
            19,
            6,
            AudioCodec::None,
            128,
            None,
            3,
            Some("out-thumbgrid.avif"), // explicit path → must error
            false,
            true,
            true,
            &[],
        )
        .unwrap_err();
        assert!(
            err.contains("explicit thumbgrid path cannot hold N grids"),
            "unexpected error: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Sequence auto-detection ────────────────────────────────────────

    #[test]
    fn split_sequence_name_matches_numeric_suffix() {
        assert_eq!(split_sequence_name("astral_003.avi"), Some(("astral", 3)));
        assert_eq!(split_sequence_name("no_001.avi"), Some(("no", 1)));
        // Non-numeric suffix, no suffix, or odd names → None.
        assert_eq!(split_sequence_name("andropolis.avi"), None);
        assert_eq!(split_sequence_name("13:37.avi"), None);
        assert_eq!(split_sequence_name("test_demo.avi"), None);
        assert_eq!(split_sequence_name("the-wild-bunch.avi"), None);
        assert_eq!(split_sequence_name("_001.avi"), None);
    }

    #[test]
    fn detect_sequences_groups_shared_prefix_and_sorts_numerically() {
        let groups = detect_sequences(&[
            "astral_006.avi".to_string(),
            "astral_001.avi".to_string(),
            "andropolis.avi".to_string(),
            "astral_004.avi".to_string(),
            "13:37.avi".to_string(),
        ]);
        // Two units: the astral sequence (numerically sorted) and two solos.
        assert_eq!(groups.len(), 3);
        assert_eq!(
            groups[0],
            ["astral_001.avi", "astral_004.avi", "astral_006.avi"]
        );
        assert_eq!(groups[1], ["andropolis.avi"]);
        assert_eq!(groups[2], ["13:37.avi"]);
    }

    #[test]
    fn detect_sequences_keeps_input_order_for_solos() {
        let groups = detect_sequences(&[
            "b.avi".to_string(),
            "a.avi".to_string(),
            "no_003.avi".to_string(),
            "no_002.avi".to_string(),
        ]);
        assert_eq!(groups[0], ["b.avi"]);
        assert_eq!(groups[1], ["a.avi"]);
        // The no_002/no_003 pair sorted numerically.
        assert_eq!(groups[2], ["no_002.avi", "no_003.avi"]);
    }

    /// Same `prefix_NNN` stem in DIFFERENT directories must NOT merge
    /// into one concat unit — a glob across folders (`./**/astral_*.avi`)
    /// would otherwise concatenate unrelated captures.
    #[test]
    fn detect_sequences_scopes_groups_to_the_same_directory() {
        let groups = detect_sequences(&[
            "dir1/astral_001.avi".to_string(),
            "dir2/astral_002.avi".to_string(),
            "dir1/astral_003.avi".to_string(),
        ]);
        // Three independent units: dir1's astral pair + dir2's lone file.
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0], ["dir1/astral_001.avi", "dir1/astral_003.avi"]);
        assert_eq!(groups[1], ["dir2/astral_002.avi"]);
    }

    #[test]
    fn unit_output_stem_uses_prefix_for_sequences_and_stem_for_solos() {
        assert_eq!(
            unit_output_stem(&["astral_001.avi".to_string(), "astral_004.avi".to_string()]),
            "astral"
        );
        assert_eq!(
            unit_output_stem(&["andropolis.avi".to_string()]),
            "andropolis"
        );
        assert_eq!(unit_output_stem(&["no_003.avi".to_string()]), "no_003");
    }

    #[test]
    fn resolve_output_path_with_stem_derives_prefixed_name() {
        let dir = unique_dir("stem");
        let resolved =
            resolve_output_path_with_stem(&format!("{}/", dir.display()), "astral").unwrap();
        assert_eq!(Path::new(&resolved), dir.join("astral.zmbc"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ── pal8 palettes across a `--from-zmbc` re-encode ──────────────────────
//
// A pal8 palette belongs to a GOP, not to a file: it is emitted in the GOP's
// opening keyframe and every delta frame in that GOP decodes against it. The
// re-encode path re-chunks frames onto its own keyframe interval, which need
// not line up with the source's GOPs, so it has to carry palette identity
// per frame and cut output GOPs at palette changes. It used to capture only
// the FIRST GOP's palette and quantize every later frame against it, which
// either failed outright ("RGBA pixel not found in 256-color palette") or
// silently remapped colours that happened to exist in both.
#[cfg(test)]
mod pal8_palette_tests {
    use super::*;
    use zmbc_core::{ContainerBlock, SeekableZmbcReader, ZmbzDecoder};

    /// A 768-byte palette whose entry `i` is `(i, base, 255 - i)` — `base`
    /// makes two palettes disjoint in their green channel, so a frame
    /// quantized against the wrong one cannot silently succeed.
    fn palette(base: u8) -> [u8; 768] {
        let mut p = [0u8; 768];
        for i in 0..256 {
            p[i * 3] = i as u8;
            p[i * 3 + 1] = base;
            p[i * 3 + 2] = 255 - i as u8;
        }
        p
    }

    fn map_for(runs: &[(usize, u8)]) -> Pal8PaletteMap {
        let mut m = Pal8PaletteMap::default();
        for &(count, base) in runs {
            let p = palette(base);
            for _ in 0..count {
                m.push_frame(&p);
            }
        }
        m
    }

    #[test]
    fn bounds_match_plain_interval_chunking_when_one_palette() {
        // The overwhelmingly common case must be bit-identical to the old
        // `frames.chunks(interval)` layout.
        let one = map_for(&[(10, 7)]);
        assert_eq!(one.distinct(), 1);
        assert_eq!(
            pal8_aware_gop_bounds(10, 4, &one, &[]),
            vec![(0, 4), (4, 8), (8, 10)]
        );
        // And with no palettes at all (any non-pal8 target).
        let none = Pal8PaletteMap::default();
        assert!(none.is_empty());
        assert_eq!(
            pal8_aware_gop_bounds(10, 4, &none, &[]),
            vec![(0, 4), (4, 8), (8, 10)]
        );
    }

    #[test]
    fn bounds_cut_at_a_palette_change_mid_interval() {
        // Palette changes at frame 5, interval 4: the second GOP must be cut
        // short at 5 rather than running 4..8 across the change.
        let m = map_for(&[(5, 1), (5, 2)]);
        assert_eq!(
            pal8_aware_gop_bounds(10, 4, &m, &[]),
            vec![(0, 4), (4, 5), (5, 9), (9, 10)]
        );
        // Every resulting GOP is palette-uniform.
        for (s, e) in pal8_aware_gop_bounds(10, 4, &m, &[]) {
            for f in s..e {
                assert!(
                    !m.splits_between(s, f),
                    "GOP [{s},{e}) straddles a palette change at {f}"
                );
            }
        }
    }

    #[test]
    fn bounds_cut_at_forced_keyframes_mid_interval() {
        // Hybrid layout: interval 8 with forced keyframes at 5 cuts a
        // shorter GOP (0..5); the interval then restarts from 5, so the
        // next interval cut lands at 13 (coinciding with the other forced
        // keyframe) and the layout is otherwise untouched.
        let none = Pal8PaletteMap::default();
        assert_eq!(
            pal8_aware_gop_bounds(20, 8, &none, &[5, 13]),
            vec![(0, 5), (5, 13), (13, 20)]
        );
        // Denser-than-interval forced placements DO add GOPs: forcing 2
        // and 7 inside an interval-8 grid yields 4 GOPs (2 extra keyframes
        // paid) — the interval restarts from 7, so the next natural cut is
        // at 15.
        assert_eq!(
            pal8_aware_gop_bounds(20, 8, &none, &[2, 7]),
            vec![(0, 2), (2, 7), (7, 15), (15, 20)]
        );
        // Forced keyframes at natural interval boundaries are no-ops.
        assert_eq!(
            pal8_aware_gop_bounds(20, 8, &none, &[8, 16]),
            vec![(0, 8), (8, 16), (16, 20)]
        );
    }

    #[test]
    fn forced_keyframes_realign_the_interval_grid_without_adding_gops() {
        // The interval restarts after EVERY cut, so a forced keyframe
        // sparser than the interval does not add a GOP — it displaces the
        // next natural cut (715 forces 970 where 765 used to be). Net: the
        // SAME 12 keyframes, re-aligned to the scene/loop boundaries
        // (715/1430/2145), i.e. the alignment is free on a keyframe-\n        // dominated capture. Denser-than-interval placements DO add GOPs
        // (and pay their keyframe cost) — that is the paid variant.
        let none = Pal8PaletteMap::default();
        let b = pal8_aware_gop_bounds(2860, 255, &none, &[715, 1430, 2145]);
        assert_eq!(
            b,
            vec![
                (0, 255),
                (255, 510),
                (510, 715),
                (715, 970),
                (970, 1225),
                (1225, 1430),
                (1430, 1685),
                (1685, 1940),
                (1940, 2145),
                (2145, 2400),
                (2400, 2655),
                (2655, 2860),
            ]
        );
    }

    #[test]
    fn normalize_forced_keyframes_sorts_dedupes_and_drops_oob() {
        assert_eq!(normalize_forced_keyframes(&[5, 5, 13, 99], 20), vec![5, 13]);
        assert_eq!(normalize_forced_keyframes(&[13, 5], 20), vec![5, 13]);
        assert_eq!(
            normalize_forced_keyframes(&[20, 21], 20),
            Vec::<usize>::new()
        );
        assert_eq!(normalize_forced_keyframes(&[0], 20), Vec::<usize>::new());
        assert_eq!(normalize_forced_keyframes(&[], 20), Vec::<usize>::new());
    }

    #[test]
    fn palettes_are_interned_so_an_alternating_source_stays_cheap() {
        let m = map_for(&[(2, 1), (2, 2), (2, 1)]);
        assert_eq!(
            m.distinct(),
            2,
            "identical palettes must share a table slot"
        );
        assert!(m.splits_between(1, 2));
        assert!(m.splits_between(3, 4));
        assert!(!m.splits_between(0, 1));
        // Frame 4 must resolve back to the FIRST palette, not the second.
        assert_eq!(m.for_frame(4), Some(&palette(1)));
    }

    /// Frames of solid colour whose palette index is `idx`, rendered as the
    /// RGBA that palette `base` maps that index to.
    fn solid_frames(base: u8, indices: &[u8], w: usize, h: usize) -> Vec<Vec<u8>> {
        let p = palette(base);
        indices
            .iter()
            .map(|&idx| {
                let i = idx as usize * 3;
                [p[i], p[i + 1], p[i + 2], 255].repeat(w * h)
            })
            .collect()
    }

    /// Build a pal8 `.zmbc` whose GOPs carry *different* palettes, then
    /// re-encode it through the real `--from-zmbc` path on a keyframe
    /// interval deliberately misaligned with the source's GOPs, and require
    /// every frame to survive byte-exact.
    ///
    /// This is the case that used to be broken: with 2 source GOPs and one
    /// captured palette, the second GOP's pixels were quantized against the
    /// first GOP's palette.
    #[test]
    fn reencode_preserves_a_palette_change_between_gops() {
        let (w, h) = (16usize, 16usize);
        // Source: 4 frames on palette 1, then 4 on palette 2.
        let a_rgba = solid_frames(1, &[10, 20, 30, 40], w, h);
        let b_rgba = solid_frames(2, &[50, 60, 70, 80], w, h);

        let pal_a = palette(1);
        let pal_b = palette(2);
        let mut raw: Vec<Vec<u8>> = Vec::new();
        let mut palettes = Pal8PaletteMap::default();
        for f in &a_rgba {
            raw.push(quantize_rgba_to_pal8(f, &pal_a).expect("quantize A"));
            palettes.push_frame(&pal_a);
        }
        for f in &b_rgba {
            raw.push(quantize_rgba_to_pal8(f, &pal_b).expect("quantize B"));
            palettes.push_frame(&pal_b);
        }
        assert_eq!(palettes.distinct(), 2);

        let dir = std::env::temp_dir().join(format!("zmbc_pal8_reenc_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let src = dir.join("src.zmbc");
        let dst = dir.join("out.zmbc");
        let fr = Framerate { num: 30, den: 1 };

        // Source GOPs of 4 frames each, aligned with the palette runs.
        write_zmbc_reencode(
            src.to_str().unwrap(),
            &raw,
            w as u16,
            h as u16,
            fr,
            PixelFormat::Pal8,
            CompressionType::Zstd,
            AudioCodec::None,
            &[],
            true,
            4,
            &[],
            0,
            0,
            &palettes,
            3,
            6,
            false,
            128_000,
        )
        .expect("write multi-palette source");

        // Sanity: the source itself round-trips, so a later failure is the
        // re-encode's and not this fixture's.
        let src_frames = decode_rgba(&src);
        assert_eq!(src_frames.len(), 8);
        for (i, expect) in a_rgba.iter().chain(b_rgba.iter()).enumerate() {
            // Compare via a boolean: these frames are 1 KiB each and the
            // first pixel already identifies which palette was applied.
            assert!(
                src_frames[i] == *expect,
                "source frame {i} is already wrong: first pixel {:?}, expected {:?}",
                &src_frames[i][..4],
                &expect[..4]
            );
        }

        // Re-encode with interval 3 — deliberately NOT a divisor of the
        // source's 4-frame GOPs, so an output GOP would span the palette
        // change unless the writer cuts at it.
        run_encode_from_zmbc(
            src.to_str().unwrap(),
            dst.to_str().unwrap(),
            CompressionType::Zstd,
            true,
            3,
            &[],
            AudioCodec::None,
            128_000,
            3,
            6,
            false,
            None,
        )
        .expect("re-encode multi-palette .zmbc");

        let out_frames = decode_rgba(&dst);
        assert_eq!(out_frames.len(), 8, "frame count changed across re-encode");
        for (i, expect) in a_rgba.iter().chain(b_rgba.iter()).enumerate() {
            assert!(
                out_frames[i] == *expect,
                "re-encoded frame {i} lost its palette: first pixel {:?}, \
                 expected {:?} (frames 4..8 use the second palette; \
                 quantizing them against the first is the bug)",
                &out_frames[i][..4],
                &expect[..4]
            );
        }

        // The layout really did cut at the palette change: interval 3 over 8
        // frames would give 3 GOPs, the palette split at frame 4 gives 4.
        assert_eq!(gop_frame_counts(&dst), vec![3, 1, 3, 1]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn decode_rgba(path: &std::path::Path) -> Vec<Vec<u8>> {
        let f = File::open(path).expect("open .zmbc");
        let mut reader = SeekableZmbcReader::new(f).expect("parse header");
        let header = reader.header().clone();
        let mut dec =
            ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);
        let mut out = Vec::new();
        while let Some(block) = reader.next_frame().expect("next_frame") {
            let ContainerBlock::Gop(g) = &block;
            let frames = dec
                .decode_gop_atomic(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed,
                    g.video.keyframe_decompressed,
                    (g.frame_count as u32).saturating_sub(1),
                )
                .expect("decode GOP");
            out.extend(frames.into_iter().map(|f| f.pixels));
        }
        out
    }

    fn gop_frame_counts(path: &std::path::Path) -> Vec<usize> {
        let f = File::open(path).expect("open .zmbc");
        let mut reader = SeekableZmbcReader::new(f).expect("parse header");
        let mut counts = Vec::new();
        while let Some(block) = reader.next_frame().expect("next_frame") {
            let ContainerBlock::Gop(g) = &block;
            counts.push(g.frame_count as usize);
        }
        counts
    }
}

// ── §6.35 re-encode decode (--from-zmbc) ────────────────────────────────
#[cfg(test)]
mod opus_reencode_tests {
    use super::decode_opus_gop_frames;
    use zmbc_core::{Framerate, GopOpusPackets, OPUS_PACKET_SAMPLES_48K};

    /// Encode a continuous ramp as fixed 20 ms packets, the way
    /// `encode_gop_opus_raw` does. The ramp makes each sample's origin
    /// identifiable, so a misaligned slice is visible rather than merely
    /// plausible.
    fn encode_ramp(total_samples: usize, channels: u8) -> (Vec<u8>, GopOpusPackets) {
        let ch = match channels {
            1 => opus::Channels::Mono,
            _ => opus::Channels::Stereo,
        };
        let mut enc = opus::Encoder::new(48_000, ch, opus::Application::Audio).expect("enc");
        let pre_skip = enc.get_lookahead().expect("lookahead").max(0) as u16;
        let chan = channels as usize;
        let mut pcm = vec![0i16; total_samples * chan];
        for n in 0..total_samples {
            // A slow ramp: sample value tracks absolute position.
            let v = ((n % 8000) as i16) - 4000;
            for c in 0..chan {
                pcm[n * chan + c] = v;
            }
        }
        let n_packets = GopOpusPackets::packets_for_span(total_samples, pre_skip);
        let mut payload = Vec::new();
        let mut lens = Vec::with_capacity(n_packets);
        let mut frame_in = vec![0i16; OPUS_PACKET_SAMPLES_48K * chan];
        let mut out = vec![0u8; 4000];
        for p in 0..n_packets {
            // Clamped: the trailing flush packet(s) begin past the PCM.
            let start = (p * OPUS_PACKET_SAMPLES_48K * chan).min(pcm.len());
            let avail = (pcm.len() - start).min(OPUS_PACKET_SAMPLES_48K * chan);
            frame_in[..avail].copy_from_slice(&pcm[start..start + avail]);
            frame_in[avail..].fill(0);
            let n = enc.encode(&frame_in, &mut out).expect("encode");
            lens.push(n as u16);
            payload.extend_from_slice(&out[..n]);
        }
        (
            payload,
            GopOpusPackets {
                pre_skip,
                gop_audio_samples: total_samples as u32,
                packet_lens: lens,
            },
        )
    }

    /// Every video frame must get a slice, and each slice must be its exact R.8
    /// length — even though packets are 960 samples and frames are not.
    ///
    /// Regression for the N1 fallout: this path still carved per frame while
    /// advancing the read offset by each *packet's* decoded length, which was
    /// only correct while packets WERE frames. At 70.086 fps a frame is ~685
    /// samples against a 960-sample packet, so every frame read 275 samples too
    /// late and the error compounded; worse, zipping the per-frame counts against
    /// the per-packet counts truncated the output to the packet count, silently
    /// dropping the tail frames' audio entirely.
    #[test]
    fn per_frame_slices_follow_r8_not_packet_boundaries() {
        // 70.086 fps at 48 kHz ≈ 685 samples/frame — deliberately not a packet
        // multiple, and not a divisor of 960.
        let framerate = Framerate {
            num: 1_095_103,
            den: 15_625,
        };
        let channels = 2u8;
        let frame_count = 40u16;
        let span = |a: usize, b: usize| {
            zmbc_core::cumulative_samples(b, framerate, 48_000)
                - zmbc_core::cumulative_samples(a, framerate, 48_000)
        };
        let total = span(0, frame_count as usize);
        let (payload, table) = encode_ramp(total, channels);
        // The premise: packets and frames genuinely disagree in count.
        assert_ne!(
            table.packet_lens.len(),
            frame_count as usize,
            "test is only meaningful when packet count != frame count"
        );

        let frames = decode_opus_gop_frames(
            &payload,
            &table,
            channels,
            48_000,
            0,
            frame_count,
            framerate,
        )
        .expect("decode");

        assert_eq!(
            frames.len(),
            frame_count as usize,
            "every video frame must get a slice"
        );
        for (f, slice) in frames.iter().enumerate() {
            assert_eq!(
                slice.len(),
                span(f, f + 1) * channels as usize,
                "frame {f} slice must be its exact R.8 length"
            );
        }
        // Total audio equals the GOP's span: no gaps, no overlap.
        let got: usize = frames.iter().map(|f| f.len()).sum();
        assert_eq!(got, total * channels as usize);
    }

    /// The slices must be contiguous in *content*, not merely correctly sized —
    /// a uniform offset error would satisfy the length assertions above.
    ///
    /// Measured against the ideal tone rather than by sample-to-sample steps: a
    /// ramp is a sawtooth, and Opus rings hard around its discontinuity, so a
    /// step metric picks up codec overshoot instead of misalignment. A low
    /// continuous tone has no such edge.
    #[test]
    fn per_frame_slices_are_contiguous_in_the_decoded_stream() {
        const RATE: f64 = 48_000.0;
        const FREQ: f64 = 220.0;
        let framerate = Framerate {
            num: 1_095_103,
            den: 15_625,
        };
        let channels = 1u8;
        let frame_count = 30u16;
        let total = zmbc_core::cumulative_samples(frame_count as usize, framerate, 48_000);

        // Continuous tone across the whole GOP.
        let mut enc = opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Audio)
            .expect("enc");
        let pre_skip = enc.get_lookahead().expect("lookahead").max(0) as u16;
        let pcm: Vec<i16> = (0..total)
            .map(|n| ((2.0 * std::f64::consts::PI * FREQ * n as f64 / RATE).sin() * 12000.0) as i16)
            .collect();
        let n_packets = GopOpusPackets::packets_for_span(total, pre_skip);
        let mut payload = Vec::new();
        let mut lens = Vec::with_capacity(n_packets);
        let mut frame_in = vec![0i16; OPUS_PACKET_SAMPLES_48K];
        let mut out = vec![0u8; 4000];
        for p in 0..n_packets {
            // Clamped: the trailing flush packet(s) begin past the PCM.
            let start = (p * OPUS_PACKET_SAMPLES_48K).min(pcm.len());
            let avail = (pcm.len() - start).min(OPUS_PACKET_SAMPLES_48K);
            frame_in[..avail].copy_from_slice(&pcm[start..start + avail]);
            frame_in[avail..].fill(0);
            let n = enc.encode(&frame_in, &mut out).expect("encode");
            lens.push(n as u16);
            payload.extend_from_slice(&out[..n]);
        }
        let table = GopOpusPackets {
            pre_skip,
            gop_audio_samples: total as u32,
            packet_lens: lens,
        };

        let frames = decode_opus_gop_frames(
            &payload,
            &table,
            channels,
            48_000,
            0,
            frame_count,
            framerate,
        )
        .expect("decode");
        let flat: Vec<i16> = frames.iter().flatten().copied().collect();
        assert_eq!(flat.len(), total);

        // Error against the ideal tone, gain fitted out. A per-packet carve
        // misaligns each frame progressively, which wrecks this; a correct carve
        // leaves only Opus quantisation noise.
        let lo = 480usize; // skip encoder warm-up
        let ideal = |n: usize| (2.0 * std::f64::consts::PI * FREQ * n as f64 / RATE).sin();
        let (mut num, mut den) = (0f64, 0f64);
        for (i, &sample) in flat[lo..total].iter().enumerate() {
            let n = lo + i;
            num += ideal(n) * sample as f64;
            den += ideal(n) * ideal(n);
        }
        let scale = num / den;
        let (mut err, mut sig) = (0f64, 0f64);
        for (i, &sample) in flat[lo..total].iter().enumerate() {
            let n = lo + i;
            let want = scale * ideal(n);
            err += (sample as f64 - want).powi(2);
            sig += want * want;
        }
        let db = 10.0 * (err / sig).log10();
        assert!(
            db < -18.0,
            "reconstruction error {db:.1} dB — slices are not contiguous"
        );
    }
}
