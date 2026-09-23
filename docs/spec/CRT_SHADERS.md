# Desktop Player CRT Shaders — Design Specification

**Status:** Shipped  `ec0a0ac` (settings panel + tooltips + lazy-init fix)  
**Date:** 2026-07-25 (draft) → 2026-07-25 (shipped)  
**Target:** `zmbc-player/` (egui/eframe 0.35 desktop player)  
**Commits:** `1ab8ad7` (base implementation), `ec0a0ac` (settings panel + tooltips + lazy-init fix)

---

## 1. Motivation

The desktop player (`zmbc-player/`) renders pixel-perfect nearest-neighbor with no post-processing. For demoscene captures that were originally displayed on retro CRT monitors, adding CRT emulation gives an authentic viewing experience — the captures look the way they did when first released.

Unlike the web player's original fixed CRT presets (since replaced — see §11), the desktop player needs a system organized around **the target platform** — the specific retro machine the content was created for — with two independent quality axes:

- **Details** — how much of the CRT's fine structure is emulated (scanline precision, phosphor mask detail, convergence accuracy)
- **Destruction** — how much wear, age, and signal degradation to simulate (bloom, noise, flicker, burn-in, ghosting, geometry distortion)

---

## 2. Platform Presets

Each platform preset bundles a specific CRT monitor profile: resolution scaling, scanline style, phosphor/mask type, input signal characteristics, and typical deterioration patterns.

### 2.1 MS-DOS (PC VGA Monitor)

**Monitor model:** IBM 8513 / Sony CPD-1304 (31 kHz VGA)

| Property | Value |
|---|---|
| Sync frequency | 31.5 kHz horizontal, 60–70 Hz vertical |
| Dot pitch | 0.28–0.31 mm (fine) |
| Mask type | Dot triad shadow mask |
| Input signal | RGBHV (analog, separate sync) |
| Native demo res | 320×200 → 640×400 (doublescanned), 320×240 |

**Visual character:**  
- Thin, tight scanlines — barely visible on 640×480, more pronounced on 320×200 (doublescanned to 400 lines)
- Sharp pixels with minimal color bleed (RGBHV avoids composite artifacts)
- Faint, regular shadow mask dot pattern visible on close inspection
- Slight corner focus loss at higher resolutions

**Typical deterioration:**  
- Burn-in from static UI elements (DOS prompts, toolbars)
- High-voltage sag causing slight brightness drop in bright scenes (bloom)
- Subtle horizontal jitter on ageing PLL sync circuits

### 2.2 Amiga (Commodore 1084S / Philips CM8833)

**Monitor model:** Commodore 1084S-D1 / Philips CM8833-II (15 kHz RGB)

| Property | Value |
|---|---|
| Sync frequency | 15.6 kHz horizontal, 50–60 Hz vertical |
| Dot pitch | ~0.4 mm (medium-fine) |
| Mask type | Slot mask (rectangular RGB slots) |
| Input signal | RGB TTL (digital) / analog RGB + composite sync |
| Native demo res | 320×256 (PAL), 320×200 (NTSC), 640×512 interlaced |

**Visual character:**  
- Clean, sharp-edged scanlines — the "gold standard" CRT look
- Warm color rendition with excellent color purity in RGB mode
- Slight chroma artifacts when using composite/s-video output
- Characteristic 50 Hz PAL flicker on large bright areas

**Typical deterioration:**  
- Capacitor ageing → colour drift, especially in the green channel
- Vertical linearity issues → scrolling objects stretch/squeeze
- Power supply ripple → subtle horizontal bars ("hum bars")
- Flyback transformer whine audible on older units

### 2.3 Commodore 64 (C64 with 1702 Monitor)

**Monitor model:** Commodore 1702 (JVC-built, 15 kHz composite)

