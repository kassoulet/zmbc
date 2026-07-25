# Desktop Player CRT Shaders — Design Specification

**Status:** Draft  
**Date:** 2026-07-25  
**Target:** `zmbc-player/` (egui/eframe 0.35 desktop player)

---

## 1. Motivation

The desktop player (`zmbc-player/`) renders pixel-perfect nearest-neighbor with no post-processing. For demoscene captures that were originally displayed on retro CRT monitors, adding CRT emulation gives an authentic viewing experience — the captures look the way they did when first released.

Unlike the web player's fixed CRT presets (simple scanline/shadow-mask/aperture-grille/phosphor-rgb), the desktop player needs a system organized around **the target platform** — the specific retro machine the content was created for — with two independent quality axes:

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

| Level | Value | Visual effect | GPU cost |
|---|---|---|---|
| Low | 0.0–0.3 | Broad scanlines only, no mask pattern | ~10 instructions |
| Medium | 0.3–0.7 | Phosphor mask visible, slight convergence offset, dot pattern grids | ~30 instructions |
| High | 0.7–1.0 | Full per-subpixel mask, RGB channel offsets, phosphor decay glow, aperture grille wires | ~60 instructions |

**Per-platform mapping:**

| Platform | Low | Medium | High |
|---|---|---|---|
| MS-DOS | 1-pixel dark scanline every other row | Shadow mask dot triad at 3px pitch | Full dot triad with phosphor decay per subpixel, sub-pixel convergence |
| Amiga | 1-pixel dark scanline, slightly softer | Slot mask at 4px pitch (rectangular RGB) | Slot mask + aperture grille hybrid, phosphor glow trails |
| C64 | 2-pixel thick scanlines (blurry) | Composite chroma decoding artifacts added, dot crawl | Full composite signal chain emulation (luma/chroma separation, notch filter) |

### 3.2 Destruction Level

Controls **age-related degradation and signal imperfections**. Higher values make the picture look more "lived-in."

| Level | Value | Effects |
|---|---|---|
| Low | 0.0–0.3 | Subtle noise, mild vignette, slight flicker |
| Medium | 0.3–0.7 | Colour drift, visible interference lines, ghosting (5–10% afterimage), bloom on bright areas |
| High | 0.7–1.0 | Screen burn-in (persistent UI shadows), geometry distortion (barrel/pincushion), severe noise, sparkle interference, chromatic aberration |

**Destruction effect catalog** (each with intensity keyed to destruction level):

| Effect | Description | Min | Max |
|---|---|---|---|
| `vignette` | Darken corners (CRT shadow mask curvature) | 0.1 | 0.5 |
| `noise` | White/gaussian noise overlay | 0.0 | 0.08 |
| `flicker` | 50/60 Hz brightness oscillation | 0.0 | 0.12 |
| `ghosting` | Frame-to-frame afterimage (phosphor persistence) | 0.0 | 0.25 |
| `bloom` | Bright pixel spread into neighbours | 0.0 | 8px radius |
| `burn_in` | Static UI element shadows | 0.0 | 0.3 alpha |
| `color_drift` | Per-channel gain offset (R/G/B) | 0.0 | ±0.15 |
| `interference` | Horizontal bars / herringbone pattern | 0.0 | 0.1 |
| `geometry` | Barrel/pincushion distortion | 0.0 | 0.04 |
| `chromatic_aberration` | Per-channel UV offset | 0.0 | 2px |

---

## 4. User Interface

### 4.1 Keyboard shortcuts

| Key | Action |
|---|---|
| `C` | Cycle CRT platform preset: `off → msdos → amiga → c64 → off` |
| `X` | Cycle details level: `low → medium → high` (only when CRT is active) |
| `Z` | Cycle destruction level: `low → medium → high` (only when CRT is active) |

### 4.2 OSD display

Appended to the existing OSD overlay (`render_osd` in `ui.rs`) when CRT is active:

```
CRT: msdos  details=high  destruction=low
```

### 4.3 Settings panel (future)

When the settings panel (`P` for save, a future `S` for settings) is extended, add a CRT tab with:

