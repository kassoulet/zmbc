#![allow(clippy::doc_lazy_continuation)]
//! Streaming encoder for `zmbc-encoder encode --from-video`.
//!
//! This is the **only** `--from-video` encoding path — see streaming-only encode-path consolidation
//! (the prior non-streaming in-memory path was deleted at the same time
//! as the `--streaming` CLI flag). The frame-at-a-time pipeline keeps
//! peak RSS bounded to one GOP's worth of data instead of the entire
//! video:
//!
//! 1. **Probe + palette + multi-input validation** (one-shot, small).
//! `ffprobe_video`, `detect_zoom`, `extract_pal8_palette_raw` (when
//! source is pal8), `validate_reencode_target`, and
//! `validate_concat_inputs` (when `--from-video a b c` is set). These
//! all run upfront, but the data they hold is bounded by
//! source-metadata size, not video size. validate_concat_inputs probes
//! N inputs upfront so the streamed encode loop below can assume
//! uniform width/height/framerate/pixel_format/audio-codec across the
//! whole batch — a mismatch would have been a hard error here already.
//!
//! 2. **Audio** (one-shot, small). `extract_per_frame_flac` produces
//! one FLAC slice per video frame; total size is bounded by
//! `frames × small_constant` (FLAC for a 44.1 kHz stereo 16-bit
//! video frame is typically < 1 KiB). For a 30-min 60 fps capture
//! that's ~1 GiB — still bounded, and orthogonal to the
//! pixel-frame memory bomb (a future PR can stream audio too).
//!
//! 3. **Video ffmpeg pipe** (the streaming hot path). `ffmpeg` is
//! spawned with `Stdio::piped()` for stdout. A reader thread pulls
//! rawvideo frames off the pipe one at a time, applies the pal8
//! index-remap (if any), and sends each frame over a
//! `mpsc::sync_channel(1)` to the main thread. `sync_channel(1)`
//! gives natural per-frame backpressure: ffmpeg's pipe buffer
//! (~64 KiB on Linux) fills if the main thread is slow, then
//! ffmpeg's stdout write blocks, then ffmpeg stalls. The system
//! self-throttles to whatever rate the main thread can keep up with.
//!
//! **§native:** ZMBV+PCM AVI inputs skip ffmpeg entirely. `probe_native`
//! (first-keyframe decode via `zmbv-decoder`) replaces `ffprobe_video`,
//! a native reader thread (same `sync_channel(1)` contract) replaces the
//! pipe + `stream_read_frames`, the AVI's own `01wb` PCM chunks feed the
//! same `flac_slices_from_pcm` audio pipeline, and pal8 uses the stream's
//! own palette. See `crate::native_avi`.
//!
//! 4. **Pipeline-parallel per-GOP encode + write.** When GOP(N) fills
//! up, the frame buffer is handed to a background worker thread that
//! calls [`crate::encode_one_gop`]. While the worker encodes GOP(N),
//! the main thread accumulates GOP(N+1) from the pipe. When GOP(N+1)
//! is full, the main thread receives GOP(N)'s encoded [`GopBlock`]
//! from the worker, passes it to [`FooterIndexTracker`], writes it
//! to the output file, then hands GOP(N+1) to the worker and begins
//! accumulating GOP(N+2). This overlaps CPU work (ZMBV encode) with
//! I/O (ffmpeg pipe reads), giving wall-clock speedup on CPU-bound
//! encodes. Peak RSS grows by ~2 GOPs' worth of frames instead of 1.
//!
//! ## Memory bound
//!
//! Peak RSS is bounded by **roughly two GOPs' worth of data** (the
//! GOP being accumulated + the GOP being encoded in the worker):
//! - `K × W × H × bppb` raw pixel frames (cleared per GOP)
//! - `K × sample_rate / fps × 2 × channels` audio bytes (~1 GiB worst case
//! at 30-min 60 fps; same as the reference path's audio budget — orthogonal)
//! - the in-flight `GopBlock` (≤ framebuffer × 4 + GOP-audio × 1, see
//! `docs/FORMAT.md` §Parser Safety)
//!
//! At the reference default GOP interval (`round(10 × fps)` = 600 frames
//! at 60 fps) and a worst-case 1280×720 RGBA source, that's ~2.1 GiB
//! per GOP. Down from ~30 GiB for the whole-video reference path — a
//! 14× reduction. Smaller GOP intervals or smaller frames give tighter
//! bounds.
//!
//! ## Wire-format compatibility
//!
//! The streaming path produces a byte-identical `.zmbc` to the reference
//! path (both call the same [`crate::encode_one_gop`] helper per GOP
//! and the same `FooterIndexTracker` to finalise the index). A diff
//! between the two paths would surface in the per-GOP-block CRC
//! (the same `encode_one_gop` helper per GOP and the same `FooterIndexTracker`).
//!
//! ## CLI surface
//!
//! This module is wired in by the dispatcher in `main.rs`'s
//! `run_encode_dispatch`. With streaming-only encode-path consolidation the `--streaming` CLI flag
//! is gone — `encode --from-video` always uses this path. All other CLI
//! knobs (`--mode zlib`, `--no-audio`, `--force-pal8`,
//! `--keyframe-interval`, `--zstd-level`, `--audio-codec`, `--opus-bitrate`,
//! `--report`, `--no-footer-index`)
//! work identically.
//!
//! ## Errors
//!
//! Errors are surfaced as `Err(String)` matching the reference path's
//! convention. ffmpeg failures bubble up as
//! `"ffmpeg exited with non-zero status: …"` after the child is
//! `wait()`'d; pipe-read errors propagate as
//! `"ffmpeg stdout read: …"`.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use zmbc_core::chunk::write_chunk;
use zmbc_core::{
    cumulative_samples, AudioCodec, CompressionType, GopBlock, PixelFormat, HEADER_SIZE,
};

use crate::audio::{
    extract_per_frame_audio, extract_per_frame_audio_from_file, OpusGopTiming, OPUS_SAMPLE_RATE,
};
use crate::encode_one_gop::encode_one_gop;
use crate::ffmpeg::{
    detect_raw_frame_layout, extract_pal8_palette_raw, ffprobe_video,
    pixel_format_to_ffmpeg_pix_arg, probe_external_audio,
};
use crate::footer_tracker::{reconcile_written_frame_count, FooterIndexTracker};
use crate::pack::{effective_audio_sample_rate, keyframe_interval_frames, BatchProgress};
use crate::temp::TempDir;
use crate::validation::{
    detect_zoom, gop_integer_zoom_factor, is_dos_resolution, validate_concat_inputs,
    validate_reencode_target,
};