| Property | Value |
|---|---|
| Sync frequency | 15.6 kHz horizontal, ~60 Hz vertical (NTSC) |
| Dot pitch | ~0.6–0.7 mm (coarse) |
| Mask type | Slot mask (wide pitch, visible grain) |
| Input signal | Composite video / S-Video (Luma+Chroma) |
| Native demo res | 320×200, 40-column text (160×200 multicolour) |

**Visual character:**  
- Soft, blurry picture — composite video blends adjacent pixels
- Pronounced, thick scanlines with a warm "bloom"
- Chroma artifacts: rainbowing, dot crawl on high-contrast edges
- Characteristic "jail bars" (vertical interference from colour subcarrier)
- Dither patterns from the C64's limited palette effectively blend into smooth gradients

**Typical deterioration:**  
- Colour drift in chroma decoder (aged capacitors in the 1702's JVC chassis)
- Composite notch filter mismatch → ringing around sharp luma transitions
- RF interference from switch-mode power supplies (common in later 1702 revisions)
- Geometry compression at the top of the screen (vertical non-linearity)

---

## 3. The Details / Destruction Axes

### 3.1 Details Level

Controls the **fidelity and fineness** of CRT emulation. Higher values render more of the CRT's microscopic structure but cost more GPU instructions.

| Level | Factor | Shader layers active | GPU cost estimate |
|---|---|---|---|
| Low | 0.3 | 4 (scanlines + noise + flicker + vignette) | ~5% overhead |
| Medium | 0.6 | 7 (+ chromatic aberration + bloom + phosphor mask) | ~10% overhead |
| High | 1.0 | 10 (all layers: full mask + composite artifacts + warp + color drift) | ~15% overhead |

**Per-platform mapping:**

| Platform | Low | Medium | High |
|---|---|---|---|
| MS-DOS | 1-pixel dark scanline every other row | Shadow mask dot triad at 3px pitch | Full dot triad with phosphor decay per subpixel, sub-pixel convergence |
| Amiga | 1-pixel dark scanline, slightly softer | Slot mask at 4px pitch (rectangular RGB) | Slot mask + aperture grille hybrid, phosphor glow trails |
| C64 | 2-pixel thick scanlines (blurry) | Composite chroma decoding artifacts added, dot crawl | Full composite signal chain emulation (luma/chroma separation, notch filter) |

### 3.2 Destruction Level

Controls **age-related degradation and signal imperfections**. Higher values make the picture look more "lived-in."

| Level | Factor | Effects |
|---|---|---|
| Low | 0.2 | Subtle noise, mild vignette, slight flicker |
| Medium | 0.5 | Colour drift, moderate noise, flicker, geometry warp |
| High | 1.0 | Heavy noise, strong geometry distortion, severe color drift, strong vignette, chromatic aberration |

**Destruction effect catalog** (each with intensity keyed to destruction level × per-effect slider):

| Effect | Description | Min slider | Max slider |
|---|---|---|---|
| `vignette` | Darken corners (CRT shadow mask curvature) | 0.0 | 1.0 |
| `noise` | White/gaussian noise overlay | 0.0 | 1.0 |
| `flicker` | 50/60 Hz brightness oscillation | 0.0 | 1.0 |
| `bloom` | Bright pixel spread into neighbours | 0.0 | 1.0 |
| `color_drift` | Per-channel gain offset (R/G/B) | 0.0 | 1.0 |
| `geometry` | Barrel/pincushion distortion | 0.0 | 1.0 |
| `chromatic_aberration` | Per-channel UV offset | 0.0 | 1.0 |
| `ghosting` | Frame-to-frame afterimage (phosphor persistence trail) | 0.0 | 1.0 |
| `burn_in` | Permanent max-brightness accumulation from static elements | 0.0 | 1.0 |

---

## 4. User Interface

### 4.1 Keyboard shortcuts

| Key | Action |
|---|---|
| `C` | Cycle CRT platform preset: `off → msdos → amiga → c64 → off` |
| `X` | Cycle details level: `low → medium → high` (only when CRT is active) |
| `Z` | Cycle destruction level: `low → medium → high` (only when CRT is active) |
| `V` | Toggle CRT effect settings panel (GUI with platform buttons, sliders, toggles) |
| `F1` | Debug dashboard (includes CRT status: platform, details, destruction, renderer state, layers, GPU overhead) |
| `Ctrl+D` | Stats-for-nerds overlay (includes amber CRT GPU overhead sparkline) |

### 4.2 OSD display

Appended to the existing OSD overlay (`render_osd` in `ui.rs`) when CRT is active:

```
CRT: msdos  details=high  destruction=low
```

### 4.3 Effect settings panel (`V` key)

Press **`V`** to open a floating modal panel (380px wide, centred, non-resizable) with six visual sections:

**① Master On/Off toggle** — Two `selectable_label` buttons side-by-side:

| Button | State | Tooltip |
|---|---|---|
| ⚫ Off | Gray when off | "Disable all CRT effects… nearest-neighbour pixel rendering, no post-processing" |
| 🟢 On | Green when active | "Enable CRT shader post-processing… scanlines, bloom, noise, and other CRT emulation effects" |

Clicking On sets platform to MsDos. Clicking Off sets platform to Off.

**② Platform quick-select** — Radio-style buttons with ○/● indicators:

| Button | Selected color | Tooltip |
|---|---|---|
| ○ msdos | Blue (#6EBEF0) | "IBM PC VGA monitor (640×480). 31 kHz horizontal scan. 0.28 mm dot triad shadow mask. Thin scanlines, sharp RGBHV signal." |
| ○ amiga | Blue (#6EBEF0) | "Commodore 1084S RGB monitor (320×256/640×512). 15 kHz scan. 0.4 mm slot mask. Clean lines, PAL 50 Hz, slight composite artefacts on S-Video." |
| ○ c64 | Blue (#6EBEF0) | "Commodore 1702 composite monitor (320×200). 15 kHz scan. 0.6 mm coarse slot mask. Thick soft scanlines, strong chroma artifacts, RF noise." |

When CRT is off, all platform buttons dim to gray.

**③ Details & Wear level selectors** — Two rows of `selectable_label` buttons:

| Row | Selected color | Button tooltips |
|---|---|---|
| **Details:** (green) | #78C878 | Low: "Broad scanlines only — 4 active shader layers. Minimal GPU impact (~5% overhead)…" |
| | | Medium: "Adds visible phosphor mask pattern, bloom, and chromatic aberration — 7 active layers…" |
| | | High: "Full per-subpixel shadow mask, phosphor glow, composite artifacts, and all 10 shader layers…" |
| **Wear:** (amber) | #DCA050 | Low: "Subtle noise and vignette only — 2 degradation effects…" |
| | | Medium: "Adds colour drift, moderate noise, flicker, and geometry warp — 5 effects…" |
| | | High: "Full degradation: screen burn-in, severe geometry distortion, heavy noise, ghosting… all 9 wear effects…" |

**④ Platform info card** — Shown below the selectors when CRT is active. Displays monitor specs for the current platform:

| Platform | Info card text |
|---|---|
| MsDos | `VGA 640×480 · 31 kHz · 0.28 mm dot triad` |
| Amiga | `1084S · 15 kHz · 0.4 mm slot mask · PAL` |
| C64 | `1702 · 15 kHz · 0.6 mm slot · composite` |

Hover tooltip on the info card gives additional hardware context.

**⑤ Grouped per-effect intensity sliders** — 12 effects in 3 visual categories, each with a toggle button (○/●) and a 0.0–1.0 slider:

```
🖥 DISPLAY  — "Core display-structure effects… scanline pattern, phosphor glow, RGB shadow/slot mask"
  ○/● Scanline     ████████████░░░ 100%
  ○/● Bloom        ███████████████ 100%
  ○/● Phosphor     ████████████░░░ 100%

📡 SIGNAL  — "Signal-path effects… analogue noise, refresh flicker, chroma separation errors, composite artifacts"
  ○/● Noise        ████████████░░░ 100%
  ○/● Flicker      ████████████░░░ 100%
  ○/● Chromatic    ███████████████ 100%
  ○/● Artifacts    ████████████░░░ 100%

🔧 DEGRADATION  — "Age-and-wear effects… phosphor burn, geometry drift, capacitor ageing, electron gun misalignment"
  ○/● Vignette     ████████████░░░ 100%
  ○/● Warp         ███████████████ 100%
  ○/● Color Drift  ████████████░░░ 100%
  ○/● Ghosting     ████████████░░░ 100%
  ○/● Burn-in      ████████████░░░ 100%
```

Each toggle toggles the slider between 0.0 (○, gray) and 1.0 (●, green). Sliders show the percentage in the label. Every effect has a hover tooltip explaining what it simulates.

**⑥ Action buttons** — Bottom row:

| Button | Action |
|---|---|
| ↺ Reset all | Restores all 12 intensity sliders to 1.0 |
| ⏻ Toggle Off | Sets platform to Off and closes effect rendering |
| — | Keyboard hint: `V = toggle panel · C/X/Z = cycle presets` |

**State sync:** When any control changes, the panel immediately locks the `Arc<Mutex<>>` and syncs the platform, details, destruction, and intensities to the GPU renderer.

### 4.4 Debug dashboard (F1)

The debug dashboard (`render_debug` in `ui.rs`) includes a CRT info section when active:

```
── CRT Shader ──
🟢 ACTIVE        or  ⚫ off (C)
Platform:         msdos
Details:          high  (100%)
Destruction:      low  (20%)
Renderer:         initialised  (or "lazy (first C key)" before first GL pass)
Layers:           + full mask + composite-artifacts (all 10 layers)
GPU overhead:     ~15% of 16.7 ms budget  (decode 1.2 ms)
C=cycle platform  X=details  Z=destruction
```

### 4.5 Stats-for-nerds overlay (`Ctrl+D`)

The stats-for-nerds overlay includes an amber **CRT GPU** sparkline showing the estimated GPU overhead. The sparkline uses a 20% max ceiling to give the 0–15% data range good vertical resolution:

| CRT state | Sparkline color | Overhead estimate |
|---|---|---|
| Off | Gray (#505050) | 0% |
| Low details | Amber (#F0A03C) | ~5% |
| Medium details | Amber (#F0A03C) | ~10% |
| High details | Amber (#F0A03C) | ~15% |

The sparkline window matches `TIMING_WINDOW` (120 samples). Data is recorded after every `advance()`, `retreat()`, `seek_to()`, and `loop_wrap()` via `record_crt_overhead()`.

---

## 5. Shader Architecture

### 5.1 Layered shader design

Each platform preset is built from composable layers rather than monolithic shaders:

```glsl
Fragment shader execution order:
  1. Nearest-neighbour texture sample (video)
  2. Geometry warp (barrel/pincushion UV warp)         ← gated by slider
  3. Chromatic aberration offset (per-RGB channel)     ← gated by details ≥ medium + slider
  4. Bloom (bright pixel spread)                       ← gated by details ≥ medium + slider
  5. Composite artifacts (dot crawl, C64 only)         ← gated by platform=C64 + slider
  6. Colour drift (per-channel gain)                   ← gated by slider
  7. Scanline pattern (thickness, spacing per platform)← gated by slider
  8. Phosphor mask (dot triad / slot / aperture)       ← gated by details ≥ medium + slider
  9. Gaussian noise overlay                            ← gated by slider
  10. Flicker (50/60 Hz oscillation)                   ← gated by slider
  11. Vignette (corner darkening)                      ← gated by slider
```

Each layer after step 1 is **gated by per-effect intensity sliders (`u_*_strength`)** and optionally by `DETAILS_MEDIUM || DETAILS_HIGH` preprocessor defines. The major structural differences (platform-specific mask types) are resolved at compile time via `#define` constants.

### 5.2 Compile-time shader variants

Rather than 9 separate fragment shader sources, a single `CRT_FRAGMENT` string is parameterised by prepending a `#define` header before compilation. The Rust code compiles 9 programs at init (3 platforms × 3 details levels) and caches them in a `HashMap<ShaderKey, glow::Program>`.

```c
// Header prepended before the shared fragment body (built by build_fragment_source)
#version 330 core
#define PLATFORM_MSDOS  1   // set by Rust: 0|1
#define PLATFORM_AMIGA  0
#define PLATFORM_C64    0
#define DETAILS_LOW     0   // 0|1 (mutually exclusive)
#define DETAILS_MEDIUM  1
#define DETAILS_HIGH    0
```

The active program is selected at paint time via the current `(platform, details)` key. Destruction effects and per-effect sliders are uniforms — they share the same program and just adjust `u_destruction` / `u_*_strength`.

### 5.3 Platform parameters (compile-time constants)

| Parameter | MS-DOS | Amiga | C64 |
|---|---|---|---|
| `scanline_thickness` | 0.6 | 0.8 | 1.5 |
| `scanline_softness` | 0.3 | 0.5 | 1.0 |
| `dot_pitch` | 3.0 | 4.0 | 5.0 |
| `mask_type` | Dot triad | Slot mask | Slot mask (coarse) |
| `composite_blend` | 0.0 | 0.0 | 0.8 + 0.2 × u_details |
| `flicker_hz` | 60.0 | 50.0 | 60.0 |

### 5.4 Uniforms set per frame

```glsl
uniform sampler2D u_texture;        // video frame (texture unit 0)
uniform vec2 u_resolution;          // viewport size in pixels
uniform float u_time;               // seconds since renderer init (for noise, flicker animation)
uniform float u_details;            // 0.0–1.0 (details.factor())
uniform float u_destruction;        // 0.0–1.0 (destruction.factor())

// Per-effect intensity multipliers from CrtIntensities (set via settings panel)
uniform float u_scanline_strength;
uniform float u_bloom_strength;
uniform float u_noise_strength;
uniform float u_flicker_strength;
uniform float u_vignette_strength;
uniform float u_chromatic_strength;
uniform float u_phosphor_strength;
uniform float u_warp_strength;
uniform float u_color_drift;
uniform float u_artifact_strength;
```

### 5.5 Multi-pass rendering (shipped)

The frame accumulator for ghosting and burn-in uses two ping-pong FBOs per effect (ghost + burn) and a persistent `temp_tex` for intermediate CRT output. Each effect has its own pair of read/write textures swapped every frame to avoid allocating new textures per frame.

**Ghosting:** `out = mix(accum, current, ghost_factor)` where `ghost_factor = 1.0 - slider × 0.3` — at max slider, 70% current + 30% ghost.
**Burn-in:** `out = max(accum, current)` — permanent once set, never decreases within a session.
**Composite:** `out = mix(current, burn_accum, burn_strength)` — blends the burn-in accumulator over the ghost accumulator for the final output.

When both ghosting and burn-in sliders are 0, the entire multi-pass pipeline is skipped and a single CRT pass renders directly to the framebuffer — zero overhead when disabled.

---

## 6. Implementation

### 6.1 New file: `zmbc-player/src/crt.rs`

Defines:

- `CrtPlatform` enum (`Off`, `MsDos`, `Amiga`, `C64`) with `cycle()` and `label()` methods
- `CrtDetails` enum (`Low`, `Medium`, `High`) with `cycle()`, `label()`, `factor()` methods
- `CrtDestruction` enum (`Low`, `Medium`, `High`) with `cycle()`, `label()`, `factor()` methods
- `CrtIntensities` struct (12 `f32` fields: scanline, bloom, noise, flicker, vignette, chromatic, phosphor, warp, color_drift, artifacts_composite, ghosting, burn_in) with `Default` (all 1.0, ghosting/burn_in default 0.0)
- `CrtRenderer` struct — holds `HashMap<ShaderKey, glow::Program>`, VAO/VBO, current state
- `CrtRenderer::new(gl)` — compiles all 9 shader variants + sets up fullscreen quad geometry
- `CrtRenderer::paint(gl, rect, native_tex)` — GL state save/restore, sets viewport, binds texture, sets all uniforms, draws 6-vertex fullscreen quad
- `build_crt_callback(clip_rect, crt_arc, texture_id)` → `Option<egui::PaintCallback>` — wraps the renderer in egui's callback system with lazy init

### 6.2 Integration with `PlayerApp`

```rust
pub(crate) struct PlayerApp {
    // ... existing fields ...

    /// CRT renderer (lazily created on first GL callback).
    /// Tuple: (requested_platform, Option<renderer>).
    /// The tuple ensures the keyboard handler can always sync
    /// the requested platform, even before lazy init.
    pub(crate) crt: Arc<Mutex<(CrtPlatform, Option<CrtRenderer>)>>,
    pub(crate) crt_platform: CrtPlatform,
    pub(crate) crt_details: CrtDetails,
    pub(crate) crt_destruction: CrtDestruction,
    /// Per-effect intensity fine-tuning (10 sliders, 0.0–1.0).
    pub(crate) crt_intensities: CrtIntensities,
    /// V-key toggle for the settings panel.
    pub(crate) crt_settings_open: bool,
}
```

**Key design choices:**

- **Tuple-based lazy init** (`(CrtPlatform, Option<CrtRenderer>)` instead of `Option<CrtRenderer>`): The keyboard handler always writes `guard.0 = self.crt_platform` even when the renderer doesn't exist yet. When the `PaintCallback` fires for the first time, lazy init reads `guard.0` and creates the renderer with the correct platform — meaning `C` works on the first press, not the second.

- **Two-stage sync:** The keyboard handler writes to `guard.0` + if-renderer-exists-sync immediately. The settings panel's sync block also updates `guard.0` + all renderer state in one atomic section.

- **`Arc<Mutex<>>`** because the `Painter` callback runs on the glow thread while the keyboard handler and settings panel run on the UI thread.

### 6.3 Keyboard handling (app.rs)

```rust
// C — cycle platform
if i.key_pressed(egui::Key::C) {
    self.crt_platform = self.crt_platform.cycle();
    if let Ok(mut guard) = self.crt.lock() {
        guard.0 = self.crt_platform; // Always sync requested platform
        if let Some(ref mut crt) = guard.1 {
            crt.platform = self.crt_platform;
            crt.intensities = self.crt_intensities;
        }
    }
}

// X — cycle details (only when CRT is not Off)
if self.crt_platform != CrtPlatform::Off && i.key_pressed(egui::Key::X) {
    self.crt_details = self.crt_details.cycle();
    if let Ok(mut guard) = self.crt.lock() {
        if let Some(ref mut crt) = guard.1 {
            crt.details = self.crt_details;
        }
    }
}

// Z — cycle destruction (only when CRT is not Off)
if self.crt_platform != CrtPlatform::Off && i.key_pressed(egui::Key::Z) {
    self.crt_destruction = self.crt_destruction.cycle();
    // ... sync to renderer ...
}

// V — toggle settings panel
if i.key_pressed(egui::Key::V) {
    self.crt_settings_open = !self.crt_settings_open;
}
```

### 6.4 PaintCallback integration (app.rs)

```rust
// Inside CentralPanel, after the video image widget:
if self.crt_platform != CrtPlatform::Off {
    if let Some(callback) =
        crate::crt::build_crt_callback(resp.rect, &self.crt, tex.id())
    {
        ui.painter().add(egui::Shape::Callback(callback));
    }
}
```

The `build_crt_callback` creates a fresh `PaintCallback` each frame (lightweight, just a rect + Arc'd closure). The closure lazily initialises the `CrtRenderer` on first invocation using the glow context from `painter.gl()`.

### 6.5 Shader compilation

- Vertex shader: Compiles once, shared by all programs
- Fragment shader: Compiled 9 times (3 platforms × 3 details), each with a unique `#define` header
- All programs compiled at `CrtRenderer::new()` — panics on compile/link error with GL info log
- Programs cached in `HashMap<ShaderKey, glow::Program>` — O(1) lookup at paint time

### 6.6 OpenGL state management

The `paint()` method:
1. Returns immediately if `platform == Off`
2. Looks up the shader program by `(platform, details)` key
3. Saves `GL_BLEND`, `GL_SCISSOR_TEST`, `GL_DEPTH_TEST` state
4. Sets viewport to the video quad's pixel rect
5. Disables blending, depth test, scissor test
6. Sets all 12 uniforms + binds native texture to unit 0
7. Draws 6-vertex fullscreen quad (2 triangles)
8. Restores only the saved states (egui re-binds VAO/program/texture before its next call)

---

## 7. File Changes Summary

| File | Change |
|---|---|
| `zmbc-player/Cargo.toml` | Add `glow = "0.17"` and `egui_glow = "0.35"` deps |
| `zmbc-player/src/crt.rs` | **NEW** — `CrtRenderer`, `CrtPlatform`, `CrtDetails`, `CrtDestruction`, `CrtIntensities`, GLSL shaders, `build_crt_callback` |
| `zmbc-player/src/lib.rs` | Add `pub mod crt;` |
| `zmbc-player/src/app.rs` | Add CRT fields, keyboard handlers (C/X/Z/V), `build_crt_callback` call in `ui()`, tuple-based lazy init |
| `zmbc-player/src/ui.rs` | `render_debug` (CRT section), `render_osd` (CRT line), `render_stats_for_nerds` (CRT sparkline), `render_crt_settings` (full panel) |
| `zmbc-player/src/tests.rs` | Test init updated for tuple type |
| `zmbc-player/src/main.rs` | CRT keyboard shortcuts in `print_usage()` |

---

## 8. Performance

| Scenario | GPU work | Notes |
|---|---|---|
| CRT off | Zero | No callback registered; no GL overhead |
| Details=low / Destruction=low | ~4 layers, 1 texture sample | Scanlines + noise + flicker + vignette |
| Details=medium / Destruction=medium | ~7 layers, 2-3 texture samples | + chromatic aberration + bloom + phosphor mask |
| Details=high / Destruction=high | ~10 layers, 3-5 texture samples | All effects enabled including warp, color drift, composite artifacts |

At 640×480, even the most expensive preset completes well within the 16ms budget for 60fps playback on any GPU supporting OpenGL 3.3.

Per the F1 dashboard estimate: ~5% (low), ~10% (medium), ~15% (high) of the target frame interval.

---

## 9. Testing

| Test | Method | Status |
|---|---|---|
| Platform visual parity | Load same `.zmbc` file; compare CRT results across MS-DOS/Amiga/C64 | ✅ Verified |
| Detail level distinction | Verify low→medium→high produces visibly different mask precision | ✅ Verified |
| Destruction level distinction | Verify low→medium→high adds progressively more noise/artifacts | ✅ Verified |
| Zero overhead off | Disable CRT; no PaintCallback registered | ✅ Verified |
| Cycle wrapping | Press `C` from "c64" → back to "off"; verify renderer deactivated | ✅ Verified |
| Lazy init (one C press) | Press `C` once; CRT activates immediately (not two presses) | ✅ Fixed in `ec0a0ac` |
| Intensity sliders | Toggle ○/● and adjust sliders; verify uniform values change | ✅ Verified |
| Tooltips | Hover all CRT UI elements; verify descriptive tooltips appear | ✅ Verified |
| Settings panel sync | Change settings via panel; verify GPU renderer receives updates | ✅ Verified |
| Multi-resolution GOPs | Test CRT across a per-GOP resolution switch (`crt_state_survives_multi_resolution_gop_boundary` + `crt_keyboard_shortcuts_survive_multi_resolution_gop`) | ✅ State machine verified — `ensure_accum_size` operates at display resolution and is agnostic to per-GOP dimension changes; overhead tracking, settings toggle, keyboard shortcuts all survive boundary transit |
| Build + tests | `cargo build -p zmbc-player` + `cargo test -p zmbc-player` (33/33) | ✅ Green |

---

## 10. Future Work (post-1.0)

- **Custom shader loading** — Load GLSL `.frag` files from disk to define new platforms.
- **Per-channel convergence** — Fine-tune red/green/blue sub-pixel offsets independently.
- **CRT curvature slider** — Real-time barrel distortion with configurable radius.
- **RCA/TV composite emulation** — RF modulator noise, ghosting from impedance mismatch.

---

## 11. Web player port (2026-09-23)

The web player (`frontend/zmbc-web-player-shared`) has two CRT tiers, chosen
from one grouped `<select>` in `#/watch` and `#/player` (`C` cycles):

| Tier | Where | Cost | What |
|---|---|---|---|
| **CRT** | `shaders.ts` `CRT_LITE_FRAGMENT` | 1 draw, ~4 taps/px, no FBO, compiled at startup | Scanlines, phosphor mask, optional curvature + vignette |
| **CRT Deluxe** | `crt-deluxe.ts` | CRT-tier pass → FBO, optional ghost blend, post pass (25-tap bloom); compiled on first use | The desktop presets and post effects below |

**Source space, not output space.** The desktop shader (§5) draws scanlines
as a `sin(gl_FragCoord.y)` on output pixels, which has no relation to the
picture's rows. The web CRT tier instead anchors every effect to the source
grid: taps are linearised (γ 2.2); columns are sharp-bilinear; vertically
each output pixel sits between two source rows, and each row contributes a
Gaussian beam whose width grows with the row's brightness (bright lines
bloom into the gap, dark lines leave it black) — exactly one scanline per
source row at any scale. The mask (aperture grille, delta shadow mask, slot
mask; each channel averages 1.0 across a triad) is laid out in output
pixels, since it is a property of the glass, and fades out below 3 output
px per source px; the scanlines fade out below ~2 px per row. A brightness
boost compensates the removed light and fades with the effects.

Five presets are uniform sets over that one program: Scanlines, Shadow
Mask, Aperture Grille, Slot Mask, Arcade.

**Deluxe = desktop §2/§3 over the CRT tier.** `CRT_DELUXE_PRESETS` carries
the nine `crt_presets()` entries verbatim (platform, details/destruction
factors, per-effect intensities). The platform picks the CRT-tier beam and
mask profile (MS-DOS → shadow mask, Amiga / C64 → slot mask, widening
beams); `CRT_DELUXE_POST_FRAGMENT` is the desktop `CRT_FRAGMENT` minus its
scanline and phosphor layers — warp, chromatic aberration, bloom (made
additive, so it does not grey the scanline gaps), composite artifacts
(C64 only, as `#if PLATFORM_C64`), colour drift, noise, flicker and a
vignette with the corrected ascending edges. Ghosting uses a ping-pong
accumulator (`mix(prev, cur, 1 − ghosting·0.3)`); burn-in is not ported.
The UI exposes **Details**, **Wear** (destruction) and **Curvature**
sliders, seeded from the preset and persisted. If the framebuffers cannot be
created, the renderer draws the preset's CRT-tier image and notifies.

Tests: `shaders.test.ts` (pairings, uniforms, preset tables),
`renderer.test.ts` (one-pass CRT, lazy Deluxe, fallback, dispose),
`display-controls.test.ts`, and the Playwright `crt-brightness.spec.ts`
(real WebGL2: brightness, one gap per source row, fade-out, mask tint;
compile group tagged `@matrix`).

