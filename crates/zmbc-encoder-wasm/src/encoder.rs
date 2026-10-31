//! AVI → .zmbc conversion pipeline.
//!
//! Takes raw AVI bytes, demuxes video + audio chunks, decodes ZMBV frames,
//! re-encodes as .zmbc with GOP-atomic video + per-frame FLAC audio.

use std::io::Cursor;
use zmbc_avi::avi::{self, AviReader};
use zmbc_avi::zoom::{
    detect_zoom, gop_integer_zoom_factor, is_dos_resolution, is_plausible_zoom_base,
};
use zmbc_core::chunk::write_chunk;
use zmbc_core::{
    compute_pcm_frame_offsets, cumulative_samples, raw_to_rgba, resample_bilinear, AudioCodec,
    CompressionType, Framerate, GopAudioStream, GopBlock, GopOpusPackets, GopTimeAudio,
    GopVideoStream, PixelFormat, ZmbzEncoder,
};
use zmbv_decoder::Decoder;

use crate::thumbgrid::{
    compose_grid_avif, compose_poster_avif, sampled_gop_indices, CELL_H, CELL_W, POSTER_H, POSTER_W,
};

/// AVIF artifacts rendered *during* the encode pass, so the caller never has
/// to re-parse the finished `.zmbc` to build them. Either field is `None`
/// when the corresponding render failed (best-effort — never fails the
/// encode) or when there was nothing to render.
#[derive(Default)]
pub struct CapturedGrid {
    /// 8-column AVIF contact sheet (one 160×120 cell per sampled GOP).
    pub thumbgrid: Option<Vec<u8>>,
    /// 320×240 AVIF browse-card poster (GOP 0's keyframe).
    pub poster: Option<Vec<u8>>,
}

/// Accumulates sampled GOP keyframe cells + the GOP-0 poster while the
/// encoder seals GOPs, then composes the AVIF artifacts once at the end.
struct GridCapture {
    sampled: Vec<u32>,
    next: usize,
    cells: Vec<Vec<u8>>,
    poster: Option<Vec<u8>>,
}

impl GridCapture {
    fn new(gop_count: u32) -> Self {
        let sampled = sampled_gop_indices(gop_count);
        Self {
            sampled,
            next: 0,
            cells: Vec::new(),
            poster: None,
        }
    }

    /// Record a sealed GOP's keyframe. `keyframe` is the raw first frame of
    /// the GOP at `w×h` in `bpp` layout (already zoom-downscaled, so the
    /// cells match what the container stores); `palette` is the 768-byte
    /// PAL8 palette or an all-zero placeholder for non-paletted formats.
    fn observe(
        &mut self,
        gop_idx: u32,
        w: u16,
        h: u16,
        bpp: u8,
        keyframe: &[u8],
        palette: &[u8; 768],
    ) {
        if gop_idx == 0 {
            let px = raw_to_rgba(keyframe, bpp, palette);
            self.poster = Some(resample_bilinear(
                &px, w as u32, h as u32, POSTER_W, POSTER_H,
            ));
        }
        if self.next < self.sampled.len() && self.sampled[self.next] == gop_idx {
            let px = raw_to_rgba(keyframe, bpp, palette);
            self.cells
                .push(resample_bilinear(&px, w as u32, h as u32, CELL_W, CELL_H));
            self.next += 1;
        }
    }

    /// Best-effort AVIF composition — a render failure yields `None` rather
    /// than aborting an otherwise-good encode.
    fn finish(self) -> CapturedGrid {
        CapturedGrid {
            thumbgrid: (!self.cells.is_empty())
                .then(|| compose_grid_avif(&self.cells).ok())
                .flatten(),
            poster: self
                .poster
                .as_deref()
                .and_then(|p| compose_poster_avif(p).ok()),
        }
    }
}

/// Canonical Opus sample rate. Sources at any other rate are
/// resampled to this before packetisation, matching the native encoder.
pub(crate) const OPUS_SAMPLE_RATE: u32 = 48000;

/// Options for the AVI → .zmbc conversion.
pub struct EncodeOptions {
    pub compression: CompressionType,
    pub zstd_level: i32,
    pub zlib_level: i32,
    pub gop_size: u32,
    /// Audio codec for the output file: `Flac` (default, encoded in wasm by
    /// `flacenc`) or `Opus` (raw packets pre-encoded by the browser's
    /// `AudioEncoder` and supplied via [`OpusGopsInput`]).
    pub audio_codec: AudioCodec,
    /// FLAC compression effort (0–8). FLAC remains lossless at every level.
    pub flac_level: u8,
    /// Metadata entries to write into the META chunk.
    /// Each entry is a `(key, value)` pair stored as `key=value\0` in the chunk.
    pub metadata: Vec<(String, String)>,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            compression: CompressionType::Zlib,
            zstd_level: 19,
            zlib_level: 6,
            gop_size: 255,
            audio_codec: AudioCodec::Flac,
            flac_level: 5,
            metadata: Vec::new(),
        }
    }
}

/// One GOP's worth of raw Opus packets, as pre-encoded by the browser's
/// WebCodecs `AudioEncoder` (libopus cannot compile to wasm32, so the
/// packetisation happens in JS and only the finished packets cross the
/// boundary).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpusGop {
    /// Samples per channel this GOP's audio covers **at 48 kHz** — the
    /// timeline span of its video frames. Must equal the packet table's
    /// `gop_audio_samples`.
    pub samples: u32,
    /// Concatenated raw Opus packets (no Ogg container, no OpusHead).
    pub packets: Vec<u8>,
    /// Per-packet byte lengths — the `GopOpusPackets::packet_lens`.
    pub packet_lens: Vec<u16>,
}

/// Per-GOP Opus packets for a whole file, supplied by the JS caller when
/// `EncodeOptions::audio_codec` is [`AudioCodec::Opus`].
///
/// The packet tables must be pre-sized with
/// [`GopOpusPackets::packets_for_span`]: libopus delays its output by
/// `pre_skip`, so a GOP needs `ceil((samples + pre_skip) / 960)` packets for
/// its own tail to leave the encoder. `GopOpusPackets::accepts_packet_count`
/// also accepts the legacy `ceil(samples / 960)` count so old callers keep
/// working, at the cost of a click at GOP boundaries.
#[derive(Clone, Debug, Default)]
pub struct OpusGopsInput {
    /// Opus encoder delay (pre-skip) in samples at 48 kHz, from the
    /// `AudioEncoder` config's `decoderConfig.description` OpusHead
    /// (byte offset 12, u16 LE). Decoders discard this many samples once
    /// from the head of each GOP's accumulated packet stream.
    pub pre_skip: u16,
    /// Source audio sample rate (the AVI's WAVEFORMATEX rate, before
    /// resampling — callers must pre-resample in JS when the source differs
    /// from 48 kHz, because libopus encodes at 48 kHz only).
    pub source_sample_rate: u32,
    /// Source channel count (1 or 2).
    pub channels: u8,
    /// One entry per GOP, in order.
    pub gops: Vec<OpusGop>,
}