/// `--from-video` entry point.
///
/// After streaming-only encode-path consolidation (streaming-only `--from-video`), this is the
/// single entry point for any video→.zmbc pack operation. The CLIdispatcher's `from_video` arm calls here unconditionally (no
/// flag toggle).
///
/// See [module-level docs](self) for the design.
#[allow(clippy::too_many_arguments)]
/// §E.7: number of ZIDX entries to reserve for a streaming encode of the
/// given probes — the GOP layout is knowable in advance, so the
/// reservation is EXACT rather than the old one-entry-per-frame worst
/// case (which left a multi-KB gap and forced the finalize-time tail
/// compaction on every encode).
///
/// Each input contributes `ceil(frames_i / interval)` GOPs: GOPs seal at
/// every `interval` frames, plus the partial remainder at each input
/// boundary and the trailing GOP. `frames_i` is the probe's exact count
/// when the source reports one (native ZMBV chunk count, ffprobe
/// `nb_frames`), else the duration×fps estimate. When the count is only
/// an estimate, +1 GOP per input is reserved as a safety margin (a
/// sub-interval frame-count error can cross one GOP boundary); exact
/// counts reserve exactly, so the common path writes the ZIDX in place
/// with zero padding and no tail move.
fn reserved_zidx_entries(probes: &[crate::ffmpeg::VideoProbe], interval_frames: usize) -> u64 {
    let interval = (interval_frames.max(1)) as u64;
    probes
        .iter()
        .map(|p| {
            let exact = p.frame_count.unwrap_or(0);
            let estimated = if p.duration_secs > 0.0 && p.framerate.num > 0 {
                let hz = p.framerate.num as f64 / p.framerate.den.max(1) as f64;
                (p.duration_secs * hz).ceil() as u64
            } else {
                0
            };
            // Exact counts are authoritative (native ZMBV chunk count or
            // ffprobe -count_frames); the duration×fps estimate is only a
            // fallback when none is present. max() would let a duration
            // inflated by a longer audio stream override a correct,
            // smaller video frame count.
            let frames = if exact > 0 { exact } else { estimated.max(1) };
            // Exact counts reserve exactly; estimated counts get +1 GOP
            // of margin for sub-interval frame-count error.
            let gops = frames.div_ceil(interval);
            gops + u64::from(exact == 0)
        })
        .sum::<u64>()
        .max(1)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_encode_from_video(
    video_paths: &[String],
    external_audio: Option<&str>,
    output_path: &str,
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
    batch: Option<&BatchProgress>,
) -> Result<(), String> {
    let encode_start = Instant::now();
    // §FORCE_RGB888: --force-rgb888 forces the whole file to 24-bit RGB.
    // Disable the per-GOP PAL8 auto-detection so no low-colour GOP
    // is re-palettised behind the flag's back — the user asked for RGB888
    // end to end, and the compressed-size comparison is the point.
    let per_gop_pal8_detect = per_gop_pal8_detect && !force_rgb888;

    // ── 1. Probe all inputs upfront ─────────────────────────────────
    let mut probes: Vec<crate::ffmpeg::VideoProbe> = Vec::with_capacity(video_paths.len());
    // §native: ZMBV+PCM AVI inputs are probed (and later decoded) entirely
    // in-process via zmbc-avi + zmbv-decoder — no ffmpeg — while every other
    // input keeps the ffprobe path. `native_inputs[vi]` is `Some` only when
    // input vi is a native ZMBV AVI (see `crate::native_avi::probe_native`).
    let mut native_inputs: Vec<Option<crate::native_avi::NativeInput>> =
        Vec::with_capacity(video_paths.len());
    for video_path in video_paths {
        eprintln!("[zmbc-encoder] probing video: {video_path}");
        let native = crate::native_avi::probe_native(video_path)?;
        let probe = match &native {
            Some(n) => n.probe.clone(),
            None => ffprobe_video(video_path)?,
        };
        eprintln!(
            "[zmbc-encoder] detected: {}x{} pix_fmt={:?} framerate={}/{} audio={}{}{}",
            probe.width,
            probe.height,
            probe.pixel_format,
            probe.framerate.num,
            probe.framerate.den,
            probe.has_audio,
            if probe.has_audio {
                format!(
                    " ({} Hz, {} ch)",
                    probe.audio_sample_rate, probe.audio_channels
                )
            } else {
                String::new()
            },
            if native.is_some() {
                " [native ZMBV decode, no ffmpeg]"
            } else {
                ""
            }
        );
        probes.push(probe);
        native_inputs.push(native);
    }

    // ── 1.5 External audio probe (before concat validation) ────────
    // When an external audio file is provided, probe its params and
    // normalise all video probes to match, so audio uniformity checks
    // in `validate_concat_inputs` pass regardless of per-video audio
    // differences. The external audio completely replaces the video's
    // embedded audio tracks.
    let external_audio_params: Option<(u32, u8, f64)> = if let Some(audio_path) = external_audio {
        let (sr, ch, dur) = probe_external_audio(audio_path)?;

        // Duration validation: total video duration must match
        // external audio duration within 1 second.
        let total_video_dur: f64 = probes.iter().map(|p| p.duration_secs).sum();
        if total_video_dur > 0.0 && dur > 0.0 {
            let diff = (total_video_dur - dur).abs();
            if diff > 1.0 {
                return Err(format!(
                    "external audio duration ({dur:.2}s) differs from total video \
                         duration ({total_video_dur:.2}s) by {diff:.2}s (max 1.0s allowed)"
                ));
            }
        }

        eprintln!(
            "[zmbc-encoder] external audio: {audio_path} ({} Hz, {} ch, {:.2}s)",
            sr, ch, dur
        );

        // Normalise all probes to the external audio's params so
        // `validate_concat_inputs` doesn't reject on audio mismatches.
        for p in &mut probes {
            p.has_audio = true;
            p.audio_sample_rate = sr;
            p.audio_channels = ch;
        }
        Some((sr, ch, dur))
    } else {
        None
    };

    // Validate uniformity across inputs (fail fast on strict mode;
    // relaxed to a stderr warning on `--loose-concat` so per-input
    // re-encoding to the first input's spec can proceed).
    validate_concat_inputs(
        &probes,
        video_paths,
        loose_concat,
        multi_res,
        per_gop_variants,
    )?;
    let probe = &probes[0];

    // --force-integer-zoom flag — pass through to detect_zoom.
    // `force_zoom` is the local name forwarded to `detect_zoom`.
    let force_zoom = force_integer_zoom;

    // ── 2. Resolve target pixel format + per-input dimensions ─────────
    // ── per-GOP variants pixel-format resolution ──────────────────
    // In variants mode every input keeps its NATIVE pixel format and each
    // GOP carries its own `gop_pixel_format` byte (FLAG_PER_GOP_PIXEL_FORMAT),
    // so the header's global pixel_format becomes the greedy maximum
    // (largest bpp) across all inputs. GOPs whose format equals the header
    // don't stamp; decoders fall back to the header bpp for them.
    // `--force-pal8` and `--loose-concat` (explicit coercion) win over
    // variants: all inputs share one format there.
    let per_input_pf: Vec<PixelFormat> =
        if per_gop_variants && !loose_concat && !force_pal8 && !force_rgb888 {
            probes.iter().map(|p| p.pixel_format).collect()
        } else {
            let uniform = if force_pal8 {
                PixelFormat::Pal8
            } else if force_rgb888 {
                PixelFormat::Rgb888
            } else {
                probe.pixel_format
            };
            vec![uniform; probes.len()]
        };
    if force_pal8 && probe.pixel_format != PixelFormat::Pal8 {
        eprintln!(
            "[zmbc-encoder] --force-pal8: source pix_fmt={:?} → pal8 \
             (LOSSY 256-color quantization)",
            probe.pixel_format
        );
    }
    if force_rgb888 && probe.pixel_format != PixelFormat::Rgb888 {
        eprintln!(
            "[zmbc-encoder] --force-rgb888: source pix_fmt={:?} → rgb888 \
             (24-bit, no per-GOP pal8 re-palettisation)",
            probe.pixel_format
        );
    }
    let target_pf = if per_gop_variants && !loose_concat && !force_pal8 && !force_rgb888 {
        per_input_pf
            .iter()
            .copied()
            .max_by_key(|pf| pf.bpp())
            .unwrap_or(probe.pixel_format)
    } else {
        per_input_pf[0]
    };
    // A native pal8 input inside a variants concat has no shared palette to
    // decode against (only force-pal8/all-pal8 files extract one); coerce it
    // to the greedy-max format via the ffmpeg pipe instead.
    let per_input_pf: Vec<PixelFormat> = per_input_pf
        .into_iter()
        .map(|pf| {
            if pf == PixelFormat::Pal8 {
                target_pf
            } else {
                pf
            }
        })
        .collect();
    let variants_heterogeneous = per_gop_variants && per_input_pf.iter().any(|pf| *pf != target_pf);
    if variants_heterogeneous {
        eprintln!(
            "[zmbc-encoder] per-GOP variants: {} input(s) keep their native pixel format; \
             header pixel format = {:?} (greedy max across inputs)",
            probes.len(),
            target_pf
        );
    }
    // /wire contract: when FLAG_PER_GOP_PIXEL_FORMAT is set,
    // readers unconditionally expect the 1-byte `gop_pixel_format` field in
    // EVERY GOP lead-in. The flag must therefore be decided UPFRONT and
    // every GOP force-stamped — a file half-stamped (only the differing
    // GOPs) is mis-parsed (lead-in byte-count off by one per unstamped GOP).
    // Force-stamp when the flag will be set: variants mode with
    // heterogeneous inputs, or the per-GOP PAL8 auto-detect (it may convert
    // any GOP, so the field must be present everywhere).
    let force_stamp_per_gop_pf = per_gop_pal8_detect || variants_heterogeneous;

    // Per-input dimension negotiation. Each probe is mapped through
    // the same `detect_zoom` + `clip_to_block_aligned` chain used for
    // single-input encodes. In `--multi-res` mode every input keeps
    // its own negotiated resolution; in `--loose-concat` mode every
    // input is forced to the first input's resolution; in strict mode
    // all inputs already share the same resolution. The codec block
    // dims are per-input: in variants mode each input's block grid
    // follows its own pixel format's bpp (8×8 for pal8, 4×4 otherwise).
    //
    // per-GOP integer-zoom candidates are resolved BEFORE this
    // loop: an ambiguous DOS resolution (e.g. 640×400 — native, or a 2×
    // capture of 320×200?) cannot be decided at probe time from a sample
    // — the capture may open with a solid intro and only later reveal
    // scaled content, and the answer can differ per GOP. So a candidate
    // (an exact DOS res that is also an integer multiple ≥ 2 of a smaller
    // DOS base) is NOT pre-scaled here: the frame pipe / native reader
    // emits source resolution, and every GOP votes from ALL of its own
    // frames at seal time (see [`seal_gop_zoom`]). Solid-intro GOPs keep
    // source dims; scaled-content GOPs are downscaled nearest-neighbour
    // to the base. `--force-integer-zoom` keeps its deterministic global
    // semantics and disables this; `--loose-concat` without `--multi-res`
    // coerces every input to the first input's dims, so per-GOP zoom is
    // disabled there too.
    let mut per_gop_zoom_base: Vec<Option<(u16, u16)>> = Vec::with_capacity(probes.len());
    for p in &probes {
        let base = detect_zoom(p.width, p.height, true);
        let candidate = per_gop_zoom
            && !force_zoom
            && !(loose_concat && !multi_res)
            && is_dos_resolution(p.width, p.height)
            && base.is_some();
        per_gop_zoom_base.push(base.filter(|_| candidate));
    }
    let per_gop_zoom_active = per_gop_zoom_base.iter().any(Option::is_some);
    if per_gop_zoom_active {
        eprintln!(
            "[zmbc-encoder] per-GOP integer-zoom: ambiguous DOS-res input(s) examined \
             frame-by-frame per GOP (no probe-time sample; --no-per-gop-zoom disables)"
        );
    }

    let mut per_input_dims: Vec<(u16, u16)> = Vec::with_capacity(probes.len());
    for (input_idx, p) in probes.iter().enumerate() {
        let (bw, bh) = zmbc_core::block_dims_for_bpp(per_input_pf[input_idx].bpp());
        let mut w = p.width;
        let mut h = p.height;
        // 1) dimension-only zoom detection (cheap). Fires for non-DOS
        // multiples (e.g. 1280×800 → 640×400) and for
        // `--force-integer-zoom`; exact DOS resolutions (640×400,
        // 640×480) return `None` here and are left to the per-GOP
        // detection above.
        if let Some((native_w, native_h)) = detect_zoom(p.width, p.height, force_zoom) {
            w = native_w;
            h = native_h;
            eprintln!(
                "[zmbc-encoder] auto-rescale: {}x{} → {native_w}x{native_h} ({}× zoom, nearest-neighbour)",
                p.width,
                p.height,
                p.width / native_w
            );
        }
        let (clipped_w, clipped_h) = crate::validation::clip_to_block_aligned(w, h, bw, bh);
        if clipped_w != w || clipped_h != h {
            eprintln!(
                "[zmbc-encoder] block-align clip: {w}x{h} → {clipped_w}x{clipped_h} \
                 (codec block {bw}x{bh})",
            );
        }
        per_input_dims.push((clipped_w, clipped_h));
    }

    // Scale target for ffmpeg: each input's own negotiated dimensions,
    // except in `--loose-concat` mode (without `--multi-res`) where every
    // input must be scaled to the first input's negotiated dimensions.
    // When both `--loose-concat` and `--multi-res` are set, native
    // resolutions are preserved and only pixel format / framerate / audio
    // are normalized to the first input's spec.
    let mut per_input_scale: Vec<Option<(u16, u16)>> = Vec::with_capacity(probes.len());
    for (idx, p) in probes.iter().enumerate() {
        let target = if loose_concat && !multi_res {
            per_input_dims[0]
        } else {
            per_input_dims[idx]
        };
        if target.0 != p.width || target.1 != p.height {
            per_input_scale.push(Some(target));
        } else {
            per_input_scale.push(None);
        }
    }

    // Header dimensions: max across all inputs in multi-res mode,
    // otherwise the first input's negotiated dimensions (all inputs
    // are already validated/forced to match).
    let (header_width, header_height) = if multi_res {
        let max_w = per_input_dims
            .iter()
            .map(|(w, _)| *w)
            .max()
            .unwrap_or(probe.width);
        let max_h = per_input_dims
            .iter()
            .map(|(_, h)| *h)
            .max()
            .unwrap_or(probe.height);
        eprintln!(
            "[zmbc-encoder] --multi-res: header dimensions {}x{} (max across {} input(s))",
            max_w,
            max_h,
            probes.len()
        );
        (max_w, max_h)
    } else {
        (per_input_dims[0].0, per_input_dims[0].1)
    };

    // Defensive post-clip guard for every negotiated resolution. In
    // variants mode each dimension pair is validated against its own
    // input's pixel format (pal8 needs 8×8-block multiples, etc.).
    for (idx, (w, h)) in per_input_dims.iter().enumerate() {
        validate_reencode_target(per_input_pf[idx], *w, *h)?;
    }

    // ── 3. Audio codec ────────────────────────────────────────────────
    let audio_codec = if external_audio_params.is_some() {
        // External audio overrides per-video audio — always use the
        // user's requested codec regardless of whether any video has
        // an audio track.
        audio_codec
    } else if no_audio || !probe.has_audio {
        AudioCodec::None
    } else {
        audio_codec
    };

    // ── 4. Staging temp dir (same as reference) ───────────────────────
    let staging = TempDir::new("zmbc-encoder-streaming-staging");

    // (1-frame probe is now done per-video in the loop below)

    // §native: per-input frame-source decision. A native ZMBV input's frames
    // can only be produced in-process when they need NO conversion: the
    // stream's own pixel format equals the negotiated one (no force-pal8, no
    // variants coercion), and when the file is pal8 the palette is shared
    // across every input — only safe when the whole batch is native (a mixed
    // native/ffmpeg pal8 concat falls back to ffmpeg so all pal8 frames share
    // the palettegen palette).
    let all_native = native_inputs.iter().all(|n| n.is_some());
    let native_source_ok: Vec<bool> = probes
        .iter()
        .enumerate()
        .map(|(vi, p)| {
            // §FORCE_RGB888: the in-process ZMBV reader can only emit the
            // stream's OWN pixel format — it cannot convert. When the target
            // is forced away from the source's native format, fall back to
            // the ffmpeg pipe (which converts to bgr24); the native audio
            // path stays (it is independent of the video conversion).
            native_inputs[vi].is_some()
                && !force_rgb888
                && p.pixel_format == target_pf
                && (target_pf != PixelFormat::Pal8 || all_native)
        })
        .collect();

    // ── 6. pal8: extract palette (1 ffmpeg call) + luma-sort + remap ─
    // The remap map is sent to the reader thread so each raw 8-bit
    // frame is remapped to the sorted palette as it arrives, not in a
    // second pass over an in-memory `Vec<Vec<u8>>`. This is the
    // streaming equivalent of the reference path's
    // `for frame in raw_frames.iter_mut() { remap_pal8_indices_in_place(...); }`
    // loop.
    //
    // §native: an all-native pal8 batch skips ffmpeg entirely — the palette
    // comes straight from the ZMBV stream's first keyframe and the frames'
    // 8-bit indices already reference it (no palettegen, no luma-sort remap;
    // the colors are the DOSBox video-mode palette, exactly as captured).
    let mut palette_for_encoder: Option<[u8; 768]> = None;
    let mut pal8_remap: Option<[u8; 256]> = None;
    let mut palette_png_path: Option<std::path::PathBuf> = None;
    if target_pf == PixelFormat::Pal8 {
        if all_native && native_source_ok.iter().all(|ok| *ok) {
            let pal = native_inputs[0]
                .as_ref()
                .and_then(|n| n.palette)
                .ok_or_else(|| "native pal8 source has no palette".to_string())?;
            eprintln!("[zmbc-encoder] pal8 palette from native ZMBV stream (768 bytes, unsorted)");
            palette_for_encoder = Some(pal);
            pal8_remap = None;
            palette_png_path = None;
        } else {
            let palette_png = staging.path().join("palette.png");
            let palette_raw = staging.path().join("palette.rgb24");
            let pal = extract_pal8_palette_raw(&video_paths[0], &palette_png, &palette_raw)?;
            eprintln!("[zmbc-encoder] pal8 palette extracted (768 bytes)");
            let (sorted_palette, old_to_new) =
                zmbc_core::encode::sort_palette_by_luma_with_map(&pal);
            eprintln!("[zmbc-encoder] pal8 palette sorted by luma");
            palette_for_encoder = Some(sorted_palette);
            pal8_remap = Some(old_to_new);
            palette_png_path = Some(palette_png);
        }
    }

    // ── 7. Audio extraction (upfront, concatenated across all inputs) ─
    // For a 30-min 60fps capture this is ~1 GiB of FLAC slices.
    // Streamable too (would let a per-frame audio producer interleave
    // with the per-frame video producer), but orthogonal to the
    // video memory bomb and not the bottleneck. Lift this in a
    // follow-up PR if a real capture blows up on audio RSS.
    let audio_slices: Vec<Vec<u8>> = if let Some(audio_path) = external_audio {
        // External audio: extract once from the external file and use
        // the same slices for all video frames. The framerate comes
        // from the video (this determines how PCM samples are divided
        // into per-frame slices), but the audio params (sample_rate /
        // channels) come from the external file.
        let (sr, ch, _) = external_audio_params.unwrap();
        eprintln!("[zmbc-encoder] extracting per-frame audio from external file: {audio_path}");
        let slices = extract_per_frame_audio_from_file(
            audio_path,
            probe.framerate,
            staging.path(),
            sr,
            ch,
            audio_codec,
        )?;
        eprintln!(
            "[zmbc-encoder] audio: {} per-frame slices from external file",
            slices.len()
        );
        slices
    } else if crate::audio_codec_has_audio(audio_codec) {
        let intermediate = match audio_codec {
            AudioCodec::Opus => "raw PCM",
            _ => "FLAC",
        };
        eprintln!("[zmbc-encoder] extracting per-frame audio ({intermediate} intermediate)");
        let mut all_slices = Vec::new();
        for (vi, video_path) in video_paths.iter().enumerate() {
            // §native: ZMBV+PCM AVIs slice their own audio chunks in-process
            // (per-input params; ffmpeg inputs keep the first probe's params,
            // unchanged from the prior behaviour).
            let slices = if let Some(native) = &native_inputs[vi] {
                crate::native_avi::native_audio_slices(
                    video_path,
                    native.probe.framerate,
                    native.probe.audio_sample_rate,
                    native.probe.audio_channels,
                    audio_codec,
                )?
            } else {
                extract_per_frame_audio(
                    video_path,
                    probe.framerate,
                    staging.path(),
                    probe.audio_sample_rate,
                    probe.audio_channels,
                    audio_codec,
                )?
            };
            all_slices.extend(slices);
        }
        eprintln!(
            "[zmbc-encoder] audio: {} per-frame slices (across {} input(s))",
            all_slices.len(),
            video_paths.len()
        );
        all_slices
    } else {
        eprintln!("[zmbc-encoder] audio: none");
        Vec::new()
    };

    if crate::audio_codec_has_audio(audio_codec) && audio_slices.is_empty() {
        eprintln!(
            "[zmbc-encoder] warning: audio codec is set but no audio slices were \
             produced; check the source has an audio track"
        );
    }

    // ── 8. GOP interval ───────────────────────────────────────────────
    let interval_frames = keyframe_interval_frames(keyframe_interval, probe.framerate);
    eprintln!(
        "[zmbc-encoder] writing zmbc: {} ({}, keyframe interval {} frames, {} input(s))",
        output_path,
        if compression == CompressionType::Zlib {
            "zlib"
        } else {
            "zstd"
        },
        interval_frames,
        video_paths.len()
    );

    // ── 9. Open output + write header + init footer ──────────────────
    let out_file =
        File::create(output_path).map_err(|e| format!("cannot create '{output_path}': {e}"))?;
    let mut writer = BufWriter::new(out_file);

    // §6.35 Opus: raw per-frame packets live in the per-GOP time-audio
    // block, so Opus files ALWAYS carry the block (and the header flags
    // that gate it) regardless of the `--per-gop-time-audio` CLI flag.
    let time_audio_forced = audio_codec == AudioCodec::Opus;
    let emit_time_audio = per_gop_time_audio || time_audio_forced;
    if time_audio_forced {
        eprintln!("[zmbc-encoder] Opus audio: forcing per-GOP time-audio block (raw packet table)");
    }
    let header = zmbc_core::header_factory::build_header(
        header_width,
        header_height,
        target_pf,
        compression,
        audio_codec,
        probe.audio_channels,
        effective_audio_sample_rate(audio_codec, probe.audio_sample_rate),
        probe.framerate,
        0,
        emit_footer,
        emit_time_audio,
        emit_time_audio,
        multi_res || per_gop_zoom_active, // per-GOP dims may vary
        force_stamp_per_gop_pf, // /every GOP carries a pf byte when this is set
    );
    // ZIDX index entries carry per-GOP frame counts. §E.7: the ZIDX chunk
    // is reserved right after the header and rewritten in place once all
    // GOPs are written; readers find the GOP stream end from the Σ of entry
    // sizes, so the META chunk is appended after the GOPs. The header
    // `gop_count` u24 is back-patched at finalize.

    // §6.35 milestone-1 writer contract: every GOP's block is a
    // verbatim copy of the header's own framerate/audio params — the
    // encoder is CFR / single-rate only today, so there is nothing
    // else to copy from. `None` when the flag is off (no block).
    // Opus forces the block (see `time_audio_forced` above).
    let time_audio: Option<zmbc_core::GopTimeAudio> =
        emit_time_audio.then(|| zmbc_core::GopTimeAudio {
            gop_framerate_num: header.framerate.num,
            gop_framerate_den: header.framerate.den,
            gop_audio_codec: u8::from(header.audio_codec),
            gop_audio_channels: header.audio_channels,
            gop_audio_sample_rate: header.audio_sample_rate,
            gop_audio_bits_per_sample: header.audio_bits_per_sample,
        });
    // wrap header content (36 bytes = 40-byte header minus 4-byte MAGIC)
    // in a ZMBC chunk. The MAGIC is now the chunk fourcc at byte 0.
    let mut header_bytes = Vec::new();
    header
        .write(&mut header_bytes)
        .map_err(|e| format!("serialize header: {e}"))?;
    let header_content = &header_bytes[4..]; // strip 4-byte MAGIC
    write_chunk(&mut writer, b"ZMBC", header_content)
        .map_err(|e| format!("write header chunk: {e}"))?;

    // ── §E.7: reserve the ZIDX chunk right after the header ───────────
    // The chunk is fixed-size and rewritten in place at finalize. The
    // reservation is sized EXACTLY from the GOP layout, which is knowable
    // in advance — the per-input frame counts drive `ceil(frames/interval)`
    // GOPs — so the finalize-time tail compaction (the old per-frame
    // worst-case reservation's every-encode consequence) only runs in the
    // rare estimate-overshoot case. See `reserved_zidx_entries`.
    let mut header_seed = [0u8; HEADER_SIZE];
    header
        .write(std::io::Cursor::new(&mut header_seed[..]))
        .map_err(|e| format!("serialize header for CRC seed: {e}"))?;
    let mut footer = FooterIndexTracker::new(header_seed, emit_footer, output_path);
    if emit_footer {
        let reserved = reserved_zidx_entries(&probes, interval_frames);
        // All-exact inputs → the reservation is the exact GOP layout; any
        // input without a stored frame count adds a +1-GOP estimate margin,
        // so only the compaction path may (legitimately) find a gap at
        // finalize. The flag arms the finalize invariant below.
        let reservation_exact = probes.iter().all(|p| p.frame_count.is_some());
        footer
            .reserve_index_at_start(
                &mut writer,
                reserved.min(u32::MAX as u64) as u32,
                reservation_exact,
            )
            .map_err(|e| format!("reserve index: {e}"))?;
    }

    // ── metadata is written AFTER the GOPs (appended) ──────────
    // §E.7 readers compute the GOP stream end from the ZIDX entry sums, so
    // the META chunk lands just past the last GOP. When thumbnails are
    // requested, stamp `thumbnail_frame=0` — the card thumbnail is the
    // first keyframe — unless the user already supplied the key via
    // `--meta` (the user's explicit value wins).
    let mut effective_meta: Vec<(String, String)> = meta_pairs.to_vec();
    if thumbgrid_path.is_some()
        && !effective_meta
            .iter()
            .any(|(k, _)| k == zmbc_core::TAG_THUMBNAIL)
    {
        effective_meta.push((zmbc_core::TAG_THUMBNAIL.to_string(), "0".to_string()));
    }
    let meta_content: Option<Vec<u8>> = if !effective_meta.is_empty() {
        let meta = zmbc_core::Metadata::from_pairs(&effective_meta);
        // a delimiter-violating tag is a hard error rather than a
        // silently corrupt META chunk (see `write_metadata`).
        let content = zmbc_core::write_metadata(&meta).map_err(|e| format!("write META: {e}"))?;
        if content.is_empty() {
            None
        } else {
            Some(content)
        }
    } else {
        None
    };

    // ── 11. Multi-video + multi-worker pipeline-parallel encoding loop ──
    //
    // N background workers encode GOPs via encode_one_gop while the
    // main thread accumulates frames from the ffmpeg pipe.  Each GOP
    // carries a sequence number; results are buffered in a BTreeMap
    // and written to the output file in strict sequence order.
    //
    // For multi-file concat, the outer loop spawns a new ffmpeg pipe
    // per input video. When one pipe drains (EOF), any remaining frames
    // form a trailing GOP; the next video's pipe starts and frames
    // continue accumulating. Each input boundary naturally starts a new
    // GOP with a forced keyframe (the first frame of any GOP is always
    // a keyframe in the ZMBZ codec).
    // Peak RSS grows by ~(N+1) GOPs' worth of frames.

    let num_workers = std::thread::available_parallelism()
        .map(|n| n.get().saturating_sub(2))
        .unwrap_or(1)
        .max(1);
    eprintln!("[zmbc-encoder] using {} encode worker(s)", num_workers);

    // Channel from main → workers: (seq, gop_width, gop_height, pixel_format,
    // frames, audio, source_frames_before) — the per-GOP pixel format
    // rides along so each worker encodes with the right raw layout and stamps
    // the block. `source_frames_before` is the source-rate audio sample offset
    // of this GOP, computed on the sender (where `abs_frame` and the framerate
    // both live) so workers need not carry either; it seeds the Opus
    // resampler's phase — see `audio::Resampler`.
    #[allow(clippy::type_complexity)]
    let (gop_tx, gop_rx) = mpsc::sync_channel::<(
        usize,
        u16,
        u16,
        PixelFormat,
        Vec<Vec<u8>>,
        Vec<Vec<u8>>,
        OpusGopTiming,
    )>(num_workers);
    let gop_rx = std::sync::Arc::new(std::sync::Mutex::new(gop_rx));
    // Channel from workers → main: (seq, result, frame_count)
    let (result_tx, result_rx) =
        mpsc::sync_channel::<(usize, Result<GopBlock, String>, usize)>(num_workers);

    // Capture encoding params for workers (all Copy). `w_header_pf` is the
    // header's global (greedy-max) pixel format; per-GOP formats arrive in
    // the task tuple and get stamped when they differ (encode_one_gop).
    // `w_force_stamp` forces the pf byte onto EVERY GOP (wire contract when
    // the file-level flag is set).
    let w_header_pf = target_pf;
    let w_force_stamp = force_stamp_per_gop_pf;
    let w_zstd = zstd_level;
    let w_zlib = zlib_level;
    // the main thread's per-GOP zoom vote needs the palette (pal8
    // frames vote through their palette→RGBA expansion) — copy it out
    // before `palette_for_encoder` is moved into the worker closures.
    // ([u8; 768] is Copy; the worker gets its own owned copy.)
    let zoom_palette: Option<[u8; 768]> = palette_for_encoder;
    let w_palette = palette_for_encoder;
    let w_audio_codec = audio_codec;
    let w_audio_rate = probe.audio_sample_rate;
    let w_audio_ch = probe.audio_channels;
    let w_opus_bitrate = opus_bitrate;
    let w_time_audio = time_audio;
    let w_per_gop_pal8_detect = per_gop_pal8_detect;

    // Source-rate audio samples (per channel) preceding a GOP that starts at
    // video frame `gop_start`. Seeds the Opus resampler so each GOP resamples
    // on the phase a single file-spanning pass would have reached — the worker
    // pool has no sequential thread to carry a resampler along.
    let phase_rate = probe.audio_sample_rate;
    let phase_framerate = header.framerate;
    // Timeline placement for a GOP of `k` frames starting at `gop_start`:
    // the resampler-phase seed plus the R.8 sample span the encoded audio must
    // fill. Computed here because the workers carry neither `abs_frame` nor the
    // framerate. See `audio::OpusGopTiming`.
    let opus_timing_for = move |gop_start: usize, k: usize| -> OpusGopTiming {
        OpusGopTiming {
            source_frames_before: cumulative_samples(gop_start, phase_framerate, phase_rate) as u64,
            target_samples: cumulative_samples(gop_start + k, phase_framerate, OPUS_SAMPLE_RATE)
                .saturating_sub(cumulative_samples(
                    gop_start,
                    phase_framerate,
                    OPUS_SAMPLE_RATE,
                )),
        }
    };

    let mut workers = Vec::with_capacity(num_workers);
    for _ in 0..num_workers {
        let rx = gop_rx.clone();
        let tx = result_tx.clone();
        workers.push(thread::spawn(move || loop {
            let task = {
                let lock = rx.lock().expect("worker mutex poisoned");
                lock.recv()
            };
            match task {
                Ok((seq, gop_width, gop_height, gop_pf, frames, audio, opus_timing)) => {
                    let frame_count = frames.len();
                    let result = encode_one_gop(
                        gop_width,
                        gop_height,
                        gop_pf,
                        w_header_pf,
                        compression,
                        w_zstd,
                        w_zlib,
                        &frames,
                        &audio,
                        w_palette.as_ref(),
                        w_audio_codec,
                        w_audio_rate,
                        w_audio_ch,
                        w_opus_bitrate,
                        w_time_audio,
                        w_per_gop_pal8_detect,
                        w_force_stamp,
                        opus_timing,
                    );
                    if tx.send((seq, result, frame_count)).is_err() {
                        break; // main thread dropped receiver
                    }
                }
                Err(_) => break, // channel disconnected
            }
        }));
    }
    // Drop the original result_tx so the channel closes when all
    // worker clones are dropped (not while workers are still running).
    drop(result_tx);

    // Adopt the batch bar's MultiProgress when this file is one unit of a
    // larger batch, so the spinner draws on its own row beneath the batch
    // bar (which row `start_file` announced) instead of fighting it.
    let pb = match batch {
        Some(b) => b.mp.add(indicatif::ProgressBar::new_spinner()),
        None => indicatif::ProgressBar::new_spinner(),
    };
    pb.set_style(
        indicatif::ProgressStyle::default_spinner()
            .template("{spinner} encoding {pos} frames ({elapsed_precise})")
            .expect("invalid indicatif template"),
    );

    let mut gop_frames: Vec<Vec<u8>> = Vec::with_capacity(interval_frames);
    let mut gop_audio: Vec<Vec<u8>> = Vec::with_capacity(interval_frames);
    let mut abs_frame: usize = 0;
    let mut total_frames: usize = 0;
    let mut gop_count: usize = 0;
    // /track whether any GOP stamped a per-GOP pixel format
    // (PAL8 auto-detect or native-format variants). If true, the header's
    // FLAG_PER_GOP_PIXEL_FORMAT is back-patched after encoding.
    let mut has_any_per_gop_pf = false;

    let mut next_seq_to_encode: usize = 0;
    // per-GOP integer-zoom decisions in seal order (== file order):
    // `Some((src_w, src_h, base_w, base_h))` when the GOP was downscaled to
    // the DOS base, `None` when it kept its source resolution. Surfaced in
    // the `--report` HTML Per-GOP table's Zoom column — the on-disk stats
    // alone can't distinguish a zoomed GOP from a natively-smaller one
    // (e.g. a 320×200 input in a multi-res concat).
    let mut gop_zoom_notes: Vec<Option<(u16, u16, u16, u16)>> = Vec::new();
    let mut next_seq_to_write: usize = 0;
    let mut pending_results = std::collections::BTreeMap::new();

    // ── Per-video loop ───────────────────────────────────────────────
    for (vi, video_path) in video_paths.iter().enumerate() {
        if vi > 0 {
            eprintln!(
                "[zmbc-encoder] switching to input {}/{}: {video_path}",
                vi + 1,
                video_paths.len()
            );

            // flush any accumulated `gop_frames` as a sealed
            // trailing GOP at every input boundary, regardless of
            // whether `--multi-res` was set. Removing the prior
            // `multi_res &&` gate guarantees that each input's frames
            // form a fresh GOP whose first frame is a keyframe (the
            // ZMBZ codec always emits a keyframe at the start of a
            // new GOP block). Without this, `gop_frames` carries
            // across the input boundary and input N+1's first frame
            // is decoded as a delta of input N's last-frame state,
            // corrupting decode at the seam even when
            // `header.frame_count` still sums correctly. The
            // per-input dim stamp on the GOP block matches the
            // resolution of input N (the previous input whose frames
            // are being sealed), which is the contract the decoder
            // expects for multi-input concat fidelity.
            if !gop_frames.is_empty() {
                eprintln!(
                    "[zmbc-encoder] input boundary: flushing {} trailing frame(s) as sealed GOP",
                    gop_frames.len()
                );
                let frames = std::mem::take(&mut gop_frames);
                let audio = std::mem::take(&mut gop_audio);
                let (prev_w, prev_h) = per_input_dims[vi - 1];
                let k = frames.len();
                let gop_start = abs_frame.saturating_sub(k);
                // per-GOP integer-zoom on the previous input's
                // frames (its own source dims / pixel layout / base)
                // before sealing the boundary GOP.
                let (gop_w, gop_h, scaled_frames) = seal_gop_zoom(
                    frames,
                    probes[vi - 1].width,
                    probes[vi - 1].height,
                    per_input_pf[vi - 1].bpp(),
                    per_input_pf[vi - 1].bpp_bytes(),
                    zoom_palette,
                    per_gop_zoom_base[vi - 1],
                    prev_w,
                    prev_h,
                );
                // record the zoom decision for the report.
                gop_zoom_notes.push(if gop_w != prev_w || gop_h != prev_h {
                    Some((probes[vi - 1].width, probes[vi - 1].height, gop_w, gop_h))
                } else {
                    None
                });
                gop_tx
                    .send((
                        next_seq_to_encode,
                        gop_w,
                        gop_h,
                        per_input_pf[vi - 1],
                        scaled_frames,
                        audio,
                        opus_timing_for(gop_start, k),
                    ))
                    .map_err(|_| "encode worker thread died".to_string())?;
                next_seq_to_encode += 1;
                gop_frames = Vec::with_capacity(interval_frames);
                gop_audio = Vec::with_capacity(interval_frames);
            }
        }

        let p_in = &probes[vi];
        let scale_target = per_input_scale[vi];
        // The ffmpeg pipe's OUTPUT pixel format. Uniform mode (incl.
        // --force-rgb888) emits the target format for every input — the
        // conversion source is irrelevant to the pipe, ffmpeg converts.
        // Variants mode keeps each input's native format instead.
        let input_pf = if per_gop_variants && !force_pal8 && !force_rgb888 {
            per_input_pf[vi]
        } else {
            target_pf
        };
        // Output dimensions for this input: the scale target, or the
        // source dimensions if no rescale is needed.
        let (clip_w, clip_h) = scale_target.unwrap_or((p_in.width, p_in.height));
        // per-GOP zoom inputs are NOT pre-scaled (the pipe / native
        // reader emits source resolution); these carry the source dims,
        // the pixel layout for the per-GOP vote, and the candidate base.
        let src_w = p_in.width;
        let src_h = p_in.height;
        let vote_bpp = input_pf.bpp();
        let vote_bpp_bytes = input_pf.bpp_bytes();
        let input_zoom = per_gop_zoom_base[vi];
        // In `--loose-concat` / per-GOP-variants mode every input's frames
        // are coerced to the first input's framerate (variants: the header
        // carries one framerate, so a differing input is `-r`-coerced);
        // otherwise all inputs already share the same framerate, so
        // per-input framerate is safe.
        let target_framerate = if loose_concat || per_gop_variants {
            (probes[0].framerate.num, probes[0].framerate.den)
        } else {
            (p_in.framerate.num, p_in.framerate.den)
        };

        let native_src = native_source_ok[vi];
        let reader_pixel_bytes = clip_w as usize * clip_h as usize * input_pf.bpp_bytes();
        let reader_frame_size = if native_src {
            // §native: ZMBV frames are exactly pixel_bytes — no ffmpeg suffix.
            reader_pixel_bytes
        } else {
            detect_raw_frame_layout(
                video_path,
                input_pf,
                &staging,
                p_in.width,
                p_in.height,
                scale_target,
            )?
        };
        let reader_pal8_remap = pal8_remap;

        // Spawn the frame source + reader thread for this input. §native:
        // ZMBV+PCM AVIs are decoded fully in-process (zmbc-avi +
        // zmbv-decoder); everything else keeps the ffmpeg rawvideo pipe.
        // the pipe converts each input to its OWN native pixel format
        // (variants mode), so per-GOP raw layouts differ across inputs.
        let (frame_tx, frame_rx) = mpsc::sync_channel::<Result<Vec<u8>, String>>(1);
        let mut ffmpeg_child: Option<Child> = None;
        let reader_thread = if native_src {
            eprintln!("[zmbc-encoder] native ZMBV decode: {video_path}");
            let src_w = p_in.width;
            let src_h = p_in.height;
            let path = video_path.clone();
            let fsize = reader_frame_size;
            thread::spawn(move || {
                crate::native_avi::read_frames_native(
                    &path, src_w, src_h, clip_w, clip_h, fsize, frame_tx,
                );
            })
        } else {
            let mut child = spawn_ffmpeg_video_pipe(
                video_path,
                input_pf,
                scale_target,
                palette_png_path.as_deref(),
                Some(target_framerate),
            )?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| "ffmpeg stdout was not piped".to_string())?;

            let rf_size = reader_frame_size;
            let rp_bytes = reader_pixel_bytes;
            let rp_remap = reader_pal8_remap;
            let t = thread::spawn(move || {
                stream_read_frames(stdout, rf_size, rp_bytes, rp_remap, frame_tx);
            });
            ffmpeg_child = Some(child);
            t
        };

        // Receive frames from this video's pipe.
        loop {
            match frame_rx.recv() {
                Ok(Ok(frame)) => {
                    gop_frames.push(frame);
                    gop_audio.push(audio_slices.get(abs_frame).cloned().unwrap_or_default());
                    abs_frame += 1;

                    if gop_frames.len() >= interval_frames {
                        let frames = std::mem::take(&mut gop_frames);
                        let audio = std::mem::take(&mut gop_audio);
                        gop_frames = Vec::with_capacity(interval_frames);
                        gop_audio = Vec::with_capacity(interval_frames);

                        let k = frames.len();
                        let gop_start = abs_frame.saturating_sub(k);
                        // per-GOP integer-zoom on THIS input's
                        // frames (all of them — no sampling) before sealing.
                        let (gop_w, gop_h, gop_frames) = seal_gop_zoom(
                            frames,
                            src_w,
                            src_h,
                            vote_bpp,
                            vote_bpp_bytes,
                            zoom_palette,
                            input_zoom,
                            clip_w,
                            clip_h,
                        );
                        // record the zoom decision for the report.
                        gop_zoom_notes.push(if gop_w != clip_w || gop_h != clip_h {
                            Some((src_w, src_h, gop_w, gop_h))
                        } else {
                            None
                        });
                        gop_tx
                            .send((
                                next_seq_to_encode,
                                gop_w,
                                gop_h,
                                input_pf,
                                gop_frames,
                                audio,
                                opus_timing_for(gop_start, k),
                            ))
                            .map_err(|_| "encode worker thread died".to_string())?;
                        next_seq_to_encode += 1;

                        // Non-blocking poll: drain any completed results.
                        while let Ok((seq, res, f_count)) = result_rx.try_recv() {
                            pending_results.insert(seq, (res, f_count));
                        }

                        // Write results in strict sequence order.
                        while let Some((res, f_count)) = pending_results.remove(&next_seq_to_write)
                        {
                            let block = res?;
                            // /track per-GOP pixel format for header back-patch.
                            has_any_per_gop_pf |= block.gop_pixel_format.is_some();
                            footer
                                .record_gop_block(&block)
                                .map_err(|e| format!("footer record: {e}"))?;
                            // wrap GOP in a GOP\0 chunk.
                            let mut gop_bytes = Vec::new();
                            block
                                .write(&mut gop_bytes)
                                .map_err(|e| format!("serialize GOP: {e}"))?;
                            write_chunk(&mut writer, b"GOP\0", &gop_bytes)
                                .map_err(|e| format!("write GOP chunk: {e}"))?;
                            total_frames += f_count;
                            gop_count += 1;
                            next_seq_to_write += 1;

                            pb.set_position(total_frames as u64);
                            pb.set_message(format!("{} GOPs", gop_count));
                        }
                    }
                }
                Ok(Err(e)) => {
                    pb.finish_and_clear();
                    drop(gop_tx);
                    for w in workers {
                        let _ = w.join();
                    }
                    let _ = reader_thread.join();
                    if let Some(mut child) = ffmpeg_child {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    return Err(e);
                }
                Err(_) => break, // pipe drained for this video
            }
        }

        // Wait for the frame source + reader thread for this video. A native
        // source has no child process; an ffmpeg source must exit cleanly.
        let _ = reader_thread.join();
        if let Some(mut child) = ffmpeg_child {
            let status = child.wait().map_err(|e| format!("ffmpeg wait: {e}"))?;
            if !status.success() {
                pb.finish_and_clear();
                drop(gop_tx);
                for w in workers {
                    let _ = w.join();
                }
                return Err(format!(
                    "ffmpeg exited with non-zero status: {status} \
                     (input {}/{}, after {} frames encoded)",
                    vi + 1,
                    video_paths.len(),
                    total_frames
                ));
            }
        }
    }

    // ── 12. Drain all pending results + trailing GOP ──────────────────
    // (Same logic as the single-file path — any remaining frames in the
    // final GOP buffer become the trailing GOP.)
    if !gop_frames.is_empty() {
        eprintln!(
            "\n[zmbc-encoder] trailing GOP: {} frames (less than interval {})",
            gop_frames.len(),
            interval_frames
        );
        let last_idx = probes.len() - 1;
        let (last_w, last_h) =
            per_input_scale[last_idx].unwrap_or((probes[last_idx].width, probes[last_idx].height));
        let k = gop_frames.len();
        let gop_start = abs_frame.saturating_sub(k);
        // per-GOP integer-zoom on the final input's trailing GOP.
        let (gop_w, gop_h, gop_frames) = seal_gop_zoom(
            gop_frames,
            probes[last_idx].width,
            probes[last_idx].height,
            per_input_pf[last_idx].bpp(),
            per_input_pf[last_idx].bpp_bytes(),
            zoom_palette,
            per_gop_zoom_base[last_idx],
            last_w,
            last_h,
        );
        // record the zoom decision for the report.
        gop_zoom_notes.push(if gop_w != last_w || gop_h != last_h {
            Some((
                probes[last_idx].width,
                probes[last_idx].height,
                gop_w,
                gop_h,
            ))
        } else {
            None
        });
        gop_tx
            .send((
                next_seq_to_encode,
                gop_w,
                gop_h,
                per_input_pf[last_idx],
                gop_frames,
                gop_audio,
                opus_timing_for(gop_start, k),
            ))
            .map_err(|_| "encode worker thread died".to_string())?;
        next_seq_to_encode += 1;
    } else {
        eprintln!();
    }

    // Signal workers that no more GOPs will arrive.
    drop(gop_tx);

    // Block until all submitted GOPs have been received and written.
    while next_seq_to_write < next_seq_to_encode {
        let (seq, res, f_count) = result_rx
            .recv()
            .map_err(|_| "encode worker thread died unexpectedly".to_string())?;
        pending_results.insert(seq, (res, f_count));

        while let Some((res, f_count)) = pending_results.remove(&next_seq_to_write) {
            let block = res?;
            // track per-GOP pixel format for header back-patch.
            has_any_per_gop_pf |= block.gop_pixel_format.is_some();
            footer
                .record_gop_block(&block)
                .map_err(|e| format!("footer record: {e}"))?;
            // wrap GOP in a GOP\0 chunk.
            let mut gop_bytes = Vec::new();
            block
                .write(&mut gop_bytes)
                .map_err(|e| format!("serialize GOP: {e}"))?;
            write_chunk(&mut writer, b"GOP\0", &gop_bytes)
                .map_err(|e| format!("write GOP chunk: {e}"))?;
            total_frames += f_count;
            gop_count += 1;
            next_seq_to_write += 1;

            pb.set_position(total_frames as u64);
            pb.set_message(format!("{} GOPs", gop_count));
        }
    }

    pb.finish_and_clear();
    for w in workers {
        let _ = w.join();
    }

    if total_frames == 0 {
        return Err(format!(
            "ffmpeg produced 0 video frames from {} input(s); \
             nothing to encode (corrupt or empty sources?)",
            video_paths.len()
        ));
    }

    eprintln!(
        "[zmbc-encoder] encoded {total_frames} frames across {gop_count} GOPs in {:.1}s",
        encode_start.elapsed().as_secs_f64()
    );

    // ── 14. Reconcile frame_count: back-patch the header's frame_count
    //     field with the actual count (was stamped as 0 = streaming
    //     sentinel at write time). Same logic as the reference path.
    //
    // **BufWriter flush ordering note:** `reconcile_written_frame_count`
    // opens a separate `File` handle on `output_path` to write the 4-byte
    // frame_count into the 36-byte header at offset `0x1B` (27). For
    // small outputs the entire file (unpatched header + GOPs) still
    // sits in this `BufWriter`'s ~8 KiB RAM buffer. If we don't flush
    // FIRST, the trailing `writer.flush()` below ends up dumping the
    // original unpatched header from RAM and overwriting the back-patched
    // bytes — the on-disk reader then sees `frame_count = 0`. Force the
    // flush BEFORE the out-of-band back-patch so the unpatched header is
    // safely on disk; subsequent flushes only append (footer) and never
    // re-touch offset 26.
    writer
        .flush()
        .map_err(|e| format!("flush before reconcile: {e}"))?;
    // Pass `0` as the declared frame count: the streaming path stamps
    // `0 = unknown` into the 36-byte header upfront, so we MUST trigger
    // `reconcile_written_frame_count`'s back-patch (it only writes the
    // actual count to disk when `declared != actual`; passing
    // `total_frames` here would falsely satisfy that check and leave the
    // header stuck at 0). The deferential `writer.flush()` above is also
    // kept so the BufWriter's RAM copy of the unpatched header is on
    // disk before the seek-and-patch step.
    //
    // **Belt-and-suspenders for the footer's `recorded_frame_count`:**
    // The streaming loop tracks `total_frames` independently of the
    // `FooterIndexTracker::recorded_frame_count` counter (which is normally
    // bumped per GOP via `FooterIndexTracker::record`). For some
    // configurations (notably `no_audio=true`, which exercises a slightly
    // different encode-and-write path) that counter can lag the true
    // count, leaving it stuck at 0 for single-GOP encodes. The
    // reconciler's `if actual == declared` short-circuit would then skip
    // the back-patch (returning `Ok(0)`) and the on-disk header stays at
    // 0. Force the counter here so the reconciler sees the true count
    // and writes it. This counter isn't part of any CRC — per-chunk CRCs
    // are hashed byte-by-byte from the underlying writes, not derived from
    // this counter.
    footer.recorded_frame_count = total_frames as u32;
    let actual_count = reconcile_written_frame_count(
        &mut writer,
        &mut footer,
        0,
        has_any_per_gop_pf, // /back-patch per-GOP pixel format flag when any GOP stamped
    )?;
    debug_assert_eq!(actual_count as usize, total_frames);

    // ── 15. Finalize the reserved §E.7 ZIDX chunk (rewritten in place) ──
    // Returns the number of padding bytes the reservation had to be
    // compacted by (0 = exact reservation). Surfaced in the --report HTML:
    // a nonzero value means the input's frame count was estimated (no
    // exact nb_frames), so the reservation was an upper bound, not exact.
    let zidx_compaction_bytes = footer
        .finalize(&mut writer)
        .map_err(|e| format!("footer finalize: {e}"))?;

    // ── 15b. Append META after the GOP stream (§E.7) ─────────────────
    // Readers compute the GOP stream end from the ZIDX entry sums, so the
    // META chunk lands just past the last GOP and is discoverable without
    // walking the GOPs. (Legacy files kept META right after the header; the
    // readers that locate META handle both placements.)
    if let Some(mc) = meta_content {
        if !mc.is_empty() {
            write_chunk(&mut writer, b"META", &mc).map_err(|e| format!("write META chunk: {e}"))?;
        }
    }
    writer.flush().map_err(|e| format!("flush output: {e}"))?;

    eprintln!(
        "Wrote {} ({}x{} @ {} = {:.4} Hz, {} frame(s){})",
        output_path,
        header_width,
        header_height,
        probe.framerate,
        probe.framerate.hz(),
        actual_count,
        if emit_footer { ", at-start index" } else { "" }
    );

    // ── 16. HTML report (optional, --from-video only) ────────────────
    // Lifted from `run_encode_from_video` verbatim — the report
    // surface is path-agnostic. `report::build_context` re-reads the
    // just-written `.zmbc` via `SeekableZmbcReader` and assembles the
    // full input/output/conversion/snapshot context.
    if let Some(rp) = report_path {
        let input = crate::report::InputStats {
            // The single-input JSON section is stamped with the canonical
            // first input's path; per-input probes captured earlier in
            // the loop are not surfaced in the report today. Switching to
            // `--concat`-style reports (one section per input) is a
            // follow-up.
            source_path: video_paths[0].clone(),
            container: probe.container.clone(),
            width: probe.width,
            height: probe.height,
            pixel_format_str: probe.pixel_format_str.clone(),
            pixel_format_zmbc: Some(probe.pixel_format),
            framerate_num: probe.framerate.num,
            framerate_den: probe.framerate.den,
            has_audio: probe.has_audio,
            audio_codec: probe.audio_codec.clone(),
            audio_sample_rate: probe.audio_sample_rate,
            audio_channels: probe.audio_channels,
            duration_secs: probe.duration_secs,
            total_bitrate: probe.total_bitrate,
            // Same honest-"None" stance as the main pack path: we
            // don't fabricate a source PAR from the output-side
            // heuristic. The output section's PAR row remains the
            // authoritative stamp from the .zmbc header. See the
            // parallel comment in main.rs for the future SAR-parse
            // upgrade path.
            display_aspect_ratio: None,
        };
        let mut ctx = crate::report::build_context(
            input,
            Path::new(output_path),
            encode_start.elapsed(),
            report_frames,
        )?;
        // stamp the encode-time zoom decisions onto the report (the
        // on-disk per-GOP stats can't tell a zoomed GOP from a natively
        // smaller-res GOP).
        ctx.per_gop_zoom = gop_zoom_notes;
        // §E.7: surface whether the ZIDX reservation had to be compacted
        // (estimate-only inputs — no exact nb_frames). 0 renders no note.
        ctx.zidx_compaction_bytes = Some(zidx_compaction_bytes);
        let html = crate::report::render_report_html(&ctx);
        std::fs::write(rp, html).map_err(|e| format!("write report {rp}: {e}"))?;
        let bytes = std::fs::metadata(rp).map(|m| m.len()).unwrap_or(0);
        eprintln!(
            "Wrote {rp} (HTML report: {} capture(s), {:.1} KiB)",
            ctx.snapshots.len(),
            bytes as f64 / 1024.0
        );
        // mirror the report's HTML Per-GOP table in the terminal —
        // each GOP's resolution + pixel format (from its own lead-in),
        // useful for heterogeneous variants concat without opening the
        // HTML. Empty when the file has no per-GOP stats.
        let per_gop_summary = crate::report::render_per_gop_terminal_summary(
            &ctx.output.per_gop_stats,
            &ctx.per_gop_zoom,
        );
        if !per_gop_summary.is_empty() {
            eprintln!("{per_gop_summary}");
        }
    }

    // ── 17. Thumbnails (optional, all --from-video modes) ────────────
    // per-GOP AVIF grid + layout.json + card thumbnail, generated
    // from the just-written `.zmbc` so the encode step produces all
    // mandatory data. `thumbgrid_path` is already resolved to a concrete
    // path by the dispatch (bare form derives
    // `<output-stem>-thumbgrid.avif`; folder outputs derive per-input).
    if let Some(tg) = thumbgrid_path {
        let card_path = crate::pack::derive_card_thumbnail_path(output_path);
        crate::thumbgrid::emit_thumbnails(output_path, Some(tg), &card_path)?;
    }

    Ok(())
}

/// Spawn `ffmpeg` with stdout piped to a `rawvideo` stream.
///
/// For pal8 sources, the prebuilt palette PNG (`palette_png_path`,
/// written earlier by [`crate::extract_pal8_palette_raw`]) is fed as
/// the second input and the `paletteuse` filter is applied to
/// re-quantize the source into EXACTLY those 256 colors. The remap
/// to the luma-sorted palette happens client-side in [`stream_read_frames`].
///
/// `stderr` is inherited (goes to the operator's terminal) so ffmpeg
/// error messages surface directly. The main thread's
/// `child.wait()` + non-zero-status check catches failures.
fn spawn_ffmpeg_video_pipe(
    video_path: &str,
    pixel_format: PixelFormat,
    scale_target: Option<(u16, u16)>,
    palette_png_path: Option<&Path>,
    // currently unused per the corollary rationale in the
    // function body — ffmpeg's `-vsync passthrough` is incompatible
    // with the previous `-r num/den` framerate coercion (ffmpeg 5+
    // rejects the combination; see corollary below). The `_` prefix
    // silences the `#[warn(unused_variables)]` lint on `cargo clippy
    // -D warnings`. All call sites forward `Some(...)`.
    _target_framerate: Option<(u32, u32)>,
) -> Result<Child, String> {
    let pix_arg = pixel_format_to_ffmpeg_pix_arg(pixel_format);

    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        // `-vsync 0` (= `-fps_mode passthrough` in ffmpeg 5+)
        // is applied BEFORE the first `-i` so ffmpeg's rawvideo pipe
        // passes through each input's exact `nb_read_packets`
        // decoded frames without any CFR duplication of the last
        // frame. Without this, ffmpeg duplicates the last video
        // frame whenever the MKV container's duration field slightly
        // exceeds the video track's last-decoded-PTS (a common
        // chunked-muxed-audio artifact) — observed in
        // `avi-zmbc/stuff-concat-opus160.zmbc` as a +2 frame drift
        // (3838 = 1469 + 2367 + 2). The previous `-vsync 0` spelling
        // is supported by ffmpeg ≥ 4.x (DEPS.md); the modern
        // `-fps_mode passthrough` is an alias in ffmpeg 5+. Both
        // spellings sit "before -i" per the ffmpeg global-option
        // resolution rules; older deployments that rejected
        // `-fps_mode` still accept `-vsync 0`, so this is the
        // cross-version spelling here.
        .args(["-vsync", "0"])
        .args(["-i", video_path])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .stdin(Stdio::null());

    // corollary: the previous per-input framerate coercion
    // (`-r num/den` AFTER `-i`) is now incompatible with the
    // passthrough sync mode enabled above — ffmpeg 5+ rejects the
    // combination with "One of -r/-fpsmax was specified together a
    // non-CFR -vsync/-fps_mode. This is contradictory." and exits
    // 234 (verified on host ffmpeg 8.0.1 via the regression
    // test `e2e_concat_non_integer_fps_avoids_frame_drift`). Each
    // input now flows through at its native PTS rate; the output
    // `.zmbc` keeps the first input's `framerate` as the header's
    // stated rate (preserving the pre-contract for single-rate
    // callers) while GOP blocks carry their own per-input PTS
    // cadence.
    //
    // Effect on `--loose-concat`: inputs with mismatched framerates
    // are not actively coerced to the first input's rate via
    // duplicate/drop — the source rate is preserved end-to-end. For
    // the canonical use case (e.g. a folder of 60fps DOSBox
    // recordings), `validate_concat_inputs` rejects mismatched rates
    // up front and the strict-mode validation re-pads the output
    // header from the first probe. For the relaxed-mode case the
    // operator accepts variable-rate concatenation in exchange for
    // the frame-count exactness the fix provides — which is
    // strictly better than the prior +2 drift on opus-concat
    // artifacts. The `target_framerate` parameter is preserved (and
    // always `Some(_)` per the call sites) for documentation and so
    // a future per-frame resampler (`-vf fps=num/den`) can pick up
    // the loose-concat freedom without re-plumbing the signature.

    if pixel_format == PixelFormat::Pal8 {
        let palette_path = palette_png_path.ok_or_else(|| {
            "pal8 requires a palette PNG path (call extract_pal8_palette_raw first)".to_string()
        })?;
        if let Some((sw, sh)) = scale_target {
            // Scale BEFORE paletteuse so the palette is applied to
            // the downscaled pixels.
            let filter = format!(
                "[0:v]scale={sw}:{sh}:flags=neighbor[scaled];[scaled][1:v]paletteuse=dither=none[out]"
            );
            cmd.args(["-i", &palette_path.to_string_lossy()])
                .args(["-an", "-filter_complex", &filter, "-map", "[out]"])
                .args(["-f", "rawvideo", "-pix_fmt", pix_arg])
                .stdout(Stdio::piped())
                .arg("-");
        } else {
            cmd.args(["-i", &palette_path.to_string_lossy()])
                .args([
                    "-an",
                    "-filter_complex",
                    "[0:v][1:v]paletteuse=dither=none[out]",
                    "-map",
                    "[out]",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    pix_arg,
                ])
                .stdout(Stdio::piped())
                .arg("-");
        }
    } else if let Some((sw, sh)) = scale_target {
        cmd.args([
            "-vf",
            &format!("scale={sw}:{sh}:flags=neighbor"),
            "-an",
            "-f",
            "rawvideo",
            "-pix_fmt",
            pix_arg,
        ])
        .stdout(Stdio::piped())
        .arg("-");
    } else {
        cmd.args(["-an", "-f", "rawvideo", "-pix_fmt", pix_arg])
            .stdout(Stdio::piped())
            .arg("-");
    }

    eprintln!("[zmbc-encoder] ffmpeg cmd: {:?}", cmd);
    cmd.spawn()
        .map_err(|e| format!("failed to spawn ffmpeg: {e}. Is 'ffmpeg' on PATH?"))
}

/// Reader-thread body: read `frame_size` bytes at a time from
/// `ffmpeg.stdout`, drop any decoder-inserted suffix (e.g. the 1024-byte
/// palette plane pal8 rawvideo appends), apply the pal8 remap (if any) to
/// the pixel bytes, and send the trimmed frame over `tx`. On EOF, drop
/// `tx` (closes the channel — the main thread's `recv()` returns `Err`).
/// On read error, send the error then drop `tx`.
///
/// The channel is bounded to 1 (see the spawning call site) so
/// `tx.send(...)` blocks until the main thread receives. This is the
/// backpressure mechanism — if the main thread is slow at encoding a
/// GOP, ffmpeg's stdout buffer (~64 KiB on Linux) fills up, ffmpeg's
/// stdout write blocks, and ffmpeg stalls until the main thread
/// catches up.
fn stream_read_frames(
    mut stdout: std::process::ChildStdout,
    frame_size: usize,
    pixel_bytes: usize,
    pal8_remap: Option<[u8; 256]>,
    tx: mpsc::SyncSender<Result<Vec<u8>, String>>,
) {
    assert!(
        pixel_bytes <= frame_size,
        "pixel_bytes ({pixel_bytes}) cannot exceed frame_size ({frame_size})"
    );
    let mut buf = vec![0u8; frame_size];
    loop {
        // Fill `buf` from stdout. read_exact returns Ok(()) when the
        // buffer is full; any other outcome is terminal.
        match stdout.read_exact(&mut buf) {
            Ok(()) => {
                // Trim the decoder suffix before touching the pixels.
                // For pal8 rawvideo, ffmpeg appends a 1024-byte palette
                // plane after the pixel data; the encoder only wants the
                // pixel plane.
                let mut frame = buf[..pixel_bytes].to_vec();

                // Apply the pal8 luma-sort remap in place if we have
                // one. The encoder writes the SORTED palette at every
                // keyframe boundary, so each raw 8-bit frame's indices
                // must reference the sorted palette's positions — not
                // the original (pre-sort) positions. Lossless: the
                // remap is a permutation of `[0, 256)`.
                if let Some(ref remap) = pal8_remap {
                    for byte in frame.iter_mut() {
                        *byte = remap[*byte as usize];
                    }
                }
                if tx.send(Ok(frame)).is_err() {
                    // Receiver dropped — main thread is gone.
                    return;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                // Clean EOF: ffmpeg closed stdout. Drop `tx` by
                // returning; the main thread's `recv()` returns `Err`.
                return;
            }
            Err(e) => {
                // Pipe read failure: surface the error to the main
                // thread, then drop `tx`.
                let _ = tx.send(Err(format!("ffmpeg stdout read: {e}")));
                return;
            }
        }
    }
}

/// per-GOP integer-zoom decision at GOP seal time.
///
/// When `zoom_base` is `Some` (this input is an ambiguous DOS
/// resolution — e.g. 640×400 — that is also an integer multiple of a
/// smaller DOS base), EVERY frame of the GOP is examined via
/// [`gop_integer_zoom_factor`] — no sampling — and if a strict majority
/// of the non-solid frames confirm an integer zoom factor whose base
/// dims equal the DOS candidate, the whole GOP is downscaled
/// nearest-neighbour to that base. Solid-intro GOPs abstain and keep
/// `default_w × default_h`; native-content GOPs keep them too. The
/// caller then encodes the returned frames at the returned dims, which
/// the unconditional per-GOP `gop_width`/`gop_height` lead-in stamps on
/// the block (the header carries the source/max dims, and the
/// FLAG_HAS_PER_GOP_VARIANTS meta-bit is set so verify/decoders know
/// dims may vary).
///
/// `frames` are raw pixels in the stream's own layout (`bpp` bytes per
/// pixel, `palette` for pal8); both the ffmpeg pipe and the native ZMBV
/// reader produce this contract, so the two paths share the decision.
#[allow(clippy::too_many_arguments)]
fn seal_gop_zoom(
    frames: Vec<Vec<u8>>,
    src_w: u16,
    src_h: u16,
    bpp: u8,
    bpp_bytes: usize,
    palette: Option<[u8; 768]>,
    zoom_base: Option<(u16, u16)>,
    default_w: u16,
    default_h: u16,
) -> (u16, u16, Vec<Vec<u8>>) {
    let Some((base_w, base_h)) = zoom_base else {
        return (default_w, default_h, frames);
    };
    let Some(n) = gop_integer_zoom_factor(
        &frames,
        src_w as usize,
        src_h as usize,
        bpp,
        palette.as_ref(),
    ) else {
        return (default_w, default_h, frames);
    };
    let n = n as u16;
    // Only accept a zoom whose base dims are the DOS candidate (and a
    // known DOS resolution) — a 4× vote on flat 640×400 content would
    // otherwise rescale to 160×100, a size no capture uses.
    if n < 2 || !src_w.is_multiple_of(n) || !src_h.is_multiple_of(n) {
        return (default_w, default_h, frames);
    }
    let (bw, bh) = (src_w / n, src_h / n);
    if (bw, bh) != (base_w, base_h) || !is_dos_resolution(bw, bh) {
        return (default_w, default_h, frames);
    }
    eprintln!(
        "[zmbc-encoder] GOP zoom ({n}×): {src_w}x{src_h} → {bw}x{bh} (nearest-neighbour, {} frame(s))",
        frames.len()
    );
    let scaled: Vec<Vec<u8>> = frames
        .into_iter()
        .map(|f| {
            crate::native_avi::nearest_neighbor_resize_raw(&f, src_w, src_h, bpp_bytes, bw, bh)
        })
        .collect();
    (bw, bh, scaled)
}

#[cfg(test)]
mod tests {
    use super::reserved_zidx_entries;
    use crate::ffmpeg::VideoProbe;
    use zmbc_core::{Framerate, PixelFormat};

    fn probe(frame_count: Option<u64>, duration_secs: f64) -> VideoProbe {
        VideoProbe {
            width: 320,
            height: 200,
            framerate: Framerate { num: 30, den: 1 },
            frame_count,
            pixel_format: PixelFormat::Xrgb8888,
            has_audio: false,
            audio_sample_rate: 0,
            audio_channels: 0,
            container: None,
            pixel_format_str: None,
            duration_secs,
            total_bitrate: None,
            audio_codec: None,
        }
    }

    /// Exact native/ffprobe counts reserve EXACTLY the GOP layout — no
    /// safety margin, so `finalize` writes the ZIDX in place with no tail
    /// compaction. 600 frames @ interval 255 → ceil(600/255) = 3 GOPs.
    #[test]
    fn exact_count_reserves_exact_gop_layout() {
        let probes = vec![probe(Some(600), 20.0)];
        assert_eq!(reserved_zidx_entries(&probes, 255), 3);
        assert_eq!(reserved_zidx_entries(&probes, 100), 6);
    }

    /// Concat: each input's GOP count is ceil(frames/interval), summed
    /// across inputs (per-input boundary flushes are already covered by
    /// each input's own ceil). 100 + 100 frames @ interval 30 → 4 + 4.
    #[test]
    fn concat_sums_per_input_gop_counts() {
        let probes = vec![probe(Some(100), 4.0), probe(Some(100), 4.0)];
        assert_eq!(reserved_zidx_entries(&probes, 30), 8);
    }

    /// A single-input estimate (no exact count) gets +1 GOP of safety
    /// margin: 90 estimated frames @ interval 30 → ceil(90/30) = 3, +1.
    #[test]
    fn estimated_count_gets_one_gop_margin() {
        let probes = vec![probe(None, 3.0)]; // 3.0 s @ 30 fps = 90 frames
        assert_eq!(reserved_zidx_entries(&probes, 30), 4);
    }

    /// The estimate (duration × fps) is only a fallback when no exact
    /// count is present: an exact count that disagrees with the duration
    /// estimate wins (the native chunk count is authoritative).
    #[test]
    fn exact_count_wins_over_duration_estimate() {
        // duration says 60 frames, exact count says 90 → 90 @ interval 30 = 3.
        let probes = vec![probe(Some(90), 2.0)];
        assert_eq!(reserved_zidx_entries(&probes, 30), 3);
    }

    /// Regression: a duration estimate inflated by a longer audio stream
    /// must not override a correct, smaller exact video count. The Opus
    /// e2e clip has 30 video frames but a copied audio stream whose
    /// duration implies ~2498 frames — reserving 228 GOPs instead of 3.
    #[test]
    fn exact_count_wins_over_inflated_duration_estimate() {
        let probes = vec![probe(Some(30), 100.0)]; // duration implies 3000 frames
        assert_eq!(reserved_zidx_entries(&probes, 11), 3);
    }

    /// Zero-duration unknown sources still floor at 1 GOP (never 0).
    #[test]
    fn unknown_source_floors_at_one_gop() {
        let probes = vec![probe(None, 0.0)];
        assert_eq!(reserved_zidx_entries(&probes, 30), 2); // 0 → 1 frame → 1 GOP + 1 margin
        assert_eq!(reserved_zidx_entries(&probes, 255), 2);
    }

    /// Empty input list floors at 1 (single-file path with no probes).
    #[test]
    fn empty_probe_list_floors_at_one() {
        assert_eq!(reserved_zidx_entries(&[], 30), 1);
    }
}
