//! Validation + dimension helpers for the bin target.
//!
//! All helpers are `pub(crate)` so `streaming.rs`, `encode_one_gop.rs`,
//! and `pack.rs` can reach them via `crate::validation::*`. The
//! validation logic was previously inlined in
//! `zmbc-encoder/src/main.rs` and extracted here during the
//! REFACTOR.md Task #4 split (2026-07-20).
//!
//! Tests for each helper are colocated immediately below the function
//! they cover so future readers can jump straight from the helper to
//! its unit tests. The giant `mod tests` block at the bottom of
//! `main.rs` is intentionally NOT duplicated here — that block has
//! its own integration test scope that exercises everything through
//! `crate::*` at the main.rs level.
use std::io::Write;

use zmbc_core::PixelFormat;

use crate::ffmpeg::VideoProbe;

pub(crate) use zmbc_avi::zoom::{detect_zoom, gop_integer_zoom_factor, is_dos_resolution};
// ── `clip_to_block_aligned` ───────────────────────────────────────────────
//
// Floor-clip a (width, height) pair to the nearest multiple of the
// codec block size for that pixel format. Mirrors the existing
// width-side clipping in `zmbc-core/src/encode.rs` §3.2/R.6 — we
// extend it to height for dos transcode sources where
// `probe.height % bh != 0` (empirical failure case:
// `avi-repack/no_003.mkv` / `stuff_002.mkv` (640×511) with bh=4
// clips to 640×508, dropping 3 trailing rows).
//
// Floor semantics (lose pixels) rather than ceil (add black pad).
// Matches what DOSBox captures would do internally when capturing
// mode-X split-screen residue, avoids speculative content, and is
// the convention used for capture workflows. A future
// "preserve all source pixels, accept black padding" mode would
// invert the math here to a `+ bh - 1` rounding.
//
// Inputs that are already block-aligned pass through unchanged
// (`width - width % bw == width` when `width % bw == 0`).
pub(crate) fn clip_to_block_aligned(width: u16, height: u16, bw: u16, bh: u16) -> (u16, u16) {
    // Pin the precondition: `width % 0` would otherwise divide-by-zero
    // at the `is_multiple_of`-equivalent `% bw` check below, and the
    // `PixelFormat` enum is `non_exhaustive` — a future variant could
    // regress `zmbc_core::block_dims_for_bpp` to a (0, *). Don't pay
    // release-mode cost for this invariant.
    debug_assert!(bw > 0 && bh > 0, "block dims must be > 0; got {bw}x{bh}");
    (width - width % bw, height - height % bh)
}

// ── `validate_reencode_target` ────────────────────────────────────────────
//
// Defensive post-clip guard. The streaming `--from-video` path
// applies [`clip_to_block_aligned`] to the probed source dims BEFORE
// calling this function (mirrors the existing width-clip in
// `zmbc-core/src/encode.rs` §3.2/R.6, extended to height for non-DOS-res
// transcode sources like `avi-repack/no_003.mkv` / `stuff_002.mkv`
// (640×511 → 640×508)). By the time this function is called those
// clip adjustments have already been applied, so the check that
// follows is a belt-and-suspenders invariant — a future code path
// that bypasses the upstream clip would still get a clear error here
// instead of an encoder panic deep in the zlib/zstd decompressor.
// pal8 sources are unaffected (palettegen + paletteuse + luma sort +
// remap run end-to-end on every block-aligned dim).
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

