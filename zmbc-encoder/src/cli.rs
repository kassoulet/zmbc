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
pub(crate) enum TagAction {
    /// Display all metadata tags from a `.zmbc` file.
    Show {
        /// Path to the `.zmbc` file.
        #[arg(short, long)]
        input: String,
    },
    /// Set metadata tags on a `.zmbc` file.
    Set {
        /// Path to the `.zmbc` file (modified in place).
        #[arg(short, long)]
        input: String,

        /// Human-readable title (e.g. "Second Reality by Future Crew").
        #[arg(long)]
        title: Option<String>,

        /// Author or group name (e.g. "Future Crew").
        #[arg(long)]
        author: Option<String>,

        /// ISO 8601 capture date (e.g. "2025-03-15").
        #[arg(long)]
        date: Option<String>,

        /// Short description for browse cards.
        #[arg(long)]
        description: Option<String>,

        /// Comma-separated tags for filtering/grouping (e.g. "demoscene,dos,1993").
        #[arg(long)]
        tags: Option<String>,

        /// Pouët prod ID for demoscene productions.
        #[arg(long)]
        pouet_id: Option<u32>,

        /// Thumbnail keyframe index (0-based frame number).
        #[arg(long)]
        thumbnail_frame: Option<u32>,

        /// Remove (clear) the metadata chunk entirely.
        #[arg(long, conflicts_with_all = ["title", "author", "date", "description", "tags", "pouet_id", "thumbnail_frame"])]
        clear: bool,
    },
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

        /// Compression mode: `zstd` (default) or `zlib`.
        /// zstd is recommended — ~25% smaller output at level 19 and
        /// supports wasm. Use `zlib` only when you need maximum
        /// compatibility with legacy decoders or prefer faster encode
        /// times over smaller files. Decoder support for zlib `.zmbc`
        /// files is permanent.
        #[arg(long, default_value = "zstd", value_name = "MODE", value_parser = ["zlib", "zstd"])]
        mode: String,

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
        /// inside the encoder so the default actually compresses tighter
        /// than libzstd's default (level 3). Ignored when --mode zlib.
        #[arg(long, default_value = "19")]
        zstd_level: i32,

        /// Zlib compression level (0–9, default 6). 0 is mapped to 6
        /// inside the encoder. Only used with --mode zlib.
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
        #[arg(long, value_name = "PATH")]
        report: Option<String>,

        /// Number of frames captured in the encode-report HTML's Captures section.
        #[arg(long, value_name = "N",
              default_value_t = crate::report::MAX_CAPTURE_POINTS)]
        report_frames: usize,

        /// Emit the §6.35 per-GOP framerate/audio metadata block on every GOP.
        #[arg(long)]
        per_gop_time_audio: bool,

        /// Relax `--from-video` concat uniformity checks.
        #[arg(long)]
        loose_concat: bool,

        /// Force integer-zoom detection even for native DOS resolutions.
        #[arg(long)]
        force_integer_zoom: bool,

        /// Allow each input in a multi-input `--from-video` concat to
        /// keep its native resolution.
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

        /// Print parsed footer index.
        #[arg(long)]
        footer_details: bool,
    },

    /// Read / write metadata tags on a `.zmbc` file.
    Tags {
        #[command(subcommand)]
        action: TagAction,
    },

    /// Verify integrity + full decoding of a `.zmbc` file.
    Verify {
        /// Path to the `.zmbc` file to verify (read-only; not mutated).
        #[arg(short, long)]
        input: String,

        /// Print full per-GOP §6.35 time/audio mismatch details.
        #[arg(long)]
        verbose: bool,
    },
}
