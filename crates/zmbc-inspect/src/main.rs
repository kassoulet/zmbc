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
use stats::{summarize, summarize_gops, FrameRecord, GopRecord, GopSummary};
use zmbc_core::{
    decode::SUB_FILTER_FLAG, decompress, ContainerBlock, GopStreamDecoder, PixelFormat,
    SeekableZmbcReader, ZmbzDecoder,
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
        /// Print one compact line per GOP to stdout and write no report:
        /// frame range, per-GOP format, keyframe/delta bytes, stored vs
        /// uncompressed with the ratio, and whether the keyframe body is
        /// stored PNG-Sub filtered (`SUB`) or raw. Greppable and pipeable.
        #[arg(long, conflicts_with_all = ["json", "bench", "output"])]
        gops: bool,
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
            gops,
        } => {
            if *bench {
                bench_zmbc(input)
            } else if *gops {
                print_gops(input)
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
        "Wrote {output_path} (ZMBC, {} frames, {}x{} @ {}bpp, {:.2} fps, {} GOP(s) [{} SUB / {} raw], {} snapshot(s))",
        data.records.len(),
        data.summary.width,
        data.summary.height,
        data.summary.bpp,
        data.summary.fps,
        data.gops.len(),
        data.gop_summary.sub_filtered,
        data.gop_summary.raw,
        data.snapshots.len(),
    );
    Ok(())
}

