//! CRT shader post-processing for the desktop player.
//!
//! Provides a GPU-accelerated CRT emulation pipeline using egui's
//! `PaintCallback` system. Three platform presets (MS-DOS, Amiga,
//! C64) each with independent details and destruction levels.
//!
//! — Design spec: `docs/spec/CRT_SHADERS.md`

use std::collections::HashMap;

use eframe::egui;
use glow::HasContext;

// ── Platform preset ────────────────────────────────────────────────────────

/// Target retro platform — each bundles a specific CRT monitor profile:
/// scanline style, mask type, colour characteristics, and signal path.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum CrtPlatform {
    Off,
    MsDos,
    Amiga,
    C64,
}

impl CrtPlatform {
    pub(crate) fn cycle(self) -> Self {
        match self {
            Self::Off => Self::MsDos,
            Self::MsDos => Self::Amiga,
            Self::Amiga => Self::C64,
            Self::C64 => Self::Off,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::MsDos => "msdos",
            Self::Amiga => "amiga",
            Self::C64 => "c64",
        }
    }
}

// ── Named presets ───────────────────────────────────────────────────────────

/// A named CRT preset that sets platform, details, destruction, and all 10
/// intensity sliders at once. Used by the presets ComboBox in the settings
/// panel. Presets cover common historical CRT states.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CrtPreset {
    pub(crate) name: &'static str,
    pub(crate) platform: CrtPlatform,
    pub(crate) details: CrtDetails,
    pub(crate) destruction: CrtDestruction,
    pub(crate) intensities: CrtIntensities,
}

/// All defined CRT presets. Returned as a slice for iteration.
pub(crate) fn crt_presets() -> [CrtPreset; 9] {
    [
        // ── MS-DOS / VGA ──
        CrtPreset {
            name: "CRT-33 Trinitron",
            platform: CrtPlatform::MsDos,
            details: CrtDetails::High,
            destruction: CrtDestruction::Low,
            intensities: CrtIntensities {
                scanline: 1.0,
                bloom: 0.5,
                noise: 0.0,
                flicker: 0.1,
                vignette: 0.2,
                chromatic: 0.3,
                phosphor: 1.0,
                warp: 0.0,
                color_drift: 0.0,
                artifacts_composite: 0.0,
                ghosting: 0.0,
                burn_in: 0.0,
            },
        },
        CrtPreset {
            name: "CRT-26 VGA Workhorse",
            platform: CrtPlatform::MsDos,
            details: CrtDetails::Medium,
            destruction: CrtDestruction::Medium,
            intensities: CrtIntensities {
                scanline: 1.0,
                bloom: 0.7,
                noise: 0.3,
                flicker: 0.2,
                vignette: 0.4,
                chromatic: 0.5,
                phosphor: 0.8,
                warp: 0.2,
                color_drift: 0.3,
                artifacts_composite: 0.0,
                ghosting: 0.0,
                burn_in: 0.0,
            },
        },
        CrtPreset {
            name: "CRT-20 Flickering VGA",
            platform: CrtPlatform::MsDos,
            details: CrtDetails::Low,
            destruction: CrtDestruction::High,
            intensities: CrtIntensities {
                scanline: 0.6,
                bloom: 0.3,
                noise: 1.0,
                flicker: 1.0,
                vignette: 0.8,
                chromatic: 1.0,
                phosphor: 0.3,
                warp: 0.8,
                color_drift: 1.0,
                artifacts_composite: 0.0,
                ghosting: 0.0,
                burn_in: 0.0,
            },
        },
        // ── Amiga ──
        CrtPreset {
            name: "CRT-40 A1200",
            platform: CrtPlatform::Amiga,
            details: CrtDetails::High,
            destruction: CrtDestruction::Low,
            intensities: CrtIntensities {
                scanline: 1.0,
                bloom: 0.4,
                noise: 0.0,
                flicker: 0.2,
                vignette: 0.3,
                chromatic: 0.2,
                phosphor: 1.0,
                warp: 0.0,
                color_drift: 0.0,
                artifacts_composite: 0.1,
                ghosting: 0.0,
                burn_in: 0.0,
            },
        },
        CrtPreset {
            name: "CRT-36 Amiga 1084S",
            platform: CrtPlatform::Amiga,
            details: CrtDetails::Medium,
            destruction: CrtDestruction::Medium,
            intensities: CrtIntensities {
                scanline: 1.0,
                bloom: 0.6,
                noise: 0.2,
                flicker: 0.3,
                vignette: 0.5,
                chromatic: 0.4,
                phosphor: 0.7,
                warp: 0.3,
                color_drift: 0.4,
                artifacts_composite: 0.3,
                ghosting: 0.0,
                burn_in: 0.0,
            },
        },
        CrtPreset {
            name: "CRT-30 Amiga Composite",
            platform: CrtPlatform::Amiga,
            details: CrtDetails::Low,
            destruction: CrtDestruction::High,
            intensities: CrtIntensities {
                scanline: 0.7,
                bloom: 0.8,
                noise: 1.0,
                flicker: 0.8,
                vignette: 0.9,
                chromatic: 1.0,
                phosphor: 0.3,
                warp: 0.7,
                color_drift: 1.0,
                artifacts_composite: 1.0,
                ghosting: 0.0,
                burn_in: 0.0,
            },
        },
        // ── C64 ──
        CrtPreset {
            name: "CRT-64 Breadbin",
            platform: CrtPlatform::C64,
            details: CrtDetails::High,
            destruction: CrtDestruction::Low,
            intensities: CrtIntensities {
                scanline: 1.0,
                bloom: 0.6,
                noise: 0.0,
                flicker: 0.1,
                vignette: 0.3,
                chromatic: 0.2,
                phosphor: 1.0,
                warp: 0.0,
                color_drift: 0.0,
                artifacts_composite: 0.5,
                ghosting: 0.0,
                burn_in: 0.0,
            },
        },
        CrtPreset {
            name: "CRT-60 C64 Composite",
            platform: CrtPlatform::C64,
            details: CrtDetails::Medium,
            destruction: CrtDestruction::Medium,
            intensities: CrtIntensities {
                scanline: 1.0,
                bloom: 0.8,
                noise: 0.4,
                flicker: 0.3,
                vignette: 0.6,
                chromatic: 0.5,
                phosphor: 0.7,
                warp: 0.3,
                color_drift: 0.5,
                artifacts_composite: 0.8,
                ghosting: 0.3,
                burn_in: 0.2,
            },
        },
        CrtPreset {
            name: "CRT-50 Ancient C64",
            platform: CrtPlatform::C64,
            details: CrtDetails::Low,
            destruction: CrtDestruction::High,
            intensities: CrtIntensities {
                scanline: 0.5,
                bloom: 1.0,
                noise: 1.0,
                flicker: 0.8,
                vignette: 1.0,
                chromatic: 1.0,
                phosphor: 0.2,
                warp: 1.0,
                color_drift: 1.0,
                artifacts_composite: 1.0,
                ghosting: 0.5,
                burn_in: 0.3,
            },
        },
    ]
}

