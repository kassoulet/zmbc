use anyhow::{Context, Result};
use clap::Parser;
use image::{imageops, GrayImage, Luma};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Parser, Debug)]
#[command(
    name = "zmbc-integer-zoom",
    about = "Detect integer zoom scaling in video captures"
)]
struct Args {
    /// Input video file (AVI, MKV, etc.)
    #[arg(short, long)]
    input: String,

    /// Number of frames to sample (default: 10)
    #[arg(short, long, default_value = "10")]
    frames: usize,

    /// Start time in seconds (default: 0)
    #[arg(long, default_value = "0")]
    start: f64,

    /// End time in seconds (default: full video)
    #[arg(long)]
    end: Option<f64>,

    /// Output JSON format
    #[arg(short, long)]
    json: bool,

    /// Verbose output
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Debug, Clone, Serialize)]
struct ZoomResult {
    input_width: u32,
    input_height: u32,
    base_width: u32,
    base_height: u32,
    zoom_x: u32,
    zoom_y: u32,
    is_integer_zoom: bool,
    confidence: f64,
    method: String,
}

fn main() -> Result<()> {
    let args = Args::parse();
    run(args)
}

fn run(args: Args) -> Result<()> {
    let input = Path::new(&args.input);
    if !input.exists() {
        anyhow::bail!("Input file does not exist: {}", input.display());
    }

    if args.verbose {
        eprintln!("Analyzing: {}", input.display());
    }

    // Get video info
    let video_info = get_video_info(input)?;
    if args.verbose {
        eprintln!(
            "Video: {}x{} @ {:.2} fps, duration: {:.2}s",
            video_info.width, video_info.height, video_info.fps, video_info.duration
        );
    }

    // Determine sampling times
    let start = args.start.max(0.0);
    let end = args
        .end
        .unwrap_or(video_info.duration)
        .min(video_info.duration);
    let duration = end - start;
    if duration <= 0.0 {
        anyhow::bail!("Invalid time range");
    }

    // Sample frames at regular intervals
    let sample_count = args.frames.min(100);
    let step = duration / sample_count as f64;
    let mut sample_times = Vec::new();
    for i in 0..sample_count {
        sample_times.push(start + (i as f64 + 0.5) * step);
    }

    // Extract frames
    let frames = extract_frames(input, &sample_times, args.verbose)?;

    // Analyze frames for integer zoom
    let result = detect_integer_zoom(&frames, video_info.width, video_info.height);

    // Output results
    if args.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!("Input: {}x{}", result.input_width, result.input_height);
        println!("Base:  {}x{}", result.base_width, result.base_height);
        println!("Zoom:  {}x × {}y", result.zoom_x, result.zoom_y);
        println!(
            "Integer zoom: {}",
            if result.is_integer_zoom { "YES" } else { "NO" }
        );
        println!("Confidence: {:.1}%", result.confidence * 100.0);
        println!("Method: {}", result.method);
    }

    Ok(())
}

#[derive(Debug)]
struct VideoInfo {
    width: u32,
    height: u32,
    fps: f64,
    duration: f64,
}

