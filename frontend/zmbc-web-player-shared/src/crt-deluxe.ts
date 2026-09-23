/**
 * "CRT Deluxe" tier — the web port of the desktop player's CRT pipeline
 * (`crates/zmbc-player/src/crt.rs`, spec `docs/spec/CRT_SHADERS.md`).
 *
 * The desktop shader draws scanlines and the phosphor mask on OUTPUT pixels;
 * here those two layers come from the source-space CRT-tier shader
 * ([`CRT_LITE_FRAGMENT`]) instead, so they track the picture at any scale.
 * The rest of the desktop stack runs as a post pass over that image:
 * geometry warp, chromatic aberration, bloom, composite artifacts, colour
 * drift, noise, flicker and vignette — plus the ghosting accumulator.
 * Burn-in is not ported (a static-UI effect with little use on demos).
 *
 * Pipeline, all at canvas resolution:
 *
 *   video ─CRT-tier pass─▶ A ─(ghost blend with previous accum)─▶ accum ─post─▶ canvas
 *
 * The renderer compiles these programs lazily, the first time a Deluxe
 * preset is selected, so the default path never pays for them.
 */

import type { CrtLiteParams } from "./shaders";

/** Target platform — picks the beam and mask profile. */
export type CrtPlatform = "msdos" | "amiga" | "c64";

/** Per-effect intensity multipliers, 0 … 1 (desktop `CrtIntensities`). */
export interface CrtIntensities {
  scanline: number;
  bloom: number;
  noise: number;
  flicker: number;
  vignette: number;
  chromatic: number;
  phosphor: number;
  warp: number;
  colorDrift: number;
  artifacts: number;
  ghosting: number;
}

/** A named Deluxe preset (desktop `CrtPreset`). `details` / `destruction`
 *  are the desktop Low/Medium/High levels already mapped to their factors. */
export interface CrtDeluxePreset {
  id: string;
  name: string;
  platform: CrtPlatform;
  details: number;
  destruction: number;
  intensities: CrtIntensities;
}

// Desktop `CrtDetails::factor` / `CrtDestruction::factor`.
const DET = { low: 0.3, medium: 0.6, high: 1.0 };
const DES = { low: 0.2, medium: 0.5, high: 1.0 };

const I = (
  scanline: number, bloom: number, noise: number, flicker: number,
  vignette: number, chromatic: number, phosphor: number, warp: number,
  colorDrift: number, artifacts: number, ghosting: number,
): CrtIntensities => ({
  scanline, bloom, noise, flicker, vignette, chromatic, phosphor, warp, colorDrift, artifacts, ghosting,
});

/** The nine desktop presets, same values (`crt_presets()` in crt.rs). */
export const CRT_DELUXE_PRESETS: readonly CrtDeluxePreset[] = [
  { id: "crt-33", name: "CRT-33 Trinitron",       platform: "msdos", details: DET.high,   destruction: DES.low,    intensities: I(1.0, 0.5, 0.0, 0.1, 0.2, 0.3, 1.0, 0.0, 0.0, 0.0, 0.0) },
  { id: "crt-26", name: "CRT-26 VGA Workhorse",   platform: "msdos", details: DET.medium, destruction: DES.medium, intensities: I(1.0, 0.7, 0.3, 0.2, 0.4, 0.5, 0.8, 0.2, 0.3, 0.0, 0.0) },
  { id: "crt-20", name: "CRT-20 Flickering VGA",  platform: "msdos", details: DET.low,    destruction: DES.high,   intensities: I(0.6, 0.3, 1.0, 1.0, 0.8, 1.0, 0.3, 0.8, 1.0, 0.0, 0.0) },
  { id: "crt-40", name: "CRT-40 A1200",           platform: "amiga", details: DET.high,   destruction: DES.low,    intensities: I(1.0, 0.4, 0.0, 0.2, 0.3, 0.2, 1.0, 0.0, 0.0, 0.1, 0.0) },
  { id: "crt-36", name: "CRT-36 Amiga 1084S",     platform: "amiga", details: DET.medium, destruction: DES.medium, intensities: I(1.0, 0.6, 0.2, 0.3, 0.5, 0.4, 0.7, 0.3, 0.4, 0.3, 0.0) },
  { id: "crt-30", name: "CRT-30 Amiga Composite", platform: "amiga", details: DET.low,    destruction: DES.high,   intensities: I(0.7, 0.8, 1.0, 0.8, 0.9, 1.0, 0.3, 0.7, 1.0, 1.0, 0.0) },
  { id: "crt-64", name: "CRT-64 Breadbin",        platform: "c64",   details: DET.high,   destruction: DES.low,    intensities: I(1.0, 0.6, 0.0, 0.1, 0.3, 0.2, 1.0, 0.0, 0.0, 0.5, 0.0) },
  { id: "crt-60", name: "CRT-60 C64 Composite",   platform: "c64",   details: DET.medium, destruction: DES.medium, intensities: I(1.0, 0.8, 0.4, 0.3, 0.6, 0.5, 0.7, 0.3, 0.5, 0.8, 0.3) },
  { id: "crt-50", name: "CRT-50 Ancient C64",     platform: "c64",   details: DET.low,    destruction: DES.high,   intensities: I(0.5, 1.0, 1.0, 0.8, 1.0, 1.0, 0.2, 1.0, 1.0, 1.0, 0.5) },
];