// ── Per-effect intensity sliders ───────────────────────────────────────────

/// Per-effect intensity fine-tuning (0.0–1.0). Each field corresponds to a
/// shader uniform that multiplies the effect's base intensity (determined by
/// the broad `details` / `destruction` level). At 1.0 the effect runs at full
/// preset intensity; at 0.0 the effect is fully disabled.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct CrtIntensities {
    pub(crate) scanline: f32,
    pub(crate) bloom: f32,
    pub(crate) noise: f32,
    pub(crate) flicker: f32,
    pub(crate) vignette: f32,
    pub(crate) chromatic: f32,
    pub(crate) phosphor: f32,
    pub(crate) warp: f32,
    pub(crate) color_drift: f32,
    pub(crate) artifacts_composite: f32,
    /// Ghost trail persistence (0.0–1.0). At 1.0, 30% of the previous
    /// frame is retained, creating a phosphor-like afterimage trail.
    pub(crate) ghosting: f32,
    /// Burn-in strength (0.0–1.0). Permanent max-brightness accumulation
    /// simulating CRT phosphor burn from static UI elements.
    pub(crate) burn_in: f32,
}

impl Default for CrtIntensities {
    fn default() -> Self {
        Self {
            scanline: 1.0,
            bloom: 1.0,
            noise: 1.0,
            flicker: 1.0,
            vignette: 1.0,
            chromatic: 1.0,
            phosphor: 1.0,
            warp: 1.0,
            color_drift: 1.0,
            artifacts_composite: 1.0,
            ghosting: 0.0,
            burn_in: 0.0,
        }
    }
}

// ── Details level ──────────────────────────────────────────────────────────

/// How much of the CRT's fine structure is rendered.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum CrtDetails {
    Low,
    Medium,
    High,
}

