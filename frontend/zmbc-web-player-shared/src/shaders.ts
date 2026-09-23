/**
 * WebGL shaders for the ZMBC player: scaling (nearest / sharp bilinear /
 * smooth) and the "CRT" tier (one parametric source-space shader, see
 * [`CRT_LITE_FRAGMENT`]). The heavier "CRT Deluxe" tier lives in
 * `crt-deluxe.ts`.
 */

/** Nearest-neighbor texture sampling — no interpolation, pure pixel edges.
 *  Forwards the texcoord attribute into `v_uv`, the varying every fragment
 *  shader in this module reads (CRT, scaling, and nearest alike). The
 *  renderer also pairs this vertex with the scaling fragment shader for
 *  the scaling draw — the varying name MUST stay `v_uv` or the program
 *  fails to link (GLSL ES 3.00 interface matching). */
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

/** CRT full-screen pass vertex shader.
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

/** Fullscreen-quad vertex shader WITHOUT the Y flip. Used for passes that
 *  sample an offscreen framebuffer rendered earlier in the same frame (the
 *  CRT Deluxe post and ghost passes): a framebuffer's texture is already
 *  bottom-up, like the canvas, so it maps 1:1 without the flip. */
export const NOFLIP_VERTEX = `#version 300 es
in vec2 a_pos;
out vec2 v_uv;
void main() {
  gl_Position = vec4(a_pos, 0.0, 1.0);
  v_uv = a_pos * vec2(0.5, 0.5) + 0.5;
}
`;

// ── Scaling modes ──────────────────────────────────────────────────────

/** Available viewport scaling modes — `two-pass` (Sharp Bilinear) is listed
 *  first so it is the default <option> in the player's scaling <select>
 *  before the saved preference is applied.
 *
 *  - `two-pass` — fill the viewport; sharp bilinear (crisp blocks, 1-px seams).
 *  - `padding`  — integer scale, letterboxed. With a non-square pixel aspect
 *    the width stays an exact multiple and the height is sharp-bilinear.
 *  - `smooth`   — fill the viewport; plain bilinear (soft). */
export const SCALING_MODES = ["two-pass", "padding", "smooth"] as const;
export type ScalingMode = (typeof SCALING_MODES)[number];

/** Short labels for the scaling-mode toggle. */
export function scalingModeLabel(mode: ScalingMode): string {
  switch (mode) {
    case "padding":  return "Integer Scaling";
    case "two-pass": return "Sharp Bilinear";
    case "smooth":   return "Smooth";
  }
}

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
// The prescale is PER AXIS: a 4:3 pixel aspect stretches rows by 1.2, so
// 320×200 in 1440×1080 prescales 4× across and 5× down, and each axis only
// smooths its own fractional remainder. `u_sharp = 0` forces a prescale of 1
// on both axes, which is plain bilinear — the `smooth` mode.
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
uniform float u_sharp;      // 1 = sharp bilinear, 0 = plain bilinear

/** Sharp-bilinear tap at continuous intermediate-space position 'ipos'
 *  (intermediate texel centres at n + 0.5). */
