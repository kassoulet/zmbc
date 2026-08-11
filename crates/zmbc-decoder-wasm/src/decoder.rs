//! Stateful `.zmbc` decoder for sequential and index-based random-access
//! frame decoding.
//!
//! This module holds the [`ZmbcWasmDecoder`] state machine, the [`HeaderInfo`]
//! metadata type, and all internal helper functions (index parsing, metadata
//! parsing, GOP offset computation). The standalone wasm exports live in
//! `lib.rs` alongside the test suites.

use std::io::{Cursor, Read};

use js_sys::{Array, Object, Uint16Array, Uint8Array};
use opus_decoder::OpusDecoder;
use wasm_bindgen::prelude::*;
use zmbc_core::{
    read_chunk, read_chunk_header, read_chunk_payload, read_metadata, PixelFormat, ZmbzDecoder,
};

// ── Diagnostics ─────────────────────────────────────────────────────────────

/// Decoder warnings that must reach the developer.
///
/// `eprintln!` is a **dead end in the browser**: `wasm32-unknown-unknown` has
/// no stderr, and `console_error_panic_hook` only routes *panics*. Every
/// non-fatal decode problem this module reports — a GOP whose audio degraded
/// to silence, unsupported per-GOP Opus parameters, a failed decompress — was
/// therefore invisible in a real session, which is precisely the class of
/// failure that presents as "the player stalls and I can't see why".
///
/// Native builds (the unit tests below) keep writing to stderr so test output
/// is unchanged.
pub(crate) mod diag {
    #[cfg(target_arch = "wasm32")]
    mod imp {
        use wasm_bindgen::prelude::*;
        #[wasm_bindgen]
        extern "C" {
            #[wasm_bindgen(js_namespace = console, js_name = warn)]
            fn console_warn(msg: &str);
            #[wasm_bindgen(js_namespace = console, js_name = log)]
            fn console_log(msg: &str);
            #[wasm_bindgen(js_namespace = performance, js_name = now)]
            fn performance_now() -> f64;
        }
        pub fn warn(msg: &str) {
            console_warn(msg);
        }
        pub fn log(msg: &str) {
            console_log(msg);
        }
        pub fn now_ms() -> f64 {
            performance_now()
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    mod imp {
        pub fn warn(msg: &str) {
            eprintln!("{msg}");
        }
        pub fn log(msg: &str) {
            eprintln!("{msg}");
        }
        pub fn now_ms() -> f64 {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64() * 1000.0)
                .unwrap_or(0.0)
        }
    }

    /// Report a non-fatal decoder problem. Prefixed so it is greppable in a
    /// console alongside the `[zm-fetch]` / `[zm-gop]` traces.
    pub(crate) fn warn(msg: &str) {
        imp::warn(&format!("[zm-decoder] {msg}"));
    }

    /// Per-GOP phase timings. Log level, not warn: this is expected output.
    pub(crate) fn timing(msg: &str) {
        imp::log(&format!("[zm-decoder] {msg}"));
    }

    /// Monotonic milliseconds, for splitting the decode into phases.
    pub(crate) fn now_ms() -> f64 {
        imp::now_ms()
    }
}

// ── Audio constants/helpers ─────────────────────────────────────────────────

/// Opus is encoded at the canonical 48 kHz rate by the native encoder.
const OPUS_PCM_SAMPLE_RATE: u32 = 48_000;

/// Frames per `stream_next_batch` call. Sizes the wasm-side scratch buffer:
/// 8 x 800 x 600 x 4 = 15.4 MiB, against 467 MiB for a whole 255-frame GOP.
const STREAM_BATCH_MAX: u32 = 8;

/// Exact audio sample count for a GOP at its absolute timeline position.
/// Thin alias over the shared implementation — see `zmbc_core::opus`.
fn gop_audio_sample_count(
    gop_start_frame: u32,
    frame_count: u16,
    framerate: zmbc_core::Framerate,
    sample_rate: u32,
) -> usize {
    zmbc_core::gop_sample_span(gop_start_frame as u64, frame_count, framerate, sample_rate)
}

/// Per-GOP Opus parameters, validated against the header.
#[derive(Debug)]
struct OpusGopParams {
    channels: u8,
    sample_rate: u32,
    /// Framerate to use for ALL timeline-facing sample math. Always the
    /// header's — see [`resolve_opus_gop_params`].
    framerate: zmbc_core::Framerate,
}

/// Resolve and validate one GOP's Opus parameters.
///
/// **The header framerate is authoritative for sample math, not the per-GOP
/// §6.35 `GopTimeAudio` framerate.** The JS player places every GOP on the
/// shared Web Audio timeline with `audioTimelineSeconds`, which is defined in
/// terms of `header.framerate`. If the decoder sized a GOP's PCM from a
/// *different* framerate, the decoded buffer would not fill the slot the
/// player scheduled for it, leaving a silent hole or an overlap at every GOP
/// boundary (OPUS.md F5). Previously this read the per-GOP rate when present
/// and applied it to the *absolute* frame index, which is wrong twice over:
/// it disagreed with the player, and it assumed the whole preceding timeline
/// ran at this GOP's rate.
///
/// Both encoder paths (`pack.rs`, `streaming.rs`) write
/// `gop_framerate_* = header.framerate.*` verbatim, so a disagreement is not
/// something the encoder can emit — it means a hand-built or corrupt file.
/// Rejecting it is better than mis-timing every boundary, and the desktop
/// player's divergent handling of the same field is tracked in OPUS-REVIEW.md
/// (R3).
fn resolve_opus_gop_params(
    g: &zmbc_core::GopBlock,
    header_codec: zmbc_core::AudioCodec,
    header_channels: u8,
    header_sample_rate: u32,
    header_framerate: zmbc_core::Framerate,
) -> Result<OpusGopParams, String> {
    let (codec, channels, sample_rate) = match g.time_audio {
        Some(ta) => {
            if ta.gop_framerate_num != header_framerate.num
                || ta.gop_framerate_den != header_framerate.den
            {
                return Err(format!(
                    "GOP framerate {}/{} disagrees with the header's {}/{}; the audio \
                     timeline is header-defined, so this file cannot be timed correctly",
                    ta.gop_framerate_num,
                    ta.gop_framerate_den,
                    header_framerate.num,
                    header_framerate.den
                ));
            }
            (
                ta.gop_audio_codec,
                ta.gop_audio_channels,
                ta.gop_audio_sample_rate,
            )
        }
        None => (u8::from(header_codec), header_channels, header_sample_rate),
    };
    if codec != u8::from(zmbc_core::AudioCodec::Opus) {
        return Err("GOP audio codec is not Opus".to_string());
    }
    if sample_rate != OPUS_PCM_SAMPLE_RATE {
        return Err(format!("unsupported Opus sample rate: {sample_rate} Hz"));
    }
    Ok(OpusGopParams {
        channels,
        sample_rate,
        framerate: header_framerate,
    })
}

/// Decode a GOP's Opus audio to planar f32, cross-checking the table's declared
/// sample count against the R.8 expectation for this GOP's frame span.
///
/// `gop_audio_samples` is authoritative for *decoding*, so the decoder needs no
/// framerate math — but the player schedules this buffer into a slot sized by
/// `audioTimelineSeconds`, which is R.8 over the header framerate. If the two
/// disagree, a buffer sized from the file cannot fill its slot, leaving a
/// silent hole or an overlap at this GOP boundary. That is the class of defect
/// `OPUS.md` investigated.
///
/// So the output is sized from the **timeline**, not from the file: the GOP
/// fills its slot by construction and the boundary residual is structurally
/// zero rather than merely checked. An encoder that sized a GOP relative to its
/// own first frame instead of absolutely is off by at most one sample
/// (`SPAN_ROUNDING_TOLERANCE`), and that sample is *absorbed* — after the
/// `pre_skip` drop the decoded stream is `packet_count × 960 − pre_skip`
/// samples long, past either count, so fitting to the span copies one more
/// sample of **real decoded audio** rather than padding silence.
///
/// "Past either count" holds only because the packet count now covers the span
/// *plus* `pre_skip` (`GopOpusPackets::packets_for_span`). Files written before
/// that fix carry `ceil(span / 960)` packets, which leaves the stream up to
/// `pre_skip` samples short of its own span — those GOPs really do end in
/// zero-padding here, and the boundary click that produces is a property of the
/// file, not of this decoder. Re-encoding is the only cure; the samples were
/// never written.
///
/// Only a `Gross` divergence — more than one 20 ms packet — is rejected: there
/// the table genuinely does not describe this GOP, and fitting would pad
/// seconds of silence or discard real audio.
/// Validate a GOP's §6.35 packet table against the R.8 span it must fill.
///
/// Split out of [`decode_opus_gop_checked`] so the WebCodecs passthrough path
/// (`set_opus_passthrough`) applies **exactly** the same acceptance rule as the
/// in-wasm decode. If the two diverged, a file would play in one browser and be
/// rejected in another purely on which audio backend it landed on.
fn fit_opus_gop<'a>(
    g: &'a zmbc_core::GopBlock,
    gop_start_frame: u32,
    params: &OpusGopParams,
) -> Result<(&'a zmbc_core::GopOpusPackets, zmbc_core::GopSpanFit), String> {
    let table = g
        .opus_packets
        .as_ref()
        .ok_or_else(|| "Opus GOP is missing its §6.35 packet table".to_string())?;
    let fit = zmbc_core::fit_gop_span(
        table,
        gop_start_frame as u64,
        g.frame_count,
        params.framerate,
        params.sample_rate,
    );
    if !fit.is_fittable() {
        return Err(format!(
            "GOP audio sample count {} disagrees with the R.8 expectation {} for \
             frames {}..{} by {:+} samples — more than one packet, so the table does \
             not describe this GOP",
            fit.declared,
            fit.expected,
            gop_start_frame,
            gop_start_frame as u64 + g.frame_count as u64,
            fit.delta,
        ));
    }
    Ok((table, fit))
}

fn decode_opus_gop_checked(
    payload: &[u8],
    g: &zmbc_core::GopBlock,
    gop_start_frame: u32,
    params: &OpusGopParams,
) -> Result<Vec<u8>, String> {
    let (table, fit) = fit_opus_gop(g, gop_start_frame, params)?;
    decode_opus_gop_pcm(payload, table, params.channels, &fit)
}

/// Decode one GOP's raw Opus packets to **planar** little-endian f32 PCM
/// (channel 0 in full, then channel 1) — the layout `copyToChannel` wants.
///
/// §6.35 wire format: `payload` is `table.packet_lens.len()` raw Opus packets
/// back to back, each carrying a fixed [`OPUS_PACKET_SAMPLES`] samples per
/// channel except the last, which may be zero-padded.
///
/// Opus is **stream-delayed**: content bleeds across packet boundaries and the
/// concatenated output begins with the encoder's `pre_skip` lookahead. So the
/// contract is decode-all → drop `pre_skip` **once** from the stream head →
/// fit to `fit.expected`. Trimming per packet instead misaligns everything
/// after the first packet, which is the defect `1c4e80b` fixed and
/// `misaligned_carve_is_detectable` guards.
///
/// `table.gop_audio_samples` stays authoritative for **splitting** — the packet
/// count derives from it — but the output *length* comes from the R.8 span via
/// `fit`, so the GOP fills its scheduled slot even when the two disagree. See
/// [`decode_opus_gop_checked`].
///
/// Per-frame audio boundaries are deliberately *not* recovered here. They are
/// R.8 floor math over this continuous buffer, which the player already does
/// via `gopAudioOffset` — the same treatment FLAC gets. Packet framing carries
/// no frame-boundary information.
/// Describes `last_audio` when it carries **raw Opus packets** instead of
/// decoded PCM — the WebCodecs passthrough mode (`set_opus_passthrough`).
///
/// The pure-Rust Opus decoder costs ~26 ms per 20 ms packet in wasm, so a
/// 255-packet GOP spends ~6.7 s decoding 5.1 s of audio: below real-time, and
/// therefore impossible to hide behind playback no matter how the work is
/// scheduled. In passthrough mode the packets are handed to the browser's
/// `AudioDecoder` instead, and this sidecar carries everything JS needs to
/// frame them — the §6.35 lengths, the encoder lookahead, and the R.8 span the
/// GOP's timeline slot demands.
#[derive(Clone, Default)]
struct RawOpusInfo {
    /// False when `last_audio` is PCM or non-Opus, i.e. the sidecar is unset.
    active: bool,
    /// §6.35 `packet_lens[]`: byte length of each Opus packet, in order.
    packet_lens: Vec<u16>,
    /// Encoder lookahead, dropped **once** from the head of the GOP's stream.
    pre_skip: u16,
    /// Samples per channel the GOP owes its timeline slot, already reconciled
    /// with the declared table by [`fit_opus_gop`]. Authoritative over the
    /// decoder's output length: a short stream is padded, a long one truncated.
    span_samples: u32,
}

fn decode_opus_gop_pcm(
    payload: &[u8],
    table: &zmbc_core::GopOpusPackets,
    channels: u8,
    fit: &zmbc_core::GopSpanFit,
) -> Result<Vec<u8>, String> {
    if channels != 1 && channels != 2 {
        return Err(format!("unsupported Opus channel count: {channels}"));
    }
    let chan = channels as usize;
    // Table validation and the trim arithmetic are shared with the desktop
    // decoder (`zmbc_core::opus`); only the codec call below differs, because
    // this build cannot link libopus.
    let packets = zmbc_core::split_opus_packets(payload, table)?;
    let trim = fit.trim(table, chan);

    let mut decoder =
        OpusDecoder::new(OPUS_PCM_SAMPLE_RATE, chan).map_err(|e| format!("decoder init: {e}"))?;
    let mut scratch = vec![0.0f32; OpusDecoder::MAX_FRAME_SIZE_48K * chan];
    let mut stream: Vec<f32> =
        Vec::with_capacity((table.gop_audio_samples as usize + table.pre_skip as usize) * chan);

    for (i, packet) in packets.iter().enumerate() {
        let decoded = decoder
            .decode_float(packet, &mut scratch, false)
            .map_err(|e| format!("packet {i}: {e}"))?;
        stream.extend_from_slice(&scratch[..decoded * chan]);
    }

    // Drop the encoder lookahead once from the stream head.
    let body = &stream[trim.drop.min(stream.len())..];

    // The GOP's timeline slot is authoritative: truncate a padded tail, or
    // pad with silence if the stream came up short (a truncated final packet).
    //
    // Output is **planar** — channel 0's samples in full, then channel 1's —
    // because that is what `AudioBuffer.copyToChannel` consumes directly. An
    // interleaved layout forced the player to de-interleave in a JS double loop
    // on the main thread (~1.9 M iterations for a 20 s stereo GOP) at the exact
    // moment the audio had to start, adding directly to `lateBy`. De-interleaving
    // here costs the same work in wasm, off the critical path.
    let frames = trim.want / chan;
    let mut out = vec![0u8; frames * chan * std::mem::size_of::<f32>()];
    for c in 0..chan {
        let plane = c * frames;
        for f in 0..frames {
            let src = f * chan + c;
            if src >= body.len() {
                break; // short stream — remainder stays silent
            }
            let at = (plane + f) * std::mem::size_of::<f32>();
            out[at..at + 4].copy_from_slice(&body[src].to_le_bytes());
        }
    }
    Ok(out)
}