impl CrtDetails {
    pub(crate) fn cycle(self) -> Self {
        match self {
            Self::Low => Self::Medium,
            Self::Medium => Self::High,
            Self::High => Self::Low,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// 0.0–1.0 mapping for shader uniforms.
    pub(crate) fn factor(self) -> f32 {
        match self {
            Self::Low => 0.3,
            Self::Medium => 0.6,
            Self::High => 1.0,
        }
    }
}

// ── Destruction level ──────────────────────────────────────────────────────

/// How much age-related wear and signal degradation to simulate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CrtDestruction {
    Low,
    Medium,
    High,
}

impl CrtDestruction {
    pub(crate) fn cycle(self) -> Self {
        match self {
            Self::Low => Self::Medium,
            Self::Medium => Self::High,
            Self::High => Self::Low,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// 0.0–1.0 mapping for shader uniforms.
    pub(crate) fn factor(self) -> f32 {
        match self {
            Self::Low => 0.2,
            Self::Medium => 0.5,
            Self::High => 1.0,
        }
    }
}

// ── GLSL shader sources ────────────────────────────────────────────────────

/// Vertex shader shared by all CRT presets.
const CRT_VERTEX: &str = r#"#version 330 core
in vec2 a_pos;
out vec2 v_uv;
void main() {
    gl_Position = vec4(a_pos, 0.0, 1.0);
    v_uv = a_pos * 0.5 + 0.5;
}
"#;

/// Fragment shader skeleton. The Rust side prepends `#define` constants
/// for the active platform and details level before compiling.
/// Blend shader for ghosting + burn-in accumulator passes.
/// Used in three modes controlled by `u_mode`:
///   0: ghost — `out = mix(accum, current, u_ghost_factor)`
///   1: burn — `out = max(accum, current)`
///   2: composite — `out = mix(current, accum, u_burn_strength)`
const BLEND_FRAGMENT: &str = r#"#version 330 core
in vec2 v_uv;
out vec4 outColor;
uniform int u_mode;
uniform float u_ghost_factor;
uniform float u_burn_strength;
uniform sampler2D u_accum;
uniform sampler2D u_current;

void main() {
    vec4 accum = texture(u_accum, v_uv);
    vec4 cur = texture(u_current, v_uv);
    if (u_mode == 0) {
        outColor = mix(accum, cur, u_ghost_factor);
    } else if (u_mode == 1) {
        outColor = max(accum, cur);
    } else {
        outColor = mix(cur, accum, u_burn_strength);
    }
}
"#;

const CRT_FRAGMENT: &str = r#"#version 330 core
// --- platform defines (prepended by Rust) ---
// #define PLATFORM_MSDOS  1
// #define PLATFORM_AMIGA  0
// #define PLATFORM_C64    0
// #define DETAILS_LOW     1
// #define DETAILS_MEDIUM  0
// #define DETAILS_HIGH    0

in vec2 v_uv;
out vec4 outColor;

uniform sampler2D u_texture;
uniform vec2 u_resolution;
uniform float u_time;
uniform float u_details;      // 0.0–1.0  broad detail level
uniform float u_destruction;  // 0.0–1.0  broad destruction level

// Per-effect intensity multipliers (0.0–1.0, from CrtIntensities sliders).
// Each multiplies the base intensity from u_details / u_destruction.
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

// ── parameter helpers ──

float scanline_thickness() {
#if PLATFORM_C64
    return 1.5;
#elif PLATFORM_AMIGA
    return 0.8;
#else
    return 0.6;
#endif
}

float scanline_softness() {
#if PLATFORM_C64
    return 1.0;
#elif PLATFORM_AMIGA
    return 0.5;
#else
    return 0.3;
#endif
}

float dot_pitch() {
#if PLATFORM_C64
    return 5.0;
#elif PLATFORM_AMIGA
    return 4.0;
#else
    return 3.0;
#endif
}

float composite_blend() {
#if PLATFORM_C64
    return 0.8 + 0.2 * u_details;
#else
    return 0.0;
#endif
}

float flicker_hz() {
#if PLATFORM_C64
    return 60.0;
#elif PLATFORM_AMIGA
    return 50.0;
#else
    return 60.0;
#endif
}

// ── utility functions ──

float rand(vec2 co) {
    return fract(sin(dot(co.xy, vec2(12.9898, 78.233))) * 43758.5453);
}

// ── shader layers ──

vec2 apply_geometry_warp(vec2 uv, float strength) {
    // Subtle barrel distortion
    vec2 center = uv - 0.5;
    float dist = dot(center, center);
    return uv + center * dist * strength * 0.3;
}

vec4 apply_chromatic_aberration(sampler2D tex, vec2 uv, float strength) {
    float offset = strength * 0.003;
    float r = texture(tex, uv + vec2(offset, 0.0)).r;
    float g = texture(tex, uv).g;
    float b = texture(tex, uv - vec2(offset, 0.0)).b;
    return vec4(r, g, b, 1.0);
}

vec4 apply_bloom(sampler2D tex, vec2 uv, float strength) {
    vec4 color = texture(tex, uv);
    vec2 step = 1.0 / u_resolution;
    vec4 blur = vec4(0.0);
    float total = 0.0;
    for (float x = -2.0; x <= 2.0; x += 1.0) {
        for (float y = -2.0; y <= 2.0; y += 1.0) {
            float w = 1.0 / (1.0 + x*x + y*y);
            blur += texture(tex, uv + vec2(x * step.x, y * step.y)) * w;
            total += w;
        }
    }
    blur /= total;
    // Only bloom on bright areas
    float luma = dot(color.rgb, vec3(0.299, 0.587, 0.114));
    float bloom = smoothstep(0.6, 1.0, luma) * strength * 0.5;
    return mix(color, blur, bloom);
}

vec4 apply_scanlines(vec4 color, vec2 pos) {
    float thick = scanline_thickness();
    float soft = scanline_softness();
    float line = sin(pos.y * 3.14159 * 0.5);
    // Normalize: sin goes from -1 to 1, we want 0 to 1
    line = line * 0.5 + 0.5;
    // Exponent controls thickness
    line = pow(line, 1.0 / (thick * 0.5 + 0.1));
    // Softness controls how much the dark region bleeds
    float darkness = 1.0 - (1.0 - line) * 0.4;
    return vec4(color.rgb * darkness, color.a);
}

vec4 apply_phosphor_dot(vec4 color, vec2 pos) {
    float pitch = dot_pitch();
    vec2 cell = floor(pos / ceil(pitch));

#if PLATFORM_MSDOS
    // Dot triad: every 3 columns is R, G, B phosphor
    int stripe = int(mod(cell.x, 3.0));
    float dot = smoothstep(0.5, 0.0, length(mod(pos, pitch) - pitch * 0.5));
    vec3 phosphor = vec3(1.0);
    if (stripe == 0) phosphor = vec3(1.2, 0.6, 0.6);
    if (stripe == 1) phosphor = vec3(0.6, 1.2, 0.6);
    if (stripe == 2) phosphor = vec3(0.6, 0.6, 1.2);
    color.rgb *= mix(vec3(0.7), phosphor, dot * 0.6);
#elif PLATFORM_AMIGA
    // Slot mask: rectangular RGB slots in rows
    int row = int(mod(cell.y, 2.0));
    int col = int(mod(cell.x + row, 3.0));
    float slot = smoothstep(0.6, 0.0, length(mod(pos, pitch) - pitch * vec2(0.5, 0.5)));
    vec3 phosphor = vec3(1.0);
    if (col == 0) phosphor = vec3(1.15, 0.5, 0.5);
    if (col == 1) phosphor = vec3(0.5, 1.15, 0.5);
    if (col == 2) phosphor = vec3(0.5, 0.5, 1.15);
    color.rgb *= mix(vec3(0.75), phosphor, slot * 0.5);
#elif PLATFORM_C64
    // Coarse slot mask with heavy bloom
    int row = int(mod(cell.y, 2.0));
    int col = int(mod(cell.x + row, 3.0));
    float grain = smoothstep(0.7, 0.0, length(mod(pos, pitch) - pitch * vec2(0.5, 0.5)));
    vec3 phosphor = vec3(1.0);
    if (col == 0) phosphor = vec3(1.3, 0.4, 0.4);
    if (col == 1) phosphor = vec3(0.4, 1.3, 0.4);
    if (col == 2) phosphor = vec3(0.4, 0.4, 1.3);
    color.rgb *= mix(vec3(0.65), phosphor, grain * 0.7);
#endif

    return color;
}

vec4 apply_composite_artifacts(vec4 color, vec2 pos, float strength) {
    // Simulate composite video: chroma subcarrier interference
    float subcarrier = sin(pos.x * 0.3 + pos.y * 0.1 + u_time * 2.0) * 0.5 + 0.5;
    float artifact = subcarrier * strength * 0.3;
    return vec4(
        color.r + artifact * 0.1,
        color.g + artifact * 0.05,
        color.b - artifact * 0.1,
        color.a
    );
}

vec4 apply_noise(vec4 color, vec2 pos, float strength) {
    float n = rand(pos + floor(u_time * 24.0)) * strength * 0.3;
    return vec4(color.rgb + n, color.a);
}

vec4 apply_flicker(vec4 color, float strength) {
    float f = sin(u_time * flicker_hz() * 6.2832) * strength * 0.08;
    return vec4(color.rgb * (1.0 + f), color.a);
}

vec4 apply_vignette(vec4 color, vec2 uv, float strength) {
    float vignette = smoothstep(0.65, 0.25, length(uv - 0.5));
    float dark = mix(1.0, 0.6, vignette * strength);
    return vec4(color.rgb * dark, color.a);
}

vec3 apply_color_drift(vec3 color, float strength) {
    return vec3(
        color.r * (1.0 + strength * 0.1),
        color.g * (1.0 - strength * 0.05),
        color.b * (1.0 - strength * 0.08)
    );
}

void main() {
    // Step 1: geometry warp (gated by warp slider)
    vec2 uv = v_uv;
    if (u_warp_strength > 0.001) {
        uv = apply_geometry_warp(v_uv, u_destruction * u_warp_strength);
    }

    // Step 2: chromatic aberration (gated by slider + details)
    vec4 ca;
    if ((DETAILS_MEDIUM || DETAILS_HIGH) && u_chromatic_strength > 0.001) {
        ca = apply_chromatic_aberration(u_texture, uv, u_details * u_chromatic_strength);
    } else {
        ca = texture(u_texture, uv);
    }

    vec4 color = ca;

    // Step 3: bloom (gated by slider + details)
    if ((DETAILS_MEDIUM || DETAILS_HIGH) && u_bloom_strength > 0.001) {
        color = apply_bloom(u_texture, uv, u_details * u_bloom_strength);
    }

    // Step 4: composite artifacts (C64 only, gated by slider)
    #if PLATFORM_C64
    if (u_artifact_strength > 0.001) {
        color = apply_composite_artifacts(color, gl_FragCoord.xy, u_details * u_artifact_strength);
    }
    #endif

    // Step 5: colour drift (gated by slider)
    if (u_color_drift > 0.001) {
        color.rgb = apply_color_drift(color.rgb, u_destruction * u_color_drift);
    }

    // Step 6: scanlines (always on, strength controls darkness)
    if (u_scanline_strength > 0.001) {
        color = apply_scanlines(color, gl_FragCoord.xy);
    }

    // Step 7: phosphor mask (gated by slider + details)
    if ((DETAILS_MEDIUM || DETAILS_HIGH) && u_phosphor_strength > 0.001) {
        color = apply_phosphor_dot(color, gl_FragCoord.xy);
    }

    // Step 8: noise (gated by slider)
    if (u_noise_strength > 0.001) {
        color = apply_noise(color, gl_FragCoord.xy, u_destruction * u_noise_strength);
    }

    // Step 9: flicker (gated by slider)
    if (u_flicker_strength > 0.001) {
        color = apply_flicker(color, u_destruction * u_flicker_strength);
    }

    // Step 10: vignette (gated by slider)
    if (u_vignette_strength > 0.001) {
        color = apply_vignette(color, uv, u_destruction * u_vignette_strength);
    }

    outColor = color;
}
"#;

// ── CRT renderer ───────────────────────────────────────────────────────────

/// Compiled shader program cache key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct ShaderKey {
    platform: CrtPlatform,
    details: CrtDetails,
}

pub(crate) struct CrtRenderer {
    /// Programs keyed by (platform, details) — compiled at init.
    programs: HashMap<ShaderKey, glow::Program>,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    /// Vertex shader compiled once, shared by all programs.
    vs: glow::Shader,
    /// Current state.
    pub(crate) platform: CrtPlatform,
    pub(crate) details: CrtDetails,
    pub(crate) destruction: CrtDestruction,
    /// Per-effect intensity multipliers (0.0–1.0).
    pub(crate) intensities: CrtIntensities,
    /// Time accumulator for animated effects (noise, flicker).
    start_time: std::time::Instant,
    // ── Frame accumulator resources (§6.4 ghosting + burn-in) ──
    /// Temporary off-screen FBO for raw CRT output.
    temp_fbo: Option<glow::Framebuffer>,
    temp_tex: Option<glow::Texture>,
    /// Ghost-accumulator ping-pong FBOs (2 textures).
    ghost_fbos: [Option<glow::Framebuffer>; 2],
    ghost_texs: [Option<glow::Texture>; 2],
    ghost_read: usize,
    ghost_write: usize,
    /// Burn-in ping-pong FBOs (2 textures, permanent max accumulation).
    burn_fbos: [Option<glow::Framebuffer>; 2],
    burn_texs: [Option<glow::Texture>; 2],
    burn_read: usize,
    burn_write: usize,
    /// Blend program for ghosting/burn-in passes (shares vertex shader).
    blend_prog: glow::Program,
    /// Cached dimensions for lazy FBO resize.
    accum_w: u32,
    accum_h: u32,
}

impl CrtRenderer {
    /// Create a new CRT renderer, compiling all shader variants.
    /// `gl` is used only for compilation; not stored.
    pub(crate) fn new(gl: &glow::Context) -> Self {
        let vs = compile_vertex(gl, CRT_VERTEX);

        // Compile all 9 fragment shader variants.
        let mut programs = HashMap::new();
        for platform in [CrtPlatform::MsDos, CrtPlatform::Amiga, CrtPlatform::C64] {
            for details in [CrtDetails::Low, CrtDetails::Medium, CrtDetails::High] {
                let key = ShaderKey { platform, details };
                let fs_source = build_fragment_source(platform, details);
                let fs = compile_fragment(gl, &fs_source);
                let prog = link_program(gl, &vs, &fs);
                unsafe {
                    gl.delete_shader(fs);
                }
                programs.insert(key, prog);
            }
        }

        // Fullscreen quad VAO/VBO (2 triangles, 6 vertices, xy positions).
        let vao = unsafe { gl.create_vertex_array().unwrap() };
        let vbo = unsafe { gl.create_buffer().unwrap() };
        let vertices: [f32; 12] = [
            -1.0, -1.0, 1.0, -1.0, 1.0, 1.0, //
            -1.0, -1.0, 1.0, 1.0, -1.0, 1.0,
        ];
        unsafe {
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                std::slice::from_raw_parts(
                    &vertices as *const f32 as *const u8,
                    std::mem::size_of_val(&vertices),
                ),
                glow::STATIC_DRAW,
            );
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 0, 0);
            gl.enable_vertex_attrib_array(0);
            gl.bind_vertex_array(None);
        }