// ── `validate_concat_inputs` ──────────────────────────────────────────────
//
// Reject `--from-video` batches whose inputs disagree on the wire-relevant
// header fields. Per ROADMAP §6.32 "Hard validation (fail fast, no silent
// coercion)". per-GOP variants — enabled by BOTH concat entry points
// (auto-detected `prefix_NNN` sequences and explicit `--concat`) — relaxes
// the three video-side checks below (resolution / pixel format / framerate)
// to a stderr warning, because heterogeneous values are representable inside
// ONE file. Audio stays strict in every mode: the container carries ONE
// audio stream for the whole file.
//
// - Width / height — in variants mode every input keeps its native
//   dimensions (header becomes the max, per-GOP `gop_width`/`gop_height`
//   carry each GOP's own); otherwise all inputs must probe to the same
//   dimensions, or pass `--loose-concat` to re-encode subsequent inputs to
//   the first input's dimensions.
// - Framerate — in variants mode mismatched rates are tolerated (each GOP
//   keeps its own frame cadence; the header states the first input's rate).
//   Otherwise an exact rational match on (`Framerate.num`, `Framerate.den`)
//   is required: `5012/100` and `50/1` are NOT equal under this check (they
//   round to the same `f64` but the header is `u32` × `u32`).
// - Pixel format — in variants mode each GOP keeps its native
//   [`PixelFormat`] (FLAG_PER_GOP_PIXEL_FORMAT + per-GOP `gop_pixel_format`
//   byte); otherwise every input must probe the same format.
// - Audio presence — every input has audio, or none do (a mixed batch is
//   rejected, the user can either add the missing track or `--no-audio`
//   to strip across the whole batch).
// - Audio codec / sample rate / channels — when both inputs have audio,
//   every probed field must match. Resampling or transcoding to a common
//   codec is an explicit non-goal for the first cut.
//
// Empty and single-element slices pass trivially (a 1-input concat is
// byte-identical to the existing single-file path; 0-input is unreachable
// from `run_encode_from_video`'s call site but accepted as a no-op so
// this helper is total).
pub(crate) fn validate_concat_inputs(
    probes: &[VideoProbe],
    input_paths: &[String],
    loose_concat: bool,
    multi_res: bool,
    per_gop_variants: bool,
) -> Result<(), String> {
    validate_concat_inputs_with_writer(
        probes,
        input_paths,
        loose_concat,
        multi_res,
        per_gop_variants,
        &mut std::io::stderr(),
    )
}

