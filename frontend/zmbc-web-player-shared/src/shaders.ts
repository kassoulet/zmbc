/**
 * WebGL fragment shaders for the ZMBC player.
 */

/** Nearest-neighbor texture sampling — no interpolation, pure pixel edges.
 *  Forwards the texcoord attribute into `v_uv`, the varying every fragment
 *  shader in this module reads (CRT, scaling, and nearest alike). The
 *  renderer also pairs this vertex with the scaling fragment shaders for
 *  the direct (no-CRT) scaling draw — the varying name MUST stay `v_uv`
 *  or the program fails to link (GLSL ES 3.00 interface matching). */
export const NEAREST_VERTEX = `#version 300 es
in vec2 a_pos;
in vec2 a_tex;
out vec2 v_uv;
void main() {
  gl_Position = vec4(a_pos, 0.0, 1.0);
  v_uv = a_tex;
}
`;

export const NEAREST_FRAGMENT = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;
void main() {
  outColor = texture(u_texture, v_uv);
}
`;

/** CRT full-screen pass vertex shader (shared by all presets).
 *  Flips Y in the UV mapping to match the texcoord convention used by
 *  the main render pass (bottom-of-screen → top-of-texture), compensating
 *  for WebGL's bottom-to-top pixel upload order. Without this flip the
 *  CRT pass renders the video frame inverted. */
export const CRT_VERTEX = `#version 300 es
in vec2 a_pos;
out vec2 v_uv;
void main() {
  gl_Position = vec4(a_pos, 0.0, 1.0);
  v_uv = a_pos * vec2(0.5, -0.5) + 0.5;
}
`;

// ── CRT preset: Scanlines + vignette (original) ──────────────────────

export const CRT_SCANLINE = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;

void main() {
  vec4 color = texture(u_texture, v_uv);

  // Scanline effect
  float line = sin(gl_FragCoord.y * 1.5) * 0.05;
  color.rgb -= line;

  // Vignette
  float vignette = smoothstep(0.6, 0.3, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.7, vignette);

  outColor = color;
}
`;

// ── CRT preset: Shadow mask (RGB phosphor triad grid) ────────────────

export const CRT_SHADOW_MASK = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;

void main() {
  vec4 color = texture(u_texture, v_uv);
  vec2 pos = gl_FragCoord.xy;

  // Shadow mask: every 3rd pixel is a different phosphor color
  // Triad pattern repeats every 3 pixels horizontally, 1 pixel vertically
  float mask = 1.0;
  int x = int(mod(pos.x, 3.0));
  int y = int(mod(pos.y, 2.0));

  // Offset the mask pattern every other row for a delta-nabla layout
  int offset = y;
  int slot = (x + offset) % 3;

  // Darker gaps between phosphor dots
  float gap = 0.6;
  if (slot == 0) { color.r *= 1.2; color.g *= 0.5; color.b *= 0.5; }
  if (slot == 1) { color.r *= 0.5; color.g *= 1.2; color.b *= 0.5; }
  if (slot == 2) { color.r *= 0.5; color.g *= 0.5; color.b *= 1.2; }

  // Scanlines
  float scanline = sin(pos.y * 1.2) * 0.08;
  color.rgb -= scanline;

  // Vignette
  float vignette = smoothstep(0.65, 0.25, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.6, vignette);

  outColor = color;
}
`;

// ── CRT preset: Aperture grille (Sony Trinitron vertical stripes) ────

export const CRT_APERTURE_GRILLE = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;

void main() {
  vec4 color = texture(u_texture, v_uv);
  vec2 pos = gl_FragCoord.xy;

  // Vertical RGB phosphor stripes (aperture grille)
  int stripe = int(mod(pos.x, 3.0));

  // Thin dark lines between stripes: compute distance to nearest stripe center
  float edge = min(min(abs(mod(pos.x, 3.0) - 0.5),
                       abs(mod(pos.x, 3.0) - 1.5)),
                       abs(mod(pos.x, 3.0) - 2.5));
  float grilleMask = smoothstep(0.0, 0.15, edge);

  if (stripe == 0) color.rgb *= vec3(1.15, 0.55, 0.55);
  if (stripe == 1) color.rgb *= vec3(0.55, 1.15, 0.55);
  if (stripe == 2) color.rgb *= vec3(0.55, 0.55, 1.15);

  color.rgb *= 0.65 + 0.35 * grilleMask;

  // Scanlines
  float scanline = sin(pos.y * 1.3) * 0.06;
  color.rgb -= scanline;

  // Vignette
  float vignette = smoothstep(0.65, 0.25, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.6, vignette);

  outColor = color;
}
`;