- Platform selector (radio buttons: off / msdos / amiga / c64)
- Details slider (continuous 0.0–1.0 or stepped low/med/high)
- Destruction slider (continuous 0.0–1.0 or stepped low/med/high)
- Preview thumbnail showing current preset

---

## 5. Shader Architecture

### 5.1 Layered shader design

Each platform preset is built from composable layers rather than monolithic shaders:

```
Fragment shader execution order:
  1. Nearest-neighbour texture sample (video)
  2. Chromatic aberration offset (per-RGB channel UV offset)
  3. Gaussian noise overlay
  4. Interference pattern (bars, herringbone)
  5. Bloom (bright pixel spread)
  6. Scanline pattern (thickness, spacing per platform)
  7. Phosphor mask (dot triad / slot / aperture grille)
  8. Phosphor decay / ghosting (frame-accumulated afterimage)
  9. Colour drift (per-channel gain)
  10. Burn-in overlay (static texture from frame-accumulation)
  11. Vignette
  12. Geometry distortion (barrel/pincushion UV warp)
  13. Dither / banding (composite signal emulation for C64)
```

Each layer is **gated by uniforms** for the details and destruction levels:

```glsl
uniform float u_details;      // 0.0–1.0
uniform float u_destruction;  // 0.0–1.0
uniform float u_platform;     // 0 = msdos, 1 = amiga, 2 = c64
uniform float u_time;         // seconds (for noise, flicker animation)
uniform sampler2D u_texture;  // video frame
uniform vec2 u_resolution;    // viewport size
```

Layers with thresholds:

| Layer | Details gate | Destruction gate |
|---|---|---|
| Chromatic aberration | ≥ low | ≥ medium |
| Noise | — | ≥ low |
| Interference | — | ≥ medium |
| Bloom | ≥ medium | ≥ low |
| Scanlines | ≥ low | — |
| Phosphor mask | ≥ medium | — |
| Ghosting | — | ≥ low |
| Colour drift | — | ≥ low |
| Burn-in | — | ≥ high |
| Vignette | — | ≥ low |
| Geometry | — | ≥ medium |
| Composite artifacts | platform=c64 | — |

### 5.2 Platform parameters

Each platform defines a set of constants used across all layers:

```glsl
// Per-platform uniforms (set once per frame from Rust code)
struct PlatformParams {
    float scanline_thickness;  // in pixels
    float scanline_spacing;    // rows between dark lines
    float scanline_softness;   // gaussian blur radius of scanline
    float dot_pitch;           // mask pattern wavelength in pixels
    float mask_type;           // 0=dot, 1=slot, 2=aperture
    float composite_blend;     // 0=RGB direct, 1=full composite emulation
    float chroma_delay;        // subcarrier phase offset for dot crawl
    float flicker_hz;          // 50 or 60
};
```

| Parameter | MS-DOS | Amiga | C64 |
|---|---|---|---|
| `scanline_thickness` | 0.6 | 0.8 | 1.5 |
| `scanline_spacing` | 2.0 | 2.0 | 2.0 |
| `scanline_softness` | 0.3 | 0.5 | 1.0 |
| `dot_pitch` | 3.0 | 4.0 | 5.0 |
| `mask_type` | 0 (dot) | 1 (slot) | 1 (slot, coarse) |
| `composite_blend` | 0.0 | 0.0–0.3 (variable) | 0.8–1.0 |
| `chroma_delay` | 0.0 | 0.0 | 1.2 |
| `flicker_hz` | 60.0 | 50.0 | 60.0 |

### 5.3 Multi-pass rendering (optional)

For destruction ≥ high, the ghosting and burn-in effects require frame-to-frame state:

