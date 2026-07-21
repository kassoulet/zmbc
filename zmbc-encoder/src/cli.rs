#![allow(clippy::doc_lazy_continuation)]
use clap::{Parser, Subcommand};

// ── CLI ────────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "zmbc-encoder",
    about = "Transcoder for creating .zmbc files (ingests video via ffmpeg + in-process FLAC)"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum Commands {
    /// Pack source captures into a.zmbc file.
    Pack {
        /// Origin video file (mp4 / mkv / avi /...). When set, the CLI
        /// spawns `ffmpeg` and `ffprobe` and auto-detects
        /// width / height / framerate / pixel format / audio.
        /// Audio is encoded in-process via `flacenc`.
        ///
        /// Repeatable: pass multiple files to concatenate them into one
        /// `.zmbc` output (--concat equivalent). Each input starts a new
        /// GOP with a forced keyframe. By default, all inputs must
        /// share the same framerate, audio params, and pixel format —
        /// the encoder probes every input up front and hard-rejects
        /// mismatches. Pass `--loose-concat` to relax that check; the
        /// first input's spec is then used as the canonical target and
        /// every subsequent input is re-encoded to match (per-input
        /// pix_fmt conversion + nearest-neighbour scale + ffmpeg
        /// framerate coercion). Audio is normalized to the first
        /// input's sample_rate / channels / codec; inputs without
        /// audio produce silence.
        #[arg(
            short = 'V',
            long = "from-video",
            value_name = "VIDEO",
            conflicts_with = "input"
        )]
        from_video: Vec<String>,

        /// Flat binary of size-prefixed ZMBV zlib chunks (legacy / advanced;
        /// used by unit tests). Each chunk is `[u32 LE size][payload]`.
        /// Required unless --from-video is set.
        #[arg(short, long, value_name = "BIN", conflicts_with = "from_video")]
        input: Option<String>,

        /// Output.zmbc path.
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

        /// Pixel format of the ZMBV chunks (pal8, rgb555, rgb565, rgb888, xrgb8888).
        /// Required with `--input` (auto-detected with `--from-video`).
        #[arg(long, value_name = "FMT", conflicts_with = "from_video")]
        pixel_format: Option<String>,

        /// Path to an external audio file. When set, the audio track from
        /// the video source(s) is replaced by this file. Audio is extracted
        /// via ffmpeg and sliced into per-frame PCM segments matching the
        /// video's framerate. Duration must match the total video duration
        /// within 1 second, or encoding fails. Works with single and
        /// multi-input `--from-video` encodes. Mutually exclusive with
        /// `--no-audio`. Requires `--from-video`.
        #[arg(
            long,
            value_name = "FILE",
            conflicts_with = "no_audio",
            requires = "from_video"
        )]
        external_audio: Option<String>,

        /// Suppress audio extraction when using `--from-video`.
        #[arg(long)]
        no_audio: bool,

        /// Force palette-8 bit depth even when the source isn't a 256-color
        /// video. Quantizing a high-color source to 256 colors is LOSSY;
        /// this flag is a footgun opt-in. Use only on real 8-bit captures
        /// (e.g. DOSBox.avi recordings). Implies `--from-video`.
        #[arg(long, conflicts_with_all = ["input", "pixel_format"], requires = "from_video")]
        force_pal8: bool,

        /// Compression mode: `--mode 1` (zstd) is recommended —
        /// M1 has ~20-40% smaller output at level 19 and supports wasm.
        /// `--mode 0` (zlib) is DEPRECATED for new encoding: passing it
        /// still emits a valid `.zmbc` but triggers a one-line stderr
        /// deprecation notice. The CLI default stays at `0` so Phase 1
        /// (`ROADMAP `) introduces only the warning without changing
        /// any default-driven behavior; `--mode 1` will become the
        /// default in Phase 1b. Decoder support for legacy M0 zlib
        /// files is permanent.
        #[arg(short = 'm', long, default_value = "0")]
        mode: u8,

        /// Suppress footer-index emission (default = on). Without the
        /// footer, downstream consumers cannot use random-access
        /// `seek_to_frame` on the resulting.zmbc. Useful only when the
        /// target is pipe-to-transcode or when matching a legacy
        /// pre-footer writer.
        #[arg(long)]
        no_footer_index: bool,

        /// Keyframe interval in frames. For `--from-video`, `0` (default)
        /// selects ~10 seconds (`round(10 × fps)`); `N > 0` makes every Nth
        /// frame a keyframe. For the legacy `--input` path this overrides the
        /// container keyframe flag with the same GOP pattern.
        #[arg(long, value_name = "N", default_value = "0")]
        keyframe_interval: usize,

        /// Zstd compression level (0–22, default 19). 0 is mapped to 19
        /// inside the encoder so plain `--mode 1` actually compresses tighter
        /// than libzstd's default (level 3). Only used with --mode 1.
        #[arg(long, default_value = "19")]
        zstd_level: i32,

        /// Zlib compression level (0–9, default 6). 0 is mapped to 6
        /// inside the encoder. Only used with --mode 0. DEPRECATED —
        /// emitting a stderr warning when explicitly set; --mode 0 is
        /// itself deprecated in favour of --mode 1. See ROADMAP 
        /// Phase 1.
        #[arg(long, default_value = "6")]
        zlib_level: i32,

        /// Audio codec to use: flac or opus.
        ///
        /// FLAC is the default and produces lossless audio. Opus is
        /// optional and compresses to between a third and half of FLAC's
        /// file size at transparent-quality encoding (160 kbps). When
        /// set to opus, use --opus-bitrate to control the bitrate.
        #[arg(long, default_value = "flac", value_name = "CODEC")]
        audio_codec: String,

        /// Opus encoding bitrate in kbps (only used with --audio-codec opus).
        /// 160 is a good default for most content.
        #[arg(long, default_value = "160", value_name = "KBPS")]
        opus_bitrate: u32,

        /// Generate a self-contained HTML report (input probe, output stats,
        /// conversion stats, embedded PNG captures) to `<path>` after packing.
        /// The flag is currently honoured only with `--from-video`; the
        /// legacy `--input` flat-binary path is reported as not-supported in
        /// stderr and emits no file. The Captures section embeds up to 10
        /// evenly-spaced frames decoded from the just-written `.zmbc`
        /// (frame 0 and the last frame are always included; every frame
        /// is included when the source has fewer than 10 frames total)
        /// — the same PNG encoder used by `zmbc-inspect`'s HTML reports.
        #[arg(long, value_name = "PATH")]
        report: Option<String>,

        /// Number of frames captured in the encode-report HTML's
        /// Captures section. Default tracks
        /// [`MAX_CAPTURE_POINTS`](crate::report::MAX_CAPTURE_POINTS)
        /// in `zmbc-encoder/src/report.rs` so bumping the
        /// compile-time constant auto-updates the CLI default. Short
        /// sources (`total_frames <= N`) include every frame
        /// (no padding); long sources pick `N` evenly-spaced
        /// captures across `[0, total_frames - 1]`. The flag has
        /// no effect on the per-GOP chart or aggregate stats
        /// sections — it only changes the embedded PNG count in
        /// the Captures section.
        #[arg(long, value_name = "N",
              default_value_t = crate::report::MAX_CAPTURE_POINTS)]
        report_frames: usize,

        /// Emit the §6.35 per-GOP framerate/audio metadata block (15
        /// bytes, appended after the existing 32-byte GOP lead-in) on
        /// every GOP, and set both `HeaderFlags::PER_GOP_FRAMERATE`
        /// and `HeaderFlags::PER_GOP_AUDIO` in the header. The
        /// current writer is CFR / single-rate only, so every GOP's
        /// block is a verbatim copy of the header's own
        /// framerate/audio parameters — this flag exercises the wire
        /// format + reader + `verify` audit path end-to-end; it does
        /// not yet produce varying per-GOP values (real per-segment
        /// VFR encoding is a follow-up, see ROADMAP §6.35).
        #[arg(long)]
        per_gop_time_audio: bool,

        /// Relax `--from-video` concat uniformity checks. Without
        /// this flag, mismatched (width, height, pixel_format,
        /// framerate, audio) inputs are hard-rejected up front.
        /// With this flag, the **first input's spec is canonical** —
        /// every subsequent input is re-encoded via per-input ffmpeg
        /// invocation to match: pix_fmt forced to target, resolution
        /// nearest-neighbour-scaled to target, framerate coerced
        /// via ffmpeg `-r` (frames dropped or duplicated), audio
        /// resampled to target sample_rate / channels and re-encoded
        /// to the target codec. Mixed has_audio inputs are handled
        /// by **first-input-wins**: if the first input has audio, all
        /// subsequent inputs without audio emit silent padding; if
        /// the first input has no audio, all audio is stripped.
        ///
        /// Trade-offs vs the default strict mode: per-input
        /// framerate coercion is **lossy** (a 30 fps input in a
        /// 60 fps batch drops 50% of its frames), audio resampling
        /// is **lossy**, and resolution scaling can introduce
        /// artefacts on non-integer ratios. Use this flag for
        /// "test the multi-input concat path" workflows (e.g.
        /// `scripts/zmbc-concat.sh`); the default strict mode is
        /// the recommended production encode path.
        #[arg(long)]
        loose_concat: bool,

        /// Force integer-zoom detection even for native DOS resolutions
        /// (e.g., 640×400 → 320×200). When set, the exact-match-first
        /// check in `detect_zoom` is skipped so native DOS resolutions
        /// are still integer-zoomed to a smaller base. Useful for
        /// local-content workflows where 640×400 is known to be a
        /// 2× capture of a 320×200 signal. Default: OFF.
        #[arg(long)]
        force_integer_zoom: bool,

        /// Allow each input in a multi-input `--from-video` concat to
        /// keep its native resolution. The 40-byte header stores the
        /// maximum width/height across all inputs, and each GOP block
        /// stores its own `gop_width`/`gop_height` (§6.34). The player
        /// sizes its decoder and texture upload from the per-GOP
        /// dimensions, so resolution switches mid-stream are decoded
        /// correctly. Inputs must still share pixel format, framerate,
        /// and audio params. Can be combined with `--loose-concat` to
        /// keep native resolutions while normalizing pixel format,
        /// framerate, and audio to the first input's spec.
        #[arg(long)]
        multi_res: bool,
    },

    /// Display header info for a.zmbc file.
    Info {
        /// Path to the.zmbc file.
        #[arg(short, long)]
        input: String,

        /// Number of GOP entries to display with --footer-details.
        /// 0 (default) shows all entries.
        #[arg(short = 'n', long, default_value_t = 0)]
        frames: usize,

        /// GOP selection mode with --footer-details: "largest" (by
        /// block size) or "spaced" (evenly). Default: "spaced".
        #[arg(long, default_value = "spaced")]
        select: String,

        /// Print parsed footer index — total entries, keyframe indices,
        /// per-frame byte offsets, and the trailer's stream CRC-32C.
        /// The CRC is also recomputed from a fresh header+frame walk
        /// and compared against the trailer-stored value so one-shot
        /// corruption invisible to the per-frame CRC (or to the header
        /// alone) surfaces as a clear `[MISMATCH]` line.
        #[arg(long)]
        footer_details: bool,
    },

    /// Verify integrity + full decoding of a `.zmbc` file.
    ///
    /// Walk every container block end-to-end and exercise:
    /// 1. **Whole-stream CRC-32C** vs footer trailer (validated at
    ///    [`SeekableZmbcReader::new`] construction time).
    /// 2. **Per-GOP CRC-32C** vs `(gop_video_payload ++ gop_audio_payload)`
    ///    (validated by [`read_gop_block`] via [`next_frame`]).
    /// 3. **Video decode** of every frame (keyframe + deltas) through
    ///    [`ZmbzDecoder::decode_gop_atomic`] — surfaces layout /
    ///    pixel-count / decompression-bomb issues invisible to the
    ///    per-block CRC alone.
    /// 4. **Audio FLAC pipeline** for every GOP — `gop_audio_payload`
    ///    must decompress and start with `fLaC` + a valid
    ///    STREAMINFO stub. Pure FLAC sample decode is exercised by
    ///    the `flac_audio_pipeline_round_trip` integration test.
    /// 5. **§6.35 per-GOP time/audio audit** — for every GOP whose
    ///    `GopTimeAudio` block is present, compares it against the
    ///    header's own framerate/audio fields; a mismatch found
    ///    when the corresponding `HeaderFlags` bit is unset is a
    ///    WARN (writer-contract violation — the header advertises
    ///    "not per-GOP-varying" but a GOP disagrees). One batched
    ///    summary line is always printed; per-GOP detail only with
    ///    `--verbose`.
    ///
    /// Exit status: `0` if every block walks clean and the §6.35
    /// audit finds no mismatches; `1` if any CRC mismatch, video
    /// decode, audio payload, or audit mismatch is found.
    /// Designed to be the canonical pre-flight check before
    /// shipping an archive (a torn `.zmbc` mid-write, a stale
    /// cache, or a bit-rot on disk surfaces here with the exact
    /// block number where decoding broke).
    Verify {
        /// Path to the `.zmbc` file to verify (read-only; not mutated).
        #[arg(short, long)]
        input: String,

        /// Print full per-GOP §6.35 time/audio mismatch details.
        /// Without this flag, mismatches are still detected and still
        /// fail the exit code, but only the batched summary line is
        /// printed — keeps a 1000-GOP capture's CI log readable.
        #[arg(long)]
        verbose: bool,
    },
}