// ── Public types ────────────────────────────────────────────────────────────

/// Parsed self-describing header metadata returned by [`init`] and
/// [`ZmbcWasmDecoder::header`].
#[wasm_bindgen]
pub struct HeaderInfo {
    pub width: u16,
    pub height: u16,
    pub pixel_format: u8,
    pub compression: u8,
    pub audio_codec: u8,
    pub audio_channels: u8,
    pub audio_sample_rate: u32,
    pub framerate_num: u32,
    pub framerate_den: u32,
    pub flags: u8,
    pub audio_bits_per_sample: u8,
    pub frame_count: u32,
    /// Display aspect ratio: PAR_SQUARE (0x00) or PAR_4_3 (0x01).
    /// Maps to the corresponding constant from zmbc_core.
    pub display_aspect_ratio: u8,
}

/// What `open_gop_stream` reports about the GOP it just opened.
#[wasm_bindgen]
pub struct GopStreamInfo {
    pub frame_count: u32,
    pub gop_width: u16,
    pub gop_height: u16,
}

// ── Stateful decoder (Phase 3.1 — persistent ZmbzDecoder) ───────────────────

/// Stateful `.zmbc` decoder for sequential (O(1)) and index-based random-access
/// frame decoding.
///
/// Construct with [`ZmbcWasmDecoder::new`], which parses the header and, if
/// present, the footer index. Call [`ZmbcWasmDecoder::decode_frame`] to get
/// RGBA pixels for frame N.
///
/// For sequential playback (`decode_frame(0)`, `decode_frame(1)`, …), each
/// call decodes exactly one frame — O(1) per frame. For random seeks, the
/// decoder finds the nearest prior keyframe from the footer index and replays
/// forward (O(keyframe_interval) for the first seek, then O(1) thereafter).
#[wasm_bindgen]
pub struct ZmbcWasmDecoder {
    /// The full `.zmbc` file contents (or a range-requested slice starting
    /// from the nearest keyframe). Cloned from the input so the decoder
    /// outlives the JS buffer. `None` when constructed via
    /// [`new_streaming`](Self::new_streaming).
    buffer: Option<Vec<u8>>,
    /// Parsed 36-byte header (or 44-byte ZMBC chunk for the fourcc-chunked format).
    header: zmbc_core::ZmbcHeader,
    /// Footer index entries (empty vec when no footer present).
    index_entries: Vec<zmbc_core::IndexEntry>,
    /// File-absolute byte offset of the **first GOP chunk**. §E.7 at-start
    /// files place the ZIDX chunk right after the ZMBC header, so this is
    /// `FIRST_GOP_OFFSET + 12 + ZIDX content length`; legacy files use the
    /// end-of-file ZIDX chunk's `gop_base` (the META-leading walk).
    /// `gop_offset` adds cumulative index sums to this base.
    gop_base: u64,
    /// Bits-per-pixel derived from header's pixel format.
    bpp: u8,
    /// Persistent decoder — after `decode_frame(n)`, this is positioned at
    /// frame n and can decode frame n+1 in one step.
    decoder: ZmbzDecoder,
    /// The last frame index decoded (or None if not yet positioned).
    current_frame: Option<u32>,
    /// Parsed metadata as a JSON string (cached at construction time).
    metadata_json: Option<String>,
    /// Audio bytes from the most recently decoded GOP block. FLAC remains
    /// compressed for the browser's existing decodeAudioData path; Opus is
    /// decoded here to planar little-endian f32 PCM (channel 0, then channel 1).
    last_audio: Vec<u8>,
    /// True when `last_audio` contains planar f32 PCM rather than a
    /// compressed codec stream.
    last_audio_pcm: bool,
    /// Sample rate of PCM `last_audio` (0 for compressed/no audio).
    last_audio_sample_rate: u32,
    /// Channel count of PCM `last_audio` (0 for compressed/no audio).
    last_audio_channels: u8,
    /// The absolute frame number of the first frame in the GOP that
    /// produced `last_audio`. Used by the JS player to compute per-frame
    /// audio start offsets for correct A/V sync within a GOP.
    last_audio_start_frame: u32,
    /// Set when `last_audio` holds raw Opus packets (passthrough mode).
    last_raw_opus: RawOpusInfo,
    /// When true, Opus GOPs are handed to JS undecoded. Off by default so a
    /// caller that never opts in keeps the self-contained wasm behaviour.
    opus_passthrough: bool,
    /// Width (in pixels) of the most recently decoded GOP block's
    /// frames. Equals `header.width` for single-resolution files; for
    /// multi-res files it tracks each GOP's own dims so the JS player
    /// can size the WebGL texture correctly per frame.
    last_gop_width: u16,
    /// Height (in pixels) of the most recently decoded GOP block's
    /// frames. Symmetric with [`ZmbcWasmDecoder::last_gop_width`].
    last_gop_height: u16,
    /// single-frame memoisation cache. The epoch counter
    /// (`cache_seq`) is incremented on every `decode_frame_block` /
    /// `seek_and_replay` call so the cache is invalidated whenever the
    /// decoder state changes. A cache hit returns a zero-copy
    /// `Uint8Array::view` of `cached_pixels` — valid only until the next
    /// decode operation (the JS caller must consume the frame synchronously).
    cached_target: u32,
    /// Epoch value at the time `cached_pixels` was last populated.
    cached_seq: u32,
    /// The cached RGBA pixel data.
    cached_pixels: Vec<u8>,
    /// Audio metadata belonging to `cached_pixels`' target GOP. Restored on
    /// a Rust-side cache hit so pixel and audio state cannot come from
    /// different GOPs.
    cached_audio: Vec<u8>,
    cached_audio_pcm: bool,
    cached_audio_sample_rate: u32,
    cached_audio_channels: u8,
    cached_audio_start_frame: u32,
    cached_raw_opus: RawOpusInfo,
    /// Epoch counter: incremented on every `decode_frame_block` /
    /// `seek_and_replay` call. Cache hits require `cache_seq == cached_seq`.
    cache_seq: u32,
    /// GOP held open for batched frame delivery. `None` unless
    /// `open_gop_stream` has been called and `close_gop_stream` has not.
    open_gop: Option<crate::gop_stream::GopStream>,
    /// Frames produced by the most recent `stream_next_batch`.
    stream_batch_frames: u32,
}

/// If `bytes` begins with a fourcc `GOP\0` chunk header, return the raw
/// payload inside the chunk. Otherwise return the bytes unchanged, which
/// supports the raw-block API used by existing unit tests.
fn block_payload_from_bytes(bytes: &[u8]) -> &[u8] {
    if !bytes.starts_with(b"GOP\0") || bytes.len() < 12 {
        return bytes;
    }
    let chunk_len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if bytes.len() < 12 + chunk_len {
        return bytes;
    }
    &bytes[12..12 + chunk_len]
}

/// Read the next data block from a (possibly fourcc-chunked) stream.
///
/// For flat files this delegates to [`zmbc_core::read_container_block`].
/// For chunked files it walks chunks, skips metadata/unknown chunks, and
/// returns the first GOP/Frame chunk payload as a [`ContainerBlock`].
/// Returns `None` at EOF or when the `ZIDX` chunk is reached.
fn read_next_data_block<R: Read + std::io::Seek>(
    cursor: &mut R,
    current_frame: u32,
    expect_per_gop_pixel_format: bool,
    expect_time_audio: bool,
    is_chunked: bool,
) -> Result<Option<zmbc_core::ContainerBlock>, JsValue> {
    if !is_chunked {
        return zmbc_core::read_container_block(
            &mut *cursor,
            current_frame as u64,
            expect_per_gop_pixel_format,
            expect_time_audio,
        )
        .map_err(|e| e.to_string().into());
    }

    loop {
        let (name, payload) = match zmbc_core::read_chunk(&mut *cursor) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };
        match &name {
            b"GOP\0" | b"FRAM" => {
                return zmbc_core::read_container_block(
                    &mut Cursor::new(payload),
                    current_frame as u64,
                    expect_per_gop_pixel_format,
                    expect_time_audio,
                )
                .map_err(|e| e.to_string().into());
            }
            b"ZIDX" => return Ok(None),
            _ => continue,
        }
    }
}

#[wasm_bindgen]
impl ZmbcWasmDecoder {
    /// Create a new decoder from a full `.zmbc` byte buffer.
    ///
    /// Parses the 32-byte header and the footer index (if present). Returns
    /// an error if the header is malformed. The decoder starts unpositioned;
    /// the first call to [`decode_frame`](Self::decode_frame) will seek to
    /// the nearest keyframe and replay forward.
    ///
    /// For range-request streaming, use [`new_streaming`](Self::new_streaming)
    /// instead — it doesn't require the full file buffer.
    #[wasm_bindgen(constructor)]
    pub fn new(buffer: &[u8]) -> Result<ZmbcWasmDecoder, JsValue> {
        // auto-detect chunked format and read header accordingly.
        let header = read_header_from_buffer(buffer)?;
        let bpp = header.pixel_format.bpp();
        // §E.7: the ZIDX chunk always sits right after the ZMBC header
        // (one read); a bogus index CRC falls back to sequential scanning.
        let (index_entries, gop_base) = parse_index_entries(buffer);
        // metadata is discovered via fourcc chunk walk, not header field.
        let metadata_json = parse_metadata_json(buffer);
        Self::build(
            header,
            bpp,
            index_entries,
            gop_base,
            Some(buffer.to_vec()),
            metadata_json,
        )
    }

    /// Create a streaming decoder from the 32-byte header buffer and a JS
    /// array of index entries `[{offset, is_keyframe},...]`.
    ///
    /// Does **not** store the full `.zmbc` file — use
    /// [`decode_frame_block`](Self::decode_frame_block) to feed individual
    /// frame-block bytes fetched on demand via `Content-Range`.
    ///
    /// `decode_frame(n)` still works for the already-decoded (cached) frame,
    /// but sequential forward and random seeks require the caller to fetch
    /// the raw frame-block bytes and pass them to `decode_frame_block`.
    #[wasm_bindgen(js_name = newStreaming)]
    pub fn new_streaming(
        header_buf: &[u8],
        index_entries_js: JsValue,
    ) -> Result<ZmbcWasmDecoder, JsValue> {
        // auto-detect chunked format in header_buf.
        let header = read_header_from_buffer(header_buf).map_err(|e| format!("bad header: {e}"))?;
        let bpp = header.pixel_format.bpp();

        let index_entries = parse_index_entries_from_js(index_entries_js)
            .map_err(|e| format!("bad index entries: {e}"))?;

        // Streaming mode: the JS side passes file-absolute offsets in the
        // entries, so the wasm `footer_index` getter mirrors them verbatim
        // (gop_base only shifts cumulative sums, which streaming does not
        // recompute).
        Self::build(header, bpp, index_entries, 0, None, None)
    }

    /// Return header metadata for canvas sizing and playback timing.
    #[wasm_bindgen(getter)]
    pub fn header(&self) -> HeaderInfo {
        HeaderInfo {
            width: self.header.width,
            height: self.header.height,
            pixel_format: u8::from(self.header.pixel_format),
            compression: u8::from(self.header.compression),
            audio_codec: u8::from(self.header.audio_codec),
            audio_channels: self.header.audio_channels,
            audio_sample_rate: self.header.audio_sample_rate,
            framerate_num: self.header.framerate.num,
            framerate_den: self.header.framerate.den,
            flags: self.header.flags.as_byte(),
            audio_bits_per_sample: self.header.audio_bits_per_sample,
            frame_count: self.frame_count(),
            display_aspect_ratio: self.header.display_aspect_ratio,
        }
    }

    /// Metadata as a JSON string (title, author, date, description, tags,
    /// pouet_id). `None` when no metadata block is present or parsing fails.
    /// Parsed at construction time from the `.zmbc` metadata block.
    #[wasm_bindgen(getter)]
    pub fn metadata_json(&self) -> Option<String> {
        self.metadata_json.clone()
    }

    /// Audio bytes from the most recently decoded GOP block. FLAC is
    /// compressed; Opus is planar little-endian f32 PCM decoded in WASM.
    /// Returns an empty `Uint8Array` when no audio is available.
    #[wasm_bindgen(getter)]
    pub fn last_audio(&self) -> Uint8Array {
        let out = Uint8Array::new_with_length(self.last_audio.len() as u32);
        out.copy_from(&self.last_audio);
        out
    }

    /// The absolute frame number of the first frame in the GOP that
    /// produced `last_audio`. The JS player uses this to compute
    /// per-frame audio start offsets for correct A/V sync.
    #[wasm_bindgen(getter)]
    pub fn last_audio_start_frame(&self) -> u32 {
        self.last_audio_start_frame
    }

    /// True when `last_audio` is planar little-endian f32 PCM produced
    /// by the direct WASM Opus decoder; false for compressed FLAC/no audio.
    #[wasm_bindgen(getter)]
    pub fn last_audio_pcm(&self) -> bool {
        self.last_audio_pcm
    }

    /// Sample rate of PCM `last_audio`, or 0 when it is compressed/no audio.
    #[wasm_bindgen(getter)]
    pub fn last_audio_sample_rate(&self) -> u32 {
        self.last_audio_sample_rate
    }

    /// Channel count of PCM `last_audio`, or 0 when it is compressed/no audio.
    #[wasm_bindgen(getter)]
    pub fn last_audio_channels(&self) -> u8 {
        self.last_audio_channels
    }

    /// Reset every `last_audio*` field, including the raw-Opus sidecar.
    ///
    /// A stale sidecar would label a silent GOP as carrying packets, so the
    /// group is cleared as a unit rather than field-by-field at each site.
    fn clear_last_audio(&mut self) {
        self.last_audio.clear();
        self.last_audio_pcm = false;
        self.last_audio_sample_rate = 0;
        self.last_audio_channels = 0;
        self.last_raw_opus = RawOpusInfo::default();
    }

    /// Hand Opus GOPs to JS as **raw packets** instead of decoding them here.
    ///
    /// The caller opts in after confirming `AudioDecoder` supports Opus; the
    /// wasm decoder remains the fallback for browsers that do not. See
    /// [`RawOpusInfo`] for why: the in-wasm decode runs below real-time.
    ///
    /// Affects GOPs decoded *after* this call; already-cached audio is not
    /// reinterpreted.
    #[wasm_bindgen]
    pub fn set_opus_passthrough(&mut self, on: bool) {
        self.opus_passthrough = on;
    }

    /// True when `last_audio` holds raw Opus packets for `AudioDecoder`
    /// rather than PCM. Mutually exclusive with `last_audio_pcm`.
    #[wasm_bindgen(getter)]
    pub fn last_audio_raw_opus(&self) -> bool {
        self.last_raw_opus.active
    }

    /// §6.35 packet lengths for `last_audio`, in order. Empty unless
    /// `last_audio_raw_opus` is true.
    #[wasm_bindgen(getter)]
    pub fn last_audio_packet_lens(&self) -> Uint16Array {
        let out = Uint16Array::new_with_length(self.last_raw_opus.packet_lens.len() as u32);
        out.copy_from(&self.last_raw_opus.packet_lens);
        out
    }

    /// Encoder lookahead to drop once from the head of the decoded stream.
    #[wasm_bindgen(getter)]
    pub fn last_audio_pre_skip(&self) -> u32 {
        self.last_raw_opus.pre_skip as u32
    }