```
                  ┌──────────────────────┐
    frame N ─────→│  CRT post-process    │────→ output
                  │  - phosphor mask     │
                  │  - scanlines         │
                  │  - chromatic ab.     │
                  │  - geometry          │
                  └────────┬─────────────┘
                           │
                           ▼
                  ┌──────────────────────┐
                  │  Frame accumulator   │  ← NEW (two FBOs)
                  │  - ghost: α-blend    │
                  │    frame N into       │
                  │    accumulator at     │
                  │    (1-α) rate        │
                  │  - burn-in: max()    │
                  │    accumulator with   │
                  │    frame N           │
                  └────────┬─────────────┘
                           │
                           ▼
                  ┌──────────────────────┐
                  │  Accumulator read    │
                  │  back for next frame │
                  └──────────────────────┘
```

The frame accumulator is a **separate off-screen FBO** with the same size as the video texture. It persists across frames (not recreated each frame) and implements:

- **Ghosting**: `acc = lerp(acc, frame, ghost_factor)` where `ghost_factor` is 0.05–0.25 depending on destruction level
- **Burn-in**: `acc = max(acc, frame)` — only increases, never decreases (burn-in is permanent during a session; reset on preset change)

This requires the CRT renderer to have persistent GPU state across frames and a way to read back the accumulated texture for the next frame's render.

---

## 6. Implementation Plan

### 6.1 New file: `zmbc-player/src/crt.rs`

```rust
/// Platform target preset.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum CrtPlatform { Off, MsDos, Amiga, C64 }

/// Detail level — controls mask precision, scanline sharpness, convergence
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum CrtDetails { Low, Medium, High }

/// Destruction level — controls wear, noise, interference
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum CrtDestruction { Low, Medium, High }

/// Full CRT renderer state
pub(crate) struct CrtRenderer {
    platform: CrtPlatform,
    details: CrtDetails,
    destruction: CrtDestruction,

    // GL resources
    programs: CrtPrograms,          // one program per platform × details combo
    vao: glow::VertexArray,
    vbo: glow::Buffer,

    // Frame accumulator for ghosting + burn-in
    accum_fbo: Option<glow::Framebuffer>,
    accum_tex: Option<glow::Texture>,
    frame_count: u64,
}
```

**Methods:**
- `CrtRenderer::new(gl)` — compile all shaders, create VAO/VBO
- `CrtRenderer::paint(gl, rect, texture_id)` — execute shader pipeline
- `CrtRenderer::destroy(gl)` — cleanup
- `CrtRenderer::set_platform(...)`, `set_details(...)`, `set_destruction(...)` — update state
- `CrtRenderer::cycle_platform()` → return next platform
- `CrtRenderer::cycle_details()` → return next details level
- `CrtRenderer::cycle_destruction()` → return next destruction level

### 6.2 Shader programs compiled at init

| Program | Platform | Details | Description |
|---|---|---|---|
| P1 | MsDos | Low | Scanlines only |
| P2 | MsDos | Medium | Scanlines + dot mask |
| P3 | MsDos | High | Full subpixel dot triad + convergence + bloom |
| P4 | Amiga | Low | Scanlines only |
| P5 | Amiga | Medium | Scanlines + slot mask |
| P6 | Amiga | High | Full slot mask + grille + phosphor glow |
| P7 | C64 | Low | Thick scanlines + noise |
| P8 | C64 | Medium | Composite emulation + chroma artifacts + dot crawl |
| P9 | C64 | High | Full composite chain + notch filter + rainbowing |

That's 9 programs + the off/passthrough path. Programs share the same vertex shader; only the fragment shader changes. Shader compilation is done once at startup (~1ms each).

To reduce the combinatorial explosion, fragment shaders can use `#define` constants compiled at runtime via `glShaderSource` with a dynamically-prefixed header:

```c
// Header prepended before the shared fragment body
#version 330 core
#define PLATFORM_MSDOS  1   // set by Rust: 0|1
#define PLATFORM_AMIGA  0
#define PLATFORM_C64    0
#define DETAILS_LOW     0   // 0|1 (mutually exclusive)
#define DETAILS_MEDIUM  1
#define DETAILS_HIGH    0
```

This way only 1 fragment shader source is maintained; the 9 variants are generated by prepending the appropriate `#define` header. The Rust side selects the cached `glow::Program` based on the current platform × details key — no runtime branching in the shader for the major structural differences.

Destruction effects (noise, flicker, ghosting, etc.) are controlled via uniforms — they share the same program and just adjust `u_destruction`.