pub(crate) fn validate_concat_inputs_with_writer<W: Write>(
    probes: &[VideoProbe],
    input_paths: &[String],
    loose_concat: bool,
    multi_res: bool,
    per_gop_variants: bool,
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
        // per-GOP variants: resolution, pixel format, and framerate
        // mismatches are all representable inside a single file — per-GOP
        // `gop_width`/`gop_height` (--multi-res), the per-GOP
        // `gop_pixel_format` byte (FLAG_PER_GOP_PIXEL_FORMAT), and
        // per-GOP frame cadence (the header states the first input's rate;
        // removed the old ffmpeg `-r` coercion). Both concat entry
        // points (auto sequences AND explicit `--concat`) therefore relax
        // those three to a single stderr warning instead of hard-rejecting.
        // Audio stays strict in all modes: the container carries ONE audio
        // stream (sample rate / channels / codec) for the whole file, so
        // audio specs must still match across all inputs.
        let mut relaxed: Vec<&str> = Vec::new();
        if !multi_res && (p.width != first.width || p.height != first.height) {
            if per_gop_variants {
                relaxed.push("resolution");
            } else {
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
        }
        if p.pixel_format != first.pixel_format {
            if per_gop_variants {
                relaxed.push("pixel_format");
            } else {
                return Err(format!(
                    "--from-video concat: input {} ({}) has pixel format {:?}, \
                     but input 1 ({}) is {:?}; pixel format must match across all inputs \
                     (only reachable with per_gop_variants=false — concat modes relax this via )",
                    idx + 1,
                    path,
                    p.pixel_format,
                    first_path,
                    first.pixel_format,
                ));
            }
        }
        if p.framerate.num != first.framerate.num || p.framerate.den != first.framerate.den {
            if per_gop_variants {
                relaxed.push("framerate");
            } else {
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
        }
        if per_gop_variants && !relaxed.is_empty() {
            writeln!(
                warn,
                "[zmbc-encoder] per-GOP variants: input {} ({}) differs from input 1 ({}): \
                 {} — each GOP keeps its own resolution + pixel format; mismatched framerates \
                 keep each GOP's own cadence (header states input 1's rate)",
                idx + 1,
                path,
                first_path,
                relaxed.join(", "),
            )
            .map_err(|e| format!("write per-GOP variants warning: {e}"))?;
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

// ── `clip_to_block_aligned` unit tests ────────────────────────────────────
//
// Locks the floor-clip semantics + the `width % bw == 0` pass-through
// so a future refactor that swaps floor for ceil (lossless but
// speculative black padding) can't silently regress the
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

// ── `validate_concat_inputs` unit tests (§6.32) ───────────────────────────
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
    use zmbc_core::Framerate;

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
            frame_count: None,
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
            validate_concat_inputs(&[], &[], false, false, false).is_ok(),
            "empty slice is a no-op"
        );
    }

    #[test]
    fn single_element_passes() {
        let probe = default_probe();
        assert!(
            validate_concat_inputs(&[probe], &[path("only.avi")], false, false, false).is_ok(),
            "single-element slice is byte-identical to the single-file path"
        );
    }

    #[test]
    fn two_identical_probes_pass() {
        let probe = default_probe();
        let probes = vec![probe.clone(), probe];
        let paths = vec![path("a.avi"), path("b.avi")];
        assert!(validate_concat_inputs(&probes, &paths, false, false, false).is_ok());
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
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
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
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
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
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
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
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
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
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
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
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(err.contains("codec"), "err: {err}");
    }

    #[test]
    fn width_mismatch_rejects() {
        let a = default_probe();
        let mut b = default_probe();
        b.width = 768; // default_probe has width=384
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("384") && err.contains("768"),
            "err names both widths so the user can spot the diff: {err}"
        );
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
        let err = validate_concat_inputs(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("272") && err.contains("480"),
            "err names both heights: {err}"
        );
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
        let err = validate_concat_inputs(&[probe], &[path("a"), path("b")], false, false, false)
            .unwrap_err();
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
        b.width = 768;
        b.height = 544;
        let mut buf = Vec::new();
        let result = validate_concat_inputs_with_writer(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            true,
            false,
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

    /// per-GOP variants: a pixel-format mismatch that would hard-reject
    /// in strict mode must pass with a stderr warning naming the relaxed
    /// field (each GOP carries its own `gop_pixel_format` byte under
    /// FLAG_PER_GOP_PIXEL_FORMAT).
    #[test]
    fn per_gop_variants_pixel_format_mismatch_passes_and_warns() {
        let a = default_probe();
        let mut b = default_probe();
        b.pixel_format = PixelFormat::Rgb555;
        let mut buf = Vec::new();
        let result = validate_concat_inputs_with_writer(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            true,
            &mut buf,
        );
        assert!(
            result.is_ok(),
            "variants mode must accept a pixel-format mismatch"
        );
        let warning = String::from_utf8(buf).expect("warning is valid UTF-8");
        assert!(
            warning.contains("pixel_format"),
            "warning must name the relaxed field: {warning}"
        );
    }

    /// per-GOP variants: framerate mismatch passes (coerced to the
    /// first input's rate via ffmpeg `-r`), with a warning — unlike strict
    /// mode which hard-rejects on the exact rational.
    #[test]
    fn per_gop_variants_framerate_mismatch_passes_and_warns() {
        let a = default_probe();
        let mut b = default_probe();
        b.framerate = Framerate {
            num: 6000,
            den: 100,
        };
        let mut buf = Vec::new();
        let result = validate_concat_inputs_with_writer(
            &[a, b],
            &[path("a.avi"), path("b.avi")],
            false,
            false,
            true,
            &mut buf,
        );
        assert!(
            result.is_ok(),
            "variants mode must accept a framerate mismatch"
        );
        let warning = String::from_utf8(buf).expect("warning is valid UTF-8");
        assert!(
            warning.contains("framerate"),
            "warning must name the relaxed field: {warning}"
        );
    }

    /// per-GOP variants: audio specs stay strict even in variants mode
    /// — the container carries ONE audio stream for the whole file, so a
    /// sample-rate mismatch must still hard-reject.
    #[test]
    fn per_gop_variants_audio_mismatch_still_rejects() {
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
        let err =
            validate_concat_inputs(&[a, b], &[path("a.avi"), path("b.avi")], false, false, true)
                .unwrap_err();
        assert!(err.contains("sample rate"), "err: {err}");
    }
}
