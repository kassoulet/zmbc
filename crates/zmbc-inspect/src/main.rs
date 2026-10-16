mod container;
mod render;
mod report;
mod stats;
mod thumbgrid;
mod validate;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::Path;

use clap::{Parser, Subcommand};

use report::{render_html, FormatKind, OwnedFormatKind, Snapshot};
use stats::{summarize, FrameRecord};
use zmbc_core::{
    decompress, ContainerBlock, GopStreamDecoder, PixelFormat, SeekableZmbcReader, ZmbzDecoder,
};

const SNAPSHOT_SCALE: u32 = 4;

#[derive(Parser)]
#[command(
    name = "zmbc-inspect",
    version,
    about = "Inspection tool for .zmbc container files. Emits HTML reports with frame-size stats and decoded snapshots, and validates uploads (`.zmbc`, and Matroska `.mkv` AV1 + Opus renditions)."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Inspect a.zmbc container file.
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

    /// Fast accept/reject of a `.zmbc` upload: header chunk
    /// (magic/version/enums), ZIDX walk, first-GOP CRC spot-check.
    Validate {
        /// Input `.zmbc` file.
        input: String,
        /// Print the per-check detail lines.
        #[arg(long)]
        verbose: bool,
    },

    /// Validate an uploaded Matroska (`.mkv`) AV1 + Opus rendition: EBML
    /// magic + DocType, Segment size, Info (Duration/TimestampScale) and
    /// Tracks (every video track `V_AV1`, an `A_OPUS` audio track,
    /// positive geometry). Fast accept/reject of the AV1 upload path.
    Container {
        /// Input Matroska/WebM file.
        input: String,
        /// Print the per-check detail lines.
        #[arg(long)]
        verbose: bool,
    },

    /// Per-GOP keyframe thumbnails as one AVIF grid: fixed
    /// 8-column geometry of 160×120 cells, every GOP, no layout.json
    /// sidecar. Uses the keyframe early-stop (decompress only
    /// `[0..keyframe_decompressed]` per GOP).
    ///
    /// The container is sniffed, not taken from the extension: a `.zmbc`
    /// uses its GOP keyframes, a Matroska AV1 + Opus rendition uses its
    /// AV1 keyframes (via ffprobe/ffmpeg), and both produce the same
    /// grid + poster.
    Thumbgrid {
        /// Input `.zmbc` or Matroska (`.mkv`) AV1 + Opus rendition.
        input: String,
        /// Output AVIF grid path. Defaults to `<input-stem>-thumbgrid.avif`.
        #[arg(short, long)]
        output: Option<String>,
        /// Also write the 320×240 browse-card poster (`<stem>.thumb.avif`)
        /// of GOP `--poster-gop`'s keyframe to this path.
        #[arg(long)]
        poster: Option<String>,
        /// GOP shown by `--poster` (clamped to the last GOP).
        #[arg(long, default_value_t = 0)]
        poster_gop: u32,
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
        Commands::Validate { input, verbose } => validate::run_validate(input, *verbose),
        Commands::Container { input, verbose } => container::run_container(input, *verbose),
        Commands::Thumbgrid {
            input,
            output,
            poster,
            poster_gop,
        } => thumbgrid::run_thumbgrid(
            input,
            output.as_deref(),
            poster.as_deref().map(|p| (p, *poster_gop)),
        ),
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

// ── scan helpers ─────────────────────────────────────────────────

/// Self-contained scan result for a single input file.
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
        };
        Self {
            format,
            summary: &side.summary,
            records: &side.records,
            snapshots: &side.snapshots,
        }
    }
}

fn scan_zmbc(input: &str, frames_n: usize, select: &str) -> Result<OwnedSide, String> {
    let file = File::open(input).map_err(|e| format!("open {input}: {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();

    let mut records: Vec<FrameRecord> = Vec::new();
    let mut blocks: Vec<ContainerBlock> = Vec::new();
    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read frame {}: {e}", records.len()))?
    {
        let k = block.frame_count() as usize;
        let per_frame_size = block.video_payload().len() / k.max(1);
        let is_kf = block.is_keyframe();
        // Resolve the effective per-GOP pixel format — the
        // GOP lead-in's byte when the file carries per-GOP formats, else
        // the header's global format (uniform files: every frame shares it).
        let gop_pf = match &block {
            ContainerBlock::Gop(g) => g.gop_pixel_format.unwrap_or(u8::from(header.pixel_format)),
        };
        for offset in 0..k {
            records.push(FrameRecord {
                index: records.len(),
                compressed_size: per_frame_size as u32,
                is_keyframe: offset == 0 && is_kf,
                gop_pixel_format: gop_pf,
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

    let mut snapshots_by_index: HashMap<usize, Snapshot> = HashMap::new();

    let mut frame_idx = 0usize;
    for block in blocks {
        let decoded_frames: Vec<zmbc_core::DecodedFrame> = match &block {
            ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let decompressed = decompress(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed as usize,
                )
                .map_err(|e| format!("decompress GOP at frame {frame_idx}: {e}"))?;
                // Honor the GOP's own dims + pixel format when
                // the file carries per-GOP variants (the header holds the
                // greedy max) — a single header-dims decoder cannot decode
                // smaller / differently-formatted GOPs.
                let gop_pf = g
                    .gop_pixel_format
                    .and_then(|raw| PixelFormat::try_from(raw).ok())
                    .unwrap_or(header.pixel_format);
                let mut decoder =
                    ZmbzDecoder::new_with_pixel_format(g.gop_width, g.gop_height, gop_pf);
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
        };
        for df in decoded_frames {
            if snapshot_set.contains(&frame_idx) {
                let png = render::render_snapshot(&df.pixels, df.width, df.height, SNAPSHOT_SCALE)
                    .map_err(|e| format!("render snapshot {frame_idx}: {e}"))?;

                snapshots_by_index.insert(
                    frame_idx,
                    Snapshot {
                        index: frame_idx,
                        compressed_size: records[frame_idx].compressed_size,
                        png_base64: png,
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
    );

    Ok(OwnedSide {
        fmt: OwnedFormatKind::Zmbc { header },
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

    let start = std::time::Instant::now();
    let mut frame_count = 0usize;
    for block in &blocks {
        match block {
            ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let decompressed = decompress(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed as usize,
                )
                .map_err(|e| format!("decompress GOP: {e}"))?;
                // Per-GOP decoder — the header holds the greedy
                // max dims/format; each GOP carries its own real values.
                let gop_pf = g
                    .gop_pixel_format
                    .and_then(|raw| PixelFormat::try_from(raw).ok())
                    .unwrap_or(header.pixel_format);
                let mut decoder =
                    ZmbzDecoder::new_with_pixel_format(g.gop_width, g.gop_height, gop_pf);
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

/// ZMBC uses a fixed 16x16 block grid regardless of bit depth.
const BLOCK_DIMS_ZMBC: (u16, u16) = (16, 16);

fn default_output_path(input: &str, json: bool) -> String {
    let stem = Path::new(input)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let ext = if json { "json" } else { "html" };
    format!("{stem}.report.{ext}")
}