    /// Samples per channel this GOP owes its timeline slot (the R.8 span).
    #[wasm_bindgen(getter)]
    pub fn last_audio_span_samples(&self) -> u32 {
        self.last_raw_opus.span_samples
    }

    /// Total frame count. The header's `frame_count` field is authoritative.
    /// The footer index is per-GOP, so its length is the number of GOP blocks,
    /// not the number of frames, and must not be used as a frame count.
    #[wasm_bindgen(getter)]
    pub fn frame_count(&self) -> u32 {
        self.header.frame_count
    }

    /// Width (in pixels) of the most recently decoded GOP block's frames.
    /// For a single-resolution `.zmbc` this equals `header.width`; for a
    /// multi-res `.zmbc` (ROADMAP §6.34) it tracks each GOP's own width
    /// so the JS player can size the WebGL texture correctly per frame.
    /// ROADMAP — per-frame-dim propagation.
    #[wasm_bindgen(getter)]
    pub fn last_gop_width(&self) -> u16 {
        self.last_gop_width
    }

    /// Height (in pixels) of the most recently decoded GOP block's frames.
    /// Symmetric with [`ZmbcWasmDecoder::last_gop_width`]. ROADMAP .
    #[wasm_bindgen(getter)]
    pub fn last_gop_height(&self) -> u16 {
        self.last_gop_height
    }

    /// The footer index entries as a JS array of `{offset, is_keyframe}` objects,
    /// or `null` if no footer index was parsed.
    #[wasm_bindgen(getter)]
    pub fn footer_index(&self) -> JsValue {
        if self.index_entries.is_empty() {
            return JsValue::NULL;
        }
        let arr = Array::new_with_length(self.index_entries.len() as u32);
        for (i, _e) in self.index_entries.iter().enumerate() {
            let obj = Object::new();
            js_sys::Reflect::set(
                &obj,
                &JsValue::from_str("offset"),
                &JsValue::from_f64(
                    gop_offset_from_base(&self.index_entries, i, self.gop_base) as f64
                ),
            )
            .ok();
            js_sys::Reflect::set(
                &obj,
                &JsValue::from_str("is_keyframe"),
                &JsValue::from_bool(true),
            )
            .ok();
            js_sys::Reflect::set(
                &obj,
                &JsValue::from_str("frame_count"),
                &JsValue::from_f64(f64::from(self.index_entries[i].frame_count)),
            )
            .ok();
            arr.set(i as u32, obj.into());
        }
        arr.into()
    }

    /// Decode frame `target` into RGBA pixels.
    ///
    /// In full-file mode, this finds the nearest keyframe and replays forward.
    /// In streaming mode (no buffer), only the already-cached current-frame
    /// path works; for forward/seek, call [`decode_frame_block`](Self::decode_frame_block).
    ///
    /// Returns a `Uint8Array` of `width × height × 4` RGBA bytes, row-major.
    pub fn decode_frame(&mut self, target: u32) -> Result<Uint8Array, JsValue> {
        if target >= self.frame_count() {
            return Err(format!(
                "frame index {target} out of range ({} frames)",
                self.frame_count()
            )
            .into());
        }

        // cached path: return the RGBA from a prior decode via a
        // zero-copy `Uint8Array::view` of the cached RGBA buffer. The
        // returned Uint8Array is a view into WASM memory and is valid
        // only until the next decode/seek operation (the JS caller must
        // consume the frame synchronously). The cache is invalidated
        // whenever `cache_seq` increments, which happens on every
        // `decode_frame_block` / `seek_and_replay` call.
        if target == self.cached_target
            && self.cache_seq == self.cached_seq
            && !self.cached_pixels.is_empty()
        {
            // SAFETY: Uint8Array::view creates a JS TypedArray that points
            // directly into WASM linear memory at the address of
            // self.cached_pixels. As long as self.cached_pixels is alive
            // (it is — owned by the decoder struct) and not reallocated
            // (the Vec is immutably borrowed for the view, and the caller
            // consumes the frame synchronously before the next decode
            // call that might modify cached_pixels), the view is valid.
            self.last_audio = self.cached_audio.clone();
            self.last_audio_pcm = self.cached_audio_pcm;
            self.last_audio_sample_rate = self.cached_audio_sample_rate;
            self.last_audio_channels = self.cached_audio_channels;
            self.last_audio_start_frame = self.cached_audio_start_frame;
            self.last_raw_opus = self.cached_raw_opus.clone();
            return Ok(unsafe { Uint8Array::view(&self.cached_pixels) });
        }

        // Seek path: find nearest keyframe and replay forward.
        self.seek_and_replay(target)
    }

    /// Decode a single container block's raw bytes (streaming mode).
    ///
    /// The caller is responsible for fetching the right bytes (e.g. via
    /// `Content-Range: bytes=<offset>-<end>`) and passing them here. The
    /// block is a per-GOP `GopBlock`; the on-disk GOP-block discriminator bit
    /// selects the decoded path.
    ///
    /// Returns a `Uint8Array` whose layout is:
    ///   bytes 0..4  : u32 little-endian frame count
    ///   bytes 4..8  : u32 little-endian audio payload length (0 if no audio)
    ///   bytes 8..8+N: raw FLAC audio bytes (N = audio payload length)
    ///   bytes 8+N.. : concatenated RGBA pixels for every decoded frame
    ///
    /// For a `GopBlock` the count is the
    /// number of frames in the GOP, allowing the caller to buffer and step
    /// through individual frames without fetching a new block on every tick.
    /// Decode **only** a GOP block's audio, skipping its video entirely.
    ///
    /// Returns `{ pcm, sampleRate, channels }` where `pcm` is planar
    /// little-endian f32, or `null` when the GOP carries no audio.
    ///
    /// The player's decode-ahead is bounded by decoded-*pixel* memory
    /// (`DECODED_LOOKAHEAD_MAX_BYTES`, 192 MB of RGBA — ROADMAP ), which
    /// at the default 500-frame GOP is exceeded from 640×400 upwards. Above
    /// that ceiling the whole pre-decode was skipped, so audio prefetch died as
    /// collateral damage and every GOP boundary became a synchronous whole-GOP
    /// fetch + decode with the audio on the critical path (`OPUS.md` F6). A
    /// GOP's PCM is ~2 MB against 614 MB of pixels, so it can always be decoded
    /// ahead; this entry point is how.
    ///
    /// `&self`, deliberately: this touches none of the streaming state
    /// (`self.decoder`, `last_*`, the frame cache), so it is safe to call for a
    /// future block while sequential playback continues undisturbed.
    #[wasm_bindgen]
    pub fn decode_gop_audio_only(
        &self,
        block_bytes: &[u8],
        gop_start_frame: u32,
    ) -> Result<JsValue, JsValue> {
        // the streaming path may receive either a raw GOP block or a
        // full fourcc chunk (`GOP\0` header + payload + CRC). Strip the chunk
        // envelope just like `decode_frame_block` / `open_gop_stream` do —
        // without it, a chunked file hands the `GOP\0` header to
        // `read_container_block` as a block lead-in, which reads garbage
        // sizes and fails ("frame block size … exceeds max allowed payload").
        // That made the audio-only prefetch miss on every real file and left
        // every boundary to decode the GOP's Opus inline — the glitch this
        // prefetch exists to hide.
        let block_payload = block_payload_from_bytes(block_bytes);
        let expect_time_audio = self.header.flags.has_per_gop_time_audio_block();
        let block = zmbc_core::read_container_block(
            Cursor::new(block_payload),
            block_payload.len() as u64,
            self.header.flags.has_per_gop_pixel_format(),
            expect_time_audio,
        )
        .map_err(|e| JsValue::from_str(&format!("read GOP block: {e}")))?
        .ok_or_else(|| JsValue::from_str("empty GOP block"))?;
        let zmbc_core::ContainerBlock::Gop(g) = block;

        if g.audio.gop_audio_payload.is_empty() {
            return Ok(JsValue::NULL);
        }
        if self.header.audio_codec != zmbc_core::AudioCodec::Opus {
            // FLAC keeps the compressed-blob path through the browser decoder;
            // there is nothing cheap to pre-decode here.
            return Ok(JsValue::NULL);
        }

        let cap = if g.audio.gop_audio_uncompressed > 0 {
            g.audio.gop_audio_uncompressed as usize
        } else {
            self.header.max_audio_payload_bytes()
        };
        let payload = zmbc_core::decompress_audio(
            &g.audio.gop_audio_payload,
            self.header.compression,
            self.header.flags.has_audio_payload_raw(),
            cap,
        )
        .map_err(|e| JsValue::from_str(&format!("audio decompress: {e}")))?;

        let params = resolve_opus_gop_params(
            &g,
            self.header.audio_codec,
            self.header.audio_channels,
            self.header.audio_sample_rate,
            self.header.framerate,
        )
        .map_err(|e| JsValue::from_str(&e))?;
        // In passthrough mode the packets go to the browser's AudioDecoder;
        // otherwise this prefetch pays the same below-real-time in-wasm decode
        // the boundary does, which is what it exists to avoid.
        let (bytes, raw) = if self.opus_passthrough {
            let (table, fit) = fit_opus_gop(&g, gop_start_frame, &params)
                .map_err(|e| JsValue::from_str(&format!("Opus decode: {e}")))?;
            (
                payload.clone(),
                Some((
                    table.packet_lens.clone(),
                    table.pre_skip,
                    fit.expected as u32,
                )),
            )
        } else {
            (
                decode_opus_gop_checked(&payload, &g, gop_start_frame, &params)
                    .map_err(|e| JsValue::from_str(&format!("Opus decode: {e}")))?,
                None,
            )
        };

        let out = Uint8Array::new_with_length(bytes.len() as u32);
        out.copy_from(&bytes);
        let obj = Object::new();
        js_sys::Reflect::set(&obj, &JsValue::from_str("pcm"), &out)?;
        if let Some((lens, pre_skip, span)) = raw {
            // `pcm` carries raw Opus packets, not PCM; these three fields are
            // what JS needs to frame them for AudioDecoder.
            let lens_arr = Uint16Array::new_with_length(lens.len() as u32);
            lens_arr.copy_from(&lens);
            js_sys::Reflect::set(&obj, &JsValue::from_str("rawOpus"), &JsValue::TRUE)?;
            js_sys::Reflect::set(&obj, &JsValue::from_str("packetLens"), &lens_arr)?;
            js_sys::Reflect::set(
                &obj,
                &JsValue::from_str("preSkip"),
                &JsValue::from_f64(pre_skip as f64),
            )?;
            js_sys::Reflect::set(
                &obj,
                &JsValue::from_str("spanSamples"),
                &JsValue::from_f64(span as f64),
            )?;
        }
        js_sys::Reflect::set(
            &obj,
            &JsValue::from_str("sampleRate"),
            &JsValue::from_f64(params.sample_rate as f64),
        )?;
        js_sys::Reflect::set(
            &obj,
            &JsValue::from_str("channels"),
            &JsValue::from_f64(params.channels as f64),
        )?;
        Ok(obj.into())
    }

    /// Resolve a GOP block's audio into `last_audio*` + the raw-Opus sidecar.
    ///
    /// Shared by `decode_frame_block` and `open_gop_stream` so the two cannot
    /// disagree about a file — a divergence here would make a GOP play in one
    /// path and fall silent in the other.
    fn resolve_block_audio(
        &mut self,
        g: &zmbc_core::GopBlock,
        gop_start_frame: u32,
    ) -> Result<(), String> {
        // Decompress audio payload (zlib/zstd-compressed FLAC)
        // to raw FLAC bytes for Web Audio API decoding.
        //
        // The cap is the GOP's own recorded uncompressed audio
        // size, not `max_audio_payload_bytes()`: that header-derived
        // bound is one second of PCM (channels × bytes × rate, e.g.
        // 192 KiB at 48 kHz stereo), which multi-second GOPs exceed
        // (256 frames @ 70 fps ≈ 3.65 s ≈ 701 KiB of FLAC — the
        // exact value the encoder records in the lead-in). Mirrors
        // the video path, which sizes its decompression from the
        // lead-in's uncompressed size. Falls back to the header
        // bound only when the lead-in value is 0 (defensive).
        self.last_audio_start_frame = gop_start_frame;
        if !g.audio.gop_audio_payload.is_empty() {
            let cap = if g.audio.gop_audio_uncompressed > 0 {
                g.audio.gop_audio_uncompressed as usize
            } else {
                self.header.max_audio_payload_bytes()
            };
            // §R.9: raw-audio files (FLAG_AUDIO_PAYLOAD_RAW) carry
            // the native FLAC/Opus stream verbatim — no zlib/zstd
            // decompress. Legacy files decompress as before.
            match zmbc_core::decompress_audio(
                &g.audio.gop_audio_payload,
                self.header.compression,
                self.header.flags.has_audio_payload_raw(),
                cap,
            ) {
                Ok(d) => {
                    if self.header.audio_codec == zmbc_core::AudioCodec::Opus {
                        // Degrade to silence rather than aborting the
                        // block, exactly as `seek_and_replay` does. A
                        // `?` here threw away every PIXEL of a GOP that
                        // decoded perfectly, over an audio defect the
                        // desktop player does not even notice — which
                        // is how a one-sample table error surfaced as a
                        // fatal "Decode error: Opus decode: …".
                        // The audio decode sits on the same critical
                        // path as the video, inside the same call. It is
                        // timed separately because a GOP's worth of Opus
                        // is ~255 packets of pure-Rust decode, which is
                        // not obviously cheaper than the pixels.
                        let t_audio = diag::now_ms();
                        let passthrough = self.opus_passthrough;
                        let outcome = resolve_opus_gop_params(
                            g,
                            self.header.audio_codec,
                            self.header.audio_channels,
                            self.header.audio_sample_rate,
                            self.header.framerate,
                        )
                        .and_then(|params| {
                            if passthrough {
                                // Same acceptance rule as the decoding
                                // path — only the codec call is skipped.
                                fit_opus_gop(g, gop_start_frame, &params)
                                    .map_err(|e| format!("Opus decode: {e}"))
                                    .map(|(table, fit)| {
                                        (
                                            params,
                                            Vec::new(),
                                            RawOpusInfo {
                                                active: true,
                                                packet_lens: table.packet_lens.clone(),
                                                pre_skip: table.pre_skip,
                                                span_samples: fit.expected as u32,
                                            },
                                        )
                                    })
                            } else {
                                decode_opus_gop_checked(&d, g, gop_start_frame, &params)
                                    .map_err(|e| format!("Opus decode: {e}"))
                                    .map(|pcm| (params, pcm, RawOpusInfo::default()))
                            }
                        });
                        diag::timing(&format!(
                            "GOP audio: Opus {} {:.0}ms ({} KiB payload)",
                            if passthrough { "passthrough" } else { "decode" },
                            diag::now_ms() - t_audio,
                            d.len() / 1024,
                        ));
                        match outcome {
                            Ok((params, pcm, raw)) => {
                                self.last_audio_sample_rate = params.sample_rate;
                                self.last_audio_channels = params.channels;
                                if raw.active {
                                    // The packets travel to JS verbatim.
                                    self.last_audio = d.clone();
                                    self.last_audio_pcm = false;
                                } else {
                                    self.last_audio = pcm;
                                    self.last_audio_pcm = true;
                                }
                                self.last_raw_opus = raw;
                            }
                            Err(e) => {
                                diag::warn(&format!(
                                    "GOP at frame {gop_start_frame}: Opus decode failed, \
                                     this GOP plays SILENT — {e}"
                                ));
                                self.last_audio.clear();
                                self.last_audio_pcm = false;
                                self.last_audio_sample_rate = 0;
                                self.last_audio_channels = 0;
                                self.last_raw_opus = RawOpusInfo::default();
                            }
                        }
                    } else {
                        self.last_audio = d.clone();
                        self.last_audio_pcm = false;
                        self.last_audio_sample_rate = 0;
                        self.last_audio_channels = 0;
                        self.last_raw_opus = RawOpusInfo::default();
                    }
                }
                Err(e) => {
                    self.clear_last_audio();
                    return Err(format!("audio decompress: {e}"));
                }
            }
        } else {
            self.clear_last_audio();
        }
        Ok(())
    }