        // Compile the blend shader (shared vertex + separate fragment).
        let blend_fs = compile_fragment(gl, BLEND_FRAGMENT);
        let blend_prog = link_program(gl, &vs, &blend_fs);
        unsafe {
            gl.delete_shader(blend_fs);
        }

        Self {
            programs,
            vao,
            vbo,
            vs,
            platform: CrtPlatform::Off,
            details: CrtDetails::Low,
            destruction: CrtDestruction::Low,
            intensities: CrtIntensities::default(),
            start_time: std::time::Instant::now(),
            temp_fbo: None,
            temp_tex: None,
            ghost_fbos: [None, None],
            ghost_texs: [None, None],
            ghost_read: 0,
            ghost_write: 1,
            burn_fbos: [None, None],
            burn_texs: [None, None],
            burn_read: 0,
            burn_write: 1,
            blend_prog,
            accum_w: 0,
            accum_h: 0,
        }
    }

    /// Update the video texture dimensions (called on each frame upload).
    /// Reserved for future use (e.g., resizing the CRT quad to match).
    #[allow(dead_code)]
    pub(crate) fn set_video_dims(&mut self, _w: u32, _h: u32) {}
    /// Current video dimensions.
    #[allow(dead_code)]
    pub(crate) fn video_dims(&self) -> (u32, u32) {
        (0, 0)
    }