impl OpusGopsInput {
    /// Structural validation against an expected GOP frame layout.
    ///
    /// Checks what can be known before any video frame is decoded: the
    /// channel count, the source rate, per-GOP packet-table well-formedness
    /// (count vs `samples + pre_skip`, non-zero packets) and that the per-GOP
    /// sample spans exactly tile the file's audio timeline. Video-frame-count
    /// agreement (`gops.len()` vs `ceil(total_frames / gop_size)`) is checked
    /// at encode time against the pass-1 count, since zero-length frame
    /// chunks change it.
    pub fn validate(
        &self,
        total_frames: u32,
        gop_size: u32,
        framerate: Framerate,
    ) -> Result<(), String> {
        if self.channels != 1 && self.channels != 2 {
            return Err(format!(
                "OpusAudioInput: unsupported channel count {} (only 1 or 2)",
                self.channels
            ));
        }
        if self.source_sample_rate == 0 {
            return Err("OpusAudioInput: source_sample_rate must be non-zero".into());
        }
        if self.gops.is_empty() {
            return Err(
                "OpusAudioInput: no GOPs supplied — the AVI carries audio, so at least \
                 one GOP of packets is required"
                    .into(),
            );
        }
        let gop_size = gop_size.max(1) as usize;
        let mut frame = 0usize;
        for (i, gop) in self.gops.iter().enumerate() {
            if gop.samples == 0 {
                return Err(format!("OpusAudioInput: GOP {i} has samples = 0"));
            }
            if gop.packet_lens.is_empty() {
                return Err(format!("OpusAudioInput: GOP {i} has an empty packet table"));
            }
            if gop.packets.is_empty() {
                return Err(format!(
                    "OpusAudioInput: GOP {i} has an empty packet payload"
                ));
            }
            let total: usize = gop.packet_lens.iter().map(|&l| l as usize).sum();
            if total != gop.packets.len() {
                return Err(format!(
                    "OpusAudioInput: GOP {i} packet lens sum to {total} bytes but the \
                     payload carries {}",
                    gop.packets.len()
                ));
            }
            if gop.packet_lens.contains(&0) {
                return Err(format!(
                    "OpusAudioInput: GOP {i} packet table contains a zero-length packet"
                ));
            }
            if !GopOpusPackets::accepts_packet_count(
                gop.packet_lens.len(),
                gop.samples as usize,
                self.pre_skip,
            ) {
                return Err(format!(
                    "OpusAudioInput: GOP {i} has {} packets for {} samples \
                     (pre_skip {}); expected {} — size tables with \
                     GopOpusPackets::packets_for_span(samples, pre_skip)",
                    gop.packet_lens.len(),
                    gop.samples,
                    self.pre_skip,
                    GopOpusPackets::packets_for_span(gop.samples as usize, self.pre_skip)
                ));
            }
            // The GOP's timeline span must match ceil(frames/gop_size) tiling.
            let frames_in_gop =
                ((frame + gop_size).min(total_frames as usize)).saturating_sub(frame);
            let expected = cumulative_samples(frame + frames_in_gop, framerate, OPUS_SAMPLE_RATE)
                .saturating_sub(cumulative_samples(frame, framerate, OPUS_SAMPLE_RATE));
            if gop.samples as usize != expected {
                return Err(format!(
                    "OpusAudioInput: GOP {i} declares {s} samples but frames \
                     [{f}, {e}) span {expected} at 48 kHz",
                    s = gop.samples,
                    f = frame,
                    e = frame + frames_in_gop,
                ));
            }
            frame += frames_in_gop;
        }
        Ok(())
    }

    /// The [`GopAudioStream`] + [`GopOpusPackets`] table for GOP `idx`.
    /// The concatenated packets are stored raw — no zlib/zstd wrapper.
    pub fn gop_audio_stream(&self, idx: usize) -> Option<(GopAudioStream, GopOpusPackets)> {
        let gop = self.gops.get(idx)?;
        if gop.samples == 0 || gop.packets.is_empty() {
            return None;
        }
        Some((
            GopAudioStream {
                gop_audio_compressed: gop.packets.len() as u32,
                gop_audio_uncompressed: gop.samples * 2 * u32::from(self.channels),
                gop_audio_payload: gop.packets.clone(),
            },
            GopOpusPackets {
                pre_skip: self.pre_skip,
                gop_audio_samples: gop.samples,
                packet_lens: gop.packet_lens.clone(),
            },
        ))
    }
}

/// Defensive invariant: the number of GOPs actually sealed and
/// written must equal the reserved ZIDX entry count
/// (`ceil(total_frames / gop_size)`). Every one of the `total_frames`
/// frames belongs to exactly one GOP (greedy full flushes + the trailing
/// partial GOP), so a mismatch means the pass-1 count and the GOP seal
/// sites have drifted apart — a silent wrong-sized index (zero-padded or
/// truncated) would otherwise be written and only break at decode time.
/// Extracted as a pure check so it is unit-testable without running the
/// encode pipeline.
fn check_gop_count_invariant(
    written_gops: usize,
    reserved_gops: u32,
    total_frames: u32,
    gop_size: u32,
) -> Result<(), String> {
    if written_gops as u32 == reserved_gops {
        return Ok(());
    }
    Err(format!(
        "ZIDX reservation invariant violated: sealed {written_gops} GOP(s) but reserved \
         {reserved_gops} for {total_frames} frames @ gop_size {gop_size} — the pass-1 frame \
         count and the GOP seal sites must agree (encode bug)"
    ))
}

/// Convert a complete AVI file buffer (containing a ZMBV video stream) to
/// a .zmbc buffer.
///
/// Uses a streaming GOP pipeline: only one GOP's worth of decoded frames
/// is held in WASM heap at any time, instead of decoding all frames before
/// re-encoding. This reduces peak memory from `N × frame_bytes` to
/// `K × frame_bytes + overhead` where K = GOP size (default 255).
///
/// `progress_callback` is called after each GOP with a fraction 0.0–1.0
/// and that GOP's compressed bitrate in kbps (bits written for the GOP
/// over its media duration; the initial pre-work tick passes 0.0).
#[allow(dead_code)] // wasm-bindgen callers live in lib.rs; kept for in-crate tests
pub fn encode_avi(
    avi_bytes: &[u8],
    options: &EncodeOptions,
    progress_callback: Option<&mut dyn FnMut(f64, f64)>,
) -> Result<Vec<u8>, String> {
    encode_avi_with_opus(avi_bytes, options, None, progress_callback)
}

/// Convert a complete AVI file buffer to .zmbc, with externally pre-encoded
/// Opus packets.
///
/// When `options.audio_codec` is [`AudioCodec::Opus`], `opus_input` carries
/// one packet table per GOP, pre-encoded by the browser's WebCodecs
/// `AudioEncoder` (see [`OpusGopsInput`]). The FLAC path (`audio_codec` =
/// [`AudioCodec::Flac`]) ignores it and encodes audio in wasm as before.
pub fn encode_avi_with_opus(
    avi_bytes: &[u8],
    options: &EncodeOptions,
    opus_input: Option<&OpusGopsInput>,
    progress_callback: Option<&mut dyn FnMut(f64, f64)>,
) -> Result<Vec<u8>, String> {
    Ok(encode_avi_with_opus_captured(avi_bytes, options, opus_input, progress_callback, false)?.0)
}

/// Same as [`encode_avi_with_opus`], but when `capture_grid` is true it also
/// renders the AVIF thumbgrid + poster *during* the encode pass (from the
/// already-decoded keyframes) and returns them alongside the `.zmbc` bytes,
/// so the caller needs no second pass over the finished file.
pub fn encode_avi_with_opus_captured(
    avi_bytes: &[u8],
    options: &EncodeOptions,
    opus_input: Option<&OpusGopsInput>,
    progress_callback: Option<&mut dyn FnMut(f64, f64)>,
    capture_grid: bool,
) -> Result<(Vec<u8>, CapturedGrid), String> {
    encode_avis_with_opus_captured(
        &[avi_bytes],
        options,
        opus_input,
        progress_callback,
        capture_grid,
    )
}

