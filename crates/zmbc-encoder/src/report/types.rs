use crate::estimate::MemoryReport;
use std::time::Duration;
use zmbc_core::{CompressionType, PixelFormat};

/// Probe-derived stats about the input source (captured BEFORE encode).
/// All `Option<…>` fields correspond to ffprobe's `-show_entries`
/// misses for sources that simply don't carry that metadata (e.g. raw
/// `.yuv` has no container, `.wav` has no video).
#[derive(Debug, Clone)]
pub struct InputStats {
    /// Absolute or relative path of the source file (printed verbatim).
    pub source_path: String,
    /// Container family reported by ffprobe's `format_name` (e.g.
    /// `"matroska,webm"`, `"avi"`). `None` when ffprobe wasn't asked
    /// or the source has no container (raw `.yuv`, FLAC, …).
    pub container: Option<String>,
    pub width: u16,
    pub height: u16,
    /// Raw pixel-format string from ffprobe's `pix_fmt` — preserved
    /// alongside our internal [`PixelFormat`] for display ("rgba",
    /// "yuv420p", etc., including non-ZMBC formats that trigger the
    /// `from_pix_fmt` reject).
    pub pixel_format_str: Option<String>,
    /// ZMBC-compatible `PixelFormat` after our ffprobe → ZMBC
    /// mapping. `None` when the source format is rejected (the
    /// encoder would have errored before getting here in that case —
    /// recorded for the report nonetheless).
    pub pixel_format_zmbc: Option<PixelFormat>,
    pub framerate_num: u32,
    pub framerate_den: u32,
    pub has_audio: bool,
    /// Audio codec name from ffprobe (`"aac"`, `"mp3"`, `"flac"`,
    /// `"opus"`). `None` when there's no audio track.
    pub audio_codec: Option<String>,
    pub audio_sample_rate: u32,
    pub audio_channels: u8,
    pub duration_secs: f64,
    /// ffprobe's `bit_rate` for the format-level aggregate (video +
    /// audio when applicable). `None` when the container doesn't
    /// report one (e.g. live / VFR / mid-stream sources).
    pub total_bitrate: Option<u64>,
    /// Display aspect ratio (PAR) from the source video. `None` when
    /// ffprobe didn't expose a `sample_aspect_ratio` for the source
    /// (raw `.yuv`, scrubbed WebM, sources ffprobe was never asked
    /// about, etc.). The output's PAR is the authoritative value —
    /// this is the source-side provenance so an audit reader can see
    /// whether the encoder re-stretched the source's PAR.
    pub display_aspect_ratio: Option<u8>,
}

impl InputStats {
    /// Framerate in Hz (rational division; 0 when the denominator
    /// is missing).
    pub fn fps_hz(&self) -> f64 {
        if self.framerate_den == 0 {
            0.0
        } else {
            self.framerate_num as f64 / self.framerate_den as f64
        }
    }
}

/// Stats about the just-written `.zmbc`, sampled via
/// `SeekableZmbcReader::new` AFTER the writer's `finalize`.
#[derive(Debug, Clone)]
pub struct OutputStats {
    /// Absolute or relative path of the.zmbc file.
    pub output_path: String,
    /// Parsed-on-disk header (the canonical source of truth after
    /// the writer's `reconcile_written_frame_count` back-patch).
    pub width: u16,
    pub height: u16,
    pub pixel_format: PixelFormat,
    pub compression: CompressionType,
    pub framerate_num: u32,
    pub framerate_den: u32,
    pub audio_codec: String,
    pub audio_sample_rate: u32,
    pub audio_channels: u8,
    pub audio_bits_per_sample: u8,
    pub frame_count: u32,
    /// File size in bytes (post-write).
    pub file_size_bytes: u64,
    /// Number of GOPs in the per-GOP seek index. `None` when the
    /// file was written without an index (the encoder's `--no-footer-index`
    /// opt-out path).
    pub gop_count: Option<usize>,
    /// CRC-32C value from the legacy trailer (always 0 for chunked
    /// writes); `None` for index-less writes.
    pub stream_crc32c: Option<u32>,
    /// `true` when the constructor verified the stamped CRC against
    /// a fresh `header + every_container_block` walk. `false` only
    /// when the constructor had to degrade to streaming-only because
    /// the index was corrupt at open time — the report prints a
    /// warning in that case so audit readers see why the CRC isn't
    /// authoritative.
    pub stream_crc_verified: bool,
    /// Mean GOP block size in bytes (sum of `IndexEntry::keyframe_block_size`
    /// / `gop_count`). `None` when no seek index was written.
    pub mean_gop_size_bytes: Option<u64>,
    /// Mean keyframe body size in bytes. The current current GOP-atomic
    /// format aggregates K frames per GOP and re-compresses with one
    /// shared zlib/zstd dictionary; the per-KF vs per-DF split within a
    /// GOP is not stored on disk and cannot be reconstructed without
    /// re-decoding every GOPBlock. Honesty in the report: this is
    /// reported as `None` ("N/A; per-GOP aggregate only") today.
    pub mean_kf_size_bytes: Option<u64>,
    pub mean_df_size_bytes: Option<u64>,
    /// Per-GOP video stats: one entry per GopBlock, derived from the
    /// on-disk lead-in (frame_count + gop_video_compressed). Empty
    /// when the encoder was run with `--no-footer-index` or when
    /// the file was written without a seek index.
    pub per_gop_stats: Vec<zmbc_core::GopStat>,
    /// Display aspect ratio (PAR) stamped into the.zmbc header at
    /// write time (T.8 — closed enum: 0x00 = square 1:1, 0x01 = 4:3
    /// stretched for DOS captures). Always populated from the parsed
    /// header; the header reader rejects unknown PAR values so this
    /// is a well-defined u8.
    pub display_aspect_ratio: u8,
    /// Size of the metadata block in bytes (0 = no metadata). Used to
    /// compute the container-overhead portion of the space breakdown.
    /// Estimated peak decode memory (§6.31). `None` when per-GOP stats or
    /// gop_count are unavailable (e.g. no seek index was written).
    pub memory_estimate: Option<MemoryReport>,
}