    /// Render the CRT post-process pass within the given `rect`.
    /// `native_tex` is the glow native texture from egui's texture manager.
    ///
    /// When ghosting or burn-in is active, this performs a multi-pass
    /// pipeline:
    ///   Pass 1: CRT effects → off-screen temp FBO
    ///   Pass 2: Ghost blend → ghost accumulator FBO (ping-pong)
    ///   Pass 3: Burn-in max → burn FBO (ping-pong, permanent max)
    ///   Pass 4: Compose ghost + burn → screen
    ///
    /// When both are zero, the original single-pass directly to screen is used.
    pub(crate) fn paint(
        &mut self,
        gl: &glow::Context,
        rect: &egui::Rect,
        native_tex: glow::Texture,
        screen_height_px: f32,
    ) {
        if self.platform == CrtPlatform::Off {
            return;
        }

        let key = ShaderKey {
            platform: self.platform,
            details: self.details,
        };
        let Some(prog) = self.programs.get(&key).copied() else {
            return;
        };

        let vp_w = rect.width() as u32;
        let vp_h = rect.height() as u32;
        let ghost_slider = self.intensities.ghosting;
        let burn_strength = self.intensities.burn_in;
        // Remap ghosting slider (0.0–1.0) to mix factor for the shader.
        // At ghost=0: mix_factor=1.0 → mix(accum, current, 1.0) = current (no ghost)
        // At ghost=1: mix_factor=0.7 → mix(accum, current, 0.7) = 70% current + 30% ghost
        let ghost_mix = 1.0 - ghost_slider * 0.3;

        unsafe {
            // Save state (is_enabled is the correct query for capabilities).
            let prev_blend = gl.is_enabled(glow::BLEND);
            let prev_scissor = gl.is_enabled(glow::SCISSOR_TEST);
            let prev_depth = gl.is_enabled(glow::DEPTH_TEST);
            let prev_fbo = gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING) as u32;
            let prev_fbo_handle = std::num::NonZeroU32::new(prev_fbo).map(glow::NativeFramebuffer);

            // Disable blend, depth, scissor for our passes
            if prev_blend {
                gl.disable(glow::BLEND);
            }
            if prev_depth {
                gl.disable(glow::DEPTH_TEST);
            }
            if prev_scissor {
                gl.disable(glow::SCISSOR_TEST);
            }

            gl.bind_vertex_array(Some(self.vao));

            let needs_accum = ghost_slider > 0.001 || burn_strength > 0.001;

            if needs_accum {
                self.ensure_accum_size(gl, vp_w, vp_h);

                // ── Pass 1: render CRT effects to temp FBO ──
                gl.bind_framebuffer(glow::FRAMEBUFFER, self.temp_fbo);
                gl.viewport(0, 0, vp_w as i32, vp_h as i32);
                self.draw_crt(gl, prog, vp_w, vp_h, native_tex);

                // ── Pass 2: ghost blend → ghost_fbo[ghost_write] ──
                gl.bind_framebuffer(glow::FRAMEBUFFER, self.ghost_fbos[self.ghost_write]);
                gl.viewport(0, 0, vp_w as i32, vp_h as i32);
                self.draw_blend(
                    gl,
                    0, // u_mode = ghost (mix)
                    self.ghost_texs[self.ghost_read].unwrap(),
                    self.temp_tex.unwrap(),
                    ghost_mix,
                    0.0,
                );

                // ── Pass 3: burn-in max → burn_fbo[burn_write] ──
                if burn_strength > 0.001 {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, self.burn_fbos[self.burn_write]);
                    gl.viewport(0, 0, vp_w as i32, vp_h as i32);
                    self.draw_blend(
                        gl,
                        1, // u_mode = burn (max)
                        self.burn_texs[self.burn_read].unwrap(),
                        self.temp_tex.unwrap(),
                        0.0,
                        0.0,
                    );
                }

                // ── Pass 4: compose ghost + burn to screen ──
                // Render back to whatever framebuffer egui had bound.
                gl.bind_framebuffer(glow::FRAMEBUFFER, prev_fbo_handle);
                let vp_x = rect.min.x as i32;
                // OpenGL viewport origin is bottom-left; egui coords are top-down.
                let vp_y = (screen_height_px - rect.max.y) as i32;
                gl.viewport(vp_x, vp_y, vp_w as i32, vp_h as i32);
                if burn_strength > 0.001 {
                    // Composite: mix(ghost, burn, burn_strength)
                    self.draw_blend(
                        gl,
                        2, // u_mode = composite
                        self.ghost_texs[self.ghost_write].unwrap(),
                        self.burn_texs[self.burn_write].unwrap(),
                        0.0,
                        burn_strength,
                    );
                } else {
                    // No burn-in active, just copy ghost to screen
                    self.draw_blend(
                        gl,
                        0, // ghost mode = copy (ghost_factor=1 → out=current = ghost)
                        self.ghost_texs[self.ghost_read].unwrap(),
                        self.ghost_texs[self.ghost_write].unwrap(),
                        1.0, // ghost_factor=1 → mix(accum, ghost, 1) = ghost
                        0.0,
                    );
                }

                // Swap accum indices for next frame
                self.ghost_read = self.ghost_write;
                self.ghost_write = 1 - self.ghost_write;
                self.burn_read = self.burn_write;
                self.burn_write = 1 - self.burn_write;
            } else {
                // ── Single-pass: CRT directly to whatever framebuffer egui had bound ──
                gl.bind_framebuffer(glow::FRAMEBUFFER, prev_fbo_handle);
                let vp_x = rect.min.x as i32;
                // OpenGL viewport origin is bottom-left; egui coords are top-down.
                let vp_y = (screen_height_px - rect.max.y) as i32;
                gl.viewport(vp_x, vp_y, vp_w as i32, vp_h as i32);
                self.draw_crt(gl, prog, vp_w, vp_h, native_tex);
            }