// ── CRT preset: Phosphor RGB (glowing phosphor dots) ─────────────────

export const CRT_PHOSPHOR_RGB = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;

void main() {
  vec4 color = texture(u_texture, v_uv);
  vec2 pos = gl_FragCoord.xy;

  // Phosphor dot pattern: each pixel is a colored dot with a dark surround
  vec2 cell = floor(pos / 2.0);
  int cx = int(mod(cell.x, 3.0));
  int cy = int(mod(cell.y, 2.0));

  // Dot position within 2x2 cell
  vec2 sub = mod(pos, 2.0) - 0.5;
  float dot = smoothstep(0.95, 0.75, length(sub));

  // RGB phosphor colors
  vec3 phosphor;
  if (cy == 0) {
    if (cx == 0) phosphor = vec3(1.3, 0.4, 0.4);
    if (cx == 1) phosphor = vec3(0.4, 1.3, 0.4);
    if (cx == 2) phosphor = vec3(0.4, 0.4, 1.3);
  } else {
    // Offset pattern for second row
    if (cx == 0) phosphor = vec3(0.4, 0.4, 1.3);
    if (cx == 1) phosphor = vec3(1.3, 0.4, 0.4);
    if (cx == 2) phosphor = vec3(0.4, 1.3, 0.4);
  }

  color.rgb *= mix(vec3(0.55), phosphor, dot * 0.5);

  // Scanlines
  float scanline = sin(pos.y * 1.4) * 0.06;
  color.rgb -= scanline;

  // Vignette
  float vignette = smoothstep(0.65, 0.25, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.55, vignette);

  outColor = color;
}
`;

/** Available CRT presets. */
export const CRT_PRESETS = ["off", "scanline", "shadow-mask", "aperture-grille", "phosphor-rgb"] as const;
export type CRTPreset = (typeof CRT_PRESETS)[number];

// ── Scaling modes ──────────────────────────────────────────────────────

/** Available viewport scaling modes. */
export const SCALING_MODES = ["padding", "two-pass", "subpixel"] as const;
export type ScalingMode = (typeof SCALING_MODES)[number];

/** Human-readable labels for the scaling-mode selector. */
export function scalingModeLabel(mode: ScalingMode): string {
  switch (mode) {
    case "padding":  return "Padding (crisp)";
    case "two-pass": return "Integer + Smooth";
    case "subpixel": return "Subpixel Grid AA (Sharp Bilinear)";
  }
}

/** Fullscreen-quad vertex shader WITHOUT the Y flip. Used when rendering
 *  the video into an offscreen framebuffer: the FBO texture ends up with
 *  row 0 = image top (the same orientation a direct `texImage2D` upload
 *  has), so downstream passes that sample it with [`CRT_VERTEX`] render
 *  right-side up. With the flipped mapping the FBO would be inverted. */
export const NOFLIP_VERTEX = `#version 300 es
in vec2 a_pos;
out vec2 v_uv;
void main() {
  gl_Position = vec4(a_pos, 0.0, 1.0);
  v_uv = a_pos * vec2(0.5, 0.5) + 0.5;
}
`;

// ── Scaling: two-pass (integer scale, then bilinear) ──────────────────
//
// Classic emulator "smooth" mode: the source is first integer-scaled with
// nearest-neighbour sampling (crisp pixel blocks), then that intermediate
// image is bilinear-scaled to fill the viewport. Inside an integer block
// the four taps collapse to the same texel (flat colour); across block
// boundaries the fractional blend smooths the seam. Computed in one pass
// by mapping each output pixel into the intermediate grid and bilinear-
// blending its neighbouring source texels.

export const SCALING_TWOPASS_FRAGMENT = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;
uniform vec2 u_videoSize;   // source (texture) dimensions
uniform vec2 u_canvasSize;  // output (canvas) dimensions
void main() {
  float s = max(floor(min(u_canvasSize.x / u_videoSize.x, u_canvasSize.y / u_videoSize.y)), 1.0);
  vec2 intermediate = u_videoSize * s;
  // Position in intermediate texel space (texel centres at n + 0.5).
  vec2 ipos = v_uv * intermediate - 0.5;
  vec2 base = clamp(floor(ipos), vec2(0.0), intermediate - 1.0);
  vec2 f = fract(ipos);
  // Source texels behind the four intermediate neighbours (nearest within
  // an integer block, i.e. floor(i / s)).
  vec2 b0 = floor(base / s);
  vec2 b1 = floor(min(base + 1.0, intermediate - 1.0) / s);
  vec2 t00 = (b0 + 0.5) / u_videoSize;
  vec2 t10 = (vec2(b1.x, b0.y) + 0.5) / u_videoSize;
  vec2 t01 = (vec2(b0.x, b1.y) + 0.5) / u_videoSize;
  vec2 t11 = (b1 + 0.5) / u_videoSize;
  vec4 c00 = texture(u_texture, t00);
  vec4 c10 = texture(u_texture, t10);
  vec4 c01 = texture(u_texture, t01);
  vec4 c11 = texture(u_texture, t11);
  outColor = mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}
`;