/// One input AVI after the cheap first pass: everything the header and the
/// streaming pass need to know about it.
struct InputPlan {
    w: u16,
    h: u16,
    framerate: Framerate,
    pixel_format: PixelFormat,
    total_frames: u32,
    zoom_base: Option<(u16, u16)>,
    audio_info: Option<avi::AudioInfo>,
    has_audio: bool,
    pcm_data: Vec<u8>,
    pcm_offsets: Vec<(usize, usize)>,
}

/// Concatenate several ZMBV AVIs into one `.zmbc`, in the order given.
///
/// Each input starts its own GOP, so a GOP never spans two video modes: its
/// block carries the input's own resolution (and pixel format / framerate when
/// those differ between inputs). The header states the largest resolution and
/// the first input's pixel format and framerate. Audio is one stream for the
/// whole file, so every input must have the same audio layout (or none at all).
/// With one input this is exactly the single-AVI encode.
///
/// For Opus, `opus_input.gops` is the concatenation of every input's per-GOP
/// packet tables, in input order.
pub fn encode_avis_with_opus_captured(
    avis: &[&[u8]],
    options: &EncodeOptions,
    opus_input: Option<&OpusGopsInput>,
    mut progress_callback: Option<&mut dyn FnMut(f64, f64)>,
    capture_grid: bool,
) -> Result<(Vec<u8>, CapturedGrid), String> {
    if avis.is_empty() {
        return Err("no input AVI files".into());
    }
    let gop_size_usize = options.gop_size.max(1) as usize;

    // Initial tick so the bar leaves 0% immediately, before the first pass.
    // Second argument: no GOP has been written yet, so 0.0 kbps.
    if let Some(ref mut cb) = progress_callback {
        cb(0.01, 0.0);
    }

    // ── 1–5. Per-input analysis ──────────────────────────────────────────
    let mut plans: Vec<InputPlan> = Vec::with_capacity(avis.len());
    for (input_idx, avi_bytes) in avis.iter().enumerate() {
        let label = if avis.len() > 1 {
            format!("input {}: ", input_idx + 1)
        } else {
            String::new()
        };
        plans.push(plan_input(avi_bytes, options).map_err(|e| format!("{label}{e}"))?);
    }
    let first = &plans[0];

    // Audio is a single stream for the file: layouts must agree.
    for (i, plan) in plans.iter().enumerate().skip(1) {
        let (a, b) = (&first.audio_info, &plan.audio_info);
        let same = first.has_audio == plan.has_audio
            && match (a, b) {
                (Some(a), Some(b)) => {
                    a.sample_rate == b.sample_rate
                        && a.channels == b.channels
                        && a.bits_per_sample == b.bits_per_sample
                }
                (None, None) => true,
                _ => !first.has_audio && !plan.has_audio,
            };
        if !same {
            return Err(format!(
                "input {}: audio layout differs from input 1 (sample rate, channels, or \
                 presence of audio); every input must match",
                i + 1
            ));
        }
    }

    let total_frames: u32 = plans.iter().map(|p| p.total_frames).sum();
    let total_gops: u32 = plans
        .iter()
        .map(|p| (p.total_frames as usize).div_ceil(gop_size_usize) as u32)
        .sum();
    let framerate = first.framerate;
    let pixel_format = first.pixel_format;
    let max_w = plans.iter().map(|p| p.w).max().unwrap_or(first.w);
    let max_h = plans.iter().map(|p| p.h).max().unwrap_or(first.h);
    let per_gop_pixel_format = plans.iter().any(|p| p.pixel_format != pixel_format);
    let per_gop_rate = plans
        .iter()
        .any(|p| p.framerate.num != framerate.num || p.framerate.den != framerate.den);

    // ── Audio codec decision (shared by all inputs) ──────────────────────
    // The requested output codec comes from `options.audio_codec`: `Flac`
    // (default) is encoded in wasm by `flacenc`; `Opus` consumes the
    // browser-pre-encoded Opus packets from `opus_input`. When the AVI has
    // no audio stream at all, any requested codec is moot — the file encodes
    // with `AudioCodec::None`.
    let has_audio = first.has_audio;
    let opus_input = if has_audio {
        opus_input
    } else {
        if options.audio_codec == AudioCodec::Opus && opus_input.is_some() {
            return Err(
                "audio_codec = Opus was requested but the AVI carries no audio stream".into(),
            );
        }
        None
    };
    let audio_codec = match (options.audio_codec, has_audio) {
        (AudioCodec::Opus, true) => AudioCodec::Opus,
        (_, true) => AudioCodec::Flac,
        (_, false) => AudioCodec::None,
    };
    if audio_codec == AudioCodec::Opus {
        let inp = opus_input.expect("has_audio implies opus_input present for Opus");
        if inp.gops.len() != total_gops as usize {
            return Err(format!(
                "OpusAudioInput: {} GOP packet table(s) supplied but the pass-1 count \
                 is {} GOP(s) for {total_frames} frames @ gop_size {}",
                inp.gops.len(),
                total_gops,
                options.gop_size,
            ));
        }
        // Validate each input's slice of the tables against its own framerate.
        let mut gop_at = 0usize;
        for plan in &plans {
            let n = (plan.total_frames as usize).div_ceil(gop_size_usize);
            let slice = OpusGopsInput {
                gops: inp.gops[gop_at..gop_at + n].to_vec(),
                ..inp.clone()
            };
            slice.validate(plan.total_frames, options.gop_size, plan.framerate)?;
            gop_at += n;
        }
        eprintln!(
            "[encoder-wasm] Opus audio: {} pre-encoded GOP packet table(s), \
             pre_skip {} @ {} Hz from {} Hz",
            inp.gops.len(),
            inp.pre_skip,
            OPUS_SAMPLE_RATE,
            inp.source_sample_rate,
        );
    }

    // ── Streaming GOP encode ─────────────────────────────────────────────
    // Frames are decoded one at a time, collected per GOP, and each GOP is
    // encoded as soon as it is full. Only one GOP's worth of decoded pixel
    // data lives in memory at any moment.

    // In-pass thumbgrid capture. The sampled GOP indices are known up front
    // (total_frames was counted in pass 1), so each sealed GOP's keyframe is
    // grabbed as it goes by — no second parse of the finished file.
    let mut grid_capture = capture_grid.then(|| GridCapture::new(total_gops));

    // Build header now that we know pixel_format and total_frames.
    // For Opus the header advertises the canonical 48 kHz timeline
    // rate (what every GOP's packets decode to), never the source rate.
    let (audio_channels, audio_sample_rate, audio_bps) = if !has_audio {
        (0, 0, 0)
    } else if audio_codec == AudioCodec::Opus {
        (
            opus_input.expect("checked above").channels,
            OPUS_SAMPLE_RATE,
            16,
        )
    } else {
        (
            first.audio_info.as_ref().map(|a| a.channels).unwrap_or(0),
            first
                .audio_info
                .as_ref()
                .map(|a| a.sample_rate)
                .unwrap_or(0),
            first
                .audio_info
                .as_ref()
                .map(|a| a.bits_per_sample)
                .unwrap_or(0),
        )
    };

    // ZIDX index entries carry per-GOP frame counts. The ZIDX
    // chunk is reserved right after the header and rewritten in place once
    // all GOPs are written (readers find the GOP stream end from the Σ of
    // entry sizes; META is appended after the GOPs). The header `gop_count`
    // u24 is back-patched after the ZIDX rewrite.
    // FLAC/Opus audio payloads are stored raw (no zlib/zstd wrapper),
    // so set FLAG_AUDIO_PAYLOAD_RAW whenever the file carries audio.
    // An Opus file ALWAYS carries the per-GOP time-audio block (the
    // raw packet table lives there), so FLAG_PER_GOP_AUDIO is forced —
    // same contract as the native encoder (`time_audio_forced`).
    // The per-GOP time-audio block (framerate + audio params, restated on
    // every GOP) is forced for Opus and whenever inputs differ in framerate.
    let per_gop_time = audio_codec == AudioCodec::Opus || per_gop_rate;
    let time_audio_for = |fr: Framerate| -> Option<GopTimeAudio> {
        per_gop_time.then(|| GopTimeAudio {
            gop_framerate_num: fr.num,
            gop_framerate_den: fr.den,
            gop_audio_codec: u8::from(audio_codec),
            gop_audio_channels: audio_channels,
            gop_audio_sample_rate: audio_sample_rate,
            gop_audio_bits_per_sample: audio_bps,
        })
    };

    let header = zmbc_core::header_factory::build_header(
        max_w,
        max_h,
        pixel_format,
        options.compression,
        audio_codec,
        audio_channels,
        audio_sample_rate,
        framerate,
        total_frames,
        true,                 // emit_footer: the at-start ZIDX below is always written
        per_gop_time,         // per_gop_framerate (travels with the block)
        per_gop_time,         // per_gop_audio — forces the time-audio block
        false,                // has_per_gop_variants (back-patched below on downscale / multi-res)
        per_gop_pixel_format, // every GOP stamped when inputs differ
    );
    let header_flags = header.flags;
    debug_assert_eq!(header.audio_bits_per_sample, audio_bps);

    // Wrap header content (32 bytes = 36-byte header minus 4-byte MAGIC)
    // in a ZMBC chunk. The MAGIC is now the chunk fourcc at byte 0.
    let mut out = Vec::new();
    let mut header_bytes = Vec::new();
    header
        .write(&mut header_bytes)
        .map_err(|e| format!("header write: {e}"))?;
    let header_content = &header_bytes[4..]; // strip MAGIC
    write_chunk(&mut out, b"ZMBC", header_content)
        .map_err(|e| format!("write header chunk: {e}"))?;

    // Reserve the ZIDX chunk right after the header (fixed size,
    // rewritten in place at the end). The size is EXACT and known in
    // advance: total_frames is counted in the first pass, GOPs seal only
    // when full or on the last frame, so the entry count is exactly
    // ceil(total_frames / gop_size) — the reservation is never padded and
    // the chunk is rewritten in place at its exact size (no tail move).
    let zidx_content_len = 4 + (total_gops as usize) * zmbc_core::INDEX_ENTRY_SIZE_AT_START;
    let zidx_content_offset = out.len() + zmbc_core::chunk::CHUNK_HEADER_SIZE;
    {
        let header = zmbc_core::chunk::ChunkHeader {
            name: *b"ZIDX",
            length: zidx_content_len as u32,
            crc32c: 0, // placeholder — rewritten below
        };
        header
            .write(&mut out)
            .map_err(|e| format!("write ZIDX placeholder header: {e}"))?;
        out.resize(out.len() + zidx_content_len, 0);
    }

    // Metadata is written AFTER the GOPs (appended), so
    // readers can find it past the GOP stream end computed from the index.
    let meta_content: Option<Vec<u8>> = if !options.metadata.is_empty() {
        let meta = zmbc_core::Metadata::from_pairs(&options.metadata);
        // `options.metadata` is arbitrary JS strings from the
        // studio/upload UI. A NUL (or an '=' in a key) would produce a META
        // chunk `read_metadata` refuses to parse, so reject it here with a
        // message the caller can surface instead of writing a broken file.
        let content = zmbc_core::write_metadata(&meta).map_err(|e| format!("write META: {e}"))?;
        if content.is_empty() {
            None
        } else {
            Some(content)
        }
    } else {
        None
    };

    // Set true when any GOP is downscaled → FLAG_HAS_PER_GOP_VARIANTS.
    let mut any_downscaled = false;
    // Opus: one packet table per sealed GOP, consumed in order. The
    // table count was validated against the pass-1 GOP count up front, so
    // the iterator cannot run dry — a miss is an encode bug and fails loudly.
    let mut opus_tables: std::vec::IntoIter<(GopAudioStream, GopOpusPackets)> = opus_input
        .map(|inp| {
            (0..inp.gops.len())
                .map(|i| inp.gop_audio_stream(i).expect("validated non-empty"))
                .collect::<Vec<_>>()
                .into_iter()
        })
        .unwrap_or_else(|| Vec::new().into_iter());
    let mut next_opus_gop = 0usize;
    let mut gop_offsets: Vec<u32> = Vec::new();
    let mut gop_frame_counts: Vec<u16> = Vec::new();
    let mut gop_idx: u32 = 0;
    for (input_idx, plan) in plans.iter().enumerate() {
        let (mut reader, _, _) = AviReader::open(Cursor::new(avis[input_idx]))?;
        let (src_w, src_h, zoom_base) = (plan.w, plan.h, plan.zoom_base);
        let pixel_format = plan.pixel_format;
        let framerate = plan.framerate;
        let pcm_data = plan.pcm_data.as_slice();
        let pcm_offsets = &plan.pcm_offsets;
        let gop_audio_params: Option<(u32, u8, u8)> = plan
            .audio_info
            .as_ref()
            .map(|audio| (audio.sample_rate, audio.channels, audio.bits_per_sample));
        let mut zmbv_decoder = Decoder::new(src_w, src_h);
        let mut gop_frames: Vec<Vec<u8>> = Vec::with_capacity(gop_size_usize);
        // Frames of THIS input consumed so far (audio offsets are per input).
        let mut global_frame_idx: usize = 0;
        while let Some((tag, payload)) = reader.next_chunk()? {
            if &tag != b"00dc" && &tag != b"00db" {
                continue;
            }
            // DOSBox writes zero-length video chunks as "screen unchanged"
            // markers; ffmpeg's demuxer drops them (verified: ffprobe reads
            // 17367 frames from a 17368-chunk the-wild-bunch.avi). Skipping
            // keeps the .zmbc frame count aligned with the CLI/ffmpeg path.
            if payload.is_empty() {
                continue;
            }

            zmbv_decoder
                .decode(&payload)
                .map_err(|e| format!("frame {global_frame_idx} decode error: {e}"))?;

            let raw = zmbv_decoder
                .raw_frame_ref()
                .ok_or_else(|| {
                    format!("frame {global_frame_idx}: no raw frame after decode (no keyframe yet)")
                })?
                .to_vec();
            gop_frames.push(raw);
            global_frame_idx += 1;

            // When GOP is full or this is the last frame, encode and flush.
            let gop_full = gop_frames.len() >= gop_size_usize;
            let is_last = global_frame_idx >= plan.total_frames as usize;

            if gop_full || is_last {
                let gop_frame_count = gop_frames.len() as u16;
                let frame_end = global_frame_idx;
                let frame_start = frame_end.saturating_sub(gop_frames.len());

                // Palette: borrow from decoder state (persists across GOPs).
                let palette_ref = if pixel_format == PixelFormat::Pal8 {
                    Some(zmbv_decoder.palette_ref())
                } else {
                    None
                };
                let palette_owned: Option<[u8; 768]> = palette_ref.copied();

                // Per-GOP integer-zoom decision — vote over ALL frames
                // of this GOP (raw layout, `bpp` bytes per pixel) and downscale
                // nearest-neighbour when the content confirms the DOS base.
                let (gop_w, gop_h, sealed_frames) = seal_gop_zoom(
                    std::mem::take(&mut gop_frames),
                    src_w,
                    src_h,
                    zmbv_decoder.bpp(),
                    bytes_per_pixel_for_bpp(zmbv_decoder.bpp()),
                    palette_owned,
                    zoom_base,
                );
                gop_frames = sealed_frames;
                if gop_w != max_w || gop_h != max_h {
                    any_downscaled = true;
                }
                if gop_w != src_w || gop_h != src_h {
                    eprintln!(
                        "[encoder-wasm] GOP {gop_idx} content-detect rescale: {src_w}x{src_h} \
                     → {gop_w}x{gop_h} ({}× zoom)",
                        src_w / gop_w
                    );
                }

                // In-pass thumbgrid/poster capture from this GOP's keyframe
                // (post-zoom, so the cell matches what the container stores).
                if let Some(ref mut cap) = grid_capture {
                    if let Some(kf) = gop_frames.first() {
                        let palette = palette_owned.unwrap_or([0u8; 768]);
                        cap.observe(gop_idx, gop_w, gop_h, zmbv_decoder.bpp(), kf, &palette);
                    }
                }

                // Encode video
                let mut encoder = ZmbzEncoder::new(gop_w, gop_h, pixel_format, options.compression);
                if options.compression == CompressionType::Zstd {
                    encoder.set_zstd_level(options.zstd_level);
                } else {
                    encoder.set_zlib_level(options.zlib_level);
                }

                let gop_frames_refs: Vec<&[u8]> = gop_frames.iter().map(|f| f.as_slice()).collect();
                let gop_video_stream: GopVideoStream = encoder
                    .encode_gop_atomic_video(&gop_frames_refs, palette_ref)
                    .map_err(|e| format!("GOP at frame {frame_start}: encode error: {e}"))?;

                // Encode audio for this GOP's frame range.
                //
                // Opus path: the browser pre-encoded this GOP's packets;
                // take the next table in order. The caller's table count was
                // validated against the pass-1 GOP count up front, so the
                // iterator cannot run dry here — a miss is an encode bug.
                //
                // FLAC path: concat the GOP's PCM slices and run `flacenc` in
                // wasm, exactly as before.
                let (gop_audio_stream, gop_opus_packets) = if audio_codec == AudioCodec::Opus {
                    let (stream, table) = opus_tables.next().ok_or_else(|| {
                        format!(
                            "internal error: Opus GOP packet table {next_opus_gop} missing — \
                             pass-1 GOP count drift"
                        )
                    })?;
                    next_opus_gop += 1;
                    (stream, Some(table))
                } else if let Some((sample_rate, channels, _bits)) = gop_audio_params {
                    if pcm_offsets.is_empty() {
                        (GopAudioStream::default(), None)
                    } else {
                        let slices = slice_audio_for_gop(
                            pcm_data,
                            pcm_offsets,
                            channels,
                            frame_start,
                            frame_end,
                        )?;
                        (
                            encode_gop_audio(&slices, sample_rate, channels, options)?,
                            None,
                        )
                    }
                } else {
                    (GopAudioStream::default(), None)
                };

                // Write GOP block to output and track its offset.
                // Opus GOPs carry the time-audio block + packet table;
                // FLAC GOPs carry neither (unchanged from the legacy layout).
                let gop = GopBlock::with_audio(
                    gop_frame_count,
                    gop_video_stream,
                    gop_audio_stream,
                    gop_w,
                    gop_h,
                    zmbc_core::header::PAR_SQUARE,
                )
                .with_time_audio(time_audio_for(framerate))
                .with_per_gop_pixel_format(per_gop_pixel_format.then(|| u8::from(pixel_format)))
                .with_opus_packets(gop_opus_packets);
                // Wrap GOP in a GOP\0 chunk.
                let mut gop_bytes = Vec::new();
                gop.write(&mut gop_bytes)
                    .map_err(|e| format!("GOP serialize at {frame_start}: {e}"))?;
                gop_offsets.push(out.len() as u32);
                gop_frame_counts.push(gop_frame_count);
                write_chunk(&mut out, b"GOP\0", &gop_bytes)
                    .map_err(|e| format!("write GOP chunk at {frame_start}: {e}"))?;

                // Reset for next GOP (seal_gop_zoom consumed the old buffer)
                gop_frames = Vec::with_capacity(gop_size_usize);

                gop_idx += 1;
                if let Some(ref mut cb) = progress_callback {
                    // No probe phase anymore: per-GOP progress spans the whole
                    // bar, ending at exactly 1.0 on the last GOP.
                    //
                    // Second argument: this GOP's compressed bitrate — the just-
                    // written chunk (out.len() grew by it above) over the GOP's
                    // media duration at the container framerate. Reported for
                    // real GOPs only; the initial tick passes 0.0.
                    let chunk_bytes = out
                        .len()
                        .saturating_sub(gop_offsets.last().copied().unwrap_or(0) as usize)
                        as f64;
                    let gop_secs = if framerate.num > 0 {
                        gop_frame_count as f64 * framerate.den as f64 / framerate.num as f64
                    } else {
                        0.0
                    };
                    let gop_kbps = if gop_secs > 0.0 {
                        chunk_bytes * 8.0 / gop_secs / 1000.0
                    } else {
                        0.0
                    };
                    cb(gop_idx as f64 / total_gops as f64, gop_kbps);
                }
            }
        }

        // Safety: flush any trailing partial GOP (shouldn't happen with the last-frame
        // check above, but guard against edge cases).
        if !gop_frames.is_empty() {
            let gop_frame_count = gop_frames.len() as u16;
            let frame_end = global_frame_idx;
            let frame_start = frame_end.saturating_sub(gop_frames.len());

            let palette_ref = if pixel_format == PixelFormat::Pal8 {
                Some(zmbv_decoder.palette_ref())
            } else {
                None
            };
            let palette_owned: Option<[u8; 768]> = palette_ref.copied();

            // Per-GOP integer-zoom decision (same as the main loop).
            let (gop_w, gop_h, sealed_frames) = seal_gop_zoom(
                std::mem::take(&mut gop_frames),
                src_w,
                src_h,
                zmbv_decoder.bpp(),
                bytes_per_pixel_for_bpp(zmbv_decoder.bpp()),
                palette_owned,
                zoom_base,
            );
            gop_frames = sealed_frames;
            if gop_w != max_w || gop_h != max_h {
                any_downscaled = true;
            }
            if gop_w != src_w || gop_h != src_h {
                eprintln!(
                    "[encoder-wasm] GOP {gop_idx} content-detect rescale: {src_w}x{src_h} \
                 → {gop_w}x{gop_h} ({}× zoom)",
                    src_w / gop_w
                );
            }

            // In-pass thumbgrid/poster capture (same as the main seal site).
            if let Some(ref mut cap) = grid_capture {
                if let Some(kf) = gop_frames.first() {
                    let palette = palette_owned.unwrap_or([0u8; 768]);
                    cap.observe(gop_idx, gop_w, gop_h, zmbv_decoder.bpp(), kf, &palette);
                }
            }

            let mut encoder = ZmbzEncoder::new(gop_w, gop_h, pixel_format, options.compression);
            if options.compression == CompressionType::Zstd {
                encoder.set_zstd_level(options.zstd_level);
            } else {
                encoder.set_zlib_level(options.zlib_level);
            }

            let gop_frames_refs: Vec<&[u8]> = gop_frames.iter().map(|f| f.as_slice()).collect();
            let gop_video_stream = encoder
                .encode_gop_atomic_video(&gop_frames_refs, palette_ref)
                .map_err(|e| format!("trailing GOP at frame {frame_start}: encode error: {e}"))?;

            // Same codec split as the main seal site above (Opus = pre-encoded
            // tables in order; FLAC = wasm flacenc; no audio = default).
            // Trailing-GOP seal site: this is the last audio table of the file,
            // so the counter increment is never read — hence the allow.
            #[allow(unused_assignments)]
            let (gop_audio_stream, gop_opus_packets) = if audio_codec == AudioCodec::Opus {
                let (stream, table) = opus_tables.next().ok_or_else(|| {
                    format!(
                        "internal error: Opus GOP packet table {next_opus_gop} missing — \
                     pass-1 GOP count drift"
                    )
                })?;
                next_opus_gop += 1;
                (stream, Some(table))
            } else if let Some((sample_rate, channels, _bits)) = gop_audio_params {
                if pcm_offsets.is_empty() {
                    (GopAudioStream::default(), None)
                } else {
                    let slices = slice_audio_for_gop(
                        pcm_data,
                        pcm_offsets,
                        channels,
                        frame_start,
                        frame_end,
                    )?;
                    (
                        encode_gop_audio(&slices, sample_rate, channels, options)?,
                        None,
                    )
                }
            } else {
                (GopAudioStream::default(), None)
            };

            let gop = GopBlock::with_audio(
                gop_frame_count,
                gop_video_stream,
                gop_audio_stream,
                gop_w,
                gop_h,
                zmbc_core::header::PAR_SQUARE,
            )
            .with_time_audio(time_audio_for(framerate))
            .with_per_gop_pixel_format(per_gop_pixel_format.then(|| u8::from(pixel_format)))
            .with_opus_packets(gop_opus_packets);
            // Wrap GOP in a GOP\0 chunk.
            let mut gop_bytes = Vec::new();
            gop.write(&mut gop_bytes)
                .map_err(|e| format!("trailing GOP serialize: {e}"))?;
            gop_offsets.push(out.len() as u32);
            gop_frame_counts.push(gop_frame_count);
            write_chunk(&mut out, b"GOP\0", &gop_bytes)
                .map_err(|e| format!("write trailing GOP chunk: {e}"))?;
        }
    }

    // Defensive invariant: the reservation above is exactly
    // ceil(total_frames / gop_size) entries and every one of the
    // total_frames frames belongs to exactly one GOP, so the sealed count
    // MUST equal the reserved one. The expected count is derived from the
    // reserved chunk bytes themselves — self-consistent even if the
    // reservation formula ever changes (the desktop encoder's +1-GOP
    // estimate margin is exactly the kind of drift this guards against).
    // Fail loudly here instead of silently writing a wrong-sized
    // (zero-padded or truncated) index that would only break at decode time.
    let reserved_gops = (zidx_content_len - 4) / zmbc_core::INDEX_ENTRY_SIZE_AT_START;
    check_gop_count_invariant(
        gop_offsets.len(),
        reserved_gops as u32,
        total_frames,
        options.gop_size,
    )?;

    // ── 6. Rewrite the reserved ZIDX chunk in place ────────────────────
    // Content: `u32 entry_count` + count × 5-byte entries (`u32 size | u8
    // frame_count`). No ZMBC sentinel. The reservation above is exactly
    // ceil(total_frames / gop_size) and GOPs are flushed only when full or
    // on the last frame, so the actual entry count always equals the
    // reserved one — the chunk is written at its exact size with **no zero
    // padding** in or after it (verified e2e), and the first GOP starts
    // immediately at the chunk's end.
    let end_offset = out.len() as u32;
    let mut index_content = vec![0u8; zidx_content_len];
    index_content[..4].copy_from_slice(&(gop_offsets.len() as u32).to_le_bytes());
    for i in 0..gop_offsets.len() {
        let gop_size = if i + 1 < gop_offsets.len() {
            gop_offsets[i + 1] - gop_offsets[i]
        } else {
            end_offset - gop_offsets[i]
        };
        let frame_count = gop_frame_counts.get(i).copied().unwrap_or(0);
        let off = 4 + i * zmbc_core::INDEX_ENTRY_SIZE_AT_START;
        index_content[off..off + 4].copy_from_slice(&gop_size.to_le_bytes());
        index_content[off + 4] = frame_count.min(u8::MAX as u16) as u8;
    }
    let crc = zmbc_core::chunk::compute_chunk_crc(&index_content);
    let header = zmbc_core::chunk::ChunkHeader {
        name: *b"ZIDX",
        length: zidx_content_len as u32,
        crc32c: crc,
    };
    let hdr_start = zidx_content_offset - zmbc_core::chunk::CHUNK_HEADER_SIZE;
    out[hdr_start..hdr_start + 12].copy_from_slice(&serialize_chunk_header(header)?);
    out[zidx_content_offset..zidx_content_offset + zidx_content_len]
        .copy_from_slice(&index_content);

    // ── 6b. Back-patch the ZMBC header's gop_count u24 ────────────────
    // Header content offset 0x1D (file offset 0x29 = 12 + 0x1D); recompute
    // the ZMBC chunk CRC (bytes 8..12) from the patched header content.
    let gop_count = gop_offsets.len() as u32;
    let mut hc = header_content.to_vec();
    // Back-patch the header flags byte (content offset 0x1B = flat
    // offset 31) with FLAG_HAS_PER_GOP_VARIANTS when any GOP was
    // downscaled — the header chunk is written before the GOPs, so this is
    // patched here alongside the gop_count u24.
    let final_flags = header_flags.with_per_gop_variants(any_downscaled);
    hc[27] = final_flags.as_byte();
    hc[0x1D..0x20].copy_from_slice(&[
        (gop_count & 0xFF) as u8,
        ((gop_count >> 8) & 0xFF) as u8,
        ((gop_count >> 16) & 0xFF) as u8,
    ]);
    let header_crc = zmbc_core::chunk::compute_chunk_crc(&hc);
    out[0x29..0x2C].copy_from_slice(&hc[0x1D..0x20]);
    out[0x27] = hc[27]; // flags byte
    out[8..12].copy_from_slice(&header_crc.to_le_bytes());

    // ── 7. Append META after the GOP stream ────────────────────────────
    if let Some(mc) = meta_content {
        if !mc.is_empty() {
            write_chunk(&mut out, b"META", &mc).map_err(|e| format!("write META chunk: {e}"))?;
        }
    }

    // ── 8. Compose the in-pass AVIF artifacts (best-effort) ────────────
    let grid = grid_capture.map(GridCapture::finish).unwrap_or_default();
    Ok((out, grid))
}

