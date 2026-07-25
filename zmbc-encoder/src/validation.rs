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

// ── `detect_zoom` ─────────────────────────────────────────────────────────
//
// Detect if the source dimensions are an integer-scaled (zoomed)
// version of a common DOS resolution, and return the native
// (base_w, base_h) to rescale back to.
//
// Returns `None` when the source is already at native resolution
// or doesn't match any known DOS resolution. Only detects scale
// factors ≥ 2 (1× is native).
//
// A source that EXACTLY matches a DOS resolution is native and
// returns `None` — even if a smaller DOS resolution also divides
// it evenly (e.g. 640×400 matches 320×200 at 2×, but 640×400 is
// itself a DOS resolution, so it stays native).
//
// Common DOS resolutions checked:
// 320×200, 320×240, 320×400, 360×240, 640×400, 640×480
//
// §6.16 audit-spec exact-match-first ordering (locked by the
// `detect_zoom_tests` module below — the cecea33 regression where
// 640×400 was mis-detected as 320×200@2× is fenced by
// `detect_zoom_640_400_is_native_not_2x_of_320_200`).
//
// When `force_zoom` is `true`, the exact-match-first loop is
// skipped entirely and only the integer-zoom scan runs. This allows
// opt-in downscaling of native DOS resolutions like 640×400 → 320×200
// for local-content workflows where the user knows the source is a
// 2× capture of a 320×200 signal.
pub(crate) fn detect_zoom(width: u16, height: u16, force_zoom: bool) -> Option<(u16, u16)> {
    const DOS_RES: [(u16, u16); 6] = [
        (320, 200),
        (320, 240),
        (320, 400),
        (360, 240),
        (640, 400),
        (640, 480),
    ];
    // When `force_zoom` is true, skip the exact-match-first
    // loop so native DOS resolutions (e.g., 640×400) can still be
    // integer-zoomed down to a smaller base (e.g., 320×200).
    if !force_zoom {
        // A source that exactly matches a DOS resolution is native —
        // no rescaling needed, even if a smaller DOS resolution also
        // divides it evenly.
        for &(bw, bh) in &DOS_RES {
            if width == bw && height == bh {
                return None;
            }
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

// ── `clip_to_block_aligned` ───────────────────────────────────────────────
//
// Floor-clip a (width, height) pair to the nearest multiple of the
// codec block size for that pixel format. Mirrors the existing
// width-side clipping in `zmbc-core/src/encode.rs` §3.2/R.6 — we
// extend it to height for legacy DOS transcode sources where
// `probe.height % bh != 0` (empirical failure case:
// `avi-repack/no_003.mkv` / `stuff_002.mkv` (640×511) with bh=4
// clips to 640×508, dropping 3 trailing rows).
//
// Floor semantics (lose pixels) rather than ceil (add black pad).
// Matches what DOSBox captures would do internally when capturing
// mode-X split-screen residue, avoids speculative content, and is
// the convention used for legacy capture workflows. A future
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
// coercion)":
//
// - Width / height — by default every input must probe to the same
//   dimensions. The 36-byte header stores a single width/height for
//   the whole `.zmbc`. Pass `--multi-res` to keep each input's native
//   resolution (header becomes the max dimensions, per-GOP
//   `gop_width`/`gop_height` carry each GOP's own dimensions). Pass
//   `--loose-concat` to re-encode subsequent inputs to the first input's
//   dimensions.
// - Framerate — exact rational match on (`Framerate.num`, `Framerate.den`).
//   `5012/100` and `50/1` are NOT equal under this check (they round to the
//   same `f64` but the header is `u32` × `u32`).
// - Pixel format — every input must probe the same [`PixelFormat`].
//   Format upgrade/downgrade across a concat batch would have to re-encode
//   some inputs, which is an explicit non-goal for the first cut.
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
    probes: &[VideoProbe],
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

// ── `clip_to_block_aligned` unit tests ────────────────────────────────────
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

// ── §6.16 `detect_zoom` regression-lock module ──────────────────────────
//
// Pins the "exact-match-first" ordering that cecea33 introduced to
// fix the regression where (640, 400) was detected as (320, 200) at
// 2× zoom and the encoder silently downscaled every XRGB8888
// xtal_004 frame to half its source resolution. Each test below
// would FAIL if the ordering were ever inverted back to
// "integer-zoom scan first, exact-match fallback".
//
// The 7 explicit cases match the audit spec + the (320, 240) and
// (360, 240) DOS_RES table-gap additions (REFACTOR.md Task #3
// follow-up, 2026-07-20). Each DOS_RES entry that is itself native
// (no zoom) returns None, plus one synthetic 2× multiplier that
// exercises the post-fix integer-zoom branch on the positive path
// (not just the exact-match negative path).
//
// Moved from `zmbc-encoder/src/main.rs ~line 2077` into this
// validation module during the REFACTOR.md Task #4 split
// (2026-07-20). The dedicated `mod tests` catch-all in main.rs:2154
// ALSO has bonus cases (`detect_zoom_two_pass_lookup`, 3× zoom,
// non-DOS resolution) — keeping both here is intentional symmetry
// with the §6.16 audit closure (REFACTOR.md Task #3 closeout).
#[cfg(test)]
mod detect_zoom_tests {
    use super::detect_zoom;

    /// 320×200 is itself a DOS native resolution (DOS_RES entry)
    /// — must NOT be zoom-detected. Locks the exact-match-first
    /// behavior on the most common DOS capture size.
    #[test]
    fn detect_zoom_320_200_is_native() {
        assert_eq!(detect_zoom(320, 200, false), None);
    }

    /// THE cecea33 regression: 640×400 is itself a DOS native
    /// resolution (DOS_RES entry). Pre-cecea33 this was detected as
    /// `Some((320, 200))` (an apparent 2× zoom of 320×200) and the
    /// encoder downscaled every XRGB8888 xtal_004 frame to 320×200.
    /// The exact-match-first ordering MUST short-circuit to None
    /// here — the canonical failure mode for the cecea33 fix.
    #[test]
    fn detect_zoom_640_400_is_native_not_2x_of_320_200() {
        assert_eq!(detect_zoom(640, 400, false), None);
    }

    /// 640×480 (VGA) is itself a DOS native resolution (DOS_RES
    /// entry). Exact-match-first MUST short-circuit to None.
    #[test]
    fn detect_zoom_640_480_is_native() {
        assert_eq!(detect_zoom(640, 480, false), None);
    }

    /// 320×400 is itself a DOS native resolution (DOS_RES entry).
    /// Exact-match-first MUST short-circuit to None. The aspect
    /// ratio (4:5) is non-standard — pins the height-side exact-
    /// match branch separately from the canonical 4:3 320×240.
    #[test]
    fn detect_zoom_320_400_is_native() {
        assert_eq!(detect_zoom(320, 400, false), None);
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
        assert_eq!(detect_zoom(1280, 800, false), Some((640, 400)));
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
        assert_eq!(detect_zoom(320, 240, false), None);
    }

    /// 360×240 is itself a DOS native resolution (DOS_RES entry) —
    /// the Atari-ST / Amiga low-resolution mode. Exact-match-first
    /// MUST short-circuit to None. Same limitation as
    /// `detect_zoom_320_240_is_native`: pins the exact-match-first
    /// branch only, not the DOS_RES table membership.
    #[test]
    fn detect_zoom_360_240_is_native() {
        assert_eq!(detect_zoom(360, 240, false), None);
    }

    /// `--force-integer-zoom` positive case. 640×400 is
    /// itself a DOS native resolution, but with `force_zoom=true`
    /// the exact-match-first loop is skipped and the integer-zoom
    /// scan detects it as a 2× zoom of 320×200.
    #[test]
    fn detect_zoom_640_400_forced_is_2x_of_320_200() {
        assert_eq!(
            detect_zoom(640, 400, true),
            Some((320, 200)),
            "force_zoom=true must bypass exact-match and detect 2× zoom"
        );
    }

    /// `--force-integer-zoom` on a non-zoomable resolution.
    /// 640×480 forced still returns None because no DOS resolution
    /// divides it evenly at ≥ 2× (320×240 = 2×, but that's also
    /// a DOS_RES entry — 640×480 / 320×240 = 2, so it IS
    /// detectable. Actually 640/320=2, 480/240=2, so this SHOULD
    /// work. Let's verify: 640×480 with force_zoom → should detect
    /// as 2× of 320×240.
    #[test]
    fn detect_zoom_640_480_forced_is_2x_of_320_240() {
        assert_eq!(
            detect_zoom(640, 480, true),
            Some((320, 240)),
            "force_zoom=true: 640×480 is 2× of 320×240"
        );
    }

    /// non-DOS resolution with force_zoom should still
    /// behave the same as without force_zoom — the flag only
    /// affects the exact-match-first loop, not the integer-zoom
    /// scan itself.
    #[test]
    fn detect_zoom_non_dos_resolution_unchanged_by_force_zoom() {
        // 800×600 is not a DOS_RES entry, so force_zoom has no effect.
        assert_eq!(
            detect_zoom(800, 600, false),
            None,
            "non-DOS resolution: not zoomable"
        );
        assert_eq!(
            detect_zoom(800, 600, true),
            None,
            "non-DOS resolution: force_zoom has no effect"
        );
        // 1280×1024 = 640×512 (not a DOS_RES) or 320×256 (not a DOS_RES)
        assert_eq!(
            detect_zoom(1280, 1024, false),
            None,
            "no candidate divides 1280×1024 evenly"
        );
        assert_eq!(
            detect_zoom(1280, 1024, true),
            None,
            "no candidate divides 1280×1024 evenly even with force_zoom"
        );
    }
}
