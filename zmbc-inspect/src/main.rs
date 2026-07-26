#![allow(clippy::doc_lazy_continuation)]
mod avi;
mod render;
mod report;
mod stats;
mod zmbv;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use clap::{Parser, Subcommand};

use avi::AviReader;
use report::{
    render_compare_html, render_html, ComparisonSide, FormatKind, OwnedFormatKind, Snapshot,
};
use stats::{summarize, FrameRecord, MotionStats};
use zmbc_core::{decompress, ContainerBlock, GopStreamDecoder, SeekableZmbcReader, ZmbzDecoder};
use zmbv::Decoder;

const SNAPSHOT_SCALE: u32 = 4;

#[derive(Parser)]
#[command(
    name = "zmbc-inspect",
    version,
    about = "Multiformat inspection tool — ZMBC containers, legacy ZMBV-in-AVI captures, and side-by-side compare across formats. Emits HTML reports with frame-size stats, decoded snapshots, and motion-block overlays."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Inspect a.zmbc container file (modern ZMBC dialect).
    Zmbc {
        /// Input.zmbc file.
        input: String,
        /// Output report path. Defaults to `<input-stem>.report.html` or `.report.json` with `--json`.
        #[arg(short, long)]
        output: Option<String>,
        /// Number of snapshots to render.
        #[arg(short = 'n', long, default_value_t = 16)]
        frames: usize,
        /// Frame selection mode: "largest" (by compressed size) or "spaced" (evenly).
        #[arg(long, default_value = "spaced")]
        select: String,
        /// Benchmark mode: decode all frames, report timing + exit (no HTML).
        #[arg(long)]
        bench: bool,
        /// Emit a JSON report instead of HTML.
        #[arg(long)]
        json: bool,
    },
    /// Inspect a ZMBV-encoded AVI capture (legacy DOSBox/FFmpeg dialect).
    Avi {
        /// Input.avi file with a ZMBV video stream.
        input: String,
        /// Output report path. Defaults to `<input-stem>.report.html` or `.report.json` with `--json`.
        #[arg(short, long)]
        output: Option<String>,
        /// Number of snapshots to render.
        #[arg(short = 'n', long, default_value_t = 16)]
        frames: usize,
        /// Frame selection mode: "largest" (by compressed size) or "spaced" (evenly).
        #[arg(long, default_value = "spaced")]
        select: String,
        /// Emit a JSON report instead of HTML.
        #[arg(long)]
        json: bool,
    },
    /// Side-by-side compare of a.zmbc container against a ZMBV-in-AVI capture.
    Compare {
        /// Modern.zmbc input.
        modern: String,
        /// Legacy.avi (ZMBV encoded) input.
        legacy: String,
        /// Output HTML report path. Defaults to `<modern-stem>-<legacy-stem>.compare.html`.
        #[arg(short, long)]
        output: Option<String>,
        /// Number of snapshots to render per side.
        #[arg(short = 'n', long, default_value_t = 16)]
        frames: usize,
        /// Frame selection mode: "largest" (by compressed size) or "spaced" (evenly).
        #[arg(long, default_value = "spaced")]
        select: String,
        /// Emit a JSON report instead of HTML.
        #[arg(long)]
        json: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(&cli) {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

fn run(cli: &Cli) -> Result<(), String> {
    match &cli.command {
        Commands::Zmbc {
            input,
            output,
            frames,
            select,
            bench,
            json,
        } => {
            if *bench {
                bench_zmbc(input)
            } else {
                inspect_zmbc(input, output.as_deref(), *frames, select, *json)
            }
        }
        Commands::Avi {
            input,
            output,
            frames,
            select,
            json,
        } => inspect_avi(input, output.as_deref(), *frames, select, *json),
        Commands::Compare {
            modern,
            legacy,
            output,
            frames,
            select,
            json,
        } => inspect_compare(modern, legacy, output.as_deref(), *frames, select, *json),
    }
}

// ── subcommand: zmbc ───────────────────────────────────────────────────────

fn inspect_zmbc(
    input: &str,
    output: Option<&str>,
    frames_n: usize,
    select: &str,
    json: bool,
) -> Result<(), String> {
    let output_path = output
        .map(str::to_owned)
        .unwrap_or_else(|| default_output_path(input, json));
    let data = scan_zmbc(input, frames_n, select)?;
    write_single_report(&output_path, input, &data, json)?;
    eprintln!(
        "Wrote {output_path} (ZMBC, {} frames, {}x{} @ {}bpp, {:.2} fps, {} snapshot(s))",
        data.records.len(),
        data.summary.width,
        data.summary.height,
        data.summary.bpp,
        data.summary.fps,
        data.snapshots.len(),
    );
    Ok(())
}

// ── subcommand: avi ────────────────────────────────────────────────────────

fn inspect_avi(
    input: &str,
    output: Option<&str>,
    frames_n: usize,
    select: &str,
    json: bool,
) -> Result<(), String> {
    let output_path = output
        .map(str::to_owned)
        .unwrap_or_else(|| default_output_path(input, json));
    let data = scan_avi(input, frames_n, select)?;
    write_single_report(&output_path, input, &data, json)?;
    eprintln!(
        "Wrote {output_path} (ZMBV-in-AVI, {} frames, {}x{} @ {}bpp, {:.2} fps, {} snapshot(s))",
        data.records.len(),
        data.summary.width,
        data.summary.height,
        data.summary.bpp,
        data.summary.fps,
        data.snapshots.len(),
    );
    Ok(())
}

/// Write the JSON or HTML representation of a single-file scan.
fn write_single_report(
    output_path: &str,
    input: &str,
    data: &OwnedSide,
    json: bool,
) -> Result<(), String> {
    if json {
        let report = SingleReportJson::from_side(data);
        let json =
            serde_json::to_string_pretty(&report).map_err(|e| format!("serialize JSON: {e}"))?;
        std::fs::write(output_path, json).map_err(|e| format!("write {output_path}: {e}"))?;
    } else {
        let html = render_html(
            input,
            data.fmt(),
            &data.summary,
            &data.records,
            &data.snapshots,
        );
        std::fs::write(output_path, html).map_err(|e| format!("write {output_path}: {e}"))?;
    }
    Ok(())
}

// ── subcommand: compare ─────────────────────────────────────────────────────

fn inspect_compare(
    modern_path: &str,
    legacy_path: &str,
    output: Option<&str>,
    frames_n: usize,
    select: &str,
    json: bool,
) -> Result<(), String> {
    let output_path = output.map(str::to_owned).unwrap_or_else(|| {
        let modern_stem = Path::new(modern_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("modern");
        let legacy_stem = Path::new(legacy_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("legacy");
        let ext = if json { "json" } else { "html" };
        format!("{modern_stem}-{legacy_stem}.compare.{ext}")
    });

    // Scan both files end-to-end (no skipping — the zmbv decoder needs every
    // frame in order to keep its inflate + motion-reference state correct).
    let left = scan_zmbc(modern_path, frames_n, select)?;
    let right = scan_avi(legacy_path, frames_n, select)?;
    let title = format!("Compare: {modern_path} (ZMBC) vs {legacy_path} (ZMBV-in-AVI)");

    let left_input = format!("Modern ZMBC: {modern_path}");
    let right_input = format!("Legacy ZMBV-in-AVI: {legacy_path}");

    let left_side = ComparisonSide {
        label: "Modern (.zmbc)",
        input: &left_input,
        fmt: left.fmt(),
        summary: &left.summary,
        records: &left.records,
        snapshots: &left.snapshots,
    };
    let right_side = ComparisonSide {
        label: "Legacy (ZMBV-in-AVI)",
        input: &right_input,
        fmt: right.fmt(),
        summary: &right.summary,
        records: &right.records,
        snapshots: &right.snapshots,
    };

    if json {
        let report = CompareReportJson::from_sides(&left, &right);
        let json =
            serde_json::to_string_pretty(&report).map_err(|e| format!("serialize JSON: {e}"))?;
        std::fs::write(&output_path, json).map_err(|e| format!("write {output_path}: {e}"))?;
    } else {
        let html = render_compare_html(&title, &left_side, &right_side);
        std::fs::write(&output_path, html).map_err(|e| format!("write {output_path}: {e}"))?;
    }
    eprintln!(
        "Wrote {output_path} (compare: {} vs {}, {} + {} snapshots)",
        modern_path,
        legacy_path,
        left.snapshots.len(),
        right.snapshots.len(),
    );
    Ok(())
}

// ── scan helpers (shared by zmbc / compare) ─────────────────────────────────

/// Self-contained scan result for a single input file. Owns the header /
/// info (so it can outlive the reader) and pre-computes the pre-rendered
/// snapshots so a second consumer (compare / write-to-disk) doesn't need
/// to re-decode.
struct OwnedSide {
    fmt: OwnedFormatKind,
    summary: stats::Summary,
    records: Vec<FrameRecord>,
    snapshots: Vec<Snapshot>,
}

impl OwnedSide {
    fn fmt(&self) -> FormatKind<'_> {
        self.fmt.as_borrow()
    }
}

/// JSON representation of a single-file inspection report.
#[derive(serde::Serialize)]
struct SingleReportJson<'a> {
    format: &'static str,
    summary: &'a stats::Summary,
    records: &'a [FrameRecord],
    snapshots: &'a [report::Snapshot],
}

impl<'a> SingleReportJson<'a> {
    fn from_side(side: &'a OwnedSide) -> Self {
        let format = match side.fmt {
            OwnedFormatKind::Zmbc { .. } => "zmbc",
            OwnedFormatKind::Avi { .. } => "avi",
        };
        Self {
            format,
            summary: &side.summary,
            records: &side.records,
            snapshots: &side.snapshots,
        }
    }
}

/// JSON representation of a side-by-side comparison report.
#[derive(serde::Serialize)]
struct CompareReportJson<'a> {
    left: SingleReportJson<'a>,
    right: SingleReportJson<'a>,
}

impl<'a> CompareReportJson<'a> {
    fn from_sides(left: &'a OwnedSide, right: &'a OwnedSide) -> Self {
        Self {
            left: SingleReportJson::from_side(left),
            right: SingleReportJson::from_side(right),
        }
    }
}

fn scan_zmbc(input: &str, frames_n: usize, select: &str) -> Result<OwnedSide, String> {
    let file = File::open(input).map_err(|e| format!("open {input}: {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();

    // Pass 1: collect one FrameRecord per video frame, expanding each
    // `ContainerBlock` by its `frame_count()`. A GOP unit contributes
    // `frame_count` records (the first is a keyframe; the rest are deltas
    // within the GOP). The on-disk `compressed_size` is split evenly across
    // the unit's frames for HTML-report purposes — this is a coarse
    // approximation that's well-defined for the inspector's summary.
    let mut records: Vec<FrameRecord> = Vec::new();
    let mut blocks: Vec<ContainerBlock> = Vec::new();
    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read frame {}: {e}", records.len()))?
    {
        let k = block.frame_count() as usize;
        // Defensive: `block.frame_count()` is 1 for Frame and `gop.frame_count`
        // for Gop; both are guaranteed >= 1 by the readers.
        let per_frame_size = block.video_payload().len() / k.max(1);
        let is_kf = block.is_keyframe();
        for offset in 0..k {
            records.push(FrameRecord {
                index: records.len(),
                compressed_size: per_frame_size as u32,
                is_keyframe: offset == 0 && is_kf,
            });
        }
        blocks.push(block);
    }

    if records.is_empty() {
        return Err("no video frames found".to_string());
    }

    let snapshot_indices = pick_snapshots(&records, frames_n, select);
    let snapshot_set: HashSet<usize> = snapshot_indices.iter().copied().collect();

    let bpp = header.pixel_format.bpp();

    let mut decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);
    let mut snapshots_by_index: HashMap<usize, Snapshot> = HashMap::new();

    // Pass 2: walk `blocks`, dispatch each to either the per-frame decoder
    // or the GOP-atomic decoder, and emit one snapshot per *frame*
    // (expanding GOPs to their contained frames). The decoder state is
    // preserved across blocks because every GOP starts with a keyframe.
    let mut frame_idx = 0usize;
    for block in blocks {
        let decoded_frames: Vec<zmbc_core::DecodedFrame> = match &block {
            ContainerBlock::Frame(f) => {
                // FrameBlock exposes `video_payload: Vec<u8>` as a FIELD.
                let df = decoder
                    .decode(&f.video_payload, header.compression)
                    .map_err(|e| format!("decode frame {frame_idx}: {e}"))?;
                vec![df]
            }
            ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let decompressed = decompress(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed as usize,
                )
                .map_err(|e| format!("decompress GOP at frame {frame_idx}: {e}"))?;
                let mut stream = GopStreamDecoder::new(
                    &mut decoder,
                    &decompressed,
                    g.video.keyframe_decompressed,
                    n_minus_one,
                );
                let mut decoded_frames = Vec::with_capacity(g.frame_count as usize);
                while let Some(df) = stream
                    .try_next()
                    .map_err(|e| format!("decode GOP at frame {frame_idx}: {e}"))?
                {
                    decoded_frames.push(df);
                }
                decoded_frames
            }
            // `ContainerBlock` is `#[non_exhaustive]` — future wire layouts
            // would land here. Today only Frame and Gop are defined.
            _ => {
                return Err(
                    "unknown ContainerBlock variant — file may be from a newer format version"
                        .to_string(),
                )
            }
        };
        for df in decoded_frames {
            if snapshot_set.contains(&frame_idx) {
                let png = render::render_snapshot(
                    &df.pixels,
                    header.width,
                    header.height,
                    None,
                    SNAPSHOT_SCALE,
                )
                .map_err(|e| format!("render snapshot {frame_idx}: {e}"))?;

                snapshots_by_index.insert(
                    frame_idx,
                    Snapshot {
                        index: frame_idx,
                        compressed_size: records[frame_idx].compressed_size,
                        png_base64: png,
                        // ZMBC doesn't carry per-block motion metadata.
                        static_blocks: 0,
                        moved_blocks: 0,
                        diff_blocks: 0,
                    },
                );
            }
            frame_idx += 1;
        }
    }

    let mut snapshots: Vec<Snapshot> = snapshot_indices
        .iter()
        .filter_map(|i| snapshots_by_index.remove(i))
        .collect();
    snapshots.sort_by_key(|s| s.index);

    let summary = summarize(
        &records,
        header.width,
        header.height,
        bpp,
        BLOCK_DIMS_ZMBC,
        header.framerate.hz(),
        MotionStats::default(),
    );

    Ok(OwnedSide {
        fmt: OwnedFormatKind::Zmbc { header },
        summary,
        records,
        snapshots,
    })
}

fn scan_avi(input: &str, frames_n: usize, select: &str) -> Result<OwnedSide, String> {
    let file = File::open(input).map_err(|e| format!("open {input}: {e}"))?;
    let (mut reader, info) = AviReader::open(BufReader::new(file))?;

    if !avi::is_zmbv_fourcc(&info.codec_fourcc) {
        return Err(format!(
            "not a ZMBV stream: video codec fourcc is {:?}",
            String::from_utf8_lossy(&info.codec_fourcc)
        ));
    }

    // Pass 1: scan chunks + peek keyframe flag without touching inflate state.
    let mut records: Vec<FrameRecord> = Vec::new();
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut idx = 0usize;
    while let Some(chunk) = reader.next_video_chunk()? {
        let is_keyframe = Decoder::peek_is_keyframe(&chunk).map_err(|e| e.to_string())?;
        records.push(FrameRecord {
            index: idx,
            compressed_size: chunk.len() as u32,
            is_keyframe,
        });
        chunks.push(chunk);
        idx += 1;
    }

    if records.is_empty() {
        return Err("no video frames found in AVI".to_string());
    }

    let snapshot_indices = pick_snapshots(&records, frames_n, select);
    let snapshot_set: HashSet<usize> = snapshot_indices.iter().copied().collect();

    // Pass 2: decode in order — required, even for non-snapshot frames, so
    // the zlib inflate window + motion-reference state stays consistent.
    let mut decoder = Decoder::new(info.width, info.height);
    let mut motion = MotionStats::default();
    let mut snapshots_by_index: HashMap<usize, Snapshot> = HashMap::new();

    for (i, chunk) in chunks.iter().enumerate() {
        let frame = decoder
            .decode(chunk)
            .map_err(|e| format!("decode frame {i}: {e}"))?;

        if !frame.is_keyframe {
            motion.accumulate(&frame.blocks);
        }
        if snapshot_set.contains(&i) {
            let png = render::render_snapshot(
                &frame.rgba,
                info.width,
                info.height,
                Some(&frame.blocks),
                SNAPSHOT_SCALE,
            )
            .map_err(|e| format!("render snapshot {i}: {e}"))?;

            let (mut static_blocks, mut moved_blocks, mut diff_blocks) = (0u64, 0u64, 0u64);
            for b in &frame.blocks {
                if b.has_diff {
                    diff_blocks += 1;
                } else if b.dx != 0 || b.dy != 0 {
                    moved_blocks += 1;
                } else {
                    static_blocks += 1;
                }
            }

            snapshots_by_index.insert(
                i,
                Snapshot {
                    index: i,
                    compressed_size: records[i].compressed_size,
                    png_base64: png,
                    static_blocks,
                    moved_blocks,
                    diff_blocks,
                },
            );
        }
    }

    let mut snapshots: Vec<Snapshot> = snapshot_indices
        .iter()
        .filter_map(|i| snapshots_by_index.remove(i))
        .collect();
    snapshots.sort_by_key(|s| s.index);

    let bpp = decoder.bpp();
    let block_size = decoder.block_size();
    let summary = summarize(
        &records,
        info.width,
        info.height,
        bpp,
        block_size,
        info.fps,
        motion,
    );

    Ok(OwnedSide {
        fmt: OwnedFormatKind::Avi { info },
        summary,
        records,
        snapshots,
    })
}

// ── bench subcommand ────────────────────────────────────────────────────────

fn bench_zmbc(input: &str) -> Result<(), String> {
    let file = File::open(input).map_err(|e| format!("open {input}: {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();

    // Pass 1: collect all blocks
    let mut blocks: Vec<ContainerBlock> = Vec::new();
    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read block {}: {e}", blocks.len()))?
    {
        blocks.push(block);
    }

    if blocks.is_empty() {
        return Err("no video frames found".to_string());
    }

    // Pass 2: decode all frames — pure decode, no snapshot rendering
    let mut decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);

    let start = std::time::Instant::now();
    let mut frame_count = 0usize;
    for block in &blocks {
        match block {
            ContainerBlock::Frame(f) => {
                decoder
                    .decode(&f.video_payload, header.compression)
                    .map_err(|e| format!("decode frame: {e}"))?;
                frame_count += 1;
            }
            ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let decompressed = decompress(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed as usize,
                )
                .map_err(|e| format!("decompress GOP: {e}"))?;
                let mut stream = GopStreamDecoder::new(
                    &mut decoder,
                    &decompressed,
                    g.video.keyframe_decompressed,
                    n_minus_one,
                );
                let mut count = 0u32;
                #[allow(clippy::redundant_pattern_matching)]
                while let Some(_) = stream.try_next().map_err(|e| format!("decode GOP: {e}"))? {
                    count += 1;
                }
                frame_count += count as usize;
            }
            _ => {
                return Err(
                    "unknown ContainerBlock variant — file may be from a newer format version"
                        .to_string(),
                )
            }
        }
    }
    let elapsed = start.elapsed();

    println!(
        "bench: {frame_count} frames decoded in {:.3}s",
        elapsed.as_secs_f64()
    );
    Ok(())
}

// ── misc helpers ────────────────────────────────────────────────────────────

fn pick_snapshots(records: &[FrameRecord], n: usize, select: &str) -> Vec<usize> {
    match select {
        "spaced" => stats::evenly_spaced_frames(records, n),
        _ => stats::largest_delta_frames(records, n),
    }
}

/// ZMBC uses a fixed 16x16 block grid regardless of bit depth — the codec
/// pads raw pixels to multiples of these dims before deltacompressing.
const BLOCK_DIMS_ZMBC: (u16, u16) = (16, 16);

fn default_output_path(input: &str, json: bool) -> String {
    let stem = Path::new(input)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let ext = if json { "json" } else { "html" };
    format!("{stem}.report.{ext}")
}