/// `--gops`: one compact line per GOP on stdout — no report file, no
/// snapshots.
///
/// Same per-GOP data as the HTML section and the JSON report (including
/// whether each keyframe body is PNG-Sub filtered), in fixed columns so it
/// can be read at a glance or piped: `| grep SUB`, `| sort -k8 -n`. The scan
/// still decodes every GOP, because the keyframe's storage mode is the inner
/// flags byte of its decompressed stream.
fn print_gops(input: &str) -> Result<(), String> {
    let data = scan_zmbc(input, 0, "spaced")?;
    let gops = &data.gops;
    if gops.is_empty() {
        return Err("no GOPs found".to_string());
    }
    let FormatKind::Zmbc { header } = data.fmt();

    let frames_col: Vec<String> = gops
        .iter()
        .map(|g| {
            let last = g.first_frame + g.frame_count as usize;
            format!(
                "{}-{} ({})",
                g.first_frame,
                last.saturating_sub(1),
                g.frame_count
            )
        })
        .collect();
    let format_col: Vec<String> = gops
        .iter()
        .map(|g| {
            format!(
                "{} {}x{}",
                report::gop_pixel_format_name(g.pixel_format),
                g.width,
                g.height
            )
        })
        .collect();
    let keyframe_col: Vec<String> = gops
        .iter()
        .map(|g| format!("{} ({:.0}%)", g.keyframe_body, g.keyframe_share() * 100.0))
        .collect();
    let delta_col: Vec<String> = gops.iter().map(|g| g.delta_bytes().to_string()).collect();
    let stored_col: Vec<String> = gops.iter().map(|g| g.video_stored.to_string()).collect();
    let ratio_col: Vec<String> = gops.iter().map(|g| format!("{:.1}x", g.ratio())).collect();
    let body_col: Vec<&str> = gops
        .iter()
        .map(|g| if g.keyframe_sub_filter { "SUB" } else { "raw" })
        .collect();

    let width = |header: &str, col: &[String]| {
        col.iter()
            .map(String::len)
            .chain(std::iter::once(header.len()))
            .max()
            .unwrap_or(header.len())
    };
    let gop_w = gops.len().saturating_sub(1).to_string().len().max(3);
    let frames_w = width("frames", &frames_col);
    let format_w = width("format", &format_col);
    let keyframe_w = width("keyframe", &keyframe_col);
    let delta_w = width("delta", &delta_col);
    let stored_w = width("stored", &stored_col);
    let ratio_w = width("ratio", &ratio_col);

    println!("{input}");
    println!(
        "ZMBC {} {}x{} @ {}bpp, {:.2} fps, {} frames in {} GOP(s)",
        report::gop_pixel_format_name(u8::from(header.pixel_format)),
        header.width,
        header.height,
        header.pixel_format.bpp(),
        header.framerate.hz(),
        data.records.len(),
        gops.len(),
    );
    println!();
    println!(
        "{:>gop_w$}  {:<frames_w$}  {:<format_w$}  {:>keyframe_w$}  {:>delta_w$}  \
         {:>stored_w$}  {:>ratio_w$}  body",
        "GOP", "frames", "format", "keyframe", "delta", "stored", "ratio",
    );
    for i in 0..gops.len() {
        println!(
            "{:>gop_w$}  {:<frames_w$}  {:<format_w$}  {:>keyframe_w$}  {:>delta_w$}  \
             {:>stored_w$}  {:>ratio_w$}  {}",
            i,
            frames_col[i],
            format_col[i],
            keyframe_col[i],
            delta_col[i],
            stored_col[i],
            ratio_col[i],
            body_col[i],
        );
    }

    let s = &data.gop_summary;
    println!();
    println!(
        "{} GOP(s): {} SUB-filtered, {} raw — {} stored / {} uncompressed ({:.2}x), \
         keyframe bodies {} bytes ({:.1}% of GOP bytes)",
        s.count,
        s.sub_filtered,
        s.raw,
        s.stored_video,
        s.uncompressed_video,
        s.ratio(),
        s.keyframe_bytes,
        if s.uncompressed_video > 0 {
            s.keyframe_bytes as f64 / s.uncompressed_video as f64 * 100.0
        } else {
            0.0
        },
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
            &data.gops,
            &data.gop_summary,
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
    gops: Vec<GopRecord>,
    gop_summary: GopSummary,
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
    /// Per-GOP detail: keyframe storage (SUB-filtered or raw), sizes, ratio.
    gops: &'a [GopRecord],
    gop_summary: &'a GopSummary,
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
            gops: &side.gops,
            gop_summary: &side.gop_summary,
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
    let mut gops: Vec<GopRecord> = Vec::new();
    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read frame {}: {e}", records.len()))?
    {
        let k = block.frame_count() as usize;
        let per_frame_size = block.video_payload().len() / k.max(1);
        let is_kf = block.is_keyframe();
        // `ContainerBlock` has one variant today, but destructure it
        // explicitly so a future block type is a compile error here rather
        // than a silently missing GOP row.
        let ContainerBlock::Gop(g) = &block;
        // Resolve the effective per-GOP pixel format — the
        // GOP lead-in's byte when the file carries per-GOP formats, else
        // the header's global format (uniform files: every frame shares it).
        let gop_pf = g.gop_pixel_format.unwrap_or(u8::from(header.pixel_format));
        // Per-GOP detail straight from the lead-in. The keyframe's storage
        // mode (SUB-filtered vs raw) is not in the lead-in: it is the inner
        // flags byte at the head of the GOP's decompressed stream, filled in
        // by the decode pass below.
        gops.push(GopRecord {
            index: gops.len(),
            first_frame: records.len(),
            frame_count: g.frame_count,
            width: g.gop_width,
            height: g.gop_height,
            pixel_format: gop_pf,
            video_stored: g.video.gop_video_compressed,
            video_uncompressed: g.video.gop_video_uncompressed,
            keyframe_body: g.video.keyframe_decompressed,
            keyframe_flags: 0,
            keyframe_sub_filter: false,
            audio_stored: g.audio.gop_audio_compressed,
        });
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
    for (gop_idx, block) in blocks.into_iter().enumerate() {
        let decoded_frames: Vec<zmbc_core::DecodedFrame> = match &block {
            ContainerBlock::Gop(g) => {
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let decompressed = decompress(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed as usize,
                )
                .map_err(|e| format!("decompress GOP at frame {frame_idx}: {e}"))?;
                // The keyframe chunk's inner flags byte leads the stream:
                // bit 2 is SUB_FILTER_FLAG — the keyframe body's pixels were
                // stored PNG-Sub filtered (the encoder tried both and this
                // one compressed smaller). Clear bit = raw pixels.
                if let Some(&flags) = decompressed.first() {
                    gops[gop_idx].keyframe_flags = flags;
                    gops[gop_idx].keyframe_sub_filter = flags & SUB_FILTER_FLAG != 0;
                }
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
    let gop_summary = summarize_gops(&gops);

    Ok(OwnedSide {
        fmt: OwnedFormatKind::Zmbc { header },
        summary,
        records,
        gops,
        gop_summary,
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
