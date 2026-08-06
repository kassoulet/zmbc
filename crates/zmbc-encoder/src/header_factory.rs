//! Canonical [`ZmbcHeader`] factory for the zmbc-encoder crate.
//!
//! Replaces 9+ near-identical `ZmbcHeader { ... }` struct literals that
//! had drifted across the codebase (production paths, WASM test fixtures,
//! wire-conformance tests). The factory centralises three pieces of
//! audio-conditional logic that otherwise varies by call site:
//!
//! 1. `audio_channels` / `audio_sample_rate` / `audio_bits_per_sample`
//!    are zeroed when [`audio_codec_has_audio`] returns false. Matches
//!    the pre-existing convention at every call site; without this a
//!    `AudioCodec::None` invocation would leak a stale sample_rate into
//!    the wire header.
//! 2. `flag`s are `FOOTER_PRESENT` or `EMPTY` based on `emit_footer`,
//!    plus optional `with_per_gop_framerate()` and `with_per_gop_audio()`
//!    settings applied independently via the two `per_gop_*` booleans.
//!    Splitting the booleans (rather than a single `per_gop_time_audio`
//!    that sets both) keeps the round-trip conformance test that
//!    flips just the audio flag cleanly expressible.
//! 3. `display_aspect_ratio` is [`auto_detect_par`]`(width, height)`
//!    (PAR_4_3 for the two classic DOS resolutions, else PAR_SQUARE).
//!
//! Lives in the library target (`lib.rs`) so zmbc-encoder's own
//! production paths AND cross-crate integration tests in
//! `zmbc-decoder-wasm` / `zmbc-core` can route through the same factory
//! (see those crates' `[dev-dependencies] zmbc-encoder = { workspace
//! = true }` declarations).

use zmbc_core::{
    AudioCodec, CompressionType, Framerate, HeaderFlags, PixelFormat, ZmbcHeader, PAR_4_3,
    PAR_SQUARE,
};

/// Fixed audio bits per sample. The O.9b format spec lives in
/// `docs/FORMAT.md` and hardcodes 16-bit s16le for round-trip
/// simplicity. Future 24-bit / 32-bit support will widen this
/// constant and add a `?bits_per_sample` writer validation step on
/// the encoder side.
///
/// This is the **canonical** declaration — `crate::audio` consumes
/// it via `pub(crate) use`. Keeping the source here (instead of in
/// `audio.rs`) lets the lib-target compile the factory module
/// without transitively pulling `crate::audio` → `crate::ffmpeg` →
/// `crate::temp` into the lib-target module graph; previously the
/// `pub use crate::audio::...` re-export required every transitive
/// bin-private helper to migrate into its own module before
/// `cargo build -p zmbc-encoder --lib` would succeed.
/// (REFACTOR.md Task #3 — header construction deduplication
/// closeout, 2026-07-20.)
pub const AUDIO_BITS_PER_SAMPLE: u8 = 16;

/// Build a [`ZmbcHeader`] from the common encoding-scoped parameters.
///
/// `audio_channels` / `audio_sample_rate` / `audio_bits_per_sample` are
/// zeroed when `audio_codec` does not carry an audio stream
/// (per [`audio_codec_has_audio`]). `flags` carry `FOOTER_PRESENT` or
/// `EMPTY` from `emit_footer`, plus independent per-GOP framerate /
/// audio set per `per_gop_framerate` / `per_gop_audio`, plus the
/// per-GOP-variants meta-bit when `has_per_gop_variants` is true,
/// plus the §R.9 raw-audio bit whenever the file carries audio (this
/// encoder writes FLAC/Opus payloads raw, without a zlib/zstd wrapper).
/// `display_aspect_ratio` is automatically detected from `(width, height)`
/// via [`auto_detect_par`].
///
/// # Caller-side conventions (previously duplicated at every site)
///
/// - Production `pack` paths (`run_encode_from_flat`,
///   `write_zmbc_reencode`, `streaming::run_encode_from_video`) pass
///   the `per_gop_time_audio` CLI flag uniformly to both `per_gop_*`
///   booleans since these flags travel together at the spec level.
/// - WASM bound tests (cross-crate from `zmbc-decoder-wasm`) set `false`/
///   for both since the wire-format fixtures don't exercise §6.35.
/// - The wire-conformance test in `main.rs:5527` exercises the
///   `with_per_gop_audio(true)` only path with `with_per_gop_framerate(false)` —
///   the factory's flag-set is independent so the test routes
///   through this single entry point without a second code path.
/// - `has_per_gop_variants` is set by the encoder when `--multi-res`
///   (§6.32) or any future variant-encoding flow is active, signalling
///   O(1) to decoders that per-GOP dims/framerates/audio may vary.
#[allow(clippy::too_many_arguments)]
pub fn build_header(
    width: u16,
    height: u16,
    pixel_format: PixelFormat,
    compression: CompressionType,
    audio_codec: AudioCodec,
    audio_channels: u8,
    audio_sample_rate: u32,
    framerate: Framerate,
    frame_count: u32,
    _emit_footer: bool,
    per_gop_framerate: bool,
    per_gop_audio: bool,
    has_per_gop_variants: bool,
    has_per_gop_pixel_format: bool,
) -> ZmbcHeader {
    let has_audio = audio_codec_has_audio(audio_codec);
    // §E.7: at-start ZIDX is the only index layout; there is no header
    // flag for it. `_emit_footer` only controls whether the ZIDX chunk is
    // written at all (--no-footer-index); the header itself is unchanged.
    let mut flags = HeaderFlags::EMPTY;
    if per_gop_framerate {
        flags = flags.with_per_gop_framerate(true);
    }
    if per_gop_audio {
        flags = flags.with_per_gop_audio(true);
    }
    if has_per_gop_variants {
        flags = flags.with_per_gop_variants(true);
    }
    if has_per_gop_pixel_format {
        flags = flags.with_per_gop_pixel_format(true);
    }
    // §R.9: this encoder always stores audio payloads raw (FLAC/Opus
    // streams verbatim, no zlib/zstd wrapper) — flag it so decoders
    // skip decompression.
    if has_audio {
        flags = flags.with_audio_payload_raw(true);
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
        gop_count: 0, // back-patched by the footer tracker at finalize
    }
}

/// Auto-detect the [`ZmbcHeader::display_aspect_ratio`] byte from
/// source dimensions. Returns [`PAR_4_3`] (`0x01`) for the two classic
/// DOS resolutions whose native 1:1 pixel storage is non-square and
/// stretches to 4:3 on display (`320×200` and `640×400`); returns
/// [`PAR_SQUARE`] (`0x00`) for everything else.
///
/// Called from [`build_header`] on every factory invocation — the
/// rule surfaces in every code path that auto-detects, and the
/// round-trip regression test (`reencode_auto_detects_par_4_3_for_320x200`)
/// catches any future drift.
pub fn auto_detect_par(width: u16, height: u16) -> u8 {
    if (width == 320 && height == 200) || (width == 640 && height == 400) {
        PAR_4_3
    } else {
        PAR_SQUARE
    }
}

/// Return true when the given `AudioCodec` carries an audio stream.
///
/// Currently matches `Flac` and `Opus` (PCM is reserved for the
/// future 24-bit / 32-bit widening — see `AUDIO_BITS_PER_SAMPLE`'s
/// doc comment for the gating in `splice_gop_atomic_audio`).
pub fn audio_codec_has_audio(codec: AudioCodec) -> bool {
    matches!(codec, AudioCodec::Flac | AudioCodec::Opus | AudioCodec::Pcm)
}