vec4 sharpSample(vec2 ipos, vec2 intermediate, vec2 s) {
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
  vec2 s = u_sharp > 0.5 ? max(floor(u_canvasSize / u_videoSize), vec2(1.0)) : vec2(1.0);
  vec2 intermediate = u_videoSize * s;
  outColor = sharpSample(v_uv * intermediate - 0.5, intermediate, s);
}
`;

// ── CRT tier: one parametric, source-space shader ──────────────────────
//
// Every effect is anchored to the SOURCE grid, not to output pixels:
//
//   1. Taps are linearised (gamma 2.2) so beam blending and the mask add
//      light the way a tube does instead of darkening midtones.
//   2. Horizontal: sharp bilinear between source columns.
//   3. Vertical: each output pixel sits between two source rows; each row
//      contributes a Gaussian beam profile whose width grows with the row's
//      brightness (bright lines bloom into the gap, dark lines leave it
//      black). One scanline per source row at every scale — the old presets
//      drew a fixed ~4 px sine on output pixels, unrelated to the picture.
//   4. Phosphor mask in output pixels (it is a property of the glass), faded
//      out below 3 output px per source px, where it only produces moiré.
//      The scanlines likewise fade out below ~2 output px per source row.
//   5. Brightness boost compensates the light the gaps and mask remove;
//      it fades with them, so a small canvas shows the untouched picture.
//   6. Optional barrel curvature and corner vignette.
//
// Presets are PARAMETER SETS over this one program (see `CRT_PRESETS`),
// so the CRT tier costs a single compile and ~4 taps per pixel with no
// intermediate framebuffer — cheap enough for the Raspberry Pi path.

export const CRT_LITE_FRAGMENT = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;
uniform vec2 u_videoSize;   // source (texture) dimensions
uniform vec2 u_canvasSize;  // output dimensions
uniform vec3 u_scan;        // x: scanline strength, y: beam width dark, z: beam width bright (rows)
uniform vec2 u_mask;        // x: type (0 none, 1 aperture grille, 2 shadow mask, 3 slot mask), y: strength
uniform vec3 u_geom;        // x: curvature, y: vignette, z: brightness boost

const float GAMMA = 2.2;

/** Source row 'row', sharp-bilinear across columns, in linear light. */
vec3 rowSample(float x, float row, float sx) {
  float interW = u_videoSize.x * sx;
  float p = clamp(x * interW - 0.5, 0.0, interW - 1.0);
  float base = floor(p);
  float f = p - base;
  float b0 = floor(base / sx);
  float b1 = floor(min(base + 1.0, interW - 1.0) / sx);
  float t = (clamp(row, 0.0, u_videoSize.y - 1.0) + 0.5) / u_videoSize.y;
  vec3 c0 = pow(texture(u_texture, vec2((b0 + 0.5) / u_videoSize.x, t)).rgb, vec3(GAMMA));
  vec3 c1 = pow(texture(u_texture, vec2((b1 + 0.5) / u_videoSize.x, t)).rgb, vec3(GAMMA));
  return mix(c0, c1, f);
}

/** Gaussian beam weight at distance 'd' (in rows) from a row of colour 'c'. */
float beam(float d, vec3 c) {
  float w = mix(u_scan.y, u_scan.z, max(max(c.r, c.g), c.b));
  return exp(-0.5 * (d * d) / (w * w));
}

/** Brightness-neutral phosphor mask (each channel averages 1 across a triad). */
vec3 phosphorMask(vec2 pos, int type, float amt) {
  float dark = 1.0 - amt;
  float light = 1.0 + 2.0 * amt;
  float x = floor(pos.x);
  // Shadow mask: shift the triad one column every other row (delta layout).
  if (type == 2) x += mod(floor(pos.y), 2.0);
  vec3 m = vec3(dark);
  m[int(mod(x, 3.0))] = light;
  // Slot mask: a dark horizontal bar every 4 rows, staggered per triad.
  if (type == 3 && mod(floor(pos.y) + 2.0 * mod(floor(pos.x / 3.0), 2.0), 4.0) < 1.0) {
    m *= dark;
  }
  return m;
}

void main() {
  vec2 uv = v_uv;
  if (u_geom.x > 0.0) {
    vec2 cc = uv * 2.0 - 1.0;
    cc *= 1.0 + u_geom.x * (cc.yx * cc.yx);
    uv = cc * 0.5 + 0.5;
    if (any(lessThan(uv, vec2(0.0))) || any(greaterThan(uv, vec2(1.0)))) {
      outColor = vec4(0.0, 0.0, 0.0, 1.0);
      return;
    }
  }

  vec2 ratio = u_canvasSize / u_videoSize;  // output px per source px
  float sx = max(floor(ratio.x), 1.0);
  float y = uv.y * u_videoSize.y - 0.5;
  float r0 = floor(y);
  float dy = y - r0;
  vec3 c0 = rowSample(uv.x, r0, sx);
  vec3 c1 = rowSample(uv.x, r0 + 1.0, sx);

  // Without scanlines: sharp step between rows (1 output px wide seam).
  vec3 flatRgb = mix(c0, c1, clamp((dy - 0.5) * ratio.y + 0.5, 0.0, 1.0));
  vec3 scanRgb = c0 * beam(dy, c0) + c1 * beam(1.0 - dy, c1);
  float scanAmt = u_scan.x * smoothstep(1.5, 3.0, ratio.y);
  vec3 rgb = mix(flatRgb, scanRgb, scanAmt);

  float maskAmt = u_mask.y * smoothstep(2.0, 3.0, ratio.x);
  int maskType = int(u_mask.x + 0.5);
  if (maskType > 0 && maskAmt > 0.0) {
    rgb *= phosphorMask(gl_FragCoord.xy, maskType, maskAmt);
  }

  // Boost only as far as the effects above actually removed light.
  float effect = clamp(max(scanAmt, u_mask.y > 0.0 ? maskAmt / u_mask.y : 0.0), 0.0, 1.0);
  rgb = clamp(rgb * (1.0 + (u_geom.z - 1.0) * effect), 0.0, 1.0);

  // After the clamp, so a boosted highlight cannot saturate through it.
  if (u_geom.y > 0.0) {
    rgb *= 1.0 - u_geom.y * smoothstep(0.25, 0.7, length(uv - 0.5));
  }

  outColor = vec4(pow(rgb, vec3(1.0 / GAMMA)), 1.0);
}
`;