    #[wasm_bindgen]
    pub fn decode_frame_block(&mut self, block_bytes: &[u8]) -> Result<Uint8Array, JsValue> {
        let next_frame = self.current_frame.map_or(0, |c| c + 1);
        // the streaming path may receive either a raw GOP block or a
        // full fourcc chunk (`GOP\0` header + payload + CRC). Strip the
        // chunk envelope if present; leave raw blocks untouched for backward
        // compatibility with existing unit tests.
        let block_payload = block_payload_from_bytes(block_bytes);
        let mut cursor = Cursor::new(block_payload);
        let block = zmbc_core::read_container_block(
            &mut cursor,
            next_frame as u64,
            self.header.flags.has_per_gop_pixel_format(),
            self.header.flags.has_per_gop_time_audio_block(),
        )
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "decodeFrameBlock: empty payload".to_string())?;

        let (frame_count, audio_payload, pixels) = match block {
            zmbc_core::ContainerBlock::Gop(g) => {
                // ROADMAP / §6.34: size the inner ZmbzDecoder to
                // the current GOP's gop_width × gop_height so multi-res
                // streaming playback works. Each GOP block is self-
                // contained (starts with a keyframe) so recreating is
                // safe and the right thing — a stale `prev_frame` sized
                // for a previous GOP's dims would corrupt any smaller
                // (or larger) current GOP's RGBA output.
                // also honor the GOP's own pixel format when it
                // stamps one (native-format variants concat); the header
                // bpp is the greedy-max fallback.
                let gop_bpp = match g.gop_pixel_format {
                    Some(fmt) => PixelFormat::try_from(fmt)
                        .map(|p| p.bpp())
                        .unwrap_or(self.bpp),
                    None => self.bpp,
                };
                self.decoder = ZmbzDecoder::try_new(g.gop_width, g.gop_height, gop_bpp)
                    .ok_or_else(|| "failed to create decoder for streaming GOP".to_string())?;
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                // Phase timing: a whole-GOP decode is the single most expensive
                // thing the player does and it sits on the GOP-boundary
                // critical path, so its three parts are measured separately —
                // container decompress, the per-frame ZMBV loop, and the
                // accumulation of the frames into one buffer.
                let _t_decompress = diag::now_ms();
                let decompressed = zmbc_core::decompress(
                    &g.video.gop_video_payload,
                    self.header.compression,
                    g.video.gop_video_uncompressed as usize,
                )
                .map_err(|e| e.to_string())?;
                let _ms_decompress = diag::now_ms() - _t_decompress;

                let _t_frames = diag::now_ms();
                let mut stream = zmbc_core::GopStreamDecoder::new(
                    &mut self.decoder,
                    &decompressed,
                    g.video.keyframe_decompressed,
                    n_minus_one,
                );
                let mut frame_count: u32 = 0;
                // Pre-size the accumulation buffer. A GOP is ~100 MB of RGBA,
                // and growing that from empty reallocates and memcpys the
                // whole buffer ~27 times. `gop_video_uncompressed` is the
                // decoder's own figure for the decoded size, so this is exact
                // rather than a guess.
                let mut pixels: Vec<u8> = Vec::with_capacity(
                    (g.gop_width as usize)
                        .saturating_mul(g.gop_height as usize)
                        .saturating_mul(4)
                        .saturating_mul(g.frame_count as usize),
                );
                let mut _ms_copy = 0.0f64;
                while let Some(df) = stream.try_next().map_err(|e| e.to_string())? {
                    let _t_c = diag::now_ms();
                    pixels.extend_from_slice(&df.pixels);
                    _ms_copy += diag::now_ms() - _t_c;
                    frame_count += 1;
                }
                let _ms_frames = diag::now_ms() - _t_frames;
                diag::timing(&format!(
                    "GOP decode: decompress {:.0}ms ({} KiB -> {} KiB), \
                     frames {:.0}ms ({} frames, {:.1}ms/frame), \
                     accumulate {:.0}ms -> {:.1} MiB",
                    _ms_decompress,
                    g.video.gop_video_payload.len() / 1024,
                    decompressed.len() / 1024,
                    _ms_frames - _ms_copy,
                    frame_count,
                    if frame_count > 0 {
                        (_ms_frames - _ms_copy) / frame_count as f64
                    } else {
                        0.0
                    },
                    _ms_copy,
                    pixels.len() as f64 / 1048576.0,
                ));

                // ROADMAP / §6.34: capture the actual per-GOP dims
                // before the next block has a chance to overwrite the
                // decoder's internal prev_frame. The JS player reads
                // these via the `last_gop_width` / `last_gop_height`
                // WASM-bound getters to size the WebGL texture + canvas
                // per frame for multi-res playback.
                self.last_gop_width = g.gop_width;
                self.last_gop_height = g.gop_height;

                // cache the last frame's RGBA from this GOP block
                // so a subsequent `decode_frame(last_frame_index)` returns
                // a zero-copy `Uint8Array::view` instead of re-decoding.
                // Bump epoch so the cache key is fresh for this block's
                // decoded output.
                self.cache_seq += 1;
                let last_frame_idx = next_frame + frame_count.saturating_sub(1);
                self.cached_target = last_frame_idx;
                self.cached_seq = self.cache_seq;
                let frame_size = (g.gop_width as usize) * (g.gop_height as usize) * 4;
                if frame_count > 0 && frame_size > 0 {
                    let last_start = pixels.len().saturating_sub(frame_size);
                    self.cached_pixels = pixels[last_start..].to_vec();
                } else {
                    self.cached_pixels.clear();
                }

                // Resolve audio (FLAC/Opus) into `last_audio*` + the
                // raw-Opus sidecar. Shared with `open_gop_stream` — see
                // `resolve_block_audio`.
                self.resolve_block_audio(&g, next_frame)
                    .map_err(|e| JsValue::from_str(&e))?;
                let audio_payload = self.last_audio.clone();

                self.cached_audio = self.last_audio.clone();
                self.cached_audio_pcm = self.last_audio_pcm;
                self.cached_audio_sample_rate = self.last_audio_sample_rate;
                self.cached_audio_channels = self.last_audio_channels;
                self.cached_audio_start_frame = self.last_audio_start_frame;
                self.cached_raw_opus = self.last_raw_opus.clone();
                (frame_count, audio_payload, pixels)
            }
        };

        self.current_frame = Some(next_frame + frame_count.saturating_sub(1));

        let audio_len = audio_payload.len() as u32;
        let mut result = Vec::with_capacity(4 + 4 + audio_payload.len() + pixels.len());
        result.extend_from_slice(&frame_count.to_le_bytes());
        result.extend_from_slice(&audio_len.to_le_bytes());
        result.extend_from_slice(&audio_payload);
        result.extend_from_slice(&pixels);

        let out = Uint8Array::new_with_length(result.len() as u32);
        out.copy_from(&result);
        Ok(out)
    }

    /// Open a GOP for batched frame delivery.
    ///
    /// Decompresses the video body and resolves audio, but decodes **no**
    /// pixels — frames come from `stream_next_batch`. This is what keeps a
    /// 467 MiB GOP from ever existing as a single buffer.
    ///
    /// `skip_audio` is set when the JS player's audio-only prefetch
    /// (`decode_gop_audio_only`, OPUS.md F6) already delivered this GOP's
    /// PCM to its timeline. The inline `resolve_block_audio` is then pure
    /// duplicate work on the boundary's critical path — in the non-passthrough
    /// fallback it is a whole-GOP pure-Rust Opus decode (~6.7 s for 5.1 s of
    /// audio), and even in passthrough mode the browser-side `AudioDecoder`
    /// pass it feeds is the 27-120 ms stall that makes every boundary hitch.
    #[wasm_bindgen]
    pub fn open_gop_stream(
        &mut self,
        block_bytes: &[u8],
        gop_start_frame: u32,
        skip_audio: bool,
    ) -> Result<GopStreamInfo, JsValue> {
        self.open_gop_stream_impl(block_bytes, gop_start_frame, skip_audio)
            .map_err(|e| JsValue::from_str(&e))
    }

    /// Logic behind [`Self::open_gop_stream`], kept `String`-erroring and
    /// free of `JsValue` so it is callable from native `cargo test` — a
    /// `JsValue` (even just constructing one via `JsValue::from_str` on an
    /// error path) calls a wasm-bindgen imported function that panics
    /// ("function not implemented on non-wasm32 targets") outside a real
    /// wasm host. The `#[wasm_bindgen]` wrapper above is the only place
    /// that touches `JsValue`.
    fn open_gop_stream_impl(
        &mut self,
        block_bytes: &[u8],
        gop_start_frame: u32,
        skip_audio: bool,
    ) -> Result<GopStreamInfo, String> {
        let block_payload = block_payload_from_bytes(block_bytes);
        let mut cursor = Cursor::new(block_payload);
        let block = zmbc_core::read_container_block(
            &mut cursor,
            gop_start_frame as u64,
            self.header.flags.has_per_gop_pixel_format(),
            self.header.flags.has_per_gop_time_audio_block(),
        )
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "openGopStream: empty payload".to_string())?;
        let g = match block {
            zmbc_core::ContainerBlock::Gop(g) => g,
        };

        let gop_bpp = match g.gop_pixel_format {
            Some(fmt) => PixelFormat::try_from(fmt)
                .map(|p| p.bpp())
                .unwrap_or(self.bpp),
            None => self.bpp,
        };
        self.decoder = ZmbzDecoder::try_new(g.gop_width, g.gop_height, gop_bpp)
            .ok_or_else(|| "failed to create decoder for streaming GOP".to_string())?;
        // `self.decoder` is now replaced, exactly the state
        // `decode_frame_block`/`seek_and_replay` mutate alongside their own
        // `cache_seq` bump — so any frame memoised from a previous
        // (possibly different-resolution) GOP must be invalidated right
        // here, before any of the `?`s below. Every following step
        // (decompress, `resolve_block_audio`) is fallible; an early return
        // from one of them must not leave `self.decoder` replaced while the
        // memo epoch still reads as fresh — `decode_frame`'s staleness
        // check (`target == cached_target && cache_seq == cached_seq`)
        // would then still pass and hand back RGBA decoded by a decoder
        // that no longer exists. Bumping early is strictly safe: the worst
        // case is invalidating a memo that would still have been usable,
        // costing one re-decode.
        self.cache_seq += 1;

        let decompressed = zmbc_core::decompress(
            &g.video.gop_video_payload,
            self.header.compression,
            g.video.gop_video_uncompressed as usize,
        )
        .map_err(|e| e.to_string())?;

        // Skip the audio decode when the player already has this GOP's PCM
        // from the audio-only prefetch (see the doc on [`Self::open_gop_stream`]
        // for why the duplicate sits on the boundary's critical path). The
        // wasm sidecar stays stale from the previous GOP, but the JS worker
        // reports the block's own start frame when audio is skipped, and the
        // player's `_notifyAudioReady` no-ops on the empty payload.
        if !skip_audio {
            self.resolve_block_audio(&g, gop_start_frame)?;
        }

        self.last_gop_width = g.gop_width;
        self.last_gop_height = g.gop_height;
        let frame_count = g.frame_count as u32;
        self.open_gop = Some(crate::gop_stream::GopStream::new(
            decompressed,
            g.video.keyframe_decompressed,
            frame_count,
            g.gop_width,
            g.gop_height,
            STREAM_BATCH_MAX,
        ));
        self.stream_batch_frames = 0;
        self.current_frame = Some(gop_start_frame.saturating_sub(1));

        Ok(GopStreamInfo {
            frame_count,
            gop_width: g.gop_width,
            gop_height: g.gop_height,
        })
    }

    /// Decode the next batch. The returned view is valid only until the next
    /// call — the caller must copy it out before doing anything else.
    #[wasm_bindgen]
    pub fn stream_next_batch(&mut self, max_frames: u32) -> Result<Uint8Array, JsValue> {
        // Disjoint-field borrow: `open_gop.next_batch` needs `&mut
        // self.decoder` at the same time as `&mut self.open_gop`. The
        // fields don't overlap, but `self.open_gop.as_mut()` alone makes
        // the borrow checker see a borrow of all of `self`, which would
        // conflict with the `&mut self.decoder` argument. Destructuring
        // the struct up front borrows each field independently instead.
        let Self {
            open_gop, decoder, ..
        } = self;
        let stream = open_gop
            .as_mut()
            .ok_or_else(|| JsValue::from_str("no GOP stream is open"))?;
        let n = stream
            .next_batch(decoder, max_frames)
            .map_err(|e| JsValue::from_str(&e))?;
        self.stream_batch_frames = n;
        Ok(unsafe { Uint8Array::view(self.open_gop.as_ref().unwrap().batch_bytes(n)) })
    }

    #[wasm_bindgen(getter)]
    pub fn stream_batch_frame_count(&self) -> u32 {
        self.stream_batch_frames
    }

    #[wasm_bindgen(getter)]
    pub fn stream_frames_remaining(&self) -> u32 {
        self.open_gop.as_ref().map_or(0, |s| s.frames_remaining())
    }

    /// Release the open GOP's body and scratch buffer.
    #[wasm_bindgen]
    pub fn close_gop_stream(&mut self) {
        self.open_gop = None;
        self.stream_batch_frames = 0;
    }

    /// BPP derived from header at construction time. Exposed so the JS side
    /// doesn't need its own pixel-format→bpp mapping.
    #[wasm_bindgen(getter)]
    pub fn bpp(&self) -> u8 {
        self.bpp
    }
}

// ── Internal helpers ────────────────────────────────────────────────────────

/// Compute the file-absolute byte offset of GOP entry `idx` via cumulative sum
/// of preceding `keyframe_block_size` values, plus the decoder's `gop_base`
/// (§E.7 at-start: after the ZIDX chunk; legacy: first GOP chunk).
pub(crate) fn gop_offset_from_base(
    entries: &[zmbc_core::IndexEntry],
    idx: usize,
    gop_base: u64,
) -> u64 {
    gop_base
        + entries[..idx]
            .iter()
            .map(|e| e.keyframe_block_size as u64)
            .sum::<u64>()
}

/// auto-detect whether a buffer starts with a ZMBC chunk header
/// (chunked format: bytes 4-7 = 0x20_00_00_00 = length 32) or the
/// flat format (bytes 4-5 = VERSION u16 LE = 1).
///
/// Delegates to [`zmbc_core::ZmbcHeader::is_chunked`].
pub(crate) fn buffer_is_chunked(buffer: &[u8]) -> bool {
    zmbc_core::ZmbcHeader::is_chunked(buffer)
}