/// Serialize a [`ChunkHeader`] to its 12 canonical bytes.
/// The cheap first pass over one AVI: validate it, count its frames, find the
/// real pixel format from the first keyframe, decide the zoom candidate and
/// slice its PCM per frame.
fn plan_input(avi_bytes: &[u8], _options: &EncodeOptions) -> Result<InputPlan, String> {
    let (mut reader, avi_info, audio_info) = AviReader::open(Cursor::new(avi_bytes))?;

    if !avi::is_zmbv_fourcc(&avi_info.codec_fourcc) {
        let fourcc_str = std::str::from_utf8(&avi_info.codec_fourcc).unwrap_or("????");
        return Err(format!(
            "not a ZMBV-encoded AVI: codec fourcc = '{fourcc_str}' (expected 'ZMBV')"
        ));
    }

    // NOTE: pixel_format is derived from the AVI header's BITMAPINFO
    // (bit_count + biCompression), which can be WRONG — ffmpeg/DOSBox
    // often writes 32 bpp in the AVI header even when the ZMBV stream
    // actually uses 16 bpp or another format. We parse the AVI header format
    // as a best-effort guess for early validation, then overwrite it with the
    // actual decoder format after decoding the first keyframe (below).
    let mut pixel_format = avi_info
        .pixel_format_fmt
        .and_then(Decoder::fmt_to_pixel_format)
        .unwrap_or(PixelFormat::Xrgb8888);

    let framerate = Framerate {
        num: avi_info.fps_num,
        den: avi_info.fps_den,
    };
    let w = avi_info.width;
    let h = avi_info.height;

    // First pass: count chunks + collect audio + save first chunk.
    // Cheap scan: read chunk headers/lengths without decoding.
    let mut video_count: u32 = 0;
    let mut audio_chunks: Vec<Vec<u8>> = Vec::new();
    let mut first_chunk: Option<Vec<u8>> = None;

    while let Some((tag, payload)) = reader.next_chunk()? {
        if &tag == b"00dc" || &tag == b"00db" {
            // Zero-length video chunks are DOSBox "screen unchanged"
            // markers (the frame is identical to the previous one).
            // ffmpeg's AVI demuxer drops them entirely, so we must too —
            // otherwise the ZMBV decoder fails with EmptyFrame and the
            // transcode aborts (e.g. the-wild-bunch.avi, andropolis.avi).
            if payload.is_empty() {
                continue;
            }
            video_count += 1;
            if first_chunk.is_none() {
                first_chunk = Some(payload);
            }
        } else if tag[2..4] == *b"wb" || tag[2..4] == *b"bd" {
            audio_chunks.push(payload);
        }
    }

    if video_count == 0 {
        return Err("AVI contains 0 video frames".into());
    }

    // Decode the first keyframe to get the real pixel format (the AVI
    // header's biBitCount often reports 32 even for 16 bpp / 24 bpp streams).
    if let Some(ref chunk) = first_chunk {
        let mut decoder = Decoder::new(w, h);
        decoder
            .decode(chunk)
            .map_err(|e| format!("first frame decode: {e}"))?;

        let actual_fmt = decoder.pixel_format_fmt();
        pixel_format = Decoder::fmt_to_pixel_format(actual_fmt)
            .ok_or_else(|| format!("unsupported ZMBV pixel format from stream: {actual_fmt}"))?;
    }

    // Per-GOP integer-zoom candidate. The AVI header dimensions may be a
    // pre-scaled capture (e.g. 640×400 that is a 2× scaled 320×200 source).
    // The zoom decision is made per GOP while sealing (see `seal_gop_zoom`):
    // every frame votes, solid frames abstain. Exact DOS resolutions that are
    // also an integer multiple ≥ 2 of a smaller DOS base must land on that
    // candidate base; other sizes are accepted when the base is plausible.
    let zoom_base: Option<(u16, u16)> = if is_dos_resolution(w, h) {
        detect_zoom(w, h, true)
    } else {
        None
    };

    let has_audio = audio_info.is_some() && !audio_chunks.is_empty();

    if let Some(audio) = &audio_info {
        if audio.bits_per_sample != 16 {
            return Err(format!(
                "unsupported audio bit depth: {} bps; only 16-bit PCM is supported",
                audio.bits_per_sample
            ));
        }
    }

    // Pre-compute PCM data + per-frame offsets once (pure floor math on
    // sample_rate/framerate — no frame-content dependency).
    let (pcm_data, pcm_offsets): (Vec<u8>, Vec<(usize, usize)>) =
        if let (Some(audio), true) = (&audio_info, has_audio) {
            let pcm = avi::concat_audio_chunks(&audio_chunks);
            let frame_len = 2 * (audio.channels as usize);
            if !pcm.len().is_multiple_of(frame_len) {
                return Err(format!(
                    "PCM data length {} not aligned to frame size {} ({}ch × 16-bit)",
                    pcm.len(),
                    frame_len,
                    audio.channels,
                ));
            }
            let total_samples = pcm.len() / frame_len;
            let offsets = compute_pcm_frame_offsets(total_samples, framerate, audio.sample_rate);
            (pcm, offsets)
        } else {
            (Vec::new(), Vec::new())
        };

    Ok(InputPlan {
        w,
        h,
        framerate,
        pixel_format,
        total_frames: video_count,
        zoom_base,
        audio_info,
        has_audio,
        pcm_data,
        pcm_offsets,
    })
}

