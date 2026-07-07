mod avi;
mod render;
mod report;
mod stats;
mod zmbv;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use clap::Parser;

use avi::AviReader;
use report::Snapshot;
use stats::{evenly_spaced_frames, largest_delta_frames, summarize, FrameRecord, MotionStats};

const SNAPSHOT_SCALE: u32 = 4;

#[derive(Parser)]
#[command(
    name = "zmbv-inspect",
    about = "Inspect a ZMBV-encoded AVI capture and emit an HTML analysis report"
)]
struct Cli {
    /// Input .avi file with a ZMBV video stream.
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

    let file = File::open(&cli.input).map_err(|e| format!("open {}: {e}", cli.input))?;
    let (mut reader, info) = AviReader::open(BufReader::new(file))?;

    if !is_zmbv(&info.codec_fourcc) {
        return Err(format!(
            "not a ZMBV stream: video codec fourcc is {:?}",
            String::from_utf8_lossy(&info.codec_fourcc)
        ));
    }

    // Pass 1: cheap scan — collect every chunk's size + keyframe flag.
    let mut records = Vec::new();
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut idx = 0usize;
    while let Some(chunk) = reader.next_video_chunk()? {
        let is_keyframe = zmbv::Decoder::peek_is_keyframe(&chunk).map_err(|e| e.to_string())?;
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

    let snapshot_indices = match cli.select.as_str() {
        "spaced" => evenly_spaced_frames(&records, cli.frames),
        _ => largest_delta_frames(&records, cli.frames),
    };
    let snapshot_set: HashSet<usize> = snapshot_indices.iter().copied().collect();

    // Pass 2: full sequential decode — required for correct motion-reference
    // state, even for frames we don't need pixels from.
    let mut decoder = zmbv::Decoder::new(info.width, info.height);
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
                &frame.blocks,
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

    let summary = summarize(
        &records,
        info.width,
        info.height,
        decoder.bpp(),
        decoder.block_size(),
        info.fps,
        motion,
    );
    let html = report::render_html(&cli.input, &summary, &records, &snapshots);

    std::fs::write(&output, html).map_err(|e| format!("write {output}: {e}"))?;
    eprintln!(
        "Wrote {output} ({} frames, {}x{} @ {}bpp, {:.2} fps, {} snapshot(s))",
        records.len(),
        info.width,
        info.height,
        decoder.bpp(),
        info.fps,
        snapshots.len()
    );
    Ok(())
}

fn is_zmbv(fourcc: &[u8; 4]) -> bool {
    let upper: Vec<u8> = fourcc.iter().map(|b| b.to_ascii_uppercase()).collect();
    upper.as_slice() == b"ZMBV"
}

fn default_output_path(input: &str) -> String {
    let stem = Path::new(input)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    format!("{stem}.report.html")
}
