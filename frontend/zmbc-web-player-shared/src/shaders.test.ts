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
  CRT_PRESETS,
  CRT_VERTEX,
  NEAREST_FRAGMENT,
  NEAREST_VERTEX,
  NOFLIP_VERTEX,
  SCALING_MODES,
  crtFragmentShader,
  scalingFragmentShader,
} from "./shaders";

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
 *  pairings the Renderer constructor compiles. */
function rendererPairings(): [string, string, string][] {
  const pairs: [string, string, string][] = [];
  pairs.push(["main", NEAREST_VERTEX, NEAREST_FRAGMENT]);
  for (const preset of CRT_PRESETS) {
    if (preset === "off") continue;
    const fs = crtFragmentShader(preset);
    if (fs) pairs.push([`crt:${preset}`, CRT_VERTEX, fs]);
  }
  for (const mode of SCALING_MODES) {
    if (mode === "padding") continue;
    const fs = scalingFragmentShader(mode);
    if (!fs) continue;
    // direct = NEAREST_VERTEX, fbo = NOFLIP_VERTEX (see renderer.ts).
    pairs.push([`scaling:${mode}:direct`, NEAREST_VERTEX, fs]);
    pairs.push([`scaling:${mode}:fbo`, NOFLIP_VERTEX, fs]);
  }
  return pairs;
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
