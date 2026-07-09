mod render;
mod report;
mod stats;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::Path;

use clap::Parser;
use zmbv_core::*;

use report::Snapshot;
use stats::{evenly_spaced_frames, largest_delta_frames, summarize, FrameRecord};

const SNAPSHOT_SCALE: u32 = 4;

#[derive(Parser)]
#[command(
    name = "zmbc-inspect",
    about = "Inspect a .zmbc container file and emit an HTML analysis report"
)]
struct Cli {
    /// Input .zmbc file.
    input: String,

    /// Output HTML report path. Defaults to `<input-stem>.report.html`.
    #[arg(short, long)]
    output: Option<String>,

    /// Number of snapshots to render.
    #[arg(short = 'n', long, default_value_t = 5)]
    frames: usize,

    /// Frame selection mode: "largest" (by compressed size) or "spaced" (evenly spaced).
    #[arg(long, default_value = "largest")]
    select: String,
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(&cli) {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

fn run(cli: &Cli) -> Result<(), String> {
    let output = cli
        .output
        .clone()
        .unwrap_or_else(|| default_output_path(&cli.input));

    // Pass 1: cheap scan — read header and collect frame sizes/keyframe flags.
    let file = File::open(&cli.input).map_err(|e| format!("open {}: {e}", cli.input))?;
    let mut reader = ZmbcReader::new(file).map_err(|e| format!("invalid .zmbc: {e}"))?;
    let header = reader.header().clone();

    let mut records: Vec<FrameRecord> = Vec::new();
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    while let Some(block) = reader
        .next_frame()
        .map_err(|e| format!("read frame {}: {e}", records.len()))?
    {
        records.push(FrameRecord {
            index: records.len(),
            compressed_size: block.video_payload.len() as u32,
            is_keyframe: block.is_keyframe(),
        });
        chunks.push(block.video_payload);
    }

    if records.is_empty() {
        return Err("no video frames found".to_string());
    }

    let snapshot_indices = match cli.select.as_str() {
        "spaced" => evenly_spaced_frames(&records, cli.frames),
        _ => largest_delta_frames(&records, cli.frames),
    };
    let snapshot_set: HashSet<usize> = snapshot_indices.iter().copied().collect();

    // Pass 2: decode stored chunks for snapshots.
    let mut decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);
    let mut snapshots_by_index: HashMap<usize, Snapshot> = HashMap::new();

    for (i, chunk) in chunks.iter().enumerate() {
        let decoded = decoder
            .decode(chunk, header.compression)
            .map_err(|e| format!("decode frame {i}: {e}"))?;

        if snapshot_set.contains(&i) {
            let png = render::render_snapshot(
                &decoded.pixels,
                header.width,
                header.height,
                SNAPSHOT_SCALE,
            )
            .map_err(|e| format!("render snapshot {i}: {e}"))?;

            snapshots_by_index.insert(
                i,
                Snapshot {
                    index: i,
                    compressed_size: records[i].compressed_size,
                    png_base64: png,
                },
            );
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
        header.pixel_format.bpp(),
        block_dims_for_bpp(header.pixel_format.bpp()),
        header.framerate.hz(),
    );
    let html = report::render_html(&cli.input, &summary, &records, &snapshots, &header);

    std::fs::write(&output, html).map_err(|e| format!("write {output}: {e}"))?;
    eprintln!(
        "Wrote {output} ({} frames, {}x{} @ {}bpp, {:.2} fps, {} snapshot(s))",
        records.len(),
        header.width,
        header.height,
        header.pixel_format.bpp(),
        header.framerate.hz(),
        snapshots.len()
    );
    Ok(())
}

fn default_output_path(input: &str) -> String {
    let stem = Path::new(input)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    format!("{stem}.report.html")
}