/** Parameters of one CRT-tier preset — the uniforms of [`CRT_LITE_FRAGMENT`]. */
export interface CrtLiteParams {
  /** Scanline depth, 0 (none) … 1 (full Gaussian gaps). */
  scanline: number;
  /** Beam half-width (in source rows) for a black row. */
  beamDark: number;
  /** Beam half-width (in source rows) for a full-white row. */
  beamBright: number;
  /** 0 none, 1 aperture grille, 2 shadow mask, 3 slot mask. */
  maskType: 0 | 1 | 2 | 3;
  /** Mask contrast, 0 … 1. */
  maskStrength: number;
  /** Barrel curvature, 0 (flat) … ~0.1. */
  curvature: number;
  /** Corner darkening, 0 … 1. */
  vignette: number;
  /** Brightness compensation applied at full effect strength. */
  boost: number;
}

/** CRT-tier presets, in `<select>` order. `off` has no parameters. */
export const CRT_PRESETS = [
  "off",
  "scanline",
  "shadow-mask",
  "aperture-grille",
  "slot-mask",
  "arcade",
] as const;
export type CRTPreset = (typeof CRT_PRESETS)[number];

const CRT_PARAMS: Record<Exclude<CRTPreset, "off">, CrtLiteParams> = {
  // Clean scanlines, no mask — the "PC monitor, close up" look.
  "scanline":        { scanline: 0.75, beamDark: 0.22, beamBright: 0.38, maskType: 0, maskStrength: 0,    curvature: 0,    vignette: 0.15, boost: 1.25 },
  // Consumer TV / PC monitor: delta-triad shadow mask, soft scanlines.
  "shadow-mask":     { scanline: 0.55, beamDark: 0.24, beamBright: 0.4, maskType: 2, maskStrength: 0.3,  curvature: 0,    vignette: 0.15, boost: 1.35 },
  // Trinitron: vertical RGB stripes, crisp scanlines.
  "aperture-grille": { scanline: 0.6, beamDark: 0.22, beamBright: 0.38, maskType: 1, maskStrength: 0.3,  curvature: 0,    vignette: 0.1,  boost: 1.35 },
  // Commodore 1084 / consumer TV slot mask.
  "slot-mask":       { scanline: 0.5, beamDark: 0.24, beamBright: 0.42, maskType: 3, maskStrength: 0.25, curvature: 0.02, vignette: 0.2,  boost: 1.45 },
  // Arcade cabinet: deep scanlines, big blooming beams, curved glass.
  "arcade":          { scanline: 1.0, beamDark: 0.18, beamBright: 0.45, maskType: 1, maskStrength: 0.15, curvature: 0.04, vignette: 0.25, boost: 1.5 },
};

/** Parameters for a CRT-tier preset, or `null` for `off`. */
export function crtParams(preset: CRTPreset): CrtLiteParams | null {
  return preset === "off" ? null : CRT_PARAMS[preset];
}

/** Human label for a CRT-tier preset. */
export function crtPresetLabel(preset: CRTPreset): string {
  switch (preset) {
    case "off":             return "No CRT";
    case "scanline":        return "Scanlines";
    case "shadow-mask":     return "Shadow Mask";
    case "aperture-grille": return "Aperture Grille";
    case "slot-mask":       return "Slot Mask";
    case "arcade":          return "Arcade";
  }
}