/** User-adjustable Deluxe state. `details` / `destruction` override the
 *  preset's levels (the two desktop axes); `curvature` is the barrel warp
 *  (0 flat … 1), seeded from the preset's `warp × destruction`. */
export interface CrtDeluxeSettings {
  preset: string;
  details: number;
  destruction: number;
  curvature: number;
}

export function findDeluxePreset(id: string): CrtDeluxePreset | undefined {
  return CRT_DELUXE_PRESETS.find((p) => p.id === id);
}

/** Settings seeded from a preset's own levels. */
export function deluxeDefaults(id: string): CrtDeluxeSettings {
  const p = findDeluxePreset(id) ?? CRT_DELUXE_PRESETS[0];
  return { preset: p.id, details: p.details, destruction: p.destruction, curvature: p.intensities.warp * p.destruction };
}

/** Pick a Deluxe preset for a video: PAL Amiga heights (256 / 512 lines)
 *  map to the 1084S, C64 captures with the VIC-II border (384×272 /
 *  403×284) to the Breadbin, everything else — DOS 320×200, 640×480… — to
 *  the VGA monitor. Only a starting point; the user's own pick wins. */
export function defaultDeluxePresetFor(width: number, height: number): string {
  if (height === 256 || height === 512) return "crt-36";
  if ((width === 384 && height === 272) || (width === 403 && height === 284)) return "crt-64";
  return "crt-26";
}

/** Beam / mask profile for the CRT-tier pass of a Deluxe preset. */
export function deluxeLiteParams(s: CrtDeluxeSettings): CrtLiteParams {
  const p = findDeluxePreset(s.preset) ?? CRT_DELUXE_PRESETS[0];
  const det = clamp01(s.details);
  const profile: Record<CrtPlatform, Pick<CrtLiteParams, "beamDark" | "beamBright" | "maskType">> = {
    msdos: { beamDark: 0.2,  beamBright: 0.36, maskType: 2 },
    amiga: { beamDark: 0.24, beamBright: 0.42, maskType: 3 },
    c64:   { beamDark: 0.3,  beamBright: 0.46, maskType: 3 },
  };
  return {
    ...profile[p.platform],
    // Desktop gates the mask on medium+ details; scale it continuously.
    scanline: p.intensities.scanline * (0.5 + 0.5 * det),
    maskStrength: 0.35 * p.intensities.phosphor * det,
    curvature: 0,  // geometry lives in the post pass (warp)
    vignette: 0,   // likewise
    boost: 1.4,
  };
}

/** Flicker frequency per platform (desktop `flicker_hz`). */
export function flickerHz(platform: CrtPlatform): number {
  return platform === "amiga" ? 50 : 60;
}

function clamp01(v: number): number {
  return Number.isFinite(v) ? Math.min(1, Math.max(0, v)) : 0;
}

/** Ghost mix factor for the accumulator: 1 = no trail, 0.7 = 30 % of the
 *  previous frame retained (desktop `1 - ghosting * 0.3`). */
export function ghostMix(s: CrtDeluxeSettings): number {
  const p = findDeluxePreset(s.preset) ?? CRT_DELUXE_PRESETS[0];
  // The destruction slider scales the preset's trail relative to its own level.
  const rel = Math.min(2, clamp01(s.destruction) / Math.max(p.destruction, 1e-3));
  return Math.max(0.4, 1 - p.intensities.ghosting * 0.3 * rel);
}

/** Uniform values for [`CRT_DELUXE_POST_FRAGMENT`]. */
export interface DeluxePostUniforms {
  details: number;
  destruction: number;
  /** bloom, noise, flicker, vignette */
  fx0: [number, number, number, number];
  /** chromatic, warp, colour drift, composite artifacts */
  fx1: [number, number, number, number];
  flickerHz: number;
}

export function deluxePostUniforms(s: CrtDeluxeSettings): DeluxePostUniforms {
  const p = findDeluxePreset(s.preset) ?? CRT_DELUXE_PRESETS[0];
  const i = p.intensities;
  return {
    details: clamp01(s.details),
    destruction: clamp01(s.destruction),
    fx0: [i.bloom, i.noise, i.flicker, i.vignette],
    // Composite artifacts are C64-only on desktop (`#if PLATFORM_C64`).
    fx1: [i.chromatic, clamp01(s.curvature), i.colorDrift, p.platform === "c64" ? i.artifacts : 0],
    flickerHz: flickerHz(p.platform),
  };
}