/// read a ZmbcHeader from a buffer that may be either chunked or
/// flat format. Auto-detects and handles both.
///
/// Delegates to [`zmbc_core::ZmbcHeader::read_auto`].
pub(crate) fn read_header_from_buffer(buffer: &[u8]) -> Result<zmbc_core::ZmbcHeader, String> {
    zmbc_core::ZmbcHeader::read_auto(buffer).map_err(|e| e.to_string())
}

impl ZmbcWasmDecoder {
    /// Shared construction logic for both `new` and `new_streaming`.
    fn build(
        header: zmbc_core::ZmbcHeader,
        bpp: u8,
        index_entries: Vec<zmbc_core::IndexEntry>,
        gop_base: u64,
        buffer: Option<Vec<u8>>,
        metadata_json: Option<String>,
    ) -> Result<Self, JsValue> {
        let decoder = ZmbzDecoder::try_new(header.width, header.height, bpp)
            .ok_or_else(|| format!("unsupported bpp: {bpp} (expected 8, 15, 16, 24, or 32)"))?;

        // ROADMAP capture initial dims into locals before the
        // struct literal moves `header` (ZmbcHeader is `Clone` but NOT
        // `Copy`). Subsequent field reads via `header.field` would
        // otherwise fail with E0382 "use of moved value: header" once
        // Rust evaluated the bare `header,` field of the struct literal.
        let initial_gop_w = header.width;
        let initial_gop_h = header.height;

        Ok(ZmbcWasmDecoder {
            buffer,
            header,
            index_entries,
            gop_base,
            bpp,
            decoder,
            current_frame: None,
            metadata_json,
            last_audio: Vec::new(),
            last_audio_pcm: false,
            last_audio_sample_rate: 0,
            last_audio_channels: 0,
            last_audio_start_frame: 0,
            last_gop_width: initial_gop_w,
            last_gop_height: initial_gop_h,
            cached_target: 0,
            cached_seq: 0,
            cached_pixels: Vec::new(),
            cached_audio: Vec::new(),
            cached_audio_pcm: false,
            cached_audio_sample_rate: 0,
            cached_audio_channels: 0,
            cached_audio_start_frame: 0,
            cached_raw_opus: RawOpusInfo::default(),
            last_raw_opus: RawOpusInfo::default(),
            opus_passthrough: false,
            cache_seq: 0,
            open_gop: None,
            stream_batch_frames: 0,
        })
    }

    /// Seek to `target`: find nearest keyframe, rebuild decoder, replay forward.
    /// Requires the full-file buffer; returns an error in streaming mode.
    fn seek_and_replay(&mut self, target: u32) -> Result<Uint8Array, JsValue> {
        let buffer = self.buffer.as_ref().ok_or_else(|| {
            "seek not supported in streaming mode — use decodeFrameBlock with fetched bytes"
                .to_string()
        })?;

        self.decoder = ZmbzDecoder::try_new(self.header.width, self.header.height, self.bpp)
            .ok_or_else(|| "failed to create decoder for seek".to_string())?;

        let is_chunked = buffer_is_chunked(buffer);
        let base_offset = if is_chunked {
            // §E.7: at-start files begin their GOP stream after the ZIDX
            // chunk; legacy files start at FIRST_GOP_OFFSET (or after a
            // leading META chunk, captured in gop_base).
            self.gop_base as usize
        } else {
            zmbc_core::HEADER_SIZE
        };
        let mut cursor = Cursor::new(&buffer[base_offset..]);
        let mut current_frame: u32 = 0;
        let mut last_rgba: Option<Vec<u8>> = None;

        while current_frame <= target {
            let block = read_next_data_block(
                &mut cursor,
                current_frame,
                self.header.flags.has_per_gop_pixel_format(),
                self.header.flags.has_per_gop_time_audio_block(),
                is_chunked,
            )?
            .ok_or_else(|| format!("EOF during seek replay at frame {current_frame}/{target}"))?;

            let advance = match &block {
                zmbc_core::ContainerBlock::Gop(g) => g.frame_count as u32,
            };
            let zmbc_core::ContainerBlock::Gop(g) = block;
            let rgba = {
                // ROADMAP / §6.34: size the inner
                // ZmbzDecoder to this GOP's gop_width /
                // gop_height so multi-res full-file seeks
                // resolve to per-GOP-sized RGBA outputs. Each
                // GOP block starts with a keyframe that fully
                // overwrites prev_frame, so recreating per GOP
                // is safe and correct. honor the GOP's
                // own pixel format when stamped (header bpp is
                // the greedy-max fallback).
                let gop_bpp = match g.gop_pixel_format {
                    Some(fmt) => PixelFormat::try_from(fmt)
                        .map(|p| p.bpp())
                        .unwrap_or(self.bpp),
                    None => self.bpp,
                };
                self.decoder = ZmbzDecoder::try_new(g.gop_width, g.gop_height, gop_bpp)
                    .ok_or_else(|| "failed to create decoder for seek GOP".to_string())?;
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let is_target_gop =
                    target >= current_frame && target < current_frame.saturating_add(advance);
                if is_target_gop {
                    // Prepare audio for the target GOP.
                    self.last_audio_start_frame = current_frame;
                    if !g.audio.gop_audio_payload.is_empty() {
                        // Cap from the lead-in's recorded uncompressed size
                        // (see decode_frame_block) — the header-derived
                        // one-second bound is too small for multi-second
                        // GOPs (256 frames @ 70 fps ≈ 701 KiB FLAC).
                        let cap = if g.audio.gop_audio_uncompressed > 0 {
                            g.audio.gop_audio_uncompressed as usize
                        } else {
                            self.header.max_audio_payload_bytes()
                        };
                        // §R.9: raw-audio files carry the native FLAC/Opus
                        // stream verbatim; legacy files are zlib/zstd-wrapped.
                        match zmbc_core::decompress_audio(
                            &g.audio.gop_audio_payload,
                            self.header.compression,
                            self.header.flags.has_audio_payload_raw(),
                            cap,
                        ) {
                            Ok(d) => {
                                if self.header.audio_codec == zmbc_core::AudioCodec::Opus {
                                    let resolved = resolve_opus_gop_params(
                                        &g,
                                        self.header.audio_codec,
                                        self.header.audio_channels,
                                        self.header.audio_sample_rate,
                                        self.header.framerate,
                                    );
                                    if let Err(e) = &resolved {
                                        // Sequential path: degrade to silence rather than
                                        // aborting the whole walk (the video is still good).
                                        diag::warn(&format!(
                                            "unsupported GOP Opus parameters: {e}"
                                        ));
                                        self.last_audio.clear();
                                        self.last_audio_pcm = false;
                                        self.last_audio_sample_rate = 0;
                                        self.last_audio_channels = 0;
                                        self.last_raw_opus = RawOpusInfo::default();
                                    }
                                    if let Ok(params) = resolved {
                                        // Passthrough hands the packets to the
                                        // browser's AudioDecoder; without it this
                                        // prefetch pays the same below-real-time
                                        // in-wasm decode the boundary does.
                                        let decoded = if self.opus_passthrough {
                                            fit_opus_gop(&g, current_frame, &params).map(
                                                |(table, fit)| {
                                                    (
                                                        d.clone(),
                                                        RawOpusInfo {
                                                            active: true,
                                                            packet_lens: table.packet_lens.clone(),
                                                            pre_skip: table.pre_skip,
                                                            span_samples: fit.expected as u32,
                                                        },
                                                    )
                                                },
                                            )
                                        } else {
                                            decode_opus_gop_checked(&d, &g, current_frame, &params)
                                                .map(|pcm| (pcm, RawOpusInfo::default()))
                                        };
                                        match decoded {
                                            Ok((bytes, raw)) => {
                                                self.last_audio = bytes;
                                                self.last_audio_pcm = !raw.active;
                                                self.last_audio_sample_rate = params.sample_rate;
                                                self.last_audio_channels = params.channels;
                                                self.last_raw_opus = raw;
                                            }
                                            Err(e) => {
                                                diag::warn(&format!(
                                                    "GOP at frame {current_frame}: Opus decode \
                                                     failed on the seek path, this GOP plays \
                                                     SILENT — {e}"
                                                ));
                                                self.last_audio.clear();
                                                self.last_audio_pcm = false;
                                                self.last_audio_sample_rate = 0;
                                                self.last_audio_channels = 0;
                                                self.last_raw_opus = RawOpusInfo::default();
                                            }
                                        }
                                    }
                                } else {
                                    self.last_audio = d;
                                    self.last_audio_pcm = false;
                                    self.last_audio_sample_rate = 0;
                                    self.last_audio_channels = 0;
                                    self.last_raw_opus = RawOpusInfo::default();
                                }
                            }
                            Err(e) => {
                                diag::warn(&format!(
                                    "GOP at frame {current_frame}: audio decompress failed — {e}"
                                ));
                                self.last_audio.clear();
                                self.last_audio_pcm = false;
                                self.last_audio_sample_rate = 0;
                                self.last_audio_channels = 0;
                                self.last_raw_opus = RawOpusInfo::default();
                            }
                        }
                    } else {
                        self.last_audio.clear();
                        self.last_audio_pcm = false;
                        self.last_audio_sample_rate = 0;
                        self.last_audio_channels = 0;
                        self.last_raw_opus = RawOpusInfo::default();
                    }
                }
                let decompressed = zmbc_core::decompress(
                    &g.video.gop_video_payload,
                    self.header.compression,
                    g.video.gop_video_uncompressed as usize,
                )
                .map_err(|e| e.to_string())?;
                let mut stream = zmbc_core::GopStreamDecoder::new(
                    &mut self.decoder,
                    &decompressed,
                    g.video.keyframe_decompressed,
                    n_minus_one,
                );
                let slot = if is_target_gop {
                    Some((target - current_frame) as usize)
                } else {
                    None
                };
                let mut last_pixels: Option<Vec<u8>> = None;
                let mut idx = 0usize;
                while let Some(df) = stream.try_next().map_err(|e| e.to_string())? {
                    if let Some(s) = slot {
                        if idx == s {
                            last_pixels = Some(df.pixels);
                            break;
                        }
                    } else {
                        last_pixels = Some(df.pixels);
                    }
                    idx += 1;
                }
                // ROADMAP / §6.34: capture the actual
                // per-GOP dims so the JS player can size the
                // WebGL texture correctly per frame. Critical
                // for multi-res files where per-GOP dims vary.
                self.last_gop_width = g.gop_width;
                self.last_gop_height = g.gop_height;
                last_pixels.ok_or_else(|| "GOP decode returned zero frames".to_string())?
            };
            last_rgba = Some(rgba);
            current_frame = current_frame.saturating_add(advance);
        }

        let rgba = last_rgba.ok_or_else(|| "no frames decoded during seek".to_string())?;
        self.current_frame = Some(target);
        // update cache with fresh epoch.
        self.cache_seq += 1;
        self.cached_target = target;
        self.cached_seq = self.cache_seq;
        self.cached_pixels = rgba;
        self.cached_audio = self.last_audio.clone();
        self.cached_audio_pcm = self.last_audio_pcm;
        self.cached_audio_sample_rate = self.last_audio_sample_rate;
        self.cached_audio_channels = self.last_audio_channels;
        self.cached_audio_start_frame = self.last_audio_start_frame;
        // SAFETY: Same contract as the cache-hit path above.
        // self.cached_pixels was just assigned (owned by the decoder)
        // and the JS caller is expected to consume the frame
        // synchronously before the next decode/seek call.
        Ok(unsafe { Uint8Array::view(&self.cached_pixels) })
    }

    /// O(n) decode from frame 0 (fallback when no footer index present).
    #[allow(dead_code)]
    fn decode_frame_fallback(&self, target: u32) -> Result<Uint8Array, JsValue> {
        let buffer = self
            .buffer
            .as_ref()
            .ok_or_else(|| "decode_frame_fallback requires full-file buffer".to_string())?;

        let header = read_header_from_buffer(buffer).map_err(|e| e.to_string())?;

        // ROADMAP / §6.34: each GopBlock match arm declares its
        // own scoped `ZmbzDecoder` sized to that GOP's gop_width /
        // gop_height. The previous single-init at function-top used
        // header-only dims, which would corrupt multi-res file playback.

        let base_offset = if buffer_is_chunked(buffer) {
            // §E.7: at-start files begin their GOP stream after the ZIDX
            // chunk; legacy files start at FIRST_GOP_OFFSET (or after a
            // leading META chunk, captured in gop_base).
            self.gop_base as usize
        } else {
            zmbc_core::HEADER_SIZE
        };
        let mut cursor = Cursor::new(&buffer[base_offset..]);
        let mut current_frame: u32 = 0;
        let mut last_rgba: Option<Vec<u8>> = None;
        while current_frame <= target {
            let block = zmbc_core::read_container_block(
                &mut cursor,
                current_frame as u64,
                self.header.flags.has_per_gop_pixel_format(),
                self.header.flags.has_per_gop_time_audio_block(),
            )
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("walk: EOF at frame {current_frame}/{target}"))?;
            let advance = match &block {
                zmbc_core::ContainerBlock::Gop(g) => g.frame_count as u32,
            };
            let zmbc_core::ContainerBlock::Gop(g) = block;
            let rgba = {
                // ROADMAP / §6.34: size the inner
                // ZmbzDecoder (local in this fallback)
                // to this GOP's gop_width / gop_height.
                let mut decoder = ZmbzDecoder::try_new(g.gop_width, g.gop_height, self.bpp)
                    .ok_or_else(|| "failed to create decoder for fallback GOP".to_string())?;
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let end_frame = current_frame.saturating_add(advance);
                let is_target_gop = target >= current_frame && target < end_frame;
                let decompressed = zmbc_core::decompress(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed as usize,
                )
                .map_err(|e| e.to_string())?;
                let mut stream = zmbc_core::GopStreamDecoder::new(
                    &mut decoder,
                    &decompressed,
                    g.video.keyframe_decompressed,
                    n_minus_one,
                );
                let slot = if is_target_gop {
                    Some((target - current_frame) as usize)
                } else {
                    None
                };
                let mut last_pixels: Option<Vec<u8>> = None;
                let mut idx = 0usize;
                while let Some(df) = stream.try_next().map_err(|e| e.to_string())? {
                    if let Some(s) = slot {
                        if idx == s {
                            last_pixels = Some(df.pixels);
                            break;
                        }
                    } else {
                        last_pixels = Some(df.pixels);
                    }
                    idx += 1;
                }
                last_pixels.ok_or_else(|| "GOP decode returned zero frames".to_string())?
            };
            last_rgba = Some(rgba);
            current_frame = current_frame.saturating_add(advance);
        }

        let rgba = last_rgba.ok_or_else(|| "no frames decoded in walk".to_string())?;
        let out = Uint8Array::new_with_length(rgba.len() as u32);
        out.copy_from(&rgba);
        Ok(out)
    }
}

#[cfg(test)]
mod opus_tests {
    use super::{
        decode_opus_gop_checked, decode_opus_gop_pcm, gop_audio_sample_count,
        resolve_opus_gop_params, OpusGopParams, OPUS_PCM_SAMPLE_RATE,
    };
    use zmbc_core::{GopOpusPackets, OPUS_PACKET_SAMPLES_48K};