### 6.3 GLSL fragment structure

```glsl
#version 330 core
// --- platform defines (prepended by Rust) ---
// #define PLATFORM_MSDOS  1
// #define PLATFORM_AMIGA  0
// #define PLATFORM_C64    0
// #define DETAILS_LOW     0
// #define DETAILS_MEDIUM  1
// #define DETAILS_HIGH    0

in vec2 v_uv;
out vec4 outColor;

uniform sampler2D u_texture;
uniform vec2 u_resolution;
uniform float u_time;
uniform float u_destruction;  // 0.0–1.0

// Platform parameters (set per-frame from Rust)
uniform float u_scanline_thickness;
uniform float u_scanline_spacing;
uniform float u_scanline_softness;
uniform float u_dot_pitch;
uniform float u_flicker_hz;

// --- layer functions ---

vec4 apply_chromatic_aberration(vec2 uv, float strength) { ... }
vec4 apply_bloom(sampler2D tex, vec2 uv, float strength) { ... }
vec4 apply_scanlines(vec4 color, vec2 pos, ...) { ... }
vec4 apply_phosphor_mask(vec4 color, vec2 pos, ...) { ... }
vec4 apply_noise(vec4 color, vec2 pos, float strength) { ... }
vec4 apply_flicker(vec4 color, float strength) { ... }
vec4 apply_vignette(vec4 color, vec2 uv, float strength) { ... }
vec4 apply_composite_artifacts(vec4 color, vec2 pos, ...) { ... }
vec2 apply_geometry_warp(vec2 uv, float strength) { ... }

void main() {
    // Step 1: warp UV for geometry distortion
    vec2 uv = apply_geometry_warp(v_uv, u_destruction);

    // Step 2: chromatic aberration (pre-sample)
    #if DETAILS_HIGH
        vec4 ca = apply_chromatic_aberration(uv, u_destruction);
    #else
        vec4 ca = texture(u_texture, uv);
    #endif

    vec4 color = ca;

    // Step 3: bloom (pre-scanline)
    #if DETAILS_MEDIUM || DETAILS_HIGH
        color = apply_bloom(u_texture, uv, u_destruction);
    #endif

    // Step 4: composite artifacts (C64 only)
    #if PLATFORM_C64
        color = apply_composite_artifacts(color, gl_FragCoord.xy, ...);
    #endif

    // Step 5: scanlines (always on when CRT active)
    color = apply_scanlines(color, gl_FragCoord.xy, ...);

    // Step 6: phosphor mask
    #if DETAILS_MEDIUM || DETAILS_HIGH
        color = apply_phosphor_mask(color, gl_FragCoord.xy, ...);
    #endif

    // Step 7: noise
    color = apply_noise(color, gl_FragCoord.xy, u_destruction);

    // Step 8: flicker
    color = apply_flicker(color, u_destruction);

    // Step 9: vignette
    color = apply_vignette(color, uv, u_destruction);

    outColor = color;
}
```

### 6.4 Frame accumulator for ghosting + burn-in

Ghosting and burn-in require a persistent off-screen FBO that accumulates frame history. This is implemented with **two ping-pong FBOs** (read/write swap each frame) for simplicity, plus a `glow::Texture` binding the accumulator state.

```
Frame N:
  1. Render video → CRT shader → output
  2. Blend output into accum_tex: accum = mix(accum, output, ghost_alpha)
  3. For burn-in: accum = max(accum, output)
  4. Read from accum_tex for frame N+1's ghost/blend
```

The accum_tex is initialized to black at startup and on platform preset change. It should match the video texture dimensions; when multi-resolution GOPs change dimensions, the accum_tex must be recreated.

### 6.5 Integration with `PlayerApp`

```rust
pub(crate) struct PlayerApp {
    // ... existing fields ...
    pub(crate) crt: Option<CrtRenderer>,
    pub(crate) crt_platform: CrtPlatform,
    pub(crate) crt_details: CrtDetails,
    pub(crate) crt_destruction: CrtDestruction,
}
```