// ── GLSL ────────────────────────────────────────────────────────────────

/** Ghost accumulator blend: `mix(previous, current, factor)`. */
export const CRT_DELUXE_BLEND_FRAGMENT = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_accum;
uniform sampler2D u_current;
uniform float u_ghost_factor;
void main() {
  outColor = mix(texture(u_accum, v_uv), texture(u_current, v_uv), u_ghost_factor);
}
`;

/** The desktop `CRT_FRAGMENT` minus its scanline and phosphor layers (the
 *  source-space CRT-tier pass already drew them into `u_texture`). The
 *  desktop's platform `#if`s become uniforms (see [`deluxePostUniforms`]) so
 *  one program serves every preset. */
export const CRT_DELUXE_POST_FRAGMENT = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;

uniform sampler2D u_texture;
uniform vec2 u_resolution;
uniform float u_time;
uniform float u_details;
uniform float u_destruction;
uniform vec4 u_fx0;          // bloom, noise, flicker, vignette
uniform vec4 u_fx1;          // chromatic, warp, colour drift, composite artifacts
uniform float u_blur_px;     // bloom tap spacing, in output px (~half a source pixel)
uniform float u_flicker_hz;

float rand(vec2 co) {
  return fract(sin(dot(co.xy, vec2(12.9898, 78.233))) * 43758.5453);
}

vec2 geometryWarp(vec2 uv, float strength) {
  vec2 center = uv - 0.5;
  float dist = dot(center, center);
  return uv + center * dist * strength * 0.3;
}

vec3 chromatic(vec2 uv, float strength) {
  float offset = strength * 0.003;
  return vec3(
    texture(u_texture, uv + vec2(offset, 0.0)).r,
    texture(u_texture, uv).g,
    texture(u_texture, uv - vec2(offset, 0.0)).b
  );
}

vec3 bloom(vec3 color, vec2 uv, float strength) {
  vec2 stepPx = u_blur_px / u_resolution;
  vec3 blur = vec3(0.0);
  float total = 0.0;
  for (float x = -2.0; x <= 2.0; x += 1.0) {
    for (float y = -2.0; y <= 2.0; y += 1.0) {
      float w = 1.0 / (1.0 + x * x + y * y);
      blur += texture(u_texture, uv + vec2(x, y) * stepPx).rgb * w;
      total += w;
    }
  }
  blur /= total;
  // Glow is additive around bright areas (the CRT-tier image already has
  // dark scanline gaps, so a plain mix would only smear them grey).
  float luma = dot(blur, vec3(0.299, 0.587, 0.114));
  return color + blur * smoothstep(0.35, 1.0, luma) * strength * 0.5;
}

void main() {
  float bloomS = u_fx0.x, noiseS = u_fx0.y, flickerS = u_fx0.z, vignetteS = u_fx0.w;
  float chromaS = u_fx1.x, warpS = u_fx1.y, driftS = u_fx1.z, artifactS = u_fx1.w;

  vec2 uv = v_uv;
  if (warpS > 0.001) {
    uv = geometryWarp(v_uv, warpS);
    if (any(lessThan(uv, vec2(0.0))) || any(greaterThan(uv, vec2(1.0)))) {
      outColor = vec4(0.0, 0.0, 0.0, 1.0);
      return;
    }
  }

  vec3 color = chromaS > 0.001
    ? chromatic(uv, u_details * chromaS)
    : texture(u_texture, uv).rgb;

  if (bloomS > 0.001) color = bloom(color, uv, u_details * bloomS);

  if (artifactS > 0.001) {
    // Composite chroma subcarrier interference.
    vec2 pos = gl_FragCoord.xy;
    float sub = sin(pos.x * 0.3 + pos.y * 0.1 + u_time * 2.0) * 0.5 + 0.5;
    float a = sub * u_details * artifactS * 0.3;
    color += vec3(a * 0.1, a * 0.05, -a * 0.1);
  }

  if (driftS > 0.001) {
    float d = u_destruction * driftS;
    color *= vec3(1.0 + d * 0.1, 1.0 - d * 0.05, 1.0 - d * 0.08);
  }

  if (noiseS > 0.001) {
    color += rand(gl_FragCoord.xy + floor(u_time * 24.0)) * u_destruction * noiseS * 0.3 - 0.05 * u_destruction * noiseS;
  }

  if (flickerS > 0.001) {
    color *= 1.0 + sin(u_time * u_flicker_hz * 6.2832) * u_destruction * flickerS * 0.08;
  }

  if (vignetteS > 0.001) {
    float v = smoothstep(0.25, 0.75, length(uv - 0.5));
    color *= mix(1.0, 0.6, v * u_destruction * vignetteS * 2.0);
  }

  outColor = vec4(clamp(color, 0.0, 1.0), 1.0);
}
`;