    /// Continuous 440 Hz stereo tone, `samples` frames per channel, as i16.
    fn sine(samples: usize, offset: usize) -> Vec<i16> {
        let mut v = Vec::with_capacity(samples * 2);
        for s in 0..samples {
            let n = (offset + s) as f64;
            let val = ((2.0 * std::f64::consts::PI * 440.0 * n / 48_000.0).sin() * 12000.0) as i16;
            v.push(val);
            v.push(val);
        }
        v
    }

    /// Encode `total_samples` (per channel) as fixed 20 ms Opus packets —
    /// exactly what `encode_gop_opus_raw` in `zmbc-encoder` produces, including
    /// the trailing flush packet(s) that carry the GOP's tail out of the
    /// encoder's `pre_skip` delay line. Only those trailing packets are padded.
    fn encode_fixed_packets(total_samples: usize) -> (Vec<u8>, GopOpusPackets) {
        use opus::{Application, Channels, Encoder};
        let mut enc =
            Encoder::new(OPUS_PCM_SAMPLE_RATE, Channels::Stereo, Application::Audio).expect("enc");
        let pre_skip = enc.get_lookahead().expect("lookahead").max(0) as u16;
        let pcm = sine(total_samples, 0);
        let n_packets = GopOpusPackets::packets_for_span(total_samples, pre_skip);
        let mut payload = Vec::new();
        let mut lens = Vec::with_capacity(n_packets);
        let mut frame_in = vec![0i16; OPUS_PACKET_SAMPLES_48K * 2];
        let mut out = vec![0u8; 4000];
        for p in 0..n_packets {
            let start = (p * OPUS_PACKET_SAMPLES_48K * 2).min(pcm.len());
            let avail = (pcm.len() - start).min(OPUS_PACKET_SAMPLES_48K * 2);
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

    /// The retired layout: one packet per video frame, each zero-padded up to a
    /// libopus-legal duration. Kept only to measure what the new framing saves.
    fn encode_per_frame_packets(frames: usize, samples_per_frame: usize) -> usize {
        use opus::{Application, Channels, Encoder};
        const SIZES: [usize; 7] = [120, 240, 480, 960, 1920, 2880, 5760];
        let padded = SIZES
            .iter()
            .copied()
            .find(|&s| s >= samples_per_frame)
            .unwrap_or(5760);
        let mut enc =
            Encoder::new(OPUS_PCM_SAMPLE_RATE, Channels::Stereo, Application::Audio).expect("enc");
        let mut total = 0usize;
        let mut out = vec![0u8; 4000];
        for f in 0..frames {
            let mut frame_in = vec![0i16; padded * 2];
            let pcm = sine(samples_per_frame, f * samples_per_frame);
            frame_in[..pcm.len()].copy_from_slice(&pcm);
            total += enc.encode(&frame_in, &mut out).expect("encode");
        }
        total
    }

    /// A fit whose R.8 span equals the table's own count — the exact case, and
    /// what every decode test below asserts unless it says otherwise.
    fn exact_fit(table: &GopOpusPackets) -> zmbc_core::GopSpanFit {
        span_fit(table, table.gop_audio_samples as usize)
    }

    /// A fit that puts the GOP's timeline slot at `expected` samples while the
    /// table declares its own count — the shape a legacy off-by-one file has.
    fn span_fit(table: &GopOpusPackets, expected: usize) -> zmbc_core::GopSpanFit {
        let declared = table.gop_audio_samples as usize;
        let delta = declared as i64 - expected as i64;
        let verdict = match delta.abs() {
            0 => zmbc_core::SpanVerdict::Exact,
            d if d <= zmbc_core::SPAN_ROUNDING_TOLERANCE => zmbc_core::SpanVerdict::Rounding,
            d if d <= 960 => zmbc_core::SpanVerdict::Divergent,
            _ => zmbc_core::SpanVerdict::Gross,
        };
        zmbc_core::GopSpanFit {
            expected,
            declared,
            delta,
            verdict,
        }
    }

    fn decode_to_f32(payload: &[u8], table: &GopOpusPackets) -> Vec<f32> {
        decode_opus_gop_pcm(payload, table, 2, &exact_fit(table))
            .expect("decode")
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    #[test]
    fn round_trip_drops_pre_skip_once_and_truncates_to_the_sample_count() {
        // 2500 samples spans 3 packets (960+960+580 padded), so the tail
        // padding must be truncated away by gop_audio_samples.
        let (payload, table) = encode_fixed_packets(2500);
        assert_eq!(table.packet_lens.len(), 3);
        let pcm = decode_opus_gop_pcm(&payload, &table, 2, &exact_fit(&table)).expect("decode");
        assert_eq!(
            pcm.len(),
            2500 * 2 * std::mem::size_of::<f32>(),
            "output must be exactly gop_audio_samples, tail padding trimmed"
        );

        // Independent reference: accumulate every packet, drop pre_skip ONCE
        // from the stream head, truncate. Written separately from the
        // implementation so an indexing slip in either diverges.
        use opus_decoder::OpusDecoder;
        let mut dec = OpusDecoder::new(OPUS_PCM_SAMPLE_RATE, 2).expect("dec");
        let mut buf = vec![0f32; OpusDecoder::MAX_FRAME_SIZE_48K * 2];
        let mut stream: Vec<f32> = Vec::new();
        let mut pos = 0usize;
        for &len in &table.packet_lens {
            let n = dec
                .decode_float(&payload[pos..pos + len as usize], &mut buf, false)
                .expect("packet");
            pos += len as usize;
            stream.extend_from_slice(&buf[..n * 2]);
        }
        assert_eq!(pos, payload.len(), "all packet bytes consumed");
        // De-interleave the reference the same way the decoder does: channel 0
        // in full, then channel 1. Comparing against the interleaved stream
        // would pass on an interleaved implementation and fail on the planar
        // one `copyToChannel` requires.
        let body = &stream[(table.pre_skip as usize * 2)..];
        let mut expected: Vec<f32> = Vec::with_capacity(2500 * 2);
        for c in 0..2usize {
            for f in 0..2500usize {
                expected.push(body.get(f * 2 + c).copied().unwrap_or(0.0));
            }
        }

        let got: Vec<f32> = pcm
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(got.len(), expected.len());
        for (i, (a, b)) in got.iter().zip(expected.iter()).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "sample {i}: {a} != {b}");
        }
    }

    #[test]
    fn exact_multiple_of_the_packet_size_needs_no_padding() {
        // A span that is an exact multiple leaves the final packet no room at
        // all, so the encoder's `pre_skip` delay line can only empty into a
        // further packet: five, not four. Sizing the table from the span alone
        // is what left the GOP's last 312 samples inside the encoder, and the
        // zero-pad below then stood in for them — the boundary click.
        const FRAMES: usize = OPUS_PACKET_SAMPLES_48K * 4;
        let (payload, table) = encode_fixed_packets(FRAMES);
        assert_eq!(
            table.packet_lens.len(),
            GopOpusPackets::packets_for_span(FRAMES, table.pre_skip),
        );
        assert_eq!(table.packet_lens.len(), 5);

        let pcm = decode_opus_gop_pcm(&payload, &table, 2, &exact_fit(&table)).expect("decode");
        assert_eq!(pcm.len(), FRAMES * 2 * std::mem::size_of::<f32>());

        // The name's claim, actually checked: the tail is decoded signal, not
        // the silence a short stream would have been padded with.
        let samples: Vec<f32> = pcm
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let tail = &samples[FRAMES - table.pre_skip as usize..FRAMES];
        assert!(
            tail.iter().any(|s| *s != 0.0),
            "the last {} frames of channel 0 are silent — the GOP tail is padding",
            table.pre_skip,
        );
    }

    #[test]
    fn fixed_packets_beat_per_frame_packets_on_size() {
        // N1's payoff. At 70.086 fps a video frame is ~685 samples, which the
        // retired layout padded to 960 — 28.6 % of every packet was zeros.
        // Fixed 20 ms packets carry the same audio with no interior padding.
        let frames = 200usize;
        let per_frame_samples = 685usize;
        let total = frames * per_frame_samples;
        let old_bytes = encode_per_frame_packets(frames, per_frame_samples);
        let (new_payload, _) = encode_fixed_packets(total);
        assert!(
            new_payload.len() < old_bytes,
            "fixed packets ({} B) should undercut per-frame packets ({old_bytes} B)",
            new_payload.len()
        );
        // The saving should be substantial, not marginal.
        let saved = 1.0 - new_payload.len() as f64 / old_bytes as f64;
        assert!(
            saved > 0.10,
            "expected >10% smaller, got {:.1}% ({} B vs {old_bytes} B)",
            saved * 100.0,
            new_payload.len()
        );
    }

    #[test]
    fn encode_decode_is_acoustically_transparent() {
        // Guards the codec path end to end: a continuous tone must come back as
        // a continuous tone. -20 dB is a loose bound; the measured value is
        // around -28 dB, which is ordinary Opus quantisation noise.
        let (payload, table) = encode_fixed_packets(48_000);
        let pcm_f = decode_to_f32(&payload, &table);
        let db = tone_error_db(&pcm_f, 0);
        assert!(db < -20.0, "reconstruction error {db:.1} dB is too high");
    }

    /// Total error in dB vs the ideal tone shifted by `delay` samples, with an
    /// overall gain fitted out. A 440 Hz tone has a 109-sample period, so a
    /// 1-sample offset alone costs about -24 dB — sweeping `delay` separates a
    /// sync offset from genuine distortion.
    fn tone_error_db(pcm_f: &[f32], delay: i64) -> f64 {
        // PLANAR stereo: channel 0 is the first half, contiguous.
        let n = pcm_f.len() / 2;
        let lo = 16usize; // skip encoder warm-up
        let ideal_at = |i: usize| -> f64 {
            let t = i as i64 + delay;
            (2.0 * std::f64::consts::PI * 440.0 * t as f64 / 48_000.0).sin()
        };
        let (mut num, mut den) = (0f64, 0f64);
        for i in lo..n {
            let ideal = ideal_at(i);
            num += ideal * pcm_f[i] as f64;
            den += ideal * ideal;
        }
        let scale = if den > 0.0 { num / den } else { 0.0 };
        let (mut err, mut sig) = (0f64, 0f64);
        for i in lo..n {
            let ideal = scale * ideal_at(i);
            let got = pcm_f[i] as f64;
            err += (got - ideal) * (got - ideal);
            sig += ideal * ideal;
        }
        10.0 * (err / sig).log10()
    }

    #[test]
    fn pre_skip_alignment_is_exact() {
        // No residual sample offset between decoded audio and the timeline the
        // player schedules against.
        let (payload, table) = encode_fixed_packets(48_000);
        let pcm_f = decode_to_f32(&payload, &table);
        let mut best = (0i64, f64::INFINITY);
        for d in -8i64..=8 {
            let db = tone_error_db(&pcm_f, d);
            if db < best.1 {
                best = (d, db);
            }
        }
        assert_eq!(
            best.0, 0,
            "decoded audio aligns best at offset {}, so pre_skip leaves a residual delay",
            best.0
        );
    }

    #[test]
    fn misaligned_stream_is_detectable() {
        // Instrument check for the two tests above: if a real misalignment did
        // not light the metric up, their passing would mean nothing. Dropping
        // pre_skip per packet instead of once is the classic way to get this
        // wrong (the defect 1c4e80b fixed).
        use opus_decoder::OpusDecoder;
        let (payload, table) = encode_fixed_packets(48_000);
        let mut dec = OpusDecoder::new(OPUS_PCM_SAMPLE_RATE, 2).expect("dec");
        let mut buf = vec![0f32; OpusDecoder::MAX_FRAME_SIZE_48K * 2];
        let mut bad: Vec<f32> = Vec::new();
        let mut pos = 0usize;
        for &len in &table.packet_lens {
            let n = dec
                .decode_float(&payload[pos..pos + len as usize], &mut buf, false)
                .expect("packet");
            pos += len as usize;
            // The bug: skip pre_skip from EVERY packet.
            let skip = (table.pre_skip as usize * 2).min(n * 2);
            bad.extend_from_slice(&buf[skip..n * 2]);
        }
        let db = tone_error_db(&bad, 0);
        assert!(
            db > 20.0,
            "a deliberately misaligned stream only measured {db:.1} dB — the \
             transparency tests cannot be trusted"
        );
    }

    #[test]
    fn short_stream_pads_with_silence_instead_of_panicking() {
        // The packet count is pinned to the sample count, so a stream can only
        // come up short via a packet that decodes to FEWER samples than the
        // nominal 20 ms — e.g. a 10 ms packet written by a non-conforming
        // encoder. The shortfall must become silence, not a panic or a
        // truncated buffer, so the GOP still fills its timeline slot.
        use opus::{Application, Channels, Encoder};
        let mut enc =
            Encoder::new(OPUS_PCM_SAMPLE_RATE, Channels::Stereo, Application::Audio).expect("enc");
        let pre_skip = enc.get_lookahead().expect("lookahead").max(0) as u16;
        let mut payload = Vec::new();
        let mut lens = Vec::new();
        let mut out = vec![0u8; 4000];
        // Packet 0: a full 20 ms. Packet 1: only 10 ms (480 samples).
        for samples in [OPUS_PACKET_SAMPLES_48K, 480] {
            let pcm = sine(samples, 0);
            let n = enc.encode(&pcm, &mut out).expect("encode");
            lens.push(n as u16);
            payload.extend_from_slice(&out[..n]);
        }
        // Two packets ⇒ a declared span of 2 × 960, which the stream cannot fill.
        let table = GopOpusPackets {
            pre_skip,
            gop_audio_samples: (OPUS_PACKET_SAMPLES_48K * 2) as u32,
            packet_lens: lens,
        };
        // This is a table in the *legacy* count — what files encoded before the
        // tail fix carry. Readers accept it (they must, or every existing file
        // stops playing) and pad the difference, which is precisely the path
        // under test here.
        assert!(
            GopOpusPackets::accepts_packet_count(
                table.packet_lens.len(),
                table.gop_audio_samples as usize,
                table.pre_skip,
            ),
            "count stays acceptable so the short-stream path is what is exercised"
        );

        let fit = exact_fit(&table);
        let pcm =
            decode_opus_gop_pcm(&payload, &table, 2, &fit).expect("short stream must not fail");
        assert_eq!(
            pcm.len(),
            fit.expected * 2 * std::mem::size_of::<f32>(),
            "output is always exactly the GOP's R.8 span"
        );
        // The tail beyond what the packets carried is silence.
        assert_eq!(pcm[pcm.len() - 4..], [0, 0, 0, 0]);
    }

    #[test]
    fn rejects_malformed_packet_tables() {
        let (payload, table) = encode_fixed_packets(2500);

        // Packet count inconsistent with the sample count. The mutation has to
        // miss *both* accepted counts: dropping one packet can land on the
        // legacy `ceil(span / 960)`, which readers accept on purpose so files
        // encoded before the tail fix keep playing.
        let mut bad = table.clone();
        bad.packet_lens.push(1);
        let e =
            decode_opus_gop_pcm(&payload, &bad, 2, &exact_fit(&bad)).expect_err("count mismatch");
        assert!(e.contains("expected"), "got: {e}");

        // Lengths overrunning the payload.
        let mut bad = table.clone();
        *bad.packet_lens.last_mut().unwrap() = u16::MAX;
        let e = decode_opus_gop_pcm(&payload, &bad, 2, &exact_fit(&bad)).expect_err("overrun");
        assert!(e.contains("overruns"), "got: {e}");

        // Lengths under-reading the payload.
        let mut bad = table.clone();
        *bad.packet_lens.last_mut().unwrap() -= 1;
        let e = decode_opus_gop_pcm(&payload, &bad, 2, &exact_fit(&bad)).expect_err("under-read");
        assert!(e.contains("under-reads"), "got: {e}");

        // Zero-length packet.
        let mut bad = table.clone();
        bad.packet_lens[1] = 0;
        let e = decode_opus_gop_pcm(&payload, &bad, 2, &exact_fit(&bad)).expect_err("zero-length");
        assert!(e.contains("zero-length"), "got: {e}");

        // Unsupported channel count.
        let e =
            decode_opus_gop_pcm(&payload, &table, 3, &exact_fit(&table)).expect_err("3 channels");
        assert!(e.contains("channel count"), "got: {e}");
    }

    #[test]
    fn opus_decoder_never_panics_on_transients_or_real_content() {
        // Regression for the vendored opus-decoder CELT fix: upstream
        // overflow-panicked on transient-heavy packets (1u8 << i, i >= 8).
        use opus::{Application, Channels, Encoder};
        use opus_decoder::OpusDecoder;
        let mut enc =
            Encoder::new(OPUS_PCM_SAMPLE_RATE, Channels::Stereo, Application::Audio).expect("enc");
        let mut payload_lens = Vec::new();
        let mut payload = Vec::new();
        let mut out = vec![0u8; 4000];
        // Alternate silence and full-scale noise to force transients.
        for p in 0..40usize {
            let mut frame = vec![0i16; OPUS_PACKET_SAMPLES_48K * 2];
            if p % 2 == 1 {
                let mut x: u32 = 0x1234_5678 ^ p as u32;
                for s in frame.iter_mut() {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *s = (x >> 16) as i16;
                }
            }
            let n = enc.encode(&frame, &mut out).expect("encode");
            payload_lens.push(n as u16);
            payload.extend_from_slice(&out[..n]);
        }
        let mut dec = OpusDecoder::new(OPUS_PCM_SAMPLE_RATE, 2).expect("dec");
        let mut buf = vec![0f32; OpusDecoder::MAX_FRAME_SIZE_48K * 2];
        let mut pos = 0usize;
        for (i, &len) in payload_lens.iter().enumerate() {
            let packet = payload[pos..pos + len as usize].to_vec();
            pos += len as usize;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                dec.decode_float(&packet, &mut buf, false)
            }));
            match r {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => panic!("packet {i}: opus-decoder error: {e}"),
                Err(_) => panic!("packet {i}: opus-decoder PANICKED"),
            }
        }
    }

    #[test]
    fn per_frame_sample_counts_sum_to_gop_total() {
        // The decoder no longer carves per-frame boundaries — it returns the
        // GOP's continuous PCM and the player derives frame offsets with the
        // same R.8 math. That only works if per-frame spans tile the GOP span
        // exactly, so the invariant is asserted directly on cumulative_samples.
        let framerate = zmbc_core::Framerate {
            num: 30_000,
            den: 1001,
        };
        let span = |f: usize| {
            zmbc_core::cumulative_samples(f + 1, framerate, 48_000)
                - zmbc_core::cumulative_samples(f, framerate, 48_000)
        };
        let sum: usize = (5..8).map(span).sum();
        assert_eq!(sum, gop_audio_sample_count(5, 3, framerate, 48_000));
        // 1601.6 samples/frame: consecutive spans really do differ, which is
        // why summing rounded per-frame values would drift.
        assert_ne!(span(5), span(6));
    }

    #[test]
    fn fractional_rate_gop_sample_count_uses_absolute_start_frame() {
        // 29.97 fps: a GOP's span depends on where it starts, because the
        // floor lands differently. Sizing from a GOP-relative frame index
        // would drift against the player's absolute timeline.
        let framerate = zmbc_core::Framerate {
            num: 30_000,
            den: 1001,
        };
        let first_gop = gop_audio_sample_count(0, 2, framerate, 48_000);
        let later_gop = gop_audio_sample_count(2, 2, framerate, 48_000);
        assert_eq!(first_gop, 3203);
        assert_eq!(later_gop, 3203);
        assert_eq!(
            first_gop + later_gop,
            zmbc_core::cumulative_samples(4, framerate, 48_000)
        );
    }

    // ── F5: one framerate source for timeline-facing sample math ────────

    fn gop_with(
        ta: Option<zmbc_core::GopTimeAudio>,
        frame_count: u16,
        table: Option<GopOpusPackets>,
    ) -> zmbc_core::GopBlock {
        let g = zmbc_core::GopBlock::with_audio(
            frame_count,
            zmbc_core::GopVideoStream {
                gop_video_compressed: 0,
                gop_video_uncompressed: 0,
                keyframe_decompressed: 0,
                gop_video_payload: Vec::new(),
            },
            zmbc_core::GopAudioStream::default(),
            16,
            16,
            0,
        );
        let g = match ta {
            Some(ta) => g.with_time_audio(Some(ta)),
            None => g,
        };
        g.with_opus_packets(table)
    }

    fn opus_time_audio(num: u32, den: u32) -> zmbc_core::GopTimeAudio {
        zmbc_core::GopTimeAudio {
            gop_framerate_num: num,
            gop_framerate_den: den,
            gop_audio_codec: u8::from(zmbc_core::AudioCodec::Opus),
            gop_audio_channels: 2,
            gop_audio_sample_rate: 48_000,
            gop_audio_bits_per_sample: 16,
        }
    }

    #[test]
    fn opus_gop_params_use_the_header_framerate_not_the_per_gop_one() {
        let header_fr = zmbc_core::Framerate {
            num: 30_000,
            den: 1001,
        };
        let g = gop_with(Some(opus_time_audio(30_000, 1001)), 3, None);
        let p = resolve_opus_gop_params(&g, zmbc_core::AudioCodec::Opus, 2, 48_000, header_fr)
            .expect("matching framerates resolve");
        assert_eq!(p.framerate, header_fr);
        assert_eq!(p.sample_rate, 48_000);
        assert_eq!(p.channels, 2);

        let bare = gop_with(None, 3, None);
        let p = resolve_opus_gop_params(&bare, zmbc_core::AudioCodec::Opus, 2, 48_000, header_fr)
            .expect("header-only resolves");
        assert_eq!(p.framerate, header_fr);
    }

    #[test]
    fn opus_gop_params_reject_a_framerate_that_disagrees_with_the_header() {
        // A divergent per-GOP framerate used to be applied to the ABSOLUTE
        // frame index while the JS timeline stayed on the header rate, so the
        // decoded buffer silently missed its slot at every GOP boundary
        // (OPUS.md F5). Neither encoder path can emit this.
        let g = gop_with(Some(opus_time_audio(25, 1)), 3, None);
        let err = resolve_opus_gop_params(
            &g,
            zmbc_core::AudioCodec::Opus,
            2,
            48_000,
            zmbc_core::Framerate {
                num: 30_000,
                den: 1001,
            },
        )
        .expect_err("divergent framerate must be rejected");
        assert!(err.contains("disagrees with the header"), "got: {err}");
    }

    /// A table off by one is the signature of an encoder that sized the GOP
    /// relative to its own first frame instead of absolutely. It used to be
    /// fatal; it must now be absorbed, with the output landing on the R.8 span
    /// so the GOP still fills its scheduled slot.
    #[test]
    fn checked_decode_fits_an_off_by_one_table_to_the_r8_span() {
        // 29.97 fps at 48 kHz: 3 frames span floor(4804.8) = 4804 samples.
        // Deliberately NOT a multiple of 960 — real capture rates never are,
        // and the slack is what lets the fit copy real audio (below).
        let framerate = zmbc_core::Framerate {
            num: 30_000,
            den: 1001,
        };
        const SPAN: usize = 4804;
        let (payload, mut table) = encode_fixed_packets(SPAN);
        let params = OpusGopParams {
            channels: 2,
            sample_rate: 48_000,
            framerate,
        };

        let g = gop_with(None, 3, Some(table.clone()));
        let exact =
            decode_opus_gop_checked(&payload, &g, 0, &params).expect("consistent table decodes");
        assert_eq!(exact.len(), SPAN * 2 * std::mem::size_of::<f32>());

        // Declare one sample fewer than the span, keeping the packet count
        // consistent so it is the SPAN that diverges, not the table's framing.
        table.gop_audio_samples = (SPAN - 1) as u32;
        assert_eq!(
            GopOpusPackets::packets_for_samples(SPAN - 1),
            table.packet_lens.len(),
            "the off-by-one must not change the packet count"
        );
        let g = gop_with(None, 3, Some(table));
        let fitted = decode_opus_gop_checked(&payload, &g, 0, &params)
            .expect("an off-by-one table is absorbed, not rejected");

        // The decisive property: a legacy off-by-one file decodes to PCM that
        // is byte-identical to what a correct table produces. The recovered
        // sample is real decoded audio, not padding — after the pre_skip drop
        // the stream is `packets × 960 − pre_skip` = 5448 samples, past the
        // 4804-sample span, so the content is simply there to be read.
        assert_eq!(
            fitted.len(),
            SPAN * 2 * std::mem::size_of::<f32>(),
            "output is sized by the R.8 span, not the declared count"
        );
        assert_eq!(
            fitted, exact,
            "an off-by-one table must decode identically to a correct one"
        );
        // And that recovered tail really is content, not silence.
        let plane_end = |b: &[u8], c: usize| {
            let at = ((c + 1) * SPAN - 1) * 4;
            f32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
        };
        for c in 0..2 {
            assert_ne!(plane_end(&fitted, c), 0.0, "channel {c} tail is silence");
        }
    }

    #[test]
    fn checked_decode_rejects_a_grossly_wrong_sample_count() {
        // More than one 20 ms packet out: the table does not describe this GOP,
        // and fitting would pad silence or discard real audio. That stays an
        // error — the caller degrades to silence rather than mis-timing.
        let framerate = zmbc_core::Framerate { num: 30, den: 1 };
        let (payload, mut table) = encode_fixed_packets(4800);
        let params = OpusGopParams {
            channels: 2,
            sample_rate: 48_000,
            framerate,
        };

        table.gop_audio_samples = 4800 + 961;
        table.packet_lens = {
            let mut l = table.packet_lens.clone();
            l.resize(GopOpusPackets::packets_for_samples(4800 + 961), 1);
            l
        };
        let g = gop_with(None, 3, Some(table));
        let err = decode_opus_gop_checked(&payload, &g, 0, &params)
            .expect_err("a gross sample count must be rejected");
        assert!(err.contains("R.8 expectation"), "got: {err}");
    }

    #[test]
    fn checked_decode_requires_the_packet_table() {
        let framerate = zmbc_core::Framerate { num: 30, den: 1 };
        let params = OpusGopParams {
            channels: 2,
            sample_rate: 48_000,
            framerate,
        };
        let g = gop_with(None, 3, None);
        let err = decode_opus_gop_checked(&[], &g, 0, &params)
            .expect_err("an Opus GOP without a table is malformed");
        assert!(err.contains("packet table"), "got: {err}");
    }
}

