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
| `Home` / `End` | Jump to first / last frame |
| `1`–`4` | Playback speed 0.5× / 1× / 2× / 4× |
| `L` | Toggle loop |
| `F` / `F11` | Fullscreen |
| `Ctrl+↑` / `Ctrl+↓` | Volume ±10% |
| `M` | Mute / unmute |
| `F1` | Debug dashboard (per-GOP stats, CRC) |
| `O` | Codec-stats OSD overlay |
| `B` | A/B side-by-side (current vs previous frame) |
| `T` | Cycle Dark / Light theme |
| `P` | Save frame as PNG |

## Headless screenshot

```bash
ZMBC_PLAYER_SCREENSHOT=1 zmbc-player demo.zmbc out.png
```

Everything is read from the self-describing header — no `--bpp` or `--framerate` arguments.