fn serialize_chunk_header(h: zmbc_core::chunk::ChunkHeader) -> Result<[u8; 12], String> {
    let mut buf = [0u8; 12];
    buf[..4].copy_from_slice(&h.name);
    buf[4..8].copy_from_slice(&h.length.to_le_bytes());
    buf[8..12].copy_from_slice(&h.crc32c.to_le_bytes());
    Ok(buf)
}

/// Bytes per pixel for the ZMBV decoder's `bpp` value.
fn bytes_per_pixel_for_bpp(bpp: u8) -> usize {
    match bpp {
        8 => 1,
        15 | 16 => 2,
        24 => 3,
        32 => 4,
        _ => 4,
    }
}

/// Nearest-neighbour downscale of a raw pixel buffer. `src_w`/`src_h`
/// are the source dimensions, `dst_w`/`dst_h` the desired output
/// dimensions. `bpp_bytes` is the size of one pixel in bytes.
fn nearest_neighbor_downscale_raw(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    bpp_bytes: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<u8> {
    if dst_w == src_w && dst_h == src_h {
        return src.to_vec();
    }
    let mut dst = Vec::with_capacity(dst_w * dst_h * bpp_bytes);
    for y in 0..dst_h {
        let src_y = (y * src_h / dst_h).min(src_h - 1);
        for x in 0..dst_w {
            let src_x = (x * src_w / dst_w).min(src_w - 1);
            let src_off = (src_y * src_w + src_x) * bpp_bytes;
            dst.extend_from_slice(&src[src_off..src_off + bpp_bytes]);
        }
    }
    dst
}

/// Per-GOP integer-zoom decision, shared by both GOP-seal sites.
///
/// Votes over ALL raw frames of the GOP (solid frames abstain) via the
/// shared detector in `zmbc-avi`; when a strict majority confirms an integer
/// zoom, every frame is downscaled nearest-neighbour to the resulting base.
/// When `zoom_base` is `Some` (this input was an ambiguous DOS resolution,
/// e.g. 640×400), the factor must land exactly on that candidate base so a 4×
/// vote on flat content can't rescale to a nonsense 160×100. When it is
/// `None` (a non-DOS input such as 800×600), the content factor is trusted as
/// long as it lands on a plausible base — see [`is_plausible_zoom_base`].
/// Returns the GOP dims + the (possibly downscaled) frames.
#[allow(clippy::too_many_arguments)]
fn seal_gop_zoom(
    frames: Vec<Vec<u8>>,
    src_w: u16,
    src_h: u16,
    bpp: u8,
    bpp_bytes: usize,
    palette: Option<[u8; 768]>,
    zoom_base: Option<(u16, u16)>,
) -> (u16, u16, Vec<Vec<u8>>) {
    let Some(n) = gop_integer_zoom_factor(
        &frames,
        src_w as usize,
        src_h as usize,
        bpp,
        palette.as_ref(),
    ) else {
        return (src_w, src_h, frames);
    };
    let n = n as u16;
    if n < 2 || !src_w.is_multiple_of(n) || !src_h.is_multiple_of(n) {
        return (src_w, src_h, frames);
    }
    let (bw, bh) = (src_w / n, src_h / n);
    if let Some((base_w, base_h)) = zoom_base {
        if (bw, bh) != (base_w, base_h) {
            return (src_w, src_h, frames);
        }
    }
    if !is_plausible_zoom_base(bw, bh) {
        return (src_w, src_h, frames);
    }
    let scaled = frames
        .into_iter()
        .map(|f| {
            nearest_neighbor_downscale_raw(
                &f,
                src_w as usize,
                src_h as usize,
                bpp_bytes,
                bw as usize,
                bh as usize,
            )
        })
        .collect();
    (bw, bh, scaled)
}

/// Slice PCM data into per-frame byte ranges for a specific GOP.
/// Uses pre-computed `offsets` (shared across all GOPs, computed once).
/// `frame_start` and `frame_end` are indices into the full video.
fn slice_audio_for_gop(
    pcm_data: &[u8],
    offsets: &[(usize, usize)],
    channels: u8,
    frame_start: usize,
    frame_end: usize,
) -> Result<Vec<Vec<u8>>, String> {
    let frame_len = 2 * (channels as usize); // 16-bit PCM only

    if frame_end > offsets.len() {
        return Err(format!(
            "frame range [{frame_start}, {frame_end}) exceeds PCM offset count {}",
            offsets.len()
        ));
    }

    let mut slices = Vec::with_capacity(frame_end - frame_start);
    for (start, end) in &offsets[frame_start..frame_end] {
        let byte_start = start * frame_len;
        let byte_end = end * frame_len;
        let slice = pcm_data[byte_start..byte_end].to_vec();
        slices.push(slice);
    }

    Ok(slices)
}

/// Encode per-frame PCM slices as FLAC, then produce a compressed
/// `GopAudioStream`.
fn encode_gop_audio(
    per_frame_pcm: &[Vec<u8>],
    sample_rate: u32,
    channels: u8,
    options: &EncodeOptions,
) -> Result<GopAudioStream, String> {
    use flacenc::bitsink::ByteSink;
    use flacenc::component::BitRepr;
    use flacenc::config::Encoder;
    use flacenc::error::Verify;
    use flacenc::source::MemSource;

    let mut all_pcm: Vec<i32> = Vec::new();
    for (i, slice) in per_frame_pcm.iter().enumerate() {
        if slice.is_empty() {
            continue;
        }
        // Expect 16-bit LE PCM
        let samples: Vec<i32> = slice
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as i32)
            .collect();
        // Validate that the slice length is consistent with 16-bit stereo
        if slice.len() % (2 * channels as usize) != 0 {
            return Err(format!(
                "audio slice {i}: {} bytes not aligned to {}ch × 16-bit",
                slice.len(),
                channels
            ));
        }
        all_pcm.extend_from_slice(&samples);
    }

    if all_pcm.is_empty() {
        return Ok(GopAudioStream::default());
    }

    let gop_audio_uncompressed = (all_pcm.len() * 2) as u32;

    let source = MemSource::from_samples(
        &all_pcm,
        channels as usize,
        16, // bits per sample
        sample_rate as usize,
    );

    // Disable multithreading — flacenc's default `multithread: true` mode
    // uses `std::thread::available_parallelism()` which panics / returns
    // an I/O error on the wasm32-unknown-unknown target because the
    // number of hardware threads is not known in that environment.
    //
    // The browser exposes the familiar FLAC 0–8 compression scale. FLAC is
    // always lossless; higher levels spend more CPU searching larger blocks
    // and more LPC orders for a smaller stream.
    let level = options.flac_level.min(8);
    let block_size = match level {
        0 => 1024,
        1..=3 => 2048,
        4..=6 => 4096,
        _ => 8192,
    };
    let mut enc_cfg = Encoder::default();
    enc_cfg.multithread = false;
    enc_cfg.block_size = block_size;
    enc_cfg.subframe_coding.use_lpc = level >= 2;
    enc_cfg.subframe_coding.fixed.max_order = match level {
        0..=1 => 2,
        2..=3 => 4,
        4..=5 => 8,
        6..=7 => 12,
        _ => 16,
    };
    enc_cfg.subframe_coding.qlpc.lpc_order = match level {
        0..=1 => 4,
        2..=3 => 8,
        4..=5 => 12,
        6..=7 => 16,
        _ => 20,
    };
    let verified = enc_cfg
        .into_verified()
        .map_err(|(_, e)| format!("flacenc config: {e}"))?;

    let flac_stream = flacenc::encode_with_fixed_block_size(&verified, source, block_size)
        .map_err(|e| format!("flacenc encode: {e}"))?;

    let mut sink = ByteSink::new();
    flac_stream
        .write(&mut sink)
        .map_err(|e| format!("flacenc ByteSink: {e}"))?;

    let flac_bytes = sink.into_inner();

    // Store the FLAC stream raw — no zlib/zstd wrapper. FLAC is
    // already entropy-coded, so the container compression bought ~1% or
    // less while costing a decode pass; the header's
    // FLAG_AUDIO_PAYLOAD_RAW flag tells decoders to skip decompression.
    let gop_audio_compressed = flac_bytes.len() as u32;

    Ok(GopAudioStream {
        gop_audio_compressed,
        gop_audio_uncompressed,
        gop_audio_payload: flac_bytes,
    })
}