/// Parse JS `[{offset, is_keyframe},...]` into Rust `Vec<IndexEntry>`.
pub(crate) fn parse_index_entries_from_js(
    js_val: JsValue,
) -> Result<Vec<zmbc_core::IndexEntry>, String> {
    if js_val.is_null() || js_val.is_undefined() {
        return Ok(Vec::new());
    }
    let arr = Array::from(&js_val);
    let mut entries = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        let entry = arr.get(i);
        let offset = js_sys::Reflect::get(&entry, &JsValue::from_str("offset"))
            .map_err(|_| format!("index entry {i} missing 'offset'"))?
            .as_f64()
            .ok_or_else(|| format!("index entry {i} 'offset' is not a number"))?
            as u64;
        // Optional per-GOP frame count (current 8-byte index format).
        // Absent or 0 → legacy 4-byte entry with unknown frame count.
        let frame_count = js_sys::Reflect::get(&entry, &JsValue::from_str("frame_count"))
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .clamp(0.0, 65535.0) as u16;
        entries.push(zmbc_core::IndexEntry {
            keyframe_block_size: offset as u32,
            frame_count,
        });
    }
    Ok(entries)
}

/// Free-function fallback for parsing the §E.7 at-start index entries from
/// a full buffer.
///
/// Returns `(entries, gop_base)`: the parsed entries and the file-absolute
/// offset of the first GOP chunk (the ZIDX chunk's end). A bogus index
/// (CRC mismatch) yields empty entries with the gop_base recovered from the
/// ZIDX chunk header, so the caller can still skip the index and walk the
/// GOPs sequentially.
pub(crate) fn parse_index_entries(buffer: &[u8]) -> (Vec<zmbc_core::IndexEntry>, u64) {
    if buffer.len() < 0x20 {
        return (Vec::new(), zmbc_core::FIRST_GOP_OFFSET);
    }
    let mut cursor = std::io::Cursor::new(buffer);
    // §E.7: the ZIDX chunk sits right after the ZMBC header chunk.
    match zmbc_core::ZmbcIndex::parse_from_start(&mut cursor, 0, 0, buffer.len() as u64) {
        Ok(idx) => {
            let gop_base = idx.gop_base;
            (idx.entries, gop_base)
        }
        Err(_) => {
            // Bogus index (CRC mismatch) — sequential-scan fallback.
            // The caller should still skip the ZIDX chunk; recover its
            // content length from the chunk header at FIRST_GOP_OFFSET.
            let gop_base =
                zmbc_core::zidx_gop_base_from_buffer(buffer).unwrap_or(zmbc_core::FIRST_GOP_OFFSET);
            (Vec::new(), gop_base)
        }
    }
}

/// Parse metadata from the .zmbc buffer (if present) and serialize to a JSON
/// string suitable for JS consumption. Returns `None` when no metadata block
/// exists or parsing fails.
///
/// scan for a `"META"` fourcc chunk in the buffer. With the
/// fourcc-chunked container, metadata is self-describing — no header
/// field needed.
/// Parse metadata from the .zmbc buffer (if present) and serialize to a JSON
/// string suitable for JS consumption. Returns `None` when no metadata block
/// exists or parsing fails.
///
/// scan for a `"META"` fourcc chunk in the buffer. With the
/// fourcc-chunked container, metadata is self-describing — no header
/// field needed.
pub fn parse_metadata_json(buffer: &[u8]) -> Option<String> {
    let mut cursor = Cursor::new(buffer);

    // Read the ZMBC header chunk first.
    let (name, _payload) = read_chunk(&mut cursor).ok()?;
    if &name != b"ZMBC" {
        return None;
    }

    // Walk chunks looking for META. The ZIDX chunk may sit at the START
    // (§E.7 at-start layout) or the END (legacy); either way it is just
    // another chunk to skip — META now lives after the GOPs, so returning
    // None at ZIDX would miss it.
    loop {
        let hdr = read_chunk_header(&mut cursor).ok()?;
        match &hdr.name {
            b"META" => {
                let content = read_chunk_payload(&mut cursor, hdr.length).ok()?;
                let meta = read_metadata(&content).ok()?;
                return Some(metadata_to_json(&meta));
            }
            _ => {
                // Skip unknown/GOP/ZIDX chunks.
                let _ = read_chunk_payload(&mut cursor, hdr.length);
            }
        }
    }
}

