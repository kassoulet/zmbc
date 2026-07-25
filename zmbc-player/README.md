# zmbc-player

Desktop `.zmbc` player built with `egui`/`eframe`. Nearest-neighbor rendering, keyboard-driven.

## Usage

```bash
zmbc-player demo.zmbc
```

## Controls

| Key | Action |
|---|---|
| `Space` | Play / pause |
| `←` / `→` | Step ±1 frame |
| `PgUp` / `PgDn` | Step ±10 frames |
| `Shift+←` / `Shift+→` | Step ±10 frames (alias for PgUp / PgDn) |
| `Home` / `End` | Jump to first / last frame |
| `1`–`4` | Playback speed 0.5× / 1× / 2× / 4× |
| `L` | Toggle loop |
| `F` / `F11` | Fullscreen |
| `Ctrl+↑` / `Ctrl+↓` | Volume ±10% |
| `M` | Mute / unmute |
| `F1` | Debug dashboard (per-GOP stats, CRC, CRT info) |
| `Ctrl+D` | Stats-for-nerds overlay (CRT GPU overhead sparkline) |
| `O` | Codec-stats OSD overlay |
| `B` | A/B side-by-side (current vs previous frame) |
| `T` | Cycle Dark / Light theme |
| `P` | Save frame as PNG |
| `C` | Cycle CRT platform (off → msdos → amiga → c64) |
| `X` | Cycle CRT details level (low → medium → high) |
| `Z` | Cycle CRT destruction level (low → medium → high) |
| `V` | Toggle CRT intensity settings panel (per-effect sliders) |

## CRT Shader Post-Processing

The player includes a real-time GLSL CRT shader pipeline with three platform presets:

| Platform | Details | Description |
|---|---|---|
| **MS-DOS** | Low / Med / High | VGA monitor — 640×480 scanlines, medium bloom, analog noise |
| **Amiga** | Low / Med / High | RGB monitor — soft scanlines, slight chroma aberration, composite artifacts |
| **C64** | Low / Med / High | RF modulator — heavy noise, colour drift, strong distortion, flicker |

Each preset has 10 composable effects (scanlines, bloom, noise, flicker, vignette,
chromatic aberration, phosphor mask, warp, colour drift, composite artifacts).
Press **`V`** to open the per-effect intensity sliders panel.

CRT GPU overhead is estimated at 5–15% depending on details level and shown
as a sparkline in the stats-for-nerds overlay (`Ctrl+D`).

## Headless screenshot

```bash
ZMBC_PLAYER_SCREENSHOT=1 zmbc-player demo.zmbc out.png
```

Everything is read from the self-describing header — no `--bpp` or `--framerate` arguments.