/// Encode-time measurements captured inside `write_zmbc_reencode`.
#[derive(Debug, Clone)]
pub struct ConversionStats {
    pub frames: u32,
    pub raw_bytes: u64,
    pub packed_bytes: u64,
    /// `raw_bytes / packed_bytes`. `0.0` when either side is zero.
    pub compression_ratio: f64,
    pub encode_elapsed: Duration,
    /// GOP count actually written (always known; the encoder
    /// parallelises GOP encoding across threads).
    pub gop_count: usize,
    /// Mean GOP size from the write-side `FooterIndexTracker` —
    /// same value as `OutputStats::mean_gop_size_bytes` when both are
    /// available; included here so the report reflects the in-flight
    /// number even if (in principle) the seek index wasn't written.
    pub mean_gop_bytes: u64,
}

/// One embedded capture: a literal PNG payload + a caption the HTML
/// template renders below the image.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub caption: String,
    pub png_base64: String,
}

/// Placement of one GOP's thumbnail cell inside the grid.
#[derive(Debug, Clone)]
pub struct ThumbGridCell {
    /// GOP index (0-based, in file order) this cell shows.
    pub gop_index: usize,
    /// Column (0-based) in the grid.
    pub col: u32,
    /// Row (0-based) in the grid.
    pub row: u32,
}

/// Per-GOP thumbnail sheet embedded in the report (hover thumbnails for
/// the per-GOP chart). One keyframe per GOP, stretched to a fixed cell,
/// packed into a single AVIF grid, base64-embedded as a data URL so the
/// report stays self-contained. `None` in the report when generation
/// fails or the file has no GOPs.
#[derive(Debug, Clone)]
pub struct ReportThumbGrid {
    /// `data:image/avif;base64,...` of the full contact-sheet grid.
    pub data_url: String,
    pub cols: u32,
    pub rows: u32,
    pub cell_w: u32,
    pub cell_h: u32,
    /// Total GOP count in the source — lets the report say when the
    /// grid is a capped preview rather than the full set.
    pub total_gops: usize,
    pub cells: Vec<ThumbGridCell>,
}

/// Full report context assembled by the encoder pipeline.
#[derive(Debug, Clone)]
pub struct ReportContext {
    pub input: InputStats,
    pub output: OutputStats,
    pub conversion: ConversionStats,
    pub snapshots: Vec<Snapshot>,
    /// Per-GOP thumbnail sheet for chart hovers. `None` when the grid
    /// couldn't be produced (report still renders, hover shows sizes only).
    pub thumbgrid: Option<ReportThumbGrid>,
    /// per-GOP integer-zoom decisions captured at ENCODE time — one
    /// entry per GOP in file order: `Some((src_w, src_h, base_w, base_h))`
    /// when that GOP was downscaled nearest-neighbour to the DOS candidate
    /// base, `None` when it kept its source resolution. Empty when the
    /// report was built without encoder-side knowledge (paths that never
    /// ran the zoom vote): the Per-GOP table then shows an em-dash in the
    /// Zoom column for every row.
    pub per_gop_zoom: Vec<Option<(u16, u16, u16, u16)>>,
    /// §E.7: number of padding bytes the encode-time ZIDX reservation had
    /// to be compacted by at finalize (`0` = exact reservation — the
    /// common case since `reserved_zidx_entries` sizes the index from the
    /// known GOP layout). `None` when the report was built without
    /// encoder-side knowledge (paths that never ran the reservation).
    /// A nonzero value means the input's frame count was estimated (no
    /// exact `nb_frames`), so the reservation was an upper bound and the
    /// file tail had to be moved — surfaced as an HTML note.
    pub zidx_compaction_bytes: Option<u64>,
    /// Wall-clock time the report was generated, formatted as
    /// RFC 3339 (`chrono` not used to keep the dependency footprint
    /// minimal). `None` when the host's clock can't be read.
    pub generated_at: Option<String>,
}