/// Build a minimal JSON string from metadata entries.
fn metadata_to_json(meta: &zmbc_core::Metadata) -> String {
    if meta.entries.is_empty() {
        return "{}".to_string();
    }
    let mut json = String::with_capacity(meta.entries.len() * 64);
    json.push('{');
    for (i, (key, value)) in meta.entries.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        json.push('"');
        json.push_str(&json_escape(key));
        json.push_str(":\"");
        json.push_str(&json_escape(value));
        json.push('"');
    }
    json.push('}');
    json
}

/// Escape a string for JSON embedding.
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// Fixture for [`stream_tests`]: a real, parseable `GopBlock` (no chunk
/// wrapper — [`zmbc_core::read_container_block`] reads its lead-in
/// directly) so the streamed path is exercised against the same wire
/// shape `decode_frame_block` and `open_gop_stream` parse.
#[cfg(test)]
mod stream_tests_fixture {
    use std::io::Cursor;
    use zmbc_core::{CompressionType, GopAudioStream, GopBlock, GopStreamDecoder, PixelFormat};

    pub const W: u16 = 24;
    pub const H: u16 = 12;
    pub const BPP: u8 = 32;
    const COMPRESSION: CompressionType = CompressionType::Zlib;

    /// A 21-frame GOP whose pixels change every frame (so a decode that
    /// silently repeats or drops a frame cannot pass). No audio — the
    /// streamed seam under test (`GopStream`) never touches audio.
    /// Returns `(block_bytes, w, h, bpp, frame_count)`.
    pub fn block() -> (Vec<u8>, u16, u16, u8, u32) {
        let n: u32 = 21;
        let frame_bytes = (W as usize) * (H as usize) * 4;
        let frames: Vec<Vec<u8>> = (0..n)
            .map(|f| {
                (0..frame_bytes)
                    .map(|i| ((i as u32).wrapping_add(f * 11) % 251) as u8)
                    .collect()
            })
            .collect();
        let slices: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        let mut enc = zmbc_core::ZmbzEncoder::new(W, H, PixelFormat::Xrgb8888, COMPRESSION);
        let video = enc
            .encode_gop_atomic_video(&slices, None)
            .expect("encode gop");
        let block = GopBlock::with_audio(n as u16, video, GopAudioStream::default(), W, H, 0xFF);
        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).expect("write block");
        (block_bytes, W, H, BPP, n)
    }

    /// A second GOP, deliberately a **different resolution** from
    /// [`block`] (8×8 vs 24×12) — used by `stream_tests` to prove
    /// `open_gop_stream` invalidates any memo left by a prior GOP,
    /// where a stale hit would also hand back the wrong-sized buffer.
    /// Returns raw block bytes only; the caller doesn't need this GOP's
    /// own dims.
    pub fn block2() -> Vec<u8> {
        const W2: u16 = 8;
        const H2: u16 = 8;
        let frame = vec![0xABu8; (W2 as usize) * (H2 as usize) * 4];
        let mut enc = zmbc_core::ZmbzEncoder::new(W2, H2, PixelFormat::Xrgb8888, COMPRESSION);
        let video = enc
            .encode_gop_atomic_video(&[&frame], None)
            .expect("encode gop2");
        let block = GopBlock::with_audio(1, video, GopAudioStream::default(), W2, H2, 0xFF);
        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).expect("write block2");
        block_bytes
    }

    /// A GOP whose video parses and decompresses fine but whose audio does
    /// not — `open_gop_stream` gets past `self.decoder = ...` (the point
    /// the memo must already be invalidated) and only then fails inside
    /// `resolve_block_audio`. `gop_audio_payload` is non-empty but not a
    /// valid zlib stream (the test's header uses `CompressionType::Zlib`
    /// with no raw-audio flag), so `zmbc_core::decompress_audio` errors.
    pub fn block_with_unparseable_audio() -> Vec<u8> {
        let frame = vec![0x11u8; (W as usize) * (H as usize) * 4];
        let mut enc = zmbc_core::ZmbzEncoder::new(W, H, PixelFormat::Xrgb8888, COMPRESSION);
        let video = enc
            .encode_gop_atomic_video(&[&frame], None)
            .expect("encode gop3");
        let bad_audio = GopAudioStream {
            gop_audio_compressed: 4,
            gop_audio_uncompressed: 64,
            gop_audio_payload: vec![0xDE, 0xAD, 0xBE, 0xEF], // not a valid zlib stream
        };
        let block = GopBlock::with_audio(1, video, bad_audio, W, H, 0xFF);
        let mut block_bytes = Vec::new();
        block.write(&mut block_bytes).expect("write block3");
        block_bytes
    }

    fn parse(block_bytes: &[u8]) -> GopBlock {
        let mut cursor = Cursor::new(block_bytes);
        let parsed = zmbc_core::read_container_block(&mut cursor, 0, false, false)
            .expect("read block")
            .expect("block present");
        match parsed {
            zmbc_core::ContainerBlock::Gop(g) => g,
        }
    }

    /// Whole-GOP oracle: drive `GopStreamDecoder` to completion,
    /// concatenating every frame — the same path `decode_frame_block` uses.
    pub fn decode_whole(block_bytes: &[u8]) -> Vec<u8> {
        let g = parse(block_bytes);
        let (decompressed, kf_len) = decompress_body(block_bytes);
        let mut dec =
            zmbc_core::ZmbzDecoder::try_new(g.gop_width, g.gop_height, BPP).expect("decoder");
        let n_minus_one = (g.frame_count as u32).saturating_sub(1);
        let mut stream = GopStreamDecoder::new(&mut dec, &decompressed, kf_len, n_minus_one);
        let mut out = Vec::new();
        while let Some(f) = stream.try_next().expect("decode") {
            out.extend_from_slice(&f.pixels);
        }
        out
    }

    /// `(decompressed body, keyframe_decompressed)` — what `GopStream::new`
    /// needs, parsed from the same block.
    pub fn decompress_body(block_bytes: &[u8]) -> (Vec<u8>, u32) {
        let g = parse(block_bytes);
        let decompressed = zmbc_core::decompress(
            &g.video.gop_video_payload,
            COMPRESSION,
            g.video.gop_video_uncompressed as usize,
        )
        .expect("decompress");
        (decompressed, g.video.keyframe_decompressed)
    }
}

#[cfg(test)]
mod stream_tests {
    use crate::gop_stream::GopStream;
    use zmbc_core::ZmbzDecoder;

    /// The streamed frames of a real GOP block must equal what
    /// `decode_frame_block` produces for the same block.
    #[test]
    fn streaming_a_parsed_block_matches_the_whole_gop_path() {
        let (block_bytes, w, h, bpp, frame_count) = super::stream_tests_fixture::block();

        // Whole-GOP oracle.
        let want = super::stream_tests_fixture::decode_whole(&block_bytes);

        // Streamed.
        let (body, kf_len) = super::stream_tests_fixture::decompress_body(&block_bytes);
        let mut dec = ZmbzDecoder::try_new(w, h, bpp).expect("decoder");
        let mut stream = GopStream::new(body, kf_len, frame_count, w, h, 8);
        let mut got = Vec::new();
        loop {
            let n = stream.next_batch(&mut dec, 8).expect("batch");
            if n == 0 {
                break;
            }
            got.extend_from_slice(stream.batch_bytes(n));
        }
        assert_eq!(got, want);
    }

    /// `open_gop_stream` replaces `self.decoder` and the GOP dims exactly
    /// as `decode_frame_block` does — so a frame memoised by the 
    /// cache from a *previous* GOP must stop being servable once a new
    /// stream is opened. Otherwise `decode_frame`'s staleness check
    /// (`target == cached_target && cache_seq == cached_seq`) would still
    /// pass and hand back the old (and here, wrong-resolution) GOP's RGBA
    /// through a zero-copy view.
    ///
    /// This cannot be driven through `decode_frame_block` itself to
    /// populate the "real" memo: that method's return path constructs a
    /// `js_sys::Uint8Array`, which panics ("cannot call wasm-bindgen
    /// imported functions on non-wasm targets") outside an actual wasm
    /// runtime — precisely why every other native test in this crate
    /// avoids calling `decode_frame_block`/`decode_frame` at all. So these
    /// tests set the private `cache_seq`/`cached_seq`/`cached_pixels`
    /// fields directly (reachable because they live inside `decoder`) to
    /// the exact state `decode_frame_block` leaves behind after memoising a
    /// frame — `cache_seq == cached_seq` plus a non-empty `cached_pixels`,
    /// the two conditions `decode_frame`'s cache-hit check requires — then
    /// call the real `open_gop_stream` and assert the invariant that must
    /// break the hit.
    /// A decoder with the memo primed as if `decode_frame_block` had
    /// just cached GOP 1's last frame (`epoch` used for both `cache_seq`
    /// and `cached_seq` so they start equal — a live hit).
    fn decoder_with_primed_memo(epoch: u32) -> super::ZmbcWasmDecoder {
        use zmbc_core::{chunk::write_chunk, AudioCodec, CompressionType, Framerate, PixelFormat};
        use zmbc_encoder::header_factory::build_header;

        let header = build_header(
            super::stream_tests_fixture::W,
            super::stream_tests_fixture::H,
            PixelFormat::Xrgb8888,
            CompressionType::Zlib,
            AudioCodec::None,
            0,
            0,
            Framerate { num: 60, den: 1 },
            22,
            false,
            false,
            false,
            false,
            false,
        );
        let mut header_bytes = Vec::new();
        header.write(&mut header_bytes).expect("write header");
        let mut file_buf = Vec::new();
        write_chunk(&mut file_buf, b"ZMBC", &header_bytes[4..]).expect("write ZMBC chunk");

        let mut dec = super::ZmbcWasmDecoder::new(&file_buf).expect("construct decoder");
        dec.cache_seq = epoch;
        dec.cached_seq = epoch;
        dec.cached_target = 20;
        dec.cached_pixels = vec![0xEE; 24 * 12 * 4];
        dec
    }

    #[test]
    fn open_gop_stream_invalidates_the_a10_frame_memo_cache() {
        let mut dec = decoder_with_primed_memo(7);

        // Open a stream on GOP 2 — a different resolution — the same way
        // the JS player would after finishing GOP 1's playback.
        let block2 = super::stream_tests_fixture::block2();
        dec.open_gop_stream_impl(&block2, 21, false)
            .expect("open stream on gop 2");

        assert_ne!(
            dec.cache_seq, dec.cached_seq,
            "open_gop_stream must invalidate the memo cache (move \
             cache_seq past cached_seq) — otherwise decode_frame(20) would \
             still report a cache hit and return GOP 1's stale, \
             wrong-resolution pixels instead of erroring or decoding GOP 2"
        );
        assert_eq!(
            dec.cache_seq, 8,
            "open_gop_stream must bump cache_seq exactly once"
        );
    }

    /// The epoch bump must survive a **partial failure**: `open_gop_stream`
    /// replaces `self.decoder` and only afterwards calls
    /// `resolve_block_audio`, which is fallible. If the bump sat after that
    /// call (as it did in an earlier version of this fix), an audio error
    /// would return `Err` *before* the bump ran, leaving `self.decoder`
    /// replaced but the memo epoch untouched — `decode_frame` would then
    /// serve pixels decoded by a decoder that no longer matches the
    /// previously cached GOP.
    ///
    /// `stream_tests_fixture::block_with_unparseable_audio` has a video
    /// payload that decodes fine but a `gop_audio_payload` that is not a
    /// valid zlib stream (the fixture header has no raw-audio flag, so it's
    /// decompressed as zlib) — the cheapest way found to make
    /// `resolve_block_audio` return `Err` while still getting past the
    /// `self.decoder = ...` line.
    #[test]
    fn open_gop_stream_invalidates_the_memo_even_when_audio_resolution_fails() {
        let mut dec = decoder_with_primed_memo(3);

        let bad_block = super::stream_tests_fixture::block_with_unparseable_audio();
        let result = dec.open_gop_stream_impl(&bad_block, 21, false);

        assert!(
            result.is_err(),
            "the fixture's audio payload must actually fail to decompress \
             for this test to exercise the partial-failure path"
        );
        assert_ne!(
            dec.cache_seq, dec.cached_seq,
            "open_gop_stream must invalidate the memo cache even when \
             it returns Err from a later step (resolve_block_audio) — \
             self.decoder was already replaced by the time that step ran, \
             so the epoch bump must not be gated behind it"
        );
        assert_eq!(
            dec.cache_seq, 4,
            "the epoch must have moved exactly once despite the error"
        );

        // `skip_audio = true` is the whole point of the flag: the player's
        // audio-only prefetch already delivered this GOP's PCM, so the open
        // must NOT touch `resolve_block_audio` at all — which is exactly why
        // the same block that fails with `false` succeeds with `true`. (The
        // audio sidecar stays stale from the previous GOP, but the JS worker
        // reports the block's own start frame when audio is skipped.)
        let mut dec2 = decoder_with_primed_memo(3);
        let ok = dec2.open_gop_stream_impl(&bad_block, 21, true);
        assert!(
            ok.is_ok(),
            "skip_audio must skip the failing audio resolution entirely, so \
             the same block that errors with skip_audio=false opens fine \
             with skip_audio=true"
        );

        // ── Chunked-envelope regression ────────────────────────
        //
        // The audio-only prefetch (`decode_gop_audio_only`) must strip the
        // fourcc `GOP\0` chunk envelope exactly like `open_gop_stream` and
        // `decode_frame_block` do. Without the strip, a chunked file hands
        // the 12-byte chunk header (name + length + CRC) to
        // `read_container_block` as a block lead-in: the length field reads
        // as `video_compressed`, the size check fires with garbage numbers
        // ("frame block size 1952403535 exceeds max allowed payload"), the
        // prefetch misses, and every boundary decodes the GOP's Opus inline
        // — the 27-120 ms glitch. A real chunked capture is what the e2e
        // spec `audio-boundary-glitch.spec.ts` plays.
        //
        // The block with unparseable audio discriminates the two outcomes:
        //   - without the strip: the chunk header parses as a block lead-in
        //     and the size check fails → "frame block size … exceeds";
        //   - with the strip: the block parses and the audio decompress
        //     fails instead → "audio decompress: …" (a different error).
        {
            use zmbc_core::chunk::write_chunk;
            let raw = super::stream_tests_fixture::block_with_unparseable_audio();
            let mut chunked = Vec::new();
            write_chunk(&mut chunked, b"GOP\0", &raw).expect("wrap in GOP chunk");

            // Same decoder family as the sibling tests above — the header
            // flags match the fixture block (see `block_with_unparseable_audio`
            // and the existing `open_gop_stream_invalidates_the_memo…` tests).
            // The primed header declares `AudioCodec::None`, so a successful
            // parse returns `Ok(NULL)` ("nothing cheap to pre-decode") —
            // which is exactly the discriminator: pre-fix, the chunk header
            // was read as a block lead-in and the call failed with
            // "frame block size … exceeds max allowed payload" instead.
            let dec = decoder_with_primed_memo(3);
            let res = dec.decode_gop_audio_only(&chunked, 21);
            assert!(
                res.is_ok(),
                "the GOP\0 chunk envelope must be stripped before parsing — \
                 the chunk header must not be read as a block lead-in, got: \
                 {res:?}"
            );
        }
    }
}