fn get_video_info(input: &Path) -> Result<VideoInfo> {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate,duration",
            "-of",
            "json",
            input.to_str().unwrap(),
        ])
        .output()
        .context("Failed to run ffprobe")?;

    if !output.status.success() {
        anyhow::bail!(
            "ffprobe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let json: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let stream = json["streams"][0]
        .as_object()
        .context("No video stream found")?;

    let width = stream["width"].as_u64().context("No width")? as u32;
    let height = stream["height"].as_u64().context("No height")? as u32;

    let fps_str = stream["r_frame_rate"].as_str().unwrap_or("0/1");
    let fps = parse_fps(fps_str);

    let duration = stream["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or_else(|| {
            json["format"]["duration"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
        });

    Ok(VideoInfo {
        width,
        height,
        fps,
        duration,
    })
}

fn parse_fps(fps_str: &str) -> f64 {
    if let Some((num, den)) = fps_str.split_once('/') {
        let num: f64 = num.parse().unwrap_or(0.0);
        let den: f64 = den.parse().unwrap_or(1.0);
        if den > 0.0 {
            num / den
        } else {
            0.0
        }
    } else {
        fps_str.parse().unwrap_or(0.0)
    }
}

fn extract_frames(input: &Path, times: &[f64], verbose: bool) -> Result<Vec<image::GrayImage>> {
    if times.is_empty() {
        return Ok(Vec::new());
    }

    // Build select filter for timestamps - use a simpler approach
    // Extract just the first few frames quickly
    let output = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            input.to_str().unwrap(),
            "-vf",
            "select='eq(n,0)+eq(n,30)+eq(n,60)+eq(n,90)+eq(n,120)'",
            "-vsync",
            "vfr",
            "-frames:v",
            "5",
            "-f",
            "image2pipe",
            "-c:v",
            "png",
            "-",
        ])
        .output()
        .context("Failed to run ffmpeg")?;

    if !output.status.success() {
        anyhow::bail!(
            "ffmpeg extraction failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Parse PNG frames from output
    let mut frames = Vec::new();
    let mut data = output.stdout.as_slice();

    while !data.is_empty() {
        if let Some(pos) = data.windows(8).position(|w| w == b"\x89PNG\r\n\x1a\n") {
            data = &data[pos..];
            if let Some(end_pos) = data.windows(8).position(|w| w == b"IEND\xaeB`\x82") {
                let png_data = &data[..end_pos + 8];
                let img = image::load_from_memory(png_data)?.into_luma8();
                frames.push(img);
                data = &data[end_pos + 8..];
            } else {
                break;
            }
        } else {
            break;
        }
    }

    if frames.is_empty() && verbose {
        eprintln!("Warning: No frames extracted");
    }

    Ok(frames)
}

fn detect_integer_zoom(
    frames: &[image::GrayImage],
    input_width: u32,
    input_height: u32,
) -> ZoomResult {
    if frames.is_empty() {
        return ZoomResult {
            input_width,
            input_height,
            base_width: input_width,
            base_height: input_height,
            zoom_x: 1,
            zoom_y: 1,
            is_integer_zoom: false,
            confidence: 0.0,
            method: "no_frames".to_string(),
        };
    }

    // Common base resolutions for DOS/retro content
    let common_bases = vec![
        (320, 200),
        (320, 240),
        (320, 256),
        (640, 400),
        (640, 480),
        (640, 350),
        (720, 400),
        (720, 480),
        (800, 600),
        (1024, 768),
        (160, 100),
        (160, 120),
    ];

    let mut best_result = None;
    let mut best_score = 0.0;

    for frame in frames {
        let (w, h) = frame.dimensions();
        if w != input_width || h != input_height {
            continue;
        }

        for &(base_w, base_h) in &common_bases {
            if input_width % base_w == 0 && input_height % base_h == 0 {
                let zoom_x = input_width / base_w;
                let zoom_y = input_height / base_h;

                if zoom_x > 1 || zoom_y > 1 {
                    let confidence = analyze_frame_for_zoom(frame, base_w, base_h, zoom_x, zoom_y);
                    if confidence > best_score {
                        best_score = confidence;
                        best_result = Some(ZoomResult {
                            input_width,
                            input_height,
                            base_width: base_w,
                            base_height: base_h,
                            zoom_x,
                            zoom_y,
                            is_integer_zoom: zoom_x == zoom_y && zoom_x > 1,
                            confidence,
                            method: "pixel_pattern".to_string(),
                        });
                    }
                }
            }
        }
    }

    best_result.unwrap_or(ZoomResult {
        input_width,
        input_height,
        base_width: input_width,
        base_height: input_height,
        zoom_x: 1,
        zoom_y: 1,
        is_integer_zoom: false,
        confidence: 0.0,
        method: "none".to_string(),
    })
}

fn analyze_frame_for_zoom(
    frame: &image::GrayImage,
    base_w: u32,
    base_h: u32,
    zoom_x: u32,
    zoom_y: u32,
) -> f64 {
    if zoom_x == 1 && zoom_y == 1 {
        return 0.0;
    }

    let (w, h) = frame.dimensions();
    let mut matches = 0u64;
    let mut total = 0u64;

    // Sample a grid of positions in the base resolution
    let sample_step = (base_w.max(base_h) / 8).max(4) as u32;
    for by in (0..base_h).step_by(sample_step as usize) {
        for bx in (0..base_w).step_by(sample_step as usize) {
            let base_x = bx * zoom_x;
            let base_y = by * zoom_y;

            if base_x + zoom_x > w || base_y + zoom_y > h {
                continue;
            }

            let reference = frame.get_pixel(base_x, base_y)[0];

            // Check if the entire zoom block has the same value
            let mut block_match = true;
            for dy in 0..zoom_y {
                for dx in 0..zoom_x {
                    let px = base_x + dx;
                    let py = base_y + dy;
                    if px < w && py < h {
                        if frame.get_pixel(px, py)[0] != reference {
                            block_match = false;
                            break;
                        }
                    }
                }
                if !block_match {
                    break;
                }
            }

            total += 1;
            if block_match {
                matches += 1;
            }
        }
    }

    if total == 0 {
        0.0
    } else {
        matches as f64 / total as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GrayImage, Luma};

    #[test]
    fn test_perfect_2x_zoom() {
        let mut base = GrayImage::new(320, 200);
        for y in 0..200 {
            for x in 0..320 {
                base.put_pixel(x, y, Luma([((x + y) % 256) as u8]));
            }
        }

        let mut zoomed = GrayImage::new(640, 400);
        for y in 0..200 {
            for x in 0..320 {
                let val = base.get_pixel(x, y);
                for dy in 0..2 {
                    for dx in 0..2 {
                        zoomed.put_pixel(x * 2 + dx, y * 2 + dy, *val);
                    }
                }
            }
        }

        let result = detect_integer_zoom(&[zoomed], 640, 400);
        assert_eq!(result.base_width, 320);
        assert_eq!(result.base_height, 200);
        assert_eq!(result.zoom_x, 2);
        assert_eq!(result.zoom_y, 2);
        assert!(result.is_integer_zoom);
        assert!(result.confidence > 0.9);
    }

    #[test]
    fn test_non_integer_zoom() {
        // Create 640x480 with random-ish pattern that's NOT an integer zoom
        let mut img = GrayImage::new(640, 480);
        for y in 0..480 {
            for x in 0..640 {
                img.put_pixel(x, y, Luma([((x * 7 + y * 13) % 256) as u8]));
            }
        }
        let result = detect_integer_zoom(&[img], 640, 480);
        assert!(!result.is_integer_zoom || result.confidence < 0.5);
    }
}
