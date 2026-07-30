#![allow(clippy::doc_lazy_continuation)]
mod app;
mod audio;
mod cache;
mod crt;
mod screenshot;
mod smoke;
mod ui;

use std::fs::File;
use std::path::Path;

use eframe::egui;
use zmbc_core::ZmbcReader;

use crate::app::PlayerApp;
use crate::screenshot::{try_backdoor, RunOutcome};
use crate::smoke::{try_headless_smoke, SmokeOutcome};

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

    // ── Screenshot backdoor: see `screenshot::try_backdoor` for the
    // ── headless frame-decode-to-PNG path. If the backdoor handled
    // ── the request, exit before eframe takes over; if the env-var
    // ── isn't set, fall through to the regular player path.
    // ── Note: `Err(_)` here is decode-only — the missing-argv case
    // ── exits 2 inside `try_backdoor` before returning, so the `Err`
    // ── arm below never sees that path.
    match try_backdoor(&args) {
        Ok(RunOutcome::Handled) => return Ok(()),
        Ok(RunOutcome::NotApplicable) => {}
        Err(e) => {
            eprintln!("screenshot error: {e}");
            std::process::exit(1);
        }
    }

    // ── Headless smoke-test backdoor: see `smoke::try_headless_smoke`
    // ── for the no-window decode-N-frames path. Activated by
    // ── `ZMBC_PLAYER_HEADLESS_FRAMES`. Exits before eframe.
    match try_headless_smoke(&args) {
        Ok(SmokeOutcome::Handled) => return Ok(()),
        Ok(SmokeOutcome::NotApplicable) => {}
        Err(e) => {
            eprintln!("headless smoke error: {e}");
            std::process::exit(1);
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
    eprintln!("  C            cycle CRT platform (off / msdos / amiga / c64)");
    eprintln!("  X            cycle CRT details level (low / medium / high)");
    eprintln!("  Z            cycle CRT destruction level (low / medium / high)");
    eprintln!("  V            toggle CRT intensity settings panel (per-effect sliders)");
    eprintln!();
    eprintln!("Env:");
    eprintln!("  ZMBC_PLAYER_SCREENSHOT=N   decode frame N (0-indexed) of the .zmbc and");
    eprintln!("                              write <out.png>; exit before eframe.");
    eprintln!("                              e.g. ZMBC_PLAYER_SCREENSHOT=5 for the 6th frame.");
    eprintln!();
    eprintln!("  ZMBC_PLAYER_HEADLESS_FRAMES=N");
    eprintln!("                              decode up to N frames without a window");
    eprintln!("                              (N=0 decodes all frames).");
}

#[cfg(test)]
mod tests;
