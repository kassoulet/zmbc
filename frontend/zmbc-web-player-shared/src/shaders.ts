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

  // Scanline effect — darkens alternate rows only, never brightens: the
  // sine is remapped to [0,1] and multiplied down, so rows at the peak
  // stay at full brightness and only the trough rows dim. (The old
  // color.rgb -= sin(...) oscillated both ways, brightening half the rows
  // and clipping on white.)
  float line = 0.5 + 0.5 * sin(gl_FragCoord.y * 1.5);
  color.rgb *= 1.0 - 0.08 * line;

  // Vignette — darkens the CORNERS only. The edges must ascend
  // (0.3 → 0.6) so the centre stays at full brightness; the old reversed
  // order darkened the middle of the screen to 70% everywhere.
  float vignette = smoothstep(0.3, 0.6, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.85, vignette);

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

  // Shadow mask: every 3rd pixel is a different phosphor color.
  // Triad pattern repeats every 3 pixels horizontally, 1 pixel vertically.
  int x = int(mod(pos.x, 3.0));
  int y = int(mod(pos.y, 2.0));

  // Offset the mask pattern every other row for a delta-nabla layout.
  int offset = y;
  int slot = (x + offset) % 3;

  // Phosphor triad, brightness-preserving: the three slots average ~1.0
  // per channel ((1.6 + 0.7 + 0.7) / 3 = 1.0), so the mask tints the
  // picture without dimming it (the old (1.2, 0.5, 0.5) averaged 0.73×).
  if (slot == 0) { color.r *= 1.6; color.g *= 0.7; color.b *= 0.7; }
  if (slot == 1) { color.r *= 0.7; color.g *= 1.6; color.b *= 0.7; }
  if (slot == 2) { color.r *= 0.7; color.g *= 0.7; color.b *= 1.6; }

  // Scanlines — darken only, never brighten.
  float scanline = 0.5 + 0.5 * sin(pos.y * 1.2);
  color.rgb *= 1.0 - 0.08 * scanline;

  // Vignette — corners only (ascending edges keep the centre full).
  float vignette = smoothstep(0.3, 0.6, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.85, vignette);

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

  // Vertical RGB phosphor stripes (aperture grille).
  int stripe = int(mod(pos.x, 3.0));

  // Thin dark lines BETWEEN stripes: edge is the distance to the nearest
  // stripe centre (0 at the centres, 0.5 at the boundaries), so grilleMask
  // peaks at the boundaries — the dark line sits between the stripes. (The
  // old code multiplied the STRIPE CENTRES down instead.)
  float edge = min(min(abs(mod(pos.x, 3.0) - 0.5),
                       abs(mod(pos.x, 3.0) - 1.5)),
                       abs(mod(pos.x, 3.0) - 2.5));
  float grilleMask = smoothstep(0.0, 0.15, edge);
  color.rgb *= 1.0 - 0.25 * grilleMask;

  // Brightness-preserving stripes: (1.6 + 0.7 + 0.7) / 3 = 1.0.
  if (stripe == 0) color.rgb *= vec3(1.6, 0.7, 0.7);
  if (stripe == 1) color.rgb *= vec3(0.7, 1.6, 0.7);
  if (stripe == 2) color.rgb *= vec3(0.7, 0.7, 1.6);

  // Scanlines — darken only, never brighten.
  float scanline = 0.5 + 0.5 * sin(pos.y * 1.3);
  color.rgb *= 1.0 - 0.06 * scanline;

  // Vignette — corners only (ascending edges keep the centre full).
  float vignette = smoothstep(0.3, 0.6, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.85, vignette);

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

  // Phosphor dot pattern: each pixel is a colored dot with a dark surround.
  vec2 cell = floor(pos / 2.0);
  int cx = int(mod(cell.x, 3.0));
  int cy = int(mod(cell.y, 2.0));

  // Dot position within the 2x2 cell: 1 at the dot centre, 0 at the cell
  // corners (the old 0.95/0.75 thresholds made dot ≈ 1 everywhere, so the
  // "dark surround" never appeared and the whole frame got the 0.55 base).
  vec2 sub = mod(pos, 2.0) - 0.5;
  float dot = smoothstep(0.5, 0.2, length(sub));

  // RGB phosphor colors — brightness-preserving triads ((1.6+0.7+0.7)/3 = 1).
  vec3 phosphor;
  if (cy == 0) {
    if (cx == 0) phosphor = vec3(1.6, 0.7, 0.7);
    if (cx == 1) phosphor = vec3(0.7, 1.6, 0.7);
    if (cx == 2) phosphor = vec3(0.7, 0.7, 1.6);
  } else {
    // Offset pattern for second row
    if (cx == 0) phosphor = vec3(0.7, 0.7, 1.6);
    if (cx == 1) phosphor = vec3(1.6, 0.7, 0.7);
    if (cx == 2) phosphor = vec3(0.7, 1.6, 0.7);
  }

  // Dots glow toward the phosphor colour, the surround sits at 0.85.
  color.rgb *= mix(vec3(0.85), phosphor, dot * 0.7);

  // Scanlines — darken only, never brighten.
  float scanline = 0.5 + 0.5 * sin(pos.y * 1.4);
  color.rgb *= 1.0 - 0.06 * scanline;

  // Vignette — corners only (ascending edges keep the centre full).
  float vignette = smoothstep(0.3, 0.6, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.85, vignette);

  outColor = color;
}
`;

/** Available CRT presets. */
export const CRT_PRESETS = ["off", "scanline", "shadow-mask", "aperture-grille", "phosphor-rgb"] as const;
export type CRTPreset = (typeof CRT_PRESETS)[number];

// ── Scaling modes ──────────────────────────────────────────────────────

/** Available viewport scaling modes — `two-pass` (Sharp Bilinear) is listed
 *  first so it is the default <option> in the player's scaling <select>
 *  before the saved preference is applied. */
export const SCALING_MODES = ["two-pass", "padding"] as const;
export type ScalingMode = (typeof SCALING_MODES)[number];

/** Short labels for the scaling-mode toggle — the watch player displays
 *  ONLY the selected method in brackets, e.g. `[Integer Scaling]`. */
export function scalingModeLabel(mode: ScalingMode): string {
  switch (mode) {
    case "padding":  return "Integer Scaling";
    case "two-pass": return "Sharp Bilinear";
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

// ── Scaling: sharp bilinear (integer scale, then bilinear) ────────────
//
// The classic "sharp bilinear" algorithm: the source is integer-scaled with
// nearest-neighbour sampling (crisp pixel blocks), then that intermediate
// image is bilinear-scaled to fill the viewport. Inside an integer block the
// four taps collapse to the same texel (flat colour); across block
// boundaries the fractional blend smooths the seam, which is ~1 output pixel
// wide. Both steps happen in one pass by mapping each output pixel into the
// intermediate grid.
//
// `scaling.ts` mirrors this in TypeScript and is what the pixel-level tests
// exercise (a mock GL context cannot evaluate GLSL) — keep the two in step.

export const SCALING_TWOPASS_FRAGMENT = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;
uniform vec2 u_videoSize;   // source (texture) dimensions
uniform vec2 u_canvasSize;  // output (canvas) dimensions

/** Sharp-bilinear tap at continuous intermediate-space position 'ipos'
 *  (intermediate texel centres at n + 0.5). */
vec4 sharpSample(vec2 ipos, vec2 intermediate, float s) {
  // Clamp the POSITION, then split it — never clamp 'base' while taking the
  // fraction from the unclamped value. That decoupled the two: 'ipos' is
  // negative at the first pixel whenever the canvas exceeds the intermediate
  // image, so the wrapped fract() survived the clamp and the leftmost column
  // blended ~90% of texel 1 at fill scales in [1,2).
  vec2 p    = clamp(ipos, vec2(0.0), intermediate - 1.0);
  vec2 base = floor(p);
  vec2 f    = p - base;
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
  return mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}

void main() {
  float s = max(floor(min(u_canvasSize.x / u_videoSize.x, u_canvasSize.y / u_videoSize.y)), 1.0);
  vec2 intermediate = u_videoSize * s;
  outColor = sharpSample(v_uv * intermediate - 0.5, intermediate, s);
}
`;

/** Map a scaling mode to its fragment shader source. */
export function scalingFragmentShader(mode: ScalingMode): string | null {
  switch (mode) {
    case "two-pass": return SCALING_TWOPASS_FRAGMENT;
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