            // Restore state
            if prev_blend {
                gl.enable(glow::BLEND);
            }
            if prev_depth {
                gl.enable(glow::DEPTH_TEST);
            }
            if prev_scissor {
                gl.enable(glow::SCISSOR_TEST);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, prev_fbo_handle);
            gl.use_program(None);
            gl.bind_vertex_array(None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }

    /// Destroy all GPU resources.
    #[allow(dead_code)]
    pub(crate) fn destroy(&mut self, gl: &glow::Context) {
        unsafe {
            for prog in self.programs.values() {
                gl.delete_program(*prog);
            }
            gl.delete_shader(self.vs);
            gl.delete_program(self.blend_prog);
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
            // Destroy FBOs and textures
            self.destroy_fbos(gl);
        }
    }

    fn destroy_fbos(&mut self, gl: &glow::Context) {
        unsafe {
            for i in 0..2 {
                if let Some(fbo) = self.ghost_fbos[i] {
                    gl.delete_framebuffer(fbo);
                }
                if let Some(tex) = self.ghost_texs[i] {
                    gl.delete_texture(tex);
                }
                if let Some(fbo) = self.burn_fbos[i] {
                    gl.delete_framebuffer(fbo);
                }
                if let Some(tex) = self.burn_texs[i] {
                    gl.delete_texture(tex);
                }
            }
            if let Some(fbo) = self.temp_fbo {
                gl.delete_framebuffer(fbo);
            }
            if let Some(tex) = self.temp_tex {
                gl.delete_texture(tex);
            }
        }
        self.temp_fbo = None;
        self.temp_tex = None;
        self.ghost_fbos = [None, None];
        self.ghost_texs = [None, None];
        self.burn_fbos = [None, None];
        self.burn_texs = [None, None];
        self.accum_w = 0;
        self.accum_h = 0;
    }

