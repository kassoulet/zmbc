#![allow(clippy::doc_lazy_continuation)]
use std::fs::File;
use std::path::Path;

use eframe::egui;
use zmbc_core::{decompress, GopStreamDecoder, SeekableZmbcReader, ZmbcReader, ZmbzDecoder};

mod app;
mod audio;
mod cache;
mod ui;

use crate::app::PlayerApp;
use crate::ui::write_png_rgba;

// ── Entry point ────────────────────────────────────────────────────────────

fn main() -> Result<(), eframe::Error> {
    let args: Vec<String> = std::env::args().collect();

    let mut verbose = false;
    let mut positional: Vec<String> = Vec::new();
    for arg in &args[1..] {
        match arg.as_str() {
            "-v" | "--verbose" => verbose = true,
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            _ => positional.push(arg.clone()),
        }
    }

    // ── Screenshot backdoor: decode a specific frame (0-indexed) from the
    // ── supplied .zmbc to <out.png> and exit. The env-var value is the
    // ── frame number; defaults to 0 (first frame) when the value is
    // ── non-numeric. Lets `cargo test` and CI produce a representative
    // ── PNG without a real display surface (wayland / X11 / winit plugin).
    if let Ok(mode) = std::env::var("ZMBC_PLAYER_SCREENSHOT") {
        if !mode.is_empty() {
            let frame_idx: u64 = mode.parse().unwrap_or(0);
            if args.len() < 3 {
                eprintln!("ZMBC_PLAYER_SCREENSHOT requires: zmbc-player <file.zmbc> <out.png>");
                std::process::exit(2);
            }
            if let Err(e) =
                write_frame_screenshot(Path::new(&args[1]), Path::new(&args[2]), frame_idx)
            {
                eprintln!("screenshot error: {e}");
                std::process::exit(1);
            }
            return Ok(());
        }
    }

    if positional.is_empty() {
        print_usage();
        std::process::exit(1);
    }
    let path = positional[0].clone();

    if verbose {
        eprintln!("[zmbc-player] verbose mode enabled");
    }

    // Probe the header up-front so we know bpp and framerate before
    // building the egui context. The reader verifies the per-frame
    // CRC-32C as it walks.
    let probe_header = match File::open(Path::new(&path)) {
        Ok(file) => match ZmbcReader::new(file) {
            Ok(reader) => reader.header().clone(),
            Err(e) => {
                eprintln!("invalid .zmbc file: {e}");
                std::process::exit(1);
            }
        },
        Err(e) => {
            eprintln!("cannot open '{path}': {e}");
            std::process::exit(1);
        }
    };
    let bpp = probe_header.pixel_format.bpp();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([960.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native(
        "zmbc-player — PixelPerfect Player",
        options,
        Box::new(
            move |cc| match PlayerApp::new(path.clone(), bpp, probe_header, verbose, cc) {
                Ok(app) => Ok(Box::new(app)),
                Err(e) => {
                    eprintln!("failed to initialise player: {e}");
                    Err(Box::new(std::io::Error::other(e)))
                }
            },
        ),
    )
}

fn print_usage() {
    eprintln!("Usage: zmbc-player [OPTIONS] <file.zmbc>");
    eprintln!();
    eprintln!("Options:");
    eprintln!("  -v, --verbose  print audio/playback diagnostics to stderr");
    eprintln!("  -h, --help     print this help message");
    eprintln!();
    eprintln!("  bpp is read from the .zmbc self-describing header (no CLI override).");
    eprintln!();
    eprintln!("Keyboard:");
    eprintln!("  Space        play / pause");
    eprintln!("  ← / →        step -1 / +1 frame");
    eprintln!("  PgUp / PgDn  step -10 / +10 frames");
    eprintln!("  Shift+← →    step ±10 frames (alias for PgUp / PgDn)");
    eprintln!("  Home / End   jump to first / last frame");
    eprintln!("  1 / 2 / 3 / 4  playback speed 0.5x / 1x / 2x / 4x");
    eprintln!("  L            toggle loop");
    eprintln!("  F / F11      toggle fullscreen");
    eprintln!("  F1           toggle debug dashboard");
    eprintln!("  O            toggle OSD codec-stats overlay (top-right of video)");
    eprintln!("  B            toggle A/B side-by-side (current vs previous frame)");
    eprintln!("  Ctrl+↑ / ↓  volume ±10% (0 to 100% in 11 presses)");
    eprintln!("  M            mute / unmute audio");
    eprintln!("  P            open the in-app \"Save frame as PNG\" panel");
    eprintln!("  T            toggle theme (Dark / Light)");
    eprintln!();
    eprintln!("Env:");
    eprintln!("  ZMBC_PLAYER_SCREENSHOT=N   decode frame N (0-indexed) of the .zmbc and");
    eprintln!("                              write <out.png>; exit before eframe.");
    eprintln!("                              e.g. ZMBC_PLAYER_SCREENSHOT=5 for the 6th frame.");
}

/// Decode frame `frame_idx` (0-indexed) of `input.zmbc` and dump its RGBA
/// as PNG to `output`. Headless path: no eframe, no egui context, no window.
/// Errors are formatted as plain `String` so the caller can route them
/// into `eframe::Error` or `eprintln!` without rewrapping.
///
/// Walks container blocks (Frame / Gop) with a cumulative frame counter
/// until the target frame is found, then decodes only the necessary block.
fn write_frame_screenshot(input: &Path, output: &Path, frame_idx: u64) -> Result<(), String> {
    let file = File::open(input).map_err(|e| format!("open {input:?}: {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("read {input:?}: {e}"))?;
    let header = reader.header().clone();

    // Walk container blocks until we reach the target frame.
    // For legacy Frame blocks (pre-O.9b), every block MUST be decoded
    // to maintain correct delta-decoder state — even blocks before the
    // target. GOP blocks are self-contained and can skip ahead.
    let mut cumulative: u64 = 0;
    let mut pixels: Option<Vec<u8>> = None;
    let mut out_w = header.width;
    let mut out_h = header.height;
    let mut decoder =
        ZmbzDecoder::new_with_pixel_format(header.width, header.height, header.pixel_format);

    while let Some(block) = reader.next_frame().map_err(|e| format!("walk: {e}"))? {
        let block_frames = block.frame_count() as u64;
        if frame_idx < cumulative + block_frames {
            let offset = (frame_idx - cumulative) as usize;
            let decoded =
                match block {
                    zmbc_core::ContainerBlock::Frame(f) => {
                        out_w = header.width;
                        out_h = header.height;
                        decoder
                            .decode(&f.video_payload, header.compression)
                            .map_err(|e| format!("decode frame {frame_idx}: {e}"))?
                            .pixels
                    }
                    zmbc_core::ContainerBlock::Gop(g) => {
                        out_w = g.gop_width;
                        out_h = g.gop_height;
                        decoder = ZmbzDecoder::new_with_pixel_format(
                            g.gop_width,
                            g.gop_height,
                            header.pixel_format,
                        );
                        let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                        let data = decompress(
                            &g.video.gop_video_payload,
                            header.compression,
                            g.video.gop_video_uncompressed as usize,
                        )
                        .map_err(|e| format!("decode GOP at frame {frame_idx}: {e}"))?;
                        let mut stream = GopStreamDecoder::new(
                            &mut decoder,
                            &data,
                            g.video.keyframe_decompressed,
                            n_minus_one,
                        );
                        let mut idx = 0usize;
                        loop {
                            match stream.try_next() {
                                Ok(Some(df)) => {
                                    if idx == offset {
                                        break df.pixels;
                                    }
                                    idx += 1;
                                }
                                Ok(None) => {
                                    return Err(format!(
                                    "GOP at frame {frame_idx}: offset {offset} out of range (K={})",
                                    g.frame_count
                                ));
                                }
                                Err(e) => {
                                    return Err(format!("decode GOP at frame {frame_idx}: {e}"));
                                }
                            }
                        }
                    }
                    _ => return Err(
                        "unknown ContainerBlock variant — file may be from a newer format version"
                            .to_string(),
                    ),
                };
            pixels = Some(decoded);
            break;
        }
        // Before the target block — advance decoder state for Frame
        // blocks (which are delta-encoded) so the target decodes correctly.
        // GOP blocks don't need state forwarding (they're self-contained).
        if let zmbc_core::ContainerBlock::Frame(f) = &block {
            decoder
                .decode(&f.video_payload, header.compression)
                .map_err(|e| format!("advance decoder: {e}"))?;
        }
        cumulative += block_frames;
    }

    let pixels = pixels.ok_or_else(|| format!("frame {frame_idx} not found in file"))?;
    write_png_rgba(output, out_w, out_h, &pixels)?;
    eprintln!(
        "wrote {}×{} RGBA screenshot of frame {frame_idx} to {}",
        out_w,
        out_h,
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests;