### 6.6 Keyboard handling (main.rs)

```rust
'C' => {
    self.crt_platform = self.crt_platform.cycle();
    if let Some(ref mut crt) = self.crt {
        crt.set_platform(self.crt_platform);
    }
}
'X' if self.crt_platform != CrtPlatform::Off => {
    self.crt_details = self.crt_details.cycle();
    if let Some(ref mut crt) = self.crt {
        crt.set_details(self.crt_details);
    }
}
'Z' if self.crt_platform != CrtPlatform::Off => {
    self.crt_destruction = self.crt_destruction.cycle();
    if let Some(ref mut crt) = self.crt {
        crt.set_destruction(self.crt_destruction);
    }
}
```

### 6.7 OSD display (ui.rs)

```
CRT: msdos  details=high  destruction=low
```

Added to `render_osd()` when `crt_platform != Off`, on a new line after the audio line.

### 6.8 `print_usage()` update (main.rs)

```
  C            cycle CRT platform (off / msdos / amiga / c64)
  X            cycle CRT details level (low / medium / high)
  Z            cycle CRT destruction level (low / medium / high)
```

---

## 7. File Changes Summary

| File | Change |
|---|---|
| `zmbc-player/Cargo.toml` | Add `glow` dep; ensure `egui_glow` available |
| `zmbc-player/src/crt.rs` | **NEW** — `CrtRenderer`, `CrtPlatform`, `CrtDetails`, `CrtDestruction`, 9× GLSL fragment shaders, frame accumulator |
| `zmbc-player/src/lib.rs` | Add `pub mod crt;` |
| `zmbc-player/src/app.rs` | Add `crt`, `crt_platform`, `crt_details`, `crt_destruction` fields; initialize from `cc.gl`; call `crt.destroy` in `on_exit` |
| `zmbc-player/src/ui.rs` | Add CRT `PaintCallback`; add CRT OSD line |
| `zmbc-player/src/main.rs` | Add `C`/`X`/`Z` keyboard handling; update `print_usage` |

---

## 8. Performance

| Scenario | GPU work |
|---|---|
| CRT off | Zero (no callback registered) |
| Details=low / Destruction=low | ~15 instructions, 1 texture sample |
| Details=medium / Destruction=medium | ~50 instructions, 3 texture samples |
| Details=high / Destruction=high | ~100 instructions, 5 texture samples + FBO blit |

**Frame accumulator** adds one FBO ping-pong swap per frame (destruction ≥ low). This is essentially free on modern GPUs (~0.01ms for a 640×480 FBO).

At 640×480, even the most expensive preset (C64 high/high) should complete in <0.5ms on integrated GPUs — well within the 16ms budget for 60fps playback.

---

## 9. Testing

| Test | Method |
|---|---|
| Platform visual parity | Load same `.zmbc` file; compare CRT results side-by-side with reference CRT photographs |
| Detail level distinction | Verify low→medium→high produces visibly different mask precision |
| Destruction level distinction | Verify low→medium→high adds progressively more noise/artifacts |
| Zero overhead off | Disable CRT; FPS must match current player exactly |
| Frame accumulator ghosts | Play a high-motion scene; verify ghost trails appear and fade |
| Burn-in persistence | Display a static frame for 10s; switch to another frame; verify ghost of the static frame persists |
| Cycle wrapping | Press `C` from "c64" → back to "off"; verify shader resources are released |
| Multi-resolution GOPs | Test CRT across a per-GOP resolution switch; verify accum_tex is resized |

---

## 10. Future Work (post-1.0)

- **Custom shader loading**: Load GLSL `.frag` files from disk to define new platforms
- **Continuous sliders**: Replace the 3-level details/destruction enums with 0.0–1.0 float controls in a settings panel
- **Machines other than the core three**: ZX Spectrum, Atari ST, Apple II, Arcade monitors
- **Per-channel convergence**: Fine-tune red/green/blue sub-pixel offsets independently
- **CRT curvature**: Real-time barrel distortion with configurable radius
- **RCA/TV composite emulation**: RF modulator noise, ghosting from impedance mismatch
