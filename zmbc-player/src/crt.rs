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
    pub(crate) fn paint(&self, gl: &glow::Context, rect: &egui::Rect, native_tex: glow::Texture) {
        if self.platform == CrtPlatform::Off {
            return;
        }

        let key = ShaderKey {
            platform: self.platform,
            details: self.details,
        };
        let Some(prog) = self.programs.get(&key) else {
            return;
        };

        unsafe {
            // Save state
            let prev_blend = gl.get_parameter_i32(glow::BLEND);
            let prev_scissor = gl.get_parameter_i32(glow::SCISSOR_TEST);
            let prev_depth = gl.get_parameter_i32(glow::DEPTH_TEST);

            // Set up
            gl.use_program(Some(*prog));
            gl.bind_vertex_array(Some(self.vao));

            // Viewport = rect in screen coords
            let vp_x = rect.min.x as i32;
            let vp_y = rect.min.y as i32;
            let vp_w = rect.width() as i32;
            let vp_h = rect.height() as i32;
            gl.viewport(vp_x, vp_y, vp_w, vp_h);

            // Disable blending, depth, scissor for the CRT pass
            if prev_blend != 0 {
                gl.disable(glow::BLEND);
            }
            if prev_depth != 0 {
                gl.disable(glow::DEPTH_TEST);
            }
            if prev_scissor != 0 {
                gl.disable(glow::SCISSOR_TEST);
            }

            // Set uniforms
            gl.uniform_2_f32(
                gl.get_uniform_location(*prog, "u_resolution").as_ref(),
                vp_w as f32,
                vp_h as f32,
            );
            let elapsed = self.start_time.elapsed().as_secs_f64() as f32;
            gl.uniform_1_f32(gl.get_uniform_location(*prog, "u_time").as_ref(), elapsed);
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_details").as_ref(),
                self.details.factor(),
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_destruction").as_ref(),
                self.destruction.factor(),
            );
            // Per-effect intensity sliders
            let i = &self.intensities;
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_scanline_strength")
                    .as_ref(),
                i.scanline,
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_bloom_strength").as_ref(),
                i.bloom,
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_noise_strength").as_ref(),
                i.noise,
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_flicker_strength")
                    .as_ref(),
                i.flicker,
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_vignette_strength")
                    .as_ref(),
                i.vignette,
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_chromatic_strength")
                    .as_ref(),
                i.chromatic,
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_phosphor_strength")
                    .as_ref(),
                i.phosphor,
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_warp_strength").as_ref(),
                i.warp,
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_color_drift").as_ref(),
                i.color_drift,
            );
            gl.uniform_1_f32(
                gl.get_uniform_location(*prog, "u_artifact_strength")
                    .as_ref(),
                i.artifacts_composite,
            );

            // Bind the video texture to texture unit 0
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(native_tex));
            gl.uniform_1_i32(
                gl.get_uniform_location(*prog, "u_texture").as_ref(),
                0, // texture unit index
            );

            // Draw
            gl.draw_arrays(glow::TRIANGLES, 0, 6);

            // Restore state (skip VAO/program — egui re-binds them
            // each frame before its next draw call).
            if prev_blend != 0 {
                gl.enable(glow::BLEND);
            }
            if prev_depth != 0 {
                gl.enable(glow::DEPTH_TEST);
            }
            if prev_scissor != 0 {
                gl.enable(glow::SCISSOR_TEST);
            }
        }
    }

    /// Destroy all GPU resources. Call from `App::on_exit`.
    /// Note: currently unused since `eframe::App::on_exit` in 0.35
    /// doesn't provide the glow context. Resources are freed when
    /// the GL context is destroyed.
    #[allow(dead_code)]
    pub(crate) fn destroy(&self, gl: &glow::Context) {
        unsafe {
            for prog in self.programs.values() {
                gl.delete_program(*prog);
            }
            gl.delete_shader(self.vs);
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
        }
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
                let guard = crt_arc.lock().unwrap();
                if let Some(ref crt) = guard.1 {
                    if crt.is_active() {
                        // Use clip_rect from PaintCallbackInfo — it is
                        // already in physical pixels (HiDPI-safe).
                        let pixel_rect = info.clip_rect;
                        // Look up the glow native texture from egui's texture manager.
                        if let Some(native_tex) = painter.texture(egui_texture_id) {
                            crt.paint(gl, &pixel_rect, native_tex);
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
