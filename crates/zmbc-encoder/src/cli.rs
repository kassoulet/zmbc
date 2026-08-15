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

        /// Key=value metadata pair. Repeatable: `--meta key=value --meta key2=value2`.
        /// Use `--meta key=` to remove a key (empty value).
        #[arg(long = "meta", value_name = "KEY=VALUE", number_of_values = 1)]
        meta: Vec<String>,

        /// Remove (clear) the metadata chunk entirely.
        #[arg(long, conflicts_with = "meta")]
        clear: bool,
    },
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum Commands {
    /// Encode source captures into `.zmbc` files.
    Encode {
        /// Origin video file (mp4 / mkv / avi /...). When set, the CLI
        /// spawns `ffmpeg` and `ffprobe` and auto-detects
        /// width / height / framerate / pixel format / audio.
        /// Audio is encoded in-process via `flacenc`.
        ///
        /// Multiple files after a single flag are accepted
        /// (`--from-video a b c`, e.g. a shell-expanded glob); both
        /// forms are equivalent.
        ///
        /// **Sequence auto-detection (default).** Files sharing a
        /// `prefix_NNN.ext` pattern in the same directory (e.g.
        /// `astral_001.avi … astral_006.avi`) are detected
        /// automatically and treated as one sequence: they concatenate
        /// into a single `<prefix>.zmbc` by default, and `--no-concat`
        /// encodes each member separately. Files without the numeric
        /// suffix pattern are unrelated and encode individually.
        ///
        /// **Concat (--concat).** Forces every input (related or not)
        /// into one `.zmbc` output — the pre-auto-detect behaviour.
        /// Each input starts a new GOP with a forced keyframe.
        /// Heterogeneous inputs (mixed resolution, pixel format, or
        /// framerate) are supported via per-GOP variants: each GOP
        /// keeps its own native dimensions + pixel format, and
        /// mismatched framerates keep their own cadence (the header
        /// states the first input's rate). Audio params must still
        /// match across inputs (one audio stream per file). Pass
        /// `--loose-concat` to re-encode every input to the first
        /// input's spec instead — per-input pix_fmt conversion +
        /// nearest-neighbour scale, audio normalized to the first
        /// input's sample_rate / channels / codec; inputs without
        /// audio produce silence.
        ///
        /// Mutually exclusive with --from-zmbc and --input.
        #[arg(
            short = 'V',
            long = "from-video",
            value_name = "VIDEO",
            num_args = 1..,
            conflicts_with = "input"
        )]
        from_video: Vec<String>,

        /// Force concat mode: encode every --from-video input into ONE
        /// `.zmbc` output (unrelated files included), named after the
        /// first input. Mutually exclusive with --no-concat.
        #[arg(long, conflicts_with = "no_concat")]
        concat: bool,

        /// Force no-concat mode: encode every --from-video input into
        /// its own output file inside the --output directory
        /// (`<dir>/<input-stem>.zmbc` each), even detected sequences
        /// (`prefix_NNN.avi`) whose members would otherwise concat.
        /// Requires --output to be a directory. Bare `--report` then
        /// writes one `<dir>/<input-stem>.html` per input. Mutually
        /// exclusive with --concat.
        #[arg(long, conflicts_with = "concat")]
        no_concat: bool,

        /// Re-encode an existing .zmbc file, optionally with different
        /// compression or audio codec. Mutually exclusive with
        /// --from-video and --input.
        #[arg(long, value_name = "ZMBC", conflicts_with_all = ["from_video", "input"])]
        from_zmbc: Option<String>,

        /// Flat binary of size-prefixed ZMBV zlib chunks (advanced;
        /// used by unit tests). Each chunk is `[u32 LE size][payload]`.
        /// Required unless --from-video or --from-zmbc is set.
        #[arg(short, long, value_name = "BIN", conflicts_with_all = ["from_video", "from_zmbc"])]
        input: Option<String>,

        /// Output .zmbc path, or a directory to write into. A directory is
        /// selected when the path is an existing directory or ends in a path
        /// separator (`/`); it is auto-created and the real output file is
        /// `<dir>/<input-stem>.zmbc`. With multiple `--from-video` inputs
        /// (concat) the output takes the first input's stem.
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

        /// Force the RGB888 (24-bit) pixel format for the whole encode,
        /// regardless of the source's native format. Every frame is
        /// converted to 24-bit RGB on the ffmpeg pipe (pal8 / rgb565 /
        /// bgr0 sources included), the header declares RGB888, and the
        /// per-GOP PAL8 auto-detection is disabled so no GOP is
        /// re-palettised behind the flag's back. Useful for comparing
        /// compressed sizes across pixel formats (measured impact:
        /// rgb565→rgb888 ~+4–7 %, pal8→rgb888 ~+4–55 % depending on
        /// content). Implies `--from-video`.
        #[arg(
            long,
            conflicts_with_all = ["input", "pixel_format", "force_pal8"],
            requires = "from_video"
        )]
        force_rgb888: bool,

        /// Compression mode: `zstd` (default) or `zlib`.
        /// zstd is recommended — ~25% smaller output at level 19 and
        /// supports wasm. Use `zlib` only when you need maximum
        /// compatibility with decoders or prefer faster encode
        /// times over smaller files. Decoder support for zlib `.zmbc`
        /// files is permanent.
        #[arg(long, default_value = "zstd", value_name = "MODE", value_parser = ["zlib", "zstd"])]
        mode: String,

        /// Suppress footer-index emission (default = on). Without the
        /// footer, downstream consumers cannot use random-access
        /// `seek_to_frame` on the resulting.zmbc. Useful only when the
        /// target is pipe-to-transcode or when matching a
        /// pre-footer writer.
        #[arg(long)]
        no_footer_index: bool,

        /// Keyframe interval in frames. For `--from-video`, `0` (default)
        /// selects ~10 seconds (`round(10 × fps)`); `N > 0` makes every Nth
        /// frame a keyframe. For the `--input` path this overrides the
        /// container keyframe flag with the same GOP pattern.
        ///
        /// §E.7: the at-start index entry stores the per-GOP frame count as
        /// one byte, so GOPs are capped at 255 frames. Values above 255 are
        /// clamped (with a warning) rather than rejected.
        #[arg(long, value_name = "N", default_value = "0")]
        keyframe_interval: usize,

        /// Force a keyframe at the given 0-based absolute frame index,
        /// starting a new GOP there even when the keyframe interval has
        /// not elapsed. Repeatable (`--force-keyframe 715
        /// --force-keyframe 1430`). Combined with --keyframe-interval
        /// this builds hybrid GOP layouts: large GOPs on static content,
        /// short GOPs cut at scene-change / loop boundaries. Only
        /// supported with --from-zmbc and --input (the re-encode paths);
        /// values past the last frame are ignored with a warning.
        #[arg(long = "force-keyframe", value_name = "FRAME", number_of_values = 1)]
        force_keyframes: Vec<usize>,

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
        /// file size at transparent-quality encoding (128 kbps). When
        /// set to opus, use --opus-bitrate to control the bitrate.
        #[arg(long, default_value = "flac", value_name = "CODEC")]
        audio_codec: String,

        /// Opus encoding bitrate in kbps (only used with --audio-codec opus).
        /// 128 is a good default for most content.
        #[arg(long, default_value = "128", value_name = "KBPS")]
        opus_bitrate: u32,

        /// Generate a self-contained HTML report (input probe, output stats,
        /// conversion stats, embedded PNG captures) after packing. `--report
        /// PATH` writes it to `PATH`; a bare `--report` (no path) derives
        /// the path from the output — `<output-stem>.html` (in a folder
        /// output, `<dir>/<input-stem>.html`).
        #[arg(long, value_name = "PATH", num_args = 0..=1, default_missing_value = "")]
        report: Option<String>,

        /// Number of frames captured in the encode-report HTML's Captures section.
        #[arg(long, value_name = "N",
              default_value_t = crate::report::MAX_CAPTURE_POINTS)]
        report_frames: usize,

        /// Generate thumbnails alongside the `.zmbc`: a per-GOP
        /// AVIF contact sheet (`<output-stem>-thumbgrid.avif`, 8 columns ×
        /// N rows of 160×120 cells — one cell per GOP, no cap), a card
        /// thumbnail (`<output-stem>.thumb.avif`, first keyframe), and a
        /// `thumbnail_frame=0` META-chunk stamp (unless the user already
        /// supplied one via `--meta`). `--thumbgrid PATH` writes the grid
        /// to `PATH`; a bare `--thumbgrid` derives it from the output —
        /// `<output-stem>-thumbgrid.avif` (in a folder output,
        /// `<dir>/<input-stem>-thumbgrid.avif`).
        #[arg(long, value_name = "PATH", num_args = 0..=1, default_missing_value = "")]
        thumbgrid: Option<String>,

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

        /// Disable per-GOP PAL8 auto-detection. By default, the
        /// encoder counts unique colours per GOP and re-encodes low-colour
        /// GOPs (≤256 unique colours) as PAL8 for better compression.
        /// Pass this flag to keep the header's pixel format for every GOP.
        #[arg(long)]
        no_per_gop_pal8_detect: bool,

        /// disable per-GOP integer-zoom detection. Ambiguous DOS
        /// resolutions (e.g. 640×400 = 2×320×200) are normally examined
        /// frame-by-frame per GOP and downscaled when a GOP's frames
        /// confirm an integer zoom. Pass this flag to keep every GOP at
        /// the source resolution (probe-time sampling is gone — this is
        /// the only way to keep uniform output dims for such sources).
        #[arg(long)]
        no_per_gop_zoom: bool,

        /// Write metadata into the .zmbc META chunk. Repeatable.
        /// Format: `--meta key=value`. Example: `--meta title="My Demo"
        /// --meta author=Alice --meta pouet_id=62`.
        #[arg(long = "meta", value_name = "KEY=VALUE", number_of_values = 1)]
        meta: Vec<String>,
    },

    /// Display header info for a .zmbc file.
    Info {
        /// Path to the .zmbc file.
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
