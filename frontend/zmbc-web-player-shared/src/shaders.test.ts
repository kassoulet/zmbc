/**
 * Interface-matching guard for the WebGL shader pairings.
 *
 * GLSL ES 3.00 requires every fragment-shader input to be declared as an
 * output by the vertex shader it is linked with — otherwise the program
 * fails to link ("FRAGMENT varying x does not match any VERTEX varying")
 * and the Renderer constructor throws. The renderer's unit tests mock
 * `linkProgram` to always succeed, so a mismatched pairing like the
 * `v_tex`-vs-`v_uv` regression (scaling "direct" variant) slipped through
 * until it crashed every player in real browsers. This test statically
 * checks every pairing `renderer.ts` compiles.
 */

import { describe, it, expect } from "vitest";

import {
  CRT_LITE_FRAGMENT,
  CRT_PRESETS,
  CRT_VERTEX,
  NEAREST_FRAGMENT,
  NEAREST_VERTEX,
  NOFLIP_VERTEX,
  SCALING_MODES,
  SCALING_TWOPASS_FRAGMENT,
  crtParams,
  crtPresetLabel,
  scalingModeLabel,
} from "./shaders";
import {
  CRT_DELUXE_BLEND_FRAGMENT,
  CRT_DELUXE_POST_FRAGMENT,
  CRT_DELUXE_PRESETS,
  defaultDeluxePresetFor,
  deluxeDefaults,
  deluxeLiteParams,
  deluxePostUniforms,
  ghostMix,
} from "./crt-deluxe";

/** Varyings declared as `out <type> <name>;` in a vertex shader. */
function vertexOutputs(src: string): string[] {
  const names: string[] = [];
  for (const m of src.matchAll(/\bout\s+(?:highp|mediump|lowp\s+)?\w+\s+(\w+)\s*;/g)) {
    names.push(m[1]);
  }
  return names;
}

/** Varyings declared as `in <type> <name>;` in a fragment shader. */
function fragmentInputs(src: string): string[] {
  const names: string[] = [];
  for (const m of src.matchAll(/\bin\s+(?:highp|mediump|lowp\s+)?\w+\s+(\w+)\s*;/g)) {
    names.push(m[1]);
  }
  return names;
}

/** (label, vertex shader, fragment shader) triples — mirrors the exact
 *  pairings the Renderer compiles (constructor + lazy Deluxe). */
function rendererPairings(): [string, string, string][] {
  return [
    ["main", NEAREST_VERTEX, NEAREST_FRAGMENT],
    ["scaling", NEAREST_VERTEX, SCALING_TWOPASS_FRAGMENT],
    ["crt", CRT_VERTEX, CRT_LITE_FRAGMENT],
    ["deluxe:post", NOFLIP_VERTEX, CRT_DELUXE_POST_FRAGMENT],
    ["deluxe:blend", NOFLIP_VERTEX, CRT_DELUXE_BLEND_FRAGMENT],
  ];
}

describe("shader pairings link (varying interface matching)", () => {
  it.each(rendererPairings())(
    "%s: every fragment input is declared by the vertex shader",
    (_label, vs, fs) => {
      const outs = vertexOutputs(vs);
      const ins = fragmentInputs(fs);
      expect(ins.length).toBeGreaterThan(0);
      for (const input of ins) {
        expect(outs).toContain(input);
      }
    },
  );
});

describe("scaling modes and CRT presets", () => {
  it("every scaling mode and CRT preset has a label", () => {
    for (const m of SCALING_MODES) expect(scalingModeLabel(m)).toBeTruthy();
    for (const p of CRT_PRESETS) expect(crtPresetLabel(p)).toBeTruthy();
  });

  it("off has no parameters; every other preset is a sane uniform set", () => {
    expect(crtParams("off")).toBeNull();
    for (const p of CRT_PRESETS) {
      if (p === "off") continue;
      const c = crtParams(p)!;
      expect(c.scanline).toBeGreaterThanOrEqual(0);
      expect(c.scanline).toBeLessThanOrEqual(1);
      expect(c.beamDark).toBeGreaterThan(0);
      expect(c.beamBright).toBeGreaterThanOrEqual(c.beamDark);
      expect([0, 1, 2, 3]).toContain(c.maskType);
      expect(c.boost).toBeGreaterThanOrEqual(1);
    }
  });

  it("every uniform the renderer sets is declared by the CRT shader", () => {
    for (const u of ["u_texture", "u_videoSize", "u_canvasSize", "u_scan", "u_mask", "u_geom"]) {
      expect(CRT_LITE_FRAGMENT).toMatch(new RegExp(`uniform\\s+\\w+\\s+${u}\\b`));
    }
    expect(SCALING_TWOPASS_FRAGMENT).toMatch(/uniform\s+float\s+u_sharp\b/);
    for (const u of ["u_texture", "u_resolution", "u_time", "u_details", "u_destruction", "u_fx0", "u_fx1", "u_blur_px", "u_flicker_hz"]) {
      expect(CRT_DELUXE_POST_FRAGMENT).toMatch(new RegExp(`uniform\\s+\\w+\\s+${u}\\b`));
    }
  });
});

describe("CRT Deluxe presets", () => {
  it("ports all nine desktop presets with unique ids", () => {
    expect(CRT_DELUXE_PRESETS).toHaveLength(9);
    expect(new Set(CRT_DELUXE_PRESETS.map((p) => p.id)).size).toBe(9);
  });

  it("defaults follow the preset's own details / destruction levels", () => {
    const d = deluxeDefaults("crt-50");
    expect(d.details).toBe(0.3);
    expect(d.destruction).toBe(1.0);
    expect(d.curvature).toBe(1.0);
  });

  it("picks a platform-appropriate preset from the frame size", () => {
    expect(defaultDeluxePresetFor(320, 200)).toBe("crt-26");
    expect(defaultDeluxePresetFor(320, 256)).toBe("crt-36");
    expect(defaultDeluxePresetFor(384, 272)).toBe("crt-64");
  });

  it("composite artifacts only apply on the C64 profile (desktop #if PLATFORM_C64)", () => {
    expect(deluxePostUniforms(deluxeDefaults("crt-30")).fx1[3]).toBe(0);
    expect(deluxePostUniforms(deluxeDefaults("crt-60")).fx1[3]).toBeGreaterThan(0);
  });

  it("ghosting is off except on the ghosting presets, and never below 0.4", () => {
    expect(ghostMix(deluxeDefaults("crt-33"))).toBe(1);
    const g = ghostMix(deluxeDefaults("crt-50"));
    expect(g).toBeLessThan(1);
    expect(g).toBeGreaterThanOrEqual(0.4);
  });

  it("the CRT-tier pass of a Deluxe preset carries the platform mask and no geometry", () => {
    const p = deluxeLiteParams(deluxeDefaults("crt-36"));
    expect(p.maskType).toBe(3);
    expect(p.curvature).toBe(0);
    expect(p.vignette).toBe(0);
  });
});
