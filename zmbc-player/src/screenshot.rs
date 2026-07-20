//! `ZMBC_PLAYER_SCREENSHOT` backdoor — headless path that decodes a
//! single frame from a `.zmbc` and writes it as PNG, exiting before
//! the eframe/event-loop is initialized. Lets `cargo test` and CI
//! produce a representative PNG without a real display surface
//! (wayland / X11 / winit plugin).
//!
//! Two-stage shape:
//! 1. `try_backdoor(&args)` — env-var probe; if applicable, calls
//!    `decode_to_png`, returns a [`RunOutcome`] telling the caller
//!    whether to fall through to the regular `eframe::run_native`
//!    player path or to exit (backdoor already wrote the `.png`).
//! 2. `decode_to_png(input, output, frame_idx)` — the actual headless
//!    frame-decode-to-PNG. Headless: no eframe/egui context, no
//!    window. Errors return as plain `String` so `main()` can route
//!    them through `eprintln!` without rewrapping.

use std::fs::File;
use std::path::Path;

use zmbc_core::{decompress, GopStreamDecoder, SeekableZmbcReader, ZmbzDecoder};

use crate::ui::write_png_rgba;

/// Outcome of the [`try_backdoor`] dispatch.
///
/// Tells the caller whether to fall through to the regular
/// `eframe::run_native` player path or to exit because the headless
/// screenshot already produced a `.png`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunOutcome {
    /// Backdoor ran and the PNG was written — caller should exit.
    Handled,
    /// Env-var not set or empty — caller should fall through to the
    /// regular `PlayerApp` eframe path.
    NotApplicable,
}

/// Probe `ZMBC_PLAYER_SCREENSHOT`. If set (and non-empty), parse the
/// requested frame index from its value and decode that frame of the
/// `.zmbc` supplied as argv[1] to argv[2] as a `.png`. Otherwise
/// return `NotApplicable` so the caller can fall through to the
/// regular `PlayerApp` path.
///
/// Errors are plain `String`s and carry **only** decode / IO failures
/// (e.g. undecodable `.zmbc`, unwritable output path). The
/// missing-argv case is consumed internally: when `args.len() < 3`
/// this function prints a usage line to stderr and calls
/// `std::process::exit(2)` directly — so callers depending on the
/// exit code 2 (CI scripts, smoke tests) keep working unchanged.
pub(crate) fn try_backdoor(args: &[String]) -> Result<RunOutcome, String> {
    let mode = match std::env::var("ZMBC_PLAYER_SCREENSHOT") {
        Ok(m) if !m.is_empty() => m,
        _ => return Ok(RunOutcome::NotApplicable),
    };

    let frame_idx: u64 = mode.parse().unwrap_or(0);
    if args.len() < 3 {
        eprintln!("ZMBC_PLAYER_SCREENSHOT requires: zmbc-player <file.zmbc> <out.png>");
        std::process::exit(2);
    }
    decode_to_png(Path::new(&args[1]), Path::new(&args[2]), frame_idx)?;
    Ok(RunOutcome::Handled)
}

/// Decode frame `frame_idx` (0-indexed) of `input.zmbc` and dump its RGBA
/// as PNG to `output`. Headless path: no eframe, no egui context, no
/// window. Errors are formatted as plain `String` so the caller can
/// route them into `eframe::Error` or `eprintln!` without rewrapping.
///
/// Walks container blocks (Frame / Gop) with a cumulative frame counter
/// until the target frame is found, then decodes only the necessary
/// block. For legacy Frame blocks (pre-O.9b), every block MUST be
/// decoded to maintain correct delta-decoder state — even blocks
/// before the target. GOP blocks are self-contained and can skip
/// ahead.
pub(crate) fn decode_to_png(input: &Path, output: &Path, frame_idx: u64) -> Result<(), String> {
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
            let decoded = match block {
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
                _ => {
                    return Err(
                        "unknown ContainerBlock variant — file may be from a newer format version"
                            .to_string(),
                    );
                }
            };
            pixels = Some(decoded);
            break;
        }
        // Before the target block — advance decoder state for Frame
        // blocks (which are delta-encoded) so the target decodes
        // correctly. GOP blocks don't need state forwarding (they're
        // self-contained).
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