// ── Scaling: subpixel grid anti-aliasing ───────────────────────────────
//
// Same integer-grid base as the two-pass mode, but the R and B channels
// sample 1/3 of a SOURCE texel to the left/right of the green channel
// (LCD-subpixel / ClearType-style rendering). Horizontal detail is
// resolved at subpixel precision instead of being blurred across the
// whole pixel, at the cost of faint colour fringing that the eye
// averages out at a distance.

export const SCALING_SUBPIXEL_FRAGMENT = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;
uniform vec2 u_videoSize;
uniform vec2 u_canvasSize;

/** Bilinear blend over the integer-scaled grid at intermediate-space
 *  fraction (fx, fy) around texel-space position 'base'. */
vec4 gridSample(float fx, float fy, vec2 base, vec2 intermediate, float s) {
  vec2 b0 = floor(base / s);
  vec2 b1 = floor(min(base + 1.0, intermediate - 1.0) / s);
  vec2 t00 = (b0 + 0.5) / u_videoSize;
  vec2 t10 = (vec2(b1.x, b0.y) + 0.5) / u_videoSize;
  vec2 t01 = (vec2(b0.x, b1.y) + 0.5) / u_videoSize;
  vec2 t11 = (b1 + 0.5) / u_videoSize;
  vec4 c00 = texture(u_texture, t00);
  vec4 c10 = texture(u_texture, t10);
  vec4 c01 = texture(u_texture, t01);
  vec4 c11 = texture(u_texture, t11);
  return mix(mix(c00, c10, fx), mix(c01, c11, fx), fy);
}

void main() {
  float s = max(floor(min(u_canvasSize.x / u_videoSize.x, u_canvasSize.y / u_videoSize.y)), 1.0);
  vec2 intermediate = u_videoSize * s;
  vec2 ipos = v_uv * intermediate - 0.5;
  vec2 base = clamp(floor(ipos), vec2(0.0), intermediate - 1.0);
  vec2 f = fract(ipos);

  // 1/3 of a SOURCE texel in intermediate-texel units (1 source texel = s
  // intermediate texels). Shift the sampled grid position rather than the
  // blend fraction: inside a block, the R channel then lands on the source
  // texel one position to the left and B one to the right, giving true
  // LCD-subpixel sampling of three adjacent source texels at any scale.
  float third = s / 3.0;
  vec2 baseR = clamp(base - vec2(third, 0.0), vec2(0.0), intermediate - 1.0);
  vec2 baseB = clamp(base + vec2(third, 0.0), vec2(0.0), intermediate - 1.0);

  vec4 r = gridSample(f.x, f.y, baseR, intermediate, s);
  vec4 g = gridSample(f.x, f.y, base, intermediate, s);
  vec4 b = gridSample(f.x, f.y, baseB, intermediate, s);
  outColor = vec4(r.r, g.g, b.b, g.a);
}
`;

/** Map a scaling mode to its fragment shader source. */
export function scalingFragmentShader(mode: ScalingMode): string | null {
  switch (mode) {
    case "two-pass": return SCALING_TWOPASS_FRAGMENT;
    case "subpixel": return SCALING_SUBPIXEL_FRAGMENT;
    default:         return null; // padding = NEAREST_FRAGMENT
  }
}


/** Map preset name to fragment shader source. */
export function crtFragmentShader(preset: CRTPreset): string | null {
  switch (preset) {
    case "scanline":        return CRT_SCANLINE;
    case "shadow-mask":     return CRT_SHADOW_MASK;
    case "aperture-grille": return CRT_APERTURE_GRILLE;
    case "phosphor-rgb":    return CRT_PHOSPHOR_RGB;
    default:                return null;
  }
}