    /// Create or resize all accumulator FBOs to match `(w, h)`.
    fn ensure_accum_size(&mut self, gl: &glow::Context, w: u32, h: u32) {
        if w == self.accum_w && h == self.accum_h {
            return;
        }

        // Save the currently bound FBO before destroying old resources so
        // we can restore it afterwards instead of leaving the default
        // framebuffer bound.
        let prev_fbo = unsafe { gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING) as u32 };
        let prev_fbo_handle = std::num::NonZeroU32::new(prev_fbo).map(glow::NativeFramebuffer);

        // Destroy old resources if any.
        self.destroy_fbos(gl);

        unsafe {
            let make_tex = || -> glow::Texture {
                let tex = gl.create_texture().unwrap();
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    w as i32,
                    h as i32,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(None),
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    glow::NEAREST as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MAG_FILTER,
                    glow::NEAREST as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_WRAP_S,
                    glow::CLAMP_TO_EDGE as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_WRAP_T,
                    glow::CLAMP_TO_EDGE as i32,
                );
                // Clear texture to black so first-frame reads are predictable
                let prev_unpack = gl.get_parameter_i32(glow::UNPACK_ALIGNMENT);
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                let clear_pixels = vec![0u8; (w * h * 4) as usize];
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(clear_pixels.as_slice())),
                );
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, prev_unpack);
                gl.bind_texture(glow::TEXTURE_2D, None);
                tex
            };

            // Temp texture (CRT output buffer)
            let temp_tex = make_tex();
            let temp_fbo = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(temp_fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(temp_tex),
                0,
            );
            self.temp_tex = Some(temp_tex);
            self.temp_fbo = Some(temp_fbo);

            // Ghost accumulator FBOs (ping-pong)
            for i in 0..2 {
                let tex = make_tex();
                let fbo = gl.create_framebuffer().unwrap();
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(tex),
                    0,
                );
                self.ghost_texs[i] = Some(tex);
                self.ghost_fbos[i] = Some(fbo);
            }

            // Burn-in accumulator FBOs (ping-pong)
            for i in 0..2 {
                let tex = make_tex();
                let fbo = gl.create_framebuffer().unwrap();
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(tex),
                    0,
                );
                self.burn_texs[i] = Some(tex);
                self.burn_fbos[i] = Some(fbo);
            }

            gl.bind_framebuffer(glow::FRAMEBUFFER, prev_fbo_handle);
        }
        self.accum_w = w;
        self.accum_h = h;
        self.ghost_read = 0;
        self.ghost_write = 1;
        self.burn_read = 0;
        self.burn_write = 1;
    }

    /// Draw the CRT shader pass into the currently bound framebuffer.
    unsafe fn draw_crt(
        &self,
        gl: &glow::Context,
        prog: glow::Program,
        w: u32,
        h: u32,
        native_tex: glow::Texture,
    ) {
        gl.use_program(Some(prog));
        gl.uniform_2_f32(
            gl.get_uniform_location(prog, "u_resolution").as_ref(),
            w as f32,
            h as f32,
        );
        let elapsed = self.start_time.elapsed().as_secs_f64() as f32;
        gl.uniform_1_f32(gl.get_uniform_location(prog, "u_time").as_ref(), elapsed);
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_details").as_ref(),
            self.details.factor(),
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_destruction").as_ref(),
            self.destruction.factor(),
        );
        let i = &self.intensities;
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_scanline_strength")
                .as_ref(),
            i.scanline,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_bloom_strength").as_ref(),
            i.bloom,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_noise_strength").as_ref(),
            i.noise,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_flicker_strength").as_ref(),
            i.flicker,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_vignette_strength")
                .as_ref(),
            i.vignette,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_chromatic_strength")
                .as_ref(),
            i.chromatic,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_phosphor_strength")
                .as_ref(),
            i.phosphor,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_warp_strength").as_ref(),
            i.warp,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_color_drift").as_ref(),
            i.color_drift,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(prog, "u_artifact_strength")
                .as_ref(),
            i.artifacts_composite,
        );
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(native_tex));
        gl.uniform_1_i32(gl.get_uniform_location(prog, "u_texture").as_ref(), 0);
        gl.draw_arrays(glow::TRIANGLES, 0, 6);
    }

    /// Draw the blend shader pass into the currently bound framebuffer.
    /// Samples `accum_tex` and `current_tex`, outputs the blended result.
    unsafe fn draw_blend(
        &self,
        gl: &glow::Context,
        mode: i32,
        accum_tex: glow::Texture,
        current_tex: glow::Texture,
        ghost_factor: f32,
        burn_strength: f32,
    ) {
        gl.use_program(Some(self.blend_prog));
        gl.uniform_1_i32(
            gl.get_uniform_location(self.blend_prog, "u_mode").as_ref(),
            mode,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(self.blend_prog, "u_ghost_factor")
                .as_ref(),
            ghost_factor,
        );
        gl.uniform_1_f32(
            gl.get_uniform_location(self.blend_prog, "u_burn_strength")
                .as_ref(),
            burn_strength,
        );
        // Texture unit 0: accum (previous ghost or burn texture)
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(accum_tex));
        gl.uniform_1_i32(
            gl.get_uniform_location(self.blend_prog, "u_accum").as_ref(),
            0,
        );
        // Texture unit 1: current (CRT output or ghost output)
        gl.active_texture(glow::TEXTURE1);
        gl.bind_texture(glow::TEXTURE_2D, Some(current_tex));
        gl.uniform_1_i32(
            gl.get_uniform_location(self.blend_prog, "u_current")
                .as_ref(),
            1,
        );
        gl.draw_arrays(glow::TRIANGLES, 0, 6);
    }

    /// True when the CRT effect is active (not off).
    pub(crate) fn is_active(&self) -> bool {
        self.platform != CrtPlatform::Off
    }
}