#[cfg(test)]
mod zidx_invariant_tests {
    use super::check_gop_count_invariant;

    #[test]
    fn matching_gop_count_is_accepted() {
        assert!(check_gop_count_invariant(46, 46, 682, 15).is_ok());
        // gop_size 1 → every frame its own GOP.
        assert!(check_gop_count_invariant(682, 682, 682, 1).is_ok());
        // Empty-ish edge: 0 frames is rejected earlier; exact math still holds.
        assert!(check_gop_count_invariant(0, 0, 0, 15).is_ok());
    }

    #[test]
    fn under_written_gop_count_fails_loudly() {
        let err = check_gop_count_invariant(45, 46, 682, 15).unwrap_err();
        assert!(err.contains("ZIDX reservation invariant violated"), "{err}");
        assert!(err.contains("sealed 45 GOP(s)"), "{err}");
        assert!(err.contains("reserved 46"), "{err}");
    }

    #[test]
    fn over_written_gop_count_also_fails() {
        // More GOPs than reserved would panic the index write (out of
        // bounds) — the check must catch it before that.
        let err = check_gop_count_invariant(47, 46, 682, 15).unwrap_err();
        assert!(err.contains("sealed 47 GOP(s)"), "{err}");
        assert!(err.contains("reserved 46"), "{err}");
    }
}