// ── shader compilation helpers ─────────────────────────────────────────────

fn build_fragment_source(platform: CrtPlatform, details: CrtDetails) -> String {
    let platform_def = match platform {
        CrtPlatform::MsDos => {
            "#define PLATFORM_MSDOS 1\n#define PLATFORM_AMIGA 0\n#define PLATFORM_C64 0\n"
        }
        CrtPlatform::Amiga => {
            "#define PLATFORM_MSDOS 0\n#define PLATFORM_AMIGA 1\n#define PLATFORM_C64 0\n"
        }
        CrtPlatform::C64 => {
            "#define PLATFORM_MSDOS 0\n#define PLATFORM_AMIGA 0\n#define PLATFORM_C64 1\n"
        }
        CrtPlatform::Off => unreachable!(), // Off uses no shader
    };

    let details_def = match details {
        CrtDetails::Low => {
            "#define DETAILS_LOW 1\n#define DETAILS_MEDIUM 0\n#define DETAILS_HIGH 0\n"
        }
        CrtDetails::Medium => {
            "#define DETAILS_LOW 0\n#define DETAILS_MEDIUM 1\n#define DETAILS_HIGH 0\n"
        }
        CrtDetails::High => {
            "#define DETAILS_LOW 0\n#define DETAILS_MEDIUM 0\n#define DETAILS_HIGH 1\n"
        }
    };

    format!("{}\n{}\n{}", platform_def, details_def, CRT_FRAGMENT)
}

fn compile_vertex(gl: &glow::Context, source: &str) -> glow::Shader {
    unsafe {
        let shader = gl.create_shader(glow::VERTEX_SHADER).unwrap();
        gl.shader_source(shader, source);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            panic!("CRT vertex shader compile error: {log}");
        }
        shader
    }
}

fn compile_fragment(gl: &glow::Context, source: &str) -> glow::Shader {
    unsafe {
        let shader = gl.create_shader(glow::FRAGMENT_SHADER).unwrap();
        gl.shader_source(shader, source);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            panic!("CRT fragment shader compile error: {log}");
        }
        shader
    }
}

fn link_program(gl: &glow::Context, vs: &glow::Shader, fs: &glow::Shader) -> glow::Program {
    unsafe {
        let prog = gl.create_program().unwrap();
        gl.attach_shader(prog, *vs);
        gl.attach_shader(prog, *fs);
        gl.link_program(prog);
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            panic!("CRT program link error: {log}");
        }
        prog
    }
}

// ── egui PaintCallback helper ──────────────────────────────────────────────

/// Build an `egui::PaintCallback` that renders the CRT effect over the video
/// area. The CRT renderer is lazily initialised on the first callback call
/// since the glow context is only available inside the callback.
///
/// `clip_rect` is the video area in egui logical points; the actual viewport
/// in physical pixels is taken from `PaintCallbackInfo::clip_rect` at render
/// time (handles HiDPI scaling correctly).
pub(crate) fn build_crt_callback(
    clip_rect: egui::Rect,
    crt: &std::sync::Arc<std::sync::Mutex<(CrtPlatform, Option<CrtRenderer>)>>,
    egui_texture_id: egui::TextureId,
) -> Option<egui::PaintCallback> {
    let crt_arc = crt.clone();
    Some(egui::PaintCallback {
        rect: clip_rect,
        callback: std::sync::Arc::new(egui_glow::CallbackFn::new(Box::new(
            move |info: egui::epaint::PaintCallbackInfo, painter: &egui_glow::Painter| {
                let gl: &glow::Context = painter.gl();
                // Lazily initialise the CRT renderer on first callback.
                // Use the requested platform from the tuple to avoid
                // creating the renderer with Off when the keyboard
                // handler has already set a platform.
                {
                    let mut guard = crt_arc.lock().unwrap();
                    if guard.1.is_none() {
                        let mut renderer = CrtRenderer::new(gl);
                        renderer.platform = guard.0;
                        guard.1 = Some(renderer);
                    }
                }
                let mut guard = crt_arc.lock().unwrap();
                if let Some(ref mut crt) = guard.1 {
                    if crt.is_active() {
                        // Use clip_rect from PaintCallbackInfo — it is
                        // already in physical pixels (HiDPI-safe).
                        let pixel_rect = info.clip_rect;
                        // Look up the glow native texture from egui's texture manager.
                        if let Some(native_tex) = painter.texture(egui_texture_id) {
                            crt.paint(gl, &pixel_rect, native_tex, info.screen_size_px[1] as f32);
                        }
                    }
                }
            },
        ))),
    })
}

// Note: eframe 0.35 provides `egui_glow` types through eframe's re-exports.
// The `egui_glow::CallbackFn` type is available via `eframe::egui_glow` or
// as a separate crate. We rely on `eframe::egui_glow` being available.
